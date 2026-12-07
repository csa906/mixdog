//! The remote effort judge: what it sends, how it reads the answer, and the judge it plugs into, against a
//! local stand-in for the System One API. `live_jev_*` asks the real API and runs only with `--ignored`
//! and `TYPESAFE_API_KEY` set.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::effort_judge::judge::JudgeOptions;
use crate::effort_judge::ladder::resolve_auto_effort;
use crate::effort_judge::model::{ModelConfig, OrtRuntime};
use crate::effort_judge::remote::{RemoteConfig, level_probs, request_body};
use crate::effort_judge::{EffortJudgeModel, JudgeLanes, JudgeTiming, TurnInput, TurnVerdict};

fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
    move |name| pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned())
}

#[test]
fn the_remote_judge_is_named_by_its_variable_and_falls_back_to_typesafes_own() {
    assert_eq!(RemoteConfig::from_env(&env_of(&[("TYPESAFE_API_KEY", "k")])), None, "no model named: the local judge");
    assert_eq!(RemoteConfig::from_env(&env_of(&[("MIXDOG_EFFORT_JUDGE_REMOTE", "  ")])), None);

    let config = RemoteConfig::from_env(&env_of(&[
        ("MIXDOG_EFFORT_JUDGE_REMOTE", "typesafe/jev-1.14.0"),
        ("TYPESAFE_API_KEY", "k1"),
        ("TYPESAFE_BASE_URL", "https://t.example/"),
    ]))
    .unwrap();
    assert_eq!((config.wire_model(), config.base_url.as_str(), config.api_key.as_deref()), ("jev-1.14.0", "https://t.example", Some("k1")));
    assert_eq!(config.timeout, Duration::from_millis(3000));

    let own = RemoteConfig::from_env(&env_of(&[
        ("MIXDOG_EFFORT_JUDGE_REMOTE", "jev-latest"),
        ("MIXDOG_EFFORT_JUDGE_REMOTE_KEY", "k2"),
        ("TYPESAFE_API_KEY", "k1"),
        ("MIXDOG_EFFORT_JUDGE_REMOTE_URL", "http://127.0.0.1:9"),
        ("TYPESAFE_BASE_URL", "https://t.example"),
        ("MIXDOG_EFFORT_JUDGE_REMOTE_TIMEOUT_MS", "800"),
    ]))
    .unwrap();
    assert_eq!(
        (own.wire_model(), own.base_url.as_str(), own.api_key.as_deref(), own.timeout),
        ("jev-latest", "http://127.0.0.1:9", Some("k2"), Duration::from_millis(800))
    );
    assert!(!format!("{own:?}").contains("k2"), "the key stays out of logs");

    // The key saved in Settings wins over the environment's; a blank one does not count.
    let env = env_of(&[("MIXDOG_EFFORT_JUDGE_REMOTE_KEY", "k2"), ("TYPESAFE_API_KEY", "k1")]);
    assert_eq!(RemoteConfig::for_model("jev-1.14.0".into(), Some(" saved ".into()), &env).api_key.as_deref(), Some("saved"));
    assert_eq!(RemoteConfig::for_model("jev-1.14.0".into(), Some("  ".into()), &env).api_key.as_deref(), Some("k2"));
    assert_eq!(RemoteConfig::for_model("jev-1.14.0".into(), None, &env_of(&[("TYPESAFE_API_KEY", "k1")])).api_key.as_deref(), Some("k1"));
}

#[test]
fn the_request_is_one_choice_question_over_the_four_levels_in_ladder_order() {
    let body = request_body("jev-1.14.0", json!({ "request": "hi" }), "rate it");
    assert_eq!(body["model"], "jev-1.14.0");
    assert_eq!(body["state"], json!({ "request": "hi" }));
    let question = &body["questions"]["level"];
    assert_eq!((question["type"].as_str(), question["instructions"].as_str()), (Some("choice"), Some("rate it")));
    let labels: Vec<&str> = question["criteria"].as_object().unwrap().keys().map(String::as_str).collect();
    let mut want = vec!["easy", "normal", "hard", "very_hard"];
    want.sort_unstable();
    let mut got = labels.clone();
    got.sort_unstable();
    assert_eq!(got, want);
}

