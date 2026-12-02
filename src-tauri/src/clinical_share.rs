//! 2026-12-02 (pronari): alergjitë, EKG dhe EHO i sheh çdo mjek; numri i protokollit për vizitë ose veprim.
//! Vetëm këto fusha ndahen mes mjekëve; pjesa tjetër e vizitës mbetet e kufizuar te mjeku i saj.

use crate::db::Db;
use crate::util::now_iso;
use anyhow::bail;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct SharedNote {
    pub visit_id: String,
    pub date: Option<String>,
    pub doctor: Option<String>,
    pub kind: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PatientSafety {
    pub allergies: Option<String>,
    pub visit_allergies: Vec<SharedNote>,
    pub can_reports: bool,
    pub reports: Vec<SharedNote>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProtocolRow {
    pub entity_type: String,
    pub entity_id: String,
    pub number: String,
}

fn text(v: &serde_json::Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").trim().to_string()
}

/// (lloji, teksti) nga raporti i specialitetit: ALERGJI, EKG, EHO.
fn extract(report: &str) -> Vec<(&'static str, String)> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(report) else { return Vec::new() };
    let mut out = Vec::new();
    for (key, kind) in [("alergjite", "ALERGJI"), ("ekg", "EKG"), ("echo", "EHO"), ("ekografia", "EHO")] {
        let t = text(&v, key);
        if !t.is_empty() {
            out.push((kind, t));
        }
    }
    let modality = text(&v, "modaliteti").to_lowercase();
    let kind = if modality.contains("ekg") {
        Some("EKG")
    } else if ["eho", "echo", "eko", "ultra"].iter().any(|k| modality.contains(k)) {
        Some("EHO")
    } else {
        None
    };
    if let Some(kind) = kind {
        let parts: Vec<String> = ["modaliteti", "regjioni", "gjetjet", "perfundimi"]
            .iter().map(|k| text(&v, k)).filter(|t| !t.is_empty()).collect();
        if parts.len() > 1 {
            out.push((kind, parts.join("\n")));
        }
    }
    out
}

pub fn patient_safety(db: &Db, client_id: &str, can_reports: bool) -> anyhow::Result<PatientSafety> {
    let Some(client) = db.clients_get(client_id)? else { bail!("Pacienti nuk u gjet.") };
    let conn = db.conn()?;
    let mut stmt = conn.prepare(
        "SELECT v.id, v.date, d.name, v.specialty_report FROM visits v LEFT JOIN doctors d ON d.id=v.doctor_id
         WHERE v.client_id=?1 AND v.deleted=0 AND TRIM(COALESCE(v.specialty_report,''))<>''
         ORDER BY COALESCE(v.date,'') DESC, COALESCE(v.visit_time,'') DESC",
    )?;
    let rows = stmt
        .query_map(params![client_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = PatientSafety { allergies: client.allergies, visit_allergies: vec![], can_reports, reports: vec![] };
    for (visit_id, date, doctor, report) in rows {
        for (kind, t) in extract(&report) {
            let note = SharedNote { visit_id: visit_id.clone(), date: date.clone(), doctor: doctor.clone(), kind: kind.into(), text: t };
            if kind == "ALERGJI" {
                let low = note.text.to_lowercase();
                let negative = matches!(low.as_str(), "jo" | "ska" | "s'ka" | "nuk ka" | "-" | "pa alergji" | "pa alergji të njohura");
                if !negative && !out.visit_allergies.iter().any(|x| x.text.to_lowercase() == low) {
                    out.visit_allergies.push(note);
                }
            } else if can_reports {
                out.reports.push(note);
            }
        }
    }
    Ok(out)
}

pub fn allergies_set(db: &Db, client_id: &str, value: &str) -> anyhow::Result<()> {
    let value = value.trim();
    if value.is_empty() {
        bail!("Shkruaj alergjinë ose zgjidh \"Pa alergji të njohura\".");
    }
    let Some(client) = db.clients_get(client_id)? else { bail!("Pacienti nuk u gjet.") };
    let mut v = serde_json::to_value(&client)?;
    v["allergies"] = serde_json::Value::String(value.to_string());
    db.clients_upsert(serde_json::from_value(v)?)?;
    Ok(())
}

// ---- Numri i protokollit ----

pub const KEY_SCOPE: &str = "protocol_scope"; // "" (jo) | "visit" | "action"
pub const KEY_START: &str = "protocol_start";

/// Vetëm në këtë pajisje (nuk sinkronizohet ende). Numri i një rreshti të fshirë nuk ripërdoret.
pub fn ensure_table(conn: &Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS protocol_numbers (
           entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, year TEXT NOT NULL, seq INTEGER NOT NULL DEFAULT 0,
           number TEXT NOT NULL UNIQUE, created_at TEXT NOT NULL, PRIMARY KEY (entity_type, entity_id));",
    )?;
    Ok(())
}

fn setting(conn: &Connection, key: &str) -> anyhow::Result<String> {
    Ok(conn
        .query_row("SELECT value FROM app_settings WHERE key=?1", params![key], |r| r.get::<_, Option<String>>(0))
        .optional()?
        .flatten()
        .unwrap_or_default()
        .trim()
        .to_string())
}

/// Thirret brenda të njëjtit transaksion me ruajtjen e vizitës/veprimit. Një numër i dhënë nuk ndryshon.
pub fn assign(conn: &Connection, entity_type: &str, entity_id: &str, date: Option<&str>) -> anyhow::Result<()> {
    if setting(conn, KEY_SCOPE)? != entity_type {
        return Ok(());
    }
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM protocol_numbers WHERE entity_type=?1 AND entity_id=?2)",
        params![entity_type, entity_id], |r| r.get(0),
    )?;
    if exists {
        return Ok(());
    }
    let year = date
        .and_then(|d| d.get(0..4))
        .filter(|y| y.chars().all(|c| c.is_ascii_digit()))
        .map(str::to_string)
        .unwrap_or_else(|| chrono::Local::now().format("%Y").to_string());
    let device: String = setting(conn, "device_number")?.chars().filter(|c| c.is_ascii_digit()).collect();
    let max: i64 = conn.query_row("SELECT COALESCE(MAX(seq),0) FROM protocol_numbers WHERE year=?1", params![year], |r| r.get(0))?;
    // Numri fillestar vlen vetëm për vitin e caktuar me të: "numri/viti".
    let start = setting(conn, KEY_START)?;
    let first = match start.split_once('/') {
        Some((n, y)) if y == year => n.parse::<i64>().unwrap_or(1),
        _ => 1,
    };
    let mut seq = (max + 1).max(first);
    loop {
        let number = if device.is_empty() || device == "1" { format!("{seq:04}/{year}") } else { format!("{device}-{seq:04}/{year}") };
        let taken: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM protocol_numbers WHERE number=?1)", params![number], |r| r.get(0))?;
        if taken {
            seq += 1;
            continue;
        }
        conn.execute(
            "INSERT INTO protocol_numbers (entity_type,entity_id,year,seq,number,created_at) VALUES (?1,?2,?3,?4,?5,?6)",
            params![entity_type, entity_id, year, seq, number, now_iso()],
        )?;
        return Ok(());
    }
}

