//! The persistent harness in the run loop: what a Lead turn's requests carry under the persistent effort of the
//! subscription route, and what the transcript keeps of it.

use mixdog_agent::effort::EffortMode;
use mixdog_agent::effort::EffortRoute;
use mixdog_agent::effort::EffortSnapshot;
use mixdog_agent::effort::EffortWiring;
use mixdog_agent::effort::ProjectingAdapter;
use mixdog_agent::persistent::PersistentTurn;
use mixdog_agent::persistent::Request;
use mixdog_agent::persistent::kind_of;
use mixdog_agent::persistent::rows_for;
use mixdog_ai::persistent::PersistentFacts;
use mixdog_ai::persistent::TurnBudget;
use mixdog_core_api::domain::provider::ConnectionInfo;
use mixdog_core_api::domain::provider::Exposure;
use mixdog_core_api::domain::provider::Role;

use super::*;

/// 2026-12-07T14:00:00Z in Unix milliseconds.
const START: i64 = 1_796_652_000_000;

const CLOCK_START: &str = "Developer:<current_time_reminder>It is 2026-12-07 14:00:00 UTC.</current_time_reminder>";
const MODE: &str = "Developer:<persistent_mode>\nKeep going.\n</persistent_mode>";
const BUDGET: &str = "Developer:<developer_instructions>Be persistent.</developer_instructions>\n\nThe task deadline is 2026-12-08 14:00:00 UTC.";

fn facts() -> PersistentFacts {
    PersistentFacts {
        instructions: Some("Keep going.".into()),
        turn_budget: Some(TurnBudget {
            instructions: "Be persistent.".into(),
            deadline_template: "The task deadline is {{ deadline }}.".into(),
            budget_seconds: 86_400,
            refresh_interval_seconds: Some(43_200),
        }),
    }
}

/// The scripted provider as the subscription route's, with a clock that moves as each attempt arrives.
struct Subscription {
    id: ProviderId,
    inner: Arc<Scripted>,
    clock: Arc<FixedClock>,
    step_ms: i64,
}

#[async_trait]
impl ProviderAdapter for Subscription {
    fn id(&self) -> &ProviderId {
        &self.id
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
        self.clock.0.fetch_add(self.step_ms, Ordering::Relaxed);
        self.inner.attempt(request).await
    }
    fn release_send(&self, group: &str) {
        self.inner.release_send(group);
    }
}

/// A harness whose provider is the subscription route's; its clock reads `START` and moves two seconds an attempt.
fn subscription(script: Vec<Attempt>) -> (Harness, Arc<dyn ProviderAdapter>) {
    let mut h = Harness::new(script);
    h.clock.0.store(START, Ordering::Relaxed);
    let provider: Arc<dyn ProviderAdapter> =
        Arc::new(Subscription { id: ProviderId::from("openai-oauth"), inner: h.provider.clone(), clock: h.clock.clone(), step_ms: 2_000 });
    h.real = Some((provider.clone(), Arc::new(MockRetryDecider)));
    (h, provider)
}

/// A turn of the route at `effort`; a Lead session's when `lead`.
fn turn_config(provider: &Arc<dyn ProviderAdapter>, effort: &str, lead: bool) -> RunConfig {
    let mut cfg = config();
    let snapshot = EffortSnapshot {
        provider: "openai-oauth".into(),
        model: "m".into(),
        mode: EffortMode::Responses,
        initial_effort: effort.into(),
        effort: effort.into(),
        judged: false,
    };
    cfg.effort = Some(EffortWiring {
        route: EffortRoute {
            provider: "openai-oauth".into(),
            model: "m".into(),
            mode: Some(EffortMode::Responses),
            allowed: ["high", "persistent"].map(String::from).to_vec(),
            seed: Some(snapshot),
            wire: Arc::new(|effort| Some(mixdog_ai::effort::persistent_wire(effort).to_owned())),
        },
        adapter: Arc::new(ProjectingAdapter::new(provider.clone())),
    });
    cfg.persistent = lead.then(|| PersistentTurn::new(Arc::new(|_: &str, _: &str| facts()), START as u64));
    cfg
}

