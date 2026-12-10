//! The `usage` domain service (`usage-stats-api.mjs`, `provider-usage.mjs`): statistics and the
//! request log come from the ledger (settled, and its unpriced records refreshed, before a read); this service names the sessions behind requests
//! and serves the provider quota dashboard.

pub mod dashboard;
#[cfg(test)]
mod feature_tests;
pub mod session_usage;
pub mod sources;

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use mixdog_ai::accounts::ACCOUNT_PROVIDERS;
use mixdog_ai::accounts::Account;
use mixdog_ai::accounts::AccountStore;
use mixdog_core_api::CoreError;
use mixdog_core_api::CoreRequest;
use mixdog_core_api::DomainService;
use mixdog_core_api::Reply;
use mixdog_core_api::ids::ConnectionId;
use mixdog_core_api::ids::Method;
use mixdog_core_api::service::Admit;
use mixdog_ledger::error::LedgerError;
use mixdog_ledger::ledger::UsageLedger;
use mixdog_ledger::measure::is_conversation_source;
use mixdog_ledger::stats::UsageRequestsOptions;
use mixdog_ledger::stats::UsageStatsOptions;
use mixdog_store::sqlite::lead::is_lead_visible_row;
use serde_json::Map;
use serde_json::Value;
use serde_json::json;

use self::dashboard::UsageSources;
use super::admin::ProviderAdmin;
use super::collaborators::OAuthProvider;
use super::dashboards::Dashboards;
use super::failure::ledger_failure;
use super::js::truthy;
use mixdog_core_base::support::invalid;
use mixdog_core_base::support::wrong_method;

const DOMAIN: &str = "usage";

/// The usage ledger, asked for at every call as Node asks `getUsageLedger()`: opening it can fail and
/// the process's ledger path can change, so a service holds this, never one opened ledger.
#[async_trait]
pub trait LedgerAccess: Send + Sync {
    async fn ledger(&self) -> Result<Arc<UsageLedger>, LedgerError>;
}

/// A ledger that is already open.
#[async_trait]
impl LedgerAccess for Arc<UsageLedger> {
    async fn ledger(&self) -> Result<Arc<UsageLedger>, LedgerError> {
        Ok(Arc::clone(self))
    }
}

/// Stored session metadata by session id: the keys `title`, `agent`, `owner`, `visibility`, `sourceType`,
/// `sourceName`, `ownerSessionId`, `parentSessionId` and `id` are read. `None` for a session that cannot be read.
#[async_trait]
pub trait SessionMetadata: Send + Sync {
    async fn metadata(&self, session_id: &str) -> Option<Value>;
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// `isLeadVisibleRow({ sourceType: source, preview: source })`: rows of an internal run are hidden.
fn is_lead_visible(source: &str) -> bool {
    let mut row = Map::new();
    row.insert("sourceType".into(), json!(source));
    row.insert("preview".into(), json!(source));
    is_lead_visible_row(&row)
}

/// `agentIdOfHomeSession`: the agent id a home session id names, else empty.
fn agent_id_of_home_session(id: &str) -> String {
    id.strip_prefix("agent-home:").unwrap_or("").to_owned()
}

/// What internal run a source names; empty for the user's own conversation.
fn internal_kind(source: &str) -> String {
    let id = mixdog_js::js_trim(source).to_lowercase();
    if id == "session-title" || id == "effort-judge" {
        return id;
    }
    let hidden = !id.is_empty() && !is_lead_visible(&id);
    if hidden && (id == "exec" || !is_conversation_source(Some(&id))) { id } else { String::new() }
}

/// `openable` of `describeRequestSessions`: a stored session the user can open, given the request's
/// own `ownerSessionId`. `isLeadVisibleRow({ ...own, preview: 'x' })` reads the whole metadata row.
fn is_openable(own: &Value, request_owner: &str) -> bool {
    let Some(own) = own.as_object() else { return false };
    let source = own.get("sourceType").and_then(Value::as_str).unwrap_or("");
    let mut row = own.clone();
    row.insert("preview".into(), json!("x"));
    internal_kind(source).is_empty()
        && ((truthy(own.get("agent")) && (truthy(own.get("ownerSessionId")) || !request_owner.is_empty())) || is_lead_visible_row(&row))
}

pub struct UsageService {
    ledger: Arc<dyn LedgerAccess>,
    sessions: Arc<dyn SessionMetadata>,
    sources: Arc<dyn UsageSources>,
    accounts: AccountStore,
    providers: Vec<Arc<dyn OAuthProvider>>,
    dashboards: Arc<Dashboards>,
}

impl UsageService {
    pub fn new(
        ledger: Arc<dyn LedgerAccess>,
        sessions: Arc<dyn SessionMetadata>,
        sources: Arc<dyn UsageSources>,
        accounts: AccountStore,
        providers: Vec<Arc<dyn OAuthProvider>>,
        dashboards: Arc<Dashboards>,
    ) -> Arc<Self> {
        Arc::new(Self { ledger, sessions, sources, accounts, providers, dashboards })
    }

