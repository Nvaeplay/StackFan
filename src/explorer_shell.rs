//! File-manager windows for the recursive split: which windows count as a
//! file browser and whose they are, which folder one shows, and opening a new,
//! independent window of a file manager and finding its top-level HWND.
//!
//! Managers (`Provider`) and what each one is verified against:
//! - File Explorer: documented shell interfaces. IShellWindows lists the open
//!   browsers; each one's IServiceProvider hands out its IShellBrowser
//!   (SID_STopLevelBrowser), whose active IShellView gives the folder through
//!   IFolderView/IPersistFolder2. Opens `%WINDIR%\explorer.exe <folder>`.
//! - Arke 0.13.2 (source tag v0.13.2, the version installed here): `arke.exe
//!   --new-window [folder]` (crates/app/src/cli.rs, instance.rs), and the
//!   integration API's `state` request over WM_COPYDATA for the folder of the
//!   source window and of the new one (docs/integration.md). Arke is single-instance: the new window belongs to
//!   the process already running.
//! - Files 4.4 (source tag v4.4; not installed here): `files-stable.exe
//!   -Directory <folder>` (Utils/CommandLine/CommandLineParser.cs). Program.cs
//!   hands every launch to a running Files as a tab unless the user turned that
//!   off, and has no flag to force a window, so Files is only opened when no
//!   Files window is open.
//! - Directory Opus (DOpusRT reference, docs.dopus.com; not installed here):
//!   `dopusrt.exe /open <folder>` "opens a new Lister showing the specified
//!   path". It needs a folder.
//! - Total Commander (command line parameters, ghisler.ch; not installed here):
//!   `/N` "opens in any case a new Total Commander window", `/L=<folder>` sets
//!   the left panel.
//!
//! Contract (shared with the launcher integration):
//! - `classify`, `provider_of` and `installed` are synchronous and need no COM;
//!   fine on the UI thread (`installed` reads the registry once, then caches).
//! - `folder_of` makes cross-process calls into the file manager; call it off
//!   the UI thread. `open_async` does all such work on its own worker thread.
//! - `open_async` posts `msg` to `notify` with wparam = request id and lparam =
//!   the new window's HWND for `Opened::Window`, 0 otherwise; `take_result`
//!   then gives the full outcome. Only `Opened::Window` is a window StackFan
//!   may move.
//! - Opens are serialized, so the before/after comparison of one open never
//!   sees another's window.
//!
//! Paths never go to the log, nothing here sends input to other windows, and
//! programs are started directly (CreateProcess), never through a shell.

// Until the launcher integration calls in.
#![allow(dead_code)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, transmute_copy, zeroed};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use windows_sys::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM, LRESULT, RPC_E_CHANGED_MODE, WPARAM};
use windows_sys::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows_sys::Win32::System::Variant::{VARIANT, VT_I4};
use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
use windows_sys::Win32::UI::Shell::{SHGetNameFromIDList, SIGDN_FILESYSPATH};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, EnumWindows, FindWindowExW, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GWL_STYLE,
    GetAncestor, GetWindow, GetWindowLongPtrW, GetWindowThreadProcessId, HWND_MESSAGE, IsWindow, IsWindowVisible,
    PostMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_COPYDATA, WS_CHILD, WS_EX_TOOLWINDOW,
};
use windows_sys::core::{GUID, HRESULT, PWSTR};

use crate::log;
use crate::win::{class_name, is_cloaked, register_class, wide};

const CLSID_SHELLWINDOWS: GUID = GUID::from_u128(0x9ba05972_f6a8_11cf_a442_00a0c90a8f39);
const IID_ISHELLWINDOWS: GUID = GUID::from_u128(0x85cb6900_4d95_11cf_960c_0080c7f4ee85);
const IID_ISERVICEPROVIDER: GUID = GUID::from_u128(0x6d5140c1_7436_11ce_8034_00aa006009fa);
const SID_STOPLEVELBROWSER: GUID = GUID::from_u128(0x4c96be40_915c_11cf_99d3_00aa004ae837);
const IID_ISHELLBROWSER: GUID = GUID::from_u128(0x000214e2_0000_0000_c000_000000000046);
const IID_IFOLDERVIEW: GUID = GUID::from_u128(0xcde725b0_ccc9_4519_917e_325d72fab4ce);
const IID_IPERSISTFOLDER2: GUID = GUID::from_u128(0x1ac3d9f0_175c_11d1_95be_00609797ea4f);

// Vtable slots (IUnknown takes 0-2, IDispatch 3-6).
const QUERY_INTERFACE: usize = 0;
const RELEASE: usize = 2;
const SHELLWINDOWS_GET_COUNT: usize = 7;
const SHELLWINDOWS_ITEM: usize = 8;
const SERVICEPROVIDER_QUERY_SERVICE: usize = 3;
const OLEWINDOW_GET_WINDOW: usize = 3;
const SHELLBROWSER_QUERY_ACTIVE_SHELL_VIEW: usize = 15;
const FOLDERVIEW_GET_FOLDER: usize = 5;
const PERSISTFOLDER2_GET_CUR_FOLDER: usize = 5;

/// How long an open waits for its window, and how often it looks.
const POLL: Duration = Duration::from_millis(100);
const DEADLINE: Duration = Duration::from_secs(5);
const ARKE_DEADLINE: Duration = Duration::from_secs(10);
/// How long one question to an Arke window may take.
const ARKE_ASK_MS: u32 = 1000;
/// Finished results kept for callers that never collect them.
const MAX_RESULTS: usize = 64;

/// A window handle together with the process and thread that own it, captured
/// at the same moment. A closed HWND can be handed out again to another
/// window; comparing all three keeps a recycled handle from passing for the
/// window it used to be.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct WindowId {
    pub hwnd: HWND,
    pub pid: u32,
    pub tid: u32,
}

// An HWND is a plain handle, usable from any thread.
unsafe impl Send for WindowId {}

impl WindowId {
    pub fn of(hwnd: HWND) -> Option<Self> {
        if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
            return None;
        }
        let mut pid = 0;
        let tid = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        (tid != 0).then_some(Self { hwnd, pid, tid })
    }

    /// The window still exists and is still the same window.
    pub fn is_alive(&self) -> bool {
        Self::of(self.hwnd) == Some(*self)
    }
}

/// A file manager StackFan can open windows of.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Provider {
    Explorer,
    Arke,
    Files,
    DirectoryOpus,
    TotalCommander,
}

impl Provider {
    pub const ALL: [Provider; 5] = [Provider::Explorer, Provider::Arke, Provider::Files, Provider::DirectoryOpus, Provider::TotalCommander];

    /// Menu label.
    pub fn name(self) -> &'static str {
        match self {
            Provider::Explorer => "File Explorer",
            Provider::Arke => "Arke",
            Provider::Files => "Files",
            Provider::DirectoryOpus => "Directory Opus",
            Provider::TotalCommander => "Total Commander",
        }
    }

    /// Settings key.
    pub fn id(self) -> &'static str {
        match self {
            Provider::Explorer => "explorer",
            Provider::Arke => "arke",
            Provider::Files => "files",
            Provider::DirectoryOpus => "dopus",
            Provider::TotalCommander => "totalcmd",
        }
    }

    pub fn from_id(s: &str) -> Option<Provider> {
        Provider::ALL.into_iter().find(|p| p.id() == s)
    }
}

/// Which managers are installed, Explorer first. Read-only: the registry and
/// known install folders, looked at once per run.
pub fn installed() -> Vec<Provider> {
    installs().iter().map(|(p, _)| *p).collect()
}

/// The program `open_async` starts for each installed manager.
fn installs() -> &'static Vec<(Provider, PathBuf)> {
    static INSTALLS: OnceLock<Vec<(Provider, PathBuf)>> = OnceLock::new();
    INSTALLS.get_or_init(|| Provider::ALL.into_iter().filter_map(|p| Some((p, find_program(p)?))).collect())
}

fn program_of(p: Provider) -> Option<PathBuf> {
    installs().iter().find(|(q, _)| *q == p).map(|(_, exe)| exe.clone())
}

