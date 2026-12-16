//! Recorded gestures: what they do, saving and loading them, and the copy the
//! input-hook thread matches strokes against.
//!
//! They live in `%LOCALAPPDATA%\StackFan\gestures.txt`, a small text file:
//!
//! ```text
//! [gesture]
//! action = keys 39 9
//! sample = 412.5 | -0.512,0.031 -0.498,-0.020 ...
//! ```

use std::mem::size_of;
use std::sync::{Arc, Mutex};

use windows_sys::Win32::System::Shutdown::LockWorkStation;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyNameTextW, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput, VK_A, VK_BROWSER_BACK, VK_BROWSER_FORWARD, VK_C, VK_CONTROL, VK_D,
    VK_DELETE, VK_DOWN, VK_E, VK_END, VK_ESCAPE, VK_F4, VK_F5, VK_HOME, VK_I, VK_INSERT, VK_LEFT, VK_LWIN,
    VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MENU, VK_N, VK_NEXT, VK_OEM_PERIOD, VK_PRIOR,
    VK_R, VK_RIGHT, VK_RWIN, VK_S, VK_SHIFT, VK_T, VK_TAB, VK_UP, VK_V, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
    VK_W, VK_Y, VK_Z,
};

use crate::recognizer::Sample;
use crate::{launcher, log, sticky};

pub const MOD_CTRL: u8 = 1;
pub const MOD_ALT: u8 = 2;
pub const MOD_SHIFT: u8 = 4;
pub const MOD_WIN: u8 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// A key with modifiers (MOD_* bits). Most presets are these.
    Keys {
        vk: u16,
        mods: u8,
    },
    StickyNote,
    QuickNote,
    Launcher,
    /// Fans out the windows under the cursor, like the clockwise loops.
    OpenFan,
    ToggleFan,
    /// Win+L can't be sent as keys, so locking calls LockWorkStation.
    Lock,
    /// Two windows trade places and sizes (see swap.rs).
    SwapWindows,
    /// Splits the window under the cursor with a file manager (see workspace.rs).
    SplitWithFileManager,
}

pub struct Preset {
    pub group: &'static str,
    pub label: &'static str,
    pub action: Action,
}

const fn keys(vk: u16, mods: u8) -> Action {
    Action::Keys { vk, mods }
}

const CW: u8 = MOD_CTRL | MOD_WIN;
const SW: u8 = MOD_SHIFT | MOD_WIN;
const CS: u8 = MOD_CTRL | MOD_SHIFT;

