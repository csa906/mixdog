use std::sync::Mutex;

use mixdog_core_api::mock::MockStatePublisher;
use mixdog_protocol::SectionName;
use serde_json::Value;
use serde_json::json;

use super::*;
use crate::config::ConfigLanes;

struct MockHost {
    external: Mutex<External>,
    prepare_error: Mutex<Option<String>>,
    calls: Mutex<Vec<Value>>,
    tick: watch::Sender<u64>,
    /// The secret store the keyless search keys go to, as the real host's does.
    secrets: mixdog_secrets::MemoryStore,
}

impl MockHost {
    fn new(external: External) -> Arc<Self> {
        Arc::new(Self {
            external: Mutex::new(external),
            prepare_error: Mutex::default(),
            calls: Mutex::default(),
            tick: watch::channel(0).0,
            secrets: mixdog_secrets::MemoryStore::default(),
        })
    }

    fn record(&self, call: Value) {
        self.calls.lock().unwrap().push(call);
    }
}

#[async_trait]
impl ToolModulesHost for MockHost {
    async fn external(&self) -> External {
        self.external.lock().unwrap().clone()
    }

    fn changes(&self) -> watch::Receiver<u64> {
        self.tick.subscribe()
    }

    async fn prepare_builtin_feature(&self, name: &str, engines: Option<&[String]>) -> Result<Option<Value>, String> {
        self.record(match engines {
            Some(engines) => json!(["prepare", name, { "engines": engines }]),
            None => json!(["prepare", name]),
        });
        if let Some(error) = self.prepare_error.lock().unwrap().clone() {
            return Err(error);
        }
        Ok(None)
    }

    async fn stop_local_provider_server(&self) {
        self.record(json!(["stopServer"]));
    }

    async fn sync_local_provider_registry(&self, enabled: bool) {
        self.record(json!(["syncRegistry", enabled]));
    }

    async fn shutdown_effort_judge(&self) {
        // Node's call goes to the real judge client, which the recorder does not observe.
    }

    async fn save_effort_judge_key(&self, key: &str) -> Result<(), String> {
        self.record(json!(["saveJudgeKey", key]));
        Ok(())
    }

    async fn apply_effort_judge(&self, model: Option<String>) {
        self.record(json!(["applyJudge", model]));
    }

    async fn save_keyless_search_key(&self, engine: &str, key: &str) -> Result<(), String> {
        host::save_keyless_search_key(&self.secrets, engine, key).await
    }

    async fn keyless_search_keys_saved(&self) -> Vec<&'static str> {
        host::keyless_search_keys_saved(&self.secrets).await
    }

    fn invalidate_context_status_cache(&self) {
        self.record(json!(["invalidateContext"]));
    }

    fn invalidate_pre_session_tool_surface(&self) {
        self.record(json!(["invalidateSurface"]));
    }
}

fn lanes() -> ConfigLanes {
    let tokens = mixdog_rt::testing::tokens();
    ConfigLanes { read: tokens.interactive_io, write: tokens.durability_io }
}

async fn service(
    dir: &tempfile::TempDir,
    config: Option<&Value>,
    external: External,
    env: FeatureEnv,
) -> (Arc<ToolModules>, Arc<MockHost>, Arc<MockStatePublisher>, Config, CancellationToken) {
    let path = dir.path().join("mixdog-config.json");
    if let Some(config) = config {
        // The recorded configs are Node's flat agent config; on disk it is the `agent` section.
        std::fs::write(&path, serde_json::to_vec(&json!({ "agent": config })).unwrap()).unwrap();
    }
    let publisher = Arc::new(MockStatePublisher::default());
    let (config, _) = Config::open(path, publisher.clone(), lanes()).await.unwrap();
    let host = MockHost::new(external);
    let cancel = CancellationToken::new();
    let modules = ToolModules::with_env(config.clone(), host.clone(), publisher.clone(), cancel.clone(), env);
    (modules, host, publisher, config, cancel)
}

