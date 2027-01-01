//! Implements the glue between OS input/output and keyberon state management.

#[cfg(all(target_os = "windows", feature = "gui"))]
use crate::gui::win::*;
use anyhow::{Result, bail};
use kanata_parser::sequences::*;
use log::{error, info};
use parking_lot::Mutex;
use std::sync::mpsc::{Receiver, SyncSender as Sender, TryRecvError};

/// Reorders events so modifiers are processed first on press, last on release.
fn collect_and_sort_events(
    first_event: KeyEvent,
    rx: &Receiver<KeyEvent>,
    events: &mut Vec<KeyEvent>,
) {
    events.clear();
    events.push(first_event);
    while let Ok(ev) = rx.try_recv() {
        events.push(ev);
    }
    if events.len() > 1 {
        log::debug!("collected {} events, reordering", events.len());
        events.sort_by(|a, b| {
            let a_is_mod = a.code.is_modifier();
            let b_is_mod = b.code.is_modifier();
            // Same modifier status: preserve original order
            if a_is_mod == b_is_mod {
                return std::cmp::Ordering::Equal;
            }
            let a_is_press = matches!(a.value, KeyValue::Press | KeyValue::Repeat);
            let b_is_press = matches!(b.value, KeyValue::Press | KeyValue::Repeat);
            // Different event types (press vs release): preserve original order
            // to maintain valid total ordering
            if a_is_press != b_is_press {
                return std::cmp::Ordering::Equal;
            }
            // Same event type, different modifier status: reorder
            if a_is_press {
                // Press/Repeat: modifiers first
                if a_is_mod {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Greater
                }
            } else {
                // Release: modifiers last
                if a_is_mod {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Less
                }
            }
        });
        log::debug!("reordered: {:?}", events);
    }
}

#[cfg(any(
    feature = "passthru_ahk",
    all(feature = "simulated_input", feature = "simulated_output")
))]
use std::sync::mpsc::Sender as ASender;

use kanata_keyberon::action::ReleasableState;
#[cfg(feature = "tcp_server")]
use kanata_keyberon::action::{Action, HoldTapReason};
use kanata_keyberon::key_code::*;
use kanata_keyberon::layout::{CustomEvent, Event, Layout, State};

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time;

#[cfg(feature = "tcp_server")]
use crate::SocketAddrWrapper;
use crate::ValidatedArgs;
use crate::oskbd::{KeyEvent, *};
#[cfg(feature = "tcp_server")]
use crate::tcp_server::simple_sexpr_to_json_array;
use kanata_parser::cfg;
use kanata_parser::cfg::list_actions::*;
use kanata_parser::cfg::*;
use kanata_parser::custom_action::*;
pub use kanata_parser::keys::*;
#[cfg(feature = "tcp_server")]
use kanata_tcp_protocol::LiveKeyAction;
use kanata_tcp_protocol::ServerMessage;

mod clipboard;
use clipboard::*;

mod dynamic_macro;
use dynamic_macro::*;

mod key_repeat;

mod millisecond_counting;
pub use millisecond_counting::*;

mod scroll;
use scroll::*;

mod sequences;
use sequences::*;

pub mod cfg_forced;
use cfg_forced::*;

#[cfg(feature = "cmd")]
mod cmd;
#[cfg(feature = "cmd")]
use cmd::*;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::*;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod linux;

#[cfg(target_os = "macos")]
mod macos;

mod output_logic;
use output_logic::*;

#[cfg(target_os = "unknown")]
mod unknown;

mod caps_word;
pub use caps_word::*;

pub mod debounce;
pub use debounce::*;

type HashSet<T> = rustc_hash::FxHashSet<T>;
type HashMap<K, V> = rustc_hash::FxHashMap<K, V>;

/// State of pressed keys on the physical keyboard.
///
/// Notably this is not what keys kanata is outputting as pressed.
#[cfg(not(all(target_os = "windows", not(feature = "interception_driver"))))]
pub(crate) static PRESSED_KEYS: Lazy<Mutex<HashSet<OsCode>>> =
    Lazy::new(|| Mutex::new(HashSet::default()));
#[cfg(all(target_os = "windows", not(feature = "interception_driver")))]
pub(crate) static PRESSED_KEYS: Lazy<Mutex<HashMap<OsCode, web_time::Instant>>> =
    Lazy::new(|| Mutex::new(HashMap::default()));

/// Exit code to use when emergency exit (LCtrl+Space+Escape) is triggered.
/// Configurable via --emergency-exit-code CLI argument. Default is 0.
pub static EMERGENCY_EXIT_CODE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

pub struct Kanata {
    /// Handle to some OS keyboard output mechanism.
    pub kbd_out: KbdOut,
    /// Paths to one or more configuration files that define kanata's behaviour.
    pub cfg_paths: Vec<PathBuf>,
    /// Index into `cfg_paths`, used to know which file to live reload. Changes when cycling
    /// through the configuration files.
    pub cur_cfg_idx: usize,
    /// Files included via (include "path") in the configuration.
    /// The potential key outputs of every key input. Used for managing key repeat.
    pub key_outputs: cfg::KeyOutputs,
    /// Handle to the keyberon library layout.
    pub layout: cfg::KanataLayout,
    /// Reusable vec (to save on allocations) that stores the currently active output keys.
    /// This can be cleared and reused in various procedures as buffer space.
    pub cur_keys: Vec<KeyCode>,
    /// Reusable vec (to save on allocations) that stores the active output keys from the previous
    /// tick. This must only be updated once per tick and must not be modified outside of the one
    /// procedure that updates it.
    pub prev_keys: Vec<KeyCode>,
    /// Virtual keys queued for release by release-all-vkeys, in reverse order so that the next
    /// one is popped from the back. One is released per tick, matching the rate at which the
    /// layout processes inputs, so that many virtual keys do not overflow its input queue.
    pub vkeys_to_release: Vec<u16>,
    /// Used for printing layer info to the info log when changing layers.
    pub layer_info: Vec<LayerInfo>,
    /// Used to track when a layer change occurs.
    pub prev_layer: usize,
    /// Vertical scrolling state tracker. Is Some(...) when a vertical scrolling action is active
    /// and None otherwise.
    pub scroll_state: Option<ScrollState>,
    /// Horizontal scrolling state. Is Some(...) when a horizontal scrolling action is active and
    /// None otherwise.
    pub hscroll_state: Option<ScrollState>,
    /// Vertical mouse movement state. Is Some(...) when vertical mouse movement is active and None
    /// otherwise.
    pub move_mouse_state_vertical: Option<MoveMouseState>,
    /// Horizontal mouse movement state. Is Some(...) when horizontal mouse movement is active and
    /// None otherwise.
    pub move_mouse_state_horizontal: Option<MoveMouseState>,
    /// A list of mouse speed modifiers in percentages by which mouse travel distance is scaled.
    pub move_mouse_speed_modifiers: Vec<u16>,
    /// A list of mouse wheel speed modifiers in percentages by which scroll distance is scaled.
    pub mousewheel_speed_modifiers: Vec<u16>,
    /// Gamepad config declared by `defgamepad`, kept for live reload. `None`
    /// without one: mapped `pad-*` input requires a declaration, even an
    /// empty one.
    pub gamepad_config: Option<kanata_parser::gamepad::GamepadConfig>,
    /// Handle on the controller backend. `None` until
    /// `start_gamepad_handling_if_configured` runs, and permanently `None` for
    /// configurations that never mention a controller, which is what keeps
    /// kanata from opening controller devices it was not asked to touch.
    pub gamepad: Option<crate::gamepad::GamepadHandle>,
    /// Carries fractional pointer and scroll movement between ticks.
    gamepad_accumulator: crate::gamepad::Accumulator,
    /// Whether the last sample found a stick asking for continuous movement.
    ///
    /// Read by `is_idle`. A stick held at a deflection reports *nothing* — it
    /// is already where the user put it — so without this the processing loop
    /// would conclude it had nothing to do and block, and the pointer would
    /// freeze mid-push until the controller happened to send another event.
    /// The keyboard-driven mouse states are in `is_idle` for the same reason.
    gamepad_moving: bool,
    /// Whether a debounced controller threshold crossing is waiting to settle.
    gamepad_debounce_pending: bool,
    /// Reusable allocation for accumulating edge triggers during `tick` calls,
    /// for later processing.
    pub(crate) gamepad_triggered_edges: Vec<kanata_parser::gamepad::PadEdge>,
    /// The user configuration for backtracking to find valid sequences. See
    /// <../../docs/sequence-adding-chords-ideas.md> for more info.
    pub sequence_backtrack_modcancel: bool,
    /// The user configuration for sequences be permanently on.
    pub sequence_always_on: bool,
    /// Default sequence input mode for use with always-on.
    pub sequence_input_mode: SequenceInputMode,
    /// Default sequence timeout for use with always-on.
    pub sequence_timeout: u16,
    /// Tracks sequence progress. Is Some(...) when in sequence mode and None otherwise.
    pub sequence_state: SequenceState,
    /// Valid sequences defined in the user configuration.
    pub sequences: cfg::KeySeqsToFKeys,
    /// Stores the user recored dynamic macros.
    pub dynamic_macros: HashMap<u16, Vec<DynamicMacroItem>>,
    /// Tracks the progress of an active dynamic macro. Is Some(...) when a dynamic macro is being
    /// replayed and None otherwise.
    pub dynamic_macro_replay_state: Option<DynamicMacroReplayState>,
    /// Tracks the inputs for a dynamic macro recording. Is Some(...) when a dynamic macro is
    /// being recorded and None otherwise.
    pub dynamic_macro_record_state: Option<DynamicMacroRecordState>,
    /// Global overrides defined in the user configuration.
    pub overrides: Overrides,
    /// Reusable allocations to help with computing whether overrides are active based on key
    /// outputs.
    pub override_states: OverrideStates,
    /// Time of the last tick to know how many tick iterations to run, to achieve a 1ms tick
    /// interval more closely.
    last_tick: web_time::Instant,
    /// Tracks the non-whole-millisecond gaps between ticks to know when to do another tick
    /// iteration without sleeping, to achive a 1ms tick interval more closely.
    time_remainder: u128,
    /// Is true if a live reload was requested by the user and false otherwise.
    live_reload_requested: bool,
    #[cfg(any(target_os = "linux", target_os = "android"))]
    /// Linux input paths in the user configuration.
    pub kbd_in_paths: Vec<String>,
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
    /// Tracks the user configuration to continue or abort if no devices are found.
    continue_if_no_devices: bool,
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
    /// Tracks the Linux/Macos user configuration for device names (instead of paths) that should be
    /// included for interception and processing by kanata.
    pub include_names: Option<Vec<String>>,
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
    /// Tracks the Linux/Macos user configuration for device names (instead of paths) that should be
    /// excluded for interception and processing by kanata.
    pub exclude_names: Option<Vec<String>>,
    /// Device ID mappings from `definputdevices` configuration block.
    pub input_devices: Option<Vec<(std::num::NonZeroU8, kanata_parser::cfg::InputDeviceMatcher)>>,
    #[cfg(target_os = "windows")]
    /// Tracks whether Kanata should try to synchronize keystates with the Windows OS.
    /// Has no effect on Interception. Fixes some use cases related to admin window permissions and
    /// potentially locking via Win+L.
    pub windows_sync_keystates: WinSyncKeystateBehaviour,
    #[cfg(all(feature = "interception_driver", target_os = "windows"))]
    /// Used to know which input device to treat as a mouse for intercepting and processing inputs
    /// by kanata.
    intercept_mouse_hwids: Option<Vec<[u8; HWID_ARR_SZ]>>,
    #[cfg(all(feature = "interception_driver", target_os = "windows"))]
    /// Used to know which mouse input devices to exclude from processing inputs by kanata. This is
    /// mutually exclusive from `intercept_mouse_hwids` and kanata will panic if both are included.
    intercept_mouse_hwids_exclude: Option<Vec<[u8; HWID_ARR_SZ]>>,
    #[cfg(all(feature = "interception_driver", target_os = "windows"))]
    /// Used to know which input device to treat as a keyboard for intercepting and processing inputs
    /// by kanata.
    intercept_kb_hwids: Option<Vec<[u8; HWID_ARR_SZ]>>,
    #[cfg(all(feature = "interception_driver", target_os = "windows"))]
    /// Used to know which keyboard input devices to exclude from processing inputs by kanata. This
    /// is mutually exclusive from `intercept_kb_hwids` and kanata will panic if both are included.
    intercept_kb_hwids_exclude: Option<Vec<[u8; HWID_ARR_SZ]>>,
    /// User configuration to do logging of layer changes or not.
    log_layer_changes: bool,
    /// When `true`, `log_layer_changes` prints only the *name* of the layer to the log. When `false`, the entire layer definition is printed.
    log_layer_changes_name_only: bool,
    /// Tracks the caps-word state. Is Some(...) if caps-word is active and None otherwise.
    pub caps_word: Option<CapsWordState>,
    /// Config items from `defcfg`.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub x11_repeat_rate: Option<KeyRepeatSettings>,
    /// Determines what types of devices to grab based on autodetection mode.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub device_detect_mode: DeviceDetectMode,
    /// Fake key actions that are waiting for a certain duration of kanata idling.
    pub waiting_for_idle: HashSet<FakeKeyOnIdle>,
    /// Fake key actions that are waiting for a certain duration of physical keyboard idling,
    /// as opposed to `waiting_for_idle`, for which non-idling is extended by ongoing kanata state
    /// processing, such as `caps_word` or `one_shot` terminations.
    pub waiting_for_physical_idle: HashSet<FakeKeyOnIdle>,
    /// Fake key actions that are being held and are pending release.
    /// The key is the coordinate and the value is the number of ticks until release should be
    /// done.
    pub vkeys_pending_release: HashMap<Coord, u16>,
    /// Number of ticks since kanata was idle.
    pub ticks_since_idle: u16,
    /// Number of ticks since physical keyboards were all idle.
    pub ticks_since_physical_idle: u16,
    /// If a mousemove action is active and another mousemove action is activated,
    /// reuse the acceleration state.
    movemouse_inherit_accel_state: bool,
    /// Removes jaggedneess of vertical and horizontal mouse movements when used
    /// simultaneously at the cost of increased mousemove actions latency.
    movemouse_smooth_diagonals: bool,
    /// If movemouse_smooth_diagonals is enabled, the previous mouse actions
    /// gets stored in this buffer and if the next movemouse action is opposite axis
    /// than the one stored in the buffer, both events are outputted at the same time.
    movemouse_buffer: Option<(Axis, CalculatedMouseMove)>,
    override_release_on_activation: bool,
    /// Configured maximum for dynamic macro recording, to protect users from themselves if they
    /// have accidentally left it on.
    dynamic_macro_max_presses: u16,
    /// Determines behaviour of replayed dynamic macros.
    dynamic_macro_replay_behaviour: ReplayBehaviour,
    /// Keys that should be unmodded. If non-empty, any modifier should be cleared.
    unmodded_keys: Vec<KeyCode>,
    /// Modifiers to be cleared in case the above is non-empty.
    unmodded_mods: UnmodMods,
    /// Keys that should be unshifted. If non-empty, left+right shift keys should be cleared.
    unshifted_keys: Vec<KeyCode>,
    /// Keys that are suppressed.
    suppressed_keys: Vec<KeyCode>,
    /// Keep track of last pressed key for [`CustomAction::Repeat`].
    last_pressed_key: KeyCode,
    /// Names of fake keys mapped to their index in the fake keys row
    pub virtual_keys: HashMap<String, usize>,
    /// The maximum value of the any time-dependent check in the configuration.
    pub max_key_timing_check: u16,
    #[cfg(feature = "tcp_server")]
    tcp_server_address: Option<SocketAddrWrapper>,
    #[cfg(feature = "tcp_server")]
    danger_tcp_allow_keylogging: bool,
    #[cfg(all(target_os = "windows", feature = "gui"))]
    /// Various GUI-related options.
    pub gui_opts: CfgOptionsGui,
    pub allow_hardware_repeat: bool,
    /// When > 0, it means macros should be cancelled on the next press.
    /// Upon cancelling this should be set to 0.
    pub macro_on_press_cancel_duration: u32,
    /// Stores user's saved clipboard contents.
    pub saved_clipboard_content: SavedClipboardData,
    #[cfg(feature = "zippychord")]
    zippy_configs: Vec<(Arc<ZchPossibleChords>, ZchConfig)>,
    // if set, key taps of this code are sent whenever mouse movement events are passed through
    #[cfg(any(
        all(target_os = "windows", feature = "interception_driver"),
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "unknown"
    ))]
    pub(crate) mouse_movement_key: Arc<Mutex<Option<OsCode>>>,
    /// Whether the loaded config outputs mouse buttons. Gates installing the
    /// macOS mouse event tap (for drag-assist) so configs that never emit mouse
    /// buttons do not request the extra Accessibility / Input Monitoring
    /// permission. Shared with the tap's install gate and updated on reload.
    #[cfg(target_os = "macos")]
    pub(crate) emits_mouse_buttons: Arc<Mutex<bool>>,
    /// Time when kanata started (for uptime tracking)
    #[cfg(feature = "tcp_server")]
    start_time: web_time::Instant,
    /// Whether last reload was successful
    #[cfg(feature = "tcp_server")]
    last_reload_ok: bool,
    /// Debounce settings, read once when the event loop starts. Live reload does not apply them.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    debounce_duration_ms: u16,
    #[cfg(any(target_os = "linux", target_os = "android"))]
    debounce_algorithm: kanata_parser::cfg::debounce_algorithm::DebounceAlgorithm,
}

#[derive(PartialEq, Clone, Copy)]
pub enum Axis {
    Vertical,
    Horizontal,
}

impl From<MoveDirection> for Axis {
    fn from(val: MoveDirection) -> Axis {
        match val {
            MoveDirection::Up | MoveDirection::Down => Axis::Vertical,
            MoveDirection::Left | MoveDirection::Right => Axis::Horizontal,
        }
    }
}

