# MH3 Video Player 0.1.6 — Windows x64

This release adds a persistent media library, editable shortcuts and new subtitle tools, alongside playback and window-handling improvements.

## New since 0.1.5

- **Editable keyboard shortcuts:** Help → Keyboard shortcuts changes, clears or restores bindings and rejects conflicts.
- **Media library:** save multiple folders, scan subfolders in the background, browse thumbnail cards, search, and filter watched or unfinished videos. Scans can be cancelled, and a card's watched status can be changed manually.
- **Playback preferences:** remember each video's audio track, subtitle source and audio/subtitle delay. Set preferred audio and subtitle languages, such as `fa,en`.
- **Subtitle transcript:** search cue text, copy it, or jump to a line using the current subtitle delay.
- **Subtitle synchronization:** use two matching subtitle/video reference times to correct offset and clock drift, then export and load an adjusted UTF-8 SRT.
- **Network playback:** open remote sources in the background, cancel blocked I/O, configure timeout and bounded buffering, and retry interrupted playback up to six times while retaining session choices.
- **Windows integration:** optional system media controls show the title, playback state and position. Playback preferences → Default apps registers MH3 as an available file handler and opens Windows Settings for your choice.
- **Local subtitle generation:** run a user-supplied whisper.cpp `whisper-cli` and local model in a background job, with progress and cancellation. Audio is extracted locally; the player does not upload it or download models.

## Playback and reliability changes

- Shift accelerates seek with the current bindings; explicit user shortcuts take priority. Tooltips follow edited bindings, and focusing a button no longer disables playback shortcuts while text fields retain normal typing.
- Playback, thumbnail, export and transcription workers share one thread-safe FFmpeg initialization gate.
- Mini player restores the previous ordinary, maximized or fullscreen layout and keeps the normal window size for the next session.
- Simultaneous launches hand off independent batches of files to the running player, with coordinated cancellation and receipt handling.
- PGS, VobSub/DVD and DVB bitmap subtitles are decoded and displayed. A bounded cache restores previously decoded pictures after seeks; uncached regions still require decoding.
- Audio output changes preserve the playback session, and the playback clock can fall back to wall time when audio stops advancing.
- Release tags must match the Cargo version. Publication is gated by formatting, Clippy, tests and package construction, and includes SHA-256 checksums.

## Limits and validation scope

- An external text subtitle provides its full transcript. Internal text tracks expose only cues decoded so far; bitmap subtitles do not provide searchable text.
- Subtitle generation requires a compatible local executable and model. Persian requires a multilingual model. Extracted audio is limited to 2 GiB per job; speed and transcription quality depend on the model and computer. Review generated text.
- Each library scan keeps at most 20,000 videos. Thumbnail storage and memory are bounded. Packet and memory limits can make the actual network buffer shorter than requested.
- File-handler registration leaves the default-app selection to the user in Windows Settings.
- Manual GUI checks covered local silent-video playback, pause and timeline seek, fullscreen and mini player, transcript search and time jumps, invalid synchronization references, and shortcut conflict rejection. Full library operations, settings across restart, real audio, live network playback, Windows media controls and transcription with a real model have not been manually verified.
- Final automated checks passed: 217 active tests, the separate native Windows window smoke test, formatting and Clippy. Eleven tests remain ignored by the ordinary suite. An earlier parallel run ended with Windows `STATUS_HEAP_CORRUPTION`; a confirmed FFmpeg initialization race was subsequently removed, but its relationship to that failure is unproven.

## Download and install

- `mh3-video-player-v0.1.6-windows-x64.zip`: extract the entire archive and run `mh3-video-player.exe`.
- `mh3-video-player-0.1.6-windows-x64.msi`: per-user installer under `%LOCALAPPDATA%\MH3 Video Player`, with a Start menu shortcut and removal through Windows Settings.
- `SHA256SUMS.txt`: SHA-256 checksums for both packages.

Windows 10 or 11, 64-bit. Both packages include the FFmpeg DLLs, required Visual C++ runtime DLLs and license notices. The executable and installer are unsigned.

