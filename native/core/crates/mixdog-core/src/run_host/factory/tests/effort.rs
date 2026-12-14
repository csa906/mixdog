use super::*;

/// Once turn preparation has seated a picker edit, the provider receives those fields, not the
/// previous send's options or the fallback chain's defaults.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_next_provider_request_uses_the_seated_model_effort_and_speed() {
    let (provider, mut sent) = handing();
    let world = turn_world(provider).await;
    let (id, handle) = started_thread(&world, json!({ "provider": "scripted", "model": "fallback", "fast": false })).await;
    let mut requests = Vec::new();
    for (n, op) in ["first", "second"].into_iter().enumerate() {
        if n == 1 {
            handle
                .request(CoreRequest {
                    method: Method("thread/header/patch"),
                    params: json!({ "threadId": id, "set": {
                        "model": "selected", "effort": "high", "effortAuto": false, "fast": true, "modelParameters": { "serviceTier": "ultrafast" }
                    }}),
                    op: None,
                    ctx: CallContext::internal("test"),
                })
                .await
                .unwrap();
        }
        let before = handle.header_snapshot().get("turnCoverage").cloned();
        handle.request(request("turn/start", json!({ "threadId": id, "opId": op, "input": { "prompt": op } }), op)).await.unwrap();
        requests.push(tokio::time::timeout(Duration::from_secs(30), sent.recv()).await.expect("provider send").unwrap());
        settled_turns(&world, &id, &handle, n + 1, before).await;
    }
    assert_eq!(requests[0].model.as_str(), "fallback");
    assert!(!requests[0].options.fast);
    assert_eq!(requests[1].model.as_str(), "selected");
    assert_eq!(requests[1].options.effort.as_deref(), Some("high"));
    assert!(requests[1].options.fast);
    assert_eq!(requests[1].options.model_parameters, Some(json!({ "serviceTier": "ultrafast" })));
}

#[test]
fn a_fresh_turn_at_saved_effort_supersedes_the_previous_turns_stamp() {
    use mixdog_agent::effort::{EffortMode, EffortRoute, EffortSnapshot, EffortWiring, ProjectingAdapter};

    let saved = EffortSnapshot {
        provider: "openai".into(),
        model: "gpt-6".into(),
        mode: EffortMode::Responses,
        initial_effort: "high".into(),
        effort: "medium".into(),
        judged: false,
    };
    let previous = EffortSnapshot { effort: "high".into(), ..saved.clone() };
    let mut config = RunConfig::new(ThreadId::from("thread"), TurnId::from("turn"), "gpt-6");
    config.options.effort = Some("medium".into());
    config.effort = Some(EffortWiring {
        route: EffortRoute {
            provider: saved.provider.clone(),
            model: saved.model.clone(),
            mode: Some(saved.mode),
            allowed: vec!["medium".into(), "high".into()],
            seed: Some(saved),
            wire: Arc::new(|effort| Some(effort.to_owned())),
        },
        adapter: Arc::new(ProjectingAdapter::new(Arc::new(Scripted {
            id: ProviderId::from("openai"),
            policy: RetryPolicy::codex_default(),
            keepalive: KeepaliveSchedule::SPEC,
            codec: MockCodec,
            script: Mutex::default(),
            requests: Mutex::default(),
            fail_first: Default::default(),
        }))),
    });
    let mut row = json!({"role": "user", "content": "new question"});
    stamp_outgoing_effort(&mut row, &config);
    let mut earlier = AgentMessage::user("earlier question");
    earlier.effort = Some(previous);
    let messages = [earlier, AgentMessage::assistant("answer", Vec::new()), message_of(&row).unwrap()];
    let projection = config.effort.unwrap().route.project(&messages).unwrap();
    assert_eq!(projection.initial_effort, "high");
    assert_eq!(projection.updates.get(&2).map(String::as_str), Some("medium"));
}

