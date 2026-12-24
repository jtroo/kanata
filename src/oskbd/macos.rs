//! Contains the input/output code for keyboards on Macos.

// Caused by unmaintained objc crate triggering warnings.
#![allow(unexpected_cfgs)]
#![cfg_attr(
    feature = "simulated_output",
    allow(dead_code, unused_imports, unused_variables, unused_mut)
)]

use super::dropped_releases::DroppedReleases;
use super::*;
use crate::kanata::CalculatedMouseMove;
use crate::oskbd::KeyEvent;
use anyhow::anyhow;
use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::runloop::{CFRunLoop, kCFRunLoopCommonModes};
use core_foundation::string::{CFString, CFStringRef};
use core_graphics::base::CGFloat;
use core_graphics::display::{CGDisplay, CGPoint, CGRect};
use core_graphics::event::{
    CGEvent, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
    CGMouseButton, CallbackResult, EventField,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use kanata_parser::cfg::MappedKeys;
use kanata_parser::custom_action::*;
use kanata_parser::keys::*;
use karabiner_driverkit::*;
use objc::runtime::Class;
use objc::{msg_send, sel, sel_impl};
use std::collections::HashMap;
use std::convert::TryFrom;
use std::fmt;
use std::io;
use std::io::Error;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::SyncSender as Sender;
use std::time::{Duration, Instant, SystemTime};

/// Drag-assist state: set true while the synthesized mouse button is held by
/// kanata output. The mouse-event-tap reads these on every physical
/// MouseMoved and synthesizes a matching MouseDragged so that drag gestures
/// (kanata-down + physical-trackpad-move) compose correctly. Side buttons
/// (Backward = HID#4, Forward = HID#5) ride on OtherMouseDragged with the
/// MOUSE_EVENT_BUTTON_NUMBER field overridden, mirroring the synthesis
/// path in `button_action`.
static DRAG_LEFT_HELD: AtomicBool = AtomicBool::new(false);
static DRAG_RIGHT_HELD: AtomicBool = AtomicBool::new(false);
static DRAG_MID_HELD: AtomicBool = AtomicBool::new(false);
static DRAG_BACKWARD_HELD: AtomicBool = AtomicBool::new(false);
static DRAG_FORWARD_HELD: AtomicBool = AtomicBool::new(false);
/// Per-button click count stamped on a kanata-synthesized button down, reused
/// on every drag-assist Dragged event so WindowServer keeps the gesture in the
/// same click sequence (single drag, double-click drag, …) until the drag
/// travels far enough to cancel the click (see `DRAG_ORIGIN_*`). Indexed by
/// button so simultaneously-held buttons do not share state.
static DRAG_CLICK_STATE: [AtomicI64; BUTTON_INDEX_COUNT] =
    [const { AtomicI64::new(1) }; BUTTON_INDEX_COUNT];
/// Per-button cursor position captured at button press in `button_action`.
/// The mouse-event-tap measures travel from here and drops the synthesized
/// clickState to 0 once it exceeds `DRAG_CLICK_CANCEL_PX`, mirroring macOS's
/// own click-cancellation on the HID path (measured to fire after ~8 px).
/// Without this a fallback drag keeps clickState ≥ 1 forever, so apps that
/// separate a click from a drag by clickCount see a click — the bug #2061
/// opens with. Capturing at the press (rather than the first `MouseMoved`)
/// counts the first delta, so a fast flick does not understate its own travel.
static DRAG_ORIGIN_X: [AtomicI64; BUTTON_INDEX_COUNT] =
    [const { AtomicI64::new(0) }; BUTTON_INDEX_COUNT];
static DRAG_ORIGIN_Y: [AtomicI64; BUTTON_INDEX_COUNT] =
    [const { AtomicI64::new(0) }; BUTTON_INDEX_COUNT];
/// Per-button flag, set by the tap once a drag passes `DRAG_CLICK_CANCEL_PX`,
/// so the fallback MouseUp in `button_action` also reports clickState 0 — the
/// HID path cancels the click on both the drag *and* the release, and reading
/// clickCount on mouse-up is how some apps classify a click vs a drag. Reset on
/// press.
static DRAG_CANCELLED: [AtomicBool; BUTTON_INDEX_COUNT] =
    [const { AtomicBool::new(false) }; BUTTON_INDEX_COUNT];
/// Pointer travel (px, per axis) after which a fallback drag stops carrying
/// the press's click count. Matches the ~8 px HID cancellation window.
const DRAG_CLICK_CANCEL_PX: f64 = 8.0;

/// Mouse `OsCode`s that, when present in `MAPPED_KEYS`, justify installing the
/// CGEventTap. Used both as the startup/reload install gate and as the set of
/// codes the tap can produce.
const MOUSE_OSCODES: [OsCode; 9] = [
    OsCode::BTN_LEFT,
    OsCode::BTN_RIGHT,
    OsCode::BTN_MIDDLE,
    OsCode::BTN_SIDE,
    OsCode::BTN_EXTRA,
    OsCode::MouseWheelUp,
    OsCode::MouseWheelDown,
    OsCode::MouseWheelLeft,
    OsCode::MouseWheelRight,
];

/// Mouse wheel `OsCode`s, the wheel part of `MOUSE_OSCODES`.
const WHEEL_OSCODES: [OsCode; 4] = [
    OsCode::MouseWheelUp,
    OsCode::MouseWheelDown,
    OsCode::MouseWheelLeft,
    OsCode::MouseWheelRight,
];

/// Set once `is_wheel_input_captured` has logged that scrolling falls back to
/// CGEvent.
static HAS_LOGGED_WHEEL_HID_FALLBACK: AtomicBool = AtomicBool::new(false);

/// Sender stashed by the first `start_mouse_listener` call so that
/// `ensure_mouse_listener_installed_after_reload` can install the tap on a
/// later live reload without needing the original `event_loop` context.
static MOUSE_TAP_TX: OnceLock<Sender<KeyEvent>> = OnceLock::new();

/// Tracks whether `start_mouse_listener` has *claimed* the install slot —
/// i.e. promised to spawn a thread that will create and enable a CGEventTap.
/// Claimed via `compare_exchange` *before* `thread::spawn` so a concurrent
/// live reload cannot race in and install a second tap during the brief
/// window before the spawned thread reaches `tap.enable()`. Reset to `false`
/// if `CGEventTap::new` fails, so a future reload (e.g. after the user grants
/// Accessibility permission) can retry.
///
/// Note that "claimed" is slightly stronger than "currently capturing
/// events": there is a sub-millisecond gap between the claim and
/// `tap.enable()` during which no events flow yet. Reload callers
/// short-circuit in that gap, which is correct because the spawned thread
/// will deliver the working tap regardless.
static MOUSE_TAP_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Stashed by the first `start_mouse_listener` call so the CGEventTap callback
/// can read the live `mouse-movement-key` setting on every cursor movement
/// event. The Arc points to the same `parking_lot::Mutex` that the live-reload
/// path updates, so changes take effect with no extra plumbing.
static MOUSE_MOVEMENT_KEY: OnceLock<std::sync::Arc<parking_lot::Mutex<Option<OsCode>>>> =
    OnceLock::new();
/// Whether the loaded config outputs mouse buttons. Part of the tap install
/// gate: drag-assist needs the tap whenever a config *emits* mouse buttons,
/// even with no mouse input mapped. Stashed here (like `MOUSE_MOVEMENT_KEY`) so
/// the reload hook can re-gate, and read live so a reload that starts emitting
/// mouse buttons installs the tap.
static MOUSE_EMITS_BUTTONS: OnceLock<std::sync::Arc<parking_lot::Mutex<bool>>> = OnceLock::new();

// --- Karabiner startup-abort diagnostics ---
//
// On macOS, kanata grabs keyboards via the
// Karabiner-DriverKit-VirtualHIDDevice C++ library (the
// `karabiner-driverkit` crate). That library spawns its own dispatcher
// threads which talk to the `Karabiner-VirtualHIDDevice-Daemon` over
// root-owned IPC files under
// `/Library/Application Support/org.pqrs/tmp/rootonly/`. That directory
// is mode 700 owned by root, so *the kanata process itself must run as
// root* (via `sudo` or a launchd daemon) to reach the sockets inside.
//
// When that invariant is violated — the #1 real-world cause being
// "forgot to `sudo`", followed by "driver not installed / system
// extension not approved" — the C++ dispatcher threads hit an uncaught
// `std::filesystem_error` on a `posix_stat` of the rootonly directory.
// The exception bubbles up on a background thread that has no
// try/catch wrapper, libc++abi calls `std::terminate`, and the process
// aborts via `SIGABRT` with the cryptic message:
//
//     libc++abi: terminating due to uncaught exception of type
//     std::__1::__fs::filesystem::filesystem_error: ...
//
// To turn that into something actionable, we install a `SIGABRT`
// handler that — *after* libc++abi has printed its own message —
// writes a static hint to stderr enumerating the likely causes in
// order (not running as root, driver not approved, exclusive grabber),
// then restores the default handler and re-raises so the abort still
// propagates with the usual exit code / coredump behavior.
//
// The hint is gated on `KARABINER_STARTUP_PHASE`: it is only emitted
// from handler-install time until `mark_karabiner_startup_complete()`
// fires (right after `wait_until_ready` returns on the happy path).
// Any `SIGABRT` after that is almost certainly an unrelated
// dispatcher/CoreFoundation teardown race — for which the Karabiner
// hint would be actively misleading — so the handler silently
// re-raises in that phase. The kill-chord exit path avoids tripping
// the teardown race at all by using `libc::_exit` instead of
// `std::process::exit` (see `check_for_exit` in `src/kanata/mod.rs`).
//
// The handler body uses only async-signal-safe calls
// (`AtomicBool::load`, `write(2)`, `signal`, `raise`).

/// True while kanata is still in the Karabiner startup path — i.e. from
/// the first call to `install_karabiner_abort_handler` until
/// `mark_karabiner_startup_complete()` is called. The `SIGABRT` handler
/// reads this to decide whether to emit the Karabiner hint: during
/// startup, an uncaught exception is almost always a Karabiner setup
/// issue and the hint is actionable; after startup (running normally or
/// tearing down), it's typically a dispatcher/CoreFoundation teardown
/// race and the hint would be misleading.
static KARABINER_STARTUP_PHASE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Signal that kanata has finished talking to the Karabiner daemon during
/// startup and is running normally. After this, the `SIGABRT` handler will
/// stop emitting the Karabiner hint. Idempotent.
pub fn mark_karabiner_startup_complete() {
    KARABINER_STARTUP_PHASE.store(false, std::sync::atomic::Ordering::Release);
}

extern "C" fn karabiner_sigabrt_handler(_sig: libc::c_int) {
    // Only emit the hint during startup — see `KARABINER_STARTUP_PHASE`.
    // `AtomicBool::load` compiles to an async-signal-safe plain load.
    if !KARABINER_STARTUP_PHASE.load(std::sync::atomic::Ordering::Acquire) {
        // Not in startup — restore default handler and re-raise without
        // printing anything extra. The underlying libc++abi message
        // (if any) has already been written to stderr by the time we
        // get here.
        unsafe {
            libc::signal(libc::SIGABRT, libc::SIG_DFL);
            libc::raise(libc::SIGABRT);
        }
        return;
    }
    // Async-signal-safe: only `write(2)` and `signal/raise`. Keep the
    // message as a single static byte string — no formatting, no
    // allocations.
    const HINT: &[u8] = b"\n\
        kanata: aborted while talking to the Karabiner virtual HID daemon.\n\
        The most likely causes, in order:\n\
          1) kanata is not running as root. The Karabiner virtual HID daemon\n\
             exposes its IPC under `/Library/Application Support/org.pqrs/\n\
             tmp/rootonly/`, which only root can access. Re-run kanata with\n\
             `sudo`, or install it as a launchd daemon that runs as root.\n\
          2) Karabiner-DriverKit-VirtualHIDDevice is not installed or its\n\
             system extension has not been approved. Run\n\
             `sudo /Applications/.Karabiner-VirtualHIDDevice-Manager.app/Contents/MacOS/Karabiner-VirtualHIDDevice-Manager forceActivate`,\n\
             approve the driver in System Settings -> General -> Login Items\n\
             & Extensions -> Driver Extensions if prompted, then re-run\n\
             kanata. A reboot may be required after a prior `deactivate`.\n\
          3) Another process is already grabbing your keyboard exclusively.\n\
        \n";
    // SAFETY: write(2) is async-signal-safe and takes a raw fd + buffer.
    unsafe {
        libc::write(
            libc::STDERR_FILENO,
            HINT.as_ptr() as *const libc::c_void,
            HINT.len(),
        );
        // Restore default handler and re-raise so the abort propagates as
        // usual (preserves exit code / coredump behavior).
        libc::signal(libc::SIGABRT, libc::SIG_DFL);
        libc::raise(libc::SIGABRT);
    }
}

// --- Input Monitoring (TCC) pre-flight ---
//
// On macOS, observing raw keyboard events requires the "Input
// Monitoring" TCC permission (System Settings -> Privacy & Security
// -> Input Monitoring). Without it, startup fails deep inside the
// Karabiner DriverKit stack with an error that doesn't mention TCC at
// all, leaving users guessing. Checking up front turns that into a
// single actionable message, and on a first run asks macOS to
// register kanata under Input Monitoring so the user has something to
// toggle on. Flagged in issue #1743.

// IOKit framework bindings for the Input Monitoring TCC gate.
// `IOHIDCheckAccess` reports the current decision; `IOHIDRequestAccess`
// registers the binary under System Settings and (if possible) prompts
// the user. Both take an `IOHIDRequestType` and return an
// `IOHIDAccessType` / `bool`.
#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOHIDCheckAccess(request: u32) -> u32;
    fn IOHIDRequestAccess(request: u32) -> bool;
    fn IOHIDGetModifierLockState(handle: u32, selector: i32, state: *mut bool) -> i32;
    fn IOHIDSetModifierLockState(handle: u32, selector: i32, state: bool) -> i32;
    fn IOServiceMatching(name: *const libc::c_char) -> *mut libc::c_void;
    fn IOServiceGetMatchingService(main_port: u32, matching: *mut libc::c_void) -> u32;
    fn IOServiceOpen(service: u32, owning_task: u32, type_: u32, connect: *mut u32) -> i32;
    fn IOObjectRelease(object: u32) -> i32;

    static mach_task_self_: u32;
}