/// The same judged by the production decider, with an owner that can withdraw nothing it showed (the core's run host).
fn product(script: Vec<Attempt>) -> (Harness, Arc<dyn ProviderAdapter>) {
    let (mut h, provider) = subscription(script);
    h.real = Some((provider.clone(), Arc::new(mixdog_ai::retry::StandardRetryDecider)));
    h.observer = Observer::new(Retracted::Refused);
    Arc::get_mut(&mut h.observer).expect("one owner").reset_channel = false;
    (h, provider)
}

/// A connection that ended under the stream while a tool call's input was arriving.
fn input_cut(text_emitted: bool) -> Step {
    let mut error = ProviderError::transport(TransportFault::H2GoAway { code: 0 }, DeliveryState::Accepted);
    error.exposure = Exposure { tool_input_cut: true, text_emitted, ..Exposure::default() };
    error.connection = Some(ConnectionInfo { id: 7, protocol: "h2" });
    Step::Fail(error)
}

/// The first request states the time, the instructions and the turn's budget after the prompt; its retry is the same
/// request; the next one adds only the time it is by then, after the reply and its result. The transcript keeps the rows
/// of the answered requests where they were sent.
#[tokio::test]
async fn a_turn_under_the_persistent_effort_carries_the_harness_rows_and_keeps_those_of_its_answered_requests() {
    let reset = ProviderError::transport(TransportFault::Reset, DeliveryState::Ambiguous);
    let (h, provider) = subscription(vec![
        Attempt::Reject(reset),
        turn(vec![text("looking"), call("c1", "echo", json!({"a": 1})), done(StopReason::ToolUse)]),
        turn(vec![text("all done"), done(StopReason::EndTurn)]),
    ]);
    let output = finish(h.run(turn_config(&provider, "persistent", true), vec![Echo::tool()], vec![AgentMessage::user("go")])).await;
    assert_eq!(output.response.content, "all done");
    let requests = h.provider.requests();
    let first = ["User:go", CLOCK_START, MODE, BUDGET];
    assert_eq!(wire_dump(&requests[0]), first);
    assert_eq!(wire_dump(&requests[1]), first, "the retry, two seconds later, is the same request");
    let later = "Developer:<current_time_reminder>It is 2026-12-07 14:00:04 UTC.</current_time_reminder>";
    assert_eq!(wire_dump(&requests[2]), ["User:go", CLOCK_START, MODE, BUDGET, "Assistant:looking", "Tool:echo:{\"a\":1}", later]);
    let kept = dump(&output.transcript);
    assert_eq!(kept.len(), 7);
    assert_eq!(kept[4..], ["assistant[echo#c1]:looking", "tool#c1(Normal):echo:{\"a\":1}", &later.replace("Developer:", "developer:")]);
    let stored: Vec<Role> = h.sink.committed.lock().unwrap().iter().map(AgentMessage::role).collect();
    assert_eq!(stored, [Role::Developer, Role::Developer, Role::Developer, Role::Assistant, Role::Tool, Role::Developer]);
}

/// A request that is never answered leaves nothing: the transcript still ends with the prompt the turn is retried from.
#[tokio::test]
async fn the_rows_of_a_request_that_fails_are_not_kept() {
    let refused = ProviderError::new(ErrorKind::InvalidRequest, DeliveryState::NotSent);
    let (h, provider) = subscription(vec![Attempt::Reject(refused)]);
    let failure = h.run(turn_config(&provider, "persistent", true), vec![], vec![AgentMessage::user("go")]).run().await.err().expect("the turn fails");
    assert_eq!(wire_dump(&h.provider.requests()[0]), ["User:go", CLOCK_START, MODE, BUDGET]);
    assert_eq!(dump(&failure.transcript), ["user:go"]);
    assert!(h.sink.committed.lock().unwrap().is_empty());
}