fn find_program(p: Provider) -> Option<PathBuf> {
    let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let candidates: Vec<PathBuf> = match p {
        Provider::Explorer => windows_dir().map(|d| d.join("explorer.exe")).into_iter().collect(),
        Provider::Arke => {
            // Arke's Inno Setup uninstall entry; a per-user install by default.
            const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{3593FF9D-559F-4CAF-98F5-21A310C846D4}_is1";
            [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
                .into_iter()
                .filter_map(|root| reg_string(root, KEY, "InstallLocation"))
                .map(|dir| PathBuf::from(dir).join("arke.exe"))
                .chain(env("LOCALAPPDATA").map(|d| d.join(r"Programs\Arke\arke.exe")))
                .collect()
        }
        // The Store and sideloaded packages' execution aliases (Configure-AppxManifest.ps1).
        Provider::Files => env("LOCALAPPDATA")
            .map(|d| d.join(r"Microsoft\WindowsApps"))
            .into_iter()
            .flat_map(|d| [d.join("files-stable.exe"), d.join("files-preview.exe")])
            .collect(),
        Provider::DirectoryOpus => [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
            .into_iter()
            .filter_map(|root| reg_string(root, r"Software\Microsoft\Windows\CurrentVersion\App Paths\dopus.exe", ""))
            .filter_map(|exe| Some(Path::new(&exe).parent()?.join("dopusrt.exe")))
            .chain(env("ProgramFiles").map(|d| d.join(r"GPSoftware\Directory Opus\dopusrt.exe")))
            .collect(),
        Provider::TotalCommander => [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
            .into_iter()
            .filter_map(|root| reg_string(root, r"Software\Ghisler\Total Commander", "InstallDir"))
            .map(PathBuf::from)
            .chain(env("ProgramFiles").map(|d| d.join("totalcmd")))
            .chain([PathBuf::from(r"C:\totalcmd")])
            .flat_map(|d| [d.join("TOTALCMD64.EXE"), d.join("TOTALCMD.EXE")])
            .collect(),
    };
    // Execution aliases are reparse points that don't resolve as files.
    candidates.into_iter().find(|c| std::fs::symlink_metadata(c).is_ok())
}

fn reg_string(root: HKEY, key: &str, value: &str) -> Option<String> {
    let (key, value) = (wide(key), wide(value));
    let mut buf = [0u16; 1024];
    let mut bytes = (buf.len() * 2) as u32;
    let err = unsafe {
        RegGetValueW(root, key.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, null_mut(), buf.as_mut_ptr() as *mut c_void, &mut bytes)
    };
    if err != 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]);
    (!s.trim().is_empty()).then_some(s)
}

fn windows_dir() -> Option<PathBuf> {
    let mut dir = [0u16; 260];
    let n = unsafe { GetWindowsDirectoryW(dir.as_mut_ptr(), dir.len() as u32) } as usize;
    (n > 0 && n < dir.len()).then(|| PathBuf::from(String::from_utf16_lossy(&dir[..n])))
}

/// The full path of the program that owns process `pid`, or "" if it can't
/// be read (another user's or an elevated process).
fn exe_path(pid: u32) -> String {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) != 0;
        CloseHandle(process);
        if ok { String::from_utf16_lossy(&buf[..len as usize]) } else { String::new() }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    /// A top-level window of a file manager. Its tabs share this one HWND.
    Manager(Provider),
    /// Any other ordinary top-level app window.
    App,
}

/// Whether a window can take part in the split, and as what. None for the
/// taskbars, the desktop, dialogs, owned popups, child and tool windows,
/// hidden or cloaked windows and StackFan's own windows.
pub fn classify(hwnd: HWND) -> Option<Source> {
    let id = WindowId::of(hwnd)?;
    let looks = Looks {
        exe: exe_path(id.pid),
        class: class_name(hwnd),
        top_level: unsafe { GetAncestor(hwnd, GA_ROOT) } == hwnd,
        owned: !unsafe { GetWindow(hwnd, GW_OWNER) }.is_null(),
        child: unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32 & WS_CHILD != 0,
        tool: unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_TOOLWINDOW != 0,
        shown: unsafe { IsWindowVisible(hwnd) } != 0 && !is_cloaked(hwnd),
        own_process: id.pid == unsafe { GetCurrentProcessId() },
    };
    looks.source()
}

/// The file manager a window belongs to, if it is one of a manager's main
/// windows. Unlike `classify` it doesn't ask whether the window is showing.
pub fn provider_of(hwnd: HWND) -> Option<Provider> {
    let id = WindowId::of(hwnd)?;
    provider_from(&exe_path(id.pid), &class_name(hwnd))
}

pub fn is_explorer(hwnd: HWND) -> bool {
    classify(hwnd) == Some(Source::Manager(Provider::Explorer))
}

/// `classify` for an ordinary shown, unowned top-level window of program
/// `exe` (full path) with window class `class`.
pub(crate) fn classify_parts(exe: &str, class: &str) -> Option<Source> {
    Looks {
        exe: exe.into(),
        class: class.into(),
        top_level: true,
        owned: false,
        child: false,
        tool: false,
        shown: true,
        own_process: false,
    }
    .source()
}

/// What `classify` reads from a window.
pub(crate) struct Looks {
    pub exe: String,
    pub class: String,
    pub top_level: bool,
    pub owned: bool,
    pub child: bool,
    pub tool: bool,
    pub shown: bool,
    pub own_process: bool,
}

impl Looks {
    pub(crate) fn source(&self) -> Option<Source> {
        const NEVER: [&str; 6] = [
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "Progman",
            "WorkerW",
            "#32770",
            "NotifyIconOverflowWindow",
        ];
        if !self.top_level || self.owned || self.child || self.tool || !self.shown || self.own_process {
            return None;
        }
        if NEVER.contains(&self.class.as_str()) {
            return None;
        }
        Some(provider_from(&self.exe, &self.class).map_or(Source::App, Source::Manager))
    }
}

/// The manager whose main window has class `class` in program `exe`. Both
/// must match: a class alone can be shared (Files' is WinUI 3's own) or
/// copied, and the Arc browser is a Chromium window, never Arke's.
pub(crate) fn provider_from(exe: &str, class: &str) -> Option<Provider> {
    let file = exe.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase();
    match (class, file.as_str()) {
        ("CabinetWClass" | "ExploreWClass", "explorer.exe") => Some(Provider::Explorer),
        // docs/integration.md: every Arke window is an `ArkeWindow`; popups are `ArkeWindow.Popup`.
        ("ArkeWindow", "arke.exe") => Some(Provider::Arke),
        ("dopus.lister", "dopus.exe") => Some(Provider::DirectoryOpus),
        ("TTOTAL_CMD", "totalcmd.exe" | "totalcmd64.exe") => Some(Provider::TotalCommander),
        // A packaged Files.exe (package names from Configure-AppxManifest.ps1).
        ("WinUIDesktopWin32WindowClass", "files.exe") if is_files_package(exe) => Some(Provider::Files),
        _ => None,
    }
}

fn is_files_package(exe: &str) -> bool {
    const PACKAGES: [&str; 4] = ["files_", "filespreview_", "49306atecsolution.filesuwp_", "49306atecsolution.filespreview_"];
    let lower = exe.to_ascii_lowercase().replace('/', "\\");
    lower
        .split_once("\\windowsapps\\")
        .is_some_and(|(_, rest)| PACKAGES.iter().any(|p| rest.starts_with(p)))
}

/// The manager a new window should come from. A file manager's own window
/// opens another of its kind; any other window opens the user's preferred
/// manager, File Explorer when there is no preference. None when that manager
/// isn't installed: StackFan never silently opens a different one.
pub(crate) fn choose_provider(source: Source, preference: Option<Provider>, installed: &[Provider]) -> Option<Provider> {
    let wanted = match source {
        Source::Manager(p) => p,
        Source::App => preference.unwrap_or(Provider::Explorer),
    };
    installed.contains(&wanted).then_some(wanted)
}

/// Whether `open_async` for `provider` from `source` asks for the source's
/// folder: only when the source is the same manager, whose folder can be read
/// (Explorer and Arke), or is Explorer, whose folder any manager can open.
pub(crate) fn wants_source_folder(source: Source, provider: Provider) -> bool {
    match source {
        Source::Manager(Provider::Explorer) => true,
        Source::Manager(Provider::Arke) => provider == Provider::Arke,
        _ => false,
    }
}

/// A program and its whole argument string, ready for CreateProcess.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Launch {
    pub program: PathBuf,
    pub args: String,
}

/// How to open a new window of `provider` (program `exe`), on `folder` or on
/// the manager's own start location. None when the manager can't open one
/// that way.
pub(crate) fn launch_command(provider: Provider, folder: Option<&str>, exe: &Path) -> Option<Launch> {
    let args = match (provider, folder) {
        (Provider::Explorer, Some(f)) => dir_argument(f),
        (Provider::Explorer, None) => String::new(),
        // cli.rs: `--new-window` is a flag; the folder is the one other argument (Rust argv rules).
        (Provider::Arke, Some(f)) => format!("--new-window {}", quote_arg(f)),
        (Provider::Arke, None) => "--new-window".into(),
        // CommandLineParser.cs: `-Directory <path>`.
        (Provider::Files, Some(f)) => format!("-Directory {}", quote_arg(f)),
        (Provider::Files, None) => String::new(),
        // DOpusRT reference: `/open <path>`; it has no documented start location.
        (Provider::DirectoryOpus, Some(f)) => format!("/open {}", dir_argument(f)),
        (Provider::DirectoryOpus, None) => return None,
        // Total Commander's command line parameters: `/N`, `/L="<path>"`.
        (Provider::TotalCommander, Some(f)) => format!("/N /L={}", dir_argument(f)),
        (Provider::TotalCommander, None) => "/N".into(),
    };
    Some(Launch { program: exe.to_path_buf(), args })
}

/// A folder for programs that parse their own command line (Explorer,
/// DOpusRT, Total Commander): quoted, without a trailing backslash that some
/// parsers read as escaping the closing quote; drive roots stay bare, as they
/// can't hold spaces and need their backslash.
pub(crate) fn dir_argument(folder: &str) -> String {
    let trimmed = folder.trim_end_matches('\\');
    if trimmed.len() == 2 && trimmed.ends_with(':') { format!("{trimmed}\\") } else { format!("\"{trimmed}\"") }
}

/// One argument quoted for CommandLineToArgvW and the Rust and MSVC runtimes:
/// backslashes are only special before a quote.
pub(crate) fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{0b}', '"']) {
        return arg.into();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}

/// Starts the program directly, without a shell, and doesn't wait for it.
fn spawn(launch: &Launch) -> bool {
    let mut command = std::process::Command::new(&launch.program);
    if !launch.args.is_empty() {
        command.raw_arg(&launch.args);
    }
    command.spawn().is_ok()
}

