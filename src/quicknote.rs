//! Quick Note: a small note window that opens on the current virtual desktop
//! (unlike Windows Sticky Notes, which always opens wherever it lives) and
//! sends the note where you keep notes.
//!
//! - Obsidian: written straight into the open vault's inbox folder as a
//!   Markdown file. Obsidian picks it up; nothing switches desktops.
//! - Copy: to the clipboard, for pasting anywhere.
//! - iCloud Notes / Google Keep: copied, and the web app opened to paste into.
//! - Just save: only the local copy.
//!
//! Every note is also saved to `%LOCALAPPDATA%\StackFan\notes` as Markdown.
//! Ctrl+Enter sends to Obsidian (or just saves without a vault); Esc closes and
//! keeps the draft for next time.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DT_CENTER, DT_END_ELLIPSIS,
    DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect,
    GetMonitorInfoW, GetStockObject, HBRUSH, HDC, HFONT, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, NULL_PEN, PAINTSTRUCT, RoundRect, SRCCOPY, SelectObject, SetBkColor, SetBkMode, SetTextColor,
    TRANSPARENT,
};
use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_A, VK_CONTROL, VK_ESCAPE, VK_RETURN};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass, ShellExecuteW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, ES_AUTOVSCROLL, ES_MULTILINE, ES_WANTRETURN, GetCursorPos, GetWindowTextLengthW,
    GetWindowTextW, HTCAPTION, HTCLIENT, IDC_HAND, LoadCursorW, SW_HIDE, SW_SHOW, SW_SHOWNORMAL, SendMessageW,
    SetCursor, SetForegroundWindow, SetWindowTextW, ShowWindow, WM_CHAR, WM_CTLCOLOREDIT, WM_KEYDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT, WM_SETCURSOR, WM_SETFONT, WS_CHILD, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP, WS_VISIBLE, WS_VSCROLL,
};

use crate::corner::{key, send_keys};
use crate::geom::Rect;
use crate::win::{self, rgb, wide};
use crate::{fan, log, osd};

// Layout at 96 DPI.
const W: f32 = 480.0;
const H: f32 = 330.0;
const TITLE_H: f32 = 44.0;
const BUTTONS_H: f32 = 34.0;
const PAD: f32 = 14.0;

const BG: COLORREF = rgb(28, 30, 36);
const EDIT_BG: COLORREF = rgb(20, 22, 27);
const BUTTON: COLORREF = rgb(44, 48, 58);
const BUTTON_HOT: COLORREF = rgb(64, 70, 84);
const TEXT: COLORREF = rgb(236, 238, 242);
const TEXT_DIM: COLORREF = rgb(140, 146, 158);

// Not in the windows-sys modules this crate enables.
const CF_UNICODETEXT: u32 = 13;
const EM_SETSEL: u32 = 0x00B1;

const ICLOUD_NOTES: &str = "https://www.icloud.com/notes";
const GOOGLE_KEEP: &str = "https://keep.google.com/";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Target {
    Obsidian,
    Copy,
    ICloud,
    Keep,
    Local,
    Close,
}

struct Note {
    hwnd: HWND,
    edit: HWND,
    scale: f32,
    title: HFONT,
    body: HFONT,
    small: HFONT,
    edit_brush: HBRUSH,
    accent: COLORREF,
    /// The vault's inbox folder, if Obsidian has a vault.
    obsidian: Option<PathBuf>,
    buttons: Vec<(Target, Rect)>,
    hovered: Option<Target>,
}

thread_local! {
    static HINST: Cell<HINSTANCE> = const { Cell::new(null_mut()) };
    static NOTE: RefCell<Option<Note>> = const { RefCell::new(None) };
    /// Text left when the window was closed without saving.
    static DRAFT: RefCell<String> = const { RefCell::new(String::new()) };
}

pub fn init(hinst: HINSTANCE) {
    HINST.set(hinst);
    win::register_class(hinst, "StackFanQuickNote", Some(note_proc), null_mut());
}

