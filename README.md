# MH3 Video Player

A desktop video player for Windows, written in Rust.

**Stack:** winit 0.29 (window/events) · wgpu 0.20 (GPU surface) · egui 0.28 (UI) ·
ffmpeg-next 9.0 (demux/decode) · cpal 0.18 (audio out) · miniz_oxide 0.9 (the
deflate stream inside saved PNGs)

## Features

- **Video** — MP4, MKV, AVI, MOV, WebM, M4V, WMV, FLV, TS, MPEG, 3GP and anything
  else FFmpeg can open, scaled to fit the window with correct aspect ratio.
- **Audio** — decoded with FFmpeg, resampled to the output device's rate (48 kHz
  preferred) and channel layout as packed `f32`, played through a lock-free SPSC ring buffer. The
  realtime callback never waits on a mutex or allocates; if clock accounting is
  being updated, it outputs silence for that callback instead of blocking.
- **Audio tracks** — every audio stream in the file is listed by language, title
  and codec; switching one re-seeks to the same position and rebuilds the
  resampler at the current speed.
- **Audio output** — choose the system default or a specific device from
  Playback → Audio output. Switching preserves position, pause, speed, selected
  tracks and A-B looping; an unavailable device leaves the current output intact.
  The control bar draws a live waveform of the output after volume and mute.
- **Channel layout** — Audio → Channel layout sends the decoded sound to the
  speakers as Stereo, Mono (both channels to the centre), swapped left/right,
  left only or right only. The choice is saved and applied to every file.
- **A/V sync** — the master clock comes from *audio samples actually played*;
  video frames are scheduled against it and late frames are dropped, so picture
  and sound cannot drift.
- **Transport** — play/pause, stop, seek by clicking or dragging the timeline
  (while paused the picture follows the scrubber; during playback the seek is
  issued on release), ±5 s / ±10 s jumps, Home/End, frame-by-frame stepping,
  speed 0.25×–3× (video is retimed by the clock, audio by FFmpeg's `atempo`
  filter, so speech keeps its pitch), volume slider, mute, and single-file
  looping that restarts at the end.
- **Chapters** — chapter marks stored in the file are listed in Playback → Chapters;
  `Ctrl+←` / `Ctrl+→` jump to the previous or next one and the current chapter is
  highlighted in the list.
- **A-B loop** — set two points from the Playback menu (or the `A` / `B` keys)
  and the segment between them repeats. The loop window is shaded on the timeline
  and the repeat is driven by the decode thread, so it holds even while the UI is
  busy. This is the tool for learning a passage or comparing two takes.
- **Frame rate limit** — cap how many pictures per second are drawn, from
  Playback → Frame rate limit (off, presets such as 24/30/60, or any value up to
  360). Skipped pictures only affect the screen; audio keeps playing untouched,
  and lower caps cut GPU/CPU load on fast panels and at high speed.
- **On-screen display** — volume, mute, speed, seek, subtitle timing and picture
  changes flash briefly in the top-left corner of the picture, so feedback is
  visible without looking down at the status bar.
- **Frame capture** — `P` writes the picture on screen next to the video as
  `<name>_frame_001.png` (File → Screenshots picks another folder): a real PNG with per-row filtered scanlines, deflated
  through `miniz_oxide`. The container, CRC and filters are written in
  `utils/screenshot.rs`, so no image codec stack is pulled in.
- **Copy file path** — File → Copy file path puts the path of the playing file
  on the clipboard.
- **Subtitles** — an `.srt`, `.ass`, `.ssa` or `.vtt` next to the video is
  picked up automatically (any letter case), or load one by hand; `V` hides and
  shows it. Parsing is in `utils/subtitle.rs`, drawing in `ui/controls.rs`.
  Files are read as UTF-8 (with or without a BOM), UTF-16 with a BOM, or as
  Windows-1256 when they are not valid UTF-8, so older Persian subtitle files
  show correct letters. Persian/Arabic text is reshaped into joined letter
  forms and reordered right-to-left in `utils/text.rs`, because egui has no
  shaping or bidi pass of its own.
  Subtitles → Appearance controls text color, background opacity and outline.
- **Bitmap subtitles** — PGS (Blu-ray), VobSub/DVD and DVB subtitle tracks are
  decoded into pictures by a background worker in `player/bitmap_subs.rs` and
  drawn over the video, so films without a text track show subtitles too.
  A cache of up to 64 MiB / 1,024 completed cues restores recently decoded
  pictures immediately on repeat seeks; uncached regions still need decoding.
