//! [`TurnJudge`] over the effort-judge model service: Node's `judgeTurn`
//! (`effort-judge/judge-client.mjs`). The service owns the model, its installs and every wait
//! (cold load, queue, deadline, load back-off); this maps its verdict to the turn path's answer and
//! records the request a remote judge sent in the usage ledger.

use std::sync::Arc;

use async_trait::async_trait;
use mixdog_agent::env::Clock;
use mixdog_ai::registry::accounting::{Facts, RecordArgs, UsagePricing, UsageRow, UsageSink, make_usage_record, random_uuid};
use mixdog_services::effort_judge::remote::RemoteCall;
use mixdog_services::effort_judge::{EffortJudgeModel, JudgeTiming, TurnInput, TurnVerdict};

use crate::run_host::auto_effort::JudgeAnswer;
use crate::run_host::auto_effort::TurnJudge;
use crate::run_host::auto_effort::TurnJudgeInput;
use crate::run_host::run_seams::EnvReader;

/// The ledger source of an effort judge's request: the request log names it beside its session.
pub const JUDGE_SOURCE: &str = "effort-judge";
/// The ledger's provider of the remote judge: TypeSafe's System One API.
const REMOTE_PROVIDER: &str = "typesafe";

/// Where a remote judge's requests are recorded: the usage queue (read per request), the price
/// table and the clock.
pub struct JudgeLedger {
    pub sink: Arc<dyn Fn() -> Option<Arc<dyn UsageSink>> + Send + Sync>,
    pub pricing: Arc<dyn UsagePricing>,
    pub clock: Arc<dyn Clock>,
}

/// The ledger row of one remote judgment, from what the API reported: a failure that reported no
/// usage is a request with zero tokens, an answer that reported none is unmeasured.
fn usage_row(call: &RemoteCall, session_id: &str, owner_session_id: &str, now_ms: i64, pricing: &dyn UsagePricing) -> Result<UsageRow, String> {
    let facts = if call.input_tokens.is_some() || call.output_tokens.is_some() {
        // The API reports tokens, never a cost: the price table prices them, or the row is unpriced.
        Facts {
            input_tokens: Some(call.input_tokens.unwrap_or(0) as f64),
            output_tokens_known: call.output_tokens.is_some(),
            output_tokens: call.output_tokens.unwrap_or(0) as f64,
            cost_usd: None,
            ..Facts::FAILED
        }
    } else if call.failed {
        Facts::FAILED
    } else {
        Facts::UNMEASURED
    };
    let duration_ms = call.duration_ms as f64;
    let args = RecordArgs {
        ts: now_ms,
        provider: REMOTE_PROVIDER.to_owned(),
        model: call.model.clone(),
        requested_model: call.model.clone(),
        requested_provider: String::new(),
        status: if call.failed { "failed" } else { "completed" }.to_owned(),
        attempts: 1.0,
        ttft_ms: None,
        elapsed_ms: duration_ms,
        pricing_model: None,
        session_id: Some(session_id.to_owned()),
        owner_session_id: Some(owner_session_id.to_owned()),
        source_type: JUDGE_SOURCE.to_owned(),
        facts,
        // The System One API has no prompt cache: its input count is the whole input.
        input_tokens_inclusive: true,
        media: None,
        service_tier: None,
        request_service_tier: None,
        response_id: call.request_id.clone(),
        account: String::new(),
        effort: String::new(),
        duration_ms,
        origin: None,
        id: None,
    };
    make_usage_record(&args, pricing, &random_uuid)
}

/// The turn judge: the shared model plus Node's waits (`MIXDOG_EFFORT_JUDGE_TIMEOUT_MS` and
/// `MIXDOG_EFFORT_JUDGE_COLD_WAIT_MS` read once, at construction).
pub struct ModelTurnJudge {
    model: Arc<EffortJudgeModel>,
    timing: JudgeTiming,
    ledger: Option<Arc<JudgeLedger>>,
}

