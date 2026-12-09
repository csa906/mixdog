//! The request log (`usage-ledger-requests.mjs`): individual requests, newest first, a page at
//! a time, read through an index ordered by time (all requests, one status, or one route) and
//! stopping after the page.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use rusqlite::types::Value as Sql;
use serde::Deserialize;
use serde_json::Map;
use serde_json::Value;

use crate::db::Connection;
use crate::db::OptionalExtension;
use crate::db::params_from_iter;
use crate::error::Result;
use crate::measure::{NO_USAGE_COST_SOURCE, is_unmeasuring_provider, js_number};

pub const REQUEST_STATUSES: [&str; 4] = ["completed", "substituted", "retried", "failed"];
const DEFAULT_PAGE: i64 = 50;
const MAX_PAGE: i64 = 200;

// A provider-local retry's abandoned attempts are part of their request, never a request of
// their own.
const NOT_ABANDONED: &str = "NOT (substr(e.id,1,1)=X'01' AND instr(e.id, CAST(':abandoned:' AS BLOB))>0)";
const COLUMNS: &str = "e.id,e.ts,e.route,e.session,e.input,e.output,e.cache_read,e.cache_write,e.cost_usd,e.duration_ms,
    r.requested_model,r.status,r.attempts,r.elapsed_ms,
    (SELECT f.ttft_ms FROM usage_request_first_output f WHERE f.id=e.id) AS first_output_ms,
    (SELECT p.provider FROM usage_request_requested_provider p WHERE p.id=e.id) AS requested_provider,
    (SELECT x.effort FROM usage_request_effort x WHERE x.id=e.id) AS effort";
const COMPLETED: &str = "(r.status IS NULL OR r.status='completed')";
const LISTED: &str = "(r.status IS NULL OR r.status<>'cancelled')";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Time,
    Status,
    Route,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestQuery {
    #[serde(default)]
    pub from_ms: i64,
    pub to_ms: i64,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub model: Option<String>,
    /// A session id: the requests of that session and of the sessions run for it.
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: i64,
}

struct Cursor {
    ts: i64,
    id: Vec<u8>,
}