// ApplicationServices bindings for the Accessibility TCC gate.
// `AXIsProcessTrusted` reports whether the current process is trusted
// for Accessibility without showing any system prompt. If it is not
// trusted, `AXIsProcessTrustedWithOptions` with
// `kAXTrustedCheckOptionPrompt = true` asks macOS to register/prompt
// kanata so the user can flip the Accessibility toggle. The symbols
// live in the HIServices subframework of ApplicationServices and are
// available on every macOS version kanata supports. core-graphics
// (already a dependency) links CoreGraphics, which transitively loads
// ApplicationServices, but declare the framework link explicitly so
// this does not silently break if that transitive link ever changes.
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    static kAXTrustedCheckOptionPrompt: CFStringRef;

    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
}

/// `IOHIDRequestType::kIOHIDRequestTypeListenEvent` from
/// `<IOKit/hid/IOHIDLib.h>`: the request type that maps to the Input
/// Monitoring TCC service.
const K_IOHID_REQUEST_TYPE_LISTEN_EVENT: u32 = 1;
/// `IOHIDAccessType` values from `<IOKit/hid/IOHIDLib.h>`.
const K_IOHID_ACCESS_TYPE_GRANTED: u32 = 0;
const K_IOHID_ACCESS_TYPE_DENIED: u32 = 1;
const K_IOHID_ACCESS_TYPE_UNKNOWN: u32 = 2;
const K_IOHID_PARAM_CONNECT_TYPE: u32 = 1;
const K_IOHID_CAPS_LOCK_STATE: i32 = 1;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum AccessibilityPermissionStatus {
    Trusted,
    Requested,
}

/// Pre-flight check for Input Monitoring permission. Returns `Ok(())`
/// if kanata is allowed to observe events; otherwise returns an
/// `anyhow::Error` that surfaces as the startup failure reason,
/// pointing the user at the exact setting to flip.
///
/// On the "unknown" (first-run) branch we call `IOHIDRequestAccess`,
/// which adds kanata to System Settings -> Privacy & Security -> Input
/// Monitoring. For a root/LaunchDaemon context that call cannot
/// display a UI prompt and will return false; the returned error
/// message then tells the user where to grant it manually.
fn ensure_input_monitoring_permission() -> Result<(), anyhow::Error> {
    const HINT: &str = "Enable kanata in System Settings -> Privacy & Security -> \
         Input Monitoring, then re-run kanata.";
    // SAFETY: plain FFI call with a scalar arg; the symbol is present
    // on every macOS version kanata supports (10.15+).
    let status = unsafe { IOHIDCheckAccess(K_IOHID_REQUEST_TYPE_LISTEN_EVENT) };
    match status {
        K_IOHID_ACCESS_TYPE_GRANTED => Ok(()),
        K_IOHID_ACCESS_TYPE_UNKNOWN => {
            log::info!(
                "macOS Input Monitoring permission not yet decided; \
                 asking IOKit to register kanata under System Settings"
            );
            // SAFETY: plain FFI call.
            let granted = unsafe { IOHIDRequestAccess(K_IOHID_REQUEST_TYPE_LISTEN_EVENT) };
            if granted {
                Ok(())
            } else {
                Err(anyhow!(
                    "kanata needs macOS Input Monitoring permission. {HINT}"
                ))
            }
        }
        K_IOHID_ACCESS_TYPE_DENIED => Err(anyhow!(
            "macOS Input Monitoring permission is denied for kanata. {HINT}"
        )),
        other => {
            log::warn!(
                "IOHIDCheckAccess returned unexpected status {other}; \
                 continuing and letting the driver layer report any failure"
            );
            Ok(())
        }
    }
}

/// Pre-flight check for Accessibility permission. Even after Input
/// Monitoring is granted, grabbing keyboards through the Karabiner
/// DriverKit stack can fail with `IOHIDDeviceOpen error: (iokit/common)
/// not permitted` / `kIOReturnNotPermitted` when the Accessibility TCC
/// service is not granted — issue #1211 and many duplicates. Checking
/// up front turns that into a single actionable message pointing at
/// the exact setting, instead of the generic "grab failed" users see
/// otherwise.
///
/// If the permission has not been granted yet, ask ApplicationServices
/// to register/prompt kanata by calling `AXIsProcessTrustedWithOptions`
/// with `kAXTrustedCheckOptionPrompt = true`. In root/LaunchDaemon
/// contexts macOS may be unable to show UI, but the call still gives
/// TCC a chance to create the System Settings entry for the current
/// binary path.
pub fn request_accessibility_permission() -> Result<AccessibilityPermissionStatus, anyhow::Error> {
    // Important CLI UX caveat: Apple's public AX trust APIs only answer
    // whether "the current process" is trusted; they do not let us ask
    // about, or register, an arbitrary executable path. For a command-line
    // tool launched from Terminal, macOS may attribute trust to Terminal (the
    // responsible process), so this status must not be presented as proof
    // that the kanata binary itself appears as a separate Accessibility item.
    if unsafe {
        // SAFETY: plain FFI call with no args; the symbol is present on
        // every macOS version kanata supports (10.15+).
        AXIsProcessTrusted()
    } {
        return Ok(AccessibilityPermissionStatus::Trusted);
    }

    log::info!(
        "macOS Accessibility permission not yet granted; \
         asking ApplicationServices to register/prompt kanata under System Settings"
    );

    let prompt_key = unsafe {
        if kAXTrustedCheckOptionPrompt.is_null() {
            return Err(anyhow!(
                "macOS Accessibility permission request failed: \
                 kAXTrustedCheckOptionPrompt was not available"
            ));
        }

        // SAFETY: kAXTrustedCheckOptionPrompt is a process-global CFString
        // owned by ApplicationServices. wrap_under_get_rule retains it for
        // the temporary dictionary below.
        CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt)
    };
    let prompt_value = CFBoolean::true_value();
    let options = CFDictionary::from_CFType_pairs(&[(prompt_key, prompt_value)]);

    if unsafe {
        // SAFETY: options is a valid CFDictionary containing the documented
        // kAXTrustedCheckOptionPrompt -> true pair.
        AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef())
    } {
        Ok(AccessibilityPermissionStatus::Trusted)
    } else {
        Ok(AccessibilityPermissionStatus::Requested)
    }
}

fn ensure_accessibility_permission() -> Result<(), anyhow::Error> {
    match request_accessibility_permission()? {
        AccessibilityPermissionStatus::Trusted => Ok(()),
        AccessibilityPermissionStatus::Requested => Err(anyhow!(
            "kanata needs macOS Accessibility permission. Enable kanata in \
             System Settings -> Privacy & Security -> Accessibility, then \
             restart kanata. Note: if you moved, renamed, or upgraded the \
             kanata binary, macOS pins the old path and you must remove the \
             stale entry and re-add the current binary. This is the \
             commonly-missed second permission behind the `IOHIDDeviceOpen \
             error: (iokit/common) not permitted` failure (issue #1211)."
        )),
    }
}

/// Install a `SIGABRT` handler that adds an actionable hint about
/// Karabiner setup issues *after* libc++abi prints its own
/// uncaught-exception message, and enter the "Karabiner startup phase"
/// during which that hint is active. Idempotent and process-global; safe
/// to call multiple times. See the module-level comment for the full
/// rationale.
fn install_karabiner_abort_handler() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    // Enter the startup phase unconditionally — even on a repeat call we
    // want the hint active until `mark_karabiner_startup_complete` runs.
    KARABINER_STARTUP_PHASE.store(true, Ordering::Release);
    if INSTALLED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    // SAFETY: signal(2) takes an fn pointer with the C ABI; the handler
    // body only calls async-signal-safe functions. The two-step cast goes
    // through `*const ()` to satisfy the `function_casts_as_integer` lint.
    let handler_ptr = karabiner_sigabrt_handler as *const () as libc::sighandler_t;
    unsafe {
        libc::signal(libc::SIGABRT, handler_ptr);
    }
}

// --- Console session lock / user-switch detection ---
//
// kanata on macOS must run as root, so its keyboard grab is global —
// it stays active at the lock screen and during fast user switching.
// That's hostile to anyone else at the keyboard, who is stuck with
// the kanata user's remap (any layout swap, home-row mods, etc.)
// when trying to type their own password or use their own session.
// Flagged in issue #1743.
//
// Fix: poll `CGSessionCopyCurrentDictionary` from a small background
// thread (~200ms) and toggle `SCREEN_GRAB_PAUSED` when either:
//   - the screen is locked (`CGSSessionScreenIsLocked` boolean —
//     undocumented but stable for many years; empirically the key
//     is *absent* from the dict while unlocked and present-and-true
//     while locked, so missing is treated as unlocked), OR
//   - kanata's session is no longer on the console
//     (`kCGSSessionOnConsoleKey` boolean is false; this one *is*
//     documented in `<CoreGraphics/CGSession.h>`), i.e. another
//     user has taken the console via fast user switching.
//
// Per `<CoreGraphics/CGSession.h>`, `CGSessionCopyCurrentDictionary`
// returns the *caller's* session (not the active console session) or
// NULL if the caller has no Quartz GUI session at all (e.g. root
// LaunchDaemon started at boot before any login). That last case
// matters: NULL must NOT pause, otherwise launchd-daemon installs
// would never grab the keyboard. NULL therefore falls back to "do
// not pause", preserving the historical behavior on that path.
//
// Caveat: `wait_key()` is a blocking `read(2)` on the pqrs pipe, so
// the poller can't wake kanata mid-read. The new user's first
// keystroke after a lock is still seized by IOKit and arrives through
// the pipe; the event loop drops it (see `src/kanata/macos.rs`)
// instead of running it through the layer. Net effect: one lost
// keystroke, never a remapped one.
//
// We do *not* call `release_input_only` from the poller thread to
// wake the read sooner. The C++ side joins the listener thread and
// closes raw FDs without poisoning them, so racing a poller-side
// release against the event-loop's release/regrab could close FDs
// that another kanata thread has reused.

// Not exposed by `core-graphics`. Symbol lives in `CoreGraphics.framework`
// (re-exported from SkyLight) which `core-graphics` already links.
// Returns a +1-retained dictionary or NULL.
unsafe extern "C" {
    fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
}

fn copy_session_dict() -> Option<CFDictionary<CFString, CFType>> {
    // SAFETY: CGSessionCopyCurrentDictionary returns NULL or a +1 retained
    // CFDictionaryRef; wrap_under_create_rule takes ownership of that retain.
    unsafe {
        let raw = CGSessionCopyCurrentDictionary();
        if raw.is_null() {
            None
        } else {
            Some(CFDictionary::wrap_under_create_rule(raw))
        }
    }
}

/// True while kanata's keyboard grab should be paused — currently set
/// when kanata's CGSession reports either `CGSSessionScreenIsLocked`
/// or `kCGSSessionOnConsoleKey == false`.
static SCREEN_GRAB_PAUSED: AtomicBool = AtomicBool::new(false);

/// Opt-in flag, set from `--release-grab-on-lock`. When false (the
/// default), `start_screen_lock_poller` is a no-op and
/// `is_screen_grab_paused` always returns false, preserving the
/// historical always-grab behavior for users who run kanata on a
/// single-user Mac and want the remap active even at the lock screen.
static RELEASE_GRAB_ON_LOCK_ENABLED: AtomicBool = AtomicBool::new(false);

pub fn set_release_grab_on_lock(enabled: bool) {
    RELEASE_GRAB_ON_LOCK_ENABLED.store(enabled, Ordering::Release);
}

pub fn is_screen_grab_paused() -> bool {
    SCREEN_GRAB_PAUSED.load(Ordering::Acquire)
}

/// Look up a `CFBoolean`-valued key on the given session dictionary.
/// Returns `None` if the key is missing or the value is the wrong type.
fn dict_bool(dict: &CFDictionary<CFString, CFType>, key: &'static str) -> Option<bool> {
    let key = CFString::from_static_string(key);
    let value = dict.find(&key)?;
    value.downcast::<CFBoolean>().map(bool::from)
}

/// Decide whether the keyboard grab should currently be paused, based
/// on the live CGSession state for kanata's own session.
fn should_pause_for_session() -> bool {
    // No GUI session (launchd root daemon at boot) — preserve the
    // historical "always grab" behavior. See module-level notes.
    let Some(dict) = copy_session_dict() else {
        return false;
    };
    if dict_bool(&dict, "CGSSessionScreenIsLocked").unwrap_or(false) {
        return true;
    }
    // Missing OnConsole key (early-boot / loginwindow) → treat as
    // still-on-console to avoid false pauses.
    !dict_bool(&dict, "kCGSSessionOnConsoleKey").unwrap_or(true)
}

