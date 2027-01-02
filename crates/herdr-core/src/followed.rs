//! A followed child: an agent that works for its parent, the owner. The owner hears of every stop, but a stop starts
//! a turn of the owner only when it needs the owner. The other children keep the rules of [`crate::notes`].

use crate::api::AgentsChat;
use crate::terminals::Terminal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// How long an owner can leave a stopped child alone before it gets its one reminder.
pub fn remind_after() -> Duration {
    crate::input::env_ms("HC_REMIND_MS", 5 * 60 * 1000)
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, Default, PartialEq)]
pub struct Following {
    /// What the program told about its last stop; null for one that tells nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<Stop>,
    /// A person talks with it, so its stops are for that person until they give it back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub with_user: bool,
    /// When the owner got the last stop; null while it does not know of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told_ms: Option<u64>,
    /// The owner left the last stop alone for too long.
    #[serde(default, skip_serializing_if = "Reminder::is_none")]
    pub reminder: Reminder,
    /// The program itself told that its background work starts its next turn. The core cannot see that work.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own_work: bool,
    /// It waits for its own work for so long that the owner has to know.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waits_long: bool,
    /// The chat of an owner on another computer, which only that computer knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_chat: Option<AgentsChat>,
    /// Since when nothing can start its next turn, although it waits for its own work.
    #[serde(skip)]
    pub(crate) lost_ms: Option<u64>,
}

/// What can start the next turn of a child that waits for its own work, the surest last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Caller {
    Nobody,
    /// Something that can run for ever, such as a server, or wait for ever, such as an agent that asks a person.
    Program,
    /// A helper that works, or news that the child gets as soon as it can.
    Helper,
}

/// What the owner has to hear of a child that waits for its own work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Overdue {
    /// Its work ended, and it did not start again.
    Lost,
    /// Its work can take for ever.
    Long,
}

/// The one reminder about a stop.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Reminder {
    #[default]
    None,
    Due,
    Sent,
}

impl Reminder {
    fn is_none(&self) -> bool {
        *self == Self::None
    }
}

/// What only the program itself knows about a stop.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, Default, PartialEq)]
pub struct Stop {
    /// The last answer of the agent.
    #[serde(default)]
    pub answer: String,
    #[serde(default)]
    pub waits_for: WaitsFor,
}

/// What starts the next turn of the agent.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WaitsFor {
    /// Only a new message.
    Nothing,
    /// The end of its background work.
    OwnWork,
    /// The answer of a person to a form.
    User,
    #[default]
    Unknown,
}

/// Why a child stopped, in the order in which the reasons count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Exited,
    WakeFailed,
    WithUser,
    WaitsForUser,
    Failed,
    ReportedDone,
    AsksOwner,
    WaitsForOwnWork,
    WaitsLong,
    Finished,
}

impl Reason {
    /// Whether the owner has to act now. It hears of the other reasons with its next message.
    pub fn wakes_owner(self) -> bool {
        !matches!(self, Self::WithUser | Self::WaitsForUser | Self::WaitsForOwnWork)
    }

    /// What the note says after the name of the child.
    pub fn text(self) -> &'static str {
        match self {
            Self::Exited => "exited",
            Self::WakeFailed => "did not wake up",
            Self::WithUser => "stopped, a person talks with it",
            Self::WaitsForUser => "waits for the answer of a person",
            Self::Failed => "failed",
            Self::ReportedDone => "is done",
            Self::AsksOwner => "asks you",
            Self::WaitsForOwnWork => "waits for its own work",
            Self::WaitsLong => "has waited for its own work for a long time",
            Self::Finished => "finished its turn",
        }
    }
}

