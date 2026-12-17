//! Live window previews with rounded corners, for the launcher.
//!
//! A DWM thumbnail can't be clipped by its host window (a window region
//! doesn't clip it), and Windows' own rounded corners are a fixed 8 px. So
//! each preview is a DWM thumbnail inside DirectComposition visuals, clipped
//! by a rounded rectangle of any radius, with soft (antialiased) edges. All
//! previews of a layer share one host window, so moving them moves no
//! windows.
//!
//! The thumbnail visual comes from dwmapi's undocumented
//! DwmpCreateSharedThumbnailVisual (ordinal 147), which the shell uses for
//! its own rounded thumbnails. Its properties are set once, when it's made:
//! DwmUpdateThumbnailProperties refuses it. So a preview is sized by scaling
//! it, and made again at the new size once the scale strays far enough to
//! blur it. If the call is missing or fails, previews fall back to ordinary
//! DWM thumbnails on the same hosts, with square corners.
//!
//! windows-sys has no COM method wrappers, so the vtables are declared by
//! hand, like the shell's in `shell`; only the methods used are typed.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::transmute;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{BOOL, HWND, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DwmRegisterThumbnail, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::core::{GUID, HRESULT};

use crate::geom::Rect;
use crate::log;
use crate::shell::IUnknownVtbl;
use crate::win::wide;

const IID_DESKTOP_DEVICE: GUID = GUID::from_u128(0x5f4633fe_1e08_4cb8_8c75_ce24333f5602);
/// DCOMPOSITION_BORDER_MODE_SOFT: clip edges antialiased.
const BORDER_SOFT: i32 = 0;
/// A thumbnail visual is made again at the preview's size once scaling it
/// would take it past these: a little up blurs; down stays sharp, but grainy
/// past the first, so it's made again there once the preview holds still.
const SCALE_BAND: (f32, f32) = (0.8, 1.1);

type CreateDevice2 = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
type CreateSharedThumbnailVisual = unsafe extern "system" fn(
    HWND,
    HWND,
    u32,
    *const DWM_THUMBNAIL_PROPERTIES,
    *mut c_void,
    *mut *mut c_void,
    *mut isize,
) -> HRESULT;

type Out = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT;
type SetF32 = unsafe extern "system" fn(*mut c_void, f32) -> HRESULT;
type SetPtr = unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT;

/// IDCompositionDesktopDevice (and the IDCompositionDevice2 it extends).
#[repr(C)]
struct DeviceVtbl {
    base: IUnknownVtbl,
    commit: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    wait_for_commit_completion: usize,
    get_frame_statistics: usize,
    create_visual: Out,
    /// CreateSurfaceFactory through CreateTransform3DGroup.
    unused: [usize; 14],
    create_effect_group: Out,
    create_rectangle_clip: Out,
    create_animation: usize,
    create_target_for_hwnd: unsafe extern "system" fn(*mut c_void, HWND, BOOL, *mut *mut c_void) -> HRESULT,
}

/// IDCompositionTarget.
#[repr(C)]
struct TargetVtbl {
    base: IUnknownVtbl,
    set_root: SetPtr,
}

/// IDCompositionVisual. Overloads come in pairs, the animated one first.
#[repr(C)]
struct VisualVtbl {
    base: IUnknownVtbl,
    set_offset_x_animated: usize,
    set_offset_x: SetF32,
    set_offset_y_animated: usize,
    set_offset_y: SetF32,
    set_transform_animated: usize,
    set_transform: unsafe extern "system" fn(*mut c_void, *const [f32; 6]) -> HRESULT,
    set_transform_parent: usize,
    set_effect: SetPtr,
    set_bitmap_interpolation_mode: usize,
    set_border_mode: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
    set_clip: SetPtr,
    set_clip_rect: usize,
    set_content: usize,
    add_visual: unsafe extern "system" fn(*mut c_void, *mut c_void, BOOL, *mut c_void) -> HRESULT,
    remove_visual: SetPtr,
}

/// IDCompositionRectangleClip: left, top, right, bottom, then each corner's
/// x and y radius, each as an animated and a plain setter.
#[repr(C)]
struct ClipVtbl {
    base: IUnknownVtbl,
    setters: [[usize; 2]; 12],
}