---

# پخش‌کنندهٔ ویدیوی MH3 نسخهٔ ۰.۱.۶ — ویندوز ۶۴ بیتی

این نسخه کتابخانهٔ ماندگار رسانه، میانبرهای قابل ویرایش و ابزارهای تازهٔ زیرنویس را همراه با بهبودهای پخش و مدیریت پنجره اضافه می‌کند.

## امکانات تازه نسبت به ۰.۱.۵

- **میانبرهای قابل ویرایش:** از راهنما ← میانبرهای صفحه‌کلید، ترکیب‌ها را تغییر دهید، غیرفعال کنید یا به پیش‌فرض برگردانید. تداخل میانبرها رد می‌شود.
- **کتابخانهٔ رسانه:** چند پوشه را ذخیره کنید، زیرپوشه‌ها را در پس‌زمینه اسکن کنید و ویدیوها را با تصویر بندانگشتی، جست‌وجو و فیلتر دیده‌شده یا نیمه‌تمام مرور کنید. اسکن قابل لغو است و وضعیت تماشا به‌صورت دستی هم تغییر می‌کند.
- **تنظیمات پخش:** ترک صدا، منبع زیرنویس و تأخیر صدا و زیرنویس برای هر ویدیو نگه‌داری می‌شوند. زبان‌های ترجیحی صدا و زیرنویس را به‌ترتیب اولویت، مثلاً `fa,en`، تعیین کنید.
- **متن زیرنویس:** متن جمله‌ها را جست‌وجو یا کپی کنید و با درنظرگرفتن تأخیر زیرنویس به زمان آن‌ها بروید.
- **همگام‌سازی زیرنویس:** با دو مرجع زمانی متناظر در زیرنویس و ویدیو، تأخیر و اختلاف سرعت را اصلاح کنید؛ سپس SRT اصلاح‌شدهٔ UTF-8 را ذخیره و بارگذاری کنید.
- **پخش شبکه:** منبع راه دور در پس‌زمینه باز می‌شود؛ عملیات ورودی قابل لغو است و مهلت پاسخ و بافر محدود تنظیم می‌شوند. اتصال قطع‌شده تا شش بار با حفظ انتخاب‌های جلسه دوباره امتحان می‌شود.
- **یکپارچگی با ویندوز:** کنترل رسانهٔ اختیاری ویندوز، عنوان، وضعیت و زمان پخش را نشان می‌دهد. تنظیمات پخش ← برنامه‌های پیش‌فرض، MH3 را به‌عنوان گزینهٔ بازکردن فایل معرفی می‌کند و تنظیمات ویندوز را برای انتخاب کاربر باز می‌کند.
- **تولید محلی زیرنویس:** فایل اجرایی `whisper-cli` از whisper.cpp و مدل محلیِ انتخابی کاربر، در پس‌زمینه با نمایش پیشرفت و امکان لغو اجرا می‌شوند. صدا محلی استخراج می‌شود؛ برنامه آن را بارگذاری نمی‌کند و مدلی دریافت نمی‌کند.

## بهبودهای پخش و پایداری

- Shift جابه‌جایی را با میانبر فعلی سریع‌تر می‌کند و ترکیب صریح کاربر اولویت دارد. راهنماها مطابق میانبر ویرایش‌شده‌اند و تمرکز دکمه دیگر میانبرهای پخش را مسدود نمی‌کند؛ تایپ در کادر متن محفوظ است.
- کارگرهای پخش، تصویر بندانگشتی، خروجی و تولید زیرنویس، FFmpeg را از یک دروازهٔ مشترک و ایمن برای اجرای هم‌زمان مقداردهی می‌کنند.
- پخش‌کنندهٔ کوچک به چیدمان عادی، بیشینه یا تمام‌صفحهٔ قبلی برمی‌گردد و اندازهٔ عادی پنجره را برای اجرای بعدی حفظ می‌کند.
- اجراهای هم‌زمان، دسته‌های مستقل فایل را با هماهنگی لغو و رسید تحویل به پنجرهٔ باز می‌فرستند.
- زیرنویس‌های تصویری PGS، VobSub/DVD و DVB رمزگشایی و نمایش داده می‌شوند. کش محدود، تصاویر قبلاً رمزگشایی‌شده را پس از جابه‌جایی بازیابی می‌کند؛ بخش‌های کش‌نشده همچنان به رمزگشایی نیاز دارند.
- تغییر خروجی صدا وضعیت پخش را حفظ می‌کند و هنگام متوقف‌شدن پیشرفت صدا، ساعت پخش می‌تواند به زمان سیستم تکیه کند.
- برچسب انتشار باید با نسخهٔ Cargo برابر باشد. قالب‌بندی، Clippy، آزمون‌ها و ساخت بسته‌ها پیش‌نیاز انتشارند و فایل بررسی SHA-256 همراه بسته‌ها ارائه می‌شود.

