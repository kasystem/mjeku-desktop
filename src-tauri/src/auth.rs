use anyhow::{anyhow, bail};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::db::Db;
use crate::util::now_iso;

const KEY_CLINIC_ID: &str = "clinic_id";
const KEY_CLINIC_NAME: &str = "clinic_name";
const KEY_ADMIN_SALT: &str = "admin_salt";
const KEY_ADMIN_HASH: &str = "admin_hash";
const KEY_USER_SALT: &str = "user_salt";
const KEY_USER_HASH: &str = "user_hash";
const KEY_CASHIER_SALT: &str = "cashier_salt";
const KEY_CASHIER_HASH: &str = "cashier_hash";

// Legacy (v1) login persistence key for the shared user password.
const KEY_USER_LOGGED_IN: &str = "user_logged_in";

// Session is persisted so the app keeps working fully offline across restarts.
// Values: "" | "owner" | "cashier" | "doctor:<doctor_id>"
const KEY_SESSION: &str = "session";
const KEY_SESSION_EXPIRES_AT: &str = "session_expires_at";
const SESSION_LIFETIME_HOURS: i64 = 12;

/// Minimum length for every Mjeku password that is set or changed (same rule as PROGRAMERI POS):
/// 2026-11-30 (pronari: "fjalëkalimin lejoje nga 4 shifra/numra"): 4 kudo — SEF, standalone dhe PEF KONTO
/// (më parë 12 në SEF / standalone, 4 nën PEF KONTO që nga 2026-11-29).
pub const SEF_MIN_PASSWORD_LEN: usize = 4;
pub const PEF_MIN_PASSWORD_LEN: usize = 4;
static HOST_PEF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set by the embedded host (PEF KONTO Mobile) before start.
pub fn set_host_pef(value: bool) {
    HOST_PEF.store(value, std::sync::atomic::Ordering::Release);
}

/// Mjeku opened by PEF KONTO: on Windows POS sets PROGRAMERI_HOST_EDITION=PEF on every launch
/// (and PROGRAMERI_MJEKU_LAUNCH_MODE=pef-launch-only); Mobile appends "-pef" to the host version.
pub fn host_is_pef() -> bool {
    HOST_PEF.load(std::sync::atomic::Ordering::Acquire)
        || std::env::var("PROGRAMERI_HOST_EDITION").map(|v| v.trim().eq_ignore_ascii_case("PEF")).unwrap_or(false)
        || std::env::var("PROGRAMERI_MJEKU_LAUNCH_MODE").as_deref() == Ok("pef-launch-only")
}

pub fn min_password_len() -> usize {
    min_password_len_for(host_is_pef())
}

pub fn min_password_len_for(pef: bool) -> usize {
    if pef {
        PEF_MIN_PASSWORD_LEN
    } else {
        SEF_MIN_PASSWORD_LEN
    }
}

// 0.6.6 (owner 2026-11-29): login with a card (RFID reader or barcode scanner, both type like a keyboard).
// Only a SHA-256 of the card code is stored. Doctors: doctor_accounts.card_hash (synced to the clinic's
// devices). Owner / cashier: local settings, like their passwords.
const KEY_OWNER_CARD: &str = "owner_card_hash";
const KEY_CASHIER_CARD: &str = "cashier_card_hash";
const CARD_MIN_LEN: usize = 4;
const CARD_MAX_LEN: usize = 128;

/// Normalised card code → stored hash; None when the code is too short/long.
pub fn card_hash(code: &str) -> Option<String> {
    let c: String = code.chars().filter(|ch| !ch.is_whitespace() && !ch.is_control()).collect();
    let n = c.chars().count();
    if n < CARD_MIN_LEN || n > CARD_MAX_LEN {
        return None;
    }
    Some(sha256_hex(&format!("mjeku-card-v1:{c}")))
}

#[derive(Debug, Clone, PartialEq)]
pub enum CardMatch {
    Owner,
    Cashier,
    Doctor(String),
}

