//! Explorer windows for the recursive split: which windows count as a file
//! browser, which folder an Explorer window shows, and opening a new,
//! independent Explorer window and finding its top-level HWND.
//!
//! Everything that talks to Explorer goes through documented shell interfaces:
//! IShellWindows lists the open browsers; each one's IServiceProvider hands out
//! its IShellBrowser (SID_STopLevelBrowser), whose active IShellView gives the
//! folder through IFolderView/IPersistFolder2. windows-sys has no COM method
//! wrappers, so the few vtable slots used are called by index (see `slot`).
//!
//! Contract (shared with the launcher integration):
//! - `classify` / `is_explorer` are cheap and synchronous (no COM); fine on the
//!   UI thread.
//! - `folder_of` makes cross-process COM calls into Explorer; call it off the UI
//!   thread. `open_async` does all its COM work on its own worker thread.
//! - `open_async` posts `msg` to `notify` with wparam = request id and lparam =
//!   the new frame's HWND for `Opened::Window`, 0 otherwise; `take_result` then
//!   gives the full outcome. Only `Opened::Window` is a window StackFan may move.
//! - Opens are serialized, so the before/after comparison of one open never
//!   sees another's window.
//!
//! Paths never go to the log, and nothing here sends input to other windows.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, transmute_copy, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, RPC_E_CHANGED_MODE, WPARAM};
use windows_sys::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::System::Variant::{VARIANT, VT_I4};
use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
use windows_sys::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW, SHGetNameFromIDList, SIGDN_FILESYSPATH, ShellExecuteExW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetWindow, GetWindowLongPtrW,
    GetWindowThreadProcessId, IsWindow, IsWindowVisible, PostMessageW, SW_SHOWNORMAL, WS_CHILD, WS_EX_TOOLWINDOW,
};
use windows_sys::core::{GUID, HRESULT, PWSTR};

use crate::log;
use crate::win::{class_name, is_cloaked, wide};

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
const POLLS: u32 = 50;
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    /// A top-level File Explorer frame. Its tabs share this one HWND.
    Explorer,
    /// Any other ordinary top-level app window.
    App,
}

/// Whether a window can take part in the split, and as what. None for the
/// taskbars, the desktop, dialogs, owned popups, child and tool windows,
/// hidden or cloaked windows and StackFan's own windows.
pub fn classify(hwnd: HWND) -> Option<Source> {
    let id = WindowId::of(hwnd)?;
    let looks = Looks {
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

pub fn is_explorer(hwnd: HWND) -> bool {
    classify(hwnd) == Some(Source::Explorer)
}

/// What `classify` reads from a window.
struct Looks {
    class: String,
    top_level: bool,
    owned: bool,
    child: bool,
    tool: bool,
    shown: bool,
    own_process: bool,
}

impl Looks {
    fn source(&self) -> Option<Source> {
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
        Some(if is_frame_class(&self.class) { Source::Explorer } else { Source::App })
    }
}

fn is_frame_class(class: &str) -> bool {
    class == "CabinetWClass" || class == "ExploreWClass"
}

/// The filesystem folder shown in the active tab of Explorer frame `hwnd`.
/// None for other windows, for virtual locations without a path (This PC,
/// Home, libraries, search results, Control Panel, inside zip files), and when
/// the active tab can't be told apart. Blocks on Explorer: not for the UI thread.
pub fn folder_of(hwnd: HWND) -> Option<String> {
    let id = WindowId::of(hwnd)?;
    if !is_frame_class(&class_name(hwnd)) {
        return None;
    }
    let _com = ComInit::new();
    let frames = snapshot()?;
    frames.into_iter().find(|f| f.id == id)?.folder
}

/// One Explorer frame as seen in one look at IShellWindows.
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

/// How an open turned out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Opened {
    /// A brand-new Explorer frame. `same_folder`: it shows the source
    /// window's folder (false when a default Explorer window was asked for).
    Window { window: WindowId, same_folder: bool },
    /// Explorer opened a tab inside a window the user already had. Not ours
    /// to move.
    Tab { frame: WindowId },
    /// More than one new frame appeared, or the new one shows another folder:
    /// it may be the user's. Not ours to move.
    Ambiguous,
    TimedOut,
    Cancelled,
    Failed,
}

/// Where one look at the frames leaves an open.
#[derive(Debug, PartialEq)]
pub(crate) enum Progress {
    Waiting,
    Done(Opened),
}

/// Compares the frames before the open with the frames now. `want` is the
/// folder asked for (None for a default window).
pub(crate) fn assess(before: &[Frame], now: &[Frame], want: Option<&str>) -> Progress {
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
            None => Progress::Done(Opened::Window { window: f.id, same_folder: false }),
            // A new window can show up before it has navigated; wait for its folder.
            Some(w) if f.folder.as_deref().is_some_and(|got| same_path(got, w)) => {
                Progress::Done(Opened::Window { window: f.id, same_folder: true })
            }
            Some(_) => Progress::Waiting,
        },
        _ => Progress::Done(Opened::Ambiguous),
    }
}

