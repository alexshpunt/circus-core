//! Unix sockets, modes of files, symbolic links, signals and the terminal of a program.

#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::{
    env,
    ffi::OsStr,
    fs::{self, DirBuilder, File, OpenOptions},
    io,
    mem::{self, MaybeUninit},
    os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
};

pub use tokio::net::{
    UnixListener as Listener, UnixStream as Connection,
    unix::{OwnedReadHalf as Reader, OwnedWriteHalf as Writer},
};
use tokio::{
    process::Command,
    signal::unix::{Signal, SignalKind, signal},
};

const PRIVATE_FOLDER: u32 = 0o700;
const PRIVATE_FILE: u32 = 0o600;
const PROGRAM: u32 = 0o755;

/// Takes the place of a program that was killed and left its socket.
pub fn listen(socket: &Path) -> io::Result<Listener> {
    match fs::remove_file(socket) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => {
            let way = Way::to(socket)?;
            Listener::bind(way.path())
        }
    }
}

pub async fn connect(socket: &Path) -> io::Result<Connection> {
    let way = Way::to(socket)?;
    Connection::connect(way.path()).await
}

/// The bytes that the system takes for the path of a socket, with a zero at the end.
const SOCKET_PATH: usize = {
    // SAFETY: an address of only zeros is valid.
    let address: libc::sockaddr_un = unsafe { mem::zeroed() };
    address.sun_path.len()
};

/// A path of a socket that the system takes.
enum Way {
    Whole(PathBuf),
    /// The path is too long. The short one goes through another name of the folder.
    Through {
        path: PathBuf,
        _folder: ShortFolder,
    },
}

impl Way {
    fn to(socket: &Path) -> io::Result<Self> {
        if socket.as_os_str().len() < SOCKET_PATH {
            return Ok(Self::Whole(socket.to_owned()));
        }
        let (Some(folder), Some(name)) = (socket.parent(), socket.file_name()) else {
            return Ok(Self::Whole(socket.to_owned()));
        };
        let folder = ShortFolder::of(folder)?;
        Ok(Self::Through { path: folder.path().join(name), _folder: folder })
    }

    fn path(&self) -> &Path {
        match self {
            Self::Whole(path) | Self::Through { path, .. } => path,
        }
    }
}

/// A short name of a folder, which is good while this value lives. Linux has names for open folders.
#[cfg(target_os = "linux")]
struct ShortFolder(File);

#[cfg(target_os = "linux")]
impl ShortFolder {
    fn of(folder: &Path) -> io::Result<Self> {
        File::open(folder).map(Self)
    }

    fn path(&self) -> PathBuf {
        Path::new("/proc/self/fd").join(self.0.as_raw_fd().to_string())
    }
}

/// A short name of a folder, which is good while this value lives: a link that goes away with it.
#[cfg(not(target_os = "linux"))]
struct ShortFolder(PathBuf);

#[cfg(not(target_os = "linux"))]
impl ShortFolder {
    fn of(folder: &Path) -> io::Result<Self> {
        // The folder for temporary files of a user on macOS has a long path itself.
        let link = Path::new("/tmp").join(format!("circus-{}", uuid::Uuid::new_v4().simple()));
        symlink(std::path::absolute(folder)?, &link)?;
        Ok(Self(link))
    }

    fn path(&self) -> PathBuf {
        self.0.clone()
    }
}

#[cfg(not(target_os = "linux"))]
impl Drop for ShortFolder {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn split(connection: Connection) -> (Reader, Writer) {
    connection.into_split()
}

/// Call this before the program ends. Here the system keeps the last words for the other side.
pub async fn finish(_: &Writer) {}

/// Makes the folder and the ones above it. Only the user can open a new one.
pub fn create_private_folder(folder: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(PRIVATE_FOLDER).create(folder)
}

/// Makes the file or empties it. Only the user can read a new one.
pub fn create_private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create(true).truncate(true).mode(PRIVATE_FILE).open(path)
}

pub fn read_exact_at(file: &File, bytes: &mut [u8], position: u64) -> io::Result<()> {
    file.read_exact_at(bytes, position)
}

pub fn write_all_at(file: &File, bytes: &[u8], position: u64) -> io::Result<()> {
    file.write_all_at(bytes, position)
}

/// Makes the link to the program, or changes it at once.
pub fn point_to_program(program: &Path, link: &Path) -> io::Result<()> {
    let new = link.with_extension("new");
    // A host that was killed here left it.
    let _ = fs::remove_file(&new);
    symlink(program, &new)?;
    fs::rename(new, link)
}

/// Makes the link to another folder of the same place, or changes it at once.
pub fn point_to_folder(name: &str, link: &Path) -> io::Result<()> {
    let next = link.with_file_name("next");
    match fs::remove_file(&next) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    symlink(name, &next)?;
    fs::rename(next, link)
}

/// Makes a link to a folder that can be anywhere.
pub fn link_folder(folder: &Path, link: &Path) -> io::Result<()> {
    symlink(folder, link)
}