/// IDCompositionEffectGroup.
#[repr(C)]
struct EffectVtbl {
    base: IUnknownVtbl,
    set_opacity_animated: usize,
    set_opacity: SetF32,
}

unsafe fn vtbl<T>(obj: *mut c_void) -> &'static T {
    unsafe { &**(obj as *mut *const T) }
}

unsafe fn release(obj: *mut c_void) {
    if !obj.is_null() {
        unsafe { (vtbl::<IUnknownVtbl>(obj).release)(obj) };
    }
}

fn ok(hr: HRESULT) -> Option<()> {
    (hr >= 0).then_some(())
}

/// The composition device and, per host window, its target and root visual.
struct Compositor {
    device: *mut c_void,
    create_thumbnail: CreateSharedThumbnailVisual,
    hosts: Vec<(HWND, *mut c_void, *mut c_void)>,
    /// Something changed since the last commit.
    dirty: bool,
    /// Thumbnail visuals made, for the log.
    made: u32,
}

thread_local! {
    /// Made on first use; None (inside) if DirectComposition or the
    /// thumbnail visual isn't available, which is remembered.
    static COMPOSITOR: RefCell<Option<Option<Compositor>>> = const { RefCell::new(None) };
}

/// Runs `f` with the compositor, if there is one.
fn with<T>(f: impl FnOnce(&mut Compositor) -> Option<T>) -> Option<T> {
    COMPOSITOR.with_borrow_mut(|c| c.as_mut()?.as_mut().and_then(f))
}

impl Compositor {
    fn new() -> Option<Compositor> {
        unsafe {
            let dwm = LoadLibraryW(wide("dwmapi.dll").as_ptr());
            let dcomp = LoadLibraryW(wide("dcomp.dll").as_ptr());
            if dwm.is_null() || dcomp.is_null() {
                return None;
            }
            let create_thumbnail: CreateSharedThumbnailVisual = transmute(GetProcAddress(dwm, 147 as *const u8)?);
            let create_device: CreateDevice2 = transmute(GetProcAddress(dcomp, c"DCompositionCreateDevice2".as_ptr() as _)?);
            let mut device = null_mut();
            ok(create_device(null_mut(), &IID_DESKTOP_DEVICE, &mut device))?;
            Some(Compositor { device, create_thumbnail, hosts: Vec::new(), dirty: false, made: 0 })
        }
    }