fn tool_modules_frames(publisher: &MockStatePublisher) -> usize {
    publisher.published().iter().filter(|(section, _, _)| *section == SectionName::ToolModules).count()
}

#[tokio::test]
async fn explicit_enable_does_not_accept_runtime_display_status_as_verification() {
    let dir = tempfile::tempdir().unwrap();
    let (modules, host, _, _, cancel) = service(&dir, None, plain_external(), Arc::new(|_| None)).await;
    *host.prepare_error.lock().unwrap() = Some("runtime verification failed".into());
    let error = modules.set_builtin_tool_enabled("localProvider", true).await.unwrap_err();
    assert_eq!(error.to_string(), "runtime verification failed");
    assert_eq!(modules.settings().await["localProvider"]["enabled"], false);
    assert_eq!(*host.calls.lock().unwrap(), [json!(["prepare", "localProvider"])]);
    cancel.cancel();
}

#[tokio::test]
async fn runtime_completion_activates_unless_off_was_saved_after_the_start() {
    use mixdog_services::local_provider::provider::ToolSettings;

    for concurrent_off in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (modules, host, _, config, cancel) = service(&dir, None, plain_external(), Arc::new(|_| None)).await;
        let epoch = modules.runtime_activation_epoch();
        if concurrent_off {
            modules.set_builtin_tool_enabled("localProvider", false).await.unwrap();
        }
        modules.runtime_installed(epoch).await.unwrap();
        let settings = modules.settings().await;
        assert_eq!(settings["localProvider"]["installed"], true);
        assert_eq!(settings["localProvider"]["enabled"], !concurrent_off);
        assert_eq!(config.agent()["providers"]["mixdog-local"]["enabled"], !concurrent_off);
        let calls = host.calls.lock().unwrap().clone();
        let expected = if concurrent_off { vec![json!(["stopServer"]), json!(["syncRegistry", false])] } else { vec![json!(["syncRegistry", true])] };
        assert_eq!(calls, expected);
        cancel.cancel();
    }
}

#[tokio::test]
async fn the_effort_judge_setting_outranks_the_environment_and_keeps_its_key_out_of_the_config() {
    let dir = tempfile::tempdir().unwrap();
    let env: FeatureEnv = Arc::new(|name| match name {
        "MIXDOG_EFFORT_JUDGE_REMOTE" => Some("jev-env".into()),
        "MIXDOG_FEATURE_AUTO_EFFORT" => Some("1".into()),
        _ => None,
    });
    let (modules, host, _, config, cancel) = service(&dir, None, plain_external(), env).await;
    modules.sync_effort_judge().await;

    let error = modules.set_effort_judge("jev 1", Some("k")).await.unwrap_err();
    assert!(matches!(error, ToolModulesError::InvalidArgument(_)), "{error}");
    modules.set_effort_judge(" typesafe/jev-1.14.0 ", Some(" k ")).await.unwrap();
    assert_eq!(config.agent()["effortJudge"], "typesafe/jev-1.14.0");
    assert!(!Value::Object(config.agent()).to_string().contains("\"k\""), "the key is never in the config");
    // No key: the saved one stays.
    modules.set_effort_judge("jev-2", None).await.unwrap();
    // Back to local with Auto on: the key is forgotten and the local model fetched.
    modules.set_effort_judge("local", Some("")).await.unwrap();
    assert_eq!(config.agent()["effortJudge"], "local");
    assert_eq!(
        *host.calls.lock().unwrap(),
        [
            json!(["applyJudge", "jev-env"]),
            json!(["saveJudgeKey", "k"]),
            json!(["applyJudge", "typesafe/jev-1.14.0"]),
            json!(["applyJudge", "jev-2"]),
            json!(["saveJudgeKey", ""]),
            json!(["applyJudge", null]),
            json!(["prepare", "autoEffort"]),
        ]
    );
    cancel.cancel();
}

