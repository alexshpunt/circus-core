//! The settings and commands of a Pi session as ACP v2 config options and available commands.

use serde_json::{Map, Value, json};

use crate::convert::meta::{self, SOURCE, add_meta};

const MODEL: &str = "model";
const THINKING: &str = "thinking";
const STEERING: &str = "steering_mode";
const FOLLOW_UP: &str = "follow_up_mode";
const AUTO_COMPACTION: &str = "auto_compaction";
/// The host uses the commands of its bridge itself.
const BRIDGE_COMMANDS: &str = "circus-";

/// What Pi told about its settings.
#[derive(Clone, Default)]
pub struct Config {
    /// The answer to `get_state`.
    pub state: Value,
    pub models: Vec<Value>,
    pub thinking_levels: Vec<Value>,
}

impl Config {
    pub fn options(&self) -> Vec<Value> {
        let state = &self.state;
        let mut options = Vec::new();

        if let Some(model) = state["model"].as_object() {
            let current = format!(
                "{}/{}",
                model["provider"].as_str().unwrap_or_default(),
                model["id"].as_str().unwrap_or_default()
            );
            options.push(json!({
                "configId": MODEL,
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": current,
                "options": self.model_groups(),
            }));
        }
        options.push(json!({
            "configId": THINKING,
            "name": "Thinking",
            "category": "thought_level",
            "type": "select",
            "currentValue": state["thinkingLevel"],
            "options": self.thinking_levels.iter().map(plain_option).collect::<Vec<_>>(),
        }));
        for (id, name, current) in [
            (STEERING, "Steering messages", &state["steeringMode"]),
            (FOLLOW_UP, "Follow-up messages", &state["followUpMode"]),
        ] {
            options.push(json!({
                "configId": id,
                "name": name,
                "type": "select",
                "currentValue": current,
                "options": [
                    { "value": "all", "name": "All at once" },
                    { "value": "one-at-a-time", "name": "One at a time" },
                ],
            }));
        }
        options.push(json!({
            "configId": AUTO_COMPACTION,
            "name": "Compact automatically",
            "type": "boolean",
            "currentValue": state["autoCompactionEnabled"],
        }));
        options
    }

    fn model_groups(&self) -> Vec<Value> {
        let mut groups: Vec<Value> = Vec::new();
        for model in &self.models {
            let provider = &model["provider"];
            let id = |part: &Value| part.as_str().unwrap_or_default().to_owned();
            let mut option = json!({
                "value": format!("{}/{}", id(provider), id(&model["id"])),
                "name": model["name"].as_str().unwrap_or_else(|| model["id"].as_str().unwrap_or_default()),
            });
            add_meta(&mut option, meta::MODEL, &model_facts(model));
            match groups
                .iter_mut()
                .find(|group| group["groupId"] == *provider)
                .and_then(|group| group["options"].as_array_mut())
            {
                Some(options) => options.push(option),
                None => groups.push(json!({ "groupId": provider, "name": provider, "options": [option] })),
            }
        }
        groups
    }
}

/// What Pi tells about a model, or null.
fn model_facts(model: &Value) -> Value {
    let mut facts = Map::new();
    if let Some(size) = model["contextWindow"].as_u64().filter(|size| *size > 0) {
        facts.insert("size".into(), size.into());
    }
    let price = |side: &str| model["cost"][side].as_f64().filter(|price| *price >= 0.0);
    if let (Some(input), Some(output)) = (price("input"), price("output"))
        // Pi writes zeros for a model whose price it does not know.
        && input + output > 0.0
    {
        facts.insert("input".into(), input.into());
        facts.insert("output".into(), output.into());
    }
    if let Some(kinds) = model["input"].as_array() {
        facts.insert("images".into(), kinds.iter().any(|kind| kind == "image").into());
    }
    if facts.is_empty() { Value::Null } else { facts.into() }
}