/// The name of the folder that the link points to.
pub fn folder_behind(link: &Path) -> Option<String> {
    fs::read_link(link).ok()?.into_os_string().into_string().ok()
}

pub fn is_program(file: &Path) -> bool {
    file.metadata().is_ok_and(|data| data.is_file() && data.permissions().mode() & 0o111 != 0)
}

/// Lets the system start the file, such as a script with a first line for its shell.
pub fn make_program(file: &Path) -> io::Result<()> {
    fs::set_permissions(file, fs::Permissions::from_mode(PROGRAM))
}

pub fn command(program: impl AsRef<OsStr>) -> Command {
    let program = program.as_ref();
    let is_elsewhere = |name: &&str| !name.contains('/') && find_in(folders_in_path(), name).is_none();
    let found = program.to_str().filter(is_elsewhere).and_then(|name| find_in(super::folders_of_agents(), name));
    Command::new(found.as_deref().map_or(program, Path::as_os_str))
}

/// The program with this name in `PATH`, or where an agent has it.
pub fn find_program(name: &str) -> Option<PathBuf> {
    find_in(folders_in_path(), name).or_else(|| find_in(super::folders_of_agents(), name))
}

/// Only on Windows an agent comes through npm.
pub fn folder_of_npm() -> Option<PathBuf> {
    None
}

fn folders_in_path() -> Vec<PathBuf> {
    env::split_paths(&env::var_os("PATH").unwrap_or_default()).collect()
}

fn find_in(folders: Vec<PathBuf>, name: &str) -> Option<PathBuf> {
    folders.into_iter().map(|folder| folder.join(name)).find(|file| is_program(file))
}

/// One of the programs that the system brings.
pub fn system_command(name: &str) -> Command {
    command(name)
}

/// The signals for this program do not reach the command.
pub fn separate(command: &mut Command) -> &mut Command {
    command.process_group(0)
}

/// Asks a separate command and everything that it started to end.
pub fn end_group(process: u32) {
    if let Ok(group) = libc::pid_t::try_from(process) {
        // SAFETY: the call takes only numbers. It fails when the processes are gone already.
        unsafe { libc::killpg(group, libc::SIGTERM) };
    }
}

/// Names the present start of the machine. Empty where the system does not tell it.
#[cfg(not(target_os = "macos"))]
pub fn machine_start() -> String {
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    id.trim().to_owned()
}

/// Names the present start of the machine. Empty where the system does not tell it.
#[cfg(target_os = "macos")]
pub fn machine_start() -> String {
    let mut id = [0_u8; 128];
    let mut length = id.len();
    // SAFETY: the system writes at most `length` bytes into `id` and puts their number into `length`.
    let result = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            id.as_mut_ptr().cast(),
            &raw mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return String::new();
    }
    String::from_utf8_lossy(&id[..length]).trim_end_matches('\0').to_owned()
}

/// Tells when the system or Circus Core ends this program.
pub struct Stop {
    terminate: Signal,
    hang_up: Signal,
}

impl Stop {
    pub fn listen() -> io::Result<Self> {
        Ok(Self { terminate: signal(SignalKind::terminate())?, hang_up: signal(SignalKind::hangup())? })
    }

    pub async fn wait(&mut self) {
        tokio::select! {
            _ = self.terminate.recv() => {}
            _ = self.hang_up.recv() => {}
        }
    }
}

/// Gives every key to the program at once and shows none by itself. Without a terminal it changes nothing.
pub fn take_every_key() {
    let mut settings = MaybeUninit::<libc::termios>::uninit();
    // SAFETY: `tcgetattr` fills the settings if it returns 0, and the other calls only change and use them.
    unsafe {
        if libc::tcgetattr(libc::STDIN_FILENO, settings.as_mut_ptr()) == 0 {
            let mut settings = settings.assume_init();
            libc::cfmakeraw(&raw mut settings);
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw const settings);
        }
    }
}

/// By default, glibc gives each thread a heap of its own. A chat needs much memory for a moment when it opens,
/// each time on another thread, and most of it stays in the heap of that thread. With one heap the next chat uses it
/// again.
pub fn share_one_heap() {
    #[cfg(target_env = "gnu")]
    // SAFETY: `mallopt` only sets a number, and no other thread runs yet.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without a name, messages that waited before a restart would go on without the user.
    #[test]
    fn the_start_of_the_machine_has_a_name() {
        assert!(!machine_start().is_empty());
        assert_eq!(machine_start(), machine_start());
    }

    #[tokio::test]
    async fn a_socket_with_a_long_path_works() {
        let root = env::temp_dir().join(format!("circus-long-{}", uuid::Uuid::now_v7()));
        let folder = root.join("a".repeat(SOCKET_PATH));
        create_private_folder(&folder).unwrap();
        let socket = folder.join("host.sock");

        let listener = listen(&socket).unwrap();
        connect(&socket).await.unwrap();
        listener.accept().await.unwrap();

        fs::remove_dir_all(root).unwrap();
    }
}
