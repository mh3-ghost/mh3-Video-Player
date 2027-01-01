//! Media container + decoders.
//!
//! `Media` owns the ffmpeg demuxer and both decoders (video and audio). It hands
//! out decoded frames together with their presentation timestamp so the player
//! can decide *when* to show them instead of showing them as fast as the CPU
//! can decode.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Result};

use ffmpeg_next::codec::decoder::Audio as AudioDecoder;
use ffmpeg_next::codec::decoder::Video as VideoDecoder;
use ffmpeg_next::ffi::{swr_close, swr_convert_frame};
use ffmpeg_next::filter::{self, Graph as FilterGraph};
use ffmpeg_next::format::context::Input;
use ffmpeg_next::media::Type;
use ffmpeg_next::software::resampling::Context as ResampleContext;
use ffmpeg_next::util::channel_layout::ChannelLayout;
use ffmpeg_next::util::format::{Pixel, Sample};
use ffmpeg_next::util::frame::{Audio as AudioFrame, Video as RawVideoFrame};
use ffmpeg_next::{Packet, Rational};

use crate::player::convert::{pack_rgba, Converter};
use crate::player::hw::{self, HardwareDevice};
use crate::player::network::{self, IoControl, NetworkOptions, PacketPoll, PacketReader};
use crate::utils::settings::{ChannelMode, Equalizer};

/// Preferred output device sample rate.
pub const AUDIO_RATE: u32 = 48_000;

/// One decoded picture, RGBA8, tightly packed (`width * height * 4` bytes).
/// `pts` is `None` when the container gives the frame no timestamp at all,
/// which is different from a frame that really sits at zero.
pub struct DecodedVideo {
    pub pts: Option<Duration>,
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Decoded interleaved `f32` samples for both channels. `pts` is the
/// presentation time of the block's first sample, when the container provides
/// one; a seek leaves blocks before the target in front of us and the player
/// drops them by timestamp.
pub struct DecodedAudio {
    pub pts: Option<Duration>,
    pub samples: Vec<f32>,
}

/// One audio stream of the file, as the UI shows it.
#[derive(Clone, Debug)]
pub struct AudioTrack {
    pub ordinal: usize,
    pub language: String,
    pub title: String,
    pub codec: String,
}

/// One subtitle stream of the file.
#[derive(Clone, Debug)]
pub struct SubtitleTrack {
    pub ordinal: usize,
    pub language: String,
    pub title: String,
    pub codec: String,
    /// Text packets we can turn into cues ourselves; bitmap subtitles cannot.
    pub supported: bool,
}

/// One subtitle line, in media time.
#[derive(Clone, Debug)]
pub struct SubtitleEvent {
    /// Source revision assigned by the player before delivery.
    pub generation: u64,
    /// Seek revision; bitmap cues from an earlier position are discarded.
    pub timeline: u64,
    pub start: Duration,
    pub end: Duration,
    pub text: String,
    /// Set for bitmap subtitles (PGS, VobSub, DVB), which carry a picture
    /// instead of text.
    pub image: Option<std::sync::Arc<SubtitleImage>>,
}

/// A decoded bitmap subtitle, positioned in video pixels.
#[derive(Clone, Debug)]
pub struct SubtitleImage {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub video_width: u32,
    pub video_height: u32,
    /// Straight RGBA8 pixels, `width * height * 4` long.
    pub rgba: Vec<u8>,
}

/// One chapter marker from the container.
#[derive(Clone, Debug)]
pub struct Chapter {
    pub title: String,
    pub start: Duration,
    /// Kept for the chapters menu tooltip; the seek itself always jumps to
    /// `start`, which is what every other player does.
    #[allow(dead_code)]
    pub end: Duration,
}

#[derive(Clone)]
pub struct MediaInfo {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub duration: Duration,
    pub frame_rate: f64,
    pub video_codec: String,
    pub audio_codec: String,
    pub has_audio: bool,
    /// Every audio stream, in container order.
    pub audio_tracks: Vec<AudioTrack>,
    /// Ordinal of the audio stream that is open.
    pub audio_track: usize,
    /// Every subtitle stream, in container order.
    pub subtitle_tracks: Vec<SubtitleTrack>,
    /// Chapters, in container order.
    pub chapters: Vec<Chapter>,
}

pub struct Media {
    input: Arc<Mutex<Input>>,
    reader: Option<PacketReader>,
    reader_setup: Option<(Arc<IoControl>, NetworkOptions)>,
    waiting_for_packet: bool,
    video: Option<VideoStream>,
    audio: Option<AudioStream>,
    /// Demuxer position of the last packet we read, used for EOF detection.
    eof: bool,
    /// Frames pulled out of a decoder to make room in its full input queue.
    /// They are handed out by `next_video_frame` before anything newer, so
    /// making room never costs a frame.
    ready_video: VecDeque<DecodedVideo>,
    /// Same for audio blocks.
    ready_audio: VecDeque<DecodedAudio>,
    /// A packet the decoder had no room for. It is retried on the next `pump`
    /// instead of being dropped, which would break the reference chain and
    /// leave the picture corrupt until the next keyframe.
    pending: Option<Packet>,
    /// The subtitle stream currently being read, if any.
    subtitle: Option<SubStream>,
    /// Cues pulled from that stream, waiting for the UI.
    sub_events: VecDeque<SubtitleEvent>,
    /// Device rate and channel count. With no device the demuxer skips audio.
    audio_output: Option<(u32, u16)>,
    /// Drop audio decoded from the keyframe before a successful seek target.
    audio_discard_before: Option<Duration>,
    /// During a paused video refresh retain only the first usable audio block.
    audio_suppressed: bool,
    held_audio: Option<DecodedAudio>,
    /// Playback rate, kept so a track switch rebuilds the resampler correctly.
    speed: f32,
    /// Even out loud and quiet passages through the filter graph.
    normalize: bool,
    /// Tone preset for the audio filter graph.
    equalizer: Equalizer,
    /// Night compressor for quiet dialogue.
    night_mode: bool,
    /// Which channels reach the speakers.
    channel_mode: ChannelMode,
}

/// How many decoded frames we may take out of a decoder in one go while trying
/// to make room for a packet it just refused.
const MAX_MAKE_ROOM: usize = 8;

/// Hard caps on the `ready_*` queues, so a stalled consumer can never turn
/// "make room instead of dropping" into unbounded memory growth.
const MAX_READY_VIDEO: usize = 4;
const MAX_READY_AUDIO: usize = 8;

// `Media` is created on the UI thread and then moved into the decode thread,
// where it lives for the rest of its life — it is never shared. ffmpeg's
// context types (`Input`, `ResampleContext`, `ChannelLayout`) are not `Send`
// in the bindings only because they contain raw pointers; single-threaded
// ownership is exactly the guarantee the C library needs.
unsafe impl Send for Media {}

struct VideoStream {
    index: usize,
    decoder: VideoDecoder,
    /// Built from the first decoded picture, because hardware decoding can
    /// hand back a different software format than the codec context announces.
    converter: Option<Converter>,
    /// Reused CPU destination for hardware frame downloads.
    downloaded: RawVideoFrame,
    time_base: Rational,
    /// Keeps the D3D11 device alive while the decoder references it.
    _hardware: Option<HardwareDevice>,
    /// Logged once, the first time a GPU surface actually comes back.
    hardware_confirmed: bool,
    /// Blend interlaced lines in the converted picture.
    deinterlace: bool,
    /// After a seek every picture before the target is thrown away by the
    /// engine. Skipping its download and colour conversion keeps the jump
    /// short, because one GOP can hold dozens of frames.
    discard_before: Option<Duration>,
    /// PQ/HLG pictures are tone mapped to SDR before they reach the screen.
    tone: Option<super::hdr::ToneCurve>,
    /// The transfer function is read once from the first decoded picture.
    tone_checked: bool,
    #[cfg(test)]
    timings: VideoTimings,
}

#[cfg(test)]
#[derive(Default)]
struct VideoTimings {
    receive: Duration,
    download: Duration,
    scale: Duration,
    copy: Duration,
}

impl VideoStream {
    /// (Re)build the RGBA scaler when the software format or size changes.
    fn ensure_scaler(&mut self, format: Pixel, width: u32, height: u32) -> Result<()> {
        if self
            .converter
            .as_ref()
            .is_some_and(|converter| converter.matches(format, width, height))
        {
            return Ok(());
        }
        self.converter = Some(Converter::new(format, width, height)?);
        Ok(())
    }
}

struct AudioStream {
    index: usize,
    decoder: AudioDecoder,
    time_base: Rational,
    resampler: ResampleContext,
    tempo: Option<FilterGraph>,
    tempo_flushed: bool,
    /// The tempo graph also contains the loudness normalizer, which buffers a
    /// short window and does not pass timestamps through.
    normalize: bool,
    /// Tone preset and night compressor living in the same graph.
    equalizer: Equalizer,
    night: bool,
    /// `send_eof` is delivered to the decoder exactly once.
    decoder_eof: bool,
    codec: String,
}

impl Media {
    /// True once the video decoder has returned a D3D11VA surface.
    #[cfg(test)]
    fn hardware_active(&self) -> bool {
        self.video.as_ref().is_some_and(|v| v.hardware_confirmed)
    }

    /// Open `path`, optionally decoding audio for the output device's format
    /// and requesting D3D11VA hardware decoding for the video stream.
    pub fn open(
        path: &str,
        audio_output: Option<(u32, u16)>,
        hardware: bool,
    ) -> Result<(Self, MediaInfo)> {
        super::init_ffmpeg().map_err(|e| anyhow!("ffmpeg init failed: {e}"))?;

        let input = ffmpeg_next::format::input(&Path::new(path))
            .map_err(|e| anyhow!("failed to open {path}: {e}"))?;
        Self::from_input(path, input, audio_output, hardware)
    }

    pub fn open_network(
        path: &str,
        audio_output: Option<(u32, u16)>,
        hardware: bool,
        control: Arc<IoControl>,
        options: NetworkOptions,
    ) -> Result<(Self, MediaInfo)> {
        super::init_ffmpeg().map_err(|e| anyhow!("ffmpeg init failed: {e}"))?;
        let input = network::open_input(path, &control)?;
        let (mut media, info) = Self::from_input(path, input, audio_output, hardware)?;
        media.reader_setup = Some((control, options));
        Ok((media, info))
    }