/// The route's listing was not published when the turn began. The request under way is sent again as it was sent, though
/// the listing was published while it waited; the next request, at which the facts first exist for it, states the
/// instructions and the budget as first deliveries, the budget on the clock the turn began at.
#[tokio::test]
async fn facts_published_during_a_turn_are_delivered_at_the_next_request() {
    let (h, provider) = subscription(vec![
        Attempt::Reject(ProviderError::transport(TransportFault::Reset, DeliveryState::Ambiguous)),
        turn(vec![text("looking"), call("c1", "echo", json!({"a": 1})), done(StopReason::ToolUse)]),
        turn(vec![text("all done"), done(StopReason::EndTurn)]),
    ]);
    let mut cfg = turn_config(&provider, "persistent", true);
    let clock = h.clock.clone();
    let published = move |_: &str, _: &str| if clock.0.load(Ordering::Relaxed) > START { facts() } else { PersistentFacts::default() };
    cfg.persistent = Some(PersistentTurn::new(Arc::new(published), START as u64));
    finish(h.run(cfg, vec![Echo::tool()], vec![AgentMessage::user("go")])).await;
    let requests = h.provider.requests();
    assert_eq!(wire_dump(&requests[0]), ["User:go", CLOCK_START]);
    assert_eq!(wire_dump(&requests[1]), ["User:go", CLOCK_START], "the retry is the request that was sent");
    let later = "Developer:<current_time_reminder>It is 2026-12-07 14:00:04 UTC.</current_time_reminder>";
    assert_eq!(wire_dump(&requests[2])[2..], ["Assistant:looking", "Tool:echo:{\"a\":1}", later, MODE, BUDGET]);
}

/// A reply cut while a tool call's input arrived is replayed with a notice, and with the text an owner that withdraws
/// nothing keeps of it: the replay is the request that was sent and then what the recovery added, and the rows are stored
/// where they were sent, whether the reply had begun or not.
#[tokio::test]
async fn a_replay_after_a_cut_reply_extends_the_request_that_was_sent() {
    for kept in [false, true] {
        let cut = if kept { vec![text("part"), input_cut(true)] } else { vec![input_cut(false)] };
        let (h, provider) = product(vec![turn(cut), turn(vec![text("split"), done(StopReason::EndTurn)])]);
        let output = finish(h.run(turn_config(&provider, "persistent", true), vec![Echo::tool()], vec![AgentMessage::user("go")])).await;
        let requests = h.provider.requests();
        let sent = wire_dump(&requests[0]);
        assert_eq!(sent, ["User:go", CLOCK_START, MODE, BUDGET]);
        let replay = wire_dump(&requests[1]);
        assert_eq!(replay[..4], sent[..], "kept={kept}: {replay:?}");
        let added: Vec<&str> = replay[4..].iter().map(|line| line.split(':').next().unwrap_or_default()).collect();
        assert_eq!(added, if kept { vec!["Assistant", "User"] } else { vec!["User"] }, "kept={kept}: {replay:?}");
        let stored = dump(&output.transcript);
        assert!(stored[1..4].iter().all(|line| line.starts_with("developer:")), "kept={kept}: {stored:?}");
        assert!(stored[if kept { 5 } else { 4 }].starts_with("user<StreamCutRecovery>"), "kept={kept}: {stored:?}");
    }
}

