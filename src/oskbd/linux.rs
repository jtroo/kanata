//! Contains the input/output code for keyboards on Linux.

#![cfg_attr(feature = "simulated_output", allow(dead_code, unused_imports))]

pub use evdev::BusType;
use evdev::{Device, EventType, InputEvent, KeyCode, PropType, RelativeAxisCode, uinput};
use inotify::{Inotify, WatchMask};
use mio::{Events, Interest, Poll, Token, unix::SourceFd};
use nix::ioctl_read_buf;
use rustc_hash::FxHashMap as HashMap;
use signal_hook::{
    consts::{SIGINT, SIGTERM, SIGTSTP},
    iterator::Signals,
};

use std::collections::VecDeque;
use std::convert::TryFrom;
use std::fs;
use std::io;
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

mod device_scanner;
use device_scanner::{DeviceScanner, ScanRequest};

use super::*;
use crate::{kanata::CalculatedMouseMove, oskbd::KeyEvent};
use kanata_parser::cfg::DeviceDetectMode;
use kanata_parser::cfg::UnicodeTermination;
use kanata_parser::custom_action::*;
use kanata_parser::keys::*;

pub struct KbdIn {
    devices: HashMap<Token, (Device, String)>,
    /// Some(_) if devices are explicitly listed, otherwise None.
    missing_device_paths: Option<Vec<String>>,
    poll: Poll,
    events: Events,
    token_counter: usize,
    inotify: Inotify,
    scanner: DeviceScanner<(Device, String)>,
}

const DEV_INPUT: &str = "/dev/input";
const INOTIFY_TOKEN_VALUE: usize = 0;
const INOTIFY_TOKEN: Token = Token(INOTIFY_TOKEN_VALUE);
const WAKER_TOKEN: Token = Token(1);

pub static WAIT_DEVICE_MS: AtomicU64 = AtomicU64::new(200);

