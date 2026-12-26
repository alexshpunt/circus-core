//! The handshake, the settings and the commands of ACP v1 in the form of v2.

use serde_json::{Value, json};

use crate::convert::DELIVERY;

/// The v1 `initialize` for the parameters of the v2 one.
pub fn initialize(params: &Value) -> Value {
    let mut capabilities = json!({
        "fs": { "readTextFile": false, "writeTextFile": false },
        "terminal": false,
        "session": { "compaction": {} },
    });
    if params["capabilities"]["elicitation"]["form"].is_object() {
        capabilities["elicitation"] = json!({ "form": {} });
    }
    json!({ "protocolVersion": 1, "clientInfo": params["info"], "clientCapabilities": capabilities })
}

pub fn supports_steering(initialized: &Value) -> bool {
    initialized["_meta"]["steering"]["supported"] == true
}

/// The v2 answer to `initialize` for the v1 one.
pub fn initialized(answer: &Value) -> Value {
    let agent = &answer["agentCapabilities"];
    let prompt = &agent["promptCapabilities"];
    let session = &agent["sessionCapabilities"];

    let mut prompt_capabilities = json!({});
    for name in ["image", "audio", "embeddedContext"] {
        if prompt[name] == true {
            prompt_capabilities[name] = json!({});
        }
    }
    let mut mcp = json!({ "stdio": {} });
    if agent["mcpCapabilities"]["http"] == true {
        mcp["http"] = json!({});
    }
    let mut capabilities = json!({ "prompt": prompt_capabilities, "mcp": mcp });
    for name in ["fork", "delete", "additionalDirectories"] {
        if session[name].is_object() {
            capabilities[name] = json!({});
        }
    }
    let deliveries: &[&str] = if supports_steering(answer) {
        &["steer", "follow_up"]
    } else {
        &["follow_up"]
    };
    capabilities["_meta"] =
        json!({ DELIVERY: deliveries, "app.circus/queue": {}, "app.circus/withdraw": {} });

    let methods = answer["authMethods"].as_array().into_iter().flatten();
    json!({
        "protocolVersion": 2,
        "info": answer["agentInfo"],
        "capabilities": { "session": capabilities },
        "authMethods": methods.map(auth_method).collect::<Vec<_>>(),
    })
}

/// The fields that opening a session has in both versions.
pub fn open_session(params: &Value) -> Value {
    let servers = params["mcpServers"].as_array().into_iter().flatten();
    let mut opening = json!({
        "cwd": params["cwd"],
        "mcpServers": servers.map(mcp_server).collect::<Vec<_>>(),
    });
    for name in ["sessionId", "additionalDirectories"] {
        if !params[name].is_null() {
            opening[name] = params[name].clone();
        }
    }
    opening
}

pub fn config_options(options: &Value) -> Vec<Value> {
    let mut options = list(options);
    for option in &mut options {
        rename(option, "id", "configId");
        let groups = option.get_mut("options").and_then(Value::as_array_mut);
        for group in groups.into_iter().flatten() {
            rename(group, "group", "groupId");
        }
    }
    options
}

pub fn available_commands(commands: &Value) -> Vec<Value> {
    let mut commands = list(commands);
    for command in &mut commands {
        command["type"] = "command".into();
        if command["input"].is_object() {
            command["input"]["type"] = "text".into();
        }
    }
    commands
}

fn auth_method(method: &Value) -> Value {
    let mut method = method.clone();
    rename(&mut method, "id", "methodId");
    if method["type"].is_null() {
        method["type"] = "agent".into();
    }
    method
}

/// v1 has no type for a server that is a process.
fn mcp_server(server: &Value) -> Value {
    let mut server = server.clone();
    if server["type"] == "stdio" {
        remove(&mut server, "type");
    }
    server
}

fn list(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}

fn rename(object: &mut Value, from: &str, to: &str) {
    if let Some(value) = remove(object, from) {
        object[to] = value;
    }
}

pub fn remove(object: &mut Value, name: &str) -> Option<Value> {
    object.as_object_mut()?.shift_remove(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_without_steering_only_queues() {
        let initialized = initialized(&json!({ "agentInfo": { "name": "a", "version": "1" } }));
        let session = &initialized["capabilities"]["session"];
        assert_eq!(session["_meta"][DELIVERY], json!(["follow_up"]));
        assert!(session["fork"].is_null());
    }

    #[test]
    fn server_that_is_a_process_has_no_type_in_v1() {
        let server = json!({ "type": "stdio", "name": "a", "command": "/a" });
        let opening = open_session(&json!({ "cwd": "/work", "mcpServers": [server] }));
        assert_eq!(
            opening["mcpServers"],
            json!([{ "name": "a", "command": "/a" }])
        );
    }
}