pub fn card_lookup(db: &Db, code: &str) -> anyhow::Result<Option<CardMatch>> {
    let Some(h) = card_hash(code) else {
        return Ok(None);
    };
    let same = |key: &str| -> anyhow::Result<bool> {
        Ok(db.setting_get(key)?.map(|v| !v.trim().is_empty() && v.trim() == h).unwrap_or(false))
    };
    if same(KEY_OWNER_CARD)? {
        return Ok(Some(CardMatch::Owner));
    }
    if same(KEY_CASHIER_CARD)? {
        return Ok(Some(CardMatch::Cashier));
    }
    Ok(db.doctor_id_by_card_hash(&h)?.map(CardMatch::Doctor))
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct CardStatus {
    pub owner: bool,
    pub cashier: bool,
    pub doctors: Vec<String>,
}

pub fn card_status(db: &Db) -> anyhow::Result<CardStatus> {
    let has = |key: &str| -> anyhow::Result<bool> {
        Ok(db.setting_get(key)?.map(|v| !v.trim().is_empty()).unwrap_or(false))
    };
    Ok(CardStatus {
        owner: has(KEY_OWNER_CARD)?,
        cashier: has(KEY_CASHIER_CARD)?,
        doctors: db.doctor_ids_with_card()?,
    })
}

/// target: "owner" | "cashier" | "doctor" (with doctor_id). code None/empty removes the card.
/// A card can belong to one account only.
pub fn card_set(db: &Db, target: &str, doctor_id: Option<&str>, code: Option<&str>) -> anyhow::Result<()> {
    let code = code.map(str::trim).filter(|c| !c.is_empty());
    let hash = match code {
        Some(c) => card_hash(c).ok_or_else(|| anyhow!("kodi i karteles duhet te kete {CARD_MIN_LEN}-{CARD_MAX_LEN} karaktere"))?,
        None => String::new(),
    };
    if let Some(c) = code {
        let wanted = match target {
            "owner" => CardMatch::Owner,
            "cashier" => CardMatch::Cashier,
            _ => CardMatch::Doctor(doctor_id.unwrap_or_default().to_string()),
        };
        if let Some(existing) = card_lookup(db, c)? {
            if existing != wanted {
                bail!("kjo kartele eshte e regjistruar per nje perdorues tjeter");
            }
        }
    }
    match target {
        "owner" => db.setting_set(KEY_OWNER_CARD, &hash)?,
        "cashier" => db.setting_set(KEY_CASHIER_CARD, &hash)?,
        "doctor" => {
            let id = doctor_id.map(str::trim).filter(|d| !d.is_empty()).ok_or_else(|| anyhow!("doctor_id mungon"))?;
            db.doctor_card_set(id, &hash)?;
        }
        _ => bail!("perdorues i panjohur per kartelen"),
    }
    Ok(())
}
/// Default owner login restored once on every existing installation (owner decision 2026-11-08).
pub const DEFAULT_OWNER_USERNAME: &str = "admin";
pub const DEFAULT_OWNER_PASSWORD: &str = "admin12345678";
const KEY_OWNER_DEFAULT_RESET_V1: &str = "owner_default_password_reset_v1";
/// Session whose password is shorter than min_password_len(): "owner" | "cashier" | "doctor:<id>".
/// While set, every protected command is refused until that password is changed.
const KEY_PASSWORD_CHANGE_REQUIRED: &str = "password_change_required";
/// "keep" (default): stay logged in, like Restaurant without automatic logout.
/// "after_invoice": the UI ends the session after each issued invoice.
pub const KEY_SESSION_MODE: &str = "session_mode";
const KEEP_SESSION_DAYS: i64 = 3650;

#[derive(Debug, Clone)]
pub enum UserRole {
    Owner,
    Cashier,
    LogsAdmin,
}

impl UserRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            UserRole::Owner => "owner",
            UserRole::Cashier => "cashier",
            UserRole::LogsAdmin => "logs_admin",
        }
    }
}

