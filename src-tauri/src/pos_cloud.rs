//! Cloud sync target in the PROGRAMERI POS Supabase project (schema `mjeku`).
//!
//! Since 0.6.1 a clinic opened from PROGRAMERI POS receives a device identity from POS
//! (bridge op `cloud.provision`; POS proves its own activation, the clinic types nothing).
//! The sync engine switches to this project only when the clinic was copied there
//! (`migrated == true`); until then it keeps using the old Mjeku project exactly as before.
//! Row Level Security isolates every row by the clinic in the device's server-issued claim.

use crate::db::Db;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const KEY_URL: &str = "pos_cloud_url";
const KEY_ANON: &str = "pos_cloud_anon_key";
const KEY_EMAIL: &str = "pos_cloud_device_email";
const KEY_PASSWORD: &str = "pos_cloud_device_password";
const KEY_MIGRATED: &str = "pos_cloud_migrated";
const KEY_ACCESS: &str = "pos_cloud_access_token";
const KEY_REFRESH: &str = "pos_cloud_refresh_token";
const KEY_EXPIRES: &str = "pos_cloud_token_expires_at";
const KEY_LAST_PROVISION: &str = "pos_cloud_last_provision_at";
const KEY_LAST_PROVISION_ERROR: &str = "pos_cloud_last_provision_error";
static PROVISIONED_THIS_RUN: AtomicBool = AtomicBool::new(false);
/// Set once when sync first runs against the POS project (full pull from the start).
pub const KEY_SWITCHED: &str = "pos_cloud_switched_at";

const OFFICIAL_HOST: &str = "qomktqjbghdzwomlbhvb.supabase.co";
const PROVISION_INTERVAL_SECS: i64 = 6 * 60 * 60;
pub const SCHEMA: &str = "mjeku";

