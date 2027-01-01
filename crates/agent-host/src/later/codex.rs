//! Codex runs a hook only after somebody trusts its exact command. The entry for ours stands in the config of the user, so
//! it comes only when the user wants the records, and it goes away with them. Codex itself makes the entry. Its adapter
//! offers this only in the first version of ACP, so a second process of it asks, once for each command.

use std::{fs, ops::Range, path::PathBuf, process::Stdio, time::Duration};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
    sync::Mutex,
    time::timeout,
};

use crate::{agents::Program, platform, stored};

/// The user waits for the chat meanwhile, but only once. A busy Windows needs 10 seconds only to start Node.js.
const LIMIT: Duration = Duration::from_secs(30);

/// The entry that this host made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    /// The entry counts only for this text.
    command: String,
    key: String,
    hash: String,
}

/// Remembers the entry, also for the next host.
#[derive(Debug)]
pub struct Trust {
    file: PathBuf,
    /// The config of Codex.
    config: PathBuf,
    /// Two chats can start together.
    gives: Mutex<()>,
}

impl Trust {
    pub fn new(file: PathBuf, config: PathBuf) -> Self {
        Self { file, config, gives: Mutex::default() }
    }

    fn entry(&self) -> Option<Entry> {
        serde_json::from_str(&fs::read_to_string(&self.file).ok()?).ok()
    }

    /// Nothing happens if this host or a former one did it already, also when the user took the trust away after that. But
    /// Codex has one entry for all hosts, so another one can replace it.
    pub async fn give(&self, program: &Program, command: &str) -> Result<()> {
        let _one = self.gives.lock().await;
        let config = fs::read_to_string(&self.config).unwrap_or_default();
        if self.entry().is_some_and(|entry| entry.command == command && !is_replaced(&config, &entry)) {
            return Ok(());
        }
        let given = timeout(LIMIT, self.ask_codex(program, command)).await;
        let given = given.context("it did not answer in time").flatten();
        if given.is_err() {
            // The next chat tries it again.
            self.remove()?;
        }
        given
    }

    async fn ask_codex(&self, program: &Program, command: &str) -> Result<()> {
        let mut codex = Codex::start(program)?;
        codex.ask("initialize", json!({ "protocolVersion": 1, "clientCapabilities": {} })).await?;
        let session = json!({ "sessionId": "", "cwd": program.folder });
        let listed = codex.ask("_codex/hooks/list", session.clone()).await?;
        let own = listed["hooks"].as_array().and_then(|all| all.iter().find(|hook| hook["command"] == command));
        let own = own.context("it does not list the hook")?;
        let text =
            |name: &str| own[name].as_str().map(str::to_owned).with_context(|| format!("the hook has no {name}"));
        let entry = Entry { command: command.to_owned(), key: text("key")?, hash: text("currentHash")? };
        // First, so that a host that ends here still knows what to remove.
        self.keep(&entry)?;
        if own["trustStatus"] != "trusted" {
            let mut trusted = session;
            trusted["hooks"] = json!([{ "key": entry.key, "currentHash": entry.hash }]);
            codex.ask("_codex/hooks/trust", trusted).await?;
        }
        Ok(())
    }

    fn keep(&self, entry: &Entry) -> Result<()> {
        fs::write(&self.file, serde_json::to_string(entry)?).with_context(|| format!("write {}", self.file.display()))
    }

    /// Takes the entry out of the config of Codex. All other lines stay as they are.
    pub fn remove(&self) -> Result<()> {
        let Some(entry) = self.entry() else { return Ok(()) };
        let context = || format!("take the trust for the hook of Circus out of {}", self.config.display());
        // The user can keep the file somewhere else and have a link here.
        if let Ok(file) = self.config.canonicalize() {
            let text = fs::read_to_string(&file).with_context(context)?;
            if let Some(rest) = without(&text, &entry) {
                stored::replace(&file, rest.as_bytes()).with_context(context)?;
            }
        }
        fs::remove_file(&self.file).with_context(|| format!("remove {}", self.file.display()))
    }
}

/// The process of the adapter that only gives the trust. It ends when this goes away.
struct Codex {
    _process: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    asked: u32,
}

impl Codex {
    fn start(program: &Program) -> Result<Self> {
        let (name, arguments) = program.command.split_first().context("the command of Codex is empty")?;
        let mut process = platform::command(name);
        process.args(arguments).current_dir(&program.folder).env_clear().envs(program.environment());
        process.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
        let mut process = process.spawn().context("start Codex")?;
        let input = process.stdin.take().context("Codex has no input")?;
        let output = BufReader::new(process.stdout.take().context("Codex has no output")?);
        Ok(Self { _process: process, input, output, asked: 0 })
    }

    async fn ask(&mut self, method: &str, params: Value) -> Result<Value> {
        self.asked += 1;
        let request = json!({ "jsonrpc": "2.0", "id": self.asked, "method": method, "params": params });
        self.input.write_all(format!("{request}\n").as_bytes()).await?;
        loop {
            let mut line = String::new();
            if self.output.read_line(&mut line).await? == 0 {
                bail!("it ended before it answered {method}");
            }
            let Ok(mut answer) = serde_json::from_str::<Value>(&line) else { continue };
            if answer["id"] != self.asked || answer["method"].is_string() {
                continue;
            }
            if let Some(error) = answer.get("error") {
                bail!("it refused {method}: {error}");
            }
            return Ok(answer["result"].take());
        }
    }
}