#[derive(Debug, Clone)]
pub enum SessionKind {
    None,
    User { role: UserRole },
    Doctor { doctor_id: String, is_admin: bool },
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SessionInfo {
    pub kind: String,              // none | user | doctor
    pub user_role: Option<String>, // owner | cashier
    pub doctor_id: Option<String>,
    pub doctor_name: Option<String>,
    pub doctor_is_admin: bool,
    #[serde(default)]
    pub must_change_password: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct AuthStateInfo {
    pub configured: bool,
    pub clinic_id: Option<String>,
    pub clinic_name: Option<String>,
    // Vendor-only unlock (shows Supabase keys, update URL, etc).
    pub admin_unlocked: bool,
    // Current active session (shared user or doctor).
    pub session: SessionInfo,
    /// 0.6.6: 12 (SEF/standalone) or 4 (PEF KONTO); the UI uses this instead of a fixed number.
    pub min_password_len: usize,
}

pub struct AuthState {
    admin_unlocked: tokio::sync::RwLock<bool>,
    session: tokio::sync::RwLock<SessionKind>,
}

impl AuthState {
    pub fn new(initial_session: SessionKind) -> Self {
        Self {
            admin_unlocked: tokio::sync::RwLock::new(false),
            session: tokio::sync::RwLock::new(initial_session),
        }
    }

    pub async fn is_admin_unlocked(&self) -> bool {
        *self.admin_unlocked.read().await
    }

    pub async fn admin_lock(&self) {
        let mut w = self.admin_unlocked.write().await;
        *w = false;
    }

    pub async fn admin_unlock(&self) {
        let mut w = self.admin_unlocked.write().await;
        *w = true;
    }

    pub async fn session(&self) -> SessionKind {
        self.session.read().await.clone()
    }

    pub async fn set_session(&self, s: SessionKind) {
        let mut w = self.session.write().await;
        *w = s;
    }
}

fn sha256_hex(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    hex::encode(h.finalize())
}

fn hash_password(salt: &str, password: &str) -> String {
    sha256_hex(&format!("{salt}:{password}"))
}

pub fn is_configured(db: &Db) -> anyhow::Result<bool> {
    let clinic_id = db.setting_get(KEY_CLINIC_ID)?;
    let admin_salt = db.setting_get(KEY_ADMIN_SALT)?;
    let admin_hash = db.setting_get(KEY_ADMIN_HASH)?;
    let user_salt = db.setting_get(KEY_USER_SALT)?;
    let user_hash = db.setting_get(KEY_USER_HASH)?;
    Ok(clinic_id.as_deref().unwrap_or("").trim().len() > 0
        && admin_salt.as_deref().unwrap_or("").trim().len() > 0
        && admin_hash.as_deref().unwrap_or("").trim().len() > 0
        && user_salt.as_deref().unwrap_or("").trim().len() > 0
        && user_hash.as_deref().unwrap_or("").trim().len() > 0)
}

fn session_info_from_kind(db: &Db, kind: &SessionKind) -> anyhow::Result<SessionInfo> {
    match kind {
        SessionKind::None => Ok(SessionInfo {
            kind: "none".to_string(),
            user_role: None,
            doctor_id: None,
            doctor_name: None,
            doctor_is_admin: false,
            must_change_password: false,
        }),
        SessionKind::User { role } => Ok(SessionInfo {
            kind: "user".to_string(),
            user_role: Some(role.as_str().to_string()),
            doctor_id: None,
            doctor_name: None,
            doctor_is_admin: matches!(role, UserRole::Owner | UserRole::Cashier),
            must_change_password: password_change_required_for(db, kind)?,
        }),
        SessionKind::Doctor {
            doctor_id,
            is_admin,
        } => {
            let doctor_name = db
                .doctors_get(doctor_id)?
                .filter(|d| d.deleted == 0)
                .map(|d| d.name);
            Ok(SessionInfo {
                kind: "doctor".to_string(),
                user_role: None,
                doctor_id: Some(doctor_id.clone()),
                doctor_name,
                doctor_is_admin: *is_admin,
                must_change_password: password_change_required_for(db, kind)?,
            })
        }
    }
}

pub fn read_state(
    db: &Db,
    admin_unlocked: bool,
    session_kind: SessionKind,
) -> anyhow::Result<AuthStateInfo> {
    let clinic_id = db.setting_get(KEY_CLINIC_ID)?;
    let clinic_name = db.setting_get(KEY_CLINIC_NAME)?;
    let configured = is_configured(db)?;
    Ok(AuthStateInfo {
        configured,
        clinic_id,
        clinic_name,
        admin_unlocked,
        session: session_info_from_kind(db, &session_kind)?,
        min_password_len: min_password_len(),
    })
}

pub fn setup(
    db: &Db,
    clinic_name: &str,
    admin_password: &str,
    user_password: &str,
) -> anyhow::Result<AuthStateInfo> {
    setup_v2(db, clinic_name, admin_password, user_password, None)
}

pub fn setup_v2(
    db: &Db,
    clinic_name: &str,
    admin_password: &str,
    owner_password: &str,
    cashier_password: Option<&str>,
) -> anyhow::Result<AuthStateInfo> {
    let clinic_name = clinic_name.trim();
    if clinic_name.is_empty() {
        bail!("emri i klinikes eshte i detyrueshem");
    }
    let admin_password = admin_password.trim();
    if admin_password.chars().count() < min_password_len() {
        bail!("fjalekalimi i adminit duhet te kete te pakten {} karaktere", min_password_len());
    }
    let owner_password = owner_password.trim();
    if owner_password.chars().count() < min_password_len() {
        bail!("fjalekalimi i pergjithshem duhet te kete te pakten {} karaktere", min_password_len());
    }
    let cashier_password = cashier_password
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty());
    if let Some(pw) = cashier_password.as_deref() {
        if pw.chars().count() < min_password_len() {
            bail!("fjalekalimi i arketares duhet te kete te pakten {} karaktere", min_password_len());
        }
    }

    if is_configured(db)? {
        bail!("aplikacioni eshte konfiguruar tashme");
    }

    let clinic_id = db
        .setting_get(KEY_CLINIC_ID)?
        .unwrap_or_default()
        .trim()
        .to_string();
    let clinic_id = if clinic_id.is_empty() {
        Uuid::new_v4().to_string()
    } else {
        clinic_id
    };
    let admin_salt = Uuid::new_v4().to_string();
    let admin_hash = hash_password(&admin_salt, admin_password);
    let user_salt = Uuid::new_v4().to_string();
    let user_hash = hash_password(&user_salt, owner_password);

    let cashier_salt = cashier_password
        .as_deref()
        .map(|_| Uuid::new_v4().to_string());
    let cashier_hash = cashier_password
        .as_deref()
        .and_then(|pw| cashier_salt.as_deref().map(|salt| hash_password(salt, pw)));

    db.setting_set(KEY_CLINIC_ID, &clinic_id)?;
    db.setting_set(KEY_CLINIC_NAME, clinic_name)?;
    db.setting_set(KEY_ADMIN_SALT, &admin_salt)?;
    db.setting_set(KEY_ADMIN_HASH, &admin_hash)?;
    db.setting_set(KEY_USER_SALT, &user_salt)?;
    db.setting_set(KEY_USER_HASH, &user_hash)?;
    if let (Some(salt), Some(hash)) = (cashier_salt.as_deref(), cashier_hash.as_deref()) {
        db.setting_set(KEY_CASHIER_SALT, salt)?;
        db.setting_set(KEY_CASHIER_HASH, hash)?;
    }

    // Start with no logged-in session.
    db.setting_set(KEY_SESSION, "")?;
    db.setting_set(KEY_USER_LOGGED_IN, "0")?;

    read_state(db, false, SessionKind::None)
}

pub fn provision_existing(
    db: &Db,
    clinic_id: &str,
    clinic_name: &str,
    admin_salt: &str,
    admin_hash: &str,
    user_salt: &str,
    user_hash: &str,
    cashier_salt: Option<&str>,
    cashier_hash: Option<&str>,
) -> anyhow::Result<AuthStateInfo> {
    let clinic_id = clinic_id.trim();
    if clinic_id.is_empty() {
        bail!("clinic_id mungon");
    }
    let clinic_name = clinic_name.trim();
    if clinic_name.is_empty() {
        bail!("clinic_name mungon");
    }
    if admin_salt.trim().is_empty()
        || admin_hash.trim().is_empty()
        || user_salt.trim().is_empty()
        || user_hash.trim().is_empty()
    {
        bail!("tokeni nuk ka kredenciale bootstrap te plota");
    }

    db.setting_set(KEY_CLINIC_ID, clinic_id)?;
    db.setting_set(KEY_CLINIC_NAME, clinic_name)?;
    db.setting_set(KEY_ADMIN_SALT, admin_salt.trim())?;
    db.setting_set(KEY_ADMIN_HASH, admin_hash.trim())?;
    db.setting_set(KEY_USER_SALT, user_salt.trim())?;
    db.setting_set(KEY_USER_HASH, user_hash.trim())?;

    match (cashier_salt.map(str::trim), cashier_hash.map(str::trim)) {
        (Some(s), Some(h)) if !s.is_empty() && !h.is_empty() => {
            db.setting_set(KEY_CASHIER_SALT, s)?;
            db.setting_set(KEY_CASHIER_HASH, h)?;
        }
        _ => {
            db.setting_set(KEY_CASHIER_SALT, "")?;
            db.setting_set(KEY_CASHIER_HASH, "")?;
        }
    }

    db.setting_set(KEY_SESSION, "")?;
    db.setting_set(KEY_USER_LOGGED_IN, "0")?;
    read_state(db, false, SessionKind::None)
}

pub fn provision_new(db: &Db, clinic_id: &str, clinic_name: &str) -> anyhow::Result<AuthStateInfo> {
    let clinic_id = clinic_id.trim();
    if clinic_id.is_empty() {
        bail!("clinic_id mungon");
    }
    let clinic_name = clinic_name.trim();
    if clinic_name.is_empty() {
        bail!("clinic_name mungon");
    }

    db.setting_set(KEY_CLINIC_ID, clinic_id)?;
    db.setting_set(KEY_CLINIC_NAME, clinic_name)?;

    // Force setup flow for new clinic provisioning.
    db.setting_set(KEY_ADMIN_SALT, "")?;
    db.setting_set(KEY_ADMIN_HASH, "")?;
    db.setting_set(KEY_USER_SALT, "")?;
    db.setting_set(KEY_USER_HASH, "")?;
    db.setting_set(KEY_CASHIER_SALT, "")?;
    db.setting_set(KEY_CASHIER_HASH, "")?;

    db.setting_set(KEY_SESSION, "")?;
    db.setting_set(KEY_USER_LOGGED_IN, "0")?;
    read_state(db, false, SessionKind::None)
}

pub fn admin_verify(db: &Db, password: &str) -> anyhow::Result<bool> {
    let salt = db
        .setting_get(KEY_ADMIN_SALT)?
        .ok_or_else(|| anyhow!("mungon admin_salt"))?;
    let expected = db
        .setting_get(KEY_ADMIN_HASH)?
        .ok_or_else(|| anyhow!("mungon admin_hash"))?;
    let got = hash_password(&salt, password.trim());
    Ok(expected.trim().eq_ignore_ascii_case(got.trim()))
}

pub fn admin_change_password(db: &Db, new_password: &str) -> anyhow::Result<()> {
    let new_password = new_password.trim();
    if new_password.chars().count() < min_password_len() {
        bail!("fjalekalimi i ri duhet te kete te pakten {} karaktere", min_password_len());
    }
    let salt = Uuid::new_v4().to_string();
    let hash = hash_password(&salt, new_password);
    db.setting_set(KEY_ADMIN_SALT, &salt)?;
    db.setting_set(KEY_ADMIN_HASH, &hash)?;
    Ok(())
}

pub fn user_verify_role(db: &Db, password: &str) -> anyhow::Result<Option<UserRole>> {
    let password = password.trim();
    if password.is_empty() {
        return Ok(None);
    }

    // Owner password (legacy `user_*` keys).
    {
        let salt = db
            .setting_get(KEY_USER_SALT)?
            .ok_or_else(|| anyhow!("mungon user_salt"))?;
        let expected = db
            .setting_get(KEY_USER_HASH)?
            .ok_or_else(|| anyhow!("mungon user_hash"))?;
        let got = hash_password(&salt, password);
        if expected.trim().eq_ignore_ascii_case(got.trim()) {
            return Ok(Some(UserRole::Owner));
        }
    }

    // Optional cashier password.
    let salt = match db.setting_get(KEY_CASHIER_SALT)? {
        Some(s) if !s.trim().is_empty() => s,
        _ => return Ok(None),
    };
    let expected = match db.setting_get(KEY_CASHIER_HASH)? {
        Some(h) if !h.trim().is_empty() => h,
        _ => return Ok(None),
    };
    let got = hash_password(&salt, password);
    if expected.trim().eq_ignore_ascii_case(got.trim()) {
        return Ok(Some(UserRole::Cashier));
    }
    Ok(None)
}

pub fn session_get(db: &Db) -> anyhow::Result<SessionKind> {
    if !is_configured(db)? {
        return Ok(SessionKind::None);
    }

    let raw = db.setting_get(KEY_SESSION)?.unwrap_or_default();
    let raw = raw.trim();
    if !raw.is_empty() {
        let expires = db.setting_get(KEY_SESSION_EXPIRES_AT)?.unwrap_or_default();
        let expires = chrono::DateTime::parse_from_rfc3339(expires.trim())
            .map(|t| t.with_timezone(&chrono::Utc))
            .ok();
        match expires {
            Some(t) if t > chrono::Utc::now() => session_touch(db, t)?,
            _ => {
                session_clear(db)?;
                return Ok(SessionKind::None);
            }
        }
    }
    if raw.is_empty() {
        // Never promote the legacy login flag into an authenticated owner session.
        // Old installations must log in again using their real password.
        if db.setting_get(KEY_USER_LOGGED_IN)?.as_deref() == Some("1") {
            session_clear(db)?;
        }
        return Ok(SessionKind::None);
    }

    if raw.eq_ignore_ascii_case("user") {
        // A legacy generic session marker must not imply owner privileges.
        session_clear(db)?;
        return Ok(SessionKind::None);
    }
    if raw.eq_ignore_ascii_case("owner") {
        return Ok(SessionKind::User {
            role: UserRole::Owner,
        });
    }
    if raw.eq_ignore_ascii_case("cashier") {
        return Ok(SessionKind::User {
            role: UserRole::Cashier,
        });
    }
    if raw.eq_ignore_ascii_case("logs_admin") {
        // The legacy shared-credential login was retired. Never restore a
        // privileged session persisted by an older application version.
        session_clear(db)?;
        return Ok(SessionKind::None);
    }

    if let Some(rest) = raw.strip_prefix("doctor:") {
        let doctor_id = rest.trim().to_string();
        if doctor_id.is_empty() {
            session_clear(db)?;
            return Ok(SessionKind::None);
        }

        // Validate the doctor still exists and has local credentials.
        let is_admin = match db.doctor_account_get(&doctor_id)? {
            Some((_salt, _hash, is_admin)) => is_admin,
            None => {
                let _ = session_clear(db);
                return Ok(SessionKind::None);
            }
        };
        let ok_doc = db
            .doctors_get(&doctor_id)?
            .filter(|d| d.deleted == 0)
            .is_some();
        if !ok_doc {
            let _ = session_clear(db);
            return Ok(SessionKind::None);
        }
        return Ok(SessionKind::Doctor {
            doctor_id,
            is_admin,
        });
    }

    // Unknown or corrupted session values must not remain persisted.
    session_clear(db)?;
    Ok(SessionKind::None)
}

pub fn session_mode_keep(db: &Db) -> anyhow::Result<bool> {
    let mode = db.setting_get(KEY_SESSION_MODE)?.unwrap_or_default();
    Ok(!mode.trim().eq_ignore_ascii_case("after_invoice"))
}

fn session_lifetime(db: &Db) -> anyhow::Result<chrono::Duration> {
    Ok(if session_mode_keep(db)? {
        chrono::Duration::days(KEEP_SESSION_DAYS)
    } else {
        chrono::Duration::hours(SESSION_LIFETIME_HOURS)
    })
}

fn session_set_expiry(db: &Db) -> anyhow::Result<()> {
    let expiry = (chrono::Utc::now() + session_lifetime(db)?).to_rfc3339();
    db.setting_set(KEY_SESSION_EXPIRES_AT, &expiry)?;
    Ok(())
}

/// "keep" mode: a session that is still valid is extended, so the device stays logged in
/// (sessions created by older versions with a 12-hour expiry are not dropped).
fn session_touch(db: &Db, expires: chrono::DateTime<chrono::Utc>) -> anyhow::Result<()> {
    if session_mode_keep(db)? && expires < chrono::Utc::now() + chrono::Duration::days(30) {
        session_set_expiry(db)?;
    }
    Ok(())
}

pub fn session_set_user(db: &Db) -> anyhow::Result<()> {
    session_set_expiry(db)?;
    db.setting_set(KEY_SESSION, "owner")?;
    // Legacy key for older UI bundles.
    db.setting_set(KEY_USER_LOGGED_IN, "1")?;
    Ok(())
}

pub fn session_set_cashier(db: &Db) -> anyhow::Result<()> {
    session_set_expiry(db)?;
    db.setting_set(KEY_SESSION, "cashier")?;
    db.setting_set(KEY_USER_LOGGED_IN, "0")?;
    Ok(())
}

pub fn session_set_logs_admin(db: &Db) -> anyhow::Result<()> {
    session_set_expiry(db)?;
    db.setting_set(KEY_SESSION, "logs_admin")?;
    db.setting_set(KEY_USER_LOGGED_IN, "0")?;
    Ok(())
}

pub fn session_set_doctor(db: &Db, doctor_id: &str) -> anyhow::Result<SessionKind> {
    let doctor_id = doctor_id.trim();
    if doctor_id.is_empty() {
        bail!("doctor_id eshte i detyrueshem");
    }
    let is_admin = db
        .doctor_account_get(doctor_id)?
        .map(|(_, _, a)| a)
        .unwrap_or(false);
    session_set_expiry(db)?;
    db.setting_set(KEY_SESSION, &format!("doctor:{doctor_id}"))?;
    db.setting_set(KEY_USER_LOGGED_IN, "0")?;
    Ok(SessionKind::Doctor {
        doctor_id: doctor_id.to_string(),
        is_admin,
    })
}

pub fn session_clear(db: &Db) -> anyhow::Result<()> {
    db.setting_set(KEY_PASSWORD_CHANGE_REQUIRED, "")?;
    db.setting_set(KEY_SESSION_EXPIRES_AT, "")?;
    db.setting_set(KEY_SESSION, "")?;
    db.setting_set(KEY_USER_LOGGED_IN, "0")?;
    Ok(())
}

fn session_key(kind: &SessionKind) -> Option<String> {
    match kind {
        SessionKind::User { role: UserRole::Owner } => Some("owner".to_string()),
        SessionKind::User { role: UserRole::Cashier } => Some("cashier".to_string()),
        SessionKind::Doctor { doctor_id, .. } => Some(format!("doctor:{doctor_id}")),
        _ => None,
    }
}

/// Called after a successful login: a password shorter than min_password_len() must be changed
/// before the session can be used (owner decision: forced change).
pub fn mark_password_change_if_short(db: &Db, kind: &SessionKind, password: &str) -> anyhow::Result<()> {
    let flag = match session_key(kind) {
        Some(k) if password.trim().chars().count() < min_password_len() => k,
        _ => String::new(),
    };
    db.setting_set(KEY_PASSWORD_CHANGE_REQUIRED, &flag)?;
    Ok(())
}

pub fn password_change_required_for(db: &Db, kind: &SessionKind) -> anyhow::Result<bool> {
    let flag = db.setting_get(KEY_PASSWORD_CHANGE_REQUIRED)?.unwrap_or_default();
    Ok(match session_key(kind) {
        Some(k) => !flag.trim().is_empty() && flag.trim() == k,
        None => false,
    })
}

fn set_owner_password(db: &Db, password: &str) -> anyhow::Result<()> {
    let salt = Uuid::new_v4().to_string();
    let hash = hash_password(&salt, password);
    db.setting_set(KEY_USER_SALT, &salt)?;
    db.setting_set(KEY_USER_HASH, &hash)?;
    Ok(())
}

/// The logged-in user changes their own password (owner, cashier or doctor). Clears the
/// forced-change flag for that session.
pub fn change_own_password(db: &Db, kind: &SessionKind, new_password: &str) -> anyhow::Result<()> {
    let new_password = new_password.trim();
    if new_password.chars().count() < min_password_len() {
        bail!("fjalekalimi i ri duhet te kete te pakten {} karaktere", min_password_len());
    }
    match kind {
        SessionKind::User { role: UserRole::Owner } => set_owner_password(db, new_password)?,
        SessionKind::User { role: UserRole::Cashier } => {
            let salt = Uuid::new_v4().to_string();
            let hash = hash_password(&salt, new_password);
            db.setting_set(KEY_CASHIER_SALT, &salt)?;
            db.setting_set(KEY_CASHIER_HASH, &hash)?;
        }
        SessionKind::Doctor { doctor_id, .. } => {
            let Some((_, _, is_admin)) = db.doctor_account_get(doctor_id)? else {
                bail!("ky mjek nuk ka login");
            };
            let salt = Uuid::new_v4().to_string();
            let hash = hash_password(&salt, new_password);
            db.doctor_account_set(doctor_id, &salt, &hash, is_admin, &now_iso())?;
        }
        _ => bail!("ky sesion nuk ka fjalekalim te Mjekut"),
    }
    db.setting_set(KEY_PASSWORD_CHANGE_REQUIRED, "")?;
    Ok(())
}

/// One-time migration (owner decision 2026-11-08): every installation that was already
/// configured before this version gets the owner login `admin` / `admin12345678` again.
/// Fresh installations only record the marker, so a password chosen at setup is never reset.
/// Existing sessions stay logged in. Returns true when the password was reset.
pub fn ensure_owner_default_password_v1(db: &Db) -> anyhow::Result<bool> {
    if db.setting_get(KEY_OWNER_DEFAULT_RESET_V1)?.as_deref() == Some("1") {
        return Ok(false);
    }
    let reset = is_configured(db)?;
    if reset {
        set_owner_password(db, DEFAULT_OWNER_PASSWORD)?;
    }
    db.setting_set(KEY_OWNER_DEFAULT_RESET_V1, "1")?;
    Ok(reset)
}

pub enum DoctorVerify {
    NoAccount,
    WrongPassword,
    Ok { is_admin: bool },
}

pub fn doctor_verify(db: &Db, doctor_id: &str, password: &str) -> anyhow::Result<DoctorVerify> {
    let doctor_id = doctor_id.trim();
    if doctor_id.is_empty() {
        bail!("doctor_id eshte i detyrueshem");
    }
    let password = password.trim();
    if password.is_empty() {
        bail!("fjalekalimi eshte i detyrueshem");
    }

    let Some((salt, expected, is_admin)) = db.doctor_account_get(doctor_id)? else {
        return Ok(DoctorVerify::NoAccount);
    };
    let got = hash_password(&salt, password);
    if expected.trim().eq_ignore_ascii_case(got.trim()) {
        Ok(DoctorVerify::Ok { is_admin })
    } else {
        Ok(DoctorVerify::WrongPassword)
    }
}

pub fn doctor_account_update(
    db: &Db,
    doctor_id: &str,
    password: Option<&str>,
    is_admin: bool,
) -> anyhow::Result<()> {
    let doctor_id = doctor_id.trim();
    if doctor_id.is_empty() {
        bail!("doctor_id eshte i detyrueshem");
    }

    // Ensure doctor exists and isn't deleted.
    let doc = db
        .doctors_get(doctor_id)?
        .ok_or_else(|| anyhow!("mjeku nuk u gjet"))?;
    if doc.deleted != 0 {
        bail!("mjeku eshte fshire");
    }

    let now = now_iso();
    if let Some(pw) = password.map(|x| x.trim()).filter(|x| !x.is_empty()) {
        if pw.chars().count() < min_password_len() {
            bail!("fjalekalimi i mjekut duhet te kete te pakten {} karaktere", min_password_len());
        }
        let salt = Uuid::new_v4().to_string();
        let hash = hash_password(&salt, pw);
        db.doctor_account_set(doctor_id, &salt, &hash, is_admin, &now)?;
        return Ok(());
    }

    // Update only flags (keep existing password).
    let Some((salt, hash, _)) = db.doctor_account_get(doctor_id)? else {
        bail!("ky mjek nuk ka login; vendos nje fjalekalim");
    };
    db.doctor_account_set(doctor_id, &salt, &hash, is_admin, &now)?;
    Ok(())
}

#[cfg(test)]
mod security_session_tests {
    use super::*;

