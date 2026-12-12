// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! The media bin: the project's files as cards, filtered, sorted and
//! selected.
//!
//! The bin owns what is the window's about the media and not the
//! document's: the integer row Slint knows each item by, the selection,
//! the filter and the sort, and the card artwork. The peaks and
//! filmstrips are not here: the lanes draw them too, so they stay on the
//! controller's art store. An import is copied into the project and probed
//! on a worker, then comes back as [`MediaMsg::Imported`], one batch of
//! `AddMedia` commands. The source files are never changed.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use concat_host::media::{self, MediaSummary};
use concat_project::Command;
use concat_project::model::{self, MediaItem, MediaOrigin, Project};

use crate::format::wave_path;
use crate::host::{probe_error, spawn_in_project};
use crate::i18n::{t, tf};
use crate::panes::Msg;
use crate::studio::Studio;
use crate::ui::{MediaFilter, MediaItemData, MediaKind};

/// A provisional project copy is removed unless its AddMedia batch commits.
/// Arc ownership makes cleanup safe if an in-flight UI message is cloned.
#[derive(Debug)]
struct PendingMediaCleanup {
    path: PathBuf,
    keep: AtomicBool,
}
impl Drop for PendingMediaCleanup {
    fn drop(&mut self) {
        if !self.keep.load(Ordering::Acquire) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[derive(Clone, Debug)]
pub struct ImportedMedia {
    summary: MediaSummary,
    display_name: String,
    cleanup: Option<Arc<PendingMediaCleanup>>,
    provenance: Option<model::MediaProvenance>,
}
impl ImportedMedia {
    fn keep(&self) {
        if let Some(cleanup) = &self.cleanup {
            cleanup.keep.store(true, Ordering::Release);
        }
    }
}

/// Everything that can happen to the bin.
#[derive(Clone, Debug)]
pub enum MediaMsg {
    FilterChanged(MediaFilter),
    /// Search media names and recorded/supplied provenance.
    SearchChanged(String),
    /// 0 added, 1 name, 2 kind.
    SortChanged(i32),
    /// A card clicked, by its row; additive keeps what was selected.
    Select {
        row: i32,
        additive: bool,
        range: bool,
    },
    /// A marquee closed over the grid: the block of cells it caught.
    Band {
        columns: i32,
        from_col: i32,
        to_col: i32,
        from_row: i32,
        to_row: i32,
        additive: bool,
    },
    Remove(i32),
    RemoveSelected,
    /// Files picked, dropped or handed over by the platform.
    Import(Vec<PathBuf>),
    /// The import worker has copied and probed the media.
    Imported(Vec<Result<ImportedMedia, String>>),
    /// Everything selected goes on the timeline at the playhead.
    SelectAllVisible,
    AddSelected {
        at_playhead: bool,
    },
}

/// The bin's state.
pub struct MediaBin {
    /// Slint's rows are integers; the document's ids are strings. Assigned
    /// once per id and never reused, so a payload in flight names the row it
    /// was dragged from.
    rows: HashMap<String, i32>,
    next_row: i32,
    pub selected: HashSet<String>,
    anchor: Option<String>,
    pub filter: MediaFilter,
    /// Case-insensitive search over names, paths and provenance fields.
    pub query: String,
    /// 0 = Added, 1 = Name, 2 = Kind
    pub sort: usize,
    /// The cards' pictures by media id.
    pub thumbs: HashMap<String, slint::Image>,
    /// A card's waveform path by media id, with the peaks it was drawn
    /// from and the duration it spans: the rows are rebuilt on every
    /// publish, thirty times a second in playback, and the path is the
    /// one expensive line of a row.
    waves: std::cell::RefCell<HashMap<String, (usize, f32, slint::SharedString)>>,
}

impl Default for MediaBin {
    fn default() -> Self {
        Self {
            rows: HashMap::new(),
            next_row: 1,
            selected: HashSet::new(),
            anchor: None,
            filter: MediaFilter::All,
            query: String::new(),
            sort: 0,
            thumbs: HashMap::new(),
            waves: Default::default(),
        }
    }
}

impl MediaBin {
    /// Applies one message. The studio is the rest of the window; while
    /// this runs the studio's copy of the pane is a blank it must not read.
    pub fn update(&mut self, msg: MediaMsg, studio: &mut Studio) {
        match msg {
            MediaMsg::FilterChanged(filter) => self.filter = filter,
            MediaMsg::SearchChanged(query) => self.query = query,
            MediaMsg::SortChanged(index) => self.sort = (index.max(0) as usize).min(2),
            MediaMsg::Select {
                row,
                additive,
                range,
            } => {
                let Some(id) = self
                    .by_row(studio.project(), row)
                    .map(|item| item.id.clone())
                else {
                    return;
                };
                if range {
                    let visible = self.visible(studio.project());
                    let to = visible.iter().position(|item| item.id == id);
                    let from = self
                        .anchor
                        .as_ref()
                        .and_then(|anchor| visible.iter().position(|item| &item.id == anchor));
                    if let (Some(from), Some(to)) = (from, to) {
                        if !additive {
                            self.selected.clear();
                        }
                        self.selected.extend(
                            visible[from.min(to)..=from.max(to)]
                                .iter()
                                .map(|item| item.id.clone()),
                        );
                    } else {
                        self.select(id.clone(), additive);
                    }
                } else {
                    self.select(id.clone(), additive);
                }
                // A plain click shows a picture on the monitor, or plays a
                // sound, without putting it on the timeline.
                if !additive && !range {
                    studio.preview_media(&id, row);
                }
            }
            MediaMsg::Band {
                columns,
                from_col,
                to_col,
                from_row,
                to_row,
                additive,
            } => {
                self.selected = self.band(
                    studio.project(),
                    columns,
                    (from_col, to_col),
                    (from_row, to_row),
                    additive,
                );
            }
            MediaMsg::Remove(row) => {
                if let Some(id) = self
                    .by_row(studio.project(), row)
                    .map(|item| item.id.clone())
                {
                    self.selected.remove(&id);
                    studio.apply(Command::RemoveMedia { media_id: id });
                }
            }
            MediaMsg::RemoveSelected => {
                let doomed: Vec<String> = self.selected.drain().collect();
                if doomed.is_empty() {
                    return;
                }
                studio.apply(Command::Batch {
                    commands: doomed
                        .into_iter()
                        .map(|media_id| Command::RemoveMedia { media_id })
                        .collect(),
                });
            }
            MediaMsg::Import(paths) => {
                let Some(project_path) = studio.session.as_ref().map(|session| session.path().to_owned()) else {
                    return;
                };
                if paths.is_empty() {
                    return;
                }
                spawn_in_project(
                    move || {
                        let project = match PathBuf::from(project_path).canonicalize() {
                            Ok(project) => project,
                            Err(error) => return vec![Err(format!("Could not resolve project folder: {error}"))],
                        };
                        paths.iter().map(|path| {
                            let source = media::probe(&path.to_string_lossy())?;
                            let display_name = source.to_new_media().name;
                            let copied = media::copy_to_project(&project, &source.path)?;
                            let cleanup = copied.created_file.then(|| Arc::new(PendingMediaCleanup {
                                path: copied.path.clone(),
                                keep: AtomicBool::new(false),
                            }));
                            let source_path = copied.source_path.clone();
                            let content_sha256 = copied.sha256.clone();
                            let is_image = source.kind == model::MediaKind::Image;
                            let summary = if copied.created_file || copied.path != source_path {
                                let destination = copied.path.to_str()
                                    .ok_or_else(|| "project media path is not valid Unicode".to_owned())?;
                                media::probe(destination)?
                            } else {
                                source
                            };
                            let provenance = if is_image {
                                Some(media::make_provenance(&source_path, &content_sha256, None)?)
                            } else {
                                None
                            };
                            Ok(ImportedMedia { summary, display_name, cleanup, provenance })
                        }).collect::<Vec<_>>()
                    },
                    |studio, _, _, results| studio.handle(Msg::Media(MediaMsg::Imported(results))),
                );
            }
            MediaMsg::Imported(results) => {
                if studio.session.is_none() {
                    return;
                }
                let mut commands = Vec::new();
                let mut failures = Vec::new();
                let mut imported = Vec::new();
                for result in results {
                    match result {
                        Ok(media) => {
                            let mut item = media.summary.to_new_media();
                            item.name = media.display_name.clone();
                            if let Some(provenance) = media.provenance.clone() {
                                commands.push(Command::AddMediaWithProvenance { item, provenance });
                            } else {
                                commands.push(Command::AddMedia { item });
                            }
                            imported.push(media);
                        }
                        Err(error) => failures.push(error),
                    }
                }
                let added = imported.len();
                let paths = imported.iter().map(|media| media.summary.path.clone()).collect::<Vec<_>>();
                let committed = if commands.is_empty() {
                    false
                } else {
                    let result = studio.apply(Command::Batch { commands });
                    result.is_some() || paths.iter().all(|path| {
                        studio.project().media.iter().any(|item| item.path == *path)
                    })
                };
                if committed {
                    for media in &imported {
                        media.keep();
                    }
                }
                if let Some(error) = failures.first() {
                    studio.notify(&probe_error(error), true);
                } else if committed {
                    studio.notify(
                        &if added == 1 {
                            t("mediaBin.importedOneFile")
                        } else {
                            tf("mediaBin.importedFiles", &[&added])
                        },
                        false,
                    );
                }
            }
            MediaMsg::SelectAllVisible => {
                let visible = self.visible(studio.project());
                self.anchor = visible.first().map(|item| item.id.clone());
                self.selected = visible.iter().map(|item| item.id.clone()).collect();
            }
            MediaMsg::AddSelected { at_playhead } => {
                let mut selected: Vec<_> = self
                    .visible(studio.project())
                    .into_iter()
                    .filter(|item| self.selected.contains(&item.id))
                    .collect();
                selected.sort_by(|a, b| natural_name(&a.name, &b.name));
                let ids: Vec<_> = selected.into_iter().map(|item| item.id.clone()).collect();
                if ids.is_empty() {
                    return;
                }
                let start = if at_playhead {
                    f64::from(studio.playhead.max(0.0))
                } else {
                    studio
                        .timeline()
                        .clips
                        .iter()
                        .map(|clip| clip.start + clip.duration)
                        .fold(0.0_f64, f64::max)
                };
                studio.close_source();
                studio.apply(Command::AddClipsInSequence {
                    media_ids: ids,
                    track_id: None,
                    start,
                    ripple: false,
                });
            }
        }
    }

    /// Gives every media item the integer row Slint knows it by. New items
    /// get the next number; nothing is ever renumbered.
    pub fn assign_rows(&mut self, project: &Project) {
        for item in &project.media {
            if !self.rows.contains_key(&item.id) {
                self.rows.insert(item.id.clone(), self.next_row);
                self.next_row += 1;
            }
        }
    }

    /// The item Slint's row names, if it is still in the project.
    pub fn by_row<'a>(&self, project: &'a Project, row: i32) -> Option<&'a MediaItem> {
        let id = self.rows.iter().find(|(_, held)| **held == row)?.0;
        project.media_by_id(id)
    }

