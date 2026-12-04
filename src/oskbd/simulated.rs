//! Output that just prints text to stdout instead of actually doing anything OS-related.
//! See <../../docs/simulated_output/sim_out.txt> for an example output.
use indoc::formatdoc;
#[cfg(feature = "simulated_output")]
use serde::Serialize;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Structured simulation event for JSON output.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "simulated_output", derive(Serialize))]
#[cfg_attr(
    feature = "simulated_output",
    serde(tag = "type", rename_all = "lowercase")
)]
pub enum SimEvent {
    Input {
        t: u64,
        action: SimKeyAction,
        key: String,
    },
    Output {
        t: u64,
        action: SimKeyAction,
        key: String,
    },
    Layer {
        t: u64,
        from: String,
        to: String,
    },
    Unicode {
        t: u64,
        #[cfg_attr(feature = "simulated_output", serde(rename = "char"))]
        character: String,
    },
    Mouse {
        t: u64,
        action: SimMouseAction,
        data: String,
    },
}

#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "simulated_output", derive(Serialize))]
#[cfg_attr(feature = "simulated_output", serde(rename_all = "lowercase"))]
pub enum SimKeyAction {
    Press,
    Release,
    Repeat,
}

#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "simulated_output", derive(Serialize))]
#[cfg_attr(feature = "simulated_output", serde(rename_all = "lowercase"))]
pub enum SimMouseAction {
    Click,
    Release,
    Move,
    Scroll,
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "simulated_output", derive(Serialize))]
pub struct SimulationResult {
    pub events: Vec<SimEvent>,
    #[cfg_attr(feature = "simulated_output", serde(rename = "finalLayer"))]
    pub final_layer: Option<String>,
    pub duration_ms: u64,
}

pub fn concat_os_str2(a: &OsStr, b: &OsStr) -> OsString {
    let mut ret = OsString::with_capacity(a.len() + b.len()); // allocate once
    ret.push(a);
    ret.push(b); // doesn't allocate
    ret
}
fn append_file_name(path: impl AsRef<Path>, appendix: impl AsRef<OsStr>) -> PathBuf {
    let path = path.as_ref();
    let mut result = path.to_owned();
    let stem_in = path.file_stem().unwrap_or(OsStr::new(""));
    let stem_out = concat_os_str2(stem_in, OsStr::new(&appendix));
    result.set_file_name(stem_out);
    if let Some(ext) = path.extension() {
        result.set_extension(ext);
    }
    result
}

#[derive(Debug, Copy, Clone, PartialEq)]
pub enum LogFmtT {
    InKeyUp,
    InKeyDown,
    InKeyRep,
    InTick,
    KeyUp,
    KeyDown,
    Tick,
    MouseUp,
    MouseDown,
    MouseMove,
    Unicode,
    Code,
    RawUp,
    RawDown,
}

