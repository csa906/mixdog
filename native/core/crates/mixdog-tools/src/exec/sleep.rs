//! `sleep` (openai/codex `tools/handlers/sleep.rs`, declared as a flat function): what keeps a turn under the persistent
//! effort open while it waits for something. New input for the turn ends it early, and so does the turn's end.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use mixdog_core_api::domain::tool::Tool;
use mixdog_core_api::domain::tool::ToolAnnotations;
use mixdog_core_api::domain::tool::ToolContext;
use mixdog_core_api::domain::tool::ToolError;
use mixdog_core_api::domain::tool::ToolErrorCode;
use mixdog_core_api::domain::tool::ToolOutcome;
use mixdog_core_api::domain::tool::ToolOutput;
use mixdog_core_api::domain::tool::ToolPart;
use mixdog_core_api::domain::tool::ToolSpec;
use mixdog_protocol::JsonValue;
use serde_json::json;

use super::task::describe_type;
use super::wake::WakeHub;

pub const SLEEP_TOOL_NAME: &str = "sleep";
const MAX_SLEEP_MS: u64 = 12 * 60 * 60 * 1000;

pub struct SleepTool {
    spec: ToolSpec,
    /// The hub the session reports new input for its threads to.
    wake: Arc<WakeHub>,
}

impl SleepTool {
    pub fn new(wake: Arc<WakeHub>) -> Self {
        let title = Some("Sleep".to_owned());
        let spec = ToolSpec {
            name: SLEEP_TOOL_NAME.to_owned(),
            title: title.clone(),
            aliases: Vec::new(),
            description: "Pause execution for a specified duration. The sleep ends early when new input arrives for the active turn. Returns the elapsed wall-clock time."
                .to_owned(),
            trigger: None,
            public: true,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "duration_ms": {
                        "type": "number",
                        "description": format!("How long to sleep in milliseconds. Must be between 1 and {MAX_SLEEP_MS}.")
                    }
                },
                "required": ["duration_ms"],
                "additionalProperties": false
            }),
            // It changes nothing, so a read-only surface holds it; each call is its own wait, which no other call's result
            // stands for and no other call runs beside (the reference handler is not parallel).
            annotations: ToolAnnotations {
                title,
                read_only_hint: Some(true),
                destructive_hint: Some(false),
                idempotent_hint: Some(false),
                open_world_hint: Some(false),
                agent_hidden: Some(true),
                ..ToolAnnotations::default()
            },
            parallel_safe: false,
            exclusive_with: Vec::new(),
        };
        Self { spec, wake }
    }
}

/// The sleep's length the arguments ask for, or the refusal the model is answered with.
#[allow(clippy::result_large_err, reason = "Preserve the canonical structured ToolError and ToolOutcome contract without per-error boxing.")]
fn duration_of(args: &JsonValue) -> Result<Duration, ToolError> {
    let invalid = |field: &str, text: String| ToolError::new(ToolErrorCode::InvalidArgs { field: field.into(), reason: text.clone() }, text);
    let JsonValue::Object(args) = args else {
        return Err(invalid("args", format!("Error: sleep arguments must be an object (got {})", describe_type(args))));
    };
    if let Some(key) = args.keys().find(|key| *key != "duration_ms") {
        return Err(invalid("args", format!("Error: sleep arg \"{key}\" is unsupported; use only duration_ms")));
    }
    let Some(value) = args.get("duration_ms") else {
        return Err(invalid("duration_ms", format!("Error: sleep requires \"duration_ms\", a whole number of milliseconds from 1 to {MAX_SLEEP_MS}")));
    };
    match value.as_f64().filter(|ms| ms.fract() == 0.0 && (1.0..=MAX_SLEEP_MS as f64).contains(ms)) {
        Some(ms) => Ok(Duration::from_millis(ms as u64)),
        None => Err(invalid("duration_ms", format!("Error: sleep arg \"duration_ms\" must be a whole number of milliseconds from 1 to {MAX_SLEEP_MS} (got {value})"))),
    }
}

#[async_trait]
impl Tool for SleepTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, ctx: &ToolContext, args: JsonValue) -> ToolOutcome {
        let duration = duration_of(&args)?;
        let started = mixdog_rt::time::Instant::now();
        // Input the session already holds for the thread releases the wait as it begins.
        let wait = self.wake.begin(&ctx.thread_id);
        let interrupted = tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => return Err(ToolError::new(ToolErrorCode::Cancelled, "Error: sleep cancelled")),
            _ = wait.released() => true,
            () = mixdog_rt::time::sleep(duration) => false,
        };
        let ended = if interrupted { "Sleep interrupted by new input." } else { "Sleep completed." };
        let text = format!("Wall time: {:.4} seconds\n{ended}", started.elapsed().as_secs_f64());
        Ok(ToolOutput { parts: vec![ToolPart::Text(text)], ..ToolOutput::default() })
    }
}