impl KbdIn {
    pub fn new(
        dev_paths: &[String],
        continue_if_no_devices: bool,
        include_names: Option<Vec<String>>,
        exclude_names: Option<Vec<String>>,
        device_detect_mode: DeviceDetectMode,
    ) -> Result<Self, io::Error> {
        let poll = Poll::new()?;

        let inotify = watch_devinput().map_err(|e| {
            log::error!("failed to watch files: {e:?}");
            e
        })?;
        poll.registry().register(
            &mut SourceFd(&inotify.as_raw_fd()),
            INOTIFY_TOKEN,
            Interest::READABLE,
        )?;

        let mut missing_device_paths = None;
        let devices = if !dev_paths.is_empty() {
            missing_device_paths = Some(vec![]);
            devices_from_input_paths(
                dev_paths,
                missing_device_paths.as_mut().expect("initialized"),
            )
        } else {
            discover_devices(
                include_names.as_deref(),
                exclude_names.as_deref(),
                device_detect_mode,
            )
        };
        if devices.is_empty() {
            if continue_if_no_devices {
                log::warn!("no keyboard devices found; kanata is waiting");
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "No keyboard devices were found. Try:\n\
                     1. Run 'kanata --list' to see available devices\n\
                     2. Check permissions: sudo usermod -a -G input $USER\n\
                     3. Log out and back in for group changes to take effect\n\
                     4. Ensure devices are connected and working",
                ));
            }
        }

        let waker = mio::Waker::new(poll.registry(), WAKER_TOKEN)?;
        let scanner = DeviceScanner::spawn(waker, move |request| {
            scan_for_devices(
                request,
                include_names.as_deref(),
                exclude_names.as_deref(),
                device_detect_mode,
            )
        })?;

        let mut kbdin = Self {
            poll,
            missing_device_paths,
            inotify,
            events: Events::with_capacity(32),
            devices: HashMap::default(),
            token_counter: WAKER_TOKEN.0 + 1,
            scanner,
        };

        for (device, dev_path) in devices.into_iter() {
            if let Err(e) = kbdin.register_device(device, dev_path.clone()) {
                log::warn!("found device {dev_path} but could not register it {e:?}");
                if let Some(ref mut missing) = kbdin.missing_device_paths {
                    missing.push(dev_path);
                }
            }
        }

        Ok(kbdin)
    }

    fn register_device(&mut self, mut dev: Device, path: String) -> Result<(), io::Error> {
        log::info!("registering {path}: {:?}", dev.name().unwrap_or(""));
        wait_for_all_keys_unpressed(&dev)?;
        // NOTE: This grab-ungrab-grab sequence magically fixes an issue with a Lenovo Yoga
        // trackpad not working. No idea why this works.
        dev.grab()?;
        dev.ungrab()?;
        dev.grab()?;

        let tok = Token(self.token_counter);
        self.token_counter += 1;
        let fd = dev.as_raw_fd();
        self.poll
            .registry()
            .register(&mut SourceFd(&fd), tok, Interest::READABLE)?;
        self.devices.insert(tok, (dev, path));
        Ok(())
    }

    /// Waits for input events and appends them to `input_events`. With a timeout, appends nothing
    /// if none arrive in time. Without one, `input_events` should be empty.
    pub fn read(
        &mut self,
        timeout: Option<Duration>,
        input_events: &mut VecDeque<InputEvent>,
    ) -> Result<(), io::Error> {
        loop {
            log::trace!("polling");

            if let Err(e) = self.poll.poll(&mut self.events, timeout) {
                log::error!("failed poll: {:?}", e);
                return Ok(());
            }

            const EVENT_LIMIT: usize = 48;

            let mut do_rediscover = false;
            let mut do_register = false;
            for event in &self.events {
                if let Some((device, _)) = self.devices.get_mut(&event.token()) {
                    if let Err(e) = device.fetch_events().map(|evs| {
                        evs.into_iter()
                            .take(EVENT_LIMIT)
                            .for_each(|ev| input_events.push_back(ev))
                    }) {
                        // Currently the kind() is uncategorized... not helpful, need to match
                        // on os error.
                        match e.raw_os_error() {
                            Some(nix::libc::ENODEV) => {
                                if let Err(e) = self
                                    .poll
                                    .registry()
                                    .deregister(&mut SourceFd(&device.as_raw_fd()))
                                {
                                    log::warn!("failed to deregister removed device: {e:?}");
                                }
                                if let Some((_, path)) = self.devices.remove(&event.token()) {
                                    log::warn!("removing kbd device: {path}");
                                    if let Some(ref mut missing) = self.missing_device_paths {
                                        missing.push(path);
                                    }
                                }
                            }
                            _ => {
                                log::error!("failed fetch events due to {e}, kind: {}", e.kind());
                                return Err(e);
                            }
                        };
                    }
                } else if event.token() == INOTIFY_TOKEN {
                    // Must drain the queue: the inotify fd is polled edge-triggered, and the
                    // kernel coalesces an event identical to the unread tail of the queue
                    // (e.g. repeated creations of the same eventN node), so leaving events
                    // unread means readiness is never signaled again.
                    drain_inotify_events(&mut self.inotify);
                    do_rediscover = true;
                } else if event.token() == WAKER_TOKEN {
                    do_register = true;
                } else {
                    panic!("encountered unexpected epoll event {event:?}");
                }
            }
            if do_rediscover {
                self.request_rediscovery();
            }
            if do_register {
                self.register_scanned_devices();
            }
            if !input_events.is_empty() || timeout.is_some() {
                return Ok(());
            }
        }
    }

    /// Asks the scan thread to look for new devices. Never blocks: the devices it finds are
    /// registered by `register_scanned_devices` once the scan wakes the poll.
    fn request_rediscovery(&mut self) {
        log::info!("watch found file changes, looking for new devices");
        // Runs before the request so that a device reconnected on the same path is back in the
        // missing list (or no longer registered) when the scan looks for it.
        self.remove_stale_devices();
        match self.missing_device_paths {
            Some(ref missing) if missing.is_empty() => {
                log::info!("no devices are missing, doing nothing");
            }
            Some(ref missing) => self.scanner.request(ScanRequest::Paths(missing.clone())),
            None => self.scanner.request(ScanRequest::Autodetect),
        }
    }

    /// Registers the devices found by finished scans.
    fn register_scanned_devices(&mut self) {
        // A dead device still registered on a path would make the result for that path look
        // like a duplicate and be skipped.
        self.remove_stale_devices();
        let mut paths_registered = vec![];
        for (dev, path) in self.scanner.take_results().into_iter().flatten() {
            // Overlapping scans can find the same device again; dropping it closes the fd.
            if self
                .devices
                .values()
                .any(|(_, registered_path)| &path == registered_path)
            {
                log::debug!("device {path} is already registered");
                paths_registered.push(path);
                continue;
            }
            // Don't propagate errors; a device that vanished mid-registration must not
            // kill the event loop and must not prevent registering the other devices.
            if let Err(e) = self.register_device(dev, path.clone()) {
                log::warn!("found device {path} but could not register it {e:?}");
            } else {
                paths_registered.push(path);
            }
        }
        if let Some(ref mut missing) = self.missing_device_paths {
            missing.retain(|path| !paths_registered.contains(path));
        }
    }

    /// Drop registered devices whose fd reports ENODEV, so that a reconnected device reusing
    /// the same path is not mistaken for the still-registered dead one. Needed when the
    /// inotify CREATE for the new node is processed before the old fd reports ENODEV.
    fn remove_stale_devices(&mut self) {
        let stale_tokens = self
            .devices
            .iter()
            .filter(|(_, (dev, _))| {
                // Only ENODEV means the device is gone; on any other error keep the device.
                matches!(dev.get_key_state(), Err(ref e) if e.raw_os_error() == Some(nix::libc::ENODEV))
            })
            .map(|(token, _)| *token)
            .collect::<Vec<_>>();
        for token in stale_tokens {
            if let Some((device, path)) = self.devices.remove(&token) {
                log::warn!("removing stale kbd device: {path}");
                if let Err(e) = self
                    .poll
                    .registry()
                    .deregister(&mut SourceFd(&device.as_raw_fd()))
                {
                    log::warn!("failed to deregister stale device: {e:?}");
                }
                if let Some(ref mut missing) = self.missing_device_paths {
                    missing.push(path);
                }
            }
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum DeviceType {
    Keyboard,
    KeyboardMouse,
    Mouse,
    Other,
}

pub fn is_input_device(device: &Device, detect_mode: DeviceDetectMode) -> bool {
    if device.name() == Some("kanata") {
        return false;
    }
    let is_keyboard = device.supported_keys().is_some_and(has_keyboard_keys);
    let is_mouse = device
        .supported_relative_axes()
        .is_some_and(|axes| axes.contains(RelativeAxisCode::REL_X));
    let device_type = match (is_keyboard, is_mouse) {
        (true, true) => DeviceType::KeyboardMouse,
        (true, false) => DeviceType::Keyboard,
        (false, true) => DeviceType::Mouse,
        (false, false) => DeviceType::Other,
    };
    let device_name = device.name().unwrap_or("unknown device name");
    match (detect_mode, device_type) {
        (DeviceDetectMode::Any, _)
        | (DeviceDetectMode::KeyboardMice, DeviceType::Keyboard | DeviceType::KeyboardMouse)
        | (DeviceDetectMode::KeyboardOnly, DeviceType::Keyboard) => {
            let use_input = true;
            log::debug!(
                "Use for input autodetect: {use_input}. detect type {:?}; device type {:?}, device name: {}",
                detect_mode,
                device_type,
                device_name,
            );
            use_input
        }
        (_, DeviceType::Other) => {
            log::debug!(
                "Use for input autodetect: false. Non-input device: {}",
                device_name,
            );
            false
        }
        _ => {
            let use_input = false;
            log::debug!(
                "Use for input autodetect: {use_input}. detect type {:?}; device type {:?}, device name: {}",
                detect_mode,
                device_type,
                device_name,
            );
            use_input
        }
    }
}

fn has_keyboard_keys(keys: &evdev::AttributeSetRef<KeyCode>) -> bool {
    const SENSIBLE_KEYBOARD_SCANCODE_LOWER_BOUND: u16 = 1;
    // The next one is power button. Some keyboards have it,
    // but so does the power button...
    const SENSIBLE_KEYBOARD_SCANCODE_UPPER_BOUND: u16 = 115;
    let mut sensible_keyboard_keys = (SENSIBLE_KEYBOARD_SCANCODE_LOWER_BOUND
        ..=SENSIBLE_KEYBOARD_SCANCODE_UPPER_BOUND)
        .map(KeyCode::new);
    sensible_keyboard_keys.any(|k| keys.contains(k))
}

impl TryFrom<InputEvent> for KeyEvent {
    type Error = ();
    fn try_from(item: InputEvent) -> Result<Self, Self::Error> {
        use OsCode::*;
        match item.destructure() {
            evdev::EventSummary::Key(_, k, _) => Ok(Self::new(
                OsCode::from_u16(k.0).ok_or(())?,
                KeyValue::from(item.value()),
            )),
            evdev::EventSummary::RelativeAxis(_, axis_type, _) => {
                let dist = item.value();
                let code: OsCode = match axis_type {
                    RelativeAxisCode::REL_WHEEL | RelativeAxisCode::REL_WHEEL_HI_RES => {
                        if dist > 0 {
                            MouseWheelUp
                        } else {
                            MouseWheelDown
                        }
                    }
                    RelativeAxisCode::REL_HWHEEL | RelativeAxisCode::REL_HWHEEL_HI_RES => {
                        if dist > 0 {
                            MouseWheelRight
                        } else {
                            MouseWheelLeft
                        }
                    }
                    _ => return Err(()),
                };
                Ok(KeyEvent::new(code, KeyValue::Tap))
            }
            _ => Err(()),
        }
    }
}

impl From<KeyEvent> for InputEvent {
    fn from(item: KeyEvent) -> Self {
        InputEvent::new(EventType::KEY.0, item.code as u16, item.value as i32)
    }
}

use std::cell::Cell;

#[cfg(all(not(feature = "simulated_output"), not(feature = "passthru_ahk")))]
pub struct KbdOut {
    device: uinput::VirtualDevice,
    accumulated_scroll: u16,
    accumulated_hscroll: u16,
    raw_buf: Vec<InputEvent>,
    pub unicode_termination: Cell<UnicodeTermination>,
    pub unicode_u_code: Cell<OsCode>,
}

#[cfg(all(not(feature = "simulated_output"), not(feature = "passthru_ahk")))]
impl KbdOut {
    pub fn new(
        symlink_path: &Option<String>,
        trackpoint: bool,
        name: &str,
        bus_type: BusType,
    ) -> Result<Self, io::Error> {
        // Support pretty much every feature of a Keyboard or a Mouse in a VirtualDevice so that no event from the original input devices gets lost
        // TODO investigate the rare possibility that a device is e.g. a Joystick and a Keyboard or a Mouse at the same time, which could lead to lost events

        // For some reason 0..0x300 (max value for a key) doesn't work, the closest that I've got to work is 560
        let keys = evdev::AttributeSet::from_iter((0..560).map(evdev::KeyCode));
        let relative_axes = evdev::AttributeSet::from_iter([
            RelativeAxisCode::REL_WHEEL,
            RelativeAxisCode::REL_HWHEEL,
            RelativeAxisCode::REL_X,
            RelativeAxisCode::REL_Y,
            RelativeAxisCode::REL_Z,
            RelativeAxisCode::REL_RX,
            RelativeAxisCode::REL_RY,
            RelativeAxisCode::REL_RZ,
            RelativeAxisCode::REL_DIAL,
            RelativeAxisCode::REL_MISC,
            RelativeAxisCode::REL_WHEEL_HI_RES,
            RelativeAxisCode::REL_HWHEEL_HI_RES,
        ]);

        let device = uinput::VirtualDevice::builder()?
            .name(&name)
            // libinput's "disable while typing" feature don't work when bus_type
            // is set to BUS_USB, but appears to work when it's set to BUS_I8042.
            .input_id(evdev::InputId::new(bus_type, 1, 1, 1))
            .with_keys(&keys)?
            .with_relative_axes(&relative_axes)?;
        let device = if trackpoint {
            device.with_properties(&evdev::AttributeSet::from_iter([PropType::POINTING_STICK]))?
        } else {
            device
        };
        let mut device = device.build()?;
        let devnode = device
            .enumerate_dev_nodes_blocking()?
            .next() // Expect only one. Using fold or calling next again blocks indefinitely
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "devnode is not found"))??;
        log::info!("Created device {:#?}", devnode);
        let symlink = if let Some(symlink_path) = symlink_path {
            let dest = PathBuf::from(symlink_path);
            let symlink = Symlink::new(devnode, dest)?;
            Some(symlink)
        } else {
            None
        };
        handle_signals(symlink);

        Ok(KbdOut {
            device,
            accumulated_scroll: 0,
            accumulated_hscroll: 0,
            raw_buf: vec![],

            // historically was the only option, so make Enter the default
            unicode_termination: Cell::new(UnicodeTermination::Enter),

            // historically was the only option, so make KEY_U the default
            unicode_u_code: Cell::new(OsCode::KEY_U),
        })
    }

    pub fn update_unicode_termination(&self, t: UnicodeTermination) {
        self.unicode_termination.replace(t);
    }

    pub fn update_unicode_u_code(&self, u: OsCode) {
        self.unicode_u_code.replace(u);
    }

    pub fn write_raw(&mut self, event: InputEvent) -> Result<(), io::Error> {
        if event.event_type() == EventType::SYNCHRONIZATION {
            // Possible codes are:
            //
            // SYN_REPORT: probably the only one we'll ever receive, segments atomic reads
            // SYN_CONFIG: unused
            // SYN_MT_REPORT: same as SYN_REPORT above but for touch devices, which kanata almost
            //     certainly shouldn't be dealing with.
            // SYN_DROPPED: buffer full, events dropped. Not sure what this means or how to handle
            //     this correctly.
            //
            // With this knowledge, seems fine to not bother checking.
            self.device.emit(&self.raw_buf)?;
            self.raw_buf.clear();
        } else {
            self.raw_buf.push(event);
        }
        Ok(())
    }

    pub fn write(&mut self, event: InputEvent) -> Result<(), io::Error> {
        if !self.raw_buf.is_empty() {
            self.device.emit(&self.raw_buf)?;
            self.raw_buf.clear();
        }
        self.device.emit(&[event])?;
        Ok(())
    }

    pub fn write_many(&mut self, events: &[InputEvent]) -> Result<(), io::Error> {
        if !self.raw_buf.is_empty() {
            self.device.emit(&self.raw_buf)?;
            self.raw_buf.clear();
        }
        self.device.emit(events)?;
        Ok(())
    }

    pub fn write_key(&mut self, key: OsCode, value: KeyValue) -> Result<(), io::Error> {
        let key_ev = KeyEvent::new(key, value);
        let input_ev = key_ev.into();
        log::debug!("send to uinput: {:?}", input_ev);
        self.device.emit(&[input_ev])?;
        Ok(())
    }

    pub fn write_code(&mut self, code: u32, value: KeyValue) -> Result<(), io::Error> {
        let event = InputEvent::new(EventType::KEY.0, code as u16, value as i32);
        self.device.emit(&[event])?;
        Ok(())
    }

    pub fn press_key(&mut self, key: OsCode) -> Result<(), io::Error> {
        self.write_key(key, KeyValue::Press)
    }

    pub fn release_key(&mut self, key: OsCode) -> Result<(), io::Error> {
        self.write_key(key, KeyValue::Release)
    }

    /// Send using C-S-u + <unicode hex number> + spc
    pub fn send_unicode(&mut self, c: char) -> Result<(), io::Error> {
        log::debug!("sending unicode {c}");
        let hex = format!("{:x}", c as u32);
        self.press_key(OsCode::KEY_LEFTCTRL)?;
        self.press_key(OsCode::KEY_LEFTSHIFT)?;
        self.press_key(self.unicode_u_code.get())?;
        self.release_key(self.unicode_u_code.get())?;
        self.release_key(OsCode::KEY_LEFTSHIFT)?;
        self.release_key(OsCode::KEY_LEFTCTRL)?;
        let mut s = String::new();
        for c in hex.chars() {
            s.push(c);
            let osc = str_to_oscode(&s).expect("valid keycodes for unicode");
            s.clear();
            self.press_key(osc)?;
            self.release_key(osc)?;
        }
        match self.unicode_termination.get() {
            UnicodeTermination::Enter => {
                self.press_key(OsCode::KEY_ENTER)?;
                self.release_key(OsCode::KEY_ENTER)?;
            }
            UnicodeTermination::Space => {
                self.press_key(OsCode::KEY_SPACE)?;
                self.release_key(OsCode::KEY_SPACE)?;
            }
            UnicodeTermination::SpaceEnter => {
                self.press_key(OsCode::KEY_SPACE)?;
                self.release_key(OsCode::KEY_SPACE)?;
                self.press_key(OsCode::KEY_ENTER)?;
                self.release_key(OsCode::KEY_ENTER)?;
            }
            UnicodeTermination::EnterSpace => {
                self.press_key(OsCode::KEY_ENTER)?;
                self.release_key(OsCode::KEY_ENTER)?;
                self.press_key(OsCode::KEY_SPACE)?;
                self.release_key(OsCode::KEY_SPACE)?;
            }
        }
        Ok(())
    }

    pub fn click_btn(&mut self, btn: Btn) -> Result<(), io::Error> {
        self.press_key(btn.into())
    }

    pub fn release_btn(&mut self, btn: Btn) -> Result<(), io::Error> {
        self.release_key(btn.into())
    }

    pub fn scroll(
        &mut self,
        direction: MWheelDirection,
        hi_res_distance: u16,
    ) -> Result<(), io::Error> {
        log::debug!("scroll: {direction:?} {hi_res_distance:?}");

        let mut lo_res_distance = hi_res_distance / HI_RES_SCROLL_UNITS_IN_LO_RES;
        let leftover_hi_res_distance = hi_res_distance % HI_RES_SCROLL_UNITS_IN_LO_RES;

        match direction {
            MWheelDirection::Up | MWheelDirection::Down => {
                self.accumulated_scroll += leftover_hi_res_distance;
                lo_res_distance += self.accumulated_scroll / HI_RES_SCROLL_UNITS_IN_LO_RES;
                self.accumulated_scroll %= HI_RES_SCROLL_UNITS_IN_LO_RES;
            }
            MWheelDirection::Left | MWheelDirection::Right => {
                self.accumulated_hscroll += leftover_hi_res_distance;
                lo_res_distance += self.accumulated_hscroll / HI_RES_SCROLL_UNITS_IN_LO_RES;
                self.accumulated_hscroll %= HI_RES_SCROLL_UNITS_IN_LO_RES;
            }
        }

        let hi_res_scroll_event = InputEvent::new(
            EventType::RELATIVE.0,
            match direction {
                MWheelDirection::Up | MWheelDirection::Down => RelativeAxisCode::REL_WHEEL_HI_RES.0,
                MWheelDirection::Left | MWheelDirection::Right => {
                    RelativeAxisCode::REL_HWHEEL_HI_RES.0
                }
            },
            match direction {
                MWheelDirection::Up | MWheelDirection::Right => i32::from(hi_res_distance),
                MWheelDirection::Down | MWheelDirection::Left => -i32::from(hi_res_distance),
            },
        );

        if lo_res_distance > 0 {
            self.write_many(&[
                hi_res_scroll_event,
                InputEvent::new(
                    EventType::RELATIVE.0,
                    match direction {
                        MWheelDirection::Up | MWheelDirection::Down => {
                            RelativeAxisCode::REL_WHEEL.0
                        }
                        MWheelDirection::Left | MWheelDirection::Right => {
                            RelativeAxisCode::REL_HWHEEL.0
                        }
                    },
                    match direction {
                        MWheelDirection::Up | MWheelDirection::Right => i32::from(lo_res_distance),
                        MWheelDirection::Down | MWheelDirection::Left => {
                            -i32::from(lo_res_distance)
                        }
                    },
                ),
            ])
        } else {
            self.write(hi_res_scroll_event)
        }
    }

    pub fn move_mouse(&mut self, mv: CalculatedMouseMove) -> Result<(), io::Error> {
        let (axis, distance) = match mv.direction {
            MoveDirection::Up => (RelativeAxisCode::REL_Y, -i32::from(mv.distance)),
            MoveDirection::Down => (RelativeAxisCode::REL_Y, i32::from(mv.distance)),
            MoveDirection::Left => (RelativeAxisCode::REL_X, -i32::from(mv.distance)),
            MoveDirection::Right => (RelativeAxisCode::REL_X, i32::from(mv.distance)),
        };
        self.write(InputEvent::new(EventType::RELATIVE.0, axis.0, distance))
    }

    pub fn move_mouse_many(&mut self, moves: &[CalculatedMouseMove]) -> Result<(), io::Error> {
        let mut events = vec![];
        for mv in moves {
            let (axis, distance) = match mv.direction {
                MoveDirection::Up => (RelativeAxisCode::REL_Y, -i32::from(mv.distance)),
                MoveDirection::Down => (RelativeAxisCode::REL_Y, i32::from(mv.distance)),
                MoveDirection::Left => (RelativeAxisCode::REL_X, -i32::from(mv.distance)),
                MoveDirection::Right => (RelativeAxisCode::REL_X, i32::from(mv.distance)),
            };
            events.push(InputEvent::new(EventType::RELATIVE.0, axis.0, distance));
        }
        self.write_many(&events)
    }

    pub fn set_mouse(&mut self, _x: u16, _y: u16) -> Result<(), io::Error> {
        log::warn!(
            "setmouse does not work in Linux yet. Maybe try out warpd:\n\thttps://github.com/rvaiya/warpd"
        );
        Ok(())
    }
}

