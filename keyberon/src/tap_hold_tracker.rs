//! Tracks tap-hold activation events for external consumers (e.g. TCP broadcast).
//!
//! When the `tap_hold_tracker` feature is enabled, this module stores the
//! coordinate and reason of the most recent hold/tap activation so higher-level code
//! can relay it over the network.  When the feature is disabled the tracker is
//! a zero-sized no-op and all getters return `None`.

#[cfg(feature = "tap_hold_tracker")]
mod inner {
    use crate::layout::{KCoord, WaitingConfig};

    /// Information about a tap-hold key that just transitioned to hold state.
    #[derive(Debug, Clone, Copy)]
    pub struct HoldActivatedInfo {
        /// The key coordinate (row, column).
        pub coord: KCoord,
        /// The decision that triggered this activation, if known.
        pub reason: Option<&'static str>,
    }

    /// Information about a tap-hold key that just triggered its tap action.
    #[derive(Debug, Clone, Copy)]
    pub struct TapActivatedInfo {
        /// The key coordinate (row, column).
        pub coord: KCoord,
        /// The decision that triggered this activation, if known.
        pub reason: Option<&'static str>,
    }

    /// Records the most recent tap-hold activation event.
    #[derive(Debug, Default)]
    pub struct TapHoldTracker {
        hold_activated: Option<HoldActivatedInfo>,
        tap_activated: Option<TapActivatedInfo>,
    }

    impl TapHoldTracker {
        pub(crate) fn set_hold_activated<'a, T: std::fmt::Debug>(
            &mut self,
            coord: KCoord,
            config: &WaitingConfig<'a, T>,
            reason: Option<&'static str>,
        ) {
            if matches!(config, WaitingConfig::HoldTap(..)) {
                self.hold_activated = Some(HoldActivatedInfo { coord, reason });
            }
        }

        pub(crate) fn set_tap_activated<'a, T: std::fmt::Debug>(
            &mut self,
            coord: KCoord,
            config: &WaitingConfig<'a, T>,
            reason: Option<&'static str>,
        ) {
            if matches!(config, WaitingConfig::HoldTap(..)) {
                self.tap_activated = Some(TapActivatedInfo { coord, reason });
            }
        }

        pub fn take_hold_activated(&mut self) -> Option<HoldActivatedInfo> {
            self.hold_activated.take()
        }

        pub fn take_tap_activated(&mut self) -> Option<TapActivatedInfo> {
            self.tap_activated.take()
        }
    }
}

#[cfg(not(feature = "tap_hold_tracker"))]
mod inner {
    use crate::layout::KCoord;

    /// Stub: no coordinate data stored when the feature is disabled.
    #[derive(Debug, Clone, Copy)]
    pub struct HoldActivatedInfo {
        /// The key coordinate (row, column).
        pub coord: KCoord,
        /// The decision that triggered this activation, if known.
        pub reason: Option<&'static str>,
    }

    /// Stub: no coordinate data stored when the feature is disabled.
    #[derive(Debug, Clone, Copy)]
    pub struct TapActivatedInfo {
        /// The key coordinate (row, column).
        pub coord: KCoord,
        /// The decision that triggered this activation, if known.
        pub reason: Option<&'static str>,
    }

    /// Zero-sized no-op tracker when the feature is disabled.
    #[derive(Debug, Default)]
    pub struct TapHoldTracker;

    impl TapHoldTracker {
        #[inline(always)]
        pub fn take_hold_activated(&mut self) -> Option<HoldActivatedInfo> {
            None
        }

        #[inline(always)]
        pub fn take_tap_activated(&mut self) -> Option<TapActivatedInfo> {
            None
        }
    }
}

pub use inner::*;
