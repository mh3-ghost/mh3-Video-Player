# MH3 Video Player 0.1.0 (Windows x64)

A desktop video player for Windows, written in Rust (winit + wgpu + egui + FFmpeg).

## What's in this release

- Plays MP4, MKV, AVI, MOV, WebM, M4V, WMV, FLV, TS, MPEG, 3GP and anything FFmpeg
  decodes; opens HTTP(S), RTSP, RTMP, TCP and UDP sources too.
- Hardware decoding through D3D11VA, with a D3D12-first GPU backend and a
  software fallback; frame rate limit to save power.
- Audio device selection, A/V sync driven by the samples actually played, and an
  automatic fall-back to the wall clock when audio stalls.
- Subtitles: external `.srt`/`.ass`/`.ssa`/`.vtt` next to the video and text
  tracks inside the file, with Arabic-script shaping, adjustable position and
  timing.
- Playlist, chapters, A-B loop, sleep timer, frame stepping, frame capture (`P`)
  and thumbnails on the seek bar.
- Per-file resume and bookmarks; volume, rate, audio output and subtitle choices
  are remembered between runs.

## Download and install

`mh3-video-player-v0.1.0-windows-x64.zip` — unzip it anywhere and run
`mh3-video-player.exe`. Windows 10 or 11, 64-bit. The FFmpeg DLLs and their
license file are inside the zip.

Windows SmartScreen may warn about an unsigned executable: choose **More info**
then **Run anyway**.

---

# پخش‌کننده ویدیو MH3 نسخه ۰.۱.۰ (ویندوز ۶۴ بیتی)

یک پخش‌کننده‌ی ویدیوی دسکتاپ برای ویندوز، نوشته‌شده با Rust (winit + wgpu + egui + FFmpeg).

## آنچه در این نسخه هست

- پخش MP4، MKV، AVI، MOV، WebM، M4V، WMV، FLV، TS، MPEG، 3GP و هر قالبی که
  FFmpeg پشتیبانی می‌کند؛ همچنین باز کردن آدرس‌های HTTP(S)، RTSP، RTMP، TCP و UDP.
- رمزگشایی سخت‌افزاری با D3D11VA، با اولویت بک‌اند گرافیکی D3D12 و مسیر
  نرم‌افزاری به‌عنوان جایگزین؛ محدودکننده‌ی نرخ فریم برای صرفه‌جویی در مصرف.
- انتخاب دستگاه خروجی صدا، همگام‌سازی صدا و تصویر بر اساس نمونه‌هایی که واقعاً
  پخش می‌شوند و بازگشت خودکار به ساعت دیوار وقتی صدا متوقف می‌شود.
- زیرنویس: فایل‌های `.srt`/`.ass`/`.ssa`/`.vtt` کنار ویدیو و ترک‌های متنی داخل
  فایل، با شکل‌دهی صحیح حروف فارسی/عربی، جابه‌جایی جایگاه و تنظیم زمان.
- لیست پخش، فصل‌ها، تکرار A-B، تایمر خواب، گام به گام فریم، عکس‌برداری از تصویر
  (`P`) و تصویر بندانگشتی روی نوار زمان.
- ادامه‌ی پخش از محل توقف و نشانک‌ها برای هر فایل؛ صدا، سرعت، خروجی صدا و
  زیرنویس انتخابی بین اجراها حفظ می‌شوند.

## دانلود و نصب

فایل `mh3-video-player-v0.1.0-windows-x64.zip` — آن را در هر مسیری از حالت فشرده
خارج کنید و `mh3-video-player.exe` را اجرا کنید. ویندوز ۱۰ یا ۱۱، نسخه ۶۴ بیتی.
فایل‌های DLL مربوط به FFmpeg و فایل مجوز آن داخل zip هستند.

ممکن است Windows SmartScreen درباره‌ی اجرای بدون امضا هشدار بدهد: **More info**
و سپس **Run anyway** را انتخاب کنید.
