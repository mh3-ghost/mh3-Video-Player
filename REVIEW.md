# بررسی پروژه Video Player (Rust + winit + wgpu + ffmpeg-next)

تاریخ بررسی: ۸ نوامبر ۲۰۲۶ — وضعیت: **پروژه فعلی به صورت کامل درک شده و ساختار و عملکرد خوب است؛ چند نقطه نیاز به اصلاح یا تست‌گذاری دارد.** (در این محیط نمی‌توان build را تایید کرد، زیرا toolchain Rust در محیط موجود نیست — وضعیت API بر اساس بررسی متن با верهای بستگی مشخص‌شده انجام شده است.)

## ۱. وضعیت کلی

| مورد | وضعیت |
|---|---|
| ساختار پروژه | ✅ ماژولار و روشن: `player` (decoder/player/audio/sync/video + ring) · `ui` · `utils` + examples + test_media، هر فایل با توضیحات داخلی |
| مخزن Git | ✅ (.git وجود دارد؛ commit اولیه + تغییرات غیر committed در کاربر روی کد فعلی) |
| هماهنگی API با بستگی‌های مشخص‌شده | ✅ winit 0.29 / egui 0.28 / ffmpeg-next 9.0 به نظر می‌رسد هماهنگ است: خطاهای کامپایل از قبل اصلاح شده‌اند (`format::input` نه `Input::open`، آرگومان `run()` winit 0.29، `ControlFlow::Wait`، `load_texture`/`update_texture` egui-wgpu) |
| ساخت و اجرا | ⚠️ نمی‌توان در این محیط ساخته شد (بدون toolchain Rust؛ vcpkg + FFmpeg در C:/vcpkg وجود دارد) — بررسی متن با بستگی‌ها انجام شده |
| صدا | ✅ cpal + فریم‌ریング lock-free + همگام‌سازی صدا/تصویر (در مقایسه با نسخه اولیه، مشکل "بدون صدا" اصلاح شد) |
| seek / سرعت پخش / play list | ✅ در کد وجود دارد و اجرا می‌شوند (اصلاح شد) |
|_texture GPU ثابت | ✅ یک texture + ImageDelta؛ هر فریم allocation جدید برای egui_texture نمی‌شود (اصلاح شد) |
| حجم target/ | ⚠️ ۲ گیگابایت در پوشه پروژه (gitignored) |
| test_media/sample.mkv | ⚠️ ۱٫۲ گیگابایت و در مخزن Git ذخیره‌شده — باید gitignored شود |

## ۲. نقاط قوی (چه چیزی خوب است)

1. **ساختار ماژولار و توضیحات داخلی** — هر فایل با doc comment توضیح می‌دهد چرا یک ساختار خاص انتخاب شده است.
2. **همگام‌سازی صدا/تصویر (A/V sync)** — clock اصلی از نمونه‌های صدا واقعی پخش‌شده محاسبه می‌شود؛ فریم‌ها بر اساس آن زمان‌بندی می‌شوند و فریم‌های لاتم drop می‌شوند. در صورت نبود track صدا یا دستگاه صدا، fallback به clock دیواری وجود دارد (با flag `audio_clock_driven` تا double-advance جلوگیری شود).
3. **فریم‌ریング lock-free** — `Ring` برای callback واقعی صدا بدون mutex: SPSC با atomics؛ producer و consumer از index‌های monotic و compare_exchange ساخته می‌شوند.
4. **seek، سرعت پخش و transport** — seek با `av_seek_frame` (flush decoder قبلی)، سرعت هم برای video (clock زمان‌بندی) هم برای audio (rebuild resampler) اعمال می‌شود؛ play/pause/toggle/stop/seek/speed/play list وجود دارد.
5. **texture GPU ثابت** — یک texture id لود شده و فقط ImageDelta می‌گذارده؛ ابعاد تغییر کند_texture جدید می‌گیرد، در غیر این صورت set() استفاده می‌شود → tiada allocation per frame برای egui_texture.
6. **decoder owns ffmpeg objects** — Input/Video/Audio decoder + swscale/swresample از thread decode owning؛ `Scaler` به Send newtype تبدیل شده (ffmpeg-next آن را send نمی‌کند).
7. **حلول ساختار فریم RGBA** — swscale output geometry با `av_frame_get_buffer(32)` تنظیم می‌شود و padding rows کپی می‌شود؛ buffer حقیقی از pool است که بررسی‌شده و اصلاح شده.
8. **رابط کاربری** — drag & drop (DroppedFile)، play list/recent files، میانبرهای کیبورد در README با عملکرد واقعی هماهنگ هستند (Double click → fullscreen نیز در ui/mod.rs وجود دارد).
9. **logging** — player.log می‌نوشته و failures ذخیره می‌شود.

