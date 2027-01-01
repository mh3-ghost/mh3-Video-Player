//! Searchable transcript, two-point timing correction and local speech recognition.
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::utils::subtitle::{Subtitles, TimingTransform};
use crate::utils::transcribe::{self, Event, Job, Request};

pub enum SubtitleToolAction {
    Seek(Duration),
    Load(PathBuf),
}

pub struct SubtitleTools {
    pub transcript_open: bool,
    pub sync_open: bool,
    pub transcription_open: bool,
    query: String,
    source: Option<PathBuf>,
    track_path: Option<PathBuf>,
    sync_initialized: bool,
    sync_was_open: bool,
    subtitle_a: f64,
    video_a: f64,
    subtitle_b: f64,
    video_b: f64,
    sync_status: String,
    input: String,
    executable: String,
    model: String,
    output: String,
    language: String,
    audio_track: usize,
    job: Option<Job>,
    job_source: Option<PathBuf>,
    stage: String,
    fraction: Option<f32>,
    transcription_status: String,
    completed_output: Option<PathBuf>,
}

impl Default for SubtitleTools {
    fn default() -> Self {
        let (executable, model, language) = load_preferences();
        Self {
            transcript_open: false,
            sync_open: false,
            transcription_open: false,
            query: String::new(),
            source: None,
            track_path: None,
            sync_initialized: false,
            sync_was_open: false,
            subtitle_a: 0.0,
            video_a: 0.0,
            subtitle_b: 60.0,
            video_b: 60.0,
            sync_status: String::new(),
            input: String::new(),
            executable,
            model,
            output: String::new(),
            language,
            audio_track: 1,
            job: None,
            job_source: None,
            stage: String::new(),
            fraction: None,
            transcription_status: String::new(),
            completed_output: None,
        }
    }
}

