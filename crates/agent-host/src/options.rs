//! The options of a session, by the short names that an agent writes.

use serde_json::{Value, json};

/// The name of the option for the effort differs between the agents, its category does not.
const EFFORT: (&str, &str) = ("effort", "thought_level");

/// The ID of the option and its value for `session/set_config_option`. `name` is the ID or the category of the option,
/// `wanted` a value or a part that only one value has.
pub fn choose(options: &Value, name: &str, wanted: &str) -> Result<(String, Value), String> {
    let all = || options.as_array().into_iter().flatten();
    let category = if name == EFFORT.0 { EFFORT.1 } else { name };
    let option = all().find(|option| option["configId"] == name);
    let option = option.or_else(|| all().find(|option| option["category"] == category));
    let Some(option) = option else {
        let names: Vec<_> = all().filter_map(|option| option["configId"].as_str()).collect();
        return Err(format!("There is no option {name}. This agent has: {}", names.join(", ")));
    };
    let id = option["configId"].as_str().unwrap_or_default().to_owned();
    if option["type"] == "boolean" {
        let value: bool = wanted.parse().map_err(|_| format!("The option {name} takes true or false"))?;
        return Ok((id, json!(value)));
    }

    let values = values(&option["options"]);
    if values.contains(&wanted) {
        return Ok((id, json!(wanted)));
    }
    let part = wanted.to_lowercase();
    let similar: Vec<_> = values.iter().copied().filter(|value| value.to_lowercase().contains(&part)).collect();
    match similar[..] {
        [value] => Ok((id, json!(value))),
        [] => Err(format!("There is no {name} {wanted}. Choose one of: {}", values.join(", "))),
        _ => Err(format!("Several values of {name} have {wanted} in them: {}", similar.join(", "))),
    }
}

/// Whether the agent has this option with another value now and takes this one. The user can have a value from an older
/// version of the agent, or a mode that is not in every folder.
pub fn can_change(options: &Value, id: &str, wanted: &Value) -> bool {
    let option = options.as_array().into_iter().flatten().find(|option| option["configId"] == id);
    option.is_some_and(|option| {
        let takes = match wanted {
            Value::Bool(_) => option["type"] == "boolean",
            Value::String(wanted) => values(&option["options"]).contains(&wanted.as_str()),
            _ => false,
        };
        takes && option["currentValue"] != *wanted
    })
}

/// The values of a list, also the ones in its groups.
pub fn values(options: &Value) -> Vec<&str> {
    let options = options.as_array().into_iter().flatten();
    options
        .flat_map(|option| match option["value"].as_str() {
            Some(value) => vec![value],
            None => values(&option["options"]),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_value_that_the_agent_takes_changes_an_option() {
        let options = json!([
            { "configId": "mode", "type": "select", "currentValue": "ask", "options": [{ "value": "ask" }, { "value": "plan" }] },
            { "configId": "compact", "type": "boolean", "currentValue": true },
        ]);
        let can_change = |id, wanted| can_change(&options, id, &wanted);
        assert!(can_change("mode", json!("plan")));
        assert!(can_change("compact", json!(false)));

        assert!(!can_change("mode", json!("ask")), "it has this value already");
        assert!(!can_change("mode", json!("gone")));
        assert!(!can_change("mode", json!(true)));
        assert!(!can_change("compact", json!("false")));
        assert!(!can_change("speed", json!("fast")));
    }

    #[test]
    fn short_names_choose_only_one_value() {
        let options = json!([
            {
                "configId": "model",
                "category": "model",
                "options": [
                    { "value": "default" },
                    { "groupId": "a", "options": [{ "value": "a/opus-5" }, { "value": "a/opus-5-1m" }, { "value": "a/Haiku" }] },
                ],
            },
            { "configId": "reasoning", "category": "thought_level", "options": [{ "value": "low" }, { "value": "high" }] },
            { "configId": "compact", "type": "boolean" },
        ]);
        let choose = |name, wanted| choose(&options, name, wanted);
        assert_eq!(choose("model", "haiku"), Ok(("model".to_owned(), json!("a/Haiku"))));
        assert_eq!(choose("model", "a/opus-5"), Ok(("model".to_owned(), json!("a/opus-5"))), "a whole value wins");
        assert_eq!(choose("effort", "high"), Ok(("reasoning".to_owned(), json!("high"))));
        assert_eq!(choose("compact", "true"), Ok(("compact".to_owned(), json!(true))));

        assert_eq!(
            choose("model", "opus").unwrap_err(),
            "Several values of model have opus in them: a/opus-5, a/opus-5-1m"
        );
        assert_eq!(choose("effort", "max").unwrap_err(), "There is no effort max. Choose one of: low, high");
        assert!(choose("speed", "fast").unwrap_err().ends_with("This agent has: model, reasoning, compact"));
    }
}
