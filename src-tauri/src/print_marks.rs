//! 2026-12-03 (pronari): vula e klinikës, nënshkrimi i mjekut dhe kodi i mjekut në raport dhe recetë.
//! Ruhen vetëm në këtë pajisje.

use crate::db::Db;
use crate::util::now_iso;
use anyhow::{bail, Context};
use printpdf::image_crate::{self, imageops, Rgb, RgbImage};
use rusqlite::{params, Connection, OptionalExtension};
use std::io::Cursor;
use std::path::Path;

pub const KEY_STAMP: &str = "clinic_stamp_path";
/// 2026-12-03 (pronari): cili mjek është vetë pronari; bosh = pronari s'është mjek.
pub const KEY_OWNER_DOCTOR: &str = "owner_doctor_id";
pub const KEY_SIGNATURE: &str = "print_signature"; // "" / "always" = del gjithmonë | "own" = kur printon vetë mjeku | "off" = s'lejohet
/// 2026-12-03 (pronari): admini vendos a del vula vetë. "" = po | "off" = jo.
pub const KEY_PRINT_STAMP: &str = "print_stamp";

pub fn ensure_table(conn: &Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS doctor_print (
           doctor_id TEXT PRIMARY KEY, code TEXT NOT NULL DEFAULT '', signature BLOB, updated_at TEXT NOT NULL);",
    )?;
    // 2026-12-03 (pronari): vula e mjekut ose e kombinuar; zë vendin e vulës së klinikës.
    let has = conn.prepare("SELECT stamp FROM doctor_print LIMIT 0").is_ok();
    if !has {
        conn.execute("ALTER TABLE doctor_print ADD COLUMN stamp BLOB", [])?;
    }
    Ok(())
}

pub fn check_png(bytes: &[u8]) -> anyhow::Result<()> {
    if bytes.len() > 3_000_000 {
        bail!("Fotoja është shumë e madhe.");
    }
    let (w, h) = image_crate::io::Reader::with_format(Cursor::new(bytes), image_crate::ImageFormat::Png)
        .into_dimensions()
        .context("Fotoja nuk u lexua. Duhet PNG.")?;
    if w == 0 || h == 0 || w > 3000 || h > 3000 {
        bail!("Fotoja duhet të jetë më së shumti 3000 x 3000.");
    }
    image_crate::load_from_memory_with_format(bytes, image_crate::ImageFormat::Png).context("Fotoja nuk u lexua. Duhet PNG.")?;
    Ok(())
}

