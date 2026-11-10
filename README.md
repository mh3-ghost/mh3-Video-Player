# Video Player

A desktop video player for Windows, written in Rust.

**Stack:** winit 0.29 (window/events) · wgpu 0.20 (GPU surface) · egui 0.28 (UI) ·
ffmpeg-next 9.0 (demux/decode) · cpal 0.18 (audio out)

## Features

- **Video** — MP4, MKV, AVI, MOV, WebM, M4V, WMV, FLV, TS, MPEG, 3GP and anything
  else FFmpeg can open, scaled to fit the window with correct aspect ratio.
- **Audio** — decoded with FFmpeg, resampled to the output device's rate (48 kHz
  preferred) as stereo `f32`, played through a lock-free SPSC ring buffer. The
  audio callback never takes a mutex, so a decode stall cannot glitch the
  sound card.
- **A/V sync** — the master clock comes from *audio samples actually played*;
  video frames are scheduled against it and late frames are dropped, so picture
  and sound cannot drift.
- **Transport** — play/pause, stop, seek by clicking or dragging the timeline
  (the seek is issued on release, not per frame), ±5 s / ±10 s jumps, Home/End,
  speed 0.25×–4× (video is retimed by the clock, audio by resampling), volume
  slider, mute.
- **UI** — dark theme, auto-hiding control bar, inline volume, speed menu,
  status bar with resolution/fps/codec, playback statistics window,
  keyboard-shortcut window, fullscreen (F11), drag & drop, recent files.
- **Stable GPU texture** — one video texture is created and then updated in
  place; no per-frame allocation.

## Build

FFmpeg is installed through **vcpkg** at `C:/vcpkg`. `.cargo/config.toml` already
exports `VCPKG_ROOT` for the build script, so:

```
cargo build --release
```

The output is `target/release/video-player.exe`. The FFmpeg DLLs
(`avcodec-*.dll`, `avformat-*.dll`, `avutil-*.dll`, `swresample-*.dll`,
`swscale-*.dll`, `avfilter-*.dll`, `avdevice-*.dll`) are copied into
`target/release/` by the `ffmpeg-sys-next` build script; keep them next to the exe
if you move it.

Run with a file:

```
cargo run --release -- "C:\path\to\video.mp4"
```

## Keyboard shortcuts

| Key | Action |
|---|---|
| `Space` | Play / pause |
| `←` / `→` | Seek 5 s |
| `↑` / `↓` | Volume |
| `M` | Mute |
| `F` / `F11` | Fullscreen |
| `Home` / `End` | Jump to start / end |
| `Ctrl+O` | Open file |
| `S` | Playback statistics |
| `F1` | Shortcut list |
| Double click | Fullscreen |

## Structure

```
src/
  main.rs              entry point, winit event loop
  player/
    decoder.rs         Media: demuxer + video/audio decoders + swscale/swresample
    player.rs          Player: decode thread, commands, frame hand-off
    audio.rs           cpal output stream + ring buffer
    sync.rs            playback clock (audio-sample based) and shared state
    video.rs           the GPU texture that video frames are uploaded into
  ui/
    mod.rs             window, render loop, panels, menus, overlays
    controls.rs        seek bar, transport buttons, control bar widgets
  utils/
    color.rs           palette + egui theme
    format.rs          time / size formatting
    logger.rs          stderr + player.log logging
```

## Notes

- The decode thread owns all FFmpeg objects. `SwsContext` is wrapped in a
  `Send` newtype because FFmpeg's scaler is only used from the thread that owns
  it — `ffmpeg-next` does not mark it `Send`.
- When the file has no audio track (or no output device is available), the clock
  falls back to wall time scaled by the playback speed.
- `player.log` next to the executable records what was opened and any failures.