    unsafe fn dev(&self) -> &'static DeviceVtbl {
        unsafe { vtbl(self.device) }
    }

    /// The root visual of `host`, made the first time it's asked for.
    fn root(&mut self, host: HWND) -> Option<*mut c_void> {
        if let Some(&(_, _, root)) = self.hosts.iter().find(|h| h.0 == host) {
            return Some(root);
        }
        unsafe {
            let (mut target, mut root) = (null_mut(), null_mut());
            ok((self.dev().create_target_for_hwnd)(self.device, host, 1, &mut target))?;
            if (self.dev().create_visual)(self.device, &mut root) < 0
                || (vtbl::<TargetVtbl>(target).set_root)(target, root) < 0
            {
                release(root);
                release(target);
                return None;
            }
            self.hosts.push((host, target, root));
            Some(root)
        }
    }

    /// The visuals of a rounded preview on `host`, in its root, without a
    /// thumbnail yet: one holding its place, clip (with soft edges) and
    /// opacity, and in it one scaling the thumbnail.
    fn rounded(&mut self, host: HWND) -> Option<Rounded> {
        let root = self.root(host)?;
        let mut r = Rounded {
            root,
            outer: null_mut(),
            scaler: null_mut(),
            clip: null_mut(),
            effect: null_mut(),
            inner: null_mut(),
            thumb: 0,
            made: None,
            last: (0, 0),
        };
        unsafe {
            let dev = self.dev();
            ok((dev.create_visual)(self.device, &mut r.outer))?;
            ok((dev.create_visual)(self.device, &mut r.scaler))?;
            ok((dev.create_rectangle_clip)(self.device, &mut r.clip))?;
            ok((dev.create_effect_group)(self.device, &mut r.effect))?;
            let v = vtbl::<VisualVtbl>(r.outer);
            ok((v.add_visual)(r.outer, r.scaler, 1, null_mut()))?;
            ok((v.set_border_mode)(r.outer, BORDER_SOFT))?;
            ok((v.set_clip)(r.outer, r.clip))?;
            ok((v.set_effect)(r.outer, r.effect))?;
            ok((vtbl::<VisualVtbl>(root).add_visual)(root, r.outer, 1, null_mut()))?;
        }
        self.dirty = true;
        Some(r)
    }

    /// A thumbnail visual of `src` on `host`, `w` x `h`, of the `crop` of it.
    fn thumbnail(&mut self, host: HWND, src: HWND, w: i32, h: i32, crop: RECT) -> Option<(*mut c_void, isize)> {
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION
                | DWM_TNP_RECTSOURCE
                | DWM_TNP_OPACITY
                | DWM_TNP_VISIBLE
                | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: RECT { left: 0, top: 0, right: w, bottom: h },
            rcSource: crop,
            opacity: 255,
            fVisible: 1,
            fSourceClientAreaOnly: 0,
        };
        let (mut visual, mut thumb) = (null_mut(), 0isize);
        // Flags 2, as the shell passes; the device is the desktop device.
        ok(unsafe { (self.create_thumbnail)(host, src, 2, &props, self.device, &mut visual, &mut thumb) })?;
        self.made += 1;
        Some((visual, thumb))
    }

    fn commit(&mut self) {
        if !std::mem::take(&mut self.dirty) {
            return;
        }
        let hr = unsafe { (self.dev().commit)(self.device) };
        if hr < 0 {
            log!("launcher: composition commit failed: {hr:#x}");
        }
    }
}

/// A rounded preview's visuals.
struct Rounded {
    root: *mut c_void,
    outer: *mut c_void,
    scaler: *mut c_void,
    clip: *mut c_void,
    effect: *mut c_void,
    /// The thumbnail visual and its DWM handle, once made.
    inner: *mut c_void,
    thumb: isize,
    /// The size and crop it was made at.
    made: Option<(i32, i32, (i32, i32, i32, i32))>,
    /// The size it was last placed at, to tell when it holds still.
    last: (i32, i32),
}

impl Rounded {
    /// Drops the thumbnail visual.
    unsafe fn clear(&mut self) {
        unsafe {
            if !self.inner.is_null() {
                (vtbl::<VisualVtbl>(self.scaler).remove_visual)(self.scaler, self.inner);
                release(std::mem::replace(&mut self.inner, null_mut()));
                DwmUnregisterThumbnail(std::mem::take(&mut self.thumb));
            }
            self.made = None;
        }
    }
}

impl Drop for Rounded {
    fn drop(&mut self) {
        unsafe {
            self.clear();
            (vtbl::<VisualVtbl>(self.root).remove_visual)(self.root, self.outer);
            for obj in [self.outer, self.scaler, self.clip, self.effect] {
                release(obj);
            }
        }
    }
}

/// One window's live preview on a host window. Dropping it removes it.
pub struct Preview {
    host: HWND,
    src: HWND,
    rounded: Option<Rounded>,
    /// An ordinary thumbnail, when rounded previews aren't available.
    thumb: isize,
}

impl Preview {
    /// A live preview of `src` on `host` (a window with no surface of its own,
    /// over the monitor), rounded if the compositor is available, else an
    /// ordinary thumbnail. None if DWM won't preview the window at all.
    pub fn new(host: HWND, src: HWND) -> Option<Preview> {
        let rounded = COMPOSITOR.with_borrow_mut(|c| {
            let c = c.get_or_insert_with(|| {
                let made = Compositor::new();
                if made.is_none() {
                    log!("launcher: no rounded previews (DirectComposition thumbnails unavailable); corners stay square");
                }
                made
            });
            c.as_mut()?.rounded(host)
        });
        if rounded.is_some() {
            return Some(Preview { host, src, rounded, thumb: 0 });
        }
        let mut thumb = 0isize;
        (unsafe { DwmRegisterThumbnail(host, src, &mut thumb) } == 0).then_some(Preview { host, src, rounded: None, thumb })
    }