/// Ready-made actions offered when recording, by group.
pub const PRESETS: &[Preset] = &[
    Preset { group: "Desktops", label: "Next desktop", action: keys(VK_RIGHT, CW) },
    Preset { group: "Desktops", label: "Previous desktop", action: keys(VK_LEFT, CW) },
    Preset { group: "Desktops", label: "New desktop", action: keys(VK_D, CW) },
    Preset { group: "Desktops", label: "Close desktop", action: keys(VK_F4, CW) },
    Preset { group: "Desktops", label: "Task View", action: keys(VK_TAB, MOD_WIN) },
    Preset { group: "Windows", label: "Snap left", action: keys(VK_LEFT, MOD_WIN) },
    Preset { group: "Windows", label: "Snap right", action: keys(VK_RIGHT, MOD_WIN) },
    Preset { group: "Windows", label: "Maximize", action: keys(VK_UP, MOD_WIN) },
    Preset { group: "Windows", label: "Minimize", action: keys(VK_DOWN, MOD_WIN) },
    Preset { group: "Windows", label: "Close window", action: keys(VK_F4, MOD_ALT) },
    Preset { group: "Windows", label: "Move to left monitor", action: keys(VK_LEFT, SW) },
    Preset { group: "Windows", label: "Move to right monitor", action: keys(VK_RIGHT, SW) },
    Preset { group: "Windows", label: "Show desktop", action: keys(VK_D, MOD_WIN) },
    Preset { group: "Windows", label: "Switch to last app", action: keys(VK_TAB, MOD_ALT) },
    Preset { group: "Windows", label: "Swap two windows", action: Action::SwapWindows },
    Preset { group: "Windows", label: "Split with file manager", action: Action::SplitWithFileManager },
    Preset { group: "System", label: "Start menu", action: keys(VK_LWIN, 0) },
    Preset { group: "System", label: "Search", action: keys(VK_S, MOD_WIN) },
    Preset { group: "System", label: "Settings", action: keys(VK_I, MOD_WIN) },
    Preset { group: "System", label: "File Explorer", action: keys(VK_E, MOD_WIN) },
    Preset { group: "System", label: "Run", action: keys(VK_R, MOD_WIN) },
    Preset { group: "System", label: "Clipboard history", action: keys(VK_V, MOD_WIN) },
    Preset { group: "System", label: "Emoji", action: keys(VK_OEM_PERIOD, MOD_WIN) },
    Preset { group: "System", label: "Screenshot", action: keys(VK_S, SW) },
    Preset { group: "System", label: "Notifications", action: keys(VK_N, MOD_WIN) },
    Preset { group: "System", label: "Quick settings", action: keys(VK_A, MOD_WIN) },
    Preset { group: "System", label: "Task Manager", action: keys(VK_ESCAPE, CS) },
    Preset { group: "System", label: "Lock", action: Action::Lock },
    Preset { group: "Media", label: "Play / pause", action: keys(VK_MEDIA_PLAY_PAUSE, 0) },
    Preset { group: "Media", label: "Next track", action: keys(VK_MEDIA_NEXT_TRACK, 0) },
    Preset { group: "Media", label: "Previous track", action: keys(VK_MEDIA_PREV_TRACK, 0) },
    Preset { group: "Media", label: "Volume up", action: keys(VK_VOLUME_UP, 0) },
    Preset { group: "Media", label: "Volume down", action: keys(VK_VOLUME_DOWN, 0) },
    Preset { group: "Media", label: "Mute", action: keys(VK_VOLUME_MUTE, 0) },
    Preset { group: "Browse & edit", label: "Back", action: keys(VK_BROWSER_BACK, 0) },
    Preset { group: "Browse & edit", label: "Forward", action: keys(VK_BROWSER_FORWARD, 0) },
    Preset { group: "Browse & edit", label: "Refresh", action: keys(VK_F5, 0) },
    Preset { group: "Browse & edit", label: "New tab", action: keys(VK_T, MOD_CTRL) },
    Preset { group: "Browse & edit", label: "Close tab", action: keys(VK_W, MOD_CTRL) },
    Preset { group: "Browse & edit", label: "Reopen closed tab", action: keys(VK_T, CS) },
    Preset { group: "Browse & edit", label: "Undo", action: keys(VK_Z, MOD_CTRL) },
    Preset { group: "Browse & edit", label: "Redo", action: keys(VK_Y, MOD_CTRL) },
    Preset { group: "Browse & edit", label: "Copy", action: keys(VK_C, MOD_CTRL) },
    Preset { group: "Browse & edit", label: "Paste", action: keys(VK_V, MOD_CTRL) },
    Preset { group: "StackFan", label: "Quick note", action: Action::QuickNote },
    Preset { group: "StackFan", label: "Windows Sticky Note", action: Action::StickyNote },
    Preset { group: "StackFan", label: "Open the launcher", action: Action::Launcher },
    Preset { group: "StackFan", label: "Open the fan", action: Action::OpenFan },
    Preset { group: "StackFan", label: "Fan gesture on/off", action: Action::ToggleFan },
];

impl Action {
    /// The preset's name, or the key combination.
    pub fn label(&self) -> String {
        match PRESETS.iter().find(|p| p.action == *self) {
            Some(p) => p.label.to_string(),
            None => match *self {
                Action::Keys { vk, mods } => combo_name(vk, mods),
                _ => format!("{self:?}"),
            },
        }
    }

