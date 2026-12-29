//! The fake Herdr Core as a program that Windows can start. It runs the script with its own name beside it, or else
//! `fake-core.mjs`. With `--terminal` it is the terminal of one program, because Node.js can neither open a console for a
//! program nor close it.

#[cfg(unix)]
fn main() {
    eprintln!("Only Windows needs this program: the others start the script itself");
}

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.as_slice() {
        [first, terminal, program @ ..] if first == "--terminal" => terminal::run(terminal, program),
        _ => script::run(&arguments),
    }
}

#[cfg(windows)]
mod script {
    use std::{env, io, os::windows::io::AsRawHandle, path::Path, process};

    use windows_sys::Win32::{
        Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
        },
    };

    pub fn run(arguments: &[String]) -> io::Result<()> {
        // The script gets copies of them. The first ones would go on to the terminals, and then the caller waits for
        // the end of the output until the last terminal ends.
        for handle in [io::stdin().as_raw_handle(), io::stdout().as_raw_handle(), io::stderr().as_raw_handle()] {
            // SAFETY: the call only changes a flag of the handle.
            unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
        }
        let program = env::current_exe()?;
        let own = program.with_extension("mjs");
        let common = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-core.mjs");
        let status = process::Command::new("node")
            .arg(if own.exists() { own } else { common })
            .args(arguments)
            .env("FAKE_CORE", &program)
            .env("FAKE_CORE_PARENT", parent().to_string())
            .status()?;
        process::exit(status.code().unwrap_or(1));
    }

    /// The process that started this one.
    fn parent() -> u32 {
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        // SAFETY: the entry knows its size, and the calls only fill it.
        unsafe {
            let all = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            let mut has_more = Process32FirstW(all, &raw mut entry);
            while has_more != 0 {
                if entry.th32ProcessID == process::id() {
                    return entry.th32ParentProcessID;
                }
                has_more = Process32NextW(all, &raw mut entry);
            }
        }
        0
    }
}

#[cfg(windows)]
mod terminal {
    use std::{
        ffi::OsStr,
        fs::{self, OpenOptions},
        io::{self, Read, Write},
        os::windows::io::{AsRawHandle, RawHandle},
        path::Path,
        ptr::{null, null_mut},
        thread,
    };

    use windows_support::wide;
    use windows_sys::Win32::{
        Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_TIMEOUT},
        System::{
            Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON},
            Threading::{
                CreateProcessW, EXTENDED_STARTUPINFO_PRESENT, InitializeProcThreadAttributeList,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
                UpdateProcThreadAttribute, WaitForSingleObject,
            },
        },
    };

    const LOOK_AGAIN_MS: u32 = 10;

    /// Runs the program until its end. The program has a console, as in the real core, but its input and its output
    /// are a pipe and a file: a console would draw the output again in its own way.
    pub fn run(terminal: &str, program: &[String]) -> io::Result<()> {
        let part = |name| format!("{terminal}.{name}");
        let screen = OpenOptions::new().create(true).append(true).open(part("screen"))?;
        let (input, mut keys) = io::pipe()?;
        let console = open_console()?;
        let child = start(console, program, input.as_raw_handle(), screen.as_raw_handle())?;
        drop(input);
        fs::write(part("pid.new"), child.dwProcessId.to_string())?;
        fs::rename(part("pid.new"), part("pid"))?;

        // SAFETY: the handle stays open until the end of this process.
        while unsafe { WaitForSingleObject(child.hProcess, LOOK_AGAIN_MS) } == WAIT_TIMEOUT {
            if let Some(typed) = take(&part("keys")) {
                keys.write_all(&typed)?;
            }
            if Path::new(&part("stop")).exists() {
                fs::remove_file(part("stop"))?;
                // Windows tells the program about the end of its console and gives it some seconds. Old versions
                // return only after that.
                // SAFETY: nobody uses the console after this.
                thread::spawn(move || unsafe { ClosePseudoConsole(console) });
            }
        }
        Ok(())
    }

    /// The content of the file, which goes away. A test can be in the middle of writing it.
    fn take(path: &str) -> Option<Vec<u8>> {
        let content = fs::read(path).ok().filter(|content| !content.is_empty())?;
        fs::remove_file(path).ok()?;
        Some(content)
    }

    fn open_console() -> io::Result<HPCON> {
        let (input, silent) = io::pipe()?;
        let (mut drawn, output) = io::pipe()?;
        let mut console = 0;
        // SAFETY: both handles are open, and the console makes copies of them.
        let result = unsafe {
            CreatePseudoConsole(
                COORD { X: 80, Y: 24 },
                input.as_raw_handle(),
                output.as_raw_handle(),
                0,
                &raw mut console,
            )
        };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
        // A console stops when nobody reads what it draws.
        thread::spawn(move || {
            let mut bytes = [0; 4096];
            while drawn.read(&mut bytes).is_ok_and(|length| length > 0) {}
            drop(silent);
        });
        Ok(console)
    }

    fn start(
        console: HPCON,
        program: &[String],
        input: RawHandle,
        output: RawHandle,
    ) -> io::Result<PROCESS_INFORMATION> {
        let line = program.iter().map(|word| quoted(word)).collect::<Vec<_>>().join(" ");
        let mut line = wide(OsStr::new(&line));
        let mut size = 0;
        let mut child = PROCESS_INFORMATION::default();
        // SAFETY: the list of attributes has the size that Windows asks for and lives until the start is over.
        let started = unsafe {
            for handle in [input, output] {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
            }
            InitializeProcThreadAttributeList(null_mut(), 1, 0, &raw mut size);
            let mut attributes = vec![0_usize; size.div_ceil(size_of::<usize>())];
            let mut startup = STARTUPINFOEXW::default();
            startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup.StartupInfo.hStdInput = input;
            startup.StartupInfo.hStdOutput = output;
            startup.StartupInfo.hStdError = output;
            startup.lpAttributeList = attributes.as_mut_ptr().cast();
            InitializeProcThreadAttributeList(startup.lpAttributeList, 1, 0, &raw mut size);
            UpdateProcThreadAttribute(
                startup.lpAttributeList,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                console as *const _,
                size_of::<HPCON>(),
                null_mut(),
                null(),
            );
            CreateProcessW(
                null(),
                line.as_mut_ptr(),
                null(),
                null(),
                1,
                EXTENDED_STARTUPINFO_PRESENT,
                null(),
                null(),
                &raw const startup.StartupInfo,
                &raw mut child,
            )
        };
        if started == 0 { Err(io::Error::last_os_error()) } else { Ok(child) }
    }

    /// The word as programs of Windows read it. No word of the tests ends with a backslash.
    fn quoted(word: &str) -> String {
        format!("\"{}\"", word.replace('"', "\\\""))
    }
}