fn devices_from_input_paths(
    dev_paths: &[String],
    missing_device_paths: &mut Vec<String>,
) -> Vec<(Device, String)> {
    dev_paths
        .iter()
        .map(|dev_path| (dev_path, Device::open(dev_path)))
        .filter_map(|(dev_path, open_result)| match open_result {
            Ok(d) => Some((d, dev_path.clone())),
            Err(e) => {
                log::warn!("failed to open device '{dev_path}': {e:?}");
                missing_device_paths.push(dev_path.clone());
                None
            }
        })
        .collect()
}

/// Same as `evdev::enumerate`, but logs the devices that can't be opened.
fn open_event_devices() -> Vec<(Device, String)> {
    let entries = match fs::read_dir(DEV_INPUT) {
        Ok(entries) => entries,
        Err(e) => {
            log::warn!("failed to read {DEV_INPUT}: {e:?}");
            return vec![];
        }
    };
    entries
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if !path.file_name()?.to_str()?.starts_with("event") {
                return None;
            }
            let path = path.to_str()?.to_owned();
            match Device::open(&path) {
                Ok(device) => Some((device, path)),
                Err(e) => {
                    log::warn!("failed to open device '{path}': {e:?}");
                    None
                }
            }
        })
        .collect()
}

pub fn discover_devices(
    include_names: Option<&[String]>,
    exclude_names: Option<&[String]>,
    device_detect_mode: DeviceDetectMode,
) -> Vec<(Device, String)> {
    log::info!("looking for devices in /dev/input");
    let devices: Vec<_> = open_event_devices()
        .into_iter()
        .filter(|pd| {
            let is_input = is_input_device(&pd.0, device_detect_mode);
            (match include_names {
                None => is_input,
                Some(include_names) => {
                    let name = pd.0.name().unwrap_or("");
                    if include_names.iter().any(|include| name == include) {
                        log::info!("device [{}:{name}] is included", &pd.1);
                        true
                    } else {
                        log::info!("device [{}:{name}] is ignored", &pd.1);
                        false
                    }
                }
            }) && (match exclude_names {
                None => true,
                Some(exclude_names) => {
                    let name = pd.0.name().unwrap_or("");
                    if exclude_names.iter().any(|exclude| name == exclude) {
                        log::info!("device [{}:{name}] is excluded", &pd.1);
                        false
                    } else {
                        true
                    }
                }
            })
        })
        .collect();
    devices
}