/// The folder a manager's window shows, when it can be read: the active tab of
/// an Explorer frame, or the active pane of an Arke window. None for other
/// windows, for locations without a filesystem path (This PC, Home, libraries,
/// search results, Control Panel, inside zip files, remote places), and when
/// the active tab can't be told apart. Blocks on the manager: not for the UI
/// thread.
pub fn folder_of(hwnd: HWND) -> Option<String> {
    let id = WindowId::of(hwnd)?;
    match provider_of(hwnd)? {
        Provider::Explorer => {
            let _com = ComInit::new();
            snapshot()?.into_iter().find(|f| f.id == id)?.folder
        }
        Provider::Arke => arke_folder(hwnd),
        _ => None,
    }
}

/// One top-level window of a manager (for Explorer, a frame with its tabs)
/// as seen in one look.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Frame {
    pub id: WindowId,
    /// Browsers (tabs) living in this frame.
    pub tabs: usize,
    /// The active tab's filesystem folder, if it has one and is known.
    pub folder: Option<String>,
    /// Visible and not cloaked.
    pub shown: bool,
}

/// One browser (tab) from IShellWindows.
pub(crate) struct Browser {
    pub frame: WindowId,
    /// The browser's own window: the tab's ShellTabWindowClass, or the frame.
    pub window: HWND,
    pub folder: Option<String>,
}

/// Groups browsers into frames. `active_tab` names the frame's active tab
/// window, if it can tell. A frame with several tabs only gets a folder when
/// exactly one browser is the active tab.
pub(crate) fn frames_of(browsers: Vec<Browser>, active_tab: impl Fn(HWND) -> Option<HWND>, shown: impl Fn(HWND) -> bool) -> Vec<Frame> {
    let mut order: Vec<WindowId> = Vec::new();
    let mut by_frame: HashMap<WindowId, Vec<Browser>> = HashMap::new();
    for b in browsers {
        if !by_frame.contains_key(&b.frame) {
            order.push(b.frame);
        }
        by_frame.entry(b.frame).or_default().push(b);
    }
    order
        .into_iter()
        .map(|id| {
            let tabs = by_frame.remove(&id).unwrap_or_default();
            let folder = if tabs.len() == 1 {
                tabs[0].folder.clone()
            } else {
                let active = active_tab(id.hwnd);
                let mut hits = tabs.iter().filter(|b| Some(b.window) == active);
                match (hits.next(), hits.next()) {
                    (Some(b), None) => b.folder.clone(),
                    _ => None,
                }
            };
            Frame { id, tabs: tabs.len(), folder, shown: shown(id.hwnd) }
        })
        .collect()
}

/// Every Explorer frame open right now, or None if IShellWindows can't be read.
fn snapshot() -> Option<Vec<Frame>> {
    let windows = Com::create(&CLSID_SHELLWINDOWS, &IID_ISHELLWINDOWS)?;
    let mut count = 0i32;
    let get_count: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT = unsafe { slot(windows.0, SHELLWINDOWS_GET_COUNT) };
    if unsafe { get_count(windows.0, &mut count) } < 0 {
        return None;
    }
    let item: unsafe extern "system" fn(*mut c_void, VARIANT, *mut *mut c_void) -> HRESULT = unsafe { slot(windows.0, SHELLWINDOWS_ITEM) };
    let mut browsers = Vec::new();
    for i in 0..count.max(0) {
        let mut index: VARIANT = unsafe { zeroed() };
        index.Anonymous.Anonymous.vt = VT_I4;
        index.Anonymous.Anonymous.Anonymous.lVal = i;
        let mut disp = null_mut();
        // S_FALSE with nothing: the entry went away between count and item.
        if unsafe { item(windows.0, index, &mut disp) } != 0 || disp.is_null() {
            continue;
        }
        if let Some(b) = browser(Com(disp)) {
            browsers.push(b);
        }
    }
    Some(frames_of(browsers, active_tab, |hwnd| unsafe { IsWindowVisible(hwnd) } != 0 && !is_cloaked(hwnd)))
}

/// The Explorer browser behind one IShellWindows entry. Internet Explorer and
/// other non-Explorer hosts are skipped.
fn browser(disp: Com) -> Option<Browser> {
    let provider = disp.query(&IID_ISERVICEPROVIDER)?;
    let query_service: unsafe extern "system" fn(*mut c_void, *const GUID, *const GUID, *mut *mut c_void) -> HRESULT =
        unsafe { slot(provider.0, SERVICEPROVIDER_QUERY_SERVICE) };
    let mut sb = null_mut();
    if unsafe { query_service(provider.0, &SID_STOPLEVELBROWSER, &IID_ISHELLBROWSER, &mut sb) } < 0 || sb.is_null() {
        return None;
    }
    let browser = Com(sb);
    let get_window: unsafe extern "system" fn(*mut c_void, *mut HWND) -> HRESULT = unsafe { slot(browser.0, OLEWINDOW_GET_WINDOW) };
    let mut window: HWND = null_mut();
    if unsafe { get_window(browser.0, &mut window) } < 0 || window.is_null() {
        return None;
    }
    let root = unsafe { GetAncestor(window, GA_ROOT) };
    if !is_frame_class(&class_name(root)) {
        return None;
    }
    let frame = WindowId::of(root)?;
    Some(Browser { frame, window, folder: browser_folder(&browser) })
}

fn browser_folder(browser: &Com) -> Option<String> {
    let query_view: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
        unsafe { slot(browser.0, SHELLBROWSER_QUERY_ACTIVE_SHELL_VIEW) };
    let mut v = null_mut();
    if unsafe { query_view(browser.0, &mut v) } < 0 || v.is_null() {
        return None;
    }
    let view = Com(v).query(&IID_IFOLDERVIEW)?;
    let get_folder: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT = unsafe { slot(view.0, FOLDERVIEW_GET_FOLDER) };
    let mut pf = null_mut();
    if unsafe { get_folder(view.0, &IID_IPERSISTFOLDER2, &mut pf) } < 0 || pf.is_null() {
        return None;
    }
    let persist = Com(pf);
    let get_cur: unsafe extern "system" fn(*mut c_void, *mut *mut ITEMIDLIST) -> HRESULT = unsafe { slot(persist.0, PERSISTFOLDER2_GET_CUR_FOLDER) };
    let mut pidl: *mut ITEMIDLIST = null_mut();
    if unsafe { get_cur(persist.0, &mut pidl) } < 0 || pidl.is_null() {
        return None;
    }
    let mut name: PWSTR = null_mut();
    let hr = unsafe { SHGetNameFromIDList(pidl, SIGDN_FILESYSPATH, &mut name) };
    unsafe { CoTaskMemFree(pidl as *const c_void) };
    if hr < 0 || name.is_null() {
        return None;
    }
    let path = unsafe {
        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
        CoTaskMemFree(name as *const c_void);
        s
    };
    (!path.is_empty()).then_some(path)
}

/// The frame's active tab window. Windows 11 keeps the active tab's
/// ShellTabWindowClass first among the frame's children.
fn active_tab(frame: HWND) -> Option<HWND> {
    let class = wide("ShellTabWindowClass");
    let tab = unsafe { FindWindowExW(frame, null_mut(), class.as_ptr(), null()) };
    (!tab.is_null()).then_some(tab)
}

fn is_frame_class(class: &str) -> bool {
    class == "CabinetWClass" || class == "ExploreWClass"
}

/// Every shown top-level window of a manager other than Explorer. These
/// managers don't list their tabs to other programs, so `tabs` stays 0.
fn manager_windows(provider: Provider) -> Vec<Frame> {
    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe { (*(lparam as *mut Vec<HWND>)).push(hwnd) };
        1
    }
    let mut all: Vec<HWND> = Vec::new();
    unsafe { EnumWindows(Some(collect), &mut all as *mut Vec<HWND> as LPARAM) };
    all.into_iter()
        .filter_map(|hwnd| {
            let id = WindowId::of(hwnd)?;
            if unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd || !unsafe { GetWindow(hwnd, GW_OWNER) }.is_null() {
                return None;
            }
            (provider_from(&exe_path(id.pid), &class_name(hwnd)) == Some(provider)).then(|| Frame {
                id,
                tabs: 0,
                folder: None,
                shown: unsafe { IsWindowVisible(hwnd) } != 0 && !is_cloaked(hwnd),
            })
        })
        .collect()
}

/// `dwData` of Arke's integration API messages ("ARKE").
const ARKE_COPYDATA: usize = 0x454B_5241;
/// Arke's reply for every window and its tabs runs long with many windows;
/// anything past this is dropped.
const ARKE_MAX_REPLY: usize = 4 << 20;

std::thread_local! {
    static ARKE_REPLY: std::cell::RefCell<Option<Vec<u8>>> = const { std::cell::RefCell::new(None) };
}