impl ModelTurnJudge {
    pub fn new(model: Arc<EffortJudgeModel>, env: &EnvReader) -> Self {
        Self { model, timing: JudgeTiming::from_env(&**env), ledger: None }
    }

    /// With explicit waits (tests, hosts that choose them).
    pub fn with_timing(model: Arc<EffortJudgeModel>, timing: JudgeTiming) -> Self {
        Self { model, timing, ledger: None }
    }

    /// Records every request a remote judge sends in `ledger`, under the turn's session.
    pub fn with_ledger(mut self, ledger: JudgeLedger) -> Self {
        self.ledger = Some(Arc::new(ledger));
        self
    }

    /// Queues the row of `call`. The turn does not wait for it: a ledger failure is logged the way
    /// usage accounting logs it and never fails the judgment.
    fn record(&self, call: RemoteCall, session_id: String, owner_session_id: String) {
        let Some(ledger) = self.ledger.clone() else { return };
        drop(mixdog_rt::spawn("effort-judge-usage", mixdog_rt::TaskClass::Work, async move {
            let Some(sink) = (ledger.sink)() else { return };
            let saved = match usage_row(&call, &session_id, &owner_session_id, ledger.clock.now_ms(), ledger.pricing.as_ref()) {
                Ok(row) => sink.record_queued(row).await,
                Err(error) => Err(error),
            };
            if let Err(error) = saved {
                mixdog_rt::node_stderr!("[usage-ledger] RECORD NOT SAVED: {error}");
            }
        }));
    }
}

