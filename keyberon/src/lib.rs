//! This is a fork intended for use by the [kanata keyboard remapper software](https://github.com/jtroo/kanata).
//! Please make contributions to the original project.

pub mod action;
pub mod chord;
#[cfg(feature = "tap_hold_tracker")]
pub mod chord_tap_dance_tracker;
pub mod key_code;
pub mod layout;
pub mod tap_hold_tracker;