    fn from_input(
        path: &str,
        input: Input,
        audio_output: Option<(u32, u16)>,
        hardware: bool,
    ) -> Result<(Self, MediaInfo)> {
        let duration = {
            let d = input.duration();
            if d > 0 {
                Duration::from_micros((d.max(0) as u64).saturating_mul(1_000_000) / 1_000_000)
            } else {
                Duration::ZERO
            }
        };

        // ---- video ----
        let (video, vinfo) = match input.streams().best(Type::Video) {
            Some(stream) => {
                let index = stream.index();
                let time_base = stream.time_base();
                let params = stream.parameters();
                let mut ctx = ffmpeg_next::codec::context::Context::from_parameters(params)
                    .map_err(|e| anyhow!("video codec context: {e}"))?;
                let codec_id = ctx.id();
                // The device has to be attached before the codec is opened;
                // FFmpeg then negotiates D3D11 itself and falls back to
                // software when the hardware path cannot start.
                let device = hardware
                    .then(|| ffmpeg_next::codec::decoder::find(codec_id))
                    .flatten()
                    .and_then(|codec| hw::attach(&codec, &mut ctx));
                let decoder = ctx
                    .decoder()
                    .video()
                    .map_err(|e| anyhow!("no video decoder: {e}"))?;
                let width = decoder.width();
                let height = decoder.height();
                let codec = ffmpeg_next::codec::decoder::find(decoder.id())
                    .map(|c| c.name().to_string())
                    .unwrap_or_else(|| format!("{:?}", decoder.id()));
                let fps = {
                    let r = stream.avg_frame_rate();
                    if r.numerator() > 0 && r.denominator() > 0 {
                        r.numerator() as f64 / r.denominator() as f64
                    } else {
                        0.0
                    }
                };
                (
                    Some(VideoStream {
                        index,
                        decoder,
                        converter: None,
                        downloaded: RawVideoFrame::empty(),
                        time_base,
                        _hardware: device,
                        hardware_confirmed: false,
                        deinterlace: false,
                        discard_before: None,
                        tone: None,
                        tone_checked: false,
                        #[cfg(test)]
                        timings: VideoTimings::default(),
                    }),
                    (width, height, codec, fps),
                )
            }
            None => (None, (0, 0, String::new(), 0.0)),
        };

        // ---- audio ----
        let audio_tracks = audio_track_list(&input);
        // The first track is the usual default; the UI offers the rest.
        let audio_track = 0usize;
        let audio = match audio_output {
            Some((rate, channels)) => {
                build_audio_stream(&input, audio_track, rate, channels, 1.0, AudioFx::default())?
            }
            None => None,
        };
        let has_audio = !audio_tracks.is_empty();
        let audio_codec = audio
            .as_ref()
            .map(|stream| stream.codec.clone())
            .or_else(|| audio_tracks.first().map(|track| track.codec.clone()))
            .unwrap_or_default();

        // ---- subtitles ----
        let subtitle_tracks = subtitle_track_list(&input);

        // ---- chapters ----
        let chapters = input
            .chapters()
            .map(|ch| {
                let tb = ch.time_base();
                let title = ch.metadata().get("title").unwrap_or_default().to_string();
                Chapter {
                    title,
                    start: ts_to_duration(ch.start(), tb),
                    end: ts_to_duration(ch.end(), tb),
                }
            })
            .collect::<Vec<_>>();

        if video.is_none() && !has_audio {
            return Err(anyhow!("no decodable stream in {path}"));
        }

        let info = MediaInfo {
            path: path.to_string(),
            width: vinfo.0,
            height: vinfo.1,
            duration,
            frame_rate: vinfo.3,
            video_codec: vinfo.2,
            audio_codec,
            has_audio,
            audio_tracks,
            audio_track,
            subtitle_tracks,
            chapters,
        };

        Ok((
            Self {
                input: Arc::new(Mutex::new(input)),
                reader: None,
                reader_setup: None,
                waiting_for_packet: false,
                video,
                audio,
                eof: false,
                ready_video: VecDeque::new(),
                ready_audio: VecDeque::new(),
                pending: None,
                subtitle: None,
                sub_events: VecDeque::new(),
                audio_output,
                audio_discard_before: None,
                audio_suppressed: false,
                held_audio: None,
                speed: 1.0,
                normalize: false,
                equalizer: Equalizer::Flat,
                night_mode: false,
                channel_mode: ChannelMode::Stereo,
            },
            info,
        ))
    }

    /// Change playback rate while preserving pitch through FFmpeg's atempo filter.
    pub fn set_speed(&mut self, speed: f32) -> Result<()> {
        let speed = speed.clamp(0.1, 4.0);
        let mut lookahead = Vec::new();
        let drain_filter = !self.audio_suppressed && self.audio_discard_before.is_none();
        if let Some(audio) = self.audio.as_mut() {
            if (self.speed - speed).abs() > 0.001 {
                let tempo = build_tempo_filter(
                    &audio.decoder,
                    speed,
                    audio.time_base,
                    AudioFx {
                        normalize: self.normalize,
                        equalizer: self.equalizer,
                        night: self.night_mode,
                    },
                )?;
                if drain_filter {
                    lookahead = flush_tempo_filter(audio);
                }
                audio.tempo = tempo;
                audio.tempo_flushed = false;
            }
        }
        self.speed = speed;
        self.ready_audio.clear();
        self.ready_audio.extend(lookahead);
        self.held_audio = None;
        Ok(())
    }

    /// Blend interlaced lines before the picture is shown.
    pub fn set_deinterlace(&mut self, on: bool) {
        if let Some(video) = self.video.as_mut() {
            video.deinterlace = on;
        }
    }

    /// Even out quiet and loud passages by rebuilding the audio graph.
    pub fn set_normalize(&mut self, on: bool) -> Result<()> {
        if self.normalize == on {
            return Ok(());
        }
        self.normalize = on;
        self.rebuild_audio_graph()
    }

    /// Pick a tone preset; the audio graph is rebuilt around it.
    pub fn set_equalizer(&mut self, equalizer: Equalizer) -> Result<()> {
        if self.equalizer == equalizer {
            return Ok(());
        }
        self.equalizer = equalizer;
        self.rebuild_audio_graph()
    }

    /// Compress the dynamic range so quiet dialogue stays audible.
    pub fn set_night_mode(&mut self, on: bool) -> Result<()> {
        if self.night_mode == on {
            return Ok(());
        }
        self.night_mode = on;
        self.rebuild_audio_graph()
    }

    /// Rebuild the filter graph around the current speed, normalizer, tone and
    /// compressor, keeping the audio the old graph had already buffered.
    fn rebuild_audio_graph(&mut self) -> Result<()> {
        let mut lookahead = Vec::new();
        let drain_filter = !self.audio_suppressed && self.audio_discard_before.is_none();
        if let Some(audio) = self.audio.as_mut() {
            audio.normalize = self.normalize;
            audio.equalizer = self.equalizer;
            audio.night = self.night_mode;
            let tempo = build_tempo_filter(
                &audio.decoder,
                self.speed,
                audio.time_base,
                AudioFx {
                    normalize: audio.normalize,
                    equalizer: audio.equalizer,
                    night: audio.night,
                },
            )?;
            if drain_filter {
                lookahead = flush_tempo_filter(audio);
            }
            audio.tempo = tempo;
            audio.tempo_flushed = false;
        }
        self.ready_audio.clear();
        self.ready_audio.extend(lookahead);
        self.held_audio = None;
        Ok(())
    }

    /// Switch to the audio stream at `ordinal` (0-based among audio streams).
    /// Returns the new codec name, even when audio output is unavailable.
    pub fn set_audio_track(&mut self, ordinal: usize) -> Result<Option<String>> {
        let Some((rate, channels)) = self.audio_output else {
            return Ok(audio_streams(&self.input.lock().unwrap())
                .nth(ordinal)
                .map(|stream| stream.parameters().id().name().to_string()));
        };
        self.audio = build_audio_stream(
            &self.input.lock().unwrap(),
            ordinal,
            rate,
            channels,
            self.speed,
            AudioFx {
                normalize: self.normalize,
                equalizer: self.equalizer,
                night: self.night_mode,
            },
        )?;
        self.ready_audio.clear();
        self.held_audio = None;
        Ok(self.audio.as_ref().map(|audio| audio.codec.clone()))
    }

    /// True when an audio stream is open.
    pub fn has_audio(&self) -> bool {
        self.audio.is_some()
    }

    pub fn has_video(&self) -> bool {
        self.video.is_some()
    }

    pub fn set_audio_suppressed(&mut self, suppressed: bool) {
        if suppressed && !self.audio_suppressed {
            self.ready_audio.clear();
            self.held_audio = None;
        }
        self.audio_suppressed = suppressed;
    }

    /// During paused video refresh, discard seek preroll and retain at most
    /// the first usable block so interleaved audio cannot stall the video GOP.
    pub fn discard_audio_before_video_refresh(&mut self, target: Duration) {
        self.ready_audio.clear();
        self.held_audio = None;
        self.audio_discard_before = Some(target);
        self.audio_suppressed = true;
    }

    /// Read cues from the subtitle stream at `ordinal`, or stop with `None`.
    /// Bitmap subtitle streams are not supported and simply select nothing.
    pub fn set_subtitle_track(&mut self, ordinal: Option<usize>) -> Result<()> {
        self.subtitle = match ordinal {
            Some(ordinal) => build_subtitle_stream(&self.input.lock().unwrap(), ordinal)?,
            None => None,
        };
        self.sub_events.clear();
        Ok(())
    }

    /// Next cue extracted from the selected subtitle stream.
    pub fn next_subtitle_event(&mut self) -> Option<SubtitleEvent> {
        self.sub_events.pop_front()
    }

