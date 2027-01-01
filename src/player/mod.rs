pub mod audio;
pub mod bitmap_subs;
pub mod clip;
pub mod clip_mp4;
mod convert;
pub mod decoder;
pub mod engine;
pub mod hdr;
pub mod hw;
pub mod network;
pub mod preview;
pub mod ring;
pub mod sync;
pub mod video;

/// Initialize FFmpeg before any worker uses it. The bindings rewrite a global
/// error-string table and register devices on every `init` call, so independent
/// playback, preview, export and transcription jobs must share this one gate.
pub fn init_ffmpeg() -> Result<(), ffmpeg_next::Error> {
    static INITIALIZED: std::sync::OnceLock<Result<(), ffmpeg_next::Error>> =
        std::sync::OnceLock::new();
    *INITIALIZED.get_or_init(ffmpeg_next::init)
}