/// Where the entry with this key stands, and its lines after the key.
fn table<'a>(text: &'a str, key: &str) -> Option<(Range<usize>, Vec<&'a str>)> {
    let start = text.find(&format!("[hooks.state.\"{key}\"]"))?;
    if start > 0 && !text[..start].ends_with('\n') {
        return None;
    }
    let end = text[start + 1..].find("\n[").map_or(text.len(), |length| start + length + 2);
    let lines = text[start..end].lines().map(str::trim).filter(|line| !line.is_empty()).skip(1);
    Some((start..end, lines.collect()))
}

/// Nothing if the entry is not there, or if somebody changed it.
fn without(text: &str, Entry { key, hash, .. }: &Entry) -> Option<String> {
    let (place, lines) = table(text, key)?;
    let is_ours = lines == [format!("trusted_hash = \"{hash}\"")];
    is_ours.then(|| format!("{}{}", &text[..place.start], &text[place.end..]))
}

/// Whether the entry is there for another command.
fn is_replaced(text: &str, Entry { key, hash, .. }: &Entry) -> bool {
    table(text, key).is_some_and(|(_, lines)| {
        lines.iter().any(|line| line.starts_with("trusted_hash = ") && *line != format!("trusted_hash = \"{hash}\""))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{agents::Protocol, codemode::Toolset};

    const TABLE: &str = "[hooks.state.\"/a:post_tool_use:0:0\"]\ntrusted_hash = \"sha256:1\"\n";

    /// Stands for the adapter: it lists the hook, and the trust adds the entry to the config in its first argument.
    const CODEX: &str = r#"
        const { appendFileSync, readFileSync, writeFileSync } = require("node:fs");
        const [config, command] = process.argv.slice(1);
        const lines = require("node:readline").createInterface({ input: process.stdin });
        lines.on("line", (line) => {
          const { id, method, params } = JSON.parse(line);
          appendFileSync(config + ".asked", method + "\n");
          const hooks = [{ key: "other", command: "x" }, { key: "k:0", currentHash: "sha256:1", command, trustStatus: "untrusted" }];
          if (method.endsWith("trust")) {
            const [{ key, currentHash }] = params.hooks;
            const others = readFileSync(config, "utf8").split("[hooks.state")[0];
            writeFileSync(config, `${others}[hooks.state."${key}"]\ntrusted_hash = "${currentHash}"\n\n`);
          }
          console.log(JSON.stringify({ method: "news" }));
          console.log(JSON.stringify({ id, result: method.endsWith("list") ? { hooks } : {} }));
        });"#;

    #[tokio::test]
    async fn codex_gets_the_trust_once_and_loses_it_again() {
        let folder = std::env::temp_dir().join(format!("circus-codex-trust-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let config = folder.join("config.toml");
        let own = "model = \"x\"\n\n";
        fs::write(&config, own).unwrap();
        let trust = Trust::new(folder.join("codex-hook.json"), config.clone());
        let command = ["node", "-e", CODEX, config.to_str().unwrap(), "circus later"].map(str::to_owned).into();
        let program = Program {
            agent: "codex".to_owned(),
            protocol: Protocol::AcpV2,
            command,
            // Windows removes no folder that a process still works in.
            folder: std::env::temp_dir(),
            toolset: Toolset::default(),
        };
        trust.give(&program, "circus later").await.unwrap();
        trust.give(&program, "circus later").await.unwrap();
        assert_eq!(
            fs::read_to_string(&config).unwrap(),
            format!("{own}[hooks.state.\"k:0\"]\ntrusted_hash = \"sha256:1\"\n\n")
        );
        let asked = fs::read_to_string(folder.join("config.toml.asked")).unwrap();
        assert_eq!(asked, "initialize\n_codex/hooks/list\n_codex/hooks/trust\n");
        // The user took it away.
        let given = fs::read_to_string(&config).unwrap();
        fs::write(&config, own).unwrap();
        trust.give(&program, "circus later").await.unwrap();
        assert_eq!(fs::read_to_string(&config).unwrap(), own);
        // Another host has the entry now.
        fs::write(&config, given.replace("sha256:1", "sha256:2")).unwrap();
        trust.give(&program, "circus later").await.unwrap();
        assert_eq!(fs::read_to_string(&config).unwrap(), given);
        trust.remove().unwrap();
        trust.remove().unwrap();
        assert_eq!(fs::read_to_string(&config).unwrap(), own);
        assert!(trust.give(&program, "another command").await.is_err());
        assert_eq!(fs::read_to_string(&config).unwrap(), own);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn only_our_own_entry_goes_away() {
        let entry =
            Entry { command: String::new(), key: "/a:post_tool_use:0:0".to_owned(), hash: "sha256:1".to_owned() };
        let own = "# mine\nmodel = \"x\"\n\n[hooks.state.\"/b:stop:0:0\"]\ntrusted_hash = \"sha256:1\"\n\n";
        let after = "[tui]\nstatus = [\n  \"model\",\n]\n";
        assert_eq!(without(&format!("{own}{TABLE}\n{after}"), &entry).unwrap(), format!("{own}{after}"));
        assert_eq!(without(&format!("{own}{TABLE}"), &entry).unwrap(), own);
        assert_eq!(without(TABLE, &entry).unwrap(), "");
        for changed in [own.to_owned(), format!("{TABLE}enabled = false\n"), TABLE.replace(":1", ":2")] {
            assert_eq!(without(&changed, &entry), None, "{changed}");
        }
    }
}
