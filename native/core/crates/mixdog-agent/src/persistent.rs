//! The persistent harness of a Lead turn: the developer rows a turn under the persistent effort tells its model
//! ([`mixdog_ai::persistent`] has the texts and when the harness is in force), with the reference client's lifecycle
//! (openai/codex `persistent_mode.rs`, `time_reminder.rs`, `turn.rs`).
//!
//! The rows of a request are decided when it is first built, from the transcript: what stands in a conversation is
//! what its rows say, so a context a compaction rebuilt without them gets them in full again. The time, whether the
//! harness is in force and the catalog's facts are read once for the request and every attempt of it; a request the run
//! starts anew after a failed one reads them again. The rows ride the request after the transcript and are the
//! transcript's from the moment its reply begins, so whatever is kept of that reply (a reply cut by a stop or a crash,
//! text kept ahead of a replay) follows them where they were sent. A request no reply ever began for leaves none: the
//! stored history then still ends with the prompt or the results the failed turn is retried from.
//!
//! One decision ([`in_force_at`]) says whether a request runs under the harness: it authors the rows, puts the
//! harness's own tool in the request's tools and lets the turn's gate run it.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use mixdog_ai::persistent::PersistentFacts;
use mixdog_ai::persistent::budget_removal;
use mixdog_ai::persistent::client_instructions;
use mixdog_ai::persistent::mode_block;
use mixdog_ai::persistent::mode_removal;
use mixdog_ai::persistent::mode_replacement;
use mixdog_ai::persistent::time_reminder;
use mixdog_core_api::domain::provider::Role;
use mixdog_core_api::domain::tool::Tool;
use mixdog_tools::exec::SLEEP_TOOL_NAME;
use serde_json::Value;
use serde_json::json;

use crate::effort::EffortWiring;
use crate::message::AgentMessage;
use crate::run::AgentError;
use crate::run::Run;

/// The stored mark of a harness row (`meta.persistentHarness`): what the row is, and for a budget row the turn it
/// belongs to and the time its clock was started at, for a clock line the time it states.
const MARK: &str = "persistentHarness";

/// The reference client's `reminder_interval_seconds`: a request within a second of the last clock line carries none.
const CLOCK_INTERVAL_MS: u64 = 1_000;

/// The catalog's facts of a route's model (`CatalogService::persistent_facts`).
pub type FactsOf = Arc<dyn Fn(&str, &str) -> PersistentFacts + Send + Sync>;

/// Whether the harness is in force at the request the turn's run last decided, for the gate of the turn's tool calls.
#[derive(Clone, Default)]
pub struct InForce(Arc<AtomicBool>);

impl InForce {
    pub fn get(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    fn set(&self, in_force: bool) {
        self.0.store(in_force, Ordering::Release);
    }
}

/// What the host of a person's own Lead turn supplies.
#[derive(Clone)]
pub struct PersistentTurn {
    /// Read for each request: a listing published while the turn runs is delivered from the next request on.
    pub facts: FactsOf,
    /// When the turn began, which its budget's clock starts at.
    pub started_ms: u64,
    /// The client `sleep` tool, where the session may run it: a request's tools hold it exactly while the harness is in
    /// force at that request.
    pub tool: Option<Arc<dyn Tool>>,
    /// Told what each request is decided as; the turn's gate reads it.
    pub in_force: InForce,
}

impl PersistentTurn {
    pub fn new(facts: FactsOf, started_ms: u64) -> Self {
        Self { facts, started_ms, tool: None, in_force: InForce::default() }
    }
}

/// Whether the harness is in force at the request after `messages` on `provider`'s route, by the effort that request
/// carries there: the one its projection ends on where the route projects efforts, else the request's own (`effort`).
pub fn in_force_at(provider: &str, wiring: Option<&EffortWiring>, effort: Option<&str>, messages: &[AgentMessage]) -> bool {
    let own = effort.map(|effort| mixdog_js::js_trim(effort).to_lowercase());
    let carried = wiring.and_then(|wiring| wiring.route.effort_in_force(messages)).or(own.as_deref());
    mixdog_ai::persistent::in_force(provider, carried.map(|effort| mixdog_ai::effort::session_effort(provider, effort)))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Clock,
    Mode,
    ModeRemoval,
    Budget,
    BudgetRenewal,
    BudgetRemoval,
}

const KINDS: [(&str, Kind); 6] = [
    ("clock", Kind::Clock),
    ("mode", Kind::Mode),
    ("mode-removal", Kind::ModeRemoval),
    ("budget", Kind::Budget),
    ("budget-renewal", Kind::BudgetRenewal),
    ("budget-removal", Kind::BudgetRemoval),
];

struct Mark<'a> {
    kind: Kind,
    turn: Option<&'a str>,
    at_ms: Option<u64>,
}