    fn configured_db() -> Db {
        let db = Db::new_in_memory().expect("in-memory database");
        setup_v2(
            &db,
            "Test clinic",
            "vendor-admin-test-123",
            "owner-test-123",
            Some("cashier-test-123"),
        )
        .expect("configure test clinic");
        db
    }

    #[test]
    fn persisted_legacy_logs_admin_is_revoked() {
        let db = configured_db();
        db.setting_set(KEY_SESSION, "logs_admin").unwrap();
        db.setting_set(KEY_USER_LOGGED_IN, "1").unwrap();
        assert!(matches!(session_get(&db).unwrap(), SessionKind::None));
        assert_eq!(db.setting_get(KEY_SESSION).unwrap().as_deref(), Some(""));
        assert_eq!(
            db.setting_get(KEY_USER_LOGGED_IN).unwrap().as_deref(),
            Some("0")
        );
        assert!(matches!(session_get(&db).unwrap(), SessionKind::None));
    }

    #[test]
    fn regular_role_login_remains_available() {
        let db = configured_db();
        assert!(matches!(
            user_verify_role(&db, "owner-test-123").unwrap(),
            Some(UserRole::Owner)
        ));
        assert!(matches!(
            user_verify_role(&db, "cashier-test-123").unwrap(),
            Some(UserRole::Cashier)
        ));
        assert!(user_verify_role(&db, "incorrect").unwrap().is_none());
    }