#[cfg(test)]
mod tests {
    use mixdog_protocol::ThreadId;

    use super::*;

    fn text(outcome: ToolOutcome) -> String {
        match outcome.expect("the sleep ran").parts.as_slice() {
            [ToolPart::Text(text)] => text.clone(),
            parts => panic!("{parts:?}"),
        }
    }

    fn refusal(outcome: ToolOutcome) -> (ToolErrorCode, String) {
        let error = outcome.expect_err("refused");
        (error.code, error.message_for_model)
    }

    /// A sleep of the longest length the tool takes runs to its end.
    #[tokio::test(start_paused = true)]
    async fn the_longest_sleep_runs_to_its_end() {
        let out = SleepTool::new(WakeHub::new()).call(&crate::orch::tests::ctx(), json!({"duration_ms": 43_200_000})).await;
        assert_eq!(text(out), "Wall time: 43200.0000 seconds\nSleep completed.");
    }

    /// New input for the thread ends a sleep when it arrives, a user message or a deliverable notification alike; input the
    /// session still holds when a sleep begins ends it at once. Input for another thread does not.
    #[tokio::test(start_paused = true)]
    async fn new_input_for_the_turn_ends_a_sleep_early() {
        let hub = WakeHub::new();
        let tool = SleepTool::new(hub.clone());
        let ctx = crate::orch::tests::ctx();
        let minute = || json!({"duration_ms": 60_000});
        let (out, ()) = tokio::join!(tool.call(&ctx, minute()), async {
            mixdog_rt::time::sleep(Duration::from_millis(1_500)).await;
            hub.user_input(&ctx.thread_id);
        });
        assert_eq!(text(out), "Wall time: 1.5000 seconds\nSleep interrupted by new input.");
        assert_eq!(text(tool.call(&ctx, minute()).await), "Wall time: 0.0000 seconds\nSleep interrupted by new input.", "the message is not delivered yet");

        hub.sync_pending(&ctx.thread_id, false);
        let (out, ()) = tokio::join!(tool.call(&ctx, minute()), async {
            mixdog_rt::time::sleep(Duration::from_millis(250)).await;
            hub.notification(&ctx.thread_id, Some("job-1"));
        });
        assert_eq!(text(out), "Wall time: 0.2500 seconds\nSleep interrupted by new input.");

        let (out, _) = tokio::join!(tool.call(&ctx, json!({"duration_ms": 2_000})), async { hub.user_input(&ThreadId::from("other")) });
        assert_eq!(text(out), "Wall time: 2.0000 seconds\nSleep completed.");
    }

    #[tokio::test(start_paused = true)]
    async fn the_turns_end_ends_a_sleep() {
        let (tool, ctx) = (SleepTool::new(WakeHub::new()), crate::orch::tests::ctx());
        let (out, ()) = tokio::join!(tool.call(&ctx, json!({"duration_ms": 43_200_000})), async {
            mixdog_rt::time::sleep(Duration::from_secs(5)).await;
            ctx.cancel.cancel();
        });
        assert_eq!(refusal(out), (ToolErrorCode::Cancelled, "Error: sleep cancelled".to_owned()));
    }

    /// Arguments outside the one the tool takes are refused unslept, with what to send instead.
    #[tokio::test(start_paused = true)]
    async fn arguments_outside_the_contract_are_refused_with_what_to_send() {
        let tool = SleepTool::new(WakeHub::new());
        let ctx = crate::orch::tests::ctx();
        let invalid = |field: &str, text: &str| (ToolErrorCode::InvalidArgs { field: field.into(), reason: text.into() }, text.to_owned());
        let range = |got: &str| format!("Error: sleep arg \"duration_ms\" must be a whole number of milliseconds from 1 to 43200000 (got {got})");
        for (args, got) in [
            (json!({"duration_ms": 0}), "0"),
            (json!({"duration_ms": 43_200_001}), "43200001"),
            (json!({"duration_ms": -5}), "-5"),
            (json!({"duration_ms": 1.5}), "1.5"),
            (json!({"duration_ms": "60s"}), "\"60s\""),
        ] {
            assert_eq!(refusal(tool.call(&ctx, args).await), invalid("duration_ms", &range(got)), "{got}");
        }
        assert_eq!(
            refusal(tool.call(&ctx, json!({})).await),
            invalid("duration_ms", "Error: sleep requires \"duration_ms\", a whole number of milliseconds from 1 to 43200000")
        );
        assert_eq!(
            refusal(tool.call(&ctx, json!({"duration_ms": 1_000, "reason": "build"})).await),
            invalid("args", "Error: sleep arg \"reason\" is unsupported; use only duration_ms")
        );
        assert_eq!(refusal(tool.call(&ctx, JsonValue::Null).await), invalid("args", "Error: sleep arguments must be an object (got null)"));
        assert_eq!(text(tool.call(&ctx, json!({"duration_ms": 1})).await), "Wall time: 0.0010 seconds\nSleep completed.");
    }
}
