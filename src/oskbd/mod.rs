//! Platform specific code for low level keyboard read/write.

#[cfg(any(target_os = "linux", target_os = "android"))]
mod linux;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub use linux::*;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::*;

#[cfg(any(target_os = "macos", test))]
mod dropped_releases;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(any(
    all(
        not(feature = "simulated_input"),
        feature = "simulated_output",
        not(feature = "passthru_ahk")
    ),
    all(
        feature = "simulated_input",
        not(feature = "simulated_output"),
        not(feature = "passthru_ahk")
    )
))]
mod simulated; // has KbdOut
#[cfg(any(
    all(
        not(feature = "simulated_input"),
        feature = "simulated_output",
        not(feature = "passthru_ahk")
    ),
    all(
        feature = "simulated_input",
        not(feature = "simulated_output"),
        not(feature = "passthru_ahk")
    )
))]
pub use simulated::*;
#[cfg(any(
    all(feature = "simulated_input", feature = "simulated_output"),
    all(
        feature = "simulated_input",
        feature = "simulated_output",
        feature = "passthru_ahk"
    ),
))]
mod sim_passthru; // has KbdOut
#[cfg(any(
    all(feature = "simulated_input", feature = "simulated_output"),
    all(
        feature = "simulated_input",
        feature = "simulated_output",
        feature = "passthru_ahk"
    ),
))]
pub use sim_passthru::*;

pub const HI_RES_SCROLL_UNITS_IN_LO_RES: u16 = 120;

#[cfg(any(target_os = "macos", test))]
mod wheel_notches;
#[cfg(any(target_os = "macos", test))]
pub use wheel_notches::*;

// ------------------ KeyValue --------------------

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum KeyValue {
    Release = 0,
    Press = 1,
    Repeat = 2,
    Tap,
    WakeUp,
}

impl From<i32> for KeyValue {
    fn from(item: i32) -> Self {
        match item {
            0 => Self::Release,
            1 => Self::Press,
            2 => Self::Repeat,
            _ => unreachable!(),
        }
    }
}

impl From<bool> for KeyValue {
    fn from(up: bool) -> Self {
        match up {
            true => Self::Release,
            false => Self::Press,
        }
    }
}

impl From<KeyValue> for bool {
    fn from(val: KeyValue) -> Self {
        matches!(val, KeyValue::Release)
    }
}

use kanata_parser::keys::OsCode;

#[derive(Clone, Copy)]
pub struct KeyEvent {
    pub code: OsCode,
    pub value: KeyValue,
    #[cfg(not(all(target_os = "windows", not(feature = "interception_driver"))))]
    device_id: Option<std::num::NonZeroU8>,
}

#[allow(dead_code, unused)]
impl KeyEvent {
    pub fn new(code: OsCode, value: KeyValue) -> Self {
        Self {
            code,
            value,
            #[cfg(not(all(target_os = "windows", not(feature = "interception_driver"))))]
            device_id: None,
        }
    }

    /// Returns the device ID that produced this event, if known.
    /// Always returns `None` on Windows LLHOOK (which cannot distinguish devices).
    pub fn device_id(&self) -> Option<std::num::NonZeroU8> {
        #[cfg(not(all(target_os = "windows", not(feature = "interception_driver"))))]
        {
            self.device_id
        }
        #[cfg(all(target_os = "windows", not(feature = "interception_driver")))]
        {
            None
        }
    }

    /// Sets the device ID for this event.
    /// No-op on Windows LLHOOK.
    pub fn set_device_id(&mut self, id: Option<std::num::NonZeroU8>) {
        #[cfg(not(all(target_os = "windows", not(feature = "interception_driver"))))]
        {
            self.device_id = id;
        }
    }
}

use core::fmt;
impl fmt::Display for KeyEvent {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        use kanata_keyberon::key_code::KeyCode;
        let direction = match self.value {
            KeyValue::Press => "↓",
            KeyValue::Release => "↑",
            KeyValue::Repeat => "⟳",
            KeyValue::Tap => "↕",
            KeyValue::WakeUp => "!",
        };
        let key_name = KeyCode::from(self.code);
        write!(f, "{direction}{key_name:?}")
    }
}

impl fmt::Debug for KeyEvent {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("KeyEvent")
            .field(
                "code",
                &format_args!("{:?} ({})", self.code, self.code.as_u16()),
            )
            .field("value", &self.value)
            .finish()
    }
}