    #[test]
    fn legacy_login_flag_does_not_grant_owner_access() {
        let db = configured_db();
        db.setting_set(KEY_SESSION, "").unwrap();
        db.setting_set(KEY_USER_LOGGED_IN, "1").unwrap();
        assert!(matches!(session_get(&db).unwrap(), SessionKind::None));
        assert_eq!(
            db.setting_get(KEY_USER_LOGGED_IN).unwrap().as_deref(),
            Some("0")
        );
    }

    #[test]
    fn legacy_generic_user_marker_does_not_grant_owner_access() {
        let db = configured_db();
        db.setting_set(KEY_SESSION, "user").unwrap();
        assert!(matches!(session_get(&db).unwrap(), SessionKind::None));
        assert_eq!(db.setting_get(KEY_SESSION).unwrap().as_deref(), Some(""));
    }

    #[test]
    fn malformed_doctor_session_is_cleared() {
        let db = configured_db();
        db.setting_set(KEY_SESSION, "doctor:").unwrap();
        assert!(matches!(session_get(&db).unwrap(), SessionKind::None));
        assert_eq!(db.setting_get(KEY_SESSION).unwrap().as_deref(), Some(""));
    }

    #[test]
    fn unknown_session_marker_is_cleared() {
        let db = configured_db();
        db.setting_set(KEY_SESSION, "unrecognized_role").unwrap();
        assert!(matches!(session_get(&db).unwrap(), SessionKind::None));
        assert_eq!(db.setting_get(KEY_SESSION).unwrap().as_deref(), Some(""));
    }

