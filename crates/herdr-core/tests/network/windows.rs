//! `run`, `exec`, `stream` and `forward` between two cores on Windows.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::Stdio;

use super::*;
use common::alive;

#[test]
fn commands_streams_and_ports_work_between_two_machines() {
    let rt = TestRuntime::new();
    let relay = SelfHostedRelay::start(&rt.handle());
    let a = Session::new();
    let b = Session::new();
    let relay_args = ["--relay", &relay.url, "--ca-sha256", &relay.ca_sha256, "--claim", &relay.claim_token];
    a.json(&[&["network", "new", "--name", "box-a"], &relay_args[..]].concat());
    a.json(&["server", "start"]);
    wait_until("the relay", || a.json(&["network", "status"])["sync_state"] == "connected");
    let invite = a.json(&["invite", "--outbound", "off"]);
    b.json(&["join", invite["token"].as_str().unwrap(), "--name", "box-b"]);
    b.json(&["server", "start"]);
    wait_connected(&a, "box-b");
    assert_eq!(b.hc(&["stream", "--on", "box-a", "hostname"]).status.code(), Some(1), "box-b may not use box-a");

    // Bytes in both directions, the errors and the exit code.
    let copy = b.file(
        "copy.mjs",
        "process.stdin.pipe(process.stdout);\n\
         process.stdin.on('end', () => { process.stderr.write('err'); process.exitCode = 42; });\n",
    );
    let data = [0, 255, 128, 13, 10, 26].repeat(40_000);
    let copied = a.hc_input(&["stream", "--on", "box-b", "--", "node", &copy], &data);
    assert_eq!((copied.status.code(), copied.stderr.as_slice()), (Some(42), b"err".as_slice()));
    assert!(copied.stdout == data, "{} bytes of {}", copied.stdout.len(), data.len());

    // The words and the folder.
    let words =
        ["-e", "console.log(JSON.stringify([process.cwd(), ...process.argv.slice(1)]))", "--", "a  b", "Привет"];
    let folder = b.root.join("Мой проект");
    std::fs::create_dir(&folder).unwrap();
    let there = ["stream", "--on", "box-b", "--cwd", folder.to_str().unwrap(), "--", "node"];
    let told = a.hc(&[&there[..], &words].concat());
    let told: Vec<String> = serde_json::from_slice(&told.stdout).unwrap_or_else(|e| panic!("{e}: {told:?}"));
    assert_eq!(told, [folder.to_str().unwrap(), "a  b", "Привет"]);
    assert_eq!(a.hc(&["stream", "--on", "box-b", "no-such-command-xyz"]).status.code(), Some(1));

    // What a command started ends with the caller.
    let parent = b.file(
        "parent.mjs",
        "import { spawn } from 'node:child_process';\n\
         console.log(spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)']).pid);\n",
    );
    let mut caller = a.cmd().args(["stream", "--on", "box-b", "node", &parent]).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(caller.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let child = line.trim().parse().unwrap();
    assert!(alive(child));
    caller.kill().unwrap();
    caller.wait().unwrap();
    wait_until("the end of the remote child", || !alive(child));

    // A port of box-b on box-a.
    let remote = TcpListener::bind("127.0.0.1:0").unwrap();
    let local = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = local.local_addr().unwrap();
    let ports = format!("{}:{}", addr.port(), remote.local_addr().unwrap().port());
    let args = ["forward", "box-b", &ports];
    assert_eq!(a.hc(&args).status.code(), Some(1), "the port is in use");
    drop(local);
    let mut forward = a.cmd().args(args).stderr(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    let mut log = BufReader::new(forward.stderr.take().unwrap());
    log.read_line(&mut line).unwrap();
    assert!(line.contains(&addr.to_string()), "{line}");
    let mut client = TcpStream::connect(addr).unwrap();
    let (mut server, _) = remote.accept().unwrap();
    assert_eq!(passed(&mut client, &mut server, b"first"), b"first");
    assert_eq!(passed(&mut server, &mut client, b"second"), b"second");

    a.json(&["machine", "rm", "box-b"]);
    wait_until("the end of the forward", || forward.try_wait().unwrap().is_some());
    assert!(TcpStream::connect(addr).is_err());
}

/// Sends the last bytes of one side and gives what the other side read.
fn passed(from: &mut TcpStream, to: &mut TcpStream, bytes: &[u8]) -> Vec<u8> {
    from.write_all(bytes).unwrap();
    from.shutdown(Shutdown::Write).unwrap();
    let mut read = Vec::new();
    to.read_to_end(&mut read).unwrap();
    read
}
