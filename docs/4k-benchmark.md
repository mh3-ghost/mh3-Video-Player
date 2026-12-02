# 4K H.264 benchmark — 2026-11-25

On this machine, optimizing NV12 conversion raised median D3D11VA throughput
from 21.80 to 33.63 fps (54%). Software decoding remains faster at 46.33 fps.
Both paths decoded all 240 frames with matching presentation timestamps in
every pass. A D3D11VA surface was observed in each hardware pass.

## Setup

- CPU: AMD Ryzen 5 5600GT, 6 cores / 12 logical processors.
- GPU: Radeon RX 580; driver 31.0.21925.1001. A Virtual Display Driver is also installed.
- Application: Windows MSVC release profile, `ffmpeg-next` 9.0.0.
- Input: Big Buck Bunny, 3840×2160 H.264, 30 fps, 8 seconds, 240 frames, no audio.
- File: `test_media/bbb_h264_2160p_8s.mp4`, 9,499,064 bytes (9.06 MiB).
- SHA-256: `bda553189f18f32009fb5b5d7d1e6d3dd4c4e702b061a0f79ca1482463bb6969`.

The sample contains the initialization segment and the first two 4-second
video fragments from [Akamai's Big Buck Bunny stream](https://dash.akamaized.net/akamai/bbb_30fps/bbb_30fps.mpd).
Content: © 2008 Blender Foundation / www.bigbuckbunny.org,
[CC BY 3.0](https://peach.blender.org/about/).

## Original results

Each pass opens a fresh decoder. The order alternates between modes. Timing
starts after the file and decoder open and covers demuxing, decoding, GPU
download for D3D11VA, RGBA conversion, and the frame buffer copies used by the
player. Window rendering and audio playback are excluded.

| Pass | D3D11VA time | D3D11VA fps | Software time | Software fps |
|---|---:|---:|---:|---:|
| 1 | 10.951 s | 21.92 | 5.654 s | 42.45 |
| 2 | 11.114 s | 21.59 | 5.550 s | 43.24 |
| 3 | 11.010 s | 21.80 | 5.375 s | 44.65 |
| **Median** | **11.010 s** | **21.80** | **5.550 s** | **43.24** |

D3D11VA throughput was 0.50× software throughput before optimization.

## Optimized results

NV12 is first split into planar YUV420P without changing the chroma samples,
then converted using swscale's faster planar-to-RGBA path. Download and
conversion buffers are reused at a fixed size and format. Pixel tests compare
NV12 output with equivalent planar input, including odd dimensions and repeated
updates of the same buffers.

| Pass | D3D11VA time | D3D11VA fps | Software time | Software fps |
|---|---:|---:|---:|---:|
| 1 | 8.122 s | 29.55 | 5.534 s | 43.37 |
| 2 | 6.860 s | 34.99 | 5.180 s | 46.33 |
| 3 | 7.136 s | 33.63 | 4.850 s | 49.48 |
| **Median** | **7.136 s** | **33.63** | **5.180 s** | **46.33** |

Profiling the original path found roughly 20 ms/frame in NV12 conversion, versus
4.4–4.7 ms/frame after optimization. GPU download still takes approximately
16 ms/frame. The profiler is compiled only for tests and adds no runtime timers
to the application. Set `MH3_BENCH_PASSES=1` for a short profiling run; the default
is three passes.

Hardware throughput is now 0.73× software throughput, with the median above the
input's 30 fps. The slowest hardware pass was 29.55 fps, so this is not a promise
of consistently smooth rendering. Prefer software for this sample on this
machine: turn off **View → Hardware decoding (D3D11)** before reopening the file.
The benchmark does not change preferences.

The benchmark verifies full frame counts, output dimensions and buffer sizes,
strictly increasing timestamps, identical timestamp sequences across modes and
passes, and that hardware activation matches the requested mode. It does not
measure displayed frame drops or compare individual pixels. Results apply to
this sample and pipeline; GPU transfers and RGBA conversion are included in the
numbers above.

## Application playback

The release executable was also launched separately in each mode with isolated
settings at normal speed. Both runs reached the end of the clip and logged
`frame 240 pts 8.000s (end of file)`, then closed normally. The hardware run
logged `hardware decoding active`; the software run did not. Neither log
contained application warnings or errors. This confirms playback completion;
displayed frame drops were not counted.

## UI path — 2026-12-02

The window used to repaint at twice the frame rate and to build an egui
`ColorImage` for every picture: one 33 MB copy of the decoded bytes, one
per-pixel conversion to `Color32`, and one 33 MB texture upload. Measured on the
same machine with `benchmark_4k_upload` (three runs, 3840×2160 RGBA frame):

| Path | Run 1 | Run 2 | Run 3 | Median |
|---|---:|---:|---:|---:|
| `ColorImage::from_rgba_unmultiplied` | 10.21 | 12.00 | 8.67 | **10.21 ms/frame** |
| Direct texture upload (`write_texture`) | 17.82 | 6.38 | 6.50 | **6.50 ms/frame** |

The direct path is faster on the median but has a wide spread: one run was
slower than the old path, so treat the win as roughly 3–4 ms per 4K frame, not
as a guaranteed constant. The larger saving is the removed 33 MB
`extend_from_slice` copy and the eliminated 33 MB `ColorImage` allocation per
frame; those no longer exist in the render path.

The frames are uploaded as tightly packed rows. Widths whose row length is not a
multiple of wgpu's 256-byte copy pitch (for example 1366 px) are repacked by wgpu
itself; the upload test covers that case.

`pack_rgba` was also tried as a single whole-plane copy instead of one copy per
row. It is slower, so the row loop stays:

| Variant | Time per 4K RGBA frame |
|---|---:|
| Whole plane in one `extend_from_slice` | 12.11 ms |
| Row by row (kept) | **7.00 ms** |

Repaint scheduling now asks for one frame per picture instead of two: the decode
thread wakes the event loop with an `EventLoopProxy` as soon as a picture is
queued, the heartbeat interval is `1/fps` while playing, 100 ms while paused and
250 ms while the window is occluded. Both `benchmark_4k_upload` and
`benchmark_pack_rgba` are ignored tests; run them with `--ignored --nocapture`.

### Not done yet

Two deeper changes were measured for, not shipped:

- Uploading Y and UV planes and converting to RGB in a shader (removes the
  remaining swscale pass, cuts the upload from 33 MB to 12.4 MB per 4K frame).
- Keeping the D3D11VA surface as an external wgpu texture (removes the ~16 ms
  per-frame download). This needs shared NT handles through `wgpu-hal`; it is a
  separate project from the UI work above and cannot be checked without a
  display.

## Reproduce

Run in PowerShell from the repository root:

```powershell
.\scripts\download-4k-sample.ps1
$env:MH3_BENCH_FILE = (Resolve-Path '.\test_media\bbb_h264_2160p_8s.mp4').Path
$env:MH3_BENCH_FRAMES = '240'
cargo test --release --locked --offline benchmark_4k -- --ignored --nocapture
```

Skip the download command when the sample already exists. The download script
caps each fragment at 8 MiB and checks expected lengths and the complete file's
SHA-256. Media stays outside Git in the ignored `test_media/` directory. The
manual benchmark is ignored by the ordinary test suite.