/// Spawn the screen-lock / user-switch poller thread once. The thread
/// runs for the process lifetime, polling every 200ms. Idempotent.
/// No-op unless `--release-grab-on-lock` was passed on the CLI.
pub fn start_screen_lock_poller() {
    if !RELEASE_GRAB_ON_LOCK_ENABLED.load(Ordering::Acquire) {
        return;
    }
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    // Seed the flag synchronously before any read happens, so a
    // kanata started while the screen is already locked won't get a
    // free 200ms grab window before the first poll iteration.
    let initial_paused = should_pause_for_session();
    SCREEN_GRAB_PAUSED.store(initial_paused, Ordering::Release);
    log::info!(
        "screen-lock poller: starting (initial state: {})",
        if initial_paused { "paused" } else { "active" },
    );

    if let Err(e) = std::thread::Builder::new()
        .name("screen-lock-poller".into())
        .spawn(move || {
            let mut last_paused = initial_paused;
            loop {
                let now_paused = should_pause_for_session();
                if now_paused != last_paused {
                    SCREEN_GRAB_PAUSED.store(now_paused, Ordering::Release);
                    if now_paused {
                        log::info!(
                            "screen lock or user-switch detected — keyboard grab will pause on next event"
                        );
                    } else {
                        log::info!(
                            "console session restored — keyboard grab will resume"
                        );
                    }
                    last_paused = now_paused;
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        })
    {
        log::warn!("failed to spawn screen-lock poller thread: {e}");
    }
}

#[derive(Debug, Clone, Copy)]
pub struct InputEvent {
    pub value: u64,
    pub page: u32,
    pub code: u32,
    pub device_hash: u64,
}

impl InputEvent {
    pub fn new(event: DKEvent) -> Self {
        InputEvent {
            value: event.value,
            page: event.page,
            code: event.code,
            device_hash: event.device_hash,
        }
    }
}

impl From<InputEvent> for DKEvent {
    fn from(event: InputEvent) -> Self {
        Self {
            value: event.value,
            page: event.page,
            code: event.code,
            // Output events don't originate from a physical device.
            device_hash: 0,
        }
    }
}

pub struct KbdIn {
    grabbed: bool,
    device_hash_to_id: HashMap<u64, std::num::NonZeroU8>,
}

impl Drop for KbdIn {
    fn drop(&mut self) {
        release();
    }
}

impl KbdIn {
    pub fn new(
        include_names: Option<Vec<String>>,
        exclude_names: Option<Vec<String>>,
        input_devices: Option<&[(std::num::NonZeroU8, kanata_parser::cfg::InputDeviceMatcher)]>,
        continue_if_no_devices: bool,
    ) -> Result<Self, anyhow::Error> {
        // Pre-flight the Input Monitoring TCC gate before touching the
        // Karabiner stack. A denied permission here produces a clean,
        // actionable error pointing the user at the exact System
        // Settings pane, instead of a confusing libc++abi abort from
        // the driverkit dispatcher threads. See the "Input Monitoring
        // (TCC) pre-flight" block above for the full rationale.
        ensure_input_monitoring_permission()?;

        // Pre-flight the Accessibility TCC gate too. Even with Input
        // Monitoring granted, `IOHIDDeviceOpen` inside the Karabiner
        // stack returns `kIOReturnNotPermitted` ("(iokit/common) not
        // permitted") when Accessibility is missing — issue #1211 and
        // its many duplicates. Catching that here gives the user one
        // clean error pointing at the right pane instead of a cryptic
        // `grab failed` after a noisy IOKit log line.
        ensure_accessibility_permission()?;

        // Install the SIGABRT hint handler before touching the
        // karabiner-driverkit C++ code, so any uncaught
        // `std::filesystem_error` from the C++ dispatcher threads gets
        // decorated with an actionable Karabiner-setup message after
        // libc++abi's output. See the module-level comment block for the
        // full rationale (tl;dr: most commonly "kanata is not running as
        // root").
        install_karabiner_abort_handler();

        if !driver_activated() {
            return Err(anyhow!(
                "Karabiner-VirtualHIDDevice driver is not activated."
            ));
        }

        // Based on the definition of include and exclude names, they should never be used together.
        // Kanata config parser should probably enforce this.
        let has_device_filter = include_names.is_some() || exclude_names.is_some();
        let device_names = if let Some(ref included_names) = include_names {
            validate_and_register_devices(included_names, device_matches, register_device)
        } else if let Some(ref excluded_names) = exclude_names {
            // Exclude list: enumerate devices, filter out excluded and
            // known-problematic virtual devices (Sidecar, etc.), then
            // register the remainder individually.
            let kb_list = fetch_devices();
            let devices_to_include = kb_list
                .iter()
                .filter(|k| !excluded_names.iter().any(|n| *k == n.as_str()))
                .filter(|k| !is_skipped_virtual_device(&k.product_key))
                .map(|k| {
                    let name = sanitize_device_name(&k.product_key);
                    if name.trim().is_empty() {
                        format!("{:x}", k.hash)
                    } else {
                        name.to_string()
                    }
                })
                .collect::<Vec<String>>();

            validate_and_register_devices(&devices_to_include, device_matches, register_device)
        } else {
            vec![]
        };

        if !device_names.is_empty() || (!has_device_filter && register_device("")) {
            if grab() {
                let device_hash_to_id = build_device_hash_to_id_map(input_devices);
                Ok(Self {
                    grabbed: true,
                    device_hash_to_id,
                })
            } else {
                // We have already pre-flighted Input Monitoring and
                // Accessibility, so by this point the most common
                // remaining cause of a `grab failed` is a stale TCC
                // entry that still points at an older copy of the
                // kanata binary — macOS pins the granted path, and
                // after a move/rename/upgrade the new binary is not
                // actually trusted even though the UI shows an entry.
                // See issue #1211.
                Err(anyhow!(
                    "grab failed. kanata could not open the keyboard device \
                     despite Input Monitoring and Accessibility being \
                     reported as granted. If you recently moved, renamed, \
                     or upgraded the kanata binary, remove kanata from \
                     System Settings -> Privacy & Security -> Input \
                     Monitoring *and* Accessibility, then re-add the \
                     current binary (macOS pins TCC grants to the original \
                     path). Also verify kanata is running as root (via \
                     sudo or a LaunchDaemon) and that no other process is \
                     exclusively grabbing the keyboard."
                ))
            }
        } else if continue_if_no_devices {
            let names = include_names.unwrap_or_default();
            if grab() {
                log::info!(
                    "No devices currently connected but listener started. \
                     Waiting for device connection via callback..."
                );
                let device_hash_to_id = build_device_hash_to_id_map(input_devices);
                Ok(Self {
                    grabbed: false,
                    device_hash_to_id,
                })
            } else {
                log::info!("No devices registered yet. Polling for device connection...");
                Self::poll_for_devices(&names, input_devices)
            }
        } else {
            Err(anyhow!(
                "Couldn't register any device. Use 'kanata --list' to see available devices. \
                 Note: devices with empty names and known virtual devices (e.g. Sidecar) are \
                 automatically skipped to prevent crashes."
            ))
        }
    }

    pub fn read(&mut self) -> Result<InputEvent, io::Error> {
        let mut event = DKEvent {
            value: 0,
            page: 0,
            code: 0,
            device_hash: 0,
        };

        let got_event = wait_key(&mut event);
        if got_event == 0 {
            // Pipe returned EOF — input was released via release_input_only()
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "input pipe closed (devices released)",
            ));
        }

        Ok(InputEvent::new(event))
    }

    /// Look up the device ID for an event's device hash.
    pub fn device_id_for_hash(&self, hash: u64) -> Option<std::num::NonZeroU8> {
        self.device_hash_to_id.get(&hash).copied()
    }

    /// Release seized input devices without tearing down the output connection.
    /// After this call, `read()` will return `UnexpectedEof`.
    pub fn release_input(&mut self) {
        release_input_only();
        self.grabbed = false;
    }

    /// Re-seize input devices after a previous `release_input()`.
    /// Returns true if at least one device was seized.
    pub fn regrab_input(&mut self) -> bool {
        if !self.grabbed {
            let ok = karabiner_driverkit::regrab_input();
            self.grabbed = ok;
            ok
        } else {
            true
        }
    }

    pub fn is_grabbed(&self) -> bool {
        self.grabbed
    }

    fn poll_for_devices(
        names: &[String],
        input_devices: Option<&[(std::num::NonZeroU8, kanata_parser::cfg::InputDeviceMatcher)]>,
    ) -> Result<Self, anyhow::Error> {
        let mut poll_count: u32 = 0;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            poll_count += 1;
            if poll_count.is_multiple_of(15) {
                log::info!(
                    "Still waiting for device(s): {:?} ({}s elapsed)",
                    names,
                    poll_count * 2
                );
            }
            let mut any_registered = false;
            for name in names {
                let name = sanitize_device_name(name);
                if name.trim().is_empty() {
                    continue;
                }
                if device_matches(name) && register_device(name) {
                    log::info!("Device '{name}' appeared and was registered");
                    any_registered = true;
                }
            }
            if any_registered {
                if grab() {
                    let device_hash_to_id = build_device_hash_to_id_map(input_devices);
                    return Ok(Self {
                        grabbed: true,
                        device_hash_to_id,
                    });
                }
                log::warn!("Device appeared but grab failed, continuing to poll...");
            }
        }
    }
}

/// Device product-name patterns to skip in the default (no explicit
/// include list) enumeration path. These are virtual HID devices that
/// appear in the keyboard iterator but cannot or must not be seized:
/// seizing them either aborts the process (Sidecar, see issue #1342)
/// or is simply noise the user cannot have intended.
///
/// Matched case-insensitively against the device's product name. Users
/// who need to keep one of these can add it to `macos-dev-names-include`
/// explicitly; that path bypasses this filter.
const SKIPPED_VIRTUAL_DEVICE_SUBSTRINGS: &[&str] = &[
    // Apple Sidecar: iPad-as-display exposes a virtual HID keyboard.
    // Seizing it has aborted kanata during grab() on multiple reporters.
    "sidecar",
    // Karabiner's own virtual keyboard. The driverkit layer already
    // refuses to seize it, but skipping it earlier avoids a misleading
    // "couldn't register" warning in the common list.
    "karabiner",
];

fn is_skipped_virtual_device(product_key: &str) -> bool {
    let lower = product_key.to_lowercase();
    SKIPPED_VIRTUAL_DEVICE_SUBSTRINGS
        .iter()
        .any(|needle| lower.contains(needle))
}

/// Return the portion of a device name that can safely cross a C string boundary.
///
/// HID product names may contain embedded NULs. `karabiner-driverkit` converts
/// these strings with `CString::new`, which rejects embedded NULs, so ignore the
/// unusable suffix before calling into the driver.
fn sanitize_device_name(name: &str) -> &str {
    name.split_once('\0').map_or(name, |(prefix, _)| prefix)
}

/// Build a mapping from device hashes to configured device IDs by matching
/// the connected devices against the `definputdevices` matchers.
fn build_device_hash_to_id_map(
    input_devices: Option<&[(std::num::NonZeroU8, kanata_parser::cfg::InputDeviceMatcher)]>,
) -> HashMap<u64, std::num::NonZeroU8> {
    use std::num::NonZeroU8;
    let mut map: HashMap<u64, NonZeroU8> = HashMap::new();
    let Some(matchers) = input_devices else {
        return map;
    };
    let kb_list = fetch_devices();
    for (id, matcher) in matchers.iter() {
        for kb in &kb_list {
            let name_matches = matcher
                .name
                .as_ref()
                .is_none_or(|n| kb.product_key.contains(n.as_str()));
            let hash_matches = matcher.hash.as_ref().is_none_or(|h| {
                let device_hash = format!("{:x}", kb.hash);
                device_hash.eq_ignore_ascii_case(h)
            });
            let vendor_matches = matcher
                .vendor_id
                .is_none_or(|v| u16::try_from(kb.vendor_id) == Ok(v));
            let product_matches = matcher
                .product_id
                .is_none_or(|p| u16::try_from(kb.product_id) == Ok(p));
            if name_matches && hash_matches && vendor_matches && product_matches {
                if let Some(existing_id) = map.get(&kb.hash) {
                    log::warn!(
                        "definputdevices: device \"{}\" (hash {:x}) also matches ID {id}, \
                         keeping first match ID {existing_id}",
                        kb.product_key,
                        kb.hash
                    );
                    continue;
                }
                log::info!(
                    "definputdevices: device ID {id} matched \"{}\" (hash {:x})",
                    kb.product_key,
                    kb.hash
                );
                map.insert(kb.hash, *id);
            }
        }
    }
    map
}

