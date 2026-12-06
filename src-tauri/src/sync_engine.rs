use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Set when the server has no clients.personal_no column (until the next start).
static PERSONAL_NO_UNSUPPORTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Set when the server has no doctor_accounts.card_hash column (until the next start).
static CARD_HASH_UNSUPPORTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

use anyhow::{anyhow, bail, Context};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::db::Db;
use crate::models::{
    Appointment, CashEntry, Client, Doctor, DoctorAccount, FiscalJob, Offer, OfferItem, Payment,
    Prescription, Sale, Service, StockItem, StockMovement, StockSupplier, SyncQueueItem, Visit,
    VisitItem,
};
use crate::util::{is_network_error, now_iso, parse_rfc3339_to_utc};

#[allow(dead_code)]
const KEY_SUPABASE_URL: &str = "supabase_url";
#[allow(dead_code)]
const KEY_SUPABASE_ANON_KEY: &str = "supabase_anon_key";
#[allow(dead_code)]
const KEY_SUPABASE_API_KEY: &str = "supabase_api_key";
/// 0.6.5: set once the full resync with the PROGRAMERI POS project completed.
const KEY_FULL_RESYNC: &str = "pos_cloud_full_resync_v1_at";
const KEY_ERROR_LOG_PATH: &str = "error_log_path";

fn append_sync_error(db: &Db, source: &str, message: &str) {
    let path: Option<PathBuf> = db
        .setting_get(KEY_ERROR_LOG_PATH)
        .ok()
        .flatten()
        .map(PathBuf::from);
    if let Some(path) = path {
        let _ = crate::error_logs::append(&path, source, message);
    }
}

fn looks_like_jwt(token: &str) -> bool {
    let t = token.trim();
    // Supabase legacy anon keys are JWTs that typically start with `eyJ` and have 3 segments.
    t.starts_with("eyJ") && t.matches('.').count() >= 2
}

fn with_supabase_auth(req: reqwest::RequestBuilder, api_key: &str) -> reqwest::RequestBuilder {
    let req = req.header("apikey", api_key);
    // Only send Authorization when the key is JWT-like; sending a non-JWT publishable key can cause 401.
    if looks_like_jwt(api_key) {
        req.bearer_auth(api_key)
    } else {
        req
    }
}

/// Shown in the UI when PROGRAMERI POS has not linked this clinic to its cloud (0.6.32).
pub const NOT_LINKED: &str = "not_linked";

#[derive(Debug, Clone, serde::Serialize)]
pub struct SyncPublicStatus {
    pub sync_status: String, // synced | pending | error
    pub last_sync_error: Option<String>,
}

pub struct SyncEngine {
    db: Arc<Db>,
    client: reqwest::Client,
    lock: tokio::sync::Mutex<()>,
    status: tokio::sync::RwLock<SyncPublicStatus>,
    /// Device JWT when syncing with the PROGRAMERI POS project (schema `mjeku`); None = old project.
    pos_bearer: std::sync::RwLock<Option<String>>,
    /// 0.6.5: last status sent to PROGRAMERI POS (throttles `mjeku.sync_status`).
    last_report: tokio::sync::Mutex<Option<(String, std::time::Instant)>>,
}

