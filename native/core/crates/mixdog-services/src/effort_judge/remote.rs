//! A remote decision model as the effort judge: TypeSafe's System One API (`POST {base}/v1/systemone`),
//! the API `typesafe/jev-1.14.0` answers on. Settings → Work style → Auto reasoning judge names the
//! model (the agent config's `effortJudge`) and saves its key in the secret store
//! ([`REMOTE_KEY_ACCOUNT`]); `MIXDOG_EFFORT_JUDGE_REMOTE` names it where the settings have not. The
//! judge then asks it instead of loading the local ONNX model.
//!
//! The model gets one `choice` question over the four levels the local judge rates (easy, normal,
//! hard, very hard) and answers a probability for each, so its answer feeds the same ladder
//! ([`resolve_auto_effort`](crate::effort_judge::ladder::resolve_auto_effort)): every turn still
//! starts from the base effort and the expected-cost rule picks the level.
//!
//! | variable | meaning | default |
//! |---|---|---|
//! | `MIXDOG_EFFORT_JUDGE_REMOTE` | the model, `typesafe/jev-1.14.0` or `jev-1.14.0`, where the settings name none | unset: the local judge |
//! | `MIXDOG_EFFORT_JUDGE_REMOTE_KEY` | the API key, where the settings saved none | `TYPESAFE_API_KEY` |
//! | `MIXDOG_EFFORT_JUDGE_REMOTE_URL` | the API base URL | `TYPESAFE_BASE_URL`, else `https://api.typesafe.ai` |
//! | `MIXDOG_EFFORT_JUDGE_REMOTE_TIMEOUT_MS` | one judgment's deadline | 3000 |
//!
//! A judgment is one attempt: a missing key, an HTTP error, a malformed answer or a missed deadline
//! skips it, which leaves the turn at its default effort and the step at the effort in force.

use std::time::Duration;

use mixdog_agent::step_effort::StepInput;
use serde_json::{Map, Value, json};

use crate::effort_judge::error::JudgeError;
use crate::effort_judge::input::{TurnInput, clean, clip_turn, head, step_call_result, step_calls, tail};
use crate::effort_judge::ladder::LEVELS;

pub use mixdog_ai::effort::EFFORT_JUDGE_REMOTE_ENV;

/// The secret-store account of the remote judge's API key the settings save.
pub const REMOTE_KEY_ACCOUNT: &str = "effortJudge.remote.apiKey";

const DEFAULT_BASE_URL: &str = "https://api.typesafe.ai";
const DEFAULT_TIMEOUT: Duration = Duration::from_millis(3000);
/// The provider prefix a model id may carry, as omp's `modelRoles.judge` writes it.
const PROVIDER_PREFIX: &str = "typesafe/";
/// The question's id in the request and in `answers`.
const QUESTION: &str = "level";

/// The four levels in the ladder's order (index 0 = easy), with what each means to the model.
const CRITERIA: [(&str, &str); LEVELS] = [
    ("easy", "One obvious solution, mechanically applied: the target, mapping or fix is given, or it is a lookup, a confirmation or small talk."),
    ("normal", "A few candidates in a localized area, or one small trap: which line breaks a test, one boundary case."),
    ("hard", "Several viable designs or candidate causes: an API shape, a policy choice, a known cause whose fix needs a design choice."),
    (
        "very_hard",
        "An open cause of flaky, concurrent or stale behavior, or a solution that is easy to get subtly wrong: races, invariants, cross-version compatibility.",
    ),
];

const TURN_INSTRUCTIONS: &str = "The state is a user's request to a coding agent, with the user's previous request and the end of the agent's previous reply for context. \
Judge how open-ended the request's problem is: whether the fix or design is given, or which causes or designs remain open. \
Choose the level of reasoning that needs, judging inherent difficulty rather than phrasing, politeness or verbosity. \
Volume of work never raises it. If torn between levels, choose the lower one.";

const STEP_INSTRUCTIONS: &str = "The state is one step of a coding agent's turn: the user's request, the agent's own text for this round, and the tool calls it just ran with their results. \
Judge how hard the decision the agent faces next is: whether the next move follows directly from the results, or the results leave causes or designs open to weigh. \
Volume of remaining work never raises it. If torn between levels, choose the lower one.";

/// Where and how the remote judge is asked.
#[derive(Clone, PartialEq, Eq)]
pub struct RemoteConfig {
    /// The model as configured, for display (`typesafe/jev-1.14.0`).
    pub model: String,
    /// The API base URL, without a trailing slash.
    pub base_url: String,
    /// None when no key is saved or set: every judgment then skips with that reason.
    pub api_key: Option<String>,
    pub timeout: Duration,
}

