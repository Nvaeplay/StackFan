//! How big a launcher window card grows when the cursor rests on it: the
//! focus-zoom policy. Pure math and string checks, no Win32 calls.
//!
//! Sizes are linear scales of the card's resting live preview (the window's
//! picture inside the card's glass, not the glass), so 2.0 means twice as
//! wide and twice as tall.
//!
//! - Readable (editors, browsers, chats, anything mixed or unknown): at full
//!   strength, the bigger of 2x and the scale that makes the preview cover
//!   READABLE_AREA of the launcher's usable area (between the search line and
//!   the filter bar). That's area, not height.
//! - Media (photo viewers and video players, told apart once at opening from
//!   the program and, in a browser, only from an unmistakable title such as a
//!   YouTube video or an image file): MEDIA_SCALE, enough to see what it is.
//!   The setting `launcher.media_zoom = readable` gives them the readable size.
//!
//! Either way the preview is capped only at the biggest uncropped fit of the
//! window inside the usable area, so a narrow window grows as far as it can.
//! The setting `launcher.zoom` (0.50 to 1.25, default 1.00) scales the
//! requested size before that cap.

use crate::geom::RectF;
use crate::settings::{MediaZoom, Settings};

/// Readable previews cover this fraction of the usable area...
pub const READABLE_AREA: f32 = 0.60;
/// ...and grow at least this much.
pub const READABLE_MIN: f32 = 2.0;
/// Photo and video previews grow this much.
pub const MEDIA_SCALE: f32 = 1.6;

/// What a window shows, as far as cheap hints tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Content {
    /// Text and controls to read: editors, browsers, chats, documents.
    Detail,
    /// A photo or a video, where seeing what it is matters more than detail.
    Media,
    /// No clear hint: treated like Detail.
    Unknown,
}

/// The focus-zoom policy in effect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Policy {
    /// Multiplies the requested scale (`launcher.zoom`).
    pub strength: f32,
    /// Media previews get the readable size too (`launcher.media_zoom`).
    pub media_readable: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Policy { strength: 1.0, media_readable: false }
    }
}

impl From<&Settings> for Policy {
    fn from(s: &Settings) -> Self {
        Policy { strength: s.zoom, media_readable: s.media_zoom == MediaZoom::Readable }
    }
}

impl Policy {
    /// The scale this policy asks for, before the fit cap.
    pub fn requested(&self, content: Content, rest: RectF, usable: RectF) -> f32 {
        let readable = || {
            let area = (rest.w * rest.h).max(1.0);
            READABLE_MIN.max((READABLE_AREA * usable.w * usable.h / area).sqrt())
        };
        let want = match content {
            Content::Media if !self.media_readable => MEDIA_SCALE,
            _ => readable(),
        };
        want * self.strength
    }

    /// The scale a resting preview grows by: the requested one, capped at the
    /// biggest uncropped fit inside `usable`, and never below 1.
    pub fn scale(&self, content: Content, rest: RectF, usable: RectF) -> f32 {
        self.requested(content, rest, usable).min(fit_scale(rest, usable)).max(1.0)
    }
}

/// The biggest scale at which `rest` still fits whole inside `bounds`.
pub fn fit_scale(rest: RectF, bounds: RectF) -> f32 {
    (bounds.w / rest.w.max(1.0)).min(bounds.h / rest.h.max(1.0))
}

