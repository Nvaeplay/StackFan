# StackFan

Circle the mouse twice over a window and the windows stacked beneath
it fan out as live previews. Click one and it comes to the front at its own size
and position. Shift-click it to have it take the size and position of the window
you circled instead, as for FancyZones layouts where several windows share one
zone.

## Using it

StackFan has four built-in gestures: two clockwise loops open the fan, a
left-right shake closes it, three counter-clockwise loops turn the fan
gesture off or on, and pressing left and right together, then swiping
sideways, switches virtual desktops. Each can be switched off in Gesture
Studio; their actions are fixed. Everything else, the launcher included, is a gesture you record.

- **Open the fan:** move the mouse in two quick clockwise loops in a row (each
  about 0.9 of a turn or more, under a second, roughly 30-1600 px across, at
  most 1.2 seconds apart) over a window. No buttons held. One loop alone does
  nothing, so it isn't confused with a recorded loop-shaped gesture; a
  counter-clockwise loop or a click starts the count over. The fan only shows
  windows beneath the window under the second loop's center that overlap it by
  at least half.
- **Turn the fan gesture off/on:** circle counter-clockwise three times in a row,
  without stopping (at most 1.2 seconds between loops). A short note near the
  cursor says "Fan gesture off" or "on"; while off, clockwise loops do nothing.
  After a toggle, counter-clockwise loops are ignored until you pause circling
  for just over half a second, so one long circling motion can't flip it
  straight back. A clockwise loop or a mouse click starts the count over. Also in the tray menu
  ("Fan gesture"). It starts on each time StackFan starts.