impl std::fmt::Debug for RemoteConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteConfig")
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<set>"))
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl RemoteConfig {
    /// The remote judge `env` names, or None when `MIXDOG_EFFORT_JUDGE_REMOTE` is unset or blank.
    pub fn from_env(env: &dyn Fn(&str) -> Option<String>) -> Option<Self> {
        let model = set_var(env, EFFORT_JUDGE_REMOTE_ENV)?;
        Some(Self::for_model(model, None, env))
    }

    /// The judge asking `model`, with `saved_key` (the settings' key) else the environment's; its URL and
    /// deadline come from the environment.
    pub fn for_model(model: String, saved_key: Option<String>, env: &dyn Fn(&str) -> Option<String>) -> Self {
        let set = |name: &str| set_var(env, name);
        let base_url = set("MIXDOG_EFFORT_JUDGE_REMOTE_URL").or_else(|| set("TYPESAFE_BASE_URL")).unwrap_or_else(|| DEFAULT_BASE_URL.to_owned());
        let timeout = set("MIXDOG_EFFORT_JUDGE_REMOTE_TIMEOUT_MS")
            .and_then(|ms| ms.parse::<u64>().ok())
            .filter(|ms| *ms > 0)
            .map_or(DEFAULT_TIMEOUT, Duration::from_millis);
        let saved_key = saved_key.map(|key| mixdog_js::js_trim(&key).to_owned()).filter(|key| !key.is_empty());
        Self {
            model,
            base_url: base_url.trim_end_matches('/').to_owned(),
            api_key: saved_key.or_else(|| set("MIXDOG_EFFORT_JUDGE_REMOTE_KEY")).or_else(|| set("TYPESAFE_API_KEY")),
            timeout,
        }
    }

    /// The model id on the wire: the configured one without its `typesafe/` prefix.
    pub fn wire_model(&self) -> &str {
        self.model.strip_prefix(PROVIDER_PREFIX).unwrap_or(&self.model)
    }
}

/// `name`'s value, trimmed, when it is set and not blank.
fn set_var(env: &dyn Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    env(name).map(|v| mixdog_js::js_trim(&v).to_owned()).filter(|v| !v.is_empty())
}

/// The response header naming the request (`req_…`).
const REQUEST_ID_HEADER: &str = "x-typesafe-request-id";

/// One request the remote judge sent, as the usage ledger records it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteCall {
    /// The model id on the wire.
    pub model: String,
    /// From sending to the answer, the failure or the deadline.
    pub duration_ms: u64,
    /// No usable answer: a transport or HTTP error, a malformed answer or a missed deadline.
    pub failed: bool,
    /// The answer's `usage.input_tokens`, when it reported one.
    pub input_tokens: Option<u64>,
    /// The answer's `usage.output_tokens`, when it reported one.
    pub output_tokens: Option<u64>,
    /// The API's id of the request; empty when no response came.
    pub request_id: String,
}

/// The remote judge: one HTTP client shared by every judgment.
pub struct RemoteJudge {
    config: RemoteConfig,
    client: reqwest::Client,
}

impl RemoteJudge {
    pub fn new(config: RemoteConfig) -> Self {
        Self { config, client: reqwest::Client::new() }
    }

    pub fn config(&self) -> &RemoteConfig {
        &self.config
    }

    /// What the settings card shows, in the local judge's shape (`EffortJudgeInfo`); `ready` is
    /// whether a key is there to ask with.
    pub fn info(&self) -> Value {
        json!({
            "model": self.config.model,
            "quantization": "",
            "engine": "TypeSafe System One",
            "device": "remote",
            "modelBytes": 0,
            "ready": self.config.api_key.is_some(),
        })
    }

    /// The turn's distribution over the four levels, with the request sent for it.
    pub async fn turn_probs(&self, input: &TurnInput) -> (Result<Vec<f64>, JudgeError>, Option<RemoteCall>) {
        self.ask(turn_state(input), TURN_INSTRUCTIONS).await
    }

    /// A tool-result step's distribution over the four levels, with the request sent for it.
    pub async fn step_probs(&self, input: &StepInput) -> (Result<Vec<f64>, JudgeError>, Option<RemoteCall>) {
        self.ask(step_state(input), STEP_INSTRUCTIONS).await
    }