/// Opens the note near the cursor, on the current desktop, ready to type.
pub fn open() {
    if NOTE.with_borrow(|n| n.is_some()) {
        focus();
        return;
    }
    let hinst = HINST.get();
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(monitor, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let scale = dx as f32 / 96.0;
        let px = |v: f32| (v * scale).round() as i32;
        let work = Rect::from(mi.rcWork);
        let (w, h) = (px(W), px(H));
        // Up and to the left of the cursor (it's usually in the bottom-right
        // corner), kept on the screen.
        let left = (pt.x - w + px(24.0)).clamp(work.left + px(8.0), work.right - w - px(8.0));
        let top = (pt.y - h + px(24.0)).clamp(work.top + px(8.0), work.bottom - h - px(8.0));

        let class = wide("StackFanQuickNote");
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class.as_ptr(),
            wide("Quick note").as_ptr(),
            WS_POPUP,
            left,
            top,
            w,
            h,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        let round = DWMWCP_ROUND;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &round as *const _ as *const c_void,
            size_of::<i32>() as u32,
        );
        let edit = CreateWindowExW(
            0,
            wide("EDIT").as_ptr(),
            null(),
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32,
            px(PAD),
            px(TITLE_H),
            w - px(PAD) * 2,
            h - px(TITLE_H) - px(BUTTONS_H) - px(PAD) * 2,
            hwnd,
            null_mut(),
            hinst,
            null(),
        );
        SetWindowSubclass(edit, Some(edit_proc), 1, 0);
        let body = win::ui_font(15.0 * scale);
        SendMessageW(edit, WM_SETFONT, body as WPARAM, 1);
        let draft = DRAFT.with_borrow(|d| d.clone());
        if !draft.is_empty() {
            SetWindowTextW(edit, wide(&draft).as_ptr());
            SendMessageW(edit, EM_SETSEL, draft.encode_utf16().count(), draft.encode_utf16().count() as LPARAM);
        }

        let obsidian = obsidian_inbox();
        let mut note = Note {
            hwnd,
            edit,
            scale,
            title: win::ui_font(15.0 * scale),
            body,
            small: win::ui_font(12.0 * scale),
            edit_brush: CreateSolidBrush(EDIT_BG),
            accent: fan::accent_color(),
            obsidian,
            buttons: Vec::new(),
            hovered: None,
        };
        note.layout_buttons(w, h);
        NOTE.with_borrow_mut(|n| *n = Some(note));
        ShowWindow(hwnd, SW_SHOW);
    }
    focus();
    log!("quick note: opened");
}

/// Brings the note forward with the caret in the text. Opened from a hot
/// corner or gesture, this process didn't get the last input, so it makes
/// itself the source of the latest input first.
fn focus() {
    let Some((hwnd, edit)) = NOTE.with_borrow(|n| n.as_ref().map(|n| (n.hwnd, n.edit))) else { return };
    send_keys(&[key(0xE8, false), key(0xE8, true)]);
    unsafe {
        SetForegroundWindow(hwnd);
        SetFocus(edit);
    }
}

fn note_text() -> String {
    let Some(edit) = NOTE.with_borrow(|n| n.as_ref().map(|n| n.edit)) else { return String::new() };
    unsafe {
        let len = GetWindowTextLengthW(edit);
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..n.max(0) as usize]).replace("\r\n", "\n")
    }
}

/// Closes the window, keeping `draft` for next time.
fn close(draft: String) {
    DRAFT.with_borrow_mut(|d| *d = draft);
    if let Some(n) = NOTE.with_borrow_mut(|n| n.take()) {
        unsafe {
            ShowWindow(n.hwnd, SW_HIDE);
            windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(n.hwnd);
            for f in [n.title, n.body, n.small] {
                DeleteObject(f);
            }
            DeleteObject(n.edit_brush);
        }
    }
}

/// The default for Ctrl+Enter.
fn default_target() -> Target {
    if NOTE.with_borrow(|n| n.as_ref().is_some_and(|n| n.obsidian.is_some())) {
        Target::Obsidian
    } else {
        Target::Local
    }
}