/// The Pi command that sets one option, from the fields of `session/set_config_option`.
pub fn set_command(option: &Value) -> Result<Value, String> {
    let id = option["configId"].as_str().unwrap_or_default();
    let value = &option["value"];
    let text = || value.as_str().ok_or_else(|| format!("The option {id} takes an ID"));
    match id {
        MODEL => {
            let (provider, model) = text()?.split_once('/').ok_or("A model has the form provider/id")?;
            Ok(json!({ "type": "set_model", "provider": provider, "modelId": model }))
        }
        THINKING => Ok(json!({ "type": "set_thinking_level", "level": text()? })),
        STEERING => Ok(json!({ "type": "set_steering_mode", "mode": text()? })),
        FOLLOW_UP => Ok(json!({ "type": "set_follow_up_mode", "mode": text()? })),
        AUTO_COMPACTION => {
            let enabled = value.as_bool().ok_or_else(|| format!("The option {id} takes a boolean"))?;
            Ok(json!({ "type": "set_auto_compaction", "enabled": enabled }))
        }
        _ => Err(format!("Pi has no option {id}")),
    }
}

/// The commands of Pi and `compact`, which Pi offers as a request instead of a command.
pub fn available_commands(commands: &Value) -> Vec<Value> {
    let compact = json!({
        "type": "command",
        "name": "compact",
        "description": "Replace the conversation with a summary",
        "input": { "type": "text", "hint": "What to keep in the summary" },
    });
    let own = |command: &&Value| {
        let name = command["name"].as_str();
        name.is_none_or(|name| !name.starts_with(BRIDGE_COMMANDS))
    };
    let commands = commands.as_array().into_iter().flatten();
    let commands = commands.filter(own).map(|command| {
        let mut offered = json!({
            "type": "command",
            "name": command["name"],
            "description": command["description"].as_str().unwrap_or_default(),
            "input": { "type": "text", "hint": "Arguments" },
        });
        add_meta(&mut offered, SOURCE, &command["source"]);
        offered
    });
    [compact].into_iter().chain(commands).collect()
}

fn plain_option(value: &Value) -> Value {
    json!({ "value": value, "name": value })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_with_a_slash_in_its_id_keeps_it() {
        let command = set_command(&json!({ "configId": "model", "value": "router/a/b" }));
        assert_eq!(command.unwrap(), json!({ "type": "set_model", "provider": "router", "modelId": "a/b" }));
    }

    #[test]
    fn command_tells_its_source() {
        let commands = available_commands(&json!([
            { "name": "commit", "description": "Commit the work", "source": "prompt" },
            { "name": "circus-send", "source": "extension" },
            { "name": "old" },
        ]));
        let sources = commands.iter().map(|command| (command["name"].as_str(), command["_meta"][SOURCE].as_str()));
        let expected = [(Some("compact"), None), (Some("commit"), Some("prompt")), (Some("old"), None)];
        assert!(sources.eq(expected), "{commands:?}");
    }

    #[test]
    fn model_tells_only_what_pi_knows_about_it() {
        let facts = |model: Value| {
            let config = Config { state: json!({ "model": model }), models: vec![model], ..Config::default() };
            config.options()[0]["options"][0]["options"][0]["_meta"][meta::MODEL].clone()
        };
        let known = json!({ "size": 272_000, "input": 1.25, "output": 10.0, "images": true });
        let cost = json!({ "input": 1.25, "output": 10.0, "cacheRead": 0.1, "cacheWrite": 0.0 });
        assert_eq!(facts(json!({ "contextWindow": 272_000, "cost": cost, "input": ["text", "image"] })), known);
        let unpriced = json!({ "contextWindow": 8000, "cost": { "input": 0, "output": 0 }, "input": ["text"] });
        assert_eq!(facts(unpriced), json!({ "size": 8000, "images": false }));
        // A router of many models has no price of its own.
        assert_eq!(facts(json!({ "cost": { "input": -1, "output": -1 } })), Value::Null);
        assert_eq!(facts(json!({ "id": "old" })), Value::Null);
    }

    #[test]
    fn unknown_option_is_refused() {
        assert!(set_command(&json!({ "configId": "speed", "value": "fast" })).is_err());
    }
}
