//! The keyless search engines: public search services that answer without an API key, or with the one saved for them
//! (Tavily answers only with one). Each turns a [`NativeSearchRequest`] into citations; requests go out under the
//! public-only address policy, never through a proxy, and follow no redirect.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::LazyLock;

use async_trait::async_trait;
use dom_query::Document;
use mixdog_js::js_trim;
use reqwest::Client;
use reqwest::header::ACCEPT;
use reqwest::header::AUTHORIZATION;
use reqwest::header::CONTENT_TYPE;
use reqwest::header::HeaderName;
use reqwest::header::HeaderValue;
use reqwest::header::REFERER;
use reqwest::header::USER_AGENT;
use serde_json::Value;
use serde_json::json;
use url::Url;

use super::error::FetchError;
use super::format::clip;
use super::hosted_search::allowed_domains;
use super::hosted_search::url_matches_domains;
use super::http::read_text;
use super::lanes::WebLanes;
use super::search::NativeSearchRequest;
use super::search::NativeSearchResult;
use super::search::NativeSource;
use super::search::collapse;
use super::ssrf::AddressPolicy;
use super::ssrf::PolicyResolver;

const PARALLEL_URL: &str = "https://mcp.parallel.ai/mcp";
const KEENABLE_URL: &str = "https://api.keenable.ai/v1/search/public";
const KEENABLE_KEYED_URL: &str = "https://api.keenable.ai/v1/search";
const EXA_URL: &str = "https://mcp.exa.ai/mcp?tools=web_search_exa";
const DUCKDUCKGO_URL: &str = "https://html.duckduckgo.com/html/";
const FIRECRAWL_URL: &str = "https://api.firecrawl.dev/v2/search";
const TAVILY_URL: &str = "https://api.tavily.com/search";
const API_KEY_HEADER: &str = "x-api-key";
const REDACTED: &str = "[redacted]";
/// Keenable's keyless endpoint refuses a request that names no calling app.
const KEENABLE_TITLE: &str = "mixdog";
const JSON_TYPE: &str = "application/json";
const MCP_ACCEPT: &str = "application/json, text/event-stream";
const FORM_TYPE: &str = "application/x-www-form-urlencoded";
const ERROR_DETAIL_CAP: usize = 200;

/// One keyless engine: a search it answers with at least one citation, or why it did not. `key` is the API key saved
/// for it, if any.
#[async_trait]
pub(super) trait KeylessEngine: Send + Sync {
    async fn search(&self, request: &NativeSearchRequest, key: Option<&str>) -> Result<NativeSearchResult, String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Engine {
    Parallel,
    Keenable,
    Exa,
    DuckDuckGo,
    Firecrawl,
    Tavily,
}

/// One POST an engine makes.
#[derive(Debug)]
pub(super) struct Call {
    pub(super) url: &'static str,
    content_type: &'static str,
    accept: &'static str,
    pub(super) headers: Vec<(HeaderName, HeaderValue)>,
    pub(super) body: String,
}

/// A header carrying the saved key, marked sensitive so it is never printed.
fn key_header(value: String) -> Result<HeaderValue, String> {
    let mut header = HeaderValue::try_from(value).map_err(|_| "the saved API key cannot be sent in a request header".to_owned())?;
    header.set_sensitive(true);
    Ok(header)
}

fn bearer(key: &str) -> Result<(HeaderName, HeaderValue), String> {
    Ok((AUTHORIZATION, key_header(format!("Bearer {key}"))?))
}

fn api_key(key: &str) -> Result<(HeaderName, HeaderValue), String> {
    Ok((HeaderName::from_static(API_KEY_HEADER), key_header(key.to_owned())?))
}

impl Engine {
    pub(super) const ALL: [Engine; 6] = [Self::Parallel, Self::Keenable, Self::Exa, Self::DuckDuckGo, Self::Firecrawl, Self::Tavily];