fn validate_and_register_devices(
    include_names: &[String],
    mut matches: impl FnMut(&str) -> bool,
    mut register: impl FnMut(&str) -> bool,
) -> Vec<String> {
    include_names
        .iter()
        .filter_map(|dev| {
            let dev = sanitize_device_name(dev);

            // Defensive check: skip empty device names that could cause crashes
            if dev.trim().is_empty() {
                log::warn!(
                    "Skipping empty device name (likely old keyboard without proper identification)"
                );
                return None;
            }

            // Also skip the Karabiner device
            // driverkit already prevents registering it, but this avoids unnecessary warnings
            if dev.to_lowercase().contains("karabiner") {
                return None;
            }

            let hash = dev
                .strip_prefix("0x")
                .or_else(|| dev.strip_prefix("0X"))
                .unwrap_or(dev);
            let is_hash = u64::from_str_radix(hash, 16).is_ok();
            if !is_hash && !matches(dev) {
                log::warn!("'{dev}' doesn't match any connected device");
                return None;
            }

            if register(dev) {
                Some(dev.to_string())
            } else {
                if is_hash {
                    log::info!("Device '{dev}' is not currently connected");
                } else {
                    log::warn!(
                        "Couldn't register device '{dev}' - no matching connected device found"
                    );
                }
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod device_name_tests {
    use super::{sanitize_device_name, validate_and_register_devices};

    #[test]
    fn registration_preserves_names_and_disconnected_hashes() {
        let names = [
            "0x9EAAE318C1BA6304\0ignored",
            "0x7A02521BF12E02AC",
            "0X00001234",
            "1234abcd",
            "Keychron K8 Pro",
            "Keychron Link ",
            "0xnot-a-hash",
            "",
            " \t",
            "\0invalid",
            "Karabiner DriverKit VirtualHIDKeyboard",
        ]
        .map(str::to_owned);

        for connected_device in [
            None,
            Some("0x9EAAE318C1BA6304"),
            Some("Keychron K8 Pro"),
            Some("Keychron Link "),
        ] {
            let mut matched = Vec::new();
            let mut registered = Vec::new();
            let connected = validate_and_register_devices(
                &names,
                |name| {
                    matched.push(name.to_owned());
                    Some(name) == connected_device
                },
                |name| {
                    registered.push(name.to_owned());
                    Some(name) == connected_device
                },
            );

            assert_eq!(
                matched,
                ["Keychron K8 Pro", "Keychron Link ", "0xnot-a-hash"]
            );
            let mut expected_registered = vec![
                "0x9EAAE318C1BA6304",
                "0x7A02521BF12E02AC",
                "0X00001234",
                "1234abcd",
            ];
            if let Some(name @ ("Keychron K8 Pro" | "Keychron Link ")) = connected_device {
                expected_registered.push(name);
            }
            assert_eq!(registered, expected_registered);
            assert_eq!(
                connected,
                connected_device
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn valid_device_name_is_unchanged() {
        assert_eq!(
            sanitize_device_name("Apple Internal Keyboard"),
            "Apple Internal Keyboard"
        );
    }

    #[test]
    fn device_name_is_truncated_at_first_nul() {
        assert_eq!(
            sanitize_device_name("Keyboard\0ignored\0suffix"),
            "Keyboard"
        );
    }

    #[test]
    fn device_name_can_become_empty() {
        assert_eq!(sanitize_device_name("\0invalid"), "");
    }

    #[test]
    fn unicode_replacement_character_is_preserved() {
        assert_eq!(
            sanitize_device_name("Keyboard \u{fffd}"),
            "Keyboard \u{fffd}"
        );
    }
}

impl fmt::Display for InputEvent {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        use kanata_keyberon::key_code::KeyCode;
        match KeyEvent::try_from(*self) {
            Ok(ke) => {
                let direction = match ke.value {
                    KeyValue::Press => "↓",
                    KeyValue::Release => "↑",
                    KeyValue::Repeat => "⟳",
                    KeyValue::Tap => "↕",
                    KeyValue::WakeUp => "!",
                };
                let key_name = KeyCode::from(ke.code);
                write!(f, "{direction}{key_name:?}")
            }
            Err(()) => {
                write!(
                    f,
                    "?unknown(page=0x{:02X},code=0x{:02X})",
                    self.page, self.code
                )
            }
        }
    }
}

impl TryFrom<InputEvent> for KeyEvent {
    type Error = ();

    fn try_from(item: InputEvent) -> Result<Self, Self::Error> {
        if let Ok(oscode) = OsCode::try_from(PageCode {
            page: item.page,
            code: item.code,
        }) {
            Ok(KeyEvent::new(
                oscode,
                if item.value == 1 {
                    KeyValue::Press
                } else {
                    KeyValue::Release
                },
            ))
        } else {
            Err(())
        }
    }
}

impl TryFrom<KeyEvent> for InputEvent {
    type Error = ();

    fn try_from(item: KeyEvent) -> Result<Self, Self::Error> {
        if let Ok(pagecode) = PageCode::try_from(item.code) {
            let val = match item.value {
                KeyValue::Press | KeyValue::Repeat => 1,
                _ => 0,
            };
            Ok(InputEvent {
                value: val,
                page: pagecode.page,
                code: pagecode.code,
                device_hash: 0,
            })
        } else {
            Err(())
        }
    }
}

#[cfg(all(not(feature = "simulated_output"), not(feature = "passthru_ahk")))]
fn hid_system_param_connect() -> Option<u32> {
    static CONNECT: OnceLock<Option<u32>> = OnceLock::new();

    *CONNECT.get_or_init(|| {
        let service_name = c"IOHIDSystem";
        let matching = unsafe {
            // SAFETY: IOServiceMatching expects a null-terminated service name
            // and returns a retained matching dictionary consumed by
            // IOServiceGetMatchingService below.
            IOServiceMatching(service_name.as_ptr())
        };
        if matching.is_null() {
            log::warn!("failed to create IOHIDSystem matching dictionary");
            return None;
        }

        let service = unsafe {
            // SAFETY: kIOMainPortDefault is 0. IOServiceGetMatchingService
            // consumes the retained matching dictionary returned above.
            IOServiceGetMatchingService(0, matching)
        };
        if service == 0 {
            log::warn!("failed to find IOHIDSystem service for Caps Lock LED sync");
            return None;
        }

        let mut connect = 0u32;
        let rc = unsafe {
            // SAFETY: service is a live IOService handle. mach_task_self_ is
            // the process task port exported by libSystem.
            IOServiceOpen(
                service,
                mach_task_self_,
                K_IOHID_PARAM_CONNECT_TYPE,
                &mut connect,
            )
        };
        unsafe {
            // SAFETY: service was returned by IOServiceGetMatchingService and
            // must be released after IOServiceOpen.
            IOObjectRelease(service);
        }

        if rc == 0 && connect != 0 {
            Some(connect)
        } else {
            log::warn!("failed to open IOHIDSystem parameter connection: rc={rc}");
            None
        }
    })
}

#[cfg(all(not(feature = "simulated_output"), not(feature = "passthru_ahk")))]
fn get_hid_caps_lock_state() -> Option<bool> {
    let connect = hid_system_param_connect()?;
    let mut state = false;
    let rc = unsafe {
        // SAFETY: connect is an IOHIDSystem parameter connection cached above;
        // state points to valid writable memory for the duration of the call.
        IOHIDGetModifierLockState(connect, K_IOHID_CAPS_LOCK_STATE, &mut state)
    };
    if rc == 0 {
        Some(state)
    } else {
        log::warn!("failed to read IOHID Caps Lock state: rc={rc}");
        None
    }
}

#[cfg(all(not(feature = "simulated_output"), not(feature = "passthru_ahk")))]
fn set_hid_caps_lock_state(state: bool) -> io::Result<()> {
    let connect = hid_system_param_connect()
        .ok_or_else(|| io::Error::other("IOHIDSystem parameter connection unavailable"))?;
    let rc = unsafe {
        // SAFETY: connect is an IOHIDSystem parameter connection cached above.
        // kIOHIDCapsLockState is the documented selector for this API.
        IOHIDSetModifierLockState(connect, K_IOHID_CAPS_LOCK_STATE, state)
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "failed to set IOHID Caps Lock state: rc={rc}"
        )))
    }
}

#[cfg(all(not(feature = "simulated_output"), not(feature = "passthru_ahk")))]
pub struct KbdOut {
    output_pressed_since: HashMap<OsCode, Instant>,
    /// Releases dropped while the DriverKit sink was disconnected, by HID
    /// (page, code). They are written again before the next output, so a
    /// short disconnect cannot leave a key held in the virtual keyboard.
    dropped_releases: DroppedReleases<(u32, u32)>,
    caps_lock_state: Option<bool>,
    /// Press that the next same-button press is compared against, to decide
    /// whether it continues a multi-click sequence.
    last_click: Option<(usize, Instant, CGPoint)>,
    /// Click count in flight per button index, so a release stamps the same
    /// count its press used.
    click_state: [i64; BUTTON_INDEX_COUNT],
    /// Output path latched at press time per button index, so a release always
    /// goes out the mechanism its press used even if the pointing sink's
    /// readiness changed while the button was held.
    button_path: [Option<ButtonPath>; BUTTON_INDEX_COUNT],
    /// Where the last synthesized mouse event drove the cursor, and when.
    ///
    /// `CGEvent::location` reports where the OS cursor *currently is*, which
    /// lags behind the move events kanata has already posted. Deriving every
    /// move from it recomputes nearly the same target and drops the distance
    /// in between (#2133), so while kanata is driving the cursor the position
    /// it last posted is kept as the origin of the next move instead.
    driven_mouse_position: Option<(CGPoint, SystemTime)>,
    /// Buttons kanata is holding, in `NSEvent::pressedMouseButtons` bit order.
    /// That API reports what the window server has settled on, which lags the
    /// press kanata just posted, so it cannot be the only source for the
    /// move-versus-drag decision.
    held_buttons: usize,
    /// `defcfg` `macos-mouse-wheel-hid`: scroll through the virtual HID
    /// pointing device, with distances in 1/120 notch.
    use_mouse_wheel_hid: std::cell::Cell<bool>,
    /// Wheel distance below one notch, for `use_mouse_wheel_hid`.
    wheel_notches: WheelNotches,
}

/// Number of distinct mouse buttons kanata can synthesize.
const BUTTON_INDEX_COUNT: usize = 5;

/// Movement allowed between two presses that still count as a multi-click.
///
/// Deliberately looser than macOS itself: measured against a physical mouse,
/// WindowServer stops counting a second click somewhere around 1.5 px. Clicks
/// synthesized here are keyboard-driven, so a hand resting on the mouse can
/// drift the cursor without the user meaning to end the sequence, and being
/// stricter than needed loses double-clicks that were intended.
const MULTI_CLICK_SLOP_PX: CGFloat = 5.0;

/// Fallback for `NSEvent::doubleClickInterval`, matching the macOS default.
const DEFAULT_DOUBLE_CLICK_INTERVAL: f64 = 0.5;

/// Which output mechanism a mouse button press used. Latched per button at
/// press time so the matching release is emitted the same way — mixing the two
/// strands the button (a HID button never released, or a CGEvent up for a
/// button the virtual device never pressed).
#[cfg(all(not(feature = "simulated_output"), not(feature = "passthru_ahk")))]
#[derive(Clone, Copy)]
enum ButtonPath {
    Hid,
    CgEvent,
}

/// How long the position last posted by kanata stays the origin of new
/// synthesized mouse events. Move actions post at millisecond intervals, so
/// an entry this fresh means kanata is still driving the cursor; anything
/// older falls back to the OS cursor, so physical mouse movement during a
/// pause is never overwritten. Measured on the wall clock, because Rust's
/// `Instant` does not advance while macOS is asleep — an entry recorded just
/// before a sleep must not still count as fresh after waking up to a
/// possibly different display layout.
#[cfg(all(not(feature = "simulated_output"), not(feature = "passthru_ahk")))]
const MOUSE_RESYNC_AFTER: Duration = Duration::from_millis(50);

/// The last kanata-driven cursor position, if kanata moved the cursor
/// recently enough that the OS position may not have caught up yet. A wall
/// clock that jumped backwards (an NTP step) counts as stale, which only
/// costs one extra OS cursor read.
#[cfg(all(not(feature = "simulated_output"), not(feature = "passthru_ahk")))]
fn fresh_driven_position(driven: &Option<(CGPoint, SystemTime)>) -> Option<CGPoint> {
    driven
        .filter(|&(_, at)| matches!(at.elapsed(), Ok(age) if age < MOUSE_RESYNC_AFTER))
        .map(|(position, _)| position)
}

/// Squared euclidean distance between two points, for nearest-display
/// comparisons without a square root.
#[cfg(all(not(feature = "simulated_output"), not(feature = "passthru_ahk")))]
fn distance_squared(a: CGPoint, b: CGPoint) -> CGFloat {
    (a.x - b.x).powi(2) + (a.y - b.y).powi(2)
}

/// Treat a sink-disconnect from the processing thread as a non-fatal drop.
///
/// The macOS event loop (`src/kanata/macos.rs`) coordinates recovery when the
/// DriverKit sink goes away (e.g. on wake-from-sleep) by polling
/// `output_ready()` and re-grabbing input. The processing thread runs in
/// parallel and can race ahead, attempting a write before the event loop
/// notices. Without this, that write would propagate `NotConnected` up to
/// `handle_keys` and panic the processing loop.
///
/// A dropped release is not lost: `KbdOut::write` records it and writes it
/// again once the sink is back.
#[cfg(all(not(feature = "simulated_output"), not(feature = "passthru_ahk")))]
fn drop_if_sink_disconnected(
    err: io::Error,
    key: OsCode,
    value: KeyValue,
) -> Result<(), io::Error> {
    if err.kind() == io::ErrorKind::NotConnected {
        log::warn!("dropping {key:?} {value:?}: output backend unavailable (will recover)");
        Ok(())
    } else {
        Err(err)
    }
}

#[cfg(all(not(feature = "simulated_output"), not(feature = "passthru_ahk")))]
impl KbdOut {
    pub fn new() -> Result<Self, io::Error> {
        Ok(KbdOut {
            output_pressed_since: HashMap::default(),
            dropped_releases: DroppedReleases::new(),
            caps_lock_state: get_hid_caps_lock_state(),
            last_click: None,
            click_state: [1; BUTTON_INDEX_COUNT],
            button_path: [None; BUTTON_INDEX_COUNT],
            driven_mouse_position: None,
            held_buttons: 0,
            use_mouse_wheel_hid: std::cell::Cell::new(false),
            wheel_notches: WheelNotches::default(),
        })
    }

    pub fn update_mouse_wheel_hid(&self, on: bool) {
        self.use_mouse_wheel_hid.set(on);
    }

    fn write_caps_lock(&mut self, value: u64) -> Result<(), io::Error> {
        if value != KeyValue::Press as u64 {
            return Ok(());
        }

        let next_state = !self.caps_lock_state.unwrap_or(false);

        // Use IOHIDSetModifierLockState instead of the VirtualHID path for caps
        // lock. macOS sends LED output reports to the originating HID device;
        // the DriverKit virtual keyboard has no physical LED, so the physical
        // keyboard LED would never update. IOHIDSetModifierLockState sets both
        // the system modifier state (so apps see correct case) and drives the
        // LED on the physical keyboard.
        set_hid_caps_lock_state(next_state)?;
        self.caps_lock_state = Some(next_state);
        Ok(())
    }

    pub fn write(&mut self, event: InputEvent) -> Result<(), io::Error> {
        if event.page == 0x07 && event.code == 0x39 {
            log::debug!("Caps Lock output: using IOHIDSetModifierLockState path for {event:?}");
            return self.write_caps_lock(event.value);
        }

        self.resend_dropped_releases();

        let result = Self::send_event(event);
        // Only a press or a release changes the client's set of held keys.
        let key = (event.page, event.code);
        let is_release = event.value == KeyValue::Release as u64;
        let is_press = event.value == KeyValue::Press as u64;
        if is_release || is_press {
            match &result {
                Ok(()) => self.dropped_releases.written(key),
                Err(e) if e.kind() == io::ErrorKind::NotConnected => {
                    self.dropped_releases.dropped(key, is_release)
                }
                Err(_) => {}
            }
        }
        result
    }

    fn send_event(event: InputEvent) -> Result<(), io::Error> {
        let mut devent = event.into();
        log::debug!("Attempting to write {event:?} {devent:?}");
        let rc = send_key(&mut devent);
        if rc == 2 {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "DriverKit virtual keyboard not ready (sink disconnected)",
            ));
        }
        Ok(())
    }

    /// Write again the releases that were dropped while the sink was
    /// disconnected.
    ///
    /// The DriverKit client does not forget a key whose release it could not
    /// send, and it posts its whole set of held keys in every report, so
    /// without this the key would stay held after the sink comes back. The
    /// event loop's recovery releases tracked keys too, but only when it
    /// notices the disconnect, which a short one can end before it does.
    /// See jtroo/kanata#2224.
    fn resend_dropped_releases(&mut self) {
        if self.dropped_releases.is_empty() {
            return;
        }
        let release = |(page, code): (u32, u32)| InputEvent {
            value: KeyValue::Release as u64,
            page,
            code,
            device_hash: 0,
        };
        let (sent, error) = self
            .dropped_releases
            .resend(|key| Self::send_event(release(key)));
        for key in sent {
            match KeyEvent::try_from(release(key)) {
                Ok(event) => {
                    log::info!(
                        "re-sent {:?} Release dropped while the output backend was unavailable",
                        event.code
                    );
                    self.output_pressed_since.remove(&event.code);
                }
                Err(()) => log::info!(
                    "re-sent release of HID usage {:#x}/{:#x} dropped while the output backend was unavailable",
                    key.0,
                    key.1
                ),
            }
        }
        if let Some(e) = error
            && e.kind() != io::ErrorKind::NotConnected
        {
            log::warn!("failed to re-send a dropped key release: {e}");
        }
    }

    pub fn output_ready(&self) -> bool {
        is_sink_ready()
    }

    pub fn wait_until_ready(&self, timeout: Option<Duration>) -> bool {
        let start = Instant::now();
        let mut attempt = 0u32;

        loop {
            if self.output_ready() {
                return true;
            }

            if let Some(timeout) = timeout
                && start.elapsed() >= timeout
            {
                return false;
            }

            attempt += 1;
            if attempt % 10 == 0 {
                if let Some(timeout) = timeout {
                    log::info!(
                        "Waiting for DriverKit virtual keyboard... ({:.1}s/{:.1}s)",
                        start.elapsed().as_secs_f64(),
                        timeout.as_secs_f64()
                    );
                } else {
                    log::info!(
                        "Waiting for DriverKit virtual keyboard... ({:.1}s)",
                        start.elapsed().as_secs_f64()
                    );
                }
            }

            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn write_key(&mut self, key: OsCode, value: KeyValue) -> Result<(), io::Error> {
        if let Ok(event) = InputEvent::try_from(KeyEvent::new(key, value)) {
            match self.write(event) {
                Ok(()) => {
                    self.record_output_transition_after_write(key, value);
                    Ok(())
                }
                Err(e) => drop_if_sink_disconnected(e, key, value),
            }
        } else {
            log::debug!("couldn't write unrecognized {key:?}");
            Err(io::Error::other("OsCode not recognized!"))
        }
    }

    pub fn write_code(&mut self, code: u32, value: KeyValue) -> Result<(), io::Error> {
        let Some(key) = OsCode::from_u16(code as u16) else {
            log::debug!("couldn't write unrecognized OsCode {code}");
            return Err(io::Error::other("OsCode not recognized!"));
        };
        if let Ok(event) = InputEvent::try_from(KeyEvent::new(key, value)) {
            match self.write(event) {
                Ok(()) => Ok(()),
                Err(e) => drop_if_sink_disconnected(e, key, value),
            }
        } else {
            log::debug!("couldn't write unrecognized OsCode {code}");
            Err(io::Error::other("OsCode not recognized!"))
        }
    }

    pub fn press_key(&mut self, key: OsCode) -> Result<(), io::Error> {
        self.write_key(key, KeyValue::Press)
    }

    pub fn release_key(&mut self, key: OsCode) -> Result<(), io::Error> {
        self.write_key(key, KeyValue::Release)
    }

    pub fn release_tracked_output_keys(&mut self, reason: &str) {
        let tracked_keys: Vec<OsCode> = self.output_pressed_since.keys().copied().collect();
        if tracked_keys.is_empty() {
            return;
        }

        for key in tracked_keys {
            if let Err(error) = self.write_key(key, KeyValue::Release) {
                log::warn!(
                    "failed to release tracked output key during {} recovery: key={key:?} error={error}",
                    reason
                );
            }
        }

        self.output_pressed_since.clear();
    }

    pub fn send_unicode(&mut self, c: char) -> Result<(), io::Error> {
        let event = Self::make_event()?;
        let mut arr = [0u16; 2];
        // Capture the slice containing the encoded UTF-16 code units.
        let encoded = c.encode_utf16(&mut arr);
        // Pass only the part of the array that was populated.
        event.set_string_from_utf16_unchecked(encoded);
        event.set_type(CGEventType::KeyDown);
        event.post(CGEventTapLocation::AnnotatedSession);
        event.set_type(CGEventType::KeyUp);
        event.post(CGEventTapLocation::AnnotatedSession);
        Ok(())
    }
    /// Scroll by `distance`: lines by default; with `macos-mouse-wheel-hid`,
    /// 1/120 notch as on Linux and Windows.
    ///
    /// With the option, whole notches go through the Karabiner VirtualHIDDevice
    /// pointing device, as mouse buttons do, so macOS handles them like a
    /// physical wheel; what is left below a notch is carried to the next
    /// scroll. While the pointing device is not ready, or while the mouse tap
    /// captures wheel input, the same notches go out as CGEvent lines, so a
    /// config scrolls the same distance on both paths.
    pub fn scroll(&mut self, direction: MWheelDirection, distance: u16) -> Result<(), io::Error> {
        if !self.use_mouse_wheel_hid.get() {
            return Self::scroll_lines(direction, distance.into());
        }
        let notches = self.wheel_notches.add(direction, distance);
        if notches == 0 {
            return Ok(());
        }
        if !is_pointing_ready() || is_wheel_input_captured() {
            return Self::scroll_lines(direction, notches.unsigned_abs().into());
        }
        // HID wheel values: positive = up (away from the user) or right.
        let vertical = matches!(direction, MWheelDirection::Up | MWheelDirection::Down);
        for value in hid_wheel_values(notches) {
            if vertical {
                pointing_post_motion(0, 0, value, 0);
            } else {
                pointing_post_motion(0, 0, 0, value);
            }
        }
        Ok(())
    }

    /// Post a CGEvent scroll of `lines` lines in `direction`.
    fn scroll_lines(direction: MWheelDirection, lines: i64) -> Result<(), io::Error> {
        let event = Self::make_event()?;
        event.set_type(CGEventType::ScrollWheel);
        match direction {
            MWheelDirection::Down => {
                event.set_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_1, lines)
            }
            MWheelDirection::Up => {
                event.set_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_1, -lines)
            }
            MWheelDirection::Left => {
                event.set_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_2, lines)
            }
            MWheelDirection::Right => {
                event.set_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_2, -lines)
            }
        }
        // Mouse control only seems to work with CGEventTapLocation::HID.
        event.post(CGEventTapLocation::HID);
        Ok(())
    }
    /// Synthesize a mouse button press or release via CGEvent.
    ///
    /// Side buttons (Backward/Forward) use OtherMouseDown/Up with
    /// CGMouseButton::Center as a placeholder, then override the
    /// MOUSE_EVENT_BUTTON_NUMBER field to the real index (3=Back, 4=Forward).
    /// The Rust CGMouseButton enum only has 3 variants but the underlying
    /// Apple API supports up to 32 buttons via this field.
    ///
    /// Ref: [init(mouseEventSource:mouseType:mouseCursorPosition:mouseButton:)][1], [setIntegerValueField][2]
    ///
    /// [1]: https://developer.apple.com/documentation/coregraphics/cgevent/init(mouseeventsource:mousetype:mousecursorposition:mousebutton:)
    /// [2]: https://developer.apple.com/documentation/coregraphics/cgevent/setintegervaluefield(_:value:)
    fn button_action(&mut self, btn: Btn, is_click: bool) -> Result<(), io::Error> {
        let index = Self::button_index(btn);

        // Latch the output path at press time so a release always leaves the
        // same way its press did. `is_pointing_ready()` is read per event, so
        // without this a press taken on one path and a release taken on the
        // other (the sink dropping — or coming back — mid-hold) strands the
        // button: a HID button that never gets released, or a CGEvent up for a
        // button the virtual device never pressed. A release with no recorded
        // press falls back to current readiness rather than guessing.
        let use_hid = if is_click {
            is_pointing_ready()
        } else {
            self.button_path[index]
                .map_or_else(is_pointing_ready, |path| matches!(path, ButtonPath::Hid))
        };

        // Preferred path: inject the button through the Karabiner
        // VirtualHIDDevice pointing device so it is a *real* HID event.
        // CGEvent-synthesized buttons — even with an HID-system source state —
        // are invisible to consumers that read below the CGEvent layer, notably
        // BetterTouchTool's window-snap detection, which only arms for genuine
        // HID pointing input (confirmed: a physical mouse/trackpad triggers it,
        // a CGEvent-synthesized click does not). A real HID button held during
        // physical trackpad motion makes WindowServer emit a true drag, so this
        // is what lets BTT snap areas react to kanata drags.
        //
        // We still keep the DRAG_*_HELD flags in sync (below) so the CGEvent
        // drag-assist path remains a fallback if WindowServer ever delivers a
        // bare MouseMoved instead of a Dragged while the button is held.
        if use_hid {
            // HID button numbers are 1-indexed: 1=L, 2=R, 3=Mid, 4=Back, 5=Fwd.
            let hid_button: u8 = match btn {
                Btn::Left => 1,
                Btn::Right => 2,
                Btn::Mid => 3,
                Btn::Backward => 4,
                Btn::Forward => 5,
            };
            if is_click {
                pointing_button_press(hid_button);
            } else {
                pointing_button_release(hid_button);
            }
            let flag = match btn {
                Btn::Left => &DRAG_LEFT_HELD,
                Btn::Right => &DRAG_RIGHT_HELD,
                Btn::Mid => &DRAG_MID_HELD,
                Btn::Backward => &DRAG_BACKWARD_HELD,
                Btn::Forward => &DRAG_FORWARD_HELD,
            };
            flag.store(is_click, Ordering::Release);
            self.button_path[index] = is_click.then_some(ButtonPath::Hid);
            if is_click {
                // Advance the fallback click bookkeeping here too, even though
                // the HID event carries no CGEvent clickState (macOS counts the
                // real HID clicks itself). Keeping this state path-independent
                // means a later CGEvent-fallback click continues from the actual
                // previous click instead of reviving a stale count left over
                // from before the path switched. Best-effort: if the cursor
                // position is unavailable, skip the update rather than fail the
                // press. Reuses the same-button / interval / slop rule as the
                // CGEvent path.
                if let Ok(event) = Self::make_event() {
                    let pos = event.location();
                    self.click_state[index] = self.next_click_state(index, pos);
                    // Measure drag travel from this press for click cancellation
                    // in the tap (see DRAG_ORIGIN_*). Best-effort on this path:
                    // if the position is unavailable the origin keeps its prior
                    // value, same as the click-state update above.
                    DRAG_ORIGIN_X[index].store(pos.x as i64, Ordering::Release);
                    DRAG_ORIGIN_Y[index].store(pos.y as i64, Ordering::Release);
                }
                DRAG_CANCELLED[index].store(false, Ordering::Release);
            }
            log::debug!("pointing button: btn={btn:?} hid_button={hid_button} is_click={is_click}");
            return Ok(());
        }

        // Fallback: pointing sink not ready — synthesize via CGEvent.
        // (event_type, placeholder_button, real_button_number_override)
        let (event_type, button, button_number) = match btn {
            Btn::Left => (
                if is_click {
                    CGEventType::LeftMouseDown
                } else {
                    CGEventType::LeftMouseUp
                },
                CGMouseButton::Left,
                None,
            ),
            Btn::Right => (
                if is_click {
                    CGEventType::RightMouseDown
                } else {
                    CGEventType::RightMouseUp
                },
                CGMouseButton::Right,
                None,
            ),
            Btn::Mid => (
                if is_click {
                    CGEventType::OtherMouseDown
                } else {
                    CGEventType::OtherMouseUp
                },
                CGMouseButton::Center,
                None,
            ),
            // Side buttons use OtherMouseDown/Up (same event type as middle click)
            // with the button number overridden after event creation.
            Btn::Backward => (
                if is_click {
                    CGEventType::OtherMouseDown
                } else {
                    CGEventType::OtherMouseUp
                },
                CGMouseButton::Center,
                Some(3), // USB HID button 4 -> CGEvent button 3 (0-indexed)
            ),
            Btn::Forward => (
                if is_click {
                    CGEventType::OtherMouseDown
                } else {
                    CGEventType::OtherMouseUp
                },
                CGMouseButton::Center,
                Some(4), // USB HID button 5 -> CGEvent button 4 (0-indexed)
            ),
        };

        // Use the HID-system source so BTT (and similar) treat this
        // synthesized button as a real hardware click / drag start.
        let event_source = Self::make_event_source_hid()?;
        // Origin the click at the position kanata last drove the cursor to when
        // that is still fresh (#2159), else the OS cursor — so a click during a
        // kanata-driven drag lands where the cursor actually is.
        let mouse_position = self.mouse_origin()?;
        let event = CGEvent::new_mouse_event(event_source, event_type, mouse_position, button)
            .map_err(|_| std::io::Error::other("Failed to create mouse event"))?;

        if let Some(num) = button_number {
            event.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, num);
        }

        // Stamp clickCount so WindowServer recognizes double/triple clicks.
        // Only recomputed on down; a release reuses the count its press set so
        // the pair carries the same value. The count continues only when the
        // press lands on the same button, soon enough *and* close enough — a
        // time-only window runs away, stamping clickState 4, 5, 6… onto taps
        // hundreds of pixels apart, which the drag-assist rewrite would then
        // paint onto physical drags.
        if is_click {
            self.click_state[index] = self.next_click_state(index, mouse_position);
        }
        // On release, if the drag traveled past the cancel threshold, report
        // clickState 0 to match the HID path (whose MouseUp also cancels the
        // click after ~8 px); a normal click / multi-click release keeps its
        // press count so double/triple clicks still register on mouse-up.
        let click_state = if !is_click && DRAG_CANCELLED[index].load(Ordering::Acquire) {
            0
        } else {
            self.click_state[index]
        };
        event.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, click_state);

        // Mouse control only seems to work with CGEventTapLocation::HID.
        event.post(CGEventTapLocation::HID);

        self.button_path[index] = is_click.then_some(ButtonPath::CgEvent);

        // Drag-assist (Plan G): keep a flag so the mouse-event-tap can
        // synthesize Dragged events on physical trackpad movement while
        // a kanata-driven button is held.
        let flag = match btn {
            Btn::Left => Some(&DRAG_LEFT_HELD),
            Btn::Right => Some(&DRAG_RIGHT_HELD),
            Btn::Mid => Some(&DRAG_MID_HELD),
            Btn::Backward => Some(&DRAG_BACKWARD_HELD),
            Btn::Forward => Some(&DRAG_FORWARD_HELD),
        };
        if let Some(f) = flag {
            f.store(is_click, Ordering::Release);
            if is_click {
                DRAG_CLICK_STATE[index].store(self.click_state[index], Ordering::Release);
                // Measure drag travel from this press position for click
                // cancellation in the tap (see DRAG_ORIGIN_*).
                DRAG_ORIGIN_X[index].store(mouse_position.x as i64, Ordering::Release);
                DRAG_ORIGIN_Y[index].store(mouse_position.y as i64, Ordering::Release);
                DRAG_CANCELLED[index].store(false, Ordering::Release);
            }
        }
        log::debug!(
            "drag-assist: button_action btn={btn:?} is_click={is_click} click_count={}",
            self.click_state[index]
        );
        Ok(())
    }

    /// Click count for a press: continues the previous sequence when it lands
    /// on the same button, soon enough and close enough, otherwise restarts.
    fn next_click_state(&mut self, index: usize, position: CGPoint) -> i64 {
        let now = Instant::now();
        let continues = self
            .last_click
            .is_some_and(|(prev_index, prev_time, prev_position)| {
                prev_index == index
                    && now.duration_since(prev_time).as_secs_f64() <= Self::double_click_interval()
                    && (prev_position.x - position.x).abs() <= MULTI_CLICK_SLOP_PX
                    && (prev_position.y - position.y).abs() <= MULTI_CLICK_SLOP_PX
            });
        self.last_click = Some((index, now, position));
        if continues {
            self.click_state[index].saturating_add(1)
        } else {
            1
        }
    }

    fn double_click_interval() -> f64 {
        Class::get("NSEvent")
            .map(|ns_event| unsafe { msg_send![ns_event, doubleClickInterval] })
            .unwrap_or(DEFAULT_DOUBLE_CLICK_INTERVAL)
    }

    fn button_index(btn: Btn) -> usize {
        match btn {
            Btn::Left => 0,
            Btn::Right => 1,
            Btn::Mid => 2,
            Btn::Backward => 3,
            Btn::Forward => 4,
        }
    }

    /// `NSEvent::pressedMouseButtons` bit for the buttons that have a CGEvent
    /// drag type. The side buttons have none, so they cannot start a drag.
    fn button_mask(btn: Btn) -> Option<usize> {
        match btn {
            Btn::Left => Some(1),
            Btn::Right => Some(2),
            Btn::Mid | Btn::Backward | Btn::Forward => None,
        }
    }

    pub fn click_btn(&mut self, btn: Btn) -> Result<(), io::Error> {
        Self::button_action(self, btn, true)?;
        if let Some(mask) = Self::button_mask(btn) {
            self.held_buttons |= mask;
        }
        Ok(())
    }

    pub fn release_btn(&mut self, btn: Btn) -> Result<(), io::Error> {
        Self::button_action(self, btn, false)?;
        if let Some(mask) = Self::button_mask(btn) {
            self.held_buttons &= !mask;
        }
        Ok(())
    }

    pub fn move_mouse(&mut self, mv: CalculatedMouseMove) -> Result<(), io::Error> {
        let pressed = Self::pressed_buttons() | self.held_buttons;

        let (event_type, dragged_index) = if pressed & 1 > 0 {
            (
                CGEventType::LeftMouseDragged,
                Some(Self::button_index(Btn::Left)),
            )
        } else if pressed & 2 > 0 {
            (
                CGEventType::RightMouseDragged,
                Some(Self::button_index(Btn::Right)),
            )
        } else {
            (CGEventType::MouseMoved, None)
        };

        // A drag carries the same source as the button that started it, so a
        // consumer that only trusts HID input does not see the press and the
        // motion come from two different devices.
        let event_source = match dragged_index {
            Some(_) => Self::make_event_source_hid()?,
            None => Self::make_event_source()?,
        };
        let origin = self.mouse_origin()?;
        let mouse_position = Self::moved_position(origin, &mv, &Self::display_bounds());
        if let Ok(event) = CGEvent::new_mouse_event(
            event_source,
            event_type,
            mouse_position,
            CGMouseButton::Left,
        ) {
            if let Some(index) = dragged_index {
                // Without the count of the press that started it, a
                // double-click-drag decays into a fresh single click on its
                // first move, and selection falls back from words to
                // characters.
                event.set_integer_value_field(
                    EventField::MOUSE_EVENT_CLICK_STATE,
                    self.click_state[index],
                );
            }
            event.post(CGEventTapLocation::HID);
            self.record_mouse_position(mouse_position);
        }
        Ok(())
    }

    fn pressed_buttons() -> usize {
        if let Some(ns_event) = Class::get("NSEvent") {
            unsafe { msg_send![ns_event, pressedMouseButtons] }
        } else {
            0
        }
    }

    pub fn move_mouse_many(&mut self, moves: &[CalculatedMouseMove]) -> Result<(), io::Error> {
        let origin = self.mouse_origin()?;
        let mouse_position = Self::moved_position_many(origin, moves, &Self::display_bounds());
        let display = CGDisplay::main();
        display
            .move_cursor_to_point(mouse_position)
            .map_err(|_| io::Error::other("failed to move mouse"))?;
        self.record_mouse_position(mouse_position);
        Ok(())
    }

    pub fn set_mouse(&mut self, x: u16, y: u16) -> Result<(), io::Error> {
        let display = CGDisplay::main();
        let point = Self::clamp_to_displays(
            CGPoint::new(x as CGFloat, y as CGFloat),
            &Self::display_bounds(),
        );
        display
            .move_cursor_to_point(point)
            .map_err(|_| io::Error::other("failed to move cursor to point"))?;
        self.record_mouse_position(point);
        Ok(())
    }

    /// The origin of the next synthesized mouse event: the position kanata
    /// last drove the cursor to while it is still fresh, otherwise the OS
    /// cursor. See `driven_mouse_position` for why the OS cursor is not
    /// trusted while a move sequence is in flight.
    fn mouse_origin(&mut self) -> Result<CGPoint, io::Error> {
        Ok(match fresh_driven_position(&self.driven_mouse_position) {
            Some(position) => position,
            None => Self::make_event()?.location(),
        })
    }

    /// The position a move drives the cursor to, from a given origin: the
    /// move applied to the origin, pulled back onto the desktop.
    fn moved_position(origin: CGPoint, mv: &CalculatedMouseMove, displays: &[CGRect]) -> CGPoint {
        let mut position = origin;
        Self::apply_calculated_move(mv, &mut position);
        Self::clamp_move_target(origin, position, displays)
    }

    /// Folds buffered moves through the per-move clamp semantics, so a
    /// flushed sequence behaves exactly like the same moves posted one by
    /// one. Clamping only the final accumulated point instead would pin the
    /// whole batch to the display the sequence started on: a buffered
    /// diagonal aimed past the corner of a neighbouring display would have
    /// its first component — which does reach that display — discarded, and
    /// the cursor would stick at the inner corner.
    fn moved_position_many(
        origin: CGPoint,
        moves: &[CalculatedMouseMove],
        displays: &[CGRect],
    ) -> CGPoint {
        let mut position = origin;
        for mv in moves {
            position = Self::moved_position(position, mv, displays);
        }
        position
    }

    /// Where a move that leaves the desktop should pin.
    ///
    /// A target already on some display is used as it is, so moving across a
    /// display boundary is not an edge. Otherwise the target is pulled back
    /// into the display the move started from — like a physical mouse, which
    /// stops at the edge instead of jumping sideways onto a differently-sized
    /// neighbour. Pinning to the nearest display instead would move the
    /// cursor perpendicular to the input: a horizontal move whose distance
    /// exceeds a dead band beside a vertically offset display would teleport
    /// the cursor up or down onto that display's edge row. Only when the
    /// origin itself is not on any display (it always should be) does the
    /// target fall to the nearest display.
    fn clamp_move_target(origin: CGPoint, target: CGPoint, displays: &[CGRect]) -> CGPoint {
        if displays.iter().any(|display| display.contains(&target)) {
            return target;
        }
        match displays
            .iter()
            .find(|display| Self::can_hold_cursor(display) && display.contains(&origin))
        {
            Some(home) => Self::clamp_to_display(target, home),
            None => Self::clamp_to_displays(target, displays),
        }
    }

    /// Records where a posted event drove the cursor, making it the origin of
    /// the next synthesized move.
    fn record_mouse_position(&mut self, position: CGPoint) {
        self.driven_mouse_position = Some((position, SystemTime::now()));
    }

    /// Pulls a cursor position back onto the desktop if it left it.
    ///
    /// The origin of synthesized moves is no longer fed back from the OS
    /// cursor, so without this a move held against a screen edge would keep
    /// accumulating past it, and moving back the other way would spend that
    /// accumulated distance before the cursor visibly leaves the edge. A
    /// position on any display is left alone, so crossing a display boundary
    /// is not treated as an edge.
    fn clamp_to_displays(position: CGPoint, displays: &[CGRect]) -> CGPoint {
        if displays.iter().any(|display| display.contains(&position)) {
            return position;
        }
        displays
            .iter()
            .filter(|display| Self::can_hold_cursor(display))
            .map(|display| Self::clamp_to_display(position, display))
            .min_by(|a, b| {
                distance_squared(*a, position).total_cmp(&distance_squared(*b, position))
            })
            .unwrap_or(position)
    }

    /// Whether a display rectangle can hold a cursor position at all. A
    /// display that went away between listing the active displays and reading
    /// their bounds reports a zero-size rectangle, and `f64::clamp` panics
    /// when the upper bound drops below the lower one — such rectangles are
    /// skipped rather than clamped into.
    fn can_hold_cursor(display: &CGRect) -> bool {
        display.origin.x.is_finite()
            && display.origin.y.is_finite()
            && display.size.width >= 1.0
            && display.size.height >= 1.0
    }

    /// Clamps a position into one display. `CGRect::contains` excludes the
    /// far edge, so the last coordinate a cursor may occupy is one short of
    /// it.
    fn clamp_to_display(position: CGPoint, display: &CGRect) -> CGPoint {
        CGPoint::new(
            position.x.clamp(
                display.origin.x,
                display.origin.x + display.size.width - 1.0,
            ),
            position.y.clamp(
                display.origin.y,
                display.origin.y + display.size.height - 1.0,
            ),
        )
    }

    /// Bounds of every connected display, in global coordinates. Re-read per
    /// move rather than cached so a monitor hotplug or resolution change
    /// cannot leave it stale. Empty when the list cannot be read, which
    /// disables clamping instead of confining the cursor to a guess.
    fn display_bounds() -> Vec<CGRect> {
        CGDisplay::active_displays()
            .map(|ids| {
                ids.into_iter()
                    .map(|id| CGDisplay::new(id).bounds())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn make_event_source() -> Result<CGEventSource, Error> {
        CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
            .map_err(|_| Error::other("failed to create core graphics event source"))
    }

    /// Like `make_event_source` but reports `HIDSystemState` as the event's
    /// source state — the same state real hardware events carry. Some apps
    /// distinguish "real" from "synthetic" input by this field: notably
    /// BetterTouchTool's window-snap detection only arms when a mouse-down
    /// looks like a genuine hardware drag gesture. A `CombinedSessionState`
    /// (ID 0) source marks the event as synthetic and BTT never treats it as
    /// a drag start; `HIDSystemState` (ID 1) makes the synthesized button
    /// indistinguishable from a physical click for those consumers. Used only
    /// for mouse buttons — keyboard events keep the combined-session source.
    fn make_event_source_hid() -> Result<CGEventSource, Error> {
        CGEventSource::new(CGEventSourceStateID::HIDSystemState)
            .map_err(|_| Error::other("failed to create core graphics event source"))
    }
    /// Creates a core graphics event.
    /// `CombinedSessionState` merges state from all event sources in the
    /// current login session, which is what a remapper needs.
    /// Note that the CFRelease function mentioned in the docs is automatically called when the
    /// event is dropped, therefore we don't need to care about this ourselves.
    fn make_event() -> Result<CGEvent, Error> {
        let event_source = Self::make_event_source()?;
        let event = CGEvent::new(event_source)
            .map_err(|_| Error::other("failed to create core graphics event"))?;
        Ok(event)
    }

    fn record_output_transition_after_write(&mut self, key: OsCode, value: KeyValue) {
        match value {
            KeyValue::Press | KeyValue::Repeat => {
                self.output_pressed_since
                    .entry(key)
                    .or_insert_with(Instant::now);
            }
            KeyValue::Release => {
                self.output_pressed_since.remove(&key);
            }
            KeyValue::Tap | KeyValue::WakeUp => {}
        }
    }

    /// Applies a calculated mouse move to a CGPoint.
    ///
    /// This does _not_ move the mouse, it just mutates the point.
    fn apply_calculated_move(mv: &CalculatedMouseMove, mouse_position: &mut CGPoint) {
        match mv.direction {
            MoveDirection::Up => mouse_position.y -= mv.distance as CGFloat,
            MoveDirection::Down => mouse_position.y += mv.distance as CGFloat,
            MoveDirection::Left => mouse_position.x -= mv.distance as CGFloat,
            MoveDirection::Right => mouse_position.x += mv.distance as CGFloat,
        }
    }
}

/// Convert a `(CGEventType, button_number)` pair from a CGEventTap into a
/// kanata `KeyEvent`. The button number field is only meaningful for
/// `OtherMouseDown`/`OtherMouseUp` (2=Middle, 3=Back, 4=Forward); Left/Right
/// are determined entirely by the event type.
impl TryFrom<(CGEventType, i64)> for KeyEvent {
    type Error = ();
    fn try_from((event_type, button_number): (CGEventType, i64)) -> Result<Self, ()> {
        use OsCode::*;
        let (code, value) = match event_type {
            CGEventType::LeftMouseDown => (BTN_LEFT, KeyValue::Press),
            CGEventType::LeftMouseUp => (BTN_LEFT, KeyValue::Release),
            CGEventType::RightMouseDown => (BTN_RIGHT, KeyValue::Press),
            CGEventType::RightMouseUp => (BTN_RIGHT, KeyValue::Release),
            CGEventType::OtherMouseDown | CGEventType::OtherMouseUp => {
                let code = match button_number {
                    2 => BTN_MIDDLE,
                    3 => BTN_SIDE,
                    4 => BTN_EXTRA,
                    _ => return Err(()),
                };
                let value = if matches!(event_type, CGEventType::OtherMouseDown) {
                    KeyValue::Press
                } else {
                    KeyValue::Release
                };
                (code, value)
            }
            _ => return Err(()),
        };
        Ok(KeyEvent::new(code, value))
    }
}

/// Decode a `ScrollWheel` `CGEvent` into a kanata `KeyEvent`, or `None` if
/// the event passes through (see `is_remappable_scroll`). A scroll event
/// may carry both axes simultaneously (diagonal scroll); we
/// pick the dominant axis with vertical winning ties, matching how Linux
/// processes one `REL_WHEEL`/`REL_HWHEEL` at a time. The axis/sign convention
/// mirrors `OsKbdOut::scroll`.
fn scroll_event_to_key_event(event: &CGEvent) -> Option<KeyEvent> {
    use OsCode::*;
    if !is_remappable_scroll(
        event.get_integer_value_field(EventField::EVENT_SOURCE_UNIX_PROCESS_ID),
        event.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_IS_CONTINUOUS) != 0,
    ) {
        return None;
    }
    let dy = event.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_1);
    let dx = event.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_2);
    let code = if dy.abs() >= dx.abs() {
        match dy.signum() {
            1 => MouseWheelDown,
            -1 => MouseWheelUp,
            _ => return None,
        }
    } else {
        match dx.signum() {
            1 => MouseWheelLeft,
            -1 => MouseWheelRight,
            _ => return None,
        }
    };
    Some(KeyEvent::new(code, KeyValue::Tap))
}

