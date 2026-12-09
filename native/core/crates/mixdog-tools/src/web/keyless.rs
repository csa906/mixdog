//! Keyless web search (`agent.keylessSearch`): engines that need no API key answer when the hosted search cannot
//! (`fallback`) or before it (`first`), in the order the setting lists them. The setting is read for every search.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use mixdog_ai::service::keyless_search::keyless_engine_order;
use mixdog_ai::service::keyless_search::keyless_runs_first;
use mixdog_ai::service::keyless_search::normalize_keyless_search_config;
use mixdog_core_api::ids::ThreadId;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::error::FetchError;
use super::keyless_engines::Engine;
use super::keyless_engines::EngineClient;
use super::keyless_engines::KeylessEngine;
use super::keyless_engines::KeylessHttp;
use super::lanes::WebLanes;
use super::search::NativeSearchError;
use super::search::NativeSearchRequest;
use super::search::NativeSearchResult;
use super::search::NativeWebSearch;

/// The stored `agent.keylessSearch` value as it is; `None` when the config has none.
pub type KeylessSetting = Arc<dyn Fn() -> Option<Value> + Send + Sync>;

/// How long one engine may take before the next one is asked.
pub(super) const ENGINE_TIMEOUT: Duration = Duration::from_secs(20);
const ABORTED: &str = "web search aborted";

/// The hosted search with the keyless engines around it.
pub struct KeylessWebSearch {
    inner: Arc<dyn NativeWebSearch>,
    setting: KeylessSetting,
    engines: Vec<(&'static str, Arc<dyn KeylessEngine>)>,
}

enum Stop {
    Cancelled,
    Failed(Vec<String>),
}

impl KeylessWebSearch {
    /// `inner` is the hosted search; `version` names this build in the engines' `User-Agent`; `lanes.dns` runs the
    /// guarded name lookups.
    pub fn new(inner: Arc<dyn NativeWebSearch>, setting: KeylessSetting, version: &str, lanes: WebLanes) -> Result<Arc<Self>, FetchError> {
        let http = Arc::new(KeylessHttp::new(version, lanes)?);
        let engines =
            Engine::ALL.into_iter().map(|engine| (engine.id(), Arc::new(EngineClient::new(engine, http.clone())) as Arc<dyn KeylessEngine>)).collect();
        Ok(Self::with_engines(inner, setting, engines))
    }

    pub(super) fn with_engines(inner: Arc<dyn NativeWebSearch>, setting: KeylessSetting, engines: Vec<(&'static str, Arc<dyn KeylessEngine>)>) -> Arc<Self> {
        Arc::new(Self { inner, setting, engines })
    }

    /// The engines in `order` until one answers.
    async fn run_engines(&self, order: &[&str], request: &NativeSearchRequest, cancel: &CancellationToken) -> Result<NativeSearchResult, Stop> {
        let mut failures = Vec::new();
        for id in order {
            let Some((_, engine)) = self.engines.iter().find(|(known, _)| known == id) else { continue };
            let outcome = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(Stop::Cancelled),
                outcome = mixdog_rt::time::timeout(ENGINE_TIMEOUT, engine.search(request)) => outcome,
            };
            match outcome {
                Ok(Ok(found)) => return Ok(found),
                Ok(Err(reason)) => failures.push(format!("{id}: {reason}")),
                Err(_) => failures.push(format!("{id}: no answer within {}s", ENGINE_TIMEOUT.as_secs())),
            }
        }
        Err(Stop::Failed(failures))
    }
}

/// The hosted search's error, still what the caller sees, with why each keyless engine failed.
fn with_failures(error: NativeSearchError, failures: &[String]) -> NativeSearchError {
    if failures.is_empty() {
        return error;
    }
    let message = format!("{}; keyless search failed: {}", error.message(), failures.join(" | "));
    match error {
        NativeSearchError::Unavailable(_) => NativeSearchError::Unavailable(message),
        NativeSearchError::Failed(_) => NativeSearchError::Failed(message),
    }
}

#[async_trait]
impl NativeWebSearch for KeylessWebSearch {
    async fn search(&self, request: NativeSearchRequest, cancel: CancellationToken) -> Result<NativeSearchResult, NativeSearchError> {
        let setting = normalize_keyless_search_config((self.setting)().as_ref());
        let order = keyless_engine_order(&setting);
        if order.is_empty() {
            return self.inner.search(request, cancel).await;
        }
        if keyless_runs_first(&setting) {
            let failures = match self.run_engines(&order, &request, &cancel).await {
                Ok(found) => return Ok(found),
                Err(Stop::Cancelled) => return Err(NativeSearchError::Failed(ABORTED.into())),
                Err(Stop::Failed(failures)) => failures,
            };
            return self.inner.search(request, cancel).await.map_err(|error| with_failures(error, &failures));
        }
        let hosted = match self.inner.search(request.clone(), cancel.clone()).await {
            Ok(found) => return Ok(found),
            Err(error) if cancel.is_cancelled() => return Err(error),
            Err(error) => error,
        };
        match self.run_engines(&order, &request, &cancel).await {
            Ok(found) => Ok(found),
            Err(Stop::Cancelled) => Err(NativeSearchError::Failed(ABORTED.into())),
            Err(Stop::Failed(failures)) => Err(with_failures(hosted, &failures)),
        }
    }

    async fn honours_context_size(&self, thread: &ThreadId) -> bool {
        self.inner.honours_context_size(thread).await
    }
}