    /// The row an id is shown at, for a message that names rows.
    pub fn row_of(&self, id: &str) -> Option<i32> {
        self.rows.get(id).copied()
    }

    /// Whether the filter lets an item through. The Media shelves, "All
    /// media" included, are the imports: a file the editor made is on its
    /// origin's shelf under Generated and nowhere else, so a read-aloud
    /// voice is not also the fifth thing under Audio.
    fn shows(filter: MediaFilter, item: &MediaItem) -> bool {
        let imported = item.origin.is_none();
        match filter {
            MediaFilter::All => imported,
            MediaFilter::Video => imported && item.kind == model::MediaKind::Video,
            MediaFilter::Audio => imported && item.kind == model::MediaKind::Audio,
            MediaFilter::Images => imported && item.kind == model::MediaKind::Image,
            MediaFilter::Speech => item.origin == Some(MediaOrigin::Speech),
            MediaFilter::Processed => item.origin == Some(MediaOrigin::Processed),
        }
    }

    /// Match the visible text and provenance fields without changing the
    /// media's project path or treating caller-supplied claims as verified.
    fn matches_query(query: &str, item: &MediaItem) -> bool {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() { return true; }
        let provenance = item.provenance.as_ref();
        let supplied = provenance.and_then(|record| record.supplied.as_ref());
        let imported_at = provenance.map(|record| record.recorded.imported_at_unix_ms.to_string());
        [
            Some(item.id.as_str()),
            Some(item.name.as_str()),
            Some(item.path.as_str()),
            provenance.map(|record| record.recorded.source_path.as_str()),
            provenance.map(|record| record.recorded.original_filename.as_str()),
            provenance.map(|record| record.recorded.content_sha256.as_str()),
            imported_at.as_deref(),
            supplied.and_then(|claims| claims.source_uri.as_deref()),
            supplied.and_then(|claims| claims.capture_time.as_deref()),
        ]
        .into_iter()
        .flatten()
        .any(|value| value.to_lowercase().contains(&needle))
    }

