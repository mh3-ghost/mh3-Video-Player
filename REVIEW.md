# بررسی پروژه Video Player (Rust + winit + wgpu + ffmpeg-next)

تاریخ بررسی: جلسه فعلی — وضعیت: **پروژه build نمی‌شود (۶ خطای کامپایل)**

## ۱. وضعیت کلی

| مورد | وضعیت |
|---|---|
| ساختار پروژه | ✅ تمیز و ماژولار (player / ui / utils) |
| مخزن Git | ❌ وجود ندارد (`.git` نیست) |
| `cargo check` | ❌ ۶ خطا |
| FFmpeg (vcpkg) | ✅ در `C:/vcpkg` نصب است، ولی خودکار پیدا نمی‌شود |
| خروجی release | ⚠️ یک `video-player.exe` قدیمی (بدون وابستگی به کد فعلی) در `target/release` |
| حجم `target/` | ⚠️ ۲ گیگابایت |

## ۲. خطاهای کامپایل (به ترتیب اهمیت)

1. `src/player/decoder.rs:25` — `Input::open` در ffmpeg-next 9 وجود ندارد.
   درست: `ffmpeg_next::format::input(&path)` → **اصلاح شد**.
2. `src/main.rs:15` — `event_loop.run` در winit 0.29 فقط ۲ آرگومان می‌گیرد
   `(event, &EventLoopWindowTarget)`. امضای فعلی `(event_loop, control_flow, event)` برای
   winit 0.30 است.
3. `src/ui/mod.rs:123` و `:135` — `ControlFlow::Exit` در winit 0.29 وجود ندارد
   (باید `*control_flow = ControlFlow::Exit` روی `elwt` یا `elwt.exit()` استفاده شود).
4. `src/ui/mod.rs:270` — `egui::Context::free_texture` در egui 0.28 وجود ندارد.
5. `src/ui/mod.rs:272` — `load_texture` در egui 0.28 مقدار `TextureHandle` برمی‌گرداند نه `TextureId`.
6. `decoder.rs` — `receive_frame` روی فریم `empty()` بدون تخصیص بافر، و
   `scaling.run` که همیشه خروجی `RGBA` با ابعاد ثابت می‌دهد (بدون در نظر گرفتن
   تغییر ابعاد/`line size`).

## ۳. مشکلات منطقی (مهم‌تر از خطاهای کامپایل)

- **بدون صدا**: `AudioStream` و `Sync` نوشته شده‌اند ولی هیچ‌جا به پخش وصل نیستند.
  هیچ دستگاه صوتی (cpal/wasapi) در `Cargo.toml` نیست.
- **بدون کنترل زمان**: فریم‌ها در `RedrawRequested` تا جایی که ممکن است سریع دیکود می‌شوند،
  یعنی سرعت پخش به سرعت رندر گره خورده است. زمان‌بندی PTS/`best_effort_timestamp` استفاده نمی‌شود.
- **نشتی حافظه/کارایی**: در هر فریم یک `ColorImage` جدید ساخته و یک texture جدید لود می‌شود
  (`free_texture` هم کار نمی‌کند) → هر فریم یک texture جدید روی GPU. راه درست: یک texture
  ثابت + `update_texture` با `ImageDelta`.
- **بدون seek**: نوار پیشرفت، پرش، جلو/عقب، سرعت پخش وجود ندارد.
- **بدون کنترل صدا**: `controls.rs` و `track.rs` در README ذکر شده‌اند ولی وجود ندارند.
- **خطای باز کردن فایل**: `open` مقدار `playing = true` می‌گذارد و در انتهای فایل
  `playing = false` می‌شود ولی موقعیت به ابتدا برنمی‌گردد (پخش دوباره کار نمی‌کند).
- **منوی File/Open** بدون رهاشدن `Decoder` قبلی، منابع قبلی آزاد نمی‌شوند.
- **`Color::rgba`** اشتباه است: `u8 * f32` بدون تقسیم بر ۲۵۵ → همیشه ۰ یا اشباع.
- **`utils::logger`** استفاده نمی‌شود؛ `player.log` در `target/release` نشان می‌دهد کد قبلی
  لاگ می‌نوشته و اکنون حذف شده است.
- **`main.rs`** فایل ورودی را با `nth(1)` می‌گیرد ولی هیچ‌جا drag & drop پشتیبانی نمی‌شود.

## ۴. مشکل محیط ساخت (FFmpeg)

`cargo check` بدون متغیر محیطی شکست می‌خورد:

```
error: FFmpeg not found.
```

ولی FFmpeg از طریق vcpkg در `C:/vcpkg/installed/x64-windows` نصب است. راه‌حل:

```sh
export VCPKG_ROOT=C:/vcpkg
cargo build --release
```

یا بهتر: یک `.cargo/config.toml` در پروژه:

```toml
[env]
VCPKG_ROOT = { value = "C:/vcpkg", force = true }
```

(در این پوشه فقط `.cargo/registry` هست و فایل `config.toml` وجود ندارد — به همین دلیل
build یک بار کار کرده و بار بعد نه.)

همچنین `pkg-config` در PATH نیست؛ vcpkg خودش `pkgconf-8.dll` را کپی می‌کند، پس با
`VCPKG_ROOT` مشکلی پیش نمی‌آید.

## ۵. پیشنهاد نقشه راه

1. **فاز ۱ — ساخت و اجرا**: رفع ۶ خطای کامپایل + `.cargo/config.toml` + حذف `target/` قدیمی.
2. **فاز ۲ — پخش درست**: زمان‌بندی با PTS، texture پایدار + `update_texture`، seek با
   `av_seek_frame`، پایان/تکرار، drag & drop.
3. **فاز ۳ — صدا**: دیکود صدا با `swresample` به `f32` و پخش با `cpal` + همگام‌سازی
   صدا/تصویر از طریق `Sync`.
4. **فاز ۴ — رابط کاربری**: نوار زمان، کنترل صدا، لیست پخش، میانبرهای کیبورد، تنظیمات.
5. **فاز ۵ — توزیع**: بستن DLLهای FFmpeg کنار exe، آیکون، نصب‌کننده.

## ۶. موارد جانبی

- `llvm-installer.exe` (۲۰۷ مگابایت) و پوشه‌های `unsloth-tmp/`, `Microsoft/`, `AppData/`,
  `vcpkg/`, `.rustup/` داخل پوشه پروژه هستند و باید از مخزن/پوشه پروژه بیرون بروند.
- `Cargo.toml` وابستگی‌های `image`, `serde`, `serde_json`, `thiserror`, `libc` را دارد که
  در کد استفاده نمی‌شوند (فقط حجم build را زیاد می‌کنند).