/// Represents reload actions that need to be processed after releasing borrows
enum ReloadAction {
    Reload,
    ReloadNext,
    ReloadPrev,
    ReloadNum(usize),
    ReloadFile(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalculatedMouseMove {
    pub direction: MoveDirection,
    pub distance: u16,
}

pub struct MoveMouseState {
    pub direction: MoveDirection,
    pub interval: u16,
    pub ticks_until_move: u16,
    pub distance: u16,
    pub move_mouse_accel_state: Option<MoveMouseAccelState>,
}

#[derive(Clone, Copy)]
pub struct MoveMouseAccelState {
    pub accel_ticks_from_min: u16,
    pub accel_ticks_until_max: u16,
    pub accel_increment: f64,
    pub min_distance: u16,
    pub max_distance: u16,
}

use once_cell::sync::Lazy;

pub(crate) static MAPPED_KEYS: Lazy<Mutex<cfg::MappedKeys>> =
    Lazy::new(|| Mutex::new(cfg::MappedKeys::default()));

const LINUX_PERMISSIONS_ERROR: &str = "Failed to open the output uinput device. Make sure you added the user executing kanata to the 'uinput' group and that the 'uinput' group is configured correctly.\nSee for more detail: https://github.com/jtroo/kanata/blob/main/docs/setup-linux.md";

#[cfg(feature = "tcp_server")]
fn tap_hold_reason(reason: HoldTapReason) -> String {
    use HoldTapReason::*;
    match reason {
        ReleaseBeforeTimeout => "release-before-timeout",
        ReleaseAfterTimeout => "release-after-timeout",
        Timeout => "timeout",
        OtherKeyPress => "other-key-press",
        PermissiveHold => "permissive-hold",
        ReleaseOrder => "release-order",
        PriorIdle => "prior-idle",
        CustomTapKeys => "custom-tap-keys",
        CustomHold => "custom-hold",
        CustomReleaseTrigger => "custom-release-trigger",
        OppositeHand => "opposite-hand",
        SameHandRoll => "same-hand-roll",
        NeutralKey => "neutral-key",
        UnknownHand => "unknown-hand",
    }
    .to_owned()
}

impl Kanata {
    pub fn new(args: &ValidatedArgs) -> Result<Self> {
        let cfg = match cfg::new_from_file(&args.paths[0]) {
            Ok(c) => c,
            Err(e) => {
                log::error!("{e:?}");
                bail!("failed to parse file");
            }
        };

        let kbd_out = match KbdOut::new(
            #[cfg(any(target_os = "linux", target_os = "android"))]
            &args.symlink_path,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            cfg.options.linux_opts.linux_use_trackpoint_property,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            &cfg.options.linux_opts.linux_output_name,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            match cfg.options.linux_opts.linux_output_bus_type {
                LinuxCfgOutputBusType::BusUsb => evdev::BusType::BUS_USB,
                LinuxCfgOutputBusType::BusI8042 => evdev::BusType::BUS_I8042,
                LinuxCfgOutputBusType::BusVirtual => evdev::BusType::BUS_VIRTUAL,
            },
        ) {
            Ok(kbd_out) => kbd_out,
            Err(err) => {
                error!("{LINUX_PERMISSIONS_ERROR}");
                bail!(err)
            }
        };

        #[cfg(target_os = "windows")]
        unsafe {
            log::info!("Asking Windows to improve timer precision");
            if winapi::um::timeapi::timeBeginPeriod(1) == winapi::um::mmsystem::TIMERR_NOCANDO {
                bail!("failed to improve timer precision");
            }
        }

        #[cfg(target_os = "windows")]
        unsafe {
            log::info!("Asking Windows to increase process priority");
            winapi::um::processthreadsapi::SetPriorityClass(
                winapi::um::processthreadsapi::GetCurrentProcess(),
                winapi::um::winbase::REALTIME_PRIORITY_CLASS,
            );
        }

        update_kbd_out(&cfg.options, &kbd_out)?;

        #[cfg(target_os = "windows")]
        set_win_altgr_behaviour(cfg.options.windows_opts.windows_altgr);

        *MAPPED_KEYS.lock() = cfg.mapped_keys;
        #[cfg(feature = "zippychord")]
        {
            *zch() = Default::default();
            zch().zch_configure(cfg.zippy_configs.first().cloned().unwrap_or_default());
        }

        Ok(Self {
            kbd_out,
            cfg_paths: args.paths.clone(),
            cur_cfg_idx: 0,
            key_outputs: cfg.key_outputs,
            layout: cfg.layout,
            layer_info: cfg.layer_info,
            cur_keys: Vec::new(),
            prev_keys: Vec::new(),
            vkeys_to_release: Vec::new(),
            prev_layer: 0,
            scroll_state: None,
            hscroll_state: None,
            move_mouse_state_vertical: None,
            move_mouse_state_horizontal: None,
            move_mouse_speed_modifiers: Vec::new(),
            mousewheel_speed_modifiers: Vec::new(),
            gamepad_config: cfg.gamepad,
            gamepad: None,
            gamepad_accumulator: Default::default(),
            gamepad_moving: false,
            gamepad_debounce_pending: false,
            gamepad_triggered_edges: Vec::new(),
            sequence_backtrack_modcancel: cfg.options.sequence_backtrack_modcancel,
            sequence_always_on: cfg.options.sequence_always_on,
            sequence_input_mode: cfg.options.sequence_input_mode,
            sequence_timeout: cfg.options.sequence_timeout,
            sequence_state: SequenceState::new(),
            sequences: cfg.sequences,
            last_tick: web_time::Instant::now(),
            time_remainder: 0,
            live_reload_requested: false,
            overrides: cfg.overrides,
            override_states: OverrideStates::new(),
            #[cfg(target_os = "macos")]
            include_names: cfg.options.macos_opts.macos_dev_names_include,
            #[cfg(target_os = "macos")]
            exclude_names: cfg.options.macos_opts.macos_dev_names_exclude,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            kbd_in_paths: cfg.options.linux_opts.linux_dev,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            continue_if_no_devices: cfg.options.linux_opts.linux_continue_if_no_devs_found,
            #[cfg(target_os = "macos")]
            continue_if_no_devices: cfg.options.macos_opts.macos_continue_if_no_devs_found,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            include_names: cfg.options.linux_opts.linux_dev_names_include,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            exclude_names: cfg.options.linux_opts.linux_dev_names_exclude,
            #[cfg(target_os = "windows")]
            windows_sync_keystates: cfg.options.windows_opts.windows_sync_keystates,
            #[cfg(all(feature = "interception_driver", target_os = "windows"))]
            intercept_mouse_hwids: cfg.options.wintercept_opts.windows_interception_mouse_hwids,
            #[cfg(all(feature = "interception_driver", target_os = "windows"))]
            intercept_mouse_hwids_exclude: cfg
                .options
                .wintercept_opts
                .windows_interception_mouse_hwids_exclude,
            #[cfg(all(feature = "interception_driver", target_os = "windows"))]
            intercept_kb_hwids: cfg
                .options
                .wintercept_opts
                .windows_interception_keyboard_hwids,
            #[cfg(all(feature = "interception_driver", target_os = "windows"))]
            intercept_kb_hwids_exclude: cfg
                .options
                .wintercept_opts
                .windows_interception_keyboard_hwids_exclude,
            dynamic_macro_replay_state: None,
            dynamic_macro_record_state: None,
            dynamic_macros: Default::default(),
            log_layer_changes: get_forced_log_layer_changes()
                .unwrap_or(cfg.options.log_layer_changes),
            log_layer_changes_name_only: cfg.options.log_layer_changes_name_only,
            caps_word: None,
            movemouse_smooth_diagonals: cfg.options.movemouse_smooth_diagonals,
            override_release_on_activation: cfg.options.override_release_on_activation,
            movemouse_inherit_accel_state: cfg.options.movemouse_inherit_accel_state,
            dynamic_macro_max_presses: cfg.options.dynamic_macro_max_presses,
            dynamic_macro_replay_behaviour: ReplayBehaviour {
                delay: cfg.options.dynamic_macro_replay_delay_behaviour,
            },
            #[cfg(any(target_os = "linux", target_os = "android"))]
            x11_repeat_rate: cfg.options.linux_opts.linux_x11_repeat_delay_rate,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            device_detect_mode: cfg
                .options
                .linux_opts
                .linux_device_detect_mode
                .expect("parser should default to some"),
            waiting_for_idle: HashSet::default(),
            waiting_for_physical_idle: HashSet::default(),
            vkeys_pending_release: HashMap::default(),
            ticks_since_idle: 0,
            ticks_since_physical_idle: 0,
            movemouse_buffer: None,
            unmodded_keys: vec![],
            unmodded_mods: UnmodMods::empty(),
            unshifted_keys: vec![],
            suppressed_keys: vec![],
            last_pressed_key: KeyCode::No,
            virtual_keys: cfg.fake_keys,
            max_key_timing_check: cfg.max_key_timing_check,
            input_devices: cfg.input_devices,
            #[cfg(feature = "tcp_server")]
            tcp_server_address: args.tcp_server_address.clone(),
            #[cfg(feature = "tcp_server")]
            danger_tcp_allow_keylogging: cfg.options.tcp_opts.danger_tcp_allow_keylogging,
            #[cfg(all(target_os = "windows", feature = "gui"))]
            gui_opts: cfg.options.gui_opts,
            allow_hardware_repeat: cfg.options.allow_hardware_repeat,
            macro_on_press_cancel_duration: 0,
            saved_clipboard_content: Default::default(),
            #[cfg(feature = "zippychord")]
            zippy_configs: cfg.zippy_configs,
            #[cfg(any(
                all(target_os = "windows", feature = "interception_driver"),
                any(target_os = "linux", target_os = "android"),
                target_os = "macos",
                target_os = "unknown"
            ))]
            mouse_movement_key: Arc::new(Mutex::new(cfg.options.mouse_movement_key)),
            #[cfg(target_os = "macos")]
            emits_mouse_buttons: Arc::new(Mutex::new(cfg.emits_mouse_buttons)),
            #[cfg(feature = "tcp_server")]
            start_time: web_time::Instant::now(),
            #[cfg(feature = "tcp_server")]
            last_reload_ok: true,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            debounce_duration_ms: cfg.options.linux_opts.debounce_duration_ms,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            debounce_algorithm: cfg.options.linux_opts.debounce_algorithm,
        })
    }

    /// Create a new configuration from a file, wrapped in an Arc<Mutex<_>>
    pub fn new_arc(args: &ValidatedArgs) -> Result<Arc<Mutex<Self>>> {
        Ok(Arc::new(Mutex::new(Self::new(args)?)))
    }

    pub fn new_from_str(cfg: &str, file_content: HashMap<String, String>) -> Result<Self> {
        let cfg = match cfg::new_from_str(cfg, file_content) {
            Ok(c) => c,
            Err(e) => {
                bail!("{e:?}");
            }
        };

        let kbd_out = match KbdOut::new(
            #[cfg(any(target_os = "linux", target_os = "android"))]
            &None,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            cfg.options.linux_opts.linux_use_trackpoint_property,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            &cfg.options.linux_opts.linux_output_name,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            match cfg.options.linux_opts.linux_output_bus_type {
                LinuxCfgOutputBusType::BusUsb => evdev::BusType::BUS_USB,
                LinuxCfgOutputBusType::BusI8042 => evdev::BusType::BUS_I8042,
                LinuxCfgOutputBusType::BusVirtual => evdev::BusType::BUS_VIRTUAL,
            },
        ) {
            Ok(kbd_out) => kbd_out,
            Err(err) => {
                error!("{LINUX_PERMISSIONS_ERROR}");
                bail!(err)
            }
        };

        *MAPPED_KEYS.lock() = cfg.mapped_keys;
        #[cfg(feature = "zippychord")]
        {
            *zch() = Default::default();
            zch().zch_configure(cfg.zippy_configs.first().cloned().unwrap_or_default());
        }

        Ok(Self {
            kbd_out,
            cfg_paths: vec!["config string".into()],
            cur_cfg_idx: 0,
            key_outputs: cfg.key_outputs,
            layout: cfg.layout,
            layer_info: cfg.layer_info,
            cur_keys: Vec::new(),
            prev_keys: Vec::new(),
            vkeys_to_release: Vec::new(),
            prev_layer: 0,
            scroll_state: None,
            hscroll_state: None,
            move_mouse_state_vertical: None,
            move_mouse_state_horizontal: None,
            move_mouse_speed_modifiers: Vec::new(),
            mousewheel_speed_modifiers: Vec::new(),
            gamepad_config: cfg.gamepad,
            gamepad: None,
            gamepad_accumulator: Default::default(),
            gamepad_moving: false,
            gamepad_debounce_pending: false,
            gamepad_triggered_edges: Vec::new(),
            sequence_backtrack_modcancel: cfg.options.sequence_backtrack_modcancel,
            sequence_always_on: cfg.options.sequence_always_on,
            sequence_input_mode: cfg.options.sequence_input_mode,
            sequence_timeout: cfg.options.sequence_timeout,
            sequence_state: SequenceState::new(),
            sequences: cfg.sequences,
            last_tick: web_time::Instant::now(),
            time_remainder: 0,
            live_reload_requested: false,
            overrides: cfg.overrides,
            override_states: OverrideStates::new(),
            #[cfg(target_os = "macos")]
            include_names: cfg.options.macos_opts.macos_dev_names_include,
            #[cfg(target_os = "macos")]
            exclude_names: cfg.options.macos_opts.macos_dev_names_exclude,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            kbd_in_paths: cfg.options.linux_opts.linux_dev,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            continue_if_no_devices: cfg.options.linux_opts.linux_continue_if_no_devs_found,
            #[cfg(target_os = "macos")]
            continue_if_no_devices: cfg.options.macos_opts.macos_continue_if_no_devs_found,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            include_names: cfg.options.linux_opts.linux_dev_names_include,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            exclude_names: cfg.options.linux_opts.linux_dev_names_exclude,
            #[cfg(target_os = "windows")]
            windows_sync_keystates: cfg.options.windows_opts.windows_sync_keystates,
            #[cfg(all(feature = "interception_driver", target_os = "windows"))]
            intercept_mouse_hwids: cfg.options.wintercept_opts.windows_interception_mouse_hwids,
            #[cfg(all(feature = "interception_driver", target_os = "windows"))]
            intercept_mouse_hwids_exclude: cfg
                .options
                .wintercept_opts
                .windows_interception_mouse_hwids_exclude,
            #[cfg(all(feature = "interception_driver", target_os = "windows"))]
            intercept_kb_hwids: cfg
                .options
                .wintercept_opts
                .windows_interception_keyboard_hwids,
            #[cfg(all(feature = "interception_driver", target_os = "windows"))]
            intercept_kb_hwids_exclude: cfg
                .options
                .wintercept_opts
                .windows_interception_keyboard_hwids_exclude,
            dynamic_macro_replay_state: None,
            dynamic_macro_record_state: None,
            dynamic_macros: Default::default(),
            log_layer_changes: get_forced_log_layer_changes()
                .unwrap_or(cfg.options.log_layer_changes),
            log_layer_changes_name_only: cfg.options.log_layer_changes_name_only,
            caps_word: None,
            movemouse_smooth_diagonals: cfg.options.movemouse_smooth_diagonals,
            override_release_on_activation: cfg.options.override_release_on_activation,
            movemouse_inherit_accel_state: cfg.options.movemouse_inherit_accel_state,
            dynamic_macro_max_presses: cfg.options.dynamic_macro_max_presses,
            dynamic_macro_replay_behaviour: ReplayBehaviour {
                delay: cfg.options.dynamic_macro_replay_delay_behaviour,
            },
            #[cfg(any(target_os = "linux", target_os = "android"))]
            x11_repeat_rate: cfg.options.linux_opts.linux_x11_repeat_delay_rate,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            device_detect_mode: cfg
                .options
                .linux_opts
                .linux_device_detect_mode
                .expect("parser should default to some"),
            waiting_for_idle: HashSet::default(),
            waiting_for_physical_idle: HashSet::default(),
            vkeys_pending_release: HashMap::default(),
            ticks_since_idle: 0,
            ticks_since_physical_idle: 0,
            movemouse_buffer: None,
            unmodded_keys: vec![],
            unmodded_mods: UnmodMods::empty(),
            unshifted_keys: vec![],
            suppressed_keys: vec![],
            last_pressed_key: KeyCode::No,
            virtual_keys: cfg.fake_keys,
            max_key_timing_check: cfg.max_key_timing_check,
            input_devices: cfg.input_devices,
            #[cfg(feature = "tcp_server")]
            tcp_server_address: None,
            #[cfg(feature = "tcp_server")]
            danger_tcp_allow_keylogging: cfg.options.tcp_opts.danger_tcp_allow_keylogging,
            #[cfg(all(target_os = "windows", feature = "gui"))]
            gui_opts: cfg.options.gui_opts,
            allow_hardware_repeat: cfg.options.allow_hardware_repeat,
            macro_on_press_cancel_duration: 0,
            saved_clipboard_content: Default::default(),
            #[cfg(feature = "zippychord")]
            zippy_configs: cfg.zippy_configs,
            #[cfg(any(
                all(target_os = "windows", feature = "interception_driver"),
                target_os = "linux",
                target_os = "android",
                target_os = "macos",
                target_os = "unknown"
            ))]
            mouse_movement_key: Arc::new(Mutex::new(cfg.options.mouse_movement_key)),
            #[cfg(target_os = "macos")]
            emits_mouse_buttons: Arc::new(Mutex::new(cfg.emits_mouse_buttons)),
            #[cfg(feature = "tcp_server")]
            start_time: web_time::Instant::now(),
            #[cfg(feature = "tcp_server")]
            last_reload_ok: true,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            debounce_duration_ms: cfg.options.linux_opts.debounce_duration_ms,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            debounce_algorithm: cfg.options.linux_opts.debounce_algorithm,
        })
    }

    #[cfg(any(
        feature = "passthru_ahk",
        all(feature = "simulated_input", feature = "simulated_output")
    ))]
    pub fn new_with_output_channel(
        args: &ValidatedArgs,
        tx: Option<ASender<InputEvent>>,
    ) -> Result<Arc<Mutex<Self>>> {
        let mut k = Self::new(args)?;
        k.kbd_out.tx_kout = tx;
        Ok(Arc::new(Mutex::new(k)))
    }

    #[cfg(feature = "tcp_server")]
    pub fn allows_keylogging(&self) -> bool {
        self.danger_tcp_allow_keylogging
    }

    pub(crate) fn do_live_reload(&mut self, _tx: &Option<Sender<ServerMessage>>) -> Result<()> {
        let cfg = match cfg::new_from_file(&self.cfg_paths[self.cur_cfg_idx]) {
            Ok(c) => c,
            Err(e) => {
                log::error!("{e:?}");
                #[cfg(feature = "tcp_server")]
                {
                    self.last_reload_ok = false;
                }
                bail!("failed to parse config file");
            }
        };
        update_kbd_out(&cfg.options, &self.kbd_out)?;
        #[cfg(target_os = "windows")]
        set_win_altgr_behaviour(cfg.options.windows_opts.windows_altgr);
        self.sequence_backtrack_modcancel = cfg.options.sequence_backtrack_modcancel;
        self.sequence_always_on = cfg.options.sequence_always_on;
        self.sequence_input_mode = cfg.options.sequence_input_mode;
        self.sequence_timeout = cfg.options.sequence_timeout;
        self.layout = cfg.layout;
        self.key_outputs = cfg.key_outputs;
        self.layer_info = cfg.layer_info;
        self.sequences = cfg.sequences;
        self.overrides = cfg.overrides;
        self.log_layer_changes =
            get_forced_log_layer_changes().unwrap_or(cfg.options.log_layer_changes);
        self.movemouse_smooth_diagonals = cfg.options.movemouse_smooth_diagonals;
        self.override_release_on_activation = cfg.options.override_release_on_activation;
        self.movemouse_inherit_accel_state = cfg.options.movemouse_inherit_accel_state;
        self.dynamic_macro_max_presses = cfg.options.dynamic_macro_max_presses;
        self.dynamic_macro_replay_behaviour = ReplayBehaviour {
            delay: cfg.options.dynamic_macro_replay_delay_behaviour,
        };
        #[cfg(feature = "tcp_server")]
        {
            self.danger_tcp_allow_keylogging = cfg.options.tcp_opts.danger_tcp_allow_keylogging;
        }
        self.max_key_timing_check = cfg.max_key_timing_check;
        // Note: input_devices is intentionally not updated on live reload.
        // The KbdIn device_hash_to_id map is built at startup and not rebuilt.
        // This matches behavior of other device configs (macos-dev-names-include, etc.).
        // See: https://github.com/malpern/kanata/issues/13
        self.virtual_keys = cfg.fake_keys;
        #[cfg(target_os = "windows")]
        {
            self.windows_sync_keystates = cfg.options.windows_opts.windows_sync_keystates;
        }
        #[cfg(all(target_os = "windows", feature = "gui"))]
        {
            self.gui_opts.tray_icon = cfg.options.gui_opts.tray_icon;
            self.gui_opts.icon_match_layer_name = cfg.options.gui_opts.icon_match_layer_name;
            self.gui_opts.tooltip_layer_changes = cfg.options.gui_opts.tooltip_layer_changes;
            self.gui_opts.tooltip_no_base = cfg.options.gui_opts.tooltip_no_base;
            self.gui_opts.tooltip_show_blank = cfg.options.gui_opts.tooltip_show_blank;
            self.gui_opts.tooltip_duration = cfg.options.gui_opts.tooltip_duration;
            self.gui_opts.notify_cfg_reload = cfg.options.gui_opts.notify_cfg_reload;
            self.gui_opts.notify_cfg_reload_silent = cfg.options.gui_opts.notify_cfg_reload_silent;
            self.gui_opts.notify_error = cfg.options.gui_opts.notify_error;
            self.gui_opts.tooltip_size = cfg.options.gui_opts.tooltip_size;
        }
        #[cfg(feature = "zippychord")]
        {
            zch().zch_configure(cfg.zippy_configs.first().cloned().unwrap_or_default());
            self.zippy_configs = cfg.zippy_configs;
        }

        *MAPPED_KEYS.lock() = cfg.mapped_keys;
        // Hand the new projections over *after* MAPPED_KEYS is current, so the
        // releases this produces are gated against the new mapping rather than
        // the old one.
        self.gamepad_config = cfg.gamepad;
        {
            // Whatever the new declaration is, the pointer starts from rest:
            // a fraction of a pixel left over from the old projection has no
            // meaning under the new one.
            self.gamepad_accumulator.reset();
            self.gamepad_moving = false;
            self.gamepad_debounce_pending = false;
            let edges = &mut self.gamepad_triggered_edges;
            edges.clear();
            match (&mut self.gamepad, self.gamepad_config) {
                (Some(gamepad), config) => gamepad.reconfigure(config.unwrap_or_default(), edges),
                // Adding controller input to a running instance needs the
                // channel that only startup has, so it takes a restart.
                (None, Some(_)) => log::warn!(
                    "controller input was added by this reload, but its backend starts \
                     at launch. Restart kanata to pick up the controller."
                ),
                (None, None) => {}
            }
            self.apply_gamepad_edges()?;
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        Kanata::set_repeat_rate(cfg.options.linux_opts.linux_x11_repeat_delay_rate)?;
        // The macOS mouse-tap reload hook is invoked further down, *after* the
        // `mouse_movement_key` mutate, so its install gate sees fresh state
        // for both `MAPPED_KEYS` and `mouse_movement_key`.
        log::info!("Live reload successful");
        #[cfg(feature = "tcp_server")]
        if let Some(tx) = _tx {
            match tx.try_send(ServerMessage::ConfigFileReload {
                new: self.cfg_paths[self.cur_cfg_idx]
                    .to_str()
                    .unwrap()
                    .to_string(),
            }) {
                Ok(_) => {}
                Err(error) => {
                    log::error!(
                        "could not send ConfigFileReload event notification: {}",
                        error
                    );
                }
            }
        }

        let cur_layer = self.layout.bm().current_layer();
        self.prev_layer = cur_layer;
        self.print_layer(cur_layer);
        self.macro_on_press_cancel_duration = 0;

        #[cfg(any(
            all(target_os = "windows", feature = "interception_driver"),
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "unknown"
        ))]
        {
            #[cfg(all(target_os = "windows", feature = "interception_driver"))]
            {
                if self.mouse_movement_key.lock().is_none()
                    && cfg.options.mouse_movement_key.is_some()
                {
                    log::warn!(
                        "defcfg option mouse-movement-key will not take effect until kanata is restarted!"
                    );
                }
            }

            *self.mouse_movement_key.lock() = cfg.options.mouse_movement_key;

            // Refresh the mouse-button-output flag so the reload install gate
            // (below) sees whether the new config emits mouse buttons. The tap
            // reads this Arc live, so a reload that starts emitting mouse
            // buttons installs the tap; the tap is process-lifetime and is not
            // uninstalled if a later reload stops emitting them.
            #[cfg(target_os = "macos")]
            {
                *self.emits_mouse_buttons.lock() = cfg.emits_mouse_buttons;
            }

            #[cfg(target_os = "macos")]
            crate::oskbd::ensure_mouse_listener_installed_after_reload();
        }

        PRESSED_KEYS.lock().clear();

        #[cfg(feature = "tcp_server")]
        if let Some(tx) = _tx {
            let new = self.layer_info[cur_layer].name.clone();
            match tx.try_send(ServerMessage::LayerChange { new }) {
                Ok(_) => {}
                Err(error) => {
                    log::error!("could not send LayerChange event notification: {}", error);
                }
            }
        }
        #[cfg(all(target_os = "windows", feature = "gui"))]
        send_gui_cfg_notice();

        #[cfg(feature = "tcp_server")]
        {
            self.last_reload_ok = true;
        }

        Ok(())
    }

    #[cfg(feature = "tcp_server")]
    fn emit_key_input(&self, event: &KeyEvent, tx: &Option<Sender<ServerMessage>>) {
        let Some(tx) = tx.as_ref().filter(|_| self.allows_keylogging()) else {
            return;
        };
        let action = match event.value {
            KeyValue::Press => LiveKeyAction::Press,
            KeyValue::Release => LiveKeyAction::Release,
            KeyValue::Repeat => LiveKeyAction::Repeat,
            KeyValue::Tap | KeyValue::WakeUp => return,
        };
        if event.code == OsCode::KEY_RESERVED {
            return;
        }
        // Notifications are best-effort and must not block input processing.
        let _ = tx.try_send(ServerMessage::KeyInput {
            key: event.code.to_string().to_ascii_lowercase(),
            action,
            t: self.start_time.elapsed().as_millis() as u64,
        });
    }

    /// Update keyberon layout state for press/release, handle repeat separately
    pub fn handle_input_event(&mut self, event: &KeyEvent) -> Result<()> {
        log::debug!("process recv ev {event:?}");
        if event.value == KeyValue::Press {
            self.layout
                .bm()
                .device_history
                .push_front(event.device_id());
        }
        let evc: u16 = event.code.into();
        self.ticks_since_idle = 0;
        let kbrn_ev = match event.value {
            KeyValue::Press => {
                if let Some((macro_id, recorded_macro)) = record_press(
                    &mut self.dynamic_macro_record_state,
                    event.code,
                    self.dynamic_macro_max_presses,
                ) {
                    self.dynamic_macros.insert(macro_id, recorded_macro);
                }
                if self.macro_on_press_cancel_duration > 0 {
                    log::debug!("cancelling all macros: other press");
                    self.macro_on_press_cancel_duration = 0;
                    let layout = self.layout.bm();
                    layout.active_sequences.clear();
                    layout.states.retain(|s| {
                        !matches!(s, State::FakeKey { .. } | State::RepeatingSequence { .. })
                    });
                }
                Event::Press(0, evc)
            }
            KeyValue::Release => {
                record_release(&mut self.dynamic_macro_record_state, event.code);
                Event::Release(0, evc)
            }
            KeyValue::Repeat => {
                let ret = self.handle_repeat(event);
                return ret;
            }
            KeyValue::Tap => {
                self.layout.bm().event(Event::Press(0, evc));
                self.layout.bm().event(Event::Release(0, evc));
                return Ok(());
            }
            KeyValue::WakeUp => {
                return Ok(());
            }
        };
        self.layout.bm().event(kbrn_ev);
        Ok(())
    }

    /// Returns the number of ms elapsed for the procesing loop according to current monotonic time
    /// and stored internal state. Mutates the internal time-tracking state.
    pub fn get_ms_elapsed(&mut self) -> u128 {
        let now = web_time::Instant::now();
        let ms_count_result = count_ms_elapsed(self.last_tick, now, self.time_remainder);
        let ms_elapsed = ms_count_result.ms_elapsed;
        self.time_remainder = ms_count_result.ms_remainder_in_ns;
        self.last_tick = match ms_elapsed {
            0..=10 => ms_count_result.last_tick,
            // If too many ms elapsed, probably doing a tight loop of something that's quite
            // expensive, e.g. click spamming. To avoid a growing ms_elapsed due to trying and
            // failing to catch up, reset last_tick to the "actual now" instead the "past now"
            // even though that means ticks will be missed - meaning there will be fewer than
            // 1000 ticks in 1ms on average. In practice, there will already be fewer than 1000
            // ticks in 1ms when running expensive operations, this just avoids having tens to
            // thousands of ticks all happening as soon as the expensive operations end.
            _ => web_time::Instant::now(),
        };

        ms_elapsed
    }

    /// Advance keyberon layout state and send events based on changes to its state.
    /// Returns the number of ticks that elapsed.
    fn handle_time_ticks(&mut self, tx: &Option<Sender<ServerMessage>>) -> Result<u16> {
        let ms_elapsed = self.get_ms_elapsed();
        self.tick_ms(ms_elapsed, tx)?;

        if self.live_reload_requested
            && ((self.prev_keys.is_empty() && self.cur_keys.is_empty())
                || self.ticks_since_idle > 1000)
        {
            // Note regarding the ticks_since_idle check above:
            // After 1 second if live reload is still not done, there might be a key in a stuck
            // state. One known instance where this happens is Win+L to lock the screen in
            // Windows with the LLHOOK mechanism. The release of Win and L keys will not be
            // caught by the kanata process when on the lock screen. However, the OS knows that
            // these keys have released - only the kanata state is wrong. And since kanata has
            // a key in a stuck state, without this 1s fallback, live reload would never
            // activate. Having this fallback allows live reload to happen which resets the
            // kanata states.
            self.live_reload_requested = false;
            if let Err(e) = self.do_live_reload(tx) {
                log::error!("live reload failed {e}");
            }
        }

        #[cfg(feature = "perf_logging")]
        log::info!("ms elapsed: {ms_elapsed}");
        // Note regarding `as` casting. It doesn't really matter if the result would truncate and
        // end up being wrong. Prefer to do the cheaper operation, as compared to doing the min of
        // u16::MAX and ms_elapsed.
        Ok(ms_elapsed as u16)
    }

    pub fn tick_ms(&mut self, ms_elapsed: u128, _tx: &Option<Sender<ServerMessage>>) -> Result<()> {
        let mut extra_ticks: u16 = 0;
        for _ in 0..ms_elapsed {
            self.tick_states(_tx)?;
            if let Some(event) = tick_replay_state(
                &mut self.dynamic_macro_replay_state,
                self.dynamic_macro_replay_behaviour,
            ) {
                self.layout.bm().event(event.key_event());
                extra_ticks = extra_ticks.saturating_add(event.delay());
                log::debug!("dyn macro extra ticks: {extra_ticks}, ms_elapsed: {ms_elapsed}");
            }
        }
        for i in 0..(extra_ticks.saturating_sub(ms_elapsed as u16)) {
            self.tick_states(_tx)?;
            if tick_replay_state(
                &mut self.dynamic_macro_replay_state,
                self.dynamic_macro_replay_behaviour,
            )
            .is_some()
            {
                log::error!("overshot to next event at iteration #{i}, the code is broken!");
                break;
            }
        }
        Ok(())
    }

    fn tick_held_vkeys(&mut self) {
        if self.vkeys_pending_release.is_empty() {
            return;
        }
        let layout = self.layout.bm();
        self.vkeys_pending_release.retain(|coord, deadline| {
            *deadline = deadline.saturating_sub(1);
            match deadline {
                0 => {
                    layout.event(Event::Release(coord.x, coord.y));
                    false
                }
                _ => true,
            }
        });
    }

    fn tick_queued_vkey_releases(&mut self) {
        if self.vkeys_to_release.is_empty() {
            return;
        }
        release_next_queued_fake_key(
            self.layout.bm(),
            &mut self.vkeys_to_release,
            &mut self.vkeys_pending_release,
        );
    }

    fn tick_states(&mut self, _tx: &Option<Sender<ServerMessage>>) -> Result<()> {
        // Runs before handle_keystate_changes, which releases the first queued virtual key
        // itself, so that only one release is forwarded per tick.
        self.tick_queued_vkey_releases();
        self.live_reload_requested |= self.handle_keystate_changes(_tx)?;
        self.handle_scrolling()?;
        self.handle_move_mouse()?;
        self.handle_gamepad_edges()?;
        self.handle_gamepad_motion()?;
        self.tick_sequence_state()?;
        self.tick_idle_timeout();
        self.tick_physical_idle_timeout();
        self.macro_on_press_cancel_duration = self.macro_on_press_cancel_duration.saturating_sub(1);
        tick_record_state(&mut self.dynamic_macro_record_state);
        // Zippychord freezes its chord deadline while the layout defers output (see `zchd_tick`).
        let layout_pending = {
            let layout = self.layout.b();
            layout.waiting.is_some() || !layout.queue.is_empty()
        };
        zippy_tick(self.caps_word.is_some(), layout_pending);
        self.prev_keys.clear();
        self.prev_keys.append(&mut self.cur_keys);
        self.tick_held_vkeys();
        #[cfg(feature = "simulated_output")]
        {
            self.kbd_out.tick();
        }
        Ok(())
    }

    /// Drive the pointer and wheel from any control with a motion projection.
    ///
    /// Sampled here rather than pushed from the controller thread because a
    /// deflection is a rate: how fast the pointer moves should depend on the
    /// clock, not on how often a particular controller reports.
    fn handle_gamepad_motion(&mut self) -> Result<()> {
        let Some(gamepad) = self.gamepad.as_ref().filter(|g| g.drives_motion()) else {
            return Ok(());
        };
        let demand = gamepad.demand();
        // Recorded before the early return so `is_idle` sees both edges of it.
        self.gamepad_moving = !demand.is_idle();
        if demand.is_idle() {
            // Drop any partial movement so a leftover fraction cannot surface
            // as a stray pixel the next time a stick is pushed.
            self.gamepad_accumulator.reset();
            return Ok(());
        }
        let accrued = self.gamepad_accumulator.accrue(demand);
        if accrued.is_empty() {
            return Ok(());
        }
        // A controller pointer is still kanata's pointer, so `movemouse-speed`
        // scales it exactly as it scales the mousemove actions.
        let moves = accrued.mouse_moves(|distance| {
            apply_mouse_distance_modifiers(distance, &self.move_mouse_speed_modifiers)
        });
        match moves {
            // Both axes in one call, which is what keeps a diagonal from being
            // delivered as two perpendicular steps.
            [Some(x), Some(y)] => self.kbd_out.move_mouse_many(&[x, y])?,
            [Some(mv), None] | [None, Some(mv)] => self.kbd_out.move_mouse(mv)?,
            [None, None] => {}
        }
        for (direction, distance) in accrued.scrolls().into_iter().flatten() {
            let distance =
                apply_mouse_distance_modifiers(distance, &self.mousewheel_speed_modifiers);
            self.kbd_out.scroll(direction, distance)?;
        }
        Ok(())
    }

    /// Advance controller thresholds that are waiting to settle.
    ///
    /// This follows Kanata's other millisecond waiting states: the backend
    /// records a pending crossing, and the processing loop owns the clock and
    /// applies the eventual edges through the normal layout path.
    fn handle_gamepad_edges(&mut self) -> Result<()> {
        let Some(gamepad) = self.gamepad.as_ref() else {
            self.gamepad_debounce_pending = false;
            return Ok(());
        };
        let edges = &mut self.gamepad_triggered_edges;
        edges.clear();
        gamepad.tick(1, edges);
        self.gamepad_debounce_pending = gamepad.has_pending();
        self.apply_gamepad_edges()
    }

    /// Feed edges a controller produced into the processing loop.
    /// Reads edges from `self.gamepad_triggered_edges`.
    ///
    /// For the callers that already run *on* the processing thread: a live
    /// reload and a state clean. They hand the events straight to
    /// `handle_input_event` rather than down the input channel, because the
    /// channel's only reader is this very thread and a self-send has to be a
    /// `try_send` that drops a release when the queue is full.
    ///
    /// The controller thread cannot use this — it is a different thread — and
    /// sends `KeyEvent`s down the channel instead. Both paths pass through the
    /// same `defsrc` gate, and neither holds a lock across the delivery.
    pub(crate) fn apply_gamepad_edges(&mut self) -> Result<()> {
        thread_local! {
            static EVENT_BUFFER: RefCell<Vec<KeyEvent>> = const { RefCell::new(vec![]) };
        }
        EVENT_BUFFER.with_borrow_mut(|events| {
            events.clear();

            crate::gamepad::gate_on_defsrc(&self.gamepad_triggered_edges, events);
            for event in events.iter() {
                self.handle_input_event(event)?;
            }
            Ok(())
        })
    }

    /// Start controller input handling if the configuration maps a controller
    /// control or declares an analog projection. A no-op otherwise.
    ///
    /// Separate from `new` because the backend needs the channel into the
    /// processing loop, which does not exist until the caller has built it.
    pub fn start_gamepad_handling_if_configured(kanata: &Arc<Mutex<Self>>, tx: Sender<KeyEvent>) {
        let mut k = kanata.lock();
        let Some(config) = k.gamepad_config else {
            return;
        };
        let devices = k.input_devices.clone();
        let handle = crate::gamepad::GamepadHandle::new(config, devices.as_deref());
        handle.spawn_backend(tx);
        k.gamepad = Some(handle);
    }

    fn handle_scrolling(&mut self) -> Result<()> {
        if let Some((direction, distance)) = update_scrollstate_get_result(&mut self.scroll_state) {
            match distance {
                0 => {
                    self.scroll_state = None;
                }
                _ => {
                    let distance =
                        apply_mouse_distance_modifiers(distance, &self.mousewheel_speed_modifiers);
                    self.kbd_out.scroll(direction, distance)?;
                }
            }
        }
        if let Some((direction, distance)) = update_scrollstate_get_result(&mut self.hscroll_state)
        {
            match distance {
                0 => {
                    self.hscroll_state = None;
                }
                _ => {
                    let distance =
                        apply_mouse_distance_modifiers(distance, &self.mousewheel_speed_modifiers);
                    self.kbd_out.scroll(direction, distance)?;
                }
            }
        }
        Ok(())
    }

    fn handle_move_mouse(&mut self) -> Result<()> {
        if let Some(mmsv) = &mut self.move_mouse_state_vertical
            && let Some(mmas) = &mut mmsv.move_mouse_accel_state
        {
            if mmas.accel_ticks_until_max != 0 {
                let increment =
                    (mmas.accel_increment * f64::from(mmas.accel_ticks_from_min)) as u16;
                mmsv.distance = mmas.min_distance + increment;
                mmas.accel_ticks_from_min += 1;
                mmas.accel_ticks_until_max -= 1;
            } else {
                mmsv.distance = mmas.max_distance;
            }
        }
        if let Some(mmsv) = &mut self.move_mouse_state_vertical {
            if mmsv.ticks_until_move == 0 {
                mmsv.ticks_until_move = mmsv.interval - 1;
                let scaled_distance =
                    apply_mouse_distance_modifiers(mmsv.distance, &self.move_mouse_speed_modifiers);
                log::debug!("handle_move_mouse: scaled vdistance: {}", scaled_distance);

                let current_move = CalculatedMouseMove {
                    direction: mmsv.direction,
                    distance: scaled_distance,
                };

                if self.movemouse_smooth_diagonals {
                    let axis: Axis = current_move.direction.into();
                    match &self.movemouse_buffer {
                        Some((previous_axis, previous_move)) => {
                            if axis == *previous_axis {
                                self.kbd_out.move_mouse(*previous_move)?;
                                self.movemouse_buffer = Some((axis, current_move));
                            } else {
                                self.kbd_out
                                    .move_mouse_many(&[*previous_move, current_move])?;
                                self.movemouse_buffer = None;
                            }
                        }
                        None => {
                            self.movemouse_buffer = Some((axis, current_move));
                        }
                    }
                } else {
                    self.kbd_out.move_mouse(current_move)?;
                }
            } else {
                mmsv.ticks_until_move -= 1;
            }
        }
        if let Some(mmsh) = &mut self.move_mouse_state_horizontal
            && let Some(mmas) = &mut mmsh.move_mouse_accel_state
        {
            if mmas.accel_ticks_until_max != 0 {
                let increment =
                    (mmas.accel_increment * f64::from(mmas.accel_ticks_from_min)) as u16;
                mmsh.distance = mmas.min_distance + increment;
                mmas.accel_ticks_from_min += 1;
                mmas.accel_ticks_until_max -= 1;
            } else {
                mmsh.distance = mmas.max_distance;
            }
        }
        if let Some(mmsh) = &mut self.move_mouse_state_horizontal {
            if mmsh.ticks_until_move == 0 {
                mmsh.ticks_until_move = mmsh.interval - 1;
                let scaled_distance =
                    apply_mouse_distance_modifiers(mmsh.distance, &self.move_mouse_speed_modifiers);
                log::debug!("handle_move_mouse: scaled hdistance: {}", scaled_distance);

                let current_move = CalculatedMouseMove {
                    direction: mmsh.direction,
                    distance: scaled_distance,
                };

                if self.movemouse_smooth_diagonals {
                    let axis: Axis = current_move.direction.into();
                    match &self.movemouse_buffer {
                        Some((previous_axis, previous_move)) => {
                            if axis == *previous_axis {
                                self.kbd_out.move_mouse(*previous_move)?;
                                self.movemouse_buffer = Some((axis, current_move));
                            } else {
                                self.kbd_out
                                    .move_mouse_many(&[*previous_move, current_move])?;
                                self.movemouse_buffer = None;
                            }
                        }
                        None => {
                            self.movemouse_buffer = Some((axis, current_move));
                        }
                    }
                } else {
                    self.kbd_out.move_mouse(current_move)?;
                }
            } else {
                mmsh.ticks_until_move -= 1;
            }
        }
        Ok(())
    }

    fn tick_sequence_state(&mut self) -> Result<()> {
        if let Some(state) = self.sequence_state.get_active() {
            state.ticks_until_timeout -= 1;
            if state.ticks_until_timeout == 0 {
                log::debug!("sequence timeout; exiting sequence state");
                cancel_sequence(state, &mut self.kbd_out)?;
            }
        }
        Ok(())
    }

    fn tick_idle_timeout(&mut self) {
        if self.waiting_for_idle.is_empty() {
            return;
        }
        self.waiting_for_idle.retain(|wfd| {
            if self.ticks_since_idle >= wfd.idle_duration {
                // Process this and return false so that it is not retained.
                let layout = self.layout.bm();
                let Coord { x, y } = wfd.coord;
                handle_fakekey_action(wfd.action, layout, x, y);
                false
            } else {
                true
            }
        })
    }

    fn tick_physical_idle_timeout(&mut self) {
        if self.waiting_for_physical_idle.is_empty() {
            return;
        }
        self.waiting_for_physical_idle.retain(|wfd| {
            if self.ticks_since_physical_idle >= wfd.idle_duration {
                // Process this and return false so that it is not retained.
                let layout = self.layout.bm();
                let Coord { x, y } = wfd.coord;
                handle_fakekey_action(wfd.action, layout, x, y);
                false
            } else {
                true
            }
        })
    }

    /// Sends OS key events according to the change in key state between the current and the
    /// previous keyberon keystate. Also processes any custom actions.
    ///
    /// Updates self.cur_keys.
    ///
    /// Returns whether live reload was requested.
    fn handle_keystate_changes(&mut self, _tx: &Option<Sender<ServerMessage>>) -> Result<bool> {
        #[cfg(feature = "tcp_server")]
        let allow_resolutions = self.allows_keylogging() && _tx.is_some();
        let layout = self.layout.bm();
        #[cfg(feature = "tcp_server")]
        layout
            .chord_tap_dance_tracker
            .set_enabled(allow_resolutions);
        let custom_event = layout.tick();

        #[cfg(feature = "tcp_server")]
        if let Some(tx) = _tx {
            let tracker = &mut layout.chord_tap_dance_tracker;
            if let Some(chord) = tracker.take_chord()
                && let Some(mut keys) = chord
                    .keys
                    .iter()
                    .map(|key| {
                        OsCode::from_u16(*key).map(|code| code.to_string().to_ascii_lowercase())
                    })
                    .collect::<Option<Vec<_>>>()
            {
                // Platform key codes and press order can differ for the same chord.
                keys.sort_unstable();
                let _ = tx.try_send(ServerMessage::ChordResolved {
                    keys: keys.join("+"),
                    action: resolution_action_label(chord.action, &self.layer_info),
                    t: self.start_time.elapsed().as_millis() as u64,
                });
            }
            if let Some(dance) = tracker.take_tap_dance()
                && let Some(key) = OsCode::from_u16(dance.key)
            {
                let _ = tx.try_send(ServerMessage::TapDanceResolved {
                    key: key.to_string().to_ascii_lowercase(),
                    tap_count: dance.tap_count,
                    action: resolution_action_label(dance.action, &self.layer_info),
                    t: self.start_time.elapsed().as_millis() as u64,
                });
            }
        }

        #[cfg(feature = "tcp_server")]
        if self.danger_tcp_allow_keylogging {
            let key_name = |key_pos| {
                if key_pos < KEY_MAX {
                    let osc = OsCode::from(key_pos);
                    osc.to_string().to_lowercase()
                } else {
                    // The chordsv2 internals uses unnameable faked higher key positions for the
                    // coordinates of activated actions within keyberon states.
                    // Give them a custom name.
                    format!("chordsv2:{}", key_pos - KEY_MAX)
                }
            };
            if let Some(hold_info) = layout.tap_hold_tracker.take_hold_activated()
                && hold_info.coord.0 == NORMAL_KEY_ROW
                && let Some(tx) = _tx
            {
                let key = key_name(hold_info.coord.1);
                log::warn!("HoldActivated: key={key} coord={:?}", hold_info.coord);
                match tx.try_send(ServerMessage::HoldActivated {
                    key,
                    reason: hold_info.decision_reason.map(tap_hold_reason),
                }) {
                    Ok(_) => {}
                    Err(error) => {
                        log::error!("could not send HoldActivated event: {}", error);
                    }
                }
            }
            if let Some(tap_info) = layout.tap_hold_tracker.take_tap_activated()
                && tap_info.coord.0 == NORMAL_KEY_ROW
                && let Some(tx) = _tx
            {
                let key = key_name(tap_info.coord.1);
                log::warn!("TapActivated: key={key} coord={:?}", tap_info.coord);
                match tx.try_send(ServerMessage::TapActivated {
                    key,
                    reason: tap_info.decision_reason.map(tap_hold_reason),
                }) {
                    Ok(_) => {}
                    Err(error) => {
                        log::error!("could not send TapActivated event: {}", error);
                    }
                }
            }
        }

        let mut live_reload_requested = false;
        let cur_keys = &mut self.cur_keys;
        cur_keys.extend(layout.keycodes());
        let mut reverse_release_order = false;

        // Deal with unmodded and other early custom actions.
        // Unlike other custom actions, these should come before key presses and releases.
        // I don't quite remember why custom actions come after the key processing,
        // but I remember that it is intentional.
        // However, since unmodded needs to modify the key lists,
        // and SequenceNoerase may need to be evaluated within multi before a key
        // that completes the sequence, it should come before.
        match custom_event {
            CustomEvent::Press(custact) => match custact {
                CustomAction::Unmodded { keys, mods } => {
                    self.unmodded_keys.extend(keys.iter());
                    self.unmodded_mods = *mods;
                }
                CustomAction::Unshifted { keys } => {
                    self.unshifted_keys.extend(keys.iter());
                }
                CustomAction::Suppressed { suppressed_keys } => {
                    self.suppressed_keys.extend(suppressed_keys.iter());
                }
                CustomAction::SequenceNoerase(noerase_count) => {
                    if let Some(state) = self.sequence_state.get_active() {
                        log::debug!("adding noerase: {noerase_count}");
                        add_noerase(state, *noerase_count);
                    }
                }
                _ => {}
            },
            CustomEvent::Release(custact) => match custact {
                CustomAction::Unmodded { keys, mods: _ } => {
                    self.unmodded_keys.retain(|k| !keys.contains(k));
                }
                CustomAction::Unshifted { keys } => {
                    self.unshifted_keys.retain(|k| !keys.contains(k));
                }
                CustomAction::Suppressed { suppressed_keys } => {
                    self.suppressed_keys
                        .retain(|k| !suppressed_keys.contains(k));
                }
                CustomAction::ReverseReleaseOrder => {
                    reverse_release_order = true;
                }
                _ => {}
            },
            _ => {}
        }
        if !self.unmodded_keys.is_empty() {
            for mod_key in self.unmodded_mods.iter() {
                let kc = match mod_key {
                    UnmodMods::LSft => KeyCode::LShift,
                    UnmodMods::RSft => KeyCode::RShift,
                    UnmodMods::LAlt => KeyCode::LAlt,
                    UnmodMods::RAlt => KeyCode::RAlt,
                    UnmodMods::LCtl => KeyCode::LCtrl,
                    UnmodMods::RCtl => KeyCode::RCtrl,
                    UnmodMods::LMet => KeyCode::LGui,
                    UnmodMods::RMet => KeyCode::RGui,
                    _ => unreachable!("all bits of u8 should be covered"), // test_unmodmods_bits
                };
                cur_keys.retain(|k| *k != kc);
            }
            cur_keys.extend(self.unmodded_keys.iter());
        }
        if !self.unshifted_keys.is_empty() {
            cur_keys.retain(|k| !matches!(k, KeyCode::LShift | KeyCode::RShift));
            cur_keys.extend(self.unshifted_keys.iter());
        }
        if !self.suppressed_keys.is_empty() {
            cur_keys.retain(|k| !self.suppressed_keys.contains(k))
        }

        self.overrides.override_keys(
            cur_keys,
            &mut self.override_states,
            layout.current_layer() as u16,
        );
        mark_overridden_nonmodkeys_for_eager_erasure(&self.override_states, &mut layout.states);
        if self.override_release_on_activation {
            for removed in self.override_states.removed_oscs() {
                if !removed.is_modifier() {
                    layout.states.retain(|s| {
                        s.release_state(ReleasableState::KeyCode(removed.into()))
                            .is_some()
                    });
                }
            }
        }

        if let Some(caps_word) = &mut self.caps_word
            && caps_word.tick_maybe_add_lsft(cur_keys) == CapsWordNextState::End
        {
            self.caps_word = None;
        }

        // Release keys that do not exist in the current state but exist in the previous state.
        // This used to use a HashSet but it was changed to a Vec because the order of operations
        // matters.
        //
        // BUG(sequences):
        //
        // With hidden-delay-type or hidden-suppressed,
        // sequences will unexpectedly send releases
        // for the presses that would otherwise have happened.
        // This is because the press is skipped but the keys make it
        // into `self.prev_keys` and the OS release event is sent in the code below.
        //
        // There haven't been any reports of negative consequences of this behaviour,
        // but it is unusual and ideally wouldn't happen, so I tried to fix it anyway.
        // But I was unsuccessful. Approach tried:
        //
        // - clear `self.cur_keys` and `layout.states` of outputted keys
        //   when a sequence is active, for the impacted sequence modes.
        //
        // This approach fails because it keeping `layout.states` intact
        // is necessary to complete chorded sequences, e.g. `S-(a b c)`.
        // Clearing the `lsft` means the above sequence is impossible to complete.
        //
        // Another approach that might work, which has not been attempted,
        // is to keep track of oskbd events that have actually been sent.
        // Then, a release can only be sent if an un-released corresponding press
        // has been pressed in the past.
        // However, this doesn't seem worth the:
        //
        // - runtime cost
        // - work involved to add the code
        // - ongoing burden of maintaining that code
        //
        // Given that there appears to be no practical negative consequences for this bug
        // remaining.
        log::trace!("{:?}", &self.prev_keys);
        let mut fwd_release = self.prev_keys.iter();
        let mut rev_release = self.prev_keys.iter().rev();
        let keys: &mut dyn Iterator<Item = &KeyCode> = match reverse_release_order {
            false => &mut fwd_release,
            true => &mut rev_release,
        };
        for k in keys {
            if cur_keys.contains(k) {
                continue;
            }
            log::debug!("key release   {:?}", k);
            if let Err(e) = release_key(&mut self.kbd_out, k.into()) {
                bail!("failed to release key: {:?}", e);
            }
        }

        if cur_keys.is_empty()
            && !self.prev_keys.is_empty()
            && let Some(state) = self.sequence_state.get_active()
        {
            use kanata_parser::trie::GetOrDescendentExistsResult::*;
            state.overlapped_sequence.push(KEY_OVERLAP_MARKER);
            match self
                .sequences
                .get_or_descendant_exists(&state.overlapped_sequence)
            {
                HasValue((i, j)) => {
                    do_successful_sequence_termination(
                        &mut self.kbd_out,
                        state,
                        layout,
                        i,
                        j,
                        EndSequenceType::Overlap,
                    )?;
                }
                NotInTrie => {
                    // Overwrite overlapped with non-overlapped tracking
                    state.overlapped_sequence.clear();
                    state
                        .overlapped_sequence
                        .extend(state.sequence.iter().copied());
                }
                InTrie => {}
            }
        }

        // Press keys that exist in the current state but are missing from the previous state.
        // Comment above regarding Vec/HashSet also applies here.
        log::trace!("{cur_keys:?}");
        for k in cur_keys.iter() {
            if self.prev_keys.contains(k) {
                log::trace!("{k:?} is old press");
                continue;
            }
            // Note - keyberon can return duplicates of a key in the keycodes()
            // iterator. Instead of trying to fix it in the keyberon library, It
            // seems better to fix it in the kanata logic. Keyberon iterates over
            // its internal state array with very simple filtering logic when
            // calling keycodes(). It would be troublesome to add deduplication
            // logic there and is easier to add here since we already have
            // allocations and logic.
            self.prev_keys.push(*k);
            self.last_pressed_key = *k;

            if self.sequence_always_on && self.sequence_state.is_inactive() {
                self.sequence_state
                    .activate(self.sequence_input_mode, self.sequence_timeout);
            }

            if let Some(state) = self.sequence_state.get_active() {
                do_sequence_press_logic(
                    state,
                    k,
                    get_mod_mask_for_cur_keys(cur_keys),
                    &mut self.kbd_out,
                    &self.sequences,
                    self.sequence_backtrack_modcancel,
                    layout,
                )?;
            } else {
                log::debug!("key press     {:?}", k);

                // BUG(#2157): Halt wheel in decelerating state on new mod press.
                // It is undesirable to have a lingering mwheel deceleration
                // when pressing a new modifier key like control or alt,
                // because these mod keys often interact with the ongoing mwheel activity
                // in non-independent ways, e.g. zooming in/out.
                if k.is_mod() {
                    let v_is_decelerating =
                        self.scroll_state.as_ref().is_some_and(|vscroll_state| {
                            vscroll_state
                                .scroll_accel_state
                                .as_ref()
                                .is_some_and(|vscroll_acc_state| vscroll_acc_state.scroll_released)
                        });
                    if v_is_decelerating {
                        self.scroll_state = None;
                    }
                    let h_is_decelerating =
                        self.hscroll_state.as_ref().is_some_and(|hscroll_state| {
                            hscroll_state
                                .scroll_accel_state
                                .as_ref()
                                .is_some_and(|hscroll_acc_state| hscroll_acc_state.scroll_released)
                        });
                    if h_is_decelerating {
                        self.hscroll_state = None;
                    }
                }

                if let Err(e) = press_key(&mut self.kbd_out, k.into()) {
                    bail!("failed to press key: {:?}", e);
                }
            }
        }

        // Handle custom events. This used to be in a separate function but lifetime issues cause
        // it to now be here.
        match custom_event {
            CustomEvent::Press(custact) => {
                #[cfg(feature = "cmd")]
                let mut cmds = vec![];

                let mut reload_action: Option<ReloadAction> = None;
                match custact {
                    // For unicode, only send on the press. No repeat action is supported for this for
                    // now.
                    CustomAction::Unicode(c) => self.kbd_out.send_unicode(*c)?,
                    CustomAction::LiveReload => {
                        reload_action = Some(ReloadAction::Reload);
                    }
                    CustomAction::LiveReloadNext => {
                        reload_action = Some(ReloadAction::ReloadNext);
                    }
                    CustomAction::LiveReloadPrev => {
                        reload_action = Some(ReloadAction::ReloadPrev);
                    }
                    CustomAction::LiveReloadNum(n) => {
                        reload_action = Some(ReloadAction::ReloadNum(usize::from(*n)));
                    }
                    CustomAction::LiveReloadFile(path) => {
                        reload_action = Some(ReloadAction::ReloadFile(path.to_string()));
                    }
                    CustomAction::Mouse(btn) => {
                        self.kbd_out.click_btn(*btn)?;
                    }
                    CustomAction::MouseTap(btn) => {
                        log::debug!("click     {:?}", btn);
                        self.kbd_out.click_btn(*btn)?;
                        log::debug!("unclick   {:?}", btn);
                        self.kbd_out.release_btn(*btn)?;
                    }
                    CustomAction::MWheel {
                        direction,
                        interval,
                        distance,
                        inertial_scroll_params,
                    } => {
                        let state = new_scroll_state(
                            *direction,
                            *interval,
                            *distance,
                            *inertial_scroll_params,
                        );
                        if is_vertical_scroll_direction(*direction) {
                            self.scroll_state = Some(state);
                        } else {
                            self.hscroll_state = Some(state);
                        }
                    }
                    CustomAction::MWheelNotch { direction } => {
                        self.kbd_out
                            .scroll(*direction, HI_RES_SCROLL_UNITS_IN_LO_RES)?;
                    }
                    CustomAction::MoveMouse {
                        direction,
                        interval,
                        distance,
                    } => match direction {
                        MoveDirection::Up | MoveDirection::Down => {
                            self.move_mouse_state_vertical = Some(MoveMouseState {
                                direction: *direction,
                                distance: *distance,
                                ticks_until_move: 0,
                                interval: *interval,
                                move_mouse_accel_state: None,
                            })
                        }
                        MoveDirection::Left | MoveDirection::Right => {
                            self.move_mouse_state_horizontal = Some(MoveMouseState {
                                direction: *direction,
                                distance: *distance,
                                ticks_until_move: 0,
                                interval: *interval,
                                move_mouse_accel_state: None,
                            })
                        }
                    },
                    CustomAction::MoveMouseAccel {
                        direction,
                        interval,
                        accel_time,
                        min_distance,
                        max_distance,
                    } => {
                        // Inheriting acceleration is normally desired so that a new
                        // axis starts at the same speed as one already in flight
                        // (e.g. diagonal movement), matching QMK's behavior. But
                        // reversing direction on the *same* axis (accel-left held,
                        // then accel-right pressed) must reset instead of
                        // inheriting: otherwise the maxed-out speed carries into
                        // the reversed movement and causes a jarring turnaround
                        // on overshoot. The other axis is unaffected by this axis
                        // reversing, so it stays eligible to be inherited from.
                        let is_horizontal = matches!(
                            direction,
                            MoveDirection::Left | MoveDirection::Right
                        );
                        let same_axis_state = if is_horizontal {
                            &self.move_mouse_state_horizontal
                        } else {
                            &self.move_mouse_state_vertical
                        };
                        let reversing_direction = matches!(
                            same_axis_state,
                            Some(MoveMouseState { direction: active, .. })
                                if is_opposite_move_direction(*active, *direction)
                        );
                        let is_vertical = !is_horizontal;
                        let horizontal_source = self
                            .move_mouse_state_horizontal
                            .as_ref()
                            .filter(|_| is_vertical || !reversing_direction);
                        let vertical_source = self
                            .move_mouse_state_vertical
                            .as_ref()
                            .filter(|_| is_horizontal || !reversing_direction);
                        let inherited_accel_state = if self.movemouse_inherit_accel_state {
                            match (horizontal_source, vertical_source) {
                                (
                                    Some(MoveMouseState {
                                        move_mouse_accel_state: Some(s),
                                        ..
                                    }),
                                    _,
                                )
                                | (
                                    _,
                                    Some(MoveMouseState {
                                        move_mouse_accel_state: Some(s),
                                        ..
                                    }),
                                ) => Some(*s),
                                _ => None,
                            }
                        } else {
                            None
                        };
                        let move_mouse_accel_state = inherited_accel_state.unwrap_or_else(|| {
                            let f_max_distance: f64 = *max_distance as f64;
                            let f_min_distance: f64 = *min_distance as f64;
                            let f_accel_time: f64 = *accel_time as f64;
                            let increment = (f_max_distance - f_min_distance) / f_accel_time;

                            MoveMouseAccelState {
                                accel_ticks_from_min: 0,
                                accel_ticks_until_max: *accel_time,
                                accel_increment: increment,
                                min_distance: *min_distance,
                                max_distance: *max_distance,
                            }
                        });

                        match direction {
                            MoveDirection::Up | MoveDirection::Down => {
                                self.move_mouse_state_vertical = Some(MoveMouseState {
                                    direction: *direction,
                                    distance: *min_distance,
                                    ticks_until_move: 0,
                                    interval: *interval,
                                    move_mouse_accel_state: Some(move_mouse_accel_state),
                                })
                            }
                            MoveDirection::Left | MoveDirection::Right => {
                                self.move_mouse_state_horizontal = Some(MoveMouseState {
                                    direction: *direction,
                                    distance: *min_distance,
                                    ticks_until_move: 0,
                                    interval: *interval,
                                    move_mouse_accel_state: Some(move_mouse_accel_state),
                                })
                            }
                        }
                    }
                    CustomAction::MoveMouseSpeed { speed } => {
                        self.move_mouse_speed_modifiers.push(*speed);
                        log::debug!(
                            "movemousespeed modifiers: {:?}",
                            self.move_mouse_speed_modifiers
                        );
                    }
                    CustomAction::MouseWheelSpeed { speed } => {
                        self.mousewheel_speed_modifiers.push(*speed);
                        log::debug!(
                            "mousewheel speed modifiers: {:?}",
                            self.mousewheel_speed_modifiers
                        );
                    }
                    CustomAction::Cmd(_cmd) => {
                        #[cfg(feature = "cmd")]
                        cmds.push((
                            Some(log::Level::Info),
                            Some(log::Level::Error),
                            Vec::from_iter(_cmd.iter().map(|s| s.to_string())),
                        ));
                    }
                    CustomAction::CmdLog(_log_level, _error_log_level, _cmd) => {
                        #[cfg(feature = "cmd")]
                        cmds.push((
                            _log_level.get_level(),
                            _error_log_level.get_level(),
                            Vec::from_iter(_cmd.iter().map(|s| s.to_string())),
                        ));
                    }
                    CustomAction::CmdOutputKeys(_cmd) => {
                        #[cfg(feature = "cmd")]
                        {
                            // Maybe improvement in the future:
                            // A delay here, as in KeyAction::Delay, will pause the entire
                            // state machine loop. That is _probably_ OK, but ideally this
                            // would be done in a separate thread or somehow
                            let _guard = cfg::BlockingCmdGuard::new();
                            for key_action in keys_for_cmd_output(_cmd) {
                                match key_action {
                                    KeyAction::Press(osc) => press_key(&mut self.kbd_out, osc)?,
                                    KeyAction::Release(osc) => {
                                        release_key(&mut self.kbd_out, osc)?
                                    }
                                    KeyAction::Delay(delay) => std::thread::sleep(
                                        std::time::Duration::from_millis(u64::from(delay)),
                                    ),
                                }
                            }
                        }
                    }
                    CustomAction::PushMessage(_message) => {
                        log::debug!("Action push-msg");
                        #[cfg(feature = "tcp_server")]
                        if let Some(tx) = _tx {
                            let message = simple_sexpr_to_json_array(_message);
                            log::debug!("Action push-msg message: {}", message);
                            match tx.try_send(ServerMessage::MessagePush { message }) {
                                Ok(_) => {}
                                Err(error) => {
                                    log::error!(
                                        "could not send {} event notification: {}",
                                        PUSH_MESSAGE,
                                        error
                                    );
                                }
                            }
                        }
                        #[cfg(feature = "tcp_server")]
                        if self.tcp_server_address.is_none() {
                            log::warn!("{} was used, but TCP server is not running. did you specify a port?", PUSH_MESSAGE);
                        }
                        #[cfg(not(feature = "tcp_server"))]
                        log::warn!(
                            "{} was used, but Kanata was compiled with TCP server disabled.",
                            PUSH_MESSAGE
                        );
                    }
                    CustomAction::FakeKey { coord, action } => {
                        let (x, y) = (coord.x, coord.y);
                        log::debug!(
                            "fake key on press   {action:?} {:?},{x:?},{y:?} {:?}",
                            layout.default_layer,
                            layout.layers[layout.default_layer][x as usize][y as usize]
                        );
                        handle_fakekey_action(*action, layout, x, y);
                    }
                    CustomAction::Delay(delay) => {
                        log::debug!("on-press: sleeping for {delay} ms");
                        std::thread::sleep(time::Duration::from_millis((*delay).into()));
                    }
                    CustomAction::SequenceCancel => {
                        if let Some(state) = self.sequence_state.get_active() {
                            log::debug!("pressed cancel sequence key");
                            cancel_sequence(state, &mut self.kbd_out)?;
                        }
                    }
                    CustomAction::SequenceLeader(timeout, input_mode) => {
                        if self.sequence_state.is_inactive() {
                            log::debug!("entering sequence mode");
                            self.sequence_state.activate(*input_mode, *timeout);
                        } else if *input_mode == SequenceInputMode::HiddenSuppressed {
                            log::debug!("retriggering sequence mode");
                            self.sequence_state.activate(*input_mode, *timeout);
                        }
                    }
                    CustomAction::SequenceNoerase(..) => {}
                    CustomAction::Repeat => {
                        let keycode = self.last_pressed_key;
                        let osc: OsCode = keycode.into();
                        log::debug!("repeating a keypress {osc:?}");
                        let mut do_caps_word = false;
                        if !cur_keys.contains(&KeyCode::LShift)
                            && let Some(ref mut cw) = self.caps_word {
                                cur_keys.push(keycode);
                                let prev_len = cur_keys.len();
                                cw.tick_maybe_add_lsft(cur_keys);
                                if cur_keys.len() > prev_len {
                                    do_caps_word = true;
                                    press_key(&mut self.kbd_out, OsCode::KEY_LEFTSHIFT)?;
                                }
                            }
                        // Release key in case the most recently pressed key is still pressed.
                        release_key(&mut self.kbd_out, osc)?;
                        press_key(&mut self.kbd_out, osc)?;
                        release_key(&mut self.kbd_out, osc)?;
                        if do_caps_word {
                            self.kbd_out.release_key(OsCode::KEY_LEFTSHIFT)?;
                        }
                    }
                    CustomAction::DynamicMacroRecord(macro_id) => {
                        if let Some((macro_id, prev_recorded_macro)) =
                            begin_record_macro(*macro_id, &mut self.dynamic_macro_record_state)
                        {
                            log::debug!("saving macro {prev_recorded_macro:?}");
                            self.dynamic_macros.insert(macro_id, prev_recorded_macro);
                        }
                    }
                    CustomAction::DynamicMacroRecordStop(num_actions_to_remove) => {
                        if let Some((macro_id, prev_recorded_macro)) = stop_macro(
                            &mut self.dynamic_macro_record_state,
                            *num_actions_to_remove,
                        ) {
                            log::debug!("saving macro {prev_recorded_macro:?}");
                            self.dynamic_macros.insert(macro_id, prev_recorded_macro);
                        }
                    }
                    CustomAction::DynamicMacroPlay(macro_id) => {
                        play_macro(
                            *macro_id,
                            &mut self.dynamic_macro_replay_state,
                            &self.dynamic_macros,
                        );
                    }
                    CustomAction::CancelMacroOnNextPress(duration) => {
                        self.macro_on_press_cancel_duration = *duration;
                    }
                    CustomAction::SendArbitraryCode(code) => {
                        #[cfg(all(not(feature = "simulated_output"), target_os = "windows"))]
                        {
                            self.kbd_out.write_code_raw(*code, KeyValue::Press)?;
                        }
                        #[cfg(any(feature = "simulated_output", not(target_os = "windows")))]
                        {
                            self.kbd_out.write_code(*code as u32, KeyValue::Press)?;
                        }
                    }
                    CustomAction::CapsWord(cfg) => match cfg.repress_behaviour {
                        CapsWordRepressBehaviour::Overwrite => {
                            log::trace!("caps-word overwrite");
                            self.caps_word = Some(CapsWordState::new(cfg));
                        }
                        CapsWordRepressBehaviour::Toggle => {
                            log::trace!("caps-word toggle");
                            self.caps_word = match self.caps_word {
                                Some(_) => None,
                                None => Some(CapsWordState::new(cfg)),
                            };
                        }
                    },
                    CustomAction::SetMouse { x, y } => {
                        self.kbd_out.set_mouse(*x, *y)?;
                    }
                    CustomAction::FakeKeyOnIdle(fkd) => {
                        self.ticks_since_idle = 0;
                        self.waiting_for_idle.insert(*fkd);
                    }
                    CustomAction::FakeKeyOnPhysicalIdle(fkd) => {
                        self.ticks_since_physical_idle = 0;
                        self.waiting_for_physical_idle.insert(*fkd);
                    }
                    CustomAction::FakeKeyHoldForDuration(fk_hfd) => {
                        let duration = fk_hfd.hold_duration;
                        self.vkeys_pending_release.entry(fk_hfd.coord)
                            .and_modify(|d| *d = duration)
                            .or_insert_with(|| {
                                let Coord { x, y } = fk_hfd.coord;
                                layout.event(Event::Press(x, y));
                                duration
                            });
                    }
                    CustomAction::ClipboardSet(clipboard_string) => {
                        clpb_set(clipboard_string);
                    }
                    CustomAction::ClipboardCmdSet(cmd_params) => {
                        clpb_cmd_set(cmd_params);
                    }
                    CustomAction::ClipboardSave(id) => {
                        clpb_save(*id, &mut self.saved_clipboard_content);
                    }
                    CustomAction::ClipboardRestore(id) => {
                        clpb_restore(*id, &self.saved_clipboard_content);
                    }
                    CustomAction::ClipboardSaveSet(id, clipboard_string) => {
                        clpb_save_set(*id, clipboard_string, &mut self.saved_clipboard_content);
                    }
                    CustomAction::ClipboardSaveCmdSet(id, cmd_params) => {
                        clpb_save_cmd_set(*id, cmd_params, &mut self.saved_clipboard_content);
                    }
                    CustomAction::ZippyChangeConfig(_idx) => {
                        #[cfg(feature = "zippychord")]
                        zch().zch_configure(self.zippy_configs[usize::from(*_idx)].clone());
                    }
                    CustomAction::ClipboardSaveSwap(id1, id2) => {
                        clpb_save_swap(*id1, *id2, &mut self.saved_clipboard_content);
                    }
                    CustomAction::FakeKeyReleaseAll => {
                        log::debug!("releasing all virtual keys");
                        queue_release_all_fake_keys(layout, &mut self.vkeys_to_release);
                        // Release the first one now so that it comes before any press that
                        // follows in the same action, e.g. in multi.
                        release_next_queued_fake_key(
                            layout,
                            &mut self.vkeys_to_release,
                            &mut self.vkeys_pending_release,
                        );
                    }
                    CustomAction::FakeKeyOnRelease { .. }
                    | CustomAction::DelayOnRelease(_)
                    | CustomAction::Unmodded { .. }
                    | CustomAction::Unshifted { .. }
                    | CustomAction::Suppressed { .. }
                    // Note: ReverseReleaseOrder is already handled earlier on.
                    | CustomAction::ReverseReleaseOrder
                    | CustomAction::CancelMacroOnRelease => {}
                }
                #[cfg(feature = "cmd")]
                run_multi_cmd(cmds);

                // Process reload actions after releasing the layout borrow
                if let Some(action) = reload_action {
                    let reload_succeeded = match action {
                        ReloadAction::Reload => {
                            self.request_live_reload();
                            true
                        }
                        ReloadAction::ReloadNext => {
                            self.request_live_reload_next();
                            true
                        }
                        ReloadAction::ReloadPrev => {
                            self.request_live_reload_prev();
                            true
                        }
                        ReloadAction::ReloadNum(n) => {
                            if let Err(e) = self.request_live_reload_num(n) {
                                log::error!("{}", e);
                                false
                            } else {
                                true
                            }
                        }
                        ReloadAction::ReloadFile(path) => {
                            if let Err(e) = self.request_live_reload_file(path) {
                                log::error!("{}", e);
                                false
                            } else {
                                true
                            }
                        }
                    };

                    if reload_succeeded {
                        live_reload_requested = true;
                    }
                }
            }

            CustomEvent::Release(custact) => match custact {
                CustomAction::Mouse(btn) => {
                    self.kbd_out.release_btn(*btn)?;
                }
                CustomAction::MWheel { direction, .. } => {
                    // As with movement, an axis only tracks one scroll at a
                    // time, so the released action owns that state only while
                    // the directions match. Another scroll key on the axis may
                    // still be held (e.g. up and down both held and down is
                    // released first); resume that one rather than stopping the
                    // axis and leaving a held key doing nothing. With nothing
                    // left holding it, stop as before, which lets an inertial
                    // scroll decelerate instead of cutting out.
                    let is_vertical = is_vertical_scroll_direction(*direction);
                    let axis_state = if is_vertical {
                        &mut self.scroll_state
                    } else {
                        &mut self.hscroll_state
                    };
                    if let Some(ss) = axis_state
                        && ss.direction == *direction
                    {
                        match resume_scroll_on_axis(&layout.states, is_vertical) {
                            Some(resumed) => *ss = resumed,
                            None => {
                                ss.distance = 0;
                                if let Some(acs) = &mut ss.scroll_accel_state {
                                    acs.scroll_released = true
                                }
                            }
                        }
                    }
                }
                CustomAction::MoveMouse { direction, .. }
                | CustomAction::MoveMouseAccel { direction, .. } => {
                    // An axis only tracks one movement at a time, so the
                    // released action is only the owner of that state if the
                    // directions still match. When it is the owner, another
                    // movement key on the same axis may still be held (e.g.
                    // left and right both held and right is released first);
                    // resume that one instead of stopping the axis, which
                    // would leave a held key doing nothing until re-pressed.
                    let is_vertical = is_vertical_move_direction(*direction);
                    let axis_state = if is_vertical {
                        &mut self.move_mouse_state_vertical
                    } else {
                        &mut self.move_mouse_state_horizontal
                    };
                    if axis_state
                        .as_ref()
                        .is_some_and(|s| s.direction == *direction)
                    {
                        *axis_state = resume_move_mouse_on_axis(&layout.states, is_vertical);
                    }
                    if self.movemouse_smooth_diagonals {
                        self.movemouse_buffer = None
                    }
                }
                CustomAction::MoveMouseSpeed { speed, .. } => {
                    if let Some(idx) = self
                        .move_mouse_speed_modifiers
                        .iter()
                        .position(|s| *s == *speed)
                    {
                        self.move_mouse_speed_modifiers.remove(idx);
                    }
                    log::debug!(
                        "movemousespeed modifiers: {:?}",
                        self.move_mouse_speed_modifiers
                    );
                }
                CustomAction::MouseWheelSpeed { speed } => {
                    if let Some(idx) = self
                        .mousewheel_speed_modifiers
                        .iter()
                        .position(|s| *s == *speed)
                    {
                        self.mousewheel_speed_modifiers.remove(idx);
                    }
                    log::debug!(
                        "mousewheel speed modifiers: {:?}",
                        self.mousewheel_speed_modifiers
                    );
                }
                CustomAction::DelayOnRelease(delay) => {
                    log::debug!("on-release: sleeping for {delay} ms");
                    std::thread::sleep(time::Duration::from_millis((*delay).into()));
                }
                CustomAction::FakeKeyOnRelease { coord, action } => {
                    let (x, y) = (coord.x, coord.y);
                    log::debug!("fake key on release {action:?} {x:?},{y:?}");
                    handle_fakekey_action(*action, layout, x, y);
                }
                CustomAction::CancelMacroOnRelease => {
                    log::debug!("cancelling all macros: releasable macro");
                    layout.active_sequences.clear();
                    self.macro_on_press_cancel_duration = 0;
                    layout.states.retain(|s| {
                        !matches!(s, State::FakeKey { .. } | State::RepeatingSequence { .. })
                    });
                }
                CustomAction::SendArbitraryCode(code) => {
                    if let Err(e) = {
                        #[cfg(all(not(feature = "simulated_output"), target_os = "windows"))]
                        {
                            self.kbd_out.write_code_raw(*code, KeyValue::Release)
                        }
                        #[cfg(any(feature = "simulated_output", not(target_os = "windows")))]
                        {
                            self.kbd_out.write_code(*code as u32, KeyValue::Release)
                        }
                    } {
                        log::error!("failed to release arbitrary code {e:?}");
                    }
                }
                _ => {}
            },
            CustomEvent::NoEvent => {}
        };

        self.check_handle_layer_change(_tx);
        self.check_release_non_physical_shift()?;
        Ok(live_reload_requested)
    }

    #[cfg(feature = "tcp_server")]
    pub fn change_layer(&mut self, layer_name: String) {
        for (i, l) in self.layer_info.iter().enumerate() {
            if l.name == layer_name {
                self.layout.bm().set_default_layer(i);
                return;
            }
        }
    }

    /// Request a live reload of the current configuration file.
    pub fn request_live_reload(&mut self) {
        self.live_reload_requested = true;
        log::info!(
            "Requested live reload of file: {}",
            self.cfg_paths[self.cur_cfg_idx].display()
        );
    }

    /// Handle a client command from TCP server and return a result.
    /// This centralizes validation logic and provides proper error messages.
    #[cfg(feature = "tcp_server")]
    pub fn handle_client_command(
        &mut self,
        command: kanata_tcp_protocol::ClientMessage,
    ) -> Result<()> {
        use kanata_tcp_protocol::ClientMessage;

        match command {
            ClientMessage::Reload { .. } => {
                self.request_live_reload();
                Ok(())
            }
            ClientMessage::ReloadNext { .. } => {
                self.request_live_reload_next();
                Ok(())
            }
            ClientMessage::ReloadPrev { .. } => {
                self.request_live_reload_prev();
                Ok(())
            }
            ClientMessage::ReloadNum { index, .. } => self.request_live_reload_num(index),
            ClientMessage::ReloadFile { path, .. } => {
                let canonical = std::fs::canonicalize(&path).ok();
                let index = self.cfg_paths.iter().position(|p| {
                    canonical.is_some() && std::fs::canonicalize(p).ok() == canonical
                });
                match index {
                    Some(index) => self.request_live_reload_num(index),
                    None => bail!("ReloadFile only accepts files passed with --cfg: {path}"),
                }
            }
            _ => {
                // For non-reload commands, we don't validate here - they're handled directly in tcp_server
                Ok(())
            }
        }
    }

    /// Request a live reload of the next configuration file.
    pub fn request_live_reload_next(&mut self) {
        self.live_reload_requested = true;
        self.cur_cfg_idx = if self.cur_cfg_idx == self.cfg_paths.len() - 1 {
            0
        } else {
            self.cur_cfg_idx + 1
        };
        log::info!(
            "Requested live reload of next file: {}",
            self.cfg_paths[self.cur_cfg_idx].display()
        );
    }

    /// Request a live reload of the previous configuration file.
    pub fn request_live_reload_prev(&mut self) {
        self.live_reload_requested = true;
        if self.cur_cfg_idx == 0 {
            self.cur_cfg_idx = self.cfg_paths.len() - 1;
        } else {
            self.cur_cfg_idx -= 1;
        }
        log::info!(
            "Requested live reload of previous file: {}",
            self.cfg_paths[self.cur_cfg_idx].display()
        );
    }

    /// Request a live reload of the configuration file at the specified index.
    pub fn request_live_reload_num(&mut self, index: usize) -> Result<()> {
        if index >= self.cfg_paths.len() {
            bail!(
                "config index {} out of bounds: only {} configs available",
                index,
                self.cfg_paths.len()
            );
        }
        self.live_reload_requested = true;
        self.cur_cfg_idx = index;
        log::info!(
            "Requested live reload of config file {}: {}",
            index,
            self.cfg_paths[self.cur_cfg_idx].display()
        );
        Ok(())
    }

    /// Request a live reload of the specified configuration file.
    pub fn request_live_reload_file(&mut self, path: String) -> Result<()> {
        let new_path = std::path::PathBuf::from(&path);
        if !new_path.exists() {
            bail!("config file does not exist: {}", path);
        }
        self.live_reload_requested = true;
        self.cfg_paths.push(new_path);
        self.cur_cfg_idx = self.cfg_paths.len() - 1;
        log::info!(
            "Requested live reload of file: {}",
            self.cfg_paths[self.cur_cfg_idx].display()
        );
        Ok(())
    }

    #[allow(unused_variables)]
    /// Prints the layer. If the TCP server is enabled, then this will also send a notification to
    /// all connected clients.
    fn check_handle_layer_change(&mut self, tx: &Option<Sender<ServerMessage>>) {
        let cur_layer = self.layout.bm().current_layer();
        #[cfg(all(
            not(feature = "simulated_input"),
            not(feature = "passthru_ahk"),
            feature = "simulated_output"
        ))]
        self.kbd_out
            .record_layer_change(&self.layer_info[cur_layer].name);
        if cur_layer != self.prev_layer {
            let new = self.layer_info[cur_layer].name.clone();
            self.prev_layer = cur_layer;
            self.print_layer(cur_layer);

            #[cfg(feature = "tcp_server")]
            if let Some(tx) = tx {
                match tx.try_send(ServerMessage::LayerChange { new }) {
                    Ok(_) => {}
                    Err(error) => {
                        log::error!("could not send event notification: {}", error);
                    }
                }
            }
            #[cfg(all(target_os = "windows", feature = "gui"))]
            send_gui_notice();
        }
    }

    fn print_layer(&self, layer: usize) {
        if !self.log_layer_changes {
            return;
        }
        if self.log_layer_changes_name_only {
            log::info!("Entered layer: {}", self.layer_info[layer].name);
        } else {
            log::info!("Entered layer:\n\n{}", self.layer_info[layer].cfg_text);
        }
    }

    #[cfg(feature = "tcp_server")]
    /// Get engine uptime in seconds
    pub fn get_uptime_s(&self) -> u64 {
        self.start_time.elapsed().as_secs()
    }

    #[cfg(feature = "tcp_server")]
    /// Check if a reload has completed (regardless of success or failure)
    pub fn is_reload_complete(&self) -> bool {
        !self.live_reload_requested
    }

    #[cfg(feature = "tcp_server")]
    /// Whether the most recent reload succeeded.
    pub fn last_reload_succeeded(&self) -> bool {
        self.last_reload_ok
    }

    #[cfg(feature = "tcp_server")]
    pub fn start_notification_loop(
        rx: Receiver<ServerMessage>,
        clients: crate::tcp_server::Connections,
    ) {
        use std::io::Write;
        info!("listening for event notifications to relay to connected clients");
        std::thread::spawn(move || {
            loop {
                match rx.recv() {
                    Err(_) => {
                        panic!("channel disconnected")
                    }
                    Ok(event) => {
                        let notification = event.as_bytes();
                        let mut clients = clients.lock();
                        let mut stale_clients = vec![];
                        for (id, client) in &mut *clients {
                            if !client.is_subscribed_to(&event) {
                                continue;
                            }
                            if let Err(e) = client.stream.write_all(&notification) {
                                log::warn!("removing tcp client where write failed: {id}, {e:?}");
                                stale_clients.push(id.clone());
                            }
                        }

                        for id in &stale_clients {
                            log::warn!("removing disconnected tcp client: {id}");
                            clients.remove(id);
                        }
                    }
                }
            }
        });
    }

    #[cfg(not(feature = "tcp_server"))]
    pub fn start_notification_loop(
        _rx: Receiver<ServerMessage>,
        _clients: crate::tcp_server::Connections,
    ) {
    }

    /// Starts a new thread that processes OS key events and advances the keyberon layout's state.
    pub fn start_processing_loop(
        kanata: Arc<Mutex<Self>>,
        rx: Receiver<KeyEvent>,
        tx: Option<Sender<ServerMessage>>,
        nodelay: bool,
    ) {
        info!("entering the processing loop");
        std::thread::spawn(move || {
            // Elevate the processing thread to the highest QoS class so that
            // CPU-intensive background work (compilation, indexing, etc.) does
            // not starve the 1 ms tick loop. Without this, delayed key-release
            // processing causes the OS to autorepeat keys that the user has
            // already released physically. Windows does the equivalent with
            // REALTIME_PRIORITY_CLASS (see new() above).
            #[cfg(target_os = "macos")]
            {
                let rc = unsafe {
                    libc::pthread_set_qos_class_self_np(
                        libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
                        0,
                    )
                };
                if rc == 0 {
                    info!("macOS: processing thread QoS set to USER_INTERACTIVE");
                } else {
                    log::warn!("macOS: failed to set processing thread QoS (rc={rc})");
                }
            }
            if !nodelay {
                info!("Init: catching only releases and sending immediately");
                for _ in 0..500 {
                    if let Ok(kev) = rx.try_recv()
                        && kev.value == KeyValue::Release
                    {
                        let mut k = kanata.lock();
                        info!("Init: releasing {:?}", kev.code);
                        // Through `output_logic`, not `KbdOut` directly: this
                        // drain runs while the controller backend is already
                        // delivering, and a pad code has no scancode for the
                        // OS layer to emit. On macOS writing one is an `Err`
                        // that the `expect` below would turn into a panic.
                        release_key(&mut k.kbd_out, kev.code).expect("key released");
                    }
                    std::thread::sleep(time::Duration::from_millis(1));
                }
            }
            let mut ms_elapsed = 0;

            info!("Starting kanata proper");

            #[cfg(not(feature = "passthru_ahk"))]
            info!(
                "You may forcefully exit kanata by pressing lctl+spc+esc at any time. \
                        These keys refer to defsrc input, meaning BEFORE kanata remaps keys."
            );

            #[cfg(all(not(feature = "interception_driver"), target_os = "windows"))]
            let mut idle_clear_happened = false;
            #[cfg(all(not(feature = "interception_driver"), target_os = "windows"))]
            let mut last_input_time = web_time::Instant::now();

            let mut events = Vec::new();
            let err = loop {
                let can_block = {
                    let mut k = kanata.lock();
                    k.can_block_update_idle_waiting(ms_elapsed)
                };
                if can_block {
                    #[cfg(all(
                        target_os = "windows",
                        not(feature = "interception_driver"),
                        not(feature = "simulated_input"),
                    ))]
                    kanata.lock().win_synchronize_keystates();

                    log::trace!("blocking on channel");
                    match rx.recv() {
                        Ok(kev) => {
                            collect_and_sort_events(kev, &rx, &mut events);

                            let mut k = kanata.lock();
                            let now = web_time::Instant::now()
                                .checked_sub(time::Duration::from_millis(1))
                                .expect("subtract 1ms from current time");

                            #[cfg(all(
                                not(feature = "interception_driver"),
                                target_os = "windows"
                            ))]
                            clear_states_from_inactivity(
                                &mut k,
                                now,
                                last_input_time,
                                &mut idle_clear_happened,
                            );
                            k.last_tick = now;

                            // Check for live reload BEFORE processing the key event
                            if k.live_reload_requested
                                && ((k.prev_keys.is_empty() && k.cur_keys.is_empty())
                                    || k.ticks_since_idle > 1000)
                            {
                                k.live_reload_requested = false;
                                if let Err(e) = k.do_live_reload(&tx) {
                                    log::error!("live reload failed {e}");
                                }
                            }

                            #[cfg(feature = "perf_logging")]
                            let start = web_time::Instant::now();

                            let mut event_error = None;
                            for ev in &events {
                                #[cfg(feature = "tcp_server")]
                                k.emit_key_input(ev, &tx);
                                if let Err(e) = k.handle_input_event(ev) {
                                    event_error = Some(e);
                                    break;
                                }
                            }
                            if let Some(e) = event_error {
                                break e;
                            }
                            #[cfg(all(
                                not(feature = "interception_driver"),
                                target_os = "windows"
                            ))]
                            {
                                last_input_time = now;
                            }
                            #[cfg(all(
                                not(feature = "interception_driver"),
                                target_os = "windows"
                            ))]
                            {
                                idle_clear_happened = false;
                            }

                            #[cfg(feature = "perf_logging")]
                            log::info!(
                                "[PERF]: handle key event: {} ns",
                                (start.elapsed()).as_nanos()
                            );
                            #[cfg(feature = "perf_logging")]
                            let start = web_time::Instant::now();

                            match k.handle_time_ticks(&tx) {
                                Ok(ms) => ms_elapsed = ms,
                                Err(e) => break e,
                            };

                            #[cfg(feature = "perf_logging")]
                            log::info!(
                                "[PERF]: handle time ticks: {} ns",
                                (start.elapsed()).as_nanos()
                            );
                        }
                        Err(_) => {
                            log::error!("channel disconnected");
                            return;
                        }
                    }
                } else {
                    match rx.try_recv() {
                        Ok(kev) => {
                            collect_and_sort_events(kev, &rx, &mut events);

                            let mut k = kanata.lock();
                            // Check for live reload BEFORE processing the key event
                            if k.live_reload_requested
                                && ((k.prev_keys.is_empty() && k.cur_keys.is_empty())
                                    || k.ticks_since_idle > 1000)
                            {
                                k.live_reload_requested = false;
                                if let Err(e) = k.do_live_reload(&tx) {
                                    log::error!("live reload failed {e}");
                                }
                            }

                            #[cfg(feature = "perf_logging")]
                            let start = web_time::Instant::now();

                            let mut event_error = None;
                            for ev in &events {
                                #[cfg(feature = "tcp_server")]
                                k.emit_key_input(ev, &tx);
                                if let Err(e) = k.handle_input_event(ev) {
                                    event_error = Some(e);
                                    break;
                                }
                            }
                            if let Some(e) = event_error {
                                break e;
                            }
                            #[cfg(all(
                                not(feature = "interception_driver"),
                                target_os = "windows"
                            ))]
                            {
                                last_input_time = web_time::Instant::now();
                            }
                            #[cfg(all(
                                not(feature = "interception_driver"),
                                target_os = "windows"
                            ))]
                            {
                                idle_clear_happened = false;
                            }

                            #[cfg(feature = "perf_logging")]
                            log::info!(
                                "[PERF]: handle key event: {} ns",
                                (start.elapsed()).as_nanos()
                            );
                            #[cfg(feature = "perf_logging")]
                            let start = web_time::Instant::now();

                            match k.handle_time_ticks(&tx) {
                                Ok(ms) => ms_elapsed = ms,
                                Err(e) => break e,
                            };

                            #[cfg(feature = "perf_logging")]
                            log::info!(
                                "[PERF]: handle time ticks: {} ns",
                                (start.elapsed()).as_nanos()
                            );
                        }
                        Err(TryRecvError::Empty) => {
                            let mut k = kanata.lock();

                            #[cfg(feature = "perf_logging")]
                            let start = web_time::Instant::now();

                            match k.handle_time_ticks(&tx) {
                                Ok(ms) => ms_elapsed = ms,
                                Err(e) => break e,
                            };

                            #[cfg(feature = "perf_logging")]
                            log::info!(
                                "[PERF]: handle time ticks: {} ns",
                                (start.elapsed()).as_nanos()
                            );

                            #[cfg(all(
                                not(feature = "interception_driver"),
                                target_os = "windows"
                            ))]
                            clear_states_from_inactivity(
                                &mut k,
                                web_time::Instant::now(),
                                last_input_time,
                                &mut idle_clear_happened,
                            );

                            drop(k);
                            std::thread::sleep(time::Duration::from_millis(1));
                        }
                        Err(TryRecvError::Disconnected) => {
                            log::error!("channel disconnected");
                            return;
                        }
                    }
                }
            };
            panic!("processing loop encountered error {err:?}")
        });
    }

    /// Returns `true` if kanata's processing thread loop can block on the channel instead of doing
    /// a non-blocking channel read and then sleeping for ~1ms.
    ///
    /// In addition to doing the logic for the above, this mutates the `waiting_for_idle` state
    /// used by the `on-idle` action for virtual keys.
    pub fn can_block_update_idle_waiting(&mut self, ms_elapsed: u16) -> bool {
        let k = self;
        let is_idle = k.is_idle();
        // Note: checking waiting_for_idle can not be part of the computation for
        // is_idle() since incrementing ticks_since_idle is dependent on the return
        // value of is_idle().
        let counting_idle_ticks = !k.waiting_for_idle.is_empty() || k.live_reload_requested;
        if !is_idle {
            k.ticks_since_idle = 0;
        } else if is_idle && counting_idle_ticks {
            k.ticks_since_idle = k.ticks_since_idle.saturating_add(ms_elapsed);
            #[cfg(feature = "perf_logging")]
            log::info!("ticks since idle: {}", k.ticks_since_idle);
        }

        let counting_physical_idle_ticks = if k.waiting_for_physical_idle.is_empty() {
            false
        } else {
            let is_physical_idle = PRESSED_KEYS.lock().is_empty();
            if is_physical_idle {
                k.ticks_since_physical_idle =
                    k.ticks_since_physical_idle.saturating_add(ms_elapsed);
            } else {
                k.ticks_since_physical_idle = 0;
            }
            true
        };

        // NOTE: this check must not be part of `is_idle` because its falsiness
        // does not mean that kanata is in a non-idle state, just that we
        // haven't done enough ticks yet to properly compute key-timing.
        let passed_max_timing_check = k
            .layout
            .b()
            .historical_keys
            .iter_hevents()
            .next()
            .map(|he| he.ticks_since_occurrence >= k.max_key_timing_check)
            .unwrap_or(true);
        let chordsv2_accepts_chords = k
            .layout
            .b()
            .chords_v2
            .as_ref()
            .map(|cv2| cv2.accepts_chords_chv2())
            .unwrap_or(true);
        is_idle
            && !counting_idle_ticks
            && !counting_physical_idle_ticks
            && passed_max_timing_check
            && chordsv2_accepts_chords
    }

    pub fn is_idle(&self) -> bool {
        let pressed_keys_means_not_idle =
            !self.waiting_for_idle.is_empty() || self.live_reload_requested;
        if self.gamepad_moving || self.gamepad_debounce_pending {
            return false;
        }
        let layout = self.layout.b();
        layout.queue.is_empty()
            && zippy_is_idle()
            && layout.waiting.is_none()
            && layout.last_press_tracker.tap_hold_timeout == 0
            && (layout.oneshot.timeout == 0 || layout.oneshot.keys.is_empty())
            && layout.active_sequences.is_empty()
            && layout.tap_dance_eager.is_none()
            && layout.action_queue.is_empty()
            && layout.custom_event_release_queue.is_empty()
            && self.sequence_state.is_inactive()
            && self.scroll_state.is_none()
            && self.hscroll_state.is_none()
            && self.move_mouse_state_vertical.is_none()
            && self.macro_on_press_cancel_duration == 0
            && self.move_mouse_state_horizontal.is_none()
            && self.dynamic_macro_replay_state.is_none()
            && self.caps_word.is_none()
            && self.vkeys_pending_release.is_empty()
            && self.vkeys_to_release.is_empty()
            && !layout.states.iter().any(|s| {
                matches!(s, State::SeqCustomPending(_) | State::SeqCustomActive(_))
                    || (pressed_keys_means_not_idle && matches!(s, State::NormalKey { .. }))
            })
            && layout
                .chords_v2
                .as_ref()
                .map(|cv2| cv2.is_idle_chv2())
                .unwrap_or(true)
    }
}

