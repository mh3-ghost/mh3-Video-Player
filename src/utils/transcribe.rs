//! Cancellable local whisper.cpp transcription. Decoded audio never leaves this PC.
use anyhow::{anyhow, Context, Result};
use ffmpeg_next as ffmpeg;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

const RATE: u32 = 16_000;
const MAX_WAV_BYTES: u64 = 2 * 1024 * 1024 * 1024;
static NEXT_JOB: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
pub struct Request {
    pub input: PathBuf,
    pub executable: PathBuf,
    pub model: PathBuf,
    pub output: PathBuf,
    /// Only set after the user has confirmed replacing an existing subtitle.
    pub overwrite: bool,
    /// whisper language code: auto, fa, en, etc.
    pub language: String,
    pub audio_track: usize,
}

pub enum Event {
    Progress {
        stage: &'static str,
        fraction: Option<f32>,
    },
    Finished(std::result::Result<PathBuf, String>),
}

pub struct Job {
    cancel: Arc<AtomicBool>,
    events: mpsc::Receiver<Event>,
}

impl Job {
    pub fn start(request: Request) -> Result<Self> {
        validate_request(&request)?;
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let (tx, events) = mpsc::sync_channel(64);
        std::thread::Builder::new()
            .name("subtitle-transcription".into())
            .spawn(move || {
                let result = run(&request, &worker_cancel, &tx).map_err(|e| format!("{e:#}"));
                let _ = tx.send(Event::Finished(result));
            })?;
        Ok(Self { cancel, events })
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn poll(&self) -> impl Iterator<Item = Event> + '_ {
        self.events.try_iter()
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn validate_request(request: &Request) -> Result<()> {
    anyhow::ensure!(
        request.input.is_file(),
        "choose a local video or audio file"
    );
    anyhow::ensure!(request.executable.is_file(), "choose whisper-cli.exe");
    anyhow::ensure!(request.model.is_file(), "choose a whisper.cpp model file");
    anyhow::ensure!(
        valid_language(&request.language),
        "language must be auto or a code such as fa or en"
    );
    anyhow::ensure!(
        request
            .output
            .extension()
            .is_some_and(|v| v.eq_ignore_ascii_case("srt")),
        "output must be an .srt file"
    );
    let output = absolute_normalized(&request.output)?;
    for protected in [&request.input, &request.executable, &request.model] {
        anyhow::ensure!(
            !same_path(&output, &absolute_normalized(protected)?),
            "subtitle output must not replace the video, executable or model"
        );
    }
    Ok(())
}
fn absolute_normalized(path: &Path) -> Result<PathBuf> {
    if path.exists() {
        return Ok(path.canonicalize()?);
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    Ok(parent.join(
        path.file_name()
            .ok_or_else(|| anyhow!("missing file name"))?,
    ))
}
fn same_path(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        left.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&right.as_os_str().to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}
pub fn valid_language(language: &str) -> bool {
    language == "auto"
        || ((2..=3).contains(&language.len()) && language.bytes().all(|b| b.is_ascii_lowercase()))
}
fn progress(tx: &mpsc::SyncSender<Event>, stage: &'static str, fraction: Option<f32>) {
    let _ = tx.try_send(Event::Progress { stage, fraction });
}
fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    anyhow::ensure!(!cancel.load(Ordering::Relaxed), "transcription cancelled");
    Ok(())
}

struct Workspace(PathBuf);
impl Workspace {
    fn create() -> Result<Self> {
        for _ in 0..20 {
            let serial = NEXT_JOB.fetch_add(1, Ordering::Relaxed);
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "mh3-speech-{}-{stamp}-{serial}",
                std::process::id()
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        anyhow::bail!("could not create a temporary transcription folder")
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Structured arguments preserve spaces and non-ASCII paths without a shell.
fn whisper_arguments(request: &Request, wav: &Path, prefix: &Path) -> Vec<std::ffi::OsString> {
    vec![
        "--model".into(),
        request.model.clone().into_os_string(),
        "--file".into(),
        wav.as_os_str().to_owned(),
        "--language".into(),
        request.language.clone().into(),
        "--output-srt".into(),
        "--output-file".into(),
        prefix.as_os_str().to_owned(),
        "--print-progress".into(),
    ]
}

fn run(
    request: &Request,
    cancel: &Arc<AtomicBool>,
    tx: &mpsc::SyncSender<Event>,
) -> Result<PathBuf> {
    check_cancel(cancel)?;
    let workspace = Workspace::create()?;
    let wav = workspace.0.join("speech.wav");
    progress(tx, "Extracting audio", Some(0.0));
    extract_audio(&request.input, request.audio_track, &wav, cancel, tx)?;
    check_cancel(cancel)?;
    let prefix = workspace.0.join("transcript");
    let mut command = Command::new(&request.executable);
    command
        .args(whisper_arguments(request, &wav, &prefix))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    progress(tx, "Recognizing speech", None);
    let mut child = command.spawn().context("could not start whisper-cli")?;
    let stderr = child.stderr.take();
    let reader_tx = tx.clone();
    let reader = std::thread::spawn(move || {
        let mut tail = String::new();
        if let Some(mut stderr) = stderr {
            let mut bytes = [0u8; 4096];
            let mut last_progress = None;
            while let Ok(count) = stderr.read(&mut bytes) {
                if count == 0 {
                    break;
                }
                tail.push_str(&String::from_utf8_lossy(&bytes[..count]));
                if let Some(percent) = parse_progress(&tail) {
                    if last_progress != Some(percent) {
                        progress(
                            &reader_tx,
                            "Recognizing speech",
                            Some(percent as f32 / 100.0),
                        );
                        last_progress = Some(percent);
                    }
                }
                if tail.len() > 8192 {
                    let mut start = tail.len() - 4096;
                    while !tail.is_char_boundary(start) {
                        start += 1;
                    }
                    tail.drain(..start);
                }
            }
        }
        tail
    });
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            anyhow::bail!("transcription cancelled");
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(80)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err(error).context("could not read whisper-cli status");
            }
        }
    };
    let details = reader.join().unwrap_or_default();
    anyhow::ensure!(
        status.success(),
        "whisper-cli failed ({status}): {}",
        details.trim()
    );
    check_cancel(cancel)?;
    let generated = prefix.with_extension("srt");
    let metadata = std::fs::metadata(&generated).context("whisper-cli produced no SRT file")?;
    anyhow::ensure!(
        metadata.len() <= 32 * 1024 * 1024,
        "generated subtitle file is too large"
    );
    let track = crate::utils::subtitle::Subtitles::load(&generated)
        .context("no recognizable speech was found")?;
    progress(tx, "Saving subtitles", Some(1.0));
    save_srt_with_cancel(&request.output, &track.to_srt(), request.overwrite, cancel)?;
    Ok(request.output.clone())
}

/// A new output is opened exclusively, including after a long recognition job.
/// Existing files are replaced only when their replacement was confirmed.
pub(crate) fn save_srt(path: &Path, text: &str, overwrite: bool) -> Result<()> {
    save_srt_with_cancel(path, text, overwrite, &AtomicBool::new(false))
}

fn save_srt_with_cancel(
    path: &Path,
    text: &str,
    overwrite: bool,
    cancel: &AtomicBool,
) -> Result<()> {
    check_cancel(cancel)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let pending = path.with_extension(format!(
        "srt.{}.{stamp}.{}.tmp",
        std::process::id(),
        NEXT_JOB.fetch_add(1, Ordering::Relaxed)
    ));
    // Create the guard only after create_new succeeds: an unrelated pre-existing
    // temporary file must never be removed by our error cleanup.
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&pending)?;
    let mut cleanup = PendingFile(Some(pending.clone()));
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    check_cancel(cancel)?;
    if overwrite {
        std::fs::rename(&pending, path)?;
        cleanup.0 = None;
    } else {
        // create_new is portable to filesystems without hard links, and cannot
        // overwrite a file created while recognition was running.
        let mut target = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .context("the output already exists or cannot be created; choose another SRT file")?;
        let mut target_cleanup = PendingFile(Some(path.to_owned()));
        std::io::copy(&mut File::open(&pending)?, &mut target)?;
        target.sync_all()?;
        drop(target);
        check_cancel(cancel)?;
        target_cleanup.0 = None;
    }
    Ok(())
}

struct PendingFile(Option<PathBuf>);
impl Drop for PendingFile {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn parse_progress(text: &str) -> Option<u8> {
    let marker = text.rfind("progress =")?;
    text[marker + 10..]
        .trim_start()
        .split('%')
        .next()?
        .trim()
        .parse::<u8>()
        .ok()
        .filter(|v| *v <= 100)
}

fn extract_audio(
    input_path: &Path,
    ordinal: usize,
    output: &Path,
    cancel: &Arc<AtomicBool>,
    tx: &mpsc::SyncSender<Event>,
) -> Result<()> {
    check_cancel(cancel)?;
    crate::player::init_ffmpeg()?;
    let io_cancel = cancel.clone();
    let opened =
        ffmpeg::format::input_with_interrupt(input_path, move || io_cancel.load(Ordering::Relaxed));
    check_cancel(cancel)?;
    let mut input = opened.context("could not open the media for speech recognition")?;
    let stream = input
        .streams()
        .filter(|s| s.parameters().medium() == ffmpeg::media::Type::Audio)
        .nth(ordinal)
        .ok_or_else(|| anyhow!("the selected audio track does not exist"))?;
    let index = stream.index();
    let time_base = stream.time_base();
    let mut decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())?
        .decoder()
        .audio()?;
    let layout = if decoder.channel_layout().is_empty() {
        ffmpeg::ChannelLayout::default(decoder.channels() as i32)
    } else {
        decoder.channel_layout()
    };
    anyhow::ensure!(
        decoder.rate() > 0 && !layout.is_empty(),
        "the audio track has no usable sample rate/channel layout"
    );
    let mut resampler = ffmpeg::software::resampling::Context::get(
        decoder.format(),
        layout,
        decoder.rate(),
        ffmpeg::format::Sample::I16(ffmpeg::format::sample::Type::Packed),
        ffmpeg::ChannelLayout::MONO,
        RATE,
    )?;
    let total_seconds = (input.duration() as f64 / 1_000_000.0).max(0.0);
    let mut writer = WavWriter::create(output)?;
    let mut packet = ffmpeg::Packet::empty();
    let mut last_percent = 0;
    loop {
        check_cancel(cancel)?;
        match packet.read(&mut input) {
            Ok(()) if packet.stream() == index => {
                if let Err(error) = decoder.send_packet(&packet) {
                    if !matches!(error, ffmpeg::Error::Other { errno } if errno == ffmpeg::error::EAGAIN)
                    {
                        return Err(error.into());
                    }
                    receive_audio(
                        &mut decoder,
                        &mut resampler,
                        &mut writer,
                        layout,
                        time_base,
                        cancel,
                    )?;
                    decoder.send_packet(&packet)?;
                }
                receive_audio(
                    &mut decoder,
                    &mut resampler,
                    &mut writer,
                    layout,
                    time_base,
                    cancel,
                )?;
                let percent = if total_seconds > 0.0 {
                    ((writer.samples as f64 / RATE as f64 / total_seconds) * 100.0)
                        .clamp(0.0, 100.0) as u32
                } else {
                    0
                };
                if percent != last_percent {
                    progress(tx, "Extracting audio", Some(percent as f32 / 100.0));
                    last_percent = percent;
                }
            }
            Ok(()) => {}
            Err(ffmpeg::Error::Eof) => break,
            Err(error) => {
                check_cancel(cancel)?;
                return Err(error).context("reading audio for transcription");
            }
        }
    }
    decoder.send_eof()?;
    receive_audio(
        &mut decoder,
        &mut resampler,
        &mut writer,
        layout,
        time_base,
        cancel,
    )?;
    while resampler.delay().is_some() {
        check_cancel(cancel)?;
        let output = resample(&mut resampler, None)?;
        if output.samples() == 0 {
            break;
        }
        writer.write_samples(output.plane::<i16>(0))?;
    }
    anyhow::ensure!(
        writer.samples > 0,
        "the selected track has no decodable audio"
    );
    writer.finish()
}

fn receive_audio(
    decoder: &mut ffmpeg::decoder::Audio,
    resampler: &mut ffmpeg::software::resampling::Context,
    writer: &mut WavWriter,
    layout: ffmpeg::ChannelLayout,
    time_base: ffmpeg::Rational,
    cancel: &AtomicBool,
) -> Result<()> {
    let mut raw = ffmpeg::frame::Audio::empty();
    loop {
        check_cancel(cancel)?;
        match decoder.receive_frame(&mut raw) {
            Ok(()) => {
                if raw.channel_layout().is_empty() {
                    raw.set_channel_layout(layout);
                }
                let position = raw.timestamp().map(|pts| {
                    pts as f64 * time_base.numerator() as f64
                        / time_base.denominator().max(1) as f64
                });
                let output = resample(resampler, Some(&raw))?;
                if output.samples() == 0 {
                    continue;
                }
                let samples = output.plane::<i16>(0);
                // Playback uses raw stream PTS too, so retain a positive start
                // offset instead of subtracting the container's start_time.
                // Preserve gaps and trim negative codec pre-roll. A small
                // timestamp difference is resampler delay, not missing audio.
                let desired = position
                    .map(|s| (s * RATE as f64).round() as i64)
                    .unwrap_or(writer.samples as i64);
                if desired > writer.samples as i64 + 320 {
                    writer.silence(desired as u64 - writer.samples, cancel)?;
                }
                let skip = if desired < writer.samples as i64 - 320 {
                    (writer.samples as i64 - desired) as usize
                } else {
                    0
                };
                writer.write_samples(&samples[skip.min(samples.len())..])?;
            }
            Err(ffmpeg::Error::Eof) => return Ok(()),
            Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => return Ok(()),
            Err(error) => return Err(error).context("decoding audio for transcription"),
        }
    }
}

fn resample(
    resampler: &mut ffmpeg::software::resampling::Context,
    input: Option<&ffmpeg::frame::Audio>,
) -> Result<ffmpeg::frame::Audio> {
    let definition = *resampler.output();
    let mut output = ffmpeg::frame::Audio::empty();
    output.set_format(definition.format);
    output.set_channel_layout(definition.channel_layout);
    output.set_rate(definition.rate);
    // An empty frame lets FFmpeg allocate for the actual ratio and delay.
    let code = unsafe {
        ffmpeg::ffi::swr_convert_frame(
            resampler.as_mut_ptr(),
            output.as_mut_ptr(),
            input.map_or(std::ptr::null(), |f| f.as_ptr()),
        )
    };
    anyhow::ensure!(
        code >= 0,
        "audio resampling failed: {}",
        ffmpeg::Error::from(code)
    );
    Ok(output)
}

struct WavWriter {
    writer: BufWriter<File>,
    samples: u64,
}
impl WavWriter {
    fn create(path: &Path) -> Result<Self> {
        let mut writer =
            BufWriter::new(OpenOptions::new().write(true).create_new(true).open(path)?);
        writer.write_all(&[0; 44])?;
        Ok(Self { writer, samples: 0 })
    }
    fn reserve(&self, count: u64) -> Result<()> {
        anyhow::ensure!(
            self.samples.saturating_add(count).saturating_mul(2) <= MAX_WAV_BYTES,
            "decoded audio exceeds the 2 GiB transcription limit"
        );
        Ok(())
    }
    fn write_samples(&mut self, samples: &[i16]) -> Result<()> {
        self.reserve(samples.len() as u64)?;
        for sample in samples {
            self.writer.write_all(&sample.to_le_bytes())?;
        }
        self.samples += samples.len() as u64;
        Ok(())
    }
    fn silence(&mut self, count: u64, cancel: &AtomicBool) -> Result<()> {
        self.reserve(count)?;
        let bytes = [0u8; 8192];
        let mut remaining = count * 2;
        while remaining > 0 {
            check_cancel(cancel)?;
            let size = remaining.min(bytes.len() as u64) as usize;
            self.writer.write_all(&bytes[..size])?;
            remaining -= size as u64;
        }
        self.samples += count;
        Ok(())
    }
    fn finish(mut self) -> Result<()> {
        let bytes = (self.samples * 2) as u32;
        self.writer.seek(SeekFrom::Start(0))?;
        self.writer.write_all(b"RIFF")?;
        self.writer.write_all(&(bytes + 36).to_le_bytes())?;
        self.writer.write_all(b"WAVEfmt ")?;
        self.writer.write_all(&16u32.to_le_bytes())?;
        self.writer.write_all(&1u16.to_le_bytes())?;
        self.writer.write_all(&1u16.to_le_bytes())?;
        self.writer.write_all(&RATE.to_le_bytes())?;
        self.writer.write_all(&(RATE * 2).to_le_bytes())?;
        self.writer.write_all(&2u16.to_le_bytes())?;
        self.writer.write_all(&16u16.to_le_bytes())?;
        self.writer.write_all(b"data")?;
        self.writer.write_all(&bytes.to_le_bytes())?;
        self.writer.flush()?;
        self.writer.get_ref().sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn command_preserves_paths_and_never_invokes_a_shell() {
        let request = Request {
            input: "movie.mkv".into(),
            executable: "whisper-cli.exe".into(),
            model: "C:/speech models/مدل.bin".into(),
            output: "a.srt".into(),
            overwrite: false,
            language: "fa".into(),
            audio_track: 0,
        };
        let args = whisper_arguments(
            &request,
            Path::new("C:/temp folder/audio.wav"),
            Path::new("C:/temp folder/result"),
        );
        assert_eq!(args[1], request.model.as_os_str());
        assert_eq!(args[3], "C:/temp folder/audio.wav");
        assert_eq!(args[5], "fa");
        assert_eq!(args[8], "C:/temp folder/result");
        assert_eq!(args.len(), 10);
    }
    #[test]
    fn progress_parser_uses_the_latest_valid_marker() {
        assert_eq!(
            parse_progress("whisper_print_progress_callback: progress =  45%\r"),
            Some(45)
        );
        assert_eq!(parse_progress("progress = 1%\nprogress = 90%\n"), Some(90));
        assert_eq!(parse_progress("progress = 101%"), None);
        assert_eq!(parse_progress("loading model"), None);
    }
    #[test]
    fn language_validation_rejects_accidental_flags_and_paths() {
        for language in ["auto", "fa", "en", "haw"] {
            assert!(valid_language(language));
        }
        for language in ["", "--translate", "en fa", "FA", "../"] {
            assert!(!valid_language(language));
        }
    }
    #[test]
    fn wav_header_sizes_and_pcm_samples_are_consistent() {
        let workspace = Workspace::create().unwrap();
        let path = workspace.0.join("test.wav");
        let mut writer = WavWriter::create(&path).unwrap();
        writer.write_samples(&[-32768, 0, 32767]).unwrap();
        writer.silence(2, &AtomicBool::new(false)).unwrap();
        writer.finish().unwrap();
        let bytes = std::fs::read(path).unwrap();
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 46);
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 10);
        assert_eq!(bytes.len(), 54);
        assert_eq!(&bytes[44..50], &[0, 128, 0, 0, 255, 127]);
    }
    #[test]
    fn existing_subtitles_require_overwrite_and_failed_save_cleans_up() {
        let workspace = Workspace::create().unwrap();
        let output = workspace.0.join("existing.srt");
        std::fs::write(&output, "original subtitles").unwrap();
        assert!(save_srt(&output, "replacement", false).is_err());
        assert_eq!(
            std::fs::read_to_string(&output).unwrap(),
            "original subtitles"
        );
        assert_eq!(
            std::fs::read_dir(&workspace.0).unwrap().count(),
            1,
            "failed save left a temporary file"
        );
        save_srt(&output, "replacement", true).unwrap();
        assert_eq!(std::fs::read_to_string(&output).unwrap(), "replacement");
        assert_eq!(std::fs::read_dir(&workspace.0).unwrap().count(), 1);
    }
    #[test]
    fn new_subtitles_are_saved_and_cancelled_saves_leave_files_untouched() {
        let workspace = Workspace::create().unwrap();
        let output = workspace.0.join("new.srt");
        let cancelled = AtomicBool::new(true);
        assert!(save_srt_with_cancel(&output, "cancelled", false, &cancelled).is_err());
        assert!(!output.exists());
        save_srt(&output, "saved", false).unwrap();
        assert!(save_srt_with_cancel(&output, "cancelled", true, &cancelled).is_err());
        assert_eq!(std::fs::read_to_string(&output).unwrap(), "saved");
        assert_eq!(std::fs::read_dir(&workspace.0).unwrap().count(), 1);
    }
    #[test]
    fn confirmed_overwrite_still_cannot_replace_source_model_or_executable() {
        let workspace = Workspace::create().unwrap();
        let mut request = Request {
            input: workspace.0.join("source.srt"),
            executable: workspace.0.join("executable.srt"),
            model: workspace.0.join("model.srt"),
            output: workspace.0.join("safe.srt"),
            overwrite: true,
            language: "auto".into(),
            audio_track: 0,
        };
        for path in [&request.input, &request.executable, &request.model] {
            std::fs::write(path, "protected").unwrap();
        }
        assert!(validate_request(&request).is_ok());
        for path in [
            request.input.clone(),
            request.executable.clone(),
            request.model.clone(),
        ] {
            request.output = workspace.0.join(".").join(path.file_name().unwrap());
            assert!(validate_request(&request)
                .unwrap_err()
                .to_string()
                .contains("must not replace"));
            assert_eq!(std::fs::read_to_string(path).unwrap(), "protected");
        }
    }
    #[test]
    fn ffmpeg_extracts_stereo_48khz_audio_as_complete_mono_16khz_pcm() {
        let workspace = Workspace::create().unwrap();
        let input = workspace.0.join("stereo.wav");
        let output = workspace.0.join("speech.wav");
        let input_samples = 12_017; // An incomplete resampling block exercises the flush.
        write_stereo_fixture(&input, input_samples);
        extract_fixture(&input, &output).unwrap();
        let samples = read_mono_pcm(&output);
        let expected = (input_samples as f64 * RATE as f64 / 48_000.0).round() as usize;
        assert!(
            samples.len().abs_diff(expected) <= 1,
            "resampling lost its tail: {} vs {expected}",
            samples.len()
        );
        let rms = (samples
            .iter()
            .map(|&sample| (sample as f64).powi(2))
            .sum::<f64>()
            / samples.len() as f64)
            .sqrt();
        assert!(
            (4_000.0..12_000.0).contains(&rms),
            "downmixed signal amplitude is wrong: {rms}"
        );
        let crossings = samples
            .windows(2)
            .filter(|pair| pair[0] <= 0 && pair[1] > 0)
            .count();
        assert!(
            (108..=112).contains(&crossings),
            "440 Hz tone changed frequency: {crossings} positive crossings"
        );
        let mut decoded = ffmpeg::format::input(&output).unwrap();
        let stream = decoded.streams().best(ffmpeg::media::Type::Audio).unwrap();
        let decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
            .unwrap()
            .decoder()
            .audio()
            .unwrap();
        assert_eq!(decoder.rate(), RATE);
        assert_eq!(decoder.channels(), 1);
        assert_eq!(decoder.id(), ffmpeg::codec::Id::PCM_S16LE);
        assert!(decoded.packets().next().is_some());
    }
    #[test]
    fn extraction_preserves_positive_stream_start_on_the_playback_timeline() {
        let workspace = Workspace::create().unwrap();
        let source = workspace.0.join("source.wav");
        let shifted = workspace.0.join("shifted.mka");
        let baseline = workspace.0.join("baseline.wav");
        let output = workspace.0.join("speech.wav");
        write_stereo_fixture(&source, 12_017);
        remux_audio_excerpt(&source, &shifted, 2.0).unwrap();
        extract_fixture(&source, &baseline).unwrap();
        extract_fixture(&shifted, &output).unwrap();
        let baseline = read_mono_pcm(&baseline);
        let shifted = read_mono_pcm(&output);
        let offset = 2 * RATE as usize;
        assert_eq!(shifted.len(), offset + baseline.len());
        assert!(shifted[..offset].iter().all(|&sample| sample == 0));
        assert_eq!(&shifted[offset..], baseline);
    }
    #[test]
    fn cancelled_extraction_stops_before_opening_input_or_creating_output() {
        let workspace = Workspace::create().unwrap();
        let output = workspace.0.join("speech.wav");
        let (tx, _rx) = mpsc::sync_channel(64);
        let error = extract_audio(
            &workspace.0.join("missing.mkv"),
            0,
            &output,
            &Arc::new(AtomicBool::new(true)),
            &tx,
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "transcription cancelled");
        assert!(!output.exists());
    }
    #[test]
    #[ignore = "uses the optional local test_media/sample.mkv movie"]
    fn ffmpeg_extracts_compressed_audio_from_local_sample() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_media/sample.mkv");
        assert!(
            source.is_file(),
            "test_media/sample.mkv is required for this integration check"
        );
        let workspace = Workspace::create().unwrap();
        let excerpt = workspace.0.join("excerpt.mka");
        let output = workspace.0.join("speech.wav");
        remux_audio_excerpt(&source, &excerpt, 0.0).unwrap();
        extract_fixture(&excerpt, &output).unwrap();
        let samples = read_mono_pcm(&output);
        assert!(
            samples.len() >= RATE as usize / 2,
            "the real compressed track produced too little audio"
        );
        assert!(
            samples.len() < 10 * RATE as usize,
            "excerpt extraction unexpectedly retained the whole movie"
        );
    }

    fn extract_fixture(input: &Path, output: &Path) -> Result<()> {
        let (tx, _rx) = mpsc::sync_channel(64);
        extract_audio(input, 0, output, &Arc::new(AtomicBool::new(false)), &tx)
    }
    fn write_stereo_fixture(path: &Path, samples: u32) {
        let data_bytes = samples * 4;
        let mut bytes = Vec::with_capacity(data_bytes as usize + 44);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(data_bytes + 36).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&48_000u32.to_le_bytes());
        bytes.extend_from_slice(&192_000u32.to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_bytes.to_le_bytes());
        for index in 0..samples {
            let wave = (index as f64 * 440.0 * std::f64::consts::TAU / 48_000.0).sin();
            bytes.extend_from_slice(&((wave * 12_000.0) as i16).to_le_bytes());
            bytes.extend_from_slice(&((wave * 6_000.0) as i16).to_le_bytes());
        }
        std::fs::write(path, bytes).unwrap();
    }
    fn read_mono_pcm(path: &Path) -> Vec<i16> {
        let bytes = std::fs::read(path).unwrap();
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(&bytes[8..16], b"WAVEfmt ");
        assert_eq!(
            u16::from_le_bytes(bytes[20..22].try_into().unwrap()),
            1,
            "WAV must contain PCM"
        );
        assert_eq!(
            u16::from_le_bytes(bytes[22..24].try_into().unwrap()),
            1,
            "WAV must be mono"
        );
        assert_eq!(u32::from_le_bytes(bytes[24..28].try_into().unwrap()), RATE);
        assert_eq!(u16::from_le_bytes(bytes[34..36].try_into().unwrap()), 16);
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes(bytes[40..44].try_into().unwrap()) as usize,
            bytes.len() - 44
        );
        assert_eq!(
            u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize,
            bytes.len() - 8
        );
        bytes[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect()
    }
    /// Stream-copy one second, so the large local movie is never fully decoded.
    fn remux_audio_excerpt(source: &Path, destination: &Path, offset_seconds: f64) -> Result<()> {
        crate::player::init_ffmpeg()?;
        let mut input = ffmpeg::format::input(source)?;
        let stream = input
            .streams()
            .best(ffmpeg::media::Type::Audio)
            .ok_or_else(|| anyhow!("fixture has no audio"))?;
        let source_index = stream.index();
        let source_base = stream.time_base();
        let mut output = ffmpeg::format::output(destination)?;
        {
            let mut target = output.add_stream(ffmpeg::encoder::find(ffmpeg::codec::Id::None))?;
            target.set_parameters(stream.parameters());
            unsafe {
                (*target.parameters().as_mut_ptr()).codec_tag = 0;
            }
        }
        output.write_header()?;
        let target_base = output.stream(0).unwrap().time_base();
        let offset = (offset_seconds * target_base.denominator() as f64
            / target_base.numerator() as f64)
            .round() as i64;
        let mut first = None;
        let mut count = 0;
        for (stream, mut packet) in input.packets() {
            if stream.index() != source_index {
                continue;
            }
            if let Some(stamp) = packet.pts().or(packet.dts()) {
                let first = *first.get_or_insert(stamp);
                if (stamp - first) as f64 * source_base.numerator() as f64
                    / source_base.denominator() as f64
                    >= 1.0
                {
                    break;
                }
            }
            packet.rescale_ts(source_base, target_base);
            packet.set_pts(packet.pts().map(|stamp| stamp + offset));
            packet.set_dts(packet.dts().map(|stamp| stamp + offset));
            packet.set_position(-1);
            packet.set_stream(0);
            packet.write_interleaved(&mut output)?;
            count += 1;
        }
        anyhow::ensure!(count > 0, "fixture has no audio packets");
        output.write_trailer()?;
        Ok(())
    }
}
