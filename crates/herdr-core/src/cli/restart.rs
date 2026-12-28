//! Commands that wait go on after the core restarted.

use super::*;
use std::time::Instant;

/// A call that waits, up to `timeout` seconds. When a restart cuts it off, `again` gives the call
/// that waits on for the seconds that are left. That call must not start or send anything.
pub(super) fn see_through(
    paths: &Paths,
    timeout: Option<f64>,
    method: &str,
    params: Value,
    again: impl Fn(f64) -> (&'static str, Value),
) -> Result<Value, RpcError> {
    let limit = timeout.or(crate::config::delivery(&paths.config).wait_timeout).unwrap_or(180.0);
    let begun = Instant::now();
    let mut reply = client::call(&client::connect_or_start(paths)?, method, params);
    loop {
        let Err(err) = reply else { return reply };
        let left = limit - begun.elapsed().as_secs_f64();
        let core = if client::was_cut_off(&err) && left > 0.0 { client::reconnect(paths) } else { None };
        let Some(core) = core else { return Err(client::explain_closed(paths, method, err)) };
        let (next, params) = again(left);
        reply = client::call(&core, next, params);
        // The run did not get as far as a terminal, or this core is too old to wait on for it.
        let unknown = |err: &RpcError| matches!(err.kind.as_str(), "not_found" | "unknown_method");
        if next != method && reply.as_ref().is_err_and(unknown) {
            return Err(client::restarted(method));
        }
    }
}