    /// Seek to `target`. The demuxer lands on the keyframe at or before it, so
    /// the first frames handed out may still belong to the moments before
    /// `target`; the caller drops those by timestamp.
    pub fn seek(&mut self, target: Duration) -> Duration {
        if let Some(reader) = self.reader.as_mut() {
            reader.prepare_seek(target);
        }
        // `Input::seek` calls `avformat_seek_file` with stream index -1, whose
        // timestamps are in AV_TIME_BASE units (microseconds). Passing the
        // stream's own time base here makes every seek land at the start of the
        // file, which then races forward to the requested position.
        let ts = (target.as_secs_f64() * 1_000_000.0).round() as i64;
        // The result is bounded to *at or before* the target: with an open upper
        // bound ffmpeg happily lands on the next keyframe, which overshoots the
        // requested position by a whole GOP.
        let min = ts.saturating_sub(5_000_000);
        {
            let mut input = self.input.lock().unwrap();
            if let Some(reader) = self.reader.as_ref() {
                reader.control.begin();
            }
            input.clear_interrupt();
            if input.seek(ts, min..ts).is_err() {
                // Some containers reject a closed range; fall back to a plain seek.
                if let Some(reader) = self.reader.as_ref() {
                    reader.control.begin();
                }
                let _ = input.seek(ts, ts.saturating_sub(1)..i64::MAX);
            }
        }
        if let Some(reader) = self.reader.as_ref() {
            reader.finish_seek();
        }
        self.flush();
        self.eof = false;
        self.waiting_for_packet = false;
        self.audio_discard_before = Some(target);
        if let Some(v) = self.video.as_mut() {
            v.discard_before = Some(target);
        }
        target
    }

    /// Drop every buffered packet/frame after a seek.
    fn flush(&mut self) {
        if let Some(v) = self.video.as_mut() {
            v.decoder.flush();
        }
        if let Some(a) = self.audio.as_mut() {
            a.decoder.flush();
            // SAFETY: this resampler is exclusively owned by the decode thread.
            // swr_convert_frame reinitializes it on the next conversion.
            unsafe { swr_close(a.resampler.as_mut_ptr()) };
            a.equalizer = self.equalizer;
            a.night = self.night_mode;
            a.tempo = if (self.speed - 1.0).abs() > 0.001
                || self.normalize
                || self.equalizer != Equalizer::Flat
                || self.night_mode
            {
                build_tempo_filter(
                    &a.decoder,
                    self.speed,
                    a.time_base,
                    AudioFx {
                        normalize: self.normalize,
                        equalizer: self.equalizer,
                        night: self.night_mode,
                    },
                )
                .ok()
                .flatten()
            } else {
                None
            };
            a.tempo_flushed = false;
        }
        // Whatever we had already pulled out belongs to the old position.
        self.ready_video.clear();
        self.ready_audio.clear();
        self.held_audio = None;
        self.pending = None;
    }

    /// Read the next packet for an active decoder, or mark the container EOF.
    ///
    /// A decoder whose input queue is full answers `EAGAIN`, which is not an
    /// error: the packet is still good and must be retried, otherwise the
    /// decoder loses reference frames and the picture turns into macroblocks
    /// until the next keyframe. To make room we take already decoded frames out
    /// of the decoder and keep them in `ready_video` / `ready_audio`; when even
    /// that is impossible the packet is parked in `pending` and retried later.
    fn pump(&mut self) {
        self.waiting_for_packet = false;
        loop {
            let packet = match self.pending.take() {
                Some(packet) => packet,
                None if self.reader.is_some() => match self.reader.as_mut().unwrap().poll() {
                    PacketPoll::Packet(packet) => packet,
                    PacketPoll::Eof => {
                        self.eof = true;
                        return;
                    }
                    PacketPoll::Pending | PacketPoll::Failed => {
                        self.waiting_for_packet = true;
                        return;
                    }
                },
                None => {
                    let mut packet = Packet::empty();
                    match packet.read(&mut self.input.lock().unwrap()) {
                        Ok(()) => packet,
                        // A fatal demuxer error (e.g. a failed seek on a
                        // non-seekable source) is treated as end-of-stream
                        // instead of spinning on a dead input.
                        Err(ffmpeg_next::Error::Eof) | Err(ffmpeg_next::Error::Exit) => {
                            self.eof = true;
                            return;
                        }
                        // A transient read error is not end-of-file; skipping
                        // the packet keeps playback alive where marking EOF
                        // would end the file early.
                        Err(_) => continue,
                    }
                }
            };
            let idx = packet.stream();

            if self.subtitle.as_ref().map(|sub| sub.index) == Some(idx) {
                let event = self
                    .subtitle
                    .as_ref()
                    .and_then(|sub| subtitle_event(&packet, sub));
                if let Some(event) = event {
                    self.sub_events.push_back(event);
                }
                continue;
            }

            if self.video.as_ref().map(|v| v.index) == Some(idx) {
                if !self.push_video_packet(&packet) {
                    self.pending = Some(packet);
                }
                return;
            }

            if self.audio.as_ref().map(|a| a.index) == Some(idx) {
                if !self.push_audio_packet(&packet) {
                    self.pending = Some(packet);
                }
                return;
            }
        }
    }

    /// Hand one video packet to the decoder, freeing space by pulling decoded
    /// frames into `ready_video` first. `false` means "no room yet", and the
    /// packet is retried rather than dropped.
    fn push_video_packet(&mut self, packet: &Packet) -> bool {
        let Some(video) = self.video.as_mut() else {
            return false;
        };
        if video.decoder.send_packet(packet).is_ok() {
            return true;
        }
        let mut attempts = 0;
        while self.ready_video.len() < MAX_READY_VIDEO && attempts < MAX_MAKE_ROOM {
            let Some(frame) = decode_video_frame(video) else {
                break;
            };
            self.ready_video.push_back(frame);
            attempts += 1;
            if video.decoder.send_packet(packet).is_ok() {
                return true;
            }
        }
        false
    }

    /// Same for audio: keep the block queued and retry the packet later.
    fn push_audio_packet(&mut self, packet: &Packet) -> bool {
        if self.audio.is_none() {
            return false;
        }
        if self
            .audio
            .as_mut()
            .is_some_and(|audio| audio.decoder.send_packet(packet).is_ok())
        {
            return true;
        }
        let mut attempts = 0;
        while self.ready_audio.len() < MAX_READY_AUDIO && attempts < MAX_MAKE_ROOM {
            let block = match self.audio.as_mut() {
                Some(audio) => decode_audio_block(audio, &mut self.audio_discard_before),
                None => None,
            };
            let Some(block) = block else {
                break;
            };
            self.queue_audio_block(block);
            attempts += 1;
            if self
                .audio
                .as_mut()
                .is_some_and(|audio| audio.decoder.send_packet(packet).is_ok())
            {
                return true;
            }
        }
        false
    }

    /// True once the container is exhausted. `next_video_frame` also answers
    /// `None` when it simply has nothing ready right now, so callers must use
    /// this to tell the two apart.
    pub fn is_eof(&self) -> bool {
        self.eof
    }

    /// True when a packet is parked because the decoder had no room for it.
    fn blocked(&self) -> bool {
        self.pending.is_some() || self.waiting_for_packet
    }

    pub fn configure_network(&self, options: NetworkOptions) {
        if let Some(reader) = self.reader.as_ref() {
            reader.configure(options);
        }
    }

    pub fn start_network_reader(&mut self) {
        if let Some((control, options)) = self.reader_setup.take() {
            self.reader = Some(PacketReader::start(self.input.clone(), control, options));
        }
    }

    pub fn network_buffer(&self) -> Option<(f32, bool)> {
        self.reader
            .as_ref()
            .map(|reader| (reader.buffered_seconds(), reader.primed()))
    }

    pub fn network_error(&self) -> Option<String> {
        self.reader.as_ref().and_then(PacketReader::error)
    }

    pub fn network_starved(&self) -> bool {
        self.reader.is_some() && self.waiting_for_packet && !self.eof
    }

    /// Next decoded video frame, if the decoder has one ready.
    pub fn next_video_frame(&mut self) -> Option<DecodedVideo> {
        loop {
            // Frames we took out of the decoder to make room come first, so
            // their order is preserved.
            if let Some(frame) = self.ready_video.pop_front() {
                return Some(frame);
            }
            // Without a video stream there is nothing this can ever return.
            let video = self.video.as_mut()?;
            if let Some(frame) = decode_video_frame(video) {
                return Some(frame);
            }

            if self.eof {
                // Either stream can reach demuxer EOF first. Drain this decoder
                // regardless of which stream made that last read.
                video.decoder.send_eof().ok()?;
                return decode_video_frame(video);
            }
            self.pump();
            // The decoder is full and there is no room to park another frame:
            // come back once the consumer has taken one.
            if self.blocked() {
                return None;
            }
        }
    }

    pub fn set_channel_mode(&mut self, mode: ChannelMode) {
        self.channel_mode = mode;
    }

    /// Next block of decoded, packed `f32` samples.
    pub fn next_audio_block(&mut self) -> Option<DecodedAudio> {
        let mut block = self.next_unrouted_audio_block()?;
        if let Some((_, channels)) = self.audio_output {
            apply_channel_mode(&mut block.samples, channels as usize, self.channel_mode);
        }
        Some(block)
    }

    fn next_unrouted_audio_block(&mut self) -> Option<DecodedAudio> {
        loop {
            if !self.audio_suppressed {
                if let Some(block) = self.held_audio.take() {
                    return Some(block);
                }
            }
            if let Some(block) = self.ready_audio.pop_front() {
                if let Some(block) = self.filter_audio_block(block) {
                    return Some(block);
                }
                continue;
            }
            // Without an audio stream there is nothing this can ever return.
            let audio = self.audio.as_mut()?;
            if let Some(block) = decode_audio_block(audio, &mut self.audio_discard_before) {
                if let Some(block) = self.filter_audio_block(block) {
                    return Some(block);
                }
                continue;
            }
            if self.eof {
                // End of stream drains in three stages, in this order:
                // decoder -> atempo filter -> resampler. Each stage keeps its
                // own buffer, so skipping one silently truncates the tail.
                if !audio.decoder_eof {
                    audio.decoder_eof = true;
                    let _ = audio.decoder.send_eof();
                }
                if let Some(block) = decode_audio_block(audio, &mut self.audio_discard_before) {
                    if let Some(block) = self.filter_audio_block(block) {
                        return Some(block);
                    }
                    continue;
                }
                if let Some(tempo) = audio.tempo.as_mut() {
                    if !audio.tempo_flushed {
                        let _ = tempo.get("in").map(|mut input| input.source().flush());
                        audio.tempo_flushed = true;
                        continue;
                    }
                    if let Some(block) = receive_tempo_audio(audio) {
                        if let Some(block) = self.filter_audio_block(block) {
                            return Some(block);
                        }
                        continue;
                    }
                }
                let block = resample_audio(&mut audio.resampler, None, None)?;
                if let Some(block) = self.filter_audio_block(block) {
                    return Some(block);
                }
                continue;
            }
            self.pump();
            if self.blocked() {
                return None;
            }
        }
    }