- **Single instance** — a second launch hands its files to the running window
  and exits; independent request files under
  `%LOCALAPPDATA%\MH3VideoPlayer\requests` keep simultaneous launches separate.
- **Mini player** — `Ctrl+Shift+M` switches to a compact 420×260 always-on-top
  layout. Restore returns to the previous window, maximized or fullscreen mode;
  the ordinary window size is kept for the next session.
- **Display stays awake** — playback holds the display and the system awake and
  releases them when it pauses, so a long film never trips the screen saver.
- **Picture adjustments** — brightness, contrast, saturation and gamma update
  the current frame even while paused; View → Adjustments also provides zoom.
- **Drag to pan** — a zoomed picture is moved by dragging it with the mouse and
  the view is clamped to the frame, so no gap shows at the edges.
- **Network sources** — open HTTP(S), RTSP, RTMP, TCP or UDP URLs from File →
  Open URL. M3U/M3U8 playlists accept URLs and resolve relative file paths
  against the playlist's folder. Network sources keep the local open-dialog
  folder unchanged; their frame captures are saved in the working directory.
- **Seek previews** — hovering or dragging the timeline shows a thumbnail of
  the frame at that point plus its time. Previews decode on a separate thread
  with its own decoder, are cached, and never disturb playback.
- **Per-file resume and bookmarks** — every file remembers where you stopped
  and its own bookmarks, so switching between several videos does not lose
  them. Settings from older releases (a single resume point) are migrated.
- **Hardware decoding** — the Windows build asks FFmpeg for D3D11VA and falls
  back to software automatically when the GPU or codec cannot use it. Toggle it
  in the View menu; the choice applies to the next file opened.
- **Deinterlace** — View → Deinterlace blends odd lines for DVD, TS and other
  interlaced sources; it is off by default so progressive video stays sharp.
- **Audio normalization** — View → Audio normalization lifts quiet dialogue and
  tames loud passages with FFmpeg's `dynaudnorm`, rebuilt on the fly without a seek.
- **Sleep timer** — Playback → Sleep timer pauses after 15–90 minutes or at the
  end of the current file, with the remaining time in the status bar.
- **Playlist** — open one file, or add several; `PageDown` / `PageUp` walk the
  list and the next file starts by itself when one ends (unless looping is on).
  `Ctrl+L` (or View → Playlist panel) shows a side panel where entries can be
  played, dragged into another order, removed or cleared, with Shuffle and
  Repeat-all toggles; the list is restored on the next start. Missing files are
  dropped when it is restored.
- **Remembers the session** — volume, mute, rate, looping, audio output, subtitle
  appearance, picture adjustments, window size, the open-dialog folder, the
  recent-file list, the screenshot folder and the playlist are restored on the
  next start
  (`%APPDATA%\mh3-video-player\settings.txt`). Existing settings from the
  former `video-player` directory are migrated automatically.
- **UI** — dark theme, auto-hiding control bar, loop toggle, inline volume,
  speed menu, status bar with resolution, fps, the frame on screen (number and
  pts) and codec, playback statistics window,
  keyboard-shortcut window, fullscreen (F11), drag & drop, recent files, and a
  right-click context menu on the picture for play/stop, snapshots, bookmarks,
  fit, rotation, adjustments and the fps cap.
- **Stable GPU texture** — one video texture is created and then updated in
  place; no per-frame allocation.

## Extended library and playback tools

- **Editable shortcuts:** Help → Keyboard shortcuts opens the binding editor.
  Select Change and press a key combination; conflicts are rejected. Clear
  disables an action, and Restore default shortcuts resets the complete set.
- **Media library:** View → Media library supports persistent multiple folders,
  recursive background scans, thumbnail cards, search, and watched/unfinished
  filters. Right-click a card to change its watched status. Scans can be cancelled.
- **Per-video choices:** audio track, subtitle source, and audio/subtitle timing
  are restored for each video. View → Playback preferences accepts preferred
  audio and subtitle language codes in priority order, for example **fa,en**.
- **Subtitle transcript:** Subtitles → Subtitle transcript searches cue text,
  copies text, and seeks to a selected line with the current subtitle delay.
  Internal text tracks contain the cues decoded so far; an external subtitle
  file provides the entire transcript. Bitmap tracks have no searchable text.
- **Subtitle synchronization:** Subtitles → Synchronize subtitles accepts two
  matching subtitle/video reference times. It corrects offset and clock drift,
  exports an adjusted UTF-8 SRT, and loads it with zero additional delay.
