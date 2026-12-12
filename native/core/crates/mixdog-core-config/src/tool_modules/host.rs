//! The real [`ToolModulesHost`]: the runtime state behind the `toolModules` value, read from the
//! services that own it, and the preparations the setters run (`builtinFeatureAdapters` in
//! `session-runtime/boot/apis.mjs`).
//!
//! Two change signals feed `changes()`: the local provider's (`LocalProvider::subscribe`) and the
//! shared [`StateTick`] the embedder and the effort judge bump. A forwarding task merges them
//! into one counter. What the services do not own (the office fonts, the provider registry and
//! the session caches) sits behind [`FeatureEffects`].

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use mixdog_ai::service::keyless_search::KEYLESS_KEY_ENGINE_IDS;
use mixdog_ai::service::keyless_search::keyless_search_key_account;
use mixdog_rt::CancellationToken;
use mixdog_rt::InteractiveIo;
use mixdog_rt::LaneToken;
use mixdog_rt::TaskClass;
use mixdog_secrets::SecretStore;
use mixdog_services::effort_judge::install::Manifest;
use mixdog_services::effort_judge::judge::EffortJudgeModel;
use mixdog_services::effort_judge::remote::{REMOTE_KEY_ACCOUNT, RemoteConfig};
use mixdog_services::local_provider::assets::Fetcher;
use mixdog_services::local_provider::installations::wait;
use mixdog_services::local_provider::provider::LocalProvider;
use mixdog_services::memory::embed::config::EmbedEnv;
use mixdog_services::memory::embed::provider::EmbeddingProvider;
use mixdog_services::tidy::InstallJob;
use mixdog_services::tidy::core_install::CoreInstall;
use mixdog_services::tidy::core_install::run_core_install;
use mixdog_services::tidy::process::Processes;
use mixdog_services::tool_state::JudgeStatus;
use mixdog_services::tool_state::StateTick;
use mixdog_services::tool_state::onnx_runtime_supported;
use serde_json::Value;
use tokio::sync::watch;

use super::EffortJudgeState;
use super::External;
use super::ToolModulesHost;

/// What the setters trigger that no service owns.
#[async_trait]
pub trait FeatureEffects: Send + Sync + 'static {
    /// `prepareOfficeFonts()`: failures are ignored, as in Node.
    async fn prepare_office_fonts(&self);
    /// `syncLocalProviderRegistry(enabled)`: invalidates the provider caches, then disables the
    /// local provider in the registry or makes the providers ready again.
    async fn sync_local_provider_registry(&self, enabled: bool);
    fn invalidate_context_status_cache(&self);
    fn invalidate_pre_session_tool_surface(&self);
    /// The `acpAgents` value (`{ enabled, agents }`); `None` where the process has no ACP agents.
    fn acp_agents_status(&self) -> Option<Value> {
        None
    }
    /// Starts a new look at each ACP agent's CLI and returns at once; the value then tells what is found.
    async fn verify_acp_agents(&self) {}
    /// Installs each ACP agent's CLI where it is missing and brings it up to date where it is there.
    async fn install_acp_agents(&self) -> Result<(), String> {
        Ok(())
    }
}

/// The services behind the value.
pub struct HostParts {
    pub local_provider: Arc<LocalProvider>,
    /// `LocalProviderService`'s last installation command error.
    pub installation_command_error: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    /// `None` where onnxruntime ships no binding (`OrtRuntime::NoBinding`): Node has no embedder there.
    pub embedder: Option<Arc<EmbeddingProvider>>,
    pub judge: Arc<EffortJudgeModel>,
    pub judge_manifest: Manifest,
    /// The tick the embedder and the judge were built with.
    pub tick: StateTick,
    /// Core Tidy engines install here (`dataDirOf(cfgMod)`).
    pub plugin_data: PathBuf,
    pub tidy_job: Arc<InstallJob>,
    /// The process manager and durability lane the core Tidy install probes and hashes its engines with.
    pub processes: Processes,
    pub fetcher: Arc<dyn Fetcher>,
    pub effects: Arc<dyn FeatureEffects>,
    /// Reads metadata files run on this lane.
    pub read_lane: InteractiveIo,
    /// Where the remote effort judge's API key ([`REMOTE_KEY_ACCOUNT`]) and the keyless search engines' keys
    /// (`keyless_search_key_account`) are saved.
    pub secrets: Arc<dyn SecretStore>,
}

