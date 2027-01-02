//! What an agent gets after a compaction. The summary of its conversation can lack the state of the work.

use anyhow::Result;

use super::{Own, Reader, StepState, Tasks};
use crate::list::{Caller, Chat};

/// Long enough for almost every text of a task, and short beside a compacted context.
const TEXT_LIMIT: usize = 6000;
const STEP_LIMIT: usize = 30;

impl Tasks {
    /// The task and the open steps of this chat. Nothing if it has neither.
    pub fn after_compaction(&self, chat: Chat) -> Result<Option<String>> {
        self.again(&self.reader(Caller::Agent(chat))?)
    }

    pub fn again(&self, reader: &Reader) -> Result<Option<String>> {
        Ok(describe(&self.own(reader)?))
    }
}

fn describe(own: &Own) -> Option<String> {
    let mut parts = Vec::new();
    let mut is_cut = false;
    if let Some(task) = &own.task {
        if !task.is_yours {
            parts.push("The agent that you work for has this task:".to_owned());
        }
        parts.push(format!("{} {}", task.brief.number, task.brief.title));
        for (name, text) in [("Description", &task.description), ("State", &task.state)] {
            if text.is_empty() {
                continue;
            }
            let short = shorten(text);
            is_cut |= short.len() < text.len();
            parts.push(format!("## {name}\n{short}"));
        }
        is_cut |= add_steps(&mut parts, "## Open steps", task.todo.iter());
    }
    is_cut |= add_steps(&mut parts, "## Your open steps", own.todo.iter());
    if parts.is_empty() {
        return None;
    }
    if own.task.is_some() {
        let rest = if is_cut { "This is shortened. " } else { "" };
        parts.push(format!("{rest}`circus tasks show` shows the whole task, also its findings and its log."));
    } else if is_cut {
        parts.push("This is shortened. `circus todo` shows all steps.".to_owned());
    }
    Some(parts.join("\n\n"))
}

/// Returns whether some of the open steps are not there.
fn add_steps<'a>(parts: &mut Vec<String>, title: &str, steps: impl Iterator<Item = &'a super::steps::Step>) -> bool {
    let open: Vec<_> = steps.filter(|step| step.state != StepState::Done).collect();
    if open.is_empty() {
        return false;
    }
    let lines = open.iter().take(STEP_LIMIT).map(|step| {
        let now = if step.state == StepState::Now { " (you work on it)" } else { "" };
        format!("{}. {}{now}", step.number, step.text)
    });
    parts.push(format!("{title}\n{}", lines.collect::<Vec<_>>().join("\n")));
    open.len() > STEP_LIMIT
}

/// Ends at a line, if one ends late enough.
fn shorten(text: &str) -> String {
    let Some((end, _)) = text.char_indices().nth(TEXT_LIMIT) else {
        return text.to_owned();
    };
    let start = &text[..end];
    let whole = start.rfind('\n').filter(|at| *at > end / 2).map_or(start, |at| &start[..at]);
    format!("{}\n…", whole.trim_end())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::tasks::{
        Priority, Status,
        read::{Brief, Full},
        steps::Step,
    };

    fn step(number: usize, state: StepState) -> Step {
        Step { number, text: format!("Step {number}"), state }
    }

    fn own(task: Option<Full>, todo: Vec<Step>) -> Own {
        Own { task, is_helper: false, todo, former: None }
    }

    fn task(description: &str, todo: Vec<Step>) -> Full {
        let brief = Brief {
            id: String::new(),
            number: "DEV-14".to_owned(),
            title: "Charge once".to_owned(),
            status: Status::Working,
            priority: Priority::High,
            reason: String::new(),
            milestone: String::new(),
            milestone_id: None,
            milestone_from: None,
            parent: None,
            parts: None,
            labels: Vec::new(),
            project: None,
            project_id: None,
            shared_in: None,
            chat: None,
            changed: String::new(),
            steps: (1, 3),
            linear: None,
            waits_for: Vec::new(),
        };
        Full {
            brief,
            is_yours: true,
            description: description.to_owned(),
            state: "The key is sent".to_owned(),
            findings: "The card of the provider never times out".to_owned(),
            deviations: String::new(),
            verification: String::new(),
            version: 1,
            todo,
            children: Vec::new(),
            blocks: Vec::new(),
            blocked_by: Vec::new(),
            related: Vec::new(),
            log: Vec::new(),
            created: String::new(),
            ended: None,
            ended_by: None,
            spent: None,
        }
    }

    #[test]
    fn an_agent_gets_its_task_with_the_open_steps() {
        let todo = vec![step(1, StepState::Done), step(2, StepState::Now), step(3, StepState::Next)];
        let expected = "DEV-14 Charge once\n\n## Description\nNever twice\n\n## State\nThe key is sent\n\n\
            ## Open steps\n2. Step 2 (you work on it)\n3. Step 3\n\n\
            `circus tasks show` shows the whole task, also its findings and its log.";
        assert_eq!(describe(&own(Some(task("Never twice", todo)), Vec::new())).unwrap(), expected);
    }

    #[test]
    fn a_chat_without_a_task_gets_only_its_open_steps() {
        let todo = vec![step(1, StepState::Done), step(2, StepState::Next)];
        assert_eq!(describe(&own(None, todo)).unwrap(), "## Your open steps\n2. Step 2");
        assert_eq!(describe(&own(None, vec![step(1, StepState::Done)])), None);
    }

    #[test]
    fn a_long_task_is_shortened_and_names_the_command_for_the_rest() {
        let long = "Ein größerer Satz.\n".repeat(1000);
        let todo = (1..=STEP_LIMIT + 1).map(|number| step(number, StepState::Next)).collect();
        let text = describe(&own(Some(task(&long, todo)), Vec::new())).unwrap();
        assert!(text.chars().count() < TEXT_LIMIT + 1000, "{}", text.chars().count());
        assert!(text.contains("größerer Satz.\n…\n\n## State\nThe key is sent"), "{text}");
        assert!(text.contains("30. Step 30") && !text.contains("31. Step 31"), "{text}");
        assert!(
            text.ends_with(
                "This is shortened. `circus tasks show` shows the whole task, also its findings and its log."
            )
        );
        assert_eq!(json!(shorten("short")), "short");
    }
}