- **Network playback:** remote opens run in the background, with cancellable I/O,
  timeout, a bounded compressed-packet buffer, and up to six reconnect attempts
  with backoff. Playback preferences controls buffer duration, timeout and retry.
  Actual buffered duration can be lower than requested when memory/packet caps
  are reached. A network error is displayed and does not advance the playlist.
- **Windows integration:** the existing media-key preference enables Windows
  system media controls, including title, playback state and seek position.
  Legacy global keys remain a fallback when Windows integration is unavailable.
  Playback preferences → Default apps registers MH3 as a potential file handler
  for the current user and opens Windows Settings for the user's choice.
- **Local subtitle generation:** Subtitles → Generate subtitles locally selects
  a whisper.cpp **whisper-cli executable** and compatible **local model**, then
  extracts the selected audio track into a temporary mono 16 kHz WAV and creates
  an SRT in a background job. Progress and cancellation are supported. Models
  are supplied by the user; the player does not download them or upload audio.
  A multilingual model is required for Persian (an .en model is English only).
  Decoded audio is limited to 2 GiB per job. Transcription quality and speed depend
  on the selected model and computer; generated text should be reviewed.

Additional state is stored under %APPDATA%/mh3-video-player in
shortcuts.txt, preferences.txt, library.bin and transcription.txt.
Library thumbnails use a bounded disk cache. Per-file track choices are kept
for up to 1,000 source paths and do not modify the media files.

## Build

FFmpeg is installed through **vcpkg** at `C:/vcpkg`. `.cargo/config.toml` already
exports `VCPKG_ROOT` for the build script, so:

- Install Rust stable for the MSVC toolchain and LLVM (for `libclang`).
- Install FFmpeg with `C:\vcpkg\vcpkg.exe install --classic ffmpeg:x64-windows`.

```
cargo build --release
```

Run the automated checks locally with `cargo fmt --all -- --check`,
`cargo clippy --all-targets -- -D warnings`, and `cargo test --locked`.

The output is `target/release/mh3-video-player.exe`. To launch the EXE directly
or distribute it, place the DLLs from `C:/vcpkg/installed/x64-windows/bin`
next to the executable. `cargo run` locates the build's DLLs automatically.

For a distributable Windows package, use the `Release` GitHub Actions workflow
by pushing a tag such as `v0.1.6`. It creates a ZIP containing the EXE, FFmpeg
DLLs, README, MIT license and FFmpeg's LGPL notice, builds the MSI, and attaches
both files and `SHA256SUMS.txt` to the GitHub release. The tag must exactly match
the Cargo package version. Formatting, Clippy and tests each gate publication.