    async fn get_usage_requests(&self, options: Value) -> Result<Value, CoreError> {
        let options: UsageRequestsOptions = serde_json::from_value(options).map_err(|e| invalid("options", &e.to_string()))?;
        let ledger = self.ledger.ledger().await.map_err(|e| ledger_failure(e, DOMAIN))?;
        // Settled first, so a send's record is in the page requested after it.
        let mut page = ledger.get_usage_requests(options, now_ms()).await.map_err(|e| ledger_failure(e, DOMAIN))?;
        let requests = page["requests"].as_array().cloned().unwrap_or_default();
        page["requests"] = Value::Array(self.describe(requests).await);
        // The first page's sessions of the period (absent after it).
        if let Some(sessions) = page["sessions"].as_array().cloned() {
            page["sessions"] = Value::Array(self.describe_sessions(sessions).await);
        }
        Ok(page)
    }

    /// `describeRequestSessions`: the title/role/kind each request is named by, the label its account has in its
    /// provider's account pool and the email the account signed in with.
    async fn describe(&self, requests: Vec<Value>) -> Vec<Value> {
        let mut labels: Vec<(String, Value)> = Vec::new();
        let mut cache: Vec<(String, Option<Value>)> = Vec::new();
        let mut rosters: BTreeMap<String, Vec<Account>> = BTreeMap::new();
        let mut emails: BTreeMap<(String, String), String> = BTreeMap::new();
        let mut out = Vec::new();
        for mut request in requests {
            let s = |k: &str| request.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
            let (sid, owner, source) = (s("sessionId"), s("ownerSessionId"), s("sourceType"));
            let account_label = self.account_label(&mut rosters, &s("provider"), &s("account")).await;
            let account_email = self.account_email(&mut emails, &s("provider"), &s("account")).await;
            let key = format!("{sid}\u{0}{owner}\u{0}{source}");
            if !labels.iter().any(|(k, _)| *k == key) {
                let label = self.label(&mut cache, &sid, &owner, &source).await;
                labels.push((key.clone(), label));
            }
            let label = labels.iter().find(|(k, _)| *k == key).map(|(_, l)| l.clone()).unwrap_or_default();
            if let Some(map) = request.as_object_mut() {
                map.shift_remove("ownerSessionId");
                map.shift_remove("sourceType");
                map.insert("sessionTitle".into(), label["title"].clone());
                map.insert("agentRole".into(), label["role"].clone());
                map.insert("agent".into(), label["agent"].clone());
                map.insert("internalKind".into(), label.get("internalKind").cloned().unwrap_or(json!("")));
                map.insert("backgroundKind".into(), label.get("backgroundKind").cloned().unwrap_or(json!("")));
                map.insert("accountLabel".into(), json!(account_label));
                if !account_email.is_empty() {
                    map.insert("accountEmail".into(), json!(account_email));
                }
            }
            out.push(request);
        }
        out
    }

    /// The email `account`'s stored sign-in of `provider` names: empty when the provider has no sign-in or the
    /// credential names none. Each account's credential is read once per page.
    async fn account_email(&self, emails: &mut BTreeMap<(String, String), String>, provider: &str, account: &str) -> String {
        // Client mode: the request's account lives on the desktop, so this server's credential is another account's.
        if account.is_empty() || ProviderAdmin::model_proxy_client_mode() {
            return String::new();
        }
        let Some(oauth) = self.providers.iter().find(|p| p.id() == provider) else { return String::new() };
        let key = (provider.to_owned(), account.to_owned());
        if !emails.contains_key(&key) {
            let auth = oauth.describe(account).await;
            let email = auth.get("email").and_then(Value::as_str).map(mixdog_js::js_trim).unwrap_or("");
            emails.insert(key.clone(), mixdog_js::slice_utf16(email, 200));
        }
        emails[&key].clone()
    }

    /// The label `account` has in `provider`'s account pool roster, as `labelQuotaHistory` reads it: empty when it has
    /// none or is not in the roster. Each provider's roster is read once per page.
    async fn account_label(&self, rosters: &mut BTreeMap<String, Vec<Account>>, provider: &str, account: &str) -> String {
        if !ACCOUNT_PROVIDERS.contains(&provider) {
            return String::new();
        }
        if !rosters.contains_key(provider) {
            let pool = self.accounts.pool(provider).await.map(|p| p.accounts).unwrap_or_default();
            rosters.insert(provider.to_owned(), pool);
        }
        rosters[provider].iter().find(|r| r.id == account).and_then(|r| r.label.clone()).unwrap_or_default()
    }