fn send(target: Target) {
    let body = note_text();
    if target == Target::Close {
        close(body);
        return;
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        close(String::new());
        return;
    }
    let anchor = NOTE.with_borrow(|n| {
        n.as_ref().map(|n| {
            let mut r: RECT = unsafe { zeroed() };
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(n.hwnd, &mut r) };
            ((r.left + r.right) / 2, r.top)
        })
    });
    let obsidian = NOTE.with_borrow(|n| n.as_ref().and_then(|n| n.obsidian.clone()));
    let name = file_name(trimmed);
    let markdown = format!("{trimmed}\n");
    // Every note is kept locally, whatever else happens to it.
    let local = crate::log::data_dir().join("notes");
    let saved_locally = write_note(&local, &name, &markdown);

    let message = match target {
        Target::Obsidian => match obsidian.as_ref().map(|dir| write_note(dir, &name, &markdown)) {
            Some(Ok(path)) => {
                log!("quick note: saved to Obsidian ({})", path.display());
                "Saved to Obsidian".to_string()
            }
            Some(Err(e)) => format!("Couldn't save to Obsidian: {e}"),
            None => "No Obsidian vault found; saved locally".to_string(),
        },
        Target::Copy => copy(trimmed).map_or_else(|e| e, |_| "Copied".to_string()),
        Target::ICloud => {
            let copied = copy(trimmed);
            open_url(ICLOUD_NOTES);
            copied.map_or_else(|e| e, |_| "Copied; paste it into iCloud Notes".to_string())
        }
        Target::Keep => {
            let copied = copy(trimmed);
            open_url(GOOGLE_KEEP);
            copied.map_or_else(|e| e, |_| "Copied; paste it into Google Keep".to_string())
        }
        Target::Local | Target::Close => match &saved_locally {
            Ok(_) => "Saved".to_string(),
            Err(e) => format!("Couldn't save: {e}"),
        },
    };
    if let Err(e) = &saved_locally {
        log!("quick note: local copy failed: {e}");
    }
    close(String::new());
    if let Some((x, y)) = anchor {
        osd::show(&message, true, x, y);
    }
}

/// "2026-12-13 1630 First words of the note.md"
fn file_name(text: &str) -> String {
    let mut t = unsafe { zeroed() };
    unsafe { GetLocalTime(&mut t) };
    let first: String = text
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !r#"\/:*?"<>|#^[]"#.contains(*c) && !c.is_control())
        .take(48)
        .collect();
    let first = first.trim().trim_start_matches(['-', '.', ' ']);
    let stamp = format!("{:04}-{:02}-{:02} {:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute);
    if first.is_empty() { format!("{stamp} Quick note.md") } else { format!("{stamp} {first}.md") }
}

/// Writes the note into `dir`, adding " 2", " 3"... if the name is taken.
fn write_note(dir: &PathBuf, name: &str, text: &str) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let stem = name.trim_end_matches(".md");
    let mut path = dir.join(name);
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{stem} {n}.md"));
        n += 1;
    }
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(path)
}

/// The open (or most recently opened) Obsidian vault's inbox folder: an
/// existing folder named "inbox" in any case, else "Quick Notes".
fn obsidian_inbox() -> Option<PathBuf> {
    let config = std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("obsidian").join("obsidian.json"))?;
    let vault = vault_path(&std::fs::read_to_string(config).ok()?)?;
    let vault = PathBuf::from(vault);
    if !vault.is_dir() {
        return None;
    }
    let inbox = std::fs::read_dir(&vault)
        .ok()?
        .flatten()
        .find(|e| e.path().is_dir() && e.file_name().to_string_lossy().eq_ignore_ascii_case("inbox"))
        .map(|e| e.path());
    Some(inbox.unwrap_or_else(|| vault.join("Quick Notes")))
}

/// From obsidian.json: the vault marked open, else the one opened last.
fn vault_path(json: &str) -> Option<String> {
    let mut best: Option<(bool, u64, String)> = None;
    for entry in json.split("\"path\":").skip(1) {
        let rest = entry.trim_start().strip_prefix('"')?;
        let mut path = String::new();
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => path.push(chars.next()?),
                '"' => break,
                c => path.push(c),
            }
        }
        let tail: String = chars.collect();
        let fields = tail.split('}').next().unwrap_or("");
        let ts = fields
            .split("\"ts\":")
            .nth(1)
            .and_then(|v| v.trim().split(|c: char| !c.is_ascii_digit()).next()?.parse().ok())
            .unwrap_or(0);
        let open = fields.contains("\"open\":true") || fields.contains("\"open\": true");
        if best.as_ref().is_none_or(|(o, t, _)| (open, ts) > (*o, *t)) {
            best = Some((open, ts, path));
        }
    }
    best.map(|(_, _, p)| p)
}

fn copy(text: &str) -> Result<(), String> {
    let hwnd = NOTE.with_borrow(|n| n.as_ref().map(|n| n.hwnd)).unwrap_or(null_mut());
    let data: Vec<u16> = text.replace('\n', "\r\n").encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return Err("Couldn't open the clipboard".into());
        }
        EmptyClipboard();
        let mem = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2);
        let ok = !mem.is_null() && {
            let p = GlobalLock(mem) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
                GlobalUnlock(mem);
            }
            !p.is_null() && !SetClipboardData(CF_UNICODETEXT, mem as _).is_null()
        };
        CloseClipboard();
        if ok { Ok(()) } else { Err("Couldn't copy".into()) }
    }
}