- **Two-button swipe (switch desktops, overview, close):** hold the right
  button, press the left one (within 50 ms of the right), then swipe about
  60 px (at 100% scaling; further on a high-DPI monitor) in one of four
  directions:
  - **Left or right** switches desktops. Like a touchpad, the content follows
    your hand: swipe left for the desktop on the right, right for the one on
    the left.
  - **Up** opens the tiling overview (the Ctrl+Alt+Space view) on the
    monitor under the cursor. With tiling off, or built without it, it does
    nothing; while the overview is open the chord doesn't start.
  - **Down** closes the focused window, the one on top of the stack (not the
    one under the cursor): one normal close request, as from its own X
    button, so the app may still ask to save or refuse. Nothing is closed if
    focus moved before StackFan got to it, or if the focused window is the
    desktop, the taskbar, StackFan's own, a system window, or runs as
    administrator (a swipe never asks Windows for permission; x x in the fan
    or launcher does). A short note at the cursor says why.

  One action per chord, for the first direction that qualifies; a diagonal
  (further than about 27 degrees from both level and vertical), a short
  motion, or letting go without swiping, does nothing. While the buttons are held the
  cursor stays put and the app under it gets nothing: no click, no menu, no
  text selection. Left presses are never held: left clicks and drags reach
  their app at once, as without StackFan. To tell a chord from a right
  click, each right press reaches its app up to 50 ms late (at once if the
  button comes up sooner, or the cursor moves more than 4 px); releases
  aren't delayed, and right-click menus open on release as before. Input from
  other programs and remote tools is never held. Switch it off in Gesture
  Studio for instant right presses too. Timings are at the top of
  `src/chord.rs`.
  - Pressing left first doesn't swipe by default. `desktop-swipe.order =
    either` in `settings.txt` lets either button go first, as the first
    version did, but then every left press waits too: a drag started at once
    sticks for its first few pixels (it starts fine after a 50 ms pause). A
    saved `builtin.desktop-swipe = true` from before keeps the swipe on, now
    right-first; nothing in the file is removed.
- **Pick a window:** hover to lift a card and see its title; click it.
- **Close a window:** grab a card and flick it away (or drag it well off its
  spot and let go), or click the X badge on the hovered card's top-right
  corner. The window gets a normal close request, as from its own X button. A
  short drag just snaps the card back. Thresholds are at the top of `src/fan.rs`.
- **Cancel:** shake the mouse left-right (4 quick, level strokes of 40 px or
  more within about a second), Esc, right-click, or click outside the cards.
- **Launcher:** record a gesture for it (action "Open the launcher", in the
  StackFan group); it has no built-in gesture. The monitor fills with
  everything on the taskbar:
  - the pinned apps as glossy glass icons on a sphere in the middle. Drag to
    spin it (it keeps spinning when let go); it turns slowly on its own and
    stops under the cursor. A pill under an icon means the app is running;
    a soft glow all around it means the app has a window on the current
    desktop.
    The sphere is sized for the number of pinned apps, and shrinks a little
    to make room when many windows are shown (never so far that icons get
    hard to read). Searching or filtering springs it to the size for what's
    left, so with only pinned apps showing it's at full size;
  - every open window as a live preview in its own window's shape, with
    rounded corners (minimized windows get icon tiles), in a compact ring
    hugging the sphere. Each live preview sits in a narrow lip of glass that
    fits its corners, lit from the top left, with a soft shadow that deepens
    as it lifts; the window's content inside stays sharp and untouched. Tray
    menu > Launcher picks the contour: **Slim rim** (default, a 2 px lip,
    corners a tenth of the shorter side) or **Lens bevel** (a 5 px convex
    bevel, slightly rounder corners). Hover and clicks follow the same
    rounded shape, lip included.
    Few windows get big cards beside it; more windows get smaller cards and
    extra rings (on a crowded portrait monitor, rows beside the sphere). They
    spring out from where the windows really are, then hold still: no idle
    floating or drifting. Rest the cursor on one and it grows, keeping the
    spot under the cursor where it was as far as the monitor allows; move off
    and it shrinks back to its own spot. The other cards don't move. Pinned
    icons it grows over slide round its edge out of the way (and stay hidden
    behind it if there's no room), then come back; the sphere stops turning
    while a preview is grown and eases back into its spin after.
  - **Preview zoom:** a grown preview is by default 1.5 times (each side) the
    size previews used to grow to (about 420 px tall at 100%), as far as the
    space between the search line and the filter bar allows, never stretched.
    Tray menu > Launcher sets the default (1x, 1.25x, 1.5x, 2x; any 1.00-2.50
    as `launcher.zoom` in settings.txt). While a preview is grown, its tooltip
    shows its zoom; press + or - (or right-click it for Larger / Smaller /
    Default / Reset every window) to change it for that window alone, in steps
    of 1.25x within 1.00-2.50. Two windows of the same app are set apart.
    These per-window zooms live in memory only while StackFan and that window
    run: nothing is saved, no titles or window handles, and a handle Windows
    reuses for another window doesn't inherit one.

  Hover for the name; click to switch (or start a pinned app); Shift+click or
  middle-click starts a new instance. Just type to search: Enter picks the
  first match, and the sphere turns it to the front. Tab switches to commands
  (see the keys below). Esc clears the search, then closes (while a preview's zoom menu is open, Esc closes only the menu).
  The bottom bar filters Windows / All / Pinned. Right-click anywhere but a
  live preview, a left-right shake or a click on empty space also closes it.
  `stackfan --probe-taskbar` logs the apps it finds; `stackfan --preview-tiles
  out.bmp` renders the glass tiles to an image.
- **Your own gestures:** record a mouse gesture and give it an action.
  - **Record:** tray icon > Record a gesture… The screen dims and a box opens
    in the middle. Nothing is recorded yet, so move the cursor to where you
    want to start, then press mouse button 4 (or the left button inside the
    box) and draw. A click ends the drawing when you pause or click again;
    holding the button ends it when you let go. Draw it three times, then pick
    what it does: ready-made actions for desktops (next/previous, new, close,
    Task View), windows (snap, maximize, minimize, close, move between
    monitors, show desktop, last app, swap two windows), system (Start,
    search, settings, Explorer, Run, clipboard, emoji, screenshot,
    notifications, quick settings, Task Manager, lock), media, browsing and
    editing, StackFan's own features (quick note, the launcher, open the fan,
    fan gesture on/off), or any key combination you press.
    Button 4 is only taken over while the recorder is open.
  - **Use:** just draw it, anywhere, no button: a quick stroke that stops is
    compared with your recordings, and the closest one runs if it's close
    enough.
  - **HUD:** when a stroke runs a gesture, or nearly matches one, its trail
    shows on screen with a panel: points, length and time, and the closest
    gestures, each with its similarity score, a bar, and a mark at the score
    it needs. It says what ran, or why nothing did (closest match and its
    score, or the cooldown).
  - **Gesture Studio** (tray icon > Gesture Studio…): an on/off switch for
    each built-in gesture, then every recorded gesture with a
    preview of its shape (dot at the start, arrow at the end), its samples,
    size and the score it needs; switch it on or off, set its sensitivity,
    change its action, re-record it, or delete it. Settings: the record button
    (button 4, button 5 or the middle button), click or hold to record, match
    strictness, the pause that ends a clicked recording, the cooldown between
    gestures, and whether the HUD shows.

  Direction matters: a left swoop and a right swoop are different gestures.
  Gestures are saved in `%LOCALAPPDATA%\StackFan\gestures.txt` and settings in
  `%LOCALAPPDATA%\StackFan\settings.txt`.
- **Swap two windows** (a gesture action): the two windows trade exact places
  and sizes, whatever their sizes (and maximized state). Draw the gesture from
  one window to the other to pick both; otherwise it swaps the window under
  the cursor with the one used most recently elsewhere on the same monitor
  (with FancyZones, the front window of another zone). FancyZones' own record
  of which zone each window is in (window properties it keeps) is swapped too,
  so its Win+arrow moves and layout re-apply carry on from the new places.
  Also from a hotkey tool: `stackfan --swap` (window under the cursor and its
  partner) or `stackfan --swap x1 y1 x2 y2`; add `--dry-run` to only log the
  pair.
- **Task View hot corner:** push the mouse into the top-right corner of the
  primary monitor and keep pushing a little: Task View (Win+Tab) opens. Push
  again to close it. Motion in the first 120 ms after arriving is ignored (so
  flinging up to a close button doesn't trigger it), a click in the corner
  disarms it, and after triggering the cursor must leave the corner to re-arm.
  Push strength is measured with raw mouse input (`PRESSURE` in `src/corner.rs`).
- **Quick note hot corner:** push into the bottom-right corner of the primary
  monitor the same way (or tray menu > New quick note): a small note window
  opens on the current desktop, ready to type. Windows Sticky Notes can't do
  that; it always opens on the desktop it lives on. Send the note with a
  button:
  - **Obsidian:** saved as Markdown straight into the open vault's `inbox`
    folder (or `Quick Notes`), found from Obsidian's own settings. Nothing
    switches desktops. This is the Ctrl+Enter default.
  - **Copy:** to the clipboard, to paste anywhere.
  - **iCloud Notes / Google Keep:** copied, and the web app opened to paste
    into.
  - **Just save:** only the local copy.

  Every note is also kept in `%LOCALAPPDATA%\StackFan\notes`. Esc closes and
  keeps the draft for next time. Drag it by its title. A click in the corner,
  such as on Show desktop, disarms the corner like the top-right one.
- **Window tiling** (on in a normal build; tray > Window tiling turns it
  off). It was shelved for a while because left drags felt resistance; that
  came from the desktop swipe holding every left press, which it no longer
  does, and was there with tiling compiled out too. Tiling's own mouse path
  holds nothing: it only takes a press on a seam between docked windows over
  the desktop. `cargo build --release --no-default-features` still leaves it
  out completely, even when `settings.txt` says `tiling.enabled = true`: no
  window hooks, timers, moves or resizes, no seam or tab handling, no overview,
  no tray entries, and Ctrl+Alt+Space / F / R / Enter / Backspace / Up / Down
  and Alt+wheel reach Windows and apps untouched.

  Drag any window by its title bar as usual and
  *pause* with the pointer on the edge of another window. That window makes way
  at once and a blue highlight shows the slot yours will take; let go to dock
  it there. Keep moving instead, or press Esc, and everything goes back. Passing
  over windows without pausing is an ordinary drag. The window under the grab
  point (the one behind yours, or the neighbour that fills a docked window's
  place as it leaves) is no target at all, on any edge or its middle, until
  you move off it and back on, so a pause right after grabbing never splits or
  tabs with whatever happened to be underneath. From empty desktop, the first
  window you reach counts at once. A window that fills the whole work area
  can't be left, so for that one moving into the strip along the work area's
  edge (24 px; the last pixel stays Windows Snap's) is the way in; any other
  window has to be left and re-entered. A preview has to be on screen before
  you let go to count.
  - **Sizes:** before anything is offered, both windows are asked their own
    minimum size (`WM_GETMINMAXINFO`), so the highlight never promises a slot
    a window can't take. If the two don't fit in the target's frame, the pair
    grows just enough, toward the side you dock on and inside the work area;
    a blue outline shows the grown area before you let go. If they can't fit
    at all, the target turns red and a note says what would fit instead (the
    other edges, or a pause in the middle for tabs); letting go there is an
    ordinary drop. A window that turns out bigger than it said teaches its
    minimum on that axis only.
  - **Split again:** dock onto any docked window's edge, as deep as you like.
    Near the outer edge of an arrangement (24 px in) docks along all of it, so
    with a full-screen arrangement the edge of the display docks too. The very
    last pixel at the screen edge is left to Windows Snap.
  - **Tabs:** pause on the middle of a window a bit longer (0.65 s): the two
    become a tab group with a strip of tabs above. Click a tab to switch; drag a
    tab off the strip to take that window out.
  - **Resize:** drag the gap between docked windows, or a docked window's own
    border; the neighbours follow live.
  - **Float again:** drag a docked window away (past Windows' usual drag
    threshold, a few px; a plain click leaves it docked) and drop it on
    nothing; it gets its own size back. Ctrl+Alt+F, or tray > Window tiling >
    Float all arranged windows, floats every arranged window on that monitor at
    the place it had before docking.
  - **Focus:** double-click a docked window's title bar for the whole screen
    (Windows' maximize); again to put it back in its slot.
  - **Step in and out:** Alt+wheel up over arranged windows frames the part
    under the pointer (it fills the arrangement; the rest stays behind),
    Alt+wheel down steps back out, and past the top opens the overview.
    Keyboard: Ctrl+Alt+Down / Up around the focused window, Ctrl+Alt+Enter the
    focused window alone and back, Ctrl+Alt+Backspace the previous view.
  - **Overview:** Ctrl+Alt+Space shows every window on the monitor, arranged
    ones where they sit. Arrows (or h/j/k/l) select, Enter or a click picks, Tab
    or wheel steps into a tab group, Esc steps out of a group, then closes; a
    right-click closes. Nothing is selected when it opens. `f`, `x` and `?`
    work as in the fan (see the keys below).
  - **Refresh:** Ctrl+Alt+R, or tray > Window tiling > Refresh tiling, cancels
    whatever tiling has pending: a split or tab preview (windows that made way
    go back), a seam drag, the overview, and any drag state it lost track of.
    Arrangements already made stay exactly as they are (layouts, sizes, tabs,
    framing), nothing is docked later because of it, and the next drag starts
    fresh. A window you're still dragging or resizing is left alone until
    Windows lets go of it; then, once: back in its slot if it hardly moved
    (as after a click) or was being resized, floating at its own size if you
    dragged it away (refreshing before it left its place doesn't dock it
    again). If Windows never reports the release, this happens half a second
    after the move ends; grabbing another window, or the window closing,
    settles or forgets it too. Ctrl+Alt+R is only taken while something is
    arranged or pending, so apps get it otherwise, and AltGr+R (a character
    on some layouts) is never taken. A drag whose end Windows never reports is
    also dropped by itself after half a second. A press on a seam whose
    release got lost ends with the next click, which reaches its app whole.
  - Shift while dragging leaves the drag to FancyZones. Only normal, resizable
    app windows take part (Explorer, Arke and the like); the desktop, taskbar,
    dialogs, tool windows and other virtual desktops are left alone. Nothing is
    reparented, hidden or closed: exiting StackFan leaves every window where it
    is. tray > Window tiling > How tiling works… shows this summary.
  - `settings.txt`: `tiling.enabled`, `tiling.gap` (px, default 6), `tiling.live`
    (windows make way before the release; off shows only the highlight).
- **Keys in the fan, launcher and overview (Vimium-style):** only while one of
  them is open, and only plain keys (Ctrl, Alt and Win shortcuts still reach
  Windows). Nothing is bound globally, so a browser's own Vimium and ordinary
  typing are untouched.

  | Key | Does |
  |---|---|
  | `h` `j` `k` `l`, arrows | select the window that way, by where the cards are drawn |
  | `f` | short home-row letter hints on every card; type one to switch to it |
  | `Enter` | switch to the selected window |
  | `x` | ask the selected window to close, like its own X button: it can still ask to save, or refuse |
  | `x` `x` | for a window running as administrator: the first `x` says "X again to close … as administrator"; a second `x` within 0.65 s on the same window asks Windows (UAC) for permission |
  | `?` | short help |
  | `Esc` | back one step (help, hints, search text, a group in the overview), then close |
  | launcher: `Tab`, `/` | switch between search and commands |

  - The launcher opens in **search**, as before: every key types, so names
    beginning with x, f, h, j, k or l are easy to find, and Enter picks the first
    match. `Tab` switches to **commands**; the search line then says so and
    names what `x` would close. `/` or `Tab` go back to search. Pins are never
    closed; the filters work as before.
  - **What `x` closes:** only a window you selected: with `h`/`j`/`k`/`l`, the
    arrows, or by moving the pointer onto its card. Nothing is selected when a
    surface opens, and a pointer that happened to rest on a card selects
    nothing. The selected card is outlined in the accent color and named in
    the status line. Groups (stacks) in the overview, pins, hidden windows,
    StackFan's own windows, the shell, and windows on another virtual desktop
    are refused with a note.
  - **Typing is safe:** a key already held when a surface opens stays the app's
    until released, and if you were typing just before it opened (a key less
    than 0.5 s earlier), keys keep going to the app until you pause. Holding
    `x` closes at most one window; a second `x` within 0.65 s of a close never
    closes the next card. If you switch to another program while a surface is
    up, the surface closes; until it's gone, its keys (letters, Enter, arrows)
    go nowhere rather than into that program, while shortcuts and other keys
    go through. If `x` closed the window that had the focus and Windows
    focuses the next one, the surface keeps its keys. A key StackFan took
    stays StackFan's until released: holding Enter or `x` never repeats into
    the window that comes up. Any other key, a selection change, or leaving
    the surface forgets a first `x`.
  - **Save prompts:** a window asked to close may ask "Save changes?". If it does
    within 4 s (it's disabled under a modal prompt, or a window it owns takes
    the focus), the surface closes so the prompt can be answered.
  - Design notes: `x` and `f`/`hjkl`/`?`/`Esc` follow Vimium's meanings (close
    tab, link hints, scrolling directions, help, leave a mode); counts (`3x`)
    are left out on purpose, so a close can't be repeated. Hints use prefix-free
    labels from `fjdksla gh`: one key for up to 9 windows, two for the rest (12
    windows take 16 keystrokes in all, against 24 for fixed two-key labels; see
    `measured_keystrokes` in `src/vim_keys.rs`). The launcher stays search-first
    because the first key typed must never be a command.
- **Reload:** right-click the tray icon > Reload StackFan restarts it, like an
  AutoHotkey script's Reload: settings and gestures are read again and the
  input hooks are installed afresh, which also puts them back ahead of other
  programs' hooks (an AutoHotkey script using the same mouse button can
  otherwise take it first).
- **Exit:** right-click the tray icon > Exit StackFan.
- **Starts with Windows:** `deploy.ps1` adds a `StackFan` value under
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` pointing at the installed
  exe. Turn it off in Task Manager > Startup apps, or remove it with
  `Remove-ItemProperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Run StackFan`.