pub struct LogFmt {
    ticks: u64,
    //In       	//
    in_time: String,
    in_key_up: String,
    in_key_down: String,
    in_key_rep: String,
    in_combo: String,
    //Out      	//
    time: String,
    key_up: String,
    key_down: String,
    raw_up: String,
    raw_down: String,
    combo: String,
    mouse_up: String,
    mouse_down: String,
    mouse_move: String,
    unicode: String,
    code: String,
}
impl Default for LogFmt {
    fn default() -> Self {
        Self::new()
    }
}
impl LogFmt {
    pub fn new() -> Self {
        Self {
            ticks: 0,
            //In       	//
            in_time: String::new(),
            in_key_up: String::new(),
            in_key_down: String::new(),
            in_key_rep: String::new(),
            in_combo: String::new(),
            //Out      	//
            time: String::new(),
            key_up: String::new(),
            key_down: String::new(),
            raw_up: String::new(),
            raw_down: String::new(),
            mouse_up: String::new(),
            mouse_down: String::new(),
            mouse_move: String::new(),
            unicode: String::new(),
            code: String::new(),
            combo: String::new(),
        }
    }
    pub fn fmt(&mut self, key: LogFmtT, value: String) {
        let mut pad = value.len();
        let mut time = "".to_string();
        if self.ticks > 0 {
            pad = std::cmp::max(value.len(), self.ticks.to_string().len()); // add extra padding if
            // event tick is wider
            time = format!("  {: <pad$}", self.ticks);
            self.ticks = 0;
        }
        let blank = format!("  {: <pad$}", ""); //+␠ to allow combo log indicator
        let val = format!("  {value: <pad$}");
        self.in_time += if key == LogFmtT::InTick {
            self.combo += &blank;
            self.in_combo += &format!(" 🕐{value: <pad$}");
            &val
        } else {
            &blank
        };
        self.in_key_up += if key == LogFmtT::InKeyUp {
            self.combo += &blank;
            self.in_combo += &format!(" ↑{value: <pad$}");
            &val
        } else {
            &blank
        };
        self.in_key_down += if key == LogFmtT::InKeyDown {
            self.combo += &blank;
            self.in_combo += &format!(" ↓{value: <pad$}");
            &val
        } else {
            &blank
        };
        self.in_key_rep += if key == LogFmtT::InKeyRep {
            self.combo += &blank;
            self.in_combo += &format!(" ⟳{value: <pad$}");
            &val
        } else {
            &blank
        };
        self.time += if !time.is_empty() { &time } else { &blank };
        self.key_up += if key == LogFmtT::KeyUp {
            self.in_combo += &blank;
            self.combo += &format!(" ↑{value: <pad$}");
            &val
        } else {
            &blank
        };
        self.key_down += if key == LogFmtT::KeyDown {
            self.in_combo += &blank;
            self.combo += &format!(" ↓{value: <pad$}");
            &val
        } else {
            &blank
        };
        self.mouse_up += if key == LogFmtT::MouseUp {
            self.in_combo += &blank;
            self.combo += &format!(" ↑{value: <pad$}");
            &val
        } else {
            &blank
        };
        self.mouse_down += if key == LogFmtT::MouseDown {
            self.in_combo += &blank;
            self.combo += &format!(" ↓{value: <pad$}");
            &val
        } else {
            &blank
        };
        self.mouse_move += if key == LogFmtT::MouseMove {
            self.in_combo += &blank;
            self.combo += &val;
            &val
        } else {
            &blank
        };
        self.raw_up += if key == LogFmtT::RawUp {
            self.in_combo += &blank;
            self.combo += &format!(" ↑{value: <pad$}");
            &val
        } else {
            &blank
        };
        self.raw_down += if key == LogFmtT::RawDown {
            self.in_combo += &blank;
            self.combo += &format!(" ↓{value: <pad$}");
            &val
        } else {
            &blank
        };
        self.unicode += if key == LogFmtT::Unicode {
            self.in_combo += &blank;
            self.combo += &val;
            &val
        } else {
            &blank
        };
        self.code += if key == LogFmtT::Code {
            self.in_combo += &blank;
            self.combo += &val;
            &val
        } else {
            &blank
        };
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub fn write_raw(&mut self, event: InputEvent) {
        let key_name = KeyCode::from(OsCode::from(event.code));
        if event.up {
            self.fmt(LogFmtT::RawUp, key_name.to_string())
        } else {
            self.fmt(LogFmtT::RawDown, key_name.to_string())
        }
    }
    pub fn in_tick(&mut self, t: u128) {
        self.fmt(LogFmtT::InTick, t.to_string())
    }
    pub fn in_press_key(&mut self, key: OsCode) {
        self.fmt(LogFmtT::InKeyDown, KeyCode::from(key).to_string())
    }
    pub fn in_release_key(&mut self, key: OsCode) {
        self.fmt(LogFmtT::InKeyUp, KeyCode::from(key).to_string())
    }
    pub fn in_repeat_key(&mut self, key: OsCode) {
        self.fmt(LogFmtT::InKeyRep, KeyCode::from(key).to_string())
    }
    pub fn press_key(&mut self, key: OsCode) {
        self.fmt(LogFmtT::KeyDown, KeyCode::from(key).to_string())
    }
    pub fn release_key(&mut self, key: OsCode) {
        self.fmt(LogFmtT::KeyUp, KeyCode::from(key).to_string())
    }
    pub fn send_unicode(&mut self, c: char) {
        self.fmt(LogFmtT::Unicode, c.to_string())
    }
    pub fn click_btn(&mut self, btn: Btn) {
        self.fmt(LogFmtT::MouseDown, btn.to_string())
    }
    pub fn release_btn(&mut self, btn: Btn) {
        self.fmt(LogFmtT::MouseUp, btn.to_string())
    }
    pub fn set_mouse(&mut self, x: u16, y: u16) {
        self.fmt(LogFmtT::MouseMove, format!("@{x},{y}"))
    }
    pub fn scroll(&mut self, dir: MWheelDirection, dist: u16) {
        self.fmt(LogFmtT::MouseMove, format!("{dir}{dist}"))
    }
    pub fn move_mouse(&mut self, dir: MoveDirection, dist: u16) {
        self.fmt(LogFmtT::MouseMove, format!("{dir}{dist}"))
    }
    pub fn write_code(&mut self, code: u32, value: KeyValue) {
        self.fmt(LogFmtT::Code, format!("{code};{value:?}"))
    }

    pub fn end(&self, in_path: &PathBuf, appendix: Option<String>) {
        let pad = self.combo.len().saturating_sub(3);
        let table_out = formatdoc!(
            "🕐Δms│{}
          In───┼{:─<pad$}
           k↑  │{}
           k↓  │{}
           k⟳  │{}
          Σin  │{}
          Out──┼{:─<pad$}
           k↑  │{}
           k↓  │{}
           🖰↑  │{}
           🖰↓  │{}
           🖰   │{}
           🔣  │{}
           code│{}
           raw↑│{}
           raw↓│{}
          Σout │{}
          ",
            self.time,
            "",
            self.in_key_up,
            self.in_key_down,
            self.in_key_rep,
            self.in_combo,
            "",
            self.key_up,
            self.key_down,
            self.mouse_up,
            self.mouse_down,
            self.mouse_move,
            self.unicode,
            self.code,
            self.raw_up,
            self.raw_down,
            self.combo
        );
        eprintln!("{table_out}");
        if let Some(appendix_s) = appendix {
            let out_path = append_file_name(in_path, appendix_s);
            let out_path_s = out_path.display();
            let mut out_file = match File::create(&out_path) {
                Err(e) => panic!("✗ Couldn't create {out_path_s}: {e}"),
                Ok(out_file) => out_file,
            };
            match out_file.write_all(table_out.as_bytes()) {
                Err(e) => panic!("✗ Couldn't write to {out_path_s}: {e}"),
                Ok(_) => eprintln!("Saved output → {out_path_s}"),
            }
        }
    }
}

use super::*;

use crate::kanata::CalculatedMouseMove;
use kanata_parser::custom_action::*;

use std::io;

use kanata_keyberon::key_code::KeyCode;
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
use std::fmt;

pub struct Outputs {
    pub events: Vec<String>,
    ticks: u64,
}

impl Outputs {
    fn new() -> Self {
        Self {
            events: vec![],
            ticks: 0,
        }
    }

