//! What the model reads about a block of work: enough for one line, and never the whole output.

use serde_json::Value;

use crate::history::{Item, Work, told_part_length};

/// About 4,000 tokens, also for hours of work.
const MAX_CHARACTERS: usize = 16_000;
const MAX_STEP: usize = 1_000;
/// Of a step in a long block: enough for its name and its target.
const MIN_STEP: usize = 80;

/// What stands in one row of the material.
enum Row<'a> {
    Step(&'a Item),
    /// The line of a part tells more than a short piece of each step in it.
    Part(&'a str),
}

pub fn material(work: &Work) -> String {
    let rows = rows(&work.steps);
    let limit = (MAX_CHARACTERS / rows.len()).clamp(MIN_STEP, MAX_STEP);
    let request = work.request.as_ref().map(|request| {
        let text = shorten(&request.text(), MAX_STEP);
        format!("<request>\n{text}\n</request>\n\n")
    });
    let steps: Vec<_> = rows
        .into_iter()
        .map(|row| match row {
            Row::Step(step) => tell(step, limit),
            Row::Part(line) => format!("- Several steps: {}", shorten(line, limit)),
        })
        .collect();
    let steps = shorten(&steps.join("\n"), MAX_CHARACTERS);
    format!("{}<steps>\n{steps}\n</steps>\n", request.unwrap_or_default())
}

fn rows(mut steps: &[Item]) -> Vec<Row<'_>> {
    let mut rows = Vec::new();
    while let Some(step) = steps.first() {
        let part = step.part_line().zip(told_part_length(steps));
        let length = part.map_or(1, |(_, length)| length);
        rows.push(part.map_or(Row::Step(step), |((line, _), _)| Row::Part(line)));
        steps = &steps[length..];
    }
    rows
}

fn tell(step: &Item, limit: usize) -> String {
    let update = &step.update;
    if update["toolCallId"].is_null() {
        return format!("- Thought: {}", shorten(&step.text(), limit));
    }
    let title = update["title"].as_str().unwrap_or("Call");
    let status = update["status"].as_str().unwrap_or_default();
    let input = match &update["rawInput"] {
        Value::Null => String::new(),
        input => input.to_string(),
    };
    let half = limit / 2;
    let told = format!("- {title} ({status}): {}", shorten(&input, half));
    match step.text().trim() {
        "" => told,
        output => format!("{told}\n  Result: {}", shorten(output, half)),
    }
}

/// Keeps the start and the end, because the end of an output tells how it went.
fn shorten(text: &str, limit: usize) -> String {
    let characters: Vec<char> = text.trim().chars().collect();
    if characters.len() <= limit {
        return characters.into_iter().collect();
    }
    let half = limit / 2;
    let start: String = characters[..half].iter().collect();
    let end: String = characters[characters.len() - half..].iter().collect();
    format!("{start} … {end}")
}