    /// Shows the preview at `dest` (in the host's coordinates), of the `crop`
    /// of its window, with corners of `radius`. Rounded previews change at
    /// the next `commit`. False if DWM refused to preview the window.
    pub fn place(&mut self, dest: Rect, crop: RECT, radius: f32, opacity: u8, visible: bool) -> bool {
        let (w, h) = (dest.width().max(1), dest.height().max(1));
        let Some(r) = self.rounded.as_mut() else {
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION
                    | DWM_TNP_RECTSOURCE
                    | DWM_TNP_OPACITY
                    | DWM_TNP_VISIBLE
                    | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: dest.to_win(),
                rcSource: crop,
                opacity,
                fVisible: visible as _,
                fSourceClientAreaOnly: 0,
            };
            return unsafe { DwmUpdateThumbnailProperties(self.thumb, &props) } >= 0;
        };
        let (host, src) = (self.host, self.src);
        with(|c| unsafe {
            let key = (crop.left, crop.top, crop.right, crop.bottom);
            let still = r.last == (w, h);
            r.last = (w, h);
            let fits = |&(mw, mh, k): &(i32, i32, _)| {
                let (sx, sy) = (w as f32 / mw as f32, h as f32 / mh as f32);
                k == key && sx.max(sy) <= SCALE_BAND.1 && (!still || sx.min(sy) >= SCALE_BAND.0)
            };
            if visible && !r.made.as_ref().is_some_and(fits) {
                // The new one is in before the old one goes, both in one commit.
                let (inner, thumb) = c.thumbnail(host, src, w, h, crop)?;
                ok((vtbl::<VisualVtbl>(r.scaler).add_visual)(r.scaler, inner, 1, null_mut()))?;
                r.clear();
                (r.inner, r.thumb, r.made) = (inner, thumb, Some((w, h, key)));
            }
            let v = vtbl::<VisualVtbl>(r.outer);
            (v.set_offset_x)(r.outer, dest.left as f32);
            (v.set_offset_y)(r.outer, dest.top as f32);
            if let Some((mw, mh, _)) = r.made {
                let scale = [w as f32 / mw as f32, 0.0, 0.0, h as f32 / mh as f32, 0.0, 0.0];
                (vtbl::<VisualVtbl>(r.scaler).set_transform)(r.scaler, &scale);
            }
            let edges = [0.0, 0.0, w as f32, h as f32];
            let radius = radius.clamp(0.0, w.min(h) as f32 / 2.0);
            for (k, &[_, set]) in vtbl::<ClipVtbl>(r.clip).setters.iter().enumerate() {
                let set: SetF32 = transmute(set);
                set(r.clip, if k < 4 { edges[k] } else { radius });
            }
            let opacity = if visible { opacity as f32 / 255.0 } else { 0.0 };
            (vtbl::<EffectVtbl>(r.effect).set_opacity)(r.effect, opacity);
            c.dirty = true;
            Some(())
        })
        .is_some()
    }

    /// Whether its corners can be rounded.
    pub fn rounded(&self) -> bool {
        self.rounded.is_some()
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        if self.rounded.is_some() {
            // Its visuals leave their host at the next commit.
            drop(self.rounded.take());
            with(|c| {
                c.dirty = true;
                Some(())
            });
        } else {
            unsafe { DwmUnregisterThumbnail(self.thumb) };
        }
    }
}

/// Applies every change to rounded previews since the last commit, at once.
pub fn commit() {
    with(|c| {
        c.commit();
        Some(())
    });
}

