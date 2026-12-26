//! Which build this program is. `windows/publish.sh` sets both values. A build of `cargo` alone has none.

use serde::Serialize;

#[derive(Serialize)]
pub struct Version {
    pub version: Option<&'static str>,
    pub commit: Option<&'static str>,
    /// Names the process, so that a newer build can end this one and take its place.
    pub pid: u32,
}

impl Version {
    pub fn current() -> Self {
        Self {
            version: option_env!("CIRCUS_VERSION"),
            commit: option_env!("CIRCUS_COMMIT"),
            pid: std::process::id(),
        }
    }
}