    fn push(&mut self, event: impl AsRef<str>) {
        if self.ticks > 0 {
            self.events.push(format!("t:{}ms", self.ticks));
        }
        self.events.push(event.as_ref().to_string());
        self.ticks = 0;
    }
}

/// Handle for writing keys to the OS.
pub struct KbdOut {
    pub log: LogFmt,
    pub outputs: Outputs,
    simulation: Option<SimulationResult>,
}

impl KbdOut {
    fn new_actual() -> Result<Self, io::Error> {
        Ok(Self {
            log: LogFmt::new(),
            outputs: Outputs::new(),
            simulation: None,
        })
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    pub fn new() -> Result<Self, io::Error> {
        Self::new_actual()
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub fn new(
        _s: &Option<String>,
        _tp: bool,
        _name: &str,
        _bustype: evdev::BusType,
    ) -> Result<Self, io::Error> {
        Self::new_actual()
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub fn write_raw(&mut self, event: InputEvent) -> Result<(), io::Error> {
        self.log.write_raw(event);
        self.outputs.push(format!("out-raw:{event:?}"));
        Ok(())
    }
    pub fn write(&mut self, event: InputEvent) -> Result<(), io::Error> {
        self.outputs.push(format!("out:{event}"));
        Ok(())
    }
    pub fn output_ready(&self) -> bool {
        true
    }
    pub fn wait_until_ready(&self, _timeout: Option<std::time::Duration>) -> bool {
        true
    }
    pub fn write_key(&mut self, key: OsCode, value: KeyValue) -> Result<(), io::Error> {
        if self.simulation.is_some() {
            let action = match value {
                KeyValue::Press => Some(SimKeyAction::Press),
                KeyValue::Release => Some(SimKeyAction::Release),
                KeyValue::Repeat => Some(SimKeyAction::Repeat),
                KeyValue::Tap | KeyValue::WakeUp => None,
            };
            if let Some(action) = action {
                self.record_sim_event(|t| SimEvent::Output {
                    t,
                    action,
                    key: Self::canonical_key_name(KeyCode::from(key)),
                });
            }
        }
        let key_ev = KeyEvent::new(key, value);
        let event = {
            #[cfg(target_os = "macos")]
            {
                key_ev.try_into().unwrap()
            }
            #[cfg(not(target_os = "macos"))]
            {
                key_ev.into()
            }
        };
        self.write(event)
    }
    pub fn write_code(&mut self, code: u32, value: KeyValue) -> Result<(), io::Error> {
        self.log.write_code(code, value);
        self.outputs.push(format!("out-code:{code};{value:?}"));
        Ok(())
    }
    pub fn press_key(&mut self, key: OsCode) -> Result<(), io::Error> {
        self.log.press_key(key);
        self.write_key(key, KeyValue::Press)
    }
    pub fn release_key(&mut self, key: OsCode) -> Result<(), io::Error> {
        self.log.release_key(key);
        self.write_key(key, KeyValue::Release)
    }
    pub fn release_tracked_output_keys(&mut self, _reason: &str) {}
    pub fn send_unicode(&mut self, c: char) -> Result<(), io::Error> {
        self.log.send_unicode(c);
        self.record_sim_event(|t| SimEvent::Unicode {
            t,
            character: c.to_string(),
        });
        self.outputs.push(format!("outU:{c}"));
        Ok(())
    }
    pub fn click_btn(&mut self, btn: Btn) -> Result<(), io::Error> {
        self.log.click_btn(btn);
        self.record_sim_event(|t| SimEvent::Mouse {
            t,
            action: SimMouseAction::Click,
            data: format!("{btn:?}"),
        });
        self.outputs.push(format!("out🖰:↓{btn:?}"));
        Ok(())
    }
    pub fn release_btn(&mut self, btn: Btn) -> Result<(), io::Error> {
        self.log.release_btn(btn);
        self.record_sim_event(|t| SimEvent::Mouse {
            t,
            action: SimMouseAction::Release,
            data: format!("{btn:?}"),
        });
        self.outputs.push(format!("out🖰:↑{btn:?}"));
        Ok(())
    }
    pub fn scroll(&mut self, direction: MWheelDirection, distance: u16) -> Result<(), io::Error> {
        self.log.scroll(direction, distance);
        self.record_sim_event(|t| SimEvent::Mouse {
            t,
            action: SimMouseAction::Scroll,
            data: format!("{direction:?},{distance}"),
        });
        self.outputs
            .push(format!("scroll:{direction:?},{distance:?}"));
        Ok(())
    }
    pub fn move_mouse(&mut self, mv: CalculatedMouseMove) -> Result<(), io::Error> {
        let (direction, distance) = (mv.direction, mv.distance);
        self.log.move_mouse(direction, distance);
        self.record_sim_event(|t| SimEvent::Mouse {
            t,
            action: SimMouseAction::Move,
            data: format!("{direction:?},{distance}"),
        });
        self.outputs
            .push(format!("out🖰:move {direction:?},{distance:?}"));
        Ok(())
    }
    pub fn move_mouse_many(&mut self, moves: &[CalculatedMouseMove]) -> Result<(), io::Error> {
        for mv in moves {
            let (direction, distance) = (&mv.direction, &mv.distance);
            self.log.move_mouse(*direction, *distance);
            self.record_sim_event(|t| SimEvent::Mouse {
                t,
                action: SimMouseAction::Move,
                data: format!("{direction:?},{distance}"),
            });
            self.outputs
                .push(format!("out🖰:move {direction:?},{distance:?}"));
        }
        Ok(())
    }
    pub fn set_mouse(&mut self, x: u16, y: u16) -> Result<(), io::Error> {
        self.log.set_mouse(x, y);
        self.record_sim_event(|t| SimEvent::Mouse {
            t,
            action: SimMouseAction::Move,
            data: format!("@{x},{y}"),
        });
        log::info!("out🖰:@{x},{y}");
        Ok(())
    }
    pub fn tick(&mut self) {
        self.outputs.ticks += 1;
        self.log.ticks += 1;
        if let Some(simulation) = &mut self.simulation {
            simulation.duration_ms += 1;
        }
    }

    fn canonical_key_name(kc: KeyCode) -> String {
        match kc {
            KeyCode::Kb1 => "1".into(),
            KeyCode::Kb2 => "2".into(),
            KeyCode::Kb3 => "3".into(),
            KeyCode::Kb4 => "4".into(),
            KeyCode::Kb5 => "5".into(),
            KeyCode::Kb6 => "6".into(),
            KeyCode::Kb7 => "7".into(),
            KeyCode::Kb8 => "8".into(),
            KeyCode::Kb9 => "9".into(),
            KeyCode::Kb0 => "0".into(),
            KeyCode::A => "a".into(),
            KeyCode::B => "b".into(),
            KeyCode::C => "c".into(),
            KeyCode::D => "d".into(),
            KeyCode::E => "e".into(),
            KeyCode::F => "f".into(),
            KeyCode::G => "g".into(),
            KeyCode::H => "h".into(),
            KeyCode::I => "i".into(),
            KeyCode::J => "j".into(),
            KeyCode::K => "k".into(),
            KeyCode::L => "l".into(),
            KeyCode::M => "m".into(),
            KeyCode::N => "n".into(),
            KeyCode::O => "o".into(),
            KeyCode::P => "p".into(),
            KeyCode::Q => "q".into(),
            KeyCode::R => "r".into(),
            KeyCode::S => "s".into(),
            KeyCode::T => "t".into(),
            KeyCode::U => "u".into(),
            KeyCode::V => "v".into(),
            KeyCode::W => "w".into(),
            KeyCode::X => "x".into(),
            KeyCode::Y => "y".into(),
            KeyCode::Z => "z".into(),
            KeyCode::Minus => "min".into(),
            KeyCode::Equal => "eql".into(),
            KeyCode::Grave => "grv".into(),
            KeyCode::LBracket => "lbrc".into(),
            KeyCode::RBracket => "rbrc".into(),
            KeyCode::Bslash => "bksl".into(),
            KeyCode::NonUsBslash => "nubs".into(),
            KeyCode::NonUsHash => "nuhs".into(),
            KeyCode::SColon => "scln".into(),
            KeyCode::Quote => "apos".into(),
            KeyCode::Comma => "comm".into(),
            KeyCode::Dot => "dot".into(),
            KeyCode::Slash => "slash".into(),
            KeyCode::BSpace => "bspc".into(),
            KeyCode::Tab => "tab".into(),
            KeyCode::Enter => "ret".into(),
            KeyCode::Escape => "esc".into(),
            KeyCode::Space => "spc".into(),
            KeyCode::CapsLock => "caps".into(),
            KeyCode::Insert => "ins".into(),
            KeyCode::Delete => "del".into(),
            KeyCode::Home => "home".into(),
            KeyCode::End => "end".into(),
            KeyCode::PgUp => "pgup".into(),
            KeyCode::PgDown => "pgdn".into(),
            KeyCode::Up => "up".into(),
            KeyCode::Down => "down".into(),
            KeyCode::Left => "left".into(),
            KeyCode::Right => "right".into(),
            KeyCode::LCtrl => "lctl".into(),
            KeyCode::RCtrl => "rctl".into(),
            KeyCode::LShift => "lsft".into(),
            KeyCode::RShift => "rsft".into(),
            KeyCode::LAlt => "lalt".into(),
            KeyCode::RAlt => "ralt".into(),
            KeyCode::LGui => "lmet".into(),
            KeyCode::RGui => "rmet".into(),
            KeyCode::F1 => "f1".into(),
            KeyCode::F2 => "f2".into(),
            KeyCode::F3 => "f3".into(),
            KeyCode::F4 => "f4".into(),
            KeyCode::F5 => "f5".into(),
            KeyCode::F6 => "f6".into(),
            KeyCode::F7 => "f7".into(),
            KeyCode::F8 => "f8".into(),
            KeyCode::F9 => "f9".into(),
            KeyCode::F10 => "f10".into(),
            KeyCode::F11 => "f11".into(),
            KeyCode::F12 => "f12".into(),
            KeyCode::KpSlash => "kp/".into(),
            KeyCode::KpAsterisk => "kp*".into(),
            KeyCode::KpMinus => "kp-".into(),
            KeyCode::KpPlus => "kp+".into(),
            KeyCode::KpEnter => "kprt".into(),
            KeyCode::Kp0 => "kp0".into(),
            KeyCode::Kp1 => "kp1".into(),
            KeyCode::Kp2 => "kp2".into(),
            KeyCode::Kp3 => "kp3".into(),
            KeyCode::Kp4 => "kp4".into(),
            KeyCode::Kp5 => "kp5".into(),
            KeyCode::Kp6 => "kp6".into(),
            KeyCode::Kp7 => "kp7".into(),
            KeyCode::Kp8 => "kp8".into(),
            KeyCode::Kp9 => "kp9".into(),
            KeyCode::KpDot => "kp.".into(),
            KeyCode::KpEqual => "NumpadEqual".into(),
            _ => format!("{:?}", kc).to_lowercase(),
        }
    }

    fn record_sim_event(&mut self, make_event: impl FnOnce(u64) -> SimEvent) {
        if let Some(simulation) = &mut self.simulation {
            simulation.events.push(make_event(simulation.duration_ms));
        }
    }

    pub fn record_input(&mut self, key: OsCode, action: SimKeyAction) {
        self.record_sim_event(|t| SimEvent::Input {
            t,
            action,
            key: Self::canonical_key_name(KeyCode::from(key)),
        });
    }

    pub fn record_layer_change(&mut self, to: &str) {
        if let Some(simulation) = &mut self.simulation
            && simulation.final_layer.as_deref() != Some(to)
            && let Some(from) = simulation.final_layer.replace(to.to_owned())
        {
            simulation.events.push(SimEvent::Layer {
                t: simulation.duration_ms,
                from,
                to: to.to_owned(),
            });
        }
    }

    pub fn start_simulation_recording(&mut self, initial_layer: &str) {
        self.simulation = Some(SimulationResult {
            events: Vec::new(),
            final_layer: Some(initial_layer.to_owned()),
            duration_ms: 0,
        });
    }

    pub fn take_simulation_result(&mut self) -> Option<SimulationResult> {
        self.simulation.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_key_names_are_ascii_and_kanata_style() {
        assert_eq!(KbdOut::canonical_key_name(KeyCode::CapsLock), "caps");
        assert_eq!(KbdOut::canonical_key_name(KeyCode::Escape), "esc");
        assert_eq!(KbdOut::canonical_key_name(KeyCode::Left), "left");
        assert_eq!(KbdOut::canonical_key_name(KeyCode::LCtrl), "lctl");
        assert_eq!(KbdOut::canonical_key_name(KeyCode::LGui), "lmet");
        assert_eq!(KbdOut::canonical_key_name(KeyCode::Minus), "min");
        assert_eq!(KbdOut::canonical_key_name(KeyCode::Equal), "eql");
        assert_eq!(KbdOut::canonical_key_name(KeyCode::Enter), "ret");
        assert_eq!(KbdOut::canonical_key_name(KeyCode::Space), "spc");
        assert!(
            KbdOut::canonical_key_name(KeyCode::CapsLock)
                .chars()
                .all(|c| c.is_ascii())
        );
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
#[derive(Debug, Clone, Copy)]
pub struct InputEvent {
    pub code: u32,
    /// Key was released
    pub up: bool,
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
impl fmt::Display for InputEvent {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let direction = if self.up { "↑" } else { "↓" };
        let key_name = KeyCode::from(OsCode::from(self.code));
        write!(f, "{direction}{key_name:?}")
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
impl InputEvent {
    pub fn from_oscode(code: OsCode, val: KeyValue) -> Self {
        Self {
            code: code.into(),
            up: val.into(),
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
impl TryFrom<InputEvent> for KeyEvent {
    type Error = ();
    fn try_from(item: InputEvent) -> Result<Self, Self::Error> {
        Ok(Self::new(
            OsCode::from_u16(item.code as u16).ok_or(())?,
            match item.up {
                true => KeyValue::Release,
                false => KeyValue::Press,
            },
        ))
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
impl From<KeyEvent> for InputEvent {
    fn from(item: KeyEvent) -> Self {
        Self {
            code: item.code.into(),
            up: item.value.into(),
        }
    }
}

#[cfg(all(target_os = "windows", feature = "interception_driver"))]
impl From<KeyEvent> for InputEvent {
    fn from(_item: KeyEvent) -> Self {
        unimplemented!()
    }
}
