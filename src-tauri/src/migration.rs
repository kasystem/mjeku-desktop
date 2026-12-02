//! Cilësimet → "Nga një aplikacion tjetër" (vetëm admini/pronari).
//! Lexon eksportin e iPacienti-t (blloqe pacient + vizita) ose një listë të thjeshtë pacientësh (xlsx/xls/csv).
//! Rregullat:
//! - analiza nuk shkruan asgjë; importi është një transaksion i vetëm, pas një kopjeje rezervë;
//! - ID-të dalin nga klinika + kodi i vjetër, prandaj importi i dytë i të njëjtit skedar nuk dyfishon;
//! - shumat e vjetra ruhen vetëm si shënim te pacienti: kurrë shitje, pagesë, arkë apo kupon;
//!   (shënimi i vizitës printohet në raport, prandaj shumat nuk shkruhen atje);
//! - çdo rresht i krijuar regjistrohet, që importi të mund të kthehet mbrapsht.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Cursor;

use anyhow::{anyhow, bail, Context};
use calamine::{Data, Reader};
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Timelike};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::db::Db;
use crate::models::{Client, Visit};
use crate::util::now_iso;

const MAX_BYTES: usize = 30 * 1024 * 1024;
const SRC_IPACIENTI: &str = "ipacienti";
const SRC_LIST: &str = "list";

/// Fushat e listës së thjeshtë + emrat e njohur të kolonave (pa theks, shkronja të vogla).
const LIST_FIELDS: &[(&str, &[&str])] = &[
    ("code", &["kodi", "kodi i pacientit", "nr", "id", "code", "patient id", "patient code"]),
    ("full_name", &["emri dhe mbiemri", "emri mbiemri", "pacienti", "name", "full name", "patient", "patient name"]),
    ("first_name", &["emri", "first name", "firstname"]),
    ("parent_name", &["emri i prindit", "prindi", "emri i babait", "parent name", "father name"]),
    ("last_name", &["mbiemri", "last name", "lastname", "surname"]),
    ("dob", &["datelindja", "data e lindjes", "dob", "birth date", "date of birth", "birthdate"]),
    ("gender", &["gjinia", "gender", "sex"]),
    ("phone", &["telefoni", "nr. i telefonit", "nr i telefonit", "nr. telefonit", "tel", "phone", "mobile"]),
    ("email", &["email", "e-mail"]),
    ("city", &["qyteti", "vendbanimi", "komuna", "city"]),
    ("address", &["adresa", "address"]),
    ("allergies", &["alergjite", "alergji", "allergies"]),
    ("personal_no", &["nr. personal", "nr personal", "numri personal", "personal number"]),
    ("blood", &["grupi i gjakut", "blood group", "blood type"]),
    ("notes", &["shenime", "verejtje", "notes", "comment"]),
];

#[derive(Debug, Clone, Default)]
pub struct SrcVisit {
    doctor: String,
    at: Option<NaiveDateTime>,
    /// ankesat, ekzaminimet, diagnozat, terapitë, këshillat, analizat, vërejtjet, kontrollat
    text: [String; 8],
    /// pesha, gjatësia, perimetri, temperatura, oksigjeni, glicemia, pulsi, tensioni
    vital: [String; 8],
    money: [f64; 3],
}

impl SrcVisit {
    fn is_empty(&self) -> bool {
        self.text.iter().all(|x| x.is_empty()) && self.vital.iter().all(|x| x.is_empty())
    }
}

#[derive(Debug, Clone, Default)]
pub struct SrcPatient {
    key: String,
    code: String,
    first: String,
    parent: String,
    last: String,
    full: String,
    dob: Option<NaiveDate>,
    dob_raw: String,
    gender: String,
    city: String,
    address: String,
    allergies: String,
    phone: String,
    email: String,
    personal_no: String,
    /// shënime shtesë: (emri, vlera)
    extra: Vec<(String, String)>,
    money: [f64; 3],
    visits: Vec<SrcVisit>,
}