fn plain_external() -> External {
    External {
        embedding_info: json!({ "model": "m" }),
        onnx_supported: true,
        git_available: true,
        local_provider: json!({ "runtime": { "installed": true } }),
        installation_command_error: None,
        effort_judge: EffortJudgeState { available: true, installing: false, ready: false, last_error: json!(""), info: json!({}) },
    }
}

/// A 1.4.5 profile holding only `agent.autoClear.enabled:false` (the desktop settings store's write, no install marker) is
/// grandfathered by Node's load. In the product every writer works from the config loaded from disk, so a first write by any of
/// them keeps Git, Memory and Office installed, as the next start reads them.
#[tokio::test]
async fn every_production_writer_keeps_the_three_on_an_autoclear_only_profile() {
    use mixdog_agent::compact::settings_service::AgentChange;
    use mixdog_agent::compact::settings_service::AgentConfigStore;

    let stored = json!({ "autoClear": { "enabled": false } });
    for writer in ["agent_store", "save_and_adopt", "tool_modules"] {
        let dir = tempfile::tempdir().unwrap();
        let (modules, _, _, config, cancel) = service(&dir, Some(&stored), plain_external(), Arc::new(|_| None)).await;
        assert_eq!(config.origin(), Origin::Loaded, "the product's handle");
        match writer {
            "agent_store" => {
                let change: AgentChange = Box::new(|agent| {
                    agent.insert("reactions".into(), json!(false));
                    Ok(())
                });
                AgentConfigStore::update(&config, change).await.unwrap();
            }
            "save_and_adopt" => {
                let before = config.agent();
                let mut after = before.clone();
                after.insert("reactions".into(), json!(false));
                crate::config::settings::save_and_adopt(&config, &before, &after).await.unwrap();
            }
            _ => {
                modules.set_instruction_files("claude").await.unwrap();
            }
        }
        cancel.cancel();
        // The next start: the file alone.
        let (reopened, _, _, config, cancel) = service(&dir, None, plain_external(), Arc::new(|_| None)).await;
        let panel = reopened.settings().await;
        for id in ["git", "memory", "office"] {
            assert_eq!(panel[id]["installed"], json!(true), "{writer}: {id}");
        }
        assert_eq!(panel["tidy"]["installed"], json!(false), "{writer}: tidy");
        assert!(config.agent()["builtins"].is_object(), "{writer}: the seed is stored");
        cancel.cancel();
    }
}

/// A fresh profile whose first agent write adds a user-mark key stays fresh: nothing is grandfathered afterwards.
#[tokio::test]
async fn a_first_write_on_a_fresh_profile_does_not_grandfather_it() {
    let dir = tempfile::tempdir().unwrap();
    let (modules, _, _, config, cancel) = service(&dir, None, plain_external(), Arc::new(|_| None)).await;
    let panel = modules.set_web_search_enabled(false).await.unwrap();
    for id in ["git", "memory", "office"] {
        assert_eq!(panel[id]["installed"], json!(false), "{id}");
    }
    assert_eq!(config.agent()["builtins"], json!({}));
    cancel.cancel();
}

#[tokio::test]
async fn a_setter_pushes_once_and_an_unchanged_value_pushes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (modules, _, publisher, _, cancel) = service(&dir, None, plain_external(), Arc::new(|_| None)).await;
    until(|| tool_modules_frames(&publisher) == 1).await;

    let value = modules.set_instruction_files("claude").await.unwrap();
    assert_eq!(value["instructionFiles"], "claude");
    assert_eq!(tool_modules_frames(&publisher), 2);
    modules.set_instruction_files("claude").await.unwrap();
    assert_eq!(tool_modules_frames(&publisher), 2);
    cancel.cancel();
}

async fn until(condition: impl Fn() -> bool) {
    while !condition() {
        tokio::task::yield_now().await;
    }
}