    /// The sessions of the period a request log can be asked for, each named as its requests are:
    /// `{id, title, agent, agentRole, lastTs}`. The session of an internal run (a memory cycle, a
    /// title run) is not one of them: all of its own requests are internal and nothing stored opens it.
    async fn describe_sessions(&self, sessions: Vec<Value>) -> Vec<Value> {
        let mut cache: Vec<(String, Option<Value>)> = Vec::new();
        let mut out = Vec::new();
        for session in sessions {
            let id = session["sessionId"].as_str().unwrap_or("");
            let mut sources: Vec<&str> = session["sourceTypes"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            // Only its agents asked in the period: the session is named by its stored source.
            if sources.is_empty() {
                sources.push("");
            }
            let mut named = None;
            for source in sources {
                let label = self.label(&mut cache, id, "", source).await;
                if label.get("internalKind").is_none() {
                    named = Some(label);
                    break;
                }
            }
            if let Some(label) = named {
                out.push(json!({ "id": id, "title": label["title"], "agent": label["agent"], "agentRole": label["role"], "lastTs": session["lastTs"] }));
            }
        }
        out
    }

    async fn label(&self, cache: &mut Vec<(String, Option<Value>)>, sid: &str, owner: &str, source: &str) -> Value {
        let own = self.read(cache, sid).await;
        let own_source = own.as_ref().and_then(|o| o.get("sourceType")).and_then(Value::as_str).unwrap_or("");
        let kind = internal_kind(if source.is_empty() { own_source } else { source });
        let title_of = |meta: Option<&Value>, id: &str| -> String {
            match meta.and_then(|v| v.get("title")).and_then(Value::as_str).filter(|t| !t.is_empty()) {
                Some(t) => t.to_owned(),
                None => agent_id_of_home_session(id),
            }
        };
        let openable = own.as_ref().is_some_and(|o| is_openable(o, owner));
        if !kind.is_empty() && !openable {
            return json!({ "title": "", "role": "", "agent": false, "internalKind": kind });
        }
        let owner_id =
            own.as_ref().and_then(|o| o.get("ownerSessionId").and_then(Value::as_str)).filter(|o| !o.is_empty()).map_or(owner.to_owned(), str::to_owned);
        let mut label = json!({ "title": title_of(own.as_ref(), sid), "role": "", "agent": false });
        let own_is_agent = own.as_ref().is_none_or(|o| truthy(o.get("agent")));
        if !owner_id.is_empty() && owner_id != sid && own_is_agent {
            let owner_meta = self.read(cache, &owner_id).await;
            let role = own.as_ref().and_then(|o| o.get("agent")).filter(|a| truthy(Some(a))).cloned();
            label = json!({
                "title": title_of(owner_meta.as_ref(), &owner_id),
                "role": role.unwrap_or_else(|| json!("")),
                "agent": true,
            });
        }
        label["backgroundKind"] = json!(kind);
        label
    }

    async fn read(&self, cache: &mut Vec<(String, Option<Value>)>, id: &str) -> Option<Value> {
        if id.is_empty() {
            return None;
        }
        if let Some((_, v)) = cache.iter().find(|(k, _)| k == id) {
            return v.clone();
        }
        let v = self.sessions.metadata(id).await;
        cache.push((id.to_owned(), v.clone()));
        v
    }
}

#[async_trait]
impl DomainService for UsageService {
    async fn call(&self, req: CoreRequest) -> Result<Reply, CoreError> {
        let options = match req.params.get("options") {
            Some(v) if !v.is_null() => v.clone(),
            _ => json!({}),
        };
        let value = match req.method.as_str() {
            "usage/getUsageDashboard" => self.dashboards.get(&options, self.sources.as_ref(), &self.accounts).await.map_err(|f| f.into_core(DOMAIN))?,
            "usage/getUsageStats" => {
                let options: UsageStatsOptions = serde_json::from_value(options).map_err(|e| invalid("options", &e.to_string()))?;
                self.ledger
                    .ledger()
                    .await
                    .map_err(|e| ledger_failure(e, DOMAIN))?
                    .get_usage_stats(options, now_ms)
                    .await
                    .map_err(|e| ledger_failure(e, DOMAIN))?
            }
            "usage/getUsageRequests" => self.get_usage_requests(options).await?,
            other => return Err(wrong_method(DOMAIN, other)),
        };
        Ok(Reply::Value(value))
    }

    fn methods(&self) -> &'static [&'static str] {
        &["usage/getUsageDashboard", "usage/getUsageStats", "usage/getUsageRequests"]
    }

    fn notify(&self, _method: Method, _params: Value, _from: ConnectionId) -> Admit {
        Admit::Accepted
    }
}

#[cfg(test)]
mod session_usage_feature_tests;
