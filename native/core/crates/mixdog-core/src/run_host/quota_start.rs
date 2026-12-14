//! What quota auto-start asks of the provider layer (the `StartHost` of `quota_start_scheduler.rs`): the accounts of the
//! OAuth providers' rosters, a forced usage reading of each, and the one minimal request that starts an account's next
//! usage window.
//!
//! An account is sent its request on a model the user chose for its provider: the first of the configured routes that
//! names the provider, the Maintainer's route and its fallbacks ahead of the default preset's, the other agents' and the
//! stored presets'. A provider no route names is left alone, and only the windows that apply to that model count.

use std::sync::Arc;

use async_trait::async_trait;
use mixdog_agent::one_shot::{CallShape, OneShot, OneShotCall, PromptCache};
use mixdog_agent::tools::ToolEnv;
use mixdog_ai::accounts::{ACCOUNT_PROVIDERS, Pool, Usage, Window, policy};
use mixdog_ai::service::oauth_usage::RouteInfo;
use mixdog_ai::service::routes::{route_chain, route_identity};
use mixdog_core_api::domain::provider::{ProviderError, RequestOptions};
use mixdog_core_api::domain::retry::{Decision, JitterSamples, RetryDecider, RetryPolicy, RetryState, Verdict};
use mixdog_core_api::domain::tool::SurfaceKind;
use mixdog_core_api::ids::ThreadId;
use mixdog_core_config::config::agent_routes::route_of;
use mixdog_core_ports::ports::route_facts::RouteSender;
use mixdog_core_session::session::quota_start_scheduler::{StartHost, StartTarget, StartWindow};
use mixdog_protocol::TurnId;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::quota_usage::QuotaReadings;
use super::retry::{RandomJitter, TimerWait};
use super::summary_host::{AcpUsageScope, MAINTAINER_ROLE, NoApprovals, SummaryDeps};

/// What the request says. Its answer is read by nobody, and a wire that sends no output limit answers it in a word.
const SYSTEM: &str = "Answer in one word.";
const PROMPT: &str = "Reply with the one word OK and nothing else.";
const EFFORT: &str = "low";
/// The request's output limit.
const OUTPUT_TOKENS: u32 = 1;
/// The run identity of the request, which belongs to no session.
const RUN: &str = "quota-start";

/// One attempt on the wire: whatever it fails with is the request's answer. The scheduler looks at a failed account
/// once more itself, and nothing else repeats the request.
struct OneAttempt;

impl RetryDecider for OneAttempt {
    fn verdict(&self, error: &ProviderError, state: &RetryState, _: &RetryPolicy, _: JitterSamples) -> Decision {
        Decision { verdict: Verdict::Surface, next: state.after_failure(error.kind) }
    }
}

/// The model each provider's accounts are sent their request on, from the agent config `agent` (the file's `agent`
/// section): the first of the configured routes that names the provider. A provider switched off is named by none.
pub fn start_models(agent: &Map<String, Value>) -> Vec<(String, String)> {
    let agents = agent.get("agents").and_then(Value::as_object);
    let maintainer = agents.and_then(|agents| agents.get(MAINTAINER_ROLE));
    let others = agents.into_iter().flatten().filter(|(id, _)| id.as_str() != MAINTAINER_ROLE).map(|(_, route)| route);
    let presets = agent.get("presets").and_then(Value::as_array).into_iter().flatten();
    let switched_off =
        |provider: &str| agent.get("providers").and_then(|all| all.get(provider)).and_then(|own| own.get("enabled")) == Some(&Value::Bool(false));
    let mut models: Vec<(String, String)> = Vec::new();
    for candidate in maintainer.into_iter().chain(agent.get("default")).chain(others).chain(presets) {
        let Some(route) = route_of(agent, candidate) else { continue };
        for leaf in route_chain(&route).unwrap_or_default() {
            let (provider, model) = route_identity(&leaf);
            if provider.is_empty() || model.is_empty() || switched_off(&provider) || models.iter().any(|(named, _)| *named == provider) {
                continue;
            }
            models.push((provider, model));
        }
    }
    models
}