#[test]
fn test_unmodmods_bits() {
    assert_eq!(UnmodMods::empty().bits(), 0u8);
    assert_eq!(UnmodMods::all().bits(), 255u8);
}

#[cfg(feature = "cmd")]
fn run_multi_cmd(cmds: Vec<(Option<log::Level>, Option<log::Level>, Vec<String>)>) {
    std::thread::spawn(move || {
        for (cmd_log_level, cmd_error_log_level, cmd) in cmds {
            if let Err(e) = run_cmd_in_thread(cmd, cmd_log_level, cmd_error_log_level).join() {
                log::error!("problem joining thread {:?}", e);
            }
        }
    });
}

/// Returns true if the two directions are exact opposites on the same axis
/// (up/down or left/right).
fn is_opposite_move_direction(a: MoveDirection, b: MoveDirection) -> bool {
    use MoveDirection::*;
    matches!(
        (a, b),
        (Up, Down) | (Down, Up) | (Left, Right) | (Right, Left)
    )
}

/// Builds the movement state to resume on an axis from the most recently
/// pressed movement action that is still held on it, if there is one. States
/// are in press order, so the last match is the newest. Acceleration restarts
/// from the minimum distance: the speed of the movement that just ended must
/// not carry over into the resumed one.
fn resume_move_mouse_on_axis<'a>(
    states: &[State<'a, &'a CustomAction>],
    is_vertical: bool,
) -> Option<MoveMouseState> {
    states.iter().rev().find_map(|state| {
        let State::Custom { value, .. } = state else {
            return None;
        };
        match **value {
            CustomAction::MoveMouse {
                direction,
                interval,
                distance,
            } if is_vertical_move_direction(*direction) == is_vertical => Some(MoveMouseState {
                direction: *direction,
                distance: *distance,
                ticks_until_move: 0,
                interval: *interval,
                move_mouse_accel_state: None,
            }),
            CustomAction::MoveMouseAccel {
                direction,
                interval,
                accel_time,
                min_distance,
                max_distance,
            } if is_vertical_move_direction(*direction) == is_vertical => Some(MoveMouseState {
                direction: *direction,
                distance: *min_distance,
                ticks_until_move: 0,
                interval: *interval,
                move_mouse_accel_state: Some(MoveMouseAccelState {
                    accel_ticks_from_min: 0,
                    accel_ticks_until_max: *accel_time,
                    accel_increment: (f64::from(*max_distance) - f64::from(*min_distance))
                        / f64::from(*accel_time),
                    min_distance: *min_distance,
                    max_distance: *max_distance,
                }),
            }),
            _ => None,
        }
    })
}

