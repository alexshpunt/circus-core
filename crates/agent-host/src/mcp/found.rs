//! The MCP servers in the settings of Claude Code, Codex and OpenCode. This only reads the files. The agents keep their
//! logins in other places, and nothing here looks there.

use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use regex::{Captures, Regex};
use serde_json::{Map, Value, json};

use super::{Reach, Secrets};

const CLAUDE: &str = "claude";
const CODEX: &str = "codex";
const OPENCODE: &str = "opencode";

/// `${NAME}` and `${NAME:-default}` of Claude Code, and `{env:NAME}` of OpenCode.
static VARIABLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$\{(\w+)(?::-([^}]*))?\}|\{env:(\w+)\}").expect("the pattern is right"));

/// One server in the settings of one agent.
#[derive(Clone, Debug, PartialEq)]
pub struct Own {
    pub agent: &'static str,
    pub name: String,
    pub reach: Reach,
    pub timeout: Option<u64>,
    /// The project of Claude Code that has it. Empty for all projects.
    place: String,
}

/// Where the agents have their settings.
pub struct Homes {
    claude: PathBuf,
    codex: PathBuf,
    opencode: PathBuf,
}

impl Own {
    /// Names the server without its address, which can have a secret.
    pub fn key(&self) -> String {
        json!([self.agent, self.place, self.name]).to_string()
    }
}

impl Homes {
    pub fn here() -> Option<Self> {
        let home = env::home_dir()?;
        let folder = |name: &str| env::var_os(name).filter(|path| !path.is_empty()).map(PathBuf::from);
        let homes = Self::in_home(&home);
        Some(Self {
            claude: folder("CLAUDE_CONFIG_DIR").map_or(homes.claude, |config| config.join(".claude.json")),
            codex: folder("CODEX_HOME").unwrap_or(homes.codex),
            opencode: folder("XDG_CONFIG_HOME").map_or(homes.opencode, |config| config.join("opencode")),
        })
    }

    pub fn in_home(home: &Path) -> Self {
        Self { claude: home.join(".claude.json"), codex: home.join(".codex"), opencode: home.join(".config/opencode") }
    }

    /// The servers that belong to the user. Those in the files of a project belong to its team.
    pub fn of_user(&self) -> Vec<Own> {
        let claude = read_json(&self.claude);
        let mut owns = servers(CLAUDE, "", &claude["mcpServers"]);
        for (folder, project) in claude["projects"].as_object().into_iter().flatten() {
            owns.extend(servers(CLAUDE, folder, &project["mcpServers"]));
        }
        owns.extend(servers(CODEX, "", &read_toml(&self.codex.join("config.toml"))["mcp_servers"]));
        owns.extend(self.opencode_files().iter().flat_map(|file| of_opencode(file)));
        owns
    }

    /// The servers that the agent has when it works in the folder.
    pub fn of_agent(&self, agent: &str, folder: &Path) -> Vec<Own> {
        // An agent also reads the settings in the folders above.
        let above = |names: &'static [&'static str]| {
            folder.ancestors().flat_map(move |folder| names.iter().map(move |name| folder.join(name)))
        };
        match agent {
            CLAUDE => {
                let claude = read_json(&self.claude);
                let mut owns = servers(CLAUDE, "", &claude["mcpServers"]);
                for folder in folder.ancestors().filter_map(Path::to_str) {
                    owns.extend(servers(CLAUDE, folder, &claude["projects"][folder]["mcpServers"]));
                }
                owns.extend(
                    above(&[".mcp.json"]).flat_map(|file| servers(CLAUDE, "", &read_json(&file)["mcpServers"])),
                );
                owns
            }
            CODEX => {
                let files = [self.codex.join("config.toml")].into_iter().chain(above(&[".codex/config.toml"]));
                files.flat_map(|file| servers(CODEX, "", &read_toml(&file)["mcp_servers"])).collect()
            }
            OPENCODE => {
                const NAMES: &[&str] =
                    &["opencode.json", "opencode.jsonc", ".opencode/opencode.json", ".opencode/opencode.jsonc"];
                self.opencode_files().into_iter().chain(above(NAMES)).flat_map(|file| of_opencode(&file)).collect()
            }
            _ => Vec::new(),
        }
    }

    fn opencode_files(&self) -> Vec<PathBuf> {
        ["config.json", "opencode.json", "opencode.jsonc"].map(|name| self.opencode.join(name)).into()
    }
}

/// OpenCode 2 has the servers one level deeper. It still reads the older form.
fn of_opencode(file: &Path) -> Vec<Own> {
    let settings = read_json(file);
    let mcp = &settings["mcp"];
    // In the older form, a server itself can have the name `servers`.
    let is_new = mcp["servers"].is_object() && mcp["servers"]["type"].is_null();
    servers(OPENCODE, "", if is_new { &mcp["servers"] } else { mcp })
}