/// The windows of a usage reading that apply to `model`, as the scheduler judges them. A display-only window applies to
/// no model.
pub fn applying(windows: &[Value], model: &str) -> Vec<StartWindow> {
    windows
        .iter()
        .filter_map(|window| serde_json::from_value::<Window>(window.clone()).ok())
        .filter(|window| policy::quota_window_applies_to_model(window, model))
        .map(|window| StartWindow { used_pct: window.used_pct, reset_at: window.reset_at.map(|at| at as f64) })
        .collect()
}

/// The request that starts a window, and the model it goes out on.
#[async_trait]
pub trait StartPing: Send + Sync {
    /// [`start_models`] of the config as it is now.
    fn models(&self) -> Vec<(String, String)>;
    /// One minimal request on `account` of `provider`: one output token where the wire caps it, no prompt cache layer,
    /// low effort, no tool. It goes out once, on that account alone, and is recorded in the usage ledger as a one-shot
    /// is.
    async fn send(&self, provider: &str, account: &str, model: &str) -> Result<(), String>;
}

/// [`StartPing`] over the process's providers and the agents that serve a route.
pub struct RoutePings {
    deps: Arc<SummaryDeps>,
}

impl RoutePings {
    pub(crate) fn new(deps: Arc<SummaryDeps>) -> Arc<Self> {
        Arc::new(Self { deps })
    }
}

#[async_trait]
impl StartPing for RoutePings {
    fn models(&self) -> Vec<(String, String)> {
        start_models(&(self.deps.config)())
    }

    async fn send(&self, provider: &str, account: &str, model: &str) -> Result<(), String> {
        let deps = &self.deps;
        let adapter = match deps.facts.sender(Some(&Map::new()), provider).await? {
            Some(RouteSender::Provider(adapter)) => adapter,
            Some(RouteSender::Agent(agent)) => {
                let started_at = deps.clock.now_ms();
                let answer = agent.ask_under(account, model, Some(EFFORT), SYSTEM, PROMPT).await?;
                let scope =
                    AcpUsageScope { provider, model, effort: Some(EFFORT), account, session_id: None, owner_session_id: None, source_type: "", started_at };
                deps.record_acp_completion(scope, &answer).await;
                return Ok(());
            }
            None => return Err(format!("the provider is unavailable: {provider}")),
        };
        let tool_env = ToolEnv {
            thread_id: ThreadId::from(RUN),
            turn_id: TurnId::from(RUN),
            cwd: deps.data_dir.clone(),
            surface: SurfaceKind::Lead,
            io: deps.io,
            approvals: Arc::new(NoApprovals(deps.clock.clone())),
            files: deps.files.clone(),
            processes: deps.processes.clone(),
            progress: deps.progress.clone(),
            deadline_of: None,
            notify: None,
            review: None,
        };
        let one_shot = OneShot::standalone(
            deps.clock.clone(),
            Arc::new(RandomJitter),
            Arc::new(TimerWait),
            Arc::new(OneAttempt),
            tool_env,
            adapter,
            CancellationToken::new(),
        )
        .with_options(RequestOptions { account_pin: Some(account.to_owned()), ..RequestOptions::default() });
        // A wire sends the request's own limit, or its model's bounded by the request's: the one token is both.
        let call = OneShotCall {
            model: model.to_owned(),
            max_output_tokens: Some(OUTPUT_TOKENS),
            max_output_tokens_at_most: Some(OUTPUT_TOKENS),
            fast: false,
            shape: CallShape { request_kind: None, effort: EFFORT.to_owned(), retry_529: false, prompt_cache: PromptCache::Off },
        };
        one_shot.call_prompt(&call, SYSTEM, PROMPT).await.map(drop).map_err(|error| error.to_string())
    }
}

/// The accounts of `pool` a usage reading was stored for: its roster's, or with no account stored the provider's own
/// sign-in as `default`.
fn measured_accounts(pool: &Pool) -> Vec<String> {
    let measured = |usage: &Option<Usage>| usage.as_ref().is_some_and(|usage| !usage.windows.is_empty());
    if pool.accounts.is_empty() {
        return measured(&pool.implicit_usage).then(|| "default".to_owned()).into_iter().collect();
    }
    pool.accounts.iter().filter(|row| measured(&row.usage)).map(|row| row.id.clone()).collect()
}