impl SubtitleTools {
    pub fn reset_track(&mut self) {
        self.sync_initialized = false;
        self.sync_status.clear();
    }
    /// Call every frame, even when the dialogs are closed, to collect completions.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        subtitles: &Subtitles,
        subtitle_delay_ms: i32,
        position: Duration,
        video_path: Option<&Path>,
    ) -> Vec<SubtitleToolAction> {
        let mut actions = Vec::new();
        let source = video_path.map(Path::to_path_buf);
        if self.source != source || self.track_path != subtitles.path {
            self.sync_initialized = false;
            self.sync_status.clear();
        }
        if self.source != source {
            self.source = source;
            if self.job.is_none() {
                self.input = video_path
                    .filter(|p| p.is_file())
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                self.output = video_path
                    .filter(|p| p.is_file())
                    .map(generated_output)
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
            }
        }
        self.track_path = subtitles.path.clone();
        let events: Vec<_> = self
            .job
            .as_ref()
            .map(|j| j.poll().collect())
            .unwrap_or_default();
        for event in events {
            match event {
                Event::Progress { stage, fraction } => {
                    self.stage = crate::tr!(stage);
                    self.fraction = fraction;
                }
                Event::Finished(result) => {
                    self.job = None;
                    match result {
                        Ok(path) => {
                            self.transcription_status =
                                format!("{} {}", crate::tr!("Subtitles saved:"), path.display());
                            self.completed_output = Some(path.clone());
                            // A slow recognition job must never replace another film's subtitles.
                            if self.job_source.as_deref() == video_path {
                                actions.push(SubtitleToolAction::Load(path));
                            }
                        }
                        Err(error) => self.transcription_status = error,
                    }
                }
            }
        }
        if self.job.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if self.transcript_open {
            self.transcript(ctx, subtitles, subtitle_delay_ms, position, &mut actions);
        }
        if self.sync_open {
            self.synchronize(ctx, subtitles, subtitle_delay_ms, position, &mut actions);
        }
        self.sync_was_open = self.sync_open;
        if self.transcription_open {
            self.transcription(ctx, video_path, &mut actions);
        }
        actions
    }

    fn transcript(
        &mut self,
        ctx: &egui::Context,
        subtitles: &Subtitles,
        delay: i32,
        position: Duration,
        actions: &mut Vec<SubtitleToolAction>,
    ) {
        let mut open = self.transcript_open;
        egui::Window::new(crate::tr!("Subtitle transcript")).id(egui::Id::new("subtitle_transcript"))
            .open(&mut open).default_size([680.0, 460.0]).show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(crate::tr!("Search"));
                    ui.text_edit_singleline(&mut self.query);
                    if ui.button(crate::tr!("Clear")).clicked() { self.query.clear(); }
                });
                if subtitles.path.is_none() {
                    ui.weak(crate::tr!("For internal tracks, only decoded lines are available. Bitmap tracks have no searchable text."));
                }
                let matches = matching_cues(subtitles, &self.query);
                ui.horizontal(|ui| {
                    ui.label(format!("{} / {}", matches.len(), subtitles.len()));
                    if ui.add_enabled(!matches.is_empty(), egui::Button::new(crate::tr!("Copy matching text"))).clicked() {
                        let text = matches.iter().map(|&i| subtitles.cues()[i].text.as_str()).collect::<Vec<_>>().join("\n");
                        ctx.copy_text(text);
                    }
                    if ui.add_enabled(!subtitles.is_empty(), egui::Button::new(crate::tr!("Synchronize timing…"))).clicked() { self.sync_open = true; }
                });
                ui.separator();
                if matches.is_empty() { ui.label(crate::tr!("No matching subtitle lines")); }
                egui::ScrollArea::vertical().id_source("transcript_rows").show_rows(ui, 28.0, matches.len(), |ui, range| {
                    for row in range {
                        let cue = &subtitles.cues()[matches[row]];
                        let start = delayed(cue.start, delay);
                        let end = delayed(cue.end, delay);
                        ui.horizontal(|ui| {
                            let selected = position >= start && position < end;
                            if ui.selectable_label(selected, clock(start)).on_hover_text(crate::tr!("Seek to this line")).clicked() { actions.push(SubtitleToolAction::Seek(start)); }
                            if ui.small_button(crate::tr!("Copy")).clicked() { ctx.copy_text(cue.text.clone()); }
                            ui.add(egui::Label::new(crate::utils::text::for_ui(&cue.text.replace('\n', "  "))).truncate()).on_hover_text(crate::utils::text::for_ui(&cue.text));
                        });
                    }
                });
            });
        self.transcript_open = open;
    }

    fn synchronize(
        &mut self,
        ctx: &egui::Context,
        subtitles: &Subtitles,
        delay: i32,
        position: Duration,
        actions: &mut Vec<SubtitleToolAction>,
    ) {
        if !self.sync_initialized || !self.sync_was_open {
            if let Some(first) = subtitles.cues().first() {
                self.subtitle_a = first.start.as_secs_f64();
                self.subtitle_b = subtitles
                    .cues()
                    .last()
                    .map(|c| c.start.as_secs_f64())
                    .unwrap_or(self.subtitle_a + 60.0)
                    .max(self.subtitle_a + 0.001);
                self.video_a = (self.subtitle_a + delay as f64 / 1000.0).max(0.0);
                self.video_b = (self.subtitle_b + delay as f64 / 1000.0).max(self.video_a + 0.001);
            }
            self.sync_initialized = true;
        }
        let mut open = self.sync_open;
        egui::Window::new(crate::tr!("Two-point subtitle synchronization")).id(egui::Id::new("subtitle_timing_tools"))
            .open(&mut open).default_width(600.0).show(ctx, |ui| {
                ui.label(crate::tr!("Match two subtitle lines with the times they are spoken in the video. All times are in seconds."));
                if subtitles.path.is_none() { ui.weak(crate::tr!("Internal tracks export only the lines decoded so far. Load an external subtitle file to correct the entire track.")); }
                if subtitles.is_empty() { ui.label(crate::tr!("No subtitles loaded")); return; }
                egui::Grid::new("subtitle_anchors").num_columns(4).spacing([10.0, 8.0]).show(ui, |ui| {
                    ui.label(""); ui.label(crate::tr!("Subtitle time")); ui.label(crate::tr!("Video time")); ui.label(""); ui.end_row();
                    anchor_row(ui, "Reference 1", &mut self.subtitle_a, &mut self.video_a, position);
                    anchor_row(ui, "Reference 2", &mut self.subtitle_b, &mut self.video_b, position);
                });
                let mut picked = None;
                egui::ComboBox::from_id_source("reference_subtitle_picker").selected_text(crate::tr!("Choose a subtitle line…")).show_ui(ui, |ui| {
                    for (index, cue) in subtitles.cues().iter().enumerate() {
                        let label = format!("{}  {}", clock(cue.start), crate::utils::text::for_ui(&cue.text.replace('\n', " ")));
                        if ui.selectable_label(false, label).clicked() { picked = Some(index); }
                    }
                });
                if let Some(index) = picked { self.subtitle_a = subtitles.cues()[index].start.as_secs_f64(); }
                ui.weak(crate::tr!("The line picker fills Reference 1. Enter Reference 2 from a later line, or copy its time from the transcript."));
                match TimingTransform::from_anchors(self.subtitle_a, self.video_a, self.subtitle_b, self.video_b) {
                    Ok(timing) => {
                        ui.label(format!("{} {:.8}   {} {:+.3} s", crate::tr!("Timing scale:"), timing.scale, crate::tr!("Offset:"), timing.offset));
                        if ui.button(crate::tr!("Save adjusted SRT and load…")).clicked() {
                            let result = subtitles.retimed(timing).and_then(|corrected| {
                                let name = subtitles.path.as_deref().and_then(Path::file_stem).map(|s| format!("{}.synced.srt", s.to_string_lossy())).unwrap_or_else(|| "subtitles.synced.srt".into());
                                if let Some(path) = rfd::FileDialog::new().add_filter("SRT", &["srt"]).set_file_name(name).save_file() {
                                    save_srt(&path, &corrected.to_srt())?;
                                    actions.push(SubtitleToolAction::Load(path));
                                }
                                Ok(())
                            });
                            self.sync_status = result.err().map(|e| e.to_string()).unwrap_or_default();
                        }
                    }
                    Err(error) => { ui.colored_label(egui::Color32::YELLOW, error.to_string()); }
                }
                if !self.sync_status.is_empty() { ui.label(&self.sync_status); }
            });
        self.sync_open = open;
    }

    fn transcription(
        &mut self,
        ctx: &egui::Context,
        video_path: Option<&Path>,
        actions: &mut Vec<SubtitleToolAction>,
    ) {
        let mut open = self.transcription_open;
        let busy = self.job.is_some();
        let mut start = false;
        egui::Window::new(crate::tr!("Generate subtitles locally")).id(egui::Id::new("subtitle_transcription"))
            .open(&mut open).default_width(660.0).show(ctx, |ui| {
                ui.label(crate::tr!("Choose whisper-cli and a whisper.cpp model. Speech recognition runs locally on this PC."));
                ui.add_enabled_ui(!busy, |ui| {
                    file_row(ui, "Video / audio file", &mut self.input, None);
                    file_row(ui, "whisper-cli executable", &mut self.executable, Some(&["exe"]));
                    file_row(ui, "Whisper model", &mut self.model, Some(&["bin", "gguf"]));
                    ui.horizontal(|ui| {
                        ui.label(crate::tr!("Output SRT")); ui.text_edit_singleline(&mut self.output);
                        if ui.button(crate::tr!("Browse…")).clicked() {
                            if let Some(path) = rfd::FileDialog::new().add_filter("SRT", &["srt"]).set_file_name("subtitles.generated.srt").save_file() { self.output = path.display().to_string(); }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(crate::tr!("Speech language")); ui.add(egui::TextEdit::singleline(&mut self.language).desired_width(65.0));
                        ui.weak("auto / fa / en / de / es");
                        ui.label(crate::tr!("Audio track")); ui.add(egui::DragValue::new(&mut self.audio_track).range(1..=99));
                    });
                    ui.weak(crate::tr!("Multilingual audio needs a multilingual model. Models ending in .en recognize English only."));
                    start = ui.button(crate::tr!("Generate SRT")).clicked();
                });
                if busy {
                    ui.horizontal(|ui| { ui.spinner(); ui.label(&self.stage); });
                    if let Some(fraction) = self.fraction { ui.add(egui::ProgressBar::new(fraction).show_percentage()); }
                    if ui.button(crate::tr!("Cancel transcription")).clicked() {
                        if let Some(job) = &self.job { job.cancel(); }
                        self.stage = crate::tr!("Cancelling…");
                    }
                }
                if !self.transcription_status.is_empty() { ui.label(&self.transcription_status); }
                if let Some(path) = &self.completed_output {
                    if ui.button(crate::tr!("Load generated subtitles")).clicked() { actions.push(SubtitleToolAction::Load(path.clone())); }
                    if self.job_source.as_deref() != video_path { ui.weak(crate::tr!("The active video changed. Load these subtitles only for the matching video.")); }
                }
            });
        if self.transcription_open && !open {
            self.save_preferences();
        }
        self.transcription_open = open;
        if start {
            self.language = self.language.trim().to_ascii_lowercase();
            let output = PathBuf::from(self.output.trim());
            let overwrite = if output.exists() {
                if !rfd::MessageDialog::new()
                    .set_title(crate::tr!("Replace subtitle file?"))
                    .set_description(output.display().to_string())
                    .set_buttons(rfd::MessageButtons::YesNo)
                    .show()
                    .eq(&rfd::MessageDialogResult::Yes)
                {
                    return;
                }
                true
            } else {
                false
            };
            let request = Request {
                input: PathBuf::from(self.input.trim()),
                executable: PathBuf::from(self.executable.trim()),
                model: PathBuf::from(self.model.trim()),
                overwrite,
                output,
                language: self.language.clone(),
                audio_track: self.audio_track.saturating_sub(1),
            };
            match Job::start(request.clone()) {
                Ok(job) => {
                    self.job = Some(job);
                    self.job_source = Some(request.input);
                    self.stage = crate::tr!("Extracting audio");
                    self.fraction = Some(0.0);
                    self.transcription_status.clear();
                    self.completed_output = None;
                    self.save_preferences();
                }
                Err(error) => self.transcription_status = format!("{error:#}"),
            }
        }
    }

    fn save_preferences(&self) {
        let dir = crate::utils::settings::Settings::data_dir();
        if std::fs::create_dir_all(&dir).is_ok() {
            let text = format!(
                "executable={}\nmodel={}\nlanguage={}\n",
                self.executable.replace(['\r', '\n'], ""),
                self.model.replace(['\r', '\n'], ""),
                self.language.replace(['\r', '\n'], "")
            );
            let _ = std::fs::write(dir.join("transcription.txt"), text);
        }
    }
}