To build a per-user MSI, run `scripts\build-msi.ps1`. If WiX Toolset 3.14.1 is
not installed, the script downloads it into `target\wix314`; set `WIX3_BIN` or
pass `-WixBinPath` to reuse an existing copy. `light.exe` runs with ICE
validation enabled, so the service behind Windows Installer must be running.
The MSI installs under `%LOCALAPPDATA%\MH3 Video Player` and creates a Start
Menu shortcut; it does not require administrator access. Pass
`-OutputDirectory dist` to write it somewhere other than `target\installer\`.
The app icon sources are in `assets/`; regenerate the PNG and multi-size ICO with
`python assets/generate-icon.py` (requires Pillow). Windows builds embed the ICO
using the Windows SDK resource compiler.

Run with a file:

```
cargo run --release -- "C:\path\to\video.mp4"
```

### Manual 4K benchmark

Download an 8-second, 3840×2160 H.264 sample (240 frames, 9.5 MB) and compare
D3D11VA with software decoding in PowerShell:

```powershell
.\scripts\download-4k-sample.ps1
$env:MH3_BENCH_FILE = (Resolve-Path '.\test_media\bbb_h264_2160p_8s.mp4').Path
$env:MH3_BENCH_FRAMES = '240'
cargo test --release --locked --offline benchmark_4k -- --ignored --nocapture
```

The sample joins two complete DASH fragments from
[Akamai's Big Buck Bunny test stream](https://dash.akamaized.net/akamai/bbb_30fps/bbb_30fps.mpd)
with their initialization segment. Big Buck Bunny is © 2008 Blender Foundation /
www.bigbuckbunny.org,
[CC BY 3.0](https://peach.blender.org/about/). The script downloads only 9,499,064
bytes and verifies fragment sizes and the complete file's SHA-256 before saving
the sample in `test_media/`.

The ignored test requires a working D3D11VA adapter and runs three passes per
mode, alternating their order. It verifies hardware activation, all expected
frames, matching timestamps, and RGBA dimensions, then prints median throughput.
Timing includes GPU-to-memory transfers and RGBA conversion; window rendering
and audio playback are excluded. For another local 4K H.264 file, change
`MH3_BENCH_FILE` and set `MH3_BENCH_FRAMES` to its known frame count, or remove
that variable when the count is unknown. Ordinary tests do not need this file.

Measured results and the test setup are in [the 4K benchmark report](docs/4k-benchmark.md).

## Keyboard shortcuts

| Key | Action |
|---|---|
| `Space` | Play / pause |
| `←` / `→` | Seek 5 s |
| `Shift+←` / `Shift+→` | Seek four times the configured step |
| `↑` / `↓` | Volume |
| `M` | Mute |
| `F` / `F11` | Fullscreen |
| `Home` / `End` | Jump to start / end |
| `[` / `]` | Slower / faster |
| `.` / `,` | Next / previous frame (pauses) |
| `L` | Loop the file |
| `A` / `B` | Set the A-B loop start / end point |
| `P` | Save the current frame as an image |
| `V` | Subtitles on / off |
| `Ctrl+↑` / `Ctrl+↓` | Move subtitles up / down |
| `G` / `H` | Subtitle delay −100 ms / +100 ms |
| `Z` / `X` | Subtitle size smaller / larger |
| `PageUp` / `PageDown` | Previous / next file in the playlist |
| `Ctrl+←` / `Ctrl+→` | Previous / next chapter |
| `Ctrl+L` | Playlist panel |
| `Ctrl+O` | Open file |
| `S` | Playback statistics |
| `F1` | Shortcut list |
| Right click | Context menu on the picture |
| Double click | Fullscreen |

## Structure

```
src/
  main.rs              entry point, winit event loop
  player/
    decoder.rs         Media: demuxer + video/audio decoders, swscale, swresample
                       and the atempo filter that keeps pitch at other speeds
    convert.rs         reusable NV12/planar/RGBA conversion buffers
    engine.rs          Player: decode thread, commands, frame hand-off
    audio.rs           cpal output stream + ring buffer
    hw.rs              D3D11VA device attach and GPU-to-memory frame download
    preview.rs         background decoder for the timeline thumbnails
    sync.rs            playback clock (audio-sample based) and shared state
    video.rs           the GPU texture that video frames are uploaded into
  ui/
    mod.rs             window, render loop, panels, menus, overlays
    controls.rs        seek bar, transport buttons, control bar widgets
  utils/
    color.rs           palette + egui theme
    format.rs          time / size formatting
    logger.rs          stderr + player.log logging
    screenshot.rs      PNG writer for "save frame"
    settings.rs        preferences and recent files between runs
    subtitle.rs        SRT parsing and cue lookup
```

## Notes

- The decode thread owns all FFmpeg objects, including reusable conversion
  buffers. `Media` can move between threads but is never shared between them.
- When the file has no audio track (or no output device is available), the clock
  falls back to wall time scaled by the playback speed.
- `%APPDATA%\mh3-video-player\player.log` records what was opened and any failures.
- Frame stepping pauses first: a forward step decodes the next picture, a
  backward step re-seeks half a frame before the previous one, because a
  decoder cannot walk backwards.
- Settings are written on exit (and after opening a file), so a hard kill of the
  window can lose the last change.
- Subtitle files support UTF-8, UTF-16 with a BOM and Windows-1256, including
  older Persian subtitle files.
- Subtitles are shaped for Arabic script (contextual letter forms plus a
  right-to-left pass over each line). That covers Persian well, but a full bidi
  engine would be needed for bidirectional multi-script paragraphs. File names
  shown in the UI go through the same shaping with a left-to-right base
  (`for_ui`), so a Persian file name reads correctly without flipping the rest
  of the path.
- Text subtitle tracks stored inside the file (`srt`, `ass`, `ssa`, `webvtt` in
  MKV) are read straight from the demuxer and listed in the Subtitles menu under
  *Internal tracks*; the first supported track is picked when the file has no
  matching `.srt` next to it. PGS, VobSub/DVD and DVB bitmap tracks are decoded
  into pictures by a separate worker and displayed over the video.
- Subtitle position can be moved up or down (Ctrl+↑/↓ or the Subtitles menu),
  timing can be shifted (G/H), and text size can be changed (Z/X); these are
  remembered between runs.
- The picture can be shown as Fit, Stretch, or Fill (crop) from the View menu.
- `player.log` records the frame number and pts (`frame 123 pts 5.125s`) at every
  seek, frame step, stop, loop and end of file, and for every saved frame. The
  frame number is derived from the picture's own pts, so it stays correct after a
  seek; playing frames are not logged one by one to keep the file small.