/// Runs on the scan thread: may sleep and open every device node.
fn scan_for_devices(
    request: ScanRequest,
    include_names: Option<&[String]>,
    exclude_names: Option<&[String]>,
    device_detect_mode: DeviceDetectMode,
) -> Vec<(Device, String)> {
    match request {
        ScanRequest::Autodetect => {
            log::info!("sleeping for a moment to let devices become ready");
            std::thread::sleep(std::time::Duration::from_millis(
                WAIT_DEVICE_MS.load(Ordering::SeqCst),
            ));
            discover_devices(include_names, exclude_names, device_detect_mode)
        }
        ScanRequest::Paths(missing) => {
            log::info!("checking for {missing:?}");
            missing
                .into_iter()
                .filter_map(|dev_path| {
                    let mut last_error = None;
                    for _ in 0..(WAIT_DEVICE_MS.load(Ordering::SeqCst) / 10) {
                        // try a few times with waits in between; device might not be ready
                        match Device::open(&dev_path) {
                            Ok(device) => return Some((device, dev_path)),
                            Err(e) => last_error = Some(e),
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    // Not found only means that the device is still unplugged.
                    if let Some(e) = last_error.filter(|e| e.kind() != io::ErrorKind::NotFound) {
                        log::warn!("failed to open device '{dev_path}': {e:?}");
                    }
                    None
                })
                .collect()
        }
    }
}

/// ATTRIB is needed when not running as root: udev may grant access to a new device node only
/// after the scan triggered by its CREATE has already failed to open it.
fn dev_input_watch_mask() -> WatchMask {
    WatchMask::CREATE | WatchMask::ATTRIB
}

fn watch_devinput() -> Result<Inotify, io::Error> {
    let inotify = Inotify::init().expect("Failed to initialize inotify");
    inotify.watches().add(DEV_INPUT, dev_input_watch_mask())?;
    Ok(inotify)
}

fn drain_inotify_events(inotify: &mut Inotify) {
    let mut buf = [0u8; 1024];
    loop {
        match inotify.read_events(&mut buf) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                // Don't propagate; failing to drain must not kill the event loop.
                log::error!("failed to drain inotify events: {e:?}");
                break;
            }
        }
    }
}

