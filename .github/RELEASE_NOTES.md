# MH3 Video Player 0.1.6 (Windows x64)

A desktop video player for Windows, written in Rust (winit + wgpu + egui + FFmpeg).

## What's in this release

- Plays MP4, MKV, AVI, MOV, WebM, M4V, WMV, FLV, TS, MPEG, 3GP and anything FFmpeg
  decodes, including H.264 and H.265/x265 video; opens HTTP(S), RTSP, RTMP, TCP
  and UDP sources too.
- Hardware decoding through D3D11VA, with a D3D12-first GPU backend and a
  software fallback; frame rate limit to save power.
- Audio device selection, A/V sync driven by the samples actually played, and an
  automatic fall-back to the wall clock when audio stalls. Volume goes up to
  200% with a soft limiter so boosted peaks never clip.
- A seek resumes at the requested frame instantly: frames between the keyframe
  and the target are decoded but no longer converted, so playback neither
  stutters nor drifts.
- Subtitles: external `.srt`/`.ass`/`.ssa`/`.vtt` next to the video and text
  tracks inside the file, with Arabic-script shaping, adjustable position and
  timing.
- Playlist, chapters, A-B loop, sleep timer, frame stepping, frame capture (`P`)
  and thumbnails on the seek bar.
- Per-file resume, bookmarks and playback history; volume, rate, audio output
  and subtitle choices are remembered between runs.
- Twelve full interface themes (Midnight, Carbon, Daylight, Paper, Neon, Sunset,
  Terminal, Amber, Ocean, Forest, Blush, Copper) that restyle buttons, menus,
  the seek bar, the waveform and the Windows title bar. The accent colour is
  adjustable, with a neon palette and an animated RGB lighting mode.
- Interface languages: English, Persian, German and Spanish. Persian is shaped
  and laid out right to left throughout the menus, with Persian numerals.
- New top-level Video and Audio menus: fit, rotation/flip, picture adjustments,
  frame rate limit, hardware decoding and frame export live under Video; mute,
  track, output device, delay, tone and normalization under Audio.
- Export any marked A-B range as an animated GIF from the Playback menu; the
  export runs in the background with progress in the status bar.
- The same A-B range can be exported as a real MP4 (H.264 video, AAC audio) with
  an exact cut: frames are re-encoded from the first marked frame.
- HDR10/PQ and HLG video is tone mapped to SDR while it plays, so 10-bit files
  look correct on an SDR screen instead of washed out or dark.
- Download a subtitle `.srt`/`.vtt` from an http(s) URL and play it right away,
  from Subtitles › Download subtitles from URL.
- Check for a newer release from Help › Check for updates.
- Browse the videos in a folder and open them as a playlist from
  View › Media library; the chosen folder is remembered.
- The mouse wheel over the video changes the volume in 5% steps.
- Audio › Channel layout routes the decoded sound to the speakers: Stereo,
  Mono (both channels to the centre), Swap left / right, Left only or Right
  only. The choice is remembered between runs and applied to every file.
- Bitmap subtitle tracks (PGS from Blu-ray, VobSub/DVD, DVB) are decoded into
  pictures and drawn over the video, so films without a text track show
  subtitles too.
- Only one window runs at a time: a second launch hands its files to the open
  window and exits. Set `MH3_VIDEO_PLAYER_INSTANCE` to a different name to run
  two copies side by side.
- Playback keeps the display and the system awake, and lets them sleep again
  when you pause, so a long film never trips the screen saver.
- File › Copy file path copies the path of the playing file to the clipboard.
- Pan a zoomed picture by dragging it with the mouse, the way a map is moved;
  the view is clamped to the frame, so no gap ever shows at the edges.
- Copy the current picture to the clipboard with `Ctrl+C`.
- Burst capture: ten frames two seconds apart in one go, from the Playback menu.
- The arrow-key seek step is selectable (2, 5, 10 or 30 seconds) and Shift
  multiplies it by four.
- Optional system-wide media keys (play/pause, next, previous, stop), off by
  default and switched on from the Playback menu.
- A crash writes its message and location to the log file before the program
  exits, instead of disappearing silently.

## Download and install

`mh3-video-player-v0.1.6-windows-x64.zip` — unzip it anywhere and run
`mh3-video-player.exe`. Windows 10 or 11, 64-bit. No codec pack and no Visual C++
redistributable is needed: the FFmpeg DLLs, the C++ runtime and the license file
are inside the zip.

