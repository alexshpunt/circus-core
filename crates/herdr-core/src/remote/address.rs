//! The address inside a refusal from another machine.

use super::localize_in;
use crate::rpc::RpcError;
use crate::runtime::Core;
use serde_json::json;

pub(super) fn localize_error(core: &Core, name: &str, mut error: RpcError) -> RpcError {
    if let Some(refusal) = error.live_child.as_deref_mut() {
        let address = &mut refusal.blocker.terminal;
        let here = localize_in(core, &core.lock(), name, &[], json!({"terminal": address}));
        if let Some(here) = here["terminal"].as_str() {
            *address = here.into();
        }
    }
    error
}