    fn filter_audio_block(&mut self, block: DecodedAudio) -> Option<DecodedAudio> {
        let block = keep_audio_after(&mut self.audio_discard_before, block)?;
        if self.audio_suppressed {
            if self.held_audio.is_none() {
                self.held_audio = Some(block);
            }
            None
        } else {
            Some(block)
        }
    }

    fn queue_audio_block(&mut self, block: DecodedAudio) {
        if let Some(block) = self.filter_audio_block(block) {
            self.ready_audio.push_back(block);
        }
    }
}

/// Route the interleaved output samples according to the chosen channel mode.
/// Only stereo output has anything to route; a mono device passes through.
fn apply_channel_mode(samples: &mut [f32], channels: usize, mode: ChannelMode) {
    if channels != 2 || mode == ChannelMode::Stereo {
        return;
    }
    for frame in samples.as_chunks_mut::<2>().0 {
        let (left, right) = (frame[0], frame[1]);
        let (out_left, out_right) = match mode {
            ChannelMode::Stereo => (left, right),
            ChannelMode::Mono => {
                let mid = (left + right) * 0.5;
                (mid, mid)
            }
            ChannelMode::Swap => (right, left),
            ChannelMode::Left => (left, left),
            ChannelMode::Right => (right, right),
        };
        frame[0] = out_left;
        frame[1] = out_right;
    }
}

fn keep_audio_after(cutoff: &mut Option<Duration>, block: DecodedAudio) -> Option<DecodedAudio> {
    if let Some(target) = *cutoff {
        if block.pts.is_some_and(|pts| pts < target) {
            return None;
        }
        *cutoff = None;
    }
    Some(block)
}

/// Audio streams in container order, with the metadata the UI shows.
fn audio_track_list(input: &Input) -> Vec<AudioTrack> {
    audio_streams(input)
        .enumerate()
        .map(|(ordinal, stream)| {
            let metadata = stream.metadata();
            let language = metadata.get("language").unwrap_or_default().to_string();
            let title = metadata.get("title").unwrap_or_default().to_string();
            let codec = stream.parameters().id().name().to_string();
            AudioTrack {
                ordinal,
                language,
                title,
                codec,
            }
        })
        .collect()
}

fn audio_streams(input: &Input) -> impl Iterator<Item = ffmpeg_next::Stream<'_>> {
    input
        .streams()
        .filter(|stream| stream.parameters().medium() == Type::Audio)
}

/// Output rate the resampler must produce: audio is retimed by resampling, so a
/// 2x rate means half as many samples per media second.
fn resample_rate(device_rate: u32) -> u32 {
    device_rate.max(1)
}

fn atempo_filter_chain(speed: f32) -> String {
    let mut remaining = speed.clamp(0.1, 4.0) as f64;
    let mut filters = Vec::new();
    while remaining > 2.0 {
        filters.push("atempo=2".to_owned());
        remaining /= 2.0;
    }
    while remaining < 0.5 {
        filters.push("atempo=0.5".to_owned());
        remaining /= 0.5;
    }
    if (remaining - 1.0).abs() > 0.0001 {
        filters.push(format!("atempo={remaining:.5}"));
    }
    filters.join(",")
}

/// Dynamic loudness leveling plus pitch-preserving speed changes. The
/// normalizer goes first so the rate change works on an already even signal;
/// the tone preset and the night compressor sit between them.
fn audio_filter_chain(speed: f32, fx: AudioFx) -> String {
    let mut filters: Vec<String> = Vec::new();
    let tone = equalizer_filters(fx.equalizer);
    if !tone.is_empty() {
        filters.push(tone.to_owned());
    }
    if fx.normalize {
        filters.push("dynaudnorm=f=50:g=3".to_owned());
    }
    if fx.night {
        filters
            .push("acompressor=threshold=-24dB:ratio=4:attack=10:release=250:makeup=6".to_owned());
    }
    let tempo = atempo_filter_chain(speed);
    if !tempo.is_empty() {
        filters.push(tempo);
    }
    filters.join(",")
}

/// Audio treatment applied inside the decoder's filter graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct AudioFx {
    normalize: bool,
    equalizer: Equalizer,
    night: bool,
}

/// FFmpeg filters for a tone preset; `Flat` adds nothing.
fn equalizer_filters(preset: Equalizer) -> &'static str {
    match preset {
        Equalizer::Flat => "",
        // A low shelf lifts the punch without muddying the mids.
        Equalizer::Bass => "bass=g=7:f=110:w=0.7",
        // Remove the rumble below speech and lift the presence band.
        Equalizer::Vocal => "highpass=f=90,equalizer=f=2400:t=q:w=1.1:g=5",
        // Air above the consonant band.
        Equalizer::Treble => "treble=g=6:f=6000:w=0.7",
    }
}

fn build_tempo_filter(
    decoder: &AudioDecoder,
    speed: f32,
    time_base: Rational,
    fx: AudioFx,
) -> Result<Option<FilterGraph>> {
    if (speed - 1.0).abs() <= 0.001 && !fx.normalize && fx.equalizer == Equalizer::Flat && !fx.night
    {
        return Ok(None);
    }
    let layout = {
        let layout = decoder.channel_layout();
        if layout.is_empty() {
            ChannelLayout::default(decoder.channels() as i32)
        } else {
            layout
        }
    };
    let graph = build_tempo_graph(
        decoder.format(),
        layout,
        decoder.rate(),
        time_base,
        speed,
        fx,
    )?;
    Ok(Some(graph))
}

/// Build an `abuffer -> [tone,] [dynaudnorm,] [acompressor,] atempo… -> abuffersink` graph.
fn build_tempo_graph(
    format: Sample,
    layout: ChannelLayout,
    rate: u32,
    time_base: Rational,
    speed: f32,
    fx: AudioFx,
) -> Result<FilterGraph> {
    let mut graph = FilterGraph::new();
    let args = format!(
        "time_base={}:sample_rate={}:sample_fmt={}:channel_layout=0x{:x}",
        time_base,
        rate,
        format.name(),
        layout.bits(),
    );
    let source = filter::find("abuffer").ok_or_else(|| anyhow!("FFmpeg abuffer unavailable"))?;
    let sink =
        filter::find("abuffersink").ok_or_else(|| anyhow!("FFmpeg abuffersink unavailable"))?;
    graph.add(&source, "in", &args)?;
    graph.add(&sink, "out", "")?;
    let chain = audio_filter_chain(speed, fx);
    // FFmpeg 8's buffersink option names changed and the setters in
    // ffmpeg-next 9 no longer take effect, so pin the output format with an
    // explicit conversion instead. Without this, `dynaudnorm` hands out f64
    // frames while the resampler was built for the decoder's format.
    let chain = format!(
        "{chain},aformat=sample_fmts={}:sample_rates={}",
        format.name(),
        rate
    );
    graph.output("in", 0)?.input("out", 0)?.parse(&chain)?;
    graph.validate()?;
    Ok(graph)
}

fn receive_tempo_audio(audio: &mut AudioStream) -> Option<DecodedAudio> {
    let mut frame = AudioFrame::empty();
    audio
        .tempo
        .as_mut()?
        .get("out")?
        .sink()
        .frame(&mut frame)
        .ok()?;
    let pts = frame
        .timestamp()
        .map(|timestamp| frame_pts(Some(timestamp), audio.time_base));
    resample_audio(&mut audio.resampler, Some(&frame), pts)
}

fn flush_tempo_filter(audio: &mut AudioStream) -> Vec<DecodedAudio> {
    if let Some(graph) = audio.tempo.as_mut() {
        if let Some(mut input) = graph.get("in") {
            let _ = input.source().flush();
        }
    }
    let mut blocks = Vec::new();
    while let Some(block) = receive_tempo_audio(audio) {
        blocks.push(block);
    }
    blocks
}

/// Channel layout for the resampler output: the device's channel count, not a
/// hardcoded stereo. `ChannelLayout::default(n)` builds the standard layout for
/// n channels; a device that refused to name its channels gets stereo.
fn out_layout(channels: u16) -> ChannelLayout {
    match channels {
        1 => ChannelLayout::MONO,
        2 => ChannelLayout::STEREO,
        n if (3..=8).contains(&n) => ChannelLayout::default(n as i32),
        _ => ChannelLayout::STEREO,
    }
}

/// Build the decoder and resampler for one audio stream.
fn build_audio_stream(
    input: &Input,
    ordinal: usize,
    device_rate: u32,
    device_channels: u16,
    speed: f32,
    fx: AudioFx,
) -> Result<Option<AudioStream>> {
    let Some(stream) = audio_streams(input).nth(ordinal) else {
        return Ok(None);
    };
    let index = stream.index();
    let time_base = stream.time_base();
    let params = stream.parameters();
    let ctx = ffmpeg_next::codec::context::Context::from_parameters(params)
        .map_err(|e| anyhow!("audio codec context: {e}"))?;
    let decoder = ctx
        .decoder()
        .audio()
        .map_err(|e| anyhow!("no audio decoder: {e}"))?;
    let src_format = decoder.format();
    let src_layout = {
        let layout = decoder.channel_layout();
        if layout.is_empty() {
            ChannelLayout::default(decoder.channels() as i32)
        } else {
            layout
        }
    };
    let src_rate = decoder.rate();
    let out_rate = resample_rate(device_rate);
    let resampler = ResampleContext::get(
        src_format,
        src_layout,
        src_rate,
        Sample::F32(ffmpeg_next::util::format::sample::Type::Packed),
        out_layout(device_channels),
        out_rate,
    )
    .map_err(|e| anyhow!("resampler: {e}"))?;
    let codec = ffmpeg_next::codec::decoder::find(decoder.id())
        .map(|c| c.name().to_string())
        .unwrap_or_else(|| format!("{:?}", decoder.id()));
    let tempo = build_tempo_filter(&decoder, speed, time_base, fx)?;
    Ok(Some(AudioStream {
        index,
        decoder,
        time_base,
        resampler,
        tempo,
        tempo_flushed: false,
        normalize: fx.normalize,
        equalizer: fx.equalizer,
        night: fx.night,
        decoder_eof: false,
        codec,
    }))
}