fn open_url(url: &str) {
    unsafe {
        ShellExecuteW(null_mut(), wide("open").as_ptr(), wide(url).as_ptr(), null(), null(), SW_SHOWNORMAL);
    }
}

impl Note {
    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    fn layout_buttons(&mut self, w: i32, h: i32) {
        let mut targets = vec![];
        if self.obsidian.is_some() {
            targets.push((Target::Obsidian, "Obsidian"));
        }
        targets.extend([
            (Target::Copy, "Copy"),
            (Target::ICloud, "iCloud Notes"),
            (Target::Keep, "Google Keep"),
            (Target::Local, "Just save"),
        ]);
        let (pad, gap) = (self.px(PAD), self.px(6.0));
        let n = targets.len() as i32;
        let bw = (w - pad * 2 - gap * (n - 1)) / n;
        let top = h - pad - self.px(BUTTONS_H);
        self.buttons = targets
            .iter()
            .enumerate()
            .map(|(i, &(t, _))| {
                let x = pad + i as i32 * (bw + gap);
                (t, Rect { left: x, top, right: x + bw, bottom: top + self.px(BUTTONS_H) })
            })
            .collect();
        // The close button in the title bar.
        let s = self.px(28.0);
        self.buttons.push((
            Target::Close,
            Rect {
                left: w - pad - s + self.px(6.0),
                top: self.px(8.0),
                right: w - pad + self.px(6.0),
                bottom: self.px(8.0) + s,
            },
        ));
    }

    fn button_at(&self, x: i32, y: i32) -> Option<Target> {
        self.buttons.iter().find(|(_, r)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|(t, _)| *t)
    }

    unsafe fn paint(&self, hdc: HDC, w: i32, h: i32) {
        unsafe {
            fill(hdc, Rect { left: 0, top: 0, right: w, bottom: h }, BG);
            let pad = self.px(PAD);
            let title = Rect { left: pad, top: 0, right: w - pad - self.px(30.0), bottom: self.px(TITLE_H) };
            text(hdc, self.title, TEXT, "Quick note", Rect { right: title.left + self.px(110.0), ..title }, DT_LEFT);
            let hint = match default_target() {
                Target::Obsidian => "Ctrl+Enter: Obsidian inbox · Esc keeps the draft",
                _ => "Ctrl+Enter: save · Esc keeps the draft",
            };
            text(hdc, self.small, TEXT_DIM, hint, Rect { left: title.left + self.px(104.0), ..title }, DT_LEFT);
            // A frame around the text box.
            let edit = Rect {
                left: pad - self.px(4.0),
                top: self.px(TITLE_H) - self.px(4.0),
                right: w - pad + self.px(4.0),
                bottom: h - pad - self.px(BUTTONS_H) - pad + self.px(4.0),
            };
            round_fill(hdc, edit, self.px(8.0), EDIT_BG);
            for (t, r) in &self.buttons {
                let label = match t {
                    Target::Obsidian => "Obsidian",
                    Target::Copy => "Copy",
                    Target::ICloud => "iCloud Notes",
                    Target::Keep => "Google Keep",
                    Target::Local => "Just save",
                    Target::Close => "✕",
                };
                let hot = self.hovered == Some(*t);
                if *t == Target::Close {
                    if hot {
                        round_fill(hdc, *r, self.px(6.0), BUTTON_HOT);
                    }
                    text(hdc, self.body, if hot { TEXT } else { TEXT_DIM }, label, *r, DT_CENTER);
                    continue;
                }
                let primary = *t == default_target();
                let color = if hot {
                    BUTTON_HOT
                } else if primary {
                    self.accent
                } else {
                    BUTTON
                };
                round_fill(hdc, *r, self.px(6.0), color);
                text(hdc, self.small, TEXT, label, *r, DT_CENTER);
            }
        }
    }
}

unsafe fn fill(hdc: HDC, r: Rect, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(hdc, &r.to_win(), brush);
        DeleteObject(brush);
    }
}

unsafe fn round_fill(hdc: HDC, r: Rect, radius: i32, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        let old_brush = SelectObject(hdc, brush);
        let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
        RoundRect(hdc, r.left, r.top, r.right + 1, r.bottom + 1, radius, radius);
        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_brush);
        DeleteObject(brush);
    }
}