#[test]
fn the_answer_reads_as_a_distribution_in_ladder_order() {
    let answer = |answer: Value| json!({ "answers": { "level": answer } });
    let probs =
        level_probs(&answer(json!({ "type": "choice", "choice": "hard", "probabilities": { "very_hard": 0.1, "hard": 0.6, "easy": 0.1, "normal": 0.2 } })))
            .unwrap();
    assert_eq!(probs, vec![0.1, 0.2, 0.6, 0.1]);
    // Unnormalised and partial probabilities are normalised over the four levels.
    let probs = level_probs(&answer(json!({ "choice": "normal", "probabilities": { "normal": 2.0, "easy": 2.0, "other": 5.0 } }))).unwrap();
    assert_eq!(probs, vec![0.5, 0.5, 0.0, 0.0]);
    // No probabilities: certain of its choice.
    assert_eq!(level_probs(&answer(json!({ "choice": "very_hard" }))).unwrap(), vec![0.0, 0.0, 0.0, 1.0]);
    assert!(level_probs(&answer(json!({ "choice": "medium" }))).is_err());
    assert!(level_probs(&json!({ "error": "x" })).is_err());
}

/// One request the stand-in received: its request line and headers, and its JSON body.
#[derive(Clone, Debug)]
struct Received {
    head: String,
    body: Value,
}

/// A stand-in System One API answering every request with `status` and `body` after `delay`.
async fn stand_in(status: u16, body: Value, delay: Duration) -> (String, Arc<Mutex<Vec<Received>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let received = Arc::new(Mutex::new(Vec::new()));
    let log = received.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { return };
            let (log, body) = (log.clone(), body.to_string());
            tokio::spawn(async move {
                let mut bytes = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head, length) = loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    bytes.extend_from_slice(&chunk[..n]);
                    if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&bytes[..end]).into_owned();
                        let length = head
                            .lines()
                            .find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                            .unwrap_or(0);
                        bytes.drain(..end + 4);
                        break (head, length);
                    }
                };
                while bytes.len() < length {
                    let n = socket.read(&mut chunk).await.unwrap();
                    bytes.extend_from_slice(&chunk[..n]);
                }
                log.lock().unwrap().push(Received { head, body: serde_json::from_slice(&bytes).unwrap() });
                mixdog_rt::time::sleep(delay).await;
                let response = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\nx-typesafe-request-id: req_1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                drop(socket.write_all(response.as_bytes()).await);
            });
        }
    });
    (url, received)
}

fn remote_judge(url: &str, key: Option<&str>, timeout: Duration) -> Arc<EffortJudgeModel> {
    let dir = tempfile::tempdir().unwrap();
    let config = RemoteConfig { model: "typesafe/jev-1.14.0".into(), base_url: url.into(), api_key: key.map(str::to_owned), timeout };
    // No ONNX Runtime binding and no model files: the remote judge needs neither.
    let options = JudgeOptions { remote: Some(config), ..JudgeOptions::default() };
    EffortJudgeModel::with_options(ModelConfig::in_data_dir(dir.path(), OrtRuntime::NoBinding), JudgeLanes::of(&mixdog_rt::testing::tokens()), options).unwrap()
}

