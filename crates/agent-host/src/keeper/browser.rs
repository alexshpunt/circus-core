//! How a program in a terminal of the user opens the browser. On macOS, Windows and a Linux desktop it does so by itself.
//! On WSL the browser is in Windows, and a program such as npm looks only at the variable `BROWSER`.

use std::{env, ffi::OsString, fs, path::Path};

use anyhow::{Context, Result};

use crate::{platform, programs::System};

const VARIABLE: &str = "BROWSER";
const FILE: &str = "open-in-windows";
const SCRIPT: &str = include_str!("open-in-windows.sh");

/// The variable for a new terminal, as `name=value`. Its script goes into `folder`. Nothing if programs need no help, or
/// if the user has a browser of their own there.
pub fn variable(folder: &Path) -> Result<Option<String>> {
    let is_wsl = cfg!(unix) && System::here() == System::WindowsOrWsl;
    if is_wsl { with_script(folder, env::var_os(VARIABLE)) } else { Ok(None) }
}

fn with_script(folder: &Path, known: Option<OsString>) -> Result<Option<String>> {
    let script = folder.join(FILE);
    // Programs take the value as a command line, so a space would end the path.
    let path = script.to_str().filter(|path| !path.contains(char::is_whitespace));
    let (None, Some(path)) = (known.filter(|browser| !browser.is_empty()), path) else {
        return Ok(None);
    };
    if fs::read(&script).ok().as_deref() != Some(SCRIPT.as_bytes()) {
        fs::write(&script, SCRIPT).with_context(|| format!("write {path}"))?;
        platform::make_program(&script).with_context(|| format!("make {path} a program"))?;
    }
    Ok(Some(format!("{VARIABLE}={path}")))
}

#[cfg(all(test, unix))]
mod tests {
    use std::process::Command;

    use super::*;

    fn folder() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn a_browser_of_the_user_stays() {
        let folder = folder();
        assert_eq!(with_script(folder.path(), Some("firefox".into())).unwrap(), None);
        assert!(with_script(folder.path(), Some(OsString::new())).unwrap().is_some());
        let spaced = folder.path().join("my files");
        fs::create_dir(&spaced).unwrap();
        assert_eq!(with_script(&spaced, None).unwrap(), None);
    }

    #[test]
    fn windows_opens_addresses_as_they_are_and_files_by_their_path_there() {
        let folder = folder();
        let variable = with_script(folder.path(), None).unwrap().unwrap();
        let program = variable.strip_prefix("BROWSER=").unwrap();
        let fake = |name: &str, script: &str| {
            let file = folder.path().join(name);
            fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
            platform::make_program(&file).unwrap();
        };
        fake("rundll32", r#"printf '%s|' "$@""#);
        fake("wslpath", r#"if [ "$1" = -u ]; then echo "${0%/*}/rundll32"; else echo "windows:$2"; fi"#);
        let path = format!("{}:{}", folder.path().display(), env::var("PATH").unwrap());
        for (given, opened) in [
            ("https://example.com/?a=1&b=two words", "https://example.com/?a=1&b=two words"),
            ("mailto:ada@example.com", "mailto:ada@example.com"),
            ("/tmp/my report.html", "windows:/tmp/my report.html"),
            ("file:///tmp/report.html", "windows:/tmp/report.html"),
        ] {
            // As sensible-browser starts it.
            let run = Command::new("sh")
                .args(["-c", r#"$BROWSER "$@""#, "sh", given])
                .envs([("PATH", path.as_str()), ("BROWSER", program)])
                .output();
            let output = String::from_utf8(run.unwrap().stdout).unwrap();
            assert_eq!(output, format!("url.dll,FileProtocolHandler|{opened}|"));
        }
    }
}