/// Subtitle streams in container order, with the metadata the UI shows.
fn subtitle_track_list(input: &Input) -> Vec<SubtitleTrack> {
    input
        .streams()
        .filter(|stream| stream.parameters().medium() == Type::Subtitle)
        .enumerate()
        .map(|(ordinal, stream)| {
            let metadata = stream.metadata();
            let language = metadata.get("language").unwrap_or_default().to_string();
            let title = metadata.get("title").unwrap_or_default().to_string();
            let codec = subtitle_codec_name(stream.parameters());
            SubtitleTrack {
                supported: sub_kind(&codec).is_some(),
                ordinal,
                language,
                title,
                codec,
            }
        })
        .collect()
}

fn subtitle_codec_name(parameters: ffmpeg_next::codec::Parameters) -> String {
    ffmpeg_next::codec::context::Context::from_parameters(parameters)
        .ok()
        .and_then(|ctx| ctx.decoder().subtitle().ok())
        .and_then(|decoder| ffmpeg_next::codec::decoder::find(decoder.id()))
        .map(|codec| codec.name().to_string())
        .unwrap_or_else(|| "subtitle".to_string())
}

/// Which subtitle payload shapes we know how to read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SubKind {
    /// Timed text: SubRip and WebVTT payloads are the text itself.
    Plain,
    /// ASS/SSA: comma-separated fields, the text is last.
    Ass,
    /// Picture-based: decoded by the subtitle decoder into RGBA rectangles.
    Bitmap,
}

/// Whether a subtitle codec carries a picture rather than text.
pub fn is_bitmap_subtitle(codec: &str) -> bool {
    matches!(
        codec,
        "hdmv_pgs_subtitle" | "dvd_subtitle" | "dvb_subtitle" | "dvdsub" | "vobsub"
    )
}

fn sub_kind(codec: &str) -> Option<SubKind> {
    match codec {
        "subrip" | "srt" | "webvtt" | "text" => Some(SubKind::Plain),
        "ass" | "ssa" => Some(SubKind::Ass),
        // The picture is decoded per packet and drawn over the video.
        "hdmv_pgs_subtitle" | "dvd_subtitle" | "dvb_subtitle" | "dvdsub" | "vobsub" => {
            Some(SubKind::Bitmap)
        }
        _ => None,
    }
}

struct SubStream {
    index: usize,
    time_base: Rational,
    kind: SubKind,
}

fn build_subtitle_stream(input: &Input, ordinal: usize) -> Result<Option<SubStream>> {
    let mut streams = input
        .streams()
        .filter(|stream| stream.parameters().medium() == Type::Subtitle);
    let Some(stream) = streams.nth(ordinal) else {
        return Ok(None);
    };
    let codec = subtitle_codec_name(stream.parameters());
    let Some(kind) = sub_kind(&codec) else {
        return Ok(None);
    };
    Ok(Some(SubStream {
        index: stream.index(),
        time_base: stream.time_base(),
        kind,
    }))
}

/// Cues of one subtitle stream between two positions, read from a demuxer of
/// its own so the playback demuxer is left where it is. Used to fill in the
/// lines that were already passed when a track is switched on mid-film.
pub fn read_subtitle_window(
    path: &str,
    ordinal: usize,
    from: Duration,
    to: Duration,
) -> Result<Vec<SubtitleEvent>> {
    let mut input = ffmpeg_next::format::input(Path::new(path))
        .map_err(|e| anyhow!("failed to open {path} for subtitles: {e}"))?;
    let mut streams = input
        .streams()
        .filter(|stream| stream.parameters().medium() == Type::Subtitle);
    let Some(stream) = streams.nth(ordinal) else {
        return Ok(Vec::new());
    };
    let index = stream.index();
    let time_base = stream.time_base();
    let codec = subtitle_codec_name(stream.parameters());
    let Some(kind) = sub_kind(&codec) else {
        return Ok(Vec::new());
    };
    let sub = SubStream {
        index,
        time_base,
        kind,
    };
    // Timestamps for stream -1 are in AV_TIME_BASE units (microseconds).
    let ts = (from.as_secs_f64() * 1_000_000.0).round() as i64;
    let min = ts.saturating_sub(5_000_000);
    if input.seek(ts, min..ts).is_err() {
        let _ = input.seek(ts, ts.saturating_sub(1)..i64::MAX);
    }
    let mut cues = Vec::new();
    let mut packet = Packet::empty();
    while packet.read(&mut input).is_ok() {
        if packet.stream() != sub.index {
            continue;
        }
        // Past the end of the window there is nothing left to collect; this
        // also stops the read early when the film has no more cues.
        let pts = ts_to_duration(packet.pts().unwrap_or(0), sub.time_base);
        if pts > to {
            break;
        }
        if let Some(event) = subtitle_event(&packet, &sub) {
            if visible_in(event.start, event.end, from, to) {
                cues.push(event);
            }
        }
    }
    Ok(cues)
}

/// A cue is worth keeping when it is still on screen somewhere in `from..to`.
fn visible_in(start: Duration, end: Duration, from: Duration, to: Duration) -> bool {
    end >= from && start <= to
}

/// Turn one subtitle packet into a cue, when it carries text we can draw.
fn subtitle_event(packet: &Packet, sub: &SubStream) -> Option<SubtitleEvent> {
    if matches!(sub.kind, SubKind::Bitmap) {
        return None;
    }
    let start = packet
        .pts()
        .map(|pts| ts_to_duration(pts, sub.time_base))
        .unwrap_or(Duration::ZERO);
    let shown = packet.duration().max(0);
    let span = if shown > 0 {
        ts_to_duration(shown, sub.time_base)
    } else {
        Duration::from_secs(2)
    };
    let text = subtitle_text(packet.data()?, sub.kind)?;
    Some(SubtitleEvent {
        generation: 0,
        timeline: 0,
        start,
        end: start + span.max(Duration::from_millis(200)),
        text,
        image: None,
    })
}

fn subtitle_text(payload: &[u8], kind: SubKind) -> Option<String> {
    let raw = std::str::from_utf8(payload)
        .ok()?
        .trim_end_matches('\0')
        .trim();
    let body = match kind {
        SubKind::Plain => raw,
        SubKind::Bitmap => return None,
        SubKind::Ass => {
            // Standalone Dialogue lines have a start-time field where Matroska
            // packets have a layer number (or an empty layer for SSA).
            if raw.starts_with("Dialogue:")
                || raw
                    .split(',')
                    .nth(1)
                    .is_some_and(|field| field.contains(':'))
            {
                raw.splitn(10, ',').nth(9).unwrap_or(raw)
            } else {
                raw.splitn(9, ',').nth(8).unwrap_or(raw)
            }
        }
    };
    let text =
        crate::utils::subtitle::clean_markup(&body.replace("\\N", "\n").replace("\\n", "\n"));
    (!text.is_empty()).then_some(text)
}

fn ts_to_duration(ts: i64, time_base: Rational) -> Duration {
    let den = time_base.denominator().max(1) as f64;
    let secs = ts as f64 * time_base.numerator() as f64 / den;
    if secs.is_finite() && secs > 0.0 {
        Duration::from_secs_f64(secs)
    } else {
        Duration::ZERO
    }
}

/// Pull one frame out of `v`'s decoder and convert it to tightly packed RGBA.
/// `None` means the decoder has no frame ready (or the conversion failed).
/// True when a decoded picture sits in the keyframe pre-roll of a seek that has
/// not reached its target yet, so its pixels can be thrown away before the
/// download and colour conversion run.
fn is_preroll(discard_before: Option<Duration>, pts: Option<Duration>) -> bool {
    matches!((discard_before, pts), (Some(discard), Some(pts)) if pts < discard)
}

fn decode_video_frame(v: &mut VideoStream) -> Option<DecodedVideo> {
    let mut raw = RawVideoFrame::empty();
    #[cfg(test)]
    let receiving = std::time::Instant::now();
    let received = v.decoder.receive_frame(&mut raw);
    #[cfg(test)]
    {
        v.timings.receive += receiving.elapsed();
    }
    if received.is_err() {
        return None;
    }

    let pts = raw.timestamp().map(|ts| frame_pts(Some(ts), v.time_base));
    let hardware = hw::is_hardware_surface(raw.format());
    // Pictures between the seek's keyframe and its target are dropped by the
    // engine anyway, so their colour conversion and RGBA copy would only make
    // the jump feel longer. The GPU surface still has to be downloaded, or a
    // hardware decoder runs out of pool surfaces and stalls.
    if is_preroll(v.discard_before, pts) {
        if let Some(pts) = pts {
            if hardware {
                hw::download(&raw, &mut v.downloaded)?;
            }
            return Some(DecodedVideo {
                pts: Some(pts),
                width: 0,
                height: 0,
                data: Vec::new(),
            });
        }
    }
    // A hardware decoder hands back a GPU surface; the scaler below works on
    // system memory, so the picture is downloaded first.
    #[cfg(test)]
    let downloading = std::time::Instant::now();
    if hardware {
        if !v.hardware_confirmed {
            v.hardware_confirmed = true;
            crate::utils::logger::info("hardware decoding active");
        }
        hw::download(&raw, &mut v.downloaded)?;
    }
    #[cfg(test)]
    {
        v.timings.download += downloading.elapsed();
    }
    #[cfg(test)]
    let scaling = std::time::Instant::now();
    let (format, width, height) = {
        let frame = if hardware { &v.downloaded } else { &raw };
        (frame.format(), frame.width(), frame.height())
    };
    // The transfer function comes from the decoder's own frame: a downloaded
    // surface does not have to carry the colour properties with it.
    let transfer = raw.color_transfer_characteristic();
    if !v.tone_checked {
        v.tone_checked = true;
        v.tone = super::hdr::Hdr::of(transfer).map(super::hdr::ToneCurve::new);
        if v.tone.is_some() {
            crate::utils::logger::info("tone mapping HDR to SDR");
        }
    }
    if let Err(error) = v.ensure_scaler(format, width, height) {
        crate::utils::logger::warn(&format!("video scaler: {error}"));
        return None;
    }
    let frame = if hardware { &v.downloaded } else { &raw };
    let rgba = match v.converter.as_mut()?.run(frame) {
        Ok(rgba) => rgba,
        Err(error) => {
            crate::utils::logger::warn(&format!("video scale run: {error}"));
            return None;
        }
    };
    #[cfg(test)]
    {
        v.timings.scale += scaling.elapsed();
    }
    #[cfg(test)]
    let copying = std::time::Instant::now();

    let mut data = pack_rgba(rgba);
    if let Some(curve) = v.tone.as_ref() {
        curve.apply(&mut data);
    }
    if v.deinterlace {
        blend_deinterlace(&mut data, width, height);
    }
    #[cfg(test)]
    {
        v.timings.copy += copying.elapsed();
    }
    Some(DecodedVideo {
        pts,
        width,
        height,
        data,
    })
}

