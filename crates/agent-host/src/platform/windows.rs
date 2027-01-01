//! Links, files, the console and the start of programs on Windows.

mod node;
mod pipe;
#[cfg(test)]
mod tests;

use std::{
    env,
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io,
    os::windows::{
        fs::{FileExt, MetadataExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    ptr::null_mut,
};

use tokio::{
    process::Command,
    signal::windows::{CtrlClose, CtrlShutdown, ctrl_close, ctrl_shutdown},
};
use uuid::Uuid;
use windows_support::resolve;
use windows_sys::{
    Win32::{
        Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, GetFileInformationByHandle},
        System::{
            Console::{
                DISABLE_NEWLINE_AUTO_RETURN, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
                ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle,
                STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
            },
            Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW},
            Threading::CREATE_NO_WINDOW,
        },
    },
    w,
};

pub use pipe::{Connection, Listener, Reader, Writer, connect, finish, listen, split};

/// Makes the folder and the ones above it. Only the user can open a new one, and the files in it.
pub fn create_private_folder(folder: &Path) -> io::Result<()> {
    windows_support::private_dir(folder)
}

/// Makes the file or empties it. It has the rights of its private folder.
pub fn create_private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create(true).truncate(true).open(path)
}

pub fn read_exact_at(file: &File, mut bytes: &mut [u8], mut position: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        let length = file.seek_read(bytes, position)?;
        if length == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        bytes = &mut bytes[length..];
        position += length as u64;
    }
    Ok(())
}

pub fn write_all_at(file: &File, mut bytes: &[u8], mut position: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        let length = file.seek_write(bytes, position)?;
        if length == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[length..];
        position += length as u64;
    }
    Ok(())
}

/// Gives the program a second name. A symbolic link needs a right that a user does not have, and a hard link stays
/// when an update removes the first name. Nobody can replace a program that runs, so the former one gets another name.
pub fn point_to_program(program: &Path, link: &Path) -> io::Result<()> {
    remove_former_programs(link);
    if is_same_file(program, link).unwrap_or(false) {
        return Ok(());
    }
    let new = link.with_extension("new");
    let _ = fs::remove_file(&new);
    // A hard link cannot reach another drive.
    fs::hard_link(program, &new).or_else(|_| fs::copy(program, &new).map(|_| ()))?;
    let former = link.with_extension(format!("{}.{FORMER}", Uuid::now_v7().simple()));
    let has_former = match fs::rename(link, &former) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    if let Err(error) = fs::rename(&new, link) {
        if has_former {
            let _ = fs::rename(&former, link);
        }
        return Err(error);
    }
    remove_former_programs(link);
    Ok(())
}

const FORMER: &str = "former";

/// The ones that still run stay until the next host.
fn remove_former_programs(link: &Path) {
    let Some(entries) = link.parent().and_then(|folder| fs::read_dir(folder).ok()) else { return };
    let paths = entries.filter_map(|entry| Some(entry.ok()?.path()));
    for path in paths.filter(|path| path.extension() == Some(OsStr::new(FORMER))) {
        let _ = fs::remove_file(path);
    }
}

/// Whether they are one file or, on two drives, a copy. Windows gives a copy the time of its original.
fn is_same_file(one: &Path, other: &Path) -> io::Result<bool> {
    let facts = |path| fs::metadata(path).and_then(|data| Ok((data.len(), data.modified()?)));
    Ok(file_number(one)? == file_number(other)? || facts(one)? == facts(other)?)
}

/// The drive and the number of the file on it.
fn file_number(path: &Path) -> io::Result<(u32, u32, u32)> {
    let file = File::open(path)?;
    let mut data = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open, and the call only fills the data.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut data) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((data.dwVolumeSerialNumber, data.nFileIndexHigh, data.nFileIndexLow))
}

/// Makes the link to another folder of the same place, or changes it. A junction needs no right of its own. Windows
/// cannot replace a folder in one step, so for a moment there is no link.
pub fn point_to_folder(name: &str, link: &Path) -> io::Result<()> {
    let next = link.with_file_name("next");
    remove_junction(&next)?;
    junction::create(link.with_file_name(name), &next)?;
    remove_junction(link)?;
    fs::rename(next, link)
}

/// Makes a link to a folder that can be anywhere on this computer.
pub fn link_folder(folder: &Path, link: &Path) -> io::Result<()> {
    junction::create(folder, link)
}

fn remove_junction(link: &Path) -> io::Result<()> {
    match fs::symlink_metadata(link) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(data) if data.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => fs::remove_dir(link),
        Ok(_) => Err(io::Error::other(format!("{} is no link", link.display()))),
    }
}

/// The name of the folder that the link points to.
pub fn folder_behind(link: &Path) -> Option<String> {
    junction::get_target(link).ok()?.file_name()?.to_str().map(str::to_owned)
}

pub fn is_program(file: &Path) -> bool {
    file.is_file()
}

/// The name of a file tells Windows whether it is a program.
pub fn make_program(_: &Path) -> io::Result<()> {
    Ok(())
}

