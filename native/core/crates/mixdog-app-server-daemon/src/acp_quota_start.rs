//! Quota auto-start over the ACP agents (a `StartHost` of `quota_start_scheduler.rs`): every pool account of each agent
//! whose CLI reports a quota of its own is read through that CLI under the account, and is sent its request as a one-off
//! question under the same account. An agent that reads its quota from another's report shares that quota: it is started
//! with the other's accounts and never sent a request of its own. An account is named with the pool the CLI is started
//! from, so the scheduler sends it one request in a pass whether the agent or the pool's own provider lists it first.

use std::sync::Arc;

use async_trait::async_trait;
use mixdog_acp::agents::report_windows;
use mixdog_acp::pool::PoolAccount;
use mixdog_acp::preset::AgentPreset;
use mixdog_core::run_host::quota_start::StartPing;
use mixdog_core::run_host::quota_start::applying;
use mixdog_core_session::session::quota_start_scheduler::StartHost;
use mixdog_core_session::session::quota_start_scheduler::StartTarget;
use mixdog_core_session::session::quota_start_scheduler::StartWindow;

use crate::acp_usage::AgentQuotas;
use crate::acp_usage::reports_own_usage;

pub struct AgentQuotaStart {
    quotas: Arc<dyn AgentQuotas>,
    pings: Arc<dyn StartPing>,
}

impl AgentQuotaStart {
    pub fn new(quotas: Arc<dyn AgentQuotas>, pings: Arc<dyn StartPing>) -> Self {
        Self { quotas, pings }
    }

    /// The agents that report a quota of their own.
    fn metered(&self) -> impl Iterator<Item = AgentPreset> {
        self.quotas.presets().into_iter().filter(reports_own_usage)
    }
}

#[async_trait]
impl StartHost for AgentQuotaStart {
    async fn targets(&self) -> Result<Vec<StartTarget>, String> {
        let models = self.pings.models();
        let mut targets = Vec::new();
        for preset in self.metered() {
            let Some((_, model)) = models.iter().find(|(provider, _)| *provider == preset.provider) else { continue };
            // The first pass may run before anything looked at the CLI: it is looked at here, not taken as signed out.
            if !self.quotas.reports_checked(&preset).await {
                continue;
            }
            // The accounts are those of the pool the CLI is started from, which that pool's own provider lists too.
            let pool = preset.quirks.account_pool.as_ref().unwrap_or(&preset.provider);
            let target =
                |account: PoolAccount| StartTarget { provider: preset.provider.clone(), account: account.id, model: model.clone(), pool: pool.clone() };
            targets.extend(self.quotas.accounts(&preset).await.into_iter().map(target));
        }
        Ok(targets)
    }

    async fn windows(&self, target: &StartTarget) -> Result<Vec<StartWindow>, String> {
        let preset =
            self.metered().find(|preset| preset.provider == target.provider).ok_or_else(|| format!("no agent reports the quota of {}", target.provider))?;
        match self.quotas.read(&preset, Some(&target.account)).await {
            Some(Ok(report)) => Ok(applying(&report_windows(&report), &target.model)),
            Some(Err(why)) => Err(why),
            None => Err(format!("{}'s CLI cannot be asked its quota now", preset.label)),
        }
    }