impl SyncEngine {
    pub fn new(db: Arc<Db>) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .context("build http client")?;
        Ok(Self {
            db,
            client,
            lock: tokio::sync::Mutex::new(()),
            status: tokio::sync::RwLock::new(SyncPublicStatus {
                sync_status: "pending".to_string(),
                last_sync_error: None,
            }),
            pos_bearer: std::sync::RwLock::new(None),
            last_report: tokio::sync::Mutex::new(None),
        })
    }

    /// Old project: apikey (+ bearer when JWT). POS project: anon key as apikey, the device
    /// JWT as bearer and the `mjeku` schema profile (RLS isolates the clinic).
    fn auth(&self, req: reqwest::RequestBuilder, api_key: &str) -> reqwest::RequestBuilder {
        let bearer = self.pos_bearer.read().ok().and_then(|g| g.clone());
        match bearer {
            Some(token) => req
                .header("apikey", api_key)
                .bearer_auth(token)
                .header("Accept-Profile", crate::pos_cloud::SCHEMA)
                .header("Content-Profile", crate::pos_cloud::SCHEMA),
            None => with_supabase_auth(req, api_key),
        }
    }

    pub async fn get_status(&self) -> SyncPublicStatus {
        self.status.read().await.clone()
    }

    pub fn spawn_background(self: Arc<Self>) {
        crate::rt_spawn(async move {
            // Startup sync.
            let _ = self.sync_now().await;

            let mut interval = tokio::time::interval(Duration::from_secs(30));
            loop {
                interval.tick().await;
                let _ = self.sync_now().await;
            }
        });
    }

    pub async fn sync_now(&self) -> anyhow::Result<()> {
        let _guard = self.lock.lock().await;

        // 0.6.1: identity from PROGRAMERI POS; switch to its project once the clinic was copied there.
        crate::pos_cloud::provision_if_due(&self.db).await;
        crate::pos_catalog::push_if_changed(&self.db).await;
        crate::pos_payments::push_if_changed(&self.db).await;
        crate::pos_clinic::push_if_changed(&self.db).await;
        let pos = match crate::pos_cloud::remote(&self.db, &self.client).await {
            Ok(p) => p,
            Err(e) => {
                // Migrated clinic: never fall back to the old Mjeku project; retry on the next tick.
                if crate::pos_cloud::is_migrated(&self.db) {
                    append_sync_error(self.db.as_ref(), "sync_pos_auth", &format!("offline: {e}"));
                    // 0.6.5: a rejected identity (rotated password, other PC) gets a fresh one from POS next tick.
                    if !contains_network_error(&e) {
                        crate::pos_cloud::force_reprovision(&self.db);
                    }
                    self.report_to_host("offline", &format!("{e}"), "pos").await;
                    self.set_status("pending", Some("offline".to_string())).await;
                    return Ok(());
                }
                None
            }
        };
        if pos.is_none() && crate::pos_cloud::is_migrated(&self.db) {
            self.set_status("pending", Some("offline".to_string())).await;
            self.report_to_host("offline", "", "pos").await;
            return Ok(());
        }
        // 0.6.32 (2026-12-06): the old Mjeku project is never used again. A clinic that PROGRAMERI POS has not
        // linked keeps working on this PC only (the queue waits) and shows a clear warning; once POS provisions
        // it, the full resync below sends everything to the POS project.
        if pos.is_none() {
            let reason = crate::pos_cloud::last_provision_error(&self.db);
            append_sync_error(self.db.as_ref(), "sync_not_linked", &format!("not_linked: {reason}"));
            self.set_status("pending", Some(NOT_LINKED.to_string())).await;
            self.report_to_host("not_linked", &reason, "none").await;
            return Ok(());
        }
        if let Ok(mut g) = self.pos_bearer.write() {
            *g = pos.as_ref().map(|p| p.bearer.clone());
        }
        let first_pos_sync = pos.is_some()
            && self.db.setting_get(crate::pos_cloud::KEY_SWITCHED)?.unwrap_or_default().is_empty();
        // 0.6.5 (2026-11-28): one complete resync with the PROGRAMERI POS project — every local row's latest state is
        // queued again, then pull (cloud-newer rows win and leave the queue) and push the rest. Repeats until it
        // succeeds; a marker keeps it to once per PC.
        let full_resync = pos.is_some()
            && self.db.setting_get(KEY_FULL_RESYNC)?.unwrap_or_default().is_empty();
        if full_resync {
            match self.db.sync_queue_requeue_current_rows() {
                Ok(n) => append_sync_error(self.db.as_ref(), "full_resync", &format!("requeued {n} rows for the PROGRAMERI POS cloud")),
                Err(e) => append_sync_error(self.db.as_ref(), "full_resync", &format!("requeue failed: {e}")),
            }
        }

        let (supabase_url, api_key) = match &pos {
            Some(p) => (Some(p.base.clone()), Some(p.anon_key.clone())),
            None => (None, None),
        };
        let clinic_id = self.db.setting_get("clinic_id")?.unwrap_or_default();

        if supabase_url.as_deref().unwrap_or("").trim().is_empty()
            || api_key.as_deref().unwrap_or("").trim().is_empty()
            || clinic_id.trim().is_empty()
        {
            self.set_status("pending", None).await;
            return Ok(());
        }

        let supabase_url = supabase_url.unwrap();
        let api_key = api_key.unwrap();

        // First sync with the POS project pulls everything (newer local rows still win).
        let last_sync_time = if first_pos_sync || full_resync {
            "1970-01-01T00:00:00Z".to_string()
        } else {
            self.db
                .get_last_sync_time()?
                .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string())
        };
        let sync_started_at = now_iso();

        // Pull first (to avoid overwriting newer remote updates).
        if let Err(e) = self
            .pull_updates(&supabase_url, &api_key, &last_sync_time, &clinic_id)
            .await
        {
            if contains_network_error(&e) {
                append_sync_error(self.db.as_ref(), "sync_pull", &format!("offline: {e}"));
                self.set_status("pending", Some("offline".to_string()))
                    .await;
                return Ok(());
            }
            append_sync_error(self.db.as_ref(), "sync_pull", &e.to_string());
            self.set_status("error", Some(e.to_string())).await;
            self.report_to_host("error", &e.to_string(), if pos.is_some() { "pos" } else { "legacy" }).await;
            return Err(e);
        }

        // Push queue.
        if let Err(e) = self.push_queue(&supabase_url, &api_key, &clinic_id).await {
            if contains_network_error(&e) {
                append_sync_error(self.db.as_ref(), "sync_push", &format!("offline: {e}"));
                self.set_status("pending", Some("offline".to_string()))
                    .await;
                return Ok(());
            }
            append_sync_error(self.db.as_ref(), "sync_push", &e.to_string());
            self.set_status("error", Some(e.to_string())).await;
            self.report_to_host("error", &e.to_string(), if pos.is_some() { "pos" } else { "legacy" }).await;
            return Err(e);
        }

        // Mark successful sync time.
        self.db.set_last_sync_time(&sync_started_at)?;
        if first_pos_sync {
            self.db.setting_set(crate::pos_cloud::KEY_SWITCHED, &sync_started_at)?;
        }
        if full_resync && self.db.sync_queue_count_pending()? == 0 {
            self.db.setting_set(KEY_FULL_RESYNC, &sync_started_at)?;
        }

        let pending = self.db.sync_queue_count_pending()?;
        if pending == 0 {
            self.set_status("synced", None).await;
        } else {
            self.set_status("pending", None).await;
        }
        let target = if pos.is_some() { "pos" } else { "legacy" };
        self.report_to_host(if pending == 0 { "synced" } else { "pending" }, "", target).await;
        Ok(())
    }

    /// 0.6.5: tells PROGRAMERI POS / P KONTO how the cloud sync is doing (`mjeku.sync_status`) — at most once a
    /// minute unless the status changes. POS shows it and reports a long failure to its server. Best effort.
    async fn report_to_host(&self, status: &str, error: &str, target: &str) {
        let Some(session) = crate::sef_bridge::host_update_session() else {
            return;
        };
        let mut error = error.to_string();
        let provision_error = crate::pos_cloud::last_provision_error(&self.db);
        if !provision_error.is_empty() {
            error = if error.is_empty() { provision_error } else { format!("{error} · {provision_error}") };
        }
        let key = format!("{status}|{target}|{error}");
        {
            let mut last = self.last_report.lock().await;
            let now = std::time::Instant::now();
            if let Some((k, at)) = last.as_ref() {
                if *k == key && now.duration_since(*at) < Duration::from_secs(60) {
                    return;
                }
            }
            *last = Some((key, now));
        }
        let pending = self.db.sync_queue_count_pending().unwrap_or(0);
        let last_sync = self.db.get_last_sync_time().ok().flatten().unwrap_or_default();
        let _ = crate::sef_bridge::call_with_session(
            &session,
            "mjeku.sync_status",
            serde_json::json!({
                "status": status, "error": error, "pending": pending, "lastSyncAt": last_sync,
                "target": target, "appVersion": env!("CARGO_PKG_VERSION"),
            }),
            Duration::from_secs(10),
        )
        .await;
    }

    async fn set_status(&self, status: &str, err: Option<String>) {
        let mut s = self.status.write().await;
        s.sync_status = status.to_string();
        s.last_sync_error = err;
    }

    async fn pull_updates(
        &self,
        supabase_url: &str,
        api_key: &str,
        last_sync_time: &str,
        clinic_id: &str,
    ) -> anyhow::Result<()> {
        let base = supabase_url.trim_end_matches('/');

        let doctors: Vec<Doctor> = self
            .fetch_table(base, api_key, "doctors", last_sync_time, clinic_id)
            .await
            .context("pull doctors")?;
        for d in doctors {
            self.apply_remote_row_doctors(&d)?;
        }

        let doctor_accounts: Vec<DoctorAccount> = self
            .fetch_table(base, api_key, "doctor_accounts", last_sync_time, clinic_id)
            .await
            .context("pull doctor_accounts")?;
        for da in doctor_accounts {
            self.apply_remote_row_doctor_accounts(&da)?;
        }

        let services: Vec<Service> = self
            .fetch_table(base, api_key, "services", last_sync_time, clinic_id)
            .await
            .context("pull services")?;
        for s in services {
            self.apply_remote_row_services(&s)?;
        }

        // Klientet duhet te terhiqen PARA appointments/visits/sales/payments (te gjitha
        // i referencojne nga client_id) - perndryshe nje rekord i lidhur mund te mberrije
        // lokalisht para vete klientit dhe UI-ja bie ne fallback duke shfaqur UUID-ne.
        let clients: Vec<Client> = self
            .fetch_table(base, api_key, "clients", last_sync_time, clinic_id)
            .await
            .context("pull clients")?;
        for c in clients {
            self.apply_remote_row_clients(&c)?;
        }

        let appointments: Vec<Appointment> = self
            .fetch_table(base, api_key, "appointments", last_sync_time, clinic_id)
            .await
            .context("pull appointments")?;
        for a in appointments {
            self.apply_remote_row_appointments(&a)?;
        }

        let sales: Vec<Sale> = self
            .fetch_table(base, api_key, "sales", last_sync_time, clinic_id)
            .await
            .context("pull sales")?;
        for s in sales {
            self.apply_remote_row_sales(&s)?;
        }

        let payments: Vec<Payment> = self
            .fetch_table(base, api_key, "payments", last_sync_time, clinic_id)
            .await
            .context("pull payments")?;
        for p in payments {
            self.apply_remote_row_payments(&p)?;
        }

        let visits: Vec<Visit> = self
            .fetch_table(base, api_key, "visits", last_sync_time, clinic_id)
            .await
            .context("pull visits")?;
        for v in visits {
            self.apply_remote_row_visits(&v)?;
        }

        let visit_items: Vec<VisitItem> = self
            .fetch_table(base, api_key, "visit_items", last_sync_time, clinic_id)
            .await
            .context("pull visit_items")?;
        for it in visit_items {
            self.apply_remote_row_visit_items(&it)?;
        }

        let cash: Vec<CashEntry> = self
            .fetch_table(base, api_key, "cash_ledger", last_sync_time, clinic_id)
            .await
            .context("pull cash_ledger")?;
        for c in cash {
            self.apply_remote_row_cash(&c)?;
        }

        let offers: Vec<Offer> = self
            .fetch_table(base, api_key, "offers", last_sync_time, clinic_id)
            .await
            .context("pull offers")?;
        for o in offers {
            self.apply_remote_row_offers(&o)?;
        }

        let offer_items: Vec<OfferItem> = self
            .fetch_table(base, api_key, "offer_items", last_sync_time, clinic_id)
            .await
            .context("pull offer_items")?;
        for it in offer_items {
            self.apply_remote_row_offer_items(&it)?;
        }

        let fjobs: Vec<FiscalJob> = self
            .fetch_table(base, api_key, "fiscal_jobs", last_sync_time, clinic_id)
            .await
            .context("pull fiscal_jobs")?;
        for r in fjobs {
            if let Some(local_ts) = self.db.row_updated_at("fiscal_jobs", &r.id)? {
                if newer_or_equal(&local_ts, &r.updated_at)? {
                    continue;
                }
            }
            self.db
                .sync_queue_drop_pending_for_row("fiscal_jobs", &r.id)?;
            self.db.apply_remote_fiscal_job(&r)?;
        }

        let prescriptions: Vec<Prescription> = self
            .fetch_table(base, api_key, "prescriptions", last_sync_time, clinic_id)
            .await
            .context("pull prescriptions")?;
        for r in prescriptions {
            if let Some(local_ts) = self.db.row_updated_at("prescriptions", &r.id)? {
                if newer_or_equal(&local_ts, &r.updated_at)? {
                    continue;
                }
            }
            self.db
                .sync_queue_drop_pending_for_row("prescriptions", &r.id)?;
            self.db.apply_remote_prescription(&r)?;
        }

        let suppliers: Vec<StockSupplier> = self
            .fetch_table(base, api_key, "stock_suppliers", last_sync_time, clinic_id)
            .await
            .context("pull stock_suppliers")?;
        for r in suppliers {
            if let Some(local_ts) = self.db.row_updated_at("stock_suppliers", &r.id)? {
                if newer_or_equal(&local_ts, &r.updated_at)? {
                    continue;
                }
            }
            self.db
                .sync_queue_drop_pending_for_row("stock_suppliers", &r.id)?;
            self.db.apply_remote_stock_supplier(&r)?;
        }

        let stock_items: Vec<StockItem> = self
            .fetch_table(base, api_key, "stock_items", last_sync_time, clinic_id)
            .await
            .context("pull stock_items")?;
        for r in stock_items {
            if let Some(local_ts) = self.db.row_updated_at("stock_items", &r.id)? {
                if newer_or_equal(&local_ts, &r.updated_at)? {
                    continue;
                }
            }
            self.db
                .sync_queue_drop_pending_for_row("stock_items", &r.id)?;
            self.db.apply_remote_stock_item(&r)?;
        }

        let movements: Vec<StockMovement> = self
            .fetch_table(base, api_key, "stock_movements", last_sync_time, clinic_id)
            .await
            .context("pull stock_movements")?;
        for r in movements {
            // Levizjet jane te pandryshueshme — ON CONFLICT DO NOTHING lokalisht.
            self.db.apply_remote_stock_movement(&r)?;
        }

        Ok(())
    }

    fn apply_remote_row_doctors(&self, remote: &Doctor) -> anyhow::Result<()> {
        let local = self.db.doctors_updated_at(&remote.id)?;
        if let Some(local_ts) = local {
            if newer_or_equal(&local_ts, &remote.updated_at)? {
                return Ok(());
            }
        }
        self.db
            .sync_queue_drop_pending_for_row("doctors", &remote.id)?;
        self.db.apply_remote_doctor(remote)?;
        Ok(())
    }

    fn apply_remote_row_doctor_accounts(&self, remote: &DoctorAccount) -> anyhow::Result<()> {
        let local = self.db.doctor_accounts_updated_at(&remote.doctor_id)?;
        if let Some(local_ts) = local {
            if newer_or_equal(&local_ts, &remote.updated_at)? {
                return Ok(());
            }
        }
        self.db
            .sync_queue_drop_pending_for_row("doctor_accounts", &remote.doctor_id)?;
        self.db.apply_remote_doctor_account(remote)?;
        Ok(())
    }

    fn apply_remote_row_services(&self, remote: &Service) -> anyhow::Result<()> {
        let local = self.db.services_updated_at(&remote.id)?;
        if let Some(local_ts) = local {
            if newer_or_equal(&local_ts, &remote.updated_at)? {
                return Ok(());
            }
        }
        self.db
            .sync_queue_drop_pending_for_row("services", &remote.id)?;
        self.db.apply_remote_service(remote)?;
        Ok(())
    }

    fn apply_remote_row_appointments(&self, remote: &Appointment) -> anyhow::Result<()> {
        let local = self.db.appointments_updated_at(&remote.id)?;
        if let Some(local_ts) = local {
            if newer_or_equal(&local_ts, &remote.updated_at)? {
                return Ok(());
            }
        }
        self.db
            .sync_queue_drop_pending_for_row("appointments", &remote.id)?;
        self.db.apply_remote_appointment(remote)?;
        Ok(())
    }

    fn apply_remote_row_clients(&self, remote: &Client) -> anyhow::Result<()> {
        let local = self.db.clients_updated_at(&remote.id)?;
        if let Some(local_ts) = local {
            if newer_or_equal(&local_ts, &remote.updated_at)? {
                return Ok(());
            }
        }
        // Remote wins: drop pending local edits for this row (LWW).
        self.db
            .sync_queue_drop_pending_for_row("clients", &remote.id)?;
        self.db.apply_remote_client(remote)?;
        Ok(())
    }

    fn apply_remote_row_sales(&self, remote: &Sale) -> anyhow::Result<()> {
        let local = self.db.sales_updated_at(&remote.id)?;
        if let Some(local_ts) = local {
            if newer_or_equal(&local_ts, &remote.updated_at)? {
                return Ok(());
            }
        }
        self.db
            .sync_queue_drop_pending_for_row("sales", &remote.id)?;
        self.db.apply_remote_sale(remote)?;
        Ok(())
    }

    fn apply_remote_row_payments(&self, remote: &Payment) -> anyhow::Result<()> {
        let local = self.db.payments_updated_at(&remote.id)?;
        if let Some(local_ts) = local {
            if newer_or_equal(&local_ts, &remote.updated_at)? {
                return Ok(());
            }
        }
        self.db
            .sync_queue_drop_pending_for_row("payments", &remote.id)?;
        self.db.apply_remote_payment(remote)?;
        Ok(())
    }

    fn apply_remote_row_visits(&self, remote: &Visit) -> anyhow::Result<()> {
        let local = self.db.visits_updated_at(&remote.id)?;
        if let Some(local_ts) = local {
            if newer_or_equal(&local_ts, &remote.updated_at)? {
                return Ok(());
            }
        }
        self.db
            .sync_queue_drop_pending_for_row("visits", &remote.id)?;
        self.db.apply_remote_visit(remote)?;
        Ok(())
    }

    fn apply_remote_row_visit_items(&self, remote: &VisitItem) -> anyhow::Result<()> {
        let local = self.db.visit_items_updated_at(&remote.id)?;
        if let Some(local_ts) = local {
            if newer_or_equal(&local_ts, &remote.updated_at)? {
                return Ok(());
            }
        }
        self.db
            .sync_queue_drop_pending_for_row("visit_items", &remote.id)?;
        self.db.apply_remote_visit_item(remote)?;
        Ok(())
    }

    fn apply_remote_row_cash(&self, remote: &CashEntry) -> anyhow::Result<()> {
        let local = self.db.cash_updated_at(&remote.id)?;
        if let Some(local_ts) = local {
            if newer_or_equal(&local_ts, &remote.updated_at)? {
                return Ok(());
            }
        }
        self.db
            .sync_queue_drop_pending_for_row("cash_ledger", &remote.id)?;
        self.db.apply_remote_cash_entry(remote)?;
        Ok(())
    }

    fn apply_remote_row_offers(&self, remote: &Offer) -> anyhow::Result<()> {
        let local = self.db.offer_updated_at(&remote.id)?;
        if let Some(local_ts) = local {
            if newer_or_equal(&local_ts, &remote.updated_at)? {
                return Ok(());
            }
        }
        self.db
            .sync_queue_drop_pending_for_row("offers", &remote.id)?;
        self.db.apply_remote_offer(remote)?;
        Ok(())
    }

    fn apply_remote_row_offer_items(&self, remote: &OfferItem) -> anyhow::Result<()> {
        let local = self.db.offer_items_updated_at(&remote.id)?;
        if let Some(local_ts) = local {
            if newer_or_equal(&local_ts, &remote.updated_at)? {
                return Ok(());
            }
        }
        self.db
            .sync_queue_drop_pending_for_row("offer_items", &remote.id)?;
        self.db.apply_remote_offer_item(remote)?;
        Ok(())
    }

    async fn fetch_table<T: DeserializeOwned>(
        &self,
        base: &str,
        api_key: &str,
        table: &str,
        last_sync_time: &str,
        clinic_id: &str,
    ) -> anyhow::Result<Vec<T>> {
        let url = format!("{base}/rest/v1/{table}");
        let resp = self.auth(self.client.get(&url), api_key)
            .header("clinic_id", clinic_id)
            .query(&[
                ("select", "*"),
                ("clinic_id", &format!("eq.{}", clinic_id)),
                ("updated_at", &format!("gt.{last_sync_time}")),
                ("order", "updated_at.asc"),
                ("limit", "10000"),
            ])
            .send()
            .await?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let msg = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| {
                    v.get("message")
                        .and_then(|m| m.as_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or_else(|| body.clone());
            let err_msg = format!("supabase pull failed {table}: {status} {msg}");
            append_sync_error(self.db.as_ref(), "sync_fetch_table", &err_msg);
            bail!("{err_msg}");
        }
        let rows: Vec<T> = serde_json::from_str(&body).context("decode json")?;
        Ok(rows)
    }

    async fn push_queue(
        &self,
        supabase_url: &str,
        api_key: &str,
        clinic_id: &str,
    ) -> anyhow::Result<()> {
        let items = self.db.sync_queue_list_pending(200)?;
        if items.is_empty() {
            return Ok(());
        }

        let base = supabase_url.trim_end_matches('/');
        let mut upserts: HashMap<String, Vec<(String, Value)>> = HashMap::new();
        let mut deletes: Vec<(SyncQueueItem, Value)> = Vec::new();

        for it in items {
            let mut v: Value = serde_json::from_str(&it.payload).context("parse sync payload")?;
            if it.table_name == "visit_items" && it.op != "delete" {
                // Legacy safety: prefer the current local row over stale queue payloads.
                // Older payloads could carry null vat_code/fiscalized which Supabase rejects.
                let local_id = v
                    .get("id")
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| it.row_id.clone());
                if !local_id.trim().is_empty() {
                    if let Ok(Some(local_row)) = self.db.visit_items_get(&local_id) {
                        if let Ok(local_value) = serde_json::to_value(local_row) {
                            v = local_value;
                        }
                    }
                }
            }

            // Inject clinic_id into the payload for all upserts.
            if let Some(obj) = v.as_object_mut() {
                obj.insert(
                    "clinic_id".to_string(),
                    Value::String(clinic_id.to_string()),
                );
            }

            normalize_sync_row_for_table(&it.table_name, &mut v);
            match it.op.as_str() {
                "delete" => deletes.push((it, v)),
                _ => {
                    upserts
                        .entry(it.table_name.clone())
                        .or_default()
                        .push((it.id.clone(), v));
                }
            }
        }

        // Push "clients" pare se cdo tabele tjeter - appointments/visits/sales/payments
        // i referencojne nga client_id, dhe HashMap-i s'garanton renditje vetiu.
        let mut table_order: Vec<String> = upserts.keys().cloned().collect();
        table_order.sort_by_key(|t| if t == "clients" { 0 } else { 1 });

        // Upserts in batches per table.
        for table in table_order {
            let mut rows = upserts.remove(&table).unwrap_or_default();
            while !rows.is_empty() {
                let batch: Vec<(String, Value)> = rows.drain(0..rows.len().min(50)).collect();
                let mut payload: Vec<Value> = batch.iter().map(|(_, v)| v.clone()).collect();
                normalize_object_batch_keys(&mut payload);
                normalize_table_batch_values(&table, &mut payload);

                let conflict_col = if table == "doctor_accounts" {
                    "doctor_id"
                } else {
                    "id"
                };
                let url = format!("{base}/rest/v1/{table}?on_conflict={conflict_col}");

                // 0.6.6: doctor_accounts.card_hash exists only on servers migrated for card login; an older
                // server (or the legacy Mjeku project) refuses the unknown column → resend without it, once.
                let mut strip_card = table == "doctor_accounts" && CARD_HASH_UNSUPPORTED.load(std::sync::atomic::Ordering::Acquire);
                let mut strip_personal = table == "clients" && PERSONAL_NO_UNSUPPORTED.load(std::sync::atomic::Ordering::Acquire);
                let (status, body) = loop {
                    if strip_personal {
                        for row in payload.iter_mut() {
                            if let Some(o) = row.as_object_mut() {
                                o.remove("personal_no");
                            }
                        }
                    }
                    if strip_card {
                        for row in payload.iter_mut() {
                            if let Some(o) = row.as_object_mut() {
                                o.remove("card_hash");
                            }
                        }
                    }
                    let resp = self.auth(self.client.post(&url), api_key)
                        .header("Prefer", "resolution=merge-duplicates,return=minimal")
                        .header("clinic_id", clinic_id)
                        .json(&payload)
                        .send()
                        .await?;
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    if !status.is_success() && table == "clients" && !strip_personal && body.contains("personal_no") {
                        PERSONAL_NO_UNSUPPORTED.store(true, std::sync::atomic::Ordering::Release);
                        strip_personal = true;
                        continue;
                    }
                    if !status.is_success() && table == "doctor_accounts" && !strip_card && body.contains("card_hash") {
                        CARD_HASH_UNSUPPORTED.store(true, std::sync::atomic::Ordering::Release);
                        strip_card = true;
                        continue;
                    }
                    break (status, body);
                };
                if !status.is_success() {
                    let parsed = serde_json::from_str::<Value>(&body).ok();
                    let json_msg = parsed
                        .as_ref()
                        .and_then(|v| {
                            v.get("message")
                                .and_then(|m| m.as_str())
                                .map(|s| s.to_string())
                        })
                        .unwrap_or_else(|| body.clone());
                    let error_code = parsed
                        .as_ref()
                        .and_then(|v| v.get("code").and_then(Value::as_str))
                        .unwrap_or("");
                    let missing_services_atk_column = table == "services"
                        && json_msg.to_ascii_lowercase().contains("atk_category_code")
                        && (json_msg.to_ascii_lowercase().contains("schema cache")
                            || error_code == "PGRST204"
                            || error_code == "42703");
                    let msg = if missing_services_atk_column {
                        format!("Supabase refuzoi sinkronizimin e shërbimeve: mungon kolona `services.atk_category_code` ({}). Apliko `src-tauri/migrations/product_catalog_atk_v1.sql` në projektin Supabase të Mjekut dhe rifresko cache-in e PostgREST (`NOTIFY pgrst, 'reload schema';`). Rreshtat dhe klasifikimet ATK mbeten lokalisht në radhë; sinkronizo përsëri pas migrimit.", status)
                    } else {
                        format!("supabase upsert failed {table}: {status} {json_msg}")
                    };
                    append_sync_error(self.db.as_ref(), "sync_upsert", &msg);
                    for (qid, _) in batch {
                        self.db.sync_queue_mark_failed(&qid, &msg)?;
                    }
                    bail!("{msg}");
                }
                for (qid, _) in batch {
                    self.db.sync_queue_mark_sent(&qid)?;
                }
            }
        }

        // Deletes individually (PATCH deleted=1).
        for (it, v) in deletes {
            let pk_col = if it.table_name == "doctor_accounts" {
                "doctor_id"
            } else {
                "id"
            };
            let id = v
                .get(pk_col)
                .and_then(|x| x.as_str())
                .ok_or_else(|| anyhow!("delete payload missing pk"))?
                .to_string();
            let updated_at = v
                .get("updated_at")
                .and_then(|x| x.as_str())
                .ok_or_else(|| anyhow!("delete payload missing updated_at"))?
                .to_string();

            let url = format!(
                "{base}/rest/v1/{}?{}=eq.{}",
                it.table_name,
                pk_col,
                urlencoding::encode(&id)
            );
            let body = serde_json::json!({ "deleted": 1, "updated_at": updated_at });
            let resp = self.auth(self.client.patch(&url), api_key)
                .header("Prefer", "return=minimal")
                .header("clinic_id", clinic_id)
                .json(&body)
                .send()
                .await?;
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                let msg = format!("supabase delete failed {}: {status} {text}", it.table_name);
                append_sync_error(self.db.as_ref(), "sync_delete", &msg);
                self.db.sync_queue_mark_failed(&it.id, &msg)?;
                bail!("{msg}");
            }
            self.db.sync_queue_mark_sent(&it.id)?;
        }

        Ok(())
    }

    #[allow(dead_code)]
    async fn sync_clinic_settings(&self, supabase_url: &str, api_key: &str, clinic_id: &str) {
        let local_bank = self
            .db
            .setting_get("clinic_bank_account")
            .unwrap_or(None)
            .unwrap_or_default();

        let base = supabase_url.trim_end_matches('/');

        // Push local value to clinic_registry if set.
        if !local_bank.trim().is_empty() {
            let url = format!("{base}/rest/v1/clinic_registry?on_conflict=clinic_id");
            let body =
                serde_json::json!([{ "clinic_id": clinic_id, "bank_account": local_bank.trim() }]);
            let _ = self.auth(self.client.post(&url), api_key)
                .header("Prefer", "resolution=merge-duplicates,return=minimal")
                .header("clinic_id", clinic_id)
                .json(&body)
                .send()
                .await;
        }

        // Pull remote value; update local if remote differs and local is empty.
        let url =
            format!("{base}/rest/v1/clinic_registry?clinic_id=eq.{clinic_id}&select=bank_account");
        if let Ok(resp) = self.auth(self.client.get(&url), api_key)
            .header("clinic_id", clinic_id)
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(rows) = resp.json::<Vec<serde_json::Value>>().await {
                    if let Some(remote_ba) = rows
                        .first()
                        .and_then(|r| r.get("bank_account"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if local_bank.trim().is_empty() {
                            let _ = self.db.setting_set("clinic_bank_account", remote_ba);
                        }
                    }
                }
            }
        }
    }
}