## محدودیت‌ها و دامنهٔ آزمون

- فایل زیرنویس متنی خارجی، متن کامل را در دسترس می‌گذارد. برای ترک متنی داخلی فقط جمله‌هایی که تاکنون رمزگشایی شده‌اند دیده می‌شوند؛ زیرنویس تصویری متن قابل جست‌وجو ندارد.
- تولید زیرنویس به فایل اجرایی و مدل محلی سازگار نیاز دارد. برای فارسی مدل چندزبانه لازم است. صدای استخراج‌شده در هر کار به ۲ GiB محدود است؛ سرعت و کیفیت به مدل و رایانه بستگی دارد. متن تولیدشده را بازبینی کنید.
- هر اسکن کتابخانه حداکثر ۲۰٬۰۰۰ ویدیو نگه می‌دارد. حافظه و کش تصاویر محدودند. محدودیت بسته و حافظه ممکن است بافر واقعی شبکه را کوتاه‌تر از مقدار درخواستی کند.
- انتخاب برنامهٔ پیش‌فرض پس از ثبت برنامه، توسط خود کاربر در تنظیمات ویندوز انجام می‌شود.
- آزمون دستی رابط شامل پخش ویدیوی محلی بی‌صدا، توقف موقت و جابه‌جایی روی نوار زمان، تمام‌صفحه و پخش‌کنندهٔ کوچک، جست‌وجوی متن و رفتن به زمان جمله، رد مرجع‌های نامعتبر همگام‌سازی و رد تداخل میانبرها بود. عملیات کامل کتابخانه، تنظیمات پس از اجرای دوباره، صدای واقعی، شبکهٔ زنده، کنترل رسانهٔ ویندوز و تولید زیرنویس با مدل واقعی هنوز به‌صورت دستی تأیید نشده‌اند.
- بررسی نهایی خودکار موفق بود: ۲۱۷ آزمون فعال، آزمون جداگانهٔ پنجرهٔ بومی ویندوز، قالب‌بندی و Clippy. یازده آزمون در اجرای عادی نادیده گرفته می‌شوند. یک اجرای موازی پیشین با خطای `STATUS_HEAP_CORRUPTION` ویندوز متوقف شده بود؛ رقابت تأییدشده در مقداردهی FFmpeg پس از آن رفع شد، اما ارتباط آن با این خطا اثبات نشده است.

## دانلود و نصب

- `mh3-video-player-v0.1.6-windows-x64.zip`: تمام محتوای فایل را استخراج و `mh3-video-player.exe` را اجرا کنید.
- `mh3-video-player-0.1.6-windows-x64.msi`: نصب‌کنندهٔ تک‌کاربره در `%LOCALAPPDATA%\MH3 Video Player`، با میانبر منوی Start و حذف از تنظیمات ویندوز.
- `SHA256SUMS.txt`: مقدار SHA-256 هر دو بسته برای بررسی صحت دریافت.

ویندوز ۱۰ یا ۱۱، نسخهٔ ۶۴ بیتی. هر دو بسته DLLهای FFmpeg، DLLهای لازم Visual C++ و متن مجوزها را دارند. فایل اجرایی و نصب‌کننده امضای دیجیتال ندارند.