    /// A click: the one card, or toggled into what is held.
    fn select(&mut self, id: String, additive: bool) {
        self.anchor = Some(id.clone());
        if additive {
            if !self.selected.remove(&id) {
                self.selected.insert(id);
            }
        } else {
            self.selected.clear();
            self.selected.insert(id);
        }
    }

    /// A marquee closed over the grid, as the block of cells it caught. The
    /// walk is over the filtered order, because that is what the grid was
    /// laid out from.
    fn band(
        &self,
        project: &Project,
        columns: i32,
        (from_col, to_col): (i32, i32),
        (from_row, to_row): (i32, i32),
        additive: bool,
    ) -> HashSet<String> {
        let mut cell = 0;
        let mut next = if additive {
            self.selected.clone()
        } else {
            HashSet::new()
        };
        for item in self.visible(project) {
            let (row, col) = (cell / columns.max(1), cell % columns.max(1));
            if row >= from_row && row <= to_row && col >= from_col && col <= to_col {
                next.insert(item.id.clone());
            }
            cell += 1;
        }
        next
    }

    /// The items the bin shows, filtered and in the chosen order.
    fn visible<'a>(&self, project: &'a Project) -> Vec<&'a MediaItem> {
        let mut visible: Vec<&MediaItem> = project
            .media
            .iter()
            .filter(|item| {
                Self::shows(self.filter, item) && Self::matches_query(&self.query, item)
            })
            .collect();
        match self.sort {
            // Added: the import order, as the document keeps it.
            0 => {}
            1 => visible.sort_by(|a, b| natural_name(&a.name, &b.name)),
            // Video, then audio, then stills; each by name.
            2 => visible.sort_by(|a, b| {
                let rank = |kind: model::MediaKind| match kind {
                    model::MediaKind::Video => 0,
                    model::MediaKind::Audio => 1,
                    model::MediaKind::Image => 2,
                };
                rank(a.kind)
                    .cmp(&rank(b.kind))
                    .then_with(|| natural_name(&a.name, &b.name))
            }),
            _ => {}
        }
        visible
    }

    /// The cards, as Slint shows them.
    pub fn rows(&self, studio: &Studio) -> Vec<MediaItemData> {
        self.visible(studio.project())
            .into_iter()
            .map(|item| {
                // A card is a couple of hundred pixels: sixty-four bars,
                // each three quarters of its pitch, is what reads best at
                // that size - fuller than a lane's candles, on purpose.
                let wave = match studio.peaks.get(&item.id) {
                    Some(peaks) if item.kind == model::MediaKind::Audio => {
                        let duration = item.duration.unwrap_or(0.0) as f32;
                        let drawn_from = std::sync::Arc::as_ptr(peaks) as usize;
                        let mut waves = self.waves.borrow_mut();
                        match waves.get(&item.id) {
                            Some((from, span, path))
                                if *from == drawn_from && *span == duration =>
                            {
                                path.clone()
                            }
                            _ => {
                                let path: slint::SharedString =
                                    wave_path(peaks, 0.0, duration, 64, 0.75).as_str().into();
                                waves.insert(item.id.clone(), (drawn_from, duration, path.clone()));
                                path
                            }
                        }
                    }
                    _ => slint::SharedString::default(),
                };
                MediaItemData {
                    id: *self.rows.get(&item.id).unwrap_or(&0),
                    name: item.name.as_str().into(),
                    kind: media_kind_of(item.kind),
                    duration: item.duration.unwrap_or(0.0) as f32,
                    format: std::path::Path::new(&item.path)
                        .extension()
                        .and_then(|extension| extension.to_str())
                        .map(|extension| extension.to_ascii_lowercase())
                        .unwrap_or_default()
                        .into(),
                    thumbnail: self.thumbs.get(&item.id).cloned().unwrap_or_default(),
                    wave,
                    selected: self.selected.contains(&item.id),
                }
            })
            .collect()
    }
}

