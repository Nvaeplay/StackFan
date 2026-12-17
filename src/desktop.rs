//! Which virtual desktop a window is on, through the shell's documented
//! IVirtualDesktopManager. windows-sys has no COM method wrappers, so its
//! vtable is declared by hand, like the shell's in `shell`.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{BOOL, HWND};
use windows_sys::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows_sys::Win32::UI::WindowsAndMessaging::IsWindow;
use windows_sys::core::{GUID, HRESULT};

use crate::shell::IUnknownVtbl;

const CLSID_VIRTUAL_DESKTOP_MANAGER: GUID = GUID::from_u128(0xaa509086_5ca9_4c25_8f95_589d3c07b48a);
const IID_IVIRTUAL_DESKTOP_MANAGER: GUID = GUID::from_u128(0xa5cd92ff_29be_454c_8d04_d82879fb3f1b);

#[repr(C)]
struct IVirtualDesktopManagerVtbl {
    base: IUnknownVtbl,
    is_window_on_current_virtual_desktop: unsafe extern "system" fn(*mut c_void, HWND, *mut BOOL) -> HRESULT,
    get_window_desktop_id: unsafe extern "system" fn(*mut c_void, HWND, *mut GUID) -> HRESULT,
    move_window_to_desktop: usize,
}

thread_local! {
    /// The manager, made on first use. Dropped after a failed call (Explorer
    /// restarted, say) so the next call makes a new one.
    static MANAGER: Cell<*mut c_void> = const { Cell::new(null_mut()) };
}

fn manager() -> Option<*mut c_void> {
    let m = MANAGER.get();
    if !m.is_null() {
        return Some(m);
    }
    let mut obj: *mut c_void = null_mut();
    let hr = unsafe {
        CoCreateInstance(&CLSID_VIRTUAL_DESKTOP_MANAGER, null_mut(), CLSCTX_ALL, &IID_IVIRTUAL_DESKTOP_MANAGER, &mut obj)
    };
    if hr < 0 || obj.is_null() {
        return None;
    }
    MANAGER.set(obj);
    Some(obj)
}

fn forget_manager() {
    let m = MANAGER.replace(null_mut());
    if !m.is_null() {
        unsafe { ((**(m as *mut *const IUnknownVtbl)).release)(m) };
    }
}

/// Whether `hwnd` is on the current virtual desktop: Some(true) for windows
/// shown here (minimized ones and those pinned to all desktops included),
/// Some(false) for windows on another desktop, None when Windows can't say
/// (a closed window, no manager).
///
/// The manager answers yes for windows it doesn't track, a closed one
/// included, so a yes also needs the window to exist and DWM not to hide
/// it (windows on other desktops are cloaked, minimized ones too).
pub fn on_current(hwnd: HWND) -> Option<bool> {
    if unsafe { IsWindow(hwnd) } == 0 {
        return None;
    }
    let here = ask(hwnd)?;
    Some(here && !crate::win::is_cloaked(hwnd))
}

/// The manager's own answer.
fn ask(hwnd: HWND) -> Option<bool> {
    let m = manager()?;
    let mut here: BOOL = 0;
    let hr = unsafe {
        let vtbl = &**(m as *mut *const IVirtualDesktopManagerVtbl);
        (vtbl.is_window_on_current_virtual_desktop)(m, hwnd, &mut here)
    };
    if hr < 0 {
        // A closed window fails with E_INVALIDARG; anything else may mean the
        // manager is gone.
        const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
        if hr != E_INVALIDARG {
            forget_manager();
        }
        return None;
    }
    Some(here != 0)
}

/// Whether an app with windows whose desktops are `answers` has a window on
/// the current desktop. Only a definite yes counts: windows Windows can't
/// place, or that are only on other desktops, don't.
pub fn any_here(answers: impl IntoIterator<Item = Option<bool>>) -> bool {
    answers.into_iter().any(|a| a == Some(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_definite_yes_counts() {
        assert!(!any_here([]));
        assert!(!any_here([None, None]));
        assert!(!any_here([Some(false), None]));
        assert!(any_here([Some(false), Some(true), None]));
    }

    /// Asks Windows about windows of this test's own, created off-screen and
    /// never activated: shown, minimized, then destroyed.
    /// `cargo test desktop_membership_of_own_windows -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn desktop_membership_of_own_windows() {
        use std::ptr::null;
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, ShowWindow, WS_OVERLAPPEDWINDOW,
        };
        crate::shell::init();
        let class = crate::win::wide("STATIC");
        let title = crate::win::wide("StackFan desktop test");
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPEDWINDOW,
                -32000,
                -32000,
                200,
                120,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        assert!(!hwnd.is_null());
        unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        let id = |hwnd| unsafe {
            let m = manager().unwrap();
            let mut g: GUID = std::mem::zeroed();
            let hr = ((**(m as *mut *const IVirtualDesktopManagerVtbl)).get_window_desktop_id)(m, hwnd, &mut g);
            (hr, g.data1 != 0 || g.data2 != 0)
        };
        println!("desktop id of the shown window: {:?}", id(hwnd));
        let shown = on_current(hwnd);
        unsafe { ShowWindow(hwnd, SW_SHOWMINNOACTIVE) };
        let minimized = on_current(hwnd);
        unsafe { DestroyWindow(hwnd) };
        let closed = (ask(hwnd), on_current(hwnd));
        // The manager survives a closed window's failure.
        assert!(!MANAGER.get().is_null());
        let started = std::time::Instant::now();
        for _ in 0..100 {
            on_current(hwnd);
        }
        let each = started.elapsed().as_secs_f64() * 1e6 / 100.0;
        println!("desktop id of the closed window: {:?}", id(hwnd));
        println!("shown {shown:?}, minimized {minimized:?}, closed (manager, ours) {closed:?}; {each:.1} us a query");
        assert_eq!((shown, minimized, closed.1), (Some(true), Some(true), None));
    }
}
