//! The logins of an ACP v1 agent. Some agents, such as Cursor, keep a login only in the process that got it. Each session
//! has a process of its own, so this process logs in again in the same way.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::Value;

use crate::convert::sink::Failure;

/// The method of the last login that worked. It is no secret: the agent itself keeps the account.
#[derive(Clone)]
pub struct KnownLogin(PathBuf);

impl KnownLogin {
    pub fn in_file(file: &Path) -> Self {
        Self(file.to_owned())
    }

    pub fn method(&self) -> Option<String> {
        fs::read_to_string(&self.0).ok()
    }

    /// Without the file, the user logs in again after the next start of the agent.
    pub fn keep(&self, method: &str) {
        let folder = self.0.parent().expect("the file is in a folder");
        if let Err(error) = fs::create_dir_all(folder).and_then(|()| fs::write(&self.0, method)) {
            eprintln!("The login with {method} does not stay: {error}");
        }
    }
}

/// The error of an agent for the user. Many agents tell only in `data` what is wrong or how to log in.
pub fn failure_of(error: &Value) -> Failure {
    let failure = Failure::from_error(error);
    let data = &error["data"];
    let details = [data, &data["message"], &data["details"]].into_iter().find_map(Value::as_str);
    match details.map(str::trim).filter(|details| !details.is_empty() && !failure.message.contains(details)) {
        Some(details) if details.starts_with(&failure.message) => Failure::new(failure.code, details),
        Some(details) => Failure::new(failure.code, format!("{}: {details}", failure.message)),
        None => failure,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_error_has_the_details_once() {
        let told = |error: Value| failure_of(&error).message;
        let hint = "Run `pool login` in a terminal.";
        let whole = "Authentication required. Run `agent login`.";
        for (data, expected) in [
            (json!(null), "Authentication required".to_owned()),
            (json!({ "category": "auth" }), "Authentication required".to_owned()),
            (json!({ "message": hint }), format!("Authentication required: {hint}")),
            (json!({ "message": whole }), whole.to_owned()),
            (json!("Authentication required"), "Authentication required".to_owned()),
        ] {
            assert_eq!(told(json!({ "code": -32000, "message": "Authentication required", "data": data })), expected);
        }
    }
}
