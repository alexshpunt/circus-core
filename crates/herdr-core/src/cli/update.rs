//! `circus update`: swap this circus for another build, keep the terminals running.

use super::*;

/// Bootstrap an update of an installation whose existing executable predates
/// the SSH handoff. The staged executable performs the swap itself so that it
/// can prepare the waiter only after validation and a successful swap.
pub(super) fn update_installed(exe: &std::ffi::OsStr, from: &std::ffi::OsStr) -> Result<i32, RpcError> {
    let dest = std::path::Path::new(exe).canonicalize().map_err(|error| RpcError::internal(error.to_string()))?;
    let was = version_of(&dest)
        .ok_or_else(|| RpcError::new("refused", format!("{} is not a working circus", dest.display()), ""))?;
    if !crate::place::is_circus_core(&dest, &was) {
        return Err(another_core(&dest));
    }
    client::set_update_exe(&dest)?;
    update_to(&Paths::from_env()?, std::path::Path::new(from), false, &dest, was)?;
    Ok(0)
}

/// The cores before the name `circus` install only a program that calls itself so.
const OLD_ANSWER: &str = "hc "; // fork-rename: keep

/// The answer to `--version`. An update by an older core asks the file `herdr-core`, and people ask `circus`.
pub(super) fn version_line(program: Option<&std::ffi::OsStr>) -> String {
    let is_circus = program
        .and_then(|program| std::path::Path::new(program).file_stem())
        .is_some_and(|name| ["circus", crate::place::OWN].iter().any(|own| name.eq_ignore_ascii_case(own)));
    format!("{}{}", if is_circus { "circus " } else { OLD_ANSWER }, env!("CARGO_PKG_VERSION"))
}

/// What a binary says it is (`circus 0.2.0`), if it is a working core of any age.
pub(super) fn version_of(path: &std::path::Path) -> Option<String> {
    let out = std::process::Command::new(path).arg("--version").stdin(std::process::Stdio::null()).output().ok()?;
    let answer = String::from_utf8_lossy(&out.stdout);
    let version = answer.trim().strip_prefix(OLD_ANSWER).or_else(|| answer.trim().strip_prefix("circus "))?;
    out.status.success().then(|| format!("circus {version}"))
}

/// Herdr Core answers like an old Circus Core. Without this, each one could replace the other.
fn another_core(program: &std::path::Path) -> RpcError {
    RpcError::new(
        "refused",
        format!("{} is not Circus Core: it is Herdr Core or a build of it", program.display()),
        "nothing was changed. Circus Core and Herdr Core work side by side when each has its own program file",
    )
}

/// A numeric release or one exact fork build.
pub(super) fn release_version(s: &str) -> Result<String, String> {
    crate::releases::version_parts(s)
        .map(|_| s.into())
        .ok_or_else(|| format!("expected a release like 0.1.4, got {s:?}"))
}

/// Fork builds of the same upstream release follow their numeric build number.
pub(super) fn older(a: &str, b: &str) -> bool {
    let parts = |v: &str| crate::releases::version_parts(v.strip_prefix("circus ")?);
    matches!((parts(a), parts(b)), (Some(a), Some(b)) if a < b)
}

/// The installed binary can be current while a core started before it was
/// replaced is still running. Do not start a core just to check its version.
pub(super) fn up_to_date(paths: &Paths, release: &str, human: String, hold: bool) -> Result<Out, RpcError> {
    let this = format!("circus {}", env!("CARGO_PKG_VERSION"));
    let mut out = Out { json: json!({"release": release, "now": this, "updated": false}), human };
    if let Some(stream) = client::connect_existing_checked(paths)? {
        let status = client::call(&stream, "server.status", json!({}))?;
        let running = format!("circus {}", status["version"].as_str().unwrap_or_default());
        if older(&running, &this) || (hold && older(&this, &running)) {
            let exe = std::env::current_exe()
                .map(crate::place::program_now)
                .map_err(|error| RpcError::internal(error.to_string()))?;
            let status = match restart_existing(paths, &stream, json!({}), &exe)? {
                Some(status) => status,
                None => call(paths, "server.status", json!({}))?,
            };
            out.json["restarted"] = true.into();
            out.json["pid"] = status["pid"].clone();
            out.human.push_str(&format!("; core restarted (pid {}), terminals kept", status["pid"]));
        }
    }
    Ok(out)
}