pub fn protocol_list(db: &Db) -> anyhow::Result<Vec<ProtocolRow>> {
    let conn = db.conn()?;
    let mut stmt = conn.prepare("SELECT entity_type, entity_id, number FROM protocol_numbers")?;
    let rows = stmt
        .query_map([], |r| Ok(ProtocolRow { entity_type: r.get(0)?, entity_id: r.get(1)?, number: r.get(2)? }))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn protocol_number(db: &Db, entity_type: &str, entity_id: &str) -> Option<String> {
    let conn = db.conn().ok()?;
    conn.query_row(
        "SELECT number FROM protocol_numbers WHERE entity_type=?1 AND entity_id=?2",
        params![entity_type, entity_id], |r| r.get(0),
    ).optional().ok().flatten()
}

#[cfg(test)]
mod clinical_share_tests {
    use super::*;

    fn db() -> Db {
        let db = Db::new_in_memory().unwrap();
        db.conn().unwrap().execute("INSERT INTO clients(id,name,phone,created_at,updated_at,deleted) VALUES('c1','Test','044','2026-01-01','2026-01-01',0)", []).unwrap();
        db.conn().unwrap().execute("INSERT INTO doctors(id,name,deleted) VALUES('d1','Dr A',0)", []).unwrap();
        db
    }
    fn visit(db: &Db, date: &str, report: Option<&str>) -> String {
        db.visits_upsert(serde_json::from_value(serde_json::json!({
            "client_id":"c1","doctor_id":"d1","date":date,"status":"final","diagnosis":"SEKRET","specialty_report":report
        })).unwrap()).unwrap().id
    }

    #[test]
    fn every_doctor_sees_only_allergies_ekg_and_eho() {
        let db = db();
        visit(&db, "2026-01-01", Some(r#"{"__department":"kardiologji","ekg":"Ritëm sinusal","echo":"EF 60%","anamneza":"SEKRET"}"#));
        visit(&db, "2026-01-02", Some(r#"{"alergjite":"Penicilinë","anamneza":"SEKRET"}"#));
        visit(&db, "2026-01-03", Some(r#"{"modaliteti":"Ultrazë","regjioni":"Abdomen","gjetjet":"Normale"}"#));
        visit(&db, "2026-01-04", Some("tekst i lirë SEKRET"));
        let s = patient_safety(&db, "c1", true).unwrap();
        assert_eq!(s.reports.iter().filter(|r| r.kind == "EKG").count(), 1);
        assert_eq!(s.reports.iter().filter(|r| r.kind == "EHO").count(), 2);
        assert_eq!(s.visit_allergies.len(), 1);
        assert!(!serde_json::to_string(&s).unwrap().contains("SEKRET"));
        assert!(patient_safety(&db, "c1", false).unwrap().reports.is_empty());
        allergies_set(&db, "c1", "Penicilinë").unwrap();
        let c = db.clients_get("c1").unwrap().unwrap();
        assert_eq!((c.allergies.as_deref(), c.phone.as_deref()), (Some("Penicilinë"), Some("044")));
        assert!(allergies_set(&db, "c1", " ").is_err());
    }

    #[test]
    fn protocol_numbers_are_optional_stable_and_yearly() {
        let db = db();
        let off = visit(&db, "2026-05-01", None);
        assert!(protocol_number(&db, "visit", &off).is_none());
        db.setting_set(KEY_SCOPE, "visit").unwrap();
        db.setting_set(KEY_START, "120/2026").unwrap();
        let a = visit(&db, "2026-05-01", None);
        let b = visit(&db, "2026-05-02", None);
        let next_year = visit(&db, "2027-01-01", None);
        assert_eq!(protocol_number(&db, "visit", &a).as_deref(), Some("0120/2026"));
        assert_eq!(protocol_number(&db, "visit", &b).as_deref(), Some("0121/2026"));
        assert_eq!(protocol_number(&db, "visit", &next_year).as_deref(), Some("0001/2027"));
        db.visits_delete(&b).unwrap();
        let c = visit(&db, "2026-05-03", None);
        assert_eq!(protocol_number(&db, "visit", &c).as_deref(), Some("0122/2026"));
        db.visits_upsert(serde_json::from_value(serde_json::json!({"id":a,"client_id":"c1","date":"2026-05-01","status":"final"})).unwrap()).unwrap();
        assert_eq!(protocol_number(&db, "visit", &a).as_deref(), Some("0120/2026"));
        db.setting_set(KEY_SCOPE, "action").unwrap();
        let item = db.visit_items_upsert(serde_json::from_value(serde_json::json!({
            "visit_id":a,"client_id":"c1","title":"EKG","qty":1.0,"unit_price":5.0
        })).unwrap()).unwrap();
        assert_eq!(protocol_number(&db, "action", &item.id).as_deref(), Some("0123/2026"));
    }
}