fn decode_cursor(cursor: Option<&str>) -> Option<Cursor> {
    let (ts, id) = cursor?.split_once(':')?;
    let valid = !ts.is_empty()
        && ts.bytes().all(|b| b.is_ascii_digit())
        && !id.is_empty()
        && id.len() % 2 == 0
        && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !valid {
        return None;
    }
    let id = (0..id.len()).step_by(2).map(|i| u8::from_str_radix(&id[i..i + 2], 16).unwrap_or(0)).collect();
    Some(Cursor { ts: ts.parse().ok()?, id })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

struct Row {
    id: Vec<u8>,
    ts: i64,
    route: i64,
    session: i64,
    input: f64,
    output: f64,
    cache_read: f64,
    cache_write: f64,
    cost_usd: Option<f64>,
    duration_ms: f64,
    requested_model: Option<String>,
    status: Option<String>,
    attempts: Option<i64>,
    elapsed_ms: Option<f64>,
    first_output_ms: Option<f64>,
    requested_provider: Option<String>,
    effort: Option<String>,
}

pub fn page_sql(source: Source, cursor: bool, completed: bool, routes: usize) -> String {
    let alias = if source == Source::Status { "r" } else { "e" };
    let from = match source {
        Source::Status => "usage_requests r INDEXED BY usage_requests_status_time CROSS JOIN usage_events e ON e.id=r.id".to_string(),
        _ => format!(
            "usage_events e INDEXED BY {} LEFT JOIN usage_requests r ON r.id=e.id",
            if source == Source::Route { "usage_events_route_time" } else { "usage_events_time" }
        ),
    };
    let mut wheres: Vec<String> = Vec::new();
    if source == Source::Status {
        wheres.push("r.status=? AND r.status<>'completed'".to_string());
    }
    if source == Source::Route {
        wheres.push("e.route=?".to_string());
    }
    wheres.push(format!("{alias}.ts>=?"));
    wheres.push(format!("{alias}.ts<=?"));
    if cursor {
        wheres.push(format!("({alias}.ts<? OR {alias}.id<?)"));
    }
    wheres.push(NOT_ABANDONED.to_string());
    if source != Source::Status {
        wheres.push(if completed { COMPLETED } else { LISTED }.to_string());
    }
    if routes > 0 {
        wheres.push(format!("e.route IN ({})", vec!["?"; routes].join(",")));
    }
    format!("SELECT {COLUMNS} FROM {from} WHERE {} ORDER BY {alias}.ts DESC, {alias}.id DESC LIMIT ?", wheres.join(" AND "))
}

fn run_page(conn: &Connection, sql: &str, params: Vec<Sql>) -> Result<Vec<Row>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params_from_iter(params), |row| {
        Ok(Row {
            id: row.get(0)?,
            ts: row.get(1)?,
            route: row.get(2)?,
            session: row.get(3)?,
            input: row.get(4)?,
            output: row.get(5)?,
            cache_read: row.get(6)?,
            cache_write: row.get(7)?,
            cost_usd: row.get(8)?,
            duration_ms: row.get(9)?,
            requested_model: row.get(10)?,
            status: row.get(11)?,
            attempts: row.get(12)?,
            elapsed_ms: row.get(13)?,
            first_output_ms: row.get(14)?,
            requested_provider: row.get(15)?,
            effort: row.get(16)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

#[derive(Default)]
struct RouteInfo {
    provider: String,
    model: String,
    kind: String,
    source_type: String,
    cost_source: String,
    input_unknown: bool,
    output_unknown: bool,
    account: String,
}

fn text(value: Option<String>) -> Value {
    Value::from(value.unwrap_or_default())
}

pub const MODEL_ROUTES_SQL: &str = "SELECT id FROM usage_routes WHERE json_extract(signature,'$[1]')=?";
pub const ROUTE_INFO_SQL: &str = "SELECT json_extract(signature,'$[0]'),json_extract(signature,'$[1]'),json_extract(signature,'$[2]'),
            json_extract(signature,'$[3]'),json_extract(signature,'$[4]'),
            COALESCE(json_extract(json_extract(signature,'$[5]'),'$.inputTokensKnown'),1)=0,
            COALESCE(json_extract(json_extract(signature,'$[5]'),'$.outputTokensKnown'),1)=0,
            json_extract(signature,'$[8]')
     FROM usage_routes WHERE id=?";
pub const SESSION_SQL: &str = "SELECT value FROM usage_sessions WHERE id=?";
pub const OWNER_SQL: &str = "SELECT s.value FROM usage_session_owners o JOIN usage_sessions s ON s.id=o.owner WHERE o.session=?";
/// Every route: the models list visits all of them, so it is not a bounded read.
pub const MODELS_ROUTES_SQL: &str = "SELECT id,json_extract(signature,'$[1]') FROM usage_routes";
/// A session and, through their owners, every session run for it.
pub const SESSION_GROUP_SQL: &str = "WITH RECURSIVE owned(id) AS (
        SELECT id FROM usage_sessions WHERE value=?1
        UNION
        SELECT o.session FROM usage_session_owners o JOIN owned ON o.owner=owned.id
    ) SELECT id FROM owned";
pub const SESSION_OWNER_SQL: &str = "SELECT owner FROM usage_session_owners WHERE session=?";
pub const ROUTE_SOURCE_SQL: &str = "SELECT json_extract(signature,'$[3]') FROM usage_routes WHERE id=?";
/// The sessions the session menu lists: the most recently active of the period.
const MAX_LISTED_SESSIONS: usize = 100;

/// One indexed probe per route: does any request of it fall in the period?
pub fn models_probe_sql() -> String {
    format!(
        "SELECT 1 FROM usage_events e INDEXED BY usage_events_route_time LEFT JOIN usage_requests r ON r.id=e.id
             WHERE e.route=? AND e.ts>=? AND e.ts<=? AND {NOT_ABANDONED} AND {LISTED} LIMIT 1"
    )
}

/// A page of one session group. `usage_events_session` is not ordered by time, so the page sorts
/// the group's requests of the period: its cost grows with the group, not with the ledger, and
/// the reader runs it on the maintenance lane. `status` is one of [`REQUEST_STATUSES`] or empty.
pub fn session_page_sql(sessions: usize, cursor: bool, status: &str, routes: usize) -> String {
    let marks = |count: usize| vec!["?"; count].join(",");
    let mut wheres = vec![format!("e.session IN ({})", marks(sessions)), "e.ts>=?".to_string(), "e.ts<=?".to_string()];
    if cursor {
        wheres.push("(e.ts<? OR e.id<?)".to_string());
    }
    wheres.push(NOT_ABANDONED.to_string());
    wheres.push(match status {
        "" => LISTED.to_string(),
        "completed" => COMPLETED.to_string(),
        _ => "r.status=?".to_string(),
    });
    if routes > 0 {
        wheres.push(format!("e.route IN ({})", marks(routes)));
    }
    format!(
        "SELECT {COLUMNS} FROM usage_events e INDEXED BY usage_events_session LEFT JOIN usage_requests r ON r.id=e.id
             WHERE {} ORDER BY e.ts DESC, e.id DESC LIMIT ?",
        wheres.join(" AND ")
    )
}

/// The latest listed request of every session and route of the period, read off the covering
/// time index. A cancelled request is not listed; its `usage_requests` row carries the record's
/// own time, so the period's cancelled ids come from the status index.
pub fn period_sessions_sql() -> String {
    format!(
        "SELECT e.session,e.route,MAX(e.ts) FROM usage_events e INDEXED BY usage_events_time_usage
             WHERE e.ts>=?1 AND e.ts<=?2 AND {NOT_ABANDONED}
               AND e.id NOT IN (SELECT r.id FROM usage_requests r INDEXED BY usage_requests_status_time
                   WHERE r.status='cancelled' AND r.status<>'completed' AND r.ts>=?1 AND r.ts<=?2)
             GROUP BY e.session,e.route"
    )
}

impl RequestQuery {
    /// The first page (no usable cursor) also carries the models and sessions lists.
    pub fn is_first_page(&self) -> bool {
        decode_cursor(self.cursor.as_deref()).is_none()
    }

    /// The session whose group the page is read from, when one is asked for.
    pub fn session(&self) -> Option<&str> {
        self.session.as_deref().filter(|session| !session.is_empty())
    }
}

/// Every model that answered within the period. It visits every route and probes the events
/// of each (a route whose requests are all abandoned or cancelled is skipped row by row), so
/// its cost grows with the ledger: the reader runs it on the maintenance lane.
pub(crate) fn read_request_models(conn: &Connection, from_ms: i64, to_ms: i64) -> Result<Value> {
    let mut probe = conn.prepare(&models_probe_sql())?;
    let mut found: Vec<String> = Vec::new();
    let mut routes = conn.prepare(MODELS_ROUTES_SQL)?;
    let list: Vec<(i64, Option<String>)> = routes.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<std::result::Result<_, _>>()?;
    for (id, model) in list {
        let Some(model) = model.filter(|m| !m.is_empty()) else {
            continue;
        };
        if !found.contains(&model) && probe.exists([Sql::Integer(id), Sql::Integer(from_ms), Sql::Integer(to_ms)])? {
            found.push(model);
        }
    }
    found.sort_by(|a, b| mixdog_js::locale_compare(a, b));
    Ok(Value::from(found))
}

/// The session a session was run for, followed to the one run for no other.
fn session_root(owner: &mut rusqlite::Statement<'_>, roots: &mut BTreeMap<i64, i64>, session: i64) -> Result<i64> {
    let mut chain = vec![session];
    let root = loop {
        let at = chain[chain.len() - 1];
        if let Some(known) = roots.get(&at) {
            break *known;
        }
        match owner.query_row([at], |r| r.get::<_, i64>(0)).optional()? {
            Some(next) if !chain.contains(&next) => chain.push(next),
            _ => break at,
        }
    };
    for id in chain {
        roots.insert(id, root);
    }
    Ok(root)
}

/// The sessions with a listed request in the period, the most recent first:
/// `{sessionId, sourceTypes, lastTs}`. A session run for another (an agent's) counts under the
/// one it ran for, as the session filter reads them; `sourceTypes` are those of the named
/// session's own requests. It reads every record of the period, so its cost grows with the
/// period: the reader runs it on the maintenance lane.
pub(crate) fn read_request_sessions(conn: &Connection, from_ms: i64, to_ms: i64) -> Result<Value> {
    struct Group {
        last_ts: i64,
        routes: Vec<i64>,
    }
    let mut owner = conn.prepare(SESSION_OWNER_SQL)?;
    let mut roots: BTreeMap<i64, i64> = BTreeMap::new();
    let mut groups: BTreeMap<i64, Group> = BTreeMap::new();
    let mut latest = conn.prepare(&period_sessions_sql())?;
    let mut rows = latest.query([from_ms, to_ms])?;
    while let Some(row) = rows.next()? {
        let (session, route, ts): (i64, i64, i64) = (row.get(0)?, row.get(1)?, row.get(2)?);
        let root = session_root(&mut owner, &mut roots, session)?;
        let group = groups.entry(root).or_insert(Group { last_ts: ts, routes: Vec::new() });
        group.last_ts = group.last_ts.max(ts);
        if root == session && !group.routes.contains(&route) {
            group.routes.push(route);
        }
    }
    let mut recent: Vec<(i64, Group)> = groups.into_iter().collect();
    recent.sort_by_key(|(id, group)| (Reverse(group.last_ts), *id));
    recent.truncate(MAX_LISTED_SESSIONS);
    let mut sources: BTreeMap<i64, String> = BTreeMap::new();
    let mut sessions = Vec::with_capacity(recent.len());
    for (id, group) in recent {
        let name: Option<String> = conn.prepare_cached(SESSION_SQL)?.query_row([id], |r| r.get(0)).optional()?;
        // A session without a name cannot be asked for.
        let Some(name) = name.filter(|name| !name.is_empty()) else {
            continue;
        };
        let mut source_types: Vec<Value> = Vec::new();
        for route in group.routes {
            if let std::collections::btree_map::Entry::Vacant(slot) = sources.entry(route) {
                let source: Option<String> = conn.prepare_cached(ROUTE_SOURCE_SQL)?.query_row([route], |r| r.get(0)).optional()?.flatten();
                slot.insert(source.unwrap_or_default());
            }
            let source = Value::from(sources[&route].as_str());
            if !source_types.contains(&source) {
                source_types.push(source);
            }
        }
        let mut out = Map::new();
        out.insert("sessionId".into(), Value::from(name));
        out.insert("sourceTypes".into(), Value::Array(source_types));
        out.insert("lastTs".into(), Value::from(group.last_ts));
        sessions.push(Value::Object(out));
    }
    Ok(Value::Array(sessions))
}

/// `{requests, nextCursor}` for one page. Without a session it is read through the time-ordered
/// indexes and stops after the page: bounded by the page size, whatever the ledger holds. A
/// session's page sorts that session's requests (see [`session_page_sql`]).
pub(crate) fn read_request_rows(conn: &Connection, query: &RequestQuery) -> Result<Value> {
    let (rows, more) = fetch_request_page(conn, query)?;
    let mut route_cache: BTreeMap<i64, RouteInfo> = BTreeMap::new();
    let mut requests = Vec::with_capacity(rows.len());
    for row in &rows {
        requests.push(request_value(conn, row, &mut route_cache)?);
    }
    let next = match rows.last() {
        Some(last) if more => Value::from(format!("{}:{}", last.ts, hex(&last.id))),
        _ => Value::Null,
    };
    let mut out = Map::new();
    out.insert("requests".into(), Value::Array(requests));
    out.insert("nextCursor".into(), next);
    Ok(Value::Object(out))
}

fn fetch_request_page(conn: &Connection, query: &RequestQuery) -> Result<(Vec<Row>, bool)> {
    let limit = if query.limit > 0 { query.limit.min(MAX_PAGE) } else { DEFAULT_PAGE };
    let status = if REQUEST_STATUSES.contains(&query.status.as_str()) { query.status.as_str() } else { "" };
    let cursor = decode_cursor(query.cursor.as_deref());
    let mut range = vec![Sql::Integer(query.from_ms), Sql::Integer(cursor.as_ref().map_or(query.to_ms, |c| query.to_ms.min(c.ts)))];
    if let Some(c) = &cursor {
        range.push(Sql::Integer(c.ts));
        range.push(Sql::Blob(c.id.clone()));
    }
    let model_routes: Option<Vec<i64>> = match query.model.as_deref().filter(|m| !m.is_empty()) {
        Some(model) => Some(conn.prepare(MODEL_ROUTES_SQL)?.query_map([model], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?),
        None => None,
    };
    let group: Option<Vec<i64>> = match query.session() {
        Some(session) => Some(conn.prepare(SESSION_GROUP_SQL)?.query_map([session], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?),
        None => None,
    };
    let has_cursor = cursor.is_some();
    let run = |source: Source, completed: bool, routes: usize, mut params: Vec<Sql>| -> Result<Vec<Row>> {
        params.push(Sql::Integer(limit + 1));
        run_page(conn, &page_sql(source, has_cursor, completed, routes), params)
    };
    let mut rows = match (&group, &model_routes) {
        (Some(group), _) if group.is_empty() => Vec::new(),
        (_, Some(routes)) if routes.is_empty() => Vec::new(),
        (Some(group), routes) => {
            let routes = routes.as_deref().unwrap_or(&[]);
            let mut params: Vec<Sql> = group.iter().map(|session| Sql::Integer(*session)).collect();
            params.extend(range.clone());
            if !status.is_empty() && status != "completed" {
                params.push(Sql::Text(status.to_string()));
            }
            params.extend(routes.iter().map(|r| Sql::Integer(*r)));
            params.push(Sql::Integer(limit + 1));
            run_page(conn, &session_page_sql(group.len(), has_cursor, status, routes.len()), params)?
        }
        (None, routes) if !status.is_empty() && status != "completed" => {
            let routes = routes.as_deref().unwrap_or(&[]);
            let mut params = vec![Sql::Text(status.to_string())];
            params.extend(range.clone());
            params.extend(routes.iter().map(|r| Sql::Integer(*r)));
            run(Source::Status, false, routes.len(), params)?
        }
        (None, Some(routes)) => {
            let mut all = Vec::new();
            for route in routes {
                let mut params = vec![Sql::Integer(*route)];
                params.extend(range.clone());
                all.extend(run(Source::Route, !status.is_empty(), 0, params)?);
            }
            all.sort_by(|a, b| (Reverse(a.ts), Reverse(&a.id)).cmp(&(Reverse(b.ts), Reverse(&b.id))));
            all.truncate(usize::try_from(limit + 1).unwrap_or(usize::MAX));
            all
        }
        (None, None) => run(Source::Time, !status.is_empty(), 0, range.clone())?,
    };
    let more = rows.len() as i64 > limit;
    rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    Ok((rows, more))
}

fn request_value(conn: &Connection, row: &Row, route_cache: &mut BTreeMap<i64, RouteInfo>) -> Result<Value> {
    if let std::collections::btree_map::Entry::Vacant(slot) = route_cache.entry(row.route) {
        let info = conn
            .prepare_cached(ROUTE_INFO_SQL)?
            .query_row([row.route], |r| {
                Ok(RouteInfo {
                    provider: r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    model: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    kind: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    source_type: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    cost_source: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    input_unknown: r.get(5)?,
                    output_unknown: r.get(6)?,
                    account: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
                })
            })
            .optional()?
            .unwrap_or_default();
        slot.insert(info);
    }
    let route = &route_cache[&row.route];
    let session: Option<String> = conn.prepare_cached(SESSION_SQL)?.query_row([row.session], |r| r.get(0)).optional()?;
    let owner: Option<String> = conn.prepare_cached(OWNER_SQL)?.query_row([row.session], |r| r.get(0)).optional()?;
    let non_empty = |v: &Option<String>| v.clone().filter(|s| !s.is_empty());
    let duration = if row.duration_ms != 0.0 { row.duration_ms } else { row.elapsed_ms.unwrap_or(0.0) };
    let mut out = Map::new();
    out.insert("id".into(), Value::from(hex(&row.id)));
    out.insert("ts".into(), Value::from(row.ts));
    out.insert("provider".into(), Value::from(route.provider.as_str()));
    out.insert("model".into(), Value::from(route.model.as_str()));
    out.insert("requestedModel".into(), Value::from(non_empty(&row.requested_model).unwrap_or_else(|| route.model.clone())));
    out.insert("requestedProvider".into(), text(non_empty(&row.requested_provider)));
    out.insert("kind".into(), Value::from(route.kind.as_str()));
    out.insert("sourceType".into(), Value::from(route.source_type.as_str()));
    out.insert("costSource".into(), Value::from(route.cost_source.as_str()));
    out.insert("sessionId".into(), text(session));
    out.insert("ownerSessionId".into(), text(owner));
    // Accounting uses zero placeholders. The request log must not turn them into readings.
    let has_usage = route.cost_source != NO_USAGE_COST_SOURCE;
    let output_known = has_usage && !route.output_unknown;
    let prompt_known = output_known && !route.input_unknown && !is_unmeasuring_provider(&route.provider);
    let measured = |known, tokens| if known { js_number(tokens) } else { Value::Null };
    out.insert("input".into(), measured(prompt_known, row.input));
    out.insert("output".into(), measured(output_known, row.output));
    out.insert("cacheRead".into(), measured(prompt_known, row.cache_read));
    out.insert("cacheWrite".into(), measured(prompt_known, row.cache_write));
    out.insert("tokens".into(), measured(prompt_known, row.input + row.output + row.cache_read + row.cache_write));
    out.insert("costUsd".into(), row.cost_usd.map_or(Value::Null, js_number));
    out.insert("durationMs".into(), js_number(duration));
    out.insert("ttftMs".into(), row.first_output_ms.map_or(Value::Null, js_number));
    out.insert("attempts".into(), Value::from(row.attempts.filter(|a| *a != 0).unwrap_or(1)));
    out.insert("status".into(), Value::from(non_empty(&row.status).unwrap_or_else(|| "completed".to_string())));
    out.insert("effort".into(), text(row.effort.clone()));
    out.insert("account".into(), Value::from(route.account.as_str()));
    Ok(Value::Object(out))
}
