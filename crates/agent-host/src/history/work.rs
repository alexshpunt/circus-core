//! Blocks of work: the calls and thoughts between two messages. The screen folds each block under one line, and a
//! long block also into parts with a line for each.

use std::{collections::HashSet, num::NonZeroUsize};

use jiff::{SignedDuration, Timestamp};

use super::item::{Item, Role};

/// The screen begins a new block after a pause as long as this.
const PAUSE: SignedDuration = SignedDuration::from_mins(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Extent {
    Block,
    /// Some calls in a row of a long block, with the thoughts before each of them.
    Part,
}

/// A finished block, or a finished part of one, without a line.
#[derive(Debug, PartialEq)]
pub struct Work {
    pub session: String,
    pub extent: Extent,
    /// The last message of the user before the block.
    pub request: Option<Item>,
    /// Never empty. The first one keeps the line.
    pub steps: Vec<Item>,
}

/// The first step can begin both a block and its first part.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WorkId(Extent, String);

impl Work {
    /// The key of the step that keeps the line.
    pub fn key(&self) -> &str {
        &self.steps[0].key
    }

    pub fn id(&self) -> WorkId {
        WorkId(self.extent, self.key().to_owned())
    }
}

/// What decides which work needs a line.
pub struct Rules<'a> {
    /// The last block of the conversation is finished too: no message comes after it.
    pub is_over: bool,
    /// A block with more calls has parts. They get their lines also while the agent works.
    pub part_size: NonZeroUsize,
    pub skipped: &'a HashSet<WorkId>,
}

/// Where the next look begins. Everything before it has its line.
#[derive(Clone, Debug, PartialEq)]
pub struct Next {
    /// The first step of a block.
    pub block: String,
    /// The last message of the user before this block.
    pub request: Option<String>,
    last_activity: Option<Timestamp>,
    /// The first step of the newest part with a line. While the block goes on, only what follows it is new.
    pub part: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct Look {
    pub work: Option<Work>,
    pub next: Option<Next>,
}

struct Block {
    request: Option<Item>,
    /// The end of what happened before the block.
    last_activity: Option<Timestamp>,
    steps: Vec<Item>,
    is_finished: bool,
}

impl Block {
    /// Finds the steps that need a line next: first the parts, then the block itself.
    fn without_line(&self, rules: &Rules) -> Option<(Extent, &[Item])> {
        let parts = parts_without_line(self, rules.part_size).into_iter().map(|steps| (Extent::Part, steps));
        let needs_line = self.is_finished && self.steps[0].line().is_none();
        let whole = needs_line.then_some((Extent::Block, &self.steps[..]));
        parts.chain(whole).find(|(extent, steps)| !rules.skipped.contains(&WorkId(*extent, steps[0].key.clone())))
    }

    fn work(&self, session: &str, rules: &Rules) -> Option<Work> {
        let (extent, steps) = self.without_line(rules)?;
        Some(Work { session: session.to_owned(), extent, request: self.request.clone(), steps: steps.to_vec() })
    }