#[derive(Clone)]
struct Symlink {
    dest: PathBuf,
}

impl Symlink {
    fn new(source: PathBuf, dest: PathBuf) -> Result<Self, io::Error> {
        if let Ok(metadata) = fs::symlink_metadata(&dest) {
            if metadata.file_type().is_symlink() {
                fs::remove_file(&dest)?;
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "Cannot create a symlink at \"{}\": path already exists.",
                        dest.to_string_lossy()
                    ),
                ));
            }
        }
        std::os::unix::fs::symlink(&source, &dest)?;
        log::info!("Created symlink {:#?} -> {:#?}", dest, source);
        Ok(Self { dest })
    }
}

fn handle_signals(symlink: Option<Symlink>) {
    thread::spawn(|| {
        let mut signals = Signals::new([SIGINT, SIGTERM, SIGTSTP]).expect("signals register");
        if let Some(signal) = (&mut signals).into_iter().next() {
            match signal {
                SIGINT | SIGTERM => {
                    drop(symlink);
                    signal_hook::low_level::emulate_default_handler(signal)
                        .expect("run original sighandlers");
                    unreachable!();
                }
                SIGTSTP => {
                    drop(symlink);
                    log::warn!("got SIGTSTP, exiting instead of pausing so keyboards don't hang");
                    std::process::exit(SIGTSTP);
                }
                _ => unreachable!(),
            }
        }
    });
}