/// Whether the mouse tap captures wheel input, i.e. wheel keys are mapped as
/// input (`defsrc` or `deflayermap`).
///
/// Scrolling through the virtual HID device reaches the tap like a physical
/// wheel, with nothing to tell it apart, so the tap would capture it again
/// (#2274), endlessly when a wheel key maps back to wheel output.
/// `KbdOut::scroll` then uses CGEvent instead, which the tap lets through as
/// a synthesized event. Logs this once.
fn is_wheel_input_captured() -> bool {
    if !MOUSE_TAP_INSTALLED.load(Ordering::Acquire) {
        return false;
    }
    let is_captured = has_wheel_keys(&crate::kanata::MAPPED_KEYS.lock());
    if is_captured && !HAS_LOGGED_WHEEL_HID_FALLBACK.swap(true, Ordering::Relaxed) {
        log::info!(
            "macos-mouse-wheel-hid: wheel keys are mapped as input; \
             scrolling with CGEvent instead of the virtual HID device"
        );
    }
    is_captured
}

fn has_wheel_keys(mapped_keys: &MappedKeys) -> bool {
    WHEEL_OSCODES.iter().any(|code| mapped_keys.contains(code))
}

/// Whether the mouse tap may remap a scroll event with these fields.
///
/// Synthesized events pass through, as injected events do in the Windows
/// mouse hook: hardware events carry source process ID 0, events posted with
/// `CGEventPost` carry the ID of the posting process (measured on macOS
/// 27.3). This includes kanata's own scroll output, which would otherwise be
/// captured and sent again in an endless loop (#2274).
///
/// Continuous scrolling, e.g. from a trackpad, passes through as well: it
/// has no notches, and on Linux kanata does not see trackpad scrolling as
/// wheel input either.
fn is_remappable_scroll(source_pid: i64, is_continuous: bool) -> bool {
    source_pid == 0 && !is_continuous
}