## ۳. موارد مشکلی / نیاز به اصلاح (بر اساس بررسی متن)

1. **unsafe block در decoder.rs (risk بالاتر از همه)** — `unsafe impl Send for Media` و `unsafe impl Send for Scaler` + سلای‌سازی pointer با raw pointers در `next_video_frame`. اینجا UB محتمل است اگر فرضیت‌های layout swscale اشتباه باشند. پیشنهاد: تست smoke (decode sample.mkv، بررسی dims/fps/frame count) و اگر امکان باشد API safe‌تری استفاده شود.
2. **allocation در thread واقعی صدا** — audio.rs خط I16/U16 callback با `scratch.resize(data.len(), 0.0)` در هر callback (thread realtime). بهتر است scratch buffer ف fixed size باشد یا خارج از closure تنظیم شود.
3. **allocations per frame در thread decode** — DecodedVideo.data یک Vec جدید و کپی برای هر فریم؛ در fps پایین خوب، اما برای content بالا می‌تواند نقطه churn بود.
4. **Command::Next / Command::Previous no-op** — موجود در enum ولی هیچ جا اجرا نمی‌شوند (dead code). یا play list next/prev را وصل کنید یا حذف کنید.
5. **precisсость clock** — position با arithmetics integer µs محاسبه می‌شود و scaling سرعت با cast f64→u64؛ در سرعت بالا drift sub-second ممکن است (minor).
6. **copy frame به thread UI** — هر فریم کپی به Frame و take_owned به thread اصلی؛ در 1080p/60fps memcpy بزرگ؛ حالا قابل قبول، می‌تواند با Arc/shared buffer بهتر شود.
7. **test_media/sample.mkv (۱٫۲ گیگابایت) در مخزن Git** — حجم repo را زیاد می‌کند؛ پیشنهاد: gitignore + پوشه مجزا برای test data.
8. **examples/** — probe‌های مستقل؛ می‌توانند با step CI `cargo check --examples` یا clippy تست شوند.
9. **target/ ۲ گیگابایت** — خوب است (gitignored).
10. **Cargo.lock** — موجود و برای binary crate بهتر است ذخیره شود (حالا در working tree untracked، باید commit شود).

## ۴. ساخت و محیط build
- FFmpeg از vcpkg در C:/vcpkg نصب‌شده؛ `.cargo/config.toml` VCPKG_ROOT را force می‌گذارد → خطای "FFmpeg not found" بدون متغیر محیطی حل شده است.
- pkg-config در PATH نیست ولی vcpkg خودش pkgconf dll را کپی می‌کند → با VCPKG_ROOT مشکل پیش نمی‌آید (نکته اولیه vẫn valid).
- build script ffmpeg-sys-next DLLها را به target/release کپی می‌کند؛ README ذکر کرده که exe و DLLها کنار هم باشند.
- در این محیط toolchain Rust install نشده است → compile verification انجام نشد؛ API‌ها بر اساس version بستگی‌های مشخص‌شده بررسی شدند. پیشنهاد: `cargo check --release` با VCPKG_ROOT اجرا کنید و نسخه release را تست کنید (به صورت file arg).

## ۵. پیشنهاد نقشه راه / توصیه‌ها
1. **تست smoke** — decode sample.mkv، بررسی dims/fps/frame count؛ اگر دستگاه صدا در CI وجود دارد، test playback؛ غیرهوایی → fallback clock را تست کنید.
2. **hardening unsafe decoder paths** — یا replace با API safe‌تری، یا بهتر تست کنید.
3. **fix allocation در thread realtime صدا** (scratch buffer).
4. **CI** — `cargo check` + `cargo clippy` + build release؛ test_media را gitignore کنید.
5. **performance** — shared frame buffer بین decode و UI؛ support fps بالا؛ clippy warnings را بررسی کنید.
6. **توزیع** — script بستن exe + DLLها برای Windows release.

## ۶. موارد جانبی
- `target/` (۲ گیگابایت) gitignored ✅
- `test_media/sample.mkv` ۱٫۲ گیگابایت و tracked ⚠️ cleanup پیشنهاد
- `Microsoft/`, `unsloth-tmp/`, `nul` — .gitignore همگی را پوشش می‌دهند (empty dirs می‌توانند حذف شوند) ✅
- README stack دقیق با Cargo.toml مشخص شده.