fn normalize_object_batch_keys(payload: &mut [Value]) {
    let mut key_union: BTreeSet<String> = BTreeSet::new();
    let mut all_objects = true;

    for row in payload.iter() {
        match row.as_object() {
            Some(obj) => {
                for k in obj.keys() {
                    key_union.insert(k.clone());
                }
            }
            None => {
                all_objects = false;
                break;
            }
        }
    }

    if !all_objects || key_union.is_empty() {
        return;
    }

    for row in payload.iter_mut() {
        if let Some(obj) = row.as_object_mut() {
            for k in &key_union {
                if !obj.contains_key(k) {
                    obj.insert(k.clone(), Value::Null);
                }
            }
        }
    }
}

fn normalize_sync_row_for_table(table: &str, row: &mut Value) {
    if let Some(obj) = row.as_object_mut() {
        match table {
            "visit_items" => {
                normalize_string_key(obj, "vat_code", "C", true);
                normalize_i64_key(obj, "fiscalized", 0);
                normalize_i64_key(obj, "fiscal", 1);
            }
            "services" => {
                normalize_string_key(obj, "vat_code", "C", true);
                normalize_string_key(obj, "atk_category_code", "SM", true);
                normalize_string_key(obj, "atk_unit_code", "CP", true);
            }
            "stock_items" => {
                normalize_string_key(obj, "stock_kind", "unknown", false);
                normalize_string_key(obj, "atk_tax_code", "C", true);
                // Current quantity and supplier name are local projections, never synced as master data.
                obj.remove("current_quantity");
                obj.remove("supplier_name");
            }
            "stock_movements" => {
                if !obj.contains_key("updated_at")
                    || obj.get("updated_at").map(Value::is_null).unwrap_or(true)
                {
                    if let Some(created) = obj.get("created_at").cloned() {
                        obj.insert("updated_at".into(), created);
                    }
                }
            }
            "sales" => {
                normalize_i64_key(obj, "fiscalized", 0);
            }
            _ => {}
        }
    }
}