/// Saves a keyless search engine's API key in `secrets`; `""` forgets it.
pub(super) async fn save_keyless_search_key(secrets: &dyn SecretStore, engine: &str, key: &str) -> Result<(), String> {
    let account = keyless_search_key_account(engine);
    let saved = if key.is_empty() { secrets.delete(&account).await } else { secrets.set(&account, key).await };
    saved.map_err(|error| format!("The API key could not be saved: {error}"))
}

/// The keyless search engines with a key saved in `secrets`. A check that did not run reads as none saved.
pub(super) async fn keyless_search_keys_saved(secrets: &dyn SecretStore) -> Vec<&'static str> {
    let mut saved = Vec::new();
    for engine in KEYLESS_KEY_ENGINE_IDS {
        match secrets.has(&keyless_search_key_account(engine)).await {
            Ok(true) => saved.push(engine),
            Ok(false) => {}
            Err(error) => tracing::warn!(%error, engine, "keyless search: whether an API key is saved could not be checked"),
        }
    }
    saved
}

pub struct ServicesToolModulesHost {
    parts: HostParts,
    merged: watch::Sender<u64>,
    cancel: CancellationToken,
}

impl ServicesToolModulesHost {
    /// Starts the task that merges the two change signals; it ends with `cancel`, which also
    /// cancels the downloads a setter started.
    pub fn new(parts: HostParts, cancel: CancellationToken) -> Arc<Self> {
        let merged = watch::channel(0).0;
        let host = Arc::new(Self { parts, merged, cancel: cancel.clone() });
        let mut provider = host.parts.local_provider.subscribe();
        let mut state = host.parts.tick.subscribe();
        let forward = host.clone();
        mixdog_rt::spawn("tool-modules-host-ticks", TaskClass::Work, async move {
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    changed = provider.changed() => if changed.is_err() { return },
                    changed = state.changed() => if changed.is_err() { return },
                }
                forward.merged.send_modify(|tick| *tick += 1);
            }
        });
        host
    }

    async fn prepare_tidy(&self, engines: Option<&[String]>) -> Result<Value, String> {
        // Per-engine failures land in the install job, not in an error: the feature still
        // installs and the card reports what did not.
        run_core_install(
            &self.parts.tidy_job,
            CoreInstall {
                processes: self.parts.processes.clone(),
                plugin_data: &self.parts.plugin_data,
                manifest: None,
                env: None,
                fetcher: self.parts.fetcher.as_ref(),
                cancel: self.cancel.clone(),
                only: engines.map(<[String]>::to_vec),
            },
        )
        .await
    }
}

#[async_trait]
impl ToolModulesHost for ServicesToolModulesHost {
    async fn external(&self) -> External {
        let parts = &self.parts;
        let judge = parts.judge.clone();
        let embedder = parts.embedder.clone();
        // The info readers stat and read files.
        let read = parts.read_lane.submit(&CancellationToken::new(), move |_| {
            (
                embedder.map_or_else(
                    || {
                        let env = EmbedEnv::from_process();
                        EmbeddingProvider::info_unbuilt(&env.model_id(), env.dtype.as_deref())
                    },
                    |embedder| embedder.info(),
                ),
                judge.status(),
                mixdog_scm::git_launch::git_on_path(None),
            )
        });
        // A full or stopped lane reads as nothing installed; the next tick reads again.
        let nothing = || (Value::Null, JudgeStatus { available: false, installing: false, ready: false, last_error: String::new(), info: Value::Null }, false);
        let (embedding_info, status, git_available) = match read {
            Ok(job) => job.await.unwrap_or_else(|_| nothing()),
            Err(_) => nothing(),
        };
        External {
            embedding_info,
            // What the Auto effort card goes by: a remote judge needs no ONNX Runtime binding.
            onnx_supported: onnx_runtime_supported() || parts.judge.remote().is_some(),
            git_available,
            // A catalog that cannot be read yet reads as nothing; the next tick reads again.
            local_provider: parts.local_provider.status().await.unwrap_or(Value::Null),
            installation_command_error: (parts.installation_command_error)(),
            effort_judge: EffortJudgeState {
                available: status.available,
                installing: status.installing,
                ready: status.ready,
                last_error: Value::String(status.last_error),
                info: status.info,
            },
        }
    }

