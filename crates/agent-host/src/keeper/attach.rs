//! A window in the terminal of a command: what the core sends to a viewer, and the keys and sizes of the window.
//!
//! The frames are those of the core without the channel: the kind in one byte, the length of the rest as u32 LE, and
//! the rest. The core paints the whole screen with its history at the start, so a window that lost its connection clears
//! its screen and attaches again.

use std::{convert::Infallible, io, pin::pin, process::Stdio};

use anyhow::{Context, Result, ensure};
use axum::body::{Body, Bytes};
use futures_util::{Stream, StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
    sync::mpsc,
};

use super::core::Core;

/// Of the frames of the core, see its API.
const DATA: u8 = 0;
const CREDIT: u8 = 1;
const CLOSE: u8 = 2;
const RESIZE: u8 = 3;
const FOCUS: u8 = 4;
const AUTOMATIC_INPUT: u8 = 6;
/// Only with the feature below. Without it this number has another meaning.
const SIZE_CONTROL: u8 = 7;
const FROM_WINDOW: [u8; 6] = [DATA, CREDIT, CLOSE, RESIZE, FOCUS, AUTOMATIC_INPUT];

const HISTORY_LINES: usize = 10_000;
const LONGEST_FRAME: usize = 16 * 1024 * 1024;
/// The core sends at most 256 KB that the window has not consumed, so this is only for the order of the work.
const WAITING_FRAMES: usize = 16;
/// The channel of the core for requests and their answers.
const REQUESTS: u32 = 0;

/// In cells.
#[derive(Clone, Copy, Deserialize)]
pub struct Size {
    cols: u16,
    rows: u16,
}

/// What a window gets of a terminal.
pub enum View {
    Live(Box<Attachment>),
    /// The core keeps only the text of a program that ended.
    Ended(String),
}

impl View {
    pub(super) async fn open(core: &Core, terminal: &str, size: Size) -> Result<Self> {
        Ok(match Attachment::open(core, terminal, size).await? {
            Some(attachment) => Self::Live(Box::new(attachment)),
            None => Self::Ended(core.read(terminal).await?),
        })
    }

    pub fn show(self, from_window: Body) -> Body {
        match self {
            Self::Live(attachment) => Body::from_stream(attachment.pass(from_window)),
            Self::Ended(text) => {
                // A screen needs the carriage return too.
                let text = text.replace('\n', "\r\n");
                let end = json!({ "reason": "exited" }).to_string();
                Body::from([frame(DATA, text.as_bytes()), frame(CLOSE, end.as_bytes())].concat())
            }
        }
    }
}

pub struct Attachment {
    // The connection ends with it.
    process: Child,
    keys: ChildStdin,
    output: BufReader<ChildStdout>,
    channel: u32,
    has_sizes: bool,
    has_automatic_input: bool,
}

struct Frame {
    channel: u32,
    kind: u8,
    payload: Vec<u8>,
}

impl Attachment {
    /// Nothing if the program ended.
    async fn open(core: &Core, terminal: &str, size: Size) -> Result<Option<Self>> {
        let mut process = core.connect().stderr(Stdio::null()).spawn().context("connect to Circus Core")?;
        let mut keys = process.stdin.take().expect("the input is a pipe");
        let mut output = BufReader::new(process.stdout.take().expect("the output is a pipe"));

        let hello = json!({ "jsonrpc": "2.0", "id": 1, "method": "hello", "params": { "framed": true } });
        keys.write_all(format!("{hello}\n").as_bytes()).await?;
        let mut greeting = String::new();
        output.read_line(&mut greeting).await?;
        result_of(&serde_json::from_str(&greeting).context("read the greeting of Circus Core")?)?;

        let Size { cols, rows } = size;
        let viewer = json!({
            "terminal": terminal, "cols": cols, "rows": rows, "history": HISTORY_LINES, "size_control": true,
        });
        let attach = json!({ "jsonrpc": "2.0", "id": 2, "method": "terminal.attach", "params": viewer });
        write_frame(&mut keys, REQUESTS, DATA, attach.to_string().as_bytes()).await?;
        let answer = loop {
            let Frame { channel, payload, .. } = read_frame(&mut output).await?;
            // The core can tell its news before the answer.
            let message: Value = if channel == REQUESTS { serde_json::from_slice(&payload)? } else { Value::Null };
            if message["id"] == 2 {
                break message;
            }
        };
        if answer["error"]["data"]["kind"] == "finished" {
            return Ok(None);
        }
        let attached = result_of(&answer)?;
        let channel = attached["channel"].as_u64().and_then(|channel| channel.try_into().ok());
        Ok(Some(Self {
            process,
            keys,
            output,
            channel: channel.context("Circus Core gave no channel")?,
            has_sizes: attached["size_control"] == true,
            has_automatic_input: attached["automatic_input"] == true,
        }))
    }

