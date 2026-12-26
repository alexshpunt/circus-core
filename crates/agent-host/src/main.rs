//! The host as a program of its own, for the tests of this crate.

#[cfg(unix)]
fn main() -> anyhow::Result<()> {
    agent_host::main(std::env::args().skip(1).collect())
}

#[cfg(not(unix))]
fn main() {}