/// Why the followed child does not work now. Nothing for a child that works, sleeps or is not followed.
pub fn reason(child: &Terminal) -> Option<Reason> {
    let following = child.following.as_ref()?;
    if child.state == "finished" {
        return Some(Reason::Exited);
    }
    if child.wake_error.is_some() {
        return Some(Reason::WakeFailed);
    }
    if !child.is_live() {
        return None;
    }
    let state = crate::status::state(child)?;
    if state == "working" {
        return None;
    }
    if following.with_user {
        return Some(Reason::WithUser);
    }
    if state == "blocked" {
        return Some(Reason::WaitsForUser);
    }
    if state == "error" {
        return Some(Reason::Failed);
    }
    let Some(stop) = &following.stop else {
        return Some(Reason::Finished);
    };
    // A child that is done can still have something pending, such as a forgotten watcher.
    if reports_done(&stop.answer) {
        return Some(Reason::ReportedDone);
    }
    if asks(&stop.answer) {
        return Some(Reason::AsksOwner);
    }
    Some(match stop.waits_for {
        WaitsFor::User => Reason::WaitsForUser,
        // The form is for a person, and only the owner can take care that somebody answers it.
        WaitsFor::OwnWork if has_form(&stop.answer) => Reason::Finished,
        WaitsFor::OwnWork if following.waits_long => Reason::WaitsLong,
        WaitsFor::OwnWork => Reason::WaitsForOwnWork,
        WaitsFor::Nothing | WaitsFor::Unknown => Reason::Finished,
    })
}

/// Whether the owner knows about this stop, which needs it, and did nothing for too long.
pub fn is_forgotten(child: &Terminal, now_ms: u64, limit: Duration) -> bool {
    let Some(Following { told_ms: Some(told_ms), reminder: Reminder::None, .. }) = child.following else {
        return false;
    };
    let is_told = child.noted >= child.news && child.seen < child.news;
    let needs_owner = reason(child)
        .is_some_and(|reason| !matches!(reason, Reason::Exited | Reason::WaitsLong) && reason.wakes_owner());
    // Not since the stop itself: an owner can get the news late, for example after a person gave the child back.
    is_told && needs_owner && Duration::from_millis(now_ms.saturating_sub(told_ms)) >= limit
}

/// Whether the owner has to hear now of a child that waits for its own work. It keeps in the child since when nothing
/// can start its next turn.
pub(crate) fn overdue(child: &mut Terminal, caller: Caller, now_ms: u64, limit: Duration) -> Option<Overdue> {
    let is_over = |since: u64, limit: Duration| Duration::from_millis(now_ms.saturating_sub(since)) >= limit;
    let waits = matches!(reason(child), Some(Reason::WaitsForOwnWork | Reason::WaitsLong));
    let stopped_ms = child.status_ms;
    let following = child.following.as_mut()?;
    if !waits || caller != Caller::Nobody {
        following.lost_ms = None;
    }
    if !waits {
        return None;
    }
    match caller {
        // The news of the work is a message, and the child needs a moment to start on it.
        Caller::Nobody => is_over(*following.lost_ms.get_or_insert(now_ms), limit / 10).then_some(Overdue::Lost),
        Caller::Program if following.waits_long => None,
        Caller::Program => is_over(stopped_ms.unwrap_or(now_ms), limit * 6).then_some(Overdue::Long),
        Caller::Helper => None,
    }
}

/// The answer as a note can hold it: no control characters, and only the beginning of a long one.
pub fn shown_answer(answer: &str) -> Vec<String> {
    const LIMIT: usize = 4000;
    let is_text = |c: &char| !c.is_control() || matches!(c, '\n' | '\t');
    let mut shown: String = answer.trim().chars().filter(is_text).take(LIMIT).collect();
    if answer.trim().chars().filter(is_text).count() > LIMIT {
        shown.push_str("\n[cut]");
    }
    shown.lines().map(String::from).collect()
}

/// Whether a line opens with `Status: done`, as a final report does, also in a list, a quote or a heading.
fn reports_done(answer: &str) -> bool {
    answer.lines().any(|line| {
        let plain: String = line.chars().filter(|c| !matches!(c, '*' | '_' | '`')).collect();
        let line = plain.trim_start_matches(|c: char| c.is_whitespace() || "-#>".contains(c)).to_lowercase();
        let Some((name, value)) = line.split_once(':') else { return false };
        let value = value.trim_start();
        name.trim_end() == "status"
            && value.strip_prefix("done").is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric()))
    })
}

