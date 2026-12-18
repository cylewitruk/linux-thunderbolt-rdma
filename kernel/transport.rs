// SPDX-License-Identifier: GPL-2.0
//! Unreliable connected SEND/RECV over Thunderbolt XDomain paths.

mod endpoint;
pub mod frame;
mod path;

use kernel::error::to_result;
use kernel::prelude::*;

module! {
    type: Transport,
    name: "tb_uc",
    authors: ["linux-thunderbolt-rdma contributors"],
    description: "Thunderbolt UC message transport",
    license: "GPL",
}

/// Linux service registration shared by all domains.
struct Transport;

unsafe extern "C" {
    fn uc_register() -> c_int;
    fn uc_unregister();
}

impl kernel::Module for Transport {
    fn init(_: &'static ThisModule) -> Result<Self> {
        // SAFETY: module initialization is serialized and the bridge unwinds errors.
        to_result(unsafe { uc_register() })?;
        #[cfg(uc_loop)]
        pr_info!("software controller ready\n");
        #[cfg(not(uc_loop))]
        pr_info!("AD/FA57 service registered\n");
        Ok(Self)
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        // SAFETY: file_operations.owner pins the module until all clients close.
        unsafe { uc_unregister() };
        pr_info!("service removed\n");
    }
}