/// The [`StartHost`] of the OAuth providers: every account of each roster that has stored quota windows.
pub struct RosterQuotaStart {
    readings: Arc<dyn QuotaReadings>,
    pings: Arc<dyn StartPing>,
}

impl RosterQuotaStart {
    pub fn new(readings: Arc<dyn QuotaReadings>, pings: Arc<dyn StartPing>) -> Self {
        Self { readings, pings }
    }
}

#[async_trait]
impl StartHost for RosterQuotaStart {
    async fn targets(&self) -> Result<Vec<StartTarget>, String> {
        let models = self.pings.models();
        let mut targets = Vec::new();
        for provider in ACCOUNT_PROVIDERS {
            let Some((_, model)) = models.iter().find(|(named, _)| named == provider) else { continue };
            let pool = self.readings.pool(provider).await?;
            let target = |account| StartTarget { provider: provider.to_owned(), account, model: model.clone(), pool: provider.to_owned() };
            targets.extend(measured_accounts(&pool).into_iter().map(target));
        }
        Ok(targets)
    }

    async fn windows(&self, target: &StartTarget) -> Result<Vec<StartWindow>, String> {
        let route = RouteInfo { provider: target.provider.clone(), model: String::new(), account_id: target.account.clone() };
        let reading = self.readings.forced(&route).await.ok_or_else(|| "the usage reading failed".to_owned())?;
        let windows = reading.get("quotaWindows").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        Ok(applying(windows, &target.model))
    }