/// The active pane's folder of Arke window `hwnd`, asked with the integration
/// API's `state` request over WM_COPYDATA. Arke answers with a WM_COPYDATA to
/// a window of ours while it handles the request (docs/integration.md).
fn arke_folder(hwnd: HWND) -> Option<String> {
    unsafe extern "system" fn reply_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg == WM_COPYDATA && lparam != 0 {
            let cds = unsafe { &*(lparam as *const COPYDATASTRUCT) };
            if cds.dwData == ARKE_COPYDATA && !cds.lpData.is_null() && (cds.cbData as usize) <= ARKE_MAX_REPLY {
                let bytes = unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) }.to_vec();
                ARKE_REPLY.with(|r| *r.borrow_mut() = Some(bytes));
                return 1;
            }
            return 0;
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
    static CLASS: OnceLock<Vec<u16>> = OnceLock::new();
    let class = CLASS.get_or_init(|| register_class(unsafe { GetModuleHandleW(null()) }, "StackFanArkeReply", Some(reply_proc), null_mut()));
    let ours = unsafe { CreateWindowExW(0, class.as_ptr(), null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), null_mut(), null()) };
    if ours.is_null() {
        return None;
    }
    ARKE_REPLY.with(|r| r.borrow_mut().take());
    let request = br#"{"v":1,"cmd":"state","selection":false}"#;
    let cds = COPYDATASTRUCT { dwData: ARKE_COPYDATA, cbData: request.len() as u32, lpData: request.as_ptr() as *mut c_void };
    let mut result = 0usize;
    // No SMTO_BLOCK: the reply arrives as a message sent to `ours` while this waits.
    let sent = unsafe { SendMessageTimeoutW(hwnd, WM_COPYDATA, ours as WPARAM, &cds as *const _ as LPARAM, SMTO_ABORTIFHUNG, ARKE_ASK_MS, &mut result) };
    unsafe { DestroyWindow(ours) };
    let reply = ARKE_REPLY.with(|r| r.borrow_mut().take());
    if sent == 0 || result == 0 {
        return None;
    }
    arke_active_folder(&String::from_utf8_lossy(&reply?), hwnd as usize)
}

/// The active pane's folder in Arke's `state` reply for the window with handle
/// `hwnd`, when its location is a `folder`. Any other window, kind or shape
/// gives None: StackFan never guesses which window or pane was meant.
pub(crate) fn arke_active_folder(reply: &str, hwnd: usize) -> Option<String> {
    let state = json::parse(reply)?;
    if state.get("v")?.as_f64()? != 1.0 {
        return None;
    }
    let window = state.get("windows")?.as_array()?.iter().find(|w| {
        w.get("hwnd").and_then(|h| h.as_str()).and_then(|h| usize::from_str_radix(h.trim_start_matches("0x").trim_start_matches("0X"), 16).ok())
            == Some(hwnd)
    })?;
    let only_active = |items: &json::Value| -> Option<json::Value> {
        let mut active = items.as_array()?.iter().filter(|i| i.get("active").and_then(|a| a.as_bool()) == Some(true));
        match (active.next(), active.next()) {
            (Some(one), None) => Some(one.clone()),
            _ => None,
        }
    };
    let tab = only_active(window.get("tabs")?)?;
    let pane = only_active(tab.get("panes")?)?;
    let location = pane.get("location")?;
    if location.get("kind")?.as_str()? != "folder" {
        return None;
    }
    let path = location.get("path")?.as_str()?;
    (!path.is_empty()).then(|| path.to_string())
}

/// Just enough JSON for Arke's replies.
pub(crate) mod json {
    #[derive(Clone, Debug, PartialEq)]
    pub enum Value {
        Null,
        Bool(bool),
        Number(f64),
        String(String),
        Array(Vec<Value>),
        Object(Vec<(String, Value)>),
    }

    impl Value {
        pub fn get(&self, key: &str) -> Option<&Value> {
            match self {
                Value::Object(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
                _ => None,
            }
        }
        pub fn as_str(&self) -> Option<&str> {
            if let Value::String(s) = self { Some(s) } else { None }
        }
        pub fn as_bool(&self) -> Option<bool> {
            if let Value::Bool(b) = self { Some(*b) } else { None }
        }
        pub fn as_f64(&self) -> Option<f64> {
            if let Value::Number(n) = self { Some(*n) } else { None }
        }
        pub fn as_array(&self) -> Option<&[Value]> {
            if let Value::Array(a) = self { Some(a) } else { None }
        }
    }

    pub fn parse(text: &str) -> Option<Value> {
        let mut p = Parser { s: text.as_bytes(), i: 0, depth: 0 };
        let v = p.value()?;
        p.ws();
        (p.i == p.s.len()).then_some(v)
    }

    struct Parser<'a> {
        s: &'a [u8],
        i: usize,
        depth: usize,
    }

    impl Parser<'_> {
        fn ws(&mut self) {
            while self.s.get(self.i).is_some_and(|c| c.is_ascii_whitespace()) {
                self.i += 1;
            }
        }

        fn eat(&mut self, c: u8) -> bool {
            self.ws();
            let hit = self.s.get(self.i) == Some(&c);
            if hit {
                self.i += 1;
            }
            hit
        }

        fn value(&mut self) -> Option<Value> {
            self.ws();
            self.depth += 1;
            if self.depth > 64 {
                return None;
            }
            let v = match *self.s.get(self.i)? {
                b'{' => {
                    self.i += 1;
                    let mut fields = Vec::new();
                    if !self.eat(b'}') {
                        loop {
                            self.ws();
                            let k = self.string()?;
                            if !self.eat(b':') {
                                return None;
                            }
                            fields.push((k, self.value()?));
                            if self.eat(b'}') {
                                break;
                            }
                            if !self.eat(b',') {
                                return None;
                            }
                        }
                    }
                    Value::Object(fields)
                }
                b'[' => {
                    self.i += 1;
                    let mut items = Vec::new();
                    if !self.eat(b']') {
                        loop {
                            items.push(self.value()?);
                            if self.eat(b']') {
                                break;
                            }
                            if !self.eat(b',') {
                                return None;
                            }
                        }
                    }
                    Value::Array(items)
                }
                b'"' => Value::String(self.string()?),
                b't' => self.word("true", Value::Bool(true))?,
                b'f' => self.word("false", Value::Bool(false))?,
                b'n' => self.word("null", Value::Null)?,
                _ => {
                    let start = self.i;
                    while self.s.get(self.i).is_some_and(|c| matches!(c, b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')) {
                        self.i += 1;
                    }
                    Value::Number(std::str::from_utf8(&self.s[start..self.i]).ok()?.parse().ok()?)
                }
            };
            self.depth -= 1;
            Some(v)
        }

        fn word(&mut self, w: &str, v: Value) -> Option<Value> {
            self.s[self.i..].starts_with(w.as_bytes()).then(|| {
                self.i += w.len();
                v
            })
        }

        fn string(&mut self) -> Option<String> {
            if self.s.get(self.i) != Some(&b'"') {
                return None;
            }
            self.i += 1;
            let mut units: Vec<u16> = Vec::new();
            loop {
                let c = *self.s.get(self.i)?;
                self.i += 1;
                match c {
                    b'"' => return Some(String::from_utf16_lossy(&units)),
                    b'\\' => {
                        let e = *self.s.get(self.i)?;
                        self.i += 1;
                        match e {
                            b'"' => units.push('"' as u16),
                            b'\\' => units.push('\\' as u16),
                            b'/' => units.push('/' as u16),
                            b'b' => units.push(8),
                            b'f' => units.push(12),
                            b'n' => units.push('\n' as u16),
                            b'r' => units.push('\r' as u16),
                            b't' => units.push('\t' as u16),
                            b'u' => {
                                let hex = std::str::from_utf8(self.s.get(self.i..self.i + 4)?).ok()?;
                                units.push(u16::from_str_radix(hex, 16).ok()?);
                                self.i += 4;
                            }
                            _ => return None,
                        }
                    }
                    _ => {
                        // Copy the whole UTF-8 sequence starting here.
                        let start = self.i - 1;
                        let len = match c {
                            0x00..=0x7f => 1,
                            0xc0..=0xdf => 2,
                            0xe0..=0xef => 3,
                            _ => 4,
                        };
                        let s = std::str::from_utf8(self.s.get(start..start + len)?).ok()?;
                        units.extend(s.encode_utf16());
                        self.i = start + len;
                    }
                }
            }
        }
    }
}

/// What is known about the folder a new window shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FolderCheck {
    /// The source window's folder, seen in the new window itself. Explorer
    /// and Arke opened on a folder only ever report this.
    Confirmed,
    /// The source window's folder was passed on the command line, but the
    /// manager can't report what its window shows (Files, Directory Opus,
    /// Total Commander).
    Unverified,
    /// No folder was asked for: the manager's own start location.
    Default,
}

/// How an open turned out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Opened {
    /// A brand-new top-level window, and what is known about its folder.
    Window { window: WindowId, folder: FolderCheck },
    /// Explorer opened a tab inside a window the user already had. Not ours
    /// to move.
    Tab { frame: WindowId },
    /// More than one new window appeared, or the new one shows another folder:
    /// it may be the user's. Not ours to move.
    Ambiguous,
    TimedOut,
    Cancelled,
    Failed,
    /// The manager isn't installed, or can't be made to open a new window
    /// here (Files with a Files window already open, Directory Opus without a
    /// folder). StackFan doesn't open another manager instead.
    Unsupported,
    /// The source window closed, or its handle now belongs to another window,
    /// between the request and the launch. Nothing was opened.
    SourceGone,
}

/// Where one look at the windows leaves an open.
#[derive(Debug, PartialEq)]
pub(crate) enum Progress {
    Waiting,
    Done(Opened),
}