    #[test]
    fn expired_owner_session_is_revoked() {
        let db = configured_db();
        session_set_user(&db).unwrap();
        db.setting_set(KEY_SESSION_EXPIRES_AT, "2000-01-01T00:00:00Z")
            .unwrap();
        assert!(matches!(session_get(&db).unwrap(), SessionKind::None));
        assert_eq!(db.setting_get(KEY_SESSION).unwrap().as_deref(), Some(""));
    }

    #[test]
    fn session_without_expiry_requires_reauthentication() {
        let db = configured_db();
        db.setting_set(KEY_SESSION, "owner").unwrap();
        assert!(matches!(session_get(&db).unwrap(), SessionKind::None));
    }

    #[test]
    fn cashier_session_receives_expiry() {
        let db = configured_db();
        session_set_cashier(&db).unwrap();
        assert!(matches!(
            session_get(&db).unwrap(),
            SessionKind::User {
                role: UserRole::Cashier
            }
        ));
    }

    #[test]
    fn owner_session_is_not_revoked_by_legacy_admin_cleanup() {
        let db = configured_db();
        session_set_user(&db).unwrap();
        assert!(matches!(
            session_get(&db).unwrap(),
            SessionKind::User {
                role: UserRole::Owner
            }
        ));
    }
}

#[cfg(test)]
mod single_login_policy_tests {
    use super::*;