#[tokio::test]
async fn the_first_outbound_request_uses_judged_effort_without_changing_the_saved_route() {
    use super::super::super::auto_effort::{ConfigAutoEffort, EffortConfiguration, EffortDiagnostics, JudgeAnswer, TurnAutoEffort, TurnJudge, TurnJudgeInput};
    struct JudgeRoute;
    #[async_trait]
    impl EffortConfiguration for JudgeRoute {
        async fn configured(&self, _: &mixdog_store::schema::record::Header) -> bool {
            true
        }
    }
    #[async_trait]
    impl super::super::super::step_judge::LadderSources for JudgeRoute {
        fn cached_row(&self, _: &str, _: &str) -> Option<serde_json::Map<String, Value>> {
            json!({"reasoningLevels": ["low", "medium", "high"]}).as_object().cloned()
        }
        async fn rejected(&self, _: &str, _: &str) -> Option<mixdog_ai::effort::RejectionEntry> {
            None
        }
        fn custom_config(&self, _: &str) -> Option<(mixdog_ai::providers::custom::Protocol, String)> {
            None
        }
        fn anthropic_levels(&self, _: &str) -> Vec<String> {
            Vec::new()
        }
    }
    #[async_trait]
    impl TurnJudge for JudgeRoute {
        async fn judge(&self, input: TurnJudgeInput) -> JudgeAnswer {
            assert_eq!(input.request, "hard problem");
            JudgeAnswer::Probs { probs: vec![0.0, 0.0, 1.0, 0.0], ms: 0 }
        }
    }
    impl EffortDiagnostics for JudgeRoute {
        fn record(&self, _: serde_json::Map<String, Value>) {}
        fn warn(&self, _: &str) {}
    }
    let root = tempfile::tempdir().unwrap();
    let tokens = mixdog_rt::testing::tokens();
    let (cfg, _) = mixdog_core_config::config::Config::open(
        root.path().join("config.json"),
        Arc::new(mixdog_core_api::mock::MockStatePublisher::default()),
        mixdog_core_config::config::ConfigLanes { read: tokens.interactive_io, write: tokens.durability_io },
    )
    .await
    .unwrap();
    let auto = Arc::new(TurnAutoEffort::new(
        Arc::new(ConfigAutoEffort::new(cfg, Arc::new(|name| (name == "MIXDOG_AUTO_EFFORT").then(|| "on".to_owned())))),
        Arc::new(JudgeRoute),
        Arc::new(JudgeRoute),
        Arc::new(JudgeRoute),
        Arc::new(JudgeRoute),
        Arc::new(String::new),
    ));
    let provider = Arc::new(Scripted {
        id: ProviderId::from("scripted"),
        policy: RetryPolicy::codex_default(),
        keepalive: KeepaliveSchedule::SPEC,
        codec: MockCodec,
        script: Mutex::new(VecDeque::from([vec![
            StreamEvent::TextDelta("answer".into()),
            StreamEvent::Completed { stop: Some(StopReason::EndTurn), pricing_model: None, request_ms: None },
        ]])),
        requests: Mutex::new(Vec::new()),
        fail_first: std::sync::atomic::AtomicBool::new(false),
    });
    let World { workspace, directory, ledger, .. } = turn_world_at(
        provider.clone(),
        Arc::new(NoMcp),
        Vec::new(),
        false,
        None,
        None,
        Arc::new(MockFileService::default()),
        false,
        Arc::new(Fixed),
        Arc::new(Config),
        false,
        Some(auto),
    )
    .await;
    let reply =
        directory.request(request("thread/start", json!({ "opId": "op-start", "kind": "task", "projectPath": workspace.path() }), "op-start")).await.unwrap();
    let Reply::Subscribe(subscribe) = reply else { panic!("thread/start subscribes") };
    let id = ThreadId::from(subscribe.result["thread"]["id"].as_str().unwrap());
    let handle = directory.handle(&id).unwrap();
    handle
        .request(CoreRequest {
            method: Method("thread/header/patch"),
            params: json!({ "threadId": id, "set": { "provider": "scripted", "model": "m", "effort": "low", "effortAuto": true } }),
            op: None,
            ctx: CallContext::internal("test"),
        })
        .await
        .unwrap();
    handle.request(request("turn/start", json!({ "threadId": id, "opId": "op-1", "input": { "prompt": "hard problem" } }), "op-1")).await.unwrap();
    eventually_on_awaiting(|| "the turn's usage record".to_owned(), &[&ledger.1], || (!lock(&ledger.0).is_empty()).then_some(())).await;
    assert_eq!(lock(&provider.requests)[0].options.effort.as_deref(), Some("high"));
    assert_eq!(handle.live_header().header()["effort"], "low");
}