fn file_row(ui: &mut egui::Ui, label: &str, value: &mut String, extensions: Option<&[&str]>) {
    ui.horizontal(|ui| {
        ui.label(crate::tr!(label));
        ui.text_edit_singleline(value);
        if ui.button(crate::tr!("Browse…")).clicked() {
            let mut dialog = rfd::FileDialog::new();
            if let Some(extensions) = extensions {
                dialog = dialog.add_filter(label, extensions);
            }
            if let Some(path) = dialog.pick_file() {
                *value = path.display().to_string();
            }
        }
    });
}
fn anchor_row(
    ui: &mut egui::Ui,
    label: &str,
    subtitle: &mut f64,
    video: &mut f64,
    position: Duration,
) {
    ui.label(crate::tr!(label));
    ui.add(
        egui::DragValue::new(subtitle)
            .speed(0.1)
            .fixed_decimals(3)
            .range(0.0..=1_000_000.0),
    );
    ui.add(
        egui::DragValue::new(video)
            .speed(0.1)
            .fixed_decimals(3)
            .range(0.0..=1_000_000.0),
    );
    if ui.button(crate::tr!("Use current video time")).clicked() {
        *video = position.as_secs_f64();
    }
    ui.end_row();
}
fn matching_cues(subtitles: &Subtitles, query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    subtitles
        .cues()
        .iter()
        .enumerate()
        .filter(|(_, cue)| query.is_empty() || cue.text.to_lowercase().contains(&query))
        .map(|(i, _)| i)
        .collect()
}
fn delayed(time: Duration, delay: i32) -> Duration {
    if delay >= 0 {
        time.saturating_add(Duration::from_millis(delay as u64))
    } else {
        time.saturating_sub(Duration::from_millis(delay.unsigned_abs() as u64))
    }
}
fn clock(time: Duration) -> String {
    let ms = time.as_millis();
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}
fn generated_output(path: &Path) -> PathBuf {
    path.with_file_name(format!(
        "{}.generated.srt",
        path.file_stem().unwrap_or_default().to_string_lossy()
    ))
}
fn load_preferences() -> (String, String, String) {
    let mut result = (String::new(), String::new(), "auto".into());
    if let Ok(text) = std::fs::read_to_string(
        crate::utils::settings::Settings::data_dir().join("transcription.txt"),
    ) {
        for line in text.lines() {
            if let Some((key, value)) = line.split_once('=') {
                match key {
                    "executable" => result.0 = value.into(),
                    "model" => result.1 = value.into(),
                    "language" if transcribe::valid_language(value) => result.2 = value.into(),
                    _ => {}
                }
            }
        }
    }
    result
}
fn save_srt(path: &Path, text: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        path.extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("srt")),
        "Choose an .srt output file"
    );
    transcribe::save_srt(path, text, path.exists())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_subtitle_tool_renders_without_triggering_a_job() {
        let ctx = egui::Context::default();
        let mut tools = SubtitleTools {
            transcript_open: true,
            sync_open: true,
            transcription_open: true,
            ..SubtitleTools::default()
        };
        let mut subtitles = Subtitles::empty();
        subtitles.push_cue(
            Duration::from_secs(1),
            Duration::from_secs(2),
            "سلام Hello".into(),
        );
        for _ in 0..2 {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(640.0, 400.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    assert!(tools
                        .show(ctx, &subtitles, 200, Duration::from_secs(1), None)
                        .is_empty())
                },
            );
            assert!(!output.shapes.is_empty());
        }
        assert!(tools.job.is_none());
    }

    #[test]
    fn transcript_search_handles_persian_multiline_and_case() {
        let mut track = Subtitles::empty();
        track.push_cue(Duration::ZERO, Duration::from_secs(1), "سلام\nHello".into());
        track.push_cue(
            Duration::from_secs(2),
            Duration::from_secs(3),
            "world".into(),
        );
        assert_eq!(matching_cues(&track, "HELLO"), vec![0]);
        assert_eq!(matching_cues(&track, "سلام"), vec![0]);
        assert_eq!(matching_cues(&track, "  "), vec![0, 1]);
        assert!(matching_cues(&track, "missing").is_empty());
    }
    #[test]
    fn transcript_seek_respects_positive_and_negative_delay() {
        assert_eq!(
            delayed(Duration::from_secs(2), 500),
            Duration::from_millis(2500)
        );
        assert_eq!(
            delayed(Duration::from_secs(2), -500),
            Duration::from_millis(1500)
        );
        assert_eq!(delayed(Duration::ZERO, i32::MIN), Duration::ZERO);
    }
}