/// Builds the scroll state to resume on an axis from the most recently pressed
/// scroll action that is still held on it, if there is one. States are in press
/// order, so the last match is the newest.
fn resume_scroll_on_axis<'a>(
    states: &[State<'a, &'a CustomAction>],
    is_vertical: bool,
) -> Option<ScrollState> {
    states.iter().rev().find_map(|state| {
        let State::Custom { value, .. } = state else {
            return None;
        };
        match **value {
            CustomAction::MWheel {
                direction,
                interval,
                distance,
                inertial_scroll_params,
            } if is_vertical_scroll_direction(*direction) == is_vertical => Some(new_scroll_state(
                *direction,
                *interval,
                *distance,
                *inertial_scroll_params,
            )),
            _ => None,
        }
    })
}

fn new_scroll_state(
    direction: MWheelDirection,
    interval: u16,
    distance: u16,
    inertial_scroll_params: Option<&'static MWheelInertial>,
) -> ScrollState {
    ScrollState {
        direction,
        distance,
        ticks_until_scroll: 0,
        interval,
        scroll_accel_state: inertial_scroll_params.map(|isp| ScrollAccelState {
            deceleration_multiplier: isp.deceleration_multiplier.0,
            acceleration_multiplier: isp.acceleration_multiplier.0,
            max_velocity: isp.maximum_velocity.0,
            current_velocity: isp.initial_velocity.0,
            scroll_released: false,
        }),
    }
}

