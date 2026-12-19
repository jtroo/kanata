use kanata_keyberon::action::HoldTapDecision;
use kanata_keyberon::layout::{Event, KCoord, QueuedIter, REAL_KEY_ROW, WaitingAction};

use crate::keys::OsCode;

use super::alloc::Allocations;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Hand {
    Left,
    Right,
    Neutral,
}

/// Compact mapping from key codes to hand assignments.
/// Stores only keys that have an explicit left/right assignment;
/// any key not present is treated as `Hand::Neutral`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HandMap {
    pub(crate) keys: &'static [u16],
    pub(crate) hands: &'static [Hand],
}

impl HandMap {
    pub(crate) fn get(&self, key_code: u16) -> Hand {
        self.keys
            .iter()
            .position(|&k| k == key_code)
            .map(|i| self.hands[i])
            .unwrap_or(Hand::Neutral)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum DecisionBehavior {
    Tap,
    Hold,
    Ignore,
}

/// The function-trait object stored inside `HoldTapConfig::CustomWithReason`.
pub(crate) type CustomTapHoldFn = dyn Fn(QueuedIter, KCoord) -> HoldTapDecision + Send + Sync;

/// Returns a closure that can be used in `HoldTapConfig::CustomWithReason`, which will return early with a
/// Tap action in the case that any of `keys` are pressed. Otherwise it behaves as
/// `HoldTapConfig::PermissiveHold` would.
pub(crate) fn custom_tap_hold_release(
    keys: &[OsCode],
    a: &Allocations,
) -> &'static CustomTapHoldFn {
    let keys = a.sref_vec(Vec::from_iter(keys.iter().copied()));
    a.sref(
        move |mut queued: QueuedIter, _coord: KCoord| -> HoldTapDecision {
            while let Some(q) = queued.next() {
                if q.event().is_press() {
                    let (i, j) = q.event().coord();
                    // If any key matches the input, do a tap right away.
                    if i == REAL_KEY_ROW && keys.iter().copied().map(u16::from).any(|j2| j2 == j) {
                        return (Some((WaitingAction::Tap, "custom-tap-keys")), false);
                    }
                    // Otherwise do the PermissiveHold algorithm.
                    let target = Event::Release(i, j);
                    if queued.clone().copied().any(|q| q.event() == target) {
                        return (Some((WaitingAction::Hold, "permissive-hold")), false);
                    }
                }
            }
            (None, false)
        },
    )
}

/// Returns a closure that can be used in `HoldTapConfig::CustomWithReason`, which will return early with a
/// Tap action in the case that any of `keys_press_then_release_trigger_tap` are pressed and
/// released, or if any in `keys_press_trigger_tap` are pressed (no release needed). Otherwise it
/// behaves as `HoldTapConfig::PermissiveHold` would.
pub(crate) fn custom_tap_hold_release_trigger_tap_release(
    keys_press_trigger_tap: &[OsCode],
    keys_press_then_release_trigger_tap: &[OsCode],
    a: &Allocations,
) -> &'static CustomTapHoldFn {
    let keys_press_then_release_trigger_tap = a.sref_vec(Vec::from_iter(
        keys_press_then_release_trigger_tap
            .iter()
            .copied()
            .map(u16::from),
    ));
    let keys_press_trigger_tap = a.sref_vec(Vec::from_iter(
        keys_press_trigger_tap.iter().copied().map(u16::from),
    ));
    a.sref(
        move |mut queued: QueuedIter, _coord: KCoord| -> HoldTapDecision {
            while let Some(q) = queued.next() {
                if q.event().is_press() {
                    let (i, j) = q.event().coord();
                    if i != REAL_KEY_ROW {
                        continue;
                    }
                    // If any pressed key matches the press list and has been released, do
                    // a tap right away.
                    if keys_press_trigger_tap.iter().copied().any(|j2| j2 == j) {
                        return (Some((WaitingAction::Tap, "custom-release-trigger")), false);
                    }
                    // If any pressed key matches the press-release list and has been released, do
                    // a tap right away.
                    if keys_press_then_release_trigger_tap
                        .iter()
                        .copied()
                        .any(|j2| j2 == j)
                    {
                        let target = Event::Release(i, j);
                        if queued.clone().copied().any(|q| q.event() == target) {
                            return (Some((WaitingAction::Tap, "custom-release-trigger")), false);
                        }
                    }
                    // Otherwise do the PermissiveHold algorithm.
                    let target = Event::Release(i, j);
                    if queued.clone().copied().any(|q| q.event() == target) {
                        return (Some((WaitingAction::Hold, "permissive-hold")), false);
                    }
                }
            }
            (None, false)
        },
    )
}

