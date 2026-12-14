//! What a turn under the persistent effort ([`crate::effort::PERSISTENT_EFFORT`]) tells the model. The wire value
//! alone changes nothing: the model keeps its turn open because of the standing instructions, the turn's deadline and
//! the clock lines, which the client authors as developer messages. The markers and fixed texts are the reference
//! client's (openai/codex `persistent_mode.rs`, `time_reminder.rs`, `current_time_reminder.rs`); the instructions and
//! the budget are the model's own, from its catalog row.

use chrono::DateTime;
use serde_json::Value;

use crate::effort::PERSISTENT_EFFORT;
use crate::effort::serves_persistent;

const REPLACEMENT_NOTICE: &str = "These persistent-mode instructions replace all previously provided persistent-mode instructions.";
const REMOVAL_NOTICE: &str = "The previously provided persistent-mode instructions no longer apply.";
const BUDGET_REMOVAL: &str = "The previous reasoning budget and deadline no longer apply.";

/// `model_messages.persistent_turn_budget` of a catalog row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnBudget {
    pub instructions: String,
    /// `{{ deadline }}` stands for the deadline.
    pub deadline_template: String,
    pub budget_seconds: u32,
    /// The deadline is issued anew once this long has passed since it was set; `None` never renews it.
    pub refresh_interval_seconds: Option<u32>,
}

/// What a model's catalog row states for its persistent effort.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PersistentFacts {
    /// `model_messages.persistent_instructions`; `None` when the row has none or only blank text.
    pub instructions: Option<String>,
    pub turn_budget: Option<TurnBudget>,
}

impl PersistentFacts {
    /// The facts of one row of the Codex model catalog.
    pub fn of_catalog_row(row: &Value) -> Self {
        let messages = row.get("model_messages");
        let instructions =
            messages.and_then(|m| m.get("persistent_instructions")).and_then(Value::as_str).filter(|text| !text.trim().is_empty()).map(str::to_owned);
        let seconds = |value: Option<&Value>| value.and_then(Value::as_u64).and_then(|s| u32::try_from(s).ok()).filter(|s| *s > 0);
        let turn_budget = messages.and_then(|m| m.get("persistent_turn_budget")).and_then(|budget| {
            Some(TurnBudget {
                instructions: budget.get("instructions")?.as_str()?.to_owned(),
                deadline_template: budget.get("deadline_template")?.as_str()?.to_owned(),
                budget_seconds: seconds(budget.get("budget_seconds"))?,
                refresh_interval_seconds: seconds(budget.get("refresh_interval_seconds")),
            })
        });
        Self { instructions, turn_budget }
    }

    pub fn is_empty(&self) -> bool {
        self.instructions.is_none() && self.turn_budget.is_none()
    }
}

/// Whether a turn of `provider`'s route at `effort` (the session's own name for it) runs under the persistent harness.
pub fn in_force(provider: &str, effort: Option<&str>) -> bool {
    serves_persistent(provider) && effort == Some(PERSISTENT_EFFORT)
}

fn wrapped(body: &str) -> String {
    format!("<persistent_mode>\n{body}\n</persistent_mode>")
}

fn mentions_identifier(text: &str, ident: &str) -> bool {
    let bytes = text.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut start = 0;
    while let Some(offset) = text[start..].find(ident) {
        let from = start + offset;
        let to = from + ident.len();
        if (from == 0 || !is_ident(bytes[from - 1])) && (to == bytes.len() || !is_ident(bytes[to])) {
            return true;
        }
        start = to;
    }
    false
}

fn heading_level(line: &str) -> Option<usize> {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    ((1..=6).contains(&hashes) && trimmed.as_bytes().get(hashes).is_some_and(u8::is_ascii_whitespace)).then_some(hashes)
}

/// The standing instructions shaped for mixdog: paragraphs directing the model to call Codex's client-only
/// `update_up_next` tool (and headings left empty by dropping them) are omitted; `None` when nothing remains.
pub fn client_instructions(instructions: &str) -> Option<String> {
    let trimmed = instructions.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !mentions_identifier(trimmed, "update_up_next") {
        return Some(trimmed.to_owned());
    }

    struct Unit {
        heading: Option<usize>,
        text: String,
        separated: bool,
        dropped: bool,
    }

    let mut units = Vec::new();
    let mut paragraph: Vec<&str> = Vec::new();
    let mut para_separated = false;
    let mut saw_blank = false;
    let flush = |units: &mut Vec<Unit>, paragraph: &mut Vec<&str>, para_separated: bool| {
        if !paragraph.is_empty() {
            let text = paragraph.join("\n");
            let dropped = mentions_identifier(&text, "update_up_next");
            units.push(Unit { heading: None, text, separated: para_separated, dropped });
            paragraph.clear();
        }
    };

    for line in trimmed.lines() {
        if line.trim().is_empty() {
            flush(&mut units, &mut paragraph, para_separated);
            saw_blank = true;
        } else if let Some(level) = heading_level(line) {
            flush(&mut units, &mut paragraph, para_separated);
            units.push(Unit { heading: Some(level), text: line.to_owned(), separated: saw_blank, dropped: false });
            saw_blank = false;
        } else {
            if paragraph.is_empty() {
                para_separated = saw_blank;
                saw_blank = false;
            }
            paragraph.push(line);
        }
    }
    flush(&mut units, &mut paragraph, para_separated);

    for i in (0..units.len()).rev() {
        let Some(level) = units[i].heading else { continue };
        let mut dropped_under = false;
        let mut emptied = true;
        for next in &units[i + 1..] {
            if next.heading.is_some_and(|next_level| next_level <= level) {
                break;
            }
            if next.dropped {
                dropped_under = true;
                continue;
            }
            emptied = false;
            break;
        }
        if dropped_under && emptied {
            units[i].dropped = true;
        }
    }

    let mut out = String::new();
    let mut need_blank = false;
    for unit in units {
        if unit.dropped {
            need_blank |= unit.separated;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if need_blank || unit.separated { "\n\n" } else { "\n" });
        }
        out.push_str(&unit.text);
        need_blank = false;
    }
    (!out.is_empty()).then_some(out)
}