    /// The engine's id in the `agent.keylessSearch` setting.
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Parallel => "parallel",
            Self::Keenable => "keenable",
            Self::Exa => "exa",
            Self::DuckDuckGo => "duckduckgo",
            Self::Firecrawl => "firecrawl",
            Self::Tavily => "tavily",
        }
    }

    /// The POST for `request`: with `key`, the service's authenticated call; DuckDuckGo takes none, Tavily needs one.
    pub(super) fn call(self, request: &NativeSearchRequest, key: Option<&str>) -> Result<Call, String> {
        let query = js_trim(&request.query);
        let domains = request.site.as_deref().map(allowed_domains).unwrap_or_default();
        let scoped = site_query(query, &domains);
        let json_call =
            |url: &'static str, accept: &'static str, body: Value| Call { url, content_type: JSON_TYPE, accept, headers: Vec::new(), body: body.to_string() };
        let with_key = |call: Call, header: fn(&str) -> Result<(HeaderName, HeaderValue), String>| -> Result<Call, String> {
            Ok(match key {
                Some(key) => Call { headers: vec![header(key)?], ..call },
                None => call,
            })
        };
        Ok(match self {
            Self::Parallel => {
                with_key(json_call(PARALLEL_URL, MCP_ACCEPT, mcp_call("web_search", json!({ "objective": query, "search_queries": [scoped] }))), bearer)?
            }
            Self::Keenable => {
                // Its `site` filter takes one domain; several go into the query as search operators.
                let body = match domains.as_slice() {
                    [domain] => json!({ "query": query, "max_results": request.max_results, "site": domain }),
                    _ => json!({ "query": scoped, "max_results": request.max_results }),
                };
                match key {
                    Some(key) => Call { headers: vec![api_key(key)?], ..json_call(KEENABLE_KEYED_URL, JSON_TYPE, body) },
                    None => Call {
                        headers: vec![(HeaderName::from_static("x-keenable-title"), HeaderValue::from_static(KEENABLE_TITLE))],
                        ..json_call(KEENABLE_URL, JSON_TYPE, body)
                    },
                }
            }
            Self::Exa => {
                with_key(json_call(EXA_URL, MCP_ACCEPT, mcp_call("web_search_exa", json!({ "query": scoped, "numResults": request.max_results }))), api_key)?
            }
            Self::DuckDuckGo => Call {
                url: DUCKDUCKGO_URL,
                content_type: FORM_TYPE,
                accept: "text/html",
                headers: vec![(REFERER, HeaderValue::from_static("https://html.duckduckgo.com/"))],
                body: url::form_urlencoded::Serializer::new(String::new()).append_pair("q", &scoped).append_pair("kl", "us-en").append_pair("b", "").finish(),
            },
            Self::Firecrawl => {
                with_key(json_call(FIRECRAWL_URL, JSON_TYPE, json!({ "query": scoped, "limit": request.max_results, "sources": [{ "type": "web" }] })), bearer)?
            }
            Self::Tavily => {
                let key = key.ok_or_else(|| "an API key is required".to_owned())?;
                // Its `include_domains` takes every domain of the site restriction.
                let body = if domains.is_empty() {
                    json!({ "query": query, "max_results": request.max_results })
                } else {
                    json!({ "query": query, "max_results": request.max_results, "include_domains": domains })
                };
                Call { headers: vec![bearer(key)?], ..json_call(TAVILY_URL, JSON_TYPE, body) }
            }
        })
    }

    /// The results the engine's reply lists, in its order.
    pub(super) fn sources(self, body: &str) -> Result<Vec<NativeSource>, String> {
        match self {
            Self::Parallel => parallel_sources(body),
            Self::Keenable => keenable_sources(body),
            Self::Exa => exa_sources(body),
            Self::DuckDuckGo => duckduckgo_sources(body),
            Self::Firecrawl => firecrawl_sources(body),
            Self::Tavily => tavily_sources(body),
        }
    }
}

/// The query with the site restriction as search operators, for engines that read them.
fn site_query(query: &str, domains: &[String]) -> String {
    if domains.is_empty() {
        return query.to_owned();
    }
    let sites: Vec<String> = domains.iter().map(|domain| format!("site:{domain}")).collect();
    format!("{query} {}", sites.join(" OR "))
}

fn mcp_call(tool: &str, arguments: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": arguments } })
}

/// The engines' one HTTP client: names resolve only to public addresses.
pub(super) struct KeylessHttp {
    client: Client,
    user_agent: String,
}