/// Finds a working installed `circus` when `--from` is the running binary itself:
/// first the binary running this session's core, then the default user install
/// directory (never grabbing unrelated binaries from PATH).
fn find_installed_other_than(paths: &Paths, exclude: &std::path::Path) -> Option<(std::path::PathBuf, String)> {
    let mut candidates = Vec::new();
    if let Some(stream) = client::connect_existing(paths)
        && let Ok(status) = client::call(&stream, "server.status", json!({}))
        && let Some(pid) = status["pid"].as_u64().and_then(|p| u32::try_from(p).ok())
        && let Some(exe) = crate::platform::process_exe(pid)
    {
        candidates.push(exe);
    }
    candidates.extend(crate::platform::default_install_candidates());
    for candidate in candidates {
        if let Ok(canon) = candidate.canonicalize()
            && canon.is_file()
            && canon != exclude
            && let Some(version) = version_of(&canon)
            && crate::place::is_circus_core(&canon, &version)
        {
            return Some((canon, version));
        }
    }
    None
}

/// Swaps the binary this circus runs from for `from`, then restarts the core
/// the planned way: every terminal keeps running. One swap path, for people
/// and for apps that bundle circus.
pub(super) fn update(paths: &Paths, from: &std::path::Path, force: bool) -> Result<Out, RpcError> {
    let exe = std::env::current_exe()
        .map(crate::place::program_now)
        .and_then(|e| e.canonicalize())
        .map_err(|e| RpcError::internal(e.to_string()))?;
    let source = crate::platform::update_source(from);
    if source.canonicalize().ok().as_deref() != Some(exe.as_path()) {
        return update_to(paths, from, force, &exe, format!("circus {}", env!("CARGO_PKG_VERSION")));
    }
    // The new build updates the installed one, never itself.
    let (dest, was) = find_installed_other_than(paths, &exe).ok_or_else(|| {
        RpcError::new(
            "refused",
            format!("{} is the --from source itself; refusing to replace it in place", exe.display()),
            format!("run your installed circus instead: circus update --from {}", from.display()),
        )
    })?;
    client::set_update_exe(&dest)?;
    update_to(paths, from, force, &dest, was)
}

fn update_to(
    paths: &Paths,
    from: &std::path::Path,
    force: bool,
    dest: &std::path::Path,
    was: String,
) -> Result<Out, RpcError> {
    let source = crate::platform::update_source(from);
    let from = source.as_path();
    let refused = |why: String, hint: &str| RpcError::new("refused", why, hint);
    let shown = dest.display().to_string();
    if let Some(manager) = client::installed_by_path(dest) {
        let how = match manager {
            "homebrew" => "brew upgrade herdr-core",
            "nix" => "update it in your Nix configuration",
            "mise" => "mise upgrade herdr-core",
            _ => {
                return Err(refused(
                    format!("{} isn't writable by you", dest.parent().unwrap().display()),
                    "update Circus Core the way it was installed (package manager, or sudo)",
                ));
            }
        };
        return Err(refused(format!("{shown} belongs to {manager}"), how));
    }
    let now = version_of(from).ok_or_else(|| refused(format!("{} is not a working circus", from.display()), ""))?;
    if !crate::place::is_circus_core(from, &now) {
        return Err(another_core(from));
    }
    if older(&now, &was) && !force {
        return Err(refused(format!("{now} is older than this {was}"), "--force to go back anyway"));
    }
    // Staged beside it, checked, then swapped in: never a half-written circus.
    crate::platform::swap_in(from, dest, |staged| version_of(staged).as_deref() == Some(now.as_str())).map_err(
        |e| match (e.kind(), crate::platform::bundle_update_hint()) {
            (std::io::ErrorKind::InvalidData, _) => refused(format!("the copy of {} does not run", from.display()), ""),
            (std::io::ErrorKind::InvalidInput, Some(hint)) => refused(e.to_string(), hint),
            _ => RpcError::internal(format!("cannot replace {shown}: {e}")),
        },
    )?;
    let (restarted, handoff_status) = match client::connect_existing_checked(paths)? {
        Some(stream) => (true, restart_existing(paths, &stream, json!({}), dest)?),
        None => (false, None),
    };
    let status = match handoff_status {
        Some(status) => {
            if status["version"].as_str() != now.strip_prefix("circus ") {
                return Err(RpcError::new(
                    "unavailable",
                    "the restarted core has an unexpected version",
                    "check the installed core before retrying",
                ));
            }
            status
        }
        None => call(paths, "server.status", json!({}))?,
    };
    let human = format!(
        "{shown}: {was} -> {now}; core running again (pid {}), terminals kept{}",
        status["pid"],
        crate::platform::privacy_upgrade_notice(from, dest)
    );
    let json = json!({"path": shown, "was": was, "now": now, "restarted": restarted, "pid": status["pid"]});
    Ok(Out { json, human })
}