fn turn(request: &str) -> TurnInput {
    TurnInput { request: request.into(), prev: "Done: the tests pass.".into(), prev_request: "run the tests".into() }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_is_judged_by_the_remote_model_without_any_local_model() {
    let answer = json!({ "model": "jev-1.14.0", "answers": { "level": { "type": "choice", "choice": "hard", "probabilities": { "easy": 0.05, "normal": 0.15, "hard": 0.7, "very_hard": 0.1 }, "confidence": 0.7 } }, "usage": { "input_tokens": 318, "output_tokens": 31 } });
    let (url, received) = stand_in(200, answer, Duration::ZERO).await;
    let judge = remote_judge(&url, Some("secret"), Duration::from_secs(5));
    assert!(judge.is_available() && judge.is_ready() && judge.supports_steps().await);
    assert_eq!(judge.info()["model"], "typesafe/jev-1.14.0");

    let (verdict, call) = judge.judge_turn_with_call(turn("the cache returns stale rows under concurrent writes"), JudgeTiming::default()).await;
    // The request is reported with what the API said of it, for the usage ledger.
    let call = call.expect("a request was sent");
    assert_eq!(
        (call.model.as_str(), call.failed, call.input_tokens, call.output_tokens, call.request_id.as_str()),
        ("jev-1.14.0", false, Some(318), Some(31), "req_1")
    );
    let TurnVerdict::Probs { probs, .. } = verdict else { panic!("{verdict:?}") };
    assert!(probs.iter().zip([0.05, 0.15, 0.7, 0.1]).all(|(got, want)| (got - want).abs() < 1e-9), "{probs:?}");
    // The ladder moves one step up from the base, as for the local judge.
    let options: Vec<String> = ["low", "medium", "high", "xhigh"].map(str::to_owned).to_vec();
    assert_eq!(resolve_auto_effort("medium", &options, &probs).unwrap().effort, "high");

    let sent = received.lock().unwrap()[0].clone();
    assert!(sent.head.starts_with("POST /v1/systemone "), "{}", sent.head);
    assert!(sent.head.to_ascii_lowercase().contains("authorization: bearer secret"), "{}", sent.head);
    assert_eq!(sent.body["model"], "jev-1.14.0");
    assert_eq!(sent.body["state"]["request"], "the cache returns stale rows under concurrent writes");
    assert_eq!(sent.body["state"]["previous_request"], "run the tests");
    assert_eq!(sent.body["state"]["previous_reply"], "Done: the tests pass.");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_sends_its_calls_and_results() {
    use mixdog_agent::step_effort::{StepCall, StepInput};
    let answer = json!({ "answers": { "level": { "choice": "normal", "probabilities": { "easy": 0.2, "normal": 0.8, "hard": 0.0, "very_hard": 0.0 } } } });
    let (url, received) = stand_in(200, answer, Duration::ZERO).await;
    let judge = remote_judge(&url, Some("k"), Duration::from_secs(5));
    let call = |n: usize| StepCall { name: format!("tool{n}"), args: "{\"path\":\"a.rs\"}".into(), result: "error[E0308]: mismatched types".into() };
    let step = StepInput { request: "fix the build".into(), step: 2, plan: "Reading the error.".into(), calls: (0..5).map(call).collect() };
    assert_eq!(judge.probs(step).await.unwrap(), vec![0.2, 0.8, 0.0, 0.0]);
    let sent = received.lock().unwrap()[0].body["state"].clone();
    assert_eq!((sent["step"].as_u64(), sent["agent_text"].as_str()), (Some(2), Some("Reading the error.")));
    let calls = sent["tool_calls"].as_array().unwrap();
    assert_eq!(calls.len(), 3, "the judge reads the first three calls");
    assert_eq!(calls[0], json!({ "name": "tool0", "arguments": "{\"path\":\"a.rs\"}", "result": "error[E0308]: mismatched types" }));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_remote_skips_the_turn_and_shows_why_until_it_answers() {
    let (url, _) = stand_in(401, json!({ "error": "invalid api key" }), Duration::ZERO).await;
    let judge = remote_judge(&url, Some("bad"), Duration::from_secs(5));
    let (verdict, call) = judge.judge_turn_with_call(turn("hi"), JudgeTiming::default()).await;
    let TurnVerdict::Skipped(why) = verdict else { panic!("a 401 is no answer") };
    let call = call.expect("the refused request was still sent");
    assert_eq!((call.failed, call.input_tokens, call.request_id.as_str()), (true, None, "req_1"));
    assert!(why.contains("HTTP 401") && why.contains("invalid api key"), "{why}");
    assert!(judge.status().last_error.contains("HTTP 401"));

    let (slow, _) = stand_in(200, json!({}), Duration::from_secs(5)).await;
    let judge = remote_judge(&slow, Some("k"), Duration::from_millis(200));
    let (verdict, call) = judge.judge_turn_with_call(turn("hi"), JudgeTiming::default()).await;
    assert_eq!(verdict, TurnVerdict::Skipped("timeout".into()));
    assert!(call.is_some_and(|call| call.failed && call.request_id.is_empty() && call.duration_ms >= 200), "a missed deadline is a failed request");

    let judge = remote_judge(&url, None, Duration::from_secs(5));
    assert!(!judge.is_ready());
    let (verdict, call) = judge.judge_turn_with_call(turn("hi"), JudgeTiming::default()).await;
    let TurnVerdict::Skipped(why) = verdict else { panic!("no key is no answer") };
    assert_eq!(call, None, "nothing is sent without a key");
    assert!(why.contains("TYPESAFE_API_KEY"), "{why}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_judge_switches_between_local_and_remote_while_running() {
    let answer = json!({ "answers": { "level": { "probabilities": { "easy": 1.0, "normal": 0.0, "hard": 0.0, "very_hard": 0.0 } } } });
    let (url, received) = stand_in(200, answer, Duration::ZERO).await;
    let (bad, _) = stand_in(401, json!({ "error": "invalid api key" }), Duration::ZERO).await;
    let judge = remote_judge(&bad, Some("bad"), Duration::from_secs(5));
    assert!(matches!(judge.judge_turn(turn("hi"), JudgeTiming::default()).await, TurnVerdict::Skipped(_)));
    assert!(!judge.status().last_error.is_empty());

    // A new model and key apply to the next judgment, and the old judge's error goes with it.
    let config = RemoteConfig { model: "jev-2".into(), base_url: url, api_key: Some("good".into()), timeout: Duration::from_secs(5) };
    judge.set_remote(Some(config));
    assert_eq!(judge.status().last_error, "");
    assert_eq!(judge.info()["model"], "jev-2");
    let TurnVerdict::Probs { probs, .. } = judge.judge_turn(turn("rename cnt"), JudgeTiming::default()).await else { panic!("the new judge answers") };
    assert_eq!(probs, vec![1.0, 0.0, 0.0, 0.0]);
    let sent = received.lock().unwrap()[0].clone();
    assert!(sent.head.to_ascii_lowercase().contains("authorization: bearer good") && sent.body["model"] == "jev-2");

    // Back on the local judge: with no model files and no binding, there is nothing to ask.
    judge.set_remote(None);
    assert!(judge.remote().is_none() && !judge.is_available());
}

/// Expected level index (0 = easy) of a distribution.
fn mean_level(probs: &[f64]) -> f64 {
    probs.iter().enumerate().map(|(level, p)| level as f64 * p).sum()
}

/// The real Jev: a trivial request rates below a concurrency bug. `TYPESAFE_API_KEY` must be set.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "asks the real TypeSafe API"]
async fn live_jev_rates_a_race_above_a_rename() {
    let config = RemoteConfig::from_env(&|name| match name {
        "MIXDOG_EFFORT_JUDGE_REMOTE" => Some(std::env::var(name).unwrap_or_else(|_| "typesafe/jev-1.14.0".into())),
        _ => std::env::var(name).ok(),
    })
    .unwrap();
    assert!(config.api_key.is_some(), "set TYPESAFE_API_KEY");
    let dir = tempfile::tempdir().unwrap();
    let options = JudgeOptions { remote: Some(config), ..JudgeOptions::default() };
    let judge =
        EffortJudgeModel::with_options(ModelConfig::in_data_dir(dir.path(), OrtRuntime::NoBinding), JudgeLanes::of(&mixdog_rt::testing::tokens()), options)
            .unwrap();
    let options: Vec<String> = ["low", "medium", "high", "xhigh"].map(str::to_owned).to_vec();
    let mut means = Vec::new();
    for request in [
        "rename the function `getUser` to `fetchUser` in src/api.ts",
        "our job queue sometimes processes the same job twice under load, only in production, and we can't reproduce it locally. find the cause and fix it without losing jobs",
    ] {
        let verdict = judge.judge_turn(turn(request), JudgeTiming::default()).await;
        let TurnVerdict::Probs { probs, ms } = verdict else { panic!("{verdict:?}") };
        let effort = resolve_auto_effort("medium", &options, &probs).unwrap().effort;
        eprintln!("{ms:>5} ms  {probs:.3?}  -> {effort:<6}  {request}");
        means.push(mean_level(&probs));
    }
    assert!(means[0] < means[1], "{means:?}");
}
