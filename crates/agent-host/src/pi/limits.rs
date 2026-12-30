//! The limits of the providers that the models of Pi use. The bridge in each Pi asks for them, because Pi has the logins.

use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex},
};

use jiff::Timestamp;
use regex::Regex;
use serde_json::{Value, json};

use crate::convert::{
    meta::{PROVIDER, add_meta},
    sink::{QUOTA_EXCEEDED, Sink},
};

/// The bridge tells them in a status line, as in [`super::voice`].
const STATUS: &str = "circus:limits";

/// How the providers name a used up limit. Pi passes on only their words.
static USED_UP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)usage.?limit|rate_limit_error|quota.?exceeded|exceeded.{0,40}(quota|allowance)")
        .expect("the pattern is valid")
});
/// Pi writes this for Codex.
static MINUTES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)try again in ~(\d+) min").expect("the pattern is valid"));

/// What this request of the bridge tells: `{provider, name, pools}`.
pub fn told(request: &Value) -> Option<Value> {
    (request["method"] == "setStatus" && request["statusKey"] == STATUS)
        .then(|| serde_json::from_str(request["statusText"].as_str().unwrap_or("null")).unwrap_or_default())
}

/// The error of a model call that a used up limit ended. `None` for another error.
pub fn used_up(message: &Value) -> Option<Value> {
    let text = message["errorMessage"].as_str().filter(|text| USED_UP.is_match(text))?;
    let mut error = json!({ "code": QUOTA_EXCEEDED, "message": text });
    let minutes = MINUTES.captures(text).and_then(|found| found[1].parse::<i64>().ok());
    let reset = minutes.zip(message["timestamp"].as_i64()).and_then(|(minutes, time)| {
        let reset = time.checked_add(minutes.checked_mul(60_000)?)?;
        Timestamp::from_millisecond(reset).ok()
    });
    if let Some(reset) = reset {
        error["data"] = json!({ "resetsAt": reset.to_string() });
    }
    Some(error)
}

/// The known limits of all providers. The journal keeps only the last update of an agent, so each one has them all.
pub struct Limits {
    sink: Sink,
    pools: Mutex<BTreeMap<String, Vec<Value>>>,
}

impl Limits {
    pub fn new(sink: Sink) -> Self {
        Self { sink, pools: Mutex::default() }
    }

    pub fn pools(&self) -> Value {
        all(&self.pools.lock().expect("no code panics while it holds the limits"))
    }

    /// Takes what a bridge told about one provider.
    pub fn take(&self, told: &Value, cause: Option<usize>) {
        let Some(provider) = told["provider"].as_str() else { return };
        let pools = told["pools"].as_array().into_iter().flatten().map(|pool| {
            let mut pool = pool.clone();
            pool["poolId"] = format!("{provider}/{}", pool["poolId"].as_str().unwrap_or_default()).into();
            add_meta(&mut pool, PROVIDER, &json!({ "id": provider, "name": told["name"] }));
            pool
        });
        let pools = pools.collect();
        self.change(cause, |known| {
            known.insert(provider.to_owned(), pools);
        });
    }

    pub fn clear(&self) {
        self.change(None, BTreeMap::clear);
    }

    fn change(&self, cause: Option<usize>, change: impl FnOnce(&mut BTreeMap<String, Vec<Value>>)) {
        let mut known = self.pools.lock().expect("no code panics while it holds the limits");
        let before = all(&known);
        change(&mut known);
        let pools = all(&known);
        if pools != before {
            let message = json!({ "jsonrpc": "2.0", "method": "quota/status_update", "params": { "pools": pools } });
            // Sent under the lock, so that the last update has the last limits.
            self.sink.send(message, cause);
        }
    }
}

fn all(known: &BTreeMap<String, Vec<Value>>) -> Value {
    known.values().flatten().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_used_up_limit_has_its_own_code_and_the_reset_that_pi_tells() {
        let error = |text: &str| used_up(&json!({ "errorMessage": text, "timestamp": 1_767_798_000_000_i64 }));
        let codex = error("You have hit your ChatGPT usage limit (plus plan). Try again in ~90 min.").unwrap();
        assert_eq!(codex["code"], QUOTA_EXCEEDED);
        assert_eq!(codex["data"], json!({ "resetsAt": "2026-01-07T16:30:00Z" }));
        let claude = r#"429 {"type":"error","error":{"type":"rate_limit_error","message":"Try later"}}"#;
        assert_eq!(error(claude).unwrap()["data"], Value::Null);
        for text in ["429 GoUsageLimitError: Weekly limit", "402 quota_exceeded"] {
            assert!(error(text).is_some(), "{text}");
        }
        assert_eq!(error("529 overloaded_error"), None);
        assert!(error("usage limit. Try again in ~99999999999999999 min").unwrap()["data"].is_null());
    }
}