/// What a frame look-up ends with once the time is up.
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
    fn frames(&mut self) -> Option<Vec<Frame>>;
    fn launch(&mut self, folder: Option<&str>) -> bool;
    fn wait(&mut self, d: Duration);
}

/// Opens a window and waits for it: look, launch, then look again every POLL
/// until it can tell, the time is up, or `cancel` is set.
pub(crate) fn run(shell: &mut impl Shell, want: Option<&str>, cancel: &AtomicBool, polls: u32) -> Opened {
    let Some(before) = shell.frames() else { return Opened::Failed };
    if cancel.load(Ordering::Acquire) {
        return Opened::Cancelled;
    }
    if !shell.launch(want) {
        return Opened::Failed;
    }
    let mut last = None;
    for _ in 0..polls {
        shell.wait(POLL);
        if cancel.load(Ordering::Acquire) {
            return Opened::Cancelled;
        }
        let Some(now) = shell.frames() else { continue };
        if let Progress::Done(opened) = assess(&before, &now, want) {
            return opened;
        }
        last = Some(now);
    }
    last.map_or(Opened::TimedOut, |now| assess_final(&before, &now))
}

struct LiveShell;

impl Shell for LiveShell {
    fn frames(&mut self) -> Option<Vec<Frame>> {
        snapshot()
    }

    fn launch(&mut self, folder: Option<&str>) -> bool {
        launch_explorer(folder)
    }