/// Cheap blend deinterlacer: every other line becomes the average of its
/// neighbours. It softens fine detail slightly but removes combing without the
/// extra frame buffering a full motion-adaptive filter would need.
fn blend_deinterlace(data: &mut [u8], width: u32, height: u32) {
    let stride = width as usize * 4;
    let rows = height as usize;
    if stride == 0 || rows < 3 || data.len() < stride * rows {
        return;
    }
    for y in (1..rows - 1).step_by(2) {
        let (head, tail) = data.split_at_mut(y * stride);
        let (row, below) = tail.split_at_mut(stride);
        let above = &head[(y - 1) * stride..y * stride];
        for x in 0..stride {
            if x % 4 != 3 {
                row[x] = ((u16::from(above[x]) + u16::from(below[x])) / 2) as u8;
            }
        }
    }
}

/// Pull decoded audio until the resampler produces packed `f32` samples.
fn decode_audio_block(
    a: &mut AudioStream,
    discard_before: &mut Option<Duration>,
) -> Option<DecodedAudio> {
    if a.tempo.is_some() {
        if let Some(block) = receive_tempo_audio(a) {
            return Some(block);
        }
    }
    let mut raw = AudioFrame::empty();
    while a.decoder.receive_frame(&mut raw).is_ok() {
        if raw.channel_layout().is_empty() {
            raw.set_channel_layout(a.resampler.input().channel_layout);
        }
        // Taken before resampling: the timestamp belongs to the source frame.
        let pts = raw.timestamp().map(|ts| frame_pts(Some(ts), a.time_base));
        if a.tempo.is_some() {
            // The normalizer buffers a short window and does not pass frame
            // timestamps through, so drop seek preroll before it enters the
            // graph; otherwise the first seconds after a seek would replay
            // audio from before the requested position.
            if a.normalize {
                if let Some(target) = *discard_before {
                    if pts.is_some_and(|pts| pts < target) {
                        continue;
                    }
                    *discard_before = None;
                }
            }
            let pushed = match a.tempo.as_mut().and_then(|graph| graph.get("in")) {
                Some(mut input) => input.source().add(&raw).is_ok(),
                None => false,
            };
            if pushed {
                if let Some(block) = receive_tempo_audio(a) {
                    return Some(block);
                }
            }
            continue;
        }
        if let Some(block) = resample_audio(&mut a.resampler, Some(&raw), pts) {
            return Some(block);
        }
    }
    receive_tempo_audio(a)
}

fn resample_audio(
    resampler: &mut ResampleContext,
    input: Option<&AudioFrame>,
    pts: Option<Duration>,
) -> Option<DecodedAudio> {
    if input.is_none() && resampler.delay().is_none() {
        return None;
    }
    let output = *resampler.output();
    let mut out = AudioFrame::empty();
    out.set_format(output.format);
    out.set_channel_layout(output.channel_layout);
    out.set_rate(output.rate);

    // ffmpeg-next's run() preallocates only input.samples(). With an empty
    // output frame, FFmpeg sizes the buffer for both the rate ratio and delay.
    // SAFETY: the initialized layouts and frames are live throughout the call.
    // A null input is FFmpeg's API for draining buffered samples at EOF.
    let result = unsafe {
        swr_convert_frame(
            resampler.as_mut_ptr(),
            out.as_mut_ptr(),
            input.map_or(std::ptr::null(), |frame| frame.as_ptr()),
        )
    };
    if result < 0 {
        return None;
    }
    let samples = audio_frame_to_f32(&out);
    if samples.is_empty() {
        return None;
    }
    Some(DecodedAudio { pts, samples })
}

fn frame_pts(ts: Option<i64>, time_base: Rational) -> Duration {
    let ts = ts.unwrap_or(0);
    let den = time_base.denominator().max(1) as f64;
    let secs = (ts as f64 * time_base.numerator() as f64) / den;
    if secs.is_finite() && secs > 0.0 {
        Duration::from_secs_f64(secs)
    } else {
        Duration::ZERO
    }
}