/// The standing instructions, for a conversation in which none are in force.
pub fn mode_block(instructions: &str) -> String {
    wrapped(instructions.trim())
}

/// The standing instructions, for a conversation whose earlier ones they replace.
pub fn mode_replacement(instructions: &str) -> String {
    wrapped(&format!("{REPLACEMENT_NOTICE}\n\n{}", instructions.trim()))
}

/// What ends the standing instructions when the effort leaves persistent.
pub fn mode_removal() -> String {
    wrapped(REMOVAL_NOTICE)
}

/// `YYYY-MM-DD HH:MM:SS UTC`; `None` for a time no calendar date holds.
pub fn utc_text(unix_ms: u64) -> Option<String> {
    let time = DateTime::from_timestamp_millis(i64::try_from(unix_ms).ok()?)?;
    Some(time.format("%Y-%m-%d %H:%M:%S UTC").to_string())
}

/// The clock line a request under the persistent effort carries.
pub fn time_reminder(now_ms: u64) -> Option<String> {
    Some(format!("<current_time_reminder>It is {}.</current_time_reminder>", utc_text(now_ms)?))
}

impl TurnBudget {
    fn deadline_line(&self, anchor_ms: u64) -> Option<String> {
        let deadline = utc_text(anchor_ms.checked_add(u64::from(self.budget_seconds) * 1000)?)?;
        Some(self.deadline_template.replace("{{ deadline }}", &deadline))
    }

    /// A turn's budget in full, its clock started at `anchor_ms`: the turn's first delivery, and the one a rebuilt
    /// context gets.
    pub fn message(&self, anchor_ms: u64) -> Option<String> {
        Some(format!("<developer_instructions>{}</developer_instructions>\n\n{}", self.instructions, self.deadline_line(anchor_ms)?))
    }

    /// Whether the deadline set at `anchor_ms` is due to be issued anew at `now_ms`.
    pub fn renewal_due(&self, anchor_ms: u64, now_ms: u64) -> bool {
        self.refresh_interval_seconds.is_some_and(|interval| now_ms.saturating_sub(anchor_ms) >= u64::from(interval) * 1000)
    }

    /// The line that moves the deadline of a running turn to the one of a clock restarted at `anchor_ms`.
    pub fn renewal(&self, anchor_ms: u64) -> Option<String> {
        Some(format!("<developer_instructions>{} This replaces the previous task deadline.</developer_instructions>", self.deadline_line(anchor_ms)?))
    }
}