    fn newest_told_part(&self) -> Option<String> {
        let (mut at, mut newest) = (0, None);
        while at < self.steps.len() {
            let length = told_part_length(&self.steps[at..]);
            if length.is_some() {
                newest = Some(at);
            }
            at += length.unwrap_or(1);
        }
        newest.map(|at| self.steps[at].key.clone())
    }
}

/// Finds the work that needs a line next, in the newest block that has some. `items` go to the end of the
/// conversation. They begin at the block of `from`, whose request is `request`.
pub fn look(session: &str, items: Vec<Item>, from: Option<&Next>, request: Option<Item>, rules: &Rules) -> Look {
    let blocks = blocks(items, request, from.and_then(|next| next.last_activity), rules.is_over);
    let work = blocks.iter().rev().find_map(|block| block.work(session, rules));
    // More steps can still join the last block, also if it has its line.
    let oldest = blocks.iter().find(|block| block.without_line(rules).is_some()).or(blocks.last());
    let next = oldest.map(|block| Next {
        block: block.steps[0].key.clone(),
        request: block.request.as_ref().map(|request| request.key.clone()),
        last_activity: block.last_activity,
        // With work left, an older block can need a line too.
        part: if work.is_none() { block.newest_told_part() } else { None },
    });
    Look { work, next }
}

/// Like [`look`], but `items` begin at the part of `from`. Returns nothing if the block ended, because then the block
/// needs a look from its beginning.
pub fn look_at_part(
    session: &str,
    items: Vec<Item>,
    from: &Next,
    request: Option<Item>,
    rules: &Rules,
) -> Option<Look> {
    let blocks = blocks(items, request, None, rules.is_over);
    let [block] = &blocks[..] else {
        return None;
    };
    if block.is_finished {
        return None;
    }
    let part = block.newest_told_part().or_else(|| from.part.clone());
    Some(Look { work: block.work(session, rules), next: Some(Next { part, ..from.clone() }) })
}

fn blocks(
    items: Vec<Item>,
    mut request: Option<Item>,
    mut last_activity: Option<Timestamp>,
    is_over: bool,
) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    // Whether the next step joins the last block.
    let mut is_open = false;
    for item in items {
        let role = item.role();
        if role == Role::Detail {
            continue;
        }
        let is_after_pause =
            item.time().zip(last_activity).is_some_and(|(start, last)| start.duration_since(last) >= PAUSE);
        let before = last_activity;
        last_activity = last_activity.max(item.end());
        match role {
            Role::Step => match blocks.last_mut().filter(|_| is_open && !is_after_pause) {
                Some(block) => block.steps.push(item),
                None => blocks.push(Block {
                    request: request.clone(),
                    last_activity: before,
                    steps: vec![item],
                    is_finished: true,
                }),
            },
            Role::Request => request = Some(item),
            Role::Reply | Role::Detail => {}
        }
        is_open = role == Role::Step;
    }
    if let Some(last) = blocks.last_mut().filter(|_| is_open) {
        last.is_finished = is_over;
    }
    blocks
}

/// The finished parts of a block that still need a line. A part with a line keeps its steps, also if the user
/// chooses another size.
fn parts_without_line(block: &Block, part_size: NonZeroUsize) -> Vec<&[Item]> {
    let steps = &block.steps[..];
    let calls = steps.iter().filter(|step| step.is_call()).count();
    if calls <= part_size.get() && steps.iter().all(|step| step.part_line().is_none()) {
        return Vec::new();
    }

    let mut parts = Vec::new();
    let (mut start, mut calls) = (0, 0);
    let mut at = 0;
    while at < steps.len() {
        if let Some(length) = told_part_length(&steps[at..]) {
            parts.push(&steps[start..at]);
            at += length;
            (start, calls) = (at, 0);
            continue;
        }
        calls += usize::from(steps[at].is_call());
        at += 1;
        if calls == part_size.get() {
            parts.push(&steps[start..at]);
            (start, calls) = (at, 0);
        }
    }
    // More steps can still join the rest.
    if block.is_finished {
        parts.push(&steps[start..]);
    }

    let has_ended = |part: &[Item]| part.iter().all(|step| !step.is_call() || step.has_ended());
    // One step is as short as its line.
    parts.retain(|part| part.len() > 1 && (block.is_finished || has_ended(part)));
    parts
}