/// Finds a program as cmd does, also one that npm installed. The host has no console: without the flag each program would
/// open a window.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let program = program.as_ref();
    let found = program.to_str().and_then(find).unwrap_or_else(|| program.into());
    let mut command = match behind_npm_script(&found) {
        Some(Behind::Program(program)) => Command::new(program),
        Some(Behind::Node { node, script }) => {
            let mut command = Command::new(node);
            command.arg(script);
            command
        }
        None => Command::new(found),
    };
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

/// By itself, Windows finds only `.exe` files. Only our own scripts name Node.js as their program.
fn find(name: &str) -> Option<PathBuf> {
    let found = find_program(name);
    if name == "node" { node::choose(found, node::FOR_OUR_SCRIPTS) } else { found }
}

/// The program with this name in `PATH`, or where an agent has it.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let variable = |name| env::var(name).unwrap_or_default();
    let folders = env::join_paths(super::folders_of_agents()).unwrap_or_default();
    let endings = variable("PATHEXT");
    resolve(name, &variable("PATH"), &endings).or_else(|| resolve(name, folders.to_str()?, &endings))
}

/// The folder with the npm of Circus, for a user without npm in `PATH`.
pub fn folder_of_npm() -> Option<PathBuf> {
    if find_program("npm").is_some() {
        return None;
    }
    Some(node::choose(None, node::FOR_AGENTS)?.parent()?.to_owned())
}

/// What a script of npm starts.
#[derive(Debug, PartialEq)]
enum Behind {
    Program(PathBuf),
    Node { node: PathBuf, script: PathBuf },
}

/// npm installs a script for cmd in place of a program. Cmd takes no line break in an argument, and when somebody ends
/// it, the program below it stays. So the host starts that program itself. Any other script goes to cmd.
fn behind_npm_script(script: &Path) -> Option<Behind> {
    if !script.extension()?.eq_ignore_ascii_case("cmd") {
        return None;
    }
    let text = fs::read_to_string(script).ok()?;
    let start = text.lines().rev().find_map(|line| line.trim_end().strip_suffix("%*"))?;
    let (before, inner) = start.trim_end().strip_suffix('"')?.rsplit_once("\"%dp0%\\")?;
    let folder = script.parent()?;
    let program = folder.join(inner);
    let words_before = before.rsplit('&').next()?.trim();
    if words_before.is_empty() && program.extension().is_some_and(|kind| kind.eq_ignore_ascii_case("exe")) {
        return Some(Behind::Program(program));
    }
    let is_for_node = words_before == r#""%_prog%""# && text.contains(r#""_prog=node""#);
    let own_node = folder.join("node.exe");
    if !is_for_node {
        return None;
    }
    let of_user = if own_node.is_file() { Some(own_node) } else { find_program("node") };
    Some(Behind::Node { node: node::choose(of_user, node::FOR_AGENTS)?, script: program })
}

/// One of the programs that Windows brings. The one of Git for Windows takes the drive in a path for a computer.
pub fn system_command(name: &str) -> Command {
    let windows = env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    command(Path::new(&windows).join("System32").join(name).with_extension("exe"))
}

/// The command has a console of its own already.
pub fn separate(command: &mut Command) -> &mut Command {
    command
}

/// Ends a separate command and everything that it started.
pub fn end_group(process: u32) {
    // It fails when the processes are gone already.
    let _ = system_command("taskkill").args(["/T", "/F", "/PID", &process.to_string()]).spawn();
}

/// Names the present start of the machine: Windows counts them. Empty if it does not tell.
pub fn machine_start() -> String {
    let mut number = 0_u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the value has the size that the call gets, and a number is all that it may write.
    let result = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management\PrefetchParameters"),
            w!("BootId"),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut number).cast(),
            &raw mut size,
        )
    };
    if result == 0 { number.to_string() } else { String::new() }
}

/// Tells when Windows or Circus Core ends this program: its console closes, and Windows waits some seconds.
pub struct Stop {
    close: CtrlClose,
    shutdown: CtrlShutdown,
}

impl Stop {
    pub fn listen() -> io::Result<Self> {
        Ok(Self { close: ctrl_close()?, shutdown: ctrl_shutdown()? })
    }

    pub async fn wait(&mut self) {
        tokio::select! {
            _ = self.close.recv() => {}
            _ = self.shutdown.recv() => {}
        }
    }
}

/// Gives every key to the program at once and shows none by itself. Without a console it changes nothing.
pub fn take_every_key() {
    let (mut input, mut output) = (0, 0);
    // SAFETY: the calls only read and change the modes of the console of this program.
    unsafe {
        let (keys, screen) = (GetStdHandle(STD_INPUT_HANDLE), GetStdHandle(STD_OUTPUT_HANDLE));
        if GetConsoleMode(keys, &raw mut input) != 0 {
            let cooked = ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT;
            SetConsoleMode(keys, (input & !cooked) | ENABLE_VIRTUAL_TERMINAL_INPUT);
        }
        if GetConsoleMode(screen, &raw mut output) != 0 {
            SetConsoleMode(screen, output | ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN);
        }
    }
}

/// Only the memory of glibc needs this.
pub fn share_one_heap() {}