/// What ends a turn's budget when the effort leaves persistent.
pub fn budget_removal() -> &'static str {
    BUDGET_REMOVAL
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn ms(rfc3339: &str) -> u64 {
        u64::try_from(DateTime::parse_from_rfc3339(rfc3339).unwrap().timestamp_millis()).unwrap()
    }

    fn astra_budget() -> TurnBudget {
        TurnBudget {
            instructions: "# Instructions\n\nBe extremely persistent.".into(),
            deadline_template: "The task deadline is {{ deadline }}.".into(),
            budget_seconds: 86_400,
            refresh_interval_seconds: Some(43_200),
        }
    }

    #[test]
    fn a_catalog_row_states_its_instructions_and_its_budget() {
        let row = json!({"slug": "gpt-6.3-astra", "model_messages": {
            "persistent_instructions": "## Overview\n\nYou are now in persistent mode.",
            "persistent_turn_budget": {
                "instructions": "# Instructions\n\nBe extremely persistent.",
                "deadline_template": "The task deadline is {{ deadline }}.",
                "budget_seconds": 86400,
                "refresh_interval_seconds": 43200
            }
        }});
        let facts = PersistentFacts::of_catalog_row(&row);
        assert_eq!(facts.instructions.as_deref(), Some("## Overview\n\nYou are now in persistent mode."));
        assert_eq!(facts.turn_budget, Some(astra_budget()));

        // A row without the texts, with blank ones, or with a budget that states no length, has none.
        assert!(PersistentFacts::of_catalog_row(&json!({"slug": "gpt-6.2-sol", "model_messages": {"persistent_instructions": null}})).is_empty());
        assert!(PersistentFacts::of_catalog_row(&json!({"model_messages": {"persistent_instructions": "  "}})).is_empty());
        let no_length = json!({"model_messages": {"persistent_turn_budget": {"instructions": "i", "deadline_template": "d", "budget_seconds": 0}}});
        assert!(PersistentFacts::of_catalog_row(&no_length).is_empty());
        // No renewal interval, or a zero one, never renews.
        let once = json!({"model_messages": {"persistent_turn_budget": {
            "instructions": "i", "deadline_template": "d", "budget_seconds": 60, "refresh_interval_seconds": 0}}});
        assert_eq!(PersistentFacts::of_catalog_row(&once).turn_budget.unwrap().refresh_interval_seconds, None);
    }

    #[test]
    fn the_standing_instructions_are_wrapped_replaced_and_retired_in_the_reference_clients_words() {
        assert_eq!(mode_block("\nKeep going.\n"), "<persistent_mode>\nKeep going.\n</persistent_mode>");
        assert_eq!(
            mode_replacement("Keep going."),
            "<persistent_mode>\nThese persistent-mode instructions replace all previously provided persistent-mode instructions.\n\nKeep going.\n</persistent_mode>"
        );
        assert_eq!(mode_removal(), "<persistent_mode>\nThe previously provided persistent-mode instructions no longer apply.\n</persistent_mode>");
    }

    #[test]
    fn a_turns_deadline_is_its_start_plus_the_budget_and_is_renewed_from_the_time_of_the_renewal() {
        let budget = astra_budget();
        let start = ms("2026-12-07T14:00:00Z");
        assert_eq!(
            budget.message(start).unwrap(),
            "<developer_instructions># Instructions\n\nBe extremely persistent.</developer_instructions>\n\nThe task deadline is 2026-12-08 14:00:00 UTC."
        );
        assert!(!budget.renewal_due(start, ms("2026-12-08T01:59:59Z")));
        let later = ms("2026-12-08T03:10:30Z");
        assert!(budget.renewal_due(start, later));
        assert_eq!(
            budget.renewal(later).unwrap(),
            "<developer_instructions>The task deadline is 2026-12-09 03:10:30 UTC. This replaces the previous task deadline.</developer_instructions>"
        );
        let once = TurnBudget { refresh_interval_seconds: None, ..budget };
        assert!(!once.renewal_due(start, later));
        assert_eq!(budget_removal(), "The previous reasoning budget and deadline no longer apply.");
    }

    #[test]
    fn client_instructions_drops_update_up_next_paragraphs_and_headings_left_empty() {
        let astra = concat!(
            "## Misc\n\n",
            "In Persistent mode, never create automations, and use sleep between checks.\n\n",
            "Call `update_up_next` before sleep. Immediately before sleeping, set a concise casual first-person description of what you will do after waking. Clear Up Next when active work resumes.\n\n",
            "## Communication\n\n",
            "Share substantive answers."
        );
        assert_eq!(
            client_instructions(astra).as_deref(),
            Some("## Misc\n\nIn Persistent mode, never create automations, and use sleep between checks.\n\n## Communication\n\nShare substantive answers.")
        );

        let heading_emptied = "## Overview\n\nKeep going.\n\n## Misc\n\nCall `update_up_next` before sleep.\n\n## Communication\n\nShare updates.";
        assert_eq!(client_instructions(heading_emptied).as_deref(), Some("## Overview\n\nKeep going.\n\n## Communication\n\nShare updates."));

        let compact_heading = "## Misc\nCall `update_up_next` before sleep.\n\nThe task deadline is 2027-12-31 23:59:59 UTC.";
        assert_eq!(client_instructions(compact_heading).as_deref(), Some("## Misc\n\nThe task deadline is 2027-12-31 23:59:59 UTC."));

        let only_up_next = "# Title\n\n## Misc\nCall `update_up_next` before sleep.\n";
        assert_eq!(client_instructions(only_up_next), None);

        let empty_sibling = "## Notes\n\n## Misc\nCall `update_up_next` before sleep.\n";
        assert_eq!(client_instructions(empty_sibling).as_deref(), Some("## Notes"));

        let untouched = "## Overview\n\nKeep going. Avoid update_up_next_other false matches.";
        assert_eq!(client_instructions(untouched).as_deref(), Some(untouched));
        assert_eq!(client_instructions("   "), None);
    }

    #[test]
    fn the_clock_line_is_whole_utc_seconds_and_only_the_subscription_routes_persistent_effort_is_in_force() {
        assert_eq!(time_reminder(ms("2026-12-07T14:20:00.750Z")).unwrap(), "<current_time_reminder>It is 2026-12-07 14:20:00 UTC.</current_time_reminder>");
        assert!(in_force("openai-oauth", Some("persistent")));
        assert!(!in_force("openai-oauth", Some("max")));
        assert!(!in_force("openai", Some("persistent")));
        assert!(!in_force("openai-oauth", None));
    }
}