fn mark(message: &AgentMessage) -> Option<Mark<'_>> {
    if message.role() != Role::Developer {
        return None;
    }
    let mark = message.stored.as_ref()?.get("meta")?.get(MARK)?;
    let name = mark.get("kind")?.as_str()?;
    let kind = KINDS.iter().find(|(known, _)| *known == name)?.1;
    Some(Mark { kind, turn: mark.get("turn").and_then(Value::as_str), at_ms: mark.get("atMs").and_then(Value::as_u64) })
}

/// What a harness row is; `None` for any other message.
pub fn kind_of(message: &AgentMessage) -> Option<Kind> {
    mark(message).map(|mark| mark.kind)
}

fn row(kind: Kind, text: String, turn: Option<&str>, at_ms: Option<u64>) -> AgentMessage {
    let mut mark = serde_json::Map::new();
    mark.insert("kind".into(), json!(KINDS.iter().find(|(_, known)| *known == kind).map_or("", |(name, _)| name)));
    if let Some(turn) = turn {
        mark.insert("turn".into(), json!(turn));
    }
    if let Some(at_ms) = at_ms {
        mark.insert("atMs".into(), json!(at_ms));
    }
    crate::message_row::message_of(&json!({ "role": "developer", "content": text, "meta": { MARK: mark } })).expect("a developer row")
}

/// What a request is decided from.
pub struct Request<'a> {
    /// The harness is in force on the request's route at its effort.
    pub in_force: bool,
    pub facts: &'a PersistentFacts,
    pub turn: &'a str,
    pub turn_started_ms: u64,
    /// The clock of the turn's budget as the run last stored it; `None` before its first delivery.
    pub budget_clock_ms: Option<u64>,
    pub now_ms: u64,
}

/// What a request carries after `messages`.
pub struct Rows {
    pub rows: Vec<AgentMessage>,
    /// [`Request::budget_clock_ms`] once the rows are stored.
    pub budget_clock_ms: Option<u64>,
}

