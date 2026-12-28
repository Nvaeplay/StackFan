//! Gesture and launcher settings, shared by the UI and the input-hook thread,
//! saved in `%LOCALAPPDATA%\StackFan\settings.txt` as `key = value` lines.
//! Missing keys keep their defaults, so older files still load.

use std::sync::Mutex;

use crate::log;
use crate::rim::Contour;
use crate::zoom::{DEFAULT_ZOOM, ZOOM_RANGE};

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
    /// How much bigger than the restored grow a launcher preview grows when
    /// the cursor rests on it (`launcher.zoom`, see `zoom`). Windows can be
    /// set apart from it one by one while the launcher is open.
    pub zoom: f32,
    /// The glass contour around launcher previews (`launcher.contour`).
    pub contour: Contour,
    /// Tiling by dragging a window onto another's edge (`tiling.enabled`).
    pub tiling: bool,
    /// Gap between docked windows, px (`tiling.gap`).
    pub tiling_gap: i32,
    /// Windows make way while a drag is paused over them, before the release
    /// (`tiling.live`); off, only the highlight shows.
    pub tiling_live: bool,
    /// Which press may start the desktop swipe (`desktop-swipe.order`).
    pub swipe_order: SwipeOrder,
}

/// Which button goes down first for the desktop swipe. Only that button's
/// presses are held back to wait for the other, so the other always reaches
/// its app at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwipeOrder {
    /// Right, then left: left presses are never held, so clicks and drags
    /// with the left button start at once. The default.
    RightFirst,
    /// Either button first, as before: every left and right press waits up
    /// to `chord::CHORD_MS` for the other, which a left drag feels as
    /// resistance at its start. Only in settings.txt.
    Either,
}

impl SwipeOrder {
    pub const ALL: [SwipeOrder; 2] = [SwipeOrder::RightFirst, SwipeOrder::Either];

    fn id(self) -> &'static str {
        match self {
            SwipeOrder::RightFirst => "right-first",
            SwipeOrder::Either => "either",
        }
    }

    /// Whether a press of the left (or else right) button may wait for the other.
    pub fn holds(self, left: bool) -> bool {
        !left || self == SwipeOrder::Either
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
    /// Left and right pressed together, then a swipe: sideways switches
    /// virtual desktops, up opens the tiling overview, down closes the
    /// focused window (see chord.rs). The id stays `desktop-swipe`.
    DesktopSwipe,
}

impl Builtin {
    pub const ALL: [Builtin; 4] = [Builtin::OpenLoop, Builtin::CloseShake, Builtin::ToggleLoops, Builtin::DesktopSwipe];

    pub fn label(self) -> &'static str {
        match self {
            Builtin::OpenLoop => "Open the fan",
            Builtin::CloseShake => "Close",
            Builtin::ToggleLoops => "Fan gesture on/off",
            Builtin::DesktopSwipe => "Two-button swipe",
        }
    }

    pub fn how(self) -> &'static str {
        match self {
            Builtin::OpenLoop => "Two quick clockwise loops in a row over a window",
            Builtin::CloseShake => "Shake left-right while the fan or launcher is open",
            Builtin::ToggleLoops => "Three counter-clockwise loops in a row",
            Builtin::DesktopSwipe => "Hold right, press left, swipe: \u{2190}\u{2192} desktops, \u{2191} overview, \u{2193} close",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Builtin::OpenLoop => "open-loop",
            Builtin::CloseShake => "close-shake",
            Builtin::ToggleLoops => "toggle-loops",
            Builtin::DesktopSwipe => "desktop-swipe",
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
pub const GAP_RANGE: (i32, i32) = (0, 40);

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
            zoom: DEFAULT_ZOOM,
            contour: Contour::Slim,
            tiling: true,
            tiling_gap: 6,
            tiling_live: true,
            swipe_order: SwipeOrder::RightFirst,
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
        "# Two-button swipe (sideways desktops, up overview, down close): right-first\n\
         # holds only right presses; either holds left ones too.\n\
         desktop-swipe.order = {}\n",
        s.swipe_order.id()
    ));
    out.push_str(&format!(
        "# Launcher: how much bigger than before a rested-on preview grows ({:.2}-{:.2});\n\
         # the glass around previews: slim or lens. Tray menu > Launcher.\n\
         launcher.zoom = {:.2}\nlauncher.contour = {}\n",
        ZOOM_RANGE.0,
        ZOOM_RANGE.1,
        s.zoom,
        s.contour.id()
    ));
    out.push_str(&format!(
        "# Tiling: builds without the `tiling` feature ignore these.
         tiling.enabled = {}
tiling.gap = {}
tiling.live = {}
",
        s.tiling, s.tiling_gap, s.tiling_live
    ));
    out
}

fn parse(text: &str) -> Settings {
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
            "tiling.enabled" => s.tiling = v != "false",
            "tiling.gap" => s.tiling_gap = v.parse().unwrap_or(s.tiling_gap).clamp(GAP_RANGE.0, GAP_RANGE.1),
            "tiling.live" => s.tiling_live = v != "false",
            "desktop-swipe.order" => {
                s.swipe_order = SwipeOrder::ALL.into_iter().find(|o| o.id() == v).unwrap_or(s.swipe_order)
            }
            "launcher.contour" => s.contour = Contour::ALL.into_iter().find(|c| c.id() == v).unwrap_or(s.contour),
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
            builtin: [true, false, true, false],
            zoom: 2.0,
            contour: Contour::Lens,
            tiling: false,
            tiling_gap: 12,
            tiling_live: false,
            swipe_order: SwipeOrder::Either,
        };
        assert_eq!(parse(&format(&s)), s);
    }

    /// Files from before the order existed, with the swipe saved on (its old
    /// default), keep it on but hold only right presses: left drags start at
    /// once. The saved line is read and written back as it was.
    #[test]
    fn a_saved_swipe_keeps_left_presses_instant() {
        let s = parse("builtin.desktop-swipe = true\nbuiltin.open-loop = false\n");
        assert!(s.builtin_on(Builtin::DesktopSwipe));
        assert_eq!(s.swipe_order, SwipeOrder::RightFirst);
        assert!(!s.swipe_order.holds(true) && s.swipe_order.holds(false));
        let text = format(&s);
        assert!(text.contains("builtin.desktop-swipe = true") && text.contains("builtin.open-loop = false"), "{text}");
        assert_eq!(parse(&text), s);
        assert!(parse("desktop-swipe.order = either\n").swipe_order.holds(true));
        assert_eq!(parse("desktop-swipe.order = sideways\n").swipe_order, SwipeOrder::RightFirst);
    }

    #[test]
    fn built_in_gestures_default_to_on() {
        let s = parse("gesture.hud = true
");
        assert!(Builtin::ALL.into_iter().all(|b| s.builtin_on(b)));
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        let s = parse("gesture.tolerance = 9\ngesture.pause_ms = 1\nlauncher.zoom = 9\n");
        assert_eq!((s.tolerance, s.pause_ms, s.zoom), (TOLERANCE_RANGE.1, PAUSE_RANGE.0, ZOOM_RANGE.1));
    }

    #[test]
    fn older_files_get_the_launcher_defaults() {
        let old = parse("gesture.trigger = middle\ngesture.hud = false\nbuiltin.open-loop = true\n");
        assert_eq!((old.zoom, old.contour), (DEFAULT_ZOOM, Contour::Slim));
        let text = format(&Settings::default());
        assert!(text.contains("launcher.zoom = 1.50") && text.contains("launcher.contour = slim"), "{text}");
        assert_eq!(parse("launcher.contour = nonsense\n").contour, Contour::Slim);
    }
}