/// Remote of the POS project: anon/publishable key as `apikey`, device JWT as bearer.
#[derive(Clone)]
pub struct PosRemote {
    pub base: String,
    pub anon_key: String,
    pub bearer: String,
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn get(db: &Db, key: &str) -> String {
    db.setting_get(key).ok().flatten().unwrap_or_default()
}

fn official(url: &str) -> bool {
    url.trim_end_matches('/') == format!("https://{OFFICIAL_HOST}")
}

/// Asks PROGRAMERI POS for this PC's identity. Only when Mjeku was launched by POS (SEF bridge, or since
/// 0.6.5 also the P KONTO host channel); never fails the caller (offline/older POS keeps the stored identity).
/// 0.6.5 (2026-11-28): on the first sync of every run the 6-hour interval is ignored, so a stale or rotated
/// identity is refreshed at every launch; an auth failure (`force_reprovision`) asks again on the next tick.
pub async fn provision_if_due(db: &Db) {
    let Some(session) = crate::sef_bridge::host_update_session() else {
        return;
    };
    let clinic_id = get(db, "clinic_id");
    if clinic_id.trim().is_empty() {
        return;
    }
    let last: i64 = get(db, KEY_LAST_PROVISION).parse().unwrap_or(0);
    let fresh_run = !PROVISIONED_THIS_RUN.load(Ordering::Relaxed);
    if !fresh_run && now_secs() - last < PROVISION_INTERVAL_SECS && !get(db, KEY_PASSWORD).is_empty() {
        return;
    }
    let label = std::env::var("COMPUTERNAME").unwrap_or_default();
    let result = crate::sef_bridge::call_with_session(
        &session,
        "cloud.provision",
        serde_json::json!({
            "clinicId": clinic_id,
            "deviceLabel": label,
            "appVersion": env!("CARGO_PKG_VERSION"),
        }),
        Duration::from_secs(60),
    )
    .await;
    PROVISIONED_THIS_RUN.store(true, Ordering::Relaxed);
    match result {
        Ok(v) => match store_provision(db, &clinic_id, &v) {
            Ok(()) => { let _ = db.setting_set(KEY_LAST_PROVISION_ERROR, ""); }
            Err(e) => { let _ = db.setting_set(KEY_LAST_PROVISION_ERROR, &format!("{e}")); }
        },
        Err(e) => { let _ = db.setting_set(KEY_LAST_PROVISION_ERROR, &format!("cloud.provision: {} {}", e.code, e.message)); }
    }
}

/// The last provisioning error (empty when the last attempt succeeded) — reported to POS with the sync status.
pub fn last_provision_error(db: &Db) -> String {
    get(db, KEY_LAST_PROVISION_ERROR)
}

/// Auth with the stored identity failed: ask POS for a fresh one on the next sync tick.
pub fn force_reprovision(db: &Db) {
    PROVISIONED_THIS_RUN.store(false, Ordering::Relaxed);
    let _ = db.setting_set(KEY_LAST_PROVISION, "0");
}

/// 0.6.5: Mjeku ships inside PROGRAMERI POS / P KONTO and is updated only with it.
pub fn host_manages_updates() -> bool {
    std::env::var("PROGRAMERI_HOST_MANAGES_MJEKU_UPDATES").as_deref() == Ok("1")
        && crate::sef_bridge::host_update_session().is_some()
}

/// "SEF" / "PEF" when launched by PROGRAMERI POS / P KONTO (diagnostics only — never authorizes anything).
pub fn host_edition() -> String {
    match std::env::var("PROGRAMERI_HOST_EDITION").as_deref() {
        Ok("SEF") => "SEF".to_string(),
        Ok("PEF") => "PEF".to_string(),
        _ => String::new(),
    }
}

pub fn host_version() -> String {
    std::env::var("PROGRAMERI_HOST_VERSION").unwrap_or_default().chars().take(40).collect()
}

const PROVISION_FN: &str = "/functions/v1/mjeku-device-provision";

/// Result of a first-run activation code claimed in the PROGRAMERI POS project.
pub struct CodeActivation {
    pub clinic_id: String,
    pub clinic_name: String,
    pub mode: String,
    pub admin_salt: String,
    pub admin_hash: String,
    pub user_salt: String,
    pub user_hash: String,
    pub cashier_salt: Option<String>,
    pub cashier_hash: Option<String>,
}

/// 0.6.1 first-run activation inside PROGRAMERI POS: the code (issued in AdminPanelTOKENS) is claimed in the
/// POS project, which returns this PC's device identity plus the clinic's bootstrap login (salt + hash only).
/// The old Mjeku project is not contacted.
pub async fn activate_with_code(db: &Db, code: &str) -> anyhow::Result<CodeActivation> {
    activate_with_code_for(db, code, None).await
}

async fn activate_with_code_for(db: &Db, code: &str, expected_clinic: Option<&str>) -> anyhow::Result<CodeActivation> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(45))
        .build()?;
    let resp = client
        .post(format!("https://{OFFICIAL_HOST}{PROVISION_FN}"))
        .json(&serde_json::json!({
            "code": code,
            "device_label": std::env::var("COMPUTERNAME").unwrap_or_default(),
            "app_version": env!("CARGO_PKG_VERSION"),
        }))
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("Lidhja me PROGRAMERI POS dështoi: {e}. Kontrollo internetin."))?;
    let status = resp.status();
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = v.get("message").and_then(Value::as_str).unwrap_or("Kodi i aktivizimit nuk është i vlefshëm ose është përdorur.");
        anyhow::bail!("{msg}");
    }
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let clinic_id = s("clinic_id");
    if uuid::Uuid::parse_str(&clinic_id).is_err() {
        anyhow::bail!("Përgjigje e pavlefshme nga PROGRAMERI POS.");
    }
    if let Some(expected) = expected_clinic {
        if !clinic_id.eq_ignore_ascii_case(expected) {
            anyhow::bail!("Ky kod i përket një klinike tjetër.");
        }
    }
    store_provision(db, &clinic_id, &v)?;
    let b = |k: &str| v.get("bootstrap").and_then(|x| x.get(k)).and_then(Value::as_str).map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    let name = s("clinic_name");
    Ok(CodeActivation {
        clinic_id,
        clinic_name: if name.is_empty() { "Klinika".to_string() } else { name },
        mode: s("token_mode"),
        admin_salt: b("admin_salt").unwrap_or_default(),
        admin_hash: b("admin_hash").unwrap_or_default(),
        user_salt: b("user_salt").unwrap_or_default(),
        user_hash: b("user_hash").unwrap_or_default(),
        cashier_salt: b("cashier_salt"),
        cashier_hash: b("cashier_hash"),
    })
}

/// Links an already configured Mjeku (Android/iOS, or a desktop not opened by POS) to the clinic in the
/// PROGRAMERI POS project with a one-time AdminPanelTOKENS code. The code must belong to THIS clinic.
pub async fn link_device_with_code(db: &Db, code: &str) -> anyhow::Result<bool> {
    let local = get(db, "clinic_id");
    if uuid::Uuid::parse_str(local.trim()).is_err() {
        anyhow::bail!("Mjeku nuk është konfiguruar ende për një klinikë.");
    }
    let act = activate_with_code_for(db, code, Some(local.trim())).await?;
    let _ = act;
    Ok(is_migrated(db))
}

#[derive(serde::Serialize)]
pub struct PosCloudStatus {
    pub linked: bool,
    pub migrated: bool,
    pub launched_from_programeri: bool,
    pub switched_at: String,
}

pub fn status(db: &Db) -> PosCloudStatus {
    PosCloudStatus {
        linked: official(&get(db, KEY_URL)) && !get(db, KEY_PASSWORD).is_empty(),
        migrated: is_migrated(db),
        launched_from_programeri: crate::sef_bridge::launched_from_programeri(),
        switched_at: get(db, KEY_SWITCHED),
    }
}