fn servers(agent: &'static str, place: &str, servers: &Value) -> Vec<Own> {
    let entries = servers.as_object().into_iter().flatten();
    let own = |(name, entry): (&String, &Value)| {
        let reach = reach_of(entry)?;
        Some(Own { agent, name: name.clone(), reach, timeout: timeout_of(entry), place: place.to_owned() })
    };
    entries.filter_map(own).collect()
}

/// The agents have the same facts under different names. Nothing if the entry has neither an address nor a command.
fn reach_of(entry: &Value) -> Option<Reach> {
    if let Some(url) = entry["url"].as_str() {
        let mut headers = texts(first(entry, &["headers", "http_headers"]));
        // Codex keeps only the names of the variables.
        for (name, variable) in texts(&entry["env_http_headers"]) {
            headers.extend(env::var(variable).ok().map(|value| (name, value)));
        }
        if let Some(token) = entry["bearer_token_env_var"].as_str().and_then(|name| env::var(name).ok()) {
            headers.insert("Authorization".to_owned(), format!("Bearer {token}"));
        }
        return Some(Reach::Web { url: expand(url), headers, oauth: oauth_of(&entry["oauth"]) });
    }
    // OpenCode has the command and its arguments in one list.
    let command = &entry["command"];
    let words = command.as_array().or(entry["args"].as_array()).into_iter().flatten();
    let mut words = words.filter_map(Value::as_str).map(expand);
    let command = if command.is_array() { words.next()? } else { expand(command.as_str()?) };
    let mut env = texts(first(entry, &["env", "environment"]));
    for name in entry["env_vars"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        env.extend(env::var(name).ok().map(|value| (name.to_owned(), value)));
    }
    Some(Reach::Command { command, args: words.collect(), env, cwd: entry["cwd"].as_str().map(expand) })
}

/// Only what the user wrote about the client. It is no login.
fn oauth_of(oauth: &Value) -> Option<Value> {
    const NAMES: [(&str, &[&str]); 5] = [
        ("clientId", &["clientId", "client_id"]),
        ("clientSecret", &["clientSecret", "client_secret"]),
        ("callbackPort", &["callbackPort", "callback_port"]),
        ("callbackUrl", &["callbackUrl", "redirectUri", "redirect_uri"]),
        ("scope", &["scope"]),
    ];
    let mut known = Map::new();
    for (name, others) in NAMES {
        match first(oauth, others) {
            Value::Null => {}
            Value::String(text) => drop(known.insert(name.to_owned(), expand(text).into())),
            value => drop(known.insert(name.to_owned(), value.clone())),
        }
    }
    (!known.is_empty()).then_some(Value::Object(known))
}

/// In milliseconds. Codex counts in seconds.
fn timeout_of(entry: &Value) -> Option<u64> {
    let seconds = entry["tool_timeout_sec"].as_f64().filter(|seconds| *seconds > 0.0);
    let from_codex = seconds.map(|seconds| (seconds * 1000.0) as u64);
    entry["timeout"].as_u64().or(entry["timeout"]["execution"].as_u64()).or(from_codex)
}

fn first<'a>(entry: &'a Value, names: &[&str]) -> &'a Value {
    names.iter().map(|name| &entry[*name]).find(|value| !value.is_null()).unwrap_or(&Value::Null)
}

fn texts(values: &Value) -> Secrets {
    let entries = values.as_object().into_iter().flatten();
    entries.filter_map(|(name, value)| Some((name.clone(), expand(value.as_str()?)))).collect()
}

/// Puts the variables of the environment in, as the agent does. An unknown one stays as it is.
fn expand(text: &str) -> String {
    let value = |found: &Captures| {
        let name = found.get(1).or(found.get(3)).expect("each form has a name").as_str();
        let default = found.get(2).map(|default| default.as_str().to_owned());
        env::var(name).ok().or(default).unwrap_or_else(|| found[0].to_owned())
    };
    VARIABLE.replace_all(text, value).into_owned()
}

fn read_json(file: &Path) -> Value {
    read(file, |text| serde_json::from_str(&without_comments(text)).ok())
}

fn read_toml(file: &Path) -> Value {
    read(file, |text| toml::from_str(text).ok())
}

/// Nothing if there is no such file. The error of a parser could repeat a secret, so the log gets only the path.
fn read(file: &Path, parse: impl Fn(&str) -> Option<Value>) -> Value {
    let Ok(text) = fs::read_to_string(file) else { return Value::Null };
    parse(&text).unwrap_or_else(|| {
        eprintln!("Cannot read the MCP servers in {}", file.display());
        Value::Null
    })
}