pub struct Parsed {
    source: &'static str,
    patients: Vec<SrcPatient>,
    columns: Vec<ListColumn>,
    warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListColumn {
    pub index: usize,
    pub header: String,
    pub field: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorChoice {
    pub name: String,
    pub visits: usize,
    pub suggested_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PatientPreview {
    pub key: String,
    pub code: String,
    pub name: String,
    pub parent: String,
    pub dob: String,
    pub gender: String,
    pub visits: usize,
    pub new_visits: usize,
    pub invoiced: f64,
    pub paid: f64,
    pub debt: f64,
    /// new | imported | needs_choice
    pub status: String,
    pub flags: Vec<String>,
    /// pacienti ekzistues në Mjeku (kur ngjan)
    pub existing_id: String,
    pub existing_label: String,
    /// pacienti i parë i njëjtë brenda skedarit
    pub same_as_key: String,
    pub same_as_label: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Preview {
    pub source: String,
    pub patients: Vec<PatientPreview>,
    pub visits: usize,
    pub empty_visits: usize,
    pub first_date: String,
    pub last_date: String,
    pub invoiced: f64,
    pub paid: f64,
    pub debt: f64,
    pub doctors: Vec<DoctorChoice>,
    pub columns: Vec<ListColumn>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ImportOptions {
    #[serde(default)]
    pub money_notes: bool,
    #[serde(default)]
    pub empty_visits: bool,
    /// doktori i skedarit → id e mjekut në Mjeku ("" = pa mjek, emri mbetet si shënim)
    #[serde(default)]
    pub doctors: HashMap<String, String>,
    /// key → "new" | "skip" | "existing" | "same"
    #[serde(default)]
    pub decisions: HashMap<String, String>,
    #[serde(default)]
    pub mapping: Option<HashMap<String, usize>>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ImportResult {
    pub batch_id: String,
    pub patients_added: usize,
    pub patients_existing: usize,
    pub patients_skipped: usize,
    pub visits_added: usize,
    pub visits_existing: usize,
    pub visits_skipped: usize,
    pub backup_file: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BatchInfo {
    pub id: String,
    pub source: String,
    pub file_name: String,
    pub created_at: String,
    pub undone_at: String,
    pub patients: i64,
    pub visits: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct UndoResult {
    pub patients_removed: usize,
    pub visits_removed: usize,
    pub kept: usize,
}

// ---------- leximi ----------

fn clean(s: &str) -> String {
    s.replace(['\u{feff}', '\u{a0}'], " ").trim().to_string()
}

fn one_line(s: &str) -> String {
    clean(s).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn norm(s: &str) -> String {
    one_line(s)
        .to_lowercase()
        .replace('ë', "e")
        .replace('ç', "c")
        .trim_end_matches(|c: char| c == ':' || c == '*')
        .trim()
        .to_string()
}

fn excel_dt(v: f64) -> Option<NaiveDateTime> {
    if !v.is_finite() || !(1.0..2_958_466.0).contains(&v) {
        return None;
    }
    let base = NaiveDate::from_ymd_opt(1899, 12, 30)?.and_hms_opt(0, 0, 0)?;
    // sekonda të plota (float-i i Excel-it s'është i saktë)
    base.checked_add_signed(Duration::seconds((v * 86400.0).round() as i64))
}

fn parse_dt(d: &Data) -> Option<NaiveDateTime> {
    match d {
        Data::DateTime(x) => excel_dt(x.as_f64()),
        Data::Float(f) => excel_dt(*f),
        Data::Int(i) => excel_dt(*i as f64),
        Data::DateTimeIso(s) | Data::String(s) => parse_dt_text(s),
        _ => None,
    }
}

fn parse_dt_text(s: &str) -> Option<NaiveDateTime> {
    let s = one_line(s);
    for f in ["%d/%m/%Y %H:%M:%S", "%d/%m/%Y %H:%M", "%d.%m.%Y %H:%M", "%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M"] {
        if let Ok(v) = NaiveDateTime::parse_from_str(&s, f) {
            return Some(v);
        }
    }
    for f in ["%d/%m/%Y", "%d.%m.%Y", "%d-%m-%Y", "%Y-%m-%d"] {
        if let Ok(v) = NaiveDate::parse_from_str(&s, f) {
            return v.and_hms_opt(0, 0, 0);
        }
    }
    None
}

fn text(d: Option<&Data>) -> String {
    match d {
        None | Some(Data::Empty) | Some(Data::Error(_)) => String::new(),
        Some(Data::String(s)) | Some(Data::DateTimeIso(s)) | Some(Data::DurationIso(s)) => clean(s),
        Some(Data::Int(i)) => i.to_string(),
        Some(Data::Float(f)) => {
            if f.fract() == 0.0 && f.abs() < 1e15 {
                format!("{}", *f as i64)
            } else {
                format!("{f}")
            }
        }
        Some(Data::Bool(b)) => b.to_string(),
        Some(x @ Data::DateTime(_)) => parse_dt(x).map(|v| v.format("%d.%m.%Y").to_string()).unwrap_or_default(),
    }
}

fn money(d: Option<&Data>) -> Option<f64> {
    match d {
        None | Some(Data::Empty) => Some(0.0),
        Some(Data::Int(i)) => Some(*i as f64),
        Some(Data::Float(f)) if f.is_finite() => Some((f * 100.0).round() / 100.0),
        Some(Data::String(s)) => {
            let t: String = s.chars().filter(|c| !c.is_whitespace() && *c != '€').collect();
            if t.is_empty() {
                return Some(0.0);
            }
            // 1.234,50 | 1,234.50 | 12,5
            let t = match (t.rfind(','), t.rfind('.')) {
                (Some(c), Some(p)) if c > p => t.replace('.', "").replace(',', "."),
                (Some(_), Some(_)) => t.replace(',', ""),
                (Some(_), None) => t.replace(',', "."),
                _ => t,
            };
            t.parse::<f64>().ok().filter(|f| f.is_finite())
        }
        _ => None,
    }
}

type Grid = Vec<Vec<Data>>;

fn read_grid(bytes: &[u8], file_name: &str) -> anyhow::Result<Grid> {
    if bytes.is_empty() {
        bail!("Skedari është bosh.");
    }
    if bytes.len() > MAX_BYTES {
        bail!("Skedari është më i madh se 30 MB.");
    }
    if file_name.to_lowercase().ends_with(".csv") {
        return Ok(read_csv(bytes));
    }
    let mut wb = calamine::open_workbook_auto_from_rs(Cursor::new(bytes.to_vec()))
        .map_err(|_| anyhow!("Skedari s'u lexua si Excel. Ruaje si .xlsx dhe provo përsëri."))?;
    for name in wb.sheet_names().to_vec() {
        let range = wb.worksheet_range(&name).map_err(|e| anyhow!("Fleta \"{name}\" s'u lexua: {e}"))?;
        // Fillo gjithmonë nga kolona A, edhe kur fleta fillon më vonë.
        let (_, c0) = range.start().unwrap_or((0, 0));
        let rows: Grid = range
            .rows()
            .map(|r| {
                let mut v = vec![Data::Empty; c0 as usize];
                v.extend(r.iter().cloned());
                v
            })
            .collect();
        if rows.iter().any(|r| r.iter().any(|c| !text(Some(c)).is_empty())) {
            return Ok(rows);
        }
    }
    bail!("Skedari s'ka asnjë rresht me të dhëna.")
}

fn read_csv(bytes: &[u8]) -> Grid {
    let s = String::from_utf8_lossy(bytes).replace('\u{feff}', "");
    let first = s.lines().next().unwrap_or("");
    let sep = if first.matches(';').count() >= first.matches(',').count().max(1) {
        ';'
    } else if first.contains('\t') {
        '\t'
    } else {
        ','
    };
    let (mut rows, mut row, mut cell, mut quoted) = (Vec::new(), Vec::new(), String::new(), false);
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '"' if quoted && it.peek() == Some(&'"') => {
                cell.push('"');
                it.next();
            }
            '"' => quoted = !quoted,
            '\r' if !quoted => {}
            c if !quoted && (c == sep || c == '\n') => {
                row.push(Data::String(std::mem::take(&mut cell)));
                if c == '\n' {
                    rows.push(std::mem::take(&mut row));
                }
            }
            c => cell.push(c),
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(Data::String(cell));
        rows.push(row);
    }
    rows
}

pub fn parse(bytes: &[u8], file_name: &str, mapping: Option<&HashMap<String, usize>>) -> anyhow::Result<Parsed> {
    let grid = read_grid(bytes, file_name)?;
    let is_ipacienti = grid
        .iter()
        .take(200)
        .any(|r| norm(&text(r.first())) == "informatat e pacientit");
    let mut p = if is_ipacienti { parse_ipacienti(&grid)? } else { parse_list(&grid, mapping)? };
    // çelësat duhet të jenë unikë
    let mut seen: HashMap<String, usize> = HashMap::new();
    for x in p.patients.iter_mut() {
        let n = seen.entry(x.key.clone()).or_insert(0);
        *n += 1;
        if *n > 1 {
            p.warnings.push(format!("Kodi {} përsëritet në skedar.", x.key));
            x.key = format!("{}#{}", x.key, n);
        }
    }
    if p.patients.is_empty() {
        bail!("Në skedar s'u gjet asnjë pacient.");
    }
    Ok(p)
}

fn header_map(row: &[Data]) -> HashMap<String, usize> {
    let mut m = HashMap::new();
    for (i, c) in row.iter().enumerate() {
        let k = norm(&text(Some(c)));
        let k = k.split(" (").next().unwrap_or("").to_string();
        if !k.is_empty() {
            m.entry(k).or_insert(i);
        }
    }
    m
}

fn parse_ipacienti(grid: &Grid) -> anyhow::Result<Parsed> {
    let mut out: Vec<SrcPatient> = Vec::new();
    let mut warnings = Vec::new();
    let mut ph: HashMap<String, usize> = HashMap::new();
    let mut vh: HashMap<String, usize> = HashMap::new();
    let mut mode = ' ';
    for (ri, row) in grid.iter().enumerate() {
        let a = norm(&text(row.first()));
        let b = norm(&text(row.get(1)));
        if a == "id" && b == "kodi" {
            ph = header_map(row);
            mode = 'P';
            for need in ["emri", "mbiemri"] {
                if !ph.contains_key(need) {
                    bail!("Rreshti {}: mungon kolona \"{need}\".", ri + 1);
                }
            }
            continue;
        }
        if a == "doktori" && b.starts_with("data") {
            vh = header_map(row);
            mode = 'V';
            continue;
        }
        if a == "totali" || a == "informatat e pacientit" || a == "informatat e vizitave" {
            mode = ' ';
            continue;
        }
        if row.iter().all(|c| text(Some(c)).is_empty()) {
            continue;
        }
        let g = |m: &HashMap<String, usize>, k: &str| text(m.get(k).and_then(|i| row.get(*i)));
        let c = |m: &HashMap<String, usize>, k: &str| m.get(k).and_then(|i| row.get(*i)).cloned();
        if mode == 'P' {
            let dob_cell = c(&ph, "datelindja").unwrap_or(Data::Empty);
            let mut p = SrcPatient {
                code: one_line(&g(&ph, "kodi")),
                first: one_line(&g(&ph, "emri")),
                parent: one_line(&g(&ph, "emri i prindit")),
                last: one_line(&g(&ph, "mbiemri")),
                dob: parse_dt(&dob_cell).map(|d| d.date()),
                dob_raw: text(Some(&dob_cell)),
                gender: g(&ph, "gjinia"),
                city: one_line(&g(&ph, "qyteti")),
                address: one_line(&g(&ph, "adresa")),
                allergies: g(&ph, "alergjite"),
                phone: one_line(&g(&ph, "nr. i telefonit")),
                email: one_line(&g(&ph, "email")),
                personal_no: one_line(&g(&ph, "nr. personal")),
                ..Default::default()
            };
            for (k, label) in [
                ("grupi i gjakut", "Grupi i gjakut"),
                ("profesioni", "Profesioni"),
                ("lindje", "Lindje"),
                ("aborte", "Aborte"),
                ("masa trupore ne lindje", "Masa trupore në lindje"),
                ("gjatesia trupore ne lindje", "Gjatësia trupore në lindje"),
                ("perimetri i kokes ne lindje", "Perimetri i kokës në lindje"),
            ] {
                let v = one_line(&g(&ph, k));
                if !v.is_empty() {
                    p.extra.push((label.to_string(), v));
                }
            }
            for (i, k) in ["totali i faturuar", "totali i paguar", "borxhi"].iter().enumerate() {
                match money(c(&ph, k).as_ref()) {
                    Some(v) => p.money[i] = v,
                    None => warnings.push(format!("Rreshti {}: shuma \"{k}\" s'u kuptua.", ri + 1)),
                }
            }
            let id = one_line(&g(&ph, "id"));
            p.key = if p.code.is_empty() { format!("id:{id}") } else { p.code.clone() };
            finish_patient(&mut p, &mut warnings, ri + 1);
            out.push(p);
            mode = ' ';
        } else if mode == 'V' {
            let Some(cur) = out.last_mut() else { continue };
            let mut v = SrcVisit { doctor: one_line(&g(&vh, "doktori")), ..Default::default() };
            let at = c(&vh, "data e vizites").unwrap_or(Data::Empty);
            v.at = parse_dt(&at);
            if v.at.is_none() {
                warnings.push(format!("Rreshti {}: vizita s'ka datë të vlefshme.", ri + 1));
            }
            for (i, k) in ["ankesat", "ekzaminimet", "diagnozat", "terapite", "keshillat", "analizat dhe ekzaminimet", "verejtjet", "kontrollat"].iter().enumerate() {
                v.text[i] = g(&vh, k);
            }
            for (i, k) in ["pesha trupore", "gjatesia trupore", "perimetri i kokes", "temperatura trupore", "oksigjeni ne gjak", "glicemia", "pulsi", "tensioni arterial"].iter().enumerate() {
                v.vital[i] = one_line(&g(&vh, k));
            }
            for (i, k) in ["shuma e vizites", "shuma e paguar", "borxhi"].iter().enumerate() {
                match money(c(&vh, k).as_ref()) {
                    Some(m) => v.money[i] = m,
                    None => warnings.push(format!("Rreshti {}: shuma \"{k}\" s'u kuptua.", ri + 1)),
                }
            }
            cur.visits.push(v);
        }
    }
    for p in &out {
        if p.visits.is_empty() {
            continue;
        }
        for i in 0..3 {
            let s: f64 = p.visits.iter().map(|v| v.money[i]).sum();
            if (s - p.money[i]).abs() > 0.009 {
                warnings.push(format!("Pacienti {}: vizitat s'dalin me totalin e pacientit.", p.key));
                break;
            }
        }
    }
    Ok(Parsed { source: SRC_IPACIENTI, patients: out, columns: vec![], warnings })
}

fn parse_list(grid: &Grid, mapping: Option<&HashMap<String, usize>>) -> anyhow::Result<Parsed> {
    let guess = |h: &str| -> &'static str {
        let h = norm(h);
        LIST_FIELDS.iter().find(|(_, names)| names.contains(&h.as_str())).map(|(f, _)| *f).unwrap_or("")
    };
    let (hi, header) = grid
        .iter()
        .enumerate()
        .take(20)
        .max_by_key(|(i, r)| (r.iter().filter(|c| !guess(&text(Some(c))).is_empty()).count(), usize::MAX - i))
        .ok_or_else(|| anyhow!("Skedari s'ka rreshta."))?;
    let mut columns: Vec<ListColumn> = Vec::new();
    let mut used = HashSet::new();
    for (i, c) in header.iter().enumerate() {
        let h = one_line(&text(Some(c)));
        if h.is_empty() {
            continue;
        }
        let f = guess(&h);
        let f = if !f.is_empty() && used.insert(f) { f } else { "" };
        columns.push(ListColumn { index: i, header: h, field: f.to_string() });
    }
    if let Some(m) = mapping {
        for c in columns.iter_mut() {
            c.field = m.iter().find(|(_, i)| **i == c.index).map(|(f, _)| f.clone()).unwrap_or_default();
        }
    }
    let col: HashMap<String, usize> = columns.iter().filter(|c| !c.field.is_empty()).map(|c| (c.field.clone(), c.index)).collect();
    if !col.contains_key("full_name") && !col.contains_key("first_name") {
        if mapping.is_some() || columns.is_empty() {
            bail!("Zgjidh cila kolonë është emri i pacientit.");
        }
        return Ok(Parsed {
            source: SRC_LIST,
            patients: vec![SrcPatient::default()],
            columns,
            warnings: vec!["Kolona e emrit s'u njoh: zgjidhe më poshtë.".into()],
        });
    }
    let mut out = Vec::new();
    let mut warnings = Vec::new();
    for (ri, row) in grid.iter().enumerate().skip(hi + 1) {
        let g = |k: &str| text(col.get(k).and_then(|i| row.get(*i)));
        let dob_cell = col.get("dob").and_then(|i| row.get(*i)).cloned().unwrap_or(Data::Empty);
        let mut p = SrcPatient {
            code: one_line(&g("code")),
            first: one_line(&g("first_name")),
            parent: one_line(&g("parent_name")),
            last: one_line(&g("last_name")),
            full: one_line(&g("full_name")),
            dob: parse_dt(&dob_cell).map(|d| d.date()),
            dob_raw: text(Some(&dob_cell)),
            gender: g("gender"),
            city: one_line(&g("city")),
            address: one_line(&g("address")),
            allergies: g("allergies"),
            phone: one_line(&g("phone")),
            email: one_line(&g("email")),
            personal_no: one_line(&g("personal_no")),
            ..Default::default()
        };
        for (k, label) in [("blood", "Grupi i gjakut"), ("notes", "Shënime")] {
            let v = g(k);
            if !v.is_empty() {
                p.extra.push((label.into(), v));
            }
        }
        if p.first.is_empty() && p.last.is_empty() && p.full.is_empty() {
            if row.iter().any(|c| !text(Some(c)).is_empty()) {
                warnings.push(format!("Rreshti {} u la jashtë: s'ka emër.", ri + 1));
            }
            continue;
        }
        p.key = if !p.code.is_empty() {
            p.code.clone()
        } else {
            norm(&format!("{} {} {} {}|{}|{}|{}", p.full, p.first, p.parent, p.last, p.dob_raw, p.phone, p.personal_no))
        };
        finish_patient(&mut p, &mut warnings, ri + 1);
        out.push(p);
    }
    Ok(Parsed { source: SRC_LIST, patients: out, columns, warnings })
}

fn finish_patient(p: &mut SrcPatient, warnings: &mut Vec<String>, row: usize) {
    if p.full.is_empty() {
        p.full = one_line(&format!("{} {}", p.first, p.last));
    }
    if p.full.is_empty() {
        p.full = format!("Pa emër {}", p.code).trim().to_string();
        warnings.push(format!("Rreshti {row}: pacienti s'ka emër."));
    }
    let today = chrono::Local::now().date_naive();
    let bad = match p.dob {
        Some(d) => d.year() < 1900 || d > today,
        None => !p.dob_raw.is_empty(),
    };
    if bad {
        warnings.push(format!("Rreshti {row}: datëlindja s'është e vlefshme; ruhet si shënim."));
        p.extra.push(("Datëlindja në burim".into(), p.dob_raw.clone()));
        p.dob = None;
    }
    p.gender = match norm(&p.gender).as_str() {
        "m" | "mashkull" | "male" => "m".into(),
        "f" | "femer" | "femer " | "female" => "f".into(),
        _ => String::new(),
    };
}

// ---------- analiza ----------

fn det_id(parts: &[&str]) -> String {
    let h = Sha256::digest(parts.join("\u{1f}").as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&h[..16]);
    uuid::Builder::from_random_bytes(b).into_uuid().to_string()
}

fn client_det_id(clinic: &str, src: &str, p: &SrcPatient) -> String {
    det_id(&["mjeku-import", clinic, src, "client", &p.key])
}

/// Një id për çdo vizitë: pacienti + data/ora + doktori + radha brenda të njëjtës kohë.
fn visit_det_ids(clinic: &str, src: &str, p: &SrcPatient) -> Vec<String> {
    let mut n: HashMap<String, usize> = HashMap::new();
    p.visits
        .iter()
        .map(|v| {
            let at = v.at.map(|d| d.format("%Y-%m-%dT%H:%M").to_string()).unwrap_or_default();
            let k = format!("{at}|{}", norm(&v.doctor));
            let c = n.entry(k.clone()).or_insert(0);
            *c += 1;
            det_id(&["mjeku-import", clinic, src, "visit", &p.key, &k, &c.to_string()])
        })
        .collect()
}

struct Existing {
    id: String,
    label: String,
}

struct Plan {
    /// id e pacientit në Mjeku nga një import i mëparshëm (aktiv)
    imported_to: Option<String>,
    existing: Option<Existing>,
    same_as: Option<usize>,
    name_repeat: bool,
    new_visits: usize,
}

struct Row {
    id: String,
    name: String,
    parent: String,
    dob: String,
    phone: String,
    code: String,
}

fn dob_text(d: Option<NaiveDate>) -> String {
    d.map(|x| x.format("%Y-%m-%d").to_string()).unwrap_or_default()
}

fn plan(conn: &rusqlite::Connection, clinic: &str, parsed: &Parsed) -> anyhow::Result<Vec<Plan>> {
    let mut st = conn.prepare(
        "SELECT id, name, COALESCE(parent_name,''), COALESCE(dob,''), COALESCE(phone,''), COALESCE(patient_code,'')
         FROM clients WHERE deleted=0",
    )?;
    let rows: Vec<Row> = st
        .query_map([], |r| {
            Ok(Row { id: r.get(0)?, name: r.get(1)?, parent: r.get(2)?, dob: r.get(3)?, phone: r.get(4)?, code: r.get(5)? })
        })?
        .collect::<Result<_, _>>()?;
    let ids: HashSet<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    let mut by_name: HashMap<String, Vec<&Row>> = HashMap::new();
    for r in &rows {
        by_name.entry(norm(&r.name)).or_default().push(r);
    }
    let mut vst = conn.prepare("SELECT client_id FROM visits WHERE id=?1 AND deleted=0")?;
    let mut names: HashMap<String, usize> = HashMap::new();
    for p in &parsed.patients {
        *names.entry(norm(&p.full)).or_insert(0) += 1;
    }
    let mut first_full: HashMap<String, usize> = HashMap::new();
    let mut first_pers: HashMap<String, usize> = HashMap::new();
    let digits = |s: &str| s.chars().filter(|c| c.is_ascii_digit()).collect::<String>();
    let mut out = Vec::new();
    for (i, p) in parsed.patients.iter().enumerate() {
        let n = norm(&p.full);
        let dob = dob_text(p.dob);
        let mut target = None;
        let mut new_visits = 0;
        for vid in visit_det_ids(clinic, parsed.source, p) {
            match vst.query_row(params![vid], |r| r.get::<_, String>(0)).optional()? {
                Some(c) => target = Some(c),
                None => new_visits += 1,
            }
        }
        let own = client_det_id(clinic, parsed.source, p);
        let imported_to = if ids.contains(own.as_str()) { Some(own) } else { target.filter(|c| ids.contains(c.as_str())) };
        let existing = if imported_to.is_some() {
            None
        } else {
            by_name.get(&n).and_then(|v| {
                v.iter()
                    .find(|r| {
                        (!p.code.is_empty() && r.code == p.code)
                            || (!dob.is_empty() && r.dob.get(..10).unwrap_or(&r.dob) == dob)
                            || (digits(&p.phone).len() >= 6 && digits(&r.phone) == digits(&p.phone))
                            || (dob.is_empty() && r.dob.is_empty() && !p.parent.is_empty() && norm(&r.parent) == norm(&p.parent))
                    })
                    .map(|r| Existing {
                        id: r.id.clone(),
                        label: [r.name.as_str(), r.dob.as_str(), r.code.as_str(), r.phone.as_str()]
                            .iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(" · "),
                    })
            })
        };
        let mut same_as = None;
        if !p.personal_no.is_empty() {
            match first_pers.get(&p.personal_no) {
                Some(j) => same_as = Some(*j),
                None => { first_pers.insert(p.personal_no.clone(), i); }
            }
        }
        if !dob.is_empty() {
            let k = format!("{n}|{}|{dob}", norm(&p.parent));
            match first_full.get(&k) {
                Some(j) => same_as = same_as.or(Some(*j)),
                None => { first_full.insert(k, i); }
            }
        }
        // zinxhiri gjithmonë tek i pari
        if let Some(j) = same_as {
            let prev: &Plan = &out[j];
            same_as = prev.same_as.or(Some(j));
        }
        out.push(Plan { imported_to, existing, same_as, name_repeat: names[&n] > 1, new_visits });
    }
    Ok(out)
}

pub fn analyze(db: &Db, clinic: &str, bytes: &[u8], file_name: &str, mapping: Option<&HashMap<String, usize>>) -> anyhow::Result<Preview> {
    let parsed = parse(bytes, file_name, mapping)?;
    let conn = db.conn()?;
    ensure_tables(&conn)?;
    let plans = plan(&conn, clinic, &parsed)?;
    let mut doctors: BTreeMap<String, usize> = BTreeMap::new();
    let (mut first, mut last) = (None::<NaiveDateTime>, None::<NaiveDateTime>);
    let (mut visits, mut empty) = (0, 0);
    for v in parsed.patients.iter().flat_map(|p| &p.visits) {
        visits += 1;
        empty += v.is_empty() as usize;
        *doctors.entry(v.doctor.clone()).or_insert(0) += 1;
        if let Some(d) = v.at {
            first = Some(first.map_or(d, |x| x.min(d)));
            last = Some(last.map_or(d, |x| x.max(d)));
        }
    }
    let mut st = conn.prepare("SELECT id, name FROM doctors WHERE deleted=0")?;
    let docs: Vec<(String, String)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    let sum = |i: usize| (parsed.patients.iter().map(|p| p.money[i]).sum::<f64>() * 100.0).round() / 100.0;
    let fmt = |d: Option<NaiveDateTime>| d.map(|x| x.format("%d.%m.%Y").to_string()).unwrap_or_default();
    // Shumë që dalin shumë jashtë normës: > 20 herë mesatarja e vizitave me shumë.
    let paid_visits: Vec<f64> = parsed.patients.iter().flat_map(|p| &p.visits).map(|v| v.money[0]).filter(|m| *m > 0.0).collect();
    let avg = if paid_visits.is_empty() { 0.0 } else { paid_visits.iter().sum::<f64>() / paid_visits.len() as f64 };
    let patients = parsed
        .patients
        .iter()
        .zip(&plans)
        .map(|(p, pl)| {
            let mut flags = Vec::new();
            let mut f = |c: bool, s: &str| if c { flags.push(s.to_string()) };
            f(pl.name_repeat && pl.same_as.is_none(), "name");
            f(p.dob.is_none(), "no_dob");
            f(p.gender.is_empty(), "no_gender");
            f(p.money[2] > 0.0, "debt");
            f(p.money[2] < 0.0, "overpaid");
            f(p.visits.iter().any(|v| v.is_empty()), "empty_visit");
            f(p.visits.iter().any(|v| v.money[0] > 500.0 && v.money[0] > avg * 20.0), "big_amount");
            let same = pl.same_as.map(|j| &parsed.patients[j]);
            let status = if pl.imported_to.is_some() {
                "imported"
            } else if pl.existing.is_some() || same.is_some() {
                "needs_choice"
            } else {
                "new"
            };
            PatientPreview {
                key: p.key.clone(),
                code: p.code.clone(),
                name: p.full.clone(),
                parent: p.parent.clone(),
                dob: dob_text(p.dob),
                gender: p.gender.clone(),
                visits: p.visits.len(),
                new_visits: pl.new_visits,
                invoiced: p.money[0],
                paid: p.money[1],
                debt: p.money[2],
                status: status.into(),
                flags,
                existing_id: pl.existing.as_ref().map(|e| e.id.clone()).unwrap_or_default(),
                existing_label: pl.existing.as_ref().map(|e| e.label.clone()).unwrap_or_default(),
                same_as_key: same.map(|s| s.key.clone()).unwrap_or_default(),
                same_as_label: same.map(|s| format!("{} ({})", s.full, s.code)).unwrap_or_default(),
            }
        })
        .collect();
    Ok(Preview {
        source: parsed.source.into(),
        patients,
        visits,
        empty_visits: empty,
        first_date: fmt(first),
        last_date: fmt(last),
        invoiced: sum(0),
        paid: sum(1),
        debt: sum(2),
        doctors: doctors
            .into_iter()
            .map(|(name, visits)| DoctorChoice {
                suggested_id: docs.iter().find(|(_, n)| norm(n) == norm(&name)).map(|(id, _)| id.clone()).unwrap_or_default(),
                name,
                visits,
            })
            .collect(),
        columns: parsed.columns,
        warnings: parsed.warnings,
    })
}

// ---------- importi ----------

fn ensure_tables(conn: &rusqlite::Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS migration_batches (
           id TEXT PRIMARY KEY, source TEXT NOT NULL, file_name TEXT NOT NULL, file_sha256 TEXT NOT NULL,
           created_at TEXT NOT NULL, undone_at TEXT, backup_file TEXT);
         CREATE TABLE IF NOT EXISTS migration_rows (
           batch_id TEXT NOT NULL, seq INTEGER NOT NULL, kind TEXT NOT NULL, row_id TEXT NOT NULL,
           updated_at TEXT NOT NULL, before_value TEXT, after_value TEXT,
           PRIMARY KEY (batch_id, seq));
         CREATE INDEX IF NOT EXISTS idx_migration_rows_row ON migration_rows(row_id);",
    )?;
    Ok(())
}

fn opt(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

fn src_label(src: &str) -> &'static str {
    if src == SRC_IPACIENTI { "iPacienti" } else { "lista e importuar" }
}

fn client_notes(p: &SrcPatient, src: &str, money_notes: bool) -> String {
    let mut l = vec![format!("Nga {}{}", src_label(src), if p.code.is_empty() { String::new() } else { format!(" · kodi {}", p.code) })];
    if !p.personal_no.is_empty() {
        l.push(format!("Nr. personal: {}", p.personal_no));
    }
    for (k, v) in &p.extra {
        l.push(format!("{k}: {v}"));
    }
    if money_notes && src == SRC_IPACIENTI && p.money.iter().any(|m| m.abs() > 0.004) {
        l.push(format!("Gjendja e vjetër: faturuar {:.2} €, paguar {:.2} €, borxhi {:.2} €", p.money[0], p.money[1], p.money[2]));
        for v in &p.visits {
            if v.money.iter().any(|m| m.abs() > 0.004) {
                l.push(format!(
                    "  {}: {:.2} €, paguar {:.2} €, borxhi {:.2} €",
                    v.at.map(|d| d.format("%d.%m.%Y").to_string()).unwrap_or_else(|| "pa datë".into()),
                    v.money[0], v.money[1], v.money[2]
                ));
            }
        }
    }
    l.join("\n")
}

/// Numri i pastër i matjes, vetëm kur është brenda kufijve dhe njësia është ajo e pritura.
fn vital(raw: &str, units: &[&str], min: f64, max: f64) -> Option<String> {
    let t = raw.trim().to_lowercase().replace(',', ".");
    let cut = t.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(t.len());
    let (n, u) = t.split_at(cut);
    let u = u.trim();
    if !u.is_empty() && !units.contains(&u) {
        return None;
    }
    let f: f64 = n.parse().ok()?;
    (min..=max).contains(&f).then(|| n.to_string())
}

fn build_visit(id: String, client_id: &str, doctor_id: Option<String>, v: &SrcVisit, now: &str) -> Visit {
    let mut extra: Vec<String> = Vec::new();
    let mut vt = |i: usize, label: &str, units: &[&str], min: f64, max: f64| -> Option<String> {
        let raw = &v.vital[i];
        if raw.is_empty() {
            return None;
        }
        let r = vital(raw, units, min, max);
        if r.is_none() {
            extra.push(format!("{label}: {raw}"));
        }
        r
    };
    let weight = vt(0, "Pesha", &["kg"], 0.5, 350.0);
    let height = vt(1, "Gjatësia", &["cm"], 20.0, 250.0);
    let head = vt(2, "Perimetri i kokës", &["cm"], 15.0, 80.0);
    let temp = vt(3, "Temperatura", &["c", "°c"], 30.0, 45.0);
    let oxy = vt(4, "Oksigjeni", &["%"], 40.0, 100.0);
    let pulse = vt(6, "Pulsi", &["bpm"], 20.0, 300.0);
    // Glicemia pa njësi mund të jetë mmol/L ose mg/dL: ruhet fjalë për fjalë.
    let gly = None;
    if !v.vital[5].is_empty() {
        extra.push(format!("Glicemia: {}", v.vital[5]));
    }
    let (mut sys, mut dia) = (None, None);
    if !v.vital[7].is_empty() {
        let t = v.vital[7].to_lowercase().replace("mmhg", "");
        let parts: Vec<f64> = t.split(['/', '-']).filter_map(|x| x.trim().parse().ok()).collect();
        if parts.len() == 2 && t.split(['/', '-']).count() == 2 && parts[0] > parts[1] && (50.0..=300.0).contains(&parts[0]) && parts[1] >= 20.0 {
            sys = Some(format!("{}", parts[0]));
            dia = Some(format!("{}", parts[1]));
        } else {
            extra.push(format!("Tensioni: {}", v.vital[7]));
        }
    }
    let mut notes = Vec::new();
    if doctor_id.is_none() && !v.doctor.is_empty() {
        notes.push(format!("Mjeku në programin e vjetër: {}", v.doctor));
    }
    if v.is_empty() {
        notes.push("Vizitë pa shënime mjekësore në programin e vjetër".to_string());
    }
    let unit = |o: &Option<String>, u: &str| o.as_ref().map(|_| u.to_string());
    Visit {
        id,
        client_id: client_id.to_string(),
        doctor_id,
        date: v.at.map(|d| d.format("%Y-%m-%d").to_string()),
        visit_time: v.at.filter(|d| d.hour() + d.minute() > 0).map(|d| d.format("%H:%M").to_string()),
        status: "final".into(),
        notes: opt(&notes.join("\n")),
        body_weight_unit: unit(&weight, "kg"),
        body_weight: weight,
        body_height_unit: unit(&height, "cm"),
        body_height: height,
        head_circumference_unit: unit(&head, "cm"),
        head_circumference: head,
        body_temperature_unit: unit(&temp, "°C"),
        body_temperature: temp,
        blood_oxygen_unit: unit(&oxy, "%"),
        blood_oxygen: oxy,
        glycemia: gly,
        glycemia_unit: None,
        pulse_unit: unit(&pulse, "bpm"),
        pulse,
        bmi: None,
        blood_pressure_unit: unit(&sys, "mmHg"),
        blood_pressure_systolic: sys,
        blood_pressure_diastolic: dia,
        complaints: opt(&v.text[0]),
        examinations: opt(&v.text[1]),
        diagnosis: opt(&v.text[2]),
        therapies: opt(&v.text[3]),
        advice: opt(&v.text[4]),
        analyses: opt(&v.text[5]),
        remarks: opt(&v.text[6]),
        controls: opt(&v.text[7]),
        additional_notes: opt(&extra.join("\n")),
        specialty_report: None,
        created_at: now.into(),
        updated_at: now.into(),
        deleted: 0,
    }
}

fn upsert_json(tx: &rusqlite::Transaction<'_>, table: &str, row: &Value) -> anyhow::Result<()> {
    let obj = row.as_object().ok_or_else(|| anyhow!("rresht i pavlefshëm"))?;
    let cols: Vec<&str> = obj.keys().map(|s| s.as_str()).collect();
    let marks: Vec<String> = (1..=cols.len()).map(|i| format!("?{i}")).collect();
    let sets: Vec<String> = cols.iter().filter(|c| **c != "id").map(|c| format!("{c}=excluded.{c}")).collect();
    let sql = format!(
        "INSERT INTO {table} ({}) VALUES ({}) ON CONFLICT(id) DO UPDATE SET {}",
        cols.join(","), marks.join(","), sets.join(",")
    );
    let vals: Vec<rusqlite::types::Value> = obj
        .values()
        .map(|v| match v {
            Value::Null => rusqlite::types::Value::Null,
            Value::Number(n) if n.is_i64() => n.as_i64().unwrap_or(0).into(),
            Value::Number(n) => n.as_f64().unwrap_or(0.0).into(),
            Value::String(s) => s.clone().into(),
            other => other.to_string().into(),
        })
        .collect();
    tx.prepare_cached(&sql)?.execute(rusqlite::params_from_iter(vals))?;
    Ok(())
}

/// None = s'ekziston; Some(true) = e fshirë nga kthimi i importit (mund të rikthehet); Some(false) = mos e prek.
fn row_state(tx: &rusqlite::Transaction<'_>, table: &str, id: &str) -> anyhow::Result<Option<bool>> {
    let del: Option<i64> = tx
        .query_row(&format!("SELECT COALESCE(deleted,0) FROM {table} WHERE id=?1"), params![id], |r| r.get(0))
        .optional()?;
    let Some(del) = del else { return Ok(None) };
    if del == 0 {
        return Ok(Some(false));
    }
    let undone: Option<Option<String>> = tx
        .query_row(
            "SELECT b.undone_at FROM migration_rows r JOIN migration_batches b ON b.id=r.batch_id
             WHERE r.row_id=?1 ORDER BY b.created_at DESC LIMIT 1",
            params![id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(Some(matches!(undone, Some(Some(_)))))
}

pub fn import(db: &Db, clinic: &str, bytes: &[u8], file_name: &str, o: &ImportOptions) -> anyhow::Result<ImportResult> {
    let parsed = parse(bytes, file_name, o.mapping.as_ref())?;
    if parsed.patients.iter().any(|p| p.key.is_empty()) {
        bail!("Zgjidh cila kolonë është emri i pacientit.");
    }
    let db_path = db.db_path().to_path_buf();
    let mut conn = db.conn()?;
    ensure_tables(&conn)?;
    let plans = plan(&conn, clinic, &parsed)?;
    let open = parsed.patients.iter().zip(&plans).filter(|(p, pl)| {
        pl.imported_to.is_none()
            && (pl.existing.is_some() || pl.same_as.is_some())
            && !matches!(o.decisions.get(&p.key).map(|s| s.as_str()), Some("new" | "skip" | "existing" | "same"))
    }).count();
    if open > 0 {
        bail!("{open} pacientë presin vendimin tënd para importit.");
    }
    for d in o.doctors.values().filter(|d| !d.is_empty()) {
        let ok: i64 = conn.query_row("SELECT COUNT(1) FROM doctors WHERE id=?1 AND deleted=0", params![d], |r| r.get(0))?;
        if ok == 0 {
            bail!("Mjeku i zgjedhur nuk ekziston më.");
        }
    }

    let now = now_iso();
    let batch = uuid::Uuid::new_v4().to_string();
    let mut res = ImportResult { batch_id: batch.clone(), ..Default::default() };
    // Kopja rezervë para çdo shkrimi.
    if !db_path.as_os_str().is_empty() {
        let dir = db_path.parent().ok_or_else(|| anyhow!("dosja e të dhënave s'u gjet"))?.join("backups");
        std::fs::create_dir_all(&dir).context("krijo dosjen e kopjeve")?;
        let file = dir.join(format!("para-importit-{}.db", chrono::Local::now().format("%Y%m%d-%H%M%S")));
        conn.execute("VACUUM INTO ?1", params![file.to_string_lossy()]).context("kopja rezervë dështoi; importi s'u nis")?;
        res.backup_file = file.to_string_lossy().to_string();
    }

    let tx = conn.transaction()?;
    let mut seq = 0i64;
    tx.execute(
        "INSERT INTO migration_batches (id, source, file_name, file_sha256, created_at, backup_file) VALUES (?1,?2,?3,?4,?5,?6)",
        params![batch, parsed.source, file_name, hex::encode(Sha256::digest(bytes)), now, res.backup_file],
    )?;
    let mut log = |tx: &rusqlite::Transaction<'_>, kind: &str, id: &str, before: Option<&str>, after: Option<&str>| -> anyhow::Result<()> {
        seq += 1;
        tx.execute(
            "INSERT INTO migration_rows (batch_id, seq, kind, row_id, updated_at, before_value, after_value) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![batch, seq, kind, id, now, before, after],
        )?;
        Ok(())
    };
    // Vendi ku përfundoi secili pacient (për "bashko me të parin").
    let mut landed: Vec<Option<String>> = Vec::with_capacity(parsed.patients.len());
    for (p, pl) in parsed.patients.iter().zip(&plans) {
        let choice = o.decisions.get(&p.key).map(|s| s.as_str()).unwrap_or("new");
        if choice == "skip" && pl.imported_to.is_none() {
            res.patients_skipped += 1;
            res.visits_skipped += p.visits.len();
            landed.push(None);
            continue;
        }
        let target: Option<String> = if let Some(id) = &pl.imported_to {
            Some(id.clone())
        } else {
            match choice {
                "existing" => Some(pl.existing.as_ref().map(|e| e.id.clone()).ok_or_else(|| anyhow!("Pacienti {} s'ka pacient ekzistues.", p.full))?),
                "same" => {
                    let j = pl.same_as.ok_or_else(|| anyhow!("Pacienti {} s'ka me kë bashkohet.", p.full))?;
                    Some(landed[j].clone().ok_or_else(|| anyhow!("Pacienti {} do të bashkohej me një që është lënë jashtë.", p.full))?)
                }
                _ => None,
            }
        };
        let client_id = match target {
            Some(id) => {
                if pl.imported_to.is_none() {
                    // Bashkim: shënimet shtohen, asgjë tjetër e pacientit ekzistues nuk ndryshon.
                    let before: String = tx.query_row("SELECT COALESCE(notes,'') FROM clients WHERE id=?1", params![id], |r| r.get(0))?;
                    let after = [before.as_str(), &client_notes(p, parsed.source, o.money_notes)].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("\n\n");
                    tx.execute("UPDATE clients SET notes=?2, updated_at=?3 WHERE id=?1", params![id, after, now])?;
                    queue_client(&tx, &id, &now)?;
                    // pacienti mund të jetë krijuar nga ky import: shënimi i tij numërohet si i yni
                    log(&tx, "client_note", &id, Some(&before), Some(&after))?;
                }
                res.patients_existing += 1;
                id
            }
            None => {
                let id = client_det_id(clinic, parsed.source, p);
                if row_state(&tx, "clients", &id)? == Some(false) {
                    // e fshirë nga klinika pas importit: mos e ringjall
                    res.patients_skipped += 1;
                    res.visits_skipped += p.visits.len();
                    landed.push(None);
                    continue;
                }
                let c = Client {
                    id: id.clone(),
                    name: p.full.clone(),
                    phone: opt(&p.phone),
                    email: opt(&p.email),
                    notes: opt(&client_notes(p, parsed.source, o.money_notes)),
                    first_name: opt(&p.first),
                    last_name: opt(&p.last),
                    parent_name: opt(&p.parent),
                    dob: opt(&dob_text(p.dob)),
                    gender: opt(&p.gender),
                    city: opt(&p.city),
                    address: opt(&p.address),
                    allergies: opt(&p.allergies),
                    weight_kg: None,
                    height_cm: None,
                    patient_code: opt(&p.code),
                    created_at: now.clone(),
                    updated_at: now.clone(),
                    deleted: 0,
                };
                let v = serde_json::to_value(&c)?;
                upsert_json(&tx, "clients", &v)?;
                Db::queue_replace_pending_tx(&tx, "clients", &id, "upsert", &v.to_string(), &now)?;
                log(&tx, "client", &id, None, None)?;
                res.patients_added += 1;
                id
            }
        };
        landed.push(Some(client_id.clone()));
        for (v, vid) in p.visits.iter().zip(visit_det_ids(clinic, parsed.source, p)) {
            match row_state(&tx, "visits", &vid)? {
                Some(false) => {
                    res.visits_existing += 1;
                    continue;
                }
                _ => {}
            }
            if v.is_empty() && !o.empty_visits {
                res.visits_skipped += 1;
                continue;
            }
            let doc = o.doctors.get(&v.doctor).and_then(|d| opt(d));
            let row = serde_json::to_value(build_visit(vid.clone(), &client_id, doc, v, &now))?;
            upsert_json(&tx, "visits", &row)?;
            Db::queue_replace_pending_tx(&tx, "visits", &vid, "upsert", &row.to_string(), &now)?;
            log(&tx, "visit", &vid, None, None)?;
            res.visits_added += 1;
        }
    }
    // Kontroll para ruajtjes: numrat duhet të dalin saktë.
    let total_v: usize = parsed.patients.iter().map(|p| p.visits.len()).sum();
    if res.patients_added + res.patients_existing + res.patients_skipped != parsed.patients.len()
        || res.visits_added + res.visits_existing + res.visits_skipped != total_v
    {
        bail!("Kontrolli i numrave dështoi; asgjë s'u ruajt.");
    }
    tx.commit()?;
    Ok(res)
}

fn queue_client(tx: &rusqlite::Transaction<'_>, id: &str, now: &str) -> anyhow::Result<()> {
    let c = tx.query_row(
        "SELECT id, name, phone, email, notes, first_name, last_name, parent_name, dob, gender, city, address, allergies,
                weight_kg, height_cm, patient_code, created_at, updated_at, deleted FROM clients WHERE id=?1",
        params![id],
        |r| {
            Ok(Client {
                id: r.get(0)?, name: r.get(1)?, phone: r.get(2)?, email: r.get(3)?, notes: r.get(4)?,
                first_name: r.get(5)?, last_name: r.get(6)?, parent_name: r.get(7)?, dob: r.get(8)?, gender: r.get(9)?,
                city: r.get(10)?, address: r.get(11)?, allergies: r.get(12)?, weight_kg: r.get(13)?, height_cm: r.get(14)?,
                patient_code: r.get(15)?, created_at: r.get(16)?, updated_at: r.get(17)?, deleted: r.get(18)?,
            })
        },
    )?;
    Db::queue_replace_pending_tx(tx, "clients", id, "upsert", &serde_json::to_string(&c)?, now)
}

// ---------- historiku dhe kthimi ----------

pub fn batches(db: &Db) -> anyhow::Result<Vec<BatchInfo>> {
    let conn = db.conn()?;
    ensure_tables(&conn)?;
    let mut st = conn.prepare(
        "SELECT b.id, b.source, b.file_name, b.created_at, COALESCE(b.undone_at,''),
                (SELECT COUNT(1) FROM migration_rows r WHERE r.batch_id=b.id AND r.kind='client'),
                (SELECT COUNT(1) FROM migration_rows r WHERE r.batch_id=b.id AND r.kind='visit')
         FROM migration_batches b ORDER BY b.created_at DESC LIMIT 50",
    )?;
    let v = st
        .query_map([], |r| {
            Ok(BatchInfo { id: r.get(0)?, source: r.get(1)?, file_name: r.get(2)?, created_at: r.get(3)?, undone_at: r.get(4)?, patients: r.get(5)?, visits: r.get(6)? })
        })?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

/// A e përdor ndonjë tabelë tjetër këtë pacient/vizitë?
fn referenced(conn: &rusqlite::Connection, cols: &[&str], id: &str, refs: &[(String, String, bool)]) -> anyhow::Result<bool> {
    for (table, col, has_del) in refs.iter().filter(|(_, c, _)| cols.contains(&c.as_str())) {
        let sql = format!("SELECT COUNT(1) FROM \"{table}\" WHERE {col}=?1{}", if *has_del { " AND COALESCE(deleted,0)=0" } else { "" });
        let n: i64 = conn.query_row(&sql, params![id], |r| r.get(0))?;
        if n > 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn undo(db: &Db, batch: &str) -> anyhow::Result<UndoResult> {
    let (rows, refs) = {
        let conn = db.conn()?;
        ensure_tables(&conn)?;
        let state: Option<Option<String>> = conn
            .query_row("SELECT undone_at FROM migration_batches WHERE id=?1", params![batch], |r| r.get(0))
            .optional()?;
        match state {
            None => bail!("Importi s'u gjet."),
            Some(Some(_)) => bail!("Ky import është kthyer më parë."),
            _ => {}
        }
        let mut st = conn.prepare("SELECT kind, row_id, updated_at, COALESCE(before_value,''), COALESCE(after_value,'') FROM migration_rows WHERE batch_id=?1 ORDER BY seq DESC")?;
        let rows: Vec<(String, String, String, String, String)> = st
            .query_map(params![batch], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<Result<_, _>>()?;
        let mut st = conn.prepare(
            "SELECT m.name, p.name, (SELECT COUNT(1) FROM pragma_table_info(m.name) d WHERE d.name='deleted')
             FROM sqlite_master m JOIN pragma_table_info(m.name) p
             WHERE m.type='table' AND p.name IN ('client_id','patient_id','visit_id')",
        )?;
        let refs: Vec<(String, String, bool)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? > 0)))?
            .collect::<Result<_, _>>()?;
        (rows, refs)
    };
    let mut res = UndoResult::default();
    let unchanged = |table: &str, id: &str, upd: &str| -> anyhow::Result<Option<bool>> {
        let conn = db.conn()?;
        let r: Option<(String, i64)> = conn
            .query_row(&format!("SELECT COALESCE(updated_at,''), COALESCE(deleted,0) FROM {table} WHERE id=?1"), params![id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        Ok(match r {
            None | Some((_, 1)) => None,
            Some((u, _)) => Some(u == upd),
        })
    };
    // seq zbritës: vizitat e një pacienti dalin para pacientit; shënimet e shtuara kthehen sipas radhës.
    for (kind, id, upd, before, after) in rows {
        match kind.as_str() {
            "visit" => match unchanged("visits", &id, &upd)? {
                Some(true) if !referenced(&*db.conn()?, &["visit_id"], &id, &refs)? => {
                    db.visits_delete(&id)?;
                    res.visits_removed += 1;
                }
                None => {}
                _ => res.kept += 1,
            },
            "client_note" => {
                let mut conn = db.conn()?;
                let cur: Option<(String, String)> = conn
                    .query_row("SELECT COALESCE(notes,''), COALESCE(updated_at,'') FROM clients WHERE id=?1 AND deleted=0", params![id], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;
                match cur {
                    Some((n, u)) if n == after => {
                        // i paprekur që nga importi → mbaje vulën, që edhe vetë pacienti i importuar të mund të kthehet
                        let stamp = if u == upd { upd.clone() } else { now_iso() };
                        let tx = conn.transaction()?;
                        tx.execute("UPDATE clients SET notes=?2, updated_at=?3 WHERE id=?1", params![id, before, stamp])?;
                        // te cloud-i shkon me kohë të re (ndryshe cloud-i e quan të vjetër)
                        let fresh = now_iso();
                        if !is_own_client(&tx, batch, &id)? {
                            tx.execute("UPDATE clients SET updated_at=?2 WHERE id=?1", params![id, fresh])?;
                        }
                        queue_client(&tx, &id, &fresh)?;
                        tx.commit()?;
                    }
                    Some(_) => res.kept += 1,
                    None => {}
                }
            }
            _ => match unchanged("clients", &id, &upd)? {
                Some(true) if !referenced(&*db.conn()?, &["client_id", "patient_id"], &id, &refs)? => {
                    db.clients_delete(&id)?;
                    res.patients_removed += 1;
                }
                None => {}
                _ => res.kept += 1,
            },
        }
    }
    db.conn()?.execute("UPDATE migration_batches SET undone_at=?2 WHERE id=?1", params![batch, now_iso()])?;
    Ok(res)
}

fn is_own_client(tx: &rusqlite::Transaction<'_>, batch: &str, id: &str) -> anyhow::Result<bool> {
    let n: i64 = tx.query_row("SELECT COUNT(1) FROM migration_rows WHERE batch_id=?1 AND kind='client' AND row_id=?2", params![batch, id], |r| r.get(0))?;
    Ok(n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "Kodi;Emri;Emri i prindit;Mbiemri;Datëlindja;Gjinia;Nr. i telefonit;Nr. personal\n\
A1;Arben;Ilir;Prova;01.02.1980;M;044111222;\nA2;Arben;Ilir;Prova;01.02.1980;M;;\nA3;Besa;;Prova;31.12.2999;F;;123\n;;;;;;;\n";

    fn opts(d: &[(&str, &str)]) -> ImportOptions {
        ImportOptions { money_notes: true, empty_visits: true, decisions: d.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(), ..Default::default() }
    }

    fn count(db: &Db, t: &str) -> i64 {
        db.conn().unwrap().query_row(&format!("SELECT COUNT(1) FROM {t} WHERE deleted=0"), [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn list_requires_choice_imports_once_and_undoes() {
        let db = Db::new_in_memory().unwrap();
        let b = LIST.as_bytes();
        let p = analyze(&db, "K", b, "l.csv", None).unwrap();
        assert_eq!(p.patients.len(), 3);
        assert_eq!(p.patients[1].status, "needs_choice");
        assert_eq!(p.patients[2].dob, "");
        assert!(import(&db, "K", b, "l.csv", &opts(&[])).is_err());
        assert_eq!(count(&db, "clients"), 0);
        let r = import(&db, "K", b, "l.csv", &opts(&[("A2", "same")])).unwrap();
        assert_eq!((r.patients_added, r.patients_existing), (2, 1));
        assert_eq!(count(&db, "clients"), 2);
        let u = undo(&db, &r.batch_id).unwrap();
        assert_eq!((u.patients_removed, u.kept), (2, 0));
        assert!(undo(&db, &r.batch_id).is_err());
        let r = import(&db, "K", b, "l.csv", &opts(&[("A2", "new")])).unwrap();
        assert_eq!(r.patients_added, 3);
        let again = import(&db, "K", b, "l.csv", &opts(&[])).unwrap();
        assert_eq!((again.patients_added, again.patients_existing), (0, 3));
        assert_eq!(count(&db, "clients"), 3);
        // pacienti i ndryshuar ose me vizitë mbetet
        db.conn().unwrap().execute("UPDATE clients SET phone='1', updated_at='x' WHERE patient_code='A1'", []).unwrap();
        let u = undo(&db, &r.batch_id).unwrap();
        assert_eq!((u.patients_removed, u.kept), (2, 1));
        // i fshirë nga klinika s'ringjallet
        for t in ["sales", "payments", "cash_ledger"] {
            assert_eq!(count(&db, t), 0);
        }
    }

    #[test]
    fn vitals_never_guess_units() {
        let v = SrcVisit { vital: ["72 kg".into(), "".into(), "".into(), "".into(), "98%".into(), "5.6".into(), "400".into(), "120/80".into()], ..Default::default() };
        let x = build_visit("i".into(), "c", None, &v, "n");
        assert_eq!(x.body_weight.as_deref(), Some("72"));
        assert_eq!(x.blood_oxygen.as_deref(), Some("98"));
        assert_eq!(x.glycemia, None);
        assert_eq!(x.pulse, None);
        assert_eq!(x.blood_pressure_diastolic.as_deref(), Some("80"));
        assert!(x.additional_notes.unwrap().contains("Glicemia: 5.6"));
    }

    /// Prova me skedarin e vërtetë (vetëm lokalisht): MJEKU_IPACIENTI_FILE=… cargo test real_ipacienti -- --nocapture
    #[test]
    fn real_ipacienti() {
        let Ok(path) = std::env::var("MJEKU_IPACIENTI_FILE") else { return };
        let b = std::fs::read(path).unwrap();
        let db = Db::new_in_memory().unwrap();
        let p = analyze(&db, "K", &b, "x.xlsx", None).unwrap();
        let need: Vec<_> = p.patients.iter().filter(|x| x.status == "needs_choice").collect();
        println!("pac {} viz {} bosh {} {}-{} fat {} pag {} borxh {} doktore {:?} vendime {} paralajm {} shuma_madhe {}", p.patients.len(), p.visits, p.empty_visits, p.first_date, p.last_date, p.invoiced, p.paid, p.debt, p.doctors.iter().map(|d| d.visits).collect::<Vec<_>>(), need.len(), p.warnings.len(), p.patients.iter().filter(|x| x.flags.contains(&"big_amount".to_string())).count());
        for w in p.warnings.iter().take(5) { println!("  ! {w}"); }
        let d: Vec<(&str, &str)> = need.iter().map(|x| (x.key.as_str(), "new")).collect();
        let t = std::time::Instant::now();
        let r = import(&db, "K", &b, "x.xlsx", &opts(&d)).unwrap();
        println!("{r:?} {:?}", t.elapsed());
        assert_eq!((count(&db, "clients"), count(&db, "visits")), (950, 1098));
        for t in ["sales", "payments", "cash_ledger", "visit_items"] { assert_eq!(count(&db, t), 0); }
        let vis = db.conn().unwrap().query_row("SELECT SUM(date IS NULL), SUM(visit_time IS NULL), SUM(notes LIKE '%€%') FROM visits", [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<i64>>(2)?))).unwrap();
        println!("pa date/ore/para ne shenim vizite {vis:?}");
        let again = import(&db, "K", &b, "x.xlsx", &opts(&[])).unwrap();
        assert_eq!((again.patients_added, again.visits_added, again.visits_existing), (0, 0, 1098));
        let u = undo(&db, &r.batch_id).unwrap();
        println!("{u:?}");
        assert_eq!((count(&db, "clients"), count(&db, "visits")), (0, 0));
    }
}
