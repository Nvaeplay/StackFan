//! Gesture and launcher settings, shared by the UI and the input-hook thread,
//! saved in `%LOCALAPPDATA%\StackFan\settings.txt` as `key = value` lines.
//! Missing keys keep their defaults, so older files still load.

use std::sync::Mutex;

use crate::log;

/// The mouse button that starts a drawing in the recorder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Button4,
    Button5,
    Middle,
}

/// How the record button is used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Click it, draw, pause (or click again).
    Click,
    /// Hold it while drawing; letting go ends the drawing.
    Hold,
    /// Either.
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub trigger: Trigger,
    pub mode: Mode,
    /// Scales every gesture's match distance: below 1 is stricter, above looser.
    pub tolerance: f32,
    /// A clicked drawing in the recorder ends when the cursor rests this long.
    pub pause_ms: u32,
    /// A gesture can't fire again this soon.
    pub cooldown_ms: u32,
    /// Show the trail and match panel when a gesture runs or nearly matches.
    pub hud: bool,
    /// The built-in gestures, each on or off. Their actions are fixed.
    pub builtin: [bool; Builtin::ALL.len()],
    /// Launcher focus zoom strength (`launcher.zoom`): multiplies how far a
    /// rested-on window card grows (see `zoom.rs`). 1.00 is the readable
    /// default; below shrinks it. Tray menu > Launcher preview size.
    pub zoom: f32,
    /// How big photo and video previews grow (`launcher.media_zoom`).
    pub media_zoom: MediaZoom,
}

/// How big the launcher grows photo and video previews.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaZoom {
    /// A smaller zoom (about 1.6x), enough to see what it is.
    Glance,
    /// The same readable size as everything else, for when details matter.
    Readable,
}

impl MediaZoom {
    pub const ALL: [MediaZoom; 2] = [MediaZoom::Glance, MediaZoom::Readable];

    fn id(self) -> &'static str {
        match self {
            MediaZoom::Glance => "glance",
            MediaZoom::Readable => "readable",
        }
    }
}

/// The gestures StackFan always knows, apart from recorded ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Builtin {
    /// Two clockwise loops in a row open the fan.
    OpenLoop,
    /// A left-right shake closes the fan or the launcher.
    CloseShake,
    /// Three counter-clockwise loops turn the fan gesture on or off.
    ToggleLoops,
}

impl Builtin {
    pub const ALL: [Builtin; 3] = [Builtin::OpenLoop, Builtin::CloseShake, Builtin::ToggleLoops];

    pub fn label(self) -> &'static str {
        match self {
            Builtin::OpenLoop => "Open the fan",
            Builtin::CloseShake => "Close",
            Builtin::ToggleLoops => "Fan gesture on/off",
        }
    }

    pub fn how(self) -> &'static str {
        match self {
            Builtin::OpenLoop => "Two quick clockwise loops in a row over a window",
            Builtin::CloseShake => "Shake left-right while the fan or launcher is open",
            Builtin::ToggleLoops => "Three counter-clockwise loops in a row",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Builtin::OpenLoop => "open-loop",
            Builtin::CloseShake => "close-shake",
            Builtin::ToggleLoops => "toggle-loops",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

impl Settings {
    pub fn builtin_on(&self, b: Builtin) -> bool {
        self.builtin[b.index()]
    }
}

pub const TOLERANCE_RANGE: (f32, f32) = (0.6, 1.8);
pub const PAUSE_RANGE: (u32, u32) = (80, 500);
pub const COOLDOWN_RANGE: (u32, u32) = (0, 1500);
pub const ZOOM_RANGE: (f32, f32) = (0.5, 1.25);

impl Default for Settings {
    fn default() -> Self {
        Settings {
            trigger: Trigger::Button4,
            mode: Mode::Both,
            tolerance: 1.0,
            pause_ms: 160,
            cooldown_ms: 400,
            hud: true,
            builtin: [true; Builtin::ALL.len()],
            zoom: 1.0,
            media_zoom: MediaZoom::Glance,
        }
    }
}

impl Trigger {
    pub const ALL: [Trigger; 3] = [Trigger::Button4, Trigger::Button5, Trigger::Middle];

    pub fn label(self) -> &'static str {
        match self {
            Trigger::Button4 => "Button 4",
            Trigger::Button5 => "Button 5",
            Trigger::Middle => "Middle button",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Trigger::Button4 => "button4",
            Trigger::Button5 => "button5",
            Trigger::Middle => "middle",
        }
    }
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Click, Mode::Hold, Mode::Both];

    pub fn label(self) -> &'static str {
        match self {
            Mode::Click => "Click, then draw",
            Mode::Hold => "Hold while drawing",
            Mode::Both => "Either",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Mode::Click => "click",
            Mode::Hold => "hold",
            Mode::Both => "both",
        }
    }
}

static CURRENT: Mutex<Option<Settings>> = Mutex::new(None);