/// The route's budget is first published half a day into the turn, its refresh interval already passed: the request that
/// first states it gives the deadline from now, not the one of the turn's start that would be due for renewal at once.
/// That request's reply is cut and replayed: the replay carries the rows the request was sent with and no budget row
/// more.
#[tokio::test]
async fn a_budget_first_stated_after_its_interval_runs_from_now_and_its_replay_states_no_other() {
    const HALF_DAY_MS: i64 = 43_200_000;
    let (mut h, _) = product(vec![
        turn(vec![text("looking"), call("c1", "echo", json!({"a": 1})), done(StopReason::ToolUse)]),
        turn(vec![text("part"), input_cut(true)]),
        turn(vec![text("split"), done(StopReason::EndTurn)]),
    ]);
    let provider: Arc<dyn ProviderAdapter> =
        Arc::new(Subscription { id: ProviderId::from("openai-oauth"), inner: h.provider.clone(), clock: h.clock.clone(), step_ms: HALF_DAY_MS });
    h.real = Some((provider.clone(), Arc::new(mixdog_ai::retry::StandardRetryDecider)));
    let mut cfg = turn_config(&provider, "persistent", true);
    let clock = h.clock.clone();
    let published = move |_: &str, _: &str| PersistentFacts { turn_budget: facts().turn_budget.filter(|_| clock.0.load(Ordering::Relaxed) > START), ..facts() };
    cfg.persistent = Some(PersistentTurn::new(Arc::new(published), START as u64));
    finish(h.run(cfg, vec![Echo::tool()], vec![AgentMessage::user("go")])).await;
    let requests = h.provider.requests();
    assert_eq!(wire_dump(&requests[0]), ["User:go", CLOCK_START, MODE]);
    let sent = wire_dump(&requests[1]);
    assert_eq!(
        sent[3..],
        [
            "Assistant:looking",
            "Tool:echo:{\"a\":1}",
            "Developer:<current_time_reminder>It is 2026-12-08 02:00:00 UTC.</current_time_reminder>",
            "Developer:<developer_instructions>Be persistent.</developer_instructions>\n\nThe task deadline is 2026-12-09 02:00:00 UTC.",
        ]
    );
    let replay = wire_dump(&requests[2]);
    assert_eq!(replay[..sent.len()], sent[..], "{replay:?}");
    let added: Vec<&str> = replay[sent.len()..].iter().map(|line| line.split(':').next().unwrap_or_default()).collect();
    assert_eq!(added, ["Assistant", "User"], "{replay:?}");
}

/// A stop that lands in a reply keeps what was streamed of it: the rows the request carried are stored by then, ahead of
/// that reply, so the next request does not state the instructions and the budget after it.
#[tokio::test]
async fn a_reply_stopped_midway_is_kept_after_the_rows_its_request_carried() {
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let stopped = Step::Wire(
        Box::pin(async move {
            stop.cancel();
            std::future::pending::<()>().await;
        }),
        "the stop",
    );
    let (mut h, provider) = subscription(vec![turn(vec![text("part"), stopped])]);
    h.cancel = cancel;
    let failure = h.run(turn_config(&provider, "persistent", true), vec![], vec![AgentMessage::user("go")]).run().await.err().expect("the turn is stopped");
    assert!(matches!(failure.error, AgentError::Aborted), "{:?}", failure.error);
    let lower = |line: &str| line.replace("Developer:", "developer:");
    assert_eq!(dump(&failure.transcript), ["user:go".to_owned(), lower(CLOCK_START), lower(MODE), lower(BUDGET)]);
    let stored: Vec<Role> = h.sink.committed.lock().unwrap().iter().map(AgentMessage::role).collect();
    assert_eq!(stored, [Role::Developer, Role::Developer, Role::Developer]);

    // The host keeps the streamed text after what is stored; the turn goes on from there.
    let mut history = failure.transcript;
    history.extend([AgentMessage::assistant("part", Vec::new()), AgentMessage::user("and then")]);
    let (h, provider) = subscription(vec![turn(vec![text("ok"), done(StopReason::EndTurn)])]);
    finish(h.run(turn_config(&provider, "persistent", true), vec![], history)).await;
    assert_eq!(wire_dump(&h.provider.requests()[0]), ["User:go", CLOCK_START, MODE, BUDGET, "Assistant:part", "User:and then"]);
}