/// (kodi, nënshkrimi, vula) të mjekut.
pub fn get(db: &Db, doctor_id: &str) -> anyhow::Result<(String, Option<Vec<u8>>, Option<Vec<u8>>)> {
    Ok(db
        .conn()?
        .query_row("SELECT code, signature, stamp FROM doctor_print WHERE doctor_id=?1", params![doctor_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?
        .unwrap_or_default())
}

/// None = mos e ndrysho; kod, nënshkrim ose vulë bosh = hiqe.
pub fn set(db: &Db, doctor_id: &str, code: Option<&str>, signature: Option<&[u8]>, stamp: Option<&[u8]>) -> anyhow::Result<()> {
    if db.doctors_get(doctor_id)?.filter(|d| d.deleted == 0).is_none() {
        bail!("Mjeku nuk u gjet.");
    }
    let (old_code, old_sig, old_stamp) = get(db, doctor_id)?;
    let code = code.map(|c| c.trim().to_string()).unwrap_or(old_code);
    if code.chars().count() > 30 {
        bail!("Kodi i mjekut është shumë i gjatë (më së shumti 30 shenja).");
    }
    let pick = |new: Option<&[u8]>, old: Option<Vec<u8>>| -> anyhow::Result<Option<Vec<u8>>> {
        match new {
            None => Ok(old),
            Some(b) if b.is_empty() => Ok(None),
            Some(b) => {
                check_png(b)?;
                Ok(Some(b.to_vec()))
            }
        }
    };
    let sig = pick(signature, old_sig)?;
    let stamp = pick(stamp, old_stamp)?;
    db.conn()?.execute(
        "INSERT INTO doctor_print (doctor_id,code,signature,updated_at,stamp) VALUES (?1,?2,?3,?4,?5)
         ON CONFLICT(doctor_id) DO UPDATE SET code=excluded.code, signature=excluded.signature, stamp=excluded.stamp, updated_at=excluded.updated_at",
        params![doctor_id, code, sig, now_iso(), stamp],
    )?;
    Ok(())
}

/// Kodi dhe fotoja (vula + nënshkrimi) për një dokument. `own` = e printon vetë mjeku i dokumentit.
/// A e printon dokumentin vetë mjeku i vizitës (edhe kur mjeku është pronari).
pub fn is_own(db: &Db, session: &crate::auth::SessionKind, doctor_id: Option<&str>) -> bool {
    use crate::auth::{SessionKind, UserRole};
    let Some(doctor_id) = doctor_id.map(str::trim).filter(|x| !x.is_empty()) else { return false };
    match session {
        SessionKind::Doctor { doctor_id: me, .. } => me.trim() == doctor_id,
        SessionKind::User { role: UserRole::Owner } => {
            db.setting_get(KEY_OWNER_DOCTOR).ok().flatten().is_some_and(|me| me.trim() == doctor_id)
        }
        _ => false,
    }
}

pub fn for_document(db: &Db, data_dir: &Path, doctor_id: Option<&str>, own: bool) -> (Option<String>, Option<Vec<u8>>) {
    let setting = |k: &str| db.setting_get(k).ok().flatten().unwrap_or_default().trim().to_string();
    // Emri i skedarit është fiks: cilësimi vetëm tregon se vula është vendosur.
    let stamp = (!setting(KEY_STAMP).is_empty())
        .then(|| std::fs::read(data_dir.join("assets").join("clinic_stamp.png")).ok())
        .flatten();
    let doctor_id = doctor_id.map(str::trim).filter(|x| !x.is_empty());
    let (mut code, mut sig, own_stamp) = doctor_id.and_then(|d| get(db, d).ok()).unwrap_or_default();
    if code.is_empty() {
        code = doctor_id
            .and_then(|d| db.doctors_get(d).ok().flatten())
            .and_then(|d| d.code)
            .unwrap_or_default()
            .trim()
            .to_string();
    }
    let allowed = match setting(KEY_SIGNATURE).as_str() {
        "off" => false,
        "own" => own,
        _ => true,
    };
    let stamp = if setting(KEY_PRINT_STAMP) == "off" { None } else { own_stamp.or(stamp) };
    if !allowed {
        sig = None;
    }
    ((!code.is_empty()).then_some(code), compose(stamp.as_deref(), sig.as_deref()))
}

/// Vula majtas dhe nënshkrimi djathtas, pak mbi njëra-tjetrën. Shumëzimi e bën të bardhën të tejdukshme.
fn compose(stamp: Option<&[u8]>, signature: Option<&[u8]>) -> Option<Vec<u8>> {
    let mut canvas = RgbImage::from_pixel(1400, 520, Rgb([255, 255, 255]));
    let mut any = false;
    for (bytes, x, y, w, h) in [(stamp, 0u32, 0u32, 560u32, 520u32), (signature, 470, 110, 930, 340)] {
        let Some(img) = bytes.and_then(|b| image_crate::load_from_memory_with_format(b, image_crate::ImageFormat::Png).ok()) else { continue };
        let img = img.resize(w, h, imageops::FilterType::Triangle).to_rgba8();
        let (ox, oy) = (x + (w - img.width().min(w)) / 2, y + (h - img.height().min(h)) / 2);
        for (px, py, p) in img.enumerate_pixels() {
            if ox + px >= canvas.width() || oy + py >= canvas.height() {
                continue;
            }
            let a = p.0[3] as u32;
            let dst = canvas.get_pixel_mut(ox + px, oy + py);
            for i in 0..3 {
                let src = (p.0[i] as u32 * a + 255 * (255 - a)) / 255;
                dst.0[i] = (dst.0[i] as u32 * src / 255) as u8;
            }
        }
        any = true;
    }
    if !any {
        return None;
    }
    let mut out = Cursor::new(Vec::new());
    image_crate::DynamicImage::ImageRgb8(canvas).write_to(&mut out, image_crate::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

#[cfg(test)]
pub(crate) mod print_marks_tests {
    use super::*;

    pub(crate) fn png(w: u32, h: u32, c: [u8; 4]) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image_crate::DynamicImage::ImageRgba8(image_crate::RgbaImage::from_pixel(w, h, image_crate::Rgba(c)))
            .write_to(&mut out, image_crate::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn owner_signs_only_as_the_linked_doctor() {
        use crate::auth::{SessionKind, UserRole};
        let db = Db::new_in_memory().unwrap();
        let owner = SessionKind::User { role: UserRole::Owner };
        assert!(!is_own(&db, &owner, Some("d1")));
        db.setting_set(KEY_OWNER_DOCTOR, "d1").unwrap();
        assert!(is_own(&db, &owner, Some("d1")));
        assert!(!is_own(&db, &owner, Some("d2")));
        assert!(!is_own(&db, &owner, None));
        assert!(!is_own(&db, &SessionKind::User { role: UserRole::Cashier }, Some("d1")));
        assert!(is_own(&db, &SessionKind::Doctor { doctor_id: "d2".into(), is_admin: false }, Some("d2")));
    }

    #[test]
    fn code_and_signature_follow_the_rules() {
        let db = Db::new_in_memory().unwrap();
        db.conn().unwrap().execute("INSERT INTO doctors(id,name,code,created_at,updated_at,deleted) VALUES('d1','Dr A','DR01','2026-01-01','2026-01-01',0)", []).unwrap();
        let dir = std::env::temp_dir().join("mjeku-pa-vule");
        // Pa kod të veçantë del kodi i mjekut.
        assert_eq!(for_document(&db, &dir, Some("d1"), true).0.as_deref(), Some("DR01"));
        let sig = png(300, 100, [0, 0, 120, 255]);
        set(&db, "d1", Some(" 1234 "), Some(&sig), None).unwrap();
        assert_eq!(for_document(&db, &dir, Some("d1"), true).0.as_deref(), Some("1234"));
        assert!(for_document(&db, &dir, Some("d1"), true).1.is_some());
        assert!(for_document(&db, &dir, Some("d1"), false).1.is_some());
        db.setting_set(KEY_SIGNATURE, "own").unwrap();
        assert!(for_document(&db, &dir, Some("d1"), false).1.is_none());
        assert!(for_document(&db, &dir, Some("d1"), true).1.is_some());
        db.setting_set(KEY_SIGNATURE, "off").unwrap();
        assert!(for_document(&db, &dir, Some("d1"), true).1.is_none());
        db.setting_set(KEY_SIGNATURE, "").unwrap();
        // Ndryshimi i kodit nuk e heq nënshkrimin.
        set(&db, "d1", Some(""), None, None).unwrap();
        assert!(get(&db, "d1").unwrap().1.is_some());
        // Vula e mjekut del pa vulë klinike dhe nuk e prek nënshkrimin.
        let blue = png(400, 400, [0, 0, 255, 255]);
        set(&db, "d1", None, None, Some(&blue)).unwrap();
        assert!(get(&db, "d1").unwrap().1.is_some());
        set(&db, "d1", None, Some(&[]), None).unwrap();
        assert!(get(&db, "d1").unwrap().1.is_none());
        let out = for_document(&db, &dir, Some("d1"), true).1.unwrap();
        assert_eq!(image_crate::load_from_memory(&out).unwrap().to_rgb8().get_pixel(280, 260).0, [0, 0, 255]);
        db.setting_set(KEY_PRINT_STAMP, "off").unwrap();
        assert!(for_document(&db, &dir, Some("d1"), true).1.is_none());
        db.setting_set(KEY_PRINT_STAMP, "").unwrap();
        // E njëjta bazë hapet përsëri pa gabim.
        ensure_table(&db.conn().unwrap()).unwrap();
        set(&db, "d1", None, None, Some(&[])).unwrap();
        assert!(for_document(&db, &dir, Some("d1"), true).1.is_none());
        assert!(set(&db, "d1", None, Some(b"jo foto"), None).is_err());
        assert!(set(&db, "mungon", Some("1"), None, None).is_err());
    }

    #[test]
    fn stamp_shows_through_the_signature() {
        let out = compose(Some(&png(400, 400, [0, 0, 255, 255])), Some(&png(900, 340, [255, 255, 255, 255]))).unwrap();
        let img = image_crate::load_from_memory(&out).unwrap().to_rgb8();
        assert_eq!(img.get_pixel(500, 260).0, [0, 0, 255]);
        assert!(compose(None, None).is_none());
    }
}
