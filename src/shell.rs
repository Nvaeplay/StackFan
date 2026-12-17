//! Shell helpers: app icons at any size and display names, through the shell's
//! COM interfaces. windows-sys has no COM method wrappers, so the two vtables
//! used here are declared by hand.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::SIZE;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DIBSECTION,
    DeleteDC, DeleteObject, GetObjectW, HBITMAP, SelectObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DrawIconEx, HICON};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree};
use windows_sys::Win32::UI::Shell::{SHCreateItemFromParsingName, SIIGBF_ICONONLY};
use windows_sys::core::{GUID, HRESULT, PWSTR};

use crate::glass::Pixels;
use crate::win::wide;

const IID_ISHELLITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);
const IID_ISHELLITEMIMAGEFACTORY: GUID = GUID::from_u128(0xbcc18b79_ba16_442f_80c4_8a59c30c463b);
const SIGDN_NORMALDISPLAY: i32 = 0;

#[repr(C)]
pub(crate) struct IUnknownVtbl {
    pub query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    pub add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    pub release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct IShellItemVtbl {
    base: IUnknownVtbl,
    bind_to_handler: usize,
    get_parent: usize,
    get_display_name: unsafe extern "system" fn(*mut c_void, i32, *mut PWSTR) -> HRESULT,
}

#[repr(C)]
struct IShellItemImageFactoryVtbl {
    base: IUnknownVtbl,
    get_image: unsafe extern "system" fn(*mut c_void, SIZE, i32, *mut HBITMAP) -> HRESULT,
}

/// Initializes COM for this (UI) thread. The shell needs it.
pub fn init() {
    unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
}

/// Creates a shell item from a parsing name (a path, or `shell:AppsFolder\<AUMID>`)
/// as interface `iid`, calls `f` with it, and releases it.
fn with_item<T>(parsing_name: &str, iid: &GUID, f: impl FnOnce(*mut c_void) -> Option<T>) -> Option<T> {
    let mut obj: *mut c_void = null_mut();
    let hr = unsafe { SHCreateItemFromParsingName(wide(parsing_name).as_ptr(), null_mut(), iid, &mut obj) };
    if hr < 0 || obj.is_null() {
        return None;
    }
    let result = f(obj);
    unsafe { ((**(obj as *mut *const IUnknownVtbl)).release)(obj) };
    result
}

/// The name Explorer shows for an item.
pub fn display_name(parsing_name: &str) -> Option<String> {
    with_item(parsing_name, &IID_ISHELLITEM, |item| unsafe {
        let vtbl = &**(item as *mut *const IShellItemVtbl);
        let mut name: PWSTR = null_mut();
        if (vtbl.get_display_name)(item, SIGDN_NORMALDISPLAY, &mut name) < 0 || name.is_null() {
            return None;
        }
        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
        CoTaskMemFree(name as *const c_void);
        Some(s)
    })
}

/// The item's icon as a 32-bit premultiplied-alpha bitmap of `px` x `px`,
/// ready for AlphaBlend. The caller owns it.
pub fn icon_bitmap(parsing_name: &str, px: i32) -> Option<HBITMAP> {
    with_item(parsing_name, &IID_ISHELLITEMIMAGEFACTORY, |factory| unsafe {
        let vtbl = &**(factory as *mut *const IShellItemImageFactoryVtbl);
        let mut bmp: HBITMAP = null_mut();
        if (vtbl.get_image)(factory, SIZE { cx: px, cy: px }, SIIGBF_ICONONLY, &mut bmp) < 0 || bmp.is_null() {
            return None;
        }
        if !fix_alpha(bmp) {
            DeleteObject(bmp);
            return None;
        }
        Some(bmp)
    })
}

/// Makes sure the bitmap's pixels are premultiplied by alpha, as AlphaBlend
/// expects; the shell doesn't always deliver them that way. Icons without an
/// alpha channel get an opaque one. Returns false if it isn't a 32-bit DIB.
unsafe fn fix_alpha(bmp: HBITMAP) -> bool {
    let mut bm: BITMAP = unsafe { zeroed() };
    if unsafe { GetObjectW(bmp, size_of::<BITMAP>() as i32, &mut bm as *mut BITMAP as *mut c_void) } == 0
        || bm.bmBits.is_null()
        || bm.bmBitsPixel != 32
    {
        return false;
    }
    let len = bm.bmWidthBytes as usize * bm.bmHeight.unsigned_abs() as usize;
    let px = unsafe { std::slice::from_raw_parts_mut(bm.bmBits as *mut u8, len) };
    if px.chunks_exact(4).all(|p| p[3] == 0) {
        px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    } else if px.chunks_exact(4).any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]) {
        for p in px.chunks_exact_mut(4) {
            let a = p[3] as u32;
            for c in &mut p[..3] {
                *c = (*c as u32 * a / 255) as u8;
            }
        }
    }
    true
}

/// A copy of a 32-bit DIB's pixels, top-down.
pub fn bitmap_pixels(bmp: HBITMAP) -> Option<Pixels> {
    unsafe {
        let mut ds: DIBSECTION = zeroed();
        if GetObjectW(bmp, size_of::<DIBSECTION>() as i32, &mut ds as *mut DIBSECTION as *mut c_void) == 0
            || ds.dsBm.bmBits.is_null()
            || ds.dsBm.bmBitsPixel != 32
        {
            return None;
        }
        let (w, h, stride) = (ds.dsBm.bmWidth as usize, ds.dsBm.bmHeight.unsigned_abs() as usize, ds.dsBm.bmWidthBytes as usize);
        let bits = std::slice::from_raw_parts(ds.dsBm.bmBits as *const u8, stride * h);
        let bottom_up = ds.dsBmih.biHeight > 0;
        let mut data = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            let row = if bottom_up { h - 1 - y } else { y };
            data.extend_from_slice(&bits[row * stride..row * stride + w * 4]);
        }
        Some(Pixels { w, h, data })
    }
}

/// A window icon drawn at `px` x `px`, premultiplied.
pub fn icon_pixels(icon: HICON, px: i32) -> Option<Pixels> {
    unsafe {
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: px,
            biHeight: -px,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..zeroed()
        };
        let mut bits: *mut c_void = null_mut();
        let bmp = CreateDIBSection(null_mut(), &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bmp.is_null() {
            return None;
        }
        let dc = CreateCompatibleDC(null_mut());
        let old = SelectObject(dc, bmp);
        DrawIconEx(dc, 0, 0, icon, px, px, 0, null_mut(), DI_NORMAL);
        SelectObject(dc, old);
        DeleteDC(dc);
        let ok = fix_alpha(bmp);
        let pixels = if ok { bitmap_pixels(bmp) } else { None };
        DeleteObject(bmp);
        pixels
    }
}
