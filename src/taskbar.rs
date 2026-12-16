//! What's on the taskbar: pinned apps in taskbar order, then running apps that
//! aren't pinned, each with its open windows.
//!
//! Pinned desktop apps are shortcuts in the "User Pinned\TaskBar" folder;
//! pinned Store apps exist only as app IDs. Their order is the order they
//! appear in the taskbar's `Favorites` registry blob, which holds the
//! shortcuts' file names and the Store apps' IDs as UTF-16 text.

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, HWND};
use windows_sys::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};

use crate::win::{self, wide};
use crate::{shell, stack};

const PINNED_DIR: &str = r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar";
const TASKBAND_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Taskband";

pub enum Launch {
    /// A shortcut or program to open.
    Path(String),
    /// A Store app, by its app ID.
    Aumid(String),
}

impl Launch {
    pub fn parsing_name(&self) -> String {
        match self {
            Launch::Path(p) => p.clone(),
            Launch::Aumid(a) => apps_folder(a),
        }
    }
}

pub struct App {
    pub name: String,
    pub launch: Option<Launch>,
    /// Shell parsing name of the icon to show.
    pub icon_source: Option<String>,
    pub pinned: bool,
    /// Open windows, most recently used first.
    pub windows: Vec<HWND>,
    /// Identity used to match windows: program path (lowercase) and app ID.
    exe: Option<String>,
    aumid: Option<String>,
}

impl App {
    /// The program's file name without extension ("brave"), for labels.
    pub fn program(&self) -> Option<String> {
        let exe = self.exe.as_deref()?;
        let name = file_name(exe);
        Some(name.rsplit_once('.').map_or(name, |(stem, _)| stem).to_string())
    }

    /// The app's ID (AppUserModelID), when it has one.
    pub fn app_id(&self) -> Option<&str> {
        self.aumid.as_deref()
    }
}

fn apps_folder(aumid: &str) -> String {
    format!("shell:AppsFolder\\{aumid}")
}

/// Pinned apps in taskbar order, then running apps that aren't pinned.
pub fn apps() -> Vec<App> {
    let mut apps = pinned();
    let pinned_count = apps.len();
    for w in running() {
        let matches = |a: &App| {
            (w.aumid.is_some() && a.aumid == w.aumid) || (w.aumid.is_none() && w.exe.is_some() && a.exe == w.exe)
        };
        let pin = apps[..pinned_count].iter().position(|a| matches(a)).or_else(|| {
            // Some apps run from a versioned folder next to the one their
            // shortcut points at (app-1.2.3\claude.exe): match by file name,
            // as long as only one pin has it.
            let name = file_name(w.exe.as_deref()?);
            let mut same = (0..pinned_count).filter(|&i| apps[i].exe.as_deref().is_some_and(|e| file_name(e) == name));
            same.next().filter(|_| same.next().is_none() && w.aumid.is_none())
        });
        if let Some(i) = pin {
            apps[i].windows.push(w.hwnd);
            continue;
        }
        // Not pinned: group windows of the same app, like the taskbar does.
        let grouped = (w.aumid.is_some() || w.exe.is_some())
            .then(|| apps[pinned_count..].iter_mut().find(|a| matches(a)))
            .flatten();
        if let Some(app) = grouped {
            app.windows.push(w.hwnd);
            continue;
        }
        let launch = match (&w.aumid, &w.exe) {
            (Some(a), _) => Some(Launch::Aumid(a.clone())),
            (None, Some(e)) => Some(Launch::Path(e.clone())),
            _ => None,
        };
        apps.push(App {
            name: w.title,
            icon_source: launch.as_ref().map(Launch::parsing_name),
            launch,
            pinned: false,
            windows: vec![w.hwnd],
            exe: w.exe,
            aumid: w.aumid,
        });
    }
    apps
}

/// Just the pinned apps, for warming the icon cache.
pub fn pinned() -> Vec<App> {
    let blob = favorites_blob();
    let mut found: Vec<(usize, App)> = Vec::new();
    let dir = std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join(PINNED_DIR));
    for entry in dir.and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten() {
        let path = entry.path();
        if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().into_owned();
        // Shortcuts that aren't in the blob are left over from apps no longer pinned.
        let pos = match find_utf16(&blob, &file_name) {
            Some(p) => p,
            None if blob.is_empty() => usize::MAX,
            None => continue,
        };
        let path_str = path.to_string_lossy().into_owned();
        let exe = std::fs::read(&path)
            .ok()
            .and_then(|b| lnk_target(&b).or_else(|| lnk_exe_mention(&b)))
            .map(|t| t.to_lowercase());
        found.push((
            pos,
            App {
                name: path.file_stem().map_or(file_name.clone(), |s| s.to_string_lossy().into_owned()),
                icon_source: Some(path_str.clone()),
                launch: Some(Launch::Path(path_str)),
                pinned: true,
                windows: Vec::new(),
                exe,
                aumid: None,
            },
        ));
    }
    for (pos, aumid) in blob_aumids(&blob) {
        let source = apps_folder(&aumid);
        let name = shell::display_name(&source).unwrap_or_else(|| aumid.split('_').next().unwrap_or(&aumid).to_string());
        found.push((
            pos,
            App {
                name,
                icon_source: Some(source),
                launch: Some(Launch::Aumid(aumid.clone())),
                pinned: true,
                windows: Vec::new(),
                exe: None,
                aumid: Some(aumid),
            },
        ));
    }
    found.sort_by_key(|(pos, _)| *pos);
    found.into_iter().map(|(_, app)| app).collect()
}