/// Returns a closure for `tap-hold-keys` with three optional key lists:
/// - `keys_tap_on_press`: trigger tap immediately on press
/// - `keys_tap_on_press_release`: trigger tap when pressed then released
/// - `keys_hold_on_press`: trigger hold immediately on press
///
/// For any other key, falls back to PermissiveHold behavior.
///
/// Priority when a key appears in multiple lists (checked in order):
/// tap-on-press > hold-on-press > tap-on-press-release > PermissiveHold
pub(crate) fn custom_tap_hold_keys(
    keys_tap_on_press: &[OsCode],
    keys_tap_on_press_release: &[OsCode],
    keys_hold_on_press: &[OsCode],
    a: &Allocations,
) -> &'static CustomTapHoldFn {
    let keys_tap_on_press = a.sref_vec(keys_tap_on_press.iter().copied().map(u16::from).collect());
    let keys_tap_on_press_release = a.sref_vec(
        keys_tap_on_press_release
            .iter()
            .copied()
            .map(u16::from)
            .collect(),
    );
    let keys_hold_on_press =
        a.sref_vec(keys_hold_on_press.iter().copied().map(u16::from).collect());
    a.sref(
        move |mut queued: QueuedIter, _coord: KCoord| -> HoldTapDecision {
            while let Some(q) = queued.next() {
                if q.event().is_press() {
                    let (i, j) = q.event().coord();
                    if i != REAL_KEY_ROW {
                        continue;
                    }
                    // If key is in tap-on-press list, trigger tap immediately.
                    if keys_tap_on_press.iter().copied().any(|j2| j2 == j) {
                        return (Some((WaitingAction::Tap, "custom-tap-keys")), false);
                    }
                    // If key is in hold-on-press list, trigger hold immediately.
                    if keys_hold_on_press.iter().copied().any(|j2| j2 == j) {
                        return (Some((WaitingAction::Hold, "custom-hold")), false);
                    }
                    // If key is in tap-on-press-release list and has been released,
                    // trigger tap.
                    if keys_tap_on_press_release.iter().copied().any(|j2| j2 == j) {
                        let target = Event::Release(i, j);
                        if queued.clone().copied().any(|q| q.event() == target) {
                            return (Some((WaitingAction::Tap, "custom-tap-keys")), false);
                        }
                    }
                    // Otherwise do the PermissiveHold algorithm:
                    // if another key was pressed and released, trigger hold.
                    let target = Event::Release(i, j);
                    if queued.clone().copied().any(|q| q.event() == target) {
                        return (Some((WaitingAction::Hold, "permissive-hold")), false);
                    }
                }
            }
            (None, false)
        },
    )
}

pub(crate) fn custom_tap_hold_except(keys: &[OsCode], a: &Allocations) -> &'static CustomTapHoldFn {
    let keys = a.sref_vec(Vec::from_iter(keys.iter().copied()));
    a.sref(
        move |mut queued: QueuedIter, _coord: KCoord| -> HoldTapDecision {
            for q in queued.by_ref() {
                if q.event().is_press() {
                    let (_i, j) = q.event().coord();
                    // If any key matches the input, do a tap.
                    if keys.iter().copied().map(u16::from).any(|j2| j2 == j) {
                        return (Some((WaitingAction::Tap, "custom-tap-keys")), false);
                    }
                    // Otherwise continue with default behavior
                    return (None, false);
                }
            }
            // Otherwise skip timeout
            (None, true)
        },
    )
}

/// Returns a closure that can be used in `HoldTapConfig::CustomWithReason`, which will return early with a
/// Tap action in the case that any of `keys` are pressed. Unlike `custom_tap_hold_except`, if no
/// matching key is pressed, this waits for timeout instead of skipping it.
pub(crate) fn custom_tap_hold_tap_keys(
    keys: &[OsCode],
    a: &Allocations,
) -> &'static CustomTapHoldFn {
    let keys = a.sref_vec(Vec::from_iter(keys.iter().copied()));
    a.sref(
        move |mut queued: QueuedIter, _coord: KCoord| -> HoldTapDecision {
            for q in queued.by_ref() {
                if q.event().is_press() {
                    let (_i, j) = q.event().coord();
                    // If any key matches the input, do a tap.
                    if keys.iter().copied().map(u16::from).any(|j2| j2 == j) {
                        return (Some((WaitingAction::Tap, "custom-tap-keys")), false);
                    }
                    // Otherwise continue with default behavior (no early hold activation)
                }
            }
            // Wait for timeout (key difference from custom_tap_hold_except which returns true)
            (None, false)
        },
    )
}