impl KeylessHttp {
    pub(super) fn new(version: &str, lanes: WebLanes) -> Result<Self, FetchError> {
        let client = Client::builder()
            .dns_resolver(Arc::new(PolicyResolver(AddressPolicy::PublicOnly, lanes)))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|error| FetchError::network(&error))?;
        Ok(Self { client, user_agent: format!("mixdog-web-search/{version}") })
    }

    async fn post(&self, call: Call, key: Option<&str>) -> Result<String, String> {
        let mut request = self.client.post(call.url).header(USER_AGENT, &self.user_agent).header(CONTENT_TYPE, call.content_type).header(ACCEPT, call.accept);
        for (name, value) in call.headers {
            request = request.header(name, value);
        }
        let response = request.body(call.body).send().await.map_err(|error| FetchError::network(&error).message)?;
        let status = response.status().as_u16();
        let body = read_text(response).await.map_err(|error| error.message);
        if (200..300).contains(&status) {
            return body;
        }
        Err(refusal(status, body.ok(), key))
    }
}

/// A reply outside 2xx as a failure: its status and the start of its body, the saved key taken out before the cut.
pub(super) fn refusal(status: u16, body: Option<String>, key: Option<&str>) -> String {
    let detail = body.map(|text| clip(&collapse(&without_key(text, key)), ERROR_DETAIL_CAP)).unwrap_or_default();
    if detail.is_empty() { format!("HTTP {status}") } else { format!("HTTP {status}: {detail}") }
}

/// An engine asked over the network.
pub(super) struct EngineClient {
    engine: Engine,
    http: Arc<KeylessHttp>,
}

impl EngineClient {
    pub(super) fn new(engine: Engine, http: Arc<KeylessHttp>) -> Self {
        Self { engine, http }
    }
}

#[async_trait]
impl KeylessEngine for EngineClient {
    async fn search(&self, request: &NativeSearchRequest, key: Option<&str>) -> Result<NativeSearchResult, String> {
        let answered = match self.http.post(self.engine.call(request, key)?, key).await {
            Ok(body) => self.engine.sources(&body),
            Err(reason) => Err(reason),
        };
        finish(self.engine.id(), answered.map_err(|reason| without_key(reason, key))?, request)
    }
}

/// A failure's text, which may quote the service's reply, with the saved key taken out.
pub(super) fn without_key(reason: String, key: Option<&str>) -> String {
    match key {
        Some(key) if !key.is_empty() => reason.replace(key, REDACTED),
        _ => reason,
    }
}

/// The citations of one engine's answer: web pages within the site restriction, each URL once, at most `max_results`.
/// An answer with none is a failure, so the next engine is asked.
pub(super) fn finish(engine: &str, sources: Vec<NativeSource>, request: &NativeSearchRequest) -> Result<NativeSearchResult, String> {
    let domains = request.site.as_deref().map(allowed_domains).unwrap_or_default();
    let mut seen = HashSet::new();
    let citations: Vec<NativeSource> = sources
        .into_iter()
        .filter(|source| Url::parse(&source.url).is_ok_and(|url| matches!(url.scheme(), "http" | "https")))
        .filter(|source| url_matches_domains(&source.url, &source.title, &domains))
        .filter(|source| seen.insert(source.url.clone()))
        .take(request.max_results)
        .collect();
    if citations.is_empty() {
        return Err("no results".to_owned());
    }
    Ok(NativeSearchResult { provider: engine.to_owned(), citations, ..NativeSearchResult::default() })
}

fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).map(js_trim).unwrap_or_default().to_owned()
}

fn date(value: &Value, key: &str) -> Option<String> {
    Some(text(value, key)).filter(|date| !date.is_empty())
}

fn parse_json(body: &str) -> Result<Value, String> {
    serde_json::from_str(body).map_err(|_| "the reply is not JSON".to_owned())
}