fn is_vertical_scroll_direction(direction: MWheelDirection) -> bool {
    matches!(direction, MWheelDirection::Up | MWheelDirection::Down)
}

fn is_vertical_move_direction(direction: MoveDirection) -> bool {
    matches!(direction, MoveDirection::Up | MoveDirection::Down)
}

fn apply_mouse_distance_modifiers(initial_distance: u16, mods: &Vec<u16>) -> u16 {
    let mut scaled_distance = initial_distance;
    for &modifier in mods {
        scaled_distance = u16::max(
            1,
            f32::min(
                scaled_distance as f32 * (modifier as f32 / 100f32),
                u16::MAX as f32,
            )
            .round() as u16,
        );
    }
    scaled_distance
}

#[test]
fn apply_speed_modifiers() {
    assert_eq!(apply_mouse_distance_modifiers(15, &vec![]), 15);

    assert_eq!(apply_mouse_distance_modifiers(10, &vec![200u16]), 20);
    assert_eq!(apply_mouse_distance_modifiers(20, &vec![50u16]), 10);

    assert_eq!(apply_mouse_distance_modifiers(5, &vec![33u16]), 2); // 1.65
    assert_eq!(apply_mouse_distance_modifiers(100, &vec![99u16]), 99);

    // Clamping
    assert_eq!(
        apply_mouse_distance_modifiers(65535, &vec![65535u16]),
        65535
    );
    assert_eq!(apply_mouse_distance_modifiers(1, &vec![1u16]), 1);

    // Nice, round calculations equal themselves
    assert_eq!(
        apply_mouse_distance_modifiers(10, &vec![50u16, 200u16]),
        apply_mouse_distance_modifiers(10, &vec![200u16, 50u16])
    );

    // 33% of 20
    assert_eq!(apply_mouse_distance_modifiers(10, &vec![200u16, 33u16]), 7);
    // 200% of 3
    assert_eq!(apply_mouse_distance_modifiers(10, &vec![33u16, 200u16]), 6);
}