// Note for allow: the ioctl_read_buf triggers this clippy lint.
// Note: CI does not yet support this lint, so also allowing unknown lints.
#[allow(unknown_lints)]
#[allow(clippy::manual_slice_size_calculation)]
fn wait_for_all_keys_unpressed(dev: &Device) -> Result<(), io::Error> {
    let mut pending_release = false;
    const KEY_MAX: usize = OsCode::KEY_MAX as usize;
    let mut keystate = [0u8; KEY_MAX / 8 + 1];
    let mut loop_attempts: usize = 0;
    loop {
        let mut n_pressed_keys = 0;
        ioctl_read_buf!(read_keystates, 'E', 0x18, u8);
        unsafe { read_keystates(dev.as_raw_fd(), &mut keystate) }
            .map_err(|_| io::Error::last_os_error())?;
        for i in 0..KEY_MAX {
            if (keystate[i / 8] >> (i % 8)) & 0x1 > 0 {
                n_pressed_keys += 1;
            }
        }
        match n_pressed_keys {
            0 => break,
            _ => pending_release = true,
        }
        if loop_attempts > 1250 {
            let dev_str = if let Some(dev_name) = dev.name() {
                format!("\"{}\"", dev_name)
            } else if let Some(dev_path) = dev.physical_path() {
                format!("\"{}\"", dev_path)
            } else {
                let dev_input_id = dev.input_id();
                let vendor = dev_input_id.vendor();
                let product = dev_input_id.product();
                let version = dev_input_id.version();
                format!(
                    "{{ Vendor:{:#04x}, Product:{:#04x}, Version:{:#04x} }}",
                    vendor, product, version
                )
            };
            log::warn!(
                "timed out waiting for {} to release its keys ({} pressed)",
                dev_str,
                n_pressed_keys
            );
            break;
        }
        loop_attempts += 1;
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
    if pending_release {
        std::thread::sleep(std::time::Duration::from_micros(100));
    }
    Ok(())
}

impl Drop for Symlink {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.dest);
        log::info!("Deleted symlink {:#?}", self.dest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Repeated creations of the same file name must each wake the poll. The inotify fd is
    /// polled edge-triggered, and without draining the queue the kernel coalesces an event
    /// identical to the unread tail of the queue, so readiness would never be signaled again.
    #[test]
    fn inotify_drain_allows_repeated_wakeups_for_same_file_name() {
        let dir = std::env::temp_dir().join(format!("kanata-inotify-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        let mut inotify = Inotify::init().unwrap();
        inotify.watches().add(&dir, WatchMask::CREATE).unwrap();

        let mut poll = Poll::new().unwrap();
        const TOKEN: Token = Token(0);
        poll.registry()
            .register(
                &mut SourceFd(&inotify.as_raw_fd()),
                TOKEN,
                Interest::READABLE,
            )
            .unwrap();
        let mut events = Events::with_capacity(4);

        let file = dir.join("event17");
        for round in 0..3 {
            fs::File::create(&file).unwrap();
            fs::remove_file(&file).unwrap();

            let mut woke = false;
            for _ in 0..50 {
                poll.poll(&mut events, Some(std::time::Duration::from_millis(100)))
                    .unwrap();
                if events.iter().any(|e| e.token() == TOKEN) {
                    woke = true;
                    break;
                }
            }
            assert!(woke, "poll did not wake for CREATE on round {round}");
            drain_inotify_events(&mut inotify);
        }

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn permission_change_wakes_the_poll() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("kanata-attrib-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("event17");
        fs::File::create(&file).unwrap();

        let mut inotify = Inotify::init().unwrap();
        inotify.watches().add(&dir, dev_input_watch_mask()).unwrap();
        let mut poll = Poll::new().unwrap();
        const TOKEN: Token = Token(0);
        poll.registry()
            .register(
                &mut SourceFd(&inotify.as_raw_fd()),
                TOKEN,
                Interest::READABLE,
            )
            .unwrap();
        let mut events = Events::with_capacity(4);

        for mode in [0o660, 0o600] {
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            poll.poll(&mut events, Some(Duration::from_secs(2)))
                .unwrap();
            assert!(events.iter().any(|e| e.token() == TOKEN));
            drain_inotify_events(&mut inotify);
        }

        fs::remove_dir_all(&dir).unwrap();
    }
}
