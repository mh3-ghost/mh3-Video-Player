//! Searchable, multi-folder media library with asynchronous thumbnail cards.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::utils::library::{
    matches_filter, path_key, watched_state, LibraryEntry, LibraryFilter, LibraryScan,
    LibraryStore, ThumbnailService,
};
use crate::utils::settings::PlaybackHistory;

const TEXTURE_LIMIT: usize = 96;
const CARD_WIDTH: f32 = 190.0;
const ROW_HEIGHT: f32 = 165.0;

struct TextureCard {
    key: String,
    texture: egui::TextureHandle,
}

pub struct LibraryWindow {
    pub open: bool,
    store: LibraryStore,
    entries: Vec<LibraryEntry>,
    scan: Option<LibraryScan>,
    thumbnails: Option<ThumbnailService>,
    textures: VecDeque<TextureCard>,
    durations: HashMap<PathBuf, Duration>,
    completed: HashMap<PathBuf, String>,
    decoded: HashSet<String>,
    requested: HashSet<String>,
    query: String,
    filter: LibraryFilter,
    initialized: bool,
    message: Option<String>,
    inaccessible: usize,
    truncated: bool,
}

impl LibraryWindow {
    pub fn new() -> Self {
        Self {
            open: false,
            store: LibraryStore::load(),
            entries: Vec::new(),
            scan: None,
            thumbnails: None,
            textures: VecDeque::new(),
            durations: HashMap::new(),
            completed: HashMap::new(),
            decoded: HashSet::new(),
            requested: HashSet::new(),
            query: String::new(),
            filter: LibraryFilter::All,
            initialized: false,
            message: None,
            inaccessible: 0,
            truncated: false,
        }
    }

    pub fn refresh(&mut self) {
        self.initialized = true;
        // Results queued for a removed root or replaced file must not repopulate
        // the refreshed collection. Dropping the service cancels its worker.
        self.thumbnails = None;
        self.requested.clear();
        self.completed.clear();
        self.scan = Some(LibraryScan::start(self.store.roots.clone()));
        self.message = None;
    }

    /// Called at end of playback, before resume history resets to zero.
    pub fn mark_finished(&mut self, path: &Path) {
        self.set_watched(path, true);
    }

    pub fn set_watched(&mut self, path: &Path, watched: bool) {
        if !self.store.set_watched(path, watched) {
            return;
        }
        self.save();
    }

    pub fn is_busy(&self) -> bool {
        self.scan.is_some() || !self.requested.is_empty()
    }

    fn save(&mut self) {
        self.message = self.store.save().err().map(|error| error.to_string());
    }

    fn needs_thumbnail(&self, entry: &LibraryEntry) -> bool {
        let key = entry.cache_key();
        !self.requested.contains(&key)
            && self
                .completed
                .get(&entry.path)
                .is_none_or(|done| done != &key)
    }

