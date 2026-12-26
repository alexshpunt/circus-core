//! The first choice of a model for the lines, from the options of a session.

use std::cmp::Reverse;

use serde_json::Value;

/// The small models of the providers. Without one of them the user has to choose: another model can be expensive.
const SMALL: [&str; 2] = ["haiku", "luna"];
/// A longer number in a name is a date.
const MAX_VERSION_PART: u32 = 999;

/// The newest small model of the provider that the session uses.
pub fn small_model(options: &Value) -> Option<String> {
    let option = options
        .as_array()?
        .iter()
        .find(|option| option["category"] == "model")?;
    let provider = provider_of(option["currentValue"].as_str().unwrap_or_default());
    values(&option["options"])
        .into_iter()
        .filter(|model| provider_of(model) == provider)
        .filter(|model| SMALL.iter().any(|name| model.contains(name)))
        .max_by_key(|model| (version_of(model), Reverse(model.len())))
        .map(str::to_owned)
}

fn values(options: &Value) -> Vec<&str> {
    let options = options.as_array().into_iter().flatten();
    options
        .flat_map(|option| match option["value"].as_str() {
            Some(value) => vec![value],
            None => values(&option["options"]),
        })
        .collect()
}

fn provider_of(model: &str) -> Option<&str> {
    Some(model.split_once('/')?.0)
}

fn version_of(model: &str) -> Vec<u32> {
    model
        .split(|character: char| !character.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .filter(|part| *part <= MAX_VERSION_PART)
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn newest_small_model_of_the_same_provider_is_first() {
        let model = |value: &str| json!({ "value": value, "name": value });
        let options = json!([{
            "category": "model",
            "currentValue": "openai/gpt-6-sol",
            "options": [
                { "groupId": "anthropic", "options": [model("anthropic/claude-haiku-5-5")] },
                { "groupId": "openai", "options": [
                    model("openai/gpt-5.6-luna"),
                    model("openai/gpt-6-luna"),
                    model("openai/gpt-6-luna-healthcare"),
                    model("openai/gpt-6-sol"),
                ] },
            ],
        }]);
        assert_eq!(small_model(&options).as_deref(), Some("openai/gpt-6-luna"));
    }

    #[test]
    fn agent_without_a_small_model_gets_none() {
        let options = json!([{
            "category": "model",
            "currentValue": "big",
            "options": [{ "value": "big", "name": "Big" }],
        }]);
        assert_eq!(small_model(&options), None);
    }
}
