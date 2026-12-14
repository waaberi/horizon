//! A single browser canvas for Horizon's WASI client. Window and input events
//! arrive from the DOM on the same async boundary used to wait for redraws.
pub use dpi;
pub use rwh_06 as raw_window_handle;
include!(concat!(env!("OUT_DIR"), "/modules.rs"));

pub mod platform {
    pub mod browser;
    pub use crate::{modifier_supplement, scancode};
}

mod platform_impl;
