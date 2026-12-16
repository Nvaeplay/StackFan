# StackFan

Circle the mouse twice over a window and the windows stacked beneath
it fan out as live previews. Click one and it comes to the front, taking the size
and position of the window you circled. Built for FancyZones layouts, where
several windows share one zone.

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
  - one sphere in the middle carrying both the pinned apps, as glossy glass
    icons, and every open window, its own live contents wrapped onto the
    sphere's surface (no card around it). The most recent window faces you;
    the others go in bands round the sphere's middle, nearest the front
    first, with the icons in the gaps. Drag anywhere on it, windows included,
    to spin it (it keeps spinning when let go): that's how to reach what's
    round the back. With windows on it the sphere doesn't turn on its own;
    with only pinned apps it turns slowly and stops under the cursor. A pill
    under an icon means the app is running; a soft glow all around it means
    the app has a window on the current desktop. Minimized windows show
    their app's icon on a glass plate, bent onto the sphere the same way.
    The sphere grows to carry the windows and goes back to the pinned apps'
    size when none is shown (Pinned filter, or a search no window matches);
    icons, windows and the size all glide to their new places.
  - Rest the cursor on a window and its contents peel off the sphere and
    unroll, flat and sharp, in the middle, big enough to read, while the
    sphere sinks back a little; move off and it folds back onto its spot.
    You can carry the cursor from the window to the preview: passing over
    other things on the way doesn't take the hover unless you rest on one.
    Only what shows takes the cursor: everything under a preview is reached
    once you leave the preview and it folds away. Set `CURVED_SURFACES` to
    false in `src/launcher.rs` for the ring of window cards instead. How big
    a preview gets:
    - most windows (editors, browsers, chats, anything unrecognized) cover
      60% of the area between the search line and the filter bar, or twice
      their resting preview (on the sphere, their size at its front) if
      that's bigger;
    - photo viewers, video players, and in a browser a YouTube video or an
      image file grow about 1.6x, enough to see what it is;
    - never past the biggest whole fit between the search line and the bar,
      so a tall window on a wide monitor (or the reverse) fills the height
      (width) instead.

    Tray menu > Launcher preview size picks Readable (default), Medium or
    Small, and whether photos and video get the readable size too (saved as
    `launcher.zoom`, 0.50-1.25, and `launcher.media_zoom` in `settings.txt`).
    With Windows' Animation effects off, the preview is simply there at full
    size after the same short rest, and the sphere stays put.

  Hover for the name; click to switch (or start a pinned app); Shift+click or
  middle-click starts a new instance. Just type to search: Enter picks the
  first match, and the sphere turns it to the front. Esc clears the search,
  then closes. The bottom bar filters Windows / All / Pinned. Right-click, a
  left-right shake or a click on empty space also closes it.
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
| Launcher | Five layered topmost windows: backdrop (takes all input), window previews, icon sphere, focus (a second DWM thumbnail of the grown preview, so it shows in front of the sphere), hover ring and tooltip |
| Swap | `SetWindowPos` matching the visible frame (invisible borders accounted for), then `SetForegroundWindow` |

DWM thumbnails can't be rotated, so the fan is an overlapping arc. Tilted cards
would need Windows.Graphics.Capture plus Direct2D rendering.

What the GPU does in the launcher: DWM scales and composites every live
preview (including the grown one) and all five layers; no window's pixels are
captured. What the CPU does: the sphere's icons are blended in software into
one bitmap per frame that DWM then composites, and the search line, bar,
tooltip and minimized windows' tiles are drawn with GDI. To keep that down, the
sphere is only redrawn when its picture changes (it still redraws every frame
while it spins or resizes, and never while it's hidden), a thumbnail's place is
only sent to DWM when it changed, and the layers' opacity is only set while
they fade in.
The close log line counts frames, sphere redraws and thumbnail updates. Moving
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