pub(crate) fn custom_tap_hold_opposite_hand(
    hand_map: &'static HandMap,
    same_hand: DecisionBehavior,
    neutral_behavior: DecisionBehavior,
    unknown_hand: DecisionBehavior,
    neutral_keys: &'static [OsCode],
    a: &Allocations,
) -> &'static CustomTapHoldFn {
    a.sref(
        move |queued: QueuedIter, coord: KCoord| -> HoldTapDecision {
            let (_row, col) = coord;
            let waiting_hand = hand_map.get(col);

            for q in queued {
                if !q.event().is_press() {
                    continue;
                }
                let (i, j) = q.event().coord();
                if i != REAL_KEY_ROW {
                    continue;
                }

                // Check neutral-keys first (takes precedence over defhands)
                if let Some(osc) = OsCode::from_u16(j) {
                    if neutral_keys.contains(&osc) {
                        match neutral_behavior {
                            DecisionBehavior::Tap => {
                                return (Some((WaitingAction::Tap, "neutral-key")), false);
                            }
                            DecisionBehavior::Hold => {
                                return (Some((WaitingAction::Hold, "neutral-key")), false);
                            }
                            DecisionBehavior::Ignore => continue,
                        }
                    }
                }

                let pressed_hand = hand_map.get(j);

                match (waiting_hand, pressed_hand) {
                    (Hand::Left, Hand::Right) | (Hand::Right, Hand::Left) => {
                        return (Some((WaitingAction::Hold, "opposite-hand")), false);
                    }
                    (Hand::Left, Hand::Left) | (Hand::Right, Hand::Right) => match same_hand {
                        DecisionBehavior::Tap => {
                            return (Some((WaitingAction::Tap, "same-hand-roll")), false);
                        }
                        DecisionBehavior::Hold => {
                            return (Some((WaitingAction::Hold, "same-hand-roll")), false);
                        }
                        DecisionBehavior::Ignore => continue,
                    },
                    _ => {
                        // At least one key is Neutral (not in defhands)
                        match unknown_hand {
                            DecisionBehavior::Tap => {
                                return (Some((WaitingAction::Tap, "unknown-hand")), false);
                            }
                            DecisionBehavior::Hold => {
                                return (Some((WaitingAction::Hold, "unknown-hand")), false);
                            }
                            DecisionBehavior::Ignore => continue,
                        }
                    }
                }
            }
            (None, false)
        },
    )
}

/// Like `custom_tap_hold_opposite_hand` but waits for the interrupting key's
/// press+release before committing to Hold. This avoids misfires on fast
/// cross-hand overlaps where keystrokes briefly overlap.
///
/// The `-release` requirement only applies to opposite-hand and unknown-hand
/// keys. Same-hand keys resolve immediately on press (no release needed),
/// because requiring release would cause same-hand keys to be skipped when
/// still held, allowing a later opposite-hand key+release to incorrectly
/// trigger Hold.
pub(crate) fn custom_tap_hold_opposite_hand_release(
    hand_map: &'static HandMap,
    same_hand: DecisionBehavior,
    neutral_behavior: DecisionBehavior,
    unknown_hand: DecisionBehavior,
    neutral_keys: &'static [OsCode],
    a: &Allocations,
) -> &'static CustomTapHoldFn {
    a.sref(
        move |mut queued: QueuedIter, coord: KCoord| -> HoldTapDecision {
            let (_row, col) = coord;
            let waiting_hand = hand_map.get(col);

            while let Some(q) = queued.next() {
                if !q.event().is_press() {
                    continue;
                }
                let (i, j) = q.event().coord();
                if i != REAL_KEY_ROW {
                    continue;
                }

                // Check neutral-keys first (takes precedence over defhands)
                if let Some(osc) = OsCode::from_u16(j) {
                    if neutral_keys.contains(&osc) {
                        // Neutral keys require release before deciding
                        let release = Event::Release(i, j);
                        if !queued.clone().copied().any(|q| q.event() == release) {
                            continue;
                        }
                        match neutral_behavior {
                            DecisionBehavior::Tap => {
                                return (Some((WaitingAction::Tap, "neutral-key")), false);
                            }
                            DecisionBehavior::Hold => {
                                return (Some((WaitingAction::Hold, "neutral-key")), false);
                            }
                            DecisionBehavior::Ignore => continue,
                        }
                    }
                }

                let pressed_hand = hand_map.get(j);

                match (waiting_hand, pressed_hand) {
                    // Same hand: resolve immediately on press (no release needed).
                    // This prevents same-hand keys from being skipped while held,
                    // which would let a later opposite-hand release trigger Hold.
                    (Hand::Left, Hand::Left) | (Hand::Right, Hand::Right) => match same_hand {
                        DecisionBehavior::Tap => {
                            return (Some((WaitingAction::Tap, "same-hand-roll")), false);
                        }
                        DecisionBehavior::Hold => {
                            return (Some((WaitingAction::Hold, "same-hand-roll")), false);
                        }
                        DecisionBehavior::Ignore => continue,
                    },
                    // Opposite hand: require release before committing to Hold
                    (Hand::Left, Hand::Right) | (Hand::Right, Hand::Left) => {
                        let release = Event::Release(i, j);
                        if !queued.clone().copied().any(|q| q.event() == release) {
                            continue;
                        }
                        return (Some((WaitingAction::Hold, "opposite-hand")), false);
                    }
                    _ => {
                        // At least one key is Neutral (not in defhands):
                        // require release before deciding
                        let release = Event::Release(i, j);
                        if !queued.clone().copied().any(|q| q.event() == release) {
                            continue;
                        }
                        match unknown_hand {
                            DecisionBehavior::Tap => {
                                return (Some((WaitingAction::Tap, "unknown-hand")), false);
                            }
                            DecisionBehavior::Hold => {
                                return (Some((WaitingAction::Hold, "unknown-hand")), false);
                            }
                            DecisionBehavior::Ignore => continue,
                        }
                    }
                }
            }
            (None, false)
        },
    )
}