    /// Passes the frames until the terminal ends or one of the sides leaves. Only the first of these ends with CLOSE.
    fn pass(self, from_window: Body) -> impl Stream<Item = Result<Bytes, Infallible>> + use<> {
        let (send, receive) = mpsc::channel(WAITING_FRAMES);
        tokio::spawn(async move {
            let Self { process: _process, mut keys, mut output, channel, has_sizes, has_automatic_input } = self;
            // The end of either is the end of both, and the reason is the same for the window: it attaches again.
            tokio::select! {
                _ = pass_output(&mut output, channel, has_sizes, &send) => {}
                _ = pass_keys(from_window, channel, has_automatic_input, &mut keys) => {}
                () = send.closed() => {}
            }
        });
        stream::unfold(receive, async |mut receive| Some((Ok(receive.recv().await?), receive)))
    }
}

async fn pass_output(
    output: &mut BufReader<ChildStdout>,
    channel: u32,
    has_sizes: bool,
    window: &mpsc::Sender<Bytes>,
) -> Result<()> {
    loop {
        let frame = read_frame(output).await?;
        let is_known = matches!(frame.kind, DATA | CLOSE) || (frame.kind == SIZE_CONTROL && has_sizes);
        if frame.channel != channel || !is_known {
            continue;
        }
        window.send(self::frame(frame.kind, &frame.payload).into()).await?;
        if frame.kind == CLOSE {
            return Ok(());
        }
    }
}

async fn pass_keys(from_window: Body, channel: u32, has_automatic_input: bool, keys: &mut ChildStdin) -> Result<()> {
    let mut parts = pin!(from_window.into_data_stream());
    let mut waiting = Vec::new();
    while let Some(part) = parts.next().await {
        waiting.extend_from_slice(&part?);
        while let Some((kind, payload, end)) = first_frame(&waiting)? {
            ensure!(FROM_WINDOW.contains(&kind), "a window sent a frame of the kind {kind}");
            // The core of another machine can be older and would lose it.
            let kind = if kind == AUTOMATIC_INPUT && !has_automatic_input { DATA } else { kind };
            write_frame(keys, channel, kind, payload).await?;
            waiting.drain(..end);
        }
    }
    Ok(())
}

/// The kind, the payload and the end of the first frame, once it is complete.
fn first_frame(bytes: &[u8]) -> Result<Option<(u8, &[u8], usize)>> {
    let Some((&[kind, ref length @ ..], rest)) = bytes.split_first_chunk::<5>() else {
        return Ok(None);
    };
    let length = checked(u32::from_le_bytes(*length))?;
    Ok(rest.get(..length).map(|payload| (kind, payload, 5 + length)))
}

fn checked(length: u32) -> Result<usize> {
    let length = usize::try_from(length)?;
    ensure!(length <= LONGEST_FRAME, "a frame has {length} bytes");
    Ok(length)
}

fn head_of(kind: u8, payload: &[u8]) -> [u8; 5] {
    let length = u32::try_from(payload.len()).expect("a frame is shorter than 16 MB");
    let [a, b, c, d] = length.to_le_bytes();
    [kind, a, b, c, d]
}

fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    [&head_of(kind, payload)[..], payload].concat()
}

async fn read_frame(output: &mut BufReader<ChildStdout>) -> Result<Frame> {
    let channel = output.read_u32_le().await?;
    let kind = output.read_u8().await?;
    let mut payload = vec![0; checked(output.read_u32_le().await?)?];
    output.read_exact(&mut payload).await?;
    Ok(Frame { channel, kind, payload })
}

async fn write_frame(keys: &mut ChildStdin, channel: u32, kind: u8, payload: &[u8]) -> io::Result<()> {
    keys.write_all(&[&channel.to_le_bytes()[..], &frame(kind, payload)].concat()).await?;
    keys.flush().await
}

fn result_of(answer: &Value) -> Result<&Value> {
    ensure!(answer["error"].is_null(), "Circus Core refused: {}", answer["error"]["message"]);
    Ok(&answer["result"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_waits_for_its_last_byte() {
        let frame = frame(DATA, b"ls\r");
        for end in 0..frame.len() {
            assert_eq!(first_frame(&frame[..end]).unwrap(), None);
        }
        let more = [&frame[..], &frame[..2]].concat();
        assert_eq!(first_frame(&more).unwrap(), Some((DATA, &b"ls\r"[..], frame.len())));
    }

    #[test]
    fn a_length_that_no_window_sends_is_an_error() {
        assert!(first_frame(&[DATA, 255, 255, 255, 255]).is_err());
    }
}