/// Start a CGEventTap on a background thread to intercept mouse button events
/// and (optionally) cursor movement events. macOS equivalent of the Windows
/// mouse hook in `windows/llhook.rs` plus the cursor-movement branch of the
/// Linux event loop.
///
/// Mapped buttons are suppressed and forwarded to the processing channel;
/// unmapped buttons pass through. If `mouse_movement_key` is `Some`, every
/// cursor movement (including drags) sends a synthetic `Tap` of the configured
/// `OsCode` on the channel without suppressing the underlying movement event.
///
/// Only installed if the config has mouse buttons in defsrc OR
/// `mouse-movement-key` is configured.
///
/// Requires Accessibility or Input Monitoring permission.
pub fn start_mouse_listener(
    tx: Sender<KeyEvent>,
    mapped_keys: &MappedKeys,
    mouse_movement_key: std::sync::Arc<parking_lot::Mutex<Option<OsCode>>>,
    emits_mouse_buttons: std::sync::Arc<parking_lot::Mutex<bool>>,
) -> Option<std::thread::JoinHandle<()>> {
    // Stash all three unconditionally so the reload helper always has them, even
    // if this initial call bails on the install gate. `OnceLock::set` is a
    // no-op on subsequent calls — we rely on the single-process,
    // single-Kanata assumption: the inner `parking_lot::Mutex`es are shared with
    // `do_live_reload`, so reloads mutate the *value*, never replace the
    // Arc. The `debug_assert!` surfaces accidental violations in test builds.
    let tx_was_unset = MOUSE_TAP_TX.set(tx.clone()).is_ok();
    let _ = MOUSE_MOVEMENT_KEY.set(mouse_movement_key.clone());
    let _ = MOUSE_EMITS_BUTTONS.set(emits_mouse_buttons.clone());
    debug_assert!(
        tx_was_unset
            || std::sync::Arc::ptr_eq(
                MOUSE_MOVEMENT_KEY
                    .get()
                    .expect("set above or already present"),
                &mouse_movement_key,
            ),
        "start_mouse_listener called twice with a different mouse_movement_key Arc — \
         the previously stashed Arc would be silently kept"
    );

    // Install the tap when the config uses the mouse in any way the tap serves:
    //   - mouse keys mapped in defsrc, or a mouse-movement-key   (upstream gate)
    //   - the config *outputs* mouse buttons                     (drag-assist)
    // The drag-assist path rewrites physical MouseMoved into MouseDragged while
    // a kanata-synthesized button is held, so it needs the tap even when no
    // mouse input is mapped. A config that uses none of these never creates the
    // tap, so it never triggers the Accessibility / Input Monitoring prompt —
    // requesting the permission only when the feature is actually used.
    let has_mouse_keys = MOUSE_OSCODES.iter().any(|c| mapped_keys.contains(c));
    let has_movement_key = mouse_movement_key.lock().is_some();
    let emits_buttons = *emits_mouse_buttons.lock();
    if !(has_mouse_keys || has_movement_key || emits_buttons) {
        // Interpolate the same variables as the install branch below (all false
        // here) so the line cannot go stale if the gate condition grows.
        log::info!(
            "not installing mouse event tap (mouse_keys={has_mouse_keys}, movement_key={has_movement_key}, emits_buttons={emits_buttons})"
        );
        return None;
    }
    log::info!(
        "Installing mouse event tap (mouse_keys={has_mouse_keys}, movement_key={has_movement_key}, emits_buttons={emits_buttons})"
    );

    // Claim the install slot atomically *before* spawning. Closes the race
    // where a live reload could observe `MOUSE_TAP_INSTALLED == false` between
    // the spawn here and the spawned thread's `tap.enable()`, and try to
    // install a second tap. If the claim fails, an installation is already in
    // progress (or completed) — the running tap reads both globals live, so
    // this caller has nothing to do.
    if MOUSE_TAP_INSTALLED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return None;
    }

    let spawn_result = std::thread::Builder::new()
        .name("mouse-event-tap".into())
        .spawn(move || {
            let events_of_interest = vec![
                CGEventType::LeftMouseDown,
                CGEventType::LeftMouseUp,
                CGEventType::RightMouseDown,
                CGEventType::RightMouseUp,
                CGEventType::OtherMouseDown,
                CGEventType::OtherMouseUp,
                CGEventType::ScrollWheel,
                CGEventType::MouseMoved,
                CGEventType::LeftMouseDragged,
                CGEventType::RightMouseDragged,
                CGEventType::OtherMouseDragged,
            ];

            // Tap at the *session* location, not HID. HID taps sit upstream of
            // the window server and coalesce with raw HID delivery; on some
            // Bluetooth mice this either freezes the cursor entirely
            // (issue #739) or pins it to the screen edges because relative
            // movement deltas race with the tap thread (issue #1636, Logitech
            // M720 and friends). Session taps sit downstream of the window
            // server and see post-acceleration button/wheel/movement events,
            // which is everything kanata actually needs and does not interfere
            // with cursor delivery. Note: *posting* synthetic mouse events
            // still uses the HID location; that's unrelated and intentional.
            let tap = match CGEventTap::new(
                CGEventTapLocation::Session,
                CGEventTapPlacement::HeadInsertEventTap,
                CGEventTapOptions::Default,
                events_of_interest,
                move |_proxy, event_type, event| {
                    // Cursor movement (incl. drags while a button is held).
                    // Always pass through — never suppress, or the cursor freezes.
                    if matches!(
                        event_type,
                        CGEventType::MouseMoved
                            | CGEventType::LeftMouseDragged
                            | CGEventType::RightMouseDragged
                            | CGEventType::OtherMouseDragged
                    ) {
                        // Drag-assist: if a kanata-driven button is held,
                        // rewrite this physical MouseMoved *in place* into the
                        // matching Dragged event, then pass that single event
                        // through.
                        //
                        // The earlier approach posted a *separate* synthesized
                        // Dragged and still forwarded the bare MouseMoved. That
                        // works in native AppKit (its drag loop only consumes
                        // Dragged/Up and ignores the stray Moved) but breaks in
                        // Chromium/Electron: blink translates each NSEvent
                        // independently, so an interleaved no-button MouseMoved
                        // between Dragged events reads as the button bouncing
                        // up→down and shatters a fine drag into repeated clicks
                        // (the "連続発火" symptom). Emitting exactly one event
                        // per physical move, already typed as Dragged, gives
                        // both stacks the clean Dragged-only stream a drag
                        // expects.
                        //
                        // Rewriting in place (vs new_mouse_event) also preserves
                        // the physical event's deltaX/deltaY, pressure, etc. — a
                        // freshly synthesized event carries no deltas, which some
                        // drag handlers rely on. WindowServer does not
                        // auto-promote MouseMoved → Dragged across event sources,
                        // so we do the promotion ourselves.
                        if matches!(event_type, CGEventType::MouseMoved) {
                            // (Dragged type, MOUSE_EVENT_BUTTON_NUMBER override).
                            // CGEvent button numbers are 0-indexed: Left=0,
                            // Right=1, Mid=2, Backward=3, Forward=4. Side buttons
                            // ride on OtherMouseDragged with the number
                            // overridden, mirroring the path in `button_action`.
                            let drag_target = if DRAG_LEFT_HELD.load(Ordering::Acquire) {
                                Some((CGEventType::LeftMouseDragged, 0i64))
                            } else if DRAG_RIGHT_HELD.load(Ordering::Acquire) {
                                Some((CGEventType::RightMouseDragged, 1i64))
                            } else if DRAG_MID_HELD.load(Ordering::Acquire) {
                                Some((CGEventType::OtherMouseDragged, 2i64))
                            } else if DRAG_BACKWARD_HELD.load(Ordering::Acquire) {
                                Some((CGEventType::OtherMouseDragged, 3i64))
                            } else if DRAG_FORWARD_HELD.load(Ordering::Acquire) {
                                Some((CGEventType::OtherMouseDragged, 4i64))
                            } else {
                                None
                            };
                            if let Some((dtype, dnumber)) = drag_target {
                                event.set_type(dtype);
                                event.set_integer_value_field(
                                    EventField::MOUSE_EVENT_BUTTON_NUMBER,
                                    dnumber,
                                );
                                // Cancel the click once the drag has traveled
                                // far enough, mirroring the HID path where macOS
                                // drops clickState to 0 after ~8 px. Until then
                                // the press's count rides along so a barely-moved
                                // (multi-)click still registers. Without the
                                // zeroing, a fallback drag keeps clickState ≥ 1
                                // for its whole length and an app that separates
                                // a click from a drag by clickCount sees a click.
                                // Latch DRAG_CANCELLED so the matching MouseUp
                                // (emitted from button_action) also reports 0.
                                //
                                // Travel is absolute displacement from the press
                                // origin, which is not monotonic: a drag that
                                // wanders back toward its start measures short
                                // again. Read the latch first so cancellation is
                                // one-way for the rest of the gesture — real
                                // hardware never revives a click count mid-drag,
                                // and an app that already classified the gesture
                                // as a drag must not see it turn back into a
                                // click.
                                let bi = dnumber as usize;
                                let loc = event.location();
                                let dx = loc.x - DRAG_ORIGIN_X[bi].load(Ordering::Acquire) as f64;
                                let dy = loc.y - DRAG_ORIGIN_Y[bi].load(Ordering::Acquire) as f64;
                                let click_state = if DRAG_CANCELLED[bi].load(Ordering::Acquire) {
                                    0
                                } else if dx.abs() > DRAG_CLICK_CANCEL_PX
                                    || dy.abs() > DRAG_CLICK_CANCEL_PX
                                {
                                    DRAG_CANCELLED[bi].store(true, Ordering::Release);
                                    0
                                } else {
                                    DRAG_CLICK_STATE[bi].load(Ordering::Acquire)
                                };
                                event.set_integer_value_field(
                                    EventField::MOUSE_EVENT_CLICK_STATE,
                                    click_state,
                                );
                                log::trace!(
                                    "drag-assist: rewrite MouseMoved -> Dragged button={dnumber} click_state={click_state} pos=({:.0},{:.0})",
                                    loc.x,
                                    loc.y
                                );
                            }
                        }

                        // The Arc is stashed before this tap is created, so
                        // `get()` is `Some` in practice. Fall back to a plain
                        // pass-through if not, rather than panicking on the
                        // hot path.
                        let mmk_slot = match MOUSE_MOVEMENT_KEY.get() {
                            Some(slot) => slot,
                            None => return CallbackResult::Keep,
                        };
                        if let Some(code) = *mmk_slot.lock() {
                            let fake = KeyEvent::new(code, KeyValue::Tap);
                            if let Err(e) = tx.try_send(fake) {
                                // Drops are expected under high movement rates;
                                // the user only needs one tap to refresh their
                                // hold timer, so this is not user-visible.
                                log::trace!("mouse tap (movement): drop synthetic tap: {e}");
                            }
                        }
                        return CallbackResult::Keep;
                    }

                    if matches!(event_type, CGEventType::ScrollWheel) {
                        let Some(key_event) = scroll_event_to_key_event(event) else {
                            return CallbackResult::Keep;
                        };
                        if !crate::kanata::MAPPED_KEYS.lock().contains(&key_event.code) {
                            return CallbackResult::Keep;
                        }
                        log::debug!("mouse tap (wheel): {key_event:?}");
                        if let Err(e) = tx.try_send(key_event) {
                            log::warn!("mouse tap: failed to send wheel event: {e}");
                            return CallbackResult::Keep;
                        }
                        return CallbackResult::Drop;
                    }

                    let button_number =
                        event.get_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER);
                    let mut key_event = match KeyEvent::try_from((event_type, button_number)) {
                        Ok(ev) => ev,
                        Err(()) => return CallbackResult::Keep,
                    };

                    if !crate::kanata::MAPPED_KEYS.lock().contains(&key_event.code) {
                        return CallbackResult::Keep;
                    }

                    // Track pressed state to convert duplicate presses into repeats,
                    // matching the keyboard event loop behavior.
                    match key_event.value {
                        KeyValue::Release => {
                            crate::kanata::PRESSED_KEYS.lock().remove(&key_event.code);
                        }
                        KeyValue::Press => {
                            let mut pressed_keys = crate::kanata::PRESSED_KEYS.lock();
                            if pressed_keys.contains(&key_event.code) {
                                key_event.value = KeyValue::Repeat;
                            } else {
                                pressed_keys.insert(key_event.code);
                            }
                        }
                        _ => {}
                    }

                    log::debug!("mouse tap: {key_event:?}");

                    if let Err(e) = tx.try_send(key_event) {
                        log::warn!("mouse tap: failed to send event: {e}");
                        return CallbackResult::Keep;
                    }

                    // Suppress the original event so it doesn't reach the system.
                    CallbackResult::Drop
                },
            ) {
                Ok(tap) => tap,
                Err(()) => {
                    log::error!(
                        "Failed to create mouse event tap. \
                         Ensure kanata has Accessibility or Input Monitoring permission \
                         in System Settings > Privacy & Security."
                    );
                    // Release the install claim so a future live reload can
                    // retry once the user grants permission.
                    MOUSE_TAP_INSTALLED.store(false, Ordering::Release);
                    return;
                }
            };

            let Ok(loop_source) = tap.mach_port().create_runloop_source(0) else {
                log::error!("failed to create CFRunLoop source for mouse event tap");
                MOUSE_TAP_INSTALLED.store(false, Ordering::Release);
                return;
            };
            // Safety: kCFRunLoopCommonModes is an extern static from CoreFoundation.
            // Accessing it requires unsafe but is always valid in a running process.
            let mode = unsafe { kCFRunLoopCommonModes };
            CFRunLoop::get_current().add_source(&loop_source, mode);
            tap.enable();
            // MOUSE_TAP_INSTALLED was already set by the caller via
            // compare_exchange before this thread was spawned.
            log::info!("Mouse event tap installed and active.");
            CFRunLoop::run_current();
        });

    match spawn_result {
        Ok(handle) => Some(handle),
        Err(e) => {
            log::error!("failed to spawn mouse event tap thread: {e}");
            MOUSE_TAP_INSTALLED.store(false, Ordering::Release);
            None
        }
    }
}