unsafe fn text(hdc: HDC, font: HFONT, color: COLORREF, s: &str, r: Rect, align: u32) {
    unsafe {
        let old = SelectObject(hdc, font);
        SetBkMode(hdc, TRANSPARENT as _);
        SetTextColor(hdc, color);
        let mut rc = r.to_win();
        DrawTextW(
            hdc,
            wide(s).as_ptr(),
            -1,
            &mut rc,
            align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        SelectObject(hdc, old);
    }
}

/// The text box: Ctrl+Enter sends, Esc closes, Ctrl+A selects all.
unsafe extern "system" fn edit_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
    match msg {
        WM_KEYDOWN if wparam as u16 == VK_RETURN && ctrl => {
            send(default_target());
            return 0;
        }
        WM_KEYDOWN if wparam as u16 == VK_ESCAPE => {
            send(Target::Close);
            return 0;
        }
        WM_KEYDOWN if wparam as u16 == VK_A && ctrl => {
            unsafe { SendMessageW(hwnd, EM_SETSEL, 0, -1) };
            return 0;
        }
        // The characters those keys would also type.
        WM_CHAR if matches!(wparam, 0x0A | 0x01 | 0x1B) => return 0,
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn note_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            unsafe {
                let mut ps: PAINTSTRUCT = zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc: RECT = zeroed();
                windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc);
                let (w, h) = (rc.right, rc.bottom);
                let mem = CreateCompatibleDC(hdc);
                let bmp = CreateCompatibleBitmap(hdc, w, h);
                let old = SelectObject(mem, bmp);
                NOTE.with(|n| {
                    if let Ok(n) = n.try_borrow()
                        && let Some(n) = n.as_ref()
                    {
                        n.paint(mem, w, h);
                    }
                });
                BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
                SelectObject(mem, old);
                DeleteObject(bmp);
                DeleteDC(mem);
                EndPaint(hwnd, &ps);
            }
            0
        }
        WM_CTLCOLOREDIT => {
            let brush = NOTE.with_borrow(|n| n.as_ref().map(|n| n.edit_brush));
            unsafe {
                SetTextColor(wparam as HDC, TEXT);
                SetBkColor(wparam as HDC, EDIT_BG);
            }
            brush.map_or(0, |b| b as LRESULT)
        }
        // Drag by the title bar.
        WM_NCHITTEST => {
            let hit = unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            if hit as u32 != HTCLIENT {
                return hit;
            }
            let (sx, sy) = win::point_from_lparam(lparam);
            let mut r: RECT = unsafe { zeroed() };
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut r) };
            let (x, y) = (sx - r.left, sy - r.top);
            let caption = NOTE.with_borrow(|n| {
                n.as_ref().is_some_and(|n| y < n.px(TITLE_H) - n.px(6.0) && n.button_at(x, y).is_none())
            });
            if caption { HTCAPTION as LRESULT } else { hit }
        }
        WM_MOUSEMOVE => {
            let (x, y) = win::point_from_lparam(lparam);
            let changed = NOTE.with_borrow_mut(|n| {
                let n = n.as_mut()?;
                let hit = n.button_at(x, y);
                (hit != n.hovered).then(|| n.hovered = hit)
            });
            if changed.is_some() {
                unsafe { InvalidateRect(hwnd, null(), 0) };
            }
            0
        }
        WM_SETCURSOR if (lparam & 0xFFFF) as u32 == HTCLIENT => {
            if NOTE.with_borrow(|n| n.as_ref().is_some_and(|n| n.hovered.is_some())) {
                unsafe { SetCursor(LoadCursorW(null_mut(), IDC_HAND)) };
                return 1;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_LBUTTONUP => {
            let (x, y) = win::point_from_lparam(lparam);
            if let Some(t) = NOTE.with_borrow(|n| n.as_ref().and_then(|n| n.button_at(x, y))) {
                send(t);
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_open_vault() {
        let json = r#"{"vaults":{"a":{"path":"C:\\Notes\\Old","ts":200},"b":{"path":"C:\\Users\\me\\Vault","ts":100,"open":true}}}"#;
        assert_eq!(vault_path(json).as_deref(), Some(r"C:\Users\me\Vault"));
    }

    #[test]
    fn without_an_open_vault_picks_the_latest() {
        let json = r#"{"vaults":{"a":{"path":"C:\\Old","ts":100},"b":{"path":"C:\\New","ts":300}}}"#;
        assert_eq!(vault_path(json).as_deref(), Some(r"C:\New"));
    }

    #[test]
    fn note_names_are_safe_file_names() {
        let n = file_name("Call: Bob / about <plans>?\nsecond line");
        assert!(n.ends_with(" Call Bob  about plans.md"), "{n}");
    }
}