fn store_provision(db: &Db, clinic_id: &str, v: &Value) -> anyhow::Result<()> {
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    if s("clinic_id") != clinic_id {
        anyhow::bail!("cloud.provision returned another clinic");
    }
    let url = s("supabase_url");
    if !official(&url) || s("schema") != SCHEMA {
        anyhow::bail!("cloud.provision returned an unexpected endpoint");
    }
    let email = s("device_email");
    let password = s("device_password");
    let anon = s("anon_key");
    if email.is_empty() || password.is_empty() || anon.is_empty() {
        anyhow::bail!("cloud.provision returned an incomplete identity");
    }
    let changed_identity = get(db, KEY_EMAIL) != email;
    db.setting_set(KEY_URL, url.trim_end_matches('/'))?;
    db.setting_set(KEY_ANON, &anon)?;
    db.setting_set(KEY_EMAIL, &email)?;
    db.setting_set(KEY_PASSWORD, &password)?;
    // The password was rotated by the server: drop the old session.
    db.setting_set(KEY_ACCESS, "")?;
    if changed_identity {
        db.setting_set(KEY_REFRESH, "")?;
    }
    db.setting_set(KEY_EXPIRES, "0")?;
    let migrated = v.get("migrated").and_then(Value::as_bool).unwrap_or(false);
    db.setting_set(KEY_MIGRATED, if migrated { "1" } else { "0" })?;
    db.setting_set(KEY_LAST_PROVISION, &now_secs().to_string())?;
    Ok(())
}

/// True once POS reported that this clinic lives in the PROGRAMERI POS project: from then on the old
/// Mjeku project is never contacted (sync, licence, settings).
pub fn is_migrated(db: &Db) -> bool {
    get(db, KEY_MIGRATED) == "1" && official(&get(db, KEY_URL)) && !get(db, KEY_PASSWORD).is_empty()
}

/// The POS remote when this clinic was migrated and the device holds an identity; otherwise
/// None and the caller keeps the old project.
pub async fn remote(db: &Db, client: &reqwest::Client) -> anyhow::Result<Option<PosRemote>> {
    if get(db, KEY_MIGRATED) != "1" {
        return Ok(None);
    }
    let base = get(db, KEY_URL);
    let anon = get(db, KEY_ANON);
    if !official(&base) || anon.is_empty() || get(db, KEY_PASSWORD).is_empty() {
        return Ok(None);
    }
    let token = access_token(db, client, &base, &anon).await?;
    Ok(Some(PosRemote { base, anon_key: anon, bearer: token }))
}

async fn access_token(db: &Db, client: &reqwest::Client, base: &str, anon: &str) -> anyhow::Result<String> {
    let access = get(db, KEY_ACCESS);
    let expires: i64 = get(db, KEY_EXPIRES).parse().unwrap_or(0);
    if !access.is_empty() && expires - 120 > now_secs() {
        return Ok(access);
    }
    let refresh = get(db, KEY_REFRESH);
    if !refresh.is_empty() {
        if let Ok(t) = token_request(client, base, anon, "refresh_token", serde_json::json!({ "refresh_token": refresh })).await {
            return save_tokens(db, &t);
        }
    }
    let t = token_request(
        client,
        base,
        anon,
        "password",
        serde_json::json!({ "email": get(db, KEY_EMAIL), "password": get(db, KEY_PASSWORD) }),
    )
    .await?;
    save_tokens(db, &t)
}

async fn token_request(client: &reqwest::Client, base: &str, anon: &str, grant: &str, body: Value) -> anyhow::Result<Value> {
    let resp = client
        .post(format!("{base}/auth/v1/token?grant_type={grant}"))
        .header("apikey", anon)
        .json(&body)
        .send()
        .await?;
    let status = resp.status();
    let json: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        anyhow::bail!("pos cloud auth {grant} failed: {status}");
    }
    Ok(json)
}

fn save_tokens(db: &Db, t: &Value) -> anyhow::Result<String> {
    let access = t.get("access_token").and_then(Value::as_str).unwrap_or("").to_string();
    if access.is_empty() {
        anyhow::bail!("pos cloud auth returned no token");
    }
    let refresh = t.get("refresh_token").and_then(Value::as_str).unwrap_or("");
    let expires_in = t.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);
    db.setting_set(KEY_ACCESS, &access)?;
    if !refresh.is_empty() {
        db.setting_set(KEY_REFRESH, refresh)?;
    }
    db.setting_set(KEY_EXPIRES, &(now_secs() + expires_in).to_string())?;
    Ok(access)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_official_pos_project_is_accepted() {
        assert!(official("https://qomktqjbghdzwomlbhvb.supabase.co"));
        assert!(official("https://qomktqjbghdzwomlbhvb.supabase.co/"));
        assert!(!official("http://qomktqjbghdzwomlbhvb.supabase.co"));
        assert!(!official("https://occzpzryzxabajtmdaas.supabase.co"));
        assert!(!official("https://evil.example/qomktqjbghdzwomlbhvb.supabase.co"));
    }
}