/// What the new window must show before it counts as the one opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Want<'a> {
    /// Anything: managers that don't report their windows' folders.
    Any,
    /// This folder (Explorer opened on a folder).
    Folder(&'a str),
    /// No filesystem folder (Explorer's default window opens on Home or This
    /// PC). A new frame already showing a folder is more likely the user's.
    NoFolder,
}

/// Compares the windows before the open with the windows now.
pub(crate) fn assess(before: &[Frame], now: &[Frame], want: Want) -> Progress {
    let new: Vec<&Frame> = now.iter().filter(|f| f.shown && !before.iter().any(|b| b.id == f.id)).collect();
    match new.as_slice() {
        [] => {
            let grown = now.iter().find(|f| before.iter().any(|b| b.id == f.id && f.tabs > b.tabs));
            match grown {
                Some(f) => Progress::Done(Opened::Tab { frame: f.id }),
                None => Progress::Waiting,
            }
        }
        [f] => match want {
            Want::Any => Progress::Done(Opened::Window { window: f.id, folder: FolderCheck::Default }),
            Want::NoFolder if f.folder.is_none() => Progress::Done(Opened::Window { window: f.id, folder: FolderCheck::Default }),
            // A new window can show up before it has navigated, or not answer
            // yet: wait for its folder. A wrong one may still be on its way.
            Want::Folder(w) if f.folder.as_deref().is_some_and(|got| same_path(got, w)) => {
                Progress::Done(Opened::Window { window: f.id, folder: FolderCheck::Confirmed })
            }
            _ => Progress::Waiting,
        },
        _ => Progress::Done(Opened::Ambiguous),
    }
}

/// What an open ends with once the time is up.
pub(crate) fn assess_final(before: &[Frame], now: &[Frame]) -> Opened {
    let any_new = now.iter().any(|f| f.shown && !before.iter().any(|b| b.id == f.id));
    if any_new { Opened::Ambiguous } else { Opened::TimedOut }
}

fn same_path(a: &str, b: &str) -> bool {
    let trim = |s: &str| s.trim_end_matches('\\').to_lowercase();
    trim(a) == trim(b)
}

/// Shell access for one open, so the waiting logic can run against a mock.
pub(crate) trait Shell {
    /// The manager's top-level windows now, or None if they can't be listed.
    fn frames(&mut self) -> Option<Vec<Frame>>;
    /// The folder new window `window` shows, asked of the window itself
    /// (Arke's `state`), or None if it doesn't answer in time or shows no folder.
    fn read_folder(&mut self, window: WindowId) -> Option<String>;
    /// The source window is still the one the request was made for.
    fn source_ok(&mut self) -> bool;
    fn launch(&mut self, launch: &Launch) -> bool;
    fn wait(&mut self, d: Duration);
    /// Time since the open started.
    fn elapsed(&mut self) -> Duration;
}

/// What one open asks for.
pub(crate) struct Plan<'a> {
    pub launch: Launch,
    /// What the new window must show before it counts as ours.
    pub verify: Want<'a>,
    /// Ask a lone new window for its folder (`Shell::read_folder`) at each
    /// look, for managers that don't list their windows' folders (Arke).
    pub ask_new_window: bool,
    /// The folder was put on the command line.
    pub folder_requested: bool,
    /// The manager turns a launch into a tab when one of its windows is open
    /// (Files), so it may only be launched with none open.
    pub only_if_none_open: bool,
    /// When to stop waiting for the window.
    pub deadline: Duration,
}

impl<'a> Plan<'a> {
    pub(crate) fn new(provider: Provider, launch: Launch, folder: Option<&'a str>) -> Self {
        let verify = match (provider, folder) {
            (Provider::Explorer | Provider::Arke, Some(f)) => Want::Folder(f),
            (Provider::Explorer, None) => Want::NoFolder,
            _ => Want::Any,
        };
        Plan {
            launch,
            verify,
            ask_new_window: provider == Provider::Arke && folder.is_some(),
            folder_requested: folder.is_some(),
            only_if_none_open: provider == Provider::Files,
            // Arke's resident process may take up to 8 s to confirm a window
            // before the launching process opens one itself (instance.rs).
            deadline: if provider == Provider::Arke { ARKE_DEADLINE } else { DEADLINE },
        }
    }
}

/// Opens a window and waits for it: look, check the source is still there,
/// launch, then look again every POLL until it can tell, the deadline passes,
/// or `cancel` is set.
pub(crate) fn run(shell: &mut impl Shell, plan: &Plan, cancel: &AtomicBool) -> Opened {
    let Some(before) = shell.frames() else { return Opened::Failed };
    if plan.only_if_none_open && !before.is_empty() {
        return Opened::Unsupported;
    }
    if cancel.load(Ordering::Acquire) {
        return Opened::Cancelled;
    }
    if !shell.source_ok() {
        return Opened::SourceGone;
    }
    if !shell.launch(&plan.launch) {
        return Opened::Failed;
    }
    let mut last = None;
    while shell.elapsed() < plan.deadline {
        shell.wait(POLL);
        if cancel.load(Ordering::Acquire) {
            return Opened::Cancelled;
        }
        let Some(mut now) = shell.frames() else { continue };
        if plan.ask_new_window {
            let mut new = now.iter_mut().filter(|f| f.shown && !before.iter().any(|b| b.id == f.id));
            // Two or more new windows are ambiguous anyway: nothing to ask.
            if let (Some(f), None) = (new.next(), new.next()) {
                f.folder = shell.read_folder(f.id);
            }
        }
        if let Progress::Done(opened) = assess(&before, &now, plan.verify) {
            return match opened {
                Opened::Window { window, folder: FolderCheck::Default } if plan.folder_requested => {
                    Opened::Window { window, folder: FolderCheck::Unverified }
                }
                other => other,
            };
        }
        last = Some(now);
    }
    last.map_or(Opened::TimedOut, |now| assess_final(&before, &now))
}

struct LiveShell {
    provider: Provider,
    source: WindowId,
    kind: Source,
    start: std::time::Instant,
}

impl Shell for LiveShell {
    fn frames(&mut self) -> Option<Vec<Frame>> {
        match self.provider {
            Provider::Explorer => snapshot(),
            p => Some(manager_windows(p)),
        }
    }

    fn read_folder(&mut self, window: WindowId) -> Option<String> {
        match self.provider {
            Provider::Arke if window.is_alive() => arke_folder(window.hwnd),
            _ => None,
        }
    }

    fn source_ok(&mut self) -> bool {
        source_still(self.source, self.kind)
    }

    fn launch(&mut self, launch: &Launch) -> bool {
        spawn(launch)
    }

    fn wait(&mut self, d: Duration) {
        std::thread::sleep(d);
    }

    fn elapsed(&mut self) -> Duration {
        self.start.elapsed()
    }
}

/// The source is still the window it was at the request, classed the same.
fn source_still(source: WindowId, kind: Source) -> bool {
    source.is_alive() && classify(source.hwnd) == Some(kind)
}

struct Request {
    cancel: Arc<AtomicBool>,
    result: Option<Opened>,
}

static NEXT_ID: AtomicU32 = AtomicU32::new(1);
static REQUESTS: Mutex<Option<HashMap<u32, Request>>> = Mutex::new(None);
/// Held for a whole open, so two opens never watch for windows at once.
static OPENING: Mutex<()> = Mutex::new(());

/// Opens a new `provider` window for `source` on a worker thread: on the
/// source's folder when it can be read and `wants_source_folder` allows it,
/// otherwise on the manager's start location. Posts `msg` to `notify` when
/// done (wparam = the returned id, lparam = the new window's HWND, or 0 unless
/// the outcome is `Opened::Window`), then `take_result` has the outcome.
///
/// The source window is identified here, on the calling thread. The worker
/// checks it is still that window before reading its folder and again right
/// before launching: an open queued behind another can find it gone.
pub fn open_async(source: HWND, provider: Provider, notify: HWND, msg: u32) -> u32 {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed).max(1);
    let asked = WindowId::of(source).map(|w| (w, classify(source)));
    let cancel = Arc::new(AtomicBool::new(false));
    with_requests(|r| {
        r.insert(id, Request { cancel: cancel.clone(), result: None });
    });
    let notify = notify as usize;
    std::thread::spawn(move || {
        let opened = match asked {
            None => Opened::SourceGone,
            Some((_, None)) => Opened::Failed,
            Some((window, Some(kind))) => open_now(window, kind, provider, &cancel),
        };
        log!("{} open #{id}: {}", provider.id(), outcome_name(&opened));
        let lparam = match opened {
            Opened::Window { window, .. } => window.hwnd as LPARAM,
            _ => 0,
        };
        let kept = with_requests(|r| match r.get_mut(&id) {
            Some(req) if !req.cancel.load(Ordering::Acquire) => {
                req.result = Some(opened);
                true
            }
            _ => false,
        });
        if kept {
            unsafe { PostMessageW(notify as HWND, msg, id as WPARAM, lparam) };
        }
    });
    id
}

fn open_now(source: WindowId, kind: Source, provider: Provider, cancel: &AtomicBool) -> Opened {
    let _one_at_a_time = OPENING.lock().unwrap_or_else(|e| e.into_inner());
    if cancel.load(Ordering::Acquire) {
        return Opened::Cancelled;
    }
    if !source_still(source, kind) {
        return Opened::SourceGone;
    }
    let Some(exe) = program_of(provider) else { return Opened::Unsupported };
    let _com = ComInit::new();
    let folder = if wants_source_folder(kind, provider) { folder_of(source.hwnd) } else { None };
    let Some(launch) = launch_command(provider, folder.as_deref(), &exe) else { return Opened::Unsupported };
    let plan = Plan::new(provider, launch, folder.as_deref());
    let mut shell = LiveShell { provider, source, kind, start: std::time::Instant::now() };
    run(&mut shell, &plan, cancel)
}

