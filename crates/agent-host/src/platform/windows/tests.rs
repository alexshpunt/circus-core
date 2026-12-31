use super::*;

const START: &str =
    "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n";
const NODE: &str = "\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n  \
                    SET PATHEXT=%PATHEXT:;.JS;=;%\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \
                    \"%_prog%\"  \"%dp0%\\node_modules\\tool\\cli.js\" %*\r\n";

/// A folder as npm leaves it, with a program that prints its arguments.
fn installed(name: &str, script: &str) -> PathBuf {
    let folder = env::temp_dir().join(format!("circus-{name}-{}", Uuid::now_v7())).join("Мои программы");
    fs::create_dir_all(folder.join("node_modules/tool")).unwrap();
    let cli = "console.log(JSON.stringify(process.argv.slice(2)))";
    fs::write(folder.join("node_modules/tool/cli.js"), cli).unwrap();
    let tool = folder.join("tool.cmd");
    fs::write(&tool, script).unwrap();
    tool
}

fn remove(tool: &Path) {
    fs::remove_dir_all(tool.parent().unwrap().parent().unwrap()).unwrap();
}

async fn printed(tool: &Path, arguments: &[&str]) -> Vec<String> {
    // The name has no ending, as the user writes it.
    let output = command(tool.with_extension("")).args(arguments).output().await.unwrap();
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("{error}: {output:?}"))
}

#[tokio::test]
async fn a_program_of_npm_gets_every_argument_as_it_is() {
    let tool = installed("npm", &format!("{START}{NODE}"));
    let arguments = ["two\nlines", "50% & \"quotes\"", "", "Привет"];
    assert_eq!(printed(&tool, &arguments).await, arguments);
    remove(&tool);
}

#[test]
fn the_folders_of_the_agents_are_written_as_windows_writes_them() {
    let folders = crate::platform::folders_of_agents();
    assert!(folders.iter().any(|folder| folder.ends_with(r".pi\agent\bin")), "{folders:?}");
    assert!(folders.iter().all(|folder| !folder.to_string_lossy().contains('/')), "{folders:?}");
}

#[tokio::test]
async fn another_script_runs_in_cmd() {
    let tool = installed("cmd", "@node \"%~dp0node_modules\\tool\\cli.js\" --mine %*\r\n");
    assert_eq!(behind_npm_script(&tool), None);
    assert_eq!(printed(&tool, &["two words", "Привет"]).await, ["--mine", "two words", "Привет"]);
    remove(&tool);
}

#[test]
fn a_program_without_node_starts_directly() {
    let script = format!("{START}\"%dp0%\\node_modules\\tool\\tool.exe\"   %*\r\n");
    let tool = installed("exe", &script);
    let program = tool.parent().unwrap().join(r"node_modules\tool\tool.exe");
    assert_eq!(behind_npm_script(&tool), Some(Behind::Program(program)));
    let with_flag = script.replace("%*", "--flag %*");
    fs::write(&tool, with_flag).unwrap();
    assert_eq!(behind_npm_script(&tool), None, "cmd adds the flag");
    remove(&tool);
}
