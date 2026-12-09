//! The keyless engines read from replies recorded from each service (trimmed), and the keyless search around a fake
//! hosted search and fake engines.

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use mixdog_core_api::ids::ThreadId;
use serde_json::Value;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::keyless::ENGINE_TIMEOUT;
use super::keyless::KeylessSetting;
use super::keyless::KeylessWebSearch;
use super::keyless_engines::Engine;
use super::keyless_engines::EngineClient;
use super::keyless_engines::KeylessEngine;
use super::keyless_engines::KeylessHttp;
use super::keyless_engines::duckduckgo_target;
use super::keyless_engines::finish;
use super::lanes::WebLanes;
use super::search::NativeSearchError;
use super::search::NativeSearchRequest;
use super::search::NativeSearchResult;
use super::search::NativeSource;
use super::search::NativeWebSearch;

const PARALLEL: &str = include_str!("corpus/keyless/parallel.sse");
const KEENABLE: &str = include_str!("corpus/keyless/keenable.json");
const EXA: &str = include_str!("corpus/keyless/exa.sse");
const DUCKDUCKGO: &str = include_str!("corpus/keyless/duckduckgo.html");
const FIRECRAWL: &str = include_str!("corpus/keyless/firecrawl.json");

fn request(query: &str, site: Option<&str>, max_results: usize) -> NativeSearchRequest {
    NativeSearchRequest {
        thread: ThreadId::from("t"),
        query: query.into(),
        site: site.map(Into::into),
        locale: None,
        context_size: "low".into(),
        max_results,
        prompt: String::new(),
    }
}

type Row = (String, String, Option<String>);

fn rows(sources: &[NativeSource]) -> Vec<Row> {
    sources.iter().map(|source| (source.url.clone(), source.title.clone(), source.published_date.clone())).collect()
}

fn row(url: &str, title: &str, date: Option<&str>) -> Row {
    (url.into(), title.into(), date.map(Into::into))
}

fn urls(result: &NativeSearchResult) -> Vec<&str> {
    result.citations.iter().map(|source| source.url.as_str()).collect()
}

#[test]
fn parallel_reads_the_results_of_its_mcp_reply_in_any_framing() {
    let sources = Engine::Parallel.sources(PARALLEL).unwrap();
    assert_eq!(
        rows(&sources),
        [
            row("https://github.com/tokio-rs/tokio/blob/master/tokio/src/macros/select.rs", "tokio/tokio/src/macros/select.rs at master", None),
            row("https://codeloopback.dev/articles/tokio-select-macro", "select!: Racing Futures — codeloopback", Some("2026-09-29")),
        ]
    );
    assert!(sources[0].snippet.starts_with("The macro also panics when `#[cfg]` excludes"), "{}", sources[0].snippet);
    // The live server frames its events with CRLF; a server may also answer with the JSON-RPC message as the body, and
    // without structured content the tool's text carries the same payload.
    assert_eq!(rows(&Engine::Parallel.sources(&PARALLEL.replace('\n', "\r\n")).unwrap()), rows(&sources));
    let mut message: Value = serde_json::from_str(PARALLEL.lines().find_map(|line| line.strip_prefix("data: ")).unwrap()).unwrap();
    message["result"].as_object_mut().unwrap().shift_remove("structuredContent");
    let from_text = Engine::Parallel.sources(&message.to_string()).unwrap();
    assert_eq!(rows(&from_text), rows(&sources));
    assert_eq!(from_text[1].snippet, sources[1].snippet);
}

#[test]
fn an_mcp_tool_error_or_json_rpc_error_is_a_failure() {
    let tool_error = json!({"jsonrpc": "2.0", "id": 1, "result": {"content": [{"type": "text", "text": " Rate limit exceeded "}], "isError": true}});
    assert_eq!(Engine::Exa.sources(&tool_error.to_string()).unwrap_err(), "Rate limit exceeded");
    let rpc_error = json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32602, "message": "Unknown tool"}});
    assert_eq!(Engine::Parallel.sources(&format!("event: message\ndata: {rpc_error}\n\n")).unwrap_err(), "MCP error: Unknown tool");
    assert!(Engine::Parallel.sources("<html>Bad gateway</html>").is_err());
}