`mh3-video-player-0.1.6-windows-x64.msi` — installer for a single user: no
administrator rights, installs under your local app data, adds a Start menu
shortcut, and uninstalls from Settings › Apps. The MSI is validated with the
Windows Installer ICE checks when it is built.

Windows SmartScreen may warn about an unsigned executable: choose **More info**
then **Run anyway**.

---

# پخش‌کننده ویدیو MH3 نسخه ۰.۱.۶ (ویندوز ۶۴ بیتی)

یک پخش‌کننده‌ی ویدیوی دسکتاپ برای ویندوز، نوشته‌شده با Rust (winit + wgpu + egui + FFmpeg).

## آنچه در این نسخه هست

- پخش MP4، MKV، AVI، MOV، WebM، M4V، WMV، FLV، TS، MPEG، 3GP و هر قالبی که
  FFmpeg پشتیبانی می‌کند؛ همچنین باز کردن آدرس‌های HTTP(S)، RTSP، RTMP، TCP و UDP.
- رمزگشایی سخت‌افزاری با D3D11VA، با اولویت بک‌اند گرافیکی D3D12 و مسیر
  نرم‌افزاری به‌عنوان جایگزین؛ محدودکننده‌ی نرخ فریم برای صرفه‌جویی در مصرف.
- انتخاب دستگاه خروجی صدا، همگام‌سازی صدا و تصویر بر اساس نمونه‌هایی که واقعاً
  پخش می‌شوند و بازگشت خودکار به ساعت دیوار وقتی صدا متوقف می‌شود. صدا تا ۲۰۰٪
  تقویت می‌شود و محدودکننده‌ی نرم از کلیپ‌شدن قله‌ها جلوگیری می‌کند.
- جابه‌جایی (seek) دیگر لگ ندارد: فریم‌های بین کی‌فریم و مقصد رمزگشایی می‌شوند
  ولی تبدیل نمی‌شوند، بنابراین پخش نه می‌گیرد و نه عقب می‌افتد.
- زیرنویس: فایل‌های `.srt`/`.ass`/`.ssa`/`.vtt` کنار ویدیو و ترک‌های متنی داخل
  فایل، با شکل‌دهی صحیح حروف فارسی/عربی، جابه‌جایی جایگاه و تنظیم زمان.
- لیست پخش، فصل‌ها، تکرار A-B، تایمر خواب، گام به گام فریم، عکس‌برداری از تصویر
  (`P`) و تصویر بندانگشتی روی نوار زمان.
- ادامه‌ی پخش از محل توقف، نشانک‌ها و تاریخچه‌ی پخش برای هر فایل؛ صدا، سرعت،
  خروجی صدا و زیرنویس انتخابی بین اجراها حفظ می‌شوند.
- دوازده تم کامل (Midnight، Carbon، Daylight، Paper، Neon، Sunset، Terminal،
  Amber، Ocean، Forest، Blush و Copper) که دکمه‌ها، منوها، نوار زمان، موج صدا و
  نوار عنوان ویندوز را عوض می‌کنند. رنگ اکسنت قابل انتخاب است، با پالت نئونی و
  حالت نورپردازی RGB متحرک.
- زبان‌های رابط: انگلیسی، فارسی، آلمانی و اسپانیایی. فارسی در همه‌ی منوها
  راست‌چین و با حروف چسبیده و اعداد فارسی نمایش داده می‌شود.
- منوهای سطح‌بالای Video و Audio: تناسب، چرخش/آینه، تنظیمات تصویر، محدودیت نرخ
  فریم، رمزگشایی سخت‌افزاری و خروجی فریم زیر Video؛ بی‌صدا، ترک، دستگاه خروجی،
  تأخیر، اکولایزر و نرمال‌سازی زیر Audio.
- خروجی محدوده‌ی A-B به‌صورت GIF متحرک از منوی Playback؛ خروجی در پس‌زمینه با
  نمایش پیشرفت در نوار وضعیت انجام می‌شود.
- همین محدوده‌ی A-B به‌صورت MP4 واقعی (ویدیو H.264 و صدای AAC) با برش دقیق هم
  ذخیره می‌شود؛ فریم‌ها از اولین فریم علامت‌خورده دوباره کدگذاری می‌شوند.