/// A status tick from the host and a config edit from any other writer both push; no timer.
#[tokio::test]
async fn host_status_and_other_config_writers_push_without_polling() {
    let dir = tempfile::tempdir().unwrap();
    let (modules, host, publisher, config, cancel) = service(&dir, None, plain_external(), Arc::new(|_| None)).await;
    until(|| tool_modules_frames(&publisher) == 1).await;

    host.external.lock().unwrap().local_provider = json!({ "runtime": { "installed": true }, "installations": [{ "phase": "model", "state": "running" }] });
    host.tick.send_modify(|tick| *tick += 1);
    until(|| tool_modules_frames(&publisher) == 2).await;

    config
        .update_agent(|doc| {
            doc.insert("autoEffortBase".into(), json!("low"));
            Ok(())
        })
        .await
        .unwrap();
    until(|| tool_modules_frames(&publisher) == 3).await;
    assert_eq!(modules.settings().await["autoEffortBase"], "low");

    cancel.cancel();
}

#[tokio::test]
async fn fresh_config_reports_auto_effort_inactive_with_high_base_and_explicit_enabled_activates_it() {
    let dir = tempfile::tempdir().unwrap();
    let (modules, _, _, config, cancel) = service(&dir, None, plain_external(), Arc::new(|_| None)).await;
    let fresh = modules.settings().await;
    assert!(!builtin_feature_active(&config.agent(), "autoEffort", &|_| None, true));
    assert_eq!(fresh["autoEffort"]["enabled"], false);
    assert_eq!(fresh["autoEffortBase"], "high");

    config
        .update_agent(|doc| {
            doc.insert("modules".into(), json!({ "autoEffort": { "enabled": true } }));
            doc.insert("autoEffortBase".into(), json!("medium"));
            Ok(())
        })
        .await
        .unwrap();
    let enabled = modules.settings().await;
    assert!(builtin_feature_active(&config.agent(), "autoEffort", &|_| None, true));
    assert_eq!(enabled["autoEffort"]["enabled"], true);
    assert_eq!(enabled["autoEffortBase"], "medium");
    cancel.cancel();
}

#[tokio::test]
async fn an_unset_keyless_search_reports_the_defaults_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (modules, _, _, config, cancel) = service(&dir, Some(&json!({ "autoEffortBase": "low" })), plain_external(), Arc::new(|_| None)).await;
    let path = dir.path().join("mixdog-config.json");
    let before = std::fs::read(&path).unwrap();
    let engine = |id: &str| json!({ "id": id, "enabled": true, "keySaved": false });
    assert_eq!(
        modules.settings().await["keylessSearch"],
        json!({
            "enabled": true,
            "mode": "fallback",
            "engines": [engine("parallel"), engine("keenable"), engine("exa"), engine("duckduckgo"), engine("firecrawl"), engine("tavily")],
        })
    );
    modules.refresh().await;
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(!config.agent().contains_key("keylessSearch"));
    cancel.cancel();
}

#[tokio::test]
async fn a_saved_keyless_search_keeps_its_order_switches_and_mode_after_a_reload() {
    let dir = tempfile::tempdir().unwrap();
    let (modules, _, _, _, cancel) = service(&dir, None, plain_external(), Arc::new(|_| None)).await;
    let next = json!({
        "enabled": false,
        "mode": "first",
        // `keySaved` is the answer's, never stored: a key is saved only through setKeylessSearchKey.
        "engines": [{ "id": "duckduckgo", "enabled": false }, { "id": "exa", "enabled": true, "keySaved": true }, { "id": "parallel", "enabled": false }],
    });
    let expected = json!({
        "enabled": false,
        "mode": "first",
        "engines": [
            { "id": "duckduckgo", "enabled": false, "keySaved": false },
            { "id": "exa", "enabled": true, "keySaved": false },
            { "id": "parallel", "enabled": false, "keySaved": false },
            { "id": "keenable", "enabled": true, "keySaved": false },
            { "id": "firecrawl", "enabled": true, "keySaved": false },
            { "id": "tavily", "enabled": true, "keySaved": false },
        ],
    });
    assert_eq!(modules.set_keyless_search(&next).await.unwrap(), expected);
    assert!(!std::fs::read_to_string(dir.path().join("mixdog-config.json")).unwrap().contains("keySaved"));
    cancel.cancel();

    let (reloaded, _, _, _, cancel) = service(&dir, None, plain_external(), Arc::new(|_| None)).await;
    assert_eq!(reloaded.settings().await["keylessSearch"], expected);
    cancel.cancel();
}