/// OpenCode allows comments and a comma after the last element.
fn without_comments(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut letters = text.chars().peekable();
    // The place of a comma that nothing followed until now.
    let mut comma = None;
    while let Some(letter) = letters.next() {
        match (letter, letters.peek()) {
            ('/', Some('/')) => while letters.next_if(|next| *next != '\n').is_some() {},
            ('/', Some('*')) => {
                letters.next();
                let mut before = ' ';
                for next in letters.by_ref() {
                    if (before, next) == ('*', '/') {
                        break;
                    }
                    before = next;
                }
            }
            ('"', _) => {
                comma = None;
                clean.push(letter);
                while let Some(next) = letters.next() {
                    clean.push(next);
                    match next {
                        '\\' => clean.extend(letters.next()),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            _ => {
                match letter {
                    ',' => comma = Some(clean.len()),
                    ']' | '}' => {
                        if let Some(comma) = comma.take() {
                            clean.remove(comma);
                        }
                    }
                    _ if !letter.is_whitespace() => comma = None,
                    _ => {}
                }
                clean.push(letter);
            }
        }
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE_JSON: &str = r#"{
        "mcpServers": {
            "notion": { "type": "http", "url": "https://mcp.notion.com/mcp", "headers": { "X-Team": "a" } },
            "db": { "command": "npx", "args": ["-y", "db"], "env": { "URL": "${NO_SUCH_VARIABLE:-local}" }, "timeout": 7 }
        },
        "projects": { "/work/shop": { "mcpServers": { "shop": { "command": "shop-mcp" } } } }
    }"#;
    const CODEX_TOML: &str = r#"
        model = "luna"
        [mcp_servers.notion]
        url = "https://mcp.notion.com/mcp/"
        [mcp_servers.draw]
        command = "npx"
        args = ["draw"]
        tool_timeout_sec = 1.5
        enabled = false
    "#;
    const OPENCODE_JSONC: &str = r#"{
        // "mcp": {}
        "mcp": {
            "chrome": { "type": "local", "command": ["npx", "chrome", "a//b, }"], "environment": { "A": "b" }, },
            /* the last one */
            "web": { "type": "remote", "url": "https://a.example/mcp", "oauth": { "client_id": "me" } },
        },
    }"#;

    fn home() -> (tempfile::TempDir, Homes) {
        let folder = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| {
            let file = folder.path().join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        };
        write(".claude.json", CLAUDE_JSON);
        write(".codex/config.toml", CODEX_TOML);
        write(".config/opencode/opencode.jsonc", OPENCODE_JSONC);
        write("work/.mcp.json", r#"{ "mcpServers": { "team": { "command": "team-mcp" } } }"#);
        write("work/opencode.json", r#"{ "mcp": { "servers": { "new": { "type": "local", "command": ["new"] } } } }"#);
        let homes = Homes::in_home(folder.path());
        (folder, homes)
    }

    fn names(owns: &[Own]) -> Vec<String> {
        owns.iter().map(|own| format!("{} {}", own.agent, own.name)).collect()
    }

    #[test]
    fn the_settings_of_the_user_give_their_servers() {
        let (_folder, homes) = home();
        let owns = homes.of_user();
        let expected = [
            "claude notion",
            "claude db",
            "claude shop",
            "codex notion",
            "codex draw",
            "opencode chrome",
            "opencode web",
        ];
        let mut found = names(&owns);
        found.sort();
        let mut sorted = expected.map(str::to_owned);
        sorted.sort();
        assert_eq!(found, sorted);

        let of = |name: &str| owns.iter().find(|own| own.name == name).unwrap();
        let env = |name: &str, value: &str| Secrets::from([(name.to_owned(), value.to_owned())]);
        let command = |command: &str, args: &[&str], env: Secrets| Reach::Command {
            command: command.to_owned(),
            args: args.iter().map(|word| (*word).to_owned()).collect(),
            env,
            cwd: None,
        };
        assert_eq!(of("db").reach, command("npx", &["-y", "db"], env("URL", "local")));
        assert_eq!(of("db").timeout, Some(7));
        assert_eq!(of("draw").timeout, Some(1500));
        assert_eq!(of("chrome").reach, command("npx", &["chrome", "a//b, }"], env("A", "b")));
        let Reach::Web { oauth, .. } = &of("web").reach else { panic!("it has an address") };
        assert_eq!(oauth, &Some(json!({ "clientId": "me" })));
        assert!(of("notion").reach.is_same(&owns.iter().rfind(|own| own.name == "notion").unwrap().reach));
    }

    #[test]
    fn an_agent_also_has_the_servers_of_its_project() {
        let (folder, homes) = home();
        let inside = folder.path().join("work/deep");
        assert!(names(&homes.of_agent(CLAUDE, &inside)).contains(&"claude team".to_owned()));
        assert!(names(&homes.of_agent(CLAUDE, Path::new("/work/shop/src"))).contains(&"claude shop".to_owned()));
        assert!(!names(&homes.of_agent(CLAUDE, &inside)).contains(&"claude shop".to_owned()));
        assert!(names(&homes.of_agent(OPENCODE, &inside)).contains(&"opencode new".to_owned()));
        assert_eq!(homes.of_agent("pi", &inside), []);
    }

    #[test]
    fn a_file_that_nobody_can_read_has_no_servers() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join(".claude.json"), "{ half").unwrap();
        assert_eq!(Homes::in_home(folder.path()).of_user(), []);
    }
}