/// Re-attempt installing the mouse event tap after a live reload. The running
/// tap callback already reads `MAPPED_KEYS`, `MOUSE_MOVEMENT_KEY` and
/// `MOUSE_EMITS_BUTTONS` live, so if the tap is already up there is nothing to
/// do — but if a reload introduces the first mouse key in defsrc, the first
/// `mouse-movement-key`, or the first mouse-button *output*, the startup-time
/// install gate may have skipped installation, and we need to install now.
pub fn ensure_mouse_listener_installed_after_reload() {
    if MOUSE_TAP_INSTALLED.load(Ordering::Acquire) {
        // Existing tap reads MAPPED_KEYS, MOUSE_MOVEMENT_KEY and
        // MOUSE_EMITS_BUTTONS live.
        return;
    }
    let Some(tx) = MOUSE_TAP_TX.get().cloned() else {
        log::debug!("mouse tap reload hook: no tx stashed yet, skipping");
        return;
    };
    let Some(mmk) = MOUSE_MOVEMENT_KEY.get().cloned() else {
        log::debug!("mouse tap reload hook: no mouse_movement_key stashed yet, skipping");
        return;
    };
    let Some(emb) = MOUSE_EMITS_BUTTONS.get().cloned() else {
        log::debug!("mouse tap reload hook: no emits_mouse_buttons stashed yet, skipping");
        return;
    };
    let mapped = crate::kanata::MAPPED_KEYS.lock();
    let _ = start_mouse_listener(tx, &mapped, mmk, emb);
}