    fn configured_db() -> Db {
        let db = Db::new_in_memory().expect("in-memory database");
        setup_v2(&db, "Klinika", "vendor-admin-test-123", "owner-chosen-pass", None).expect("setup");
        db
    }

    #[test]
    fn new_passwords_need_twelve_characters() {
        let db = Db::new_in_memory().unwrap();
        assert!(setup_v2(&db, "Klinika", "vendor-admin-test-123", "short-pass", None).is_err());
        let db = configured_db();
        assert!(admin_change_password(&db, "eleven-char").is_err());
        assert!(admin_change_password(&db, "twelve-chars").is_ok());
        let owner = SessionKind::User { role: UserRole::Owner };
        assert!(change_own_password(&db, &owner, "1234").is_err());
    }

    #[test]
    fn short_password_login_forces_a_change() {
        let db = configured_db();
        let owner = SessionKind::User { role: UserRole::Owner };
        session_set_user(&db).unwrap();
        mark_password_change_if_short(&db, &owner, "1234").unwrap();
        assert!(password_change_required_for(&db, &owner).unwrap());
        // Another session kind is not affected by the owner's flag.
        assert!(!password_change_required_for(&db, &SessionKind::User { role: UserRole::Cashier }).unwrap());
        change_own_password(&db, &owner, "new-owner-password").unwrap();
        assert!(!password_change_required_for(&db, &owner).unwrap());
        assert!(matches!(user_verify_role(&db, "new-owner-password").unwrap(), Some(UserRole::Owner)));
        // A long password never sets the flag.
        mark_password_change_if_short(&db, &owner, "new-owner-password").unwrap();
        assert!(!password_change_required_for(&db, &owner).unwrap());
    }

    #[test]
    fn default_owner_password_is_restored_once_and_keeps_sessions() {
        let db = configured_db();
        session_set_user(&db).unwrap();
        assert!(ensure_owner_default_password_v1(&db).unwrap());
        assert!(matches!(user_verify_role(&db, DEFAULT_OWNER_PASSWORD).unwrap(), Some(UserRole::Owner)));
        assert!(user_verify_role(&db, "owner-chosen-pass").unwrap().is_none());
        assert!(matches!(session_get(&db).unwrap(), SessionKind::User { role: UserRole::Owner }));
        // Later changes by the client are never reset again.
        change_own_password(&db, &SessionKind::User { role: UserRole::Owner }, "client-own-password").unwrap();
        assert!(!ensure_owner_default_password_v1(&db).unwrap());
        assert!(matches!(user_verify_role(&db, "client-own-password").unwrap(), Some(UserRole::Owner)));
    }