/// A failed request the run answers by starting a new one (here on the next model of the route's chain) leaves nothing
/// held: the new request reads the time for itself.
#[tokio::test]
async fn a_request_started_anew_after_a_failed_one_reads_the_time_again() {
    let (mut h, provider) = subscription(vec![refused()]);
    let next = Scripted::new(vec![turn(vec![text("ok"), done(StopReason::EndTurn)])]);
    let seated: Arc<dyn ProviderAdapter> =
        Arc::new(Subscription { id: ProviderId::from("openai-oauth"), inner: next.clone(), clock: h.clock.clone(), step_ms: 2_000 });
    let mut request = mixdog_agent::env::RouteSwitchRequest::default();
    request.options.effort = Some("persistent".into());
    h.route = Some(PlayRoute::new(
        RouteDecision::Switch(RouteSwitch {
            provider: seated,
            model: "m2".into(),
            notice: "m refused — switched to m2.".into(),
            notice_payload: None,
            request,
            effort: None,
            text_only: None,
        }),
        Vec::new(),
    ));
    finish(h.run(turn_config(&provider, "persistent", true), vec![], vec![AgentMessage::user("go")])).await;
    assert_eq!(wire_dump(&h.provider.requests()[0]), ["User:go", CLOCK_START, MODE, BUDGET]);
    let later = "Developer:<current_time_reminder>It is 2026-12-07 14:00:02 UTC.</current_time_reminder>";
    assert_eq!(wire_dump(&next.requests()[0]), ["User:go", later, MODE, BUDGET]);
}

/// A route that takes no mid-conversation effort update has no projection, and its requests still carry the turn's
/// effort: the harness follows that effort. Such a turn at the persistent effort carries the rows and retires nothing an
/// earlier turn left standing; at another effort it retires them.
#[tokio::test]
async fn a_route_without_effort_updates_is_under_the_harness_by_the_effort_its_requests_carry() {
    let unwired = |provider: &Arc<dyn ProviderAdapter>, effort: &str| {
        let mut cfg = turn_config(provider, effort, true);
        cfg.effort = None;
        cfg.options.effort = Some(effort.into());
        cfg
    };
    let (h, provider) = subscription(vec![turn(vec![text("ok"), done(StopReason::EndTurn)])]);
    finish(h.run(unwired(&provider, "persistent"), vec![], vec![AgentMessage::user("go")])).await;
    assert_eq!(wire_dump(&h.provider.requests()[0]), ["User:go", CLOCK_START, MODE, BUDGET]);

    let earlier = (START - 3_600_000) as u64;
    let standing = Request { in_force: true, facts: &facts(), turn: "earlier", turn_started_ms: earlier, budget_clock_ms: None, now_ms: earlier };
    let mut history = vec![AgentMessage::user("old")];
    let rows = rows_for(&history, &standing).rows;
    history.extend(rows);
    history.extend([AgentMessage::assistant("done", Vec::new()), AgentMessage::user("go")]);
    let (h, provider) = subscription(vec![turn(vec![text("ok"), done(StopReason::EndTurn)])]);
    finish(h.run(unwired(&provider, "persistent"), vec![], history.clone())).await;
    assert_eq!(wire_dump(&h.provider.requests()[0])[5..], ["User:go", CLOCK_START, BUDGET], "the instructions stand; the budget is this turn's");

    let (h, provider) = subscription(vec![turn(vec![text("ok"), done(StopReason::EndTurn)])]);
    finish(h.run(unwired(&provider, "high"), vec![], history)).await;
    assert_eq!(
        wire_dump(&h.provider.requests()[0])[5..],
        [
            "User:go",
            "Developer:<persistent_mode>\nThe previously provided persistent-mode instructions no longer apply.\n</persistent_mode>",
            "Developer:The previous reasoning budget and deadline no longer apply.",
        ]
    );
}

/// Records, in milliseconds since `since`, when each of its calls began.
struct Stamp {
    spec: ToolSpec,
    since: mixdog_rt::time::Instant,
    began: Mutex<Vec<u128>>,
}

#[async_trait]
impl Tool for Stamp {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    async fn call(&self, _ctx: &ToolContext, _args: JsonValue) -> ToolOutcome {
        self.began.lock().unwrap().push(self.since.elapsed().as_millis());
        Ok(ToolOutput { parts: vec![ToolPart::Text("stamped".into())], ..ToolOutput::default() })
    }
}

