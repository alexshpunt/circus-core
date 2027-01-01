//! Connections over named pipes. They behave like Unix sockets: a file stands for each listener, so a program finds it
//! by its path, can give it another name and can remove it. The file has the name of the pipe.

#[cfg(test)]
mod tests;

use std::{
    fs,
    io::{self, Read},
    mem,
    os::windows::io::{AsRawHandle, RawHandle},
    path::{Path, PathBuf},
    pin::Pin,
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, ready},
    thread,
    time::Duration,
};

use axum::serve;
use futures_util::task::AtomicWaker;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions},
    sync::oneshot,
    time::{Instant, sleep, timeout},
};
use uuid::Uuid;
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_BUSY, GetLastError},
    Storage::FileSystem::{FlushFileBuffers, ReadFile},
    System::{
        IO::{GetOverlappedResult, OVERLAPPED},
        Threading::CreateEventW,
    },
};

const PIPES: &str = r"\\.\pipe\";
const LOOK_AGAIN: Duration = Duration::from_millis(10);
/// How long a listener may need for the connections before this one.
const BUSY_LIMIT: Duration = Duration::from_secs(10);
/// How long the other side may need to read the last words.
const LAST_WORDS_LIMIT: Duration = Duration::from_secs(10);

pub struct Listener {
    name: PathBuf,
    /// Waits for the next connection.
    next: NamedPipeServer,
}

/// Takes the place of a program that was killed and left its file. Circus Core gives the name of a pipe without a file.
pub fn listen(socket: &Path) -> io::Result<Listener> {
    if is_pipe(socket) {
        return Listener::open(socket.to_owned());
    }
    let name = format!("{PIPES}circus-{}", Uuid::now_v7().simple());
    let listener = Listener::open(name.clone().into())?;
    // Nobody may read a part of the name.
    let new = socket.with_extension("sock-new");
    fs::write(&new, name)?;
    fs::rename(new, socket)?;
    Ok(listener)
}

pub async fn connect(socket: &Path) -> io::Result<Connection> {
    let name = if is_pipe(socket) { socket.to_owned() } else { fs::read_to_string(socket)?.into() };
    let end = Instant::now() + BUSY_LIMIT;
    loop {
        match ClientOptions::new().open(&name) {
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && Instant::now() < end => {
                sleep(LOOK_AGAIN).await;
            }
            opened => return Ok(Connection::new(End::Client(opened?))),
        }
    }
}

fn is_pipe(path: &Path) -> bool {
    path.to_str().is_some_and(|path| path.starts_with(PIPES))
}

impl Listener {
    fn open(name: PathBuf) -> io::Result<Self> {
        let next = instance(&name, true)?;
        Ok(Self { name, next })
    }

    /// Loses no connection if the caller stops to wait.
    pub async fn accept(&mut self) -> io::Result<(Connection, ())> {
        let connected = self.next.connect().await;
        // If this fails, the next call finds the same connection.
        let next = instance(&self.name, false)?;
        let pipe = mem::replace(&mut self.next, next);
        let end = match connected {
            Ok(()) => End::Server(pipe),
            // The other side is gone already, and its words are still there.
            Err(_) => End::Gone(Mutex::new(io::Cursor::new(words_left_in(&pipe)))),
        };
        Ok((Connection::new(end), ()))
    }
}

fn instance(name: &Path, is_first: bool) -> io::Result<NamedPipeServer> {
    let security = windows_support::pipe_security()?;
    let mut options = ServerOptions::new();
    options.first_pipe_instance(is_first).reject_remote_clients(true);
    // SAFETY: the attributes live as long as the program.
    unsafe { options.create_with_security_attributes_raw(name, security.cast_mut().cast()) }
}

/// Reads a pipe whose other side is gone, so nothing here waits. The runtime cannot do it: it reads only a pipe that
/// somebody connected to in its presence.
fn words_left_in(pipe: &NamedPipeServer) -> Vec<u8> {
    let mut words = Vec::new();
    let mut part = [0; 4096];
    // SAFETY: the calls get valid places, and each read is over before the next step. The lowest bit of the event keeps
    // the end of the read from the runtime.
    unsafe {
        let event = CreateEventW(null(), 1, 0, null());
        loop {
            let mut read = OVERLAPPED { hEvent: event.map_addr(|address| address | 1), ..Default::default() };
            let mut length = 0;
            let handle = pipe.as_raw_handle();
            let started = ReadFile(handle, part.as_mut_ptr(), part.len() as u32, null_mut(), &raw mut read);
            let waits = started != 0 || GetLastError() == ERROR_IO_PENDING;
            if !waits || GetOverlappedResult(handle, &raw const read, &raw mut length, 1) == 0 || length == 0 {
                break;
            }
            words.extend_from_slice(&part[..length as usize]);
        }
        CloseHandle(event);
    }
    words
}