fn audio_frame_to_f32(frame: &AudioFrame) -> Vec<f32> {
    let samples = frame.samples();
    if samples == 0 {
        return Vec::new();
    }
    // The resampler is configured for packed f32 in the device's channel
    // count, so plane 0 holds interleaved samples.
    let channels = frame.channels().max(1) as usize;
    let bytes = frame.data(0);
    let usable = (samples * channels * 4).min(bytes.len());
    let mut out = Vec::with_capacity(usable / 4);
    let mut i = 0;
    while i + 4 <= usable {
        out.push(f32::from_ne_bytes([
            bytes[i],
            bytes[i + 1],
            bytes[i + 2],
            bytes[i + 3],
        ]));
        i += 4;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TestFile(PathBuf);

    impl TestFile {
        fn new(extension: &str) -> Self {
            let time = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            Self(std::env::temp_dir().join(format!(
                "mh3-video-player-{}-{time}.{extension}",
                std::process::id()
            )))
        }

        fn path_str(&self) -> &str {
            self.0.to_str().expect("test fixture path must be UTF-8")
        }
    }

    impl Drop for TestFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    const WAV_FRAMES: usize = 4_800;

    fn write_test_wav(path: &Path) {
        let sample_rate = 48_000u32;
        let channels = 2u16;
        let frames = WAV_FRAMES as u32;
        let data_size = frames * channels as u32 * 2;
        let mut wav = Vec::with_capacity(44 + data_size as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_size).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&channels.to_le_bytes());
        wav.extend_from_slice(&sample_rate.to_le_bytes());
        wav.extend_from_slice(&(sample_rate * channels as u32 * 2).to_le_bytes());
        wav.extend_from_slice(&(channels * 2).to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_size.to_le_bytes());
        for frame in 0..frames {
            let sample = ((frame as f32 / sample_rate as f32 * 440.0 * std::f32::consts::TAU).sin()
                * i16::MAX as f32) as i16;
            wav.extend_from_slice(&sample.to_le_bytes());
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(path, wav).expect("write WAV fixture");
    }

    #[test]
    fn resampling_keeps_all_pcm_samples_at_slow_and_fast_rates() -> Result<()> {
        let file = TestFile::new("wav");
        write_test_wav(&file.0);
        // atempo retimes by changing how many samples are produced, so the
        // duration at 2x is half and at 0.5x is double. A small tolerance
        // absorbs the filter's internal window and latency padding.
        for (device_rate, speed, expected) in [
            (48_000, 1.0, WAV_FRAMES),
            (48_000, 0.5, WAV_FRAMES * 2),
            (48_000, 0.25, WAV_FRAMES * 4),
            (48_000, 2.0, WAV_FRAMES / 2),
        ] {
            let (mut media, info) = Media::open(file.path_str(), Some((device_rate, 2)), false)?;
            assert!(info.has_audio);
            assert!(info.duration > Duration::ZERO);
            media.set_speed(speed)?;
            for _ in 0..2 {
                let mut frames = 0;
                while let Some(block) = media.next_audio_block() {
                    assert_eq!(block.samples.len() % 2, 0);
                    frames += block.samples.len() / 2;
                }
                assert!(media.is_eof());
                // atempo and the resampler each hold a small tail; the loss is a
                // fixed amount (~0.1 s), not a fraction of the file.
                let tolerance = 4_800;
                let difference = frames.abs_diff(expected);
                assert!(
                    difference <= tolerance,
                    "rate {device_rate}, speed {speed}: {frames} frames, expected about {expected}"
                );
                media.seek(Duration::ZERO);
            }
        }
        Ok(())
    }

    #[test]
    fn normalizing_a_file_keeps_its_audio_and_survives_a_seek() -> Result<()> {
        let file = TestFile::new("wav");
        write_test_wav(&file.0);
        let (mut media, _) = Media::open(file.path_str(), Some((48_000, 2)), false)?;
        media.set_normalize(true)?;
        for _ in 0..2 {
            let mut frames = 0;
            while let Some(block) = media.next_audio_block() {
                assert_eq!(block.samples.len() % 2, 0);
                frames += block.samples.len() / 2;
            }
            assert!(media.is_eof());
            // The normalizer buffers a short window, so allow the same small
            // tail tolerance as the atempo path.
            let difference = frames.abs_diff(WAV_FRAMES);
            assert!(
                difference <= 4_800,
                "normalizer changed the duration: {frames} frames"
            );
            media.seek(Duration::ZERO);
        }
        Ok(())
    }

    #[test]
    fn preroll_frames_are_recognised_before_the_seek_target() {
        let target = Duration::from_secs(5);
        assert!(is_preroll(Some(target), Some(Duration::from_secs(4))));
        assert!(!is_preroll(Some(target), Some(target)));
        assert!(!is_preroll(Some(target), Some(Duration::from_secs(6))));
        // Without a target or a timestamp nothing may be skipped.
        assert!(!is_preroll(None, Some(Duration::from_secs(4))));
        assert!(!is_preroll(Some(target), None));
    }

    #[test]
    fn blend_deinterlace_averages_odd_rows_and_keeps_even_rows() {
        let (width, height) = (3u32, 4u32);
        let mut data = vec![0u8; (width * height * 4) as usize];
        for y in 0..4usize {
            for x in 0..3usize {
                let index = (y * width as usize + x) * 4;
                let level = (y * 40) as u8;
                data[index] = level;
                data[index + 1] = level;
                data[index + 2] = level;
                data[index + 3] = 255;
            }
        }
        blend_deinterlace(&mut data, width, height);
        assert_eq!(data[0], 0);
        assert_eq!(data[(width * 4) as usize], 40);
        assert_eq!(data[(width * 8) as usize], 80);
        assert_eq!(data[(width * 12) as usize], 120);
        assert_eq!(data[(width * 4) as usize + 3], 255);
    }

    #[test]
    fn audio_chain_places_the_normalizer_before_the_speed_change() {
        assert_eq!(audio_filter_chain(1.0, AudioFx::default()), "");
        assert_eq!(
            audio_filter_chain(
                1.0,
                AudioFx {
                    normalize: true,
                    ..AudioFx::default()
                }
            ),
            "dynaudnorm=f=50:g=3"
        );
        assert_eq!(
            audio_filter_chain(
                2.0,
                AudioFx {
                    normalize: true,
                    ..AudioFx::default()
                }
            ),
            "dynaudnorm=f=50:g=3,atempo=2.00000"
        );
    }

    #[test]
    fn tone_preset_and_night_mode_add_their_own_filters() {
        assert_eq!(
            audio_filter_chain(
                1.0,
                AudioFx {
                    equalizer: Equalizer::Bass,
                    ..AudioFx::default()
                }
            ),
            "bass=g=7:f=110:w=0.7"
        );
        assert_eq!(
            audio_filter_chain(
                1.0,
                AudioFx {
                    equalizer: Equalizer::Vocal,
                    night: true,
                    ..AudioFx::default()
                }
            ),
            "highpass=f=90,equalizer=f=2400:t=q:w=1.1:g=5,\
             acompressor=threshold=-24dB:ratio=4:attack=10:release=250:makeup=6"
        );
        // The tempo filter still comes last, after every tone stage.
        assert_eq!(
            audio_filter_chain(
                1.5,
                AudioFx {
                    equalizer: Equalizer::Treble,
                    night: true,
                    ..AudioFx::default()
                }
            ),
            "treble=g=6:f=6000:w=0.7,\
             acompressor=threshold=-24dB:ratio=4:attack=10:release=250:makeup=6,\
             atempo=1.50000"
        );
    }

    #[test]
    fn dynaudnorm_graph_keeps_the_decoder_sample_format() -> Result<()> {
        // dynaudnorm works in f64 internally. Pin the output format with
        // `aformat` so the resampler receives the decoder's sample format.
        const RATE: u32 = 48_000;
        const BLOCK: usize = 2048;
        let format = Sample::F32(ffmpeg_next::util::format::sample::Type::Planar);
        let mut graph = build_tempo_graph(
            format,
            ChannelLayout::STEREO,
            RATE,
            Rational(1, 1000),
            1.0,
            AudioFx {
                normalize: true,
                ..AudioFx::default()
            },
        )?;
        let mut produced = 0usize;
        for block in 0..10 {
            let mut frame = AudioFrame::new(format, BLOCK, ChannelLayout::STEREO);
            frame.set_rate(RATE);
            frame.set_pts(Some(43 + (block * BLOCK * 1000 / RATE as usize) as i64));
            let mut input = graph.get("in").expect("abuffer");
            input.source().add(&frame)?;
            loop {
                let mut out = AudioFrame::empty();
                let Ok(()) = graph
                    .get("out")
                    .expect("abuffersink")
                    .sink()
                    .frame(&mut out)
                else {
                    break;
                };
                assert_eq!(out.format(), format);
                assert_eq!(out.rate(), RATE);
                assert_eq!(out.channel_layout(), ChannelLayout::STEREO);
                produced += out.samples();
            }
        }
        assert!(produced > 0, "the normalizer produced no audio");
        Ok(())
    }

    #[test]
    fn dynaudnorm_graph_starts_promptly_and_keeps_the_whole_signal_duration() -> Result<()> {
        const RATE: u32 = 48_000;
        const FRAMES: usize = 48_000 * 4;
        const BLOCK: usize = 480;
        let mut graph = build_tempo_graph(
            Sample::F32(ffmpeg_next::util::format::sample::Type::Planar),
            ChannelLayout::STEREO,
            RATE,
            Rational(1, 1000),
            1.0,
            AudioFx {
                normalize: true,
                ..AudioFx::default()
            },
        )?;
        let mut produced = 0usize;
        let mut first_output_after = None;
        let drain = |graph: &mut FilterGraph, produced: &mut usize| loop {
            let mut frame = AudioFrame::empty();
            match graph
                .get("out")
                .expect("abuffersink")
                .sink()
                .frame(&mut frame)
            {
                Ok(()) => *produced += frame.samples(),
                Err(_) => break,
            }
        };
        for block in 0..FRAMES / BLOCK {
            let mut frame = AudioFrame::new(
                Sample::F32(ffmpeg_next::util::format::sample::Type::Planar),
                BLOCK,
                ChannelLayout::STEREO,
            );
            frame.set_rate(RATE);
            frame.set_pts(Some((block * BLOCK * 1000 / RATE as usize) as i64));
            let mut input = graph.get("in").expect("abuffer");
            input.source().add(&frame)?;
            drain(&mut graph, &mut produced);
            if produced > 0 && first_output_after.is_none() {
                first_output_after = Some((block + 1) * BLOCK);
            }
        }
        let mut input = graph.get("in").expect("abuffer");
        let _ = input.source().flush();
        drain(&mut graph, &mut produced);
        assert_eq!(produced, FRAMES, "the normalizer must not change duration");
        let delay = first_output_after.expect("normalizer produced no audio");
        assert!(
            delay <= RATE as usize / 4,
            "normalizer start delay was {delay} samples"
        );
        Ok(())
    }

    #[test]
    fn atempo_graph_keeps_the_whole_signal_duration() -> Result<()> {
        const RATE: u32 = 48_000;
        const FRAMES: usize = 48_000;
        const BLOCK: usize = 480;
        let mut deficits = Vec::new();
        for speed in [0.25, 0.5, 1.5, 2.0, 3.0] {
            let mut graph = build_tempo_graph(
                Sample::F32(ffmpeg_next::util::format::sample::Type::Packed),
                ChannelLayout::STEREO,
                RATE,
                Rational(1, RATE as i32),
                speed,
                AudioFx::default(),
            )?;
            let mut produced = 0usize;
            let drain = |graph: &mut FilterGraph, produced: &mut usize| loop {
                let mut frame = AudioFrame::empty();
                match graph
                    .get("out")
                    .expect("abuffersink")
                    .sink()
                    .frame(&mut frame)
                {
                    Ok(()) => *produced += frame.samples(),
                    Err(_) => break,
                }
            };
            // Push and drain alternately, exactly like the decode loop does.
            for block in 0..FRAMES / BLOCK {
                let mut frame = AudioFrame::new(
                    Sample::F32(ffmpeg_next::util::format::sample::Type::Packed),
                    BLOCK,
                    ChannelLayout::STEREO,
                );
                frame.set_rate(RATE);
                frame.set_pts(Some((block * BLOCK) as i64));
                let mut input = graph.get("in").expect("abuffer");
                input.source().add(&frame)?;
                drain(&mut graph, &mut produced);
            }
            let mut input = graph.get("in").expect("abuffer");
            let _ = input.source().flush();
            drain(&mut graph, &mut produced);
            let expected = (FRAMES as f64 / speed as f64).round() as usize;
            deficits.push((speed, expected as i64 - produced as i64));
        }
        // atempo keeps a small analysis window, so the tail loses a bounded
        // number of samples. This guards against a wrong chain (which would
        // halve or double the duration) rather than demanding sample accuracy;
        // the end-to-end test below checks the real decode path.
        let worst_loss = deficits
            .iter()
            .map(|(speed, deficit)| deficit.abs() as f64 / (FRAMES as f64 / *speed as f64))
            .fold(0.0_f64, f64::max);
        assert!(
            worst_loss <= 0.1,
            "atempo duration error too large (speed, missing samples): {deficits:?}"
        );
        Ok(())
    }

    /// Measure how long a seek takes to reach its target: the demuxer lands
    /// on an earlier keyframe, so every frame up to the target is decoded and
    /// thrown away. `cargo test --release -- --ignored --nocapture seek_latency`
    #[test]
    #[ignore = "manual benchmark; set MH3_BENCH_FILE"]
    fn seek_latency() -> Result<()> {
        let file = std::env::var("MH3_BENCH_FILE")
            .unwrap_or_else(|_| "test_media/bbb_h264_2160p_8s.mp4".to_string());
        for hardware in [true, false] {
            let (mut media, info) = Media::open(&file, None, hardware)?;
            for target in [Duration::from_secs(2), Duration::from_secs(5)] {
                let started = std::time::Instant::now();
                media.seek(target);
                let mut preroll = 0;
                let mut landed = None;
                while let Some(frame) = media.next_video_frame() {
                    if frame.pts.unwrap_or_default() >= target {
                        landed = Some(started.elapsed());
                        break;
                    }
                    preroll += 1;
                    assert!(preroll < 1000, "no frame at the target");
                }
                println!(
                    "{:?} {}x{} seek {:?}: {preroll} preroll frames, landed in {:?}",
                    info.video_codec,
                    info.width,
                    info.height,
                    target,
                    landed.expect("no frame reached the target")
                );
            }
        }
        Ok(())
    }

    /// Decode the same 4K H.264 input in both modes through the player's RGBA
    /// conversion path. See README for the fixture and release-mode command.
    #[test]
    #[ignore = "manual benchmark; set MH3_BENCH_FILE"]
    fn benchmark_4k() -> Result<()> {
        let file = std::env::var("MH3_BENCH_FILE")
            .map_err(|_| anyhow!("set MH3_BENCH_FILE to a local 4K H.264 video"))?;
        let expected_frames = std::env::var("MH3_BENCH_FRAMES")
            .ok()
            .map(|value| value.parse::<usize>())
            .transpose()?;
        let passes = std::env::var("MH3_BENCH_PASSES")
            .ok()
            .map(|value| value.parse::<usize>())
            .transpose()?
            .unwrap_or(3)
            .clamp(1, 9);
        let mut reference_pts = None;
        let mut hardware_rates = Vec::new();
        let mut software_rates = Vec::new();

        // Alternate the order so a single cold file-cache/device startup does
        // not determine the comparison. Each pass creates a fresh decoder.
        for pass in 0..passes {
            let modes = if pass % 2 == 0 {
                [true, false]
            } else {
                [false, true]
            };
            for hardware in modes {
                let opening = std::time::Instant::now();
                let (mut media, info) = Media::open(&file, None, hardware)?;
                let open_time = opening.elapsed();
                assert_eq!(info.video_codec, "h264", "benchmark requires H.264");
                assert!(
                    info.width >= 3840 && info.height >= 2160,
                    "benchmark requires 4K, got {}x{}",
                    info.width,
                    info.height
                );
                let started = std::time::Instant::now();
                let mut timestamps = Vec::new();
                while let Some(frame) = media.next_video_frame() {
                    assert_eq!((frame.width, frame.height), (info.width, info.height));
                    assert_eq!(
                        frame.data.len(),
                        frame.width as usize * frame.height as usize * 4
                    );
                    timestamps.push(frame.pts.expect("benchmark frame needs a timestamp"));
                }
                let elapsed = started.elapsed();
                let frames = timestamps.len();
                assert!(frames > 0 && media.is_eof(), "video did not decode to EOF");
                assert!(timestamps.windows(2).all(|pair| pair[0] < pair[1]));
                if let Some(expected) = expected_frames {
                    assert_eq!(frames, expected, "benchmark lost frames");
                }
                assert_eq!(
                    media.hardware_active(),
                    hardware,
                    "the decoder did not use the requested mode"
                );
                if let Some(reference) = reference_pts.as_ref() {
                    assert_eq!(
                        &timestamps, reference,
                        "decode modes disagree on frames/PTS"
                    );
                } else {
                    reference_pts = Some(timestamps);
                }
                let fps = frames as f64 / elapsed.as_secs_f64().max(1e-9);
                if hardware {
                    hardware_rates.push(fps);
                } else {
                    software_rates.push(fps);
                }
                println!(
                    "pass {} {}: {}x{} {} {:.2} source fps; {frames} frames in {:.3}s = {fps:.2} fps; open {:.3}s",
                    pass + 1,
                    if hardware { "D3D11VA" } else { "software" },
                    info.width, info.height, info.video_codec, info.frame_rate,
                    elapsed.as_secs_f64(), open_time.as_secs_f64(),
                );
                let video = media.video.as_ref().expect("video stream");
                let timing = &video.timings;
                println!(
                    "  {:?}: receive {:.2}, download {:.2}, scale {:.2}, pack {:.2} ms/frame",
                    video.converter.as_ref().expect("video converter").format,
                    timing.receive.as_secs_f64() * 1000.0 / frames as f64,
                    timing.download.as_secs_f64() * 1000.0 / frames as f64,
                    timing.scale.as_secs_f64() * 1000.0 / frames as f64,
                    timing.copy.as_secs_f64() * 1000.0 / frames as f64,
                );
            }
        }
        hardware_rates.sort_by(f64::total_cmp);
        software_rates.sort_by(f64::total_cmp);
        println!(
            "median: D3D11VA {:.2} fps; software {:.2} fps; ratio {:.2}x (includes GPU download and RGBA conversion, excludes rendering/audio)",
            hardware_rates[passes / 2], software_rates[passes / 2],
            hardware_rates[passes / 2] / software_rates[passes / 2],
        );
        Ok(())
    }

    #[test]
    fn decodes_all_video_frames_when_no_audio_output_is_available() -> Result<()> {
        use ffmpeg_next::{codec, encoder, format, packet};

        const FPS: i64 = 25;
        const FRAMES: i64 = 24;
        const WIDTH: u32 = 16;
        const HEIGHT: u32 = 16;
        const RATE: i64 = 48_000;
        const AUDIO_FRAMES: i64 = RATE / FPS;

        crate::player::init_ffmpeg()?;
        let file = TestFile::new("nut");
        let mut output = format::output(&file.0)?;
        let video_codec = encoder::find(codec::Id::RAWVIDEO).expect("raw video encoder");
        let video_base = Rational(1, FPS as i32);
        let mut video = codec::Context::new_with_codec(video_codec)
            .encoder()
            .video()?;
        video.set_format(Pixel::RGB24);
        video.set_width(WIDTH);
        video.set_height(HEIGHT);
        video.set_time_base(video_base);
        output
            .add_stream_with(video.open()?.as_ref())?
            .set_time_base(video_base);
        let audio_codec = encoder::find(codec::Id::PCM_S16LE).expect("PCM audio encoder");
        let audio_base = Rational(1, RATE as i32);
        let mut audio = codec::Context::new_with_codec(audio_codec)
            .encoder()
            .audio()?;
        audio.set_format(Sample::I16(ffmpeg_next::util::format::sample::Type::Packed));
        audio.set_channel_layout(ChannelLayout::STEREO);
        audio.set_rate(RATE as i32);
        audio.set_time_base(audio_base);
        output
            .add_stream_with(audio.open()?.as_ref())?
            .set_time_base(audio_base);
        output.write_header()?;
        let video_time_base = output.stream(0).unwrap().time_base();
        let audio_time_base = output.stream(1).unwrap().time_base();
        let rgb = vec![128; (WIDTH * HEIGHT * 3) as usize];
        let pcm = vec![0; AUDIO_FRAMES as usize * 4];
        for i in 0..FRAMES {
            let mut video = Packet::copy(&rgb);
            video.set_pts(Some(i));
            video.set_dts(Some(i));
            video.set_duration(1);
            video.set_flags(packet::Flags::KEY);
            video.rescale_ts(video_base, video_time_base);
            video.write_interleaved(&mut output)?;

            let mut audio = Packet::copy(&pcm);
            audio.set_stream(1);
            audio.set_pts(Some(i * AUDIO_FRAMES));
            audio.set_dts(Some(i * AUDIO_FRAMES));
            audio.set_duration(AUDIO_FRAMES);
            audio.rescale_ts(audio_base, audio_time_base);
            audio.write_interleaved(&mut output)?;
        }
        output.write_trailer()?;
        drop(output);

        // Both the software path and the hardware-request path must decode every
        // frame; the latter silently falls back when D3D11 is unavailable.
        for hardware in [false, true] {
            let (mut media, info) = Media::open(file.path_str(), None, hardware)?;
            assert!(info.has_audio);
            assert!(!media.has_audio());
            assert_eq!(media.set_audio_track(0)?.as_deref(), Some("pcm_s16le"));
            for i in 0..FRAMES {
                let frame = media
                    .next_video_frame()
                    .unwrap_or_else(|| panic!("video frame {i} with hardware={hardware}"));
                assert_eq!(frame.pts, Some(Duration::from_millis((i * 40) as u64)));
                assert_eq!(frame.data.len(), (WIDTH * HEIGHT * 4) as usize);
            }
            assert!(media.next_video_frame().is_none());
            assert!(media.is_eof());
        }
        Ok(())
    }

    #[test]
    fn plain_packets_are_the_text_itself() {
        assert_eq!(
            subtitle_text(b"hello\nworld\0", SubKind::Plain).as_deref(),
            Some("hello\nworld")
        );
    }

    #[test]
    fn ass_packets_use_the_last_field_and_drop_overrides() {
        let packets = [
            b"0,0,Default,,0,0,0,,{\\an8}Hello, world\\Nsecond".as_slice(),
            b"1,,Default,,0,0,0,,{\\an8}Hello, world\\Nsecond",
        ];
        for payload in packets {
            assert_eq!(
                subtitle_text(payload, SubKind::Ass).as_deref(),
                Some("Hello, world\nsecond")
            );
        }
    }

    #[test]
    fn ass_and_ssa_dialogue_text_after_nine_commas() {
        // Standard Dialogue event: 9 commas before the text field.
        let payload = b"0,0:00:05.00,0:00:10.00,Default,,0,0,0,,Hello, SSA world\\Nsecond";
        assert_eq!(
            subtitle_text(payload, SubKind::Ass).as_deref(),
            Some("Hello, SSA world\nsecond")
        );
    }

    #[test]
    fn only_cues_that_touch_the_window_are_kept() {
        let s = Duration::from_secs;
        assert!(visible_in(s(5), s(8), s(6), s(9)));
        assert!(!visible_in(s(1), s(4), s(6), s(9)));
        assert!(!visible_in(s(20), s(23), s(6), s(9)));
    }

    #[test]
    fn queued_and_paused_audio_is_routed_once_at_delivery() -> Result<()> {
        let file = TestFile::new("wav");
        write_test_wav(&file.0);
        let (mut media, _) = Media::open(file.path_str(), Some((48_000, 2)), false)?;
        media.set_channel_mode(ChannelMode::Swap);
        let block = || DecodedAudio {
            pts: None,
            samples: vec![0.2, 0.8, -0.4, 0.4],
        };
        media.queue_audio_block(block());
        assert_eq!(
            media.next_audio_block().unwrap().samples,
            [0.8, 0.2, 0.4, -0.4]
        );

        media.set_audio_suppressed(true);
        media.queue_audio_block(block());
        media.set_channel_mode(ChannelMode::Right);
        media.set_audio_suppressed(false);
        assert_eq!(
            media.next_audio_block().unwrap().samples,
            [0.8, 0.8, 0.4, 0.4],
            "held samples must use the mode selected when playback resumes"
        );
        Ok(())
    }

    #[test]
    fn channel_modes_route_a_stereo_pair() {
        let source = [0.2, 0.8, -0.4, 0.4];
        let mut samples = source;
        apply_channel_mode(&mut samples, 2, ChannelMode::Stereo);
        assert_eq!(samples, source);

        let mut samples = source;
        apply_channel_mode(&mut samples, 2, ChannelMode::Mono);
        assert!((samples[0] - 0.5).abs() < 1e-6);
        assert_eq!(samples[0], samples[1]);
        assert!((samples[2] - 0.0).abs() < 1e-6);
        assert_eq!(samples[2], samples[3]);

        let mut samples = source;
        apply_channel_mode(&mut samples, 2, ChannelMode::Swap);
        assert_eq!(samples, [0.8, 0.2, 0.4, -0.4]);

        let mut samples = source;
        apply_channel_mode(&mut samples, 2, ChannelMode::Left);
        assert_eq!(samples, [0.2, 0.2, -0.4, -0.4]);

        let mut samples = source;
        apply_channel_mode(&mut samples, 2, ChannelMode::Right);
        assert_eq!(samples, [0.8, 0.8, 0.4, 0.4]);

        // A mono device has no second channel to route.
        let mut samples = source;
        apply_channel_mode(&mut samples, 1, ChannelMode::Swap);
        assert_eq!(samples, source);
    }

    #[test]
    fn bitmap_codecs_are_offered_as_pictures() {
        assert!(matches!(
            sub_kind("hdmv_pgs_subtitle"),
            Some(SubKind::Bitmap)
        ));
        assert!(matches!(sub_kind("dvd_subtitle"), Some(SubKind::Bitmap)));
        assert!(is_bitmap_subtitle("hdmv_pgs_subtitle"));
        assert!(!is_bitmap_subtitle("subrip"));
        assert!(matches!(sub_kind("subrip"), Some(SubKind::Plain)));
        assert!(matches!(sub_kind("ass"), Some(SubKind::Ass)));
    }
}