/// Programs (file name without extension, lowercase) that show photos or video.
const MEDIA_PROGRAMS: &[&str] = &[
    "vlc", "mpv", "mpc-hc", "mpc-hc64", "mpc-be", "mpc-be64", "potplayer", "potplayer64", "potplayermini",
    "potplayermini64", "wmplayer", "smplayer", "kmplayer", "kmplayer64x", "gom", "i_view32", "i_view64",
    "imageglass", "xnview", "xnviewmp", "nomacs", "honeyview", "qimgv", "picasaphotoviewer", "faststone",
    "fsviewer",
];
/// App IDs (lowercase substrings) that show photos or video.
const MEDIA_APP_IDS: &[&str] = &["microsoft.windows.photos", "microsoft.zunevideo", "netflix"];
/// Browsers: media only with an unmistakable title.
const BROWSERS: &[&str] = &[
    "chrome", "msedge", "firefox", "brave", "opera", "vivaldi", "arc", "zen", "librewolf", "waterfox", "floorp",
    "iexplore", "thorium", "chromium",
];
/// Programs where details matter, editors of photos and video included.
const DETAIL_PROGRAMS: &[&str] = &[
    "code", "code - insiders", "cursor", "windsurf", "zed", "devenv", "notepad", "notepad++", "sublime_text",
    "idea64", "pycharm64", "rider64", "clion64", "webstorm64", "goland64", "rustrover64", "studio64", "winword",
    "excel", "powerpnt", "onenote", "outlook", "olk", "thunderbird", "obsidian", "notion", "acrobat", "acrord32",
    "sumatrapdf", "windowsterminal", "wt", "cmd", "powershell", "pwsh", "conhost", "explorer", "slack", "discord",
    "teams", "ms-teams", "telegram", "whatsapp", "signal", "zoom", "element", "skype", "claude", "chatgpt",
    "photoshop", "gimp", "gimp-2.10", "krita", "paintdotnet", "mspaint", "figma", "lightroom", "inkscape",
    "blender", "resolve", "adobe premiere pro", "afterfx", "t3 code",
];
const DETAIL_APP_IDS: &[&str] = &[
    "microsoft.windowsterminal", "microsoft.windowsnotepad", "microsoft.paint", "msteams", "microsoftteams",
    "whatsapp", "microsoft.outlookforwindows", "microsoft.office",
];
const IMAGE_EXTS: &[&str] = &[".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".avif", ".heic", ".svg"];
const VIDEO_EXTS: &[&str] = &[".mp4", ".webm", ".mkv", ".mov", ".m4v"];

/// What a window shows, from its program's file name (without extension),
/// its app ID and its title: checked once, when the launcher opens. A browser
/// or an editor alone never means media.
pub fn classify(program: Option<&str>, app_id: Option<&str>, title: &str) -> Content {
    let program = program.unwrap_or("").to_lowercase();
    let app_id = app_id.unwrap_or("").to_lowercase();
    let title = title.trim().to_lowercase();
    let id_has = |list: &[&str]| !app_id.is_empty() && list.iter().any(|s| app_id.contains(s));
    if DETAIL_PROGRAMS.contains(&program.as_str()) || id_has(DETAIL_APP_IDS) {
        return Content::Detail;
    }
    if MEDIA_PROGRAMS.contains(&program.as_str()) || id_has(MEDIA_APP_IDS) {
        return Content::Media;
    }
    if BROWSERS.contains(&program.as_str()) {
        return if browser_shows_media(&title) { Content::Media } else { Content::Detail };
    }
    Content::Unknown
}

/// A browser tab title that can only be a video or a lone picture: a YouTube
/// video, an image file ("cat.jpg (1200×800)", Firefox's "cat.jpg (JPEG
/// Image, …)") or a video file opened directly.
fn browser_shows_media(title: &str) -> bool {
    // Browsers append their own name, and Edge the profile's; drop them.
    let title = title.replace(" \u{2014} ", " - ");
    let mut parts: Vec<&str> = title.split(" - ").map(str::trim).collect();
    let tail = |p: &str| {
        ["chrome", "edge", "firefox", "brave", "opera", "vivaldi", "personal", "profile", "work"]
            .iter()
            .any(|b| p.contains(b))
    };
    while parts.len() > 1 && parts.last().is_some_and(|p| tail(p)) {
        parts.pop();
    }
    let page = parts.join(" - ");
    let youtube_video = parts.len() >= 2 && parts.last() == Some(&"youtube");
    let image_file = IMAGE_EXTS.iter().any(|e| page.contains(&format!("{e} (")) || page.ends_with(e));
    let video_file = VIDEO_EXTS.iter().any(|e| page.ends_with(e));
    youtube_video || image_file || video_file
}

#[cfg(test)]
mod tests {
    use super::*;

    const USABLE: RectF = RectF { x: 40.0, y: 88.0, w: 2480.0, h: 1278.0 };

    #[test]
    fn content_is_told_apart_conservatively() {
        use Content::*;
        let c = |p: &str, id: &str, t: &str| classify(Some(p), (!id.is_empty()).then_some(id), t);
        assert_eq!(c("code", "", "main.rs - StackFan - Visual Studio Code"), Detail);
        assert_eq!(c("slack", "", "general - Slack"), Detail);
        assert_eq!(c("chrome", "", "Pull requests · Nvaeplay/StackFan - Google Chrome"), Detail);
        assert_eq!(c("msedge", "", "Never Gonna Give You Up - YouTube - Personal - Microsoft\u{200b} Edge"), Media);
        assert_eq!(c("chrome", "", "Lofi beats - YouTube - Google Chrome"), Media);
        assert_eq!(c("chrome", "", "YouTube - Google Chrome"), Detail, "the YouTube home page isn't a video");
        assert_eq!(c("firefox", "", "cat.jpg (JPEG Image, 1200 × 800 pixels) — Mozilla Firefox"), Media);
        assert_eq!(c("chrome", "", "cat.png (1200×800) - Google Chrome"), Media);
        assert_eq!(c("chrome", "", "How to export a .png in Figma - Google Chrome"), Detail, "a mention isn't a file");
        assert_eq!(c("vlc", "", "holiday.mkv - VLC media player"), Media);
        assert_eq!(c("applicationframehost", "Microsoft.Windows.Photos_8wekyb3d8bbwe!App", "IMG_0042.jpg"), Media);
        assert_eq!(c("photoshop", "", "IMG_0042.jpg @ 66.7% (RGB/8)"), Detail, "an editor of photos is still an editor");
        assert_eq!(c("code", "", "logo.png - StackFan - Visual Studio Code"), Detail, "an image in an editor isn't media");
        assert_eq!(c("someapp", "", "Something"), Unknown);
        assert_eq!(classify(None, None, "holiday.mp4"), Unknown, "no program, no media");
    }

    #[test]
    fn readable_asks_for_sixty_percent_of_the_area_or_twice_the_size() {
        let p = Policy::default();
        // A small preview: the area rule wins.
        let small = RectF { x: 100.0, y: 100.0, w: 256.0, h: 160.0 };
        let s = p.requested(Content::Detail, small, USABLE);
        let area = small.w * s * small.h * s;
        assert!((area / (USABLE.w * USABLE.h) - READABLE_AREA).abs() < 1e-3, "{s}");
        assert_eq!(p.scale(Content::Unknown, small, USABLE), s, "unknown is readable");
        // A big preview: at least 2x, capped at the fit.
        let big = RectF { x: 0.0, y: 0.0, w: 1000.0, h: 600.0 };
        assert_eq!(p.requested(Content::Detail, big, USABLE), 2.0);
        assert_eq!(p.scale(Content::Detail, big, USABLE), 2.0, "fits at 2x");
        let bigger = RectF { x: 0.0, y: 0.0, w: 1000.0, h: 700.0 };
        assert!((p.scale(Content::Detail, bigger, USABLE) - 1278.0 / 700.0).abs() < 1e-4, "uncropped fit caps it");
    }

    #[test]
    fn media_gets_a_smaller_zoom_unless_asked_for_readable() {
        let rest = RectF { x: 0.0, y: 0.0, w: 256.0, h: 160.0 };
        let p = Policy::default();
        assert_eq!(p.scale(Content::Media, rest, USABLE), MEDIA_SCALE);
        let readable = Policy { media_readable: true, ..p };
        assert_eq!(readable.scale(Content::Media, rest, USABLE), p.scale(Content::Detail, rest, USABLE));
    }

    #[test]
    fn strength_scales_the_request_and_never_shrinks() {
        let rest = RectF { x: 0.0, y: 0.0, w: 256.0, h: 160.0 };
        let full = Policy::default().scale(Content::Detail, rest, USABLE);
        let half = Policy { strength: 0.5, ..Default::default() }.scale(Content::Detail, rest, USABLE);
        assert!((half - full * 0.5).abs() < 1e-3);
        let tiny = Policy { strength: 0.5, ..Default::default() };
        assert_eq!(tiny.scale(Content::Media, rest, USABLE), 1.0, "0.8x would shrink it");
    }

    #[test]
    fn narrow_windows_take_the_largest_fit() {
        // A portrait window on a landscape monitor, and a wide one on a portrait monitor.
        let portrait_rest = RectF { x: 0.0, y: 0.0, w: 90.0, h: 160.0 };
        let s = Policy::default().scale(Content::Detail, portrait_rest, USABLE);
        assert!((portrait_rest.h * s - USABLE.h).abs() < 0.01, "full height");
        let tall = RectF { x: 40.0, y: 88.0, w: 1360.0, h: 2398.0 };
        let wide_rest = RectF { x: 0.0, y: 0.0, w: 240.0, h: 100.0 };
        let s = Policy::default().scale(Content::Detail, wide_rest, tall);
        assert!((wide_rest.w * s - tall.w).abs() < 0.01, "full width");
    }
}