#[tokio::test]
async fn explicit_auto_effort_false_is_never_changed_by_judge_in_turn_run() {
    use super::super::super::auto_effort::{ConfigAutoEffort, EffortConfiguration, EffortDiagnostics, JudgeAnswer, TurnAutoEffort, TurnJudge, TurnJudgeInput};
    struct AlwaysHigh;
    #[async_trait]
    impl EffortConfiguration for AlwaysHigh {
        async fn configured(&self, _: &mixdog_store::schema::record::Header) -> bool {
            true
        }
    }
    #[async_trait]
    impl super::super::super::step_judge::LadderSources for AlwaysHigh {
        fn cached_row(&self, _: &str, _: &str) -> Option<serde_json::Map<String, Value>> {
            json!({"reasoningLevels": ["low", "medium", "high"]}).as_object().cloned()
        }
        async fn rejected(&self, _: &str, _: &str) -> Option<mixdog_ai::effort::RejectionEntry> {
            None
        }
        fn custom_config(&self, _: &str) -> Option<(mixdog_ai::providers::custom::Protocol, String)> {
            None
        }
        fn anthropic_levels(&self, _: &str) -> Vec<String> {
            Vec::new()
        }
    }
    #[async_trait]
    impl TurnJudge for AlwaysHigh {
        async fn judge(&self, _: TurnJudgeInput) -> JudgeAnswer {
            JudgeAnswer::Probs { probs: vec![0.0, 0.0, 1.0, 0.0], ms: 0 }
        }
    }
    impl EffortDiagnostics for AlwaysHigh {
        fn record(&self, _: serde_json::Map<String, Value>) {}
        fn warn(&self, _: &str) {}
    }
    let root = tempfile::tempdir().unwrap();
    let tokens = mixdog_rt::testing::tokens();
    let (cfg, _) = mixdog_core_config::config::Config::open(
        root.path().join("config.json"),
        Arc::new(mixdog_core_api::mock::MockStatePublisher::default()),
        mixdog_core_config::config::ConfigLanes { read: tokens.interactive_io, write: tokens.durability_io },
    )
    .await
    .unwrap();
    let auto = Arc::new(TurnAutoEffort::new(
        Arc::new(ConfigAutoEffort::new(cfg, Arc::new(|name| (name == "MIXDOG_AUTO_EFFORT").then(|| "on".to_owned())))),
        Arc::new(AlwaysHigh),
        Arc::new(AlwaysHigh),
        Arc::new(AlwaysHigh),
        Arc::new(AlwaysHigh),
        Arc::new(String::new),
    ));
    let provider = Arc::new(Scripted {
        id: ProviderId::from("scripted"),
        policy: RetryPolicy::codex_default(),
        keepalive: KeepaliveSchedule::SPEC,
        codec: MockCodec,
        script: Mutex::new(VecDeque::from([vec![
            StreamEvent::TextDelta("answer".into()),
            StreamEvent::Completed { stop: Some(StopReason::EndTurn), pricing_model: None, request_ms: None },
        ]])),
        requests: Mutex::new(Vec::new()),
        fail_first: std::sync::atomic::AtomicBool::new(false),
    });
    let World { workspace, directory, ledger, .. } = turn_world_at(
        provider.clone(),
        Arc::new(NoMcp),
        Vec::new(),
        false,
        None,
        None,
        Arc::new(MockFileService::default()),
        false,
        Arc::new(Fixed),
        Arc::new(Config),
        false,
        Some(auto),
    )
    .await;
    let reply =
        directory.request(request("thread/start", json!({ "opId": "op-start", "kind": "task", "projectPath": workspace.path() }), "op-start")).await.unwrap();
    let Reply::Subscribe(subscribe) = reply else { panic!("thread/start subscribes") };
    let id = ThreadId::from(subscribe.result["thread"]["id"].as_str().unwrap());
    let handle = directory.handle(&id).unwrap();
    handle
        .request(CoreRequest {
            method: Method("thread/header/patch"),
            params: json!({ "threadId": id, "set": { "provider": "scripted", "model": "m", "effort": "low", "effortAuto": false } }),
            op: None,
            ctx: CallContext::internal("test"),
        })
        .await
        .unwrap();
    handle.request(request("turn/start", json!({ "threadId": id, "opId": "op-1", "input": { "prompt": "hard problem" } }), "op-1")).await.unwrap();
    eventually_on_awaiting(|| "the turn's usage record".to_owned(), &[&ledger.1], || (!lock(&ledger.0).is_empty()).then_some(())).await;
    assert_eq!(lock(&provider.requests)[0].options.effort.as_deref(), Some("low"));
}

