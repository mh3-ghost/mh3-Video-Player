# 4K H.264 benchmark — 2026-11-25

On this machine, the current software path converted 4K H.264 frames about
twice as fast as D3D11VA. Both paths decoded all 240 frames with matching
presentation timestamps in every pass. A D3D11VA surface was observed in each
hardware pass, confirming that FFmpeg used the GPU.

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

## Results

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

D3D11VA throughput was 0.50× software throughput. The hardware path fell below
the input's 30 fps; software decoding exceeded it on this short sample. Prefer
software for this 4K sample on this machine: turn off **View → Hardware decoding
(D3D11)** before reopening the file. The benchmark does not change preferences.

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