/// A request under the harness is sent the harness's `sleep` after the session's own tools, and a request that is not
/// is sent none. Two identical sleeps in one reply are two waits: each runs and reports its own wall time, the second
/// once the first is over, and the call after them starts when both have ended.
#[tokio::test(start_paused = true)]
async fn each_sleep_of_a_reply_is_its_own_wait_and_the_calls_after_it_wait_for_it() {
    let sleep: Arc<dyn Tool> = Arc::new(mixdog_tools::exec::SleepTool::new(mixdog_tools::exec::WakeHub::new()));
    let stamp = Arc::new(Stamp {
        spec: ToolSpec { name: "stamp".into(), description: "stamp".into(), ..Echo::tool().spec().clone() },
        since: mixdog_rt::time::Instant::now(),
        began: Mutex::default(),
    });
    let wait = json!({"duration_ms": 30_000});
    let calls = vec![call("s1", "sleep", wait.clone()), call("s2", "sleep", wait), call("e1", "stamp", json!({})), done(StopReason::ToolUse)];
    let (h, provider) = subscription(vec![turn(calls), turn(vec![text("ok"), done(StopReason::EndTurn)])]);
    let mut cfg = turn_config(&provider, "persistent", true);
    cfg.persistent = Some(PersistentTurn { tool: Some(sleep.clone()), ..PersistentTurn::new(Arc::new(|_: &str, _: &str| facts()), START as u64) });
    let output = finish(h.run(cfg, vec![stamp.clone() as Arc<dyn Tool>], vec![AgentMessage::user("go")])).await;
    let requests = h.provider.requests();
    assert_eq!(requests[0].tools.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(), ["stamp", "sleep"]);
    let results: Vec<String> = dump(&output.transcript).into_iter().filter(|line| line.starts_with("tool#")).collect();
    assert_eq!(
        results,
        [
            "tool#s1(Normal):Wall time: 30.0000 seconds\nSleep completed.",
            "tool#s2(Normal):Wall time: 30.0000 seconds\nSleep completed.",
            "tool#e1(Normal):stamped",
        ]
    );
    assert_eq!(*stamp.began.lock().unwrap(), [60_000], "after both waits");

    let (h, provider) = subscription(vec![turn(vec![text("ok"), done(StopReason::EndTurn)])]);
    let mut cfg = turn_config(&provider, "high", true);
    cfg.persistent = Some(PersistentTurn { tool: Some(sleep), ..PersistentTurn::new(Arc::new(|_: &str, _: &str| facts()), START as u64) });
    finish(h.run(cfg, vec![stamp as Arc<dyn Tool>], vec![AgentMessage::user("go")])).await;
    assert_eq!(h.provider.requests()[0].tools.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(), ["stamp"]);
}

/// Keeps a summary and the turn under way, without the harness's rows.
struct KeepsTurn;

#[async_trait]
impl Compactor for KeepsTurn {
    fn estimate_tokens(&self, messages: &[AgentMessage]) -> u64 {
        messages.len() as u64 * 100
    }
    async fn session_pressure(&self, _: &[AgentMessage], _: &[mixdog_core_api::domain::provider::ToolDefinition]) -> SessionPressure {
        SessionPressure { tokens: None, unanchored: false, single_shot_consumed: false, reading: None, reading_count: None }
    }
    async fn preflight_attachments(&self, _: &[AgentMessage]) -> Option<mixdog_agent::compact::fresh::Preflight> {
        None
    }
    async fn reduces(&self, request: &CompactRequest<'_>) -> bool {
        request.messages.len() > 2
    }
    fn request_media(&self, _: &[AgentMessage]) -> bool {
        false
    }
    async fn compact(&self, request: CompactRequest<'_>) -> Result<CompactOutput, CompactError> {
        let prompt = request.messages.iter().rposition(|m| m.role() == Role::User).unwrap_or(0);
        let mut kept = vec![AgentMessage::user("[summary]")];
        kept.extend(request.messages[prompt..].iter().filter(|m| kind_of(m).is_none()).cloned());
        Ok(CompactOutput {
            dropped_count: (request.messages.len() + 1 - kept.len()) as u64,
            messages: kept,
            usage: None,
            input_excludes_cache: false,
            dropped: None,
            skipped: false,
            pipeline_ms: 0.0,
            summary_ms: None,
            summary_route: None,
        })
    }
}