#[cfg(feature = "passthru_ahk")]
/// Clean kanata's state without exiting
pub fn clean_state(kanata: &Arc<Mutex<Kanata>>, tick: u128) -> Result<()> {
    let mut k = kanata.lock();
    #[cfg(all(not(feature = "interception_driver"), target_os = "windows"))]
    let layout = k.layout.bm();
    #[cfg(all(not(feature = "interception_driver"), target_os = "windows"))]
    release_normalkey_states(layout);
    // Controller input never enters PRESSED_KEYS — it arrives on the channel
    // rather than from the OS hook — so the sweep below cannot reach a control
    // a pad is holding. Release those from the engine that does know.
    {
        let k = &mut *k;
        k.gamepad_triggered_edges.clear();
        if let Some(gamepad) = &mut k.gamepad {
            gamepad.release_all(&mut k.gamepad_triggered_edges);
        }
        k.apply_gamepad_edges()?;
    }
    k.tick_ms(tick, &None)?;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let mut k_pressed = PRESSED_KEYS.lock();
        for key_os in k_pressed.clone() {
            #[cfg(not(all(target_os = "windows", not(feature = "interception_driver"))))]
            k.kbd_out.release_key(key_os)?;
            #[cfg(all(target_os = "windows", not(feature = "interception_driver")))]
            k.kbd_out.release_key(key_os.0)?;
        }
        k_pressed.clear();
    }
    Ok(())
}