/// The current settings (cheap; callable from any thread).
pub fn get() -> Settings {
    CURRENT.lock().ok().and_then(|s| *s).unwrap_or_default()
}

/// Replaces the settings and saves them.
pub fn set(s: Settings) {
    if let Ok(mut c) = CURRENT.lock() {
        *c = Some(s);
    }
    if let Err(e) = std::fs::write(path(), format(&s)) {
        log!("could not save settings: {e}");
    }
}

/// Loads the saved settings. Call once at startup.
pub fn load() {
    let s = std::fs::read_to_string(path()).map(|t| parse(&t)).unwrap_or_default();
    if let Ok(mut c) = CURRENT.lock() {
        *c = Some(s);
    }
}

pub fn path() -> std::path::PathBuf {
    crate::log::data_dir().join("settings.txt")
}

fn format(s: &Settings) -> String {
    let mut out = format!(
        "# StackFan settings. Change them in the tray menu > Gesture Studio.\n\
         gesture.trigger = {}\ngesture.mode = {}\ngesture.tolerance = {:.2}\n\
         gesture.pause_ms = {}\ngesture.cooldown_ms = {}\ngesture.hud = {}\n",
        s.trigger.id(),
        s.mode.id(),
        s.tolerance,
        s.pause_ms,
        s.cooldown_ms,
        s.hud
    );
    for b in Builtin::ALL {
        out.push_str(&format!("builtin.{} = {}\n", b.id(), s.builtin_on(b)));
    }
    out.push_str(&format!(
        "# Launcher: how far a rested-on window grows ({:.2}-{:.2}, 1.00 = readable), and\n\
         # photos and video: glance (about 1.6x) or readable. Tray menu > Launcher preview size.\n\
         launcher.zoom = {:.2}\nlauncher.media_zoom = {}\n",
        ZOOM_RANGE.0,
        ZOOM_RANGE.1,
        s.zoom,
        s.media_zoom.id()
    ));
    out
}

pub(crate) fn parse(text: &str) -> Settings {
    let mut s = Settings::default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "gesture.trigger" => s.trigger = Trigger::ALL.into_iter().find(|t| t.id() == v).unwrap_or(s.trigger),
            "gesture.mode" => s.mode = Mode::ALL.into_iter().find(|m| m.id() == v).unwrap_or(s.mode),
            "gesture.tolerance" => {
                s.tolerance = v.parse().unwrap_or(s.tolerance).clamp(TOLERANCE_RANGE.0, TOLERANCE_RANGE.1)
            }
            "gesture.pause_ms" => s.pause_ms = v.parse().unwrap_or(s.pause_ms).clamp(PAUSE_RANGE.0, PAUSE_RANGE.1),
            "gesture.cooldown_ms" => {
                s.cooldown_ms = v.parse().unwrap_or(s.cooldown_ms).clamp(COOLDOWN_RANGE.0, COOLDOWN_RANGE.1)
            }
            "gesture.hud" => s.hud = v != "false",
            "launcher.zoom" => s.zoom = v.parse().unwrap_or(s.zoom).clamp(ZOOM_RANGE.0, ZOOM_RANGE.1),
            "launcher.media_zoom" => {
                s.media_zoom = MediaZoom::ALL.into_iter().find(|m| m.id() == v).unwrap_or(s.media_zoom)
            }
            _ => {
                if let Some(b) = k.strip_prefix("builtin.").and_then(|id| Builtin::ALL.into_iter().find(|b| b.id() == id)) {
                    s.builtin[b.index()] = v != "false";
                }
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_read_back_the_same() {
        let s = Settings {
            trigger: Trigger::Middle,
            mode: Mode::Hold,
            tolerance: 1.25,
            pause_ms: 220,
            cooldown_ms: 0,
            hud: false,
            builtin: [true, false, true],
            zoom: 0.75,
            media_zoom: MediaZoom::Readable,
        };
        assert_eq!(parse(&format(&s)), s);
    }

    #[test]
    fn built_in_gestures_default_to_on() {
        let s = parse("gesture.hud = true
");
        assert!(Builtin::ALL.into_iter().all(|b| s.builtin_on(b)));
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        let s = parse("gesture.tolerance = 9\ngesture.pause_ms = 1\nlauncher.zoom = 7\n");
        assert_eq!((s.tolerance, s.pause_ms, s.zoom), (TOLERANCE_RANGE.1, PAUSE_RANGE.0, ZOOM_RANGE.1));
    }

    #[test]
    fn older_files_get_the_default_zoom_and_new_files_show_it() {
        let old = parse("gesture.trigger = middle\ngesture.hud = false\nbuiltin.open-loop = true\n");
        assert_eq!((old.zoom, old.media_zoom), (1.0, MediaZoom::Glance));
        let text = format(&Settings::default());
        assert!(text.contains("launcher.zoom = 1.00") && text.contains("launcher.media_zoom = glance"), "{text}");
        assert_eq!(parse("launcher.media_zoom = nonsense\n").media_zoom, MediaZoom::Glance);
    }
}
