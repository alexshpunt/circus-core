//! `circus agents`: the way for a window to the agent host, here or on another machine, and the commands with which
//! agents follow helpers. The built-in extension Helpers starts them.

mod helpers;

pub(super) use helpers::{ask_host, claim, close, give_back, last, release, rename};

use super::*;
use crate::attach::read_frame;
use crate::platform::console;
use crate::wire;
use std::io::{BufRead, BufReader, Write};
use std::sync::{Arc, Condvar, Mutex};

const PIECE: usize = 64 << 10;

/// Copies bytes between stdin/stdout and the agent host until one side ends.
pub(super) fn connect_agents(paths: &Paths, on: Option<&str>) -> Result<(), RpcError> {
    let host = call(paths, "agents.start", json!({"on": on}))?;
    match on {
        None => through_socket(host["socket"].as_str().unwrap_or_default()),
        Some(machine) => through_machine(paths, machine, host["program"].as_str().unwrap_or_default()),
    }
}

fn lost(error: impl std::fmt::Display) -> RpcError {
    RpcError::new("unavailable", format!("lost the agent host: {error}"), "run the command again")
}

fn through_socket(socket: &str) -> Result<(), RpcError> {
    let host = crate::platform::connect(std::path::Path::new(socket)).map_err(lost)?;
    let mut to_host = host.try_clone().map_err(lost)?;
    std::thread::spawn(move || {
        // An error means that the host is gone, and the loop below ends too.
        let _ = std::io::copy(&mut *console::stdin(), &mut to_host);
        let _ = to_host.shutdown(std::net::Shutdown::Write);
    });
    let mut out = console::stdout();
    let mut piece = vec![0; PIECE];
    while let Ok(n @ 1..) = (&host).read(&mut piece) {
        // Whoever read this is gone.
        if out.write_all(&piece[..n]).is_err() {
            break;
        }
    }
    Ok(())
}

/// How many bytes the machine still takes.
type Credit = Arc<(Mutex<usize>, Condvar)>;

/// Runs this same command there as a stream of the core, so everything shares the core's connection to the machine.
fn through_machine(paths: &Paths, machine: &str, program: &str) -> Result<(), RpcError> {
    let stream = client::connect_or_start(paths)?;
    let mut frames = BufReader::new(stream.try_clone().map_err(lost)?);
    (&stream)
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"hello\",\"params\":{\"framed\":true}}\n")
        .map_err(lost)?;
    frames.read_line(&mut String::new()).map_err(lost)?;

    let argv = [program, "agents", "connect"];
    let request =
        json!({"jsonrpc": "2.0", "id": 1, "method": "machine.exec_stream", "params": {"argv": argv, "on": machine}});
    (&stream).write_all(&wire::encode(0, wire::DATA, request.to_string().as_bytes())).map_err(lost)?;
    let closed = || lost("the core closed the connection");
    let reply = loop {
        // Nothing comes on the stream before the reply that names it.
        let (channel, kind, payload) = read_frame(&mut frames).ok_or_else(closed)?;
        if (channel, kind) == (0, wire::DATA) {
            break serde_json::from_slice::<Value>(&payload).map_err(lost)?;
        }
    };
    if let Some(error) = reply.get("error") {
        return Err(RpcError::from_json(error));
    }
    let channel = reply["result"]["channel"].as_u64().ok_or_else(|| lost("the reply has no channel"))? as u32;

    let credit: Credit = Arc::new((Mutex::new(wire::WINDOW), Condvar::new()));
    let writer = Arc::new(Mutex::new(stream));
    let send = move |kind: u8, payload: &[u8]| {
        let mut writer = writer.lock().unwrap_or_else(|p| p.into_inner());
        writer.write_all(&wire::encode(channel, kind, payload))
    };
    let (input, left) = (send.clone(), credit.clone());
    // An error means that the core is gone, and the loop below ends too.
    std::thread::spawn(move || drop(send_input(&left, input)));

    let mut out = console::stdout();
    while let Some((of, kind, payload)) = read_frame(&mut frames) {
        match kind {
            _ if of != channel => {}
            wire::DATA => {
                // Whoever read this is gone.
                if out.write_all(&payload).is_err() {
                    return Ok(());
                }
                send(wire::CREDIT, &(payload.len() as u32).to_le_bytes()).map_err(lost)?;
            }
            wire::CREDIT => {
                let more = <[u8; 4]>::try_from(payload.as_slice()).map_or(0, u32::from_le_bytes) as usize;
                *credit.0.lock().unwrap_or_else(|p| p.into_inner()) += more;
                credit.1.notify_one();
            }
            wire::CLOSE => return ended(&serde_json::from_slice(&payload).unwrap_or_default()),
            _ => {}
        }
    }
    Err(closed())
}

/// Sends stdin as the machine takes it, then an empty piece as its end.
fn send_input(credit: &Credit, send: impl Fn(u8, &[u8]) -> std::io::Result<()>) -> std::io::Result<()> {
    let mut stdin = console::stdin();
    let mut piece = vec![0; PIECE];
    loop {
        let n = stdin.read(&mut piece)?;
        let left = credit.0.lock().unwrap_or_else(|p| p.into_inner());
        let mut left = credit.1.wait_while(left, |left| *left < n).unwrap_or_else(|p| p.into_inner());
        *left -= n;
        drop(left);
        send(wire::DATA, &piece[..n])?;
        if n == 0 {
            return Ok(());
        }
    }
}

fn ended(reason: &Value) -> Result<(), RpcError> {
    if reason["code"] == 0 {
        return Ok(());
    }
    let said =
        [&reason["error"], &reason["stderr"]].into_iter().filter_map(Value::as_str).find(|text| !text.is_empty());
    Err(lost(said.unwrap_or("the stream ended").trim()))
}