    fn request_thumbnail(&mut self, entry: &LibraryEntry) {
        if !self.needs_thumbnail(entry) {
            return;
        }
        let key = entry.cache_key();
        let thumbnails = self.thumbnails.get_or_insert_with(ThumbnailService::new);
        if thumbnails.request(entry.clone()) {
            self.requested.insert(key);
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(result) = self.scan.as_ref().and_then(LibraryScan::poll) {
            match result {
                Ok(result) => {
                    let previous: HashMap<_, _> = self
                        .entries
                        .iter()
                        .map(|entry| (entry.path.clone(), entry.cache_key()))
                        .collect();
                    self.entries = result.entries;
                    let keys: HashSet<_> =
                        self.entries.iter().map(LibraryEntry::cache_key).collect();
                    self.durations
                        .retain(|path, _| previous.get(path).is_some_and(|key| keys.contains(key)));
                    self.completed.retain(|_, key| keys.contains(key));
                    self.decoded.retain(|key| keys.contains(key));
                    self.textures.retain(|card| keys.contains(&card.key));
                    self.inaccessible = result.inaccessible;
                    self.truncated = result.truncated;
                }
                Err(error) => self.message = Some(error),
            }
            self.scan = None;
        }
        let mut thumbnail_error = None;
        if let Some(thumbnails) = &self.thumbnails {
            // Limit GPU uploads per frame even if the worker keeps filling its
            // bounded result queue while the window is rendering.
            for _ in 0..8 {
                let thumbnail = match thumbnails.poll() {
                    Ok(Some(thumbnail)) => thumbnail,
                    Ok(None) => break,
                    Err(error) => {
                        thumbnail_error = Some(error);
                        break;
                    }
                };
                self.requested.remove(&thumbnail.key);
                self.durations
                    .insert(thumbnail.path.clone(), thumbnail.duration);
                self.completed.insert(thumbnail.path, thumbnail.key.clone());
                if let Some(image) = thumbnail.image {
                    self.decoded.insert(thumbnail.key.clone());
                    let texture = ctx.load_texture(
                        format!("library-{}", thumbnail.key),
                        egui::ColorImage::from_rgba_unmultiplied(
                            [image.width as usize, image.height as usize],
                            &image.rgba,
                        ),
                        egui::TextureOptions::LINEAR,
                    );
                    self.textures.retain(|card| card.key != thumbnail.key);
                    self.textures.push_front(TextureCard {
                        key: thumbnail.key,
                        texture,
                    });
                    self.textures.truncate(TEXTURE_LIMIT);
                }
            }
        }
        if let Some(error) = thumbnail_error {
            self.message = Some(error);
            self.thumbnails = None;
            self.requested.clear();
        }
    }

    fn texture(&mut self, entry: &LibraryEntry) -> Option<egui::TextureHandle> {
        let key = entry.cache_key();
        if let Some(index) = self.textures.iter().position(|card| card.key == key) {
            let card = self.textures.remove(index).unwrap();
            let texture = card.texture.clone();
            self.textures.push_front(card);
            return Some(texture);
        }
        // Evicted textures may be restored cheaply from the bounded disk cache.
        // Failed decodes retain their completed key and are retried on refresh.
        if self.decoded.contains(&key) {
            self.completed.remove(&entry.path);
        }
        self.request_thumbnail(entry);
        None
    }

    /// Returns a clicked local file. The caller owns playback and queue changes.
    pub fn show(&mut self, ctx: &egui::Context, history: &[PlaybackHistory]) -> Option<PathBuf> {
        self.poll(ctx);
        if !self.open {
            if self.is_busy() {
                ctx.request_repaint_after(Duration::from_millis(80));
            }
            return None;
        }
        if !self.initialized {
            self.refresh();
        }
        let history_by_path: HashMap<String, &PlaybackHistory> = history
            .iter()
            .map(|entry| (path_key(&entry.path), entry))
            .collect();
        // Obtain durations for resume entries even when the Watched filter
        // initially hides them. At most four extra requests are queued per frame.
        let history_requests: Vec<_> = self
            .entries
            .iter()
            .filter(|entry| {
                history_by_path.contains_key(&path_key(&entry.path)) && self.needs_thumbnail(entry)
            })
            .take(4)
            .cloned()
            .collect();
        for entry in history_requests {
            self.request_thumbnail(&entry);
        }
        let mut open = self.open;
        let mut picked = None;
        let mut add_folder = false;
        let mut remove_root = None;
        let mut refresh = false;
        let mut watched_change = None;
        egui::Window::new(crate::tr!("Media library"))
            .open(&mut open)
            .default_size([820.0, 620.0])
            .min_width(360.0)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    add_folder = ui.button(crate::tr!("Add library folder...")).clicked();
                    refresh = ui.button(crate::tr!("Refresh library")).clicked();
                    if self.scan.is_some() && ui.button(crate::tr!("Cancel scan")).clicked() {
                        self.scan = None;
                    }
                });
                egui::CollapsingHeader::new(crate::tr!("Library folders"))
                    .default_open(self.store.roots.is_empty())
                    .show(ui, |ui| {
                        for (index, root) in self.store.roots.iter().enumerate() {
                            ui.horizontal(|ui| {
                                if ui
                                    .small_button("×")
                                    .on_hover_text(crate::tr!("Remove folder from library"))
                                    .clicked()
                                {
                                    remove_root = Some(index);
                                }
                                ui.label(crate::utils::text::for_ui(&root.to_string_lossy()));
                                if !root.is_dir() {
                                    ui.colored_label(
                                        egui::Color32::YELLOW,
                                        crate::tr!("Folder unavailable"),
                                    );
                                }
                            });
                        }
                    });
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.query)
                            .hint_text(crate::tr!("Search library..."))
                            .desired_width(260.0),
                    );
                    egui::ComboBox::from_id_source("library-filter")
                        .selected_text(crate::tr!(self.filter.label()))
                        .show_ui(ui, |ui| {
                            for filter in LibraryFilter::ALL {
                                ui.selectable_value(
                                    &mut self.filter,
                                    filter,
                                    crate::tr!(filter.label()),
                                );
                            }
                        });
                });
                if let Some(scan) = &self.scan {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!(
                            "{} ({})",
                            crate::tr!("Scanning folders..."),
                            scan.visited.load(Ordering::Relaxed)
                        ));
                    });
                }
                if self.truncated {
                    ui.colored_label(
                        egui::Color32::YELLOW,
                        crate::tr!("Library limit reached (20,000 videos)"),
                    );
                }
                if self.inaccessible > 0 {
                    ui.label(format!(
                        "{}: {}",
                        crate::tr!("Unavailable folders or files"),
                        self.inaccessible
                    ));
                }
                if let Some(message) = &self.message {
                    ui.colored_label(egui::Color32::LIGHT_RED, message);
                }
                ui.separator();
                let query = self.query.trim().to_lowercase();
                let visible: Vec<_> = self
                    .entries
                    .iter()
                    .enumerate()
                    .filter_map(|(index, entry)| {
                        matches_filter(
                            entry,
                            &query,
                            self.filter,
                            history_by_path.get(&path_key(&entry.path)).copied(),
                            self.durations.get(&entry.path).copied(),
                            self.store.watched(&entry.path),
                        )
                        .then_some(index)
                    })
                    .collect();
                ui.label(format!("{} / {}", visible.len(), self.entries.len()));
                if visible.is_empty() && self.scan.is_none() {
                    ui.label(crate::tr!("No matching videos"));
                }
                let columns = ((ui.available_width() / CARD_WIDTH) as usize).clamp(1, 8);
                let rows = visible.len().div_ceil(columns);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show_rows(ui, ROW_HEIGHT, rows, |ui, range| {
                        for row in range {
                            ui.horizontal_top(|ui| {
                                for index in visible.iter().skip(row * columns).take(columns) {
                                    let entry = self.entries[*index].clone();
                                    let position = history_by_path
                                        .get(&path_key(&entry.path))
                                        .map_or(Duration::ZERO, |history| history.position);
                                    let duration = self.durations.get(&entry.path).copied();
                                    let watched = watched_state(
                                        position,
                                        duration,
                                        self.store.watched(&entry.path),
                                    );
                                    let texture = self.texture(&entry);
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(CARD_WIDTH - 8.0, ROW_HEIGHT - 4.0),
                                        egui::Layout::top_down(egui::Align::Center),
                                        |ui| {
                                            let response = if let Some(texture) = texture {
                                                ui.add(
                                                    egui::Image::new((
                                                        texture.id(),
                                                        egui::vec2(174.0, 98.0),
                                                    ))
                                                    .maintain_aspect_ratio(true)
                                                    .sense(egui::Sense::click()),
                                                )
                                            } else {
                                                ui.add_sized([174.0, 98.0], egui::Button::new("▶"))
                                            };
                                            if response.clicked() && entry.path.is_file() {
                                                picked = Some(entry.path.clone());
                                            }
                                            response
                                                .on_hover_text(entry.path.to_string_lossy())
                                                .context_menu(|ui| {
                                                    let label = if watched {
                                                        "Mark as unwatched"
                                                    } else {
                                                        "Mark as watched"
                                                    };
                                                    if ui.button(crate::tr!(label)).clicked() {
                                                        watched_change =
                                                            Some((entry.path.clone(), !watched));
                                                        ui.close_menu();
                                                    }
                                                });
                                            let name = entry
                                                .path
                                                .file_name()
                                                .unwrap_or_default()
                                                .to_string_lossy();
                                            if ui
                                                .add(
                                                    egui::Label::new(crate::utils::text::for_ui(
                                                        &name,
                                                    ))
                                                    .truncate()
                                                    .sense(egui::Sense::click()),
                                                )
                                                .on_hover_text(entry.path.to_string_lossy())
                                                .clicked()
                                                && entry.path.is_file()
                                            {
                                                picked = Some(entry.path.clone());
                                            }
                                            if watched {
                                                ui.small(crate::tr!("Watched"));
                                            } else if let Some(duration) =
                                                duration.filter(|duration| !duration.is_zero())
                                            {
                                                let progress = (position.as_secs_f32()
                                                    / duration.as_secs_f32())
                                                .clamp(0.0, 1.0);
                                                ui.add(
                                                    egui::ProgressBar::new(progress)
                                                        .desired_width(174.0)
                                                        .text(format!(
                                                            "{} / {}",
                                                            time_label(position),
                                                            time_label(duration)
                                                        )),
                                                );
                                            } else if position > Duration::from_secs(5) {
                                                ui.small(format!(
                                                    "{} {}",
                                                    crate::tr!("Continue at"),
                                                    time_label(position)
                                                ));
                                            }
                                        },
                                    );
                                }
                            });
                        }
                    });
            });
        self.open = open;
        if add_folder {
            if let Some(path) = rfd::FileDialog::new().pick_folder() {
                if self.store.add_root(path) {
                    self.save();
                    refresh = true;
                }
            }
        }
        if let Some(index) = remove_root {
            self.store.roots.remove(index);
            self.save();
            refresh = true;
        }
        if let Some((path, watched)) = watched_change {
            self.set_watched(&path, watched);
        }
        if refresh {
            self.refresh();
        }
        if self.is_busy() {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
        picked
    }
}

fn time_label(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_library_renders_without_starting_workers_until_opened() {
        let ctx = egui::Context::default();
        let mut library = LibraryWindow::new();
        library.store = LibraryStore::default();
        assert!(library.show(&ctx, &[]).is_none());
        assert!(!library.is_busy());
        library.open = true;
        for _ in 0..2 {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                assert!(library.show(ctx, &[]).is_none());
            });
            assert!(!output.shapes.is_empty());
        }
        assert!(library.thumbnails.is_none());
    }
}