fn normalize_table_batch_values(table: &str, payload: &mut [Value]) {
    for row in payload.iter_mut() {
        normalize_sync_row_for_table(table, row);
    }
}

fn normalize_string_key(
    obj: &mut Map<String, Value>,
    key: &str,
    default_value: &str,
    uppercase: bool,
) {
    let mut out = obj
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    if out.is_empty() {
        out = default_value.to_string();
    }
    if uppercase {
        out = out.to_uppercase();
    }
    obj.insert(key.to_string(), Value::String(out));
}

fn normalize_i64_key(obj: &mut Map<String, Value>, key: &str, default_value: i64) {
    let parsed = match obj.get(key) {
        Some(v) => {
            if let Some(n) = v.as_i64() {
                Some(n)
            } else if let Some(b) = v.as_bool() {
                Some(if b { 1 } else { 0 })
            } else if let Some(s) = v.as_str() {
                s.trim().parse::<i64>().ok()
            } else {
                None
            }
        }
        None => None,
    };

    obj.insert(
        key.to_string(),
        Value::from(parsed.unwrap_or(default_value)),
    );
}

fn newer_or_equal(local_ts: &str, remote_ts: &str) -> anyhow::Result<bool> {
    let l = parse_rfc3339_to_utc(local_ts)?;
    let r = parse_rfc3339_to_utc(remote_ts)?;
    Ok(l >= r)
}

fn contains_network_error(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<reqwest::Error>()
            .map(is_network_error)
            .unwrap_or(false)
    })
}