## How it works

| Piece | API |
|---|---|
| Gesture | `WH_MOUSE_LL` hook on its own thread; `src/gesture.rs` sums the cursor's heading changes and fires after about 0.9 of a turn, if the path also sweeps steadily around its own center (ellipses up to 3:1 and hand wobble are fine); `ShakeDetector` counts quick level left-right strokes while the fan or launcher is open; each built-in gesture checks its switch in `settings.txt` (`builtin.*`) |
| Two-button swipe | `src/chord.rs` decides, as pure state (`swipe` and `dispatch`: sideways, up or down, the same distance and ratio on both axes): a press of the first button (right by default, `desktop-swipe.order`) is swallowed and held up to `CHORD_MS`; the other button in time makes a chord, otherwise the held events (with any moves of up to 4 px) are sent again with `SendInput`, in order, with their original time stamps and a marker so the hook passes them. Replays leave the hook callback first (SendInput inside it stalls the hook until Windows' timeout); the hold uses a high-resolution waitable timer. `chord::Gate` is the hook's whole routing (hold, queue behind a pending replay, where each queued move lands); `src/chord_sim.rs` drives it with a modelled Windows cursor and replay thread to compare drags, clicks and chords by timing and button order (simulated times only: `cargo test --release chord_sim::tests::report -- --ignored --nocapture`). `src/chord_fixture.rs` checks clicks, double-clicks, drags, menus and swipes end to end in Windows Sandbox. The hook only posts: up goes to tiling's host as `Cmd::OpenOverview`, down to the control window with the window that had focus, which `window_close::Closer::close_focused` checks again (still focused, same identity, eligible, not elevated) before its one WM_CLOSE |
| Window stack | `EnumWindows` (z-order), `DWMWA_EXTENDED_FRAME_BOUNDS`, `DWMWA_CLOAKED`, Alt+Tab-style filtering |
| Cards | DWM thumbnails (`DwmRegisterThumbnail`): live, GPU-composited, nothing injected into other apps |
| Overlay | Three layered topmost windows: dim backdrop, color-keyed card host, click-through outline layer |
| Launcher | Six topmost windows: backdrop (takes all input), search line and bar, window previews, icon sphere, focus (a second preview of the grown window, so it shows in front of the sphere), hover ring and tooltip |
| Rounded previews | A DWM thumbnail in DirectComposition visuals with a rounded, antialiased clip (`src/previews.rs`), from dwmapi's undocumented `DwmpCreateSharedThumbnailVisual` (ordinal 147); square DWM thumbnails if that's unavailable |
| Tiling (the default `tiling` feature) | `SetWinEventHook` (move/size start and end, destroy, minimize, foreground, location) on the UI thread; a 15 ms timer during a drag; `WM_NCHITTEST` tells a border resize from a title-bar move; windows placed with `SetWindowPos` by visible frame (`src/tiling.rs`). The split tree is `src/tiling_model.rs`, the pause logic `src/tiling_drag.rs`, the highlight and tab strips `src/tiling_overlay.rs`, the overview `src/tiling_view.rs` (DWM thumbnails). Minimum sizes are learned from windows that refuse to shrink; a drop that can't fit puts everything back |
| Swap | `SetWindowPos` matching the visible frame (invisible borders accounted for), then `SetForegroundWindow` |
| Keys | The keyboard hook asks `src/key_gate.rs` whether a key is the open surface's (held keys, recent typing, focus); `src/vim_input.rs` turns it into `src/vim_keys.rs` actions (modes, hints, geometric selection) per surface; `x` goes to `src/window_close.rs` |
| Closing | One `PostMessage(WM_CLOSE)` (never terminated, never retried), after checking the window's identity (handle, process, thread, start time, session), integrity level, cloaking and virtual desktop. For an elevated window: `ShellExecuteEx` "runas" starts `stackfan.exe --stackfan-close-window <hwnd> <pid> <tid> <created> <deadline>`, which re-checks the same window, posts one WM_CLOSE and exits; it never starts the rest of StackFan |

DWM thumbnails can't be rotated, so the fan is an overlapping arc. Tilted cards
would need Windows.Graphics.Capture plus Direct2D rendering.

What the GPU does in the launcher: DWM scales and composites every live
preview (including the grown one) and all six layers, and clips the previews'
corners; no window's pixels are captured. What the CPU does: the sphere's icons are blended in software into
one bitmap per frame that DWM then composites, and the search line, bar,
tooltip and minimized windows' tiles are drawn with GDI. To keep that down, the
sphere is only redrawn when its picture changes (it still redraws every frame
while it spins or resizes, and never while it's hidden), a preview's place is
only sent when it changed, and the layers' opacity is only set while they fade
in. A rounded preview's thumbnail can't be resized once made, so it's scaled,
and made again at its new size when it would blur (grown past 1.1x) or, once
it holds still, when shrunk past 0.8x.
The close log line counts frames, sphere redraws, preview updates and
thumbnails made. Moving
the sphere to the GPU would mean Direct2D/DirectComposition through COM, which
the `windows-sys` bindings this project uses don't cover; not done.

## Tuning

- Gesture thresholds: `Config::default()` (circle) and `ShakeConfig::default()` (shake) in `src/gesture.rs`.
- Timing, dimming, hover lift: constants at the top of `src/fan.rs`.
- Fan shape: `fan_layout` and `FAN_STEP` in `src/geom.rs`.
- Launcher ring and focus: `ring_layout` and `focus_rect` in `src/geom.rs`;
  card sizes, sphere size, focus size and delay, and spring constants at the
  top of `src/launcher.rs`.
- Which windows count as beneath: `MIN_OVERLAP` in `src/stack.rs`.

## Build, test, deploy

```powershell
cargo test --release               # the release suite (timing tests expect --release)
cargo test --release --no-default-features   # the build without tiling
cargo run                          # debug build; logs also print to the console
cargo run -- --probe               # log the stack under the cursor and exit
.\scripts\deploy.ps1               # release build -> %LOCALAPPDATA%\Programs\StackFan
```

The toolchain is `stable-x86_64-pc-windows-gnu` (no Visual Studio needed).
`windows-sys` is pinned to 0.59 because newer versions need `dlltool`, which the
self-contained GNU toolchain can't run on its own.

Log: `%LOCALAPPDATA%\StackFan\stackfan.log` (tray menu > Open log folder).

Icon: `scripts\make-icon.ps1` draws `assets\stackfan.ico` (add `-Preview` for a
preview strip in `target\`). The tray icon is built from the embedded `.ico` at
runtime; `deploy.ps1` stamps the same file into the installed exe with
`UpdateResource`, since the GNU toolchain has no resource compiler.

## Known limits

- Tiling: a split needs room for both windows' minimums, e.g. two Arke
  windows (720x480 logical px times Arke's interface scale) side by side need
  twice that width plus the gap in physical px; on a 1920x1080 screen at 150%
  neither split fits, and tabs are offered instead. A window already docked in
  an arrangement doesn't make the arrangement grow; only a new pair grows.
- Tiling: arrangements aren't saved; after a restart the windows stay where they
  are, floating. A monitor or DPI change doesn't re-lay out an arrangement (drag
  a window or step in/out to refresh it). Apps that move their window with their
  own drag loop instead of Windows' (rare) can't be docked by dragging.
  With "Show window contents while dragging" off, Windows drags an outline and
  moves the window only on release; tiling follows the pointer, so previews and
  docking work the same, but the window itself jumps on release (the log says
  when a drag is an outline).
  Ctrl+Alt+Up/Down are rotate-screen keys on some older Intel graphics drivers;
  StackFan only takes them while an arranged window has the focus.

- Keys: letters, digits and `/` `?` are read by key position as on US layouts
  (the hook doesn't call `ToUnicode`, which disturbs dead keys). Tests drive
  everything after the hook (gate, surface keys, window_close, WM_CLOSE) with
  the tests' own windows on a hidden desktop; the hook itself and a real UAC
  prompt are only exercised by hand.
- `x x` on an elevated window shows the Windows permission prompt each time;
  StackFan never stays elevated. If the prompt is declined, nothing closes.
- Windows of elevated (admin) apps can be previewed but not moved unless StackFan
  also runs elevated. While an elevated window has focus, the gesture isn't seen.
- Minimized windows are skipped.