fn favorites_blob() -> Vec<u8> {
    unsafe {
        let (key, value) = (wide(TASKBAND_KEY), wide("Favorites"));
        let mut size = 0u32;
        let read = |buf: *mut c_void, size: &mut u32| {
            RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr(), RRF_RT_REG_BINARY, null_mut(), buf, size)
        };
        if read(null_mut(), &mut size) != 0 || size == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u8; size as usize];
        if read(buf.as_mut_ptr() as *mut c_void, &mut size) != 0 {
            return Vec::new();
        }
        buf.truncate(size as usize);
        buf
    }
}

/// Byte offset of `s` as UTF-16LE text in `blob`, at any alignment.
fn find_utf16(blob: &[u8], s: &str) -> Option<usize> {
    let pat: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
    if pat.is_empty() || blob.len() < pat.len() {
        return None;
    }
    blob.windows(pat.len()).position(|w| w == pat.as_slice())
}

/// Store app IDs (`Name_publisherhash!App`) in the blob, with the byte offset
/// of each one's first appearance.
fn blob_aumids(blob: &[u8]) -> Vec<(usize, String)> {
    let mut out: Vec<(usize, String)> = Vec::new();
    for align in 0..2 {
        let units: Vec<u16> = blob[align.min(blob.len())..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let is = |u: u16, extra: &[u8]| u < 128 && ((u as u8).is_ascii_alphanumeric() || extra.contains(&(u as u8)));
        for (i, &u) in units.iter().enumerate() {
            if u != b'!' as u16 {
                continue;
            }
            let start = (0..i).rev().take_while(|&j| is(units[j], b"._-")).last().unwrap_or(i);
            let end = (i + 1..units.len()).take_while(|&j| is(units[j], b"._")).last().map_or(i + 1, |j| j + 1);
            let text = String::from_utf16_lossy(&units[start..end]).trim_matches(['.', '_', '-']).to_string();
            let Some((family, app)) = text.split_once('!') else { continue };
            let publisher = family.rsplit_once('_').map(|(_, p)| p);
            let valid = publisher.is_some_and(|p| p.len() == 13 && p.bytes().all(|b| b.is_ascii_alphanumeric()))
                && !app.is_empty();
            let pos = align + 2 * start;
            if valid {
                match out.iter_mut().find(|(_, a)| *a == text) {
                    Some(e) => e.0 = e.0.min(pos),
                    None => out.push((pos, text)),
                }
            }
        }
    }
    out
}

/// The local target path of a shell link (.lnk), from its LinkInfo block.
/// Shortcuts that only carry a shell ID list return None.
fn lnk_target(b: &[u8]) -> Option<String> {
    let u16_at = |o: usize| b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]) as usize);
    let u32_at = |o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize);
    if u32_at(0)? != 0x4C {
        return None;
    }
    let flags = u32_at(0x14)?;
    let mut offset = 0x4C;
    if flags & 0x1 != 0 {
        offset += 2 + u16_at(offset)?; // LinkTargetIDList
    }
    if flags & 0x2 == 0 {
        return None; // no LinkInfo
    }
    let info = offset;
    let header = u32_at(info + 4)?;
    if u32_at(info + 8)? & 0x1 == 0 {
        return None; // no local base path
    }
    // The path is a base (often just a volume or folder) plus a suffix, each
    // stored as ANSI and, in newer links, also as UTF-16.
    let ansi = |field: usize| -> Option<String> {
        let start = info + u32_at(info + field)?;
        let bytes: Vec<u8> = b.get(start..)?.iter().copied().take_while(|&c| c != 0).collect();
        Some(String::from_utf8_lossy(&bytes).into_owned())
    };
    let unicode = |field: usize| -> Option<String> {
        let start = info + u32_at(info + field)?;
        let units: Vec<u16> =
            b.get(start..)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
        Some(String::from_utf16_lossy(&units))
    };
    let (base, suffix) = if header >= 0x24 { (unicode(28)?, unicode(32)?) } else { (ansi(16)?, ansi(24)?) };
    let path = base + &suffix;
    (!path.is_empty()).then_some(path)
}