    fn wait(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// Starts %WINDIR%\explorer.exe, on `folder` or on its default location.
/// Named explicitly so a replacement file manager registered for folders
/// doesn't take the open.
fn launch_explorer(folder: Option<&str>) -> bool {
    let mut dir = [0u16; 260];
    let n = unsafe { GetWindowsDirectoryW(dir.as_mut_ptr(), dir.len() as u32) } as usize;
    if n == 0 || n >= dir.len() {
        return false;
    }
    let exe = wide(&format!("{}\\explorer.exe", String::from_utf16_lossy(&dir[..n])));
    let params = folder.map(|f| wide(&explorer_argument(f)));
    let verb = wide("open");
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: verb.as_ptr(),
        lpFile: exe.as_ptr(),
        lpParameters: params.as_ref().map_or(null(), |p| p.as_ptr()),
        nShow: SW_SHOWNORMAL,
        ..unsafe { zeroed() }
    };
    unsafe { ShellExecuteExW(&mut info) != 0 }
}

/// The command-line argument for opening `folder`: quoted, without a trailing
/// backslash that would escape the closing quote, except for drive roots,
/// which can't hold spaces and need theirs.
pub(crate) fn explorer_argument(folder: &str) -> String {
    let trimmed = folder.trim_end_matches('\\');
    if trimmed.len() == 2 && trimmed.ends_with(':') {
        format!("{trimmed}\\")
    } else {
        format!("\"{trimmed}\"")
    }
}

struct Request {
    cancel: Arc<AtomicBool>,
    result: Option<Opened>,
}

static NEXT_ID: AtomicU32 = AtomicU32::new(1);
static REQUESTS: Mutex<Option<HashMap<u32, Request>>> = Mutex::new(None);
/// Held for a whole open, so two opens never watch for windows at once.
static OPENING: Mutex<()> = Mutex::new(());

/// Opens a new Explorer window for `source` on a worker thread: the active
/// folder of an Explorer source when it has one, otherwise a default Explorer
/// window. Posts `msg` to `notify` when done (wparam = the returned id, lparam
/// = the new frame's HWND, or 0 unless the outcome is `Opened::Window`), then
/// `take_result` has the outcome.
pub fn open_async(source: HWND, notify: HWND, msg: u32) -> u32 {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed).max(1);
    let cancel = Arc::new(AtomicBool::new(false));
    with_requests(|r| {
        r.insert(id, Request { cancel: cancel.clone(), result: None });
    });
    let (source, notify) = (source as usize, notify as usize);
    std::thread::spawn(move || {
        let opened = open_now(source as HWND, &cancel);
        log!("explorer open #{id}: {}", outcome_name(&opened));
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

fn open_now(source: HWND, cancel: &AtomicBool) -> Opened {
    let _one_at_a_time = OPENING.lock().unwrap_or_else(|e| e.into_inner());
    if cancel.load(Ordering::Acquire) {
        return Opened::Cancelled;
    }
    let Some(kind) = classify(source) else { return Opened::Failed };
    let _com = ComInit::new();
    let want = match kind {
        Source::Explorer => folder_of(source),
        Source::App => None,
    };
    run(&mut LiveShell, want.as_deref(), cancel, POLLS)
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
        Opened::Window { same_folder: true, .. } => "new window, same folder",
        Opened::Window { same_folder: false, .. } => "new default window",
        Opened::Tab { .. } => "opened as a tab, left alone",
        Opened::Ambiguous => "ambiguous, left alone",
        Opened::TimedOut => "timed out",
        Opened::Cancelled => "cancelled",
        Opened::Failed => "failed",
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

    #[test]
    fn classify_rejects_shell_surfaces_and_dialogs() {
        let base = || Looks {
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
        assert_eq!(Looks { class: "CabinetWClass".into(), ..base() }.source(), Some(Source::Explorer));
        assert_eq!(Looks { class: "Chrome_WidgetWin_1".into(), ..base() }.source(), Some(Source::App));
        let explorer = || Looks { class: "CabinetWClass".into(), ..base() };
        assert_eq!(Looks { owned: true, ..explorer() }.source(), None);
        assert_eq!(Looks { top_level: false, ..explorer() }.source(), None);
        assert_eq!(Looks { child: true, ..explorer() }.source(), None);
        assert_eq!(Looks { tool: true, ..explorer() }.source(), None);
        assert_eq!(Looks { shown: false, ..explorer() }.source(), None);
        assert_eq!(Looks { own_process: true, ..explorer() }.source(), None);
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
        assert_eq!(assess(&before, &now, None), Progress::Done(Opened::Window { window: id(2), same_folder: false }));
    }

    #[test]
    fn assess_waits_for_the_new_frame_to_navigate() {
        let before = [frame(1, 1, Some("X:\\a"))];
        let loading = [frame(1, 1, Some("X:\\a")), frame(2, 1, None)];
        assert_eq!(assess(&before, &loading, Some("X:\\a")), Progress::Waiting);
        let there = [frame(1, 1, Some("X:\\a")), frame(2, 1, Some("x:\\A\\"))];
        assert_eq!(assess(&before, &there, Some("X:\\a")), Progress::Done(Opened::Window { window: id(2), same_folder: true }));
    }

    #[test]
    fn assess_leaves_tabs_and_crowds_alone() {
        let before = [frame(1, 1, Some("X:\\a"))];
        let tabbed = [frame(1, 2, Some("X:\\a"))];
        assert_eq!(assess(&before, &tabbed, Some("X:\\a")), Progress::Done(Opened::Tab { frame: id(1) }));
        let two = [frame(1, 1, None), frame(2, 1, None), frame(3, 1, None)];
        assert_eq!(assess(&before, &two, None), Progress::Done(Opened::Ambiguous));
    }

    #[test]
    fn assess_ignores_hidden_frames_and_recycled_handles() {
        let before = [frame(1, 1, None)];
        let hidden = [frame(1, 1, None), Frame { shown: false, ..frame(2, 1, None) }];
        assert_eq!(assess(&before, &hidden, None), Progress::Waiting);
        // Same HWND, new owner thread: a different window.
        let recycled = Frame { id: WindowId { tid: 99, ..id(1) }, ..frame(1, 1, None) };
        assert_eq!(assess(&before, &[recycled.clone()], None), Progress::Done(Opened::Window { window: recycled.id, same_folder: false }));
        // A closed frame is not a change.
        assert_eq!(assess(&before, &[], None), Progress::Waiting);
    }

    #[test]
    fn final_assessment_never_claims_a_mismatched_window() {
        let before = [frame(1, 1, None)];
        assert_eq!(assess_final(&before, &[frame(1, 1, None), frame(2, 1, Some("X:\\other"))]), Opened::Ambiguous);
        assert_eq!(assess_final(&before, &before), Opened::TimedOut);
    }

    struct Mock {
        script: Vec<Option<Vec<Frame>>>,
        launched: Vec<Option<String>>,
        launch_ok: bool,
        cancel_after: Option<(usize, Arc<AtomicBool>)>,
        looks: usize,
    }

    impl Mock {
        fn new(script: Vec<Option<Vec<Frame>>>) -> Self {
            Mock { script, launched: Vec::new(), launch_ok: true, cancel_after: None, looks: 0 }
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

        fn launch(&mut self, folder: Option<&str>) -> bool {
            self.launched.push(folder.map(String::from));
            self.launch_ok
        }

        fn wait(&mut self, _: Duration) {}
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
        assert_eq!(run(&mut shell, Some("X:\\a"), &cancel, 10), Opened::Window { window: id(2), same_folder: true });
        assert_eq!(shell.launched, vec![Some("X:\\a".to_string())]);
    }

    #[test]
    fn run_times_out_cancels_and_fails() {
        let still = vec![frame(1, 1, None)];
        let cancel = AtomicBool::new(false);
        assert_eq!(run(&mut Mock::new(vec![Some(still.clone())]), None, &cancel, 5), Opened::TimedOut);

        assert_eq!(run(&mut Mock::new(vec![None]), None, &cancel, 5), Opened::Failed);
        let mut refused = Mock::new(vec![Some(still.clone())]);
        refused.launch_ok = false;
        assert_eq!(run(&mut refused, None, &cancel, 5), Opened::Failed);

        let flag = Arc::new(AtomicBool::new(false));
        let mut cancelled = Mock::new(vec![Some(still.clone())]);
        cancelled.cancel_after = Some((2, flag.clone()));
        assert_eq!(run(&mut cancelled, None, &flag, 50), Opened::Cancelled);
        assert!(cancelled.looks < 50);

        let pre = AtomicBool::new(true);
        let mut never = Mock::new(vec![Some(still)]);
        assert_eq!(run(&mut never, None, &pre, 5), Opened::Cancelled);
        assert!(never.launched.is_empty());
    }

    #[test]
    fn explorer_argument_quotes_paths_and_keeps_roots() {
        assert_eq!(explorer_argument("X:\\"), "X:\\");
        assert_eq!(explorer_argument("X:\\Some Dir\\"), "\"X:\\Some Dir\"");
        assert_eq!(explorer_argument("\\\\server\\share\\a,b"), "\"\\\\server\\share\\a,b\"");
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