impl serve::Listener for Listener {
    type Io = Connection;
    type Addr = ();

    async fn accept(&mut self) -> (Connection, ()) {
        loop {
            match Listener::accept(self).await {
                Ok(accepted) => return accepted,
                // Such as in a moment with too much work.
                Err(_) => sleep(Duration::from_secs(1)).await,
            }
        }
    }

    fn local_addr(&self) -> io::Result<()> {
        Ok(())
    }
}

enum End {
    Server(NamedPipeServer),
    Client(NamedPipeClient),
    /// The other side was gone before anybody listened. These are its words.
    Gone(Mutex<io::Cursor<Vec<u8>>>),
}

/// Calls the same method of both kinds, or does the last thing if the other side is gone.
macro_rules! of {
    ($end:expr, $pipe:ident => $call:expr, $words:ident => $gone:expr) => {
        match $end {
            End::Server($pipe) => $call,
            End::Client($pipe) => $call,
            End::Gone($words) => $gone,
        }
    };
}

struct Pipe {
    end: End,
    /// A pipe has no end of one direction. Without its writer, the reader of this side ends too, and so the pipe.
    is_closed: AtomicBool,
    reader: AtomicWaker,
}

impl Pipe {
    fn poll_read(&self, context: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        self.reader.register(context.waker());
        loop {
            if self.is_closed.load(Ordering::Acquire) || buffer.remaining() == 0 {
                return Poll::Ready(Ok(()));
            }
            ready!(of!(&self.end, pipe => pipe.poll_read_ready(context), _words => Poll::Ready(Ok(()))))?;
            let place = buffer.initialize_unfilled();
            let read = of!(&self.end, pipe => pipe.try_read(place), words => {
                words.lock().expect("no code panics while it reads").read(place)
            });
            match read {
                Ok(length) => {
                    buffer.advance(length);
                    return Poll::Ready(Ok(()));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return Poll::Ready(Ok(())),
                Err(error) => return Poll::Ready(Err(error)),
            }
        }
    }

    fn poll_write(&self, context: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        loop {
            let gone = || io::Error::from(io::ErrorKind::BrokenPipe);
            ready!(of!(&self.end, pipe => pipe.poll_write_ready(context), _words => Poll::Ready(Err(gone()))))?;
            match of!(&self.end, pipe => pipe.try_write(bytes), _words => Err(gone())) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                written => return Poll::Ready(written),
            }
        }
    }

    fn close(&self) {
        self.is_closed.store(true, Ordering::Release);
        self.reader.wake();
    }

    fn handle(&self) -> RawHandle {
        of!(&self.end, pipe => pipe.as_raw_handle(), _words => null_mut())
    }
}

/// Both directions in one value.
pub struct Connection(Arc<Pipe>);

pub struct Reader(Arc<Pipe>);

/// The connection ends when this value drops. The other side still gets what was written.
pub struct Writer(Arc<Pipe>);

impl Connection {
    fn new(end: End) -> Self {
        Self(Arc::new(Pipe { end, is_closed: AtomicBool::new(false), reader: AtomicWaker::new() }))
    }
}

pub fn split(Connection(pipe): Connection) -> (Reader, Writer) {
    (Reader(pipe.clone()), Writer(pipe))
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Call this before the program ends: with the program, Windows forgets what the other side did not read yet.
pub async fn finish(writer: &Writer) {
    let pipe = writer.0.clone();
    let (sender, read) = oneshot::channel();
    // A thread of its own, because the runtime would wait for a blocked call at its end.
    thread::spawn(move || {
        // SAFETY: the handle stays open as long as `pipe`. An error means that the other side is gone.
        unsafe { FlushFileBuffers(pipe.handle()) };
        let _ = sender.send(());
    });
    let _ = timeout(LAST_WORDS_LIMIT, read).await;
}

impl AsyncRead for Connection {
    fn poll_read(self: Pin<&mut Self>, context: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        self.0.poll_read(context, buffer)
    }
}

impl AsyncRead for Reader {
    fn poll_read(self: Pin<&mut Self>, context: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        self.0.poll_read(context, buffer)
    }
}

impl AsyncWrite for Connection {
    fn poll_write(self: Pin<&mut Self>, context: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        self.0.poll_write(context, bytes)
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Writer {
    fn poll_write(self: Pin<&mut Self>, context: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        self.0.poll_write(context, bytes)
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    /// The other side sees the end, as after the drop.
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.0.close();
        Poll::Ready(Ok(()))
    }
}