/// For links without a stored path (File Explorer's pin is one), the first
/// program path the link mentions anywhere, usually its icon location, with
/// `%VARIABLES%` expanded.
fn lnk_exe_mention(b: &[u8]) -> Option<String> {
    for align in 0..2 {
        let units: Vec<u16> = b.get(align..)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let text: String = units.iter().map(|&u| char::from_u32(u as u32).filter(|c| !c.is_control()).unwrap_or('\0')).collect();
        for run in text.split('\0') {
            if let Some(end) = run.to_lowercase().find(".exe") {
                return Some(expand_env(&run[..end + 4]));
            }
        }
    }
    None
}

fn expand_env(path: &str) -> String {
    let mut parts = path.split('%');
    let mut out = parts.next().unwrap_or("").to_string();
    let mut in_var = true;
    for part in parts {
        match (in_var, std::env::var(part)) {
            (true, Ok(v)) => out.push_str(&v),
            (true, Err(_)) => {
                out.push('%');
                out.push_str(part);
            }
            (false, _) => out.push_str(part),
        }
        in_var = !in_var;
    }
    out
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

struct Running {
    hwnd: HWND,
    title: String,
    exe: Option<String>,
    aumid: Option<String>,
}

/// Taskbar windows, most recently used first.
fn running() -> Vec<Running> {
    stack::windows_in_z_order()
        .into_iter()
        .filter(|&h| stack::is_app_window(h))
        .map(|hwnd| {
            // Store apps live in a frame window owned by ApplicationFrameHost;
            // the app's own process owns the frame's CoreWindow child.
            let pid = if win::class_name(hwnd) == "ApplicationFrameWindow" {
                let core = unsafe { FindWindowExW(hwnd, null_mut(), wide("Windows.UI.Core.CoreWindow").as_ptr(), null()) };
                (!core.is_null()).then(|| window_pid(core))
            } else {
                Some(window_pid(hwnd))
            };
            let (exe, aumid) = pid.map_or((None, None), process_identity);
            Running { hwnd, title: win::title(hwnd), exe: exe.map(|e| e.to_lowercase()), aumid }
        })
        .collect()
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    pid
}

/// A process's program path and, for packaged apps, its app ID.
fn process_identity(pid: u32) -> (Option<String>, Option<String>) {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return (None, None);
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let exe = (QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) != 0)
            .then(|| String::from_utf16_lossy(&buf[..len as usize]));
        let mut len = buf.len() as u32;
        let aumid = (GetApplicationUserModelId(process, &mut len, buf.as_mut_ptr()) == 0)
            .then(|| String::from_utf16_lossy(&buf[..len.saturating_sub(1) as usize]));
        CloseHandle(process);
        (exe, aumid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(s: &str, pad: usize) -> Vec<u8> {
        let mut v = vec![0xAAu8; pad];
        v.extend(s.encode_utf16().flat_map(u16::to_le_bytes));
        v
    }

    #[test]
    fn finds_names_at_odd_offsets() {
        let blob = utf16("xx Anki.lnk yy", 3);
        assert_eq!(find_utf16(&blob, "Anki.lnk"), Some(3 + 6));
    }

    #[test]
    fn finds_store_app_ids_once_in_order() {
        // Entries are separated by NULs; the second one sits at an odd offset.
        let mut blob = utf16("\0Microsoft.WindowsNotepad_8wekyb3d8bbwe!App\0", 0);
        blob.extend(utf16("\0OpenAI.Codex_2p2nqsd0c76g0!App\0", 1));
        blob.extend(utf16("\0Microsoft.WindowsNotepad_8wekyb3d8bbwe!App\0", 0));
        let ids: Vec<String> = blob_aumids(&blob).into_iter().map(|(_, a)| a).collect();
        assert_eq!(ids, ["Microsoft.WindowsNotepad_8wekyb3d8bbwe!App", "OpenAI.Codex_2p2nqsd0c76g0!App"]);
    }

    /// A minimal link: header, no ID list, and a LinkInfo whose local path is
    /// split into a base and a suffix.
    #[test]
    fn joins_link_base_path_and_suffix() {
        let mut b = vec![0u8; 0x4C];
        b[0] = 0x4C;
        b[0x14] = 0x2; // HasLinkInfo
        let header = 0x1Cusize;
        let base: &[u8] = b"C:\\Users\\\0";
        let suffix: &[u8] = b"me\\app.exe\0";
        let mut info = vec![0u8; header];
        info[4] = header as u8;
        info[8] = 1; // VolumeIDAndLocalBasePath
        info[16] = header as u8;
        info[24] = (header + base.len()) as u8;
        info.extend_from_slice(base);
        info.extend_from_slice(suffix);
        info[0] = info.len() as u8;
        b.extend(info);
        assert_eq!(lnk_target(&b).as_deref(), Some("C:\\Users\\me\\app.exe"));
    }

    #[test]
    fn ignores_text_that_is_not_an_app_id() {
        assert!(blob_aumids(&utf16("Hello! World_short!x", 0)).is_empty());
    }
}