/// Compare digit runs by value without parsing them into a bounded integer.
fn natural_name(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let mut left = a.as_bytes();
    let mut right = b.as_bytes();
    while let (Some(&x), Some(&y)) = (left.first(), right.first()) {
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let xl = left.iter().take_while(|c| c.is_ascii_digit()).count();
            let yl = right.iter().take_while(|c| c.is_ascii_digit()).count();
            let x_value = &left[..xl];
            let y_value = &right[..yl];
            let x_value = &x_value[x_value.iter().take_while(|c| **c == b'0').count()..];
            let y_value = &y_value[y_value.iter().take_while(|c| **c == b'0').count()..];
            let order = x_value
                .len()
                .cmp(&y_value.len())
                .then_with(|| x_value.cmp(y_value));
            if order != Ordering::Equal {
                return order;
            }
            left = &left[xl..];
            right = &right[yl..];
        } else {
            let order = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
            if order != Ordering::Equal {
                return order;
            }
            left = &left[1..];
            right = &right[1..];
        }
    }
    left.len().cmp(&right.len()).then_with(|| a.cmp(b))
}

/// The document's kind as the card's.
fn media_kind_of(kind: model::MediaKind) -> MediaKind {
    match kind {
        model::MediaKind::Video => MediaKind::Video,
        model::MediaKind::Audio => MediaKind::Audio,
        model::MediaKind::Image => MediaKind::Image,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::model::{MediaKind as Kind, Project};

    fn project() -> Project {
        let mut project = Project::default();
        for (id, name, kind) in [
            ("v1", "Zebra.mp4", Kind::Video),
            ("a1", "alpha.wav", Kind::Audio),
            ("i1", "Mid.png", Kind::Image),
            ("v2", "apple.mov", Kind::Video),
        ] {
            project.media.push(MediaItem {
                id: id.to_owned(),
                name: name.to_owned(),
                kind,
                ..MediaItem::default()
            });
        }
        project
    }

    #[test]
    fn search_matches_import_names_and_supplied_or_recorded_provenance() {
        let mut project = project();
        let image = project.media.iter_mut().find(|item| item.id == "i1").unwrap();
        image.provenance = Some(model::MediaProvenance {
            supplied: Some(model::MediaProvenanceInput {
                source_uri: Some("https://archive.example/stadium/final-frame".into()),
                capture_time: Some("2026-12-12T04:00:00Z".into()),
            }),
            recorded: model::MediaProvenanceRecord {
                source_path: "/imports/football/stadium-final.png".into(),
                imported_at_unix_ms: 1_797_055_200_000,
                original_filename: "stadium-final.png".into(),
                content_sha256: "a".repeat(64),
            },
        });
        let mut bin = MediaBin::default();
        let hash_query = "a".repeat(64);
        for query in [
            "stadium-final.png",
            "/imports/football",
            "archive.example",
            "2026-12-12T04:00",
            "1797055200000",
            hash_query.as_str(),
        ] {
            bin.query = query.to_owned();
            let ids: Vec<&str> = bin.visible(&project).iter().map(|item| item.id.as_str()).collect();
            assert_eq!(ids, ["i1"], "query should match provenance: {query}");
        }
        bin.query = "not-in-this-project".into();
        assert!(bin.visible(&project).is_empty());
    }

    #[test]
    fn rows_are_assigned_once_and_never_reused() {
        let mut bin = MediaBin::default();
        let mut project = project();
        bin.assign_rows(&project);
        let zebra = bin.by_row(&project, 1).expect("row 1").id.clone();
        assert_eq!(zebra, "v1");
        // The first item goes; its row goes with it and is never given out
        // again, so a payload in flight cannot name the wrong file.
        project.media.remove(0);
        bin.assign_rows(&project);
        assert!(bin.by_row(&project, 1).is_none());
        project.media.push(MediaItem {
            id: "v3".to_owned(),
            ..MediaItem::default()
        });
        bin.assign_rows(&project);
        assert_eq!(bin.by_row(&project, 5).expect("a new row").id, "v3");
        assert!(bin.by_row(&project, 0).is_none(), "zero names nothing");
        assert!(bin.by_row(&project, -7).is_none());
    }

    #[test]
    fn a_filter_and_a_sort_shape_the_visible_list() {
        let mut bin = MediaBin::default();
        let project = project();
        bin.filter = MediaFilter::Video;
        bin.sort = 1;
        let names: Vec<&str> = bin
            .visible(&project)
            .iter()
            .map(|item| item.name.as_str())
            .collect();
        assert_eq!(names, ["apple.mov", "Zebra.mp4"], "by name, case aside");
        bin.filter = MediaFilter::All;
        bin.sort = 2;
        let names: Vec<&str> = bin
            .visible(&project)
            .iter()
            .map(|item| item.name.as_str())
            .collect();
        assert_eq!(names, ["apple.mov", "Zebra.mp4", "alpha.wav", "Mid.png"]);
        bin.sort = 99;
        assert_eq!(
            bin.visible(&project).len(),
            4,
            "an unknown sort keeps the order"
        );
    }

    #[test]
    fn a_generated_voice_is_on_its_own_shelf_and_no_other() {
        let mut bin = MediaBin::default();
        let mut project = project();
        project.media.push(MediaItem {
            id: "s1".to_owned(),
            name: "Voice 1.wav".to_owned(),
            kind: Kind::Audio,
            origin: Some(MediaOrigin::Speech),
            ..MediaItem::default()
        });
        let names = |bin: &MediaBin| -> Vec<String> {
            bin.visible(&project)
                .iter()
                .map(|item| item.name.clone())
                .collect()
        };
        // Not under All media, not under Audio, though it is audio.
        bin.filter = MediaFilter::All;
        assert_eq!(names(&bin).len(), 4, "the imports, and only them");
        bin.filter = MediaFilter::Audio;
        assert_eq!(names(&bin), ["alpha.wav"]);
        bin.filter = MediaFilter::Speech;
        assert_eq!(names(&bin), ["Voice 1.wav"]);
        // A marquee on the Speech shelf walks the Speech shelf.
        let caught = bin.band(&project, 3, (0, 2), (0, 0), false);
        assert_eq!(caught.len(), 1);
        assert!(caught.contains("s1"));
        // Rows are minted for it like any other, so a drag can name it.
        bin.assign_rows(&project);
        assert_eq!(bin.by_row(&project, 5).expect("row 5").id, "s1");
    }

    #[test]
    fn a_click_toggles_only_when_additive() {
        let mut bin = MediaBin::default();
        bin.select("a".into(), false);
        bin.select("b".into(), false);
        assert_eq!(bin.selected.len(), 1);
        assert!(bin.selected.contains("b"));
        bin.select("a".into(), true);
        assert_eq!(bin.selected.len(), 2);
        bin.select("a".into(), true);
        assert!(!bin.selected.contains("a"));
    }

    #[test]
    fn a_band_walks_the_filtered_grid_and_survives_zero_columns() {
        let mut bin = MediaBin::default();
        let project = project();
        // Two columns over all four: rows are (v1 a1) (i1 v2).
        let caught = bin.band(&project, 2, (1, 1), (0, 1), false);
        assert_eq!(caught.len(), 2);
        assert!(caught.contains("a1") && caught.contains("v2"));
        // Zero or negative columns is one column, not a division by zero.
        let caught = bin.band(&project, 0, (0, 0), (0, 3), false);
        assert_eq!(caught.len(), 4);
        let caught = bin.band(&project, -3, (0, 0), (5, 9), false);
        assert!(caught.is_empty(), "rows past the end catch nothing");
        // Additive keeps what was there; a filter changes the walk.
        bin.selected.insert("x".into());
        bin.filter = MediaFilter::Images;
        let caught = bin.band(&project, 1, (0, 0), (0, 0), true);
        assert_eq!(caught.len(), 2);
        assert!(caught.contains("i1") && caught.contains("x"));
    }
}