    #[test]
    fn fresh_installation_keeps_the_password_chosen_at_setup() {
        let db = Db::new_in_memory().unwrap();
        assert!(!ensure_owner_default_password_v1(&db).unwrap());
        setup_v2(&db, "Klinika", "vendor-admin-test-123", "owner-chosen-pass", None).unwrap();
        assert!(!ensure_owner_default_password_v1(&db).unwrap());
        assert!(matches!(user_verify_role(&db, "owner-chosen-pass").unwrap(), Some(UserRole::Owner)));
    }

    #[test]
    fn keep_mode_extends_old_sessions_and_after_invoice_mode_does_not() {
        let db = configured_db();
        db.setting_set(KEY_SESSION, "owner").unwrap();
        let soon = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
        db.setting_set(KEY_SESSION_EXPIRES_AT, &soon).unwrap();
        assert!(matches!(session_get(&db).unwrap(), SessionKind::User { .. }));
        let extended = db.setting_get(KEY_SESSION_EXPIRES_AT).unwrap().unwrap();
        let extended = chrono::DateTime::parse_from_rfc3339(&extended).unwrap();
        assert!(extended > chrono::Utc::now() + chrono::Duration::days(365));

        db.setting_set(KEY_SESSION_MODE, "after_invoice").unwrap();
        db.setting_set(KEY_SESSION_EXPIRES_AT, &soon).unwrap();
        assert!(matches!(session_get(&db).unwrap(), SessionKind::User { .. }));
        assert_eq!(db.setting_get(KEY_SESSION_EXPIRES_AT).unwrap().unwrap(), soon);
    }
}

#[cfg(test)]
mod card_login_tests {
    use super::*;
    use crate::models::{DoctorAccount, DoctorUpsertInput};

    fn configured_db() -> Db {
        let db = Db::new_in_memory().expect("in-memory database");
        setup_v2(&db, "Klinika", "vendor-admin-test-123", "owner-chosen-pass", Some("cashier-chosen-pw")).expect("setup");
        db
    }

    fn doctor(db: &Db, code: &str) -> String {
        let d = db
            .doctors_upsert(DoctorUpsertInput {
                modules: None,
                id: None,
                code: Some(code.to_string()),
                name: format!("Dr {code}"),
                title: None,
                specialty: None,
                phone: None,
                email: None,
                notes: None,
            })
            .expect("doctor");
        doctor_account_update(db, &d.id, Some("doctor-pass-1234"), false).expect("account");
        d.id
    }

    #[test]
    fn every_host_allows_four_character_passwords() {
        assert_eq!(min_password_len_for(true), 4);
        assert_eq!(min_password_len_for(false), 4);
    }

    #[test]
    fn card_hash_normalises_and_rejects_short_codes() {
        assert_eq!(card_hash(" 0012 3456\r\n"), card_hash("00123456"));
        assert!(card_hash("123").is_none());
        assert_ne!(card_hash("00123456"), card_hash("00123457"));
    }

    #[test]
    fn cards_log_in_owner_cashier_and_doctor_and_are_unique() {
        let db = configured_db();
        let d1 = doctor(&db, "D1");
        let d2 = doctor(&db, "D2");
        card_set(&db, "owner", None, Some("OWNER-0001")).unwrap();
        card_set(&db, "cashier", None, Some("CASH-0002")).unwrap();
        card_set(&db, "doctor", Some(&d1), Some("4006381333931")).unwrap();
        assert_eq!(card_lookup(&db, "OWNER-0001").unwrap(), Some(CardMatch::Owner));
        assert_eq!(card_lookup(&db, "CASH-0002").unwrap(), Some(CardMatch::Cashier));
        assert_eq!(card_lookup(&db, "4006381333931").unwrap(), Some(CardMatch::Doctor(d1.clone())));
        assert_eq!(card_lookup(&db, "9999-0000").unwrap(), None);
        // The same card cannot be given to another account.
        assert!(card_set(&db, "doctor", Some(&d2), Some("4006381333931")).is_err());
        assert!(card_set(&db, "cashier", None, Some("OWNER-0001")).is_err());
        // Re-saving the same card on the same doctor is fine; removing it disables the login.
        card_set(&db, "doctor", Some(&d1), Some("4006381333931")).unwrap();
        card_set(&db, "doctor", Some(&d1), None).unwrap();
        assert_eq!(card_lookup(&db, "4006381333931").unwrap(), None);
        let st = card_status(&db).unwrap();
        assert!(st.owner && st.cashier && st.doctors.is_empty());
    }

    #[test]
    fn doctor_card_is_in_the_sync_payload_and_survives_older_rows() {
        let db = configured_db();
        let d1 = doctor(&db, "D1");
        card_set(&db, "doctor", Some(&d1), Some("RFID-778899")).unwrap();
        // A remote row from an older device (no card_hash) must not erase the local card.
        let old = DoctorAccount {
            doctor_id: d1.clone(),
            clinic_id: None,
            salt: "s".into(),
            password_hash: "h".into(),
            is_admin: 0,
            created_at: now_iso(),
            updated_at: now_iso(),
            deleted: 0,
            card_hash: None,
        };
        let json = serde_json::to_value(&old).unwrap();
        assert!(json.get("card_hash").is_none(), "absent card is not serialised");
        db.apply_remote_doctor_account(&old).unwrap();
        assert_eq!(card_lookup(&db, "RFID-778899").unwrap(), Some(CardMatch::Doctor(d1)));
    }
}