    async fn ping(&self, target: &StartTarget) -> Result<(), String> {
        self.pings.send(&target.provider, &target.account, &target.model).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering;

    use mixdog_acp::agents::AccountTold;
    use mixdog_ai::accounts::Account;
    use mixdog_ai::accounts::Pool;
    use mixdog_ai::accounts::Usage;
    use mixdog_ai::accounts::Window;
    use mixdog_ai::service::oauth_usage::RouteInfo;
    use mixdog_core::run_host::quota_start::RosterQuotaStart;
    use mixdog_core::run_host::quota_usage::QuotaReadings;
    use mixdog_core_session::session::quota_resume_scheduler::ResumeClock;
    use mixdog_core_session::session::quota_start_scheduler::QuotaStartScheduler;
    use serde_json::Value;
    use serde_json::json;

    use super::*;

    /// The shipped agents, the CLI's pool of two accounts, and each account's report.
    struct Cli {
        ready: AtomicBool,
        /// Each account read, in order.
        read: Mutex<Vec<String>>,
        reports: Vec<(&'static str, Option<Result<Value, String>>)>,
    }

    #[async_trait]
    impl AgentQuotas for Cli {
        fn presets(&self) -> Vec<AgentPreset> {
            crate::acp_tools::builtin_presets()
        }

        fn reports(&self, preset: &AgentPreset) -> bool {
            preset.id == "antigravity-cli" && self.ready.load(Ordering::SeqCst)
        }

        fn in_use(&self, _: &AgentPreset) -> bool {
            false
        }

        async fn accounts(&self, preset: &AgentPreset) -> Vec<PoolAccount> {
            assert_eq!(preset.id, "antigravity-cli", "only the agent that reports its own quota is asked its accounts");
            self.reports.iter().map(|(id, _)| PoolAccount { id: (*id).to_owned(), email: format!("{id}@example.com") }).collect()
        }

        async fn read(&self, preset: &AgentPreset, account: Option<&str>) -> Option<Result<Value, String>> {
            assert_eq!(preset.id, "antigravity-cli");
            let account = account.expect("a named account");
            self.read.lock().unwrap().push(account.to_owned());
            self.reports.iter().find(|(id, _)| *id == account).expect("an account of the pool").1.clone()
        }

        fn on_account_change(&self, _: Arc<AccountTold>) {}
    }

    /// The models of the configured routes, and the requests sent.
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

    /// What `agy --print /usage --output-format json` reports (`command.data`): a Gemini pair in use and a Claude/GPT
    /// week nothing was used of.
    fn report() -> Value {
        json!({ "groups": [
            { "name": "Gemini Models", "buckets": [
                { "id": "gemini-weekly", "name": "Weekly Limit Remaining", "window": "weekly", "remaining_fraction": 0.75, "reset_time": "2030-01-08T00:00:00Z" },
                { "id": "gemini-5h", "name": "Five Hour Limit Remaining", "window": "5h", "remaining_fraction": 0.5, "reset_time": "2030-01-01T05:00:00Z" },
            ] },
            { "name": "Claude and GPT models", "buckets": [
                { "id": "3p-weekly", "name": "Weekly Limit Remaining", "window": "weekly", "remaining_fraction": 1, "reset_time": "2030-01-08T03:00:00Z" },
            ] },
        ] })
    }

    fn rig(ready: bool, routes: &[(&str, &str)]) -> (AgentQuotaStart, Arc<Cli>, Arc<Pings>) {
        let cli = Arc::new(Cli {
            ready: AtomicBool::new(ready),
            read: Mutex::default(),
            reports: vec![("default", Some(Ok(report()))), ("acct-2", Some(Err("agy exited with 1".to_owned()))), ("acct-3", None)],
        });
        let models = routes.iter().map(|(provider, model)| ((*provider).to_owned(), (*model).to_owned())).collect();
        let pings = Arc::new(Pings { models, sent: Mutex::default() });
        (AgentQuotaStart::new(cli.clone(), pings.clone()), cli, pings)
    }

    /// An account of the CLI, of the pool the CLI is started from.
    fn target(account: &str) -> StartTarget {
        StartTarget { provider: "acp-antigravity-cli".into(), account: account.into(), model: "claude-sonnet-5".into(), pool: "antigravity-oauth".into() }
    }

    /// The roster of the pool the CLI is started from: two accounts with stored windows, each read idle.
    struct Roster;

    #[async_trait]
    impl QuotaReadings for Roster {
        async fn pool(&self, provider: &str) -> Result<Pool, String> {
            let measured = |id: &str| {
                let usage = Usage { windows: vec![Window { label: "5H".into(), used_pct: Some(3.0), ..Window::default() }], checked_at: 1 };
                Account { usage: Some(usage), ..Account::new(id) }
            };
            Ok(if provider == "antigravity-oauth" { Pool { accounts: vec![measured("u1"), measured("u2")], ..Pool::default() } } else { Pool::default() })
        }

        async fn forced(&self, _: &RouteInfo) -> Option<Value> {
            Some(json!({ "quotaWindows": [{ "label": "5H", "usedPct": 0 }] }))
        }
    }

    /// A clock that stands still and waits for nothing.
    struct Still;

    #[async_trait]
    impl ResumeClock for Still {
        fn now_ms(&self) -> f64 {
            1_800_000_000_000.0
        }

        async fn sleep(&self, _: u64) {}
    }

    /// The pool's own provider and the CLI started from the pool are both on a route, and every window of both is idle:
    /// a pass sends each account of the pool one request, the provider's, and none through the CLI, whose windows it
    /// still reads.
    #[tokio::test]
    async fn an_account_the_pools_provider_and_its_cli_both_list_is_sent_one_request_in_a_pass() {
        let cli = Arc::new(Cli { ready: AtomicBool::new(true), read: Mutex::default(), reports: vec![("u1", Some(Ok(report()))), ("u2", Some(Ok(report())))] });
        let route = |provider: &str, model: &str| (provider.to_owned(), model.to_owned());
        let models = vec![route("antigravity-oauth", "gemini-4-neon"), route("acp-antigravity-cli", "claude-sonnet-5")];
        let pings = Arc::new(Pings { models, sent: Mutex::default() });
        let hosts: Vec<Arc<dyn StartHost>> =
            vec![Arc::new(RosterQuotaStart::new(Arc::new(Roster), pings.clone())), Arc::new(AgentQuotaStart::new(cli.clone(), pings.clone()))];
        let (_config, changes) = tokio::sync::watch::channel(0);
        let scheduler = QuotaStartScheduler::new(hosts, Arc::new(Still), Arc::new(|| true), changes, Arc::new(|_: &str| {}));

        scheduler.tick().await;

        assert_eq!(*cli.read.lock().unwrap(), ["u1", "u2"]);
        let sent = |account: &str| ("antigravity-oauth".to_owned(), account.to_owned(), "gemini-4-neon".to_owned());
        assert_eq!(*pings.sent.lock().unwrap(), [sent("u1"), sent("u2")]);
    }

    /// Every account of the pool the CLI is started from, on the model of the CLI's own route. The server that reads the
    /// same quota through the CLI's report is no target, whatever route names it; neither is a CLI no route names or one
    /// that cannot be asked.
    #[tokio::test]
    async fn the_targets_are_the_pool_accounts_of_the_agent_that_reports_its_own_quota() {
        let both = [("acp-antigravity", "gemini-4-neon"), ("acp-antigravity-cli", "claude-sonnet-5")];
        let (host, ..) = rig(true, &both);
        assert_eq!(host.targets().await.unwrap(), [target("default"), target("acct-2"), target("acct-3")]);

        let (host, ..) = rig(true, &both[..1]);
        assert!(host.targets().await.unwrap().is_empty(), "only the server is on a route");
        let (host, ..) = rig(false, &both);
        assert!(host.targets().await.unwrap().is_empty(), "the CLI is not signed in");
    }

    /// An account's windows are read through the CLI under that account, and only those of the target's model count: the
    /// Gemini pair meters no Claude model. A report that failed, and a CLI that cannot be asked, fail the reading.
    #[tokio::test]
    async fn an_accounts_windows_are_read_under_it_and_its_request_goes_out_under_it() {
        let (host, cli, pings) = rig(true, &[("acp-antigravity-cli", "claude-sonnet-5")]);

        // 2030-01-08T03:00:00Z.
        assert_eq!(host.windows(&target("default")).await.unwrap(), [StartWindow { used_pct: Some(0.0), reset_at: Some(1_894_071_600_000.0) }]);
        assert_eq!(host.windows(&target("acct-2")).await, Err("agy exited with 1".to_owned()));
        assert_eq!(host.windows(&target("acct-3")).await, Err("Antigravity's CLI cannot be asked its quota now".to_owned()));
        assert_eq!(*cli.read.lock().unwrap(), ["default", "acct-2", "acct-3"]);
        let server = StartTarget { provider: "acp-antigravity".into(), ..target("default") };
        assert_eq!(host.windows(&server).await, Err("no agent reports the quota of acp-antigravity".to_owned()));

        host.ping(&target("acct-2")).await.unwrap();
        assert_eq!(*pings.sent.lock().unwrap(), [("acp-antigravity-cli".to_owned(), "acct-2".to_owned(), "claude-sonnet-5".to_owned())]);
    }
}