#[async_trait]
impl TurnJudge for ModelTurnJudge {
    async fn judge(&self, input: TurnJudgeInput) -> JudgeAnswer {
        let TurnJudgeInput { request, prev, prev_request, session_id, owner_session_id } = input;
        // The turn is about to judge: keep the model loaded under it (`holdEffortJudgeWarm`).
        self.model.hold_warm();
        let (verdict, call) = self.model.judge_turn_with_call(TurnInput { request, prev, prev_request }, self.timing).await;
        if let Some(call) = call {
            self.record(call, session_id, owner_session_id);
        }
        match verdict {
            TurnVerdict::Probs { probs, ms } => JudgeAnswer::Probs { probs, ms },
            TurnVerdict::Skipped(why) => JudgeAnswer::Skipped(why),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use mixdog_services::effort_judge::ModelConfig;
    use mixdog_services::effort_judge::model::OrtRuntime;

    use super::*;

    fn request() -> TurnJudgeInput {
        TurnJudgeInput {
            request: "fix the bug".into(),
            prev: "ok".into(),
            prev_request: "hi".into(),
            session_id: "sess_1".into(),
            owner_session_id: String::new(),
        }
    }

    struct Unpriced;
    impl UsagePricing for Unpriced {
        fn price_usage(&self, args: &mixdog_ai::catalog::UsageArgs) -> mixdog_ai::catalog::PricedUsage {
            mixdog_ai::catalog::PricedUsage { input: args.input_tokens, cost_usd: None, rates: serde_json::Map::new() }
        }
    }

    #[test]
    fn a_remote_judgment_is_a_ledger_row_under_the_turns_session() {
        let answered = RemoteCall {
            model: "jev-1.14.0".into(),
            duration_ms: 318,
            failed: false,
            input_tokens: Some(318),
            output_tokens: Some(31),
            request_id: "req_1".into(),
        };
        let row = usage_row(&answered, "sess_1", "sess_0", 1_800_000_000_000, &Unpriced).unwrap();
        assert_eq!(
            (row.provider.as_str(), row.model.as_str(), row.source_type.as_str(), row.status.as_str(), row.response_id.as_str()),
            ("typesafe", "jev-1.14.0", "effort-judge", "completed", "req_1")
        );
        assert_eq!((row.session_id.as_str(), row.owner_session_id.as_deref()), ("sess_1", Some("sess_0")));
        assert_eq!((row.input, row.output, row.duration_ms, row.cost_usd, row.cost_source.as_str()), (318.0, 31.0, 318.0, None, "unpriced"));

        // A missed deadline reported nothing: a failed request with zero tokens, which statistics do not count.
        let missed = RemoteCall { model: "jev-1.14.0".into(), duration_ms: 3000, failed: true, ..RemoteCall::default() };
        let row = usage_row(&missed, "sess_1", "", 1_800_000_000_000, &Unpriced).unwrap();
        assert_eq!((row.status.as_str(), row.cost_source.as_str(), row.input, row.cost_usd, row.owner_session_id), ("failed", "none", 0.0, Some(0.0), None));
    }

    #[test]
    fn the_waits_are_nodes_and_the_env_raises_them_only_when_positive() {
        let none = JudgeTiming::from_env(&|_| None);
        assert_eq!(
            (none.warm, none.queue, none.cold, none.retry),
            (Duration::from_millis(500), Duration::from_secs(1), Duration::from_secs(3), Duration::from_secs(60))
        );
        let set = |timeout: &'static str, cold: &'static str| {
            JudgeTiming::from_env(&move |name| Some(if name == "MIXDOG_EFFORT_JUDGE_TIMEOUT_MS" { timeout } else { cold }.to_owned()))
        };
        let raised = set("1200", " 5000 ");
        assert_eq!((raised.warm, raised.cold), (Duration::from_millis(1200), Duration::from_secs(5)));
        for bad in ["0", "-5", "soon", ""] {
            let kept = set(bad, bad);
            assert_eq!((kept.warm, kept.cold), (Duration::from_millis(500), Duration::from_secs(3)), "{bad:?}");
        }
    }

    fn judge_over(dir: &std::path::Path, timing: JudgeTiming) -> ModelTurnJudge {
        let config = ModelConfig { dir: dir.to_owned(), explicit: true, ort_library: OrtRuntime::Library(dir.join("no-ort")) };
        let model = EffortJudgeModel::new(config, mixdog_services::effort_judge::JudgeLanes::of(&mixdog_rt::testing::tokens())).unwrap();
        ModelTurnJudge::with_timing(model, timing)
    }
    #[tokio::test]
    async fn a_turn_that_judges_holds_the_model_loaded_even_when_the_judgment_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let judge = judge_over(dir.path(), JudgeTiming::from_env(&|_| None));
        assert!(!judge.model.is_held_warm());
        assert_eq!(judge.judge(request()).await, JudgeAnswer::Skipped("model-missing".into()));
        assert!(judge.model.is_held_warm(), "the lease is renewed before the judgment, as Node's turn does");
    }
    #[tokio::test]
    async fn a_model_that_is_not_installed_skips_the_turn_as_nodes_judge_client_does() {
        let dir = tempfile::tempdir().unwrap();
        let judge = judge_over(dir.path(), JudgeTiming::from_env(&|_| None));
        assert_eq!(judge.judge(request()).await, JudgeAnswer::Skipped("model-missing".into()));
    }
    #[tokio::test]
    async fn a_model_that_fails_to_load_skips_with_the_load_error_and_is_not_retried_inside_the_back_off() {
        let dir = tempfile::tempdir().unwrap();
        crate::run_host::fixture_fs::write(dir.path().join("model.onnx"), b"not a model");
        crate::run_host::fixture_fs::write(dir.path().join("tokenizer.json"), b"{}");
        let judge = judge_over(dir.path(), JudgeTiming::from_env(&|_| None));
        let JudgeAnswer::Skipped(first) = judge.judge(request()).await else { panic!("a broken model cannot answer") };
        assert!(first.starts_with("load-error: "), "{first}");
        // The next turn is turned away with the same reason, without loading again.
        assert_eq!(judge.judge(request()).await, JudgeAnswer::Skipped(first));
    }
}
