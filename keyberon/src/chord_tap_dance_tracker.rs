//! Records the chord and tap-dance actions selected during a layout tick.

use crate::action::Action;
use crate::key_code::KEY_MAX;
use crate::layout::{KCoord, QUEUE_SIZE, REAL_KEY_ROW};

#[derive(Debug)]
pub struct ChordResolution<'a, T> {
    pub keys: heapless::Vec<u16, QUEUE_SIZE>,
    pub action: &'a Action<'a, T>,
}

#[derive(Debug)]
pub struct TapDanceResolution<'a, T> {
    pub key: u16,
    pub tap_count: u16,
    pub action: &'a Action<'a, T>,
}

#[derive(Debug)]
pub struct ChordTapDanceTracker<'a, T> {
    enabled: bool,
    chord: Option<ChordResolution<'a, T>>,
    tap_dance: Option<TapDanceResolution<'a, T>>,
}

impl<'a, T> ChordTapDanceTracker<'a, T> {
    pub(crate) const fn new() -> Self {
        Self {
            enabled: false,
            chord: None,
            tap_dance: None,
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.chord = None;
            self.tap_dance = None;
        }
    }

    pub(crate) fn record_chord(
        &mut self,
        keys: impl Iterator<Item = u16>,
        action: &'a Action<'a, T>,
    ) {
        if self.enabled {
            let keys = keys
                .take(QUEUE_SIZE)
                .collect::<heapless::Vec<_, QUEUE_SIZE>>();
            if !keys.is_empty() {
                self.chord = Some(ChordResolution { keys, action });
            }
        }
    }

    pub(crate) fn record_tap_dance(
        &mut self,
        (row, key): KCoord,
        tap_count: u16,
        action: &'a Action<'a, T>,
    ) {
        if self.enabled && row == REAL_KEY_ROW && key < KEY_MAX {
            self.tap_dance = Some(TapDanceResolution {
                key,
                tap_count,
                action,
            });
        }
    }

    pub fn take_chord(&mut self) -> Option<ChordResolution<'a, T>> {
        self.chord.take()
    }

    pub fn take_tap_dance(&mut self) -> Option<TapDanceResolution<'a, T>> {
        self.tap_dance.take()
    }
}