- ویدیوهای HDR10/PQ و HLG هنگام پخش به SDR تبدیل می‌شوند تا فایل‌های ۱۰ بیتی روی
  نمایشگر SDR درست دیده شوند، نه پریده و نه تیره.
- دانلود زیرنویس `.srt`/`.vtt` از یک نشانی http(s) و پخش فوری آن، از
  Subtitles › Download subtitles from URL.
- بررسی نسخه‌ی جدید از Help › Check for updates.
- مرور فایل‌های ویدیویی یک پوشه و باز کردن آن‌ها به‌صورت لیست پخش از
  View › Media library؛ پوشه‌ی انتخابی یادش می‌ماند.
- چرخ ماوس روی تصویر، صدا را در گام‌های ۵٪ کم و زیاد می‌کند.
- چیدمان کانال در منوی Audio، صدای رمزگشایی‌شده را به بلندگوها می‌فرستد: استریو،
  مونو (هر دو کانال در مرکز)، جابه‌جایی چپ و راست، فقط چپ یا فقط راست. انتخاب
  بین اجراها حفظ می‌شود و روی هر فایل اعمال می‌شود.
- ترک‌های زیرنویس تصویری (PGS از بلوری، VobSub/DVD و DVB) به تصویر تبدیل و روی
  ویدیو کشیده می‌شوند، پس فیلم‌هایی که ترک متنی ندارند هم زیرنویس نشان می‌دهند.
- در هر لحظه فقط یک پنجره اجرا می‌شود: اجرای دوم فایل‌هایش را به پنجره‌ی باز
  می‌فرستد و خودش بسته می‌شود. با گذاشتن `MH3_VIDEO_PLAYER_INSTANCE` روی نامی
  دیگر می‌توان دو نسخه را همزمان اجرا کرد.
- هنگام پخش، نمایشگر و سیستم بیدار می‌مانند و با توقف پخش دوباره آزاد می‌شوند،
  بنابراین یک فیلم بلند اسکرین‌سیور را فعال نمی‌کند.
- File › Copy file path مسیر فایل در حال پخش را در کلیپ‌بورد می‌گذارد.
- جابه‌جایی تصویر زوم‌شده با کشیدن ماوس، مثل حرکت دادن نقشه؛ نما به کادر تصویر
  محدود می‌ماند و هیچ‌وقت لبه‌ها خالی نمی‌شوند.
- کپی تصویر فعلی در کلیپ‌بورد با `Ctrl+C`.
- عکس‌برداری پیاپی: ده تصویر با فاصله‌ی دو ثانیه، از منوی Playback.
- گام جابه‌جایی با کلیدهای جهت قابل انتخاب است (۲، ۵، ۱۰ یا ۳۰ ثانیه) و Shift
  آن را چهار برابر می‌کند.
- کلیدهای رسانه‌ی کیبورد (پخش/توقف، بعدی، قبلی، توقف) به‌صورت اختیاری و
  سراسری؛ پیش‌فرض خاموش است و از منوی Playback روشن می‌شود.
- اگر برنامه با خطای غیرمنتظره بسته شود، متن و محل خطا پیش از خروج در فایل لاگ
  نوشته می‌شود.

## دانلود و نصب

فایل `mh3-video-player-v0.1.6-windows-x64.zip` — آن را در هر مسیری از حالت فشرده
خارج کنید و `mh3-video-player.exe` را اجرا کنید. ویندوز ۱۰ یا ۱۱، نسخه ۶۴ بیتی.
هیچ کدک جداگانه و هیچ Visual C++ Redistributable لازم نیست: DLLهای FFmpeg،
ران‌تایم C++ و فایل مجوز همه داخل zip هستند.

فایل `mh3-video-player-0.1.6-windows-x64.msi` — نصب‌کننده‌ی تک‌کاربره: به دسترسی
مدیر نیاز ندارد، زیر پوشه‌ی داده‌های محلی نصب می‌شود، میان‌بر منوی Start می‌سازد و
از Settings › Apps حذف می‌شود. هنگام ساخت، MSI با بررسی‌های ICE ویندوز اعتبارسنجی
می‌شود.

ممکن است Windows SmartScreen درباره‌ی اجرای بدون امضا هشدار بدهد: **More info**
و سپس **Run anyway** را انتخاب کنید.