#[cfg(test)]
mod scroll_event_tests {
    use super::*;

    #[test]
    fn hardware_scroll_is_remappable() {
        assert!(is_remappable_scroll(0, false));
    }

    #[test]
    fn synthesized_scroll_passes_through() {
        assert!(!is_remappable_scroll(4242, false));
    }

    #[test]
    fn continuous_scroll_passes_through() {
        assert!(!is_remappable_scroll(0, true));
    }

    #[test]
    fn any_mapped_wheel_key_counts_as_wheel_input() {
        let mut mapped_keys = MappedKeys::default();
        mapped_keys.insert(OsCode::KEY_A);
        mapped_keys.insert(OsCode::BTN_LEFT);
        assert!(!has_wheel_keys(&mapped_keys));
        mapped_keys.insert(OsCode::MouseWheelLeft);
        assert!(has_wheel_keys(&mapped_keys));
    }
}

#[cfg(all(test, not(feature = "simulated_output"), not(feature = "passthru_ahk")))]
mod mouse_move_tests {
    use super::*;
    use core_graphics::display::CGSize;

    fn rect(x: CGFloat, y: CGFloat, w: CGFloat, h: CGFloat) -> CGRect {
        CGRect::new(&CGPoint::new(x, y), &CGSize::new(w, h))
    }

    fn xy(point: CGPoint) -> (CGFloat, CGFloat) {
        (point.x, point.y)
    }

    #[test]
    fn position_on_a_display_is_left_alone() {
        let displays = [rect(0.0, 0.0, 2560.0, 1440.0)];
        let clamped = KbdOut::clamp_move_target(
            CGPoint::new(100.0, 200.0),
            CGPoint::new(100.0, 200.0),
            &displays,
        );
        assert_eq!(xy(clamped), (100.0, 200.0));
    }

    #[test]
    fn position_past_an_edge_is_pulled_back_onto_the_origin_display() {
        let displays = [rect(0.0, 0.0, 2560.0, 1440.0)];
        let clamped = KbdOut::clamp_move_target(
            CGPoint::new(100.0, 200.0),
            CGPoint::new(9000.0, -300.0),
            &displays,
        );
        assert_eq!(xy(clamped), (2559.0, 0.0));
    }

    #[test]
    fn a_target_on_a_second_display_is_not_an_edge() {
        let displays = [
            rect(0.0, 0.0, 2560.0, 1440.0),
            rect(2560.0, 0.0, 1920.0, 1080.0),
        ];
        let clamped = KbdOut::clamp_move_target(
            CGPoint::new(100.0, 500.0),
            CGPoint::new(2600.0, 500.0),
            &displays,
        );
        assert_eq!(xy(clamped), (2600.0, 500.0));
    }

    #[test]
    fn a_move_into_a_gap_pins_to_the_origin_display_edge() {
        let displays = [
            rect(0.0, 0.0, 1000.0, 1000.0),
            rect(2000.0, 0.0, 1000.0, 1000.0),
        ];
        let clamped = KbdOut::clamp_move_target(
            CGPoint::new(900.0, 500.0),
            CGPoint::new(1050.0, 500.0),
            &displays,
        );
        assert_eq!(xy(clamped), (999.0, 500.0));
    }

    #[test]
    fn a_move_far_enough_lands_on_the_display_across_a_gap() {
        let displays = [
            rect(0.0, 0.0, 1000.0, 1000.0),
            rect(2000.0, 0.0, 1000.0, 1000.0),
        ];
        let clamped = KbdOut::clamp_move_target(
            CGPoint::new(900.0, 500.0),
            CGPoint::new(2100.0, 500.0),
            &displays,
        );
        assert_eq!(xy(clamped), (2100.0, 500.0));
    }

    #[test]
    fn a_move_past_a_dead_band_does_not_jump_perpendicular() {
        // External display vertically offset below the main one: the band
        // y in [1380, 1440) beside it belongs to no display.
        let displays = [
            rect(0.0, 0.0, 2560.0, 1440.0),
            rect(2560.0, 300.0, 1920.0, 1080.0),
        ];
        let clamped = KbdOut::clamp_move_target(
            CGPoint::new(2559.0, 1439.0),
            CGPoint::new(2759.0, 1439.0),
            &displays,
        );
        assert_eq!(xy(clamped), (2559.0, 1439.0));
    }

    #[test]
    fn a_teleport_target_falls_to_the_nearest_display() {
        // set_mouse has no move origin; its target falls to the nearest
        // display instead.
        let displays = [
            rect(0.0, 0.0, 1000.0, 1000.0),
            rect(2000.0, 0.0, 1000.0, 1000.0),
        ];
        let clamped = KbdOut::clamp_to_displays(CGPoint::new(1900.0, 500.0), &displays);
        assert_eq!(xy(clamped), (2000.0, 500.0));
    }

    #[test]
    fn no_known_displays_leaves_the_position_untouched() {
        let clamped = KbdOut::clamp_to_displays(CGPoint::new(9000.0, 9000.0), &[]);
        assert_eq!(xy(clamped), (9000.0, 9000.0));
    }

    #[test]
    fn a_display_that_went_away_is_skipped_instead_of_panicking() {
        // A display disconnected between listing the active displays and
        // reading their bounds reports a zero-size rectangle.
        let displays = [rect(0.0, 0.0, 0.0, 0.0), rect(0.0, 0.0, 2560.0, 1440.0)];
        let clamped = KbdOut::clamp_to_displays(CGPoint::new(9000.0, 100.0), &displays);
        assert_eq!(xy(clamped), (2559.0, 100.0));
    }

    #[test]
    fn a_sequence_of_moves_accumulates_from_the_last_posted_position() {
        let displays = [rect(0.0, 0.0, 2560.0, 1440.0)];
        let right_5 = CalculatedMouseMove {
            direction: MoveDirection::Right,
            distance: 5,
        };
        let mut origin = CGPoint::new(100.0, 100.0);
        for _ in 0..100 {
            origin = KbdOut::moved_position(origin, &right_5, &displays);
        }
        assert_eq!(xy(origin), (600.0, 100.0));
    }

    #[test]
    fn a_flushed_diagonal_reaches_the_neighbour_the_moves_reach_one_by_one() {
        // Two adjacent same-height displays; a buffered [Right, Down] pair
        // aimed past the shared bottom corner. The Right component reaches
        // the neighbour, so the flush must land there too, exactly where the
        // same moves posted one by one land — not back on the first
        // display's inner corner.
        let displays = [
            rect(0.0, 0.0, 1000.0, 1000.0),
            rect(1000.0, 0.0, 1000.0, 1000.0),
        ];
        let moves = [
            CalculatedMouseMove {
                direction: MoveDirection::Right,
                distance: 100,
            },
            CalculatedMouseMove {
                direction: MoveDirection::Down,
                distance: 100,
            },
        ];
        let flushed = KbdOut::moved_position_many(CGPoint::new(950.0, 950.0), &moves, &displays);
        let mut sequential = CGPoint::new(950.0, 950.0);
        for mv in &moves {
            sequential = KbdOut::moved_position(sequential, mv, &displays);
        }
        assert_eq!(xy(flushed), xy(sequential));
        assert_eq!(xy(flushed), (1050.0, 999.0));
    }

    #[test]
    fn a_flush_from_an_inner_corner_does_not_stick() {
        let displays = [
            rect(0.0, 0.0, 1000.0, 1000.0),
            rect(1000.0, 0.0, 1000.0, 1000.0),
        ];
        let moves = [
            CalculatedMouseMove {
                direction: MoveDirection::Right,
                distance: 100,
            },
            CalculatedMouseMove {
                direction: MoveDirection::Down,
                distance: 100,
            },
        ];
        // Holding the same diagonal from the pinned corner must keep moving
        // the cursor, not reproduce the corner forever: it advances 100 px
        // per flush until the neighbour's far edge.
        let mut origin = CGPoint::new(999.0, 999.0);
        for _ in 0..50 {
            origin = KbdOut::moved_position_many(origin, &moves, &displays);
        }
        assert_eq!(xy(origin), (1999.0, 999.0));
    }

    #[test]
    fn a_sequence_into_an_edge_clamps_and_reverses_without_dead_travel() {
        let displays = [rect(0.0, 0.0, 2560.0, 1440.0)];
        let right_5 = CalculatedMouseMove {
            direction: MoveDirection::Right,
            distance: 5,
        };
        let left_5 = CalculatedMouseMove {
            direction: MoveDirection::Left,
            distance: 5,
        };
        let mut origin = CGPoint::new(2500.0, 100.0);
        for _ in 0..100 {
            origin = KbdOut::moved_position(origin, &right_5, &displays);
        }
        assert_eq!(xy(origin), (2559.0, 100.0));
        origin = KbdOut::moved_position(origin, &left_5, &displays);
        assert_eq!(xy(origin), (2554.0, 100.0));
    }

    #[test]
    fn a_fresh_driven_position_is_reused_as_the_origin() {
        let driven = Some((CGPoint::new(10.0, 20.0), SystemTime::now()));
        assert_eq!(fresh_driven_position(&driven).map(xy), Some((10.0, 20.0)));
    }

    #[test]
    fn a_stale_driven_position_falls_back_to_the_os_cursor() {
        // Wall-clock age, so a system sleep between the record and the next
        // move expires the entry too.
        let stale = SystemTime::now()
            .checked_sub(MOUSE_RESYNC_AFTER + Duration::from_millis(1))
            .expect("wall clock is past the epoch");
        let driven = Some((CGPoint::new(10.0, 20.0), stale));
        assert_eq!(fresh_driven_position(&driven).map(xy), None);
    }

    #[test]
    fn a_wall_clock_step_backwards_counts_as_stale() {
        let future = SystemTime::now() + Duration::from_secs(60);
        let driven = Some((CGPoint::new(10.0, 20.0), future));
        assert_eq!(fresh_driven_position(&driven).map(xy), None);
    }

    #[test]
    fn without_a_driven_position_the_os_cursor_is_used() {
        assert_eq!(fresh_driven_position(&None).map(xy), None);
    }

    /// Posts real mouse events: warps the cursor to a known position and then
    /// moves it right for a fraction of a second. Opt in with
    /// `cargo test move_mouse_posts_accumulate -- --ignored --nocapture`;
    /// it is ignored so it never runs in CI or a plain `cargo test`.
    #[test]
    #[ignore = "moves the real cursor for ~1s"]
    fn move_mouse_posts_accumulate_instead_of_re_reading_the_os_cursor() {
        let mut kbd = KbdOut::new().expect("KbdOut::new");

        // Start from a known position with plenty of room to the right, on
        // whatever machine runs this.
        let main = CGDisplay::main().bounds();
        let start = CGPoint::new(
            main.origin.x + 100.0,
            main.origin.y + main.size.height / 2.0,
        );
        kbd.set_mouse(start.x as u16, start.y as u16)
            .expect("set_mouse");

        const MOVES: u16 = 100;
        const DISTANCE: u16 = 5; // 500 px total, within any main display width
        let expected = f64::from(MOVES) * f64::from(DISTANCE);

        // Let the warp settle so the pre-move reading is accurate.
        std::thread::sleep(Duration::from_millis(250));
        let before = KbdOut::make_event().unwrap().location();

        for _ in 0..MOVES {
            kbd.move_mouse(CalculatedMouseMove {
                direction: MoveDirection::Right,
                distance: DISTANCE,
            })
            .expect("move_mouse");
            // kanata's tick loop posts moves roughly every millisecond.
            std::thread::sleep(Duration::from_millis(1));
        }

        // Let the last posted move settle so the post-move reading is final.
        std::thread::sleep(Duration::from_millis(250));
        let after = KbdOut::make_event().unwrap().location();

        let traveled = after.x - before.x;
        println!(
            "posted {MOVES} moves x {DISTANCE}px = {expected}px; cursor traveled {traveled}px"
        );
        assert!(
            traveled >= expected * 0.9,
            "expected at least 90% of {expected}px, got {traveled}px"
        );
    }
}