/// A compaction in the middle of the turn rebuilt the context without the harness's rows: the next request states the
/// instructions and the turn's budget in full again, the deadline the one the turn was given.
#[tokio::test]
async fn a_context_rebuilt_in_the_turn_gets_the_instructions_and_the_budget_in_full_again() {
    let calls = vec![text("on it"), call("c1", "echo", json!({})), call("c2", "echo", json!({})), call("c3", "echo", json!({})), done(StopReason::ToolUse)];
    let (mut h, provider) = subscription(vec![turn(calls), turn(vec![text("ok"), done(StopReason::EndTurn)])]);
    h.real_compactor = Some(Arc::new(KeepsTurn));
    let mut cfg = turn_config(&provider, "persistent", true);
    cfg.compact = Some(compact_settings());
    let mut messages: Vec<AgentMessage> = (0..3).map(|i| AgentMessage::user(format!("m{i}"))).collect();
    messages.push(AgentMessage::user("latest"));
    finish(h.run(cfg, vec![Echo::tool()], messages)).await;
    let requests = h.provider.requests();
    assert_eq!(wire_dump(&requests[0]), ["User:m0", "User:m1", "User:m2", "User:latest", CLOCK_START, MODE, BUDGET]);
    // Eleven rows by the second request: the pass keeps the summary and the turn.
    let rebuilt = wire_dump(&requests[1]);
    assert_eq!(rebuilt[..3], ["User:[summary]", "User:latest", "Assistant:on it"]);
    assert_eq!(rebuilt[6..], ["Developer:<current_time_reminder>It is 2026-12-07 14:00:02 UTC.</current_time_reminder>", MODE, BUDGET]);
}

/// The rows are a Lead turn's under the persistent effort: at another effort, or on another session's turn, the
/// request is the transcript alone. A Lead turn at another effort retires what an earlier turn left standing, once.
#[tokio::test]
async fn only_a_lead_turn_under_the_effort_carries_rows_and_leaving_it_retires_them() {
    for (effort, lead) in [("high", true), ("persistent", false)] {
        let (h, provider) = subscription(vec![turn(vec![text("ok"), done(StopReason::EndTurn)])]);
        let output = finish(h.run(turn_config(&provider, effort, lead), vec![], vec![AgentMessage::user("go")])).await;
        assert_eq!(wire_dump(&h.provider.requests()[0]), ["User:go"], "{effort} lead={lead}");
        assert_eq!(dump(&output.transcript), ["user:go"]);
    }

    let earlier = (START - 3_600_000) as u64;
    let standing = Request { in_force: true, facts: &facts(), turn: "earlier", turn_started_ms: earlier, budget_clock_ms: None, now_ms: earlier };
    let mut history = vec![AgentMessage::user("old")];
    let rows = rows_for(&history, &standing).rows;
    history.extend(rows);
    history.extend([AgentMessage::assistant("done", Vec::new()), AgentMessage::user("go")]);
    let script = vec![turn(vec![text("looking"), call("c1", "echo", json!({})), done(StopReason::ToolUse)]), turn(vec![text("ok"), done(StopReason::EndTurn)])];
    let (h, provider) = subscription(script);
    finish(h.run(turn_config(&provider, "high", true), vec![Echo::tool()], history)).await;
    let requests = h.provider.requests();
    let retired = [
        "Developer:<persistent_mode>\nThe previously provided persistent-mode instructions no longer apply.\n</persistent_mode>",
        "Developer:The previous reasoning budget and deadline no longer apply.",
    ];
    assert_eq!(wire_dump(&requests[0])[4..], ["Assistant:done", "User:go", retired[0], retired[1]]);
    assert_eq!(wire_dump(&requests[1])[6..], [retired[0], retired[1], "Assistant:looking", "Tool:echo:{}"]);
}