/// The outcome of request `id`, once its message has been posted. Each
/// outcome can be taken once.
pub fn take_result(id: u32) -> Option<Opened> {
    with_requests(|r| {
        if r.get(&id)?.result.is_some() { r.remove(&id)?.result } else { None }
    })
}

/// Stops request `id` at its next look; no message is posted for it after this.
pub fn cancel(id: u32) {
    with_requests(|r| {
        if let Some(req) = r.remove(&id) {
            req.cancel.store(true, Ordering::Release);
        }
    });
}

fn with_requests<T>(f: impl FnOnce(&mut HashMap<u32, Request>) -> T) -> T {
    let mut guard = REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    // Drop the oldest uncollected results once too many pile up.
    while map.len() > MAX_RESULTS {
        let Some(&oldest) = map.iter().filter(|(_, r)| r.result.is_some()).map(|(id, _)| id).min() else { break };
        map.remove(&oldest);
    }
    f(map)
}

fn outcome_name(o: &Opened) -> &'static str {
    match o {
        Opened::Window { folder: FolderCheck::Confirmed, .. } => "new window, same folder confirmed",
        Opened::Window { folder: FolderCheck::Unverified, .. } => "new window, folder asked for, unverified",
        Opened::Window { folder: FolderCheck::Default, .. } => "new default window",
        Opened::Tab { .. } => "opened as a tab, left alone",
        Opened::Ambiguous => "ambiguous, left alone",
        Opened::TimedOut => "timed out",
        Opened::Cancelled => "cancelled",
        Opened::Failed => "failed",
        Opened::Unsupported => "unsupported",
        Opened::SourceGone => "source window gone",
    }
}

/// A COM interface pointer, released on drop.
struct Com(*mut c_void);

impl Com {
    fn create(clsid: &GUID, iid: &GUID) -> Option<Com> {
        let mut obj = null_mut();
        let hr = unsafe { CoCreateInstance(clsid, null_mut(), CLSCTX_ALL, iid, &mut obj) };
        (hr >= 0 && !obj.is_null()).then(|| Com(obj))
    }

    fn query(&self, iid: &GUID) -> Option<Com> {
        let qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT = unsafe { slot(self.0, QUERY_INTERFACE) };
        let mut obj = null_mut();
        let hr = unsafe { qi(self.0, iid, &mut obj) };
        (hr >= 0 && !obj.is_null()).then(|| Com(obj))
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        let release: unsafe extern "system" fn(*mut c_void) -> u32 = unsafe { slot(self.0, RELEASE) };
        unsafe { release(self.0) };
    }
}

/// Method `index` of a COM object's vtable, as function pointer type `F`.
unsafe fn slot<F: Copy>(obj: *mut c_void, index: usize) -> F {
    debug_assert_eq!(size_of::<F>(), size_of::<usize>());
    unsafe {
        let vtbl = *(obj as *const *const usize);
        transmute_copy::<usize, F>(&*vtbl.add(index)) // F is always an extern "system" fn pointer here
    }
}

/// COM for the calling thread for as long as it lives. Threads that already
/// joined an apartment keep it.
struct ComInit(bool);

impl ComInit {
    fn new() -> Self {
        let hr = unsafe { CoInitializeEx(null(), COINIT_MULTITHREADED as u32) };
        ComInit(hr >= 0 && hr != RPC_E_CHANGED_MODE)
    }
}