/// The rows a request of `messages` carries, in the reference client's order: the clock line, the standing
/// instructions, the turn's budget.
pub fn rows_for(messages: &[AgentMessage], request: &Request<'_>) -> Rows {
    let marked: Vec<(Mark<'_>, &AgentMessage)> = messages.iter().filter_map(|message| Some((mark(message)?, message))).collect();
    let last = |kinds: &[Kind]| marked.iter().rev().find(|(mark, _)| kinds.contains(&mark.kind));
    let mut rows = Vec::new();

    if request.in_force {
        let stated = last(&[Kind::Clock]).and_then(|(mark, _)| mark.at_ms);
        if stated.is_none_or(|stated| request.now_ms.saturating_sub(stated) >= CLOCK_INTERVAL_MS)
            && let Some(text) = time_reminder(request.now_ms)
        {
            rows.push(row(Kind::Clock, text, None, Some(request.now_ms)));
        }
    }

    let standing = last(&[Kind::Mode, Kind::ModeRemoval]).filter(|(mark, _)| mark.kind == Kind::Mode).map(|(_, message)| message.text());
    let instructions = request.facts.instructions.as_deref().map(client_instructions);
    match (request.in_force, instructions.as_ref().map(|text| text.as_deref()), standing) {
        (true, Some(Some(text)), None) => rows.push(row(Kind::Mode, mode_block(text), None, None)),
        (true, Some(Some(text)), Some(sent)) if sent != mode_block(text) && sent != mode_replacement(text) => {
            rows.push(row(Kind::Mode, mode_replacement(text), None, None));
        }
        (true, Some(None), Some(_)) | (false, _, Some(_)) => rows.push(row(Kind::ModeRemoval, mode_removal(), None, None)),
        _ => {}
    }

    let mut budget_clock_ms = request.budget_clock_ms;
    let budget_stands = last(&[Kind::Budget, Kind::BudgetRenewal, Kind::BudgetRemoval]).is_some_and(|(mark, _)| mark.kind != Kind::BudgetRemoval);
    match request.facts.turn_budget.as_ref().filter(|_| request.in_force) {
        Some(budget) => {
            // What the context holds of this turn's budget: its rows since the budget was last retired.
            let since = marked.iter().rposition(|(mark, _)| mark.kind == Kind::BudgetRemoval).map_or(0, |at| at + 1);
            let own: Vec<&(Mark<'_>, &AgentMessage)> = marked[since..]
                .iter()
                .filter(|(mark, _)| matches!(mark.kind, Kind::Budget | Kind::BudgetRenewal) && mark.turn == Some(request.turn))
                .collect();
            let in_full = own.iter().any(|(mark, message)| {
                mark.kind == Kind::Budget && mark.at_ms.and_then(|started| budget.message(started)).is_some_and(|text| text == message.text())
            });
            // A budget first stated once its interval has passed since the turn began is stated from now, as a running
            // one is renewed (the reference's `maybe_record_current_time_reminder` reads the turn's start where no
            // renewal was made).
            let started = request.budget_clock_ms.or_else(|| own.last().and_then(|(mark, _)| mark.at_ms)).unwrap_or(request.turn_started_ms);
            let renewed = budget.renewal_due(started, request.now_ms);
            let clock = if renewed { request.now_ms } else { started };
            let stated = if !in_full {
                budget.message(clock).map(|text| (Kind::Budget, text))
            } else if renewed {
                budget.renewal(clock).map(|text| (Kind::BudgetRenewal, text))
            } else {
                None
            };
            if let Some((kind, text)) = stated {
                rows.push(row(kind, text, Some(request.turn), Some(clock)));
            }
            budget_clock_ms = Some(clock);
        }
        None if !request.in_force && budget_stands => rows.push(row(Kind::BudgetRemoval, budget_removal().to_owned(), None, None)),
        None => {}
    }
    Rows { rows, budget_clock_ms }
}

/// What a request is decided by, read when it is first built.
struct Round {
    now_ms: u64,
    in_force: bool,
    facts: PersistentFacts,
}

/// A run's side of the harness.
#[derive(Default)]
pub(crate) struct Carried {
    /// The request under way: every attempt and every replay of it is decided by this reading.
    round: Option<Round>,
    /// What the request last built carries after the transcript, until its reply begins.
    pending: Option<Rows>,
    budget_clock_ms: Option<u64>,
}

impl Run {
    /// Whether the request after the transcript as it stands runs under the harness.
    pub(crate) fn persistent_in_force(&self) -> bool {
        self.config.persistent.is_some()
            && in_force_at(self.provider.id().as_str(), self.config.effort.as_ref(), self.config.options.effort.as_deref(), &self.messages)
    }

    /// The harness's own tool is in the run's tools exactly while the harness is in force, whatever set the session
    /// handed the run, and the turn's gate is told the same.
    pub(crate) fn seat_persistent_tool(&mut self) {
        let Some(turn) = self.config.persistent.clone() else { return };
        let in_force = self.persistent_in_force();
        turn.in_force.set(in_force);
        self.tools = self.tools.harnessed(SLEEP_TOOL_NAME, turn.tool.as_ref().filter(|_| in_force));
    }

    /// A request is started anew: it reads the time, the route and the facts for itself.
    pub(crate) fn begin_persistent_round(&mut self) {
        self.persistent.round = None;
        self.persistent.pending = None;
    }

    /// The harness rows of the request being built, decided from the transcript as it stands now (a rewrite between two
    /// attempts of a request is read again) by what the request read when it was first built.
    pub(crate) fn carry_persistent_rows(&mut self) -> &[AgentMessage] {
        let Some(turn) = self.config.persistent.clone() else { return &[] };
        if self.persistent.round.is_none() {
            let in_force = self.persistent_in_force();
            turn.in_force.set(in_force);
            let facts = if in_force { (turn.facts)(self.provider.id().as_str(), &self.model) } else { PersistentFacts::default() };
            self.persistent.round = Some(Round { now_ms: u64::try_from(self.env.clock.now_ms()).unwrap_or_default(), in_force, facts });
        }
        let round = self.persistent.round.as_ref().expect("read above");
        let request = Request {
            in_force: round.in_force,
            facts: &round.facts,
            turn: self.config.turn_id.as_str(),
            turn_started_ms: turn.started_ms,
            budget_clock_ms: self.persistent.budget_clock_ms,
            now_ms: round.now_ms,
        };
        let rows = rows_for(&self.messages, &request);
        &self.persistent.pending.insert(rows).rows
    }

    /// The reply of the request last built has begun, or the request was answered: the rows it carried are the
    /// transcript's, ahead of anything kept of that reply.
    pub(crate) async fn keep_persistent_rows(&mut self) -> Result<(), AgentError> {
        let Some(Rows { rows, budget_clock_ms }) = self.persistent.pending.take() else { return Ok(()) };
        self.persistent.budget_clock_ms = budget_clock_ms;
        for row in rows {
            self.push(row).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use mixdog_ai::persistent::TurnBudget;

    use super::*;

    /// 2026-12-07T14:00:00Z, 2026-12-08T03:00:00Z and 2026-12-09T03:10:30Z in Unix milliseconds.
    const START: u64 = 1_796_652_000_000;
    const DAY_8_0300: u64 = 1_796_698_800_000;
    const DAY_9_031030: u64 = 1_796_785_830_000;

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

    struct Turn<'a> {
        facts: PersistentFacts,
        in_force: bool,
        turn: &'a str,
        started: u64,
        budget_clock: Option<u64>,
    }

    impl Turn<'_> {
        /// A request at `now`: what it carries, stored in `messages` as an answered request's rows are.
        fn request(&mut self, messages: &mut Vec<AgentMessage>, now: u64) -> Vec<(Kind, String)> {
            let request = Request {
                in_force: self.in_force,
                facts: &self.facts,
                turn: self.turn,
                turn_started_ms: self.started,
                budget_clock_ms: self.budget_clock,
                now_ms: now,
            };
            let Rows { rows, budget_clock_ms } = rows_for(messages, &request);
            self.budget_clock = budget_clock_ms;
            let carried = rows.iter().map(|row| (kind_of(row).expect("a harness row"), row.text())).collect();
            messages.extend(rows);
            carried
        }
    }

    const MODE: &str = "<persistent_mode>\nKeep going.\n</persistent_mode>";
    const BUDGET_DAY_8: &str = "<developer_instructions>Be persistent.</developer_instructions>\n\nThe task deadline is 2026-12-08 14:00:00 UTC.";

    #[test]
    fn a_turn_states_the_time_the_instructions_and_its_budget_once_and_then_only_the_time() {
        let start = START;
        let mut turn = Turn { facts: facts(), in_force: true, turn: "t1", started: start, budget_clock: None };
        let mut messages = vec![AgentMessage::user("go")];
        assert_eq!(
            turn.request(&mut messages, start + 250),
            [
                (Kind::Clock, "<current_time_reminder>It is 2026-12-07 14:00:00 UTC.</current_time_reminder>".to_owned()),
                (Kind::Mode, MODE.to_owned()),
                (Kind::Budget, BUDGET_DAY_8.to_owned()),
            ]
        );
        assert!(messages[1..].iter().all(|row| row.role() == Role::Developer));
        // The next request is within a second of the clock line: it carries nothing.
        messages.push(AgentMessage::assistant("a", Vec::new()));
        assert!(turn.request(&mut messages, start + 900).is_empty());
        assert_eq!(
            turn.request(&mut messages, start + 61_250),
            [(Kind::Clock, "<current_time_reminder>It is 2026-12-07 14:01:01 UTC.</current_time_reminder>".to_owned())]
        );

        // The next turn states its own budget in full; the instructions stand.
        let next = start + 3_600_000;
        let mut turn = Turn { turn: "t2", started: next, budget_clock: None, ..turn };
        let carried = turn.request(&mut messages, next);
        assert_eq!(carried.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(), [Kind::Clock, Kind::Budget]);
        assert_eq!(carried[1].1, "<developer_instructions>Be persistent.</developer_instructions>\n\nThe task deadline is 2026-12-08 15:00:00 UTC.");
    }

    #[test]
    fn a_request_decided_again_at_the_same_time_carries_the_same_rows() {
        let start = START;
        let messages = vec![AgentMessage::user("go")];
        let facts = facts();
        let request = Request { in_force: true, facts: &facts, turn: "t1", turn_started_ms: start, budget_clock_ms: None, now_ms: start };
        let (first, again) = (rows_for(&messages, &request).rows, rows_for(&messages, &request).rows);
        assert_eq!(first.len(), 3);
        assert_eq!(first, again);
    }

    #[test]
    fn a_due_deadline_is_renewed_once_from_the_time_of_the_request() {
        let start = START;
        let mut turn = Turn { facts: facts(), in_force: true, turn: "t1", started: start, budget_clock: None };
        let mut messages = vec![AgentMessage::user("go")];
        turn.request(&mut messages, start);
        // Three intervals were missed: one renewal, from now.
        let late = DAY_9_031030;
        assert_eq!(
            turn.request(&mut messages, late)[1..],
            [(
                Kind::BudgetRenewal,
                "<developer_instructions>The task deadline is 2026-12-10 03:10:30 UTC. This replaces the previous task deadline.</developer_instructions>"
                    .to_owned()
            )]
        );
        assert_eq!(turn.budget_clock, Some(late));
        let carried = turn.request(&mut messages, late + 60_000);
        assert_eq!(carried.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(), [Kind::Clock]);
    }

    #[test]
    fn a_rebuilt_context_gets_the_instructions_and_the_running_budget_in_full() {
        let start = START;
        let mut turn = Turn { facts: facts(), in_force: true, turn: "t1", started: start, budget_clock: None };
        let mut messages = vec![AgentMessage::user("go")];
        turn.request(&mut messages, start);
        let renewed = DAY_8_0300;
        turn.request(&mut messages, renewed);
        // A compaction kept none of the rows: everything is stated again, the budget on the clock the renewal set.
        let mut rebuilt = vec![AgentMessage::user("[summary]")];
        assert_eq!(
            turn.request(&mut rebuilt, renewed + 5_000),
            [
                (Kind::Clock, "<current_time_reminder>It is 2026-12-08 03:00:05 UTC.</current_time_reminder>".to_owned()),
                (Kind::Mode, MODE.to_owned()),
                (Kind::Budget, "<developer_instructions>Be persistent.</developer_instructions>\n\nThe task deadline is 2026-12-09 03:00:00 UTC.".to_owned()),
            ]
        );
        // One that kept only the renewal has no budget instructions in it: the budget is stated in full.
        let mut partial: Vec<AgentMessage> = messages.iter().filter(|row| kind_of(row) == Some(Kind::BudgetRenewal)).cloned().collect();
        let carried = turn.request(&mut partial, renewed + 5_000);
        assert_eq!(carried.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(), [Kind::Clock, Kind::Mode, Kind::Budget]);
        // A run that starts over on the same turn reads the clock from the rows.
        let mut resumed = Turn { budget_clock: None, facts: facts(), ..turn };
        let carried = resumed.request(&mut messages, renewed + 5_000);
        assert_eq!(carried.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(), [Kind::Clock]);
        assert_eq!(resumed.budget_clock, Some(renewed));
    }

    #[test]
    fn changed_instructions_replace_the_standing_ones_and_leaving_the_effort_retires_both_once() {
        let start = START;
        let mut turn = Turn { facts: facts(), in_force: true, turn: "t1", started: start, budget_clock: None };
        let mut messages = vec![AgentMessage::user("go")];
        turn.request(&mut messages, start);
        turn.facts.instructions = Some("Keep going longer.".into());
        assert_eq!(
            turn.request(&mut messages, start + 100),
            [(
                Kind::Mode,
                "<persistent_mode>\nThese persistent-mode instructions replace all previously provided persistent-mode instructions.\n\nKeep going longer.\n</persistent_mode>"
                    .to_owned()
            )]
        );
        assert!(turn.request(&mut messages, start + 200).is_empty());

        let mut left = Turn { in_force: false, turn: "t2", budget_clock: None, facts: PersistentFacts::default(), ..turn };
        assert_eq!(
            left.request(&mut messages, start + 5_000),
            [
                (Kind::ModeRemoval, "<persistent_mode>\nThe previously provided persistent-mode instructions no longer apply.\n</persistent_mode>".to_owned()),
                (Kind::BudgetRemoval, "The previous reasoning budget and deadline no longer apply.".to_owned()),
            ]
        );
        assert!(left.request(&mut messages, start + 9_000).is_empty());

        // Back under the effort, nothing stands: the instructions come as a first delivery.
        let mut back = Turn { in_force: true, turn: "t3", facts: facts(), ..left };
        let carried = back.request(&mut messages, start + 20_000);
        assert_eq!(carried[1], (Kind::Mode, MODE.to_owned()));
        assert_eq!(carried[2].0, Kind::Budget);
    }

    #[test]
    fn facts_that_arrive_during_a_turn_are_delivered_as_first_deliveries_and_missing_ones_retire_nothing() {
        let start = START;
        let mut turn = Turn { facts: PersistentFacts::default(), in_force: true, turn: "t1", started: start, budget_clock: None };
        let mut messages = vec![AgentMessage::user("go")];
        assert_eq!(turn.request(&mut messages, start).iter().map(|(kind, _)| *kind).collect::<Vec<_>>(), [Kind::Clock]);
        // The listing was published: the block and the budget, its clock the turn's start.
        turn.facts = facts();
        assert_eq!(turn.request(&mut messages, start + 400), [(Kind::Mode, MODE.to_owned()), (Kind::Budget, BUDGET_DAY_8.to_owned())]);
        // A listing that is gone again says nothing about what stands.
        turn.facts = PersistentFacts::default();
        assert!(turn.request(&mut messages, start + 800).is_empty());
    }

    #[test]
    fn a_session_that_never_ran_under_the_effort_carries_nothing() {
        let messages = vec![AgentMessage::user("go"), AgentMessage::assistant("a", Vec::new())];
        let facts = PersistentFacts::default();
        let request = Request { in_force: false, facts: &facts, turn: "t1", turn_started_ms: 0, budget_clock_ms: None, now_ms: 5_000 };
        assert!(rows_for(&messages, &request).rows.is_empty());
    }

    #[test]
    fn rows_for_omits_update_up_next_instructions_and_replaces_an_older_unfiltered_block_once() {
        let start = START;
        let raw = "## Misc\n\nUse sleep between checks.\n\nCall `update_up_next` before sleep.\n\n## Communication\n\nShare updates.";
        let filtered = "## Misc\n\nUse sleep between checks.\n\n## Communication\n\nShare updates.";
        let mut turn = Turn { facts: PersistentFacts { instructions: Some(raw.into()), turn_budget: None }, in_force: true, turn: "t1", started: start, budget_clock: None };
        let mut fresh = vec![AgentMessage::user("go")];
        assert_eq!(turn.request(&mut fresh, start)[1..], [(Kind::Mode, mode_block(filtered))]);
        assert!(turn.request(&mut fresh, start + 100).is_empty());

        let mut legacy = vec![AgentMessage::user("go"), row(Kind::Mode, mode_block(raw), None, None)];
        assert_eq!(turn.request(&mut legacy, start)[1..], [(Kind::Mode, mode_replacement(filtered))]);
        assert!(turn.request(&mut legacy, start + 100).is_empty());

        let mut empty_after_strip = vec![AgentMessage::user("go")];
        turn.facts.instructions = Some("## Misc\n\nCall `update_up_next` before sleep.".into());
        assert_eq!(turn.request(&mut empty_after_strip, start).iter().map(|(kind, _)| *kind).collect::<Vec<_>>(), [Kind::Clock]);

        let mut standing_then_empty = vec![AgentMessage::user("go"), row(Kind::Mode, mode_block(raw), None, None)];
        assert_eq!(turn.request(&mut standing_then_empty, start)[1..], [(Kind::ModeRemoval, mode_removal())]);
        assert!(turn.request(&mut standing_then_empty, start + 100).is_empty());
    }

    #[test]
    fn a_harness_row_is_stored_as_a_developer_row_with_its_mark_and_read_back_as_the_same_row() {
        let stored = crate::message_row::row_of(&row(Kind::Budget, "b".into(), Some("t1"), Some(7)));
        assert_eq!(stored, json!({ "role": "developer", "content": "b", "meta": { "persistentHarness": { "kind": "budget", "turn": "t1", "atMs": 7 } } }));
        let read = crate::message_row::message_of(&stored).unwrap();
        assert_eq!(kind_of(&read), Some(Kind::Budget));
        assert_eq!(kind_of(&AgentMessage::user("b")), None);
    }
}