/// Checks if kanata should exit based on the fixed key combination of:
/// Lctl+Spc+Esc
fn check_for_exit(_event: &KeyEvent) {
    #[cfg(not(feature = "passthru_ahk"))]
    {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        static IS_LCL_PRESSED: AtomicBool = AtomicBool::new(false);
        static IS_SPC_PRESSED: AtomicBool = AtomicBool::new(false);
        static IS_ESC_PRESSED: AtomicBool = AtomicBool::new(false);
        let is_pressed = match _event.value {
            KeyValue::Press => true,
            KeyValue::Release => false,
            _ => return,
        };
        match _event.code {
            OsCode::KEY_ESC => IS_ESC_PRESSED.store(is_pressed, SeqCst),
            OsCode::KEY_SPACE => IS_SPC_PRESSED.store(is_pressed, SeqCst),
            OsCode::KEY_LEFTCTRL => IS_LCL_PRESSED.store(is_pressed, SeqCst),
            _ => return,
        }
        const EXIT_MSG: &str = "pressed LControl+Space+Escape, exiting";
        if IS_ESC_PRESSED.load(SeqCst) && IS_SPC_PRESSED.load(SeqCst) && IS_LCL_PRESSED.load(SeqCst)
        {
            log::info!("{EXIT_MSG}");
            #[cfg(all(target_os = "windows", feature = "gui"))]
            {
                #[cfg(not(feature = "interception_driver"))]
                native_windows_gui::stop_thread_dispatch();
                #[cfg(feature = "interception_driver")]
                send_gui_exit_notice(); // interception driver is running in another thread to allow
                // GUI take the main one, so it's calling check_for_exit
                // from a thread that has no access to the main one, so
                // can't stop main thread's dispatch
            }
            // macOS: use `libc::_exit` instead of `std::process::exit` to
            // skip C++ static destructors. The underlying pqrs shared
            // dispatcher (used by the karabiner-driverkit crate) has a
            // teardown race where its destructor kills its own worker
            // threads while they still hold a `std::mutex`, which then
            // throws `std::system_error: mutex lock failed` on
            // `pthread_mutex_destroy`. That exception is uncaught and
            // aborts the process with a cryptic libc++abi message right
            // after the user's kill chord. `_exit` bypasses the whole
            // mess by jumping straight to the kernel exit syscall.
            //
            // Flush stdio first so any buffered log output (including the
            // "exiting" line we just emitted) actually reaches the user.
            #[cfg(target_os = "macos")]
            {
                use std::io::Write;
                let _ = std::io::stderr().flush();
                let _ = std::io::stdout().flush();
                let code = EMERGENCY_EXIT_CODE.load(std::sync::atomic::Ordering::SeqCst);
                // SAFETY: `_exit` has no preconditions; it terminates the
                // process immediately without running user destructors.
                unsafe {
                    libc::_exit(code);
                }
            }
            // Linux/Android: Use SIGTERM to trigger signal handler for cleanup
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                signal_hook::low_level::raise(signal_hook::consts::SIGTERM).expect("raise signal");
            }
            // Windows non-GUI: Direct exit (no cleanup needed)
            #[cfg(all(target_os = "windows", not(feature = "gui")))]
            {
                let code = EMERGENCY_EXIT_CODE.load(std::sync::atomic::Ordering::SeqCst);
                std::process::exit(code);
            }
            // Unsupported platforms: panic to indicate emergency exit isn't implemented
            #[cfg(not(any(
                target_os = "macos",
                target_os = "linux",
                target_os = "android",
                target_os = "windows"
            )))]
            {
                panic!("{EXIT_MSG}");
            }
        }
    }
}