/// The number of steps in the part with a line that begins here.
pub fn told_part_length(steps: &[Item]) -> Option<usize> {
    let (_, last) = steps.first()?.part_line()?;
    if let Some(at) = steps.iter().position(|step| step.id() == last) {
        return Some(at + 1);
    }
    // An agent can tell its last thought again with another ID.
    let next = steps.iter().skip(1).position(|step| step.part_line().is_some());
    Some(next.map_or(steps.len(), |at| at + 1))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{convert::meta::TIME, history::item::key_of};

    fn message(kind: &str, id: &str, time: &str) -> Item {
        let update = json!({
            "sessionUpdate": kind,
            "messageId": id,
            "content": [{ "type": "text", "text": id }],
            "_meta": { TIME: format!("2026-01-01T{time}Z") },
        });
        Item::new(key_of(&update).unwrap(), &update, None)
    }

    fn call(id: &str, time: &str) -> Item {
        let update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "status": "completed",
            "_meta": { TIME: format!("2026-01-01T{time}Z") },
        });
        Item::new(key_of(&update).unwrap(), &update, None)
    }

    fn next(items: &[Item], is_over: bool, skipped: &[(Extent, &str)]) -> Option<(Extent, String)> {
        let skipped = skipped.iter().map(|(extent, key)| WorkId(*extent, (*key).to_owned())).collect();
        let part_size = NonZeroUsize::new(2).unwrap();
        let rules = Rules { is_over, part_size, skipped: &skipped };
        let work = look("s", items.to_vec(), None, None, &rules).work?;
        let ids: Vec<_> = work.steps.iter().map(Item::id).collect();
        Some((work.extent, ids.join(" ")))
    }

    fn block(ids: &str) -> Option<(Extent, String)> {
        Some((Extent::Block, ids.to_owned()))
    }

    fn part(ids: &str) -> Option<(Extent, String)> {
        Some((Extent::Part, ids.to_owned()))
    }

    fn calls(count: usize) -> Vec<Item> {
        (1..=count).map(|n| call(&format!("c{n}"), &format!("10:00:0{n}"))).collect()
    }

    /// Gives lines until nothing needs one. Returns the steps of each.
    fn tell_all(items: &mut [Item], is_over: bool) -> Vec<Option<(Extent, String)>> {
        let mut told = Vec::new();
        while let Some((extent, ids)) = next(items, is_over, &[]) {
            let ends: Vec<_> = ids.split(' ').collect();
            let step = items.iter_mut().find(|item| item.id() == ends[0]).unwrap();
            match extent {
                Extent::Block => step.set_line("Done"),
                Extent::Part => step.set_part_line("Done", ends[ends.len() - 1]),
            };
            told.push(Some((extent, ids)));
        }
        told
    }

    #[test]
    fn block_ends_at_a_message_and_the_last_one_at_the_end_of_the_turn() {
        let items = [
            message("user_message", "u1", "10:00:00"),
            message("agent_thought", "t1", "10:00:01"),
            call("c1", "10:00:02"),
            message("agent_message", "a1", "10:00:03"),
            call("c2", "10:00:04"),
        ];
        assert_eq!(next(&items, false, &[]), block("t1 c1"));
        assert_eq!(next(&items, true, &[]), block("c2"));
        assert_eq!(next(&items, true, &[(Extent::Block, "toolCallId/c2")]), block("t1 c1"));
    }

    #[test]
    fn block_with_a_line_needs_no_other() {
        let mut step = call("c1", "10:00:00");
        step.set_line("Done");
        let items = [step, message("agent_message", "a1", "10:00:03")];
        assert_eq!(next(&items, true, &[]), None);
    }

    #[test]
    fn long_pause_ends_a_block() {
        let items = [call("c1", "10:00:00"), call("c2", "10:02:00")];
        assert_eq!(next(&items, false, &[]), block("c1"));
    }

    #[test]
    fn long_block_gets_a_line_for_each_part_and_then_its_own() {
        let mut items = [
            message("agent_thought", "t1", "10:00:00"),
            call("c1", "10:00:01"),
            call("c2", "10:00:02"),
            message("agent_thought", "t2", "10:00:03"),
            call("c3", "10:00:04"),
            call("c4", "10:00:05"),
            call("c5", "10:00:06"),
            message("agent_thought", "t3", "10:00:07"),
        ];
        let told = tell_all(&mut items, true);
        assert_eq!(told, [part("t1 c1 c2"), part("t2 c3 c4"), part("c5 t3"), block("t1 c1 c2 t2 c3 c4 c5 t3")]);
    }

    #[test]
    fn single_step_at_the_end_needs_no_part() {
        let mut items = calls(3);
        assert_eq!(tell_all(&mut items, true), [part("c1 c2"), block("c1 c2 c3")]);
    }

    #[test]
    fn part_gets_its_line_while_the_agent_works() {
        let mut items = calls(2);
        // The block can still end here, and then it needs no parts.
        assert_eq!(next(&items, false, &[]), None);
        items.push(call("c3", "10:00:03"));
        assert_eq!(tell_all(&mut items, false), [part("c1 c2")]);
        items.push(call("c4", "10:00:04"));
        assert_eq!(tell_all(&mut items, false), [part("c3 c4")]);
    }

    #[test]
    fn part_waits_for_its_calls() {
        let mut items = calls(3);
        items[0].update["status"] = "in_progress".into();
        assert_eq!(next(&items, false, &[]), None);
        assert_eq!(next(&items, true, &[]), part("c1 c2"));
    }

    #[test]
    fn part_with_a_line_keeps_its_steps_when_the_size_changes() {
        let mut items = calls(6);
        items[0].set_part_line("Done", "c3");
        assert_eq!(next(&items, false, &[]), part("c4 c5"));
    }

    #[test]
    fn part_that_lost_its_last_step_ends_before_the_next_one() {
        let mut items = calls(5);
        items[0].set_part_line("Done", "gone");
        items[2].set_part_line("Done", "gone too");
        assert_eq!(told_part_length(&items), Some(2));
        assert_eq!(told_part_length(&items[2..]), Some(3));
    }

    #[test]
    fn part_that_failed_does_not_stop_the_others() {
        let items = calls(4);
        let first = (Extent::Part, "toolCallId/c1");
        assert_eq!(next(&items, true, &[first]), part("c3 c4"));
        assert_eq!(next(&items, true, &[first, (Extent::Part, "toolCallId/c3")]), block("c1 c2 c3 c4"));
    }

    /// Looks as the host does, and tells from which step it read.
    fn look_from(items: &[Item], next: &Option<Next>, is_over: bool) -> (String, Look) {
        let skipped = HashSet::new();
        let rules = Rules { is_over, part_size: NonZeroUsize::new(2).unwrap(), skipped: &skipped };
        let since = |key: &str| items.iter().skip_while(|item| item.key != key).cloned().collect::<Vec<_>>();
        let Some(next) = next else {
            return ("all".to_owned(), look("s", items.to_vec(), None, None, &rules));
        };
        let request = next.request.as_ref().and_then(|key| items.iter().find(|item| item.key == *key).cloned());
        if let Some(part) = &next.part
            && let Some(look) = look_at_part("s", since(part), next, request.clone(), &rules)
        {
            return (part.clone(), look);
        }
        (next.block.clone(), look("s", since(&next.block), Some(next), request, &rules))
    }

    #[test]
    fn next_look_finds_the_same_work_as_a_look_at_everything() {
        let script = [
            message("user_message", "u1", "10:00:00"),
            call("c1", "10:00:01"),
            call("c2", "10:00:02"),
            call("c3", "10:00:03"),
            call("c4", "10:00:04"),
            call("c5", "10:00:05"),
            message("agent_message", "a1", "10:00:06"),
            call("d1", "10:00:07"),
            call("d2", "10:03:00"),
            message("user_message", "u2", "10:03:01"),
            message("agent_message", "a2", "10:03:02"),
            call("e1", "10:03:03"),
            call("e2", "10:03:04"),
            call("e3", "10:03:05"),
        ];
        let (mut items, mut next) = (Vec::new(), None);
        for (at, item) in script.iter().enumerate() {
            items.push(item.clone());
            let is_over = at + 1 == script.len();
            loop {
                let all = look_from(&items, &None, is_over).1.work;
                let (_, found) = look_from(&items, &next, is_over);
                assert_eq!(found.work, all, "after {}", item.id());
                next = found.next.or(next);
                let Some(work) = all else { break };
                let step = items.iter_mut().find(|item| item.key == work.key()).unwrap();
                match work.extent {
                    Extent::Block => step.set_line("Done"),
                    Extent::Part => step.set_part_line("Done", work.steps.last().unwrap().id()),
                };
            }
        }
    }

    #[test]
    fn next_look_leaves_out_what_has_its_line() {
        let mut items = vec![message("user_message", "u1", "10:00:00"), call("c1", "10:00:01")];
        items[1].set_line("Done");
        items.push(message("agent_message", "a1", "10:00:02"));
        items.extend((3..=7).map(|n| call(&format!("d{n}"), &format!("10:00:0{n}"))));
        let (_, found) = look_from(&items, &None, false);
        assert_eq!(found.next.as_ref().unwrap().block, "toolCallId/d3");
        assert_eq!(found.next.unwrap().request.as_deref(), Some("messageId/u1"));

        items[3].set_part_line("Done", "d4");
        items[5].set_part_line("Done", "d6");
        let next = look_from(&items, &None, false).1.next;
        assert_eq!(look_from(&items, &next, false).0, "toolCallId/d5");
        // The line of the whole block needs all of its steps.
        assert_eq!(look_from(&items, &next, true).0, "toolCallId/d3");
    }
}