/// The JSON-RPC messages of an event stream, in order: each event's `data` lines joined.
fn sse_messages(body: &str) -> Vec<Value> {
    let mut messages = Vec::new();
    let mut data: Vec<&str> = Vec::new();
    for line in body.lines().chain([""]) {
        if line.is_empty() {
            if let Ok(message) = serde_json::from_str(&data.join("\n")) {
                messages.push(message);
            }
            data.clear();
        } else if let Some(rest) = line.strip_prefix("data:") {
            data.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    messages
}

fn mcp_texts(result: &Value) -> impl Iterator<Item = &str> {
    result
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
}

/// The `result` of the reply to a streamable-HTTP `tools/call`: the body itself, or the message of the event stream that
/// answers it.
fn mcp_result(body: &str) -> Result<Value, String> {
    let reply = match serde_json::from_str::<Value>(body) {
        Ok(reply) => reply,
        Err(_) => sse_messages(body)
            .into_iter()
            .find(|message| message.get("result").is_some() || message.get("error").is_some())
            .ok_or_else(|| "no JSON-RPC reply in the response".to_owned())?,
    };
    if let Some(error) = reply.get("error") {
        return Err(format!("MCP error: {}", error.get("message").and_then(Value::as_str).unwrap_or("unknown")));
    }
    let result = reply.get("result").cloned().ok_or_else(|| "the JSON-RPC reply has no result".to_owned())?;
    if result.get("isError") == Some(&Value::Bool(true)) {
        let message = mcp_texts(&result).map(js_trim).find(|text| !text.is_empty()).unwrap_or("the search tool reported an error");
        return Err(message.to_owned());
    }
    Ok(result)
}

fn listed<'a>(payload: &'a Value, key: &str) -> Result<&'a Vec<Value>, String> {
    payload.get(key).and_then(Value::as_array).ok_or_else(|| format!("unexpected reply: no `{key}` list"))
}

/// Parallel's `web_search` tool: `{results: [{url, title, publish_date, excerpts}]}` as structured content, or as the JSON
/// of its text.
fn parallel_sources(body: &str) -> Result<Vec<NativeSource>, String> {
    let result = mcp_result(body)?;
    let payload = match result.get("structuredContent") {
        Some(structured) if structured.is_object() => structured.clone(),
        _ => mcp_texts(&result).find_map(|text| serde_json::from_str::<Value>(text).ok()).ok_or_else(|| "unexpected reply: no search payload".to_owned())?,
    };
    Ok(listed(&payload, "results")?
        .iter()
        .map(|hit| NativeSource {
            url: text(hit, "url"),
            title: text(hit, "title"),
            snippet: hit.get("excerpts").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(" "),
            published_date: date(hit, "publish_date"),
        })
        .collect())
}

fn keenable_sources(body: &str) -> Result<Vec<NativeSource>, String> {
    let reply = parse_json(body)?;
    Ok(listed(&reply, "results")?
        .iter()
        .map(|hit| NativeSource {
            url: text(hit, "url"),
            title: text(hit, "title"),
            snippet: Some(text(hit, "snippet")).filter(|snippet| !snippet.is_empty()).unwrap_or_else(|| text(hit, "description")),
            published_date: date(hit, "published_at"),
        })
        .collect())
}

/// Exa's `web_search_exa` tool answers in text: sections of `Title:`, `URL:`, `Published:`, `Author:` lines and the page
/// text after `Highlights:` (formerly `Published Date:` and `Text:`), separated by `---` lines. A notice may precede the
/// first `Title:` line.
fn exa_sources(body: &str) -> Result<Vec<NativeSource>, String> {
    let result = mcp_result(body)?;
    let text = mcp_texts(&result).collect::<Vec<_>>().join("\n---\n").replace("\r\n", "\n");
    let first = text
        .match_indices("Title:")
        .map(|(at, _)| at)
        .find(|&at| at == 0 || text[..at].ends_with('\n'))
        .ok_or_else(|| "unexpected reply: no result sections".to_owned())?;
    let mut sections: Vec<String> = Vec::new();
    for piece in text[first..].split("\n---\n") {
        match sections.last_mut() {
            Some(section) if !piece.trim_start().starts_with("Title:") => {
                section.push_str("\n---\n");
                section.push_str(piece);
            }
            _ => sections.push(piece.to_owned()),
        }
    }
    let sources: Vec<NativeSource> = sections.iter().filter(|section| section.trim_start().starts_with("Title:")).map(|section| exa_source(section)).collect();
    if sources.is_empty() {
        return Err("unexpected reply: no result sections".to_owned());
    }
    Ok(sources)
}

