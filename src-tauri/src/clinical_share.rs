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

/// 0.6.32: id-të e fotove të EHO-s që mjeku i shënoi "Printo" (mjet_eho.photos[].print), deri në 4.
pub fn eho_print_photo_ids(report: Option<&str>) -> Vec<String> {
    let Some(v) = report.and_then(|r| serde_json::from_str::<serde_json::Value>(r).ok()) else { return Vec::new() };
    let Some(eho) = v.get("mjet_eho").and_then(|x| x.as_str()).and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok()) else { return Vec::new() };
    eho.get("photos")
        .and_then(|p| p.as_array())
        .map(|list| {
            list.iter()
                .filter(|p| p.get("print").and_then(|b| b.as_bool()).unwrap_or(false))
                .filter_map(|p| p.get("id").and_then(|i| i.as_str()).map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .take(4)
                .collect()
        })
        .unwrap_or_default()
}

/// EKG, EHO dhe "Tjera" të një vizite, për raportin e printuar.
pub fn visit_notes(report: Option<&str>) -> (Option<String>, Option<String>, Option<String>) {
    let report = report.unwrap_or("");
    let join = |kind: &str| {
        let t: Vec<String> = extract(report).into_iter().filter(|(k, _)| *k == kind).map(|(_, t)| t).collect();
        (!t.is_empty()).then(|| t.join("\n"))
    };
    let others = serde_json::from_str::<serde_json::Value>(report).ok().map(|v| text(&v, "tjera")).filter(|t| !t.is_empty());
    (join("EKG"), join("EHO"), others)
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

// ---- Numri i protokollit (shkruhet me dorë nga libri fizik i klinikës) ----

pub const KEY_SCOPE: &str = "protocol_scope"; // "" (jo) | "visit" | "action"

/// Vetëm në këtë pajisje (pronari 2026-12-02: pa cloud). Numri merret nga libri fizik; Mjeku nuk cakton numra.
pub fn ensure_table(conn: &Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS protocol_book (
           entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, number TEXT NOT NULL, updated_at TEXT NOT NULL,
           PRIMARY KEY (entity_type, entity_id));",
    )?;
    Ok(())
}

/// Numër bosh = hiqet.
pub fn protocol_set(db: &Db, entity_type: &str, entity_id: &str, number: &str) -> anyhow::Result<()> {
    let number = number.trim();
    if !matches!(entity_type, "visit" | "action") || entity_id.trim().is_empty() {
        bail!("Vizita ose veprimi mungon.");
    }
    if number.chars().count() > 30 {
        bail!("Numri i protokollit është shumë i gjatë (më së shumti 30 shenja).");
    }
    let conn = db.conn()?;
    if number.is_empty() {
        conn.execute("DELETE FROM protocol_book WHERE entity_type=?1 AND entity_id=?2", params![entity_type, entity_id])?;
    } else {
        conn.execute(
            "INSERT INTO protocol_book (entity_type,entity_id,number,updated_at) VALUES (?1,?2,?3,?4)
             ON CONFLICT(entity_type,entity_id) DO UPDATE SET number=excluded.number, updated_at=excluded.updated_at",
            params![entity_type, entity_id, number, now_iso()],
        )?;
    }
    Ok(())
}

pub fn protocol_list(db: &Db) -> anyhow::Result<Vec<ProtocolRow>> {
    let conn = db.conn()?;
    let mut stmt = conn.prepare("SELECT entity_type, entity_id, number FROM protocol_book")?;
    let rows = stmt
        .query_map([], |r| Ok(ProtocolRow { entity_type: r.get(0)?, entity_id: r.get(1)?, number: r.get(2)? }))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn protocol_number(db: &Db, entity_type: &str, entity_id: &str) -> Option<String> {
    let conn = db.conn().ok()?;
    conn.query_row(
        "SELECT number FROM protocol_book WHERE entity_type=?1 AND entity_id=?2",
        params![entity_type, entity_id], |r| r.get(0),
    ).optional().ok().flatten()
}

#[cfg(test)]
mod clinical_share_tests {
    use super::*;

    #[test]
    fn eho_print_photo_ids_only_marked_ones() {
        let report = r#"{"ekografia":"x","mjet_eho":"{\"photos\":[{\"id\":\"a\",\"print\":true},{\"id\":\"b\",\"print\":false},{\"id\":\"c\"},{\"id\":\"d\",\"print\":true}]}"}"#;
        assert_eq!(eho_print_photo_ids(Some(report)), vec!["a".to_string(), "d".to_string()]);
        assert!(eho_print_photo_ids(Some("tekst i lirë")).is_empty());
        assert!(eho_print_photo_ids(None).is_empty());
        assert!(eho_print_photo_ids(Some(r#"{"ekografia":"pa foto"}"#)).is_empty());
    }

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
        // Numri personal: ruhet kur thirrësi s'e dërgon, hiqet me "" dhe vjen nga cloud-i.
        let up = |v: serde_json::Value| db.clients_upsert(serde_json::from_value(v).unwrap()).unwrap();
        up(serde_json::json!({"id":"c1","name":"Test","personal_no":" 1000000000 "}));
        assert_eq!(up(serde_json::json!({"id":"c1","name":"Test"})).personal_no.as_deref(), Some("1000000000"));
        let mut remote = db.clients_get("c1").unwrap().unwrap();
        remote.personal_no = None; // server ose version i vjetër
        db.apply_remote_client(&remote).unwrap();
        assert_eq!(db.clients_get("c1").unwrap().unwrap().personal_no.as_deref(), Some("1000000000"));
        assert_eq!(db.clients_list(Some("1000000000".into())).unwrap().len(), 1);
        up(serde_json::json!({"id":"c1","name":"Test","personal_no":""}));
        assert_eq!(db.clients_get("c1").unwrap().unwrap().personal_no.as_deref(), Some(""));
    }

    #[test]
    fn protocol_number_is_typed_by_hand_only() {
        let db = db();
        db.setting_set(KEY_SCOPE, "visit").unwrap();
        let a = visit(&db, "2026-05-01", None);
        assert!(protocol_number(&db, "visit", &a).is_none());
        protocol_set(&db, "visit", &a, " 1204/26 ").unwrap();
        assert_eq!(protocol_number(&db, "visit", &a).as_deref(), Some("1204/26"));
        db.visits_upsert(serde_json::from_value(serde_json::json!({"id":a,"client_id":"c1","date":"2026-05-01","status":"final"})).unwrap()).unwrap();
        assert_eq!(protocol_number(&db, "visit", &a).as_deref(), Some("1204/26"));
        protocol_set(&db, "visit", &a, "").unwrap();
        assert!(protocol_number(&db, "visit", &a).is_none());
        assert!(protocol_set(&db, "tjeter", &a, "1").is_err());
    }
}
