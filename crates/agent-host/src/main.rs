//! The host as a program of its own, for the tests of this crate.

fn main() -> anyhow::Result<()> {
    agent_host::main(std::env::args().skip(1).collect())
}
