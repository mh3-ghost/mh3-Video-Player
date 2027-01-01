//! Editable physical-key bindings shared by dispatch and the shortcuts editor.
use std::collections::BTreeMap;
use winit::keyboard::KeyCode;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Action {
    PlayPause,
    Stop,
    SeekForward,
    SeekBackward,
    VolumeUp,
    VolumeDown,
    Mute,
    Fullscreen,
    ExitFullscreen,
    Start,
    End,
    OpenFile,
    SpeedDown,
    SpeedUp,
    FrameBackward,
    FrameForward,
    Loop,
    LoopA,
    LoopB,
    Screenshot,
    CopyFrame,
    Subtitles,
    SubtitleUp,
    SubtitleDown,
    SubtitleEarlier,
    SubtitleLater,
    SubtitleSmaller,
    SubtitleLarger,
    Next,
    Previous,
    Playlist,
    ChapterNext,
    ChapterPrevious,
    Statistics,
    Shortcuts,
    Mini,
    Jump,
}

impl Action {
    pub const ALL: [Self; 37] = [
        Self::PlayPause,
        Self::Stop,
        Self::SeekForward,
        Self::SeekBackward,
        Self::VolumeUp,
        Self::VolumeDown,
        Self::Mute,
        Self::Fullscreen,
        Self::ExitFullscreen,
        Self::Start,
        Self::End,
        Self::OpenFile,
        Self::SpeedDown,
        Self::SpeedUp,
        Self::FrameBackward,
        Self::FrameForward,
        Self::Loop,
        Self::LoopA,
        Self::LoopB,
        Self::Screenshot,
        Self::CopyFrame,
        Self::Subtitles,
        Self::SubtitleUp,
        Self::SubtitleDown,
        Self::SubtitleEarlier,
        Self::SubtitleLater,
        Self::SubtitleSmaller,
        Self::SubtitleLarger,
        Self::Next,
        Self::Previous,
        Self::Playlist,
        Self::ChapterNext,
        Self::ChapterPrevious,
        Self::Statistics,
        Self::Shortcuts,
        Self::Mini,
        Self::Jump,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::PlayPause => "Play / pause",
            Self::Stop => "Stop",
            Self::SeekForward => "Seek forward",
            Self::SeekBackward => "Seek backward",
            Self::VolumeUp => "Volume up",
            Self::VolumeDown => "Volume down",
            Self::Mute => "Mute",
            Self::Fullscreen => "Fullscreen",
            Self::ExitFullscreen => "Exit fullscreen",
            Self::Start => "Jump to start",
            Self::End => "Jump to end",
            Self::OpenFile => "Open file",
            Self::SpeedDown => "Slower",
            Self::SpeedUp => "Faster",
            Self::FrameBackward => "Previous frame",
            Self::FrameForward => "Next frame",
            Self::Loop => "Loop",
            Self::LoopA => "Set point A",
            Self::LoopB => "Set point B",
            Self::Screenshot => "Save frame as image",
            Self::CopyFrame => "Copy frame",
            Self::Subtitles => "Subtitles on / off",
            Self::SubtitleUp => "Move subtitles up",
            Self::SubtitleDown => "Move subtitles down",
            Self::SubtitleEarlier => "Subtitles earlier",
            Self::SubtitleLater => "Subtitles later",
            Self::SubtitleSmaller => "Smaller subtitles",
            Self::SubtitleLarger => "Larger subtitles",
            Self::Next => "Next file",
            Self::Previous => "Previous file",
            Self::Playlist => "Playlist panel",
            Self::ChapterNext => "Next chapter",
            Self::ChapterPrevious => "Previous chapter",
            Self::Statistics => "Statistics",
            Self::Shortcuts => "Keyboard shortcuts",
            Self::Mini => "Mini player",
            Self::Jump => "Go to time",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chord {
    pub key: String,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub command: bool,
}

impl Chord {
    pub fn from_key(code: KeyCode, modifiers: egui::Modifiers) -> Option<Self> {
        let key = format!("{code:?}");
        if matches!(
            code,
            KeyCode::ControlLeft
                | KeyCode::ControlRight
                | KeyCode::ShiftLeft
                | KeyCode::ShiftRight
                | KeyCode::AltLeft
                | KeyCode::AltRight
                | KeyCode::SuperLeft
                | KeyCode::SuperRight
        ) {
            return None;
        }
        Some(Self {
            key,
            ctrl: modifiers.ctrl,
            shift: modifiers.shift,
            alt: modifiers.alt,
            command: modifiers.mac_cmd,
        })
    }
    pub fn label(&self) -> String {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.command {
            parts.push("Win");
        }
        parts.push(self.key.strip_prefix("Key").unwrap_or(&self.key));
        parts.join("+")
    }
    fn encode(&self) -> String {
        format!(
            "{}:{}",
            self.key,
            u8::from(self.ctrl)
                | u8::from(self.shift) << 1
                | u8::from(self.alt) << 2
                | u8::from(self.command) << 3
        )
    }
    fn decode(text: &str) -> Option<Self> {
        let (key, bits) = text.split_once(':')?;
        let bits = bits.parse::<u8>().ok()?;
        if key.is_empty()
            || key.len() > 40
            || !key.chars().all(|c| c.is_ascii_alphanumeric())
            || bits > 15
        {
            return None;
        }
        Some(Self {
            key: key.into(),
            ctrl: bits & 1 != 0,
            shift: bits & 2 != 0,
            alt: bits & 4 != 0,
            command: bits & 8 != 0,
        })
    }
}

#[derive(Clone)]
pub struct Bindings {
    entries: BTreeMap<Action, Vec<Chord>>,
}

impl Default for Bindings {
    fn default() -> Self {
        use Action::*;
        let defaults = [
            (PlayPause, "Space:0"),
            (Stop, "KeyT:0"),
            (SeekForward, "ArrowRight:0"),
            (SeekBackward, "ArrowLeft:0"),
            (VolumeUp, "ArrowUp:0"),
            (VolumeDown, "ArrowDown:0"),
            (Mute, "KeyM:0"),
            (Fullscreen, "F11:0,KeyF:0"),
            (ExitFullscreen, "Escape:0"),
            (Start, "Home:0"),
            (End, "End:0"),
            (OpenFile, "KeyO:1"),
            (SpeedDown, "BracketLeft:0"),
            (SpeedUp, "BracketRight:0"),
            (FrameBackward, "Comma:0"),
            (FrameForward, "Period:0"),
            (Loop, "KeyL:0"),
            (LoopA, "KeyA:0"),
            (LoopB, "KeyB:0"),
            (Screenshot, "KeyP:0"),
            (CopyFrame, "KeyC:1"),
            (Subtitles, "KeyV:0"),
            (SubtitleUp, "ArrowUp:1"),
            (SubtitleDown, "ArrowDown:1"),
            (SubtitleEarlier, "KeyG:0"),
            (SubtitleLater, "KeyH:0"),
            (SubtitleSmaller, "KeyZ:0"),
            (SubtitleLarger, "KeyX:0"),
            (Next, "PageDown:0"),
            (Previous, "PageUp:0"),
            (Playlist, "KeyL:1"),
            (ChapterNext, "ArrowRight:1"),
            (ChapterPrevious, "ArrowLeft:1"),
            (Statistics, "KeyS:0"),
            (Shortcuts, "F1:0"),
            (Mini, "KeyM:3"),
            (Jump, "KeyG:1"),
        ];
        Self {
            entries: defaults
                .into_iter()
                .map(|(action, text)| (action, text.split(',').filter_map(Chord::decode).collect()))
                .collect(),
        }
    }
}

impl Bindings {
    pub fn load() -> Self {
        std::fs::read_to_string(super::settings::Settings::data_dir().join("shortcuts.txt"))
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }
    pub fn save(&self) {
        if let Err(error) = super::preferences::save_text("shortcuts.txt", &self.serialize()) {
            super::logger::warn(&format!("shortcuts: {error}"));
        }
    }
    pub fn action(&self, chord: &Chord) -> Option<Action> {
        self.entries
            .iter()
            .find_map(|(action, keys)| keys.contains(chord).then_some(*action))
    }
    /// Explicit bindings win; adding Shift to an ordinary seek key accelerates it.
    pub fn event_action(&self, chord: &Chord) -> Option<Action> {
        self.action(chord).or_else(|| {
            if !chord.shift {
                return None;
            }
            let mut plain = chord.clone();
            plain.shift = false;
            self.action(&plain)
                .filter(|action| matches!(action, Action::SeekForward | Action::SeekBackward))
        })
    }
    pub fn hint(&self, action: Action, label: &str) -> String {
        let keys = self.label(action);
        if keys.is_empty() {
            crate::tr!(label)
        } else {
            format!("{}   {}", crate::tr!(label), keys)
        }
    }
    pub fn label(&self, action: Action) -> String {
        self.entries
            .get(&action)
            .map(|keys| {
                keys.iter()
                    .map(Chord::label)
                    .collect::<Vec<_>>()
                    .join(" / ")
            })
            .unwrap_or_default()
    }
    pub fn assign(&mut self, action: Action, chord: Chord) -> Result<(), Action> {
        if let Some(other) = self.action(&chord).filter(|other| *other != action) {
            return Err(other);
        }
        self.entries.insert(action, vec![chord]);
        Ok(())
    }
    pub fn clear(&mut self, action: Action) {
        self.entries.insert(action, Vec::new());
    }
    fn parse(text: &str) -> Self {
        let mut value = Self::default();
        let mut overrides = BTreeMap::new();
        for line in text.lines() {
            let Some((name, data)) = line.split_once('=') else {
                continue;
            };
            let Some(action) = Action::ALL
                .into_iter()
                .find(|action| format!("{action:?}") == name)
            else {
                continue;
            };
            let keys = if data.is_empty() {
                Some(Vec::new())
            } else {
                data.split(',')
                    .map(Chord::decode)
                    .collect::<Option<Vec<_>>>()
            };
            if let Some(keys) = keys {
                overrides.insert(action, keys);
            }
        }
        for action in overrides.keys() {
            value.clear(*action);
        }
        for (action, keys) in overrides {
            if !keys.iter().any(|key| value.action(key).is_some()) {
                value.entries.insert(action, keys);
            }
        }
        value
    }
    fn serialize(&self) -> String {
        self.entries
            .iter()
            .map(|(action, keys)| {
                format!(
                    "{action:?}={}\n",
                    keys.iter().map(Chord::encode).collect::<Vec<_>>().join(",")
                )
            })
            .collect()
    }
}

#[derive(Default)]
pub struct Editor {
    pub capture: Option<Action>,
    pub message: String,
}

impl Editor {
    pub fn capture_key(
        &mut self,
        code: KeyCode,
        modifiers: egui::Modifiers,
        bindings: &mut Bindings,
    ) {
        let Some(action) = self.capture else { return };
        if code == KeyCode::Escape {
            self.capture = None;
            self.message.clear();
            return;
        }
        let Some(chord) = Chord::from_key(code, modifiers) else {
            return;
        };
        match bindings.assign(action, chord) {
            Ok(()) => {
                bindings.save();
                self.capture = None;
                self.message.clear();
            }
            Err(other) => {
                self.message = format!(
                    "{}: {}",
                    crate::tr!("Shortcut already used"),
                    crate::tr!(other.label())
                )
            }
        }
    }
    pub fn show(&mut self, ctx: &egui::Context, open: &mut bool, bindings: &mut Bindings) {
        egui::Window::new(crate::tr!("Keyboard shortcuts"))
            .open(open)
            .default_width(570.0)
            .show(ctx, |ui| {
                ui.label(crate::tr!(
                    "Select Change, then press a key combination. Escape cancels."
                ));
                if !self.message.is_empty() {
                    ui.colored_label(egui::Color32::YELLOW, &self.message);
                }
                if ui.button(crate::tr!("Restore default shortcuts")).clicked() {
                    *bindings = Bindings::default();
                    bindings.save();
                    self.capture = None;
                }
                egui::ScrollArea::vertical()
                    .max_height(460.0)
                    .show(ui, |ui| {
                        egui::Grid::new("editable_shortcuts")
                            .striped(true)
                            .show(ui, |ui| {
                                for action in Action::ALL {
                                    ui.label(crate::tr!(action.label()));
                                    ui.monospace(bindings.label(action));
                                    if ui
                                        .button(if self.capture == Some(action) {
                                            crate::tr!("Press keys…")
                                        } else {
                                            crate::tr!("Change")
                                        })
                                        .clicked()
                                    {
                                        self.capture = Some(action);
                                        self.message.clear();
                                    }
                                    if ui.small_button(crate::tr!("Clear")).clicked() {
                                        bindings.clear(action);
                                        bindings.save();
                                    }
                                    ui.end_row();
                                }
                            });
                    });
                ui.label(crate::tr!("Double click: fullscreen · Mouse wheel: volume"));
            });
        if !*open {
            self.capture = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn editor_renders_in_a_small_window() {
        let ctx = egui::Context::default();
        let mut editor = Editor::default();
        let mut bindings = Bindings::default();
        let mut open = true;
        for _ in 0..2 {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(640.0, 400.0),
                    )),
                    ..Default::default()
                },
                |ctx| editor.show(ctx, &mut open, &mut bindings),
            );
            assert!(!output.shapes.is_empty());
        }
        assert!(open);
    }