#[test]
fn keenable_reads_its_results_with_their_dates() {
    let sources = Engine::Keenable.sources(KEENABLE).unwrap();
    assert_eq!(
        rows(&sources),
        [
            row(
                "https://github.com/tokio-rs/tokio/blob/master/tokio/src/macros/select.rs",
                "tokio/tokio/src/macros/select.rs at master · tokio-rs/tokio",
                None
            ),
            row(
                "https://importstatic.com/rust/tokio-select-cancellation-safety",
                "tokio::select! cancellation safety: what each future loses",
                Some("2026-10-12T07:15:00Z")
            ),
            row("https://codeloopback.dev/articles/tokio-select-macro", "select!: Racing Futures", Some("2026-09-29T00:00:00Z")),
        ]
    );
    assert!(sources[0].snippet.starts_with("($select:item) => {"), "{}", sources[0].snippet);
    assert!(Engine::Keenable.sources(r#"{"detail":"Missing X-Keenable-Title"}"#).is_err());
}

#[test]
fn exa_reads_each_section_of_its_text_reply() {
    let sources = Engine::Exa.sources(EXA).unwrap();
    assert_eq!(
        rows(&sources),
        [
            row("https://docs.rs/tokio/latest/tokio/macro.select.html", "select in tokio - Rust", None),
            row("https://tokio.rs/tokio/tutorial/select", "Select | Tokio - An asynchronous Rust runtime", None),
            row("https://docs.rs/tokio/latest/src/tokio/macros/select.rs.html", "select.rs - source", None),
        ]
    );
    assert!(sources[0].snippet.starts_with("Waits on multiple concurrent branches"), "{}", sources[0].snippet);
    assert!(sources[0].snippet.ends_with("<pattern> = <"), "{}", sources[0].snippet);
    assert!(sources[1].snippet.starts_with("## Cancellation"), "{}", sources[1].snippet);
    assert!(sources.iter().all(|source| !source.snippet.contains("Title:") && !source.snippet.contains("URL:")));
}

#[test]
fn exa_keeps_the_first_result_after_a_leading_notice() {
    let mut message: Value = serde_json::from_str(EXA.lines().find_map(|line| line.strip_prefix("data: ")).unwrap()).unwrap();
    let text = message["result"]["content"][0]["text"].as_str().unwrap().to_owned();
    let with_notice = |text: &str| {
        let mut message = message.clone();
        message["result"]["content"][0]["text"] = json!(format!("Note: results may be incomplete.\n\n{text}"));
        message.to_string()
    };
    let all = Engine::Exa.sources(&with_notice(&text)).unwrap();
    assert_eq!(rows(&all), rows(&Engine::Exa.sources(EXA).unwrap()));
    assert!(!all[0].snippet.contains("Note:"));
    let first_only = text.split("\n\n---\n\n").next().unwrap();
    let one = Engine::Exa.sources(&with_notice(first_only)).unwrap();
    assert_eq!(rows(&one), [row("https://docs.rs/tokio/latest/tokio/macro.select.html", "select in tokio - Rust", None)]);
    message["result"]["content"][0]["text"] = json!("Note: no results found.");
    assert!(Engine::Exa.sources(&message.to_string()).is_err());
}

#[test]
fn duckduckgo_reads_its_result_page() {
    let sources = Engine::DuckDuckGo.sources(DUCKDUCKGO).unwrap();
    assert_eq!(
        rows(&sources),
        [
            row("https://docs.rs/tokio/latest/tokio/macro.select.html", "select in tokio - Rust - Docs.rs", None),
            row("https://tokio.rs/tokio/tutorial/select", "Select | Tokio - An asynchronous Rust runtime", None),
            row("https://docs.rs/tokio/latest/%20tokio/macro.select.html", "select in tokio - Rust - Docs.rs", None),
        ]
    );
    assert_eq!(
        sources[1].snippet,
        "The tokio::select! macro returns the result of the evaluated <handler> expression. ... Because of this, it is required that the <handler> expression for each branch evaluates to the same type."
    );
    // A dated row carries the date as a bare span beside the shown URL.
    let dated = DUCKDUCKGO.replacen(
        r#"<div class="result__extras__url">"#,
        r#"<div class="result__extras__url"><span>&nbsp; &nbsp; 2026-07-30T20:19:00.0000000</span>"#,
        1,
    );
    let dates: Vec<Option<String>> = Engine::DuckDuckGo.sources(&dated).unwrap().into_iter().map(|source| source.published_date).collect();
    assert_eq!(dates, [Some("2026-07-30T20:19:00.0000000".to_owned()), None, None]);
}

#[test]
fn duckduckgo_unwraps_its_redirects_drops_ad_clicks_and_reports_a_challenge() {
    assert_eq!(duckduckgo_target("//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fa%3Fb%3D1&rut=abc").as_deref(), Some("https://example.com/a?b=1"));
    assert_eq!(duckduckgo_target("/l/?uddg=https%3A%2F%2Fexample.com%2F").as_deref(), Some("https://example.com/"));
    assert_eq!(duckduckgo_target("https://duckduckgo.com/y.js?ad_domain=example.com&u3=x"), None);
    assert_eq!(duckduckgo_target("https://example.com/page").as_deref(), Some("https://example.com/page"));
    let challenge = r#"<html><body><div class="anomaly-modal__title">Unfortunately, bots use DuckDuckGo too.</div></body></html>"#;
    assert!(Engine::DuckDuckGo.sources(challenge).is_err());
    let scripted = r#"<html><head><script src="/dist/anomaly.js"></script></head><body></body></html>"#;
    assert!(Engine::DuckDuckGo.sources(scripted).is_err());
}

#[test]
fn duckduckgo_keeps_results_on_its_own_site() {
    assert_eq!(duckduckgo_target("https://duckduckgo.com/duckduckgo-help-pages/").as_deref(), Some("https://duckduckgo.com/duckduckgo-help-pages/"));
    let own = DUCKDUCKGO.replace("https://tokio.rs/tokio/tutorial/select", "https://duckduckgo.com/bangs");
    let urls: Vec<String> = Engine::DuckDuckGo.sources(&own).unwrap().into_iter().map(|source| source.url).collect();
    assert_eq!(
        urls,
        ["https://docs.rs/tokio/latest/tokio/macro.select.html", "https://duckduckgo.com/bangs", "https://docs.rs/tokio/latest/%20tokio/macro.select.html"]
    );
}

#[test]
fn a_results_page_echoing_challenge_words_is_not_a_challenge() {
    // The query comes back in the title, the next-page form and the snippets' highlighting.
    let echoed = DUCKDUCKGO.replace("tokio select macro cancellation safety", "anomaly-modal anomaly.js").replacen(
        "The <b>select</b>!",
        "The <b>anomaly-modal</b> <b>anomaly.js</b>",
        1,
    );
    assert!(echoed.contains(r#"value="anomaly-modal anomaly.js""#));
    assert_eq!(rows(&Engine::DuckDuckGo.sources(&echoed).unwrap()), rows(&Engine::DuckDuckGo.sources(DUCKDUCKGO).unwrap()));
}

#[test]
fn firecrawl_reads_its_web_results_and_reports_a_refusal() {
    let sources = Engine::Firecrawl.sources(FIRECRAWL).unwrap();
    assert_eq!(
        rows(&sources),
        [
            row("https://docs.rs/tokio/latest/tokio/macro.select.html", "select in tokio - Rust", None),
            row("https://users.rust-lang.org/t/cancellation-safety-of-locks-in-select/137188", "Cancellation safety of locks in `select!` - help", None),
            row(
                "https://developerlife.com/2024/07/10/rust-async-cancellation-safety-tokio/",
                "Build with Naz : Rust async in practice tokio::select!, actor pattern & cancel ...",
                None
            ),
        ]
    );
    assert!(sources[0].snippet.starts_with("# Macro selectCopy item path"), "{}", sources[0].snippet);
    assert_eq!(Engine::Firecrawl.sources(r#"{"success":false,"error":"Insufficient credits"}"#).unwrap_err(), "Insufficient credits");
}

#[test]
fn each_engine_asks_for_max_results_within_the_site() {
    let asked = request(" tokio select ", Some("docs.rs"), 3);
    let body = |engine: Engine, asked: &NativeSearchRequest| serde_json::from_str::<Value>(&engine.call(asked).body).unwrap();
    assert_eq!(
        body(Engine::Parallel, &asked)["params"],
        json!({"name": "web_search", "arguments": {"objective": "tokio select", "search_queries": ["tokio select site:docs.rs"]}})
    );
    assert_eq!(body(Engine::Keenable, &asked), json!({"query": "tokio select", "max_results": 3, "site": "docs.rs"}));
    assert_eq!(body(Engine::Exa, &asked)["params"], json!({"name": "web_search_exa", "arguments": {"query": "tokio select site:docs.rs", "numResults": 3}}));
    assert_eq!(body(Engine::Firecrawl, &asked), json!({"query": "tokio select site:docs.rs", "limit": 3, "sources": [{"type": "web"}]}));
    assert_eq!(Engine::DuckDuckGo.call(&asked).body, "q=tokio+select+site%3Adocs.rs&kl=us-en&b=");
    // Several domains go out as search operators, to Keenable too: its `site` filter takes one domain only.
    let several = request("tokio select", Some("site:docs.rs, tokio.rs"), 3);
    assert_eq!(body(Engine::Firecrawl, &several)["query"], "tokio select site:docs.rs OR site:tokio.rs");
    assert_eq!(body(Engine::Keenable, &several), json!({"query": "tokio select site:docs.rs OR site:tokio.rs", "max_results": 3}));
    let unrestricted = request("tokio select", None, 3);
    assert_eq!(body(Engine::Keenable, &unrestricted), json!({"query": "tokio select", "max_results": 3}));
}

#[test]
fn an_engine_answers_only_with_web_pages_within_the_site_up_to_max_results() {
    let sources = Engine::DuckDuckGo.sources(DUCKDUCKGO).unwrap();
    let within = finish("duckduckgo", sources.clone(), &request("q", Some("https://docs.rs/tokio"), 10)).unwrap();
    assert_eq!(urls(&within), ["https://docs.rs/tokio/latest/tokio/macro.select.html", "https://docs.rs/tokio/latest/%20tokio/macro.select.html"]);
    assert_eq!((within.provider.as_str(), within.answer.as_str()), ("duckduckgo", ""));
    assert!(within.model.is_none() && within.usage.is_none() && within.calls.is_empty());
    let subdomain = finish("duckduckgo", sources.clone(), &request("q", Some("rs"), 10)).unwrap();
    assert_eq!(subdomain.citations.len(), 3);
    let repeated = [sources.clone(), sources.clone(), vec![NativeSource { url: "javascript:alert(1)".into(), ..NativeSource::default() }]].concat();
    assert_eq!(urls(&finish("duckduckgo", repeated.clone(), &request("q", None, 10)).unwrap()).len(), 3);
    assert_eq!(
        urls(&finish("duckduckgo", repeated, &request("q", None, 2)).unwrap()),
        ["https://docs.rs/tokio/latest/tokio/macro.select.html", "https://tokio.rs/tokio/tutorial/select"]
    );
    assert_eq!(finish("duckduckgo", sources, &request("q", Some("example.com"), 10)).unwrap_err(), "no results");
}

#[derive(Clone, Copy)]
enum Answer {
    Found,
    Fails(&'static str),
    Hangs,
}

type Log = Arc<Mutex<Vec<&'static str>>>;

struct FakeEngine {
    id: &'static str,
    answer: Answer,
    log: Log,
}

#[async_trait]
impl KeylessEngine for FakeEngine {
    async fn search(&self, request: &NativeSearchRequest) -> Result<NativeSearchResult, String> {
        self.log.lock().unwrap().push(self.id);
        match self.answer {
            Answer::Found => {
                let page = NativeSource { url: format!("https://{}.example/{}", self.id, request.query), title: self.id.into(), ..NativeSource::default() };
                finish(self.id, vec![page], request)
            }
            Answer::Fails(reason) => Err(reason.into()),
            Answer::Hangs => std::future::pending().await,
        }
    }
}

enum Hosted {
    Answers,
    Fails(NativeSearchError),
    /// Fails once the search is cancelled, as a provider stream does.
    WaitsForCancel,
}

struct FakeHosted {
    answer: Hosted,
    honours: bool,
    log: Log,
}

#[async_trait]
impl NativeWebSearch for FakeHosted {
    async fn search(&self, _request: NativeSearchRequest, cancel: CancellationToken) -> Result<NativeSearchResult, NativeSearchError> {
        self.log.lock().unwrap().push("hosted");
        match &self.answer {
            Hosted::Answers => Ok(NativeSearchResult { provider: "openai".into(), answer: "hosted answer".into(), ..NativeSearchResult::default() }),
            Hosted::Fails(error) => Err(error.clone()),
            Hosted::WaitsForCancel => {
                cancel.cancelled().await;
                Err(NativeSearchError::Failed("stream cancelled".into()))
            }
        }
    }

    async fn honours_context_size(&self, _thread: &ThreadId) -> bool {
        self.honours
    }
}

struct Rig {
    search: Arc<KeylessWebSearch>,
    log: Log,
    stored: Arc<Mutex<Option<Value>>>,
}

impl Rig {
    async fn run(&self, cancel: CancellationToken) -> Result<NativeSearchResult, NativeSearchError> {
        self.search.search(request("q", None, 5), cancel).await
    }

    fn log(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }
}

fn rig(hosted: Hosted, answers: [Answer; 5], stored: Option<Value>) -> Rig {
    let log: Log = Arc::default();
    let engines = Engine::ALL
        .into_iter()
        .zip(answers)
        .map(|(engine, answer)| (engine.id(), Arc::new(FakeEngine { id: engine.id(), answer, log: log.clone() }) as Arc<dyn KeylessEngine>))
        .collect();
    let stored = Arc::new(Mutex::new(stored));
    let read = stored.clone();
    let setting: KeylessSetting = Arc::new(move || read.lock().unwrap().clone());
    let inner = Arc::new(FakeHosted { answer: hosted, honours: true, log: log.clone() });
    Rig { search: KeylessWebSearch::with_engines(inner, setting, engines), log, stored }
}

const ALL_FAIL: [Answer; 5] =
    [Answer::Fails("HTTP 429"), Answer::Fails("no results"), Answer::Fails("HTTP 503"), Answer::Fails("blocked by a bot challenge"), Answer::Fails("HTTP 402")];

fn unavailable() -> NativeSearchError {
    NativeSearchError::Unavailable("web search provider unavailable".into())
}

#[tokio::test]
async fn switched_off_or_without_an_enabled_engine_the_hosted_search_answers_alone() {
    let off: Vec<Value> = Engine::ALL.into_iter().map(|engine| json!({"id": engine.id(), "enabled": false})).collect();
    let all_off = json!({ "engines": off });
    for stored in [json!({"enabled": false}), all_off] {
        let failing = rig(Hosted::Fails(unavailable()), [Answer::Found; 5], Some(stored.clone()));
        assert_eq!(failing.run(CancellationToken::new()).await.unwrap_err(), unavailable(), "{stored}");
        assert_eq!(failing.log(), ["hosted"]);
        let answering = rig(Hosted::Answers, [Answer::Found; 5], Some(stored));
        assert_eq!(answering.run(CancellationToken::new()).await.unwrap().answer, "hosted answer");
        assert_eq!(answering.log(), ["hosted"]);
    }
}

#[tokio::test]
async fn fallback_keeps_the_hosted_answer_and_otherwise_takes_the_first_engine_that_finds_pages() {
    let answering = rig(Hosted::Answers, [Answer::Found; 5], None);
    assert_eq!(answering.run(CancellationToken::new()).await.unwrap().provider, "openai");
    assert_eq!(answering.log(), ["hosted"]);
    let answers = [Answer::Fails("HTTP 429"), Answer::Found, Answer::Found, Answer::Found, Answer::Found];
    for error in [unavailable(), NativeSearchError::Failed("native web search failed: openai/gpt/web_search: 429".into())] {
        let rig = rig(Hosted::Fails(error), answers, Some(json!({"mode": "fallback"})));
        let found = rig.run(CancellationToken::new()).await.unwrap();
        assert_eq!((found.provider.as_str(), urls(&found)), ("keenable", vec!["https://keenable.example/q"]));
        assert_eq!(rig.log(), ["hosted", "parallel", "keenable"]);
    }
}

#[tokio::test]
async fn when_every_engine_fails_the_caller_still_sees_the_hosted_error() {
    let failed = NativeSearchError::Failed("native web search failed: openai/gpt/web_search: 429".into());
    for (hosted, stored) in [(failed, None), (unavailable(), Some(json!({"mode": "first"})))] {
        let rig = rig(Hosted::Fails(hosted.clone()), ALL_FAIL, stored);
        let error = rig.run(CancellationToken::new()).await.unwrap_err();
        assert_eq!(std::mem::discriminant(&error), std::mem::discriminant(&hosted));
        let message = error.message();
        assert!(message.starts_with(hosted.message()), "{message}");
        for reason in ["parallel: HTTP 429", "keenable: no results", "exa: HTTP 503", "duckduckgo: blocked by a bot challenge", "firecrawl: HTTP 402"] {
            assert!(message.contains(reason), "{message} lacks {reason}");
        }
    }
}

#[tokio::test]
async fn first_mode_asks_the_engines_before_the_hosted_search() {
    let first = Some(json!({"mode": "first"}));
    let found = rig(Hosted::Answers, [Answer::Fails("HTTP 429"), Answer::Found, Answer::Found, Answer::Found, Answer::Found], first.clone());
    assert_eq!(found.run(CancellationToken::new()).await.unwrap().provider, "keenable");
    assert_eq!(found.log(), ["parallel", "keenable"]);
    let none_found = rig(Hosted::Answers, ALL_FAIL, first);
    assert_eq!(none_found.run(CancellationToken::new()).await.unwrap().answer, "hosted answer");
    assert_eq!(none_found.log(), ["parallel", "keenable", "exa", "duckduckgo", "firecrawl", "hosted"]);
}

#[tokio::test]
async fn the_stored_order_and_switches_decide_which_engines_run_and_are_read_for_every_search() {
    let rig = rig(Hosted::Answers, ALL_FAIL, Some(json!({"enabled": false})));
    rig.run(CancellationToken::new()).await.unwrap();
    assert_eq!(rig.log(), ["hosted"]);
    *rig.stored.lock().unwrap() =
        Some(json!({"mode": "first", "engines": [{"id": "firecrawl"}, {"id": "exa", "enabled": false}, {"id": "duckduckgo", "enabled": true}]}));
    rig.run(CancellationToken::new()).await.unwrap();
    assert_eq!(rig.log(), ["firecrawl", "duckduckgo", "parallel", "keenable", "hosted"]);
}

#[tokio::test(start_paused = true)]
async fn an_engine_that_does_not_answer_in_time_gives_way_to_the_next() {
    let rig = rig(Hosted::Answers, [Answer::Hangs, Answer::Found, Answer::Found, Answer::Found, Answer::Found], Some(json!({"mode": "first"})));
    let started = tokio::time::Instant::now();
    assert_eq!(rig.run(CancellationToken::new()).await.unwrap().provider, "keenable");
    assert!(started.elapsed() >= ENGINE_TIMEOUT);
    assert_eq!(rig.log(), ["parallel", "keenable"]);
}

#[tokio::test(start_paused = true)]
async fn cancelling_a_search_stops_it_at_once() {
    let hanging = [Answer::Hangs, Answer::Found, Answer::Found, Answer::Found, Answer::Found];
    for stored in [None, Some(json!({"mode": "first"}))] {
        let rig = Arc::new(rig(Hosted::Fails(unavailable()), hanging, stored.clone()));
        let cancel = CancellationToken::new();
        let running = tokio::spawn({
            let (rig, cancel) = (rig.clone(), cancel.clone());
            async move { rig.run(cancel).await }
        });
        mixdog_rt::time::sleep(Duration::from_secs(1)).await;
        cancel.cancel();
        assert_eq!(running.await.unwrap().unwrap_err(), NativeSearchError::Failed("web search aborted".into()), "{stored:?}");
        assert_eq!(rig.log().last(), Some(&"parallel"), "{stored:?}");
    }
    // A hosted search ended by the cancellation is not followed by any engine.
    let rig = Arc::new(rig(Hosted::WaitsForCancel, [Answer::Found; 5], None));
    let cancel = CancellationToken::new();
    let running = tokio::spawn({
        let (rig, cancel) = (rig.clone(), cancel.clone());
        async move { rig.run(cancel).await }
    });
    mixdog_rt::time::sleep(Duration::from_secs(1)).await;
    cancel.cancel();
    assert_eq!(running.await.unwrap().unwrap_err(), NativeSearchError::Failed("stream cancelled".into()));
    assert_eq!(rig.log(), ["hosted"]);
}

#[tokio::test]
async fn context_size_follows_the_hosted_search() {
    for honours in [true, false] {
        let log: Log = Arc::default();
        let inner = Arc::new(FakeHosted { answer: Hosted::Answers, honours, log });
        let search = KeylessWebSearch::with_engines(inner, Arc::new(|| None::<Value>), Vec::new());
        assert_eq!(search.honours_context_size(&ThreadId::from("t")).await, honours);
    }
}

/// Run by hand: `cargo test -p mixdog-tools keyless -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "live network: one search per keyless engine, each service rate limits per IP"]
async fn every_engine_answers_a_live_search() {
    let tokens = mixdog_rt::testing::tokens();
    let http = Arc::new(KeylessHttp::new(env!("CARGO_PKG_VERSION"), WebLanes { extract: tokens.cpu_interactive, dns: tokens.interactive_io }).unwrap());
    let asked = request("rust async cancellation safety", None, 5);
    let mut failed = Vec::new();
    for engine in Engine::ALL {
        let started = std::time::Instant::now();
        let outcome = EngineClient::new(engine, http.clone()).search(&asked).await;
        let took = started.elapsed().as_millis();
        match outcome {
            Ok(found) => println!("{}: {} results in {took} ms, first {}", engine.id(), found.citations.len(), found.citations[0].url),
            Err(reason) => {
                println!("{}: failed in {took} ms: {reason}", engine.id());
                failed.push(engine.id());
            }
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
}