/// Defect caught: `carry_turn` stamping `meta.effortConfiguration` or carrying turn context/reminders
/// on a turn whose prior context did not change (`!rebound`) used to call `context_rewound` and write
/// a full-context `Record::Compacted` (and bump `callEpoch`) on every run instead of amending the
/// turn's own input row in place.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn carried_input_effort_and_reminders_amend_in_place_without_compacting() {
    use mixdog_agent::effort::{EffortMode, EffortRoute, EffortSnapshot};
    use mixdog_core_session::session::lifecycle_hooks::PromptVerdict;
    use mixdog_store::schema::blob::Slot;
    use mixdog_store::schema::record::{Record, RunPhase};

    let rig = Rig::new();
    let hooks = Arc::new(TurnHooks::default());
    *lock(&hooks.verdict) = PromptVerdict { blocked: false, reason: None, context: vec!["turn-one context".to_owned()] };
    let workspace = tempfile::tempdir().unwrap();
    let provider = Arc::new(Scripted {
        id: ProviderId::from("scripted"),
        policy: RetryPolicy::codex_default(),
        keepalive: KeepaliveSchedule::SPEC,
        codec: MockCodec,
        script: Mutex::new(VecDeque::from([
            vec![
                StreamEvent::TextDelta("first answer".into()),
                StreamEvent::Completed { stop: Some(StopReason::EndTurn), pricing_model: None, request_ms: None },
            ],
            vec![
                StreamEvent::TextDelta("second answer".into()),
                StreamEvent::Completed { stop: Some(StopReason::EndTurn), pricing_model: None, request_ms: None },
            ],
        ])),
        requests: Mutex::new(Vec::new()),
        fail_first: std::sync::atomic::AtomicBool::new(false),
    });
    let seed = EffortSnapshot {
        provider: "anthropic-oauth".into(),
        model: "claude-fable-5-2".into(),
        mode: EffortMode::Anthropic,
        initial_effort: "medium".into(),
        effort: "medium".into(),
        judged: false,
    };
    let mut deps = rig.deps_parts(rig.store.clone());
    deps.lifecycle = hooks.clone();
    let parts = Parts {
        provider: provider.clone(),
        workspace: workspace.path().to_path_buf(),
        more: Vec::new(),
        settle: None,
        effort: Some(Arc::new(EffortParts {
            effort: Some("medium".into()),
            route: EffortRoute {
                provider: seed.provider.clone(),
                model: seed.model.clone(),
                mode: Some(seed.mode),
                allowed: vec!["low".into(), "medium".into(), "high".into()],
                seed: Some(seed.clone()),
                wire: Arc::new(|effort| Some(effort.to_owned())),
            },
            step_auto: None,
            judge: None,
        })),
    };
    deps.runs = Arc::new(RunHostFactory::new(
        mixdog_services::task_reports::runtime_state::RuntimeLiveness::new(),
        mixdog_tools::web::NativeSearchUsageSinks::new(),
        Arc::new(parts),
    ));
    let directory = SessionDirectory::new(Arc::new(deps));
    let reply =
        directory.request(request("thread/start", json!({ "opId": "op-start", "kind": "task", "projectPath": workspace.path() }), "op-start")).await.unwrap();
    let Reply::Subscribe(subscribe) = reply else { panic!("thread/start subscribes") };
    let id = ThreadId::from(subscribe.result["thread"]["id"].as_str().unwrap());
    let handle = directory.handle(&id).unwrap();

    let wait_done = |completed_turns: usize| {
        let store = rig.store.clone();
        let id = id.clone();
        let handle = handle.clone();
        async move {
            eventually_on_awaiting(
                || format!("{completed_turns} completed turns"),
                &[&store.committed, handle.stepped()],
                || {
                    let n = store.records(&id).into_iter().filter(|(_, r)| matches!(r, Record::Run(run) if run.phase == RunPhase::Completed)).count();
                    (n >= completed_turns && !handle.turn_busy()).then_some(())
                },
            )
            .await;
        }
    };

    // Turn 1: carries both turn context (from UserPromptSubmit hook) and outgoing effortConfiguration.
    handle.request(request("turn/start", json!({ "threadId": id, "opId": "op-1", "input": { "prompt": "first question" } }), "op-1")).await.unwrap();
    wait_done(1).await;

    // Turn 2: no turn context, only outgoing effortConfiguration changes on the input row.
    *lock(&hooks.verdict) = PromptVerdict::default();
    handle.request(request("turn/start", json!({ "threadId": id, "opId": "op-2", "input": { "prompt": "second question" } }), "op-2")).await.unwrap();
    wait_done(2).await;

    let records = rig.store.records(&id);
    let compactions: Vec<_> = records.iter().filter(|(_, r)| matches!(r, Record::Compacted(_))).collect();
    assert!(compactions.is_empty(), "normal turns carrying effort/reminders must not write Record::Compacted: {compactions:?}");

    let amended_effort_rows: Vec<&Value> = records
        .iter()
        .filter_map(|(_, r)| match r {
            Record::Amend(amend) => match &amend.body {
                Slot::Inline(body) if body.pointer("/meta/effortConfiguration") == Some(&seed.to_value()) => Some(body),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(amended_effort_rows.len(), 2, "each turn amends its own input row with effortConfiguration");

    assert_eq!(handle.header_snapshot().get("callEpoch"), Some(&json!(0)), "in-place input amends must not bump callEpoch");

    let requests = lock(&provider.requests);
    assert_eq!(requests.len(), 2);
    let turn2_user_texts = user_texts(&requests[1]);
    assert!(
        turn2_user_texts.iter().any(|t| t.contains("turn-one context") && t.contains("first question")),
        "turn 2 context read must see turn 1's amended input body: {turn2_user_texts:?}"
    );
}

fn user_texts(request: &ModelRequest) -> Vec<String> {
    request
        .messages
        .iter()
        .filter(|m| m.role == mixdog_core_api::domain::provider::Role::User)
        .map(|m| match &m.content {
            mixdog_core_api::domain::provider::Content::Text(text) => text.to_string(),
            mixdog_core_api::domain::provider::Content::Parts(parts) => parts
                .iter()
                .filter_map(|p| match p {
                    mixdog_core_api::domain::provider::ContentPart::Text(text, _) => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        })
        .collect()
}

/// Defect caught: if `AmendInput` overwrote `run.last_model.body` with the carried body, a turn that
/// carried hook/turn context and failed before producing any row kept `# Additional context ... # Task`
/// on the stored input row, so a bare desktop Retry (`retryFailedTurn: true` with the typed text)
/// failed to match `trailing_unanswered_prompt_index` and sent the prompt twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_turn_with_turn_context_retries_with_typed_prompt_once() {
    use mixdog_agent::effort::{EffortMode, EffortRoute, EffortSnapshot};
    use mixdog_core_session::session::lifecycle_hooks::PromptVerdict;
    use mixdog_store::schema::record::{Record, RunPhase};

    let rig = Rig::new();
    let hooks = Arc::new(TurnHooks::default());
    *lock(&hooks.verdict) = PromptVerdict { blocked: false, reason: None, context: vec!["turn-one context".to_owned()] };
    let workspace = tempfile::tempdir().unwrap();
    let provider = Arc::new(Scripted {
        id: ProviderId::from("scripted"),
        policy: RetryPolicy::codex_default(),
        keepalive: KeepaliveSchedule::SPEC,
        codec: MockCodec,
        script: Mutex::new(VecDeque::from([vec![
            StreamEvent::TextDelta("retry answer".into()),
            StreamEvent::Completed { stop: Some(StopReason::EndTurn), pricing_model: None, request_ms: None },
        ]])),
        requests: Mutex::new(Vec::new()),
        fail_first: std::sync::atomic::AtomicBool::new(true),
    });
    let seed = EffortSnapshot {
        provider: "anthropic-oauth".into(),
        model: "claude-fable-5-2".into(),
        mode: EffortMode::Anthropic,
        initial_effort: "medium".into(),
        effort: "medium".into(),
        judged: false,
    };
    let mut deps = rig.deps_parts(rig.store.clone());
    deps.lifecycle = hooks.clone();
    deps.runs = Arc::new(RunHostFactory::new(
        mixdog_services::task_reports::runtime_state::RuntimeLiveness::new(),
        mixdog_tools::web::NativeSearchUsageSinks::new(),
        Arc::new(Parts {
            provider: provider.clone(),
            workspace: workspace.path().to_path_buf(),
            more: Vec::new(),
            settle: None,
            effort: Some(Arc::new(EffortParts {
                effort: Some("medium".into()),
                route: EffortRoute {
                    provider: seed.provider.clone(),
                    model: seed.model.clone(),
                    mode: Some(seed.mode),
                    allowed: vec!["low".into(), "medium".into(), "high".into()],
                    seed: Some(seed),
                    wire: Arc::new(|effort| Some(effort.to_owned())),
                },
                step_auto: None,
                judge: None,
            })),
        }),
    ));
    let directory = SessionDirectory::new(Arc::new(deps));
    let reply =
        directory.request(request("thread/start", json!({ "opId": "op-start", "kind": "task", "projectPath": workspace.path() }), "op-start")).await.unwrap();
    let Reply::Subscribe(subscribe) = reply else { panic!("thread/start subscribes") };
    let id = ThreadId::from(subscribe.result["thread"]["id"].as_str().unwrap());
    let handle = directory.handle(&id).unwrap();

    let wait_ended = |ended_turns: usize| {
        let store = rig.store.clone();
        let id = id.clone();
        let handle = handle.clone();
        async move {
            eventually_on_awaiting(
                || format!("{ended_turns} terminal turns"),
                &[&store.committed, handle.stepped()],
                || {
                    let n = store
                        .records(&id)
                        .into_iter()
                        .filter(|(_, r)| matches!(r, Record::Run(run) if matches!(run.phase, RunPhase::Completed | RunPhase::Failed)))
                        .count();
                    (n >= ended_turns && !handle.turn_busy()).then_some(())
                },
            )
            .await;
        }
    };

    // Turn 1: carries turn context + effortConfiguration via AmendInput, then fails before producing any row.
    handle.request(request("turn/start", json!({ "threadId": id, "opId": "op-1", "input": { "prompt": "first question" } }), "op-1")).await.unwrap();
    wait_ended(1).await;
    assert!(
        rig.store.records(&id).iter().all(|(_, r)| !matches!(r, Record::Compacted(_))),
        "failed turn carrying context/effort must not write Record::Compacted"
    );

    // Turn 2: desktop Retry sends retryFailedTurn with the typed text; stale failed row must be dropped.
    *lock(&hooks.verdict) = PromptVerdict::default();
    handle
        .request(request(
            "turn/start",
            json!({ "threadId": id, "opId": "op-2", "input": { "prompt": "first question", "options": { "retryFailedTurn": true } } }),
            "op-2",
        ))
        .await
        .unwrap();
    wait_ended(2).await;

    let requests = lock(&provider.requests);
    assert_eq!(requests.len(), 1, "only the retry attempt reached the model");
    let texts = user_texts(&requests[0]);
    assert_eq!(texts.len(), 1, "failed turn's prompt must be rewound so the model gets the prompt once: {texts:?}");
    assert_eq!(texts.iter().filter(|t| t.contains("first question")).count(), 1, "prompt must appear once: {texts:?}");
    assert!(!texts[0].contains("turn-one context"), "failed turn's stale context must not remain: {texts:?}");
}

/// A reply that reports reasoning and then fails, as a Responses stream that ends in an error after its first output.
struct FailsReasoning(bool);

#[async_trait]
impl ModelStream for FailsReasoning {
    async fn next(&mut self) -> Option<Result<StreamEvent, ProviderError>> {
        if std::mem::replace(&mut self.0, true) {
            return Some(Err(ProviderError::new(mixdog_core_api::domain::provider::ErrorKind::InvalidRequest, DeliveryState::Accepted)));
        }
        Some(Ok(StreamEvent::Progress(mixdog_core_api::domain::provider::ProgressKind::Reasoning)))
    }
    fn delivery(&self) -> DeliveryState {
        DeliveryState::Accepted
    }
    fn on_wire_left(&mut self, _left: std::sync::Arc<dyn Fn() + Send + Sync>) {}
}

/// The scripted provider, its first reply one that begins and then fails.
struct FirstReplyFails {
    inner: Arc<Scripted>,
    failed: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl ProviderAdapter for FirstReplyFails {
    fn release_send(&self, group: &str) {
        self.inner.release_send(group);
    }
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
        if !self.failed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Ok(Box::new(FailsReasoning(false)));
        }
        self.inner.attempt(request).await
    }
}

/// [`Parts`] of a turn that can run under the persistent harness.
struct Harnessed(Parts);

#[async_trait]
impl RunParts for Harnessed {
    async fn reconcile_turn(
        &self,
        thread: &ThreadId,
        header: mixdog_store::schema::record::Header,
        conversation: bool,
    ) -> Result<mixdog_store::schema::record::Header, TurnError> {
        self.0.reconcile_turn(thread, header, conversation).await
    }

    async fn assemble(&self, input: AssembleInput<'_>) -> Result<Assembled, TurnError> {
        let mut assembled = self.0.assemble(input).await?;
        let facts = |_: &str, _: &str| mixdog_ai::persistent::PersistentFacts { instructions: Some("Keep going.".into()), turn_budget: None };
        assembled.config.persistent = Some(mixdog_agent::persistent::PersistentTurn::new(Arc::new(facts), 0));
        Ok(assembled)
    }
}

/// Defect caught: the harness rows of a request are stored as its reply begins, so a turn whose reply reported reasoning
/// and then failed ended with developer rows. Recorded on one of those, the failure left the input row as the run had
/// amended it (`# Additional context ... # Task`) and without its completion, so a bare Retry with the typed text matched
/// no unanswered prompt and the model got the prompt twice, the stale one with the failed turn's context.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_turn_that_ends_with_harness_rows_retries_with_the_typed_prompt_once() {
    use mixdog_agent::effort::{EffortMode, EffortRoute, EffortSnapshot};
    use mixdog_core_api::domain::provider::Role;
    use mixdog_core_session::session::lifecycle_hooks::PromptVerdict;
    use mixdog_store::schema::blob::Slot;
    use mixdog_store::schema::record::{Record, RunPhase};

    let rig = Rig::new();
    let hooks = Arc::new(TurnHooks::default());
    *lock(&hooks.verdict) = PromptVerdict { blocked: false, reason: None, context: vec!["turn-one context".to_owned()] };
    let workspace = tempfile::tempdir().unwrap();
    let scripted = Arc::new(Scripted {
        id: ProviderId::from("openai-oauth"),
        policy: RetryPolicy::codex_default(),
        keepalive: KeepaliveSchedule::SPEC,
        codec: MockCodec,
        script: Mutex::new(VecDeque::from([vec![
            StreamEvent::TextDelta("retry answer".into()),
            StreamEvent::Completed { stop: Some(StopReason::EndTurn), pricing_model: None, request_ms: None },
        ]])),
        requests: Mutex::new(Vec::new()),
        fail_first: std::sync::atomic::AtomicBool::new(false),
    });
    let seed = EffortSnapshot {
        provider: "openai-oauth".into(),
        model: "m".into(),
        mode: EffortMode::Responses,
        initial_effort: "persistent".into(),
        effort: "persistent".into(),
        judged: false,
    };
    let mut deps = rig.deps_parts(rig.store.clone());
    deps.lifecycle = hooks.clone();
    deps.runs = Arc::new(RunHostFactory::new(
        mixdog_services::task_reports::runtime_state::RuntimeLiveness::new(),
        mixdog_tools::web::NativeSearchUsageSinks::new(),
        Arc::new(Harnessed(Parts {
            provider: Arc::new(FirstReplyFails { inner: scripted.clone(), failed: Default::default() }),
            workspace: workspace.path().to_path_buf(),
            more: Vec::new(),
            settle: None,
            effort: Some(Arc::new(EffortParts {
                effort: Some("persistent".into()),
                route: EffortRoute {
                    provider: seed.provider.clone(),
                    model: seed.model.clone(),
                    mode: Some(seed.mode),
                    allowed: vec!["high".into(), "persistent".into()],
                    seed: Some(seed),
                    wire: Arc::new(|effort| Some(mixdog_ai::effort::persistent_wire(effort).to_owned())),
                },
                step_auto: None,
                judge: None,
            })),
        })),
    ));
    let directory = SessionDirectory::new(Arc::new(deps));
    let reply =
        directory.request(request("thread/start", json!({ "opId": "op-start", "kind": "task", "projectPath": workspace.path() }), "op-start")).await.unwrap();
    let Reply::Subscribe(subscribe) = reply else { panic!("thread/start subscribes") };
    let id = ThreadId::from(subscribe.result["thread"]["id"].as_str().unwrap());
    let handle = directory.handle(&id).unwrap();

    let wait_ended = |ended_turns: usize| {
        let store = rig.store.clone();
        let id = id.clone();
        let handle = handle.clone();
        async move {
            eventually_on_awaiting(
                || format!("{ended_turns} terminal turns"),
                &[&store.committed, handle.stepped()],
                || {
                    let n = store
                        .records(&id)
                        .into_iter()
                        .filter(|(_, r)| matches!(r, Record::Run(run) if matches!(run.phase, RunPhase::Completed | RunPhase::Failed)))
                        .count();
                    (n >= ended_turns && !handle.turn_busy()).then_some(())
                },
            )
            .await;
        }
    };

    handle.request(request("turn/start", json!({ "threadId": id, "opId": "op-1", "input": { "prompt": "first question" } }), "op-1")).await.unwrap();
    wait_ended(1).await;
    let records = rig.store.records(&id);
    let body_of = |record: &Record| match record {
        Record::Item(item) => Some(item.body.clone()),
        Record::Amend(amend) => Some(amend.body.clone()),
        _ => None,
    };
    let bodies: Vec<Value> = records.iter().filter_map(|(_, record)| body_of(record)).filter_map(|body| if let Slot::Inline(body) = body { Some(body) } else { None }).collect();
    assert!(bodies.iter().any(|body| body["role"] == "developer"), "the failed turn stored the rows its request carried: {bodies:?}");
    // The failure is recorded on the prompt as it was typed, as it is for a turn that failed with the prompt last.
    let failed: Vec<&Value> = bodies.iter().filter(|body| body.pointer("/meta/transcript/completion/status") == Some(&json!("failed"))).collect();
    assert_eq!(failed.len(), 1, "{bodies:?}");
    assert_eq!((&failed[0]["role"], &failed[0]["content"]), (&json!("user"), &json!("first question")));

    *lock(&hooks.verdict) = PromptVerdict::default();
    handle
        .request(request(
            "turn/start",
            json!({ "threadId": id, "opId": "op-2", "input": { "prompt": "first question", "options": { "retryFailedTurn": true } } }),
            "op-2",
        ))
        .await
        .unwrap();
    wait_ended(2).await;

    let requests = lock(&scripted.requests);
    assert_eq!(requests.len(), 1, "only the retry's request was answered");
    let texts = user_texts(&requests[0]);
    assert_eq!(texts.len(), 1, "the model gets the prompt once: {texts:?}");
    assert!(texts[0].contains("first question") && !texts[0].contains("turn-one context"), "{texts:?}");
    assert_eq!(requests[0].messages.iter().filter(|m| m.role == Role::Developer).count(), 2, "the retry's own clock line and instructions");
}

/// Defect caught: if `AmendInput` overwrote `run.last_model.body`, a failed turn kept its unacknowledged
/// pending reminders on the failed row, so a subsequent different prompt carried those pending reminders
/// a second time in the model context.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_turn_followed_by_different_prompt_carries_pending_reminders_once() {
    use mixdog_agent::effort::{EffortMode, EffortRoute, EffortSnapshot};
    use mixdog_store::schema::record::{Record, RunPhase};

    let rig = Rig::new();
    let workspace = tempfile::tempdir().unwrap();
    let provider = Arc::new(Scripted {
        id: ProviderId::from("scripted"),
        policy: RetryPolicy::codex_default(),
        keepalive: KeepaliveSchedule::SPEC,
        codec: MockCodec,
        script: Mutex::new(VecDeque::from([vec![
            StreamEvent::TextDelta("second answer".into()),
            StreamEvent::Completed { stop: Some(StopReason::EndTurn), pricing_model: None, request_ms: None },
        ]])),
        requests: Mutex::new(Vec::new()),
        fail_first: std::sync::atomic::AtomicBool::new(true),
    });
    let seed = EffortSnapshot {
        provider: "anthropic-oauth".into(),
        model: "claude-fable-5-2".into(),
        mode: EffortMode::Anthropic,
        initial_effort: "medium".into(),
        effort: "medium".into(),
        judged: false,
    };
    let mut deps = rig.deps_parts(rig.store.clone());
    deps.runs = Arc::new(RunHostFactory::new(
        mixdog_services::task_reports::runtime_state::RuntimeLiveness::new(),
        mixdog_tools::web::NativeSearchUsageSinks::new(),
        Arc::new(Parts {
            provider: provider.clone(),
            workspace: workspace.path().to_path_buf(),
            more: Vec::new(),
            settle: None,
            effort: Some(Arc::new(EffortParts {
                effort: Some("medium".into()),
                route: EffortRoute {
                    provider: seed.provider.clone(),
                    model: seed.model.clone(),
                    mode: Some(seed.mode),
                    allowed: vec!["low".into(), "medium".into(), "high".into()],
                    seed: Some(seed),
                    wire: Arc::new(|effort| Some(effort.to_owned())),
                },
                step_auto: None,
                judge: None,
            })),
        }),
    ));
    let directory = SessionDirectory::new(Arc::new(deps));
    let reply =
        directory.request(request("thread/start", json!({ "opId": "op-start", "kind": "task", "projectPath": workspace.path() }), "op-start")).await.unwrap();
    let Reply::Subscribe(subscribe) = reply else { panic!("thread/start subscribes") };
    let id = ThreadId::from(subscribe.result["thread"]["id"].as_str().unwrap());
    let handle = directory.handle(&id).unwrap();

    handle
        .request(CoreRequest {
            method: Method("thread/header/patch"),
            params: json!({
                "threadId": id,
                "set": {
                    "pendingSetupNotice": {
                        "revision": 1,
                        "content": "<system-reminder>\nWorktree setup pending\n</system-reminder>"
                    }
                }
            }),
            op: None,
            ctx: CallContext::internal("test"),
        })
        .await
        .unwrap();

    let wait_ended = |ended_turns: usize| {
        let store = rig.store.clone();
        let id = id.clone();
        let handle = handle.clone();
        async move {
            eventually_on_awaiting(
                || format!("{ended_turns} terminal turns"),
                &[&store.committed, handle.stepped()],
                || {
                    let n = store
                        .records(&id)
                        .into_iter()
                        .filter(|(_, r)| matches!(r, Record::Run(run) if matches!(run.phase, RunPhase::Completed | RunPhase::Failed)))
                        .count();
                    (n >= ended_turns && !handle.turn_busy()).then_some(())
                },
            )
            .await;
        }
    };

    // Turn 1: carries the pending setup reminder via AmendInput, then fails before producing any row.
    handle.request(request("turn/start", json!({ "threadId": id, "opId": "op-1", "input": { "prompt": "first question" } }), "op-1")).await.unwrap();
    wait_ended(1).await;

    // Turn 2: a different prompt carries the still-pending reminder; Turn 1's failed row must not also keep it.
    handle.request(request("turn/start", json!({ "threadId": id, "opId": "op-2", "input": { "prompt": "different question" } }), "op-2")).await.unwrap();
    wait_ended(2).await;

    let requests = lock(&provider.requests);
    assert_eq!(requests.len(), 1);
    let texts = user_texts(&requests[0]);
    assert_eq!(texts.len(), 2, "failed turn prompt and new prompt are both in context: {texts:?}");
    assert!(!texts[0].contains("Worktree setup pending"), "failed turn row must not keep unacknowledged reminders: {texts:?}");
    assert!(texts[1].contains("Worktree setup pending"), "new prompt must carry the pending reminder: {texts:?}");
    let total_mentions: usize = texts.iter().map(|t| t.matches("Worktree setup pending").count()).sum();
    assert_eq!(total_mentions, 1, "pending reminder must appear once in context: {texts:?}");
    assert!(
        rig.store.records(&id).iter().all(|(_, r)| !matches!(r, Record::Compacted(_))),
        "neither the failed turn nor the subsequent turn should write Record::Compacted"
    );
}