    #[test]
    fn modifiers_are_exact_and_conflicts_do_not_replace_bindings() {
        let mut bindings = Bindings::default();
        let mini = Chord::decode("KeyM:3").unwrap();
        assert_eq!(bindings.action(&mini), Some(Action::Mini));
        assert_eq!(bindings.action(&Chord::decode("KeyM:1").unwrap()), None);
        assert_eq!(bindings.assign(Action::Mute, mini), Err(Action::Mini));
        assert_eq!(bindings.label(Action::Mute), "M");
    }
    #[test]
    fn reassigned_default_keys_survive_restart() {
        let mut bindings = Bindings::default();
        bindings.clear(Action::PlayPause);
        bindings.clear(Action::Mute);
        bindings
            .assign(Action::PlayPause, Chord::decode("KeyM:0").unwrap())
            .unwrap();
        bindings
            .assign(Action::Mute, Chord::decode("Space:0").unwrap())
            .unwrap();
        let loaded = Bindings::parse(&bindings.serialize());
        assert_eq!(loaded.label(Action::PlayPause), "M");
        assert_eq!(loaded.label(Action::Mute), "Space");
    }
    #[test]
    fn shifted_seek_uses_current_bindings_and_respects_explicit_overrides() {
        let mut bindings = Bindings::default();
        let shifted_right = Chord::decode("ArrowRight:2").unwrap();
        assert_eq!(
            bindings.event_action(&shifted_right),
            Some(Action::SeekForward)
        );
        assert_eq!(
            bindings.event_action(&Chord::decode("ArrowLeft:2").unwrap()),
            Some(Action::SeekBackward)
        );
        assert_eq!(
            bindings.event_action(&Chord::decode("KeyM:2").unwrap()),
            None
        );
        bindings
            .assign(Action::Mini, shifted_right.clone())
            .unwrap();
        assert_eq!(bindings.event_action(&shifted_right), Some(Action::Mini));
        bindings
            .assign(Action::SeekForward, Chord::decode("KeyJ:0").unwrap())
            .unwrap();
        bindings.clear(Action::Mini);
        assert_eq!(bindings.event_action(&shifted_right), None);
        assert_eq!(
            bindings.event_action(&Chord::decode("KeyJ:2").unwrap()),
            Some(Action::SeekForward)
        );
        let restored = Bindings::parse(&bindings.serialize());
        assert_eq!(
            restored.event_action(&Chord::decode("KeyJ:2").unwrap()),
            Some(Action::SeekForward)
        );
    }
    #[test]
    fn hints_follow_reassigned_and_disabled_keys() {
        let mut bindings = Bindings::default();
        assert!(bindings
            .hint(Action::PlayPause, "Play / pause")
            .ends_with("Space"));
        bindings
            .assign(Action::PlayPause, Chord::decode("KeyP:3").unwrap())
            .unwrap();
        assert!(bindings
            .hint(Action::PlayPause, "Play / pause")
            .ends_with("Ctrl+Shift+P"));
        bindings.clear(Action::PlayPause);
        assert_eq!(
            bindings.hint(Action::PlayPause, "Play / pause"),
            crate::tr!("Play / pause")
        );
    }
    #[test]
    fn changed_and_disabled_bindings_survive_restart() {
        let mut bindings = Bindings::default();
        bindings.clear(Action::PlayPause);
        bindings
            .assign(Action::Mute, Chord::decode("KeyQ:2").unwrap())
            .unwrap();
        let restored = Bindings::parse(&bindings.serialize());
        assert_eq!(restored.label(Action::PlayPause), "");
        assert_eq!(restored.label(Action::Mute), "Shift+Q");
        assert!(restored.action(&Chord::decode("KeyM:0").unwrap()).is_none());
    }
}