fn update_kbd_out(_cfg: &CfgOptions, _kbd_out: &KbdOut) -> Result<()> {
    #[cfg(all(
        not(feature = "simulated_output"),
        any(target_os = "linux", target_os = "android")
    ))]
    {
        _kbd_out.update_unicode_termination(_cfg.linux_opts.linux_unicode_termination);
        _kbd_out.update_unicode_u_code(_cfg.linux_opts.linux_unicode_u_code);
    }
    #[cfg(all(
        target_os = "macos",
        not(feature = "simulated_output"),
        not(feature = "passthru_ahk")
    ))]
    _kbd_out.update_mouse_wheel_hid(_cfg.macos_opts.macos_mouse_wheel_hid);
    Ok(())
}

pub fn handle_fakekey_action<'a, const C: usize, const R: usize, T>(
    action: FakeKeyAction,
    layout: &mut Layout<'a, C, R, T>,
    x: u8,
    y: u16,
) where
    T: 'a + std::fmt::Debug + Copy,
{
    match action {
        FakeKeyAction::Press => {
            if !states_has_coord(&layout.states, x, y) {
                layout.event(Event::Press(x, y))
            }
        }
        FakeKeyAction::Release => layout.event(Event::Release(x, y)),
        FakeKeyAction::Tap => {
            if !states_has_coord(&layout.states, x, y) {
                layout.event(Event::Press(x, y));
            }
            layout.event(Event::Release(x, y));
        }
        FakeKeyAction::Toggle => {
            match states_has_coord(&layout.states, x, y) {
                true => layout.event(Event::Release(x, y)),
                false => layout.event(Event::Press(x, y)),
            };
        }
    };
}

/// Queue every virtual key that currently has an active state in the layout for release.
/// Anything still queued from an earlier call is replaced.
fn queue_release_all_fake_keys<'a, const C: usize, const R: usize, T>(
    layout: &Layout<'a, C, R, T>,
    vkeys_to_release: &mut Vec<u16>,
) where
    T: 'a + std::fmt::Debug + Copy,
{
    vkeys_to_release.clear();
    vkeys_to_release.extend(
        layout
            .states
            .iter()
            .filter_map(|s| s.coord())
            .filter(|&(x, _)| x == FAKE_KEY_ROW)
            .map(|(_, y)| y),
    );
    // Reverse order, so that popping from the back releases the lowest index first.
    vkeys_to_release.sort_unstable_by(|a, b| b.cmp(a));
    vkeys_to_release.dedup();
}

/// Release the next queued virtual key that is still active. Releases at most one.
fn release_next_queued_fake_key<'a, const C: usize, const R: usize, T>(
    layout: &mut Layout<'a, C, R, T>,
    vkeys_to_release: &mut Vec<u16>,
    vkeys_pending_release: &mut HashMap<Coord, u16>,
) where
    T: 'a + std::fmt::Debug + Copy,
{
    while let Some(y) = vkeys_to_release.pop() {
        if !states_has_coord(&layout.states, FAKE_KEY_ROW, y) {
            continue;
        }
        // Forget a pending hold-for-duration release of this virtual key,
        // so that a later hold-for-duration presses it again.
        vkeys_pending_release.remove(&Coord { x: FAKE_KEY_ROW, y });
        layout.event(Event::Release(FAKE_KEY_ROW, y));
        return;
    }
}

#[cfg(feature = "tcp_server")]
fn resolution_action_label<T>(action: &Action<'_, T>, layers: &[LayerInfo]) -> String {
    match action {
        Action::KeyCode(key) => format!("{key:?}").to_ascii_lowercase(),
        Action::MultipleKeyCodes(keys) => keys
            .iter()
            .map(|key| format!("{key:?}").to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join("+"),
        Action::MultipleActions(actions) => actions
            .iter()
            .map(|action| resolution_action_label(action, layers))
            .collect::<Vec<_>>()
            .join("+"),
        Action::Layer(index) | Action::DefaultLayer(index) => layers.get(*index).map_or_else(
            || format!("@layer-{index}"),
            |layer| format!("@{}", layer.name),
        ),
        Action::NoOp | Action::Trans => "nop".into(),
        _ => "action".into(),
    }
}

fn states_has_coord<T>(states: &[State<T>], x: u8, y: u16) -> bool {
    states.iter().any(|s| s.coord() == Some((x, y)))
}

#[cfg(all(not(feature = "interception_driver"), target_os = "windows"))]
fn release_normalkey_states<'a, const C: usize, const R: usize, T>(layout: &mut Layout<'a, C, R, T>)
where
    T: 'a + std::fmt::Debug + Copy,
{
    let mut coords_to_release = vec![];
    for state in layout.states.iter().copied() {
        match state {
            State::NormalKey {
                coord: (NORMAL_KEY_ROW, y),
                ..
            }
            | State::LayerModifier {
                coord: (NORMAL_KEY_ROW, y),
                ..
            }
            | State::Custom {
                coord: (NORMAL_KEY_ROW, y),
                ..
            }
            | State::RepeatingSequence {
                coord: (NORMAL_KEY_ROW, y),
                ..
            } => {
                coords_to_release.push((NORMAL_KEY_ROW, y));
            }
            _ => {}
        }
    }
    for coord in coords_to_release.into_iter() {
        layout.event(Event::Release(coord.0, coord.1));
    }
}

#[cfg(test)]
mod collect_and_sort_events_tests {
    use super::*;
    use kanata_parser::keys::OsCode;
    use std::sync::mpsc::sync_channel;

    fn make_event(code: OsCode, value: KeyValue) -> KeyEvent {
        KeyEvent::new(code, value)
    }

    #[test]
    fn single_event_unchanged() {
        let (_tx, rx) = sync_channel::<KeyEvent>(10);
        let first = make_event(OsCode::KEY_A, KeyValue::Press);

        let mut result = Vec::new();
        collect_and_sort_events(first, &rx, &mut result);

        assert_eq!(result.len(), 1);
        assert_eq!(result[0].code, OsCode::KEY_A);
    }

    #[test]
    fn modifiers_first_on_press() {
        let (tx, rx) = sync_channel::<KeyEvent>(10);
        let first = make_event(OsCode::KEY_A, KeyValue::Press);
        tx.send(make_event(OsCode::KEY_LEFTCTRL, KeyValue::Press))
            .unwrap();
        tx.send(make_event(OsCode::KEY_B, KeyValue::Press)).unwrap();

        let mut result = Vec::new();
        collect_and_sort_events(first, &rx, &mut result);

        assert_eq!(result.len(), 3);
        assert_eq!(result[0].code, OsCode::KEY_LEFTCTRL);
        assert_eq!(result[1].code, OsCode::KEY_A);
        assert_eq!(result[2].code, OsCode::KEY_B);
    }

    #[test]
    fn modifiers_last_on_release() {
        let (tx, rx) = sync_channel::<KeyEvent>(10);
        let first = make_event(OsCode::KEY_A, KeyValue::Release);
        tx.send(make_event(OsCode::KEY_LEFTCTRL, KeyValue::Release))
            .unwrap();
        tx.send(make_event(OsCode::KEY_B, KeyValue::Release))
            .unwrap();

        let mut result = Vec::new();
        collect_and_sort_events(first, &rx, &mut result);

        assert_eq!(result.len(), 3);
        assert_eq!(result[0].code, OsCode::KEY_A);
        assert_eq!(result[1].code, OsCode::KEY_B);
        assert_eq!(result[2].code, OsCode::KEY_LEFTCTRL);
    }

    #[test]
    fn multiple_modifiers_on_press() {
        let (tx, rx) = sync_channel::<KeyEvent>(10);
        let first = make_event(OsCode::KEY_A, KeyValue::Press);
        tx.send(make_event(OsCode::KEY_LEFTCTRL, KeyValue::Press))
            .unwrap();
        tx.send(make_event(OsCode::KEY_LEFTSHIFT, KeyValue::Press))
            .unwrap();
        tx.send(make_event(OsCode::KEY_B, KeyValue::Press)).unwrap();

        let mut result = Vec::new();
        collect_and_sort_events(first, &rx, &mut result);

        assert_eq!(result.len(), 4);
        assert_eq!(result[0].code, OsCode::KEY_LEFTCTRL);
        assert_eq!(result[1].code, OsCode::KEY_LEFTSHIFT);
        assert_eq!(result[2].code, OsCode::KEY_A);
        assert_eq!(result[3].code, OsCode::KEY_B);
    }

    #[test]
    fn multiple_modifiers_on_release() {
        let (tx, rx) = sync_channel::<KeyEvent>(10);
        let first = make_event(OsCode::KEY_A, KeyValue::Release);
        tx.send(make_event(OsCode::KEY_LEFTCTRL, KeyValue::Release))
            .unwrap();
        tx.send(make_event(OsCode::KEY_LEFTSHIFT, KeyValue::Release))
            .unwrap();
        tx.send(make_event(OsCode::KEY_B, KeyValue::Release))
            .unwrap();

        let mut result = Vec::new();
        collect_and_sort_events(first, &rx, &mut result);

        assert_eq!(result.len(), 4);
        assert_eq!(result[0].code, OsCode::KEY_A);
        assert_eq!(result[1].code, OsCode::KEY_B);
        assert_eq!(result[2].code, OsCode::KEY_LEFTCTRL);
        assert_eq!(result[3].code, OsCode::KEY_LEFTSHIFT);
    }

    #[test]
    fn repeat_treated_like_press() {
        let (tx, rx) = sync_channel::<KeyEvent>(10);
        let first = make_event(OsCode::KEY_A, KeyValue::Repeat);
        tx.send(make_event(OsCode::KEY_LEFTCTRL, KeyValue::Repeat))
            .unwrap();

        let mut result = Vec::new();
        collect_and_sort_events(first, &rx, &mut result);

        assert_eq!(result.len(), 2);
        assert_eq!(result[0].code, OsCode::KEY_LEFTCTRL);
        assert_eq!(result[1].code, OsCode::KEY_A);
    }

    #[test]
    fn all_modifiers_no_reorder_needed() {
        let (tx, rx) = sync_channel::<KeyEvent>(10);
        let first = make_event(OsCode::KEY_LEFTCTRL, KeyValue::Press);
        tx.send(make_event(OsCode::KEY_LEFTSHIFT, KeyValue::Press))
            .unwrap();
        tx.send(make_event(OsCode::KEY_LEFTALT, KeyValue::Press))
            .unwrap();

        let mut result = Vec::new();
        collect_and_sort_events(first, &rx, &mut result);

        assert_eq!(result.len(), 3);
        assert_eq!(result[0].code, OsCode::KEY_LEFTCTRL);
        assert_eq!(result[1].code, OsCode::KEY_LEFTSHIFT);
        assert_eq!(result[2].code, OsCode::KEY_LEFTALT);
    }

    #[test]
    fn all_non_modifiers_no_reorder_needed() {
        let (tx, rx) = sync_channel::<KeyEvent>(10);
        let first = make_event(OsCode::KEY_A, KeyValue::Press);
        tx.send(make_event(OsCode::KEY_B, KeyValue::Press)).unwrap();
        tx.send(make_event(OsCode::KEY_C, KeyValue::Press)).unwrap();

        let mut result = Vec::new();
        collect_and_sort_events(first, &rx, &mut result);

        assert_eq!(result.len(), 3);
        assert_eq!(result[0].code, OsCode::KEY_A);
        assert_eq!(result[1].code, OsCode::KEY_B);
        assert_eq!(result[2].code, OsCode::KEY_C);
    }

    #[test]
    fn mixed_press_release_preserves_interleaving() {
        let (tx, rx) = sync_channel::<KeyEvent>(10);
        let first = make_event(OsCode::KEY_A, KeyValue::Press);
        tx.send(make_event(OsCode::KEY_LEFTCTRL, KeyValue::Release))
            .unwrap();
        tx.send(make_event(OsCode::KEY_B, KeyValue::Release))
            .unwrap();
        tx.send(make_event(OsCode::KEY_LEFTSHIFT, KeyValue::Press))
            .unwrap();

        let mut result = Vec::new();
        collect_and_sort_events(first, &rx, &mut result);

        assert_eq!(result.len(), 4);
        assert_eq!(result[0].code, OsCode::KEY_A);
        assert_eq!(result[1].code, OsCode::KEY_B);
        assert_eq!(result[2].code, OsCode::KEY_LEFTCTRL);
        assert_eq!(result[3].code, OsCode::KEY_LEFTSHIFT);
    }
}

#[cfg(all(test, feature = "tcp_server"))]
mod tcp_layer_change_tests {
    use super::*;
    use std::sync::mpsc::{TryRecvError, sync_channel};
    use std::time::Duration;

    fn collect_layer_changes(rx: &Receiver<ServerMessage>) -> Vec<String> {
        let mut changes = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(ServerMessage::LayerChange { new }) => changes.push(new),
                Ok(_) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        changes
    }

    #[test]
    fn key_input_requires_permission_and_reports_original_keys() {
        let _lk = crate::tests::cfg_parse_guard();
        let (tx, rx) = sync_channel(8);
        let tx = Some(tx);
        let cfg = "(defsrc a) (deflayer base b)";
        let disabled = Kanata::new_from_str(cfg, Default::default()).unwrap();
        let enabled = Kanata::new_from_str(
            &format!("(defcfg danger-tcp-allow-keylogging yes) {cfg}"),
            Default::default(),
        )
        .unwrap();

        disabled.emit_key_input(&KeyEvent::new(OsCode::KEY_A, KeyValue::Press), &tx);
        enabled.emit_key_input(&KeyEvent::new(OsCode::KEY_RESERVED, KeyValue::Press), &tx);
        for value in [KeyValue::Tap, KeyValue::WakeUp] {
            enabled.emit_key_input(&KeyEvent::new(OsCode::KEY_A, value), &tx);
        }
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));

        let mut last_time = 0;
        for (value, expected_action) in [
            (KeyValue::Press, LiveKeyAction::Press),
            (KeyValue::Repeat, LiveKeyAction::Repeat),
            (KeyValue::Release, LiveKeyAction::Release),
        ] {
            enabled.emit_key_input(&KeyEvent::new(OsCode::KEY_A, value), &tx);
            let ServerMessage::KeyInput { key, action, t } = rx.try_recv().unwrap() else {
                panic!("expected a KeyInput notification");
            };
            assert_eq!(key, "a");
            assert_eq!(action, expected_action);
            assert!(t >= last_time);
            last_time = t;
        }
    }

    #[test]
    fn direct_held_layer_press_and_release_emit_layer_changes() {
        let _lk = crate::tests::cfg_parse_guard();
        let mut k = Kanata::new_from_str(
            r"
(defsrc a)
(deflayer base
  (layer-while-held nav))
(deflayer nav
  b)
            ",
            Default::default(),
        )
        .expect("failed to parse cfg");
        let (tx, rx) = sync_channel::<ServerMessage>(10);
        let tx = Some(tx);

        k.handle_input_event(&KeyEvent::new(OsCode::KEY_A, KeyValue::Press))
            .expect("press should succeed");
        k.last_tick = web_time::Instant::now() - Duration::from_millis(1);
        k.handle_time_ticks(&tx).expect("press tick should succeed");

        assert_eq!(collect_layer_changes(&rx), vec!["nav"]);

        k.handle_input_event(&KeyEvent::new(OsCode::KEY_A, KeyValue::Release))
            .expect("release should succeed");
        k.last_tick = web_time::Instant::now() - Duration::from_millis(1);
        k.handle_time_ticks(&tx)
            .expect("release tick should succeed");

        assert_eq!(collect_layer_changes(&rx), vec!["base"]);
    }

    #[test]
    fn oneshot_held_layer_timeout_emits_both_transitions_within_one_tick_batch() {
        let _lk = crate::tests::cfg_parse_guard();
        let mut k = Kanata::new_from_str(
            r"
(defsrc a)
(deflayer base
  (one-shot 2 (layer-while-held nav)))
(deflayer nav
  b)
            ",
            Default::default(),
        )
        .expect("failed to parse cfg");
        let (tx, rx) = sync_channel::<ServerMessage>(10);
        let tx = Some(tx);

        k.handle_input_event(&KeyEvent::new(OsCode::KEY_A, KeyValue::Press))
            .expect("press should succeed");
        k.handle_input_event(&KeyEvent::new(OsCode::KEY_A, KeyValue::Release))
            .expect("release should succeed");
        k.last_tick = web_time::Instant::now() - Duration::from_millis(5);
        k.handle_time_ticks(&tx)
            .expect("batched timeout ticks should succeed");

        assert_eq!(collect_layer_changes(&rx), vec!["nav", "base"]);
    }

    #[test]
    fn oneshot_held_layer_consumed_by_keypress_emits_both_transitions_within_one_tick_batch() {
        let _lk = crate::tests::cfg_parse_guard();
        let mut k = Kanata::new_from_str(
            r"
(defsrc a b)
(deflayer base
  (one-shot 20 (layer-while-held nav))
  XX)
(deflayer nav
  _
  (layer-while-held base))
            ",
            Default::default(),
        )
        .expect("failed to parse cfg");
        let (tx, rx) = sync_channel::<ServerMessage>(10);
        let tx = Some(tx);

        k.handle_input_event(&KeyEvent::new(OsCode::KEY_A, KeyValue::Press))
            .expect("oneshot press should succeed");
        k.handle_input_event(&KeyEvent::new(OsCode::KEY_A, KeyValue::Release))
            .expect("oneshot release should succeed");
        k.handle_input_event(&KeyEvent::new(OsCode::KEY_B, KeyValue::Press))
            .expect("consumer press should succeed");
        k.handle_input_event(&KeyEvent::new(OsCode::KEY_B, KeyValue::Release))
            .expect("consumer release should succeed");
        k.last_tick = web_time::Instant::now() - Duration::from_millis(5);
        k.handle_time_ticks(&tx)
            .expect("batched consume ticks should succeed");

        assert_eq!(collect_layer_changes(&rx), vec!["nav", "base"]);
    }
}