fn keys_saved(keyless_search: &Value) -> Vec<&str> {
    keyless_search["engines"].as_array().unwrap().iter().filter(|entry| entry["keySaved"] == json!(true)).map(|entry| entry["id"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn a_keyless_search_key_is_saved_in_the_secret_store_only_and_every_answer_tells_it_is_saved() {
    use mixdog_secrets::SecretStore;

    let dir = tempfile::tempdir().unwrap();
    let (modules, host, _, _, cancel) = service(&dir, None, plain_external(), Arc::new(|_| None)).await;
    let answer = modules.set_keyless_search_key("tavily", " tvly-secret-1 ").await.unwrap();
    assert_eq!(keys_saved(&answer), ["tavily"]);
    assert_eq!(answer["engines"].as_array().map(Vec::len), Some(6));
    assert_eq!(host.secrets.get("keylessSearch.tavily.apiKey").await.unwrap().as_deref(), Some("tvly-secret-1"));
    modules.set_keyless_search_key("exa", "exa-secret-1").await.unwrap();
    assert_eq!(keys_saved(&modules.settings().await["keylessSearch"]), ["exa", "tavily"]);
    assert_eq!(keys_saved(&modules.set_keyless_search(&json!({ "mode": "first" })).await.unwrap()), ["exa", "tavily"]);
    let file = std::fs::read_to_string(dir.path().join("mixdog-config.json")).unwrap();
    assert!(!file.contains("secret-1"), "a key is never in the config: {file}");

    let forgotten = modules.set_keyless_search_key("tavily", "").await.unwrap();
    assert_eq!(keys_saved(&forgotten), ["exa"]);
    assert_eq!(host.secrets.get("keylessSearch.tavily.apiKey").await.unwrap(), None);
    assert_eq!(keys_saved(&modules.settings().await["keylessSearch"]), ["exa"]);
    cancel.cancel();
}

#[tokio::test]
async fn a_keyless_search_key_for_an_engine_that_takes_none_or_too_long_is_refused_and_not_saved() {
    let dir = tempfile::tempdir().unwrap();
    let (modules, _, _, _, cancel) = service(&dir, None, plain_external(), Arc::new(|_| None)).await;
    for (engine, key) in [("duckduckgo", "k".to_owned()), ("bing", "k".to_owned()), ("parallel", "k".repeat(4097))] {
        let error = modules.set_keyless_search_key(engine, &key).await.unwrap_err();
        assert!(matches!(error, ToolModulesError::InvalidArgument(_)), "{engine}: {error}");
        assert!(!error.to_string().contains("kkk"), "{error}");
    }
    assert!(keys_saved(&modules.settings().await["keylessSearch"]).is_empty());
    assert!(keys_saved(&modules.set_keyless_search_key("parallel", &"k".repeat(4096)).await.unwrap()) == ["parallel"]);
    modules.set_keyless_search_key("parallel", "").await.unwrap();
    assert!(keys_saved(&modules.settings().await["keylessSearch"]).is_empty());
    cancel.cancel();
}

#[tokio::test]
async fn a_keyless_search_that_is_not_an_object_is_refused_and_not_stored() {
    let dir = tempfile::tempdir().unwrap();
    let (modules, _, _, config, cancel) = service(&dir, None, plain_external(), Arc::new(|_| None)).await;
    for next in [json!([]), json!(null), json!("first")] {
        assert!(matches!(modules.set_keyless_search(&next).await, Err(ToolModulesError::InvalidArgument(_))), "{next}");
    }
    assert!(!config.agent().contains_key("keylessSearch"));
    cancel.cancel();
}

fn acp_agents_active(config: &Config) -> bool {
    builtin_feature_active(&config.agent(), "acpAgents", &|_: &str| None, false)
}

/// The ACP agents run the user's own CLI: a profile that never turned them on in Providers has them off and refuses their
/// install; turned on, they are a feature the user added, and turned off they stay off whatever the profile shows.
#[tokio::test]
async fn the_acp_agents_are_off_until_turned_on_in_providers_and_stay_off_once_turned_off() {
    let dir = tempfile::tempdir().unwrap();
    let (modules, _, _, config, cancel) = service(&dir, Some(&json!({ "presets": [] })), plain_external(), Arc::new(|_| None)).await;
    assert!(!acp_agents_active(&config));
    assert_eq!(modules.install_builtin_feature("acpAgents", None).await.unwrap_err().to_string(), ACP_AGENTS_OFF);

    modules.set_builtin_tool_enabled("acpAgents", true).await.unwrap();
    assert!(acp_agents_active(&config));
    for id in ["git", "memory", "office"] {
        assert!(value::builtin_installed(&config.agent(), id), "{id} stays as the profile held it");
    }
    modules.install_builtin_feature("acpAgents", None).await.unwrap();

    modules.set_builtin_tool_enabled("acpAgents", false).await.unwrap();
    assert!(!acp_agents_active(&config));
    let providers = vec!["acp-antigravity-cli".to_owned()];
    assert!(!carry_acp_agents(&config, &providers, async { true }).await.unwrap());
    assert!(!acp_agents_active(&config));
    cancel.cancel();
}

/// A profile from when the ACP agents ran unless switched off keeps them on where it used them: a route on one (a
/// preset, a role's), the switch turned on, or a use the agents kept. With none of them, or switched off, they are off
/// and nothing is written.
#[tokio::test]
async fn a_profile_keeps_the_acp_agents_on_only_where_it_used_them_while_they_ran_unasked() {
    let providers = vec!["acp-antigravity".to_owned(), "acp-antigravity-cli".to_owned()];
    let presets = json!([{ "id": "main", "name": "main", "provider": "acp-antigravity-cli", "model": "gemini-3-pro" }]);
    let cases = [
        ("a preset on an agent", json!({ "presets": presets, "default": "main" }), false, true),
        (
            "a role's route on an agent",
            json!({ "agents": { "worker": { "provider": "acp-antigravity", "model": "default" } }, "builtins": { "tidy": { "installed": true } } }),
            false,
            true,
        ),
        ("switched on", json!({ "modules": { "acpAgents": { "enabled": true } } }), false, true),
        ("a use the agents kept", json!({ "presets": [] }), true, true),
        ("no use", json!({ "presets": [{ "id": "main", "name": "main", "provider": "openai", "model": "gpt-5" }] }), false, false),
        ("switched off", json!({ "modules": { "acpAgents": { "enabled": false } }, "presets": presets }), true, false),
    ];
    for (case, stored, used, kept) in cases {
        let dir = tempfile::tempdir().unwrap();
        let (_, _, _, config, cancel) = service(&dir, Some(&stored), plain_external(), Arc::new(|_| None)).await;
        let before = config.agent();
        assert_eq!(carry_acp_agents(&config, &providers, async move { used }).await.unwrap(), kept, "{case}");
        assert_eq!(acp_agents_active(&config), kept, "{case}");
        let after = config.agent();
        if !kept {
            assert_eq!(after, before, "{case}: nothing is written");
        }
        for id in ["git", "memory", "office", "tidy"] {
            assert_eq!(value::builtin_installed(&after, id), value::builtin_installed(&before, id), "{case}: {id}");
        }
        cancel.cancel();
    }
}

#[tokio::test]
async fn enabling_git_without_local_git_saves_preference_and_reports_availability_reason() {
    let dir = tempfile::tempdir().unwrap();
    let stored = json!({
        "presets": [],
        "builtins": { "git": { "installed": true } },
        "modules": { "git": { "enabled": false } },
    });
    let no_git = External { git_available: false, ..plain_external() };
    let (modules, _, _, config, cancel) = service(&dir, Some(&stored), no_git.clone(), Arc::new(|_| None)).await;

    // On a gh-only machine (no local git executable), enabling saves the preference so GitHub stays usable,
    // while reporting local Git availability, code, and reason separately.
    let on = modules.set_builtin_tool_enabled("git", true).await.unwrap();
    let typed_on: mixdog_protocol::GitModule = serde_json::from_value(on["git"].clone()).unwrap();
    assert!(typed_on.enabled && typed_on.installed && !typed_on.local_git_available);
    assert_eq!(typed_on.local_git_unavailable_code, Some(mixdog_protocol::LocalGitUnavailableCode::NotFound));
    assert_eq!(typed_on.local_git_unavailable_reason.as_deref(), Some(GIT_UNAVAILABLE));
    assert_eq!(config.agent()["modules"]["git"]["enabled"], true);
    assert!(builtin_feature_active(&config.agent(), "git", &|_| None, true));

    let off = modules.set_builtin_tool_enabled("git", false).await.unwrap();
    assert_eq!(off["git"]["enabled"], false);
    assert_eq!(config.agent()["modules"]["git"]["enabled"], false);

    let installed = modules.install_builtin_feature("git", None).await.unwrap();
    assert_eq!(installed["git"]["installed"], true);
    assert_eq!(installed["git"]["enabled"], true);
    assert_eq!(installed["git"]["localGitAvailable"], false);
    assert_eq!(installed["git"]["localGitUnavailableCode"], "notFound");
    assert_eq!(installed["git"]["localGitUnavailableReason"], GIT_UNAVAILABLE);
    cancel.cancel();

    // Explicit MIXDOG_FEATURE_GIT=1 forces local git available with no unavailable reason.
    let dir2 = tempfile::tempdir().unwrap();
    let env: FeatureEnv = Arc::new(|name| (name == "MIXDOG_FEATURE_GIT").then(|| "1".to_owned()));
    let (modules2, _, _, _, cancel2) = service(&dir2, Some(&stored), no_git.clone(), env).await;
    let forced = modules2.set_builtin_tool_enabled("git", true).await.unwrap();
    let typed_forced: mixdog_protocol::GitModule = serde_json::from_value(forced["git"].clone()).unwrap();
    assert!(typed_forced.enabled && typed_forced.local_git_available);
    assert_eq!(typed_forced.local_git_unavailable_code, None);
    assert_eq!(typed_forced.local_git_unavailable_reason, None);
    cancel2.cancel();

    // Explicit MIXDOG_FEATURE_GIT=0 keeps enabled false and explains the env override.
    let dir3 = tempfile::tempdir().unwrap();
    let env_off: FeatureEnv = Arc::new(|name| (name == "MIXDOG_FEATURE_GIT").then(|| "0".to_owned()));
    let (modules3, _, _, _, cancel3) = service(&dir3, Some(&stored), no_git, env_off).await;
    let blocked = modules3.set_builtin_tool_enabled("git", true).await.unwrap();
    let typed_blocked: mixdog_protocol::GitModule = serde_json::from_value(blocked["git"].clone()).unwrap();
    assert!(!typed_blocked.enabled && !typed_blocked.local_git_available);
    assert_eq!(typed_blocked.local_git_unavailable_code, Some(mixdog_protocol::LocalGitUnavailableCode::EnvDisabled));
    assert!(typed_blocked.local_git_unavailable_reason.as_deref().unwrap().contains("MIXDOG_FEATURE_GIT"));
    cancel3.cancel();
}
