# StackFan

Circle the mouse twice over a window and the windows stacked beneath
it fan out as live previews. Click one and it comes to the front at its own size
and position. Shift-click it to have it take the size and position of the window
you circled instead, as for FancyZones layouts where several windows share one
zone.

## Using it

StackFan has three built-in gestures: two clockwise loops open the fan, a
left-right shake closes it, and three counter-clockwise loops turn the fan
gesture off or on. Each can be switched off in Gesture Studio; their actions
are fixed. Everything else, the launcher included, is a gesture you record.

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
  first match, and the sphere turns it to the front. Esc clears the search,
  then closes (while a preview's zoom menu is open, Esc closes only the menu).
  The bottom bar filters Windows / All / Pinned. Right-click anywhere but a
  live preview, a left-right shake or a click on empty space also closes it.
  `stackfan --probe-taskbar` logs the apps it finds; `stackfan --preview-tiles
  out.bmp` renders the glass tiles to an image.
- **Split with a file manager (workspaces):** in the launcher, right-click a
  window's live preview:
  - **Split with File Explorer: side by side / top and bottom** opens a new
    file manager window and shares the window's spot with it. A file manager
    window splits with its own kind (Arke with Arke, Explorer with Explorer),
    in the folder it shows where that can be done; any other app splits with
    the one picked under **File manager for other apps** (installed ones only,
    File Explorer unless you pick another; kept as `workspace.file_manager` in
    `settings.txt`, nothing in Windows is changed). The spot is the window's
    own frame, or its monitor's work area if it was maximized, so a
    FancyZones zone keeps its size: the split never spills out of it.
  - A new window is only moved straight away when StackFan saw it showing
    the folder it asked for (Explorer opened from an Explorer window, Arke
    from an Explorer or Arke window). Otherwise one new window of that file manager appearing
    could be one you opened yourself, so nothing moves: the window's menu
    then offers **Put the new ... window here (check it's the one just
    opened)**, which you pick once you've seen it. While it opens, the menu
    has **Stop waiting for ...**; an answer after that is ignored.
  - **Split with an open window ▸** does the same with a window you pick from
    the list instead of opening one. Use it when a file manager can't be asked
    for a separate new window (see the table below): StackFan never falls back
    to another file manager on its own. A Files window points here, since
    Files hands a new window request to the Files window already open.
  - Right-click any window of the arrangement to split its part again (as
    deep as you like), **Focus this region** (that part fills the whole spot,
    the others stay behind it), **Step out** (the part around it fills the
    spot), **Show the whole arrangement**, or **End the arrangement**.
  - Ending puts every window back where it was before it joined (a file
    manager StackFan opened goes back to where it opened). Nothing is ever
    closed. Closing a window of the arrangement gives its part to its
    neighbor; dragging one to another monitor takes it out; a minimized one
    keeps its part; one on another virtual desktop is left alone.
  - A part is never smaller than 160x120 (at 100% scaling) or than what the
    window itself allows; a split that wouldn't fit is refused with a short
    note, and if Windows refuses to move a window (an elevated one), every
    window moved is put back.
  - It only happens when you ask, lasts while StackFan runs (in memory only;
    a reload or exit leaves the windows where they are), and only moves the
    windows in the arrangement. A recorded gesture can do it too (action
    "Split with file manager", Windows group): it splits the window where the
    gesture starts, side by side or top and bottom by its shape.
  - `stackfan --workspace HWND STEP...` runs the same menu from the command
    line, in its own process, for tests: `menu`, `pick TEXT`, `target HWND`,
    `target new`, `wait MS` (see `src/workspace_cli.rs`).
    `scripts/workspace_harness.py stackfan.exe --out r.json --offscreen` runs
    it on three test windows of its own on a hidden Win32 desktop (pair, pair
    again, focus, step out, whole arrangement, end) and measures every move.

  How each file manager is opened (`src/explorer_shell.rs`). None of these
  was tried live on a desktop: the launch commands come from each product's
  documentation or source, and the window matching was tested against
  recorded window lists, offscreen.

  | File manager | New window command | Folder | Checked against |
  |---|---|---|---|
  | File Explorer | `explorer.exe "<folder>"`; none: its start location | folder: seen in the new window. Start location: confirm | Windows docs; offscreen tests |
  | Arke | `arke.exe --new-window "<folder>"` | folder: asked of the new window (Arke's `state` message). None: confirm | Arke 0.13.2 (installed here) and its v0.13.2 source; offscreen tests |
  | Files | folder: `files-stable:?folder=<encoded>` (Files' own new-window link, `files-preview:` for Preview); none: `files-stable.exe`, only while no Files window is open | not reported: confirm | Files 4.4 source; not installed here |
  | Directory Opus | `dopusrt.exe /open "<folder>"`; none: `dopusrt.exe /cmd Go NEW` (a default Lister) | not reported: confirm | Directory Opus manual (DOpusRT, Go NEW); not installed here |
  | Total Commander | `TOTALCMD64.EXE /N /L="<folder>"`; none: `/N` | not reported: confirm | TC command-line help; not installed here |

  The folder is the source window's when it can be read: any file manager
  opened from an Explorer window, and Arke opened from an Arke window. Apps,
  and other file managers' windows, open the manager on its start location.
  "Confirm" means the menu offers the new window instead of moving it (see
  above).

  A tab opened in an existing window, two new windows at once, a window
  showing another folder, no window within the time limit (5 s; Arke up to
  10 s while its window is asked for its folder; up to 20 s more queued
  behind an earlier request), or a source window that closed meanwhile all
  end with nothing moved and a short note.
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
| Window stack | `EnumWindows` (z-order), `DWMWA_EXTENDED_FRAME_BOUNDS`, `DWMWA_CLOAKED`, Alt+Tab-style filtering |
| Cards | DWM thumbnails (`DwmRegisterThumbnail`): live, GPU-composited, nothing injected into other apps |
| Overlay | Three layered topmost windows: dim backdrop, color-keyed card host, click-through outline layer |
| Launcher | Six topmost windows: backdrop (takes all input), search line and bar, window previews, icon sphere, focus (a second preview of the grown window, so it shows in front of the sphere), hover ring and tooltip |
| Rounded previews | A DWM thumbnail in DirectComposition visuals with a rounded, antialiased clip (`src/previews.rs`), from dwmapi's undocumented `DwmpCreateSharedThumbnailVisual` (ordinal 147); square DWM thumbnails if that's unavailable |
| Swap | `SetWindowPos` matching the visible frame (invisible borders accounted for), then `SetForegroundWindow` |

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
cargo test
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

- Windows of elevated (admin) apps can be previewed but not moved unless StackFan
  also runs elevated. While an elevated window has focus, the gesture isn't seen.
- Minimized windows are skipped.
- Workspaces: a new file manager window is told apart from one you open at the
  same moment only by its folder; a window of yours on the same folder,
  opened during the wait, is taken for StackFan's (ending the arrangement puts
  it back where it was). Only one file manager is opened at a time; if one
  hangs, later splits wait for it (Stop waiting frees the menu, not that
  request). StackFan doesn't follow windows moved between monitors by
  FancyZones or Windows while arranged: the next step puts them back in
  their cells, or takes out one dragged to another monitor.