impl Drop for ComInit {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: usize) -> WindowId {
        WindowId { hwnd: n as HWND, pid: 100, tid: n as u32 }
    }

    fn frame(n: usize, tabs: usize, folder: Option<&str>) -> Frame {
        Frame { id: id(n), tabs, folder: folder.map(String::from), shown: true }
    }

    const EXPLORER: &str = r"C:\Windows\explorer.exe";

    #[test]
    fn classify_rejects_shell_surfaces_and_dialogs() {
        let base = || Looks {
            exe: EXPLORER.into(),
            class: String::new(),
            top_level: true,
            owned: false,
            child: false,
            tool: false,
            shown: true,
            own_process: false,
        };
        for class in ["Shell_TrayWnd", "Shell_SecondaryTrayWnd", "Progman", "WorkerW", "#32770"] {
            assert_eq!(Looks { class: class.into(), ..base() }.source(), None, "{class}");
        }
        let explorer = || Looks { class: "CabinetWClass".into(), ..base() };
        assert_eq!(explorer().source(), Some(Source::Manager(Provider::Explorer)));
        assert_eq!(Looks { owned: true, ..explorer() }.source(), None);
        assert_eq!(Looks { top_level: false, ..explorer() }.source(), None);
        assert_eq!(Looks { child: true, ..explorer() }.source(), None);
        assert_eq!(Looks { tool: true, ..explorer() }.source(), None);
        assert_eq!(Looks { shown: false, ..explorer() }.source(), None);
        assert_eq!(Looks { own_process: true, ..explorer() }.source(), None);
    }

    #[test]
    fn classify_parts_needs_class_and_program_to_agree() {
        let m = |p| Some(Source::Manager(p));
        assert_eq!(classify_parts(EXPLORER, "CabinetWClass"), m(Provider::Explorer));
        assert_eq!(classify_parts(r"C:\Users\u\AppData\Local\Programs\Arke\arke.exe", "ArkeWindow"), m(Provider::Arke));
        assert_eq!(classify_parts(r"C:\Program Files\GPSoftware\Directory Opus\dopus.exe", "dopus.lister"), m(Provider::DirectoryOpus));
        assert_eq!(classify_parts(r"C:\totalcmd\TOTALCMD64.EXE", "TTOTAL_CMD"), m(Provider::TotalCommander));
        assert_eq!(
            classify_parts(r"C:\Program Files\WindowsApps\49306atecsolution.FilesUWP_4.4.0.0_x64__et10x9a9vyk8t\Files.exe", "WinUIDesktopWin32WindowClass"),
            m(Provider::Files)
        );
        // Arke's popups, the Arc browser, a stray Files.exe and a copied class are apps.
        assert_eq!(classify_parts(r"C:\Users\u\AppData\Local\Programs\Arke\arke.exe", "ArkeWindow.Popup"), Some(Source::App));
        assert_eq!(classify_parts(r"C:\Users\u\AppData\Local\Microsoft\WindowsApps\Arc.exe", "Chrome_WidgetWin_1"), Some(Source::App));
        assert_eq!(classify_parts(r"C:\Tools\Files.exe", "WinUIDesktopWin32WindowClass"), Some(Source::App));
        assert_eq!(classify_parts(r"C:\Tools\fake.exe", "CabinetWClass"), Some(Source::App));
        assert_eq!(classify_parts("", "ArkeWindow"), Some(Source::App));
        assert_eq!(classify_parts(EXPLORER, "Progman"), None);
        assert_eq!(classify_parts(EXPLORER, "Shell_TrayWnd"), None);
    }

    #[test]
    fn providers_round_trip_their_ids() {
        for p in Provider::ALL {
            assert_eq!(Provider::from_id(p.id()), Some(p));
            assert!(!p.name().is_empty());
        }
        assert_eq!(Provider::from_id("arc"), None);
    }

    #[test]
    fn choose_provider_never_swaps_managers() {
        use Provider::*;
        let all = [Explorer, Arke, TotalCommander];
        assert_eq!(choose_provider(Source::Manager(Arke), Some(Explorer), &all), Some(Arke));
        assert_eq!(choose_provider(Source::App, Some(TotalCommander), &all), Some(TotalCommander));
        assert_eq!(choose_provider(Source::App, None, &all), Some(Explorer));
        assert_eq!(choose_provider(Source::App, Some(DirectoryOpus), &all), None);
        assert_eq!(choose_provider(Source::Manager(Files), Some(Explorer), &all), None);
    }

    #[test]
    fn source_folder_is_read_only_where_it_is_reliable() {
        use Provider::*;
        assert!(wants_source_folder(Source::Manager(Explorer), Arke));
        assert!(wants_source_folder(Source::Manager(Arke), Arke));
        assert!(!wants_source_folder(Source::Manager(Arke), Explorer));
        assert!(!wants_source_folder(Source::Manager(TotalCommander), TotalCommander));
        assert!(!wants_source_folder(Source::App, Explorer));
    }

    /// Splits a command line the way CommandLineToArgvW does for arguments.
    fn argv(line: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut chars = line.chars().peekable();
        loop {
            while chars.peek().is_some_and(|c| *c == ' ' || *c == '\t') {
                chars.next();
            }
            if chars.peek().is_none() {
                return out;
            }
            let (mut arg, mut quoted, mut slashes) = (String::new(), false, 0);
            while let Some(&c) = chars.peek() {
                match c {
                    '\\' => slashes += 1,
                    '"' => {
                        arg.extend(std::iter::repeat_n('\\', slashes / 2));
                        if slashes % 2 == 1 {
                            arg.push('"');
                        } else {
                            quoted = !quoted;
                        }
                        slashes = 0;
                    }
                    ' ' | '\t' if !quoted => break,
                    _ => {
                        arg.extend(std::iter::repeat_n('\\', slashes));
                        arg.push(c);
                        slashes = 0;
                    }
                }
                chars.next();
            }
            arg.extend(std::iter::repeat_n('\\', slashes));
            out.push(arg);
        }
    }

    #[test]
    fn quote_arg_round_trips() {
        for s in [r"C:\Temp\ünï 漢字 dir", r"\\server\share\a b", r"C:\", r"C:\a b\", r#"a"b"#, r#"a\"b"#, "plain", "", r"C:\x\\"] {
            assert_eq!(argv(&quote_arg(s)), vec![s.to_string()], "{s}");
        }
    }

    #[test]
    fn launch_commands() {
        let exe = Path::new(r"X:\bin\m.exe");
        let args = |p, f| launch_command(p, f, exe).map(|l| l.args);
        assert_eq!(args(Provider::Arke, Some(r"C:\a b\")), Some(r#"--new-window "C:\a b\\""#.into()));
        assert_eq!(argv(&args(Provider::Arke, Some(r"\\server\share\a b")).unwrap()), vec!["--new-window", r"\\server\share\a b"]);
        assert_eq!(argv(&args(Provider::Arke, Some(r"C:\Temp\ünï 漢字 dir")).unwrap())[1], r"C:\Temp\ünï 漢字 dir");
        assert_eq!(args(Provider::Arke, None), Some("--new-window".into()));
        assert_eq!(args(Provider::Explorer, Some(r"C:\")), Some(r"C:\".into()));
        assert_eq!(args(Provider::Explorer, Some(r"C:\Some Dir\")), Some(r#""C:\Some Dir""#.into()));
        assert_eq!(args(Provider::Explorer, None), Some(String::new()));
        assert_eq!(args(Provider::Files, Some(r"D:\a b")), Some(r#"-Directory "D:\a b""#.into()));
        assert_eq!(args(Provider::Files, None), Some(String::new()));
        assert_eq!(args(Provider::DirectoryOpus, Some(r"\\srv\share\x,y")), Some(r#"/open "\\srv\share\x,y""#.into()));
        assert_eq!(args(Provider::DirectoryOpus, None), None);
        assert_eq!(args(Provider::TotalCommander, Some(r"D:\Letters to Mr. Smith")), Some(r#"/N /L="D:\Letters to Mr. Smith""#.into()));
        assert_eq!(args(Provider::TotalCommander, Some(r"D:\")), Some(r"/N /L=D:\".into()));
        assert_eq!(args(Provider::TotalCommander, None), Some("/N".into()));
        assert_eq!(launch_command(Provider::Arke, None, exe).unwrap().program, exe);
    }

    #[test]
    fn arke_state_gives_only_the_asked_windows_active_folder() {
        let reply = r#"{"v":1,"windows":[
            {"hwnd":"0x1A2B3C","active":true,"tabs":[
                {"active":false,"panes":[{"active":true,"location":{"kind":"folder","path":"D:\\Old"}}]},
                {"active":true,"panes":[
                    {"active":true,"location":{"kind":"folder","path":"D:\\Wörk \"x\" \u6f22"}},
                    {"active":false,"location":{"kind":"folder","path":"E:\\Backup"}}]}]},
            {"hwnd":"0x2000","active":false,"tabs":[{"active":true,"panes":[{"active":true,"location":{"kind":"home"}}]}]},
            {"hwnd":"0x3000","active":false,"tabs":[{"active":true,"panes":[{"active":true,"location":{"kind":"remote","url":"sftp://h/x"}}]}]}
        ]}"#;
        assert_eq!(arke_active_folder(reply, 0x1A2B3C).as_deref(), Some("D:\\Wörk \"x\" 漢"));
        assert_eq!(arke_active_folder(reply, 0x2000), None);
        assert_eq!(arke_active_folder(reply, 0x3000), None);
        assert_eq!(arke_active_folder(reply, 0x4000), None);
        assert_eq!(arke_active_folder(r#"{"v":2,"windows":[]}"#, 0x1A2B3C), None);
        assert_eq!(arke_active_folder("not json", 1), None);
        // Two active tabs: unclear which one, so no folder.
        let two = r#"{"v":1,"windows":[{"hwnd":"0x10","tabs":[
            {"active":true,"panes":[{"active":true,"location":{"kind":"folder","path":"A:\\"}}]},
            {"active":true,"panes":[{"active":true,"location":{"kind":"folder","path":"B:\\"}}]}]}]}"#;
        assert_eq!(arke_active_folder(two, 0x10), None);
    }

    #[test]
    fn tabs_share_a_frame_and_only_the_active_one_names_the_folder() {
        let b = |frame: usize, window: usize, folder: &str| Browser { frame: id(frame), window: window as HWND, folder: Some(folder.into()) };
        let frames = frames_of(
            vec![b(1, 11, "X:\\one"), b(1, 12, "X:\\two"), b(2, 2, "X:\\solo"), b(3, 31, "X:\\a"), b(3, 32, "X:\\b")],
            |frame| match frame as usize {
                1 => Some(12 as HWND),
                _ => None, // frame 3: active tab unknown
            },
            |_| true,
        );
        assert_eq!(frames.len(), 3);
        assert_eq!((frames[0].tabs, frames[0].folder.as_deref()), (2, Some("X:\\two")));
        assert_eq!((frames[1].tabs, frames[1].folder.as_deref()), (1, Some("X:\\solo")));
        assert_eq!((frames[2].tabs, frames[2].folder.as_deref()), (2, None));
    }

    #[test]
    fn assess_finds_the_one_new_frame() {
        let before = [frame(1, 1, Some("X:\\a"))];
        let now = [frame(1, 1, Some("X:\\a")), frame(2, 1, None)];
        assert_eq!(assess(&before, &now, Want::Any), Progress::Done(Opened::Window { window: id(2), folder: FolderCheck::Default }));
        // Single-instance managers open the new window in their old process.
        let forwarded = [frame(1, 0, None), Frame { id: WindowId { hwnd: 7 as HWND, ..id(1) }, ..frame(1, 0, None) }];
        assert_eq!(assess(&[frame(1, 0, None)], &forwarded, Want::Any), Progress::Done(Opened::Window { window: forwarded[1].id, folder: FolderCheck::Default }));
    }

    #[test]
    fn assess_waits_for_the_new_frame_to_navigate() {
        let before = [frame(1, 1, Some("X:\\a"))];
        let loading = [frame(1, 1, Some("X:\\a")), frame(2, 1, None)];
        assert_eq!(assess(&before, &loading, Want::Folder("X:\\a")), Progress::Waiting);
        let there = [frame(1, 1, Some("X:\\a")), frame(2, 1, Some("x:\\A\\"))];
        assert_eq!(assess(&before, &there, Want::Folder("X:\\a")), Progress::Done(Opened::Window { window: id(2), folder: FolderCheck::Confirmed }));
    }

    #[test]
    fn a_default_explorer_window_showing_a_folder_is_not_taken() {
        let before = [frame(1, 1, None)];
        let users = [frame(1, 1, None), frame(2, 1, Some("X:\\mine"))];
        assert_eq!(assess(&before, &users, Want::NoFolder), Progress::Waiting);
        assert_eq!(assess_final(&before, &users), Opened::Ambiguous);
        let home = [frame(1, 1, None), frame(2, 1, None)];
        assert_eq!(assess(&before, &home, Want::NoFolder), Progress::Done(Opened::Window { window: id(2), folder: FolderCheck::Default }));
    }

    #[test]
    fn assess_leaves_tabs_and_crowds_alone() {
        let before = [frame(1, 1, Some("X:\\a"))];
        let tabbed = [frame(1, 2, Some("X:\\a"))];
        assert_eq!(assess(&before, &tabbed, Want::Folder("X:\\a")), Progress::Done(Opened::Tab { frame: id(1) }));
        let two = [frame(1, 1, None), frame(2, 1, None), frame(3, 1, None)];
        assert_eq!(assess(&before, &two, Want::Any), Progress::Done(Opened::Ambiguous));
    }

    #[test]
    fn assess_ignores_hidden_frames_and_recycled_handles() {
        let before = [frame(1, 1, None)];
        let hidden = [frame(1, 1, None), Frame { shown: false, ..frame(2, 1, None) }];
        assert_eq!(assess(&before, &hidden, Want::Any), Progress::Waiting);
        // Same HWND, new owner thread: a different window.
        let recycled = Frame { id: WindowId { tid: 99, ..id(1) }, ..frame(1, 1, None) };
        assert_eq!(assess(&before, &[recycled.clone()], Want::Any), Progress::Done(Opened::Window { window: recycled.id, folder: FolderCheck::Default }));
        // A closed frame is not a change.
        assert_eq!(assess(&before, &[], Want::Any), Progress::Waiting);
    }

    #[test]
    fn final_assessment_never_claims_a_mismatched_window() {
        let before = [frame(1, 1, None)];
        assert_eq!(assess_final(&before, &[frame(1, 1, None), frame(2, 1, Some("X:\\other"))]), Opened::Ambiguous);
        assert_eq!(assess_final(&before, &before), Opened::TimedOut);
    }

    struct Mock {
        script: Vec<Option<Vec<Frame>>>,
        /// What each `read_folder` answers, in turn (the last one repeats).
        answers: Vec<Option<&'static str>>,
        /// How long each `read_folder` takes.
        ask_cost: Duration,
        asked: Vec<WindowId>,
        source_ok: bool,
        launched: Vec<Launch>,
        launch_ok: bool,
        cancel_after: Option<(usize, Arc<AtomicBool>)>,
        looks: usize,
        clock: Duration,
    }

    impl Mock {
        fn new(script: Vec<Option<Vec<Frame>>>) -> Self {
            Mock {
                script,
                answers: vec![None],
                ask_cost: Duration::from_millis(5),
                asked: Vec::new(),
                source_ok: true,
                launched: Vec::new(),
                launch_ok: true,
                cancel_after: None,
                looks: 0,
                clock: Duration::ZERO,
            }
        }
    }

    impl Shell for Mock {
        fn frames(&mut self) -> Option<Vec<Frame>> {
            let i = self.looks.min(self.script.len() - 1);
            self.looks += 1;
            if let Some((n, flag)) = &self.cancel_after {
                if self.looks > *n {
                    flag.store(true, Ordering::Release);
                }
            }
            self.script[i].clone()
        }

        fn read_folder(&mut self, window: WindowId) -> Option<String> {
            let answer = self.answers[self.asked.len().min(self.answers.len() - 1)];
            self.asked.push(window);
            self.clock += self.ask_cost;
            answer.map(String::from)
        }

        fn source_ok(&mut self) -> bool {
            self.source_ok
        }

        fn launch(&mut self, launch: &Launch) -> bool {
            self.launched.push(launch.clone());
            self.launch_ok
        }

        fn wait(&mut self, d: Duration) {
            self.clock += d;
        }

        fn elapsed(&mut self) -> Duration {
            self.clock
        }
    }

    fn plan(provider: Provider, folder: Option<&str>) -> Plan<'_> {
        Plan::new(provider, launch_command(provider, folder, Path::new(r"X:\m.exe")).unwrap(), folder)
    }

    #[test]
    fn run_opens_and_finds_the_window() {
        let before = vec![frame(1, 1, Some("X:\\a"))];
        let mut shell = Mock::new(vec![
            Some(before.clone()),
            Some(before.clone()),
            None, // a failed look is skipped
            Some(vec![frame(1, 1, Some("X:\\a")), frame(2, 1, None)]),
            Some(vec![frame(1, 1, Some("X:\\a")), frame(2, 1, Some("X:\\a"))]),
        ]);
        let cancel = AtomicBool::new(false);
        assert_eq!(run(&mut shell, &plan(Provider::Explorer, Some("X:\\a")), &cancel), Opened::Window { window: id(2), folder: FolderCheck::Confirmed });
        assert_eq!(shell.launched.len(), 1);
        assert_eq!(shell.launched[0].args, r#""X:\a""#);
        assert!(shell.asked.is_empty(), "Explorer frames carry their folders");
    }

    /// Arke, one window open before, one new one after.
    fn arke(answers: Vec<Option<&'static str>>) -> Mock {
        let mut shell = Mock::new(vec![Some(vec![frame(1, 0, None)]), Some(vec![frame(1, 0, None), frame(2, 0, None)])]);
        shell.answers = answers;
        shell
    }

    #[test]
    fn arke_window_counts_once_it_shows_the_folder() {
        let cancel = AtomicBool::new(false);
        let mut shell = arke(vec![Some("d:\\W\\")]);
        assert_eq!(run(&mut shell, &plan(Provider::Arke, Some("D:\\w")), &cancel), Opened::Window { window: id(2), folder: FolderCheck::Confirmed });
        assert_eq!(shell.asked, vec![id(2)], "only the new window is asked");
    }

    #[test]
    fn arke_window_is_waited_for_while_it_navigates() {
        let cancel = AtomicBool::new(false);
        let mut shell = arke(vec![None, Some("C:\\Users\\u"), Some("D:\\w")]);
        assert_eq!(run(&mut shell, &plan(Provider::Arke, Some("D:\\w")), &cancel), Opened::Window { window: id(2), folder: FolderCheck::Confirmed });
        assert_eq!(shell.asked.len(), 3);
    }

    #[test]
    fn arke_window_showing_another_folder_is_not_taken() {
        let cancel = AtomicBool::new(false);
        let mut shell = arke(vec![Some("E:\\elsewhere")]);
        assert_eq!(run(&mut shell, &plan(Provider::Arke, Some("D:\\w")), &cancel), Opened::Ambiguous);
        assert!(shell.clock >= ARKE_DEADLINE && shell.clock < ARKE_DEADLINE + Duration::from_secs(2));
    }

    #[test]
    fn arke_window_that_never_answers_is_not_taken_and_the_wait_stays_bounded() {
        let cancel = AtomicBool::new(false);
        let mut shell = arke(vec![None]);
        shell.ask_cost = Duration::from_millis(ARKE_ASK_MS as u64); // every question times out
        assert_eq!(run(&mut shell, &plan(Provider::Arke, Some("D:\\w")), &cancel), Opened::Ambiguous);
        assert!(shell.clock < ARKE_DEADLINE + Duration::from_millis(ARKE_ASK_MS as u64 + 200));
        assert!(shell.asked.len() <= 10);
    }

    #[test]
    fn two_new_arke_windows_are_ambiguous_without_asking() {
        let cancel = AtomicBool::new(false);
        let mut shell = Mock::new(vec![Some(vec![frame(1, 0, None)]), Some(vec![frame(1, 0, None), frame(2, 0, None), frame(3, 0, None)])]);
        shell.answers = vec![Some("D:\\w")];
        assert_eq!(run(&mut shell, &plan(Provider::Arke, Some("D:\\w")), &cancel), Opened::Ambiguous);
        assert!(shell.asked.is_empty());
    }

    #[test]
    fn arke_default_window_needs_no_question() {
        let cancel = AtomicBool::new(false);
        let mut shell = arke(vec![None]);
        assert_eq!(run(&mut shell, &plan(Provider::Arke, None), &cancel), Opened::Window { window: id(2), folder: FolderCheck::Default });
        assert!(shell.asked.is_empty());
    }

    #[test]
    fn managers_that_cant_report_their_folder_say_so() {
        let cancel = AtomicBool::new(false);
        for p in [Provider::TotalCommander, Provider::DirectoryOpus, Provider::Files] {
            let mut shell = Mock::new(vec![Some(vec![]), Some(vec![frame(2, 0, None)])]);
            assert_eq!(run(&mut shell, &plan(p, Some("D:\\w")), &cancel), Opened::Window { window: id(2), folder: FolderCheck::Unverified }, "{p:?}");
        }
        let mut shell = Mock::new(vec![Some(vec![]), Some(vec![frame(2, 0, None)])]);
        assert_eq!(run(&mut shell, &plan(Provider::TotalCommander, None), &cancel), Opened::Window { window: id(2), folder: FolderCheck::Default });
    }

    #[test]
    fn a_source_gone_before_launch_opens_nothing() {
        let cancel = AtomicBool::new(false);
        let mut shell = arke(vec![Some("D:\\w")]);
        shell.source_ok = false;
        assert_eq!(run(&mut shell, &plan(Provider::Arke, Some("D:\\w")), &cancel), Opened::SourceGone);
        assert!(shell.launched.is_empty());
    }

    #[test]
    fn run_refuses_files_when_a_files_window_is_open() {
        let cancel = AtomicBool::new(false);
        let mut busy = Mock::new(vec![Some(vec![frame(1, 0, None)])]);
        assert_eq!(run(&mut busy, &plan(Provider::Files, Some("D:\\w")), &cancel), Opened::Unsupported);
        assert!(busy.launched.is_empty());
        let mut idle = Mock::new(vec![Some(vec![]), Some(vec![frame(3, 0, None)])]);
        assert_eq!(run(&mut idle, &plan(Provider::Files, None), &cancel), Opened::Window { window: id(3), folder: FolderCheck::Default });
    }

    #[test]
    fn run_times_out_cancels_and_fails() {
        let still = vec![frame(1, 1, None)];
        let cancel = AtomicBool::new(false);
        let p = plan(Provider::Explorer, None);
        let mut idle = Mock::new(vec![Some(still.clone())]);
        assert_eq!(run(&mut idle, &p, &cancel), Opened::TimedOut);
        assert!(idle.clock >= DEADLINE && idle.clock < DEADLINE + POLL * 2);

        assert_eq!(run(&mut Mock::new(vec![None]), &p, &cancel), Opened::Failed);
        let mut refused = Mock::new(vec![Some(still.clone())]);
        refused.launch_ok = false;
        assert_eq!(run(&mut refused, &p, &cancel), Opened::Failed);

        let flag = Arc::new(AtomicBool::new(false));
        let mut cancelled = Mock::new(vec![Some(still.clone())]);
        cancelled.cancel_after = Some((2, flag.clone()));
        assert_eq!(run(&mut cancelled, &p, &flag), Opened::Cancelled);
        assert!(cancelled.looks < 5);

        let pre = AtomicBool::new(true);
        let mut never = Mock::new(vec![Some(still)]);
        assert_eq!(run(&mut never, &p, &pre), Opened::Cancelled);
        assert!(never.launched.is_empty());
    }
    #[test]
    fn cancelled_requests_keep_no_result() {
        let id = 4_000_000;
        let flag = Arc::new(AtomicBool::new(false));
        with_requests(|r| {
            r.insert(id, Request { cancel: flag.clone(), result: None });
        });
        assert_eq!(take_result(id), None); // still running
        cancel(id);
        assert!(flag.load(Ordering::Acquire));
        assert_eq!(take_result(id), None);
    }
}