    fn changes(&self) -> watch::Receiver<u64> {
        self.merged.subscribe()
    }

    async fn prepare_builtin_feature(&self, name: &str, engines: Option<&[String]>) -> Result<Option<Value>, String> {
        match name {
            "memory" => {
                // The keyword index does not need the semantic embedder.
                let Some(embedder) = self.parts.embedder.as_ref() else {
                    return Ok(None);
                };
                embedder.install(None, &self.cancel).await.map(|()| None).map_err(|error| error.to_string())
            }
            "office" => {
                self.parts.effects.prepare_office_fonts().await;
                Ok(None)
            }
            "tidy" => self.prepare_tidy(engines).await.map(Some),
            // Downloads the judge model (verified per file) unless it is current.
            "autoEffort" => self.parts.judge.install(&self.parts.judge_manifest, None, &self.cancel).await.map(|_| None).map_err(|error| error.to_string()),
            "acpAgents" => {
                self.parts.effects.verify_acp_agents().await;
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    async fn acp_agents(&self) -> Option<Value> {
        self.parts.effects.acp_agents_status()
    }

    async fn install_acp_agents(&self) -> Result<(), String> {
        self.parts.effects.install_acp_agents().await
    }

    async fn stop_local_provider_server(&self) {
        self.parts.local_provider.stop().await;
    }

    async fn prepare_local_provider(&self, epoch: u64) -> Result<(), String> {
        let (_, done) = self.parts.local_provider.start_runtime_installation(Some(epoch));
        wait(done).await.map(drop)
    }

    async fn sync_local_provider_registry(&self, enabled: bool) {
        self.parts.local_provider.set_enabled(enabled);
        self.parts.effects.sync_local_provider_registry(enabled).await;
    }

    async fn shutdown_effort_judge(&self) {
        self.parts.judge.shutdown().await;
    }

    async fn save_keyless_search_key(&self, engine: &str, key: &str) -> Result<(), String> {
        save_keyless_search_key(self.parts.secrets.as_ref(), engine, key).await
    }

    async fn keyless_search_keys_saved(&self) -> Vec<&'static str> {
        keyless_search_keys_saved(self.parts.secrets.as_ref()).await
    }

    async fn save_effort_judge_key(&self, key: &str) -> Result<(), String> {
        let secrets = &self.parts.secrets;
        let saved = if key.is_empty() { secrets.delete(REMOTE_KEY_ACCOUNT).await } else { secrets.set(REMOTE_KEY_ACCOUNT, key).await };
        saved.map_err(|error| format!("The API key could not be saved: {error}"))
    }

    async fn apply_effort_judge(&self, model: Option<String>) {
        let remote = match model {
            None => None,
            Some(model) => {
                // An unreadable store leaves the environment's key, if any: the card then shows the judge's error.
                let saved = self.parts.secrets.get(REMOTE_KEY_ACCOUNT).await.unwrap_or_else(|error| {
                    tracing::warn!(%error, "effort judge: the saved API key could not be read");
                    None
                });
                Some(RemoteConfig::for_model(model, saved, &|name| std::env::var(name).ok()))
            }
        };
        self.parts.judge.set_remote(remote);
    }

    fn invalidate_context_status_cache(&self) {
        self.parts.effects.invalidate_context_status_cache();
    }

    fn invalidate_pre_session_tool_surface(&self) {
        self.parts.effects.invalidate_pre_session_tool_surface();
    }

    fn attach_tool_settings(&self, settings: std::sync::Weak<dyn mixdog_services::local_provider::provider::ToolSettings>) {
        self.parts.local_provider.attach_tool_settings(settings);
    }
}