    fn id(&self) -> String {
        match self {
            Action::Keys { vk, mods } => format!("keys {vk} {mods}"),
            Action::StickyNote => "sticky-note".into(),
            Action::QuickNote => "quick-note".into(),
            Action::Launcher => "launcher".into(),
            Action::OpenFan => "open-fan".into(),
            Action::ToggleFan => "toggle-fan".into(),
            Action::Lock => "lock".into(),
            Action::SwapWindows => "swap-windows".into(),
            Action::SplitWithFileManager => "split-file-manager".into(),
        }
    }

    fn parse(s: &str) -> Option<Action> {
        let s = s.trim();
        if let Some(rest) = s.strip_prefix("keys ") {
            let mut it = rest.split_whitespace();
            return Some(Action::Keys { vk: it.next()?.parse().ok()?, mods: it.next()?.parse().ok()? });
        }
        [
            Action::StickyNote,
            Action::QuickNote,
            Action::Launcher,
            Action::OpenFan,
            Action::ToggleFan,
            Action::Lock,
            Action::SwapWindows,
            Action::SplitWithFileManager,
        ]
        .into_iter()
            .find(|a| a.id() == s)
    }

    /// Does it. Called on the UI thread; the gesture was drawn from screen
    /// point `from` to (x, y).
    pub fn run(&self, control: windows_sys::Win32::Foundation::HWND, from: (i32, i32), x: i32, y: i32) {
        match *self {
            Action::Keys { vk, mods } => send_combo(vk, mods),
            Action::StickyNote => sticky::new_note(),
            Action::QuickNote => crate::quicknote::open(),
            Action::Launcher => launcher::open_at(x, y),
            Action::OpenFan => crate::fan::open_at(x, y),
            Action::ToggleFan => crate::toggle_fan_gesture(control, x, y),
            Action::Lock => {
                unsafe { LockWorkStation() };
            }
            Action::SwapWindows => crate::swap::swap(from, (x, y)),
            Action::SplitWithFileManager => crate::workspace::split_at(from),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Gesture {
    pub action: Action,
    pub samples: Vec<Sample>,
    /// Switched off gestures are kept but never match.
    pub enabled: bool,
    /// Scales this gesture's match distance: above 1 matches more loosely.
    pub sensitivity: f32,
}

pub const SENSITIVITY_RANGE: (f32, f32) = (0.5, 1.8);

impl Gesture {
    pub fn new(action: Action, samples: Vec<Sample>) -> Gesture {
        Gesture { action, samples, enabled: true, sensitivity: 1.0 }
    }
}

/// Turns a match distance into a 0-100 score (100 is a perfect copy).
pub fn score(distance: f32) -> f32 {
    ((1.0 - distance / 0.5) * 100.0).clamp(0.0, 100.0)
}

/// The score a gesture needs, given the global tolerance and its sensitivity.
pub fn required_score(tolerance: f32, sensitivity: f32) -> f32 {
    score(crate::recognizer::MATCH_DISTANCE * tolerance * sensitivity)
}

/// How one gesture compares with a drawn path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candidate {
    pub index: usize,
    pub distance: f32,
    /// The largest distance that still matches, after tolerance and sensitivity.
    pub threshold: f32,
}

impl Candidate {
    pub fn matched(&self) -> bool {
        self.distance <= self.threshold
    }

    pub fn score(&self) -> f32 {
        score(self.distance)
    }

    /// The score needed to match.
    pub fn required(&self) -> f32 {
        score(self.threshold)
    }
}

/// Every enabled gesture of about the right size, best first (by how far
/// inside its own threshold the path lands).
pub fn rank(path: &[(f32, f32)], gestures: &[Gesture], tolerance: f32) -> Vec<Candidate> {
    let Some(stroke) = Sample::from_path(path) else { return Vec::new() };
    let mut out: Vec<Candidate> = gestures
        .iter()
        .enumerate()
        .filter(|(_, g)| g.enabled)
        .filter_map(|(i, g)| {
            let (_, distance) = crate::recognizer::nearest(&stroke, std::iter::once(g.samples.as_slice()))?;
            let threshold = crate::recognizer::MATCH_DISTANCE * tolerance * g.sensitivity;
            Some(Candidate { index: i, distance, threshold })
        })
        .collect();
    out.sort_by(|a, b| (a.distance / a.threshold).total_cmp(&(b.distance / b.threshold)));
    out
}

/// The gestures the hook thread matches against. Replaced whole on change.
static ACTIVE: Mutex<Option<Arc<Vec<Gesture>>>> = Mutex::new(None);

/// The current gestures (cheap to call from the hook thread).
pub fn active() -> Arc<Vec<Gesture>> {
    ACTIVE.lock().ok().and_then(|g| g.clone()).unwrap_or_default()
}

fn set_active(gestures: Vec<Gesture>) {
    if let Ok(mut g) = ACTIVE.lock() {
        *g = Some(Arc::new(gestures));
    }
}

pub fn path() -> std::path::PathBuf {
    crate::log::data_dir().join("gestures.txt")
}

/// Loads the saved gestures. Call once at startup.
pub fn load() {
    let gestures = std::fs::read_to_string(path()).map(|s| parse(&s)).unwrap_or_default();
    log!("{} recorded gesture(s) loaded", gestures.len());
    set_active(gestures);
}

/// Adds a gesture and saves.
pub fn add(gesture: Gesture) {
    log!("gesture recorded: {}", gesture.action.label());
    let mut all = (*active()).clone();
    all.push(gesture);
    save(all);
}

/// Removes gesture `index` and saves.
pub fn remove(index: usize) {
    let mut all = (*active()).clone();
    if index < all.len() {
        let g = all.remove(index);
        log!("gesture removed: {}", g.action.label());
        save(all);
    }
}

/// Changes gesture `index` with `f` and saves.
pub fn update(index: usize, f: impl FnOnce(&mut Gesture)) {
    let mut all = (*active()).clone();
    if let Some(g) = all.get_mut(index) {
        f(g);
        save(all);
    }
}

fn save(all: Vec<Gesture>) {
    if let Err(e) = std::fs::write(path(), format(&all)) {
        log!("could not save gestures: {e}");
    }
    set_active(all);
}

fn format(all: &[Gesture]) -> String {
    let mut out = String::from("# StackFan recorded gestures. Manage them in the tray menu > Gesture Studio.\n");
    for g in all {
        out.push_str(&format!(
            "\n[gesture]\n# {}\naction = {}\nenabled = {}\nsensitivity = {:.2}\n",
            g.action.label(),
            g.action.id(),
            g.enabled,
            g.sensitivity
        ));
        for s in &g.samples {
            let pts: Vec<String> = s.points.iter().map(|(x, y)| format!("{x:.4},{y:.4}")).collect();
            out.push_str(&format!("sample = {:.1} | {}\n", s.size, pts.join(" ")));
        }
    }
    out
}

fn parse(text: &str) -> Vec<Gesture> {
    let mut all: Vec<Gesture> = Vec::new();
    let mut current: Option<Gesture> = None;
    let flush = |current: &mut Option<Gesture>, all: &mut Vec<Gesture>| {
        if let Some(g) = current.take()
            && !g.samples.is_empty()
            && g.action != (Action::Keys { vk: 0, mods: 0 })
        {
            all.push(g);
        }
    };
    for line in text.lines().map(str::trim) {
        if line == "[gesture]" {
            flush(&mut current, &mut all);
            // A placeholder action until the `action` line; dropped if it never comes.
            current = Some(Gesture::new(Action::Keys { vk: 0, mods: 0 }, Vec::new()));
            continue;
        }
        let Some(g) = current.as_mut() else { continue };
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            "action" => g.action = Action::parse(v).unwrap_or(Action::Keys { vk: 0, mods: 0 }),
            "enabled" => g.enabled = v != "false",
            "sensitivity" => {
                g.sensitivity = v.parse().unwrap_or(1.0f32).clamp(SENSITIVITY_RANGE.0, SENSITIVITY_RANGE.1)
            }
            "sample" => {
                let Some((size, pts)) = v.split_once('|') else { continue };
                let points: Vec<(f32, f32)> = pts
                    .split_whitespace()
                    .filter_map(|p| p.split_once(',').and_then(|(x, y)| Some((x.parse().ok()?, y.parse().ok()?))))
                    .collect();
                if let Ok(size) = size.trim().parse()
                    && points.len() == crate::recognizer::POINTS
                {
                    g.samples.push(Sample { points, size });
                }
            }
            _ => {}
        }
    }
    flush(&mut current, &mut all);
    all
}

fn is_extended(vk: u16) -> bool {
    [VK_LEFT, VK_RIGHT, VK_UP, VK_DOWN, VK_HOME, VK_END, VK_PRIOR, VK_NEXT, VK_INSERT, VK_DELETE, VK_LWIN, VK_RWIN]
        .contains(&vk)
        || (VK_BROWSER_BACK..=VK_MEDIA_PLAY_PAUSE).contains(&vk)
}

fn key_input(vk: u16, up: bool) -> INPUT {
    let mut flags = if up { KEYEVENTF_KEYUP } else { 0 };
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn modifier_keys(mods: u8) -> Vec<u16> {
    [(MOD_CTRL, VK_CONTROL), (MOD_ALT, VK_MENU), (MOD_SHIFT, VK_SHIFT), (MOD_WIN, VK_LWIN)]
        .into_iter()
        .filter(|&(bit, _)| mods & bit != 0)
        .map(|(_, vk)| vk)
        .collect()
}

/// Presses a key combination.
pub fn send_combo(vk: u16, mods: u8) {
    let held = modifier_keys(mods);
    let mut inputs: Vec<INPUT> = held.iter().map(|&m| key_input(m, false)).collect();
    inputs.push(key_input(vk, false));
    inputs.push(key_input(vk, true));
    inputs.extend(held.iter().rev().map(|&m| key_input(m, true)));
    let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        log!("gesture: keys were blocked (an elevated window may have focus)");
    }
}

/// "Ctrl+Win+Right", from the keyboard layout's own key names.
pub fn combo_name(vk: u16, mods: u8) -> String {
    let mut parts: Vec<String> = [(MOD_CTRL, "Ctrl"), (MOD_ALT, "Alt"), (MOD_SHIFT, "Shift"), (MOD_WIN, "Win")]
        .into_iter()
        .filter(|&(bit, _)| mods & bit != 0)
        .map(|(_, n)| n.to_string())
        .collect();
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) };
    let lparam = ((scan as i32) << 16) | if is_extended(vk) { 1 << 24 } else { 0 };
    let mut buf = [0u16; 64];
    let n = unsafe { GetKeyNameTextW(lparam, buf.as_mut_ptr(), buf.len() as i32) };
    parts.push(if n > 0 { String::from_utf16_lossy(&buf[..n as usize]) } else { format!("Key {vk:#04x}") });
    parts.join("+")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_gestures_read_back_the_same() {
        let pts: Vec<(f32, f32)> = (0..crate::recognizer::POINTS).map(|i| (i as f32 / 100.0, -0.25)).collect();
        let all = vec![
            Gesture { enabled: false, sensitivity: 1.4, ..Gesture::new(Action::StickyNote, vec![Sample { points: pts.clone(), size: 412.5 }]) },
            Gesture::new(Action::Keys { vk: 0x41, mods: MOD_CTRL | MOD_SHIFT }, vec![Sample { points: pts, size: 90.0 }]),
        ];
        assert_eq!(parse(&format(&all)), all);
    }

    #[test]
    fn presets_have_their_own_names() {
        assert_eq!(Action::Keys { vk: VK_RIGHT, mods: MOD_CTRL | MOD_WIN }.label(), "Next desktop");
        assert_eq!(Action::Lock.label(), "Lock");
    }

    #[test]
    fn every_preset_action_reads_back() {
        for p in PRESETS {
            assert_eq!(Action::parse(&p.action.id()), Some(p.action), "{}", p.label);
        }
    }

    #[test]
    fn broken_entries_are_skipped() {
        assert!(parse("[gesture]\naction = nonsense\nsample = 1 | 0,0\n").is_empty());
    }
}