    async fn ping(&self, target: &StartTarget) -> Result<(), String> {
        self.pings.send(&target.provider, &target.account, &target.model).await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use mixdog_agent::env::Clock;
    use mixdog_ai::accounts::Account;
    use mixdog_ai::providers::anthropic::{AnthropicCodec, AnthropicConfig, Flavor};
    use mixdog_ai::providers::compat::{CompatChatCodec, CompatConfig, CompatProfile};
    use mixdog_ai::providers::google::codec::GoogleCodec;
    use mixdog_ai::providers::google::traits::CatalogGoogleTraits;
    use mixdog_ai::registry::accounting::{UsageRow, UsageSink};
    use mixdog_core_api::domain::common::AbsPath;
    use mixdog_core_api::domain::keepalive::KeepaliveSchedule;
    use mixdog_core_api::domain::mock::{MockAttempt, MockFileService, MockProcessManager, MockProgress, MockProvider};
    use mixdog_core_api::domain::provider::{ErrorResponse, ModelRequest, ModelStream, ProviderAdapter, ProviderError, Usage as Spent, WireCodec, WireRequest};
    use mixdog_core_api::domain::retry::RetryPolicy;
    use mixdog_core_api::domain::tool::ToolIo;
    use mixdog_core_ports::ports::route_facts::{AgentAnswer, AgentAsk, RouteFacts};
    use mixdog_protocol::ProviderId;
    use serde_json::json;

    use super::*;

    fn config(value: Value) -> Map<String, Value> {
        mixdog_core_config::config::agent_routes::stored_file_of(&value)["agent"].as_object().unwrap().clone()
    }

    fn model_of<'a>(models: &'a [(String, String)], provider: &str) -> Option<&'a str> {
        models.iter().find(|(named, _)| named == provider).map(|(_, model)| model.as_str())
    }

    /// The Maintainer's route and its fallbacks decide first, then the default preset's, then the other agents' and the
    /// stored presets'; a provider nothing names has no model, and neither has one that is switched off.
    #[test]
    fn a_provider_is_pinged_on_the_first_configured_route_that_names_it() {
        let models = start_models(&config(json!({
            "providers": { "grok-oauth": { "enabled": false } },
            "default": "main",
            "presets": [
                { "id": "main", "name": "main", "provider": "anthropic-oauth", "model": "claude-opus",
                  "fallbacks": [{ "provider": "cursor-oauth", "model": "cursor-main" }] },
                { "id": "spare", "name": "spare", "provider": "devin-oauth", "model": "devin-spare" },
            ],
            "agents": {
                "worker": { "provider": "openai-oauth", "model": "gpt-worker",
                            "fallbacks": [{ "provider": "antigravity-oauth", "model": "gemini-worker" }, { "provider": "grok-oauth", "model": "grok-worker" }] },
                "maintainer": { "provider": "anthropic-oauth", "model": "claude-haiku",
                                "fallbacks": [{ "provider": "openai-oauth", "model": "gpt-mini" }] },
                "reviewer": "spare",
            },
        })));
        assert_eq!(model_of(&models, "anthropic-oauth"), Some("claude-haiku"), "the Maintainer's route ahead of the default preset");
        assert_eq!(model_of(&models, "openai-oauth"), Some("gpt-mini"), "the Maintainer's fallback ahead of another agent's route");
        assert_eq!(model_of(&models, "cursor-oauth"), Some("cursor-main"), "the default preset's fallback");
        assert_eq!(model_of(&models, "antigravity-oauth"), Some("gemini-worker"), "another agent's fallback");
        assert_eq!(model_of(&models, "devin-oauth"), Some("devin-spare"), "a preset an agent names, and a stored preset");
        assert_eq!(model_of(&models, "grok-oauth"), None, "a provider that is switched off");
        assert_eq!(model_of(&models, "mimo-oauth"), None, "a provider no route names");
        assert!(start_models(&config(json!({}))).is_empty());
    }

    /// Only the windows that gate the model count: one scoped to other models and a display-only one do not.
    #[test]
    fn only_the_windows_of_the_model_are_judged() {
        let reading = [
            json!({ "label": "5H", "usedPct": 0, "except": ["argon"] }),
            json!({ "label": "7D", "usedPct": 41.5, "resetAt": 1_800_000_500_000_i64 }),
            json!({ "label": "7D Opus", "usedPct": 0, "resetAt": 1_800_000_900_000_i64, "models": ["opus"] }),
            json!({ "label": "EXTRA", "usedPct": 0, "models": [] }),
        ];
        let shared = [StartWindow { used_pct: Some(0.0), reset_at: None }, StartWindow { used_pct: Some(41.5), reset_at: Some(1_800_000_500_000.0) }];
        assert_eq!(applying(&reading, "claude-haiku-4-5"), shared);
        let mut with_family = shared.to_vec();
        with_family.push(StartWindow { used_pct: Some(0.0), reset_at: Some(1_800_000_900_000.0) });
        assert_eq!(applying(&reading, "claude-opus-4-5"), with_family);
    }

    /// The roster and the readings of two providers, and what was asked of them.
    #[derive(Default)]
    struct Readings {
        pools: HashMap<&'static str, Pool>,
        forced: Mutex<Vec<(String, String)>>,
        reading: Option<Value>,
    }

    #[async_trait]
    impl QuotaReadings for Readings {
        async fn pool(&self, provider: &str) -> Result<Pool, String> {
            Ok(self.pools.get(provider).cloned().unwrap_or_default())
        }
        async fn forced(&self, route: &RouteInfo) -> Option<Value> {
            self.forced.lock().unwrap().push((route.provider.clone(), route.account_id.clone()));
            self.reading.clone()
        }
    }

    /// The models of a config, and the requests sent.
    struct Pings {
        models: Vec<(String, String)>,
        sent: Mutex<Vec<(String, String, String)>>,
    }

    #[async_trait]
    impl StartPing for Pings {
        fn models(&self) -> Vec<(String, String)> {
            self.models.clone()
        }
        async fn send(&self, provider: &str, account: &str, model: &str) -> Result<(), String> {
            self.sent.lock().unwrap().push((provider.to_owned(), account.to_owned(), model.to_owned()));
            Ok(())
        }
    }

    fn measured(id: &str) -> Account {
        let usage = Usage { windows: vec![Window { label: "5H".into(), used_pct: Some(3.0), ..Window::default() }], checked_at: 1 };
        Account { usage: Some(usage), ..Account::new(id) }
    }

    /// Every roster account with stored windows of a provider a route names, the provider's own sign-in where it has no
    /// roster; an account never measured and a provider no route names are left alone. The reading is forced, of that
    /// account, and the request goes out on it on the route's model.
    #[tokio::test]
    async fn the_targets_are_the_measured_accounts_of_the_providers_a_route_names() {
        let own_sign_in = Pool { implicit_usage: measured("default").usage, ..Pool::default() };
        let readings = Arc::new(Readings {
            pools: HashMap::from([
                ("anthropic-oauth", Pool { accounts: vec![measured("a1"), Account::new("a2"), measured("a3")], ..Pool::default() }),
                ("openai-oauth", own_sign_in.clone()),
                ("grok-oauth", own_sign_in),
                ("cursor-oauth", Pool::default()),
            ]),
            forced: Mutex::default(),
            reading: Some(json!({ "quotaWindows": [
                { "label": "5H", "usedPct": 0 },
                { "label": "7D Opus", "usedPct": 9, "resetAt": 1_800_000_900_000_i64, "models": ["opus"] },
            ] })),
        });
        let route = |provider: &str, model: &str| (provider.to_owned(), model.to_owned());
        let pings = Arc::new(Pings {
            models: vec![route("anthropic-oauth", "claude-haiku"), route("openai-oauth", "gpt-mini"), route("cursor-oauth", "cursor-main")],
            sent: Mutex::default(),
        });
        let host = RosterQuotaStart::new(readings.clone(), pings.clone());
        // A roster's accounts are of the pool their provider names.
        let target = |provider: &str, account: &str, model: &str| StartTarget {
            provider: provider.into(),
            account: account.into(),
            model: model.into(),
            pool: provider.into(),
        };

        let targets = host.targets().await.unwrap();

        assert_eq!(
            targets,
            [target("openai-oauth", "default", "gpt-mini"), target("anthropic-oauth", "a1", "claude-haiku"), target("anthropic-oauth", "a3", "claude-haiku")]
        );
        assert_eq!(host.windows(&targets[2]).await.unwrap(), [StartWindow { used_pct: Some(0.0), reset_at: None }]);
        assert_eq!(*readings.forced.lock().unwrap(), [("anthropic-oauth".to_owned(), "a3".to_owned())]);
        host.ping(&targets[2]).await.unwrap();
        assert_eq!(*pings.sent.lock().unwrap(), [("anthropic-oauth".to_owned(), "a3".to_owned(), "claude-haiku".to_owned())]);

        let failing = RosterQuotaStart::new(Arc::new(Readings::default()), pings);
        assert_eq!(failing.windows(&targets[0]).await, Err("the usage reading failed".to_owned()));
    }

    struct FixedClock;
    impl Clock for FixedClock {
        fn now_ms(&self) -> i64 {
            1_700_000_000_000
        }
    }

    #[derive(Default)]
    struct RecordingLedger(Mutex<Vec<UsageRow>>);
    #[async_trait]
    impl UsageSink for RecordingLedger {
        async fn record_queued(&self, row: UsageRow) -> Result<(), String> {
            self.0.lock().unwrap().push(row);
            Ok(())
        }
    }

    /// Records the requests it is sent, then answers from the mock script.
    struct Recording {
        inner: MockProvider,
        sent: Mutex<Vec<ModelRequest>>,
    }
    #[async_trait]
    impl ProviderAdapter for Recording {
        fn release_send(&self, _group: &str) {}
        fn id(&self) -> &ProviderId {
            self.inner.id()
        }
        fn codec(&self) -> &dyn WireCodec {
            self.inner.codec()
        }
        fn retry_policy(&self) -> &RetryPolicy {
            self.inner.retry_policy()
        }
        fn keepalive(&self) -> &KeepaliveSchedule {
            self.inner.keepalive()
        }
        async fn attempt(&self, request: Arc<ModelRequest>) -> Result<Box<dyn ModelStream>, ProviderError> {
            self.sent.lock().unwrap().push((*request).clone());
            self.inner.attempt(request).await
        }
    }

    /// An agent that answers under the account it is named, and no other way.
    #[derive(Default)]
    struct PooledAgent(Mutex<Vec<(String, String, Option<String>)>>);
    #[async_trait]
    impl AgentAsk for PooledAgent {
        async fn ask(&self, _: &str, _: Option<&str>, _: &str, _: &str) -> Result<AgentAnswer, String> {
            unreachable!("a window is started under a named account")
        }
        async fn ask_under(&self, account: &str, model: &str, effort: Option<&str>, _: &str, _: &str) -> Result<AgentAnswer, String> {
            self.0.lock().unwrap().push((account.to_owned(), model.to_owned(), effort.map(str::to_owned)));
            Ok(AgentAnswer {
                text: "OK".into(),
                stop_reason: Some("end_turn".into()),
                usage: Some(Spent { input_tokens: 90, output_tokens: 2, ..Spent::default() }),
                input_excludes_cache: false,
            })
        }
    }

    /// `provider`: the recording provider; `acp-agent`: the agent; anything else: nobody.
    struct Senders {
        provider: Arc<Recording>,
        agent: Arc<PooledAgent>,
    }
    #[async_trait]
    impl RouteFacts for Senders {
        fn is_known(&self, _: &str, _: &Map<String, Value>) -> bool {
            true
        }
        async fn ensure_ready(&self, _: &Map<String, Value>, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn model_meta(&self, _: &str, _: &str) -> Value {
            Value::Null
        }
        fn window_meta(&self, _: &str, _: &str, _: &Value) -> Option<Value> {
            None
        }
        fn catalog_knows(&self, _: &str, _: &str) -> bool {
            false
        }
        fn fast_capable(&self, _: &str, _: &Value, _: Option<&str>, _: &Value) -> bool {
            false
        }
        fn ultrafast_capable(&self, _: &str, _: &Value) -> bool {
            false
        }
        async fn sender(&self, _: Option<&Map<String, Value>>, provider: &str) -> Result<Option<RouteSender>, String> {
            Ok(match provider {
                "provider" => Some(RouteSender::Provider(self.provider.clone())),
                "acp-agent" => Some(RouteSender::Agent(self.agent.clone())),
                _ => None,
            })
        }
    }

    /// The pings over a provider whose attempts play `script` out, an agent and a ledger.
    struct Rig {
        pings: Arc<RoutePings>,
        provider: Arc<Recording>,
        agent: Arc<PooledAgent>,
        ledger: Arc<RecordingLedger>,
        _dir: tempfile::TempDir,
    }

    async fn rig(script: impl IntoIterator<Item = MockAttempt>) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let tokens = mixdog_rt::testing::tokens();
        let provider = Arc::new(Recording { inner: MockProvider::new(script), sent: Mutex::default() });
        let (agent, ledger) = (Arc::new(PooledAgent::default()), Arc::new(RecordingLedger::default()));
        let pings = RoutePings::new(Arc::new(SummaryDeps {
            facts: Arc::new(Senders { provider: provider.clone(), agent: agent.clone() }),
            catalog: crate::run_host::compaction_world::tests::cold_catalog(dir.path()).await,
            config: Arc::new(|| config(json!({ "agents": { "maintainer": { "provider": "openai-oauth", "model": "gpt-mini" } } }))),
            env: Arc::new(|_| None),
            clock: Arc::new(FixedClock),
            data_dir: AbsPath::new(dir.path()).unwrap(),
            files: Arc::new(MockFileService::default()),
            processes: Arc::new(MockProcessManager::default()),
            progress: Arc::new(MockProgress::default()),
            io: ToolIo { interactive: tokens.interactive_io, durability: tokens.durability_io, maintenance: tokens.maintenance_io },
            ledger: {
                let ledger = ledger.clone();
                Arc::new(move || Some(ledger.clone() as Arc<dyn UsageSink>))
            },
        }));
        Rig { pings, provider, agent, ledger, _dir: dir }
    }

    fn answer() -> MockAttempt {
        MockAttempt::Body(b"t:OK\ndone\n".to_vec())
    }

    /// A request the provider fails is the request's answer: it is not sent again, though the provider would have
    /// answered the next.
    #[tokio::test]
    async fn a_request_the_provider_fails_is_sent_once() {
        let unavailable = ErrorResponse { status: Some(500), headers: Vec::new(), body: Vec::new() };
        let rig = rig([MockAttempt::Rejected(unavailable), answer()]).await;

        let sent = rig.pings.send("provider", "acct-2", "mock-model").await;

        assert!(sent.is_err(), "{sent:?}");
        assert_eq!(rig.provider.sent.lock().unwrap().len(), 1);
    }

    /// The one output token is on every wire that sends a limit, whichever of the request's limits the wire reads: its
    /// own, or its model's bounded by the request.
    #[tokio::test]
    async fn the_request_is_capped_at_one_output_token_on_each_wire_that_sends_a_limit() {
        let rig = rig([answer(), answer(), answer(), answer()]).await;
        for model in ["claude-haiku-4-5", "claude-sonnet-4-5", "gemini-3-pro", "mimo-v2"] {
            rig.pings.send("provider", "acct-2", model).await.unwrap();
        }
        let sent = rig.provider.sent.lock().unwrap();
        let body = |wire: WireRequest| serde_json::from_slice::<Value>(&wire.body).unwrap();

        let anthropic = AnthropicCodec::new(Flavor::OAuth, AnthropicConfig::new(Arc::new(|_: &str| None)));
        assert_eq!(body(anthropic.encode(&sent[0]).unwrap())["max_tokens"], 1);
        let antigravity = GoogleCodec::antigravity("https://antigravity.invalid", "project", "1.0.0", Arc::new(CatalogGoogleTraits(Vec::new())));
        assert_eq!(antigravity.build_inner(&sent[1]).unwrap()["generationConfig"]["maxOutputTokens"], 1, "a Claude model of the gateway");
        assert_eq!(antigravity.build_inner(&sent[2]).unwrap()["generationConfig"]["maxOutputTokens"], 1, "a Gemini model");
        let chat = CompatChatCodec::new(CompatProfile::mimo_oauth(), CompatConfig::default());
        assert_eq!(body(chat.encode(&sent[3]).unwrap())["max_completion_tokens"], 1);
    }

    /// A provider's account is sent one request fixed to it: one output token, low effort, no tool, no prompt cache layer
    /// marked.
    #[tokio::test]
    async fn the_request_is_minimal_and_goes_out_on_the_named_account() {
        let Rig { pings, provider, _dir, .. } = rig([answer()]).await;
        assert_eq!(pings.models(), [("openai-oauth".to_owned(), "gpt-mini".to_owned())]);

        pings.send("provider", "acct-2", "mock-model").await.unwrap();

        let sent = provider.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        let (request, options) = (&sent[0], &sent[0].options);
        assert_eq!((request.model.as_str(), request.tools.len()), ("mock-model", 0));
        assert_eq!(options.account_pin.as_deref(), Some("acct-2"));
        assert_eq!(options.max_output_tokens_override, Some(1));
        assert_eq!(options.effort.as_deref(), Some("low"));
        assert_eq!(options.model_parameters, Some(json!({ "cacheStrategy": { "tools": "none", "system": "none", "tier3": "none", "messages": "none" } })));
        assert_eq!((options.session_id.as_deref(), options.request_kind.as_deref()), (None, None), "no session's request");
        drop(sent);

        assert_eq!(pings.send("nobody", "default", "m").await, Err("the provider is unavailable: nobody".to_owned()));
    }

    /// An agent's account is asked under that account at low effort, and what the answer used is a ledger row of that
    /// account.
    #[tokio::test]
    async fn an_agents_request_is_asked_under_the_named_account_and_recorded_under_it() {
        let rig = rig([]).await;

        rig.pings.send("acp-agent", "acct-3", "agent-model").await.unwrap();

        assert_eq!(*rig.agent.0.lock().unwrap(), [("acct-3".to_owned(), "agent-model".to_owned(), Some("low".to_owned()))]);
        let rows = rig.ledger.0.lock().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].provider.as_str(), rows[0].model.as_str(), rows[0].session_id.as_str()), ("acp-agent", "agent-model", ""));
        assert_eq!(rows[0].account, "acct-3");
        assert_eq!((rows[0].input, rows[0].output), (90.0, 2.0));
    }
}