/// Thumbnail visuals made since the last call, for the log.
pub fn take_made() -> u32 {
    with(|c| Some(std::mem::take(&mut c.made))).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{size_of, zeroed};
    use std::ptr::null;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Graphics::Dwm::DwmFlush;
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection, CreateSolidBrush, DIB_RGB_COLORS,
        DeleteDC, DeleteObject, GdiFlush, GetDC, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, RegisterClassExW,
        SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };

    unsafe extern "system" fn proc_(h: HWND, m: u32, w: usize, l: isize) -> isize {
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    /// A shown popup of this test's own: a solid `color` (0x00BBGGRR), or no
    /// surface at all for u32::MAX.
    unsafe fn popup(color: u32, x: i32, y: i32, w: i32, h: i32) -> HWND {
        unsafe {
            let name = wide(&format!("StackFanPreviewTest{color:x}"));
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc_),
                hInstance: GetModuleHandleW(null()),
                hbrBackground: if color == u32::MAX { null_mut() } else { CreateSolidBrush(color) },
                lpszClassName: name.as_ptr(),
                ..zeroed()
            };
            RegisterClassExW(&wc);
            let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
            let ex = if color == u32::MAX { ex | WS_EX_NOREDIRECTIONBITMAP } else { ex };
            let hwnd =
                CreateWindowExW(ex, name.as_ptr(), null(), WS_POPUP, x, y, w, h, null_mut(), null_mut(), wc.hInstance, null());
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            hwnd
        }
    }

    unsafe fn pump(ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        let mut msg: MSG = unsafe { zeroed() };
        while Instant::now() < end {
            unsafe {
                while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                DwmFlush();
            }
        }
    }

    /// The screen's pixels in a rect, as (r, g, b): only where this test's
    /// own windows are.
    unsafe fn grab(x: i32, y: i32, w: i32, h: i32) -> Vec<(u8, u8, u8)> {
        unsafe {
            let screen = GetDC(null_mut());
            let dc = CreateCompatibleDC(screen);
            let mut bmi: BITMAPINFO = zeroed();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..zeroed()
            };
            let mut bits = null_mut();
            let bmp = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            let old = SelectObject(dc, bmp);
            BitBlt(dc, 0, 0, w, h, screen, x, y, SRCCOPY);
            GdiFlush();
            let px = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
            let out = px.chunks_exact(4).map(|p| (p[2], p[1], p[0])).collect();
            SelectObject(dc, old);
            DeleteObject(bmp);
            DeleteDC(dc);
            ReleaseDC(null_mut(), screen);
            out
        }
    }

    /// Rounded live previews of a green window of this test's own over a red
    /// one, read back from the screen; then the cost of moving 20.
    /// `cargo test --release rounded_previews_of_own_windows -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn rounded_previews_of_own_windows() {
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let src = popup(0x0000FF00, 1300, 500, 400, 300);
            let (hx, hy, hw, hh) = (60, 60, 1200, 700);
            let backing = popup(0x000000FF, hx, hy, hw, hh);
            let host = popup(u32::MAX, hx, hy, hw, hh);
            let crop = RECT { left: 0, top: 0, right: 400, bottom: 300 };
            let mut p = Preview::new(host, src).expect("a preview");
            let (w, h, radius) = (240, 180, 24.0f32);
            p.place(Rect { left: 20, top: 20, right: 20 + w, bottom: 20 + h }, crop, radius, 255, true);
            commit();
            pump(400);
            let px = grab(hx + 20, hy + 20, w, h);
            // How much of the green preview shows over the red backing, 0..1.
            let green = |x: i32, y: i32| {
                let (r, g, _) = px[(y * w + x) as usize];
                g as f32 / (g as f32 + r as f32).max(1.0)
            };
            let ideal = |x: f32, y: f32| {
                let (dx, dy) = ((radius - x).max(0.0), (radius - y).max(0.0));
                (0.5 - (dx.hypot(dy) - radius)).clamp(0.0, 1.0)
            };
            let n = radius as i32 + 2;
            let mut worst = 0.0f32;
            let mut soft = 0;
            for y in 0..n {
                for x in 0..n {
                    let g = green(x, y);
                    worst = worst.max((g - ideal(x as f32 + 0.5, y as f32 + 0.5)).abs());
                    soft += (0.08..0.92).contains(&g) as i32;
                }
            }
            println!("corner {:.2}, center {:.2}, worst error {worst:.2}, {soft} soft pixels", green(0, 0), green(w / 2, h / 2));
            assert!(green(0, 0) < 0.05 && green(w / 2, h / 2) > 0.95);
            assert!(green(w / 2, 0) > 0.95 && green(0, h / 2) > 0.95, "straight edges stay sharp");
            assert!(worst < 0.3 && soft > 10, "a smooth curve of the radius");
            // Grown a little (scaled) and a lot (made again): still whole and rounded.
            for (gw, gh) in [(252, 189), (420, 315)] {
                p.place(Rect { left: 20, top: 20, right: 20 + gw, bottom: 20 + gh }, crop, radius, 255, true);
                commit();
                pump(300);
                let px = grab(hx + 20, hy + 20, gw, gh);
                let g = |x: i32, y: i32| {
                    let (r, g, _) = px[(y * gw + x) as usize];
                    g as f32 / (g as f32 + r as f32).max(1.0)
                };
                println!("{gw}x{gh}: corner {:.2}, center {:.2}, far edges {:.2} {:.2}", g(0, 0), g(gw / 2, gh / 2), g(gw - 2, gh / 2), g(gw / 2, gh - 2));
                assert!(g(0, 0) < 0.05 && g(gw / 2, gh / 2) > 0.95 && g(gw - 2, gh / 2) > 0.95 && g(gw / 2, gh - 2) > 0.95);
                let past = grab(hx + 20 + gw + 1, hy + 20 + gh / 2, 1, 1)[0];
                assert!(past.0 > 200 && past.1 < 50, "nothing past its edge: {past:?}");
            }
            println!("thumbnail visuals made: {}", take_made());
            drop(p);
            commit();
            pump(200);
            assert!(green(w / 2, h / 2) > 0.95);
            let px = grab(hx + 20, hy + 20, w, h);
            let (r, g, _) = px[(h / 2 * w + w / 2) as usize];
            assert!(r > 200 && g < 50, "removed: the backing shows again");

            let mut ps: Vec<Preview> = (0..20).map(|_| Preview::new(host, src).unwrap()).collect();
            let mut times = Vec::new();
            for f in 0..120 {
                let t = Instant::now();
                for (i, p) in ps.iter_mut().enumerate() {
                    let grow = ((f as f32 * 0.2 + i as f32).sin() * 10.0).round() as i32;
                    let (x, y) = ((i % 6) as i32 * 180 + 10 + grow, (i / 6) as i32 * 130 + 10);
                    p.place(Rect { left: x, top: y, right: x + 150 + grow, bottom: y + 100 + grow }, crop, 12.0, 255, true);
                }
                commit();
                times.push(t.elapsed().as_secs_f64() * 1000.0);
                DwmFlush();
            }
            times.sort_by(f64::total_cmp);
            println!("20 previews moving: median {:.2} ms, p95 {:.2} ms a frame", times[60], times[114]);
            // Opening: every preview springs from its window's size down to its spot.
            take_made();
            let (mut times, mut frames) = (Vec::new(), Vec::new());
            let mut last = Instant::now();
            for f in 0..60 {
                let t = Instant::now();
                let k = (-(f as f32) / 8.0).exp();
                for (i, p) in ps.iter_mut().enumerate() {
                    let (w, h) = ((150.0 + 1050.0 * k) as i32, (100.0 + 700.0 * k) as i32);
                    let (x, y) = ((i % 6) as i32 * 180 + 10, (i / 6) as i32 * 130 + 10);
                    p.place(Rect { left: x, top: y, right: x + w, bottom: y + h }, crop, 12.0, 255, true);
                }
                commit();
                times.push(t.elapsed().as_secs_f64() * 1000.0);
                DwmFlush();
                frames.push(last.elapsed().as_secs_f64() * 1000.0);
                last = Instant::now();
            }
            let made = take_made();
            times.sort_by(f64::total_cmp);
            frames.sort_by(f64::total_cmp);
            println!(
                "20 previews shrinking 8x: {made} remade; calls median {:.2} ms, max {:.2} ms; frame median {:.1} ms, p95 {:.1} ms",
                times[30], times[59], frames[30], frames[57]
            );
            ps.clear();
            commit();
            for h in [host, backing, src] {
                DestroyWindow(h);
            }
        }
    }
}