fn exa_source(section: &str) -> NativeSource {
    let mut source = NativeSource::default();
    let mut lines = section.trim().lines();
    let mut body: Vec<&str> = Vec::new();
    for line in lines.by_ref() {
        if let Some(rest) = ["Highlights:", "Text:"].into_iter().find_map(|label| line.strip_prefix(label)) {
            body.push(rest);
            break;
        }
        let field = |label: &str| line.strip_prefix(label).map(str::trim).filter(|value| !value.is_empty() && *value != "N/A").map(str::to_owned);
        if let Some(title) = field("Title:") {
            source.title = title;
        } else if let Some(url) = field("URL:") {
            source.url = url;
        } else if let Some(published) = field("Published Date:").or_else(|| field("Published:")) {
            source.published_date = Some(published);
        }
    }
    body.extend(lines);
    source.snippet = body.join("\n").trim().to_owned();
    source
}

/// DuckDuckGo's no-script results page: a `div.result` per hit, its link `a.result__a`, its text `.result__snippet`, and a
/// date-shaped `span` in `.result__extras__url` when the page dates it.
fn duckduckgo_sources(body: &str) -> Result<Vec<NativeSource>, String> {
    let page = Document::from(body);
    // The challenge page's own markup; the query is echoed only as text and attribute values.
    if page.select(r#"[class*="anomaly-modal"], script[src*="anomaly.js"]"#).exists() {
        return Err("blocked by a bot challenge".to_owned());
    }
    Ok(page
        .select("div.result")
        .iter()
        .filter_map(|hit| {
            let link = hit.select("a.result__a");
            let url = duckduckgo_target(&link.attr("href")?)?;
            Some(NativeSource {
                url,
                title: collapse(&link.text()),
                snippet: collapse(&hit.select(".result__snippet").text()),
                published_date: hit.select(".result__extras__url span").iter().map(|span| collapse(&span.text())).find(|text| is_date(text)),
            })
        })
        .collect())
}

/// The page a result link leads to: DuckDuckGo's `/l/?uddg=` redirect unwrapped, its ad clicks (`/y.js`) dropped, any
/// other link (DuckDuckGo's own pages included) as it is.
pub(super) fn duckduckgo_target(href: &str) -> Option<String> {
    let url = Url::parse(DUCKDUCKGO_URL).ok()?.join(href).ok()?;
    let host = url.host_str().unwrap_or_default();
    if host == "duckduckgo.com" || host.ends_with(".duckduckgo.com") {
        match url.path().trim_end_matches('/') {
            "/y.js" => return None,
            "/l" => return url.query_pairs().find(|(key, _)| key == "uddg").map(|(_, target)| target.into_owned()),
            _ => {}
        }
    }
    Some(url.to_string())
}

fn is_date(text: &str) -> bool {
    static DATE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}(?:[T ][0-9]{2}:[0-9]{2}|$)").expect("static pattern"));
    DATE.is_match(text)
}

/// Firecrawl's v2 search: `{success, data: {web: [{url, title, description}]}}`.
fn firecrawl_sources(body: &str) -> Result<Vec<NativeSource>, String> {
    let reply = parse_json(body)?;
    if reply.get("success") == Some(&Value::Bool(false)) {
        let error = text(&reply, "error");
        return Err(if error.is_empty() { "the search failed".to_owned() } else { error });
    }
    let data = reply.get("data").ok_or_else(|| "unexpected reply: no `data`".to_owned())?;
    Ok(listed(data, "web")?
        .iter()
        .map(|hit| NativeSource { url: text(hit, "url"), title: text(hit, "title"), snippet: text(hit, "description"), published_date: None })
        .collect())
}

/// Tavily's search: `{results: [{title, url, content, published_date}]}`.
fn tavily_sources(body: &str) -> Result<Vec<NativeSource>, String> {
    let reply = parse_json(body)?;
    Ok(listed(&reply, "results")?
        .iter()
        .map(|hit| NativeSource {
            url: text(hit, "url"),
            title: text(hit, "title"),
            snippet: text(hit, "content"),
            published_date: date(hit, "published_date"),
        })
        .collect())
}