/// Whether a sentence outside code and links ends with a question mark.
fn asks(answer: &str) -> bool {
    let mut in_block = false;
    answer.lines().any(|line| {
        if line.trim_start().starts_with("```") {
            in_block = !in_block;
            return false;
        }
        !in_block && without_code(line).split_whitespace().any(ends_question)
    })
}

/// Whether the answer has a form for a person, which Circus shows in place of a `question` block.
fn has_form(answer: &str) -> bool {
    answer.lines().any(|line| {
        let name = line.trim_start().strip_prefix("```").map(|rest| rest.trim_start_matches('`'));
        name.and_then(|name| name.split_whitespace().next()) == Some("question")
    })
}

/// The line without its `code`. A single backtick opens no code.
fn without_code(line: &str) -> String {
    let mut prose = String::new();
    let mut rest = line;
    while let Some((before, after)) = rest.split_once('`') {
        prose.push_str(before);
        match after.split_once('`') {
            Some((_, next)) => rest = next,
            None => rest = after,
        }
    }
    prose + rest
}

fn ends_question(word: &str) -> bool {
    let bare = word.trim_end_matches([')', ']', '"', '\'', '»', '*', '_', '”']);
    !bare.contains("://") && bare.ends_with(['?', '？'])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminals::{NewTerminal, Registry};

    fn child(state: &str, answer: &str, waits_for: WaitsFor) -> Terminal {
        let mut registry = Registry::default();
        let id = registry.create(NewTerminal { argv: vec!["x".into()], ..Default::default() }, 0).unwrap();
        let mut child = registry.terminals.remove(&id).unwrap();
        child.status = Some(crate::status::Status {
            state: state.into(),
            kind: None,
            progress: None,
            app: String::new(),
            title: String::new(),
            msg: String::new(),
        });
        let stop = Some(Stop { answer: answer.into(), waits_for });
        child.following = Some(Following { stop, ..Default::default() });
        child
    }

    #[test]
    fn a_stop_wakes_the_owner_only_when_it_needs_the_owner() {
        let cases = [
            ("idle", "All tests pass.", WaitsFor::Nothing, Reason::Finished, true),
            ("idle", "All tests pass.", WaitsFor::Unknown, Reason::Finished, true),
            ("idle", "The build runs.", WaitsFor::OwnWork, Reason::WaitsForOwnWork, false),
            ("idle", "```question\nWhich one?\n```", WaitsFor::OwnWork, Reason::Finished, true),
            ("idle", "Which branch?", WaitsFor::OwnWork, Reason::AsksOwner, true),
            ("idle", "Status: done", WaitsFor::OwnWork, Reason::ReportedDone, true),
            ("idle", "I sent the form.", WaitsFor::User, Reason::WaitsForUser, false),
            ("blocked", "", WaitsFor::Unknown, Reason::WaitsForUser, false),
            ("error", "", WaitsFor::Unknown, Reason::Failed, true),
        ];
        for (state, answer, waits_for, expected, wakes) in cases {
            let found = reason(&child(state, answer, waits_for));
            assert_eq!(found, Some(expected), "{state}, {answer}, {waits_for:?}");
            assert_eq!(expected.wakes_owner(), wakes, "{expected:?}");
        }
    }

    #[test]
    fn a_child_that_works_or_that_nobody_follows_has_no_reason() {
        assert_eq!(reason(&child("working", "Which branch?", WaitsFor::Nothing)), None);
        let mut free = child("idle", "Which branch?", WaitsFor::Nothing);
        free.following = None;
        assert_eq!(reason(&free), None);
    }

    #[test]
    fn a_talk_with_a_person_hides_everything_but_the_end() {
        let mut busy = child("error", "Which branch?", WaitsFor::Nothing);
        busy.following.as_mut().unwrap().with_user = true;
        assert_eq!(reason(&busy), Some(Reason::WithUser));
        busy.wake_error = Some("no program".into());
        assert_eq!(reason(&busy), Some(Reason::WakeFailed));
        busy.state = "finished".into();
        assert_eq!(reason(&busy), Some(Reason::Exited));
    }

    #[test]
    fn an_agent_that_tells_nothing_wakes_the_owner() {
        let mut silent = child("done", "", WaitsFor::Unknown);
        silent.following = Some(Following::default());
        assert_eq!(reason(&silent), Some(Reason::Finished));
    }

    #[test]
    fn an_owner_that_does_nothing_is_reminded_once() {
        let mut stopped = child("idle", "Which branch?", WaitsFor::Nothing);
        (stopped.news, stopped.noted, stopped.status_ms) = (1, 1, Some(1));
        stopped.following.as_mut().unwrap().told_ms = Some(1000);
        let limit = Duration::from_millis(500);
        let later = 1500;
        assert!(is_forgotten(&stopped, later, limit));
        assert!(!is_forgotten(&stopped, later - 1, limit));

        stopped.seen = 1;
        assert!(!is_forgotten(&stopped, later, limit), "the owner looked at it");
        stopped.seen = 0;
        stopped.following.as_mut().unwrap().reminder = Reminder::Sent;
        assert!(!is_forgotten(&stopped, later, limit), "it was reminded");

        let mut waits = child("idle", "The build runs.", WaitsFor::OwnWork);
        (waits.news, waits.noted) = (1, 1);
        waits.following.as_mut().unwrap().told_ms = Some(1000);
        assert!(!is_forgotten(&waits, later, limit), "nobody has to act");
    }

    #[test]
    fn an_owner_hears_of_a_child_whose_work_is_over_or_takes_too_long() {
        let limit = Duration::from_millis(1000);
        let mut waits = child("idle", "The build runs.", WaitsFor::OwnWork);
        waits.status_ms = Some(1000);

        assert_eq!(overdue(&mut waits, Caller::Helper, 9000, limit), None, "a helper has its own end");
        assert_eq!(overdue(&mut waits, Caller::Program, 6999, limit), None);
        assert_eq!(overdue(&mut waits, Caller::Program, 7000, limit), Some(Overdue::Long));
        waits.following.as_mut().unwrap().waits_long = true;
        assert_eq!(reason(&waits), Some(Reason::WaitsLong));
        assert_eq!(overdue(&mut waits, Caller::Program, 9000, limit), None, "once");

        assert_eq!(overdue(&mut waits, Caller::Nobody, 9000, limit), None, "the news can be on its way");
        assert_eq!(overdue(&mut waits, Caller::Program, 9050, limit), None);
        assert_eq!(overdue(&mut waits, Caller::Nobody, 9100, limit), None, "it counts from the last end");
        assert_eq!(overdue(&mut waits, Caller::Nobody, 9200, limit), Some(Overdue::Lost));

        let mut finished = child("idle", "All tests pass.", WaitsFor::Nothing);
        finished.status_ms = Some(1000);
        assert_eq!(overdue(&mut finished, Caller::Nobody, 9000, limit), None);
    }

    #[test]
    fn a_long_answer_shows_its_beginning() {
        assert_eq!(shown_answer(" a\x1b[201~\n\nb\n"), ["a[201~", "", "b"]);
        let long = shown_answer(&"x".repeat(5000));
        assert_eq!((long[0].len(), long[1].as_str()), (4000, "[cut]"));
    }

    #[test]
    fn a_question_is_a_sentence_and_not_code_or_a_link() {
        for text in ["Which one?", "**Really?** I wait.", "(is it so?)", "Какую ветку?", "どれ？", "a `b` c?"]
        {
            assert!(asks(text), "{text}");
        }
        for text in ["Done.", "See https://example.com/?", "Run `a ?` now", "```\nwhat?\n```", "a?b"] {
            assert!(!asks(text), "{text}");
        }
    }

    #[test]
    fn a_final_report_has_its_status_at_the_start_of_a_line() {
        for text in ["Status: done", "All good.\n- **Status:** done.", "## status : Done, 3 files", "> Status: done"] {
            assert!(reports_done(text), "{text}");
        }
        for text in ["The status: done", "Status: donee", "Status: waiting", "done"] {
            assert!(!reports_done(text), "{text}");
        }
    }
}