    /// The answer, and the request it took: none without a key, when nothing is sent.
    async fn ask(&self, state: Value, instructions: &str) -> (Result<Vec<f64>, JudgeError>, Option<RemoteCall>) {
        let Some(key) = &self.config.api_key else {
            let error = JudgeError::Load("no API key for the remote effort judge: save one in Settings → Work style, or set TYPESAFE_API_KEY".to_owned());
            return (Err(error), None);
        };
        let body = request_body(self.config.wire_model(), state, instructions);
        let mut call = RemoteCall { model: self.config.wire_model().to_owned(), ..RemoteCall::default() };
        let began = std::time::Instant::now();
        let send = async {
            let response = self
                .client
                .post(format!("{}/v1/systemone", self.config.base_url))
                .bearer_auth(key)
                .header(reqwest::header::ACCEPT, "application/json")
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string())
                .send()
                .await
                .map_err(|error| JudgeError::Run(format!("remote effort judge: {error}")))?;
            let status = response.status();
            if let Some(id) = response.headers().get(REQUEST_ID_HEADER).and_then(|id| id.to_str().ok()) {
                id.clone_into(&mut call.request_id);
            }
            let bytes = response.bytes().await.map_err(|error| JudgeError::Run(format!("remote effort judge: {error}")))?;
            if !status.is_success() {
                let text = String::from_utf8_lossy(&bytes);
                return Err(JudgeError::Run(format!("remote effort judge: HTTP {}: {}", status.as_u16(), head(mixdog_js::js_trim(&text), 300))));
            }
            let answer: Value = serde_json::from_slice(&bytes).map_err(|error| JudgeError::Run(format!("remote effort judge: bad JSON: {error}")))?;
            call.input_tokens = answer["usage"]["input_tokens"].as_u64();
            call.output_tokens = answer["usage"]["output_tokens"].as_u64();
            level_probs(&answer)
        };
        let answer = mixdog_rt::time::timeout(self.config.timeout, send).await.unwrap_or(Err(JudgeError::Timeout));
        call.duration_ms = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
        call.failed = answer.is_err();
        (answer, Some(call))
    }
}

/// What a turn judgment sends as the state: the client's clip of each text, cleaned.
fn turn_state(input: &TurnInput) -> Value {
    let TurnInput { request, prev, prev_request } = clip_turn(input);
    let mut state = Map::new();
    state.insert("request".into(), Value::String(clean(&request)));
    for (key, text) in [("previous_request", clean(&prev_request)), ("previous_reply", clean(&tail(&prev, 1000)))] {
        if !text.is_empty() {
            state.insert(key.into(), Value::String(text));
        }
    }
    Value::Object(state)
}

/// What a step judgment sends as the state: the texts the local judge reads, as fields.
fn step_state(input: &StepInput) -> Value {
    let calls: Vec<Value> = step_calls(input)
        .iter()
        .map(|call| json!({ "name": call.name, "arguments": clean(&head(&call.args, 160)), "result": step_call_result(&call.result) }))
        .collect();
    let mut state = Map::new();
    state.insert("request".into(), Value::String(clean(&head(&input.request, 1500))));
    state.insert("step".into(), json!(input.step));
    let plan = clean(&tail(&input.plan, 300));
    if !plan.is_empty() {
        state.insert("agent_text".into(), Value::String(plan));
    }
    state.insert("tool_calls".into(), Value::Array(calls));
    Value::Object(state)
}

/// The System One request: one `choice` question over the four levels.
pub(crate) fn request_body(model: &str, state: Value, instructions: &str) -> Value {
    let criteria: Map<String, Value> = CRITERIA.iter().map(|(label, meaning)| ((*label).to_owned(), Value::String((*meaning).to_owned()))).collect();
    json!({
        "model": model,
        "state": state,
        "questions": { QUESTION: { "type": "choice", "instructions": instructions, "criteria": criteria } },
    })
}

/// The answer's distribution in the ladder's order, normalised to sum 1. An answer whose
/// probabilities are missing or sum to nothing reads as certain of its `choice`.
pub(crate) fn level_probs(response: &Value) -> Result<Vec<f64>, JudgeError> {
    let answer = &response["answers"][QUESTION];
    let probabilities = &answer["probabilities"];
    let mut probs: Vec<f64> = CRITERIA.iter().map(|(label, _)| probabilities[*label].as_f64().filter(|p| p.is_finite() && *p >= 0.0).unwrap_or(0.0)).collect();
    let total: f64 = probs.iter().sum();
    if total > 0.0 {
        probs.iter_mut().for_each(|p| *p /= total);
        return Ok(probs);
    }
    let choice = answer["choice"].as_str().unwrap_or_default();
    let Some(at) = CRITERIA.iter().position(|(label, _)| *label == choice) else {
        return Err(JudgeError::Run(format!("remote effort judge: no level in the answer: {}", head(&response.to_string(), 300))));
    };
    probs[at] = 1.0;
    Ok(probs)
}
