//! Runs a program in place of this one, as `exec` does on Unix.

use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::os::windows::io::{AsHandle, AsRawHandle};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

const LOOK_AGAIN: Duration = Duration::from_millis(5);
const MAX_HANDLE: usize = 0x4_0000;

/// Runs the program with the input and output of this one and gives its exit code. On Unix it replaces this process.
///
/// On Windows, what the program leaves in the background also gets its output, even if it asked for none. A caller that
/// reads until the end of the output would then wait for that background process. So the program gets pipes of this
/// process, which ends with it, and nothing else that this process got from its callers.
pub fn run_in_place(command: &mut Command) -> io::Result<i32> {
    keep_handles_from_programs();
    let is_piped = [io::stdout().is_terminal(), io::stderr().is_terminal()].map(|is_terminal| !is_terminal);
    let output = |is_piped| if is_piped { Stdio::piped() } else { Stdio::inherit() };
    let mut child = command.stdout(output(is_piped[0])).stderr(output(is_piped[1])).spawn()?;

    let has_ended = Arc::new(AtomicBool::new(false));
    let pass = |source: File, target: Box<dyn Write + Send>| {
        let has_ended = Arc::clone(&has_ended);
        thread::spawn(move || pass_on(source, target, &has_ended))
    };
    let printed = child.stdout.take().map(|pipe| pass(into_file(pipe), Box::new(io::stdout())));
    let errors = child.stderr.take().map(|pipe| pass(into_file(pipe), Box::new(io::stderr())));

    let status = child.wait();
    has_ended.store(true, Ordering::Release);
    for thread in [printed, errors].into_iter().flatten() {
        // A failed write means that the caller does not read any more.
        let _ = thread.join();
    }
    Ok(status?.code().unwrap_or(1))
}

/// Without this, a program gets each handle that this process got, also the output of a caller of the caller, which
/// nobody here knows. The three streams of the program are copies that the start makes, so they still reach it.
fn keep_handles_from_programs() {
    let mut left = 0;
    // SAFETY: the pointer is valid. This process is new and has one thread that opens handles, this one.
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut left) };
    // Handles are multiples of 4 from a table that Windows fills from its start. The limit is only for a table with
    // large gaps.
    for value in (4..MAX_HANDLE).step_by(4) {
        if left == 0 {
            break;
        }
        // SAFETY: a number that is no handle gives an error and does nothing.
        let is_handle = unsafe { SetHandleInformation(value as HANDLE, HANDLE_FLAG_INHERIT, 0) } != 0;
        left -= u32::from(is_handle);
    }
}

fn into_file(pipe: impl Into<std::os::windows::io::OwnedHandle>) -> File {
    File::from(pipe.into())
}

/// Ends at the end of the pipe, or when it is empty after the end of the program.
fn pass_on(mut source: File, mut target: Box<dyn Write + Send>, has_ended: &AtomicBool) -> io::Result<()> {
    let mut bytes = vec![0; 64 * 1024];
    loop {
        // What the program wrote before its end is in the pipe already, so look at the end first.
        let is_last = has_ended.load(Ordering::Acquire);
        match waiting_bytes(&source) {
            None => return Ok(()),
            Some(0) if is_last => return Ok(()),
            Some(0) => thread::sleep(LOOK_AGAIN),
            Some(_) => {
                let count = source.read(&mut bytes)?;
                target.write_all(&bytes[..count])?;
                target.flush()?;
            }
        }
    }
}

/// `None` if nobody can write to the pipe any more.
fn waiting_bytes(pipe: &impl AsHandle) -> Option<u32> {
    let mut count = 0;
    let pipe = pipe.as_handle().as_raw_handle() as HANDLE;
    let is_open =
        unsafe { PeekNamedPipe(pipe, std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut count, std::ptr::null_mut()) };
    (is_open != 0).then_some(count)
}
