// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! The window's state, and how it is published into Slint.
//!
//! Two kinds of state live here and the line between them is the whole
//! design:
//!
//! - **The edit** is the engine's. It lives in the open [`Session`], every
//!   change to it is a [`Command`], and this module only ever reads it back.
//!   A gesture in flight is previewed on an *echo* - a clone of the project
//!   the pointer mutates - and committed as one command on release, so undo
//!   undoes the drag and not a pixel of it.
//! - **The view** is the window's: selection, playhead, zoom, tool, the
//!   workspace's arrangement, which lanes are locked, what the dialogs show.
//!   None of it reaches the document.
//!
//! Everything Slint draws is produced by `publish` and its two halves from
//! those two, on every event that could have changed either.

#![allow(
    clippy::type_complexity,
    clippy::collapsible_if,
    clippy::manual_unwrap_or_default
)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use concat_effects::Catalogue;
use concat_effects::manifest::Kind as PackageKind;
use concat_effects::manifest::ParamType;
use concat_host::playback::ClipSpec;
use concat_host::{
    AnalyseRequest, Cutouts, EnhanceRequest, ProjectInfo, RegionRequest, Session, media, projects,
    templates,
};
use concat_media::{Pyramid, jpeg};
use concat_project::commands::{ClipMove, ClipPatch, TrackFlag, TrimEdge};
use concat_project::model::{
    self, AppliedFilter, Clip, Project, TextAlign, TextStyle, Timeline, Track, Transition,
};
use concat_project::motion_preset::{MotionPreset, PresetError};
use concat_project::physics_motion::{PhysicsControls, PhysicsPreset};
use concat_project::{Command, PlayheadSide};

mod backdrop;
pub(crate) mod c_builder_home;
pub(crate) mod c_builder_preview;
pub(crate) mod caption_preview;
mod bulk_presets;
mod live_production;
mod live_home;
mod particle_bulk;
mod transition_duration;
use bulk_presets::{BulkEffects, BulkTransitions, COLOR_GRADE_CATALOGUE};
mod consolidate;
use consolidate::MergeJob;
mod masking;
use masking::{MaskFrame, MaskGrip};
use slint::{Model, ModelRc, SharedString, VecModel};

use crate::dock::{
    Dock, DockLayout, SEAT_GAP, default_dock, lay_out, nearest_row, row_at, row_top,
};
use crate::format::{
    WAVE_BAR, WAVE_PITCH, colour_of, frames_timecode, hex_of, hex_rgba, hex_with_alpha, rate_label,
    running_time, wave_columns, wave_path, when_phrase,
};
use crate::grading;
use crate::host::{
    Host, MediaArt, WindowArt, image_at,
    image_of, media_art, on_ui_in_project, spawn, spawn_art, spawn_in_project, spawn_strip,
    strip_window, window_art, window_span, window_start,
};
use crate::i18n::{self, t, tf};
use crate::keymap;
use crate::panes::settings::installed;
use crate::platform;
use crate::prefs::Preferences;
use crate::presets::{self, TextPreset};
use crate::ui::*;

/// The monitor's output sizes, matching the picker's rows.
pub const OUTPUTS: [(i32, i32); 6] = [
    (1920, 1080),
    (3840, 2160),
    (1080, 1920),
    (1080, 1080),
    (1440, 1080),
    (2560, 1080),
];

/// Shortest clip the editor will make: a sixtieth of a second. Trims and
/// splits both floor at this, as the engine's own `MIN_CLIP_DURATION` does.
pub const MIN_DURATION: f32 = 1.0 / 60.0;

#[derive(Clone, Debug)]
pub(crate) struct CBuilderReadiness {
    pub name: bool,
    pub narration: bool,
    pub media: bool,
    pub selection: bool,
    pub planning: bool,
    pub output: bool,
    /// 0 = off, 1 = ready, 2 = scanning, 3 = invalid selection/configuration.
    pub intro: i32,
    /// 0 = off, 1 = available, 2 = missing but optional.
    pub music: i32,
    pub pending: bool,
    pub ready: bool,
    pub message: String,
}

fn c_builder_output_folder_available(path: &std::path::Path) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    let mut current = path;
    loop {
        match std::fs::metadata(current) {
            Ok(metadata) => return metadata.is_dir(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let parent = current.parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .unwrap_or_else(|| std::path::Path::new("."));
                if parent == current {
                    return false;
                }
                current = parent;
            }
            Err(_) => return false,
        }
    }
}

/// The three lane heights, in logical pixels.
///
/// Picture gets the tallest because a filmstrip is the one thing that needs
/// the room; sound the middle, where an envelope still has shape. The ladder
/// is what `TrackSize::Auto` picks from - see `lane_height`. Raised from
/// 80/60/40: with the name strip and the sound band taken off, a video's
/// frames had under forty pixels and a waveform under thirty, and both
/// read as crammed.
const LANE_LARGE: f32 = 108.0;
const LANE_MEDIUM: f32 = 72.0;
const LANE_SMALL: f32 = 48.0;
const LANE_AUTO: f32 = 48.0;

/// How long a title runs when it is placed: long enough to read, short
/// enough that trimming it is a nudge rather than a fight.
const LAYER_DURATION: f32 = 3.0;

/// One media item's filmstrip, as the lanes tile it.
pub struct Strip {
    /// Every sampled frame side by side.
    pub image: slint::Image,
    /// How many frames the picture holds.
    pub frames: i32,
    /// One frame's width in the picture's pixels.
    pub frame_width: i32,
    /// The picture's height in its own pixels.
    pub height: i32,
}

/// One frame's middle through the Enhance model, before and after, for
/// the inspector to show before a whole file is committed to.
struct EnhancePreview {
    /// The clip it was made for, and the file and size it was made from:
    /// a preview of other settings or another file is not this one.
    clip_id: String,
    media_id: String,
    factor: u32,
    /// The plain enlargement and the model's full-strength answer, kept so
    /// Strength re-blends them at once rather than running the model again.
    plain: concat_core::Frame,
    enhanced: concat_core::Frame,
    before: slint::Image,
    after: slint::Image,
    /// The whole percent `after` is blended at.
    after_percent: u32,
    /// See `concat_host::enhance::Preview`.
    tile_seconds: f64,
    tiles_per_frame: usize,
}

/// The Enhance section's rows for one clip; see `Studio::enhance_readout`.
#[derive(Default)]
struct EnhanceReadout {
    /// The Size row's segment: 0 Auto, 1 once, 2 twice, 3 four times.
    size: i32,
    /// What Auto comes to for this file.
    auto: u32,
    fits_2x: bool,
    fits_4x: bool,
    /// Why a size is greyed, or empty.
    size_note: String,
    /// Before, after and the estimate for a whole run, when a preview of
    /// these settings is on hand.
    preview: Option<(slint::Image, slint::Image, String)>,
}

impl EnhancePreview {
    /// `after` blended at `strength`, unless it already is.
    fn blend_at(&mut self, strength: f32) {
        let percent = concat_host::enhance::strength_percent(strength);
        if percent != self.after_percent {
            self.after = image_of(&concat_vision::enhance::blend(
                &self.enhanced,
                &self.plain,
                strength,
            ));
            self.after_percent = percent;
        }
    }
}

impl Strip {
    /// A decoded strip of `frames` frames.
    fn of(frame: &concat_core::frame::Frame, frames: u32) -> Self {
        Self {
            image: image_of(frame),
            frames: frames as i32,
            frame_width: (frame.width() / frames.max(1)) as i32,
            height: frame.height() as i32,
        }
    }
}

/// The key a cell's strip is held under: the media and the cell.
fn window_key(media_id: &str, level: u32, cell: u32) -> String {
    format!("{media_id}|{level}|{cell}")
}

/// How many cell strips are kept before the ones no clip on the current
/// timeline shows are let go. Each is a picture the size of the file's own
/// strip; a trim walks through several levels on its way down.
const WINDOWS_KEPT: usize = 96;

/// Steps per second the drawn waveform is quantised to. See `Studio::wave`:
/// it is what keeps a trim from synthesising a new envelope on every pointer
/// event, and the grid is fine enough that no step of it is visible.
const WAVE_STEPS: f32 = 30.0;

/// The export dialog's ladders, matching its rows.
/// The export sheet's resolution ladder, as the short side of the frame:
/// 4K, QHD, 1080p, 720p. The long side follows the project's own aspect,
/// so a 9:16 edit exports as 1080 x 1920 and a 21:9 one as 2520 x 1080 -
/// the picker chooses how fine, never which way round.
pub const EXPORT_SHORT_SIDES: [u32; 4] = [2160, 1440, 1080, 720];
/// Narrower than this, in logical pixels, and the workspace shows the
/// compact dock: a phone, a tablet held upright, a desktop window squeezed
/// to a corner. Four panes across less than this is four slivers.
pub const COMPACT_WIDTH: f32 = 860.0;
/// The quality an export's encoder falls back on were it given no
/// bitrate: the export sheet always gives one.
pub(crate) const EXPORT_CRF: u8 = 20;
pub(crate) const AUDIO_BPS: f32 = 192_000.0;

/// The frame shapes the launch screen offers, as the ratio behind each
/// label: width over height.
///
/// A shape and a size rather than the four fixed frames this was. Those
/// offered one upright frame at one size and no square at all, so a phone
/// cut at 4K was not a thing the form could ask for. Every pair of indices
/// resolves through [`frame_size`], which is the one place that knows what
/// a label means in pixels.
pub const ASPECTS: [(&str, u32, u32); 4] = [
    ("16:9", 16, 9),
    ("9:16", 9, 16),
    ("1:1", 1, 1),
    ("4:3", 4, 3),
];

/// The sizes, as the *short* edge in pixels.
///
/// Which is what the "p" in 1080p has always counted, and the only reading
/// that survives turning a frame upright: 1080p landscape is 1920 x 1080
/// and 1080p vertical is 1080 x 1920, the same number of lines either way.
/// Naming the long edge instead would make a vertical 1080p a 1080 x 1920
/// frame at one moment and a 608 x 1080 frame at another.
pub const SIZES: [(&str, u32); 4] = [
    ("720p", 720),
    ("1080p", 1080),
    ("1440p", 1440),
    ("4K", 2160),
];

/// The frame an aspect and a size name, in pixels.
///
/// Both indices are clamped rather than trusted: they arrive from the form
/// as plain integers, and a frame is not worth a panic.
pub fn frame_size(aspect: usize, size: usize) -> (u32, u32) {
    let (_, w, h) = ASPECTS[aspect.min(ASPECTS.len() - 1)];
    let (_, short) = SIZES[size.min(SIZES.len() - 1)];
    // Multiplied before divided, so 1080 x 16 / 9 is 1920 and not 1080.
    let long = even(short * w.max(h) / w.min(h));
    if w >= h {
        (long, even(short))
    } else {
        (even(short), long)
    }
}

/// Rounded down to an even number of pixels.
///
/// Every ratio above already lands even at every size; this is for the next
/// one added. Chroma is subsampled by two in both directions in every format
/// the export writes, and an odd dimension is what an encoder either refuses
/// or quietly crops.
fn even(value: u32) -> u32 {
    value & !1
}

/// The frame rates a project is offered, on the launch sheet and the
/// project sheet alike, as exact fractions: 29.97 is 30000/1001 and never
/// anything else - a decimal is for reading, and export must never be
/// handed one. The rates cameras and screens run at, from a stop-motion
/// ten to a game capture's sixty; anything else is typed in as a custom
/// rate. https://github.com/jub0t/Concat/issues/199
pub const RATES: [(&str, i64, i64); 11] = [
    ("10", 10, 1),
    ("20", 20, 1),
    ("23.976", 24000, 1001),
    ("24", 24, 1),
    ("25", 25, 1),
    ("29.97", 30000, 1001),
    ("30", 30, 1),
    ("48", 48, 1),
    ("50", 50, 1),
    ("59.94", 60000, 1001),
    ("60", 60, 1),
];

/// The smallest and largest side a typed frame may have, in pixels. The
/// floor is a frame that still has a picture in it; the ceiling is 8K,
/// the texture size every GPU the compositor runs on can hold (the wgpu
/// floor), and past what any encoder the export drives will take.
pub const FRAME_SIDES: (u32, u32) = (16, 8192);

/// The slowest and fastest rate that may be typed, in frames a second.
pub const FRAME_RATES: (f64, f64) = (1.0, 240.0);

/// A typed frame as the project can hold it: each side within
/// [`FRAME_SIDES`] and even, rounded to the nearest even number rather
/// than down, so 1081 becomes 1082 and not a frame a line short.
pub fn custom_frame(width: f32, height: f32) -> (u32, u32) {
    let side = |value: f32| {
        let (low, high) = FRAME_SIDES;
        let value = if value.is_finite() { value } else { low as f32 };
        let nearest = ((value / 2.0).round() * 2.0) as i64;
        nearest.clamp(i64::from(low), i64::from(high)) as u32
    };
    (side(width), side(height))
}

/// A typed rate as the exact fraction a project stores. The NTSC rates are
/// the /1001 fractions cameras record at, so 29.97 and 23.976 come out as
/// 30000/1001 and 24000/1001 however they are rounded when typed; anything
/// else is kept to a thousandth, in lowest terms.
pub fn custom_rate(fps: f64) -> (i64, i64) {
    let (low, high) = FRAME_RATES;
    let fps = if fps.is_finite() {
        fps.clamp(low, high)
    } else {
        30.0
    };
    for whole in [24_i64, 30, 48, 60, 120, 240] {
        let ntsc = whole as f64 * 1000.0 / 1001.0;
        if (fps - ntsc).abs() < 0.006 {
            return (whole * 1000, 1001);
        }
    }
    let num = (fps * 1000.0).round() as i64;
    let divisor = gcd(num, 1000);
    (num / divisor, 1000 / divisor)
}

/// A rate as frames a second, for a field to show.
pub fn fps_of(num: i64, den: i64) -> f64 {
    num as f64 / den.max(1) as f64
}

fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 {
        a.abs().max(1)
    } else {
        gcd(b, a % b)
    }
}

/// What one effect library is showing: the words typed into it, the shelf
/// picked, and whether the star is down.
///
/// Held here rather than in the panel because the filtering is done here:
/// the model a library renders arrives already narrowed, which is what lets
/// it be laid out as a grid - a tile's place is its index, and an index only
/// means a place when every entry in the model is one that shows.
#[derive(Clone, Debug, Default)]
pub struct LibraryView {
    /// The search box's text.
    pub query: String,
    /// The chosen shelf, as an index into the kind's group list.
    pub group: i32,
    /// Only starred packages show, whatever shelf they are on.
    pub favourites: bool,
    /// Active category filter (e.g. "All", "Featured", "Retro & Film", etc.).
    pub category: String,
}

/// Which library a shelf index names. The numbers are the panel's own -
/// `PresetStack.shelf`, and `Library.view`'s shelf argument everywhere else -
/// and the order the tabs sit in.
pub const SHELF_KINDS: [PackageKind; 4] = [
    PackageKind::Filter,
    PackageKind::Effect,
    PackageKind::Audio,
    PackageKind::Transition,
];

/// `name` under the home directory, as a path string; empty when there is
/// no home to speak of, and the form then asks for a folder outright.
///
/// The platform's own answer, not `$HOME`: Windows does not set that, so
/// every folder the app suggested there came up empty. `name` is written
/// with `/` and joined a part at a time, so the separators match.
pub(crate) fn home_folder(name: &str) -> String {
    std::env::home_dir()
        .filter(|home| !home.as_os_str().is_empty())
        .map(|home| {
            name.split('/')
                .fold(home, |path, part| path.join(part))
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_default()
}

/// The bottom-right notice: one at a time. The token is what the panel
/// watches, bumped per notice so the same sentence said twice blinks twice.
#[derive(Default)]
pub struct ToastState {
    pub token: i32,
    pub message: String,
    pub failed: bool,
}

/// Which edge of a clip a trim has hold of.
#[derive(Clone, Copy, PartialEq)]
pub enum Edge {
    Start,
    End,
}

/// Where one clip sat when a gesture began, so the whole set moves rigidly.
pub struct MoveOrigin {
    pub clip: String,
    pub start: f32,
    pub row: i32,
}

/// A pointer gesture in flight, previewed on the echo.
pub enum Gesture {
    None,
    Move {
        /// The clip actually grabbed; it is the one that snaps.
        primary: String,
        origins: Vec<MoveOrigin>,
        /// The lane heights as they were when the press landed. Frozen, not
        /// read live: an `Auto` lane resizes as clips land on it, which
        /// would move the very edges the next event measures against.
        lanes: Vec<f32>,
    },
    Trim {
        clip: String,
        edge: Edge,
        start: f64,
        duration: f64,
        parent_group: Option<String>,
        request: Option<Command>,
    },
    /// Dragging a transition's duration handle on the timeline.
    TransitionResize {
        clip: String,
        original_duration: f32,
    },
    /// Dragging a transition owned by a boundary in the parent timeline.
    ParentTransitionResize {
        scope_id: Option<String>,
        outgoing_id: String,
        incoming_id: String,
        original: concat_project::model::Transition,
        request: Option<Command>,
    },
    /// A drag on the stage: every selected picture under the playhead slides
    /// with the pointer, from where each one was when the press landed.
    StageMove {
        /// The picture grabbed; it is the one that snaps, and the rest
        /// follow it by the same amount.
        primary: String,
        origins: Vec<StageOrigin>,
        /// The press, in fractions of the frame.
        from: (f64, f64),
    },
    /// A corner grip dragged: the picture scales about its centre, by the
    /// ratio of the pointer's distance from that centre to what it was.
    StageScale {
        clip: String,
        scale: f64,
        /// The centre, in frame pixels — the unit the ratio is taken in, so
        /// a tall frame and a wide one scale at the same rate.
        centre: (f64, f64),
        from: f64,
        /// Half the picture's bounds at the press, in frame fractions, so
        /// an edge's position at any later scale is one multiplication.
        half: (f64, f64),
    },
    /// An edge grip pulls one axis: the picture's stretch across or down,
    /// about its centre, measured along the box's own axis so a turned
    /// picture stretches along itself and not along the frame.
    StageStretch {
        clip: String,
        /// The left and right edges pull the width; the others the height.
        across: bool,
        stretch: f64,
        centre: (f64, f64),
        /// The pointer's distance from the centre along the axis at the
        /// press, in frame pixels.
        from: f64,
        /// The picture's turn, to project the pointer onto its axes.
        rotation: f64,
    },
    /// A side grip on a title pulls the width its words wrap at, not the
    /// glyphs: the box edge follows the pointer and the words reflow into
    /// it. The width is twice the pointer's distance from the centre along
    /// the box's own axis, as the box is drawn about the centre.
    TextWidth {
        clip: String,
        centre: (f64, f64),
        /// The title's turn, to project the pointer onto its axis.
        rotation: f64,
    },
    /// The top or bottom grip on a title pulls the height of its box, on
    /// the same terms as [`Gesture::TextWidth`] pulls the width. Before
    /// this the two grips fell through to a stretch, and a caption pulled
    /// to fit came out with its glyphs squashed.
    /// https://github.com/jub0t/Concat/issues/119
    TextHeight {
        clip: String,
        centre: (f64, f64),
        rotation: f64,
    },
    /// The rotation grip dragged: the picture turns by the angle the pointer
    /// has swept about the centre since the press.
    StageRotate {
        clip: String,
        rotation: f64,
        centre: (f64, f64),
        from: f64,
    },
    /// A grip of the selected clip's mask dragged: the mask as the press
    /// found it, placed in the frame, and the press in frame pixels.
    StageMask {
        clip: String,
        grip: MaskGrip,
        frame: MaskFrame,
        from: (f64, f64),
    },
    /// A brush on the stage: the stroke so far, in source fractions for
    /// the command it becomes and in stage fractions for the line drawn
    /// under the pointer meanwhile.
    Paint {
        clip: String,
        tool: model::BrushTool,
        size: f64,
        /// The source instant under the playhead when the stroke began.
        at: f64,
        points: Vec<[f64; 2]>,
        screen: Vec<(f32, f32)>,
    },
}

impl Gesture {
    /// A pointer gesture owns the edit from press to release, even before
    /// it has produced a preview echo.
    fn blocks_live_edit(&self) -> bool {
        !matches!(self, Self::None)
    }
}

#[cfg(test)]
mod live_access_tests {
    use super::{Gesture, BRUSHES};

    #[test]
    fn idle_brush_preference_does_not_block_live_edit() {
        assert!(!Gesture::None.blocks_live_edit());
    }

    #[test]
    fn active_brush_stroke_blocks_live_edit() {
        let gesture = Gesture::Paint {
            clip: "c1".into(),
            tool: BRUSHES[0],
            size: 0.06,
            at: 0.0,
            points: vec![[0.5, 0.5]],
            screen: vec![(0.5, 0.5)],
        };
        assert!(gesture.blocks_live_edit());
    }

    #[test]
    fn active_pointer_move_blocks_live_edit_before_echo() {
        let gesture = Gesture::Move {
            primary: "c1".into(),
            origins: Vec::new(),
            lanes: Vec::new(),
        };
        assert!(gesture.blocks_live_edit());
    }
}

/// The custom cutout's brushes, in the inspector's order.
pub const BRUSHES: [model::BrushTool; 4] = [
    model::BrushTool::SmartBrush,
    model::BrushTool::Brush,
    model::BrushTool::SmartEraser,
    model::BrushTool::Eraser,
];

/// Where a picture was when a stage move began.
pub struct StageOrigin {
    pub clip: String,
    pub offset_x: f64,
    pub offset_y: f64,
}

/// A picture's footprint in the output frame, in fractions of it: where the
/// centre is, how much of the frame's width and height it covers before it
/// is turned, and the clockwise turn. The one place the monitor's box and
/// the compositor's quad agree, so the outline lands on the pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Footprint {
    pub cx: f64,
    pub cy: f64,
    pub w: f64,
    pub h: f64,
    pub rotation: f64,
}

impl Footprint {
    /// The half-extents of the turned box's axis-aligned bounds, in fractions
    /// of the frame: what snapping measures, since an edge of a turned
    /// picture is not a line the frame's edges can meet.
    pub fn half_bounds(&self, frame: (u32, u32)) -> (f64, f64) {
        let (width, height) = (f64::from(frame.0), f64::from(frame.1));
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let w = self.w * width;
        let h = self.h * height;
        (
            (w * cos.abs() + h * sin.abs()) / 2.0 / width,
            (w * sin.abs() + h * cos.abs()) / 2.0 / height,
        )
    }

    /// True when the frame point `(x, y)`, in fractions, is inside the turned
    /// box. `frame` is the output size, because the box is not square in
    /// pixels and the turn has to happen in pixels.
    pub fn contains(&self, x: f64, y: f64, frame: (u32, u32)) -> bool {
        let (width, height) = (f64::from(frame.0), f64::from(frame.1));
        let dx = (x - self.cx) * width;
        let dy = (y - self.cy) * height;
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        // The inverse of the compositor's forward map: undo the clockwise
        // turn to land in the box's own frame, then it is an axis test.
        let lx = dx * cos + dy * sin;
        let ly = -dx * sin + dy * cos;
        lx.abs() <= self.w * width / 2.0 && ly.abs() <= self.h * height / 2.0
    }
}

/// A drag from the library, resolved against the timeline: the ghost the
/// lanes draw and the clip the release makes, as one answer.
#[derive(Clone)]
pub struct DropPlan {
    pub kind: ClipKind,
    pub label: String,
    /// The bin's media id, for a clip cut from a file. Empty for a title.
    pub media: String,
    pub start: f32,
    pub duration: f32,
    pub row: i32,
}

/// Every model the window is handed, kept for its lifetime rather than
/// rebuilt: a new model is a *reset*, and Slint answers a reset by dropping
/// every instance behind it - mid-gesture, that includes the TouchArea
/// holding the pointer.
pub struct Models {
    pub cb_image_keywords: Rc<VecModel<crate::ui::CBuilderKeywordData>>,
    pub cb_video_keywords: Rc<VecModel<crate::ui::CBuilderKeywordData>>,
    pub tabs: Rc<VecModel<TimelineTabData>>,
    pub tracks: Rc<VecModel<TrackData>>,
    pub clips: Rc<VecModel<ClipData>>,
    pub stage: Rc<VecModel<StageItemData>>,
    pub guides: Rc<VecModel<StageGuideData>>,
    pub media: Rc<VecModel<MediaItemData>>,
    pub video_effects: Rc<VecModel<EffectData>>,
    pub audio_effects: Rc<VecModel<EffectData>>,
    /// The catalogue's shelves, one list per kind, and the shelf labels.
    pub catalogue_effects: Rc<VecModel<CatalogueEntryData>>,
    pub catalogue_filters: Rc<VecModel<CatalogueEntryData>>,
    /// The looks made from tables, for the Effects page's LUTs shelf.
    pub catalogue_luts: Rc<VecModel<CatalogueEntryData>>,
    pub catalogue_lut_favorites: Rc<VecModel<CatalogueEntryData>>,
    pub catalogue_color_grading: Rc<VecModel<CatalogueEntryData>>,
    pub catalogue_audio: Rc<VecModel<CatalogueEntryData>>,
    pub catalogue_transitions: Rc<VecModel<CatalogueEntryData>>,
    pub effect_groups: Rc<VecModel<SharedString>>,
    pub filter_groups: Rc<VecModel<SharedString>>,
    pub audio_groups: Rc<VecModel<SharedString>>,
    pub transition_groups: Rc<VecModel<SharedString>>,
    /// The selected clip's two chains and their knobs.
    pub applied_visual: Rc<VecModel<AppliedEntryData>>,
    pub applied_audio: Rc<VecModel<AppliedEntryData>>,
    pub visual_params: Rc<VecModel<AppliedParamData>>,
    pub audio_params: Rc<VecModel<AppliedParamData>>,
    /// The colour panel's knobs.
    pub adjust_params: Rc<VecModel<AppliedParamData>>,
    /// The colour panel's wheels and curves, and the picture's chain's by
    /// link.
    pub adjust_wheels: Rc<VecModel<WheelData>>,
    pub adjust_curves: Rc<VecModel<CurveData>>,
    pub visual_wheels: Rc<VecModel<WheelGroupData>>,
    pub visual_curves: Rc<VecModel<CurveGroupData>>,
    /// The picture's chain's colour knobs, a row each.
    pub visual_colours: Rc<VecModel<ColourKnobData>>,
    /// A link's wheels and curves, and a curve's points, by the link - -1
    /// the colour panel - and the curve's key: kept like the rest, so a
    /// wheel or a point being dragged is not dropped when it is published
    /// again under the pointer.
    pub link_wheels: RefCell<HashMap<i32, Rc<VecModel<WheelData>>>>,
    pub link_curves: RefCell<HashMap<i32, Rc<VecModel<CurveData>>>>,
    pub curve_points: RefCell<HashMap<(i32, String), Rc<VecModel<CurvePointData>>>>,
    /// The keyframe cluster's rows and the libraries' views: synced like
    /// the rest, since a model handed over fresh is unequal to the last by
    /// identity and re-evaluates every binding on it.
    pub key_rows: Rc<VecModel<ClipKeyData>>,
    /// The Keyframes panel's rows; see `Studio::key_editor_rows`.
    pub key_editor_rows: Rc<VecModel<KeyRowData>>,
    /// The ruler's diamonds; see `Studio::key_marks`.
    pub key_marks: Rc<VecModel<f32>>,
    pub library_views: Rc<VecModel<LibraryViewData>>,
    pub menu: Rc<VecModel<MenuItemData>>,
    pub bar: Rc<VecModel<MenuItemData>>,
    /// The sheets' option lists: what is installed, and who can speak.
    pub caption_models: Rc<VecModel<SharedString>>,
    pub speech_models: Rc<VecModel<SharedString>>,
    pub speech_model_details: Rc<VecModel<SharedString>>,
    pub speakers: Rc<VecModel<SharedString>>,
    pub speaker_details: Rc<VecModel<SharedString>>,
    pub speaker_avatars: Rc<VecModel<crate::ui::AvatarData>>,
    pub speech_samples: Rc<VecModel<SharedString>>,
    /// The microphones the voiceover panel lists.
    pub voiceover_devices: Rc<VecModel<SharedString>>,
    pub speech_sample_waves: Rc<VecModel<SharedString>>,
    pub speech_sample_details: Rc<VecModel<SharedString>>,
    /// The Audio page's shelves.
    pub sounds_mine: Rc<VecModel<crate::ui::SoundCardData>>,
    pub sounds_builtin: Rc<VecModel<crate::ui::SoundCardData>>,
    pub voices_saved: Rc<VecModel<crate::ui::VoiceCardData>>,
    pub sounds_concat: Rc<VecModel<crate::ui::SoundCardData>>,
    pub voices_builtin: Rc<VecModel<crate::ui::VoiceCardData>>,
    pub voice_styles: Rc<VecModel<crate::ui::VoiceCardData>>,
    pub transcribers: Rc<VecModel<ModelData>>,
    pub voices: Rc<VecModel<ModelData>>,
    /// The Version page's releases, and beside each its day or that it
    /// is this one.
    pub versions: Rc<VecModel<SharedString>>,
    pub version_details: Rc<VecModel<SharedString>>,
    pub seats: Rc<VecModel<SeatBox>>,
    pub dividers: Rc<VecModel<DockDivider>>,
    pub recents: Rc<VecModel<RecentProjectData>>,
    /// The Text page's presets, published once from the loaded list.
    pub text_presets: Rc<VecModel<TextPresetData>>,
    /// The Latin ones, for the Text page's Styles shelf.
    pub style_presets: Rc<VecModel<TextPresetData>>,
    /// The rest, by the writing they are for, for its Languages shelf.
    pub language_presets: Rc<VecModel<TextPresetData>>,
    /// The families a title can be set in; see `Studio::font_families`.
    pub font_families: Rc<VecModel<SharedString>>,
    /// Those of them the font picker's search lets through.
    pub font_matches: Rc<VecModel<SharedString>>,
}

impl Models {
    pub fn new() -> Self {
        Self {
            cb_image_keywords: Rc::new(VecModel::default()),
            cb_video_keywords: Rc::new(VecModel::default()),
            tabs: Rc::new(VecModel::default()),
            tracks: Rc::new(VecModel::default()),
            clips: Rc::new(VecModel::default()),
            stage: Rc::new(VecModel::default()),
            guides: Rc::new(VecModel::default()),
            media: Rc::new(VecModel::default()),
            video_effects: Rc::new(VecModel::default()),
            audio_effects: Rc::new(VecModel::default()),
            catalogue_effects: Rc::new(VecModel::default()),
            catalogue_filters: Rc::new(VecModel::default()),
            catalogue_luts: Rc::new(VecModel::default()),
            catalogue_lut_favorites: Rc::new(VecModel::default()),
            catalogue_color_grading: Rc::new(VecModel::default()),
            catalogue_audio: Rc::new(VecModel::default()),
            catalogue_transitions: Rc::new(VecModel::default()),
            effect_groups: Rc::new(VecModel::default()),
            filter_groups: Rc::new(VecModel::default()),
            audio_groups: Rc::new(VecModel::default()),
            transition_groups: Rc::new(VecModel::default()),
            applied_visual: Rc::new(VecModel::default()),
            applied_audio: Rc::new(VecModel::default()),
            visual_params: Rc::new(VecModel::default()),
            audio_params: Rc::new(VecModel::default()),
            adjust_params: Rc::new(VecModel::default()),
            adjust_wheels: Rc::new(VecModel::default()),
            adjust_curves: Rc::new(VecModel::default()),
            visual_wheels: Rc::new(VecModel::default()),
            visual_colours: Rc::new(VecModel::default()),
            visual_curves: Rc::new(VecModel::default()),
            link_wheels: RefCell::new(HashMap::new()),
            link_curves: RefCell::new(HashMap::new()),
            curve_points: RefCell::new(HashMap::new()),
            key_rows: Rc::new(VecModel::default()),
            key_editor_rows: Rc::new(VecModel::default()),
            key_marks: Rc::new(VecModel::default()),
            library_views: Rc::new(VecModel::default()),
            menu: Rc::new(VecModel::default()),
            bar: Rc::new(VecModel::default()),
            caption_models: Rc::new(VecModel::default()),
            speech_models: Rc::new(VecModel::default()),
            speech_model_details: Rc::new(VecModel::default()),
            speakers: Rc::new(VecModel::default()),
            speaker_details: Rc::new(VecModel::default()),
            speaker_avatars: Rc::new(VecModel::default()),
            speech_samples: Rc::new(VecModel::default()),
            voiceover_devices: Rc::new(VecModel::default()),
            speech_sample_waves: Rc::new(VecModel::default()),
            speech_sample_details: Rc::new(VecModel::default()),
            sounds_mine: Rc::new(VecModel::default()),
            sounds_builtin: Rc::new(VecModel::default()),
            voices_saved: Rc::new(VecModel::default()),
            sounds_concat: Rc::new(VecModel::default()),
            voices_builtin: Rc::new(VecModel::default()),
            voice_styles: Rc::new(VecModel::default()),
            transcribers: Rc::new(VecModel::default()),
            voices: Rc::new(VecModel::default()),
            versions: Rc::new(VecModel::default()),
            version_details: Rc::new(VecModel::default()),
            seats: Rc::new(VecModel::default()),
            dividers: Rc::new(VecModel::default()),
            recents: Rc::new(VecModel::default()),
            text_presets: Rc::new(VecModel::default()),
            style_presets: Rc::new(VecModel::default()),
            language_presets: Rc::new(VecModel::default()),
            font_families: Rc::new(VecModel::default()),
            font_matches: Rc::new(VecModel::default()),
        }
    }
}

/// Republish a list into a live model without resetting it: rows that did
/// not change are not written, and the length changes a row at a time.
pub fn sync<T: Clone + PartialEq + 'static>(model: &VecModel<T>, next: Vec<T>) {
    let mut next = next;
    let shared = model.row_count().min(next.len());
    let tail = next.split_off(shared);
    for (row, value) in next.into_iter().enumerate() {
        if model.row_data(row).as_ref() != Some(&value) {
            model.set_row_data(row, value);
        }
    }
    while model.row_count() > shared {
        model.remove(model.row_count() - 1);
    }
    for value in tail {
        model.push(value);
    }
}

/// A replacement media copy is provisional until the clip replacement edit commits.
#[derive(Default)]
struct PendingStudioMediaCopy {
    path: Option<std::path::PathBuf>,
}
impl PendingStudioMediaCopy {
    fn keep(&mut self) {
        self.path = None;
    }
}
impl Drop for PendingStudioMediaCopy {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

struct PreparedMediaReplacement {
    item: concat_project::commands::NewMedia,
    cleanup: PendingStudioMediaCopy,
    provenance: Option<concat_project::model::MediaProvenance>,
}

/// The window's state. See the module docs for what is whose.
pub struct Studio {
    pub host: Host,
    pub prefs: Preferences,
    /// In-memory controls for new transitions, separate from saved preferences
    /// and from already-authored timeline cuts.
    pub transition_draft_duration: f64,
    pub transition_draft_intensity: Option<f64>,
    /// What each effect library is showing, indexed the way `SHELF_KINDS`
    /// is: 0 filters, 1 effects, 2 audio.
    pub library: [LibraryView; 4],

    // ── the edit ──
    pub session: Option<Session>,
    /// A clone of the project a gesture is mutating. `project()` reads it
    /// while it exists; a command replaces it.
    pub echo: Option<Project>,
    /// Stands in for a project when none is open, so every reader has
    /// something to read.
    empty: Project,
    /// Unsaved changes, and the timer that writes them.
    dirty: bool,
    autosave: slint::Timer,
    /// Motion generated by the bulk control in this editing session.
    /// Exact entries generated by effect and transition bulk operations.
    bulk_effects: BulkEffects,
    bulk_transitions: BulkTransitions,
    /// The inspected library effect is deliberately independent of selection.
    effect_selected: Option<String>,
    /// Unsaved per-preset edits; only Save as Default copies these to prefs.
    effect_drafts: HashMap<String, BTreeMap<String, f64>>,

    // ── the bin ──
    pub media: crate::panes::media_bin::MediaBin,
    /// Native C Builder catalog, narration selection and background job status.
    pub cb_generation_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pub cb_pending_used:Option<c_builder_home::PendingUsed>,
    pub cb_home: bool,
    pub cb_playback_preview:Option<c_builder_preview::PreviewSession>,
    pub cb_generated_project: String,
    pub cb_output_folder: String,
    /// Debounced persistence for the C Builder project-name field.
    cb_name_save_timer: slint::Timer,
    pub c_builder: crate::c_builder::State,
    /// Decoded art by media id, and the ids a worker is decoding for.
    pub peaks: HashMap<String, Arc<Pyramid>>,
    /// Filmstrips by media id: the picture, how many frames are in it, one
    /// frame's width and the strip's height, in the picture's own pixels.
    pub strips: HashMap<String, Strip>,
    /// Filmstrips of one cell of a file each, by `window_key`, for the cuts
    /// too short a piece of their footage for the file's strip to show as
    /// more than one frame repeated. See `host::strip_window`.
    pub windows: HashMap<String, Strip>,
    art_pending: HashSet<String>,
    /// Art keys a decode came back empty for: not asked again this
    /// project, or a file that cannot be read would be decoded on every
    /// event.
    art_failed: HashSet<String>,
    /// What the last art scan was for: the document's revision, the
    /// screen, and how much was pending. The scan runs when one of them
    /// changes and is a comparison on the pointer stream between.
    art_stamp: Option<(u64, bool, usize, bool)>,
    /// Media whose proxy has been seen to, this project: `proxy::ensure`
    /// costs two stats of the file, and once is enough.
    proxied: HashSet<String>,
    window_pending: HashSet<String>,
    /// Envelopes, keyed by the things they are computed from. A move
    /// changes none of them, and a publish happens on every frame of one.
    waves: RefCell<HashMap<String, SharedString>>,

    // ── the view ──
    /// The timeline's view: scroll, zoom, tool, and what the lanes know
    /// about a track that the document does not.
    pub lanes: crate::panes::timeline::TimelinePane,
    pub selection: Vec<String>,
    compound_edit_scope: Option<String>,
    pub playhead: f32,
    pub playing: bool,
    transport: slint::Timer,
    /// The phone's lanes carrying on after a finger throws them, and the
    /// beat that moves them while they do; see `panes::glide`.
    coast: crate::panes::glide::Coast,
    glide_beat: slint::Timer,
    /// The preview axis: the instant under the pointer while it crosses the
    /// lanes, which the monitor shows instead of the playhead's. None when
    /// the pointer is elsewhere, or the axis is off, or the cut is playing.
    pub hover: Option<f32>,
    /// Stops the burst of sound a hover with audio plays.
    hover_hush: slint::Timer,
    /// One clip, held for Paste.
    pub clipboard: Vec<Held>,
    /// The monitor: its frame, and the requests for the next.
    pub monitor: crate::panes::monitor::MonitorPane,

    // ── the sheets and menus ──
    pub export: crate::panes::export::ExportPane,
    pub settings: crate::panes::settings::SettingsPane,
    pub relink: crate::panes::relink::RelinkPane,
    /// What the confirmation sheet is asking about, while it is up.
    pub confirm: Option<Confirm>,
    /// The clip whose incoming transition is selected, while no clip is:
    /// a transition is picked on its own, not as part of the clip it rides
    /// into. Read through [`Studio::selected_transition`], which holds it
    /// to an empty clip selection and a clip that still has one.
    pub transition_selected: Option<String>,
    pub open_menu: i32,
    pub menu_bar_token: i32,
    pub menu_target: Option<String>,
    /// The media the bin's menu was opened on, when it was the bin's menu
    /// and not a clip's: the two share one set of rows and one token.
    pub menu_media: Option<String>,
    pub menu_token: i32,
    /// The run of one kind of continuous message being folded into one
    /// line of the activity trail; see `note_activity`.
    activity_burst: Option<crate::panes::Burst>,
    pub toast: ToastState,

    // ── the launch screen ──
    pub on_start: bool,
    pub start: crate::panes::start::StartPane,
    pub recents: Vec<projects::Recent>,
    pub posters: HashMap<String, slint::Image>,
    posters_pending: HashSet<String>,
    /// How long each recent project's timeline runs, in seconds, read on
    /// the poster's worker. A path here has been tried, poster and all,
    /// and is not asked for again until its project is next closed.
    lengths: HashMap<String, Option<f64>>,
    pub project_name: String,

    // ── the workspace ──
    pub dock: Dock,
    /// The dock not showing: the compact one while the window is wide,
    /// the wide one while it is compact. Swapped with `dock` as the
    /// window crosses `COMPACT_WIDTH`, so each keeps its shape.
    pub dock_aside: Dock,
    /// Whether `dock` is the compact one.
    pub compact: bool,
    pub workspace: (f32, f32),
    pub divider_press: Option<(usize, f32, f32)>,
    pub(crate) caption_preview: caption_preview::CaptionPreview,
    pub gesture: Gesture,
    pub drag_ripple: bool,
    pub drag_duplicate: bool,
    pub spacer_mode:bool,
    pub drag_copy_held: bool,
    drag_copy: bool,
    drag_click_deselect: Option<String>,
    drag_request: Option<concat_project::drag_edit::DragRequest>,
    drag_feedback: crate::ui::DragFeedbackData,
    /// The snap lines of a stage move in flight; empty between moves.
    pub stage_guides: Vec<StageGuideData>,
    /// Where the inspector should go, and a count that changes every time
    /// something is applied from the library; see `Editor.inspector-jump-token`.
    pub inspector_jump: (i32, &'static str, &'static str),
    /// Bumped when the library should show its Media page: a file the
    /// editor just made and put in the bin. See `Editor.media-jump-token`.
    pub media_jump: i32,
    /// A look being shown before it is laid down: the filter's id. It is
    /// drawn into the frames the monitor asks for as a layer over the whole
    /// picture, and nowhere else - the timeline does not have it until the
    /// card is double-clicked or its plus pressed, which lays a filter
    /// layer at the playhead.
    audition: Option<String>,
    /// Counts every change to the document. What the flattened clip list
    /// below is keyed on, so a frame of an unchanged document reuses it.
    revision: u64,
    /// Project epoch of an in-flight GUI narration analysis.
    ducking_epoch: Option<u64>,
    /// Stage live bulk edits without autosave, preview or other change side effects.
    production_transaction: bool,
    /// In-memory receipts for this running editor session; revision checks
    /// remain the fail-closed guard after process restart.
    batch_receipts: HashMap<String, (String, String, serde_json::Value)>,
    operation_receipts: HashMap<String, (String, String, serde_json::Value)>,
    /// The last flattening of the document for the monitor - titles
    /// included - and the revision and output size it was made at. Shared
    /// with the monitor by pointer, so it can keep its plan for as long as
    /// the list is the same one.
    flat: Option<(
        u64,
        u32,
        u32,
        std::sync::Arc<Vec<concat_export::ExportClip>>,
    )>,
    /// Preview title plans are built for a small time window, never the
    /// whole timeline. Only one cancellable preparation runs per project.
    flat_window: i64,
    flat_pending: Option<(u64, u32, u32, i64, std::sync::Arc<std::sync::atomic::AtomicBool>)>,
    pending_frame_save: Option<(u64, f32)>,
    /// An inspector commit waiting to land: a knob being dragged commits
    /// on every move, and each commit was a command, an undo of the last,
    /// a rebuild of the mix and a full publish. The commit is held until
    /// the moves pause; the echo shows the value meanwhile.
    commit_pending: bool,
    /// The clip the held commit is for: the one that was selected when the
    /// inspector wrote to the echo. Kept apart from the selection because
    /// the two can come apart before the commit lands - a press on the
    /// lanes' floor blurs a title's text box, which holds the commit, and
    /// then clears the selection on the release - and a commit that looked
    /// the clip up in the selection at landing time found nothing and
    /// dropped the words with the echo.
    /// The clips the echo was written for; see `commit_now`. Several when
    /// the inspector edits every selected title at once.
    commit_targets: Vec<String>,
    commit_timer: slint::Timer,
    /// What the catalogue shelves were last built from; while nothing in
    /// it changes the shelves are not rebuilt.
    shelf_stamp: std::cell::RefCell<Option<ShelfStamp>>,
    /// Every card still on the shelves, by package id, loaded once - an
    /// author's own `preview.png`, else the card drawn for the package -
    /// and kept: the shelves are rebuilt on every publish and a picture
    /// read from disk each time would be the slowest thing in the window.
    /// A card not drawn yet is kept as no picture until it arrives.
    look_art: std::cell::RefCell<HashMap<String, slint::Image>>,
    /// Where each picture package's card is kept, by package id; see
    /// `concat_host::cards`. Planned whenever the catalogue loads.
    card_paths: HashMap<String, std::path::PathBuf>,
    /// How many cards have arrived since the window opened: part of the
    /// shelf stamp, so a card that lands rebuilds the shelves.
    cards_drawn: u64,
    /// Whether cards are being drawn, and whether the catalogue changed
    /// while they were, which makes for another round when this one ends.
    cards_busy: bool,
    cards_again: bool,
    /// The watch on the user's effects folder: a poll every couple of
    /// seconds of what is in it, cheaper than a file-system watcher and
    /// one dependency fewer, at a cost nobody will notice.
    packages_watch: slint::Timer,
    /// The folder as it was when the catalogue was last built, and, once
    /// a change has been seen, the folder as it was at that sight: the
    /// catalogue is rebuilt only when two polls agree, so a package still
    /// being copied in is not loaded half-way.
    packages_seen: u64,
    packages_pending: Option<u64>,
    /// The last inspector commit: what it changed and when. A control that
    /// is dragged commits on every move, and each of those would be an undo
    /// step of its own; a commit that changes the same thing as the last
    /// one, within a moment of it, replaces it in the history instead.
    last_commit: Option<(String, std::time::Instant)>,
    /// Each title's painted block in frame pixels, by clip id, as of the
    /// last time the monitor asked for a frame. What the stage box for a
    /// text clip is drawn from; see `footprint`.
    /// Per text clip: the painted block's size in frame pixels, and its
    /// centre's offset from the clip's centre - see `TitleClip::offset`.
    #[allow(clippy::type_complexity)]
    pub title_blocks: HashMap<String, ((u32, u32), (i32, i32))>,
    pub drop: Option<DropPlan>,
    pub project_sheet: crate::panes::project::ProjectPane,
    pub captions: crate::panes::captions::CaptionsPane,
    pub speech: crate::panes::speech::SpeechPane,
    /// The library's Audio page: the user's own sounds.
    pub sounds: crate::panes::sounds::SoundsPane,
    /// A file from the library lent the monitor and the speakers; see
    /// `crate::source`.
    pub source: Option<crate::source::Source>,
    /// The VU meters' feed; see `crate::meters`.
    pub meters: crate::meters::MeterFeed,
    /// The voiceover take, while one runs.
    pub voiceover: crate::panes::voiceover::VoiceoverPane,
    /// Every speaker the voice engine offers, in its own order.
    /// The looks the Text page offers; see `presets`.
    pub text_presets: Vec<TextPreset>,
    /// The fonts in the app's own folder - imported from the Text
    /// inspector, or brought by a preset - as (family, file), read once at
    /// start and added to as files come in. Offered to every title; a
    /// project a title is set in one of them registers the file so the
    /// painter finds it. See `presets::installed_fonts`.
    pub installed_fonts: Vec<(String, String)>,
    /// The families the machine has, found on a worker after the window is
    /// up - the system's fonts take a moment to read - and empty until then.
    pub system_fonts: Vec<String>,
    /// A fingerprint of what `font_families` was last published from, so
    /// a publish that changes none of it leaves the picker's list alone.
    fonts_published: std::cell::Cell<Option<u64>>,
    /// What the font picker's search box holds.
    pub font_query: String,
    /// The families and the query the search's matches were last
    /// published from, hashed.
    font_search_published: std::cell::Cell<Option<u64>>,

    /// The languages Settings › General offers, in its order; see `i18n`.
    pub languages: Vec<i18n::Language>,

    // ── cutouts ──
    /// The brush a custom cutout paints with: a row of `BRUSHES`.
    pub brush: usize,
    /// The brush's diameter, as a fraction of the picture's width.
    pub brush_size: f64,
    /// Whether a press on the stage paints the selected custom cutout
    /// rather than moving the picture.
    pub painting: bool,
    /// The mask analyses running, by media id, and how far each has got.
    cutout_jobs: HashMap<String, (bool, f32)>,
    /// The stabilization analyses running, by media id, and how far each
    /// has got. One at a time, like the masks.
    stabilize_jobs: HashMap<String, f32>,
    /// Media whose stabilization was turned on anew, so an analysis the
    /// app died in last time is tried again rather than skipped.
    stabilize_retry: HashSet<String>,
    /// Enhance at work, by clip id: whether the model is still
    /// downloading, and how far along. One at a time, like every long job.
    enhance_jobs: HashMap<String, (bool, f32)>,
    /// The Enhance section's Size, in times larger, 0 for Auto, and its
    /// Strength, 0 to 1. The window's rather than a clip's: they are what
    /// the next run is made with, carried from clip to clip the way a
    /// tool's settings are, and a copy already made is named by its own;
    /// see `concat_host::enhance::target_for`.
    enhance_size: u32,
    enhance_strength: f32,
    /// The last preview of a frame through the model, while the clip it
    /// was made for is the one in the inspector.
    enhance_preview: Option<EnhancePreview>,
    /// A preview being made, for the clip by this id: whether the model is
    /// still downloading, and how far along.
    enhance_previewing: Option<(String, bool, f32)>,
    /// Clips whose Enhance section is ticked but that have no copy yet: the
    /// tick only turns the section on, so it needs somewhere to live until
    /// a run leaves a copy, whose link then holds it. The window's, not
    /// the project's: a tick with nothing made is not worth an undo step.
    enhance_ticked: HashSet<String>,
    /// Reverse writing a clip's backwards copy, by clip: how far along.
    reverse_jobs: HashMap<String, f32>,
    /// A selection being rendered into one clip, with its own cancel flag.
    merge_job: Option<MergeJob>,
    /// The smart stroke being read, by the same name, while one is.
    region_job: Option<String>,
    /// The last smart stroke as the stage drew it, kept on screen from the
    /// release until the model has read what was under it, so the paint
    /// does not vanish before its answer arrives.
    pending_stroke: Option<(String, f32, bool)>,
    /// Cutouts and smart strokes the app died working on, by their masks'
    /// folder: not started again by themselves, and said once a session.
    tripped_strokes: HashSet<std::path::PathBuf>,
}

// ── conversions between the document and the window ─────────────────────

/// The key a media item's art is kept under: the media id for its pictures
/// and its default stream's waveform, and the id with the stream for the
/// waveform of another stream a clip plays. Peaks and pending jobs share it.
fn art_key(media_id: &str, stream: Option<u32>) -> String {
    match stream {
        None => media_id.to_owned(),
        Some(index) => format!("{media_id}#{index}"),
    }
}

/// One audio track's row in the Audio panel's list: the name the file gave
/// it or its number, and its channel layout.
fn audio_track_label(track: &model::AudioTrack, position: usize) -> String {
    let name = if track.title.is_empty() {
        tf("studio.track", &[&(position + 1)])
    } else {
        track.title.clone()
    };
    let layout = match track.channels {
        1 => t("studio.mono"),
        2 => t("studio.stereo"),
        channels => tf("studio.channels", &[&channels]),
    };
    format!("{name} · {layout}")
}

fn kind_of(clip: &Clip) -> ClipKind {
    match clip.kind {
        model::ClipKind::Video => ClipKind::Video,
        model::ClipKind::Audio => ClipKind::Audio,
        model::ClipKind::Image => ClipKind::Image,
        model::ClipKind::Text => ClipKind::Text,
        model::ClipKind::Layer => ClipKind::Filter,
        model::ClipKind::Shape => ClipKind::Shape,
    }
}

fn align_of(align: TextAlign) -> TextAlignment {
    match align {
        TextAlign::Left => TextAlignment::Left,
        TextAlign::Center => TextAlignment::Center,
        TextAlign::Right => TextAlignment::Right,
    }
}

/// A title as it is first placed: the embedded face, centred, white.
fn new_title_style(prefs: &crate::prefs::Preferences) -> TextStyle {
    // The look a title was kept as, when one was (see
    // `Studio::use_title_style_for_new`); the bundled face otherwise.
    let base = prefs
        .title_style
        .as_ref()
        .filter(|_| !cfg!(windows))
        .cloned()
        .unwrap_or_else(|| TextStyle {
            font_family: "Hanken Grotesk".to_owned(),
            font_weight: 600.0,
            ..TextStyle::default()
        });
    TextStyle {
        content: if cfg!(windows) {
            t("captions.newCaption")
        } else {
            "New title".to_owned()
        },
        ..base
    }
}

/// The card a package shows on a shelf: an author's own still from the
/// package's folder, else the card drawn for it by its own shader; read
/// once and kept.
fn package_art(
    package: &concat_effects::catalogue::Package,
    look_art: &std::cell::RefCell<HashMap<String, slint::Image>>,
    card_paths: &HashMap<String, std::path::PathBuf>,
) -> slint::Image {
    let id = package.id();
    look_art
        .borrow_mut()
        .entry(id.to_owned())
        .or_insert_with(|| {
            package
                .folder
                .as_deref()
                .and_then(|folder| slint::Image::load_from_path(&folder.join("preview.png")).ok())
                .or_else(|| {
                    let card = card_paths.get(id)?;
                    slint::Image::load_from_path(card).ok()
                })
                .unwrap_or_default()
        })
        .clone()
}

/// A native table-based look, excluded from the ordinary Filters shelf.
fn is_lut(package: &concat_effects::catalogue::Package) -> bool {
    package.kind() == PackageKind::Filter && package.lut().is_some()
}

/// The native packages with equivalent implementations in the hybrid worker.
fn gpu_catalogue_ids(category: &str) -> &[serde_json::Value] {
    static PROFILE: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
    let profile = PROFILE.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../../../../../cloud_render/scenebuilder/hybrid/gpu_ui_capabilities.json"
        ))
        .expect("GPU compatibility catalogue must be valid JSON")
    });
    profile[category].as_array().map_or(&[], Vec::as_slice)
}

fn gpu_catalogue_has(category: &str, id: &str) -> bool {
    gpu_catalogue_ids(category)
        .iter()
        .any(|item| item.as_str() == Some(id))
}

/// One kind's shelves for the inspector: the shelf labels, in catalogue
/// order, and every package on them with the index of its shelf. Only the
/// packages `keep` takes are shelved at all.
fn shelves(
    kind: PackageKind,
    view: &LibraryView,
    favourites: &[String],
    look_art: &std::cell::RefCell<HashMap<String, slint::Image>>,
    card_paths: &HashMap<String, std::path::PathBuf>,
    keep: impl Fn(&concat_effects::catalogue::Package) -> bool,
) -> (Vec<SharedString>, Vec<CatalogueEntryData>) {
    let mut groups: Vec<String> = Vec::new();
    let mut entries = Vec::new();
    let query = view.query.trim().to_lowercase();
    for package in Catalogue::builtin().of_kind(kind) {
        let meta = &package.manifest.effect;
        // The colour panel's own package: every picture clip can carry it,
        // and it has a tab, not a shelf.
        if meta.id == ADJUST_ID || !keep(package) {
            continue;
        }
        let category = if meta.category.is_empty() {
            "Other".to_owned()
        } else {
            meta.category.clone()
        };
        // Shelf and package names come from the manifests in English and
        // are looked up like any other string, so a locale can carry them.
        let group = match groups.iter().position(|held| *held == category) {
            Some(index) => index,
            None => {
                groups.push(category.clone());
                groups.len() - 1
            }
        };
        // The shelves are built from every package and only the entries are
        // narrowed: a strip that lost a segment because a search matched
        // nothing on it would move under the pointer as you typed.
        let name = meta.name.clone();
        let description = meta.description.clone();
        let starred = favourites.iter().any(|held| held == &meta.id);
        let matches_query = query.is_empty()
            || name.to_lowercase().contains(&query)
            || description.to_lowercase().contains(&query);
        let shown = if kind == PackageKind::Effect && view.category.starts_with("Effects:") {
            let family = match view.category.as_str() {
                "Effects:Particles" => meta.category == "Particles",
                "Effects:Favorites" => starred,
                _ => meta.category != "Particles",
            };
            family && matches_query
        } else if view.favourites {
            starred && matches_query
        } else if !query.is_empty() {
            matches_query
        } else if !view.category.is_empty() {
            package.matches_category(&view.category)
        } else if view.group >= 0 {
            group as i32 == view.group
        } else {
            true
        };
        if !shown {
            continue;
        }
        let art = package_art(package, look_art, card_paths);
        entries.push(CatalogueEntryData {
            id: meta.id.as_str().into(),
            name: name.into(),
            category: category.as_str().into(),
            group: group as i32,
            description: description.into(),
            favourite: starred,
            tags: String::new().into(),
            user_tags: String::new().into(),
            art,
        });
    }
    (
        groups.into_iter().map(SharedString::from).collect(),
        entries,
    )
}

/// How a manifest's unit is read out. Anything the inspector has no words
/// for is a plain number.
fn format_of(unit: &str) -> ParamFormat {
    match unit.trim() {
        "%" => ParamFormat::Percent,
        "dB" => ParamFormat::Decibels,
        "Hz" => ParamFormat::Hertz,
        "s" => ParamFormat::Seconds,
        "ms" => ParamFormat::Millis,
        "st" => ParamFormat::Pitch,
        "K" => ParamFormat::Kelvin,
        "EV" => ParamFormat::Stops,
        "°" => ParamFormat::Degrees,
        "x" => ParamFormat::Rate,
        _ => ParamFormat::Plain,
    }
}

/// What a batch of inspector commands touches, as a string two commits can
/// be compared by: the variant names, and for a patch the fields it sets.
fn commit_key(commands: &[Command]) -> String {
    commands
        .iter()
        .map(|command| match command {
            Command::SetClipTransform { .. } => "transform".to_owned(),
            Command::SetClipCutout { .. } => "cutout".to_owned(),
            Command::SetClipSpeed { .. } => "speed".to_owned(),
            Command::SetClipSpeedCurve { .. } => "curve".to_owned(),
            Command::UpdateClip { patch, .. } => {
                let mut fields = Vec::new();
                if patch.name.is_some() {
                    fields.push("name");
                }
                if patch.volume.is_some() {
                    fields.push("volume");
                }
                if patch.fade_in.is_some() {
                    fields.push("fade_in");
                }
                if patch.fade_out.is_some() {
                    fields.push("fade_out");
                }
                if patch.opacity.is_some() {
                    fields.push("opacity");
                }
                if patch.text.is_some() {
                    fields.push("text");
                }
                if patch.video_effects.is_some() {
                    fields.push("video_effects");
                }
                if patch.filters.is_some() {
                    fields.push("filters");
                }
                if patch.crop.is_some() {
                    fields.push("crop");
                }
                format!("patch:{}", fields.join("+"))
            }
            _ => "other".to_owned(),
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// The field a keyable property is set through - the inverse of
/// `Studio::key_property_of`, for handing a row back to the panel.
fn key_field_of(property: model::KeyProperty) -> ClipField {
    match property {
        model::KeyProperty::Scale => ClipField::Scale,
        model::KeyProperty::OffsetX => ClipField::OffsetX,
        model::KeyProperty::OffsetY => ClipField::OffsetY,
        model::KeyProperty::Rotation => ClipField::Rotation,
        model::KeyProperty::Opacity => ClipField::Opacity,
        model::KeyProperty::Volume => ClipField::Volume,
        model::KeyProperty::MaskX => ClipField::MaskX,
        model::KeyProperty::MaskY => ClipField::MaskY,
        model::KeyProperty::MaskWidth => ClipField::MaskWidth,
        model::KeyProperty::MaskHeight => ClipField::MaskHeight,
        model::KeyProperty::MaskRotation => ClipField::MaskRotation,
        model::KeyProperty::MaskRoundness => ClipField::MaskRoundness,
        model::KeyProperty::MaskFeather => ClipField::MaskFeather,
        model::KeyProperty::MaskExpansion => ClipField::MaskExpansion,
        model::KeyProperty::MaskOpacity => ClipField::MaskOpacity,
    }
}

/// What the catalogue shelves are a function of; see `Studio::shelf_stamp`.
#[derive(PartialEq)]
struct ShelfStamp {
    catalogue: usize,
    cards: u64,
    lang: String,
    views: Vec<(String, i32, bool, String)>,
    favourites: Vec<String>,
}

/// The built-in colour package's id; see `adjust_rows` and `Studio::adjust_set`.
const ADJUST_ID: &str = "concat.adjust";

/// The kinds the colour panel grades: a picture, and a layer, which grades
/// everything beneath it - an adjustment layer is a layer whose chain
/// starts with the panel's own package.
fn graded(kind: model::ClipKind) -> bool {
    kind.is_visual() || kind == model::ClipKind::Layer
}

/// The ease a key put on at `at` inherits: that of whichever key it joins
/// behind, so laying a run of keys down does not alternate between shapes.
/// The first key on a parameter has nothing to inherit and gets the
/// straight line.
fn ease_before(keys: &[model::ParamKey], at: f64) -> model::KeyEase {
    keys.iter()
        .rev()
        .find(|key| key.at < at)
        .map_or(model::KeyEase::LINEAR, |key| key.ease)
}

/// The playhead's place in `clip`, `0..=1`, held to its ends: where a keyed
/// property is shown and written from. `Studio::key_point` is the same
/// without the clamp, for the diamonds, which must not land a key on an end
/// nobody aimed at.
fn place_in(clip: &Clip, playhead: f32) -> f64 {
    if clip.duration <= 0.0 {
        return 0.0;
    }
    ((f64::from(playhead) - clip.start) / clip.duration).clamp(0.0, 1.0)
}

/// What a keyable property is worth on screen: its constant, or once it
/// carries keys, its ride's value at `at`.
fn shown(clip: &Clip, property: model::KeyProperty, at: f64) -> f64 {
    if clip.is_keyed(property) {
        clip.value_at(property, at)
    } else {
        clip.constant(property)
    }
}

/// A keyable property's value in the knob's units: the model's, except
/// the level, which the knob shows in decibels and the clip holds as gain.
fn knob_value(property: model::KeyProperty, value: f64) -> f64 {
    match property {
        model::KeyProperty::Volume => {
            if value <= 0.001 {
                -60.0
            } else {
                (20.0 * value.log10()).clamp(-60.0, 24.0)
            }
        }
        _ => value,
    }
}

/// The reverse of [`knob_value`]: a knob's number as the model holds it.
fn model_value(property: model::KeyProperty, knob: f64) -> f64 {
    match property {
        model::KeyProperty::Volume => {
            if knob <= -60.0 {
                0.0
            } else {
                10f64.powf(knob / 20.0)
            }
        }
        _ => knob,
    }
}

/// The range a keyable knob runs over, in the knob's units: what the
/// curve view's height spans. The same numbers as the inspector's rows.
fn knob_range(property: model::KeyProperty) -> (f64, f64) {
    match property {
        model::KeyProperty::Scale => (0.05, 8.0),
        model::KeyProperty::OffsetX | model::KeyProperty::OffsetY => (-1.0, 1.0),
        model::KeyProperty::Rotation => (-180.0, 180.0),
        model::KeyProperty::Opacity => (0.0, 1.0),
        model::KeyProperty::Volume => (-60.0, 24.0),
        model::KeyProperty::MaskX | model::KeyProperty::MaskY => (-model::ClipMask::MAX_OFFSET, model::ClipMask::MAX_OFFSET),
        model::KeyProperty::MaskWidth | model::KeyProperty::MaskHeight => (0.01, 4.0),
        model::KeyProperty::MaskRotation => (-180.0, 180.0),
        model::KeyProperty::MaskRoundness | model::KeyProperty::MaskFeather | model::KeyProperty::MaskOpacity => (0.0, 1.0),
        model::KeyProperty::MaskExpansion => (-1.0, 1.0),
    }
}

/// The keyable property a batch edits relative to the first clip, for the
/// fields that place a picture; None for every field a batch sets outright.
fn relative_property(field: ClipField) -> Option<model::KeyProperty> {
    match field {
        ClipField::OffsetX => Some(model::KeyProperty::OffsetX),
        ClipField::OffsetY => Some(model::KeyProperty::OffsetY),
        ClipField::Rotation => Some(model::KeyProperty::Rotation),
        ClipField::Scale => Some(model::KeyProperty::Scale),
        _ => None,
    }
}

/// What a batch's knob means for one of its clips. The knob shows the
/// first clip's value, `reference`, and the others keep their distance
/// from it: a position or a turn moves by the amount the knob moved, a
/// scale by the factor, so a row of titles slides together rather than
/// landing on one spot. The first clip itself lands on the knob's value.
fn batch_value(field: ClipField, value: f64, reference: f64, current: f64) -> f64 {
    match field {
        ClipField::OffsetX | ClipField::OffsetY | ClipField::Rotation => {
            current + (value - reference)
        }
        ClipField::Scale if reference > 0.0 => current * (value / reference),
        _ => value,
    }
}

/// Writes a keyable property the way the person means it: the constant
/// while the property has no keys, and once it rides, the key at `at` -
/// put on if there was none, with the ease of the key behind it. The engine
/// stops reading the constant the moment a property is keyed, so a knob or
/// a stage drag that wrote it would change nothing on screen.
fn write_keyable(clip: &mut Clip, property: model::KeyProperty, value: f64, at: f64) {
    if clip.is_keyed(property) {
        let ease = clip
            .keys_on(property)
            .rfind(|key| key.at < at)
            .map_or(model::KeyEase::LINEAR, |key| key.ease);
        clip.set_key(property, at, value, ease);
        return;
    }
    match property {
        model::KeyProperty::Scale => clip.scale = value,
        model::KeyProperty::OffsetX => clip.offset_x = value,
        model::KeyProperty::OffsetY => clip.offset_y = value,
        model::KeyProperty::Rotation => clip.rotation = value,
        model::KeyProperty::Opacity => clip.opacity = value,
        model::KeyProperty::Volume => clip.volume = value,
        // The mask's numbers are the mask's; a number turned on a clip
        // with none puts one on, the shape a new one starts as.
        mask => clip
            .mask
            .get_or_insert_with(model::ClipMask::default)
            .set(mask, value),
    }
}

/// A command as the activity trail names it: its kind, and for a batch
/// the kinds inside it. Never its contents - a patch carries a title's
/// words - which is what keeps a line a line.
fn command_name(command: &Command) -> String {
    if let Command::Batch { commands } = command {
        let inside: Vec<String> = commands.iter().map(command_name).collect();
        return format!("Batch[{}]", inside.join(", "));
    }
    let text = format!("{command:?}");
    text.chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect()
}

/// The commands that turn `before` into `after`, clip `id` as the echo
/// left it against the document's: a transform, a cutout, a
/// stabilization, a speed, the
/// keys, and one patch for everything else that differs. Empty when
/// nothing does.
fn clip_commands(id: &str, before: &Clip, after: &Clip) -> Vec<Command> {
    let mut commands = Vec::new();
    if after.scale != before.scale
        || after.offset_x != before.offset_x
        || after.offset_y != before.offset_y
        || after.rotation != before.rotation
        || after.stretch_x != before.stretch_x
        || after.stretch_y != before.stretch_y
    {
        commands.push(Command::SetClipTransform {
            clip_id: id.to_owned(),
            scale: Some(after.scale),
            offset_x: Some(after.offset_x),
            offset_y: Some(after.offset_y),
            rotation: Some(after.rotation),
            stretch_x: Some(after.stretch_x),
            stretch_y: Some(after.stretch_y),
        });
    }
    if after.cutout != before.cutout {
        commands.push(Command::SetClipCutout {
            clip_id: id.to_owned(),
            cutout: after.cutout.clone(),
        });
    }
    if after.stabilize != before.stabilize {
        commands.push(Command::SetClipStabilize {
            clip_id: id.to_owned(),
            stabilize: after.stabilize,
        });
    }
    if after.speed != before.speed {
        commands.push(Command::SetClipSpeed {
            clip_id: id.to_owned(),
            speed: after.speed,
        });
    }
    let mut patch = ClipPatch::default();
    if after.name != before.name {
        patch.name = Some(after.name.clone());
    }
    if after.volume != before.volume {
        patch.volume = Some(after.volume);
    }
    if after.fade_in != before.fade_in {
        patch.fade_in = Some(after.fade_in);
    }
    if after.fade_out != before.fade_out {
        patch.fade_out = Some(after.fade_out);
    }
    if after.opacity != before.opacity {
        patch.opacity = Some(after.opacity);
    }
    if after.preserve_pitch != before.preserve_pitch {
        patch.preserve_pitch = Some(after.preserve_pitch);
    }
    if after.audio_stream != before.audio_stream {
        patch.audio_stream = Some(after.audio_stream);
    }
    if after.flip_h != before.flip_h {
        patch.flip_h = Some(after.flip_h);
    }
    if after.flip_v != before.flip_v {
        patch.flip_v = Some(after.flip_v);
    }
    if after.blend != before.blend {
        patch.blend = Some(if after.blend.is_empty() {
            "normal".to_owned()
        } else {
            after.blend.clone()
        });
    }
    if after.crop != before.crop {
        patch.crop = Some(after.crop);
    }
    if after.mask != before.mask {
        patch.mask = Some(after.mask);
    }
    commands.extend(key_commands(id, before, after));
    if after.text != before.text {
        patch.text = Some(after.text.clone());
    }
    if after.video_effects != before.video_effects {
        patch.video_effects = Some(after.video_effects.clone());
    }
    if after.filters != before.filters {
        patch.filters = Some(after.filters.clone());
    }
    if patch != ClipPatch::default() {
        commands.push(Command::UpdateClip {
            clip_id: id.to_owned(),
            patch,
        });
    }
    commands
}

/// The commands that turn `before`'s keys into `after`'s: a `SetClipKey`
/// for every key added or changed, a `ClearClipKey` for every key gone.
/// Two keys within a hair of each other are the same key.
fn key_commands(clip_id: &str, before: &Clip, after: &Clip) -> Vec<Command> {
    let near = |a: f64, b: f64| (a - b).abs() <= model::KEY_EPSILON;
    let mut commands = Vec::new();
    for property in model::KeyProperty::ALL {
        for key in after.keys_on(property) {
            let unchanged = before
                .keys_on(property)
                .any(|old| near(old.at, key.at) && old.value == key.value && old.ease == key.ease);
            if !unchanged {
                commands.push(Command::SetClipKey {
                    clip_id: clip_id.to_owned(),
                    property,
                    at: key.at,
                    value: key.value,
                    ease: key.ease,
                });
            }
        }
        for old in before.keys_on(property) {
            if !after.keys_on(property).any(|key| near(old.at, key.at)) {
                commands.push(Command::ClearClipKey {
                    clip_id: clip_id.to_owned(),
                    property,
                    at: old.at,
                });
            }
        }
    }
    commands
}

/// The colour panel's rows: the adjust package's parameters, at the values
/// the clip's chain holds or at the defaults when the clip carries none.
/// Every one can be keyed; `at` is the playhead's place in the clip, `0..=1`,
/// or None when it is outside - a keyed knob then shows its ride's value
/// there, and its cluster says whether a key sits under the playhead.
fn adjust_rows(chain: &[AppliedFilter], at: Option<f64>) -> Vec<AppliedParamData> {
    let Some(package) = Catalogue::builtin().get(ADJUST_ID) else {
        return Vec::new();
    };
    let held = chain.iter().find(|entry| entry.id == ADJUST_ID);
    package
        .manifest
        .params
        .iter()
        // The wheels and curves are drawn by widgets of their own.
        .filter(|param| !param.kind.is_compound() && (package.id()!="concat.animation-motion-blur" || param.key=="strength"))
        .map(|param| {
            let keyed = held.is_some_and(|entry| entry.is_keyed(&param.key));
            let (here, prev, next) = match (held, at) {
                (Some(entry), Some(at)) if keyed => {
                    let (prev, next) = entry.keys_around(&param.key, at);
                    (
                        entry.key_at(&param.key, at).is_some(),
                        prev.is_some(),
                        next.is_some(),
                    )
                }
                _ => (false, false, false),
            };
            let value = match (held, at) {
                (Some(entry), Some(at)) => entry.value_at(&param.key, at, param.default),
                (Some(entry), None) => entry
                    .params
                    .get(&param.key)
                    .copied()
                    .unwrap_or(param.default),
                (None, _) => param.default,
            };
            AppliedParamData {
                entry: -1,
                key: param.key.as_str().into(),
                label: param.label.as_str().into(),
                group: param.group.as_str().into(),
                unit: param.unit.as_str().into(),
                min: param.min as f32,
                max: param.max as f32,
                step: if param.step > 0.0 {
                    param.step as f32
                } else {
                    ((param.max - param.min) / 200.0) as f32
                },
                default_value: param.default as f32,
                value: value as f32,
                fmt: format_of(&param.unit),
                keyable: true,
                keyed,
                here,
                prev,
                next,
            }
        })
        .collect()
}

/// A colour knob's value as the document holds it: RGBA packed into one
/// number, red in the top byte, as the shader unpacks it.
fn packed(colour: slint::Color) -> f64 {
    let bytes = [colour.red(), colour.green(), colour.blue(), colour.alpha()];
    f64::from(u32::from_be_bytes(bytes))
}

/// The colour a knob's packed number holds.
fn unpacked(value: f64) -> slint::Color {
    let [r, g, b, a] = (value.clamp(0.0, f64::from(u32::MAX)) as u32).to_be_bytes();
    slint::Color::from_argb_u8(a, r, g, b)
}

// Browser-only allowlist: the manifests and applied clip controls retain all
// renderer parameters, including hidden authored values and random seeds.
fn particle_browser_param_visible(id: &str, key: &str) -> bool {
    match key {
        "density" | "size" | "speed" | "opacity" | "scope" | "blend_mode" => true,
        "twinkle" => id == "concat.particles-stars",
        "glow" => matches!(id,
            "concat.particles-gold-sparkles" | "concat.particles-embers" |
            "concat.particles-fireflies" | "concat.particles-light-leaks"),
        "direction" => matches!(id,
            "concat.particles-rain" | "concat.particles-shooting-stars"),
        _ => false,
    }
}

const PARTICLE_BROWSER_RGB: &str = "particle-browser-rgb";
const PARTICLE_BROWSER_RGB_KEYS: [&str; 3] = ["red", "green", "blue"];

/// A chain's colour knobs, a row each, holding the document's colour or
/// the default.
fn chain_colours(chain: &[AppliedFilter]) -> Vec<ColourKnobData> {
    let catalogue = Catalogue::builtin();
    chain
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let package = catalogue
                .packages()
                .find(|package| package.answers_to(&entry.id))?;
            Some((index, entry, package))
        })
        .flat_map(|(index, entry, package)| {
            package
                .manifest
                .params
                .iter()
                .filter(|param| param.kind == ParamType::Color)
                .map(move |param| ColourKnobData {
                    entry: index as i32,
                    key: param.key.as_str().into(),
                    label: param.label.as_str().into(),
                    value: unpacked(
                        entry
                            .params
                            .get(&param.key)
                            .copied()
                            .unwrap_or(param.default),
                    ),
                })
        })
        .collect()
}

/// A chain as the inspector's stack draws it: one row per link, and one per
/// knob its package declares, holding the document's value or the default.
/// A link no package answers to keeps its row - so it can be removed - and
/// gets no knobs.
fn chain_rows(chain: &[AppliedFilter]) -> (Vec<AppliedEntryData>, Vec<AppliedParamData>) {
    let catalogue = Catalogue::builtin();
    let mut rows = Vec::new();
    let mut knobs = Vec::new();
    for (index, entry) in chain.iter().enumerate() {
        let package = catalogue
            .packages()
            .find(|package| package.answers_to(&entry.id));
        rows.push(AppliedEntryData {
            id: entry.id.as_str().into(),
            name: package
                .map(|package| package.manifest.effect.name.clone())
                .unwrap_or_else(|| label_of(&entry.id))
                .into(),
            on: entry.enabled,
            known: package.is_some(),
        });
        let Some(package) = package else { continue };
        // The adjust link shows as a link - it can be bypassed or removed
        // here - but its knobs are the Adjust tab's, not the chain's.
        if package.id() == ADJUST_ID
            || (cfg!(windows) && !gpu_catalogue_has("video_effects", &entry.id))
        {
            continue;
        }
        // Every filter has an intensity whether or not it says so: the one
        // slider a look is expected to have. First, above the look's own.
        if package.kind() == PackageKind::Filter {
            knobs.push(AppliedParamData {
                entry: index as i32,
                key: concat_effects::catalogue::INTENSITY.into(),
                label: t("studio.intensity").into(),
                group: "".into(),
                unit: "%".into(),
                min: 0.0,
                max: 100.0,
                step: 1.0,
                default_value: 100.0,
                value: entry
                    .params
                    .get(concat_effects::catalogue::INTENSITY)
                    .copied()
                    .unwrap_or(100.0) as f32,
                fmt: ParamFormat::Percent,
                keyable: false,
                keyed: false,
                here: false,
                prev: false,
                next: false,
            });
        }
        // A colour is a swatch of its own (see `chain_colours`), and a wheel
        // or a curve is drawn apart (see `chain_grading`).
        for param in package
            .manifest
            .params
            .iter()
            .filter(|param| !param.kind.is_compound() && param.kind != ParamType::Color
                && (package.id()!="concat.animation-motion-blur" || param.key=="strength"))
        {
            let step = if param.step > 0.0 {
                param.step
            } else {
                (param.max - param.min) / 200.0
            };
            knobs.push(AppliedParamData {
                entry: index as i32,
                key: param.key.as_str().into(),
                label: param.label.as_str().into(),
                group: "".into(),
                unit: param.unit.as_str().into(),
                min: param.min as f32,
                max: param.max as f32,
                step: step as f32,
                default_value: param.default as f32,
                value: entry
                    .params
                    .get(&param.key)
                    .copied()
                    .unwrap_or(param.default) as f32,
                fmt: format_of(&param.unit),
                keyable: false,
                keyed: false,
                here: false,
                prev: false,
                next: false,
            });
        }
    }
    (rows, knobs)
}

/// A link's wheels and curves as the inspector draws them: the values the
/// link holds, or the defaults when there is no link yet. `entry` is its
/// index in the chain, -1 for the Adjust panel; `keys` is the playhead's
/// place in the clip when the wheels can carry keys - Some(None) when it is
/// outside - and None when they cannot.
fn grading_rows(
    package: &concat_effects::Package,
    link: Option<&AppliedFilter>,
    entry: i32,
    keys: Option<Option<f64>>,
) -> (Vec<WheelData>, Vec<(CurveData, Vec<CurvePointData>)>) {
    let empty = std::collections::BTreeMap::new();
    let params = link.map_or(&empty, |link| &link.params);
    let mut wheels = Vec::new();
    let mut curves = Vec::new();
    for param in &package.manifest.params {
        match param.kind {
            ParamType::Wheel => {
                let [x, y, m] = grading::wheel_keys(&param.key);
                let at = keys.flatten();
                let value = |name: &str, fallback: f64| match (link, at) {
                    (Some(link), Some(at)) => link.value_at(name, at, fallback),
                    _ => params.get(name).copied().unwrap_or(fallback),
                };
                let keyed = link.is_some_and(|link| link.is_keyed(&m));
                let (here, prev, next) = match (link, at) {
                    (Some(link), Some(at)) if keyed => {
                        let (prev, next) = link.keys_around(&m, at);
                        (
                            link.key_at(&m, at).is_some(),
                            prev.is_some(),
                            next.is_some(),
                        )
                    }
                    _ => (false, false, false),
                };
                wheels.push(WheelData {
                    entry,
                    key: param.key.as_str().into(),
                    label: param.label.as_str().into(),
                    group: param.group.as_str().into(),
                    x: value(&x, 0.0) as f32,
                    y: value(&y, 0.0) as f32,
                    master: value(&m, param.default) as f32,
                    min: param.min as f32,
                    max: param.max as f32,
                    default_value: param.default as f32,
                    keyable: keys.is_some(),
                    keyed,
                    here,
                    prev,
                    next,
                });
            }
            ParamType::Curve => {
                let points: Vec<CurvePointData> = grading::stored_points(params, &param.key)
                    .into_iter()
                    .map(|(index, x, y)| CurvePointData {
                        index: index as i32,
                        x: x as f32,
                        y: y as f32,
                    })
                    .collect();
                curves.push((
                    CurveData {
                        entry,
                        key: param.key.as_str().into(),
                        label: param.label.as_str().into(),
                        group: param.group.as_str().into(),
                        points: ModelRc::default(),
                        path: grading::curve_path(params, &param.key).into(),
                    },
                    points,
                ));
            }
            _ => {}
        }
    }
    (wheels, curves)
}

/// Every link's wheels and curves in a chain, for the stack.
fn chain_grading(
    chain: &[AppliedFilter],
) -> (Vec<WheelData>, Vec<(CurveData, Vec<CurvePointData>)>) {
    let catalogue = Catalogue::builtin();
    let mut wheels = Vec::new();
    let mut curves = Vec::new();
    for (index, link) in chain.iter().enumerate() {
        let Some(package) = catalogue
            .packages()
            .find(|package| package.answers_to(&link.id))
        else {
            continue;
        };
        if package.id() == ADJUST_ID {
            continue;
        }
        let (more_wheels, more_curves) = grading_rows(package, Some(link), index as i32, None);
        wheels.extend(more_wheels);
        curves.extend(more_curves);
    }
    (wheels, curves)
}

/// The document keys an Adjust knob is keyed under, with what each is worth
/// with no key: a wheel's three - named by the wheel or by any of its own -
/// else the knob's own.
fn adjust_key_names(key: &str) -> Vec<(String, f64)> {
    let Some(package) = Catalogue::builtin().get(ADJUST_ID) else {
        return vec![(key.to_owned(), 0.0)];
    };
    match package.manifest.owner(key) {
        Some(param) if param.kind == ParamType::Wheel => {
            let [x, y, m] = grading::wheel_keys(&param.key);
            vec![(x, 0.0), (y, 0.0), (m, param.default)]
        }
        Some(param) => vec![(key.to_owned(), param.default)],
        None => vec![(key.to_owned(), 0.0)],
    }
}

/// The keys that move with an Adjust knob's key in the keyframes pane: for
/// a wheel's master, the puck's two; nothing for any other knob.
fn wheel_partners(param: &str) -> Vec<String> {
    let names = adjust_key_names(param);
    if names.len() == 3 && names[2].0 == param {
        names.into_iter().take(2).map(|(name, _)| name).collect()
    } else {
        Vec::new()
    }
}

/// The commands that take a wheel's puck keys at `from` to `to` with its
/// master's key - their values and eases kept - when `param` is a wheel's
/// master; nothing for any other knob.
fn partners_moved(
    link: &AppliedFilter,
    clip_id: &str,
    entry: usize,
    param: &str,
    from: f64,
    to: f64,
) -> Vec<Command> {
    wheel_partners(param)
        .into_iter()
        .filter_map(|name| {
            let key = link.keys_on(&name)[link.key_at(&name, from)?];
            Some([
                Command::ClearEffectKey {
                    clip_id: clip_id.to_owned(),
                    entry,
                    key: name.clone(),
                    at: from,
                },
                Command::SetEffectKey {
                    clip_id: clip_id.to_owned(),
                    entry,
                    key: name,
                    at: to,
                    value: key.value,
                    ease: key.ease,
                },
            ])
        })
        .flatten()
        .collect()
}

/// The effects a project's clips name that no package answers to - retired
/// ones, or packages not installed here - by name, each once, in the order
/// they first appear.
fn retired_effects(project: &Project) -> Vec<String> {
    let catalogue = Catalogue::builtin();
    let mut names: Vec<String> = Vec::new();
    for timeline in &project.timelines {
        for clip in &timeline.clips {
            for link in &clip.video_effects {
                if catalogue
                    .packages()
                    .any(|package| package.answers_to(&link.id))
                {
                    continue;
                }
                let name = label_of(&link.id);
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    names
}

/// Names for a notice: the first three, and how many more there are.
fn few(names: &[String]) -> String {
    match names.len() {
        0..=3 => names.join(", "),
        count => format!("{} +{}", names[..3].join(", "), count - 3),
    }
}

/// What the confirmation sheet can ask about.
#[derive(Clone, Debug, PartialEq)]
pub enum Confirm {
    /// Deleting a whole track, and every clip on it.
    RemoveTrack { track_id: String },
    /// Exporting over a file that is already at `path`.
    ReplaceExport { path: String },
    /// Quitting though the project could not be saved, for `error`. A
    /// close that cannot write the project keeps the window, and without
    /// this a disk unplugged, full or read-only made a window that would
    /// never close.
    QuitWithoutSaving { error: String },
    /// Moving an explicitly confirmed, validated project into Windows Recycle Bin.
    DeleteRecent { path: String, name: String, resolved_path: String },
    /// Explicit scope and revision for destructive Canvas conflict replacement.
    ReplaceCanvas { commands: Vec<Command>, timeline_id: String, revision: u64,
        masks: Vec<String>, layers: Vec<String>, targets: usize },
}

/// One clip on the clipboard: the clip as it was when copied, and the row
/// of the lane it sat on. A lane's id belongs to its timeline, so a paste
/// into another timeline goes by the row instead and lands the clip on
/// the same row there (#290).
#[derive(Clone, Debug)]
pub struct Held {
    pub row: usize,
    pub clip: Clip,
}

/// The edits that make `placed` - the whole of `source`'s file, just laid
/// on a free stretch of the lane - into a copy of `source` at `start` on
/// `track_id`: its frames, speed, placement, keys and mix.
///
/// The footage is trimmed at normal speed to what the source covers, then
/// retimed - the speed command keeps the footage covered and recomputes
/// the length - and only then moved to `start`, so neighbours there never
/// push the whole file aside and shift the frames the trims cut.
#[cfg(test)]
fn copy_commands(source: &Clip, placed: &Clip, track_id: &str, start: f64) -> Vec<Command> {
    let created = &placed.id;
    let mut commands = Vec::new();
    let head = source.source_start - placed.source_start;
    if head.abs() > 1e-6 {
        commands.push(Command::TrimClip {
            clip_id: created.clone(),
            edge: TrimEdge::Start,
            delta: head,
            ripple: false,
        });
    }
    // The footage the source covers, at normal speed.
    let covered = source.duration * source.speed;
    let tail = covered - (placed.duration - head);
    if tail.abs() > 1e-6 {
        commands.push(Command::TrimClip {
            clip_id: created.clone(),
            edge: TrimEdge::End,
            delta: tail,
            ripple: false,
        });
    }
    if (source.speed - 1.0).abs() > 1e-9 {
        commands.push(Command::SetClipSpeed {
            clip_id: created.clone(),
            speed: source.speed,
        });
    }
    if source.speed_curve.is_some() {
        commands.push(Command::SetClipSpeedCurve {
            clip_id: created.clone(),
            curve: source.speed_curve.clone(),
        });
    }
    commands.push(Command::MoveClips {
        moves: vec![ClipMove {
            clip_id: created.clone(),
            start,
            track_id: track_id.to_owned(),
        }],
    });
    commands.push(Command::SetClipTransform {
        clip_id: created.clone(),
        scale: Some(source.scale),
        offset_x: Some(source.offset_x),
        offset_y: Some(source.offset_y),
        rotation: Some(source.rotation),
        stretch_x: Some(source.stretch_x),
        stretch_y: Some(source.stretch_y),
    });
    for key in &source.keys {
        commands.push(Command::SetClipKey {
            clip_id: created.clone(),
            property: key.property,
            at: key.at,
            value: key.value,
            ease: key.ease,
        });
    }
    commands.push(Command::UpdateClip {
        clip_id: created.clone(),
        patch: ClipPatch {
            name: Some(format!("{} copy", source.name)),
            volume: Some(source.volume),
            fade_in: Some(source.fade_in),
            fade_out: Some(source.fade_out),
            opacity: Some(source.opacity),
            preserve_pitch: Some(source.preserve_pitch),
            muted: source.muted,
            flip_h: Some(source.flip_h),
            flip_v: Some(source.flip_v),
            blend: Some(source.blend.clone()),
            crop: Some(source.crop),
            filters: Some(source.filters.clone()),
            video_effects: Some(source.video_effects.clone()),
            ..ClipPatch::default()
        },
    });
    commands
}

/// Where each held clip lands: `(row, start)` per clip in the order held,
/// or `None` for one with no lane to land on. The group keeps its shape,
/// every clip the same distance from the earliest as when copied, from
/// `base` on; its rows are shifted by `shift` and held inside the `lanes`
/// of the timeline it lands in, and a locked row is passed over for the
/// nearest open one.
fn paste_plan(
    held: &[Held],
    base: f64,
    shift: isize,
    lanes: usize,
    locked: &dyn Fn(usize) -> bool,
) -> Vec<Option<(usize, f64)>> {
    let origin = held
        .iter()
        .map(|held| held.clip.start)
        .fold(f64::INFINITY, f64::min);
    let open: Vec<usize> = (0..lanes).filter(|row| !locked(*row)).collect();
    held.iter()
        .map(|held| {
            let top = isize::try_from(lanes.checked_sub(1)?).ok()?;
            let wanted = (isize::try_from(held.row).ok()? + shift).clamp(0, top);
            let wanted = usize::try_from(wanted).ok()?;
            let row = if locked(wanted) {
                *open.iter().min_by_key(|row| row.abs_diff(wanted))?
            } else {
                wanted
            };
            Some((row, base + (held.clip.start - origin)))
        })
        .collect()
}

/// Each rewritten link as "Old → New", the new one by its package's name.
fn upgraded_effects(pairs: &[(String, String)]) -> Vec<String> {
    let catalogue = Catalogue::builtin();
    pairs
        .iter()
        .map(|(old, new)| {
            let new = catalogue
                .get(new)
                .map(|package| package.manifest.effect.name.clone())
                .unwrap_or_else(|| label_of(new));
            format!("{} → {new}", label_of(old))
        })
        .collect()
}

fn label_of(id: &str) -> String {
    // The name after the namespace: `concat.camera-shake` is Camera Shake.
    let id = id.rsplit('.').next().unwrap_or(id);
    id.split(['-', '_'])
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}


fn live_hyperframes_revision(session: &Session) -> Result<Option<String>, concat_api::ApiError> {
    let mut roots = BTreeSet::new();
    for clip in session.flattened_clips() {
        if clip.hidden { continue; }
        let Some(workspace) = clip.path.strip_prefix("hyperframes://") else { continue; };
        let root = Path::new(workspace).parent()
            .ok_or_else(|| concat_api::ApiError::failed("HyperFrames workspace has no project root"))?;
        roots.insert(root.to_path_buf());
    }
    if roots.is_empty() { return Ok(None); }
    let mut revisions = Vec::with_capacity(roots.len());
    for root in roots {
        let revision = concat_mcp::hyperframes_preview_revision(&root.to_string_lossy())
            .map_err(|error| concat_api::ApiError::failed(error.to_string()))?;
        revisions.push(format!("{}:{revision}", root.display()));
    }
    Ok(Some(revisions.join("\n")))
}

fn live_hyperframes_frame_rate(session: &Session) -> f64 {
    let settings = session.settings();
    settings.rate_num as f64 / settings.rate_den.max(1) as f64
}

/// A Live inspection request may read only the exact completed render named
/// by its session job ID, directly inside this project's regular renders dir.
fn validate_live_hyperframes_render_file(
    project_path: &str,
    file: &str,
    job_id: &str,
) -> Result<std::path::PathBuf, concat_api::ApiError> {
    use concat_api::{ApiError, ErrorCode};

    if job_id.is_empty()
        || job_id.len() > 128
        || !job_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(ApiError::invalid("Invalid HyperFrames render job ID"));
    }
    let root = Path::new(project_path)
        .canonicalize()
        .map_err(|error| ApiError::failed(format!("Could not resolve open project: {error}")))?;
    let workspace_path = root.join("HyperFrames");
    let workspace_meta = std::fs::symlink_metadata(&workspace_path)
        .map_err(|_| ApiError::new(ErrorCode::Refused, "HyperFrames workspace is unavailable"))?;
    if workspace_meta.file_type().is_symlink() || !workspace_meta.is_dir() {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames workspace must be a regular project folder"));
    }
    let workspace = workspace_path.canonicalize()
        .map_err(|error| ApiError::failed(format!("Could not resolve HyperFrames workspace: {error}")))?;
    if !workspace.starts_with(&root) {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames workspace resolves outside the open project"));
    }

    let renders_path = workspace.join("renders");
    let renders_meta = std::fs::symlink_metadata(&renders_path)
        .map_err(|_| ApiError::new(ErrorCode::Refused, "HyperFrames renders folder is unavailable"))?;
    if renders_meta.file_type().is_symlink() || !renders_meta.is_dir() {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames renders folder must be a regular directory"));
    }
    let renders = renders_path.canonicalize()
        .map_err(|error| ApiError::failed(format!("Could not resolve HyperFrames renders folder: {error}")))?;
    if !renders.starts_with(&workspace) {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames renders folder resolves outside its workspace"));
    }

    let requested = Path::new(file);
    if !requested.is_absolute() {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames inspection requires an absolute render path"));
    }
    let requested_meta = std::fs::symlink_metadata(requested)
        .map_err(|_| ApiError::new(ErrorCode::Refused, "Completed HyperFrames render is unavailable"))?;
    if requested_meta.file_type().is_symlink() || !requested_meta.is_file() {
        return Err(ApiError::new(ErrorCode::Refused, "Completed HyperFrames render must be a regular file"));
    }
    let output = requested.canonicalize()
        .map_err(|error| ApiError::failed(format!("Could not resolve completed HyperFrames render: {error}")))?;
    if output.parent() != Some(renders.as_path()) {
        return Err(ApiError::new(ErrorCode::Refused, "Only renders directly inside this project's HyperFrames/renders folder can be inspected"));
    }
    let extension = output.extension().and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| ApiError::new(ErrorCode::Refused, "HyperFrames render must be MP4 or MOV"))?;
    if !matches!(extension.as_str(), "mp4" | "mov") {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames render must be MP4 or MOV"));
    }
    let expected_name = format!("scene-builder-{job_id}.{extension}");
    if output.file_name().and_then(|value| value.to_str()) != Some(expected_name.as_str()) {
        return Err(ApiError::new(ErrorCode::Refused, "Render filename does not match its session-owned job ID"));
    }
    let metadata = std::fs::metadata(&output)
        .map_err(|error| ApiError::failed(format!("Could not inspect completed render: {error}")))?;
    if metadata.len() == 0 {
        return Err(ApiError::failed("Completed HyperFrames render is empty"));
    }
    Ok(output)
}

fn hyperframes_preview_provider(frame_rate: f64) -> concat_api::ExternalLayerProvider {
    Arc::new(move |sources| {
        let (width, height) = sources.dimensions();
        for external in sources.external_layers() {
            let workspace = external.path.strip_prefix("hyperframes://")
                .ok_or_else(|| "Invalid HyperFrames workspace reference".to_owned())?;
            let project_root = Path::new(workspace).parent()
                .ok_or_else(|| "HyperFrames workspace has no project root".to_owned())?;
            let png = concat_mcp::hyperframes_preview_composition_frame_at_rate(
                &project_root.to_string_lossy(), &external.composition_id,
                external.source_time, frame_rate, 1920, 1080, serde_json::Value::Null,
            ).map_err(|error| error.to_string())?;
            let mut overlay = image::load_from_memory(&png)
                .map_err(|error| format!("HyperFrames PNG decode: {error}"))?
                .to_rgba8();
            if overlay.dimensions() != (width, height) {
                overlay = image::imageops::resize(
                    &overlay, width, height, image::imageops::FilterType::Lanczos3
                );
            }
            let frame = concat_core::frame::Frame::from_srgb_rgba(width, height, overlay.into_raw())
                .ok_or_else(|| "HyperFrames PNG did not match the live preview dimensions".to_owned())?;
            sources.set_external_layer_frame(&external.handle, Arc::new(frame), external.opacity_multiplier())?;
        }
        Ok(())
    })
}


/// Expands a project-local HyperFrames workspace into its manifest-bound
/// compositions so the native preview planner can place each on its target lane.
fn expand_hyperframes_timeline_clips(
    project: &concat_project::model::Project,
    project_dir: &Path,
    clips: &mut Vec<concat_export::ExportClip>,
) -> Result<(), String> {
    use std::path::Component;

    if !clips.iter().any(|clip| !clip.hidden && clip.path.starts_with("hyperframes://")) {
        return Ok(());
    }
    let timeline = project.active();
    let visual_track_ids = timeline.clips.iter()
        .filter(|clip| matches!(clip.kind, concat_project::model::ClipKind::Video | concat_project::model::ClipKind::Image))
        .map(|clip| clip.track_id.as_str())
        .collect::<HashSet<_>>();
    let track_order = timeline.tracks.iter().enumerate()
        .map(|(index, track)| (track.id.as_str(), index))
        .collect::<HashMap<_, _>>();
    let visible_visual_tracks = timeline.tracks.iter()
        .filter(|track| track.visible && visual_track_ids.contains(&track.id.as_str()))
        .map(|track| track.id.as_str())
        .collect::<Vec<_>>();
    let topmost_visual_track = visible_visual_tracks.last().copied();

    let project_root = project_dir.canonicalize()
        .map_err(|error| format!("Could not resolve project folder for HyperFrames bindings: {error}"))?;
    let mut expanded = Vec::with_capacity(clips.len());
    for clip in clips.drain(..) {
        let Some(workspace_text) = clip.path.strip_prefix("hyperframes://") else {
            expanded.push(clip);
            continue;
        };
        // A hidden source must stay inert, even if its workspace is missing
        // or its bindings are invalid. Toggling its eye must restore native
        // preview without opening a browser or validating hidden assets.
        if clip.hidden {
            expanded.push(clip);
            continue;
        }
        let workspace = Path::new(workspace_text).canonicalize()
            .map_err(|error| format!("Could not resolve HyperFrames workspace: {error}"))?;
        let expected_workspace = project_root.join("HyperFrames").canonicalize()
            .map_err(|error| format!("Project HyperFrames workspace is unavailable: {error}"))?;
        if workspace != expected_workspace || !workspace.starts_with(&project_root) {
            return Err("HyperFrames preview source must reference this project's HyperFrames workspace".into());
        }
        let index_path = workspace.join("index.html");
        let index_meta = std::fs::symlink_metadata(&index_path)
            .map_err(|error| format!("HyperFrames index.html is unavailable: {error}"))?;
        if index_meta.file_type().is_symlink() || !index_meta.is_file()
            || !index_path.canonicalize().map_err(|error| error.to_string())?.starts_with(&workspace)
        {
            return Err("HyperFrames index.html must be a regular file inside its workspace".into());
        }
        let manifest_path = workspace.join("scene-builder-bindings.json");
        let manifest_meta = match std::fs::symlink_metadata(&manifest_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                expanded.push(clip);
                continue;
            }
            Err(error) => return Err(format!("Could not inspect HyperFrames binding manifest: {error}")),
        };
        if manifest_meta.file_type().is_symlink() || !manifest_meta.is_file() {
            return Err("HyperFrames binding manifest must be a regular file".into());
        }
        let manifest_text = std::fs::read_to_string(&manifest_path)
            .map_err(|error| format!("Could not read HyperFrames binding manifest: {error}"))?;
        let manifest: serde_json::Value = serde_json::from_str(&manifest_text)
            .map_err(|error| format!("Invalid HyperFrames binding manifest: {error}"))?;
        if manifest.get("schemaVersion").and_then(serde_json::Value::as_u64) != Some(1)
            || manifest.get("engine").and_then(serde_json::Value::as_str) != Some("HyperFrames")
        {
            return Err("Unsupported HyperFrames binding manifest schema".into());
        }
        let bindings = manifest.get("bindings").and_then(serde_json::Value::as_array)
            .ok_or_else(|| "HyperFrames binding manifest has no bindings array".to_owned())?;
        if bindings.len() > 64 {
            return Err("Native HyperFrames preview supports at most 64 composition bindings per workspace".into());
        }
        if bindings.is_empty() {
            expanded.push(clip);
            continue;
        }
        let mut seen = HashSet::new();
        let mut ordered_bindings = bindings.iter().collect::<Vec<_>>();
        ordered_bindings.sort_by(|left, right| {
            let left_track = left.get("trackIndex").and_then(serde_json::Value::as_u64).unwrap_or(u64::MAX);
            let right_track = right.get("trackIndex").and_then(serde_json::Value::as_u64).unwrap_or(u64::MAX);
            let left_start = left.get("timelineStart").and_then(serde_json::Value::as_f64).unwrap_or(f64::INFINITY);
            let right_start = right.get("timelineStart").and_then(serde_json::Value::as_f64).unwrap_or(f64::INFINITY);
            let left_id = left.get("compositionId").and_then(serde_json::Value::as_str).unwrap_or("");
            let right_id = right.get("compositionId").and_then(serde_json::Value::as_str).unwrap_or("");
            left_track.cmp(&right_track)
                .then_with(|| left_start.total_cmp(&right_start))
                .then_with(|| left_id.cmp(right_id))
        });
        for binding in ordered_bindings {
            let composition_id = binding.get("compositionId").and_then(serde_json::Value::as_str)
                .ok_or_else(|| "HyperFrames binding is missing its compositionId".to_owned())?;
            let bytes = composition_id.as_bytes();
            if composition_id == "root" || bytes.is_empty() || bytes.len() > 64
                || !bytes[0].is_ascii_lowercase()
                || !bytes.iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
                || !bytes.last().is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
                || !seen.insert(composition_id.to_owned())
            {
                return Err(format!("Invalid or duplicate HyperFrames composition ID: {composition_id}"));
            }
            if binding.get("timelineId").and_then(serde_json::Value::as_str) != Some(timeline.id.as_str()) {
                return Err(format!("HyperFrames composition {composition_id} belongs to a different native timeline"));
            }
            let source = binding.get("source").and_then(serde_json::Value::as_str)
                .filter(|source| !source.is_empty() && !source.contains('\\'))
                .ok_or_else(|| format!("HyperFrames composition {composition_id} has an invalid source path"))?;
            let source_path = Path::new(source);
            if source_path.is_absolute() || source_path.components().any(|part| {
                matches!(part, Component::ParentDir | Component::RootDir | Component::Prefix(_))
            }) {
                return Err(format!("HyperFrames composition {composition_id} source escapes its workspace"));
            }
            let source_candidate = workspace.join(source_path);
            let source_meta = std::fs::symlink_metadata(&source_candidate)
                .map_err(|error| format!("HyperFrames composition {composition_id} source is unavailable: {error}"))?;
            if source_meta.file_type().is_symlink() || !source_meta.is_file() {
                return Err(format!("HyperFrames composition {composition_id} source must be a regular file"));
            }
            let source_canonical = source_candidate.canonicalize()
                .map_err(|error| format!("Could not resolve HyperFrames composition {composition_id}: {error}"))?;
            if !source_canonical.starts_with(&workspace) {
                return Err(format!("HyperFrames composition {composition_id} source escaped its workspace"));
            }

            let number = |key: &str, default: f64, min: f64, max: f64| -> Result<f64, String> {
                let value = match binding.get(key) {
                    Some(value) => value.as_f64()
                        .ok_or_else(|| format!("HyperFrames composition {composition_id} has a nonnumeric {key}"))?,
                    None => default,
                };
                if !value.is_finite() || !(min..=max).contains(&value) {
                    return Err(format!("HyperFrames composition {composition_id} has an invalid {key}"));
                }
                Ok(value)
            };
            let timeline_start = number("timelineStart", 0.0, 0.0, 86400.0)?;
            let duration = number("timelineDuration", 0.0, 0.000001, 86400.0)?;
            let composition_duration = number("compositionDuration", 0.0, 0.000001, 86400.0)?;
            let source_offset = number("sourceOffset", 0.0, 0.0, 86400.0)?;
            let speed = number("speed", 1.0, 0.1, 4.0)?;
            if source_offset + duration * speed > composition_duration + 1e-6 {
                return Err(format!("HyperFrames composition {composition_id} exceeds its source duration"));
            }
            let opacity = number("opacity", 1.0, 0.0, 1.0)?;
            let scale = number("scale", 1.0, 0.01, 10.0)?;
            let stretch_x = number("stretchX", 1.0, 0.01, 10.0)?;
            let stretch_y = number("stretchY", 1.0, 0.01, 10.0)?;
            let offset_x = number("offsetX", 0.0, -2.0, 2.0)?;
            let offset_y = number("offsetY", 0.0, -2.0, 2.0)?;
            let rotation = number("rotation", 0.0, -360.0, 360.0)?;
            if binding.get("alpha") != Some(&serde_json::Value::Bool(true)) {
                return Err(format!("HyperFrames composition {composition_id} requires straight-alpha output"));
            }
            let blend = match binding.get("blend") {
                None => "normal",
                Some(serde_json::Value::String(blend)) => blend.as_str(),
                _ => return Err(format!("HyperFrames composition {composition_id} has an invalid blend mode")),
            };
            if !matches!(blend, "normal" | "multiply" | "screen" | "add" | "lighten" | "darken") {
                return Err(format!("HyperFrames composition {composition_id} uses an unsupported blend mode"));
            }
            let flip_h = binding.get("flipH").and_then(serde_json::Value::as_bool).unwrap_or(false);
            let flip_v = binding.get("flipV").and_then(serde_json::Value::as_bool).unwrap_or(false);
            if binding.get("flipH").is_some_and(|value| !value.is_boolean())
                || binding.get("flipV").is_some_and(|value| !value.is_boolean())
            {
                return Err(format!("HyperFrames composition {composition_id} has invalid flip flags"));
            }
            let track_index = binding.get("trackIndex").and_then(serde_json::Value::as_u64)
                .filter(|index| *index <= 1024)
                .ok_or_else(|| format!("HyperFrames composition {composition_id} has an invalid trackIndex"))?;
            let target_track = match binding.get("targetTrackId") {
                None | Some(serde_json::Value::Null) => topmost_visual_track
                    .ok_or_else(|| "HyperFrames requires a visible native video/image track for default placement".to_owned())?,
                Some(serde_json::Value::String(id)) if !id.is_empty() => id.as_str(),
                _ => return Err(format!("HyperFrames composition {composition_id} has an invalid targetTrackId")),
            };
            let track = timeline.tracks.iter().find(|track| track.id == target_track)
                .ok_or_else(|| format!("HyperFrames composition {composition_id} targets an unknown track"))?;
            if !track.visible || track.extra.get("locked").and_then(serde_json::Value::as_bool) == Some(true)
                || !visual_track_ids.contains(&target_track)
            {
                return Err(format!("HyperFrames composition {composition_id} target must be a visible, unlocked video/image track"));
            }
            let target_rank = *track_order.get(&target_track)
                .ok_or_else(|| format!("HyperFrames composition {composition_id} target track has no native rank"))?;
            let _ = track_index; // Root-page stacking remains owned by the mounted composition.

            let mut layer = clip.clone();
            layer.id = format!("{}__hf__{}", clip.id, composition_id);
            layer.hyperframes_composition_id = Some(composition_id.to_owned());
            layer.kind = concat_export::ClipKind::Layer;
            layer.start = timeline_start;
            layer.duration = duration;
            layer.source_start = source_offset;
            layer.speed = speed;
            layer.track = target_rank;
            layer.scale = scale;
            layer.stretch_x = stretch_x;
            layer.stretch_y = stretch_y;
            layer.offset_x = offset_x;
            layer.offset_y = offset_y;
            layer.rotation = rotation;
            layer.flip_h = flip_h;
            layer.flip_v = flip_v;
            layer.opacity = opacity;
            layer.blend = blend.to_owned();
            layer.media_duration = Some(composition_duration);
            layer.has_audio = Some(false);
            layer.muted = true;
            layer.volume = 0.0;
            // Keep the workspace layer's authored transform/opacity keys and
            // effect ramps. Each expanded composition resolves them over its
            // own manifest-defined interval, preserving native easing and fades.
            layer.speed_curve.clear();
            layer.transition = None;
            layer.video_fade_in = 0.0;
            layer.hold = false;
            expanded.push(layer);
        }
    }
    *clips = expanded;
    Ok(())
}

fn expanded_session_hyperframes_clips(
    session: &Session,
) -> Result<Vec<concat_export::ExportClip>, concat_api::ApiError> {
    let mut clips = session.flattened_clips();
    expand_hyperframes_timeline_clips(
        session.project(),
        Path::new(session.path()),
        &mut clips,
    ).map_err(concat_api::ApiError::failed)?;
    Ok(clips)
}

impl Studio {
    /// A window with nothing open: the launch screen, with the recents list
    /// read off disk.
    pub fn new(host: Host) -> Self {
        let prefs = Preferences::load(&host.dirs);
        let mut start = crate::panes::start::StartPane::default();
        if let Some(location) = prefs.project_location() {
            #[cfg(windows)]
            let legacy_default=dirs::desktop_dir().is_some_and(|desktop| projects::same_path(location,&desktop.join("Concat").to_string_lossy()) || projects::same_path(location,&desktop.join("Scene builder").join("Projects").to_string_lossy()));
            #[cfg(not(windows))]
            let legacy_default=false;
            if !legacy_default { start.location = location.to_owned(); }
        }
        // The remembered log level, unless this run's environment named
        // one: CONCAT_LOG is the louder ask.
        if concat_host::logs::environment_level().is_none()
            && let Some(level) = prefs
                .log_level
                .as_deref()
                .and_then(concat_host::logs::level_named)
            && level != log::max_level()
        {
            concat_host::logs::set_level(level);
        }
        // The words first, so everything published from here on is in
        // the remembered language.
        i18n::select(prefs.locale.as_deref().unwrap_or(i18n::ENGLISH), &host.dirs);
        let languages = i18n::languages(&host.dirs);
        let text_presets = presets::all(&host.dirs);
        // Prefer the dedicated Windows workspace when present; do not move existing projects.
        #[cfg(windows)]
        let shared_workspace=dirs::desktop_dir().map(|p|p.join("Scene builder")).filter(|p|p.is_dir());
        #[cfg(not(windows))]
        let shared_workspace:Option<std::path::PathBuf>=None;
        let cb_output_folder=if let Some(root)=&shared_workspace {root.join("Zip and Project Folder").to_string_lossy().into_owned()}else if start.location.trim().is_empty() {host.dirs.data.join("C Builder Projects").to_string_lossy().into_owned()}else{start.location.clone()};
        let mut recent_roots = vec![
            crate::panes::start::default_location().into(),
            start.location.clone().into(), cb_output_folder.clone().into(),
        ];
        if let Some(root) = &shared_workspace { recent_roots.push(root.join("Projects")); }
        let recents = projects::recents_in_folders(&host.dirs.config, &recent_roots);
        let transition_draft_duration = prefs.transition_default_duration
            .filter(|value| value.is_finite() && (0.1..=5.0).contains(value))
            .unwrap_or(0.9);
        let transition_draft_intensity = prefs.transition_default_intensity
            .filter(|value| value.is_finite() && (0.0..=1.0).contains(value))
            .or(Some(0.7));
        let cb_saved_folder=shared_workspace.as_ref().map(|p|p.join("clips")).filter(|p|p.is_dir()).map(|p|p.to_string_lossy().into_owned()).or_else(||prefs.c_builder_media_folder.clone()).unwrap_or_default();
        let cb_saved_intro_folder=shared_workspace.as_ref().map(|p|p.join("intro").to_string_lossy().into_owned())
            .or_else(||prefs.c_builder_intro_folder.clone())
            .or_else(||dirs::desktop_dir().map(|p|p.join("Scene builder").join("intro").to_string_lossy().into_owned()))
            .unwrap_or_default();
        let cb_saved_project_name=prefs.c_builder_project_name.clone().unwrap_or_default();
        let cb_saved_name_overridden=prefs.c_builder_name_overridden&&!cb_saved_project_name.trim().is_empty();
        let cb_saved_name_status=if cb_saved_project_name.trim().is_empty(){String::new()}else{"Saved".to_owned()};
        let cb_saved_planning=serde_json::to_string_pretty(&crate::c_builder::load_planning_settings(&host.dirs.config)).unwrap_or_default();
        let planning_path=host.dirs.config.join("c-builder-planning.json");
        let cb_planning_settings_saved=planning_path.is_file()||planning_path.with_extension("json.backup").is_file();
        let cb_saved_music_settings=prefs.c_builder_music_settings.clone().unwrap_or_default();
        let cb_music_settings_saved=prefs.c_builder_music_settings.is_some();
        // Keep learned C Builder rules beside the shared media workspace so
        // the GUI and shared-folder MCP adapter use the same preferences.
        let cb_rules_directory=shared_workspace.as_deref().unwrap_or(&host.dirs.config);
        let (cb_intelligence_rules,cb_intelligence_rules_error)=match crate::c_builder::load_intelligence_rules(cb_rules_directory) {
            Ok(rules)=>(rules,None),
            Err(error)=>(crate::c_builder::IntelligenceRules::default(),Some(error)),
        };
        let (cb_intro_settings,cb_intro_settings_error)=match crate::c_builder::load_project_intro_settings(cb_rules_directory) {
            Ok(settings)=>(settings,None),
            Err(error)=>(crate::c_builder::ProjectIntroSettings::default(),Some(error)),
        };
        let cb_intro_settings_saved=crate::c_builder::project_intro_settings_saved(cb_rules_directory);
        let mut studio = Self {
            prefs,
            transition_draft_duration,
            transition_draft_intensity,
            library: Default::default(),
            session: None,
            echo: None,
            empty: Project::new(),
            dirty: false,
            autosave: slint::Timer::default(),
            bulk_effects: BulkEffects::default(),
            bulk_transitions: BulkTransitions::default(),
            effect_selected: None,
            effect_drafts: HashMap::new(),
            media: crate::panes::media_bin::MediaBin::default(),
            cb_generation_cancel:None,cb_pending_used:None,
            cb_home:false, cb_generated_project:String::new(), cb_output_folder,
            cb_playback_preview:None,
            cb_name_save_timer:slint::Timer::default(),
            c_builder: crate::c_builder::State {
                project_name:cb_saved_project_name,
                name_overridden:cb_saved_name_overridden,
                name_save_status:cb_saved_name_status,
                folder: cb_saved_folder,
                intro_folder:cb_saved_intro_folder,
                profile_json: cb_saved_planning,
                learned_image_rules:cb_intelligence_rules.images,
                learned_video_rules:cb_intelligence_rules.videos,
                learned_videos_enabled:cb_intelligence_rules.videos_enabled,
                music_settings:cb_saved_music_settings,
                intro_settings:cb_intro_settings,
                intro_settings_saved:cb_intro_settings_saved&&cb_intro_settings_error.is_none(),
                intro_status:cb_intro_settings_error.map(|error|format!("Intro settings reset to defaults: {error}")).unwrap_or_default(),
                planning_settings_saved:cb_planning_settings_saved,
                music_settings_saved:cb_music_settings_saved,
                ..Default::default()
            },
            peaks: HashMap::new(),
            strips: HashMap::new(),
            windows: HashMap::new(),
            art_pending: HashSet::new(),
            art_failed: HashSet::new(),
            art_stamp: None,
            proxied: HashSet::new(),
            window_pending: HashSet::new(),
            waves: RefCell::new(HashMap::new()),
            lanes: crate::panes::timeline::TimelinePane::default(),
            selection: Vec::new(),
            compound_edit_scope:None,
            playhead: 0.0,
            // ~20px a second: a ten-second cut fits a pane at its default width.
            playing: false,
            transport: slint::Timer::default(),
            coast: crate::panes::glide::Coast::default(),
            glide_beat: slint::Timer::default(),
            hover: None,
            hover_hush: slint::Timer::default(),
            clipboard: Vec::new(),
            monitor: crate::panes::monitor::MonitorPane::default(),
            export: Default::default(),
            settings: crate::panes::settings::SettingsPane::default(),
            relink: crate::panes::relink::RelinkPane::default(),
            confirm: None,
            transition_selected: None,
            open_menu: -1,
            menu_bar_token: 0,
            menu_target: None,
            menu_media: None,
            menu_token: 0,
            activity_burst: None,
            toast: ToastState::default(),
            on_start: true,
            start,
            recents,
            posters: HashMap::new(),
            posters_pending: HashSet::new(),
            lengths: HashMap::new(),
            project_name: "Untitled project".into(),
            dock: default_dock(),
            dock_aside: crate::dock::compact_dock(),
            compact: false,
            workspace: (0.0, 0.0),
            divider_press: None,
            caption_preview:Default::default(),
            gesture: Gesture::None,
            drag_ripple:false, drag_duplicate:false, drag_copy_held:false, drag_copy:false, spacer_mode:false,
            drag_click_deselect:None, drag_request:None, drag_feedback:Default::default(),
            stage_guides: Vec::new(),
            inspector_jump: (0, "", ""),
            media_jump: 0,
            audition: None,
            revision: 0,
            ducking_epoch: None,
            production_transaction: false,
            batch_receipts: HashMap::new(),
            operation_receipts: HashMap::new(),
            flat: None,
            flat_window: -1,
            flat_pending: None,
            pending_frame_save: None,
            commit_pending: false,
            commit_targets: Vec::new(),
            commit_timer: slint::Timer::default(),
            shelf_stamp: std::cell::RefCell::new(None),
            look_art: std::cell::RefCell::new(HashMap::new()),
            card_paths: HashMap::new(),
            cards_drawn: 0,
            cards_busy: false,
            cards_again: false,
            packages_watch: slint::Timer::default(),
            packages_seen: 0,
            packages_pending: None,
            last_commit: None,
            title_blocks: HashMap::new(),
            drop: None,
            project_sheet: crate::panes::project::ProjectPane::default(),
            captions: crate::panes::captions::CaptionsPane::default(),
            speech: crate::panes::speech::SpeechPane::with_saved(&host.dirs),
            sounds: crate::panes::sounds::SoundsPane::open(&host.dirs),
            source: None,
            meters: crate::meters::MeterFeed::default(),
            voiceover: crate::panes::voiceover::VoiceoverPane::default(),
            text_presets,
            installed_fonts: presets::installed_fonts(&host.dirs),
            system_fonts: Vec::new(),
            fonts_published: std::cell::Cell::new(None),
            font_query: String::new(),
            font_search_published: std::cell::Cell::new(None),
            languages,
            brush: 0,
            brush_size: 0.06,
            painting: true,
            cutout_jobs: HashMap::new(),
            stabilize_jobs: HashMap::new(),
            stabilize_retry: HashSet::new(),
            enhance_jobs: HashMap::new(),
            enhance_size: 0,
            enhance_strength: concat_host::enhance::DEFAULT_STRENGTH,
            enhance_preview: None,
            enhance_previewing: None,
            enhance_ticked: HashSet::new(),
            reverse_jobs: HashMap::new(),
            merge_job: None,
            region_job: None,
            pending_stroke: None,
            tripped_strokes: HashSet::new(),
            host,
        };
        if let Some(error)=cb_intelligence_rules_error {
            studio.notify(&format!("Saved C Builder learning rules could not be loaded: {error}"),true);
        }
        studio.handle(crate::panes::Msg::Settings(
            crate::panes::settings::SettingsMsg::Restore,
        ));
        // Filters and Effects both start on All; category tabs only narrow browsing.
        studio.library[0].category = "All".to_owned();
        studio.library[0].group = -1;
        studio.library[1].category = "All".to_owned();
        studio.library[1].group = -1;
        studio
    }

    // ── reading the edit ──

    /// The project as the window should draw it: the echo while a gesture
    /// runs, the session's otherwise, and nothing at all on the launch screen.
    pub fn project(&self) -> &Project {
        self.echo
            .as_ref()
            .or_else(|| self.session.as_ref().map(|session| session.project()))
            .unwrap_or(&self.empty)
    }

    pub fn timeline(&self) -> &Timeline {
        self.project().active()
    }

    pub fn clip(&self, id: &str) -> Option<&Clip> {
        self.timeline().clip(id)
    }

    /// The active timeline's frame rate. With no project open, the empty
    /// project's one timeline answers, at the default.
    pub fn frame_rate(&self) -> f32 {
        self.project().active().video.rate() as f32
    }

    /// The active timeline's output size.
    pub fn output_size(&self) -> (u32, u32) {
        let video = self.project().active().video;
        (video.width, video.height)
    }

    /// The monitor's quality tier for the active timeline: 0 full, 1 half,
    /// 2 quarter; see `MonitorPane::quality_of`.
    pub fn quality_of(&self) -> usize {
        self.monitor.quality_of(self.project())
    }

    /// The track a row index names. Rows count from the top of the panel and
    /// the model stores lanes bottom-most first - the compositing order - so
    /// this is the one place the two orders meet.
    /// Asks before the track on lane `row` goes, empty or not: a track is
    /// a whole lane of the cut, and the button that drops it sits beside
    /// the ones that hide and mute it.
    /// Lets go of every picture and waveform made for the project's media,
    /// as a project closes or another opens: the bin's thumbnails, the
    /// filmstrips, the waveform pyramids and their drawn envelopes. They
    /// were never dropped, so each project opened in a session added its
    /// art to the last one's until the app quit.
    fn forget_art(&mut self) {
        self.peaks.clear();
        self.strips.clear();
        self.windows.clear();
        self.art_pending.clear();
        self.window_pending.clear();
        self.waves.borrow_mut().clear();
        self.media.thumbs.clear();
    }

    pub fn ask_remove_track(&mut self, row: i32) {
        let Some(track_id) = self.row_track(row).map(|track| track.id.clone()) else {
            return;
        };
        self.confirm = Some(Confirm::RemoveTrack { track_id });
    }

    /// The confirmation sheet's answer: go ahead with what it asked about.
    pub fn confirm_accepted(&mut self) {
        match self.confirm.take() {
            Some(Confirm::ReplaceCanvas {commands,timeline_id,revision,..}) => {
                if self.revision != revision || self.timeline().id != timeline_id {
                    self.notify("The project changed. Apply Canvas again to review the current targets.",true);
                } else { self.apply(Command::Batch {commands}); }
            }
            Some(Confirm::RemoveTrack { track_id }) => {
                self.apply(Command::RemoveTrack { track_id });
            }
            Some(Confirm::ReplaceExport { .. }) => {
                self.handle(crate::panes::Msg::Export(
                    crate::panes::export::ExportMsg::Overwrite,
                ));
            }
            Some(Confirm::QuitWithoutSaving { .. }) => {
                log::warn!("close: quitting without saving, as asked");
                self.release_project();
                slint::quit_event_loop().ok();
            }
            Some(Confirm::DeleteRecent { path, name, .. }) => {
                // No deletion of an active edit or anything with pending unsaved
                // changes. The backend checks the selected manifest, linked
                // folders and other project references again before recycling.
                if self.session.is_some() || self.dirty {
                    self.notify("Close and save the active project before deleting another project", true);
                } else if let Err(error) = self.host.playback.clear_project() {
                    log::warn!("project deletion blocked: {error}");
                    self.notify(&error, true);
                } else if let Err(error) = concat_mcp::prepare_project_delete(&path) {
                    log::warn!("project deletion blocked by active MCP work: {error}");
                    self.notify(&error, true);
                } else if let Err(error) = concat_mcp::project_closed(&path) {
                    log::warn!("project deletion blocked by process cleanup: {error}");
                    self.notify(&error, true);
                } else {
                    match concat_host::project_delete::recycle(
                        &self.host.dirs.config, &path, &name, None,
                    ) {
                        Ok(()) => {
                            self.posters.remove(&path);
                            self.lengths.remove(&path);
                            self.notify("Project moved to the Windows Recycle Bin", false);
                        }
                        Err(error) => {
                            log::warn!("project recycle failed for {path}: {error}");
                            self.notify(&error, true);
                        }
                    }
                }
                // The actual filesystem is authoritative: an error must never
                // hide a card whose directory still exists.
                self.recents = concat_host::projects::recents(&self.host.dirs.config);
            }
            None => {}
        }
    }

    /// The confirmation sheet, as Slint shows it.
    fn confirm_data(&self) -> crate::ui::ConfirmData {
        let Some(confirm) = &self.confirm else {
            return crate::ui::ConfirmData::default();
        };
        match confirm {
            Confirm::ReplaceCanvas {masks,layers,targets,..} => crate::ui::ConfirmData {
                open: true, title: "Replace Canvas conflicts?".into(),
                message: format!("Apply Canvas to {targets} eligible media clips.\nAuthored masks to replace: {}.\nCustomized Canvas layers to replace: {}.\nReplacement discards these edits; unrelated clips remain unchanged. Cancel keeps the project unchanged.",
                    if masks.is_empty() {"None".into()} else {few(masks)},
                    if layers.is_empty() {"None".into()} else {few(layers)}).into(),
                action: (if layers.is_empty() {"Replace Existing Mask"} else if masks.is_empty() {"Replace Customized Layers"} else {"Replace Conflicting Edits"}).into(),
                required_name: "".into(),
            },
            Confirm::RemoveTrack { track_id } => {
                let clips = self
                    .timeline()
                    .clips
                    .iter()
                    .filter(|clip| &clip.track_id == track_id)
                    .count();
                let message = match clips {
                    0 => t("timeline.deleteTrackEmpty"),
                    1 => t("timeline.deleteTrackOneClip"),
                    many => tf("timeline.deleteTrackClips", &[&many]),
                };
                crate::ui::ConfirmData {
                    open: true,
                    title: t("timeline.deleteTrackTitle").into(),
                    message: message.into(),
                    action: t("common.delete").into(),
                    required_name: "".into(),
                }
            }
            Confirm::ReplaceExport { path } => crate::ui::ConfirmData {
                open: true,
                title: t("export.replaceFileTitle").into(),
                message: tf("export.replaceFileMessage", &[path]).into(),
                action: t("export.replace").into(),
                required_name: "".into(),
            },
            Confirm::QuitWithoutSaving { error } => crate::ui::ConfirmData {
                open: true,
                title: t("close.unsavedTitle").into(),
                message: tf("close.unsavedMessage", &[error]).into(),
                action: t("close.quitWithoutSaving").into(),
                required_name: "".into(),
            },
            Confirm::DeleteRecent { name, resolved_path, .. } => crate::ui::ConfirmData {
                open: true,
                title: "Delete Project from disk".into(),
                message: format!(
                    "Project: {name}\\nFolder: {resolved_path}\\n\\nMove this entire folder to the Windows Recycle Bin? Original media outside this folder will be left alone."
                ).replace("\\n", "\n").into(),
                action: "Yes".into(),
                required_name: "".into(),
            },
        }
    }

    pub fn row_track(&self, row: i32) -> Option<&Track> {
        let tracks = &self.timeline().tracks;
        let count = tracks.len() as i32;
        if row < 0 || row >= count {
            return None;
        }
        tracks.get((count - 1 - row) as usize)
    }

    pub fn row_of(&self, track_id: &str) -> i32 {
        let tracks = &self.timeline().tracks;
        tracks
            .iter()
            .position(|track| track.id == track_id)
            .map(|index| tracks.len() as i32 - 1 - index as i32)
            .unwrap_or(0)
    }

    pub fn locked(&self, track_id: &str) -> bool {
        self.lanes
            .lane_view
            .get(track_id)
            .is_some_and(|view| view.locked)
    }

    fn lane_size(&self, track_id: &str) -> TrackSize {
        self.lanes
            .lane_view
            .get(track_id)
            .map_or(TrackSize::Auto, |view| view.size)
    }

    /// How tall one lane is drawn: a lane takes the height of the tallest
    /// thing on it, without the lanes having to be typed. An empty one takes
    /// the middle size.
    fn lane_height(&self, lane: &Track) -> f32 {
        match self.lane_size(&lane.id) {
            TrackSize::Small => LANE_SMALL,
            TrackSize::Medium => LANE_MEDIUM,
            TrackSize::Large => LANE_LARGE,
            TrackSize::Auto => LANE_AUTO,
        }
    }

    /// The compounds that can actually be drawn as one clip in this view.
    /// Use the same anchors for clip publication, row geometry and band selection.
    fn collapsed_compounds(&self) -> std::collections::HashMap<&str, (&Clip, f64, f64, usize)> {
        let timeline = self.timeline();
        let mut compounds=std::collections::HashMap::new();
        for clip in &timeline.clips {
            if !self.scoped_clip(clip){continue;}
            let Some(group)=self.scoped_collapsed(clip) else {continue;};
            if compounds.contains_key(group){continue;}
            if let Some((anchor,start,duration,rank))=concat_project::drag_edit::compound_anchor(timeline,group){
                if timeline.clips.iter().filter(|c|concat_project::drag_edit::clip_in_group(c,group))
                    .all(|c|self.scoped_collapsed(c)==Some(group)&&!self.locked(&c.track_id)&&timeline.tracks.iter().any(|t|t.id==c.track_id&&t.visible)){
                    compounds.insert(group,(anchor,start,duration,rank));
                }
            }
        }
        compounds
    }

    /// A physical track stays in the document and in row-index space. Give it
    /// zero view height only when every clip on it is represented by a collapsed
    /// compound on another lane. Do not hide empty, unrelated or anchor lanes.
    fn lane_heights_for_compounds(
        &self,
        compounds: &std::collections::HashMap<&str, (&Clip, f64, f64, usize)>,
    ) -> Vec<f32> {
        let timeline = self.timeline();
        let mut occupied = std::collections::HashSet::new();
        let mut drawn = std::collections::HashSet::new();
        for clip in &timeline.clips {
            let track = clip.track_id.as_str();
            occupied.insert(track);
            let suppressed = self.scoped_clip(clip)
                && self.scoped_collapsed(clip)
                    .and_then(|g| compounds.get(g))
                    .is_some_and(|(anchor, _, _, _)| anchor.id != clip.id);
            if !suppressed {
                drawn.insert(track);
            }
        }
        timeline.tracks.iter().rev().map(|lane| {
            if occupied.contains(lane.id.as_str()) && !drawn.contains(lane.id.as_str()) {
                0.0
            } else {
                self.lane_height(lane)
            }
        }).collect()
    }

    /// Every physical lane's view height, top-most first (hidden children are
    /// zero-height). Keeping physical indices preserves group drag offsets.
    pub fn lane_heights(&self) -> Vec<f32> {
        self.lane_heights_for_compounds(&self.collapsed_compounds())
    }

    /// Band selection follows the same visible clip rectangles as the lane UI.
    pub(crate) fn band_clip_ids(&self, from: f32, to: f32, from_row: i32, to_row: i32) -> Vec<String> {
        let compounds = self.collapsed_compounds();
        self.timeline().clips.iter().filter(|clip| {
            if !self.scoped_clip(clip) || self.locked(&clip.track_id) {
                return false;
            }
            let (start, duration) = if let Some((anchor, start, duration, _)) =
                self.scoped_collapsed(clip).and_then(|g| compounds.get(g))
            {
                if anchor.id != clip.id { return false; }
                (*start, *duration)
            } else {
                (clip.start, clip.duration)
            };
            let row = self.row_of(&clip.track_id);
            row >= from_row && row <= to_row
                && (start + duration) as f32 >= from && start as f32 <= to
        }).map(|clip| clip.id.clone()).collect()
    }

    pub fn row_at(&self, y: f32) -> i32 {
        row_at(&self.lane_heights(), y)
    }

    /// The open compound's absolute bounds. View coordinates are local;
    /// the editing engine and source decoding remain in project seconds.
    pub(crate) fn compound_view_bounds(&self)->Option<(f32,f32)>{
        let group=self.compound_edit_scope.as_ref()?;
        let node=concat_project::compound::nodes(self.timeline()).ok()?.remove(group)?;
        let end=node.origin+node.duration;
        (node.origin.is_finite()&&end.is_finite()&&end>node.origin)
            .then_some((node.origin as f32,end as f32))
    }
    /// Seconds the project runs to, for Fit and for the scroll floor.
    pub fn duration(&self) -> f32 {
        let clips=self.timeline().clips.iter().fold(0.0_f64, |longest, clip|longest.max(clip.start+clip.duration));
        let parents=concat_project::compound::nodes(self.timeline()).ok().into_iter()
            .flat_map(|nodes|nodes.into_values().map(|node|node.origin+node.duration))
            .fold(clips,f64::max);
        parents as f32
    }

    /// Clip edges, the playhead and zero all pull, and the nearest inside
    /// the threshold wins.
    /// How far a moving set of clips should shift so the nearest of its
    /// edges - any clip's start or end - lands on a snap target: the
    /// origin, the playhead, or an edge of a clip that is not moving. Zero
    /// when nothing is in reach. A drag used to snap only the dragged
    /// clip's start, so an end never met the next clip (reported on
    /// Reddit), and a group could snap to where its own clips had been.
    pub fn snap_shift(&self, edges: &[f64], threshold: f64, moving: &[&str]) -> f64 {
        if !self.lanes.snap {
            return 0.0;
        }
        let moving:std::collections::HashSet<_>=moving.iter().copied().collect();
        let mut targets=vec![f64::from(self.compound_view_bounds().map_or(0.0,|b|b.0)),f64::from(self.playhead)];
        targets.extend(self.visible_snap_edges(&moving, false));
        targets.sort_by(f64::total_cmp);
        let mut best=0.0;let mut best_distance=threshold;
        for &edge in edges {
            let i=targets.partition_point(|v|*v<edge);
            for j in [i.checked_sub(1),Some(i)].into_iter().flatten(){
                if let Some(&target)=targets.get(j){
                    let distance=(target-edge).abs();
                    if distance<best_distance{best=target-edge;best_distance=distance;}
                }
            }
        }
        best
    }

    /// Publish the same logical edges used by the timeline rectangles.
    /// A collapsed parent contributes only its outer span, never hidden child cuts.
    fn visible_snap_edges(&self, selected: &HashSet<&str>, moving: bool) -> Vec<f64> {
        let compounds = self.collapsed_compounds();
        let selected_groups: HashSet<&str> = self.timeline().clips.iter()
            .filter(|c| selected.contains(c.id.as_str()))
            .filter_map(|c| self.scoped_collapsed(c)).collect();
        let mut seen = HashSet::new();
        let mut edges = Vec::new();
        for clip in &self.timeline().clips {
            if !self.scoped_clip(clip) { continue; }
            if let Some(group) = self.scoped_collapsed(clip) {
                if let Some((_, start, duration, _)) = compounds.get(group) {
                    if !seen.insert(group) { continue; }
                    let selected_parent = selected_groups.contains(group);
                    if selected_parent == moving { edges.extend([*start, *start + *duration]); }
                    continue;
                }
            }
            if self.timeline().track(&clip.track_id).is_some_and(|t| t.visible)
                && selected.contains(clip.id.as_str()) == moving {
                edges.extend([clip.start, clip.start + clip.duration]);
            }
        }
        edges
    }

    pub fn snapped(&self, time: f32, threshold: f32, exclude: &str) -> f32 {
        if !self.lanes.snap {
            return time;
        }
        let mut best = time;
        let mut best_distance = threshold;
        let mut consider = |target: f32| {
            let distance = (target - time).abs();
            if distance < best_distance {
                best = target;
                best_distance = distance;
            }
        };
        consider(self.compound_view_bounds().map_or(0.0, |b| b.0));
        consider(self.playhead);
        let excluded = HashSet::from([exclude]);
        for edge in self.visible_snap_edges(&excluded, false) {
            consider(edge as f32);
        }
        best
    }

    // ── changing the edit ──

    /// Applies one command to the session and reports the id it minted.
    /// A refusal becomes a notice; the echo, if any, is dropped either way,
    /// because the session's project is the truth again.
    /// Logs one line of the activity trail, folding a burst of one kind
    /// of message into its first line and, when the burst ends - a
    /// different message, an edit, or a pause - one line with the count.
    fn note_activity(&mut self, activity: crate::panes::Activity) {
        use crate::panes::Burst;
        let now = std::time::Instant::now();
        let Some(key) = activity.burst else {
            self.end_burst();
            log::log!(activity.level, "{}", activity.line);
            return;
        };
        match &mut self.activity_burst {
            Some(burst) if burst.key == key && now.duration_since(burst.last) < Burst::GAP => {
                burst.count += 1;
                burst.line = activity.line;
                burst.last = now;
            }
            _ => {
                self.end_burst();
                log::log!(activity.level, "{}", activity.line);
                self.activity_burst = Some(Burst {
                    key,
                    line: activity.line,
                    count: 1,
                    began: now,
                    last: now,
                });
            }
        }
    }

    /// Ends the burst being folded, if one is, with its count.
    fn end_burst(&mut self) {
        if let Some(burst) = self.activity_burst.take() {
            burst.flush();
        }
    }

    fn protect_tracks(&self, command: Command) -> Command {
        if command.is_view_state() {
            return command;
        }
        let locked_tracks: Vec<_> = self.timeline().tracks.iter().filter(|t|self.locked(&t.id)).map(|t|t.id.clone()).collect();
        let command=if !self.production_transaction && !matches!(&command,Command::SetCompoundStyle{..}|Command::SetCompoundGeometry{..}|Command::EditCompoundChildren{..}|Command::RetimeCompound{..}|Command::SetNestedClipGroupCollapsed{..}){
            if let Some(group)=&self.compound_edit_scope{
                Command::EditCompoundChildren{group_id:group.clone(),locked_tracks:locked_tracks.clone(),command:Box::new(command)}
            }else{command}
        }else{command};
        if locked_tracks.is_empty() { command } else {
            Command::ProtectTrackLocks {timeline_id:self.timeline().id.clone(),locked_tracks,command:Box::new(command)}
        }
    }

    pub fn apply(&mut self, command: Command) -> Option<String> {
        if self.session.is_none() {
            return None;
        }
        match self.apply_result(command) {
            Ok(view) => view.created_id,
            Err(error) => {
                self.notify(&error, true);
                None
            }
        }
    }

    /// The same edit path used by the GUI, with a truthful result for a
    /// live automation caller. This preserves track locks and undo history.
    pub(crate) fn apply_result(&mut self, command: Command) -> Result<concat_host::session::EditorView, String> {
        self.apply_result_prepared(command, None)
    }

    fn apply_result_prepared(&mut self, command: Command, prepared: Option<concat_host::session::PreparedSpeechDucking>) -> Result<concat_host::session::EditorView, String> {
        // An edit ends whatever burst the view was in.
        self.end_burst();
        log::info!("edit: {}", command_name(&command));
        self.flush_commit();
        self.echo = None;
        // Anything but an inspector commit ends the coalescing window; the
        // commit path sets `last_commit` again right after calling here.
        self.last_commit = None;
        let chosen = matches!(command, Command::SetTimelineVideo { .. });
        if prepared.is_some() && (self.compound_edit_scope.is_some() || self.production_transaction) {
            return Err("Apply speech ducking outside compound and production batch editing".into());
        }
        let locked_tracks = self.timeline().tracks.iter().filter(|t| self.locked(&t.id)).map(|t| t.id.clone()).collect();
        let command = self.protect_tracks(command);
        let session = self.session.as_mut().ok_or_else(|| "No project is open".to_owned())?;
        let before = session.video().color_space;
        let view = match prepared {
            Some(prepared) => session.apply_prepared_speech_ducking(prepared, locked_tracks)?,
            None => session.apply(command)?,
        };
        let after = session.video().color_space;
        if self.production_transaction {
            // Native bulk callbacks use this counter to detect success.
            // Publish/cache/autosave work is deferred until final commit.
            self.revision += 1;
            return Ok(view);
        }
        self.after_change();
        if !chosen {
            self.tell_of_hdr(before, after);
        }
        Ok(view)
    }

    /// Execute only against the currently open project, on the GUI thread.
    /// Never adopt or reopen a second session for the same folder.
    pub(crate) fn live_request(&mut self, request: concat_api::Request) -> Result<concat_api::Reply, concat_api::ApiError> {
        self.live_request_prepared(request, None, None)
    }

    pub(crate) fn live_request_prepared(
        &mut self,
        request: concat_api::Request,
        prepared: Option<concat_host::session::PreparedSpeechDucking>,
        prepared_hyperframes: Option<Command>,
    ) -> Result<concat_api::Reply, concat_api::ApiError> {
        use concat_api::{ApiError, ErrorCode, Reply, Request};
        if matches!(&request, Request::ProjectList) {
            let Some(session) = self.session.as_ref() else {
                return Ok(Reply::Projects(Vec::new()));
            };
            let settings = session.settings();
            let path = session.path().to_owned();
            let opened_at = projects::list(&self.host.dirs.config).into_iter()
                .find(|info| info.path == path).map_or(0, |info| info.opened_at);
            return Ok(Reply::Projects(vec![ProjectInfo {
                path, name: settings.name, width: settings.width, height: settings.height,
                rate_num: settings.rate_num, rate_den: settings.rate_den, opened_at,
            }]));
        }
        // Recent management is scoped to idle Home and uses the same host
        // engine as the GUI. Never route deletion through a timeline edit.
        match &request {
            Request::ProjectRecentList => return self.live_recent_list(),
            Request::ProjectDelete { .. } | Request::ProjectRemoveFromRecent { .. } =>
                return self.live_recent_mutate(&request),
            _ => {}
        }
        // Home navigation is distinct from legacy project_open (attach-only).
        match &request {
            Request::LiveInspect { path, action, args } if path == "project-home" && action == "project_home_list" => {
                return self.live_home_list(args);
            }
            Request::LiveBulk { path, spec } if path == "project-home" => {
                return self.live_home_mutate(spec);
            }
            _ => {}
        }
        // Home-only builder actions do not resolve arbitrary paths or open a project.
        match &request {
            Request::LiveInspect { path, action, args } if path == "c-builder-home" && action == "c_builder_status" => {
                if !args.as_object().is_some_and(|fields| fields.is_empty()) {
                    return Err(ApiError::invalid("Builder status takes no arguments"));
                }
                return self.live_builder_status();
            }
            Request::LiveBulk { path, spec } if path == "c-builder-home" && matches!(spec["action"].as_str(), Some("c_builder_execute" | "c_builder_cancel")) => {
                return self.live_builder_mutate(spec);
            }
            _ => {}
        }
        let path = match &request {
            Request::ProjectOpen { path } | Request::ProjectGet { path } | Request::LiveInspect { path, .. } |
            Request::ProjectDocument { path } | Request::ProjectSave { path, .. } |
            Request::ProjectSetVideo { path, .. } | Request::EditApply { path, .. } | Request::LiveBulk { path, .. } |
            Request::MediaImport { path, .. } | Request::HyperFramesImport { path, .. } |
            Request::HyperFramesMediaProbe { path, .. } | Request::HyperFramesMediaFilmstrip { path, .. } |
            Request::HyperFramesAddSource { path, .. } |
            Request::EditUndo { path } | Request::EditRedo { path } |
            Request::PreviewFrame { path, .. } | Request::PreviewFramesStart { path, .. } |
            Request::PreviewFramesStatus { path, .. } | Request::PreviewFramesCancel { path, .. } |
            Request::PreviewFramesResume { path, .. } => path,
            _ => return Err(ApiError::new(ErrorCode::Refused,
                "Live mode only edits the open GUI project. Use the GUI for project creation, closing and export.")),
        };
        let session = self.session.as_ref().ok_or_else(|| ApiError::new(ErrorCode::NotOpen, "Open a project in Concat first"))?;
        // Use the exact path from project_list; do not resolve a remote path.
        if session.path() != path.as_str() {
            return Err(ApiError::new(ErrorCode::Refused, "Project is not the currently open GUI project"));
        }
        match &request {
            Request::ProjectOpen { .. } | Request::ProjectGet { .. } => return Ok(Reply::View(Box::new(session.view()))),
            Request::ProjectDocument { .. } => return Ok(Reply::Document(session.document())),
            Request::LiveInspect { action, args, .. } => return self.live_inspect(action, args),
            _ => {}
        }
        // Manual gestures and the recording transport own the edit while
        // active. Never replace a drag's echo or an in-flight take.
        // The painting flag is a brush preference (true by default), not
        // evidence of an active stroke. Guard the actual pointer gesture.
        // Keep refusals specific so callers can recover without stopping or
        // dismissing user-controlled editor state on their behalf.
        let busy_reason = if self.echo.is_some() || self.drag_request.is_some() {
            Some("A timeline drag is active. Finish or cancel it in the editor, then retry; no MCP edit was applied.")
        } else if self.commit_pending {
            Some("A timeline edit is still committing. Wait for it to finish, then retry; no new MCP edit was applied.")
        } else if self.playing {
            Some("Timeline playback is active. Pause playback in the editor, then retry; MCP will not stop playback.")
        } else if self.voiceover.recording() {
            Some("Voiceover recording is active. Finish or stop recording in the editor, then retry; MCP will not stop it.")
        } else if self.gesture.blocks_live_edit() {
            Some("An editor gesture is active. Finish or cancel it in the editor, then retry.")
        } else if self.confirm.is_some() {
            Some("A confirmation dialog is open. Resolve it in the editor, then retry.")
        } else if self.cb_home {
            Some("C Builder Home is active. Return to the timeline, then retry.")
        } else if self.export.open {
            Some("The export dialog is open. Close or finish it in the editor, then retry.")
        } else {
            None
        };
        if let Some(reason) = busy_reason {
            if !matches!(&request, Request::PreviewFramesStatus { .. } | Request::PreviewFramesCancel { .. }) {
                return Err(ApiError::new(ErrorCode::Busy, reason));
            }
        }
        if let Request::HyperFramesImport { expected_revision, .. }
            | Request::HyperFramesAddSource { expected_revision, .. } = &request {
            let snapshot = serde_json::to_value(self.project())
                .map_err(|error| ApiError::failed(format!("Could not inspect current project revision: {error}")))?;
            let current_revision = concat_mcp::production::revision(&snapshot);
            if expected_revision != &current_revision {
                return Err(ApiError::new(ErrorCode::Refused,
                    "Project changed while HyperFrames was rendering. Re-read the timeline and start a new render before importing."));
            }
        }
        if let Request::PreviewFrame {time,output,width,height,..} = &request {
            if output.is_some() { return Err(ApiError::new(ErrorCode::Refused,"Live preview is inline only")); }
            if width.is_some()!=height.is_some(){return Err(ApiError::invalid("Supply both preview dimensions"));}
            let session=self.session.as_ref().ok_or_else(||ApiError::new(ErrorCode::NotOpen,"Project closed"))?;
            let frame_rate = live_hyperframes_frame_rate(session);
            let base_clips = expanded_session_hyperframes_clips(session)?;
            return concat_api::live_session_picture_with_external_clips(
                session,
                &self.host.titles,
                &self.host.monitor,
                *time,
                (*width).zip(*height),
                base_clips,
                |sources| {
                    let (frame_width, frame_height) = sources.dimensions();
                    for external in sources.external_layers() {
                        let workspace = external.path.strip_prefix("hyperframes://")
                            .ok_or_else(|| "Invalid HyperFrames workspace reference".to_owned())?;
                        let project_root = Path::new(workspace).parent()
                            .ok_or_else(|| "HyperFrames workspace has no project root".to_owned())?;
                        let png = concat_mcp::hyperframes_preview_composition_frame_at_rate(
                            &project_root.to_string_lossy(),
                            &external.composition_id,
                            external.source_time,
                            frame_rate,
                            1920,
                            1080,
                            serde_json::Value::Null,
                        ).map_err(|error| error.to_string())?;
                        let mut overlay = image::load_from_memory(&png)
                            .map_err(|error| format!("HyperFrames PNG decode: {error}"))?
                            .to_rgba8();
                        if overlay.dimensions() != (frame_width, frame_height) {
                            overlay = image::imageops::resize(
                                &overlay,
                                frame_width,
                                frame_height,
                                image::imageops::FilterType::Lanczos3,
                            );
                        }
                        let frame = concat_core::frame::Frame::from_srgb_rgba(
                            frame_width,
                            frame_height,
                            overlay.into_raw(),
                        ).ok_or_else(|| "HyperFrames PNG did not match the live preview dimensions".to_owned())?;
                        sources.set_external_layer_frame(
                            &external.handle,
                            Arc::new(frame),
                            external.opacity_multiplier(),
                        )?;
                    }
                    Ok(())
                },
            ).map(Reply::Picture);
        }
        match &request {
            Request::PreviewFramesStart { times, request_id, frame_ids, max_side, start_index, batch_limit, concurrency, .. } => {
                let external_revision = live_hyperframes_revision(session)?;
                let base_clips = expanded_session_hyperframes_clips(session)?;
                let result = self.host.preview_jobs.start_with_external_layers(
                    session, &self.host.titles, &self.host.monitor,
                    concat_api::PreviewFramesSpec {
                        path: path.to_owned(), times: times.clone(), request_id: request_id.clone(),
                        frame_ids: frame_ids.clone(), max_side: *max_side, start_index: *start_index,
                        batch_limit: *batch_limit, concurrency: *concurrency, external_revision,
                    },
                    base_clips,
                    hyperframes_preview_provider(live_hyperframes_frame_rate(session)),
                )?;
                return Ok(Reply::Document(result));
            }
            Request::PreviewFramesStatus { job, after_index, include_frames, .. } => {
                let external_revision = live_hyperframes_revision(session)?;
                let result = self.host.preview_jobs.status_with_external_revision(
                    session, job, *after_index, *include_frames, external_revision.as_deref(),
                )?;
                return Ok(Reply::Document(result));
            }
            Request::PreviewFramesCancel { job, .. } => {
                self.host.preview_jobs.cancel(session.path(), job)?;
                return Ok(Reply::Done(concat_api::Done {}));
            }
            Request::PreviewFramesResume { job, mode, concurrency, .. } => {
                let external_revision = live_hyperframes_revision(session)?;
                let base_clips = expanded_session_hyperframes_clips(session)?;
                let result = self.host.preview_jobs.resume_with_external_layers(
                    session, &self.host.titles, &self.host.monitor, job, mode, *concurrency,
                    external_revision, base_clips,
                    hyperframes_preview_provider(live_hyperframes_frame_rate(session)),
                )?;
                return Ok(Reply::Document(result));
            }
            _ => {}
        }
        let refusal = |error: String| ApiError::new(ErrorCode::Refused, error);
        let result = match request {
            Request::LiveBulk { spec, .. } => self.live_production(spec),
            Request::HyperFramesImport { .. } => {
                let command = prepared_hyperframes.ok_or_else(|| ApiError::failed(
                    "The verified HyperFrames media command was not prepared"
                ))?;
                self.apply_result(command)
                    .map(|view| Reply::View(Box::new(view))).map_err(refusal)
            }
            Request::HyperFramesAddSource { .. } => {
                let command = prepared_hyperframes.ok_or_else(|| ApiError::failed(
                    "The validated HyperFrames source command was not prepared"
                ))?;
                self.apply_result(command)
                    .map(|view| Reply::View(Box::new(view))).map_err(refusal)
            }
            Request::HyperFramesMediaProbe { path, file, job_id } => {
                let output = validate_live_hyperframes_render_file(&path, &file, &job_id)?;
                let output = output.to_str()
                    .ok_or_else(|| ApiError::invalid("HyperFrames render path is not valid Unicode"))?;
                Ok(Reply::Media(media::probe(output).map_err(refusal)?))
            }
            Request::HyperFramesMediaFilmstrip { path, file, job_id, count, height } => {
                if !(2..=12).contains(&count) || !(64..=240).contains(&height) {
                    return Err(ApiError::invalid("Filmstrip count must be 2–12 and height 64–240"));
                }
                let output = validate_live_hyperframes_render_file(&path, &file, &job_id)?;
                let output = output.to_str()
                    .ok_or_else(|| ApiError::invalid("HyperFrames render path is not valid Unicode"))?;
                let frame = media::filmstrip(output, count, height).map_err(refusal)?;
                Ok(Reply::Picture(concat_api::picture_from_pixels(
                    frame.width(), frame.height(), frame.pixels(),
                )?))
            }
            Request::MediaImport { file, copy_to_project, provenance, .. } => {
                let project_path = self.session.as_ref()
                    .ok_or_else(|| ApiError::new(ErrorCode::NotOpen, "Project closed"))?
                    .path().to_owned();
                let source_path = Path::new(&file).canonicalize()
                    .map_err(|e| refusal(format!("Could not resolve source image: {e}")))?;
                let source_text = source_path.to_str()
                    .ok_or_else(|| ApiError::invalid("Source image path is not valid Unicode"))?;
                let source_size = std::fs::metadata(&source_path).map_err(|e|
                    refusal(format!("Could not inspect source image: {e}")))?.len();
                if source_size > 256 * 1024 * 1024 {
                    return Err(refusal("Live MCP screenshot/image import is limited to 256 MiB; use Headless MCP for larger media.".into()));
                }
                let source = concat_host::media::probe(source_text).map_err(refusal)?;
                let display_name = source.to_new_media().name;
                if source.kind != model::MediaKind::Image {
                    return Err(refusal("Live MCP media import supports still images and screenshots only; use the GUI or Headless MCP for video/audio imports.".into()));
                }
                let project_root = Path::new(&project_path).canonicalize()
                    .map_err(|e| refusal(format!("Could not resolve project folder: {e}")))?;
                let cleanup_copy = |path: &Path| {
                    let _ = std::fs::remove_file(path);
                };
                let (import_path, created, content_sha256) = if copy_to_project {
                    let copied = concat_host::media::copy_to_project(&project_root, source_text).map_err(refusal)?;
                    (copied.path, copied.created_file, Some(copied.sha256))
                } else {
                    (Path::new(source_text).to_path_buf(), false, None)
                };
                let import_size = match std::fs::metadata(&import_path) {
                    Ok(metadata) => metadata.len(),
                    Err(error) => {
                        if created { cleanup_copy(&import_path); }
                        return Err(refusal(format!("Could not inspect imported image: {error}")));
                    }
                };
                if import_size > 256 * 1024 * 1024 {
                    if created { cleanup_copy(&import_path); }
                    return Err(refusal("Live MCP screenshot/image import is limited to 256 MiB; use Headless MCP for larger media.".into()));
                }
                let import_path_text = match import_path.to_str() {
                    Some(path) => path,
                    None => {
                        if created { cleanup_copy(&import_path); }
                        return Err(ApiError::invalid("Media path is not valid Unicode"));
                    }
                };
                let summary = if copy_to_project {
                    match concat_host::media::probe(import_path_text) {
                        Ok(summary) => summary,
                        Err(error) => {
                            if created { cleanup_copy(&import_path); }
                            return Err(refusal(error));
                        }
                    }
                } else { source };
                let mut item = summary.to_new_media();
                item.name = display_name;
                let digest = match content_sha256 {
                    Some(digest) => digest,
                    None => match concat_host::media::sha256_file(&source_path) {
                        Ok(digest) => digest,
                        Err(error) => {
                            if created { cleanup_copy(&import_path); }
                            return Err(refusal(error));
                        }
                    },
                };
                let provenance = match concat_host::media::make_provenance(&source_path, &digest, provenance) {
                    Ok(provenance) => provenance,
                    Err(error) => {
                        if created { cleanup_copy(&import_path); }
                        return Err(refusal(error));
                    }
                };
                let result = self.apply_result(Command::AddMediaWithProvenance { item, provenance });
                if result.is_err() && created { cleanup_copy(&import_path); }
                result.map(|view| Reply::View(Box::new(view))).map_err(refusal)
            }
            Request::EditApply { command, .. } => {
                self.apply_result_prepared(*command, prepared).map(|view| Reply::View(Box::new(view))).map_err(refusal)
            }
            Request::ProjectSetVideo { video, .. } => {
                let timeline_id = self.timeline().id.clone();
                self.apply_result(Command::SetTimelineVideo { timeline_id, video })
                    .map(|view| Reply::View(Box::new(view))).map_err(refusal)
            }
            Request::EditUndo { .. } => {
                self.undo();
                self.session.as_ref().map(|s| Reply::View(Box::new(s.view())))
                    .ok_or_else(|| ApiError::new(ErrorCode::NotOpen, "Project closed"))
            }
            Request::EditRedo { .. } => {
                self.redo();
                self.session.as_ref().map(|s| Reply::View(Box::new(s.view())))
                    .ok_or_else(|| ApiError::new(ErrorCode::NotOpen, "Project closed"))
            }
            Request::ProjectSave { name, .. } => {
                self.flush_commit();
                let session = self.session.as_mut().ok_or_else(|| ApiError::new(ErrorCode::NotOpen, "Project closed"))?;
                // Same ordered atomic save as the existing GUI/GPU save;
                // acknowledge only after it completes. Autosaves use the
                // same ticket order and cannot overwrite a newer snapshot.
                self.autosave.stop();
                let ticket = projects::ticket();
                match session.save_with(name.as_deref(), |path, document| {
                    match projects::save_ordered(path, document, ticket)? {
                        projects::Saved::Written => Ok(()),
                        projects::Saved::Superseded => Err("Save superseded by a newer snapshot".to_owned()),
                    }
                }) {
                    Ok(()) => {
                        self.project_name = session.settings().name;
                        self.dirty = false;
                        Ok(Reply::Done(concat_api::Done {}))
                    }
                    Err(error) => {
                        self.dirty = true;
                        self.schedule_autosave();
                        Err(ApiError::failed(error))
                    }
                }
            }
            _ => Err(ApiError::invalid("Unsupported live request")),
        };
        if result.is_ok() {
            if let Some(session) = self.session.as_ref() {
                self.host.preview_jobs.invalidate(session)?;
            }
        }
        result
    }

    /// [`Studio::apply`] as one move of an inspector gesture: the same
    /// bookkeeping, but the editor folds it into the gesture's undo step
    /// and the coalescing window stays open for the next move.
    fn apply_within(&mut self, gesture: &str, command: Command) -> Option<String> {
        // A knob's gesture, folded into one step; said at Debug, since a
        // dial turned is many of these.
        log::debug!("edit: {} ({gesture})", command_name(&command));
        self.echo = None;
        let command = self.protect_tracks(command);
        let session = self.session.as_mut()?;
        let before = session.video().color_space;
        match session.apply_within(Some(gesture), command) {
            Ok(view) => {
                let after = session.video().color_space;
                self.after_change();
                self.tell_of_hdr(before, after);
                view.created_id
            }
            Err(error) => {
                self.notify(&error, true);
                None
            }
        }
    }

    /// [`Studio::apply`], or [`Studio::apply_within`] when `gesture` names
    /// one: for the edits that are a step of their own from one caller and
    /// part of a larger step from another, as laying a copy is.
    fn apply_in(&mut self, gesture: Option<&str>, command: Command) -> Option<String> {
        match gesture {
            Some(gesture) => self.apply_within(gesture, command),
            None => self.apply(command),
        }
    }

    /// Says so when an edit turned the active timeline HDR - its first HDR
    /// clip, which the editor follows (see `Editor::follow_first_hdr`) - so
    /// the change is never a surprise, and says where it is set back.
    fn tell_of_hdr(&mut self, before: model::ColorSpace, after: model::ColorSpace) {
        if before.is_sdr() && after.is_hdr() {
            let name = self.timeline().name.clone();
            self.notify(&tf("studio.timelineNowHdr", &[&name]), false);
        }
    }

    /// The bookkeeping every change to the edit needs: the caches that
    /// follow the document, the autosave, the monitor and the mix.
    fn after_change(&mut self) {
        self.dirty = true;
        self.revision += 1;
        self.assign_media_rows();
        let survivors: HashSet<String> = self
            .timeline()
            .clips
            .iter()
            .map(|clip| clip.id.clone())
            .collect();
        self.selection.retain(|id| survivors.contains(id));
        if let Some(group)=&self.compound_edit_scope{if !self.timeline().clips.iter().any(|c|concat_project::compound::contains(c,group)){self.compound_edit_scope=None;}}
        self.schedule_autosave();
        self.sync_audio();
        self.request_media_art();
        self.request_preview();
        self.ensure_cutouts();
        self.ensure_stabilizers();
        self.ensure_regions();
    }

    pub fn undo(&mut self) {
        self.caption_preview.clear();
        self.flush_commit();
        self.last_commit=None;
        if let Some(session)=self.session.as_mut(){session.end_gesture();}
        self.echo = None;
        if let Some(session) = self.session.as_mut()
            && session.can_undo()
        {
            session.undo();
            self.after_change();
        }
    }

    pub fn redo(&mut self) {
        self.caption_preview.clear();
        self.flush_commit();
        self.last_commit=None;
        if let Some(session)=self.session.as_mut(){session.end_gesture();}
        self.echo = None;
        if let Some(session) = self.session.as_mut()
            && session.can_redo()
        {
            session.redo();
            self.after_change();
        }
    }

    /// Starts a gesture's preview: the echo is a clone of the project the
    /// pointer will mutate.
    pub fn begin_echo(&mut self) {
        if self.echo.is_none() {
            self.echo = Some(self.project().clone());
        }
    }

    pub fn echo_clip_mut(&mut self, id: &str) -> Option<&mut Clip> {
        self.echo.as_mut()?.active_mut().clip_mut(id)
    }

    fn schedule_autosave(&mut self) {
        // A second and a half after the last change, not after the first:
        // a drag that commits ten edits saves once.
        self.autosave.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(1500),
            || {
                crate::host::Shell::with(|shell, app| {
                    shell.studio.borrow_mut().save(false);
                    shell.studio.borrow().publish(&app, &shell.models);
                });
            },
        );
    }

    /// Writes the document, on a worker. `announce` says so on success;
    /// a failure is always said.
    pub fn save(&mut self, announce: bool) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        self.autosave.stop();
        let (path, document) = session.prepare_save(None);
        // Capture the write order with the snapshot, not later when a
        // worker happens to pick it up.
        let ticket = projects::ticket();
        self.dirty = false;
        spawn_in_project(
            move || if announce {projects::save_ordered(&path,&document,ticket)}else{projects::save_ordered(&path,&document,ticket)},
            move |studio, _, _, result| match result {
                Ok(_) if announce => studio.notify(&t("studio.projectSaved"), false),
                Ok(_) => {}
                Err(error) => {
                    studio.dirty = true;
                    studio.notify(&tf("studio.couldNotSave", &[&error]), true);
                }
            },
        );
    }

    /// Save the live Concat edit before handing its unchanged project to
    /// the GPU uploader. Existing local export and editing paths remain intact.
    #[cfg(windows)]
    pub fn save_for_gpu(&mut self) -> Option<String> {
        let Some(session) = self.session.as_mut() else {
            self.notify("Open a Concat project before sending it to GPU", true);
            return None;
        };
        // save_ordered uses the upstream atomic write + ticket ordering.
        // A screenshot of a preview is never a substitute for the saved edit.
        let (path, document) = session.prepare_save(None);
        self.autosave.stop();
        let ticket = projects::ticket();
        match projects::save_ordered(&path, &document, ticket) {
            Ok(_) => {
                self.dirty = false;
                Some(path)
            }
            Err(error) => {
                self.dirty = true;
                self.notify(&format!("GPU upload blocked; Concat save failed: {error}"), true);
                None
            }
        }
    }

    /// The audible clip set, handed to playback whenever the edit changes.
    /// Not while a library file has the speakers: the timeline's sound is
    /// handed back when it lets them go.
    pub(crate) fn sync_audio(&mut self) {
        if self.source.is_some() {
            return;
        }
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let specs = audio_specs(&session.flattened_clips());
        self.host
            .playback
            .set_clips(std::path::PathBuf::from(session.path()), specs);
    }

    // ── the monitor ──

    /// Asks the monitor for the frame at the playhead; see
    /// `MonitorPane`.
    pub fn request_preview(&mut self) {
        self.handle(crate::panes::Msg::Monitor(
            crate::panes::monitor::MonitorMsg::Request,
        ));
    }

    fn preview_window(time: f64) -> i64 {
        (time.max(0.0) / 4.0).floor() as i64
    }

    fn preview_window_range(window: i64) -> (f64, f64) {
        // Include a little history and enough look-ahead for the existing
        // monitor's decode prefetch. The four-second bucket is the cache key.
        let start = window as f64 * 4.0;
        ((start - 1.0).max(0.0), start + 6.0)
    }

    pub(crate) fn invalidate_preview_plan(&mut self) {
        use std::sync::atomic::Ordering;
        if let Some((_, _, _, _, cancel)) = self.flat_pending.take() {
            cancel.store(true, Ordering::Release);
        }
        self.flat = None;
        self.flat_window = -1;
        self.pending_frame_save = None;
        self.title_blocks.clear();
    }

    /// Flatten and paint a committed snapshot on the existing worker pool.
    /// No Slint or window GPU objects leave the GUI thread. A newer revision,
    /// seek or project invalidates pending work without blocking the event loop.
    fn prepare_preview_plan(&mut self, time: f64, width: u32, height: u32) {
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
        let revision = self.revision;
        let window = Self::preview_window(time);
        if let Some((r, w, h, old_window, cancel)) = &self.flat_pending {
            if (*r, *w, *h, *old_window) != (revision, width, height, window) {
                cancel.store(true, Ordering::Release);
            }
            // Do not enqueue hundreds of preparations during fast scrubbing.
            // The outstanding worker will request the newest frame on delivery.
            return;
        }
        let Some(session) = self.session.as_ref() else { return; };
        let project = session.project().clone();
        let dir = std::path::PathBuf::from(session.path());
        let titles = Arc::clone(&self.host.titles);
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        self.flat_pending = Some((revision, width, height, window, Arc::clone(&cancel)));
        let (start, end) = Self::preview_window_range(window);
        log::debug!("preview: preparing revision {revision}, window {window} ({start:.2}..{end:.2}s)");
        spawn_in_project(
            move || {
                let began = std::time::Instant::now();
                if worker_cancel.load(Ordering::Acquire) { return Ok(None); }
                concat_project::compound::render_specs(project.active()).map_err(|error| error.to_string())?;
                let mut clips = concat_export::flatten::flatten_timeline_in(&project, None, Some(&dir));
                expand_hyperframes_timeline_clips(&project, &dir, &mut clips)?;
                if worker_cancel.load(Ordering::Acquire) { return Ok(None); }
                let mut blocks = Vec::new();
                for title in titles.clips_in_range(&project, width, height, start, end,
                    &|| worker_cancel.load(Ordering::Acquire))
                {
                    blocks.push((title.clip_id, (title.block, title.offset)));
                    clips.push(title.clip);
                }
                if worker_cancel.load(Ordering::Acquire) { return Ok(None); }
                log::debug!("preview: prepared revision {revision}, window {window} in {} ms", began.elapsed().as_millis());
                Ok::<_, String>(Some((Arc::new(clips), blocks)))
            },
            move |studio, _, _, result| {
                if !studio.flat_pending.as_ref().is_some_and(|(_, _, _, _, active)| Arc::ptr_eq(active, &cancel)) {
                    return;
                }
                studio.flat_pending = None;
                let current = studio.revision == revision && studio.output_size() == (width, height);
                if current && !cancel.load(Ordering::Acquire) {
                    match result {
                        Ok(Some((clips, blocks))) => {
                            studio.flat = Some((revision, width, height, clips));
                            studio.flat_window = window;
                            studio.title_blocks.extend(blocks);
                        }
                        Ok(None) => {}
                        Err(error) => {
                            studio.pending_frame_save = None;
                            log::warn!("Preview preparation refused: {error}");
                            studio.notify(&format!("Preview refused: {error}"), true);
                            return;
                        }
                    }
                }
                // Preserve an explicit Save Frame request if it arrived while
                // the relevant title window was still being prepared.
                if let Some((saved_revision, at)) = studio.pending_frame_save.take() {
                    if saved_revision == studio.revision && at == studio.playhead && !studio.on_start {
                        studio.save_frame_as();
                        if studio.pending_frame_save.is_some() { return; }
                    }
                }
                studio.request_preview();
            },
        );
    }

    /// What the monitor draws at the playhead: the document flattened with
    /// its titles, plus the frame's own additions - a look being shown, a
    /// cutout being painted - and the session's settings. None without a
    /// project.
    pub fn preview_clips(
        &mut self,
    ) -> Option<(
        std::sync::Arc<Vec<concat_export::ExportClip>>,
        concat_project::DocumentSettings,
    )> {
        self.preview_clips_at(f64::from(self.preview_time()))
    }

    fn preview_clips_at(&mut self, time: f64) -> Option<(
        std::sync::Arc<Vec<concat_export::ExportClip>>,
        concat_project::DocumentSettings,
    )> {
        let session = self.session.as_ref()?;
        let settings = session.settings();
        // A library file on the monitor: its clip alone, flattened once.
        if let Some(source) = self.source.as_ref() {
            return Some((std::sync::Arc::clone(&source.clips), settings));
        }
        // The echo when there is one: a picture being dragged on the stage
        // is drawn where the pointer has it, not where the document last
        // had it. Same flattening the session does for itself, project
        // folder included: that is what names a cutout's masks, and
        // without it the monitor would show every cutout as shot.
        let project_dir = std::path::PathBuf::from(session.path());
        let (width, height) = self.output_size();
        // The flattening is the document's, not the frame's: kept between
        // frames of an unchanged document and handed over by pointer, so
        // playback and scrubbing neither flatten nor plan again. A gesture
        // in flight - the echo - is not the document, and flattens fresh.
        let window = Self::preview_window(time);
        let cached = self.echo.is_none()
            && self.flat_window == window
            && self.flat.as_ref().is_some_and(|(at, w, h, _)| *at == self.revision && *w == width && *h == height);
        let clips = if cached {
            std::sync::Arc::clone(&self.flat.as_ref().expect("checked").3)
        } else if self.echo.is_none() {
            // Save Frame has an explicit target; transient hover previews must
            // not continuously cancel its preparation.
            let target = self.pending_frame_save
                .filter(|(revision, at)| *revision == self.revision && *at == self.playhead)
                .map_or(time, |(_, at)| f64::from(at));
            self.prepare_preview_plan(target, width, height);
            return None;
        } else {
            // Do not cache a flattened, visually incorrect preview when the
            // saved compound appearance is malformed. Preserve the document.
            if let Err(error) = concat_project::compound::render_specs(self.timeline()) {
                log::warn!("Preview refused invalid compound: {error}");
                self.notify(&format!("Preview refused: {error}"), true);
                return None;
            }
            let mut clips = concat_export::flatten::flatten_timeline_in(
                self.project(),
                None,
                Some(&project_dir),
            );
            if let Err(error) = expand_hyperframes_timeline_clips(self.project(), &project_dir, &mut clips) {
                log::warn!("Preview refused HyperFrames binding: {error}");
                self.notify(&format!("Preview refused: {error}"), true);
                return None;
            }
            // Titles, painted to pictures and rejoined; see concat-host's titles.
            if self.echo.is_some() {
                // A change in flight: the titles are painted in memory at
                // the monitor's size and handed to it as pixels - no file
                // per pointer step - and the blocks they report are scaled
                // back up to the output's terms, which the stage measures
                // in. Nothing is written until the change is committed.
                let (shown_w, shown_h) = crate::panes::monitor::MonitorPane::frame_size(
                    self.quality_of(),
                    (width, height),
                );
                let scale = f64::from(shown_w) / f64::from(width);
                let up = |px: u32| (f64::from(px) / scale).round() as u32;
                let up_off = |px: i32| (f64::from(px) / scale).round() as i32;
                for title in self
                    .host
                    .titles
                    .clips_live_in_range(self.project(), shown_w, shown_h,
                        Self::preview_window_range(window).0, Self::preview_window_range(window).1)
                {
                    self.title_blocks.insert(
                        title.clip_id,
                        (
                            (up(title.block.0), up(title.block.1)),
                            (up_off(title.offset.0), up_off(title.offset.1)),
                        ),
                    );
                    if let Some(frame) = title.frame {
                        self.host
                            .monitor
                            .hold_still(std::path::Path::new(&title.clip.path), frame);
                    }
                    clips.push(title.clip);
                }
            }
            std::sync::Arc::new(clips)
        };
        // The frame's own additions - a look being shown, a cutout being
        // painted - go on a copy, so the kept list stays the document's.
        let mut own: Option<Vec<concat_export::ExportClip>> = None;
        // The look being shown before it is laid down goes into this
        // frame only, as the layer it would be: over every track, the
        // whole way along, at full strength. The timeline is as it was.
        if let Some(filter_id) = self.audition.clone() {
            let effects = vec![AppliedFilter::new(filter_id)];
            let track = clips
                .iter()
                .map(|flat| flat.track)
                .max()
                .map_or(0, |top| top + 1);
            own.get_or_insert_with(|| (*clips).clone())
                .push(concat_export::ExportClip {
                    muted: true,
                    volume: 0.0,
                    effects,
                    has_audio: Some(false),
                    ..concat_export::ExportClip::blank(
                        concat_export::ClipKind::Layer,
                        0.0,
                        f64::from(self.duration()).max(1.0),
                        track,
                    )
                });
        }
        // A library effect can be previewed on the selected target without
        // changing the project, an applied instance, or its Undo history.
        if let Some(effect_id) = self.effect_selected.as_deref()
            && let Some(clip_id) = self.sole_selection()
            && let Some(clip) = self.clip(&clip_id)
            && matches!(clip.kind, model::ClipKind::Image | model::ClipKind::Video)
            && let Some(media) = self.project().media_by_id(&clip.media_id)
            && let Some(track) = self.timeline().tracks.iter()
                .position(|track| track.id == clip.track_id)
        {
            let draft = self.effect_application(effect_id);
            if let Some(flat) = own.get_or_insert_with(|| (*clips).clone())
                .iter_mut().find(|flat| {
                    flat.track == track && flat.path == media.path
                        && (flat.start - clip.start).abs() < 1e-6
                        && (flat.duration - clip.duration).abs() < 1e-6
                })
            {
                model::upsert_effect(&mut flat.effects, draft);
            }
        }
        // While the brushes are out, the clip being painted is drawn with
        // its cutout tinted over the whole picture rather than cut, so a
        // stroke shows what it grabbed against what it left.
        if self.painting
            && let Some(target) = self.paint_target()
            && let Some(media) = self.project().media_by_id(&target.media_id)
        {
            let (path, start) = (media.path.clone(), target.start);
            if let Some(flat) = own
                .get_or_insert_with(|| (*clips).clone())
                .iter_mut()
                .find(|flat| flat.path == path && (flat.start - start).abs() < 1e-6)
            {
                flat.highlighted = true;
            }
        }
        if let Some(preview)=self.caption_preview_overlay(own.as_deref().unwrap_or(clips.as_ref()),width,height) {own=Some(preview);}
        let clips = own.map(std::sync::Arc::new).unwrap_or(clips);
        Some((clips, settings))
    }

    // ── playback ──

    pub fn play_toggle(&mut self) {
        self.stop_glide();
        // A voiceover take owns the transport while it runs: Space, the
        // monitor's button and the keymap's play pause or resume the take
        // and the picture together, never the picture alone.
        if let Some(msg) = self.voiceover.on_play() {
            self.handle(crate::panes::Msg::Voiceover(msg));
            return;
        }
        // The monitor's play button and Space play what it shows.
        if self.source.is_some() {
            self.source_toggle();
            return;
        }
        if self.playing {
            self.pause();
            return;
        }
        if self.session.is_none() {
            return;
        }
        // Playing from the tail would sit there doing nothing, so the
        // button rewinds first - what every editor does.
        if self.playhead >= self.duration() {
            self.playhead = 0.0;
        }
        // The transport owns the monitor from here; a frame from under a
        // pointer that happens to be over the lanes must not stay on it.
        self.end_hover();
        self.playing = true;
        log::debug!("playback: playing from {:.3}s", self.playhead);
        self.host.playback.play(f64::from(self.playhead));
        self.wake_meters();
        // The clock is the audio device's. This looks at it far more often
        // than any timeline's frame rate and acts only when the frame under
        // it changes, so each frame is asked for within a few milliseconds of
        // its time instead of whenever a fixed 30 Hz beat next comes round -
        // which at 24, 25 or 60 fps is unevenly late, and reads as judder.
        let mut shown: Option<i64> = None;
        self.transport.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(8),
            move || {
                crate::host::Shell::with(|shell, app| {
                    {
                        let mut studio = shell.studio.borrow_mut();
                        let end = studio.duration();
                        let position = studio.host.playback.position_now() as f32;
                        let fps = studio.project().active().video.rate();
                        let frame = (f64::from(position) * fps + 1e-6).floor() as i64;
                        if position < end && shown == Some(frame) {
                            return;
                        }
                        shown = Some(frame);
                        studio.playhead = position.min(end);
                        // The view follows: a playhead that runs off the
                        // right edge, or sits off the left, pages the lanes
                        // to it, the way every editor keeps the cut in view.
                        // A phone's lanes glide instead, the playhead held
                        // at their middle.
                        if studio.lanes.centred {
                            let playhead = studio.playhead;
                            studio.lanes.recentre(playhead);
                        } else if let Some((low, high)) = studio.lanes.published_span() {
                            let screen = (high - low) / 3.0;
                            let left = studio.lanes.scroll_left;
                            if screen > 0.0
                                && (studio.playhead > left + screen * 0.95
                                    || studio.playhead < left)
                            {
                                studio.lanes.scroll_left =
                                    (studio.playhead - screen * 0.05).max(0.0);
                            }
                        }
                        if position >= end {
                            studio.pause();
                        } else {
                            studio.request_preview();
                        }
                    }
                    shell.studio.borrow().publish_lanes(&app, &shell.models);
                });
            },
        );
    }

    pub fn pause(&mut self) {
        // The picture stopped from anywhere - a seek, a step, an edit -
        // stops the take with it. The panel's own pause comes through here
        // with the pane taken out of the studio, so it is not sent back.
        let at_end = self.playhead >= self.duration();
        if let Some(msg) = self.voiceover.on_pause(at_end) {
            self.handle(crate::panes::Msg::Voiceover(msg));
            return;
        }
        if self.playing {
            log::debug!("playback: paused at {:.3}s", self.playhead);
        }
        let was_playing = self.playing;
        self.playing = false;
        self.transport.stop();
        self.host.playback.pause();
        // The textures playback streamed through are let go once it stops.
        if was_playing {
            self.host.monitor.shrink();
        }
    }

    /// Moves the playhead, the transport with it, and asks for the frame.
    /// Never before zero; past the end of the content only when Settings
    /// lets it, which is the default, so the ruler can be clicked beyond the
    /// last clip and something placed at the playhead there.
    pub fn seek(&mut self, seconds: f32) {
        // The playhead belongs to a voiceover take until it stops: moved
        // under it, the words would land away from the frames they were
        // spoken to.
        if let Some(first) = self.voiceover.on_seek() {
            if first {
                self.notify(&t("voiceover.playheadHeld"), false);
            }
            return;
        }
        // The timeline was clicked: it has the monitor back.
        self.close_source();
        self.playhead = seconds.max(0.0);
        if let Some((start,end))=self.compound_view_bounds(){self.playhead=self.playhead.clamp(start,end);}
        if self.prefs.playhead_stops_at_end {
            self.playhead = self.playhead.min(self.duration().max(0.0));
        }
        // A phone's lanes move under a playhead held at their middle.
        self.lanes.recentre(self.playhead);
        self.host.playback.seek(f64::from(self.playhead));
        self.request_preview();
    }

    // ── the phone's throw ──

    /// A finger landed on the phone's lanes, or two began a pinch: a glide
    /// still running stops where it is, the way a list does under a
    /// thumb, and the scrubs from here are the new gesture's samples.
    pub fn finger_held(&mut self) {
        self.stop_glide();
        self.coast.tracker.clear();
        self.coast.tracking = true;
    }

    /// A scrub: the playhead goes to `seconds`, and while a finger is on
    /// the phone's lanes, where it went is a sample of how fast they move.
    pub fn scrub(&mut self, seconds: f32) {
        self.seek(seconds.max(0.0));
        if self.coast.tracking {
            let at = self.coast.clock();
            self.coast.tracker.push(at, f64::from(self.playhead));
        }
    }

    /// The finger that dragged the phone's lanes along the cut has let go:
    /// they carry on at its speed and run down, scrubbing as they go.
    /// Nothing while playing - the transport owns the playhead then - and
    /// nothing for a finger that stopped before it lifted.
    pub fn finger_lifted(&mut self) {
        let tracking = std::mem::replace(&mut self.coast.tracking, false);
        if !tracking || self.playing || !self.lanes.centred {
            return;
        }
        // Thrown in pixels, so the friction and the thresholds mean the
        // same at every zoom; each step goes back to seconds at the zoom
        // of the moment.
        let per_pixel = f64::from(self.lanes.seconds_per_pixel.max(1e-6));
        let speed = self.coast.tracker.velocity(self.coast.clock()) / per_pixel;
        let Some(glide) = crate::panes::glide::Glide::thrown(speed) else {
            return;
        };
        let limit = self.duration().max(self.playhead);
        self.coast.glide = Some((glide, std::time::Instant::now(), limit));
        // A beat a frame, only while it moves: nothing is drawn for a glide
        // that is not running.
        self.glide_beat.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(16),
            || {
                crate::host::Shell::with(|shell, app| {
                    shell.studio.borrow_mut().glide_step();
                    shell.studio.borrow_mut().refresh_art();
                    shell.studio.borrow().publish_lanes(&app, &shell.models);
                });
            },
        );
    }

    /// One beat of a glide: as far as it has run since the last, never
    /// before the start of the cut or past `limit`, and the end of it
    /// when it has slowed to nothing or reached either.
    fn glide_step(&mut self) {
        let Some((mut glide, since, limit)) = self.coast.glide else {
            self.glide_beat.stop();
            return;
        };
        let (moved, going) = glide.step(since.elapsed().as_secs_f64());
        let per_pixel = f64::from(self.lanes.seconds_per_pixel);
        let wanted = f64::from(self.playhead) + moved * per_pixel;
        let limit = f64::from(limit);
        let reached = wanted <= 0.0 || wanted >= limit;
        self.seek(wanted.clamp(0.0, limit) as f32);
        if going && !reached {
            self.coast.glide = Some((glide, since, limit as f32));
        } else {
            self.stop_glide();
        }
    }

    /// Ends a glide, if one is running.
    pub fn stop_glide(&mut self) {
        self.coast.glide = None;
        self.glide_beat.stop();
    }

    // ── the preview axis ──

    /// The instant the monitor shows: the pointer's while it crosses the
    /// lanes with the preview axis on, else the playhead's.
    pub fn preview_time(&self) -> f32 {
        if let Some(source) = self.source.as_ref() {
            return source.time as f32;
        }
        self.hover.unwrap_or(self.playhead)
    }

    /// The pointer is over the lanes at `seconds`. Nothing while playing -
    /// the transport owns the monitor then - and nothing with the axis off.
    pub fn hover(&mut self, seconds: f32) {
        if !self.prefs.preview_axis || self.playing {
            return;
        }
        let seconds = seconds.max(0.0);
        if self.hover == Some(seconds) {
            return;
        }
        self.hover = Some(seconds);
        if self.prefs.preview_axis_audio {
            // A burst of the sound under the pointer: the engine plays from
            // there and is stopped a beat later, then put back where the
            // playhead is, so the next Play starts where the cut says.
            self.host.playback.play(f64::from(seconds));
            let playhead = f64::from(self.playhead);
            self.hover_hush.start(
                slint::TimerMode::SingleShot,
                std::time::Duration::from_millis(120),
                move || {
                    crate::host::Shell::with(|shell, _| {
                        let studio = shell.studio.borrow();
                        if !studio.playing {
                            studio.host.playback.pause();
                            studio.host.playback.seek(playhead);
                        }
                    });
                },
            );
        }
        self.request_preview();
    }

    /// The pointer left the lanes, or the axis went off: the monitor is the
    /// playhead's again.
    pub fn end_hover(&mut self) {
        if self.hover.take().is_some() {
            self.request_preview();
        }
    }

    // ── the bin ──

    /// Gives every media item the row Slint knows it by; see
    /// `MediaBin::assign_rows`.
    fn assign_media_rows(&mut self) {
        let mut bin = std::mem::take(&mut self.media);
        bin.assign_rows(self.project());
        self.media = bin;
    }

    /// Decodes art for every media item that has none yet: its pictures
    /// and the waveform of its default audio stream - and, for every clip
    /// that plays another of its media's streams, that stream's waveform
    /// too, so a lane shows the sound it will make.
    pub(crate) fn request_media_art(&mut self) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let project_path = session.path().to_owned();
        // With proxies on in Settings, a file larger than HD gets a proxy
        // for playback and the filmstrips, written once on the scheduler's
        // proxy lane; see concat_host::proxy. Asked once per file per
        // project. Off, the default, nothing is written.
        type Unproxied = (
            String,
            String,
            u32,
            u32,
            Option<concat_media::ColorRange>,
            bool,
        );
        let unproxied: Vec<Unproxied> = self
            .project()
            .media
            .iter()
            .filter(|_| self.prefs.proxies)
            .filter(|item| item.kind == model::MediaKind::Video && !item.placeholder)
            .filter(|item| !self.proxied.contains(&item.id))
            .filter_map(|item| {
                let (width, height) = (item.width?, item.height?);
                Some((
                    item.id.clone(),
                    item.path.clone(),
                    width,
                    height,
                    item.color_range.map(concat_export::engine_range),
                    item.color_space.is_hdr(),
                ))
            })
            .collect();
        for (id, path, width, height, range, hdr) in unproxied {
            concat_host::proxy::ensure(
                std::path::Path::new(&project_path),
                &path,
                width,
                height,
                range,
                hdr,
            );
            self.proxied.insert(id);
        }
        /// One job: the art key it fills, and what to decode.
        struct Want {
            key: String,
            id: String,
            path: String,
            kind: model::MediaKind,
            has_audio: bool,
            duration: Option<f64>,
            stream: Option<u32>,
            pictures: bool,
            /// The levels the file is read as, so the filmstrip reads the
            /// proxy written for that reading.
            range: Option<concat_media::ColorRange>,
        }
        let project = self.project();
        let mut wanted: Vec<Want> = project
            .media
            .iter()
            .filter(|item| !item.placeholder && !item.path.is_empty())
            .filter(|item| {
                !self.art_pending.contains(&item.id) && !self.art_failed.contains(&item.id)
            })
            .filter(|item| {
                let needs_thumb = item.kind != model::MediaKind::Audio
                    && (!self.media.thumbs.contains_key(&item.id)
                        || !self.strips.contains_key(&item.id));
                let needs_peaks = (item.kind == model::MediaKind::Audio || item.has_audio)
                    && !self.peaks.contains_key(&item.id);
                needs_thumb || needs_peaks
            })
            .map(|item| Want {
                key: item.id.clone(),
                id: item.id.clone(),
                path: item.path.clone(),
                kind: item.kind,
                has_audio: item.has_audio,
                duration: item.duration,
                stream: None,
                pictures: item.kind != model::MediaKind::Audio,
                range: item.color_range.map(concat_export::engine_range),
            })
            .collect();
        // The other streams clips have chosen, once each.
        let mut asked: HashSet<String> = wanted.iter().map(|want| want.key.clone()).collect();
        for clip in project
            .timelines
            .iter()
            .flat_map(|timeline| timeline.clips.iter())
        {
            let Some(stream) = clip.audio_stream else {
                continue;
            };
            let Some(item) = project.media_by_id(&clip.media_id) else {
                continue;
            };
            if item.placeholder
                || item.path.is_empty()
                || !(item.kind == model::MediaKind::Audio || item.has_audio)
            {
                continue;
            }
            let key = art_key(&item.id, Some(stream));
            if self.peaks.contains_key(&key)
                || self.art_pending.contains(&key)
                || self.art_failed.contains(&key)
                || !asked.insert(key.clone())
            {
                continue;
            }
            wanted.push(Want {
                key,
                id: item.id.clone(),
                path: item.path.clone(),
                kind: item.kind,
                has_audio: item.has_audio,
                duration: item.duration,
                stream: Some(stream),
                pictures: false,
                range: item.color_range.map(concat_export::engine_range),
            });
        }
        for want in wanted {
            let Want {
                key,
                id,
                path,
                kind,
                has_audio,
                duration,
                stream,
                pictures,
                range,
            } = want;

            // The worker restores cached pictures before decoding missing art.
            // Never scan cache directories or read JPEGs on the event loop.

            let needs_peaks =
                (kind == model::MediaKind::Audio || has_audio) && !self.peaks.contains_key(&key);
            if !pictures && !needs_peaks {
                continue;
            }

            self.art_pending.insert(key);
            let project = project_path.clone();
            // On the artwork lane, a few at a time - see host.rs.
            spawn_art(
                move || {
                    media_art(
                        id, path, kind, has_audio, duration, project, stream, pictures, range,
                    )
                },
                |studio, _, _, art: MediaArt| {
                    let key = art_key(&art.id, art.stream);
                    studio.art_pending.remove(&key);
                    if art.thumbnail.is_none() && art.strip.is_none() && art.peaks.is_none() {
                        studio.art_failed.insert(key.clone());
                    }
                    if let Some(frame) = art.thumbnail {
                        studio.media.thumbs.insert(art.id.clone(), image_of(&frame));
                    }
                    if let Some((frame, frames)) = art.strip {
                        studio
                            .strips
                            .insert(art.id.clone(), Strip::of(&frame, frames));
                    }
                    if let Some(peaks) = art.peaks {
                        let prefix = format!("{key}|");
                        studio.peaks.insert(key, peaks);
                        studio
                            .waves
                            .borrow_mut()
                            .retain(|key, _| !key.starts_with(&prefix));
                    }
                },
            );
        }
        self.request_window_art();
    }

    /// Decodes a cell strip for every picture clip on the current timeline
    /// whose cut is too short a piece of its footage for the file's own
    /// strip - see `host::strip_window` - and lets go of the cells nothing
    /// shows once there are more than `WINDOWS_KEPT` of them.
    fn request_window_art(&mut self) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let project_path = session.path().to_owned();
        struct Want {
            key: String,
            id: String,
            path: String,
            level: u32,
            cell: u32,
            duration: f64,
        }
        let mut shown: HashSet<String> = HashSet::new();
        let mut wanted: Vec<Want> = Vec::new();
        for clip in &self.timeline().clips {
            if clip.kind != model::ClipKind::Video {
                continue;
            }
            let Some(item) = self.project().media_by_id(&clip.media_id) else {
                continue;
            };
            if item.placeholder || item.path.is_empty() {
                continue;
            }
            let Some((start, span, duration)) = self.cut_of(clip) else {
                continue;
            };
            let Some((level, cell)) = strip_window(start, span, duration) else {
                continue;
            };
            let key = window_key(&clip.media_id, level, cell);
            if !shown.insert(key.clone())
                || self.windows.contains_key(&key)
                || self.window_pending.contains(&key)
            {
                continue;
            }
            wanted.push(Want {
                key,
                id: item.id.clone(),
                path: item.path.clone(),
                level,
                cell,
                duration,
            });
        }
        if self.windows.len() > WINDOWS_KEPT {
            self.windows.retain(|key, _| shown.contains(key));
        }
        for want in wanted {
            let Want {
                key,
                id,
                path,
                level,
                cell,
                duration,
            } = want;
            self.window_pending.insert(key);
            let project = project_path.clone();
            spawn_strip(
                move || window_art(id, path, project, level, cell, duration),
                |studio, _, _, art: WindowArt| {
                    let key = window_key(&art.id, art.level, art.cell);
                    studio.window_pending.remove(&key);
                    if let Some((frame, frames)) = art.strip {
                        studio.windows.insert(key, Strip::of(&frame, frames));
                    }
                },
            );
        }
    }

    /// A picture clip's cut as fractions of its footage - where it begins
    /// and how much it covers - with the footage's length in seconds.
    /// `None` for a still or footage of unknown length: one frame, all of it.
    fn cut_of(&self, clip: &Clip) -> Option<(f64, f64, f64)> {
        let seconds = self
            .project()
            .media
            .iter()
            .find(|item| item.id == clip.media_id)
            .and_then(|item| item.duration)
            .filter(|seconds| *seconds > 0.0)?;
        Some((
            (clip.source_start / seconds).clamp(0.0, 1.0),
            (clip.duration * clip.speed / seconds).clamp(0.0, 1.0),
            seconds,
        ))
    }

    /// The clip's filmstrip, with the window of the strip its cut covers:
    /// where in the footage it starts and how much of the footage it spans,
    /// both as fractions, so the lane can pick the frame under each tile
    /// without knowing about speed or source time.
    fn strip_of(&self, clip: &Clip) -> StripData {
        if !matches!(clip.kind, model::ClipKind::Video | model::ClipKind::Image) {
            return StripData::default();
        }
        let Some(mut strip) = self.strips.get(&clip.media_id) else {
            return StripData::default();
        };
        let (mut start, mut span) = (0.0, 1.0);
        if let Some((cut_start, cut_span, duration)) = self.cut_of(clip) {
            start = cut_start;
            span = cut_span;
            // The cell strip, once it is here: the cut re-expressed as a
            // window of that cell rather than of the whole file. Until it
            // arrives the file's strip stands in, and the tiles repeat.
            if let Some((level, cell)) = strip_window(start, span, duration)
                && let Some(window) = self.windows.get(&window_key(&clip.media_id, level, cell))
            {
                let (cell_start, cell_span) = (window_start(level, cell), window_span(level));
                start = ((start - cell_start) / cell_span).clamp(0.0, 1.0);
                span = (span / cell_span).clamp(0.0, 1.0);
                strip = window;
            }
        }
        StripData {
            image: strip.image.clone(),
            frames: strip.frames,
            frame_width: strip.frame_width,
            height: strip.height,
            start: start as f32,
            span: span as f32,
        }
    }

    /// The memoised envelope for one clip, quantised to a thirtieth of a
    /// second so a trim revisits a handful of entries rather than minting
    /// one per pointer event, and to a step of columns so a zoom rebuilds
    /// it at each step of that and not at every pixel. A sound clip's
    /// whole body, a picture clip's band under its frames; a picture that
    /// is muted, or whose file has no sound, shows the empty band.
    ///
    /// At unity: the clip's volume scales the drawing in the lane, so a
    /// volume drag never comes here - see `format::wave_path`.
    ///
    /// Only the window of the clip that is on screen, and a screen either
    /// side of it, is built: what comes back is the path and where it
    /// sits on the clip, as fractions of the clip's length. A clip zoomed
    /// in far enough to be wider than the screen many times over would
    /// otherwise spread its bars across all of that width - a bar the
    /// width of a finger - or want tens of thousands of them. This way a
    /// bar is one pitch on screen at every zoom, and the count is bounded
    /// by the screen, not the clip. The window is quantised to strides
    /// of sixty-four bars, so a scroll rebuilds at each stride and not at
    /// every pixel, and the cache holds a few hundred windows before it
    /// is emptied.
    fn wave(&self, clip: &Clip) -> (SharedString, f32, f32) {
        if clip.muted == Some(true) {
            return Default::default();
        }
        // The stream this clip plays; its peaks come when they are decoded,
        // and until then the lane is bare rather than showing another
        // track's shape.
        let art = art_key(&clip.media_id, clip.audio_stream);
        let Some(peaks) = self.peaks.get(&art) else {
            return Default::default();
        };
        let step = |seconds: f32| (seconds * WAVE_STEPS).round() / WAVE_STEPS;
        let (source_start, duration) = (step(clip.source_start as f32), step(clip.duration as f32));
        if duration <= 0.0 {
            return Default::default();
        }
        let seconds_per_pixel = self.lanes.seconds_per_pixel;
        let stride = (WAVE_PITCH * seconds_per_pixel * 64.0).max(1.0 / WAVE_STEPS);
        let (from, to) = match self.lanes.published_span() {
            Some((left, right)) => {
                let from = (left - clip.start as f32).max(0.0);
                let to = (right - clip.start as f32).min(duration);
                if to > from {
                    (
                        (from / stride).floor() * stride,
                        ((to / stride).ceil() * stride).min(duration),
                    )
                } else {
                    (0.0, duration)
                }
            }
            None => (0.0, duration),
        };
        let window = to - from;
        let columns = wave_columns(window, seconds_per_pixel);
        let placed = (from / duration, window / duration);
        let key = format!("{art}|{source_start:.3}|{from:.3}|{window:.3}|{columns}");
        if let Some(cached) = self.waves.borrow().get(&key) {
            return (cached.clone(), placed.0, placed.1);
        }
        let built = SharedString::from(wave_path(
            peaks,
            source_start + from,
            window,
            columns,
            WAVE_BAR,
        ));
        let mut waves = self.waves.borrow_mut();
        if waves.len() >= 512 {
            waves.clear();
        }
        waves.insert(key, built.clone());
        (built, placed.0, placed.1)
    }

    // ── placing things ──

    /// What a library payload names - "media:12", "text:default:Title" -
    /// before the timeline has decided where to put it.
    pub fn incoming(&self, payload: &str) -> Option<DropPlan> {
        let mut fields = payload.splitn(3, ':');
        let (sort, id) = (fields.next()?, fields.next()?);
        let label = fields.next().unwrap_or(id);
        match sort {
            "media" => {
                let item = self.media.by_row(self.project(), id.parse().ok()?)?;
                Some(DropPlan {
                    kind: match item.kind {
                        model::MediaKind::Audio => ClipKind::Audio,
                        model::MediaKind::Image => ClipKind::Image,
                        model::MediaKind::Video => ClipKind::Video,
                    },
                    label: item.name.clone(),
                    media: item.id.clone(),
                    start: 0.0,
                    // A still has no length of its own; a file with no stated
                    // duration gets the engine's own fallback.
                    duration: if item.kind == model::MediaKind::Image {
                        LAYER_DURATION
                    } else {
                        item.duration.unwrap_or(5.0) as f32
                    }
                    .max(MIN_DURATION),
                    row: 0,
                })
            }
            // A title: the preset's id rides where a file's media id would,
            // "default" for the plain one.
            "text" if !cfg!(windows) || matches!(id,"default"|"custom-text") => Some(DropPlan {
                kind: ClipKind::Text,
                label: label.to_owned(),
                media: id.to_owned(),
                start: 0.0,
                duration: if id=="custom-text"{3.0}else{LAYER_DURATION},
                row: 0,
            }),
            // A figure from the Stickers page: the shape's name rides
            // where a file's media id would, and the label is what the
            // lane will call it.
            "shape" if !cfg!(windows) => Some(DropPlan {
                kind: ClipKind::Shape,
                label: label.to_owned(),
                media: model::ShapeKind::parse(id)?.id().to_owned(),
                start: 0.0,
                duration: LAYER_DURATION,
                row: 0,
            }),
            // A sound from the Audio page: not in the bin yet, so its card
            // rides in `media` behind `sound:`, and the drop imports it.
            "sound" => {
                let (name, duration) = self.sound_summary(id)?;
                Some(DropPlan {
                    kind: ClipKind::Audio,
                    label: name,
                    media: format!("sound:{id}"),
                    start: 0.0,
                    duration: (duration as f32).max(MIN_DURATION),
                    row: 0,
                })
            }
            // A look dragged from the Filters page: a layer over a span.
            // The package id rides in `media`, there being no file.
            "filter" if !cfg!(windows) || gpu_catalogue_has("filters", id) => Some(DropPlan {
                kind: ClipKind::Filter,
                label: label.to_owned(),
                media: id.to_owned(),
                start: 0.0,
                duration: self.duration().max(MIN_DURATION),
                row: 0,
            }),
            _ => None,
        }
    }

    /// A drag over the lanes: the pointer names the moment and the lane.
    pub fn plan(&self, payload: &str, seconds: f32, row: i32) -> Option<DropPlan> {
        let mut plan = self.incoming(payload)?;
        let lanes = self.timeline().tracks.len() as i32;
        if lanes == 0 {
            return None;
        }
        plan.row = row.clamp(0, lanes - 1);
        if self
            .row_track(plan.row)
            .is_none_or(|track| self.locked(&track.id))
        {
            return None;
        }
        plan.start = self
            .snapped(seconds.max(0.0), 8.0 * self.lanes.seconds_per_pixel, "")
            .max(0.0);
        Some(plan)
    }

    /// The bin's selection, in the bin's order, when `media_id` is one card
    /// of a selection of several: what a drag of that card carries.
    fn dragged_selection(&self, media_id: &str) -> Option<Vec<String>> {
        let held = &self.media.selected;
        if held.len() < 2 || !held.contains(media_id) {
            return None;
        }
        Some(
            self.project()
                .media
                .iter()
                .filter(|item| held.contains(&item.id))
                .map(|item| item.id.clone())
                .collect(),
        )
    }

    /// Commits a plan that has a lane, and selects what it made.
    pub fn place(&mut self, plan: &DropPlan) {
        let Some(track_id) = self.row_track(plan.row).map(|track| track.id.clone()) else {
            return;
        };
        if let Some(card) = plan.media.strip_prefix("sound:") {
            self.place_card(card, Some(track_id), f64::from(plan.start));
            return;
        }
        let created = if plan.kind == ClipKind::Text {
            self.add_title(
                Some(track_id),
                f64::from(plan.start),
                f64::from(plan.duration),
                &plan.media,
            )
        } else if plan.kind == ClipKind::Shape {
            self.add_shape(
                Some(track_id),
                f64::from(plan.start),
                f64::from(plan.duration),
                &plan.media,
                &plan.label,
            )
        } else if plan.kind == ClipKind::Filter {
            // Never place a look only on the track or at the drop point.
            self.place_filter_layer(&plan.media, &plan.label);
            return;
        } else if let Some(media_ids) = self.dragged_selection(&plan.media) {
            // A card dragged out of a selection in the bin brings the whole
            // selection, laid end to end from the drop, in the bin's order.
            // Only the dragged card used to land (reported on Reddit).
            self.apply(Command::AddClipsInSequence {
                media_ids,
                track_id: Some(track_id),
                start: f64::from(plan.start),
                ripple: true,
            })
        } else {
            let (tracks, locked_tracks) = self.edit_scope(&track_id);
            self.apply(Command::InsertMedia {
                media_id: plan.media.clone(), track_id, tracks, locked_tracks,
                time: f64::from(plan.start), overwrite: false, linked_audio: false,
            })
        };
        if let Some(id) = created {
            self.selection = vec![id];
        }
    }

    /// A card clicked rather than dragged: the playhead names the moment
    /// and the engine finds a lane with room.
    pub fn place_at_playhead(&mut self, payload: &str) {
        let Some(plan) = self.incoming(payload) else {
            return;
        };
        let start = f64::from(self.playhead.max(0.0));
        if let Some(card) = plan.media.strip_prefix("sound:") {
            self.place_card(card, None, start);
            return;
        }
        let created = if plan.kind == ClipKind::Text {
            self.add_title(None, start, f64::from(plan.duration), &plan.media)
        } else if plan.kind == ClipKind::Shape {
            self.add_shape(
                None,
                start,
                f64::from(plan.duration),
                &plan.media,
                &plan.label,
            )
        } else if plan.kind == ClipKind::Filter {
            self.place_filter_layer(&plan.media, &plan.label);
            return;
        } else {
            self.apply(Command::AddClipAtFirstFree {
                media_id: plan.media.clone(),
                start,
            })
        };
        if let Some(id) = created {
            self.selection = vec![id];
        }
    }

    /// Compose a canvas from native editable media, rectangle and title clips.
    pub fn apply_canvas_preset(&mut self, json: &str, all: bool, images:bool, videos:bool) {
        if !self.production_transaction && (self.compound_edit_scope.is_some() || (!all && self.selection.iter().any(|id|self.clip(id).is_some_and(|c|concat_project::drag_edit::group_of(c).is_some())))) {
            self.notify("Canvas layout presets need ungrouped media; use parent Canvas Motion for a compound.",true);return;
        }
        let config = match concat_project::canvas_preset::Config::from_json(json) {
            Ok(config) => config, Err(e) => { self.notify(&e, true); return; }
        };
        if !concat_project::canvas_preset::ACTIVE_PRESETS.contains(&config.preset) {
            self.notify("This Canvas preset is retired. Choose an available preset.",true);
            return;
        }
        let targets: Vec<String> = self.timeline().clips.iter().filter(|c|
            ((c.kind==model::ClipKind::Image && images)||(c.kind==model::ClipKind::Video && videos)) && !c.extra.contains_key("canvasOwner")
            && !self.locked(&c.track_id)
            && self.timeline().track(&c.track_id).is_some_and(|t| t.visible)
            && concat_project::drag_edit::group_of(c).is_none()
            && (all || self.selection.contains(&c.id))).map(|c|c.id.clone()).collect();
        self.stage_canvas_plans(vec![(config,targets)]);
    }

    pub fn apply_canvas_favourites_randomly(&mut self, images:bool,videos:bool,selected_only:bool) {
        if !self.production_transaction && (self.compound_edit_scope.is_some() || (selected_only && self.selection.iter().any(|id|self.clip(id).is_some_and(|c|concat_project::drag_edit::group_of(c).is_some())))) {
            self.notify("Canvas layout presets need ungrouped media; use parent Canvas Motion for a compound.",true);return;
        }
        if !images && !videos {self.notify("Choose Images or Video Clips first.",true);return;}
        let pool:Vec<_>=concat_project::canvas_preset::ACTIVE_PRESETS.into_iter().filter(|preset|self.prefs.canvas_preset_favourites.contains(&format!("canvas:{preset}")))
            .filter_map(concat_project::canvas_preset::Config::editor_default).collect();
        if pool.is_empty() {self.notify("Star at least one Canvas preset first.",true);return;}
        let mut draw=bulk_presets::fresh_draw();
        let plans:Vec<_>=self.timeline().clips.iter().filter(|c|
            ((c.kind==model::ClipKind::Image && images)||(c.kind==model::ClipKind::Video && videos))
            && !c.extra.contains_key("canvasOwner") && !self.locked(&c.track_id)
            && self.timeline().track(&c.track_id).is_some_and(|t|t.visible)
            && concat_project::drag_edit::group_of(c).is_none()
            && (!selected_only || self.selection.contains(&c.id)))
            .map(|c|(pool[draw(pool.len())].clone(),vec![c.id.clone()])).collect();
        if plans.is_empty() {self.notify("No eligible media in the chosen scope.",true);return;}
        self.stage_canvas_plans(plans);
    }

    pub fn clear_canvas_presets(&mut self, selected_only:bool, images:bool, videos:bool) {
        if !self.production_transaction && (self.compound_edit_scope.is_some() || (selected_only && self.selection.iter().any(|id|self.clip(id).is_some_and(|c|concat_project::drag_edit::group_of(c).is_some())))) {
            self.notify("Ungroup media before clearing owned Canvas layout layers.",true);return;
        }
        if !images && !videos { self.notify("Choose Images or Video Clips first.",true);return; }
        self.flush_commit();
        let locked_tracks:Vec<_>=self.timeline().tracks.iter().filter(|t|self.locked(&t.id)).map(|t|t.id.clone()).collect();
        let mut targets=Vec::new();
        let mut skipped=0;
        for clip in &self.timeline().clips {
            if !((clip.kind==model::ClipKind::Image && images)||(clip.kind==model::ClipKind::Video && videos))
                || clip.extra.contains_key("canvasOwner")
                || (selected_only && !self.selection.contains(&clip.id))
                || !concat_project::motion_preset::has_canvas_preset(clip) {continue;}
            if concat_project::canvas_preset::can_clear(self.project(),clip,&locked_tracks) {
                targets.push(clip.id.clone());
            } else {skipped+=1;}
        }
        if targets.is_empty() {
            self.notify(&format!("No eligible Canvas Presets to clear. {skipped} protected or missing restoration data."),true);
            return;
        }
        let count=targets.len(); let revision=self.revision;
        self.apply(Command::ClearCanvasPresets {targets,locked_tracks});
        if self.revision!=revision {
            self.notify(&format!("Canvas Presets: {count} cleared, {skipped} skipped (protected layers or missing restoration data)."),false);
        }
    }

    fn stage_canvas_plans(&mut self, plans:Vec<(concat_project::canvas_preset::Config,Vec<String>)>) {
        self.flush_commit();
        if !plans.iter().any(|(config, _)| config.background == "adaptive") {
            self.stage_resolved_canvas_plans(plans);
            return;
        }
        // Resolve original-source colors outside the UI thread. Each source
        // is sampled once, independent of the playback cursor, and each
        // target receives its own resolved profile. Never use a fake palette.
        let mut work = Vec::new();
        for (config, ids) in plans {
            if config.background != "adaptive" {
                work.push((config, ids, None));
                continue;
            }
            for id in ids {
                let Some(source) = self.timeline().clip(&id).and_then(|clip| self.project().media_by_id(&clip.media_id)) else {
                    self.notify("Cannot resolve adaptive colors: original media is unavailable.", true);
                    return;
                };
                let at = if source.kind == model::MediaKind::Image { 0.0 }
                    else { source.duration.map_or(0.0, |duration| (duration * 0.25).min(2.0)) };
                work.push((config.clone(), vec![id], Some((source.path.clone(), at))));
            }
        }
        if work.is_empty() { self.notify("Select eligible image/video media first.", true); return; }
        let revision = self.revision;
        let timeline_id = self.timeline().id.clone();
        self.notify("Extracting adaptive colors from original media…", false);
        spawn_in_project(move || {
            let mut palettes = HashMap::<String, [String; 2]>::new();
            let mut resolved = Vec::new();
            for (mut config, ids, source) in work {
                if let Some((path, at)) = source {
                    let palette = if let Some(palette) = palettes.get(&path) {
                        palette.clone()
                    } else {
                        let frame = media::still_at(&path, at, 160)
                            .map_err(|e| format!("Cannot decode original media for adaptive colors: {e}"))?;
                        let palette = concat_project::canvas_preset::adaptive_palette(frame.pixels())
                            .ok_or_else(|| "No visible source pixels for adaptive colors.".to_string())?;
                        palettes.insert(path, palette.clone());
                        palette
                    };
                    config.adaptive_palette = Some(palette);
                }
                resolved.push((config, ids));
            }
            Ok::<_, String>(resolved)
        }, move |studio, _, _, result| {
            if studio.revision != revision || studio.timeline().id != timeline_id {
                studio.notify("Timeline changed during adaptive color extraction; apply again.", true);
                return;
            }
            match result {
                Ok(plans) => studio.stage_resolved_canvas_plans(plans),
                Err(reason) => studio.notify(&reason, true),
            }
        });
    }

    fn stage_resolved_canvas_plans(&mut self, plans:Vec<(concat_project::canvas_preset::Config,Vec<String>)>) {
        self.flush_commit();
        let locked_tracks:Vec<_>=self.timeline().tracks.iter().filter(|t|self.locked(&t.id)).map(|t|t.id.clone()).collect();
        let targets:Vec<_>=plans.iter().flat_map(|(_,ids)|ids.iter().cloned()).collect();
        if targets.is_empty() {self.notify("Select eligible image/video media first.",true);return;}
        let conflicts=concat_project::canvas_preset::conflicts(self.project(),&targets);
        let confirmed=!conflicts.is_empty();
        let commands=plans.into_iter().map(|(config,targets)|if confirmed {
            Command::ApplyCanvasPresetConfirmed {config,targets,locked_tracks:locked_tracks.clone()}
        } else {Command::ApplyCanvasPreset {config,targets,locked_tracks:locked_tracks.clone()}}).collect();
        if confirmed {
            self.confirm=Some(Confirm::ReplaceCanvas {commands,timeline_id:self.timeline().id.clone(),revision:self.revision,
                masks:conflicts.masks,layers:conflicts.customized_layers,targets:targets.len()});
        } else {self.apply(Command::Batch {commands});}
    }

    /// Applying a look is a GPU configuration edit, valid with zero caption
    /// segments. All project metadata and any existing cue styling share one
    /// atomic Undo step; no desktop transcription or sample timeline clips.
    pub(crate) fn reload_custom_caption_presets(&mut self){
        self.text_presets=presets::all(&self.host.dirs);
        if self.caption_preview.preset.as_ref().is_some_and(|id| id != concat_project::caption_preview::NO_CAPTION_PRESET && !self.text_presets.iter().any(|preset| &preset.id == id)) {
            self.caption_preview.clear();
            self.request_preview();
        }
    }

    // Match existing caption scope, with positively identified cues preferred.
    // Legacy unmarked subtitle clips require an explicitly selected text lane.
    pub(crate) fn caption_visibility_ids(&self, all: bool) -> Vec<String> {
        use concat_project::caption_preview::{caption_target, identified_caption};
        let selected_lane = self.selection.iter().filter_map(|id| self.clip(id))
            .find(|c| caption_target(c) && self.scoped_clip(c)
                && self.scoped_collapsed(c).is_none() && !self.locked(&c.track_id))
            .map(|c| c.track_id.clone());
        let selected = self.edit_targets();
        self.timeline().clips.iter().filter(|c| {
            caption_target(c) && self.scoped_clip(c) && self.scoped_collapsed(c).is_none()
                && !self.locked(&c.track_id)
                && self.timeline().track(&c.track_id).is_some_and(|t| t.visible)
                && if all { identified_caption(c) || selected_lane.as_deref() == Some(c.track_id.as_str()) }
                   else { selected.contains(&c.id) }
        }).map(|c| c.id.clone()).collect()
    }

    pub fn apply_caption_preset(&mut self, preset: &str, all: bool) {
        if all && self.compound_edit_scope.is_some() {self.notify("Return to the main timeline before changing the project-wide caption look.",true);return;}
        if !all && self.selection.iter().any(|id|self.clip(id).is_some_and(|c|self.scoped_collapsed(c).is_some())) {
            self.notify("Open the compound and select its caption children to edit their text look.",true);return;
        }
        self.flush_commit();
        if preset == concat_project::caption_preview::NO_CAPTION_PRESET {
            let ids = self.caption_visibility_ids(all);
            if !all && ids.is_empty() {
                self.notify("Select existing captions before Apply to Selected", true);
                return;
            }
            self.apply(concat_project::caption_preview::visibility_command(ids, true, all));
            return;
        }
        let Some(style) = self.caption_effective_style(preset).filter(|_| {
            self.text_presets.iter().any(|p|
                p.id == preset && concat_api::caption_presets::is_caption(&p.id))
        }) else {
            self.notify("Unknown CUDA caption preset", true);
            return;
        };
        // Match None, restore and styling scopes; exclude unrelated overlay text.
        let ids = self.caption_visibility_ids(all);
        if !all && ids.is_empty() {
            self.notify("Select existing captions before Apply to Selected", true);
            return;
        }
        let restore_ids: Vec<String> = ids.iter().filter(|id| self.clip(id)
            .is_some_and(concat_project::caption_preview::caption_hidden)).cloned().collect();
        let restore = (!restore_ids.is_empty() || (all && self.project().extra.contains_key("captionPresetDisabled")))
            .then(|| concat_project::caption_preview::visibility_command(restore_ids, false, all));
        if concat_api::caption_presets::is_custom(preset){
            if concat_api::caption_presets::pending_gpu_request(self.project()){
                self.notify("Finish or clear the pending GPU caption request before applying a custom look",true);return;
            }
            let Some(mut custom)=self.text_presets.iter().find(|p|p.id==preset).and_then(|p|p.custom.clone()) else{return;};
            if ids.is_empty(){self.notify("Generate or select captions before applying a custom preset",true);return;}
            custom.style=style.clone();custom.style.content.clear();custom.style.karaoke_words.clear();custom.style.karaoke_word=None;
            if let Some((min,max))=self.caption_preview.group_override {custom.word_group=Some(serde_json::json!({"min":min,"max":max}));}
            let regroup=match custom.regroup_command(self.project(),&ids){Ok(v)=>v,Err(e)=>{self.notify(&format!("{:?}",e),true);return;}};
            let mut commands: Vec<Command> = restore.into_iter().collect();
            for id in ids{
                let Some(clip)=self.clip(&id) else{continue;};
                match custom.commands(clip){
                    Ok(next)=>commands.extend(next),
                    Err(error)=>{self.notify(&format!("{:?}",error),true);return;}
                }
                if commands.len()>2048{self.notify("Apply custom preset in smaller caption groups",true);return;}
            }
            if let Some(regroup)=regroup{commands.push(regroup);}
            self.ensure_font(&custom.style.font_family);
            self.apply(Command::Batch{commands});
            return;
        }
        let regroup_ids:Vec<String>=if self.caption_preview.group_override.is_some(){ids.iter().filter(|id|self.clip(id).is_some_and(|c|c.extra.contains_key("gpuCaptionSource"))).cloned().collect()}else{Vec::new()};
        let mut commands: Vec<Command> = restore.into_iter().collect();
        for id in ids {
            let Some(clip) = self.clip(&id) else { continue; };
            let next = match concat_project::caption_preview::style_for_clip(clip, &style, preset) {
                Ok(next) => next,
                Err(_) if all => {
                    // Missing real word intervals must not become fabricated
                    // karaoke timing. Use static styling until GPU ASR.
                    let mut static_style = style.clone();
                    static_style.karaoke = false;
                    static_style.karaoke_background.clear();
                    match concat_project::caption_preview::style_for_clip(
                        clip, &static_style, preset) {
                        Ok(next) => next,
                        Err(error) => { self.notify(&error, true); return; }
                    }
                }
                Err(error) => { self.notify(&error, true); return; }
            };
            if clip.text.as_ref() != Some(&next) {
                commands.push(Command::UpdateClip {
                    clip_id: id,
                    patch: ClipPatch { text: Some(Some(next)), ..Default::default() },
                });
            }
        }
        if all {
            let mut config=concat_api::caption_presets::gpu_caption_configuration_with_range(self.project(),preset,&style,self.caption_group_range().or(Some((3,7))));
            concat_api::caption_presets::set_regroup_scope(&mut config,&regroup_ids);
            commands.extend(config);
        } else if let Some((min,max))=self.caption_preview.group_override {
            if !regroup_ids.is_empty(){commands.push(Command::RegroupCaptions{clip_ids:regroup_ids,min_words:min,max_words:max});}
        }
        if commands.is_empty() { return; }
        if let Some((family, path)) = self.text_presets.iter()
            .find(|p| p.id == preset)
            .and_then(|p| presets::install_font(&self.host.dirs, p))
        {
            commands.insert(0, Command::AddFont { family, path });
        }
        self.apply(Command::Batch { commands });
    }

    /// Places a title in the look a preset names - "default" for the plain
    /// title - and, when the preset brings a font, registers the font on
    /// the project in the same step, so the painter finds it the first
    /// time it draws the words.
    fn add_title(
        &mut self,
        track_id: Option<String>,
        start: f64,
        duration: f64,
        preset: &str,
    ) -> Option<String> {
        let (mut style, offset_y, font) = match self.text_presets.iter().find(|held| held.id == preset)
        {
            Some(found) => (
                found.style.clone(),
                found.offset_y,
                presets::install_font(&self.host.dirs, found),
            ),
            None => (new_title_style(&self.prefs), None, None),
        };
        if preset=="custom-text"{style.content="Default text".to_owned();}
        // Over the picture, not under it: the first free lane above every
        // occupied one, minted at the top when there is none. A drop onto a
        // lane names its track and is placed there regardless.
        let add = if preset=="custom-text" || !cfg!(windows) {
            // The dedicated Custom Text shelf creates an authored title, not a caption.
            style.karaoke=false;
            style.karaoke_words.clear();
            style.karaoke_background.clear();
            Command::AddAuthoredTextClip {track_id,start,style:Some(style),duration:Some(duration),offset_y,above:true}
        }else{
            Command::AddTextClip {track_id,start,style:Some(style),duration:Some(duration),offset_y,above:true}
        };
        match font {
            Some((family, path)) => self.apply(Command::Batch {
                commands: vec![Command::AddFont { family, path }, add],
            }),
            None => self.apply(add),
        }
    }

    /// A shape from the Stickers page, placed the way a title is: over
    /// the picture, on the first free lane above it.
    fn add_shape(
        &mut self,
        track_id: Option<String>,
        start: f64,
        duration: f64,
        shape: &str,
        name: &str,
    ) -> Option<String> {
        let kind = model::ShapeKind::parse(shape).unwrap_or_default();
        self.apply(Command::AddShapeClip {
            track_id,
            above: true,
            start,
            style: Some(model::ShapeStyle::of(kind)),
            duration: Some(duration),
            name: name.to_owned(),
        })
    }

    /// Place an embedded PNG as ordinary, project-owned image media.
    pub(crate) fn place_builtin_overlay(&mut self, id: &str) {
        if let Err(error) = self.place_builtin_overlay_inner(id) {
            self.notify(&error, true);
        }
    }

    fn place_builtin_overlay_inner(&mut self, id: &str) -> Result<(), String> {
        if self.compound_edit_scope.is_some(){return Err("Return to the main timeline before inserting overlay layers".into());}
        if !concat_project::overlay_assets::valid_asset_id(id){return Err("Unknown overlay PNG asset ID".into());}
        if concat_project::overlay_assets::builtin_png(id).is_none(){
            concat_api::native_production::materialize_portable_overlay_asset(
                &self.host.dirs.config,&self.host.dirs.config,id).map_err(|e|e.message)?;
        }
        self.flush_commit();
        let start=f64::from(self.playhead.max(0.0));
        let before=self.timeline().clips.iter().map(|c|c.id.clone()).collect::<std::collections::HashSet<_>>();
        let op=serde_json::json!({"action":"overlay_add","start":start,"duration":5.0,
            "layers":[{"kind":"image","assetId":id}]});
        self.live_production(serde_json::json!({"action":"batch_edit","operations":[op],"requireAll":true}))
            .map_err(|e|e.message)?;
        self.selection=self.timeline().clips.iter().filter(|c|!before.contains(&c.id)).map(|c|c.id.clone()).collect();
        Ok(())
    }

    fn selected_png_media(&self)->Option<String>{
        if self.media.selected.len()!=1{return None;}
        self.project().media.iter().find(|m|self.media.selected.contains(&m.id)&&m.kind==model::MediaKind::Image
            &&!m.placeholder&&std::path::Path::new(&m.path).extension().and_then(|v|v.to_str()).is_some_and(|v|v.eq_ignore_ascii_case("png")))
            .map(|m|m.id.clone())
    }

    fn place_overlay_png_media(&mut self,media_id:&str,duration:f32)->Result<(),String>{
        if self.compound_edit_scope.is_some(){return Err("Return to the main timeline before inserting overlay layers".into());}
        let start=f64::from(self.playhead.max(0.0));
        let before=self.timeline().clips.iter().map(|c|c.id.clone()).collect::<std::collections::HashSet<_>>();
        let op=serde_json::json!({"action":"overlay_add","start":start,"duration":duration,
            "layers":[{"kind":"image","mediaId":media_id}]});
        self.live_production(serde_json::json!({"action":"batch_edit","operations":[op],"requireAll":true}))
            .map_err(|e|e.message)?;
        self.selection=self.timeline().clips.iter().filter(|c|!before.contains(&c.id)).map(|c|c.id.clone()).collect();
        Ok(())
    }

    pub(crate) fn place_selected_overlay_png(&mut self,duration:f32){
        let result=self.selected_png_media().ok_or_else(||"Select exactly one imported PNG in Media first".to_owned())
            .and_then(|id|self.place_overlay_png_media(&id,duration));
        if let Err(error)=result{self.notify(&error,true);}

    }

    // Smart template inspector uses the existing catalogue row model, with
    // group = native layer index, category = override field and description = draft value.
    pub(crate) fn smart_template_draft(&self,id:&str)->Result<(f32,String,Vec<CatalogueEntryData>),String>{
        let name=id.strip_prefix("custom:").ok_or("Choose a saved template")?;
        let lib=concat_mcp::production::overlay_library::load(&self.host.dirs.config).map_err(|e|e.message)?;
        let recipe=lib.templates.get(name).ok_or("Template no longer exists")?;
        let layers=recipe["layers"].as_array().ok_or("Template has no layers")?;
        let mut rows=Vec::new();
        for (index,layer) in layers.iter().enumerate(){
            let kind=layer["kind"].as_str().unwrap_or("");
            let fields:&[&str]=match kind{
                "text"=>&["content","color","background","strokeColor"],
                "shape"=>&["fill","stroke"],
                "image"|"video"=>&["mediaId"],
                _=>&[],
            };
            for &field in fields{
                let value=if field=="mediaId"{""}else{layer[field].as_str().unwrap_or("")};
                if field=="content"&&value.is_empty(){continue;}
                let label=if field=="mediaId"{format!("Layer {} · Replace {kind}",index+1)}
                    else if field=="content"{format!("Layer {} · Text",index+1)}
                    else{format!("Layer {} · {} · {field}",index+1,layer["name"].as_str().unwrap_or(kind))};
                rows.push(CatalogueEntryData{id:format!("{index}:{field}").into(),name:label.into(),
                    category:field.into(),group:index as i32,description:value.into(),tags:String::new().into(),user_tags:String::new().into(),art:slint::Image::default(),favourite:false});
            }
        }
        let duration=recipe["duration"].as_f64().filter(|d|d.is_finite()&&*d>=0.034&&*d<=14400.0).ok_or("Invalid saved template duration")?;
        Ok((duration as f32,concat_mcp::production::revision(recipe),rows))
    }

    fn selected_template_instance(&self)->Option<(String,Vec<CatalogueEntryData>)>{
        let group=self.selected_parent_id()?;
        let mut children=self.timeline().clips.iter().filter(|c|concat_project::compound::contains(c,&group)).collect::<Vec<_>>();
        if children.len()<2||children.iter().any(|c|c.extra.get("concatOverlayMember").and_then(serde_json::Value::as_bool)!=Some(true)||
            self.locked(&c.track_id)||!self.timeline().track(&c.track_id).is_some_and(|t|t.visible)){return None;}
        children.sort_by_key(|c|self.timeline().tracks.iter().position(|t|t.id==c.track_id).unwrap_or(usize::MAX));
        let mut rows=Vec::new();
        for (index,clip) in children.iter().enumerate(){
            let mut fields:Vec<(&str,String)>=if clip.kind==model::ClipKind::Text{
                let style=clip.text.as_ref()?;
                let raw=serde_json::to_value(style).ok()?;
                ["content","color","background","strokeColor"].iter().filter_map(|field|{
                    raw[*field].as_str().filter(|s|!s.is_empty()||clip.extra.get("concatTypographyInstance").and_then(serde_json::Value::as_bool)==Some(true)).map(|value|(*field,value.to_owned()))
                }).collect()
            }else if clip.kind==model::ClipKind::Shape{
                clip.shape.as_ref().map(|s|vec![("fill",s.fill.clone()),("stroke",s.stroke.clone())]).unwrap_or_default()
            }else if clip.kind==model::ClipKind::Layer&&clip.video_effects.len()==1&&clip.video_effects[0].id=="concat.gaussian-blur"&&clip.video_effects[0].keys.is_empty(){
                vec![("blurRadius",clip.video_effects[0].params.get("radius").copied().unwrap_or(10.0).to_string())]
            }else if matches!(clip.kind,model::ClipKind::Image|model::ClipKind::Video)&&!clip.extra.contains_key("concatOverlayGradient"){
                vec![("mediaId",clip.name.clone())]
            }else{Vec::new()};
            fields.extend([("scale",clip.scale.to_string()),("offsetX",clip.offset_x.to_string()),
                ("offsetY",clip.offset_y.to_string()),("rotation",clip.rotation.to_string())]);
            for (field,value) in fields{
                rows.push(CatalogueEntryData{id:clip.id.as_str().into(),name:format!("Layer {} · {field}",index+1).into(),
                    category:field.into(),group:index as i32,description:value.into(),tags:String::new().into(),user_tags:String::new().into(),art:slint::Image::default(),favourite:false});
            }
        }
        Some((group,rows))
    }

    pub(crate) fn edit_smart_template_instance(&mut self,group:&str,clip:&str,field:&str,value:&str){
        let Some((current,rows))=self.selected_template_instance()else{
            self.notify("Select the current template compound first",true);return;
        };
        if current!=group||!rows.iter().any(|row|row.id.as_str()==clip&&row.category.as_str()==field){
            self.notify("Template layer or parameter changed; select it again",true);return;
        }
        let op=serde_json::json!({"action":"overlay_group","groupId":group,"mode":"parameters",
            "parameters":[{"clipId":clip,"field":field,"value":value}]});
        if let Err(error)=self.live_production(serde_json::json!({"action":"batch_edit","operations":[op],"requireAll":true})){
            self.notify(&error.message,true);
        }
    }

    fn typography_title(c:&Clip)->bool{
        c.kind==model::ClipKind::Text&&!c.extra.contains_key("canvasOwner")&&!c.extra.contains_key("gpuCaptionSource")&&!c.extra.contains_key("captionWords")
            &&!concat_project::caption_preview::caption_hidden(c)
            &&c.text.as_ref().is_some_and(|t|!t.karaoke&&t.karaoke_words.is_empty())
    }
    fn typography_members(&self,target:&str)->Vec<&Clip>{
        let mut members=self.timeline().clips.iter().filter(|c|
            concat_project::drag_edit::group_of(c)==Some(target)
            ||(c.id==target&&concat_project::drag_edit::group_of(c).is_none()&&Self::typography_title(c)))
            .map(|c|c.as_ref()).collect::<Vec<_>>();
        members.sort_by(|a,b|{
            let track=|c:&Clip|self.timeline().tracks.iter().position(|t|t.id==c.track_id).unwrap_or(usize::MAX);
            track(a).cmp(&track(b)).then_with(||a.start.total_cmp(&b.start)).then_with(||a.id.cmp(&b.id))
        });
        members
    }
    // Match layer roles without relying on the current timeline track order.
    // Persisted links win; for independent compositions accept only a unique
    // role match, rather than silently assigning style to ambiguous layers.
    fn typography_layer_slots(members:&[&Clip],layers:&[serde_json::Value],master:Option<&str>,stable_slots:&[usize])->Option<Vec<usize>>{
        if members.len()!=layers.len(){return None;}
        let mut candidates=Vec::with_capacity(members.len());
        for c in members{
            let mut slots=layers.iter().enumerate().filter(|(_,layer)|match c.kind{
                model::ClipKind::Text=>layer["kind"]=="text"&&Self::typography_title(c),
                model::ClipKind::Shape=>layer["kind"]=="shape"&&c.shape.as_ref().is_some_and(|v|layer["shape"].as_str()==Some(v.kind.id())),
                model::ClipKind::Image=>layer["kind"]=="image",
                model::ClipKind::Video=>layer["kind"]=="video",
                model::ClipKind::Layer=>layer["kind"]=="blur",
                _=>false,
            }).map(|(i,_)|i).collect::<Vec<_>>();
            if let Some(link)=c.extra.get("concatTypographyLink").filter(|v|master.is_some()&&v["id"].as_str()==master){
                let slot=usize::try_from(link["slot"].as_u64()?).ok()?;
                slots.retain(|i|stable_slots.get(*i)==Some(&slot));
            }else if slots.len()>1{
                let spatial=slots.iter().copied().filter(|i|{
                    let l=&layers[*i];
                    [("offsetX",c.offset_x as f64,0.0),("offsetY",c.offset_y as f64,0.0),
                     ("scale",c.scale as f64,1.0),("rotation",c.rotation as f64,0.0)].into_iter()
                        .all(|(key,value,default)|(l[key].as_f64().unwrap_or(default)-value).abs()<1e-5)
                }).collect::<Vec<_>>();
                if !spatial.is_empty(){slots=spatial;}
                if slots.len()>1{
                    let named=slots.iter().copied().filter(|i|match c.kind{
                        model::ClipKind::Text=>c.text.as_ref().is_some_and(|v|layers[*i]["content"].as_str()==Some(v.content.as_str())),
                        model::ClipKind::Shape=>layers[*i]["name"].as_str()==Some(c.name.as_str()),
                        _=>false,
                    }).collect::<Vec<_>>();
                    if !named.is_empty(){slots=named;}
                }
            }
            candidates.push(slots);
        }
        let mut assigned=vec![None;members.len()];
        let mut used=std::collections::BTreeSet::new();
        loop{
            let mut progress=false;
            for (i,slots) in candidates.iter_mut().enumerate(){
                if assigned[i].is_some(){continue;}
                slots.retain(|slot|!used.contains(slot));
                match slots.as_slice(){
                    []=>return None,
                    [slot]=>{assigned[i]=Some(*slot);used.insert(*slot);progress=true;},
                    _=>{}
                }
            }
            if !progress{break;}
        }
        assigned.into_iter().collect()
    }
    // Applying and linking may target many independent titles. Saving a new
    // preset intentionally keeps its separate single-composition selection rule.
    fn typography_target_groups(&self,scope:i32)->Vec<String>{
        let clips=self.timeline().clips.iter().filter(|c|scope==2||self.selection.contains(&c.id));
        clips.filter_map(|c|concat_project::drag_edit::group_of(c).map(str::to_owned)
            .or_else(||Self::typography_title(c).then(||c.id.clone())))
            .collect::<std::collections::BTreeSet<_>>().into_iter()
            .filter(|id|self.typography_members(id).iter().any(|c|Self::typography_title(c))).collect()
    }

    // One resolver is used both for the displayed counts and the transaction.
    // The counts describe title/composition targets, not the number of layers.
    fn typography_matching_targets(&self,recipe:&serde_json::Value,scope:i32,motion_mode:i32)->Result<(Vec<String>,usize,usize),String>{
        if self.session.is_none()||self.compound_edit_scope.is_some(){return Ok((Vec::new(),0,0));}
        let layers=recipe["layers"].as_array().ok_or("Saved template has no layers")?;
        let master=recipe["templateLinkId"].as_str();
        let slots=concat_api::native_production::template_layer_slots(recipe,layers.len()).map_err(|e|e.message)?;
        let mut matches=Vec::new();let mut protected=0;let mut incompatible=0;
        for group in self.typography_target_groups(scope){
            let members=self.typography_members(&group);
            if members.iter().any(|c|self.locked(&c.track_id)||!self.timeline().track(&c.track_id).is_some_and(|t|t.visible)
                ||c.extra.contains_key("canvasOwner")||c.extra.contains_key("gpuCaptionSource")||c.extra.contains_key("captionWords")
                ||motion_mode!=0&&matches!(c.kind,model::ClipKind::Text|model::ClipKind::Shape)&&(!c.keys.is_empty()||c.extra.keys().any(|key|{
                    let key=key.to_ascii_lowercase();key.contains("keyframe")||key.contains("motion")||key.contains("animation")
                }))){protected+=1;continue;}
            if members.iter().any(|c|!Self::typography_title(c)&&c.extra.get("concatOverlayMember").and_then(serde_json::Value::as_bool)!=Some(true))
                ||Self::typography_layer_slots(&members,layers,master,&slots).is_none(){incompatible+=1;continue;}
            matches.push(group);
        }
        Ok((matches,protected,incompatible))
    }

    // Keep Apply and linked synchronization on the same field definitions.
    fn typography_style_patch(layer:&serde_json::Value,current:&serde_json::Value,mode:i32)->serde_json::Map<String,serde_json::Value>{
        let mut patch=serde_json::Map::new();
        if mode!=1{
            for key in ["color","strokeColor","background"]{if let Some(value)=layer.get(key){patch.insert(key.into(),value.clone());}}
        }
        if mode!=0{
            for key in ["fontFamily","fontSize","fontWeight","italic"]{if let Some(value)=layer.get(key){patch.insert(key.into(),value.clone());}}
        }
        if mode==2{
            for key in ["align","strokeWidth","shadow","backgroundFit","backgroundRadius","backgroundPaddingX","backgroundPaddingY","lineHeight","tracking","wordSpacing","maxLines","maxWidth","maxHeight","decoration","backdrop"]{
                if let Some(value)=layer.get(key){patch.insert(key.into(),value.clone());}
                else if matches!(key,"decoration"|"backdrop"){patch.insert(key.into(),serde_json::Value::Null);}
            }
            if let Some(value)=layer.get("textOpacity"){patch.insert("opacity".into(),value.clone());}
        }else if mode==0{
            // Color-only application keeps each title's underline/backdrop
            // geometry; it never inserts or removes either effect.
            for key in ["decoration","backdrop"]{
                if let (Some(color),Some(mut accent))=(layer.get(key).and_then(|v|v.get("color")),current.get(key).and_then(|v|v.as_object()).cloned()){
                    accent.insert("color".into(),color.clone());patch.insert(key.into(),serde_json::Value::Object(accent));
                }
            }
        }
        patch.retain(|key,value|current[key.as_str()]!=*value);
        patch
    }

    // Reuse the native compound parameter transaction; never copy text or media
    // into an existing scene.
    pub(crate) fn apply_typography_palette(&mut self,id:&str,scope:i32,style_mode:i32,motion_mode:i32,linked:bool){
        self.flush_commit();
        let plan=(||->Result<(Vec<serde_json::Value>,usize,usize,usize,usize),String>{
            if self.session.is_none()||self.compound_edit_scope.is_some()||!matches!(scope,1|2)||!matches!(style_mode,0|1|2)||!matches!(motion_mode,0|1|2){return Err("Choose a typography scope and style on the main timeline".into());}
            let name=id.strip_prefix("custom:").ok_or("Choose a saved typography template")?;
            let lib=concat_mcp::production::overlay_library::load(&self.host.dirs.config).map_err(|e|e.message)?;
            let recipe=lib.templates.get(name).ok_or("Saved template missing")?;
            let layers=recipe["layers"].as_array().ok_or("Saved template has no layers")?;
            let master=recipe["templateLinkId"].as_str();
            let stable_slots=concat_api::native_production::template_layer_slots(recipe,layers.len()).map_err(|e|e.message)?;
            if !layers.iter().any(|v|v["kind"]=="text"){return Err("Template has no typography layer".into());}
            if linked&&master.is_none(){return Err("Saved preset has no link identity".into());}
            let (groups,protected,incompatible)=self.typography_matching_targets(recipe,scope,motion_mode)?;
            let mut ops=Vec::new();let mut updated=0;let mut unchanged=0;
            for group in groups{
                let before=ops.len();
                let members=self.typography_members(&group);
                let slots=Self::typography_layer_slots(&members,layers,master,&stable_slots).ok_or("Template layout changed")?;
                let mut params=Vec::new();
                for (c,slot) in members.iter().zip(&slots){
                    let layer=&layers[*slot];
                    if c.kind==model::ClipKind::Text{
                        let current=serde_json::to_value(c.text.as_ref().ok_or("Missing title style")?).map_err(|e|e.to_string())?;
                        let patch=Self::typography_style_patch(layer,&current,style_mode);
                        if !patch.is_empty(){
                            params.push(serde_json::json!({"clipId":c.id,"field":"textStyle","value":serde_json::Value::Object(patch).to_string()}));
                        }
                    }else if c.kind==model::ClipKind::Shape&&style_mode!=1{
                        for key in ["fill","stroke"]{
                            let shape=c.shape.as_ref().ok_or("Missing shape style")?;
                            let current=if key=="fill"{shape.fill.as_str()}else{shape.stroke.as_str()};
                            if let Some(value)=layer[key].as_str().filter(|v|*v!=current){
                                params.push(serde_json::json!({"clipId":c.id,"field":key,"value":value}));
                            }
                        }
                    }
                }
                if motion_mode!=0{
                    for (c,slot) in members.iter().zip(&slots){
                        let layer=&layers[*slot];
                        if !matches!(c.kind,model::ClipKind::Text|model::ClipKind::Shape){continue;}
                        let mut motion=serde_json::Map::new();
                        for key in ["scale","offsetX","offsetY","rotation","opacity"]{
                            if let Some(value)=layer.get(key){motion.insert(key.to_owned(),value.clone());}
                        }
                        if motion_mode==2{motion.insert("keys".into(),layer.get("keys").cloned().unwrap_or_else(||serde_json::json!([])));}
                        let current=serde_json::json!({"scale":c.scale,"offsetX":c.offset_x,"offsetY":c.offset_y,"rotation":c.rotation,"opacity":c.opacity,"keys":c.keys});
                        if motion.iter().all(|(key,value)|current[key.as_str()]==*value){continue;}
                        if !motion.is_empty(){
                            params.push(serde_json::json!({"clipId":c.id,"field":"motionStyle","value":serde_json::Value::Object(motion).to_string()}));
                        }
                    }
                }
                if !params.is_empty(){ops.push(serde_json::json!({"action":"overlay_group","groupId":group,"mode":"parameters","parameters":params}));}
                if linked{
                    let params=members.iter().zip(&slots).filter(|(c,_)|matches!(c.kind,model::ClipKind::Text|model::ClipKind::Shape))
                        .filter_map(|(c,slot)|{
                            let stable_slot=stable_slots[*slot];
                            if c.extra.get("concatTypographyLink").is_some_and(|v|v["id"].as_str()==master&&v["slot"].as_u64()==Some(stable_slot as u64)){return None;}
                            Some(serde_json::json!({"clipId":c.id,"field":"typographyLink","value":serde_json::json!({"id":master,"slot":stable_slot}).to_string()}))
                        }).collect::<Vec<_>>();
                    // Separate scoped operations, same atomic undo transaction.
                    // Link after styling so its baseline reflects the result.
                    if !params.is_empty(){ops.push(serde_json::json!({"action":"overlay_group","groupId":group,"mode":"parameters","parameters":params}));}
                }
                if ops.len()>before{updated+=1;}else{unchanged+=1;}
            }
            Ok((ops,updated,unchanged,protected,incompatible))
        })();
        match plan{
            Ok((ops,updated,unchanged,protected,incompatible))=>{
                if !ops.is_empty(){
                    if let Err(e)=self.live_production(serde_json::json!({"action":"batch_edit","operations":ops,"requireAll":true})){
                        self.notify(&e.message,true);return;
                    }
                }
                self.notify(&format!("Typography: updated {updated} · unchanged {unchanged} · protected {protected} · incompatible {incompatible}"),false);
            },
            Err(e)=>self.notify(&e,true),
        }
    }

    /// Explicit persistent links. Synchronization uses the native three-way
    /// style merge, not an inferred name match or a destructive replacement.
    pub(crate) fn typography_link_action(&mut self,id:&str,mode:i32){
        self.flush_commit();
        let result=(||->Result<Vec<serde_json::Value>,String>{
            if self.session.is_none()||self.compound_edit_scope.is_some()||!matches!(mode,0|1|2){return Err("Choose a link action on the main timeline".into());}
            let lib=concat_mcp::production::overlay_library::load(&self.host.dirs.config).map_err(|e|e.message)?;
            let recipe=if mode==2{None}else{
                Some(lib.templates.get(id.strip_prefix("custom:").ok_or("Choose a master template")?).ok_or("Master template missing")?)
            };
            let master=recipe.and_then(|v|v["templateLinkId"].as_str());
            let layers=recipe.and_then(|v|v["layers"].as_array());
            if mode!=2&&(master.is_none()||layers.is_none()){return Err("Invalid master template".into());}
            let stable_slots=if let Some(recipe)=recipe{concat_api::native_production::template_layer_slots(recipe,layers.ok_or("Master layers missing")?.len()).map_err(|e|e.message)?}else{Vec::new()};
            let groups=if mode==1{
                self.timeline().clips.iter().filter(|c|c.extra.get("concatTypographyLink").and_then(|v|v["id"].as_str())==master).map(|c|concat_project::drag_edit::group_of(c).unwrap_or(c.id.as_str()).to_owned()).collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>()
            }else{self.typography_target_groups(1)};
            let mut ops=Vec::new();
            for group in groups{
                let members=self.typography_members(&group);
                // Sync follows persisted master/slot identity, not the current
                // outer compound's membership or layer count.
                let members=if mode==1{
                    self.timeline().clips.iter().filter(|c|
                        concat_project::drag_edit::group_of(c).unwrap_or(c.id.as_str())==group
                        &&c.extra.get("concatTypographyLink").and_then(|v|v["id"].as_str())==master)
                        .map(|c|c.as_ref()).collect::<Vec<_>>()
                }else{members};
                if members.is_empty()||members.iter().any(|c|self.locked(&c.track_id)||!self.timeline().track(&c.track_id).is_some_and(|t|t.visible)||(!Self::typography_title(c)&&c.extra.get("concatOverlayMember").and_then(serde_json::Value::as_bool)!=Some(true))){return Err("Linked target contains protected layers".into());}
                let slots=if mode==0{
                    Some(Self::typography_layer_slots(&members,layers.ok_or("Master layers missing")?,master,&stable_slots)
                        .ok_or("Master layout is incompatible or has ambiguous layer roles")?)
                }else{
                    None
                };
                let mut params=Vec::new();
                for (position,c) in members.iter().enumerate(){
                    if !matches!(c.kind,model::ClipKind::Text|model::ClipKind::Shape){continue;}
                    let link=c.extra.get("concatTypographyLink");
                    let index=if mode==1{
                        let slot=link.filter(|v|v["id"].as_str()==master).and_then(|v|v["slot"].as_u64()).and_then(|i|usize::try_from(i).ok()).ok_or("Linked layer identity changed; relink the composition")?;
                        let visual_index=stable_slots.iter().position(|s|*s==slot).ok_or("Master layer slot missing")?;
                        let layer=layers.and_then(|ls|ls.get(visual_index)).ok_or("Master layer missing")?;
                        if match c.kind{model::ClipKind::Text=>layer["kind"]!="text",model::ClipKind::Shape=>layer["kind"]!="shape"||c.shape.as_ref().is_none_or(|shape|layer["shape"].as_str()!=Some(shape.kind.id())),_=>true}{return Err("Master layer identity changed".into());}
                        visual_index
                    }else{slots.as_ref().map_or(position,|slots|slots[position])};
                    let stable_slot=if mode==2{position}else{*stable_slots.get(index).ok_or("Master layer slot missing")?};
                    let (field,value)=match mode{
                        0=>{if link.is_some_and(|v|v["id"].as_str()==master&&v["slot"].as_u64()==Some(stable_slot as u64)){continue;}("typographyLink",serde_json::json!({"id":master,"slot":stable_slot}))},
                        2=>{if link.is_none(){continue;}("typographyLink",serde_json::Value::Null)},
                        _=>{
                            if link.is_none_or(|v|v["id"].as_str()!=master||v["slot"].as_u64()!=Some(stable_slot as u64)){return Err("Linked layer identity changed; relink the composition".into());}
                            let layer=&layers.expect("master layers")[index];
                            let current=if c.kind==model::ClipKind::Text{serde_json::to_value(c.text.as_ref().ok_or("Missing title style")?).map_err(|e|e.to_string())?}else{let shape=c.shape.as_ref().ok_or("Missing shape style")?;serde_json::json!({"fill":shape.fill,"stroke":shape.stroke})};
                            let mut style=if c.kind==model::ClipKind::Text{Self::typography_style_patch(layer,&current,2)}else{
                                ["fill","stroke"].into_iter().filter_map(|key|layer.get(key).map(|value|(key.to_owned(),value.clone()))).collect()
                            };
                            let old=&link.expect("checked link")["baseline"];
                            style.retain(|key,value|current[key.as_str()]==old[key.as_str()]&&current[key.as_str()]!=*value);
                            if style.is_empty(){continue;}
                            ("typographySync",serde_json::json!({"id":master,"slot":stable_slot,"style":style}))
                        }
                    };
                    params.push(serde_json::json!({"clipId":c.id,"field":field,"value":value.to_string()}));
                }
                if !params.is_empty(){ops.push(serde_json::json!({"action":"overlay_group","groupId":group,"mode":"parameters","parameters":params}));}
            }
            Ok(ops)
        })();
        match result{
            Ok(ops) if ops.is_empty()=>self.notify("No typography link changes needed",false),
            Ok(ops)=>{match self.live_production(serde_json::json!({"action":"batch_edit","operations":ops,"requireAll":true})){
                Ok(_)=>self.notify("Typography links updated",false),Err(e)=>self.notify(&e.message,true)
            }},
            Err(e)=>self.notify(&e,true),
        }
    }

    pub(crate) fn selected_smart_template_media(&self)->Option<String>{
        if self.session.is_none()||self.media.selected.len()!=1{return None;}
        self.project().media.iter().find(|m|self.media.selected.contains(&m.id)&&!m.placeholder&&
            matches!(m.kind,model::MediaKind::Image|model::MediaKind::Video)).map(|m|m.id.clone())
    }

    pub(crate) fn selected_typography_replacement(&self,id:&str,index:i32)->Result<String,String>{
        let media_id=self.selected_smart_template_media().ok_or("Select one imported PNG or video in Media")?;
        let name=id.strip_prefix("custom:").ok_or("Choose a saved template")?;
        let lib=concat_mcp::production::overlay_library::load(&self.host.dirs.config).map_err(|e|e.message)?;
        let layer=lib.templates.get(name).and_then(|v|v["layers"].as_array()).and_then(|layers|usize::try_from(index).ok().and_then(|i|layers.get(i))).ok_or("Template layer no longer exists")?;
        let media=self.project().media_by_id(&media_id).ok_or("Selected media no longer exists")?;
        let matches=match layer["kind"].as_str(){
            Some("image")=>media.kind==model::MediaKind::Image&&std::path::Path::new(&media.path).extension().and_then(|v|v.to_str()).is_some_and(|v|v.eq_ignore_ascii_case("png")),
            Some("video")=>media.kind==model::MediaKind::Video,
            _=>false,
        };
        if !matches{return Err("Replacement must be a PNG or video of the original layer kind".into());}
        Ok(media_id)
    }

    pub(crate) fn apply_editable_scene_template(&mut self,id:&str,duration:f32,fields:&[CatalogueEntryData],linked:bool,revision:&str){
        if self.session.is_none(){return;}
        self.flush_commit();
        if self.compound_edit_scope.is_some(){self.notify("Return to the main timeline before inserting templates",true);return;}
        let start=f64::from(self.playhead.max(0.0));
        if fields.iter().any(|row|row.category.as_str()=="content"&&row.description.as_str().trim().is_empty()){
            self.notify("Template text cannot be empty. Enter text before applying.",true);return;
        }
        let overrides=fields.iter().filter(|row|!row.description.is_empty()).map(|row|serde_json::json!({
            "layerIndex":row.group,"field":row.category.as_str(),"value":row.description.as_str()
        })).collect::<Vec<_>>();
        let mut op=serde_json::json!({"action":"overlay_add","presetId":id,"start":start,"duration":duration,"asTemplate":true,"linkTemplate":linked,"expectedTemplateRevision":revision});
        if !overrides.is_empty(){op["templateOverrides"]=serde_json::json!(overrides);}
        let mut resolved=match concat_mcp::production::overlay_library::resolve_operations(&self.host.dirs.config,&[op]){
            Ok(ops)=>ops,Err(e)=>{self.notify(&e.message,true);return;}
        };
        let Some(op)=resolved.pop()else{return;};
        // Asset imports are staged by the native placement transaction.
        let before=self.timeline().clips.iter().map(|c|c.id.clone()).collect::<std::collections::HashSet<_>>();
        match self.live_production(serde_json::json!({"action":"batch_edit","operations":[op],"requireAll":true})){
            Ok(_)=>{self.selection=self.timeline().clips.iter().filter(|c|!before.contains(&c.id)).map(|c|c.id.clone()).collect();},
            Err(error)=>self.notify(&error.message,true),
        }
    }

    /// Insert native overlay presets through the same atomic path as MCP.
    pub(crate) fn place_overlay_preset(&mut self, id: &str) {
        if self.session.is_none() { return; }
        if self.compound_edit_scope.is_some(){self.notify("Return to the main timeline before inserting overlay presets.",true);return;}
        let start=f64::from(self.playhead.max(0.0));
        let before=self.timeline().clips.iter().map(|c|c.id.clone()).collect::<std::collections::HashSet<_>>();
        let spec=serde_json::json!({"action":"batch_edit","operations":[{"action":"overlay_add",
            "presetId":id,"start":start,"duration":5.0}],"requireAll":true});
        match self.live_production(spec) {
            Ok(_)=>{ self.selection=self.timeline().clips.iter().filter(|c|!before.contains(&c.id)).map(|c|c.id.clone()).collect(); },
            Err(error)=>self.notify(&error.message,true),
        }
    }

    pub(crate) fn apply_overlay_controls(&mut self,id:&str,duration:f32,background:i32,color:&str,opacity:f32,fade_in:f32,fade_out:f32) {
        self.apply_overlay_with_motion(id,duration,background,color,opacity,fade_in,fade_out,0,0,0.35,0.35,0.25);
    }

    pub(crate) fn apply_overlay_with_motion(&mut self,id:&str,duration:f32,background:i32,color:&str,opacity:f32,fade_in:f32,fade_out:f32,motion_in:i32,motion_out:i32,in_seconds:f32,out_seconds:f32,strength:f32) {
        if self.session.is_none(){return;}
        if self.compound_edit_scope.is_some(){self.notify("Return to the main timeline before inserting overlay presets.",true);return;}
        let start=f64::from(self.playhead.max(0.0));
        let mut op=if let Some(name)=id.strip_prefix("custom:"){
            let lib=match concat_mcp::production::overlay_library::load(&self.host.dirs.config){Ok(v)=>v,Err(e)=>{self.notify(&e.message,true);return;}};
            let Some(recipe)=lib.templates.get(name) else{self.notify("Custom overlay no longer exists",true);return;};
            let mut recipe=recipe.clone();recipe["start"]=serde_json::json!(start);recipe["duration"]=serde_json::json!(duration);
            recipe
        }else{serde_json::json!({"action":"overlay_add","presetId":id,"start":start,"duration":duration})};
        // Portable layer assets are imported inside the placement transaction.
        op["fadeIn"]=serde_json::json!(fade_in);op["fadeOut"]=serde_json::json!(fade_out);
        let modes=["none","slide-left","slide-right","slide-up","slide-down","zoom-in","zoom-out"];
        let Some(incoming)=usize::try_from(motion_in).ok().and_then(|i|modes.get(i)) else{self.notify("Invalid IN motion",true);return;};
        let Some(outgoing)=usize::try_from(motion_out).ok().and_then(|i|modes.get(i)) else{self.notify("Invalid OUT motion",true);return;};
        op["motionIn"]=serde_json::json!(incoming);op["motionOut"]=serde_json::json!(outgoing);
        op["motionInSeconds"]=serde_json::json!(if motion_in==0{0.0}else{in_seconds});
        op["motionOutSeconds"]=serde_json::json!(if motion_out==0{0.0}else{out_seconds});
        op["motionStrength"]=serde_json::json!(strength);
        match background {
            0=>{},
            1|2=>{op["background"]=serde_json::json!(if background==1{"darkened"}else{"solid"});
                op["backgroundColor"]=serde_json::json!(color);op["backgroundOpacity"]=serde_json::json!(opacity);},
            5=>{
                let fields=color.split('|').collect::<Vec<_>>();
                if fields.len()!=3{self.notify("Specify both gradient colors and angle",true);return;}
                let Ok(angle)=fields[2].parse::<f64>()else{self.notify("Invalid gradient angle",true);return;};
                // Native placement stages the gradient media and clip in one undo transaction.
                op["background"]=serde_json::json!("image");op["backgroundOpacity"]=serde_json::json!(opacity);
                op["backgroundGradient"]=serde_json::json!({"from":fields[0],"to":fields[1],"angle":angle});
            },
            4=>{op["background"]=serde_json::json!("blurred");
                let Ok(radius)=color.parse::<f64>()else{self.notify("Enter a blur radius between 1 and 50",true);return;};
                op["backgroundBlurRadius"]=serde_json::json!(radius);op["backgroundOpacity"]=serde_json::json!(opacity);},
            3=>{let Some(id)=self.selected_png_media() else{self.notify("Select an imported background PNG in Media first",true);return;};
                op["background"]=serde_json::json!("image");op["backgroundMediaId"]=serde_json::json!(id);
                op["backgroundOpacity"]=serde_json::json!(opacity);},
            6=>{
                let id=if self.media.selected.len()==1{self.project().media.iter().find(|m|self.media.selected.contains(&m.id)&&m.kind==model::MediaKind::Video&&!m.placeholder).map(|m|m.id.clone())}else{None};
                let Some(id)=id else{self.notify("Select one imported background video in Media first",true);return;};
                op["background"]=serde_json::json!("video");op["backgroundMediaId"]=serde_json::json!(id);
                op["backgroundOpacity"]=serde_json::json!(opacity);
            },
            _=>{self.notify("Invalid overlay background",true);return;}
        }
        let before=self.timeline().clips.iter().map(|c|c.id.clone()).collect::<std::collections::HashSet<_>>();
        match self.live_production(serde_json::json!({"action":"batch_edit","operations":[op],"requireAll":true})){
            Ok(_)=>{self.selection=self.timeline().clips.iter().filter(|c|!before.contains(&c.id)).map(|c|c.id.clone()).collect();},
            Err(error)=>self.notify(&error.message,true),
        }
    }

    fn overlay_thumbnail_cache_key(namespace:&str,identity:&str)->String{
        use sha2::{Digest,Sha256};
        format!("{namespace}-v2-{:x}",Sha256::digest(identity.as_bytes()))
    }

    fn overlay_thumbnail_cache_path(data:&std::path::Path,key:&str)->std::path::PathBuf{
        data.join("overlay-asset-thumbnails").join(format!("{key}.png"))
    }

    fn read_overlay_thumbnail_cache(data:&std::path::Path,key:&str)->Option<(Vec<u8>,u32,u32)>{
        if key.is_empty()||!key.chars().all(|c|c.is_ascii_alphanumeric()||c=='-'||c=='_'){return None;}
        let path=Self::overlay_thumbnail_cache_path(data,key);
        let meta=std::fs::symlink_metadata(&path).ok()?;
        if !meta.is_file()||meta.file_type().is_symlink()||meta.len()>2*1024*1024{
            let _=std::fs::remove_file(&path);return None;
        }
        let bytes=std::fs::read(&path).ok()?;
        let image=match image::load_from_memory(&bytes){
            Ok(image)=>image.to_rgba8(),
            Err(_)=>{let _=std::fs::remove_file(&path);return None;}
        };
        let (width,height)=(image.width(),image.height());
        if width==0||height==0||width>320||height>180{
            let _=std::fs::remove_file(&path);return None;
        }
        Some((image.into_raw(),width,height))
    }

    fn write_overlay_thumbnail_cache(data:&std::path::Path,key:&str,pixels:&[u8],width:u32,height:u32)->Result<(),String>{
        if key.is_empty()||!key.chars().all(|c|c.is_ascii_alphanumeric()||c=='-'||c=='_'){
            return Err("Invalid thumbnail cache key".into());
        }
        if width==0||height==0||width>320||height>180||pixels.len()!=width as usize*height as usize*4{
            return Err("Invalid thumbnail pixel buffer".into());
        }
        let rgba=image::RgbaImage::from_raw(width,height,pixels.to_vec()).ok_or("Invalid thumbnail RGBA data")?;
        let mut encoded=Vec::new();
        image::DynamicImage::ImageRgba8(rgba).write_to(
            &mut std::io::Cursor::new(&mut encoded),image::ImageFormat::Png
        ).map_err(|e|e.to_string())?;
        let folder=data.join("overlay-asset-thumbnails");
        std::fs::create_dir_all(&folder).map_err(|e|e.to_string())?;
        let path=Self::overlay_thumbnail_cache_path(data,key);
        let temp=folder.join(format!(".{key}-{}.tmp",std::process::id()));
        std::fs::write(&temp,&encoded).map_err(|e|e.to_string())?;
        if path.exists(){std::fs::remove_file(&path).map_err(|e|e.to_string())?;}
        if let Err(error)=std::fs::rename(&temp,&path){
            let _=std::fs::remove_file(&temp);return Err(error.to_string());
        }
        Ok(())
    }

    fn render_overlay_asset_thumbnail(dirs:concat_host::AppDirs,id:String,project:std::path::PathBuf)->Result<(Vec<u8>,u32,u32),String>{
        let (source,key)=if let Some(asset)=id.strip_prefix("png:"){
            let bytes=concat_api::native_production::portable_overlay_png_bytes(&dirs.config,&project,asset).map_err(|e|e.message)?;
            use sha2::{Digest,Sha256};
            let identity=format!("{id}:{:x}",Sha256::digest(&bytes));
            let key=Self::overlay_thumbnail_cache_key("asset",&identity);
            if let Some(cached)=Self::read_overlay_thumbnail_cache(&dirs.data,&key){return Ok(cached);}
            let source=image::load_from_memory(&bytes).map_err(|e|e.to_string())?;
            (source,key)
        }else if let Some(asset)=id.strip_prefix("video:"){
            let key=Self::overlay_thumbnail_cache_key("asset",&id);
            if let Some(cached)=Self::read_overlay_thumbnail_cache(&dirs.data,&key){return Ok(cached);}
            let path=concat_api::native_production::project_portable_overlay_video_path(&dirs.config,&project,asset).map_err(|e|e.message)?;
            let path_text=path.to_str().ok_or("Invalid animated asset path")?;
            // The resolver already verifies a decodable video stream. Use
            // its first real frame; this avoids a second full media probe.
            let frame=concat_host::media::still_at(path_text,0.0,320)?;
            let rgba=image::RgbaImage::from_raw(frame.width(),frame.height(),frame.pixels().to_vec())
                .ok_or("Invalid decoded video thumbnail frame")?;
            (image::DynamicImage::ImageRgba8(rgba),key)
        }else{return Err("Unsupported overlay asset thumbnail ID".into());};
        let thumbnail=source.thumbnail(320,180).to_rgba8();
        let (width,height)=(thumbnail.width(),thumbnail.height());
        let pixels=thumbnail.into_raw();
        if let Err(error)=Self::write_overlay_thumbnail_cache(&dirs.data,&key,&pixels,width,height){
            log::warn!("Overlay asset thumbnail cache {id}: {error}");
        }
        Ok((pixels,width,height))
    }

    /// Build thumbnails in a throwaway native session, never in the user's
    /// timeline. Titles/shapes and the final compositing use the same engine
    /// as the editor/export, including portable PNGs, opacity and motion keys.
    fn render_overlay_thumbnail(dirs: concat_host::AppDirs, mut op: serde_json::Value)
        -> Result<Vec<u8>,String>
    {
        use concat_api::native_production::{NativeEditor,SavedEditor};
        use concat_host::preview::{FrameSpec,Monitor};
        use std::path::PathBuf;
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) { let _=std::fs::remove_dir_all(&self.0); }
        }
        const W:u32=320;
        const H:u32=180;
        let cache_key=Self::overlay_thumbnail_cache_key("composition",&op.to_string());
        if let Some((pixels,width,height))=Self::read_overlay_thumbnail_cache(&dirs.data,&cache_key){
            if width==W&&height==H{return Ok(pixels);}
        }
        let duration=op["duration"].as_f64().filter(|d|d.is_finite()&&*d>=0.034&&*d<=14400.0)
            .ok_or("Invalid thumbnail duration")?;
        op["start"]=serde_json::json!(0.0);
        // Only the shared, portable recipe format is accepted; never open
        // project-specific media references from the library.
        if op.get("backgroundMediaId").is_some(){return Err("Non-portable thumbnail background".into());}
        let root=dirs.data.join("overlay-thumbnail-scratch");
        std::fs::create_dir_all(&root).map_err(|e|e.to_string())?;
        let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .map_err(|e|e.to_string())?.as_nanos();
        let folder=root.join(format!("{}-{stamp}",std::process::id()));
        std::fs::create_dir(&folder).map_err(|e|e.to_string())?;
        let scratch=Scratch(folder);
        let settings=concat_project::DocumentSettings{
            name:"Overlay thumbnail".into(),width:1920,height:1080,rate_num:30,rate_den:1,
        };
        let mut session=Session::open(scratch.0.to_str().ok_or("Invalid scratch path")?,settings)?;
        if let Some(layers)=op["layers"].as_array_mut(){
            let mut imported=HashMap::<String,String>::new();
            for layer in layers {
                if layer.get("mediaId").is_some(){
                    return Err("Non-portable thumbnail layer".into());
                }
                if let Some(asset)=layer["assetId"].as_str().map(str::to_owned){
                    let id=if let Some(id)=imported.get(&asset){id.clone()}else if layer["kind"]=="video"{
                        let item=concat_api::native_production::materialize_portable_overlay_video(&dirs.config,&scratch.0,&asset).map_err(|e|e.message)?;
                        let id=session.apply(Command::AddMedia{item})?.created_id.ok_or("Thumbnail video import failed")?;
                        imported.insert(asset,id.clone());id
                    }else{
                        let (file,width,height)=concat_api::native_production::materialize_portable_overlay_asset(
                            &dirs.config,&scratch.0,&asset).map_err(|e|e.message)?;
                        let id=session.apply(Command::AddMedia{item:concat_project::commands::NewMedia{
                            path:file.to_string_lossy().into_owned(),name:"Overlay PNG".into(),
                            duration:None,kind:model::MediaKind::Image,width:Some(width),height:Some(height),
                            frame_rate:None,frame_rate_fraction:None,video_codec:Some("png".into()),
                            audio_codec:None,has_audio:false,audio_tracks:Vec::new(),origin:None,
                            color_space:Default::default(),
                        }})?.created_id.ok_or("Thumbnail PNG import failed")?;
                        imported.insert(asset,id.clone());id
                    };
                    layer.as_object_mut().ok_or("Invalid thumbnail layer")?.remove("assetId");
                    layer["mediaId"]=serde_json::json!(id);
                }
            }
        }
        // A neutral native sample backing keeps white and dark artwork visible.
        // It is not a part of the preset or the user's project.
        session.apply(Command::AddShapeClip{track_id:None,above:true,start:0.0,duration:Some(duration),
            style:Some(model::ShapeStyle{kind:model::ShapeKind::parse("square").ok_or("Missing square shape")?,
                width:1.0,height:1.0,fill:"#626770".into(),..Default::default()}),
            name:"Thumbnail sample background".into()})?;
        let editable=session.project().active().tracks.iter().map(|t|t.id.clone()).collect();
        SavedEditor{session:&mut session,editable}.native_overlay_add(&op).map_err(|e|e.message)?;
        // Use an isolated title cache as well: thumbnail work must not evict
        // or sweep the open editor's title artifacts.
        let titles=concat_host::Titles::new(&concat_host::AppDirs::under(&scratch.0));
        let mut clips=session.flattened_clips();
        let painted=titles.clips(session.project(),W,H);
        let expected=session.project().active().clips.iter().filter(|c|
            matches!(c.kind,model::ClipKind::Text|model::ClipKind::Shape)).count();
        if painted.len()<expected{return Err("A thumbnail text/shape layer could not be rendered".into());}
        clips.extend(painted.into_iter().map(|t|t.clip));
        let monitor=Monitor::isolated(32*1024*1024,8);
        let time=((duration*0.5*30.0).floor()/30.0).min((duration-1.0/30.0).max(0.0));
        let pixels=monitor.frame(Arc::new(clips),&session.settings(),FrameSpec{
            time,width:W,height:H,moving:false,proxy:false,color_space:session.video().color_space,
        })?;
        if pixels.len()!=W as usize*H as usize*4{return Err("Unexpected thumbnail frame size".into());}
        if let Err(error)=Self::write_overlay_thumbnail_cache(&dirs.data,&cache_key,&pixels,W,H){
            log::warn!("Overlay composition thumbnail cache: {error}");
        }
        Ok(pixels)
    }

    pub(crate) fn reload_overlay_library(&mut self){
        if let Ok(lib)=concat_mcp::production::overlay_library::load(&self.host.dirs.config){
            self.prefs.overlay_presets=lib.templates;
            self.prefs.overlay_favourites=lib.favourites;
            self.prefs.overlay_asset_tags=lib.asset_tags;
            self.prefs.overlay_asset_collections=lib.collections;
        }
    }

    fn overlay_cards(&self,section:i32,query:&str,collection:Option<&str>,availability_filter:i32)->Vec<CatalogueEntryData>{
        // The UI cache is indexed by stable ID and complete recipe; changing
        // a recipe invalidates the old image even when its name is unchanged.
        // One native frame at a time, on the existing background worker pool.
        thread_local! {
            static ART: RefCell<HashMap<String,(String,slint::Image)>> = RefCell::new(HashMap::new());
            static FAILED: RefCell<HashMap<String,(String,std::time::Instant)>> = RefCell::new(HashMap::new());
            static BUSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
            static ASSET_PENDING: RefCell<std::collections::HashSet<String>> = RefCell::new(std::collections::HashSet::new());
            static ASSET_ACTIVE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        }
        ART.with(|art|art.borrow_mut().retain(|id,_|
            !id.starts_with("custom:")||self.prefs.overlay_presets.contains_key(&id[7..])));
        let preview=|id:&str|->slint::Image{
            if id.starts_with("png:")||id.starts_with("video:"){
                if let Some(image)=ART.with(|art|art.borrow().get(id)
                    .filter(|(key,_)|key==id).map(|(_,image)|image.clone())){return image;}
                let cooling_down=FAILED.with(|failed|{
                    let mut failed=failed.borrow_mut();
                    failed.retain(|_,(_,at)|at.elapsed()<std::time::Duration::from_secs(10));
                    failed.get(id).is_some_and(|(key,_)|key==id)
                });
                let pending=ASSET_PENDING.with(|items|items.borrow().contains(id));
                if !cooling_down&&!pending{
                    let slot=ASSET_ACTIVE.with(|active|{
                        let count=active.get();
                        if count>=3{false}else{active.set(count+1);true}
                    });
                    if slot{
                        let asset_id=id.to_owned();
                        ASSET_PENDING.with(|items|{items.borrow_mut().insert(asset_id.clone());});
                        let dirs=self.host.dirs.clone();
                        let project=self.session.as_ref().map(|session|std::path::PathBuf::from(session.path())).unwrap_or_else(||dirs.config.clone());
                        let worker_id=asset_id.clone();
                        spawn(move||Self::render_overlay_asset_thumbnail(dirs,worker_id,project),move|_studio,app,_,result|{
                            ASSET_PENDING.with(|items|{items.borrow_mut().remove(&asset_id);});
                            ASSET_ACTIVE.with(|active|active.set(active.get().saturating_sub(1)));
                            match result{
                                Ok((pixels,width,height))=>{
                                    FAILED.with(|failed|{failed.borrow_mut().remove(&asset_id);});
                                    let image=slint::Image::from_rgba8(
                                        slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&pixels,width,height));
                                    ART.with(|art|{art.borrow_mut().insert(asset_id.clone(),(asset_id.clone(),image));});
                                    app.global::<crate::ui::OverlayControls>().set_entries(ModelRc::new(
                                        VecModel::<CatalogueEntryData>::default()));
                                }
                                Err(error)=>{
                                    log::warn!("Overlay asset thumbnail {asset_id}: {error}");
                                    FAILED.with(|failed|{failed.borrow_mut().insert(asset_id.clone(),(asset_id.clone(),std::time::Instant::now()));});
                                }
                            }
                        });
                    }
                }
                return slint::Image::default();
            }
            let recipe=if let Some(name)=id.strip_prefix("custom:"){
                let Some(recipe)=self.prefs.overlay_presets.get(name)else{return slint::Image::default();};
                recipe.clone()
            }else{serde_json::json!({"action":"overlay_add","presetId":id,"start":0.0,"duration":5.0})};
            let signature=recipe.to_string();
            if let Some(image)=ART.with(|art|art.borrow().get(id)
                .filter(|(key,_)|key==&signature).map(|(_,image)|image.clone())){
                return image;
            }
            let cooling_down=FAILED.with(|failed|{
                let mut failed=failed.borrow_mut();
                failed.retain(|_,(_,at)|at.elapsed()<std::time::Duration::from_secs(10));
                failed.get(id).is_some_and(|(key,_)|key==&signature)
            });
            if !cooling_down && self.session.is_some() && !BUSY.with(|busy|busy.replace(true)){
                let dirs=self.host.dirs.clone();
                let id=id.to_owned();
                spawn(move||Self::render_overlay_thumbnail(dirs,recipe),move|studio,app,_,result|{
                    BUSY.with(|busy|busy.set(false));
                    let current=if let Some(name)=id.strip_prefix("custom:"){
                        studio.prefs.overlay_presets.get(name).map(|r|r.to_string())
                    }else{Some(signature.clone())};
                    if current.as_deref()!=Some(signature.as_str()){return;}
                    let image=match result {
                        Ok(pixels)=>slint::Image::from_rgba8(
                            slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&pixels,320,180)),
                        Err(error)=>{
                            log::warn!("Overlay thumbnail {id}: {error}");
                            // A transient renderer failure is not a valid cached thumbnail.
                            FAILED.with(|failed|{failed.borrow_mut().insert(id,(signature,std::time::Instant::now()));});
                            return;
                        }
                    };
                    FAILED.with(|failed|{failed.borrow_mut().remove(&id);});
                    ART.with(|art|{art.borrow_mut().insert(id,(signature,image));});
                    // A same-name preset edit or asynchronous completion
                    // must refresh the card, not merely the inspector.
                    app.global::<crate::ui::OverlayControls>().set_entries(ModelRc::new(
                        VecModel::<CatalogueEntryData>::default()));
                });
            }
            slint::Image::default()
        };
        let q=query.trim().to_lowercase();let mut rows=Vec::new();
        let mut push=|id:String,name:String,category:String,kind:i32,tags:Vec<String>|{
            let favourite=self.prefs.overlay_favourites.iter().any(|s|s==&id);
            if matches!(section,4|5){
                if kind!=2 || section==5&&!favourite{return;}
                let Some(name)=id.strip_prefix("custom:") else{return;};
                if !self.prefs.overlay_presets.get(name).and_then(|recipe|recipe["layers"].as_array()).is_some_and(|layers|layers.iter().any(|layer|layer["kind"]=="text")){return;}
            }else{
                let section_kind=if kind==7{if id.starts_with("video:"){6}else{1}}else{kind};
                if !(section==section_kind||section==3&&favourite){return;}
                if id.strip_prefix("custom:").and_then(|name|self.prefs.overlay_presets.get(name)).is_some_and(|recipe|recipe["typographyOnly"]==true){return;}
            }
            if let Some(collection)=collection{
                if !self.prefs.overlay_asset_collections.get(collection).is_some_and(|members|members.iter().any(|member|member==&id)){return;}
            }
            let user_tags=self.prefs.overlay_asset_tags.get(&id).cloned().unwrap_or_default();
            let mut searchable_tags=tags;
            let mut seen=searchable_tags.iter().map(|tag|tag.to_lowercase()).collect::<std::collections::BTreeSet<_>>();
            for tag in &user_tags{if seen.insert(tag.to_lowercase()){searchable_tags.push(tag.clone());}}
            let tag_search=searchable_tags.join(" ");
            if !q.is_empty()&&![&id,&name,&category,&tag_search].iter().any(|s|s.to_lowercase().contains(&q)){return;}
            rows.push(CatalogueEntryData{id:id.as_str().into(),name:name.into(),category:category.into(),group:kind,
                description:if kind==7{"Asset unavailable: integrity check failed or the source file is missing. Re-import it or remove the collection entry.".into()}else if kind==1{"Transparent PNG asset".into()}else if kind==6{"Animated video asset — prepare with overlay_asset_prepare".into()}else{"Editable native composition".into()},
                tags:searchable_tags.join(", ").into(),user_tags:user_tags.join(", ").into(),
                art:if kind==7{slint::Image::default()}else{preview(&id)},favourite});
        };
        let catalogue=concat_api::native_production::overlay_catalogue(false);
        if let Some(items)=catalogue.as_array(){
            for item in items{
                if let (Some(id),Some(name),Some(category))=(item["id"].as_str(),item["name"].as_str(),item["category"].as_str()){
                    let tags=item["tags"].as_array().into_iter().flatten().filter_map(serde_json::Value::as_str).map(str::to_owned).collect();
                    push(id.into(),name.into(),category.into(),0,tags);
                }
            }
        }
        let project=self.session.as_ref().map(|session|std::path::PathBuf::from(session.path()));
        let assets=(if let Some(project)=project.as_deref(){concat_api::native_production::project_overlay_asset_catalogue(&self.host.dirs.config,project)}
            else{concat_api::native_production::shared_overlay_asset_catalogue(&self.host.dirs.config)})
            .or_else(|_|concat_api::native_production::overlay_asset_catalogue());
        if let Ok(assets)=assets{
            let mut asset_rows=assets.as_array().cloned().unwrap_or_default();
            if let Some(collection)=collection{
                if let Some(members)=self.prefs.overlay_asset_collections.get(collection){
                    for member in members{
                        let (raw_id,media_kind)=if let Some(id)=member.strip_prefix("png:"){(id,"image")}
                            else if let Some(id)=member.strip_prefix("video:"){(id,"video")}
                            else{continue;};
                        if asset_rows.iter().any(|asset|asset["id"].as_str()==Some(raw_id)&&asset["mediaKind"]==media_kind){continue;}
                        let is_video=media_kind=="video";
                        asset_rows.push(serde_json::json!({
                            "id":raw_id,"name":if is_video{"Missing animated asset"}else{"Missing PNG asset"},
                            "category":"Unavailable — missing","mediaKind":media_kind,"animated":is_video,
                            "integrityStatus":"missing","thumbnailStatus":"unavailable",
                            "thumbnailError":"Asset file is missing from the shared library.",
                            "availableLocally":false,"localAvailability":"missing","availability":"missing","availableIn":[],"projectLocalAvailable":false,
                            "source":"Missing asset","license":"Not recorded",
                            "livePreviewCompatibility":"unsupported","gpuExportCompatibility":"not-verified",
                            "tags":["missing","unavailable"]
                        }));
                    }
                }
            }
            if matches!(section,1|6){
                let selected=match availability_filter{1=>Some("bundled"),2=>Some("shared-library"),3=>Some("project-local"),4=>Some("missing"),_=>None};
                if let Some(selected)=selected{asset_rows.retain(|asset|{
                    if selected=="missing"{return asset["availability"]=="missing"||asset["integrityStatus"]=="missing";}
                    asset["availableIn"].as_array().is_some_and(|values|values.iter().any(|value|value.as_str()==Some(selected)))||asset["availability"]==selected
                });}
            }
            for asset in &asset_rows{
                if let (Some(id),Some(name),Some(category))=(asset["id"].as_str(),asset["name"].as_str(),asset["category"].as_str()){
                    let animated=asset["mediaKind"]=="video";
                    let library_id=if animated{format!("video:{id}")}else{format!("png:{id}")};
                    let invalid=asset["integrityStatus"].as_str().is_some_and(|status|status!="verified");
                    let kind=if invalid{7}else if animated{6}else{1};
                    let tags=asset["tags"].as_array().into_iter().flatten().filter_map(serde_json::Value::as_str).map(str::to_owned).collect();
                    push(library_id,name.to_owned(),category.to_owned(),kind,tags);
                }
            }
        }
        for (name,recipe) in &self.prefs.overlay_presets{
            let tags=if recipe["typographyOnly"]==true{vec!["custom".into(),"typography".into(),"text".into()]}
                else{vec!["custom".into(),"editable".into(),"composition".into()]};
            push(format!("custom:{name}"),name.clone(),"Custom".into(),2,tags);
        }
        rows
    }

    fn typography_save_target(&self)->Option<(String,bool)>{
        if self.session.is_none()||self.compound_edit_scope.is_some(){return None;}
        let first=self.selection.first().and_then(|id|self.clip(id))?;
        let group=concat_project::drag_edit::group_of(first);
        let members=if let Some(group)=group{
            if self.selection.iter().any(|id|self.clip(id).and_then(concat_project::drag_edit::group_of)!=Some(group)){return None;}
            self.timeline().clips.iter().filter(|c|concat_project::drag_edit::group_of(c)==Some(group)).map(|c|c.as_ref()).collect::<Vec<_>>()
        }else{
            if self.selection.len()!=1{return None;}
            vec![first]
        };
        let title=Self::typography_title;
        if !(1..=24).contains(&members.len())||!members.iter().any(|c|title(c))||members.iter().any(|c|
            self.locked(&c.track_id)||!self.timeline().track(&c.track_id).is_some_and(|t|t.visible)
            ||c.extra.contains_key("canvasOwner")||c.extra.contains_key("gpuCaptionSource")||c.extra.contains_key("captionWords")
            ||(c.kind==model::ClipKind::Text&&!title(c))
            ||(!title(c)&&c.extra.get("concatOverlayMember").and_then(serde_json::Value::as_bool)!=Some(true))
        ){return None;}
        Some((group.unwrap_or(first.id.as_str()).to_owned(),group.is_some()))
    }

    pub(crate) fn save_typography_preset(&mut self,name:&str){
        self.edit_native_template_library("save","",name,true);
    }

    pub(crate) fn overlay_library_edit(&mut self,mode:&str,id:&str,name:&str,typography:bool)->Option<String>{
        self.edit_native_template_library(mode,id,name,typography)
    }

    fn edit_native_template_library(&mut self,mode:&str,id:&str,name:&str,typography:bool)->Option<String>{
        if matches!(mode,"save"|"update"){self.flush_commit();}
        let result=(||->Result<String,String>{
            let recipe=if matches!(mode,"save"|"update"){
                if typography{
                    let (target,grouped)=self.typography_save_target().ok_or("Select editable text or a text composition")?;
                    let mut recipe=concat_api::native_production::typography_snapshot(self.project(),&target,grouped,&self.host.dirs.config).map_err(|e|e.message)?;
                    if mode=="update"{
                        concat_mcp::production::overlay_library::remap_update_slots(&self.host.dirs.config,self.project(),&target,grouped,true,id,&mut recipe).map_err(|e|e.message)?;
                    }
                    if mode=="save"{recipe["typographyOnly"]=serde_json::json!(true);}
                    Some(recipe)
                }else{
                    let group=self.selected_overlay_group().ok_or("Select an overlay group")?;
                    let mut recipe=concat_api::native_production::overlay_snapshot(self.project(),&group,&self.host.dirs.config).map_err(|e|e.message)?;
                    if mode=="update"{
                        concat_mcp::production::overlay_library::remap_update_slots(&self.host.dirs.config,self.project(),&group,true,false,id,&mut recipe).map_err(|e|e.message)?;
                    }
                    Some(recipe)
                }
            }else{None};
            let mut spec=serde_json::json!({"mode":mode,"id":id,"name":name,"confirm":true});
            if mode=="tags"{
                let tags=name.split(',').map(str::trim).filter(|tag|!tag.is_empty()).collect::<Vec<_>>();
                spec["tags"]=serde_json::json!(tags);
            }
            if matches!(mode,"collection_add"|"collection_remove"){spec["assetId"]=serde_json::json!(name);}
            let edited=concat_mcp::production::overlay_library::edit(&self.host.dirs.config,&spec,recipe).map_err(|e|e.message)?;
            let lib=concat_mcp::production::overlay_library::load(&self.host.dirs.config).map_err(|e|e.message)?;
            self.prefs.overlay_presets=lib.templates;
            self.prefs.overlay_favourites=lib.favourites;
            self.prefs.overlay_asset_tags=lib.asset_tags;
            self.prefs.overlay_asset_collections=lib.collections;
            Ok(edited["id"].as_str().unwrap_or("").to_owned())
        })();
        match result{Ok(id)=>{self.notify(if typography{"Typography library updated"}else{"Overlay library updated"},false);Some(id)},Err(error)=>{self.notify(&error,true);None}}
    }

    fn selected_overlay_group(&self)->Option<String>{
        let first=self.selection.first().and_then(|id|self.clip(id))?;
        let group=concat_project::drag_edit::group_of(first)?;
        if self.selection.iter().any(|id|self.clip(id).and_then(concat_project::drag_edit::group_of)!=Some(group)){return None;}
        let members=self.timeline().clips.iter().filter(|c|concat_project::drag_edit::group_of(c)==Some(group)).collect::<Vec<_>>();
        if !(2..=25).contains(&members.len())
            ||members.iter().any(|c|c.extra.get("concatOverlayMember").and_then(serde_json::Value::as_bool)!=Some(true)||!matches!(c.kind,model::ClipKind::Shape|model::ClipKind::Text|model::ClipKind::Image|model::ClipKind::Video|model::ClipKind::Layer)
                ||c.extra.contains_key("canvasOwner")||c.extra.contains_key("gpuCaptionSource")||c.extra.contains_key("captionWords")||self.locked(&c.track_id)){
            return None;
        }
        Some(group.to_owned())
    }

    fn replace_overlay_gradient(&mut self,id:&str,gradient:&serde_json::Value)->Result<(),String>{
        let c=self.clip(id).filter(|c|!self.locked(&c.track_id)&&self.timeline().track(&c.track_id).is_some_and(|t|t.visible)).ok_or("Overlay layer missing, hidden or locked")?;
        if c.kind!=model::ClipKind::Image{return Err("Select an overlay image layer".into());}
        let session=self.session.as_ref().ok_or("Project closed")?;
        let command=concat_api::native_production::overlay_gradient_edit_command(self.project(),&self.host.dirs.config,std::path::Path::new(session.path()),id,gradient).map_err(|e|e.message)?;
        self.apply_result(command)?;
        Ok(())
    }

    pub(crate) fn edit_selected_overlay_gradient(&mut self,from:&str,to:&str,angle:f32){
        let candidates=self.selection.iter().filter_map(|id|self.clip(id)).filter(|c|self.scoped_clip(c)&&self.scoped_collapsed(c).is_none()&&c.kind==model::ClipKind::Image&&c.extra.get("concatOverlayMember").and_then(serde_json::Value::as_bool)==Some(true)).collect::<Vec<_>>();
        let marked=candidates.iter().filter(|c|c.extra.contains_key("concatOverlayGradient")).collect::<Vec<_>>();
        let id=if marked.len()==1{Some(marked[0].id.clone())}else if candidates.len()==1{Some(candidates[0].id.clone())}else{None};
        let Some(id)=id else{self.notify("Select exactly one gradient or overlay PNG layer",true);return;};
        let g=serde_json::json!({"from":from,"to":to,"angle":angle});
        match self.replace_overlay_gradient(&id,&g){Ok(())=>self.notify("Overlay gradient updated",false),Err(e)=>self.notify(&e,true)}
    }

    pub(crate) fn edit_overlay_controls(&mut self,id:&str,mode:&str,x:f32,y:f32,scale:f32,rotation:f32,opacity:f32){
        if self.compound_edit_scope.is_some(){self.notify("Edit individual overlay children here, or return to the main timeline for group controls.",true);return;}
        if self.selected_overlay_group().as_deref()!=Some(id){self.notify("Select a current overlay group first",true);return;}
        let mut op=serde_json::json!({"action":"overlay_group","groupId":id,"mode":mode});
        if mode=="transform"{op["offsetX"]=serde_json::json!(x);op["offsetY"]=serde_json::json!(y);
            op["scaleFactor"]=serde_json::json!(scale);op["rotation"]=serde_json::json!(rotation);op["opacityFactor"]=serde_json::json!(opacity);}
        if let Err(error)=self.live_production(serde_json::json!({"action":"batch_edit","operations":[op],"requireAll":true})){
            self.notify(&error.message,true);
        }
    }

    /// The selected clip's id, when exactly one is selected.
    /// The clips the inspector's knobs write to: the one selected clip, or
    /// every selected clip when two or more are selected and all of them
    /// are titles - a batch of captions styled together. Anything else
    /// selected together is nothing the inspector edits.
    /// https://github.com/jub0t/Concat/issues/224
    // Keep native member selection for timeline movement, but recognize an
    // exactly selected collapsed compound as an independent inspector target.
    fn selected_parent_id(&self)->Option<String>{
        let first=self.selection.first().and_then(|id|self.clip(id))?;
        let group=self.scoped_collapsed(first)?;
        let nodes=concat_project::compound::nodes(self.timeline()).ok()?;
        let node=nodes.get(group)?;
        if node.member_ids.len()!=self.selection.len()||!node.member_ids.iter().all(|id|self.selection.contains(id)){return None;}
        Some(group.to_owned())
    }

    // Transient adapter for the existing clip property/keyframe evaluator.
    // This object is never inserted in the timeline or passed to child edits.
    fn parent_inspector_clip(&self)->Option<(String,Clip)>{
        let id=self.selected_parent_id()?;
        let node=concat_project::compound::nodes(self.timeline()).ok()?.remove(&id)?;
        let style=concat_project::compound::parent_styles(self.timeline()).ok()?.remove(&id).unwrap_or_default();
        if !node.member_ids.iter().any(|id|self.clip(id).is_some_and(|c|c.kind!=model::ClipKind::Audio)){return None;}
        let mut clip=style.motion_target(node.duration).ok()?;
        clip.id=id.clone();clip.name="Compound Clip".into();clip.start=node.origin;
        Some((id,clip))
    }

    fn stage_parent_clip(&mut self,id:String,clip:Clip){
        let Ok(mut styles)=concat_project::compound::parent_styles(self.timeline())else{
            self.notify("Invalid stored compound parent style.",true);return;
        };
        let previous=styles.remove(&id).unwrap_or_default();
        let mut style=previous.clone();
        style.update_from_target(clip);
        if style==previous{return;}
        if let Err(error)=style.validate(){self.notify(&error.to_string(),true);return;}
        let locked:Vec<_>=self.timeline().tracks.iter().filter(|t|!t.visible||self.locked(&t.id)).map(|t|t.id.clone()).collect();
        if self.timeline().clips.iter().any(|c|concat_project::compound::contains(c,&id)&&locked.contains(&c.track_id)){
            self.notify("Compound contains a locked or hidden track.",true);return;
        }
        // Validate on a temporary echo; a refused edit must not leave an echo behind.
        let mut project=self.project().clone();
        match concat_project::compound::set_parent_style(&mut project,&id,Some(style),&locked){
            Ok(_)=>{self.echo=Some(project);self.clip_commit();},
            Err(error)=>{
                self.notify(&error.to_string(),true);
            }
        }
    }

    // Discrete inspector edits (keys, effect stack actions) are distinct undo steps.
    fn commit_parent_clip(&mut self,id:String,clip:Clip){
        self.flush_commit();
        self.last_commit=None;
        if let Some(session)=self.session.as_mut(){session.end_gesture();}
        self.stage_parent_clip(id,clip);
        self.flush_commit();
        self.last_commit=None;
        if let Some(session)=self.session.as_mut(){session.end_gesture();}
    }

    fn inspector_clip(&self)->Option<Clip>{
        if self.selected_parent_id().is_some(){return self.parent_inspector_clip().map(|(_,clip)|clip);}
        self.sole_selection().and_then(|id|self.clip(&id)).cloned()
    }
    fn inspector_key_point(&self)->Option<(Clip,f64)>{
        let clip=self.inspector_clip()?;
        let local=f64::from(self.playhead)-clip.start;
        if clip.duration<=0.0||!(0.0..=clip.duration).contains(&local){return None;}
        let at=local/clip.duration;Some((clip,at))
    }
    fn apply_parent_motion(&mut self,raw:&serde_json::Value)->bool{
        self.flush_commit();
        let Some(id)=self.selected_parent_id()else{return false;};
        let result=(||{
            let node=concat_project::compound::nodes(self.timeline()).map_err(|e|e.to_string())?.remove(&id).ok_or_else(||"Compound parent missing".to_owned())?;
            let style=concat_project::compound::parent_styles(self.timeline()).map_err(|e|e.to_string())?.remove(&id).unwrap_or_default();
            concat_api::native_production::compound_motion_style(&style,node.duration,self.frame_seconds(),self.output_size(),raw).map_err(|e|e.message)
        })();
        match result{
            Ok(style)=>{
                let locked_tracks=self.timeline().tracks.iter().filter(|t|!t.visible||self.locked(&t.id)).map(|t|t.id.clone()).collect();
                if let Err(error)=self.apply_result(Command::SetCompoundStyle{group_id:id,style:Some(style),locked_tracks}){self.notify(&error,true);}
            },
            Err(error)=>self.notify(&error,true),
        }
        true
    }

    // Reuse the inspector's native key command construction, but execute it
    // on the transient authoring adapter and commit one parent style only.
    fn apply_inspector_key_commands(&mut self,commands:Vec<Command>,gesture:Option<&str>){
        if let Some((id,mut clip))=self.parent_inspector_clip(){
            fn apply_to(clip:&mut Clip,command:Command)->bool{
                match command{
                    Command::Batch{commands}=>commands.into_iter().all(|c|apply_to(clip,c)),
                    Command::SetClipKey{clip_id,property,at,value,ease} if clip_id==clip.id=>{clip.set_key(property,at,value,ease);true},
                    Command::ClearClipKey{clip_id,property,at} if clip_id==clip.id=>{clip.clear_key(property,at);true},
                    Command::ClearClipKeys{clip_id,property} if clip_id==clip.id=>{clip.clear_keys(property);true},
                    Command::SetEffectKey{clip_id,entry,key,at,value,ease} if clip_id==clip.id=>{if let Some(e)=clip.video_effects.get_mut(entry){e.set_key(&key,at,value,ease);true}else{false}},
                    Command::ClearEffectKey{clip_id,entry,key,at} if clip_id==clip.id=>{if let Some(e)=clip.video_effects.get_mut(entry){e.clear_key(&key,at);true}else{false}},
                    Command::ClearEffectKeys{clip_id,entry,key} if clip_id==clip.id=>{if let Some(e)=clip.video_effects.get_mut(entry){e.clear_keys(&key);true}else{false}},
                    Command::UpdateClip{clip_id,patch} if clip_id==clip.id=>{if let Some(effects)=patch.video_effects{clip.video_effects=effects;true}else{false}},
                    _=>false,
                }
            }
            if commands.into_iter().all(|c|apply_to(&mut clip,c)){
                self.commit_parent_clip(id,clip);
            }else{self.notify("Unsupported compound keyframe edit.",true);}
        }else if self.selected_parent_id().is_none(){
            self.apply_in(gesture,Command::Batch{commands});
        }
    }

    pub fn edit_targets(&self) -> Vec<String> {
        if self.selected_parent_id().is_some(){return Vec::new();}
        if let Some(id) = self.sole_selection() {
            return vec![id];
        }
        if self.selection.len() < 2 {
            return Vec::new();
        }
        let titles = self.selection.iter().all(|id| {
            self.clip(id)
                .is_some_and(|clip| clip.kind == model::ClipKind::Text)
        });
        if titles {
            self.selection.clone()
        } else {
            Vec::new()
        }
    }

    fn volume_targets(&self) -> Vec<String> {
        if self.selected_parent_id().is_some(){return Vec::new();}
        crate::batch_volume::targets(self.project(), &self.selection, |track| self.locked(track))
    }

    /// The inspector chooses an explicit narration lane, not every sound in the mix.
    /// Its label includes the stable lane ID; stale choices are rejected on apply.
    fn ducking_tracks(&self, music_id: &str) -> Vec<(String, Vec<String>)> {
        let Some(music) = self.clip(music_id) else { return Vec::new(); };
        if self.compound_edit_scope.is_some() || music.kind != model::ClipKind::Audio
            || self.locked(&music.track_id) || music.detached_from.is_some()
            || concat_project::drag_edit::visible_compound_group(music).is_some() {
            return Vec::new();
        }
        let timeline = self.timeline();
        timeline.tracks.iter().rev().filter(|track| track.id != music.track_id && !track.muted)
            .filter_map(|track| {
                let clips: Vec<_> = timeline.clips.iter().filter(|clip| {
                    clip.track_id == track.id && clip.muted != Some(true) && clip.duration > 0.0
                        && (clip.volume > 0.0 || clip.is_keyed(model::KeyProperty::Volume))
                        && concat_project::drag_edit::visible_compound_group(clip).is_none()
                        && self.project().media_by_id(&clip.media_id).is_some_and(|media| !media.placeholder
                            && (clip.kind == model::ClipKind::Audio || (clip.kind == model::ClipKind::Video && media.has_audio)))
                }).collect();
                let first = clips.first()?;
                let label = format!("Track {} [{}] · {}", self.row_of(&track.id)+1, track.id, first.name);
                Some((label, clips.iter().map(|clip| clip.id.clone()).collect()))
            }).collect()
    }

    pub(crate) fn apply_selected_music_ducking(&mut self, music: &str, narration: &str, gain: f64, attack: f64, release: f64, threshold: f64, minimum: f64) {
        self.flush_commit();
        if self.sole_selection().as_deref() != Some(music) {
            self.notify("Select one music clip and choose the narration track again", true);
            return;
        }
        let Some((_, narration_clip_ids)) = self.ducking_tracks(music).into_iter().find(|(label, _)| label == narration) else {
            self.notify("Narration track changed; choose it again", true);
            return;
        };
        let Some(target) = self.clip(music) else { return; };
        if !narration_clip_ids.iter().any(|id| self.clip(id).is_some_and(|clip|
            clip.start - attack < target.start + target.duration && clip.start + clip.duration + release > target.start)) {
            self.notify("Narration does not overlap this music clip", true);
            return;
        }
        let epoch = crate::host::project_epoch();
        if self.ducking_epoch == Some(epoch) {
            self.notify("Narration analysis is already running", true);
            return;
        }
        let Some(session) = self.session.as_ref() else { return; };
        let path = session.path().to_owned();
        let snapshot = session.project().clone();
        let revision = self.revision;
        let command = Command::ApplySpeechDucking {
            music_clip_ids: vec![music.into()], narration_clip_ids,
            duck_gain: gain, attack_seconds: attack, release_seconds: release,
            threshold_db: threshold, minimum_speech_seconds: minimum, activity: None,
        };
        let work = command.clone();
        self.ducking_epoch = Some(epoch);
        self.notify("Analyzing narration waveform…", false);
        spawn_in_project(move || concat_host::session::PreparedSpeechDucking::prepare(path, snapshot, work),
            move |studio, _, _, result| {
                studio.ducking_epoch = None;
                if studio.revision != revision || studio.echo.is_some() || studio.commit_pending
                    || studio.drag_request.is_some() || studio.playing || studio.voiceover.recording()
                    || studio.gesture.blocks_live_edit() || studio.export.open {
                    studio.notify("Editor changed during narration analysis; apply ducking again", true);
                    return;
                }
                match result.and_then(|prepared| studio.apply_result_prepared(command, Some(prepared))) {
                    Ok(_) => studio.notify("Speech activity ducking applied as editable volume keyframes", false),
                    Err(error) => studio.notify(&error, true),
                }
            });
    }

    pub(crate) fn clear_selected_music_ducking(&mut self, music: &str) {
        self.flush_commit();
        if self.sole_selection().as_deref() != Some(music) {
            self.notify("Select the music clip again", true);
            return;
        }
        match self.apply_result(Command::ClearMusicDucking { music_clip_ids: vec![music.into()] }) {
            Ok(_) => self.notify("Generated music ducking cleared", false),
            Err(error) => self.notify(&error, true),
        }
    }

    pub fn sole_selection(&self) -> Option<String> {
        (self.selection.len() == 1).then(|| self.selection[0].clone())
    }

    /// The look being shown over the picture, by id, while one is.
    pub fn audition_of(&self) -> Option<&str> {
        self.audition.as_deref()
    }

    /// Shows a look over the whole picture without laying it down: what a
    /// single click on a Filters card does. The same card clicked again
    /// takes it off; a double-click or the card's plus lays the layer.
    pub fn audition_catalogue(&mut self, id: &str) {
        if self.session.is_none() {
            return;
        }
        let same = self.audition.as_deref() == Some(id);
        if !same && self.audition.is_none() {
            self.notify(&t("studio.showingLookOverPicture"), false);
        }
        self.audition = (!same).then(|| id.to_owned());
        self.request_preview();
    }

    /// A filter always spans the entire edit from zero, regardless of the
    /// playhead, any selected clip, or the timeline lane under a drop.
    /// One AddLayerClip command means one undo step and one independent layer.
    pub fn place_filter_layer(&mut self, id: &str, label: &str) {
        self.audition = None;
        if self.selected_parent_id().is_some(){self.apply_catalogue(id,true);return;}
        if cfg!(windows) && !gpu_catalogue_has("filters", id) {
            self.notify(&t("studio.unsupportedGpuControl"), true);
            return;
        }
        let length = self.duration();
        if length <= 0.0 {
            self.notify("Add video or images before applying a timeline filter", true);
            return;
        }
        let created = self.apply(Command::AddLayerClip {
            track_id: None,
            start: 0.0,
            duration: Some(f64::from(length)),
            effect_id: id.to_owned(),
            name: label.to_owned(),
        });
        if let Some(id) = created {
            self.selection = vec![id];
        }
    }

    /// Lays an adjustment layer at the playhead - the colour panel's own
    /// package at its defaults, over everything beneath it, so it changes
    /// nothing until a knob moves - called `label`, and opens the
    /// inspector on its Adjust page, where those knobs are.
    pub fn place_adjustment_layer(&mut self, label: &str) {
        if self.compound_edit_scope.is_some()&&self.selected_parent_id().is_none(){self.notify("Return to the main timeline before inserting an adjustment layer.",true);return;}
        self.place_filter_layer(ADJUST_ID, label);
        self.inspector_jump = (self.inspector_jump.0 + 1, "Layer", "Adjust");
    }

    /// Drafts are browser state, never clip edits. Parameter names and bounds
    /// come directly from the package that the renderer also consumes.
    fn effect_package(id: &str) -> Option<&'static concat_effects::catalogue::Package> {
        let package = Catalogue::builtin().get(id)?;
        if package.kind() != PackageKind::Effect
            || (!matches!(package.manifest.effect.category.as_str(), "Color" | "Particles") && !matches!(id,"concat.motion-blur"|"concat.animation-motion-blur"))
            || (cfg!(windows) && !gpu_catalogue_has("video_effects", id))
        {
            return None;
        }
        Some(package)
    }

    fn effect_application(&self, id: &str) -> AppliedFilter {
        let mut entry = AppliedFilter::new(id);
        let Some(package) = Self::effect_package(id) else { return entry };
        let saved = self.effect_drafts.get(id)
            .or_else(|| self.prefs.effect_preset_defaults.get(id));
        if let Some(values) = saved {
            for (key, value) in values {
                if value.is_finite() && package.manifest.params.iter().any(|param| {
                    param.key == *key && *value >= param.min && *value <= param.max
                        && !param.kind.is_compound()
                }) {
                    entry.params.insert(key.clone(), *value);
                }
            }
        }
        entry
    }

    fn effect_draft_rows(&self) -> (Vec<AppliedParamData>, Vec<ColourKnobData>) {
        let Some(id) = self.effect_selected.as_deref() else {
            return (Vec::new(), Vec::new());
        };
        if Self::effect_package(id).is_none() {
            return (Vec::new(), Vec::new());
        }
        let entry = self.effect_application(id);
        let (_, mut params) = chain_rows(std::slice::from_ref(&entry));
        let mut colours = chain_colours(std::slice::from_ref(&entry));
        if id.starts_with("concat.particles-") {
            // Build a single RGB swatch from the existing normalized channels.
            // This synthetic UI key is never stored in a project or preference.
            if id == "concat.particles-light-leaks" {
                let channel = |key: &str| -> Option<u8> {
                    params.iter().find(|p| p.key.as_str() == key)
                        .map(|p| (p.value.clamp(0.0, 1.0) * 255.0).round() as u8)
                };
                if let (Some(r), Some(g), Some(b)) =
                    (channel("red"), channel("green"), channel("blue"))
                {
                    colours.push(ColourKnobData {
                        entry: 0,
                        key: PARTICLE_BROWSER_RGB.into(),
                        label: "Color".into(),
                        value: slint::Color::from_argb_u8(255, r, g, b),
                    });
                }
            }
            params.retain(|p| particle_browser_param_visible(id, p.key.as_str()));
        }
        (params, colours)
    }

    pub fn effect_select(&mut self, id: &str) {
        self.effect_selected = Self::effect_package(id).map(|_| id.to_owned());
        self.request_preview();
    }

    pub fn effect_set_param(&mut self, id: &str, key: &str, value: f32) {
        if self.effect_selected.as_deref() != Some(id) || !value.is_finite() {
            return;
        }
        let Some(package) = Self::effect_package(id) else { return };
        let valid = package.manifest.params.iter().any(|p| {
            p.key == key && !p.kind.is_compound() && p.kind != ParamType::Color
                && f64::from(value) >= p.min && f64::from(value) <= p.max
        });
        if !valid { return; }
        let mut candidate = self.effect_application(id);
        candidate.params.insert(key.to_owned(), f64::from(value));
        if !concat_project::particle_validation::valid(&candidate) { return; }
        let initial = self.prefs.effect_preset_defaults.get(id).cloned().unwrap_or_default();
        self.effect_drafts.entry(id.to_owned()).or_insert(initial)
            .insert(key.to_owned(), f64::from(value));
        self.request_preview();
    }

    pub fn effect_set_colour(&mut self, id: &str, key: &str, value: slint::Color) {
        if self.effect_selected.as_deref() != Some(id) {
            return;
        }
        let Some(package) = Self::effect_package(id) else { return };
        if id == "concat.particles-light-leaks" && key == PARTICLE_BROWSER_RGB {
            let channels = [value.red(), value.green(), value.blue()];
            let values = PARTICLE_BROWSER_RGB_KEYS.into_iter().zip(channels)
                .map(|(key, channel)| (key, f64::from(channel) / 255.0));
            let values: Vec<_> = values.collect();
            if !values.iter().all(|(key, value)| package.manifest.params.iter().any(|p| {
                p.key.as_str() == *key && !p.kind.is_compound() && p.kind != ParamType::Color
                    && *value >= p.min && *value <= p.max
            })) {
                return;
            }
            let initial = self.prefs.effect_preset_defaults.get(id).cloned().unwrap_or_default();
            let draft = self.effect_drafts.entry(id.to_owned()).or_insert(initial);
            draft.extend(values.into_iter().map(|(key, value)| (key.to_owned(), value)));
            self.request_preview();
            return;
        }
        if !package.manifest.params.iter().any(|p| p.key == key && p.kind == ParamType::Color) {
            return;
        }
        let initial = self.prefs.effect_preset_defaults.get(id).cloned().unwrap_or_default();
        self.effect_drafts.entry(id.to_owned()).or_insert(initial)
            .insert(key.to_owned(), packed(value));
        self.request_preview();
    }

    pub fn effect_save_default(&mut self, id: &str) {
        if self.effect_selected.as_deref() != Some(id) || Self::effect_package(id).is_none() {
            return;
        }
        let values = self.effect_drafts.get(id).cloned()
            .or_else(|| self.prefs.effect_preset_defaults.get(id).cloned())
            .unwrap_or_default();
        self.prefs.effect_preset_defaults.insert(id.to_owned(), values);
        self.prefs.save(&self.host.dirs);
        self.notify("Saved defaults for the selected effect", false);
    }

    pub fn effect_reset_default(&mut self, id: &str) {
        if self.effect_selected.as_deref() != Some(id) || Self::effect_package(id).is_none() {
            return;
        }
        self.effect_drafts.remove(id);
        self.prefs.effect_preset_defaults.remove(id);
        self.prefs.save(&self.host.dirs);
        self.request_preview();
        self.notify("Restored the selected effect's factory defaults", false);
    }

    /// A catalogue filter or effect, applied to the selected clip's chain.
    pub fn apply_catalogue_targeted(&mut self,id:&str,video:bool,images:bool,videos:bool) {
        if video&&self.selected_parent_id().is_some()&&!images&&!videos{self.notify("Choose Images or Video Clips first.",true);return;}
        if self.selected_parent_id().is_some()&&video&&!images&&!videos{return;}
        if video && self.sole_selection().and_then(|id|self.clip(&id)).is_some_and(|clip|
            (clip.kind==model::ClipKind::Image && !images)||(clip.kind==model::ClipKind::Video && !videos)) {
            self.notify("This media type is disabled in the shared targeting controls.",true);return;
        }
        self.apply_catalogue(id,video);
    }

    pub fn apply_catalogue(&mut self, id: &str, video: bool) {
        if self.selected_parent_id().is_some(){
            if !video||Catalogue::builtin().get(id).is_none_or(|p|p.kind()!=PackageKind::Effect)||(cfg!(windows)&&id!=ADJUST_ID&&!gpu_catalogue_has("video_effects",id)&&!gpu_catalogue_has("filters",id)){
                self.notify("This effect cannot be applied to a compound parent.",true);return;
            }
            self.flush_commit();
            let Some((group,mut clip))=self.parent_inspector_clip() else{return;};
            model::upsert_effect(&mut clip.video_effects,self.effect_application(id));
            self.commit_parent_clip(group,clip);return;
        }
        let Some(clip_id) = self.sole_selection() else {
            self.notify(&t("studio.selectClipTimelineFirst"), true);
            return;
        };
        let Some(clip) = self.clip(&clip_id).cloned() else {
            return;
        };
        if self.locked(&clip.track_id) || self.timeline().track(&clip.track_id).is_none_or(|track|!track.visible) {
            self.notify("The target track is locked or hidden.",true);return;
        }
        if cfg!(windows)
            && (!video
                || !gpu_catalogue_has("video_effects", id)
                || !matches!(
                    clip.kind,
                    model::ClipKind::Video | model::ClipKind::Image | model::ClipKind::Layer
                ))
        {
            self.notify(&t("studio.unsupportedGpuControl"), true);
            return;
        }
        if video
            && !(graded(clip.kind)
                || matches!(clip.kind, model::ClipKind::Text | model::ClipKind::Shape))
        {
            self.notify(&t("studio.selectVideoImageText"), true);
            return;
        }
        if !video && clip.kind == model::ClipKind::Image {
            self.notify("A still has no sound to filter", true);
            return;
        }
        let entry = if video { self.effect_application(id) } else { AppliedFilter::new(id) };
        let patch = if video {
            let mut effects = clip.video_effects.clone();
            model::upsert_effect(&mut effects,entry);
            ClipPatch {
                video_effects: Some(effects),
                ..ClipPatch::default()
            }
        } else {
            let mut filters = clip.filters.clone();
            model::upsert_effect(&mut filters,entry);
            ClipPatch {
                filters: Some(filters),
                ..ClipPatch::default()
            }
        };
        self.apply(Command::UpdateClip { clip_id, patch });
        // Show it: the applied chain is where the knobs are, and a card
        // that did something with no visible result reads as a card that
        // did nothing.
        self.inspector_jump = (
            self.inspector_jump.0 + 1,
            if video { "Effects" } else { "Audio" },
            if video { "Effects" } else { "AudioEffects" },
        );
    }

    fn transition_editable(&self, clip: &Clip) -> bool {
        !self.locked(&clip.track_id)
            && !clip.extra.contains_key("canvasOwner")
            && self.timeline().tracks.iter().any(|track| track.id == clip.track_id && track.visible)
    }

    /// The clip that ends where `clip` starts, on the same track - the
    /// outgoing side of the cut a transition into `clip` rides. `None` when
    /// nothing is adjacent, which is when a transition has nothing to
    /// dissolve from.
    fn outgoing_of(&self, clip: &Clip) -> Option<&Clip> {
        let frame = self.frame_seconds();
        self.timeline()
            .clips
            .iter()
            .find(|other| {
                other.id != clip.id
                    && other.track_id == clip.track_id
                    && (other.start + other.duration - clip.start).abs() < frame / 2.0
            })
            .map(|other| other.as_ref())
    }

    /// One frame of the active timeline, in seconds - the same tolerance
    /// `concat-export`'s own adjacency test uses, so a clip this call finds
    /// adjacent is one the exporter will too.
    fn frame_seconds(&self) -> f64 {
        let video = &self.timeline().video;
        video.rate_den as f64 / video.rate_num.max(1) as f64
    }

    /// The duration a transition into `clip` can actually run at: the
    /// requested length, clamped to both clips' own durations. `None` when there
    /// is no adjacent clip to dissolve from, or both clips are shorter than a frame -
    /// the ways a transition here would render as nothing at all.
    pub fn transition_duration(&self, clip: &Clip, requested: f64) -> Option<f64> {
        let outgoing = self.outgoing_of(clip)?;
        let frame = self.frame_seconds();
        let max_duration = outgoing.duration.min(clip.duration);
        if max_duration < frame {
            return None;
        }
        let requested = if requested <= 0.0 {
            frame
        } else {
            requested.max(frame)
        };
        let duration = requested.min(max_duration).max(0.0);
        (duration >= frame).then_some(duration)
    }

    /// The cut a transition from the library goes on. Two clips selected
    /// that meet on one track name the cut between them - the simple way,
    /// and the one the Transitions page asks for. One clip selected names
    /// the cut into it, for a transition picked after a click on the lane.
    /// The incoming clip's id, or what to say instead.
    fn transition_cut(&self) -> Result<String, String> {
        if self.selection.is_empty() {
            if let Some(id) = self.transition_selected.as_deref()
                && let Some(clip) = self.clip(id)
                && self.outgoing_of(clip).is_some()
            {
                return Ok(id.to_owned());
            }
        }
        match self.selection.as_slice() {
            [one] => Ok(one.clone()),
            [a, b] => {
                let (Some(a), Some(b)) = (self.clip(a), self.clip(b)) else {
                    return Err(t("studio.selectTwoAdjacentClips"));
                };
                let (first, second) = if a.start <= b.start { (a, b) } else { (b, a) };
                if self
                    .outgoing_of(second)
                    .is_some_and(|outgoing| outgoing.id == first.id)
                {
                    Ok(second.id.clone())
                } else {
                    Err(t("studio.clipsDoNotMeet"))
                }
            }
            _ => Err(t("studio.selectTwoAdjacentClips")),
        }
    }

    /// Legacy direct request uses the same validated Selected scope as the
    /// explicit inspector button; no unguarded UpdateClip path remains.
    pub fn apply_transition(&mut self, id: &str) {
        self.apply_transition_scoped(id, true, true, true);
    }

    /// Editing the tab's draft changes only subsequent applications.
    /// A separate explicit Save Default action is required for persistence.
    pub fn set_transition_draft_duration(&mut self, seconds: f64) {
        if seconds.is_finite() && (0.1..=5.0).contains(&seconds) {
            self.transition_draft_duration = seconds;
        }
    }

    pub fn set_transition_draft_intensity(&mut self, amount: f64) {
        if amount.is_finite() && (0.0..=1.0).contains(&amount) {
            self.transition_draft_intensity = Some(amount);
        }
    }

    /// Only explicit user intent changes application defaults, never selection
    /// or navigation. The project keeps its own authored transition values.
    pub fn save_transition_default(&mut self, duration: f64, intensity: f64) {
        if !duration.is_finite() || !(0.1..=5.0).contains(&duration)
            || !intensity.is_finite() || !(0.0..=1.0).contains(&intensity) {
            self.notify("Cannot save transition defaults outside supported ranges", true);
            return;
        }
        self.transition_draft_duration = duration;
        self.transition_draft_intensity = Some(intensity);
        self.prefs.transition_default_duration = Some(duration);
        self.prefs.transition_default_intensity = Some(intensity);
        self.prefs.save(&self.host.dirs);
        self.notify("Default transition settings saved for new transitions", false);
    }

    pub fn reset_transition_default(&mut self) {
        self.transition_draft_duration = 0.9;
        self.transition_draft_intensity = Some(0.7);
        self.prefs.transition_default_duration = None;
        self.prefs.transition_default_intensity = None;
        self.prefs.save(&self.host.dirs);
        self.notify("New transitions use bundled defaults again", false);
    }

    fn parent_surface_visible_in_scope(&self,surface_id:&str)->bool{
        if let Ok(mut hierarchy)=concat_project::compound::nodes(self.timeline()){
            if let Some(node)=hierarchy.remove(surface_id){
                return !node.member_ids.is_empty()&&node.member_ids.iter().all(|member|
                    self.clip(member).is_some_and(|clip|self.scoped_collapsed(clip)==Some(surface_id)));
            }
        }
        self.clip(surface_id).is_some_and(|clip|self.scoped_clip(clip)&&self.scoped_collapsed(clip).is_none())
    }

    fn parent_transition_for_surface(&self,incoming_id:&str)->Option<concat_project::compound::ParentTransition>{
        let record=concat_project::compound::parent_transition(self.timeline(),incoming_id)?;
        let boundaries=concat_project::compound::parent_transition_boundaries(self.timeline()).ok()?;
        boundaries.iter().any(|boundary|
            boundary.scope_id==record.scope_id
            &&boundary.outgoing_id==record.outgoing_id
            &&boundary.incoming_id==record.incoming_id
            &&self.parent_surface_visible_in_scope(&boundary.outgoing_id)
            &&self.parent_surface_visible_in_scope(&boundary.incoming_id)
        ).then_some(record)
    }

    fn selected_parent_transition(&self)->Option<concat_project::compound::ParentTransition>{
        if !self.selection.is_empty(){return None;}
        let incoming_id=self.transition_selected.as_deref()?;
        self.parent_transition_for_surface(incoming_id)
    }

    fn parent_transition_duration(&self,scope_id:Option<&str>,outgoing_id:&str,incoming_id:&str,requested:f64)->Option<f64>{
        if !requested.is_finite(){return None;}
        let locked_tracks=self.timeline().tracks.iter().filter(|track|self.locked(&track.id))
            .map(|track|track.id.clone()).collect::<Vec<_>>();
        let boundaries=concat_project::compound::parent_transition_boundaries(self.timeline()).ok()?;
        if !boundaries.iter().any(|boundary|
            boundary.scope_id.as_deref()==scope_id
            &&boundary.outgoing_id==outgoing_id
            &&boundary.incoming_id==incoming_id
        ){return None;}
        let boundary=concat_project::compound::parent_transition_boundary(
            self.timeline(),scope_id,outgoing_id,incoming_id,&locked_tracks
        ).ok()?;
        let hierarchy=concat_project::compound::nodes(self.timeline()).ok()?;
        let surface_duration=|id:&str|hierarchy.get(id).map(|node|node.duration)
            .or_else(||self.clip(id).map(|clip|clip.duration));
        let maximum=surface_duration(outgoing_id)?.min(surface_duration(incoming_id)?);
        let minimum=self.frame_seconds().max(concat_project::model::ranges::MIN_TRANSITION);
        if maximum<minimum{return None;}
        let duration=requested.max(minimum).min(maximum);
        let half=duration/2.0;
        let tolerance=0.5/f64::from(self.frame_rate().max(1.0));
        let mut current=scope_id.map(str::to_owned);
        while let Some(id)=current{
            let parent=hierarchy.get(&id)?;
            if boundary.seam-half<parent.origin-tolerance
                ||boundary.seam+half>parent.origin+parent.duration+tolerance{return None;}
            current=parent.parent_id.clone();
        }
        Some(duration)
    }

    fn apply_parent_transition(&mut self,record:concat_project::compound::ParentTransition,
        transition:Option<concat_project::model::Transition>){
        let locked_tracks=self.timeline().tracks.iter().filter(|track|!track.visible||self.locked(&track.id))
            .map(|track|track.id.clone()).collect();
        self.apply(Command::SetParentTransition{
            scope_id:record.scope_id,outgoing_id:record.outgoing_id,incoming_id:record.incoming_id,
            transition,locked_tracks,
        });
    }

    /// The clip whose incoming transition is selected: the one picked on
    /// its own while no clip is, if it still has a transition.
    pub fn selected_transition(&self) -> Option<&Clip> {
        if self.selected_parent_transition().is_some()||!self.selection.is_empty(){return None;}
        let id = self.transition_selected.as_deref()?;
        self.clip(id).filter(|clip| clip.transition_in.is_some())
    }

    /// The clip a transition verb acts on: the selected transition's, or
    /// the one selected clip's.
    fn transition_target(&self) -> Option<String> {
        self.selected_transition()
            .map(|clip| clip.id.clone())
            .or_else(|| self.sole_selection())
    }

    /// Takes the selected leaf or parent transition off its boundary.
    pub fn remove_transition(&mut self) {
        if let Some(record)=self.selected_parent_transition(){
            let incoming_id=record.incoming_id.clone();
            self.transition_selected=None;
            let before=self.revision;
            self.apply_parent_transition(record,None);
            if self.revision==before{self.transition_selected=Some(incoming_id);}
            return;
        }
        let Some(clip_id) = self.transition_target() else { return; };
        if !self.clip(&clip_id).is_some_and(|clip| self.transition_editable(clip)) {
            self.notify("Transition is on a protected or hidden track.", true);
            return;
        }
        self.transition_selected = None;
        self.apply(Command::UpdateClip {
            clip_id,
            patch: ClipPatch { transition_in: Some(None), ..ClipPatch::default() },
        });
    }

    /// Sets the selected leaf or parent transition to `seconds`, clamped to
    /// the visible surfaces that own its boundary.
    pub fn set_transition_duration(&mut self, seconds: f64) {
        if let Some(record)=self.selected_parent_transition(){
            if let Some(duration)=self.parent_transition_duration(
                record.scope_id.as_deref(),&record.outgoing_id,&record.incoming_id,seconds
            ){
                let mut transition=record.transition.clone();
                transition.duration=duration;
                self.apply_parent_transition(record,Some(transition));
            }
            return;
        }
        let Some(clip_id) = self.transition_target() else { return; };
        self.set_clip_transition_duration(&clip_id, seconds);
    }

    /// Duration-only edits are one transaction across existing project cuts.
    pub fn apply_transition_duration_to_all(&mut self, seconds: f64) {
        self.flush_commit();
        let plan = match transition_duration::plan(
            self.project(),
            seconds,
            |track| self.locked(track) || !self.timeline().tracks.iter().any(|lane| lane.id == track && lane.visible),
            |id| gpu_catalogue_has("transitions", id)
                || matches!(id, "cross-fade" | "fade-black" | "push" | "zoom" | "wipe-left" | "wipe-right"),
        ) {
            Ok(plan) => plan,
            Err(why) => { self.notify(why, true); return; }
        };
        let summary = plan.summary();
        if !plan.commands.is_empty() {
            let token = self.toast.token;
            self.apply(Command::Batch { commands: plan.commands });
            // Keep an engine error truthful instead of replacing it with success.
            if self.toast.token != token && self.toast.failed { return; }
        }
        self.notify(&summary, false);
    }

    /// Sets `clip_id`'s transition to `seconds`, clamped to what the cut can
    /// actually support.
    pub fn set_clip_transition_duration(&mut self, clip_id: &str, seconds: f64) {
        let Some(clip) = self.clip(clip_id) else {
            return;
        };
        if !self.transition_editable(clip) {
            self.notify("Transition is on a protected or hidden track.", true);
            return;
        }
        let Some(existing) = clip.transition_in.clone() else {
            return;
        };
        let Some(duration) = self.transition_duration(clip, seconds.max(0.0)) else {
            return;
        };
        self.apply(Command::UpdateClip {
            clip_id: clip_id.to_owned(),
            patch: ClipPatch {
                transition_in: Some(Some(Transition {
                    duration,
                    ..existing
                })),
                ..ClipPatch::default()
            },
        });
    }

    /// Controls the GPU transition effect strength at the selected cut.
    /// Optional override keeps historical projects' preset defaults intact.
    /// Validate each explicit package control before recording a single undo step.
    pub fn set_transition_controls(&mut self, json:&str) {
        if json.len()>8192 {self.notify("Transition settings exceed 8 KiB",true);return;}
        let params:std::collections::BTreeMap<String,f64>=match serde_json::from_str(json){
            Ok(value)=>value,Err(error)=>{self.notify(&error.to_string(),true);return;}
        };
        let catalogue=Catalogue::builtin();
        if let Some(record)=self.selected_parent_transition(){
            let mut transition=record.transition.clone();
            let valid=catalogue.get(&transition.id).is_some_and(|package|params.iter().all(|(key,value)|
                key!="intensity"&&value.is_finite()&&package.manifest.params.iter()
                    .any(|parameter|&parameter.key==key&&*value>=parameter.min&&*value<=parameter.max)));
            if !valid {self.notify("Unsupported transition control or value outside its package range",true);return;}
            transition.params=params;
            self.apply_parent_transition(record,Some(transition));
            return;
        }
        let Some(clip)=self.selected_transition().cloned() else {self.notify("Select a transition first",true);return;};
        if !self.transition_editable(&clip){self.notify("Transition is on a protected or hidden track",true);return;}
        let Some(mut transition)=clip.transition_in else{return;};
        let valid=catalogue.get(&transition.id).is_some_and(|package|params.iter().all(|(key,value)|
            key!="intensity"&&value.is_finite()&&package.manifest.params.iter()
                .any(|parameter|&parameter.key==key&&*value>=parameter.min&&*value<=parameter.max)));
        if !valid {self.notify("Unsupported transition control or value outside its package range",true);return;}
        transition.params=params;
        self.apply(Command::UpdateClip {clip_id:clip.id,patch:ClipPatch {transition_in:Some(Some(transition)),..Default::default()}});
    }

    pub fn set_transition_intensity(&mut self, amount: f64) {
        if !amount.is_finite(){return;}
        if let Some(record)=self.selected_parent_transition(){
            let mut transition=record.transition.clone();
            transition.intensity=Some(amount.clamp(0.0,1.0));
            self.apply_parent_transition(record,Some(transition));
            return;
        }
        let Some(clip_id)=self.transition_target() else{return;};
        let Some(clip)=self.clip(&clip_id) else{return;};
        if !self.transition_editable(clip){self.notify("Transition is on a protected or hidden track.",true);return;}
        let Some(existing)=clip.transition_in.clone() else{return;};
        self.apply(Command::UpdateClip{clip_id,patch:ClipPatch{
            transition_in:Some(Some(Transition{intensity:Some(amount.clamp(0.0,1.0)),..existing})),
            ..ClipPatch::default()
        }});
    }

    /// Drops one entry from the selected clip's chains, by the row id the
    /// inspector shows: video effects count from 1, audio filters from 1000.
    pub fn remove_effect(&mut self, row: i32) {
        if self.selected_parent_id().is_some(){if row>0&&row<1000{self.chain_remove(false,row-1);}return;}
        let Some(clip_id) = self.sole_selection() else {
            return;
        };
        let Some(clip) = self.clip(&clip_id).cloned() else {
            return;
        };
        let patch = if row >= 1000 {
            let index = (row - 1000) as usize;
            let mut filters = clip.filters.clone();
            if index >= filters.len() {
                return;
            }
            filters.remove(index);
            ClipPatch {
                filters: Some(filters),
                ..ClipPatch::default()
            }
        } else {
            let index = (row - 1).max(0) as usize;
            let mut effects = clip.video_effects.clone();
            if index >= effects.len() {
                return;
            }
            effects.remove(index);
            ClipPatch {
                video_effects: Some(effects),
                ..ClipPatch::default()
            }
        };
        self.apply(Command::UpdateClip { clip_id, patch });
    }

    // ── the chains ──
    //
    // The picture's chain and the sound's, edited by index from the
    // inspector's stacks. Adding, removing, reordering and bypassing are
    // each one command; a knob is a stream and goes through the echo, the
    // way every other inspector control does.

    /// One edit to the selected clip's chain, as a command. `edit` returns
    /// false to say it changed nothing.
    fn chain_edit(&mut self, audio: bool, edit: impl FnOnce(&mut Vec<AppliedFilter>) -> bool) {
        if self.selected_parent_id().is_some(){
            if audio{return;}
            self.flush_commit();
            let Some((group,mut clip))=self.parent_inspector_clip() else{return;};
            if edit(&mut clip.video_effects){self.commit_parent_clip(group,clip);}
            return;
        }
        let Some(clip_id) = self.sole_selection() else {
            return;
        };
        let Some(clip) = self.clip(&clip_id).cloned() else {
            return;
        };
        let mut chain = if audio {
            clip.filters
        } else {
            clip.video_effects
        };
        if !edit(&mut chain) {
            return;
        }
        let patch = if audio {
            ClipPatch {
                filters: Some(chain),
                ..ClipPatch::default()
            }
        } else {
            ClipPatch {
                video_effects: Some(chain),
                ..ClipPatch::default()
            }
        };
        self.apply(Command::UpdateClip { clip_id, patch });
    }

    pub fn chain_add(&mut self, audio: bool, id: &str) {
        self.apply_catalogue(id, !audio);
    }

    pub fn chain_toggle(&mut self, audio: bool, index: i32) {
        self.chain_edit(audio, |chain| {
            let Some(entry) = usize::try_from(index).ok().and_then(|i| chain.get_mut(i)) else {
                return false;
            };
            entry.enabled = !entry.enabled;
            true
        });
    }

    pub fn chain_move(&mut self, audio: bool, index: i32, delta: i32) {
        self.chain_edit(audio, |chain| {
            let Ok(from) = usize::try_from(index) else {
                return false;
            };
            let Ok(to) = usize::try_from(index + delta) else {
                return false;
            };
            if from >= chain.len() || to >= chain.len() || from == to {
                return false;
            }
            chain.swap(from, to);
            true
        });
    }

    pub fn chain_remove(&mut self, audio: bool, index: i32) {
        self.chain_edit(audio, |chain| {
            let Ok(at) = usize::try_from(index) else {
                return false;
            };
            if at >= chain.len() {
                return false;
            }
            chain.remove(at);
            true
        });
    }

    /// One knob of one link, on the echo. `clip_commit` makes it real.
    pub fn chain_set_param(&mut self, audio: bool, index: i32, key: &str, value: f32) {
        if self.selected_parent_id().is_some(){
            if audio||!value.is_finite(){return;}
            self.edit_chain_link(index,|link|{let mut candidate=link.clone();candidate.params.insert(key.into(),f64::from(value));if concat_project::particle_validation::valid(&candidate){*link=candidate;}});
            return;
        }
        let Some(id) = self.sole_selection() else {
            return;
        };
        self.begin_echo();
        let Some(clip) = self.echo_clip_mut(&id) else {
            return;
        };
        let chain = if audio {
            &mut clip.filters
        } else {
            &mut clip.video_effects
        };
        if let Some(entry) = usize::try_from(index).ok().and_then(|i| chain.get_mut(i)) {
            let mut candidate = entry.clone();
            candidate.params.insert(key.to_owned(), f64::from(value));
            if concat_project::particle_validation::valid(&candidate) { *entry = candidate; }
        }
    }

    /// One knob of the colour panel, on the echo. The adjust package joins
    /// the head of the picture's chain the first time a knob moves, so an
    /// untouched clip carries nothing. A wheel's puck and master are knobs
    /// of their own here, `<key>.x`, `<key>.y` and `<key>.m`.
    pub fn adjust_set(&mut self, key: &str, value: f32) {
        let point = self.inspector_key_point().map(|(_, at)| at);
        self.edit_adjust_link(|link| match point {
            // A knob that rides is edited where the playhead is: the value
            // becomes the key there, put on if there was none. Setting the
            // constant under a ride would change nothing on screen.
            Some(at) if link.is_keyed(key) => {
                let ease = ease_before(link.keys_on(key), at);
                link.set_key(key, at, f64::from(value), ease);
            }
            _ => {
                link.params.insert(key.to_owned(), f64::from(value));
            }
        });
    }

    /// One point of one of the colour panel's curves, on the echo: moved,
    /// or put down when `point` is negative.
    pub fn adjust_curve_point(&mut self, key: &str, point: i32, x: f32, y: f32) {
        self.edit_adjust_link(|link| {
            grading::set_curve_point(&mut link.params, key, point, x.into(), y.into());
        });
    }

    /// One point of one of the colour panel's curves taken off, on the echo.
    pub fn adjust_curve_remove(&mut self, key: &str, point: i32) {
        self.edit_adjust_link(|link| grading::remove_curve_point(&mut link.params, key, point));
    }

    /// The selected clip's colour link on the echo, put at the head of the
    /// picture's chain if it is not there yet, handed to `edit`. Nothing
    /// for a clip that is not a picture.
    fn edit_adjust_link(&mut self, edit: impl FnOnce(&mut AppliedFilter)) {
        if self.selected_parent_id().is_some(){
            let Some((group,mut clip))=self.parent_inspector_clip() else{return;};
            let index=clip.video_effects.iter().position(|e|e.id==ADJUST_ID).unwrap_or_else(||{clip.video_effects.insert(0,AppliedFilter::new(ADJUST_ID));0});
            edit(&mut clip.video_effects[index]);self.stage_parent_clip(group,clip);return;
        }
        let Some(id) = self.sole_selection() else {
            return;
        };
        self.begin_echo();
        let Some(clip) = self.echo_clip_mut(&id) else {
            return;
        };
        if !graded(clip.kind) {
            return;
        }
        let entry = match clip
            .video_effects
            .iter()
            .position(|entry| entry.id == ADJUST_ID)
        {
            Some(entry) => entry,
            None => {
                clip.video_effects.insert(0, AppliedFilter::new(ADJUST_ID));
                0
            }
        };
        edit(&mut clip.video_effects[entry]);
    }

    /// One point of a curve of the picture chain's link `index`, on the
    /// echo: moved, or put down when `point` is negative.
    pub fn chain_curve_point(&mut self, index: i32, key: &str, point: i32, x: f32, y: f32) {
        self.edit_chain_link(index, |link| {
            grading::set_curve_point(&mut link.params, key, point, x.into(), y.into());
        });
    }

    /// One point of a curve of the picture chain's link `index` taken off,
    /// on the echo.
    pub fn chain_curve_remove(&mut self, index: i32, key: &str, point: i32) {
        self.edit_chain_link(index, |link| {
            grading::remove_curve_point(&mut link.params, key, point);
        });
    }

    /// A colour knob of the picture chain's link `index`, on the echo:
    /// packed into the knob's number (see `packed`).
    pub fn chain_set_colour(&mut self, index: i32, key: &str, colour: slint::Color) {
        self.edit_chain_link(index, |link| {
            link.params.insert(key.to_owned(), packed(colour));
        });
    }

    /// The picture chain's link `index` of the selected clip, on the echo.
    fn edit_chain_link(&mut self, index: i32, edit: impl FnOnce(&mut AppliedFilter)) {
        if self.selected_parent_id().is_some(){
            let Some((group,mut clip))=self.parent_inspector_clip() else{return;};
            if let Some(link)=usize::try_from(index).ok().and_then(|i|clip.video_effects.get_mut(i)){edit(link);self.stage_parent_clip(group,clip);}
            return;
        }
        let Some(id) = self.sole_selection() else {
            return;
        };
        self.begin_echo();
        let Some(clip) = self.echo_clip_mut(&id) else {
            return;
        };
        if let Some(link) = usize::try_from(index)
            .ok()
            .and_then(|index| clip.video_effects.get_mut(index))
        {
            edit(link);
        }
    }

    /// The colour link of the selected clip - the one the Adjust panel's
    /// keys go on - by index, with the clip and the playhead's place in it.
    /// None when nothing is selected, it is not a picture, or the playhead
    /// is outside it.
    fn adjust_point(&self) -> Option<(Clip, f64, Option<usize>)> {
        let (clip, at) = self.inspector_key_point()?;
        if !graded(clip.kind) {
            return None;
        }
        let entry = clip
            .video_effects
            .iter()
            .position(|entry| entry.id == ADJUST_ID);
        Some((clip, at, entry))
    }

    /// Puts a key on one Adjust knob at the playhead, or takes off the one
    /// there. Like `toggle_key`, the new key holds what the knob is worth
    /// at that instant, so pressing the diamond never moves the picture. A
    /// wheel - named by itself or by one of its own keys - is one knob: its
    /// puck and master are keyed, and unkeyed, together.
    pub fn toggle_adjust_key(&mut self, key: &str) {
        let Some((clip, at, entry)) = self.adjust_point() else {
            return;
        };
        let names = adjust_key_names(key);
        let clip_id = clip.id.clone();
        let Some(entry) = entry else {
            // No colour link yet: one goes on, then the keys on it, as one
            // edit, so an undo takes all of it back.
            let mut effects = clip.video_effects.clone();
            effects.insert(0, AppliedFilter::new(ADJUST_ID));
            let mut commands = vec![Command::UpdateClip {
                clip_id: clip_id.clone(),
                patch: ClipPatch {
                    video_effects: Some(effects),
                    ..ClipPatch::default()
                },
            }];
            commands.extend(names.iter().map(|(name, default)| Command::SetEffectKey {
                clip_id: clip_id.clone(),
                entry: 0,
                key: name.clone(),
                at,
                value: *default,
                ease: model::KeyEase::LINEAR,
            }));
            self.apply_inspector_key_commands(commands,None);
            return;
        };
        let link = &clip.video_effects[entry];
        // The knob is keyed here when its own key - a wheel's master - is.
        let on = names
            .last()
            .is_some_and(|(name, _)| link.key_at(name, at).is_some());
        let mut commands: Vec<Command> = names
            .iter()
            .filter_map(|(name, default)| {
                if on {
                    link.key_at(name, at).map(|_| Command::ClearEffectKey {
                        clip_id: clip_id.clone(),
                        entry,
                        key: name.clone(),
                        at,
                    })
                } else {
                    Some(Command::SetEffectKey {
                        clip_id: clip_id.clone(),
                        entry,
                        key: name.clone(),
                        at,
                        value: link.value_at(name, at, *default),
                        ease: ease_before(link.keys_on(name), at),
                    })
                }
            })
            .collect();
        let command = if commands.len() == 1 {
            commands.remove(0)
        } else {
            Command::Batch { commands }
        };
        self.apply_inspector_key_commands(vec![command],None);
    }

    /// Takes every key off one Adjust knob - a wheel's puck and master
    /// together - leaving it the value it holds.
    pub fn clear_adjust_keys(&mut self, key: &str) {
        let Some((clip, _, Some(entry))) = self.adjust_point() else {
            return;
        };
        let link = &clip.video_effects[entry];
        let mut commands: Vec<Command> = adjust_key_names(key)
            .into_iter()
            .filter(|(name, _)| link.is_keyed(name))
            .map(|(name, _)| Command::ClearEffectKeys {
                clip_id: clip.id.clone(),
                entry,
                key: name,
            })
            .collect();
        match commands.len() {
            0 => {}
            1 => {
                self.apply_inspector_key_commands(vec![commands.remove(0)],None);
            }
            _ => {
                self.apply_inspector_key_commands(commands,None);
            }
        }
    }

    /// Moves the playhead to an Adjust knob's previous (-1) or next (+1) key.
    pub fn step_adjust_key(&mut self, key: &str, delta: i32) {
        let Some((clip, at, Some(entry))) = self.adjust_point() else {
            return;
        };
        let Some((name, _)) = adjust_key_names(key).pop() else {
            return;
        };
        let (prev, next) = clip.video_effects[entry].keys_around(&name, at);
        let Some(target) = (if delta < 0 { prev } else { next }) else {
            return;
        };
        self.seek((clip.start + target * clip.duration) as f32);
    }

    // ── gestures ──

    /// A press resolves the selection before anything moves, so a drag that
    /// starts on an already-selected clip carries the whole set.
    pub fn clip_cancelled(&mut self) {
        // A pending parent property edit is not a timeline drag preview.
        // Preserve it when a selection or drag cancellation discards the echo.
        if self.commit_pending&&self.selected_parent_id().is_some(){self.flush_commit();}
        self.echo=None; self.gesture=Gesture::None; self.drag_request=None;
        self.drag_feedback=Default::default();self.drag_click_deselect=None;self.drag_copy=false;self.drag_copy_held=false;
    }
    pub fn drag_modes_changed(&mut self,ripple:bool,duplicate:bool) {
        if !matches!(self.gesture,Gesture::None) {self.clip_cancelled();}
        self.drag_ripple=ripple;self.drag_duplicate=duplicate;self.spacer_mode=false;
    }

    /// Select persistent group members together. Locks never silently remove
    /// one member from a group movement or deletion.
    fn scoped_group_selection(&self,ids:&[String])->Vec<String>{
        if let Some(group)=&self.compound_edit_scope{concat_project::compound::expand_selection(self.timeline(),group,ids)}
        else{concat_project::drag_edit::expand_groups(self.timeline(),ids)}
    }
    fn scoped_clip(&self,c:&Clip)->bool{self.compound_edit_scope.as_ref().is_none_or(|g|concat_project::compound::contains(c,g))}
    fn scoped_collapsed<'a>(&self,c:&'a Clip)->Option<&'a str>{
        if let Some(group)=&self.compound_edit_scope{concat_project::compound::visible_child(c,group)}
        else{concat_project::drag_edit::visible_compound_group(c)}
    }
    fn open_compound_scope(&mut self,id:&str){
        self.flush_commit();self.clip_cancelled();
        let group=self.clip(id).and_then(|c|self.scoped_collapsed(c).or_else(||if self.compound_edit_scope.is_none(){concat_project::drag_edit::group_of(c)}else{None})).map(str::to_owned);
        if let Some(group)=group{
            self.compound_edit_scope=Some(group);self.selection.clear();self.transition_selected=None;
            if let Some((start,end))=self.compound_view_bounds(){
                self.lanes.scroll_left=start;
                self.seek(self.playhead.clamp(start,end));
            }
            self.notify("Editing compound contents; right-click a child to return",false);
        }
    }
    fn exit_compound_scope(&mut self){
        self.flush_commit();self.clip_cancelled();
        let previous=self.compound_edit_scope.clone();
        let parent=previous.as_ref().and_then(|g|concat_project::compound::nodes(self.timeline()).ok()?.get(g)?.parent_id.clone());
        self.compound_edit_scope=parent;self.selection.clear();self.transition_selected=None;
        // On returning, inspect the just-closed compound if it is a visible
        // collapsed parent in this scope. Never select individual children.
        if let Some(group)=previous{
            let members:Vec<String>=self.timeline().clips.iter().filter(|c|concat_project::compound::contains(c,&group)).map(|c|c.id.clone()).collect();
            if !members.is_empty()&&members.iter().all(|id|self.clip(id).is_some_and(|c|self.scoped_collapsed(c)==Some(group.as_str()))){self.selection=members;}
        }
        if let Some((start,end))=self.compound_view_bounds(){self.lanes.scroll_left=start;self.seek(self.playhead.clamp(start,end));}
    }
    pub fn expand_timeline_groups(&mut self) {
        self.selection=self.scoped_group_selection(&self.selection);
    }
    fn change_clip_group(&mut self,grouped:bool){
        self.clip_cancelled();self.expand_timeline_groups();
        let ids=self.selection.clone();
        if ids.is_empty(){self.notify("Select timeline clips first",true);return;}
        let locked_tracks=self.timeline().tracks.iter().filter(|t|self.locked(&t.id)).map(|t|t.id.clone()).collect();
        self.apply(Command::SetClipGroup{clip_ids:ids,locked_tracks,grouped});
    }
    fn set_compound_collapsed(&mut self,collapsed:bool){
        self.clip_cancelled();
        self.expand_timeline_groups();
        let ids=self.selection.clone();
        if ids.is_empty(){self.notify("Select timeline clips first",true);return;}
        let locked_tracks=self.timeline().tracks.iter().filter(|t|!t.visible||self.locked(&t.id)).map(|t|t.id.clone()).collect();
        self.apply(Command::SetClipGroupCollapsed{clip_ids:ids,locked_tracks,collapsed});
    }
    fn close_all_track_gaps(&mut self,include_start:bool){
        self.clip_cancelled();
        let mut tracks:Vec<_>=self.selection.iter().filter_map(|id|self.clip(id)).map(|c|c.track_id.clone()).collect();
        tracks.sort();tracks.dedup();
        if tracks.len()!=1 {self.notify("Select a clip or clips on one visual track",true);return;}
        let track_id=tracks.remove(0);
        let (_,locked_tracks)=self.edit_scope(&track_id);
        if include_start{self.apply(Command::CloseAllTrackGaps{track_id,locked_tracks});}
        else{self.apply(Command::CloseTrackGaps{track_id,locked_tracks,at:None});}
    }
    pub fn clip_pressed(&mut self, id: &str, additive: bool, edge: i32) {
        let Some(clip) = self.clip(id).cloned() else {
            return;
        };
        if self.locked(&clip.track_id) {
            return;
        }
        // Whatever the inspector still holds for the clip selected until
        // now lands before the selection moves: a commit flushed after the
        // change would look for it on the newly selected clip and lose it.
        self.flush_commit();
        let parent_pressed = self.scoped_collapsed(&clip).is_some();
        // A collapsed rectangle is the parent surface: its trim and
        // transition handles belong to the parent, not its anchor child.
        let surface_id=self.scoped_collapsed(&clip).unwrap_or(id).to_owned();
        if !self.spacer_mode && edge == 2 {
            if let Some(record)=self.parent_transition_for_surface(&surface_id) {
                self.selection.clear();
                self.transition_selected=Some(surface_id);
                self.begin_echo();
                self.gesture=Gesture::ParentTransitionResize{
                    scope_id:record.scope_id,
                    outgoing_id:record.outgoing_id,
                    incoming_id:record.incoming_id,
                    original:record.transition,
                    request:None,
                };
                return;
            }
            if !parent_pressed && let Some(transition)=clip.transition_in.as_ref() {
                self.selection.clear();
                self.transition_selected=Some(id.to_owned());
                self.begin_echo();
                self.gesture=Gesture::TransitionResize{
                    clip:id.to_owned(),
                    original_duration:transition.duration as f32,
                };
                return;
            }
        }
        if parent_pressed && self.spacer_mode {
            self.selection=self.scoped_group_selection(&[id.to_owned()]);
            self.transition_selected=None;
            self.clip_cancelled();
            self.notify("Open compound contents to use Spacer",true);
            return;
        }
        self.transition_selected = None;
        self.drag_request=None; self.drag_feedback=Default::default();
        self.drag_copy=!self.spacer_mode&&(self.drag_duplicate || self.drag_copy_held);
        let already = self.selection.iter().any(|held| held == id);
        self.drag_click_deselect=(already && additive && self.drag_copy).then(||id.to_owned());
        self.selection = if additive {
            if already && self.drag_copy {self.selection.clone()} else if already {
                self.selection
                    .iter()
                    .filter(|held| held.as_str() != id)
                    .cloned()
                    .collect()
            } else {
                let mut next = self.selection.clone();
                next.push(id.to_owned());
                next
            }
        } else if already {
            self.selection.clone()
        } else {
            vec![id.to_owned()]
        };

        let pressed_group=self.scoped_group_selection(&[id.to_owned()]);
        if self.spacer_mode {
            if !clip.kind.is_visual(){self.notify("Spacer starts on a visual clip",true);self.clip_cancelled();return;}
            self.selection=self.timeline().clips.iter().filter(|c|c.track_id==clip.track_id&&c.start>=clip.start-1e-6).map(|c|c.id.clone()).collect();
            self.drag_click_deselect=None;
        } else if additive&&already&&!self.drag_copy {
            self.selection.retain(|held|!pressed_group.contains(held));
        }
        self.expand_timeline_groups();
        if !self.spacer_mode && additive && already && !self.drag_copy {self.clip_cancelled();return;}
        if self.selection.iter().any(|held|self.clip(held).is_some_and(|c|self.locked(&c.track_id))){
            self.notify("A selected group member is on a locked track",true);self.clip_cancelled();return;
        }
        self.begin_echo();
        let parent_group=self.selected_parent_id();
        if !self.spacer_mode && edge >= 0 && (self.selection.len() <= 1 || parent_group.is_some()) {
            let parent_node=parent_group.as_ref().and_then(|group|
                concat_project::compound::nodes(self.timeline()).ok()?.remove(group));
            self.gesture = Gesture::Trim {
                clip: id.to_owned(),
                edge: if edge == 0 { Edge::Start } else { Edge::End },
                start: parent_node.as_ref().map(|node|node.origin).unwrap_or(clip.start),
                duration: parent_node.as_ref().map(|node|node.duration).unwrap_or(clip.duration),
                parent_group,
                request: None,
            };
            return;
        }
        // What moves is what is selected, and nothing else. A detached
        // sound is a clip of its own: it goes where it is dragged, and its
        // picture stays, as any two clips do. It used to travel with its
        // picture, which made Detach a split in name only (#265); the link
        // between them is kept for Reattach, not for the drag.
        let moving = if self.selection.iter().any(|held| held == id) {
            self.selection.clone()
        } else {
            vec![id.to_owned()]
        };
        let origins = moving
            .iter()
            .filter_map(|clip_id| {
                let clip = self.clip(clip_id)?;
                Some(MoveOrigin {
                    clip: clip.id.clone(),
                    start: clip.start as f32,
                    row: self.row_of(&clip.track_id),
                })
            })
            .collect();
        self.gesture = Gesture::Move {
            primary: id.to_owned(),
            origins,
            lanes: self.lane_heights(),
        };
    }

    /// The pointer moved: the echo follows it.
    pub fn clip_dragged(&mut self, seconds: f32, pixels: f32) {
        let mut gesture = std::mem::replace(&mut self.gesture, Gesture::None);
        let mut trim_request=None;
        let mut parent_transition_request=None;
        match &gesture {
            Gesture::Move {
                primary,
                origins,
                lanes,
            } => {
                // Every sample plans against the immutable saved project, never the previous echo.
                self.echo=None;
                self.drag_request=None;
                let Some(anchor)=origins.iter().find(|o|&o.clip==primary) else {self.gesture=gesture;return;};
                if !seconds.is_finite() || !pixels.is_finite() {self.gesture=gesture;self.clip_cancelled();return;}
                let threshold=8.0*self.lanes.seconds_per_pixel;
                let moving:Vec<&str>=origins.iter().map(|o|o.clip.as_str()).collect();
                let selected: HashSet<&str> = moving.iter().copied().collect();
                let edges: Vec<f64> = self.visible_snap_edges(&selected, true).into_iter()
                    .map(|edge| edge + f64::from(seconds)).collect();
                let first=origins.iter().filter_map(|o|self.clip(&o.clip).map(|c|c.start)).fold(f64::INFINITY,f64::min);
                let shift=(f64::from(seconds)+self.snap_shift(&edges,f64::from(threshold),&moving)).max(-first);
                let rows=if self.spacer_mode{0}else{nearest_row(lanes,row_top(lanes,anchor.row)+pixels)-anchor.row};
                let count=self.timeline().tracks.len() as i32;
                let visual_group=origins.iter().any(|o|self.clip(&o.clip).is_some_and(|c|c.kind.is_visual()));
                let mut moves=Vec::new();
                let mut invalid=None;
                for origin in origins {
                    let Some(clip)=self.clip(&origin.clip) else {invalid=Some("A dragged clip no longer exists".to_owned());break;};
                    let row=if visual_group && !clip.kind.is_visual(){origin.row}else{origin.row+rows};
                    if row<0 || row>=count {invalid=Some("Drop outside the available tracks".to_owned());break;}
                    let Some(track)=self.row_track(row) else {invalid=Some("Destination track no longer exists".to_owned());break;};
                    moves.push(ClipMove {clip_id:clip.id.clone(),track_id:track.id.clone(),start:(clip.start+shift).max(0.0)});
                }
                let row=(anchor.row+rows).clamp(0,(count-1).max(0));
                let duration=origins.iter().filter_map(|o|self.clip(&o.clip).map(|c|c.start+c.duration)).fold(first,f64::max)-first;
                self.drag_feedback=crate::ui::DragFeedbackData {active:true,valid:false,start:(first+shift) as f32,duration:duration as f32,row,label:invalid.clone().unwrap_or_default().into()};
                if invalid.is_none() {
                    let request=concat_project::drag_edit::DragRequest {moves,
                        mode:if self.drag_ripple&&!self.spacer_mode {concat_project::drag_edit::DragMode::Ripple}else{concat_project::drag_edit::DragMode::Free},
                        duplicate:self.drag_copy&&!self.spacer_mode,magnetic:self.magnetic()&&!self.spacer_mode,
                        locked_tracks:self.timeline().tracks.iter().filter(|t|self.locked(&t.id)).map(|t|t.id.clone()).collect()};
                    let planned=if let Some(group)=&self.compound_edit_scope{concat_project::compound::plan_drag(self.project(),group,&request)}else{concat_project::drag_edit::plan(self.project(),&request)};
                    match planned {
                        Ok(preview)=>{
                            let fps=self.frame_rate() as f64;
                            self.drag_feedback.valid=true;self.drag_feedback.start=preview.destination_start as f32;
                            self.drag_feedback.label=format!("{}{} · {} · {:.3}s · frame {} · {} downstream shifts",
                                if self.drag_copy {"Copy / "}else{""},if self.spacer_mode {"Spacer"}else if self.drag_ripple {"Ripple"}else{"Free"},self.row_track(row).map(|t|t.id.as_str()).unwrap_or("track"),preview.destination_start,
                                (preview.destination_start*fps).round() as u64,preview.ripple_count).into();
                            self.echo=Some(preview.project);self.drag_request=Some(request);
                        }
                        Err(e)=>{self.drag_feedback.label=e.to_string().into();}
                    }
                }
            }
            Gesture::Trim {clip,edge,start,duration,parent_group,..} => {
                self.echo=None;
                self.drag_feedback=Default::default();
                if seconds.is_finite() {
                    let threshold=8.0*self.lanes.seconds_per_pixel;
                    let boundary=if *edge==Edge::Start{*start}else{*start+*duration};
                    let raw=boundary+f64::from(seconds);
                    let wanted=self.snapped(raw as f32,threshold,clip);
                    let delta=if wanted==raw as f32{f64::from(seconds)}else{f64::from(wanted)-boundary};
                    let command=if let Some(group)=parent_group{
                        let geometry=if *edge==Edge::Start{
                            concat_project::compound::CompoundGeometry{start:f64::from(wanted),duration:*start+*duration-f64::from(wanted)}
                        }else{
                            concat_project::compound::CompoundGeometry{start:*start,duration:f64::from(wanted)-*start}
                        };
                        Command::SetCompoundGeometry{group_id:group.clone(),geometry:Some(geometry),locked_tracks:self.timeline().tracks.iter().filter(|t|!t.visible||self.locked(&t.id)).map(|t|t.id.clone()).collect()}
                    }else{
                        Command::TrimClip{
                            clip_id:clip.clone(),
                            edge:if *edge==Edge::Start{TrimEdge::Start}else{TrimEdge::End},
                            delta,
                            ripple:self.magnetic(),
                        }
                    };
                    // Preview exactly the protected native transaction that
                    // release will submit, including scoped and ripple edits.
                    let mut staged=self.project().clone();
                    let mut mint=concat_project::commands::IdMint::default();
                    mint.adopt_project(&staged);
                    match concat_project::commands::apply(&mut staged,&mut mint,self.protect_tracks(command.clone())){
                        Ok(outcome)=>{
                            if outcome.applied{
                                let follow=if let Some(group)=parent_group{
                                    concat_project::compound::nodes(staged.active()).ok()
                                        .and_then(|mut nodes|nodes.remove(group))
                                        .map(|node|if *edge==Edge::Start{node.origin}else{(node.origin+node.duration-1.0/f64::from(self.frame_rate().max(1.0))).max(node.origin)})
                                }else{
                                    staged.active().clip(clip).map(|c|if *edge==Edge::Start{c.start}else{(c.start+c.duration-1.0/f64::from(self.frame_rate().max(1.0))).max(c.start)})
                                };
                                self.echo=Some(staged);
                                if self.prefs.trim_follow {
                                    if let Some(at)=follow{self.seek(at as f32);}
                                }
                                trim_request=Some(command);
                            }
                        }
                        Err(error)=>{
                            self.drag_feedback.active=true;
                            self.drag_feedback.valid=false;
                            self.drag_feedback.label=error.to_string().into();
                        }
                    }
                }
            }
            Gesture::ParentTransitionResize{scope_id,outgoing_id,incoming_id,original,..}=>{
                self.echo=None;
                self.drag_feedback=Default::default();
                if seconds.is_finite(){
                    let wanted=original.duration+f64::from(seconds);
                    if let Some(duration)=self.parent_transition_duration(
                        scope_id.as_deref(),outgoing_id,incoming_id,wanted
                    ){
                        let mut transition=original.clone();
                        transition.duration=duration;
                        let command=Command::SetParentTransition{
                            scope_id:scope_id.clone(),outgoing_id:outgoing_id.clone(),
                            incoming_id:incoming_id.clone(),transition:Some(transition),
                            locked_tracks:Vec::new(),
                        };
                        let mut staged=self.project().clone();
                        let mut mint=concat_project::commands::IdMint::default();
                        mint.adopt_project(&staged);
                        match concat_project::commands::apply(&mut staged,&mut mint,self.protect_tracks(command.clone())){
                            Ok(outcome) if outcome.applied=>{
                                self.echo=Some(staged);
                                parent_transition_request=Some(command);
                            }
                            Ok(_)=>{}
                            Err(error)=>{
                                self.drag_feedback.active=true;
                                self.drag_feedback.valid=false;
                                self.drag_feedback.label=error.to_string().into();
                            }
                        }
                    }
                }
            }
            Gesture::TransitionResize {
                clip,
                original_duration,
            } => {
                let id = clip.clone();
                let original_duration = *original_duration;
                if let Some(clip_ref) = self.clip(&id).cloned() {
                    let wanted = (original_duration + seconds).max(0.0) as f64;
                    if let Some(duration) = self.transition_duration(&clip_ref, wanted) {
                        if let Some(echo_clip) = self.echo_clip_mut(&id) {
                            if let Some(t) = echo_clip.transition_in.as_mut() {
                                t.duration = duration;
                            }
                        }
                    }
                }
            }
            // A stage gesture is the monitor's; the lanes have nothing to
            // add to it.
            Gesture::None
            | Gesture::StageMove { .. }
            | Gesture::StageScale { .. }
            | Gesture::StageRotate { .. }
            | Gesture::StageStretch { .. }
            | Gesture::TextWidth { .. }
            | Gesture::TextHeight { .. }
            | Gesture::StageMask { .. }
            | Gesture::Paint { .. } => {}
        }
        if let Gesture::Trim{request,..}=&mut gesture{*request=trim_request;}
        if let Gesture::ParentTransitionResize{request,..}=&mut gesture{*request=parent_transition_request;}
        self.gesture = gesture;
    }

    /// The pointer let go: the whole gesture becomes one command.
    pub fn clip_released(&mut self) {
        let gesture = std::mem::replace(&mut self.gesture, Gesture::None);
        let echo=self.echo.clone();
        match gesture {
            Gesture::Move { origins, .. } => {
                self.echo=None;
                let feedback=self.drag_feedback.clone();self.drag_feedback=Default::default();
                if let Some(request)=self.drag_request.take() {
                    let copy=request.duplicate;
                    let revision=self.revision;
                    let created=self.apply(Command::DragClips {request});
                    if self.revision!=revision {
                        if copy {if let Some(id)=created {self.selection=vec![id];self.expand_timeline_groups();}}
                        else {self.selection=origins.iter().filter(|o|self.clip(&o.clip).is_some()).map(|o|o.clip.clone()).collect();}
                    }
                } else if feedback.active {self.notify(feedback.label.as_str(),true);}
                else if let Some(id)=self.drag_click_deselect.take() {let ids=self.scoped_group_selection(&[id]);self.selection.retain(|held|!ids.contains(held));}
                self.drag_copy=false;self.drag_copy_held=false;self.drag_click_deselect=None;
            }
            Gesture::Trim {clip,edge,parent_group,request,..} => {
                self.echo=None;
                let feedback=std::mem::take(&mut self.drag_feedback);
                if let Some(command)=request {
                    match self.apply_result(command){
                        Ok(_) if self.prefs.trim_follow && edge==Edge::Start=>{
                            let start=parent_group.as_ref().and_then(|group|
                                concat_project::compound::nodes(self.timeline()).ok()?.remove(group).map(|node|node.origin))
                                .or_else(||self.clip(&clip).map(|c|c.start));
                            if let Some(start)=start{self.seek(start as f32);}
                        }
                        Ok(_)=>{}
                        Err(error)=>self.notify(&error,true),
                    }
                } else if feedback.active {
                    self.notify(feedback.label.as_str(),true);
                }
            }
            Gesture::ParentTransitionResize{request,..}=>{
                self.echo=None;
                let feedback=std::mem::take(&mut self.drag_feedback);
                if let Some(command)=request{
                    if let Err(error)=self.apply_result(command){self.notify(&error,true);}
                }else if feedback.active{
                    self.notify(feedback.label.as_str(),true);
                }
            }
            Gesture::TransitionResize {
                clip,
                original_duration,
            } => {
                let after = echo.as_ref().and_then(|e|e.active().clip(&clip)).cloned();
                self.echo = None;
                let Some(after) = after else { return };
                let new_duration = after
                    .transition_in
                    .as_ref()
                    .map(|t| t.duration)
                    .unwrap_or(0.0);
                if (new_duration - f64::from(original_duration)).abs() > 1e-4 {
                    self.set_clip_transition_duration(&clip, new_duration);
                }
            }
            Gesture::None => {
                self.echo = None;
            }
            // Not a lane gesture: hand it back untouched, echo and all.
            other @ (Gesture::StageMove { .. }
            | Gesture::StageScale { .. }
            | Gesture::StageRotate { .. }
            | Gesture::StageStretch { .. }
            | Gesture::TextWidth { .. }
            | Gesture::TextHeight { .. }
            | Gesture::StageMask { .. }
            | Gesture::Paint { .. }) => {
                self.gesture = other;
            }
        }
    }

    // ── the inspector ──

    /// One field of the selected clip, on the echo. `clip_commit` turns the
    /// accumulated edits into commands.
    pub fn clip_set(&mut self, field: ClipField, value: f32) {
        if self.selected_parent_id().is_some(){
            let Some((id,mut clip))=self.parent_inspector_clip() else{return;};
            if !value.is_finite(){return;}
            let at=place_in(&clip,self.playhead);let value=f64::from(value);
            match field{
                ClipField::Scale=>write_keyable(&mut clip,model::KeyProperty::Scale,value.clamp(0.05,8.0),at),
                ClipField::OffsetX=>write_keyable(&mut clip,model::KeyProperty::OffsetX,value.clamp(-1.0,1.0),at),
                ClipField::OffsetY=>write_keyable(&mut clip,model::KeyProperty::OffsetY,value.clamp(-1.0,1.0),at),
                ClipField::Rotation=>write_keyable(&mut clip,model::KeyProperty::Rotation,value.clamp(-180.0,180.0),at),
                ClipField::Opacity=>write_keyable(&mut clip,model::KeyProperty::Opacity,value.clamp(0.0,1.0),at),
                ClipField::StretchX=>clip.stretch_x=value.clamp(0.1,10.0),
                ClipField::StretchY=>clip.stretch_y=value.clamp(0.1,10.0),
                ClipField::MaskShape=>{
                    let shape=(value>=0.0).then(||model::MaskShape::ALL.get(value as usize).copied()).flatten();
                    clip.mask=shape.map(|shape|match clip.mask{
                        Some(held) if held.shape==shape=>held,
                        Some(held)=>model::ClipMask{x:held.x,y:held.y,rotation:held.rotation,roundness:held.roundness,feather:held.feather,expansion:held.expansion,opacity:held.opacity,invert:held.invert,..model::ClipMask::of(shape)},
                        None=>model::ClipMask::of(shape)
                    });
                    if clip.mask.is_none(){clip.keys.retain(|k|!k.property.is_mask());}
                },
                ClipField::MaskInvert=>if let Some(mask)=clip.mask.as_mut(){mask.invert=value!=0.0;},
                field if Self::key_property_of(field).is_some_and(|p|p.is_mask())=>{
                    let property=Self::key_property_of(field).unwrap();
                    write_keyable(&mut clip,property,model::ClipMask::clamp(property,value),at);
                },
                _=>return,
            }
            self.stage_parent_clip(id,clip);return;
        }
        let mut ids = self.edit_targets();
        // A batch of sounds takes the level alone; see `batch_volume`.
        let batch_volume = ids.is_empty() && field == ClipField::Volume;
        if batch_volume {
            ids = self.volume_targets();
        }
        if ids.is_empty() {
            return;
        }
        self.commit_targets = ids.clone();
        self.begin_echo();
        let value = f64::from(value);
        // A batch keeps its shape: the knob shows the first clip's value,
        // and what it is turned to is read against that; see `batch_value`.
        let reference = (ids.len() > 1)
            .then(|| relative_property(field))
            .flatten()
            .and_then(|property| {
                self.clip(&ids[0])
                    .map(|clip| shown(clip, property, place_in(clip, self.playhead)))
            });
        for id in ids {
            // The media's tracks, read before the echo is borrowed: a row of
            // the Audio panel's list is a stream index of the file.
            let audio_tracks: Vec<u32> = if field == ClipField::AudioTrack {
                self.clip(&id)
                    .and_then(|clip| self.project().media_by_id(&clip.media_id))
                    .map(|item| item.audio_tracks.iter().map(|track| track.index).collect())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            if field == ClipField::Stabilize
                && value != 0.0
                && let Some(media_id) = self
                    .clip(&id)
                    .filter(|clip| clip.stabilize.is_none())
                    .map(|clip| clip.media_id.clone())
            {
                // Turned on anew: a measurement the app died in is tried
                // again, since the person asked.
                self.stabilize_retry.insert(media_id);
            }
            // Where the playhead sits in the clip: a keyed property is written
            // there, as a key.
            let at = self
                .clip(&id)
                .map(|clip| place_in(clip, self.playhead))
                .unwrap_or(0.0);
            let value = match (reference, relative_property(field)) {
                (Some(reference), Some(property)) => self
                    .clip(&id)
                    .map(|clip| batch_value(field, value, reference, shown(clip, property, at)))
                    .unwrap_or(value),
                _ => value,
            };
            // The clip as the document has it, for a batch level: a drag's
            // every step is read against where it started, not against
            // the last step, so a ride's shape is not worn down on the way.
            let original = batch_volume
                .then(|| {
                    self.session
                        .as_ref()
                        .and_then(|session| session.project().active().clip(&id))
                        .cloned()
                })
                .flatten();
            let Some(clip) = self.echo_clip_mut(&id) else {
                continue;
            };
            if let Some(original) = original {
                crate::batch_volume::set_level(clip, &original, value, at);
                continue;
            }
            let text = clip.text.get_or_insert_with(TextStyle::default);
            match field {
                ClipField::Scale => {
                    write_keyable(clip, model::KeyProperty::Scale, value.clamp(0.05, 8.0), at)
                }
                ClipField::AudioTrack => {
                    // The first row is the file's default and is stored as such,
                    // so a clip on the first track saves as every clip did before
                    // there were tracks to choose.
                    let row = value.max(0.0) as usize;
                    clip.audio_stream = (row > 0).then(|| audio_tracks.get(row).copied()).flatten();
                }
                ClipField::StretchX => clip.stretch_x = value.clamp(0.1, 10.0),
                ClipField::StretchY => clip.stretch_y = value.clamp(0.1, 10.0),
                ClipField::OffsetX => write_keyable(
                    clip,
                    model::KeyProperty::OffsetX,
                    value.clamp(-1.0, 1.0),
                    at,
                ),
                ClipField::OffsetY => write_keyable(
                    clip,
                    model::KeyProperty::OffsetY,
                    value.clamp(-1.0, 1.0),
                    at,
                ),
                ClipField::Rotation => write_keyable(
                    clip,
                    model::KeyProperty::Rotation,
                    value.clamp(-180.0, 180.0),
                    at,
                ),
                ClipField::Opacity => {
                    write_keyable(clip, model::KeyProperty::Opacity, value.clamp(0.0, 1.0), at)
                }
                ClipField::CutoutFeather => {
                    clip.cutout.get_or_insert_with(model::Cutout::auto).feather =
                        value.clamp(0.0, model::MAX_FEATHER);
                }
                // Only footage has a camera to steady.
                ClipField::Stabilize => {
                    clip.stabilize = (value != 0.0 && clip.kind == model::ClipKind::Video)
                        .then(|| clip.stabilize.unwrap_or_default());
                }
                ClipField::StabilizeSmoothness => {
                    if let Some(stabilize) = clip.stabilize.as_mut() {
                        stabilize.smoothness = value.clamp(0.0, 1.0);
                    }
                }
                ClipField::StabilizeMaxZoom => {
                    if let Some(stabilize) = clip.stabilize.as_mut() {
                        stabilize.max_zoom = value.clamp(1.0, model::MAX_STABILIZE_ZOOM);
                    }
                }
                ClipField::StabilizeTripod => {
                    if let Some(stabilize) = clip.stabilize.as_mut() {
                        stabilize.tripod = value != 0.0;
                    }
                }
                // The shape's place in the picker, or below zero for none.
                // A new shape keeps where the mask was, its turn, softness
                // and invert, and takes the new shape's own size.
                ClipField::MaskShape => {
                    let shape = (value >= 0.0)
                        .then(|| model::MaskShape::ALL.get(value as usize).copied())
                        .flatten();
                    clip.mask = shape.map(|shape| match clip.mask {
                        Some(held) if held.shape == shape => held,
                        Some(held) => model::ClipMask {
                            x: held.x,
                            y: held.y,
                            rotation: held.rotation,
                            roundness: held.roundness,
                            feather: held.feather,
                            expansion: held.expansion,
                            opacity: held.opacity,
                            invert: held.invert,
                            ..model::ClipMask::of(shape)
                        },
                        None => model::ClipMask::of(shape),
                    });
                }
                ClipField::MaskInvert => {
                    if let Some(mask) = clip.mask.as_mut() {
                        mask.invert = value != 0.0;
                    }
                }
                ClipField::MaskX
                | ClipField::MaskY
                | ClipField::MaskWidth
                | ClipField::MaskHeight
                | ClipField::MaskRotation
                | ClipField::MaskRoundness
                | ClipField::MaskFeather
                | ClipField::MaskExpansion
                | ClipField::MaskOpacity => {
                    if let Some(property) = Self::key_property_of(field) {
                        write_keyable(clip, property, model::ClipMask::clamp(property, value), at);
                    }
                }
                ClipField::Volume => {
                    write_keyable(clip, model::KeyProperty::Volume, value.max(0.0), at)
                }
                ClipField::Speed => {
                    let speed = value.clamp(0.0625, 16.0);
                    clip.duration =
                        (clip.duration * clip.speed / speed).max(f64::from(MIN_DURATION));
                    clip.speed = speed;
                }
                ClipField::PreservePitch => clip.preserve_pitch = value != 0.0,
                ClipField::FlipH => clip.flip_h = value != 0.0,
                ClipField::FlipV => clip.flip_v = value != 0.0,
                ClipField::Blend => {
                    let mode = concat_core::Blend::ALL
                        .get(value.max(0.0) as usize)
                        .copied()
                        .unwrap_or_default();
                    clip.blend = if mode == concat_core::Blend::Normal {
                        String::new()
                    } else {
                        mode.name().to_owned()
                    };
                }
                ClipField::CropLeft
                | ClipField::CropTop
                | ClipField::CropRight
                | ClipField::CropBottom => {
                    let mut crop = clip.crop.unwrap_or_default();
                    let edge = match field {
                        ClipField::CropLeft => &mut crop.left,
                        ClipField::CropTop => &mut crop.top,
                        ClipField::CropRight => &mut crop.right,
                        _ => &mut crop.bottom,
                    };
                    *edge = value.clamp(0.0, 0.9);
                    let crop = crop.tidy();
                    clip.crop = (!crop.is_none()).then_some(crop);
                }
                ClipField::FadeIn => clip.fade_in = value.clamp(0.0, clip.duration / 2.0),
                ClipField::FadeOut => clip.fade_out = value.clamp(0.0, clip.duration / 2.0),
                ClipField::FontSize => text.font_size = value.clamp(0.01, 0.5),
                ClipField::FontWeight => text.font_weight = value.clamp(100.0, 900.0),
                ClipField::Italic => text.italic = value != 0.0,
                ClipField::TextOpacity => text.opacity = value.clamp(0.0, 1.0),
                ClipField::Align => {
                    text.align = match value as i32 {
                        0 => TextAlign::Left,
                        2 => TextAlign::Right,
                        _ => TextAlign::Center,
                    }
                }
                ClipField::StrokeWidth => text.stroke_width = value.clamp(0.0, 0.15),
                ClipField::Shadow => text.shadow = value != 0.0,
                ClipField::LineHeight => text.line_height = value.clamp(0.7, 2.5),
                ClipField::Tracking => text.tracking = value.clamp(-0.05, 0.3),
                ClipField::TextWidth => text.max_width = value.clamp(0.0, 2.0),
                ClipField::TextHeight => text.max_height = value.clamp(0.0, 2.0),
                // The stroke's opacity is its colour's alpha; see `hex_rgba`.
                ClipField::StrokeOpacity => {
                    let edge = colour_of(&text.stroke_color);
                    text.stroke_color = hex_rgba(slint::Color::from_argb_u8(
                        (value.clamp(0.0, 1.0) * 255.0).round() as u8,
                        edge.red(),
                        edge.green(),
                        edge.blue(),
                    ));
                }
                // The background's opacity is its colour's alpha the same way.
                // Never zero from the dial: fully transparent is how "no
                // background" is stored, and the switch is what takes it away.
                ClipField::BackgroundOpacity => {
                    let plate = colour_of(&text.background);
                    text.background = hex_with_alpha(slint::Color::from_argb_u8(
                        (value.clamp(0.01, 1.0) * 255.0).round() as u8,
                        plate.red(),
                        plate.green(),
                        plate.blue(),
                    ));
                }
                ClipField::BackgroundRadius => text.background_radius = value.clamp(0.0, 0.2),
                ClipField::BackgroundPaddingX => {
                    text.background_padding_x = value.clamp(0.0, 0.5);
                }
                ClipField::BackgroundPaddingY => {
                    text.background_padding_y = value.clamp(0.0, 0.5);
                }
                ClipField::DecorationKind => { text.decoration.get_or_insert_with(model::TextAccent::default).kind = value.round().clamp(0.0,3.0) as u8; }
                ClipField::DecorationWidth => { text.decoration.get_or_insert_with(model::TextAccent::default).width = value.clamp(0.01,1.0); }
                ClipField::DecorationHeight => { text.decoration.get_or_insert_with(model::TextAccent::default).height = value.clamp(0.002,1.0); }
                ClipField::DecorationSpacing => { text.decoration.get_or_insert_with(model::TextAccent::default).spacing = value.clamp(0.0,0.2); }
                ClipField::DecorationOffsetX => { text.decoration.get_or_insert_with(model::TextAccent::default).offset_x = value.clamp(-0.5,0.5); }
                ClipField::DecorationOffsetY => { text.decoration.get_or_insert_with(model::TextAccent::default).offset_y = value.clamp(-0.5,0.5); }
                ClipField::DecorationOpacity => { text.decoration.get_or_insert_with(model::TextAccent::default).opacity = value.clamp(0.0,1.0); }
                ClipField::DecorationFeather => { text.decoration.get_or_insert_with(model::TextAccent::default).feather = value.clamp(0.0,1.0); }
                ClipField::BackdropKind => { text.backdrop.get_or_insert_with(model::TextAccent::backdrop).kind = value.round().clamp(0.0,3.0) as u8; }
                ClipField::BackdropWidth => { text.backdrop.get_or_insert_with(model::TextAccent::backdrop).width = value.clamp(0.01,1.0); }
                ClipField::BackdropHeight => { text.backdrop.get_or_insert_with(model::TextAccent::backdrop).height = value.clamp(0.002,1.0); }
                ClipField::BackdropSpacing => { text.backdrop.get_or_insert_with(model::TextAccent::backdrop).spacing = value.clamp(0.0,0.2); }
                ClipField::BackdropOffsetX => { text.backdrop.get_or_insert_with(model::TextAccent::backdrop).offset_x = value.clamp(-0.5,0.5); }
                ClipField::BackdropOffsetY => { text.backdrop.get_or_insert_with(model::TextAccent::backdrop).offset_y = value.clamp(-0.5,0.5); }
                ClipField::BackdropOpacity => { text.backdrop.get_or_insert_with(model::TextAccent::backdrop).opacity = value.clamp(0.0,1.0); }
                ClipField::BackdropFeather => { text.backdrop.get_or_insert_with(model::TextAccent::backdrop).feather = value.clamp(0.0,1.0); }
            }
            // A media clip has no text; the placeholder must not linger.
            if clip.kind != model::ClipKind::Text {
                clip.text = None;
            }
        }
    }

    pub fn clip_set_text(&mut self, field: ClipTextField, value: &str) {
        let ids = self.edit_targets();
        if ids.is_empty() {
            return;
        }
        // The words are each title's own: a batch is styled together, never
        // made to say the same thing.
        if field == ClipTextField::Content && ids.len() > 1 {
            return;
        }
        // One of the app's own fonts goes on the project before the title
        // is set in it, as a command of its own: the painter reads the
        // project's fonts, and the echo below is not the project.
        if field == ClipTextField::FontFamily {
            self.ensure_font(value);
        }
        self.commit_targets = ids.clone();
        self.begin_echo();
        for id in ids {
            let Some(clip) = self.echo_clip_mut(&id) else {
                continue;
            };
            if clip.kind != model::ClipKind::Text {
                continue;
            }
            let text = clip.text.get_or_insert_with(TextStyle::default);
            match field {
                ClipTextField::Content => {
                    text.content = value.to_owned();
                    let first = value.lines().next().unwrap_or("").trim().to_owned();
                    clip.name = if first.is_empty() {
                        "Title".into()
                    } else {
                        first
                    };
                }
                ClipTextField::FontFamily => text.font_family = value.to_owned(),
                _ => {}
            }
        }
        // The words are on the echo now; show them. A title being typed is
        // painted in memory at the monitor's size, the way a grip drag is,
        // so the picture keeps up with the keystrokes while the commit
        // still lands once, on the way out of the field.
        //
        // Pending from the first keystroke, not from the field's blur: the
        // echo is dropped by anything that changes the edit - a press on a
        // clip, an undo, a command from the menu - and `flush_commit` only
        // lands what is pending. Words typed and not yet blurred were on
        // the echo alone, and went with it. Nothing starts the timer here;
        // the blur does, and a flush before then lands them too.
        self.commit_pending = true;
        self.request_preview();
    }

    // ── fonts ──

    /// The families a title can be set in, in the order the picker shows
    /// them: the bundled face; then the user's own - the project's fonts
    /// and the app's installed ones, once each, in alphabetical order; then
    /// the system's, likewise, less any already listed.
    pub fn font_families(&self) -> Vec<String> {
        let mut out = vec![concat_text::BUNDLED_FAMILY.to_owned()];
        let mut own: Vec<String> = self
            .installed_fonts
            .iter()
            .map(|(family, _)| family.clone())
            .chain(
                self.session
                    .as_ref()
                    .map(|session| session.project().fonts.clone())
                    .unwrap_or_default()
                    .into_iter()
                    .map(|font| font.family),
            )
            .filter(|family| !family.is_empty())
            .collect();
        own.sort_by_cached_key(|family| family.to_lowercase());
        own.dedup();
        let mut held: std::collections::HashSet<String> = out
            .iter()
            .map(|family| family.to_ascii_lowercase())
            .collect();
        for family in own.into_iter().chain(self.system_fonts.iter().cloned()) {
            if held.insert(family.to_ascii_lowercase()) {
                out.push(family);
            }
        }
        out
    }

    /// What [`Studio::font_families`] is made of, hashed: the same number
    /// for the same list, without building it.
    fn fonts_fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.installed_fonts.hash(&mut hasher);
        if let Some(session) = &self.session {
            for font in &session.project().fonts {
                font.family.hash(&mut hasher);
            }
        }
        self.system_fonts.hash(&mut hasher);
        hasher.finish()
    }

    /// The machine's families have been read; see `system_fonts`.
    pub fn system_fonts_known(&mut self, families: Vec<String>) {
        self.system_fonts = families;
    }

    /// Font files the user picked: each is copied to the app's own folder,
    /// so it is there next session and for every project, and registered
    /// on this project; the selected title is set in the first of them.
    pub fn import_fonts(&mut self, paths: Vec<std::path::PathBuf>) {
        log::info!("fonts: importing {} file(s)", paths.len());
        let mut first: Option<String> = None;
        for path in paths {
            let families = concat_text::families_in(&path);
            if families.is_empty() {
                self.notify(&tf("studio.notAFont", &[&path.display()]), true);
                continue;
            }
            let Some(installed) = presets::install_font_file(&self.host.dirs, &path) else {
                self.notify(&tf("studio.notAFont", &[&path.display()]), true);
                continue;
            };
            let file = installed.to_string_lossy().into_owned();
            for family in families {
                if !self.installed_fonts.iter().any(|(held, _)| *held == family) {
                    self.installed_fonts.push((family.clone(), file.clone()));
                }
                self.ensure_font(&family);
                first.get_or_insert(family);
            }
        }
        if let Some(family) = first {
            self.notify(&tf("studio.fontImported", &[&family]), false);
            if self.sole_selection().is_some() {
                self.clip_set_text(ClipTextField::FontFamily, &family);
                self.clip_commit();
            }
        }
    }

    /// Registers the file behind one of the app's installed families on the
    /// project, once, so the painter - which reads a project's fonts and
    /// the system's, and nothing else - finds it. Nothing for a family the
    /// project already carries, or one that is not the app's to register.
    fn ensure_font(&mut self, family: &str) {
        let family = family.trim().trim_matches('"');
        let carried = self.session.as_ref().is_some_and(|session| {
            session
                .project()
                .fonts
                .iter()
                .any(|font| font.family == family)
        });
        if carried {
            return;
        }
        let Some((_, path)) = self.installed_fonts.iter().find(|(held, _)| held == family) else {
            return;
        };
        let (family, path) = (family.to_owned(), path.clone());
        self.apply(Command::AddFont { family, path });
    }

    pub fn clip_set_colour(&mut self, field: ClipTextField, value: slint::Color) {
        let ids = self.edit_targets();
        if ids.is_empty() {
            return;
        }
        self.commit_targets = ids.clone();
        self.begin_echo();
        for id in ids {
            let Some(clip) = self.echo_clip_mut(&id) else {
                continue;
            };
            if clip.kind != model::ClipKind::Text {
                continue;
            }
            let text = clip.text.get_or_insert_with(TextStyle::default);
            match field {
                ClipTextField::Color => text.color = hex_of(value),
                ClipTextField::StrokeColor => text.stroke_color = hex_rgba(value),
                ClipTextField::Background => text.background = hex_with_alpha(value),
                ClipTextField::DecorationColor => text.decoration.get_or_insert_with(model::TextAccent::default).color=hex_rgba(value),
                ClipTextField::BackdropColor => text.backdrop.get_or_insert_with(model::TextAccent::backdrop).color=hex_rgba(value),
                _ => {}
            }
        }
    }

    /// The selected title's look becomes the one new titles start from,
    /// and the one generated captions are set in: its family, weight,
    /// colours, stroke, shadow and background, never its words. Kept in
    /// the preferences, so it outlives the project.
    /// https://github.com/jub0t/Concat/issues/224
    pub fn use_title_style_for_new(&mut self) {
        let Some(mut style) = self
            .edit_targets()
            .first()
            .and_then(|id| self.clip(id))
            .filter(|clip| clip.kind == model::ClipKind::Text)
            .and_then(|clip| clip.text.clone())
        else {
            return;
        };
        style.content.clear();
        self.prefs.title_style = Some(style);
        self.prefs.save(&self.host.dirs);
        self.notify(&t("textPanel.newTitlesUseThisStyle"), false);
    }

    /// The inspector's gesture is over: what differs between the echo and
    /// the session becomes commands, as one batch.
    /// An inspector control changed something on the echo and wants it
    /// committed. Held, not applied: a knob commits on every move, and the
    /// command, the mix and the publish happen once the moves pause. The
    /// monitor follows the echo in the meantime.
    pub fn clip_commit(&mut self) {
        self.commit_pending = true;
        self.request_preview();
        self.commit_timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(120),
            || {
                crate::host::Shell::with(|shell, app| {
                    shell.studio.borrow_mut().flush_commit();
                    shell.studio.borrow().publish(&app, &shell.models);
                });
            },
        );
    }

    /// Lands the held commit now, if there is one. Called before anything
    /// that would drop the echo it lives on - a command from elsewhere, an
    /// undo, a gesture on the lanes or the stage.
    pub fn flush_commit(&mut self) {
        if !self.commit_pending {
            return;
        }
        self.commit_pending = false;
        self.commit_timer.stop();
        self.commit_now();
    }

    fn commit_now(&mut self) {
        // The clips the echo was written for, whatever is selected now; see
        // `commit_targets`. The selection is the fallback for a commit asked
        // for with nothing written, which has nothing to land anyway.
        let mut ids = std::mem::take(&mut self.commit_targets);
        if ids.is_empty() {
            ids = self.sole_selection().into_iter().collect();
        }
        let Some(echo) = self.echo.take() else {
            return;
        };
        // Parent appearance is staged in timeline extra, not child fields.
        let parent_change=self.session.as_ref().and_then(|session|{
            let before=concat_project::compound::parent_styles(session.project().active()).ok()?;
            let after=concat_project::compound::parent_styles(echo.active()).ok()?;
            let id=after.keys().chain(before.keys()).find(|id|before.get(*id)!=after.get(*id))?.clone();
            Some((id.clone(),after.get(&id).cloned()))
        });
        if let Some((group_id,style))=parent_change{
            let locked_tracks=self.timeline().tracks.iter().filter(|t|!t.visible||self.locked(&t.id)).map(|t|t.id.clone()).collect();
            let key=format!("compound-style:{group_id}");
            let now=std::time::Instant::now();
            let continues=self.last_commit.as_ref().is_some_and(|(last,at)|last==&key&&now.duration_since(*at).as_millis()<900);
            if !continues && let Some(session)=self.session.as_mut(){session.end_gesture();}
            self.apply_within(&key,Command::SetCompoundStyle{group_id,style,locked_tracks});
            self.last_commit=Some((key,now));return;
        }
        let mut commands = Vec::new();
        for id in &ids {
            let (Some(after), Some(before)) = (
                echo.active().clip(id),
                self.session
                    .as_ref()
                    .and_then(|session| session.project().active().clip(id)),
            ) else {
                continue;
            };
            commands.extend(clip_commands(id, before, after));
        }
        if commands.is_empty() {
            return;
        }
        // One undo step per gesture, not per pointer move: a commit that
        // changes the same things on the same clips as the last, within a
        // moment of it, folds into the last one's step. The editor does the
        // folding; this decides when a pause is long enough to be a new
        // gesture on the same knob.
        let key = format!("{}:{}", ids.join("+"), commit_key(&commands));
        let now = std::time::Instant::now();
        let continues = self
            .last_commit
            .as_ref()
            .is_some_and(|(last, at)| *last == key && now.duration_since(*at).as_millis() < 900);
        if !continues && let Some(session) = self.session.as_mut() {
            session.end_gesture();
        }
        let command = match commands.len() {
            1 => commands.remove(0),
            _ => Command::Batch { commands },
        };
        self.apply_within(&key, command);
        self.last_commit = Some((key, now));
    }

    // ── the stage ──
    //
    // The monitor as a place to edit, not only to look: the pictures under
    // the playhead can be grabbed, slid, scaled and turned where they are
    // drawn. The same echo-then-command shape as the lanes and the
    // inspector, with one difference: the echo is composited too, so the
    // frame follows the pointer and not only the outline does.

    /// Where `clip` lands in the output frame. The compositor's own rule —
    /// contain-fitted, then the transform — restated in fractions.
    pub fn footprint(&self, clip: &Clip) -> Footprint {
        let (width, height) = self.output_size();
        let (width, height) = (f64::from(width.max(1)), f64::from(height.max(1)));
        let painted = matches!(clip.kind, model::ClipKind::Text | model::ClipKind::Shape)
            .then(|| self.title_blocks.get(&clip.id).copied())
            .flatten();
        let (w, h) = if let Some(((bw, bh), _)) = painted {
            // The painter said how big the block came out.
            (
                f64::from(bw) * clip.scale / width,
                f64::from(bh) * clip.scale / height,
            )
        } else if clip.kind == model::ClipKind::Text {
            // Not painted yet: a reading of the style until it is. An em is
            // `font_size` of the frame's height, a glyph runs about six
            // tenths of one, and a little air is left around the block the
            // way the plate would.
            let text = clip.text.clone().unwrap_or_default();
            let lines: Vec<&str> = text.content.lines().collect();
            let rows = lines.len().max(1) as f64;
            let longest = lines
                .iter()
                .map(|line| line.chars().count())
                .max()
                .unwrap_or(0)
                .max(1) as f64;
            let em = text.font_size.max(0.005) * height;
            let glyph = 0.6 * em + text.tracking * height;
            (
                (longest * glyph + 0.6 * em) * clip.scale / width,
                (rows * em * text.line_height.max(0.5) + 0.5 * em) * clip.scale / height,
            )
        } else if clip.kind == model::ClipKind::Shape {
            // Not painted yet: the figure's box from its style, the way the
            // painter sizes it, until the painter says.
            let shape = clip.shape.clone().unwrap_or_default();
            let side = shape.size.clamp(0.01, 2.0) * height;
            let (w, h) = match shape.kind {
                model::ShapeKind::Square | model::ShapeKind::Circle => (side, side),
                model::ShapeKind::Triangle => (side, side * 0.866),
                model::ShapeKind::Parallelogram | model::ShapeKind::Trapezoid => (side, side * 0.6),
                model::ShapeKind::Line => (side, shape.stroke_width * height),
                model::ShapeKind::Arrow => (side, (shape.stroke_width * 4.0).max(0.18) * side),
            };
            (w * clip.scale / width, h * clip.scale / height)
        } else {
            let media = self.project().media_by_id(&clip.media_id);
            let source = media
                .and_then(|item| Some((item.width?, item.height?)))
                .filter(|(w, h)| *w > 0 && *h > 0)
                .map(|(w, h)| (f64::from(w), f64::from(h)))
                // What is left after the crop is what gets fitted.
                .map(|(w, h)| match clip.crop {
                    Some(crop) => (
                        w * (1.0 - crop.left - crop.right).max(0.1),
                        h * (1.0 - crop.top - crop.bottom).max(0.1),
                    ),
                    None => (w, h),
                });
            match source {
                Some((sw, sh)) => {
                    let fit = (width / sw).min(height / sh);
                    (
                        sw * fit * clip.scale / width,
                        sh * fit * clip.scale / height,
                    )
                }
                // Dimensions never learnt: the frame's own shape, which is
                // what the compositor falls back to as well.
                None => (clip.scale, clip.scale),
            }
        };
        // Then pulled along each axis, as the compositor pulls it - a
        // picture, that is. A title's box is its style's, and the compositor
        // never stretches one; see titles.rs.
        // https://github.com/jub0t/Concat/issues/119
        let (w, h) = if clip.kind == model::ClipKind::Text {
            (w, h)
        } else {
            (w * clip.stretch_x, h * clip.stretch_y)
        };
        // The placement at the playhead: the clip's own, or its ride's
        // where a property is keyed, so the box follows the keys.
        let at = place_in(clip, self.playhead);
        let base = concat_core::timeline::Transform {
            scale: shown(clip, model::KeyProperty::Scale, at),
            offset_x: shown(clip, model::KeyProperty::OffsetX, at),
            offset_y: shown(clip, model::KeyProperty::OffsetY, at),
            rotation: shown(clip, model::KeyProperty::Rotation, at),
            stretch_x: clip.stretch_x,
            stretch_y: clip.stretch_y,
        };
        let placed = base;
        let factor = placed.scale / clip.scale.max(1e-6);
        // A title anchored on an edge paints its block beside the clip's
        // position, not on it; the box goes where the block is. The offset
        // is canvas pixels, so it scales, stretches and turns with the clip
        // before it becomes a fraction of the frame.
        let (ax, ay) = match painted {
            Some((_, (dx, dy))) if dx != 0 || dy != 0 => {
                let px = f64::from(dx) * placed.scale * clip.stretch_x;
                let py = f64::from(dy) * placed.scale * clip.stretch_y;
                let (sin, cos) = placed.rotation.to_radians().sin_cos();
                (
                    (px * cos - py * sin) / width,
                    (px * sin + py * cos) / height,
                )
            }
            _ => (0.0, 0.0),
        };
        Footprint {
            cx: 0.5 + placed.offset_x + ax,
            cy: 0.5 + placed.offset_y + ay,
            w: w * factor,
            h: h * factor,
            rotation: placed.rotation,
        }
    }

    /// The pictures under the playhead on lanes that are showing, bottom of
    /// the stack first — the order the compositor lays them down, and the
    /// order the overlay draws them in.
    fn stage_clips(&self) -> Vec<&Clip> {
        let timeline = self.timeline();
        let playhead = f64::from(self.playhead);
        let showing: HashSet<&str> = timeline
            .tracks
            .iter()
            .filter(|track| track.visible)
            .map(|track| track.id.as_str())
            .collect();
        let mut clips: Vec<&Clip> = timeline
            .clips
            .iter()
            .map(|clip| clip.as_ref())
            .filter(|clip| {
                (clip.kind.is_visual()
                    || matches!(clip.kind, model::ClipKind::Text | model::ClipKind::Shape))
                    && showing.contains(clip.track_id.as_str())
                    && clip.start <= playhead
                    && playhead < clip.start + clip.duration
            })
            .collect();
        // Rows count from the top; the bottom of the stack is the highest.
        clips.sort_by_key(|clip| std::cmp::Reverse(self.row_of(&clip.track_id)));
        clips
    }

    pub fn stage_items(&self) -> Vec<StageItemData> {
        self.stage_clips()
            .into_iter()
            .map(|clip| {
                let footprint = self.footprint(clip);
                let selected = self.selection.iter().any(|id| id == &clip.id);
                let mut item = StageItemData {
                    id: clip.id.as_str().into(),
                    kind: kind_of(clip),
                    selected,
                    cx: footprint.cx as f32,
                    cy: footprint.cy as f32,
                    w: footprint.w as f32,
                    h: footprint.h as f32,
                    rotation: footprint.rotation as f32,
                    scale: clip.scale as f32,
                    mask: -1,
                    ..Default::default()
                };
                // The mask's outline and grips, on the one clip selected.
                if selected
                    && self.selection.len() == 1
                    && let Some(frame) = self.mask_frame(clip)
                {
                    let grips = frame.grips().map(|grip| frame.fraction(grip));
                    item.mask = model::MaskShape::ALL
                        .iter()
                        .position(|shape| *shape == frame.mask.shape)
                        .map_or(-1, |index| index as i32);
                    item.mask_path = frame.outline().into();
                    (item.mask_cx, item.mask_cy) = grips[0];
                    (item.mask_wx, item.mask_wy) = grips[1];
                    (item.mask_hx, item.mask_hy) = grips[2];
                    (item.mask_kx, item.mask_ky) = grips[3];
                    (item.mask_rx, item.mask_ry) = grips[4];
                    (item.mask_fx, item.mask_fy) = grips[5];
                }
                item
            })
            .collect()
    }

    /// The clip's mask placed in the frame at the playhead, its keyed
    /// numbers at their ride's values; None for a clip with no mask or one
    /// that is not a picture.
    fn mask_frame(&self, clip: &Clip) -> Option<MaskFrame> {
        let held = clip.mask.filter(|_| clip.kind.is_visual() || matches!(clip.kind, model::ClipKind::Text | model::ClipKind::Shape))?;
        let at = place_in(clip, self.playhead);
        let mut mask = held;
        for property in model::KeyProperty::MASK {
            mask.set(property, shown(clip, property, at));
        }
        Some(MaskFrame::new(
            mask,
            &self.footprint(clip),
            self.output_size(),
            (clip.stretch_x, clip.stretch_y),
        ))
    }

    /// The topmost picture under a frame point, skipping locked lanes the
    /// way a press on the lanes does.
    fn stage_hit(&self, x: f64, y: f64) -> Option<String> {
        let frame = self.output_size();
        self.stage_clips()
            .into_iter()
            .rev()
            .filter(|clip| !self.locked(&clip.track_id))
            .find(|clip| self.footprint(clip).contains(x, y, frame))
            .map(|clip| clip.id.clone())
    }

    /// A press on the stage floor: resolve the selection, then arm a move
    /// of everything selected that is under the playhead. Empty stage
    /// clears the selection, as an empty lane does.
    pub fn stage_pressed(&mut self, x: f32, y: f32, additive: bool) {
        if let Some(clip) = self.paint_target() {
            let point = self.stage_to_source(&clip, f64::from(x), f64::from(y));
            self.gesture = Gesture::Paint {
                clip: clip.id.clone(),
                tool: BRUSHES[self.brush.min(BRUSHES.len() - 1)],
                size: self.brush_size,
                at: self.source_at_playhead(&clip),
                points: vec![point],
                screen: vec![(x, y)],
            };
            return;
        }
        let (x, y) = (f64::from(x), f64::from(y));
        // As on the lanes: what the inspector holds for the current
        // selection lands before the selection changes under it - and a
        // press on the floor, which clears it, is the commonest way out of
        // a title's text field.
        self.flush_commit();
        let Some(id) = self.stage_hit(x, y) else {
            if !additive {
                self.selection.clear();
                self.transition_selected = None;
            }
            self.gesture = Gesture::None;
            return;
        };
        let already = self.selection.iter().any(|held| held == &id);
        if additive {
            if already {
                self.selection.retain(|held| held != &id);
            } else {
                self.selection.push(id.clone());
            }
        } else if !already {
            self.selection = vec![id.clone()];
        }
        if !self.selection.iter().any(|held| held == &id) {
            self.gesture = Gesture::None;
            return;
        }
        let origins: Vec<StageOrigin> = self
            .stage_clips()
            .into_iter()
            .filter(|clip| {
                self.selection.iter().any(|held| held == &clip.id) && !self.locked(&clip.track_id)
            })
            .map(|clip| {
                // A keyed clip is dragged from where its ride has it at
                // the playhead, not from a constant nothing shows.
                let at = place_in(clip, self.playhead);
                StageOrigin {
                    clip: clip.id.clone(),
                    offset_x: shown(clip, model::KeyProperty::OffsetX, at),
                    offset_y: shown(clip, model::KeyProperty::OffsetY, at),
                }
            })
            .collect();
        self.begin_echo();
        self.stage_guides.clear();
        self.gesture = Gesture::StageMove {
            primary: id,
            origins,
            from: (x, y),
        };
    }

    /// Where a picture's bounds pull to on one axis. Every candidate is a
    /// feature of the moving picture — an edge or the centre — against a
    /// target — the frame's edges and centre, and every other picture's —
    /// and the nearest pair inside `pull` wins. Returns the shift that lands
    /// it and the target's position, for the guide.
    fn stage_snap(features: [f64; 3], targets: &[f64], pull: f64) -> Option<(f64, f64)> {
        let mut best: Option<(f64, f64)> = None;
        for feature in features {
            for &target in targets {
                let shift = target - feature;
                if shift.abs() < pull && best.is_none_or(|(held, _)| shift.abs() < held.abs()) {
                    best = Some((shift, target));
                }
            }
        }
        best
    }

    /// A press on a grip of `id`'s box: a corner scales, the handle above
    /// turns. Both work about the picture's centre, in frame pixels.
    pub fn stage_grip_pressed(&mut self, id: &str, grip: i32, x: f32, y: f32) {
        let Some(clip) = self.clip(id).cloned() else {
            return;
        };
        if self.locked(&clip.track_id) {
            return;
        }
        let (width, height) = self.output_size();
        // A grip of the mask: the mask is what moves, not the picture.
        if let Some(grip) = MaskGrip::of(grip) {
            let Some(frame) = self.mask_frame(&clip) else {
                return;
            };
            self.flush_commit();
            self.begin_echo();
            self.gesture = Gesture::StageMask {
                clip: id.to_owned(),
                grip,
                frame,
                from: (
                    f64::from(x) * f64::from(width),
                    f64::from(y) * f64::from(height),
                ),
            };
            return;
        }
        let footprint = self.footprint(&clip);
        let centre = (
            footprint.cx * f64::from(width),
            footprint.cy * f64::from(height),
        );
        let dx = f64::from(x) * f64::from(width) - centre.0;
        let dy = f64::from(y) * f64::from(height) - centre.1;
        let half = footprint.half_bounds((width, height));
        self.flush_commit();
        self.begin_echo();
        self.gesture = if grip == 4 {
            Gesture::StageRotate {
                clip: id.to_owned(),
                rotation: shown(
                    &clip,
                    model::KeyProperty::Rotation,
                    place_in(&clip, self.playhead),
                ),
                centre,
                from: dy.atan2(dx),
            }
        } else if (grip == 6 || grip == 8) && clip.kind == model::ClipKind::Text {
            // A title's side grips set where its words wrap, not how wide
            // its glyphs are; see `Gesture::TextWidth`.
            Gesture::TextWidth {
                clip: id.to_owned(),
                centre,
                rotation: clip.rotation,
            }
        } else if (grip == 5 || grip == 7) && clip.kind == model::ClipKind::Text {
            // And the top and bottom grips size its box, never its glyphs.
            // https://github.com/jub0t/Concat/issues/119
            Gesture::TextHeight {
                clip: id.to_owned(),
                centre,
                rotation: clip.rotation,
            }
        } else if grip >= 5 {
            // 5 top, 6 right, 7 bottom, 8 left: the pointer's offset from
            // the centre, turned back into the box's own frame.
            let across = grip == 6 || grip == 8;
            let (sin, cos) = clip.rotation.to_radians().sin_cos();
            let along = if across {
                dx * cos + dy * sin
            } else {
                -dx * sin + dy * cos
            };
            Gesture::StageStretch {
                clip: id.to_owned(),
                across,
                stretch: if across {
                    clip.stretch_x
                } else {
                    clip.stretch_y
                },
                centre,
                from: along.abs().max(1.0),
                rotation: clip.rotation,
            }
        } else {
            Gesture::StageScale {
                clip: id.to_owned(),
                scale: shown(
                    &clip,
                    model::KeyProperty::Scale,
                    place_in(&clip, self.playhead),
                ),
                centre,
                from: dx.hypot(dy).max(1.0),
                half,
            }
        };
    }

    /// The pointer moved with a stage gesture live: the echo follows, and
    /// the monitor composites it.
    pub fn stage_dragged(&mut self, x: f32, y: f32, snap: bool) {
        let mut gesture = std::mem::replace(&mut self.gesture, Gesture::None);
        if let Gesture::Paint {
            clip,
            points,
            screen,
            ..
        } = &mut gesture
        {
            if let Some(clip) = self.clip(clip).cloned() {
                points.push(self.stage_to_source(&clip, f64::from(x), f64::from(y)));
                screen.push((x, y));
            }
            self.gesture = gesture;
            return;
        }
        let (x, y) = (f64::from(x), f64::from(y));
        let (width, height) = self.output_size();
        match &gesture {
            Gesture::StageMove {
                primary,
                origins,
                from,
            } => {
                let (mut dx, mut dy) = (x - from.0, y - from.1);
                if snap {
                    // Shift holds the axis the drag is mostly along, measured
                    // in pixels so a tall frame does not bias it.
                    if (dx * f64::from(width)).abs() >= (dy * f64::from(height)).abs() {
                        dy = 0.0;
                    } else {
                        dx = 0.0;
                    }
                }
                self.stage_guides.clear();
                if self.lanes.snap {
                    // The same pull on both axes, in frame pixels: a
                    // hundredth of the long side, which is about eight
                    // pixels on a stage of the size a laptop gives it.
                    let pull = 0.01 * f64::from(width.max(height));
                    let frame = (width, height);
                    let moving = origins
                        .iter()
                        .find(|origin| &origin.clip == primary)
                        .and_then(|origin| self.clip(&origin.clip).map(|clip| (origin, clip)));
                    if let Some((origin, clip)) = moving {
                        let (hw, hh) = self.footprint(clip).half_bounds(frame);
                        let cx = 0.5 + origin.offset_x + dx;
                        let cy = 0.5 + origin.offset_y + dy;
                        // The frame's own lines, then every picture that is
                        // staying put.
                        let mut xs = vec![0.0, 0.5, 1.0];
                        let mut ys = vec![0.0, 0.5, 1.0];
                        for other in self.stage_clips() {
                            if origins.iter().any(|origin| origin.clip == other.id) {
                                continue;
                            }
                            let footprint = self.footprint(other);
                            let (ow, oh) = footprint.half_bounds(frame);
                            xs.extend([footprint.cx - ow, footprint.cx, footprint.cx + ow]);
                            ys.extend([footprint.cy - oh, footprint.cy, footprint.cy + oh]);
                        }
                        if let Some((shift, at)) =
                            Self::stage_snap([cx - hw, cx, cx + hw], &xs, pull / f64::from(width))
                        {
                            dx += shift;
                            self.stage_guides.push(StageGuideData {
                                vertical: true,
                                at: at as f32,
                            });
                        }
                        if let Some((shift, at)) =
                            Self::stage_snap([cy - hh, cy, cy + hh], &ys, pull / f64::from(height))
                        {
                            dy += shift;
                            self.stage_guides.push(StageGuideData {
                                vertical: false,
                                at: at as f32,
                            });
                        }
                    }
                }
                let playhead = self.playhead;
                for origin in origins {
                    if let Some(clip) = self.echo_clip_mut(&origin.clip) {
                        let at = place_in(clip, playhead);
                        let (x, y) = (
                            (origin.offset_x + dx).clamp(-1.0, 1.0),
                            (origin.offset_y + dy).clamp(-1.0, 1.0),
                        );
                        write_keyable(clip, model::KeyProperty::OffsetX, x, at);
                        write_keyable(clip, model::KeyProperty::OffsetY, y, at);
                    }
                }
            }
            Gesture::StageScale {
                clip,
                scale,
                centre,
                from,
                half,
            } => {
                let dx = x * f64::from(width) - centre.0;
                let dy = y * f64::from(height) - centre.1;
                let mut next = scale * dx.hypot(dy) / from;
                if snap {
                    next = (next * 20.0).round() / 20.0;
                }
                self.stage_guides.clear();
                if self.lanes.snap && *scale > 0.0 {
                    // The edges pull to the same lines a move pulls to - the
                    // frame's, and every other picture's - but here the pull
                    // sets the size, not the place: the scale that lands the
                    // nearest edge on its target, when one is inside reach.
                    let pull = 0.01 * f64::from(width.max(height));
                    let frame = (width, height);
                    let (cx, cy) = (centre.0 / f64::from(width), centre.1 / f64::from(height));
                    let mut xs = vec![0.0, 0.5, 1.0];
                    let mut ys = vec![0.0, 0.5, 1.0];
                    for other in self.stage_clips() {
                        if other.id == *clip {
                            continue;
                        }
                        let footprint = self.footprint(other);
                        let (ow, oh) = footprint.half_bounds(frame);
                        xs.extend([footprint.cx - ow, footprint.cx, footprint.cx + ow]);
                        ys.extend([footprint.cy - oh, footprint.cy, footprint.cy + oh]);
                    }
                    // Four edges: each is the centre plus or minus a half
                    // bound that grows with the scale.
                    let edges = [
                        (-1.0, half.0, cx, &xs, true, width),
                        (1.0, half.0, cx, &xs, true, width),
                        (-1.0, half.1, cy, &ys, false, height),
                        (1.0, half.1, cy, &ys, false, height),
                    ];
                    let mut best: Option<(f64, f64, bool, f64)> = None;
                    for (sign, base, at_centre, targets, vertical, extent) in edges {
                        if base <= 0.0 {
                            continue;
                        }
                        let edge = at_centre + sign * base * next / scale;
                        for &target in targets.iter() {
                            let distance = (target - edge).abs() * f64::from(extent);
                            let wanted = (target - at_centre) * sign;
                            if distance < pull
                                && wanted > 0.0
                                && best.is_none_or(|(held, ..)| distance < held)
                            {
                                best = Some((distance, scale * wanted / base, vertical, target));
                            }
                        }
                    }
                    if let Some((_, snapped, vertical, at)) = best {
                        next = snapped;
                        self.stage_guides.push(StageGuideData {
                            vertical,
                            at: at as f32,
                        });
                    }
                }
                let playhead = self.playhead;
                if let Some(clip) = self.echo_clip_mut(clip) {
                    let at = place_in(clip, playhead);
                    write_keyable(clip, model::KeyProperty::Scale, next.clamp(0.05, 8.0), at);
                }
            }
            Gesture::StageStretch {
                clip,
                across,
                stretch,
                centre,
                from,
                rotation,
            } => {
                let dx = x * f64::from(width) - centre.0;
                let dy = y * f64::from(height) - centre.1;
                let (sin, cos) = rotation.to_radians().sin_cos();
                let along = if *across {
                    dx * cos + dy * sin
                } else {
                    -dx * sin + dy * cos
                };
                let mut next = stretch * along.abs() / from;
                if snap {
                    next = (next * 20.0).round() / 20.0;
                }
                if let Some(clip) = self.echo_clip_mut(clip) {
                    if *across {
                        clip.stretch_x = next.clamp(0.1, 10.0);
                    } else {
                        clip.stretch_y = next.clamp(0.1, 10.0);
                    }
                }
            }
            Gesture::TextWidth {
                clip,
                centre,
                rotation,
            } => {
                let dx = x * f64::from(width) - centre.0;
                let dy = y * f64::from(height) - centre.1;
                let (sin, cos) = rotation.to_radians().sin_cos();
                let along = (dx * cos + dy * sin).abs();
                // Twice the reach, as a fraction of the frame; no narrower
                // than a few percent, or every word stands alone.
                let mut next = (2.0 * along / f64::from(width)).clamp(0.03, 2.0);
                if snap {
                    next = (next * 20.0).round() / 20.0;
                }
                if let Some(clip) = self.echo_clip_mut(clip) {
                    clip.text.get_or_insert_with(TextStyle::default).max_width = next;
                }
            }
            Gesture::TextHeight {
                clip,
                centre,
                rotation,
            } => {
                let dx = x * f64::from(width) - centre.0;
                let dy = y * f64::from(height) - centre.1;
                let (sin, cos) = rotation.to_radians().sin_cos();
                // The pointer's reach across the box's own axis.
                let across = (-dx * sin + dy * cos).abs();
                let mut next = (2.0 * across / f64::from(height)).clamp(0.03, 2.0);
                if snap {
                    next = (next * 20.0).round() / 20.0;
                }
                if let Some(clip) = self.echo_clip_mut(clip) {
                    clip.text.get_or_insert_with(TextStyle::default).max_height = next;
                }
            }
            Gesture::StageMask {
                clip,
                grip,
                frame,
                from,
            } => {
                let to = (x * f64::from(width), y * f64::from(height));
                let mut next = frame.dragged(*grip, *from, to);
                if snap && *grip == MaskGrip::Rotate {
                    next.rotation = (next.rotation / 15.0).round() * 15.0;
                }
                let start = frame.mask;
                let playhead = self.playhead;
                if let Some(clip) = self.echo_clip_mut(clip) {
                    let at = place_in(clip, playhead);
                    // Only the numbers the grip moves: a keyed one the drag
                    // left alone must not gain a key here.
                    for property in model::KeyProperty::MASK {
                        if let (Some(value), Some(was)) = (next.get(property), start.get(property))
                            && value != was
                        {
                            write_keyable(clip, property, value, at);
                        }
                    }
                }
            }
            Gesture::StageRotate {
                clip,
                rotation,
                centre,
                from,
            } => {
                let dx = x * f64::from(width) - centre.0;
                let dy = y * f64::from(height) - centre.1;
                let swept = (dy.atan2(dx) - from).to_degrees();
                let mut next = rotation + swept;
                if snap {
                    next = (next / 15.0).round() * 15.0;
                }
                // Kept in the inspector's range, wrapping rather than
                // stopping: a turn through the bottom carries on.
                next = (next + 180.0).rem_euclid(360.0) - 180.0;
                let playhead = self.playhead;
                if let Some(clip) = self.echo_clip_mut(clip) {
                    let at = place_in(clip, playhead);
                    write_keyable(clip, model::KeyProperty::Rotation, next, at);
                }
            }
            _ => {
                self.gesture = gesture;
                return;
            }
        }
        self.gesture = gesture;
        self.request_preview();
    }

    /// The stage gesture is over: whatever the echo moved becomes one
    /// transform command per picture, batched when there are several.
    pub fn stage_released(&mut self) {
        self.stage_guides.clear();
        let overlay = matches!(self.gesture, Gesture::Paint { .. })
            .then(|| self.stroke_overlay())
            .filter(|(path, _, _)| !path.is_empty());
        let gesture = std::mem::replace(&mut self.gesture, Gesture::None);
        let touched: Vec<String> = match gesture {
            Gesture::StageMove { origins, .. } => {
                origins.into_iter().map(|origin| origin.clip).collect()
            }
            Gesture::StageScale { clip, .. }
            | Gesture::StageRotate { clip, .. }
            | Gesture::StageStretch { clip, .. }
            | Gesture::StageMask { clip, .. }
            | Gesture::TextWidth { clip, .. }
            | Gesture::TextHeight { clip, .. } => vec![clip],
            Gesture::Paint {
                clip,
                tool,
                size,
                at,
                points,
                ..
            } => {
                // The stroke becomes one command, and one undo step; a
                // smart stroke then has its thing read from the frame, and
                // stays drawn until it has been.
                let stroke = model::Stroke {
                    tool,
                    size,
                    points: points.clone(),
                    at: Some(at),
                };
                self.pending_stroke = stroke.is_smart().then_some(overlay).flatten();
                self.apply(Command::AddCutoutStroke {
                    clip_id: clip,
                    stroke,
                });
                self.ensure_regions();
                return;
            }
            other => {
                // Not ours to end; a lane gesture is still live.
                self.gesture = other;
                return;
            }
        };
        let Some(echo) = self.echo.take() else {
            return;
        };
        let mut commands = Vec::new();
        for id in touched {
            let (Some(after), Some(before)) = (
                echo.active().clip(&id),
                self.session
                    .as_ref()
                    .and_then(|session| session.project().active().clip(&id)),
            ) else {
                continue;
            };
            if after.scale != before.scale
                || after.offset_x != before.offset_x
                || after.offset_y != before.offset_y
                || after.rotation != before.rotation
                || after.stretch_x != before.stretch_x
                || after.stretch_y != before.stretch_y
            {
                commands.push(Command::SetClipTransform {
                    clip_id: id.clone(),
                    scale: Some(after.scale),
                    offset_x: Some(after.offset_x),
                    offset_y: Some(after.offset_y),
                    rotation: Some(after.rotation),
                    stretch_x: Some(after.stretch_x),
                    stretch_y: Some(after.stretch_y),
                });
            }
            // A keyed property is dragged as a key at the playhead, not as
            // its constant - see `write_keyable` - so the keys the gesture
            // put on the echo have to be committed too, or the picture
            // snaps back to the ride the document still holds.
            // https://github.com/jub0t/Concat/issues/228
            commands.extend(key_commands(&id, before, after));
            // A mask's grips move its numbers that hold still.
            if after.mask != before.mask {
                commands.push(Command::UpdateClip {
                    clip_id: id.clone(),
                    patch: ClipPatch {
                        mask: Some(after.mask),
                        ..Default::default()
                    },
                });
            }
            // A title's wrap width, from its side grips.
            if after.text != before.text {
                commands.push(Command::UpdateClip {
                    clip_id: id,
                    patch: ClipPatch {
                        text: Some(after.text.clone()),
                        ..Default::default()
                    },
                });
            }
        }
        match commands.len() {
            0 => {
                // A click that moved nothing: the echo is gone and the
                // monitor goes back to the document.
                self.request_preview();
            }
            1 => {
                self.apply(commands.remove(0));
            }
            _ => {
                self.apply(Command::Batch { commands });
            }
        }
    }

    // ── cutouts ──
    //
    // A cutout is a mask per source instant, found by the host's model and
    // cached in the project folder. The window's part is to notice which
    // media need masks they do not have, run one analysis at a time, and
    // turn a brush on the stage into strokes on the document.

    /// Starts the analysis for the first media whose cutout wants masks
    /// that are not there, unless one is running. Called after every
    /// change; the finished job calls it again for whatever is next.
    pub fn ensure_cutouts(&mut self) {
        if !self.cutout_jobs.is_empty() || self.host.cutouts.is_busy() {
            return;
        }
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let project = std::path::PathBuf::from(session.path());
        // One analysis per media and subject, keyed the way the job map is.
        let wanted: Vec<(String, AnalyseRequest)> = Cutouts::requests(self.project(), &project)
            .into_iter()
            .map(|(media_id, request)| (Self::analysis_key(&media_id, request.subject), request))
            .collect();
        // One the app died analysing last time is skipped, and said once:
        // starting it again by itself closed the app on every open.
        let mut next = None;
        for (id, request) in wanted {
            if Cutouts::outstanding(&request) == 0 {
                continue;
            }
            if Cutouts::tripped(&request) {
                let dir =
                    concat_vision::mask_dir(&request.project, &request.media_path, request.subject);
                if self.tripped_strokes.insert(dir) {
                    log::warn!("cutout: media the app closed while analysing is skipped");
                    self.notify(&t("studio.removeBackgroundSkipped"), true);
                }
                continue;
            }
            next = Some((id, request));
            break;
        }
        let Some((id, request)) = next else {
            return;
        };
        self.cutout_jobs.insert(id.clone(), (false, 0.0));
        let cutouts = Arc::clone(&self.host.cutouts);
        let epoch = crate::host::project_epoch();
        spawn_in_project(
            move || {
                let mut last = (false, -1.0f32);
                let reporting = id.clone();
                let result = cutouts.analyse(&request, &mut |progress| {
                    // Every percent, not every frame: the readout cannot
                    // use more and the event loop has other work.
                    let now = match progress {
                        concat_host::cutout::Progress::Fetching { received, total } => {
                            (true, received as f32 / total.max(1) as f32)
                        }
                        concat_host::cutout::Progress::Analysing(fraction) => (false, fraction),
                    };
                    if now.0 != last.0 || now.1 - last.1 >= 0.01 {
                        last = now;
                        let id = reporting.clone();
                        on_ui_in_project(epoch, move |studio, _, _| {
                            if let Some(held) = studio.cutout_jobs.get_mut(&id) {
                                *held = now;
                            }
                        });
                    }
                });
                (id, result)
            },
            |studio, _, _, (id, result)| {
                studio.cutout_jobs.remove(&id);
                match result {
                    Ok(_) => {
                        // The monitor shows the cut, and whatever else is
                        // waiting gets its turn.
                        studio.request_preview();
                        studio.ensure_cutouts();
                    }
                    Err(error) if error.contains("cancelled") => {}
                    Err(error) => studio.notify(&tf("studio.removeBackground", &[&error]), true),
                }
            },
        );
    }

    // ── stabilization ──
    //
    // A stabilized clip's camera movement is measured once per stretch of
    // its media, by the host, and cached in the project folder; the
    // correction is worked out from it whenever the timeline is built. The
    // window's part is to notice which media have stretches not measured,
    // run one analysis at a time, and show the clip steadied when it lands.

    /// Starts the analysis for the first media a stabilized clip needs
    /// measured, unless one is running. Called after every change; the
    /// finished job calls it again for whatever is next.
    pub fn ensure_stabilizers(&mut self) {
        if !self.stabilize_jobs.is_empty() || self.host.stabilizers.is_busy() {
            return;
        }
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let project = std::path::PathBuf::from(session.path());
        let mut next = None;
        for (media_id, request) in concat_host::Stabilizers::requests(self.project(), &project) {
            if concat_host::Stabilizers::outstanding(&request).is_empty() {
                continue;
            }
            let dir = concat_host::Stabilizers::dir(&request);
            if concat_host::Stabilizers::tripped(&request) {
                if self.stabilize_retry.remove(&media_id) {
                    concat_host::jobs::Tripwire::clear(&dir);
                } else {
                    // Skipped, and said once: starting it again by itself
                    // would close the app on every open.
                    if self.tripped_strokes.insert(dir) {
                        log::warn!("stabilize: media the app closed while measuring is skipped");
                        self.notify(&t("studio.stabilizeSkipped"), true);
                    }
                    continue;
                }
            }
            next = Some((media_id, request));
            break;
        }
        let Some((media_id, request)) = next else {
            return;
        };
        self.stabilize_jobs.insert(media_id.clone(), 0.0);
        let stabilizers = Arc::clone(&self.host.stabilizers);
        let epoch = crate::host::project_epoch();
        spawn_in_project(
            move || {
                let mut last = -1.0f32;
                let reporting = media_id.clone();
                let result = stabilizers.analyse(&request, &mut |fraction| {
                    // Every percent, not every frame.
                    if fraction - last >= 0.01 {
                        last = fraction;
                        let id = reporting.clone();
                        on_ui_in_project(epoch, move |studio, _, _| {
                            if let Some(held) = studio.stabilize_jobs.get_mut(&id) {
                                *held = fraction;
                            }
                        });
                    }
                });
                (media_id, result)
            },
            |studio, _, _, (media_id, result)| {
                studio.stabilize_jobs.remove(&media_id);
                match result {
                    Ok(_) => {
                        // The kept plan was built before the measurement
                        // and would go on showing the clip as shot.
                        studio.host.monitor.forget_plan();
                        studio.request_preview();
                        studio.ensure_stabilizers();
                    }
                    Err(error) if error.contains("cancelled") => {}
                    Err(error) => studio.notify(&tf("studio.stabilize", &[&error]), true),
                }
            },
        );
    }

    /// The zoom a stabilized clip is drawn at and the zoom it would need
    /// to steady every frame, once its media's movement is measured.
    fn stabilize_readout(&self, clip: &Clip) -> Option<(f64, f64)> {
        let (correction, _) = self.stabilize_correction(clip)?;
        Some((correction.zoom, correction.needed))
    }

    /// A stabilized clip's correction, worked out as the renderer works it
    /// out, with the picture's aspect it is measured in; `None` for a clip
    /// not stabilized or not measured yet.
    fn stabilize_correction(
        &self,
        clip: &Clip,
    ) -> Option<(concat_vision::stabilize::Correction, f64)> {
        let settings = clip.stabilize?;
        let session = self.session.as_ref()?;
        let media = self.project().media_by_id(&clip.media_id)?;
        let dir =
            concat_vision::stabilize::motion_dir(std::path::Path::new(session.path()), &media.path);
        let motion = concat_vision::stabilize::Motion::read(&dir)?;
        let speed = clip.speed.max(0.0625);
        let correction = concat_vision::stabilize::path::correct(
            &motion,
            (clip.source_start, clip.source_start + clip.duration * speed),
            speed,
            &concat_vision::stabilize::Settings {
                smoothness: settings.smoothness,
                max_zoom: settings.max_zoom,
                tripod: settings.tripod,
                keep_rotation: settings.keep_rotation,
            },
        );
        (!correction.is_empty()).then_some((correction, motion.aspect))
    }

    // ── enhance ──
    //
    // The restoration model reads a clip's file frame by frame and writes
    // an enhanced copy into the project's cache; the clip is then pointed
    // at the copy, as one undo step, and shows it wherever it showed the
    // original. The window's part is to start the job, keep the readout
    // moving, and re-point the clip when the copy is whole. Before that,
    // it holds the section's Size and Strength and runs a preview of the
    // frame under the playhead, so the person can judge both - and see
    // what the whole run will cost - before committing minutes to it.

    /// Writes one clip's sound as it plays - trimmed, at its speed, with its
    /// level, fades and effects baked in - to a WAV in the project's audio
    /// folder, and puts the file in the bin under Generated › Processed. A
    /// copy, not a replacement: the clip keeps its media and its settings,
    /// and the file is independent of both, so it can be cut, moved and
    /// exported like any import.
    ///
    /// The export's own audio path does the work, on the clip alone: the
    /// project is flattened with just this clip on its timeline, the one
    /// export clip that comes out is moved to the origin, and the mixer
    /// writes it the way it writes an export's soundtrack.
    /// The clip's menu: its sound as it plays - trimmed, at its speed, with
    /// its level, fades and effects baked in - written to a WAV the user
    /// names, and brought into the bin as a file of its own, selected,
    /// with the bin showing all its media so the new file is in view.
    ///
    /// A plain import, not a Generated › Processed one: the user picked
    /// where the file goes and what it is called, which makes it theirs
    /// the way a file dragged in is. On a phone, which has no save dialog,
    /// it goes in the project's audio folder under the clip's name.
    pub fn export_clip_audio(&mut self, id: &str) {
        let Some(clip) = self.clip(id).cloned() else {
            return;
        };
        if !self.clip_has_sound(&clip) {
            self.notify(&t("studio.clipHasNoSound"), true);
            return;
        }
        let Some(project_dir) = self
            .session
            .as_ref()
            .map(|session| std::path::PathBuf::from(session.path()))
        else {
            return;
        };
        let mut alone = self.project().clone();
        alone.active_mut().clips.retain(|held| held.id == clip.id);
        let Some(mut piece) =
            concat_export::flatten::flatten_timeline_in(&alone, None, Some(&project_dir))
                .into_iter()
                .next()
        else {
            self.notify(&t("studio.clipHasNoSound"), true);
            return;
        };
        piece.start = 0.0;
        piece.muted = false;
        let duration = piece.duration;
        let pieces = concat_export::audio_pieces(&piece);

        // Where it goes: the user's choice, offered under the clip's name
        // in the project's audio folder; a phone takes the offer.
        let out_dir = project_dir.join("audio");
        let slug: String = clip
            .name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == ' ' {
                    c
                } else {
                    '-'
                }
            })
            .take(60)
            .collect();
        let suggested = format!("{}.wav", slug.trim());
        // The dialog on the next turn of the event loop, never from here:
        // this is reached from a right-click menu's row, which reports
        // through a timer, and a blocking dialog opened inside a timer's
        // callback spins the loop back into Slint's timers - "Recursion in
        // timer code", and the app aborts (on macOS; Windows and Linux
        // were spared only by their dialogs not pumping the loop). And
        // with the studio unborrowed, for the timers that borrow it; see
        // `host::after_dialog`.
        let name = clip.name.clone();
        let title = t("lib.exportAudio");
        let family = t("lib.wavAudio");
        let ask_in = out_dir.clone();
        crate::host::after_dialog(
            move || {
                if cfg!(any(target_os = "android", target_os = "ios")) {
                    return Some(ask_in.join(&suggested));
                }
                let chosen = crate::platform::save_file(
                    &title,
                    &ask_in,
                    &suggested,
                    (family.as_str(), &["wav"]),
                )?;
                Some(
                    if chosen
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
                    {
                        chosen
                    } else {
                        chosen.with_extension("wav")
                    },
                )
            },
            move |studio, _, _, file| {
                studio.write_clip_audio(&name, pieces, duration, file, out_dir);
            },
        );
    }

    /// Mixes `pieces` - one clip's sound, `duration` seconds of it - into
    /// `file`, and puts the file in the bin, selected. The second half of
    /// [`Studio::export_clip_audio`], after the person has said where.
    fn write_clip_audio(
        &mut self,
        name: &str,
        pieces: Vec<concat_media::audio::AudioClip>,
        duration: f64,
        file: std::path::PathBuf,
        out_dir: std::path::PathBuf,
    ) {
        let out_dir = file
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or(out_dir);
        let written = file.to_string_lossy().into_owned();
        log::info!(
            "export audio: {name} ({duration:.2}s, {} piece(s)) to {written}",
            pieces.len(),
        );
        self.notify(&t("studio.exportingAudio"), false);
        spawn_in_project(
            move || -> Result<concat_host::media::MediaSummary, String> {
                std::fs::create_dir_all(&out_dir)
                    .map_err(|error| format!("could not create {}: {error}", out_dir.display()))?;
                concat_media::audio::mix_to_file(&pieces, duration, &file)
                    .map_err(|error| error.to_string())?;
                concat_host::media::probe(&file.to_string_lossy())
            },
            move |studio, _, _, result| match result {
                Ok(summary) => {
                    let item = summary.to_new_media();
                    let path = item.path.clone();
                    let minted = studio.apply(Command::AddMedia { item }).or_else(|| {
                        studio
                            .project()
                            .media
                            .iter()
                            .find(|item| item.path == path)
                            .map(|item| item.id.clone())
                    });
                    // In view and in hand: the bin on all its media, with
                    // the new file the one thing selected.
                    studio.media.filter = MediaFilter::All;
                    studio.media.selected.clear();
                    if let Some(id) = minted {
                        studio.media.selected.insert(id);
                    }
                    studio.media_jump += 1;
                    studio.notify(&tf("studio.audioExported", &[&written]), false);
                }
                Err(error) => {
                    log::warn!("export audio: {error}");
                    studio.notify(&tf("studio.couldNotExportAudio", &[&error]), true);
                }
            },
        );
    }

    /// The Enhance tick in the inspector, for the one selected clip. It
    /// never starts a run - that is minutes of the machine, and the
    /// button's to ask for. Ticked, the section's settings and button come
    /// alive. On a clip with a copy it also switches the clip between the
    /// copy and its original, one undo step, the copy kept in the bin and
    /// the cache so ticking again shows it at once.
    ///
    /// Unticked means the clip shows its original, so a run still going
    /// for it is stopped: left alone, it would put the copy on screen when
    /// it finished, under a tick that says it is off.
    pub fn clip_enhance_set(&mut self, on: bool) {
        let Some(id) = self.sole_selection() else {
            return;
        };
        let Some(clip) = self.clip(&id) else {
            return;
        };
        if self.locked(&clip.track_id) {
            return;
        }
        let linked = clip.enhanced.is_some();
        if !on && self.enhance_jobs.contains_key(&id) {
            self.host.enhancers.cancel();
        }
        if on {
            self.enhance_ticked.insert(id.clone());
        } else {
            self.enhance_ticked.remove(&id);
        }
        if linked {
            self.apply(Command::SetClipEnhanced { clip_id: id, on });
            self.request_preview();
        }
    }

    /// Whether clip `clip`'s Enhance section is ticked: its copy shown, or,
    /// without a copy, the tick put on in this window.
    fn enhance_ticked(&self, clip: &Clip) -> bool {
        match clip.enhanced.as_ref() {
            Some(link) => link.on,
            None => self.enhance_ticked.contains(&clip.id),
        }
    }

    /// The Size row: 0 Auto, then once, twice and four times. A size this
    /// clip cannot take is greyed in the row, and one carried here from a
    /// smaller clip falls to the largest that fits; see
    /// `concat_vision::enhance::factor_of`.
    pub fn clip_enhance_size(&mut self, index: i32) {
        self.enhance_size = match index {
            1 => 1,
            2 => 2,
            3 => 4,
            _ => 0,
        };
    }

    /// The Strength row, 0 to 1: how much of the model's answer the copy
    /// keeps. A preview on screen is re-blended at once, which is the
    /// point of keeping both its halves.
    pub fn clip_enhance_strength(&mut self, strength: f32) {
        self.enhance_strength = strength.clamp(0.0, 1.0);
        let strength = self.enhance_strength;
        if let Some(preview) = self.enhance_preview.as_mut() {
            preview.blend_at(strength);
        }
    }

    /// The section's one button: Enhance, or Enhance again on a clip that
    /// has a copy - a run from the original with the settings as they are
    /// now, a copy those settings already made picked up at once rather
    /// than redone - and Terminate while this clip's run is going. Only on
    /// a ticked section, as the button is.
    pub fn clip_enhance_run(&mut self) {
        let Some(id) = self.sole_selection() else {
            return;
        };
        // Terminate: the run under way for this clip stops after the frame
        // in hand, and its partial files go; the clip is re-pointed only on
        // a copy that is whole, so it stays as it was.
        if self.enhance_jobs.contains_key(&id) {
            self.host.enhancers.cancel();
            return;
        }
        if self
            .clip(&id)
            .is_some_and(|clip| !self.locked(&clip.track_id) && self.enhance_ticked(clip))
        {
            self.enhance_clip(&id);
        }
    }

    /// The file Enhance reads for `clip`: its original when it is showing,
    /// or holding, a copy already - a second run restores the source, not
    /// the first run's answer.
    fn enhance_source(&self, clip: &Clip) -> Option<model::MediaItem> {
        let id = clip
            .enhanced
            .as_ref()
            .map_or(&clip.media_id, |link| &link.original);
        self.project()
            .media
            .iter()
            .find(|item| &item.id == id)
            .cloned()
    }

    /// How many times larger `media` comes out at the section's Size.
    fn enhance_factor(&self, media: &model::MediaItem) -> u32 {
        concat_vision::enhance::factor_of(
            self.enhance_size,
            media.width.unwrap_or(0),
            media.height.unwrap_or(0),
        )
    }

    /// "Preview this frame": the middle of the frame of the selected clip
    /// under the playhead, through the model at the section's Size, shown
    /// before and after in the inspector. Seconds rather than minutes - a
    /// few tiles, not a file - and nothing is written or re-pointed, so the
    /// clip is as it was whatever comes of it.
    pub fn clip_enhance_preview(&mut self) {
        let Some(id) = self.sole_selection() else {
            return;
        };
        if self.enhance_previewing.is_some()
            || !self.enhance_jobs.is_empty()
            || self.host.enhancers.is_busy()
        {
            self.notify(&t("studio.enhanceAlreadyWorkOne"), true);
            return;
        }
        let Some(clip) = self.clip(&id).cloned() else {
            return;
        };
        if clip.kind != model::ClipKind::Video && clip.kind != model::ClipKind::Image {
            return;
        }
        let Some(media) = self.enhance_source(&clip) else {
            return;
        };
        if media.width.unwrap_or(0) == 0 || media.height.unwrap_or(0) == 0 {
            self.notify(&t("studio.fileHasNoPicture"), true);
            return;
        }
        let factor = self.enhance_factor(&media);
        let seconds = if clip.kind == model::ClipKind::Image {
            0.0
        } else {
            self.source_at_playhead(&clip)
        };
        let request = concat_host::enhance::PreviewRequest {
            media_path: media.path.clone(),
            seconds,
            factor,
        };
        self.enhance_previewing = Some((id.clone(), false, 0.0));
        let enhancers = Arc::clone(&self.host.enhancers);
        let epoch = crate::host::project_epoch();
        let media_id = media.id.clone();
        spawn_in_project(
            move || {
                let mut last = -1.0f32;
                let result = enhancers.preview(&request, &mut |progress| {
                    // The model's download is the one slow part a preview
                    // can have; the tiles themselves take seconds.
                    if let concat_host::enhance::Progress::Fetching { received, total } = progress {
                        let fraction = received as f32 / total.max(1) as f32;
                        if fraction - last >= 0.01 {
                            last = fraction;
                            on_ui_in_project(epoch, move |studio, _, _| {
                                if let Some(held) = studio.enhance_previewing.as_mut() {
                                    held.1 = true;
                                    held.2 = fraction;
                                }
                            });
                        }
                    }
                });
                (id, media_id, factor, result)
            },
            |studio, _, _, (clip_id, media_id, factor, result)| {
                studio.enhance_previewing = None;
                match result {
                    Ok(preview) => {
                        let mut made = EnhancePreview {
                            clip_id,
                            media_id,
                            factor,
                            before: image_of(&preview.plain),
                            after: image_of(&preview.enhanced),
                            after_percent: 100,
                            plain: preview.plain,
                            enhanced: preview.enhanced,
                            tile_seconds: preview.tile_seconds,
                            tiles_per_frame: preview.tiles_per_frame,
                        };
                        made.blend_at(studio.enhance_strength);
                        studio.enhance_preview = Some(made);
                    }
                    Err(error) if error.contains("cancelled") => {}
                    Err(error) => studio.notify(&tf("studio.enhance", &[&error]), true),
                }
            },
        );
    }

    /// The preview on screen for `clip` read from `media` at `factor`, if
    /// the last one made is that.
    fn enhance_preview_for(
        &self,
        clip: &Clip,
        media: &model::MediaItem,
        factor: u32,
    ) -> Option<&EnhancePreview> {
        self.enhance_preview.as_ref().filter(|preview| {
            preview.clip_id == clip.id && preview.media_id == media.id && preview.factor == factor
        })
    }

    pub fn enhance_clip(&mut self, id: &str) {
        if !self.enhance_jobs.is_empty()
            || self.enhance_previewing.is_some()
            || self.host.enhancers.is_busy()
        {
            self.notify(&t("studio.enhanceAlreadyWorkOne"), true);
            return;
        }
        let Some(clip) = self.clip(id).cloned() else {
            return;
        };
        if clip.kind != model::ClipKind::Video && clip.kind != model::ClipKind::Image {
            return;
        }
        let Some(media) = self.enhance_source(&clip) else {
            return;
        };
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let project = std::path::PathBuf::from(session.path());
        let (width, height) = (media.width.unwrap_or(0), media.height.unwrap_or(0));
        if width == 0 || height == 0 {
            self.notify(&t("studio.fileHasNoPicture"), true);
            return;
        }
        let factor = self.enhance_factor(&media);
        let strength = self.enhance_strength;
        let still = clip.kind == model::ClipKind::Image;
        let Some(target) =
            concat_host::enhance::target_for(&project, &media.path, factor, strength, still)
        else {
            self.notify(&tf("studio.couldNotRead", &[&media.path]), true);
            return;
        };
        let request = EnhanceRequest {
            media_path: media.path.clone(),
            still,
            factor,
            strength,
            target,
        };
        let percent = concat_host::enhance::strength_percent(strength);
        let clip_id = clip.id.clone();
        self.enhance_jobs.insert(clip_id.clone(), (false, 0.0));
        self.notify(
            &tf("studio.enhancingWayFrameFrame", &[&media.name, &factor]),
            false,
        );
        let enhancers = Arc::clone(&self.host.enhancers);
        let epoch = crate::host::project_epoch();
        spawn_in_project(
            move || {
                let mut last = (false, -1.0f32);
                let reporting = clip_id.clone();
                let result = enhancers.enhance(&request, &mut |progress| {
                    let now = match progress {
                        concat_host::enhance::Progress::Fetching { received, total } => {
                            (true, received as f32 / total.max(1) as f32)
                        }
                        concat_host::enhance::Progress::Analysing(fraction) => (false, fraction),
                    };
                    if now.0 != last.0 || now.1 - last.1 >= 0.01 {
                        last = now;
                        let id = reporting.clone();
                        on_ui_in_project(epoch, move |studio, _, _| {
                            if let Some(held) = studio.enhance_jobs.get_mut(&id) {
                                *held = now;
                            }
                        });
                    }
                });
                (clip_id, result)
            },
            move |studio, _, _, (clip_id, result)| {
                studio.enhance_jobs.remove(&clip_id);
                // A cancelled or failed run leaves the clip as it was: the
                // job writes under partial names and the clip is only
                // re-pointed here, on a copy that is whole. Nor is a clip
                // whose tick went off as the run finished: the copy stays
                // in the cache, and ticking and Enhance again find it.
                let ticked = studio
                    .clip(&clip_id)
                    .is_some_and(|clip| studio.enhance_ticked(clip));
                match result {
                    Ok(path) if ticked => {
                        studio.enhance_ticked.remove(&clip_id);
                        studio.adopt_enhanced(&clip_id, &path, factor, percent);
                    }
                    Ok(_) => {}
                    Err(error) if error.contains("cancelled") => {}
                    Err(error) => studio.notify(&tf("studio.enhance", &[&error]), true),
                }
            },
        );
    }

    /// Writes the span clip `id` covers of its file backwards into the
    /// project's cache, and points the clip at the copy when it is there;
    /// see `concat_host::reverse`. The import is never touched.
    pub fn reverse_clip(&mut self, id: &str) {
        if !self.reverse_jobs.is_empty() || self.host.reversers.is_busy() {
            self.notify(&t("studio.reverseAlreadyWorkOne"), true);
            return;
        }
        let Some(clip) = self.clip(id).cloned() else {
            return;
        };
        if !self.scoped_clip(&clip)||self.scoped_collapsed(&clip).is_some(){self.notify("Open the compound and select an individual media child to reverse.",true);return;}
        if clip.speed_curve.is_some(){self.notify("Reverse is unavailable for variable-speed clips; clear the speed curve first.",true);return;}
        let audio_only = match clip.kind {
            model::ClipKind::Video => false,
            model::ClipKind::Audio => true,
            _ => return,
        };
        if self.locked(&clip.track_id) {
            return;
        }
        let Some(media) = self
            .project()
            .media
            .iter()
            .find(|item| item.id == clip.media_id)
            .cloned()
        else {
            return;
        };
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let project = std::path::PathBuf::from(session.path());
        // The span the clip covers of the file: its in-point, and its
        // length at its rate - the curve's mean when it has one, which is
        // what `speed` holds then.
        let start = clip.source_start;
        let covered = clip.duration * clip.speed;
        let Some(target) =
            concat_host::reverse::target_for(&project, &media.path, start, covered, audio_only)
        else {
            self.notify(&tf("studio.couldNotRead", &[&media.path]), true);
            return;
        };
        let request = concat_host::ReverseRequest {
            media_path: media.path.clone(),
            audio_only,
            start,
            duration: covered,
            target,
        };
        let clip_id = clip.id.clone();
        let expected_media_id=clip.media_id.clone();
        let expected_media_path=media.path.clone();
        let expected_timeline=self.timeline().id.clone();
        let expected_scope=self.compound_edit_scope.clone();
        self.reverse_jobs.insert(clip_id.clone(), 0.0);
        self.notify(&tf("studio.reversing", &[&media.name]), false);
        let reversers = Arc::clone(&self.host.reversers);
        let epoch = crate::host::project_epoch();
        spawn_in_project(
            move || {
                let mut last = -1.0f32;
                let reporting = clip_id.clone();
                let result = reversers.reverse(&request, &mut |fraction| {
                    if fraction - last >= 0.01 {
                        last = fraction;
                        let id = reporting.clone();
                        on_ui_in_project(epoch, move |studio, _, _| {
                            if let Some(held) = studio.reverse_jobs.get_mut(&id) {
                                *held = fraction;
                            }
                        });
                    }
                });
                (clip_id, start, covered, result)
            },
            move |studio, _, _, (clip_id, start, covered, result)| {
                studio.reverse_jobs.remove(&clip_id);
                match result {
                    Ok(path) => {
                        let valid=studio.timeline().id==expected_timeline && studio.compound_edit_scope==expected_scope
                            && studio.clip(&clip_id).is_some_and(|c|c.media_id==expected_media_id&&c.speed_curve.is_none()&&studio.scoped_clip(c)&&studio.scoped_collapsed(c).is_none())
                            && studio.project().media_by_id(&expected_media_id).is_some_and(|m|m.path==expected_media_path);
                        if valid{studio.adopt_reversed(&clip_id, &path, start, covered)}else{studio.notify("Clip or compound scope changed while reversing; apply again.",true);}
                    },
                    Err(error) if error.contains("cancelled") => {}
                    Err(error) => studio.notify(&tf("studio.reverse", &[&error]), true),
                }
            },
        );
    }

    /// Points clip `id` at the reversed copy at `path`, its in-point at
    /// the copy's own zero, and shows it - unless the clip has moved on
    /// its file meanwhile, in which case the copy covers a span the clip
    /// no longer shows, and the ask has to be made again.
    fn adopt_reversed(&mut self, id: &str, path: &std::path::Path, start: f64, covered: f64) {
        let Some(clip) = self.clip(id).cloned() else {
            return;
        };
        if (clip.source_start - start).abs() > 1e-6
            || (clip.duration * clip.speed - covered).abs() > 1e-6
        {
            self.notify(&t("studio.clipChangedWhileBeing"), true);
            return;
        }
        let summary = match media::probe(&path.to_string_lossy()) {
            Ok(summary) => summary,
            Err(error) => {
                self.notify(&tf("studio.reverse", &[&error]), true);
                return;
            }
        };
        let mut item = summary.to_new_media();
        if let Some(original) = self.project().media.iter().find(|m| m.id == clip.media_id) {
            item.name = format!("{} (reversed)", original.name);
        }
        item.origin = Some(model::MediaOrigin::Processed);
        if let Err(error)=self.apply_result(Command::ReplaceClipMedia {
            clip_id: id.to_owned(),
            item,
            source_start: Some(0.0),
            enhanced: false,
        }) {self.notify(&error,true);return;}
        self.request_preview();
        self.notify(&t("studio.reversedClipNowShows"), false);
    }

    /// Points clip `id` at the enhanced copy at `path`, probed the way an
    /// import is, and shows it.
    fn adopt_enhanced(&mut self, id: &str, path: &std::path::Path, factor: u32, percent: u32) {
        let summary = match media::probe(&path.to_string_lossy()) {
            Ok(summary) => summary,
            Err(error) => {
                self.notify(&tf("studio.enhance", &[&error]), true);
                return;
            }
        };
        let mut item = summary.to_new_media();
        // The bin names the copy after the original, marked with what it
        // was made with - one file can have a copy for each setting -
        // rather than after its cache file.
        if let Some(original) = self.clip(id).and_then(|clip| self.enhance_source(clip)) {
            item.name = format!("{} (enhanced {factor}x, {percent}%)", original.name);
        }
        self.apply(Command::ReplaceClipMedia {
            clip_id: id.to_owned(),
            item,
            source_start: None,
            enhanced: true,
        });
        self.request_preview();
        self.notify(&t("studio.enhancedClipNowShows"), false);
    }

    /// The Mode row: 0 off, 1 automatic, 2 custom. The chroma rows are the
    /// inspector's own business, on the chain.
    pub fn cutout_mode(&mut self, mode: i32) {
        let Some(id) = self.sole_selection() else {
            return;
        };
        let Some(clip) = self.clip(&id).cloned() else {
            return;
        };
        let held = clip.cutout.clone().unwrap_or_else(model::Cutout::auto);
        let cutout = match mode {
            1 => Some(model::Cutout {
                mode: model::CutoutMode::Auto,
                ..held
            }),
            2 => Some(model::Cutout {
                mode: model::CutoutMode::Custom,
                ..held
            }),
            _ => None,
        };
        if mode == 2 {
            self.painting = true;
        }
        if cutout != clip.cutout {
            self.apply(Command::SetClipCutout {
                clip_id: id,
                cutout,
            });
        }
    }

    /// The name an analysis runs under: the media and what it keeps.
    fn analysis_key(media_id: &str, subject: model::Subject) -> String {
        format!("{media_id}:{}", subject.key())
    }

    /// The Subject row: 0 automatic, 1 person, 2 object. A change means
    /// other masks, which the analysis notices on its own.
    pub fn cutout_subject(&mut self, index: i32) {
        let Some(id) = self.sole_selection() else {
            return;
        };
        let Some(cutout) = self.clip(&id).and_then(|clip| clip.cutout.clone()) else {
            return;
        };
        let subject = match index {
            1 => model::Subject::Person,
            2 => model::Subject::Object,
            _ => model::Subject::Auto,
        };
        if cutout.subject == subject {
            return;
        }
        self.apply(Command::SetClipCutout {
            clip_id: id,
            cutout: Some(model::Cutout { subject, ..cutout }),
        });
    }

    /// Takes every stroke off the selected clip's cutout, keeping it custom.
    pub fn cutout_clear(&mut self) {
        let Some(id) = self.sole_selection() else {
            return;
        };
        let Some(cutout) = self.clip(&id).and_then(|clip| clip.cutout.clone()) else {
            return;
        };
        if cutout.strokes.is_empty() {
            return;
        }
        self.apply(Command::SetClipCutout {
            clip_id: id,
            cutout: Some(model::Cutout {
                strokes: Vec::new(),
                ..cutout
            }),
        });
    }

    pub fn cutout_tool(&mut self, index: i32) {
        self.brush = index.clamp(0, BRUSHES.len() as i32 - 1) as usize;
    }

    pub fn cutout_size(&mut self, size: f32) {
        self.brush_size = f64::from(size).clamp(model::MIN_BRUSH, model::MAX_BRUSH);
    }

    pub fn cutout_painting(&mut self, on: bool) {
        self.painting = on;
        if !on {
            self.pending_stroke = None;
        }
        // The monitor's view changes with the brushes: tinted while they
        // are out, cut when they are put away.
        self.request_preview();
    }

    /// The picture a press on the stage would paint: the one selected clip,
    /// under the playhead, with a custom cutout, while painting is on.
    fn paint_target(&self) -> Option<Clip> {
        if !self.painting {
            return None;
        }
        let id = self.sole_selection()?;
        let clip = self.clip(&id)?;
        let custom = clip
            .cutout
            .as_ref()
            .is_some_and(|cutout| cutout.mode == model::CutoutMode::Custom);
        if !custom || !clip.kind.is_visual() || self.locked(&clip.track_id) {
            return None;
        }
        self.stage_clips()
            .into_iter()
            .any(|shown| shown.id == clip.id)
            .then(|| clip.clone())
    }

    /// Where a stage point lands in the source picture, in the fractions a
    /// stroke is stored in: the footprint's turn undone, then the crop and
    /// the flips, the same way a decoded pixel finds its mask, then a
    /// stabilized clip's correction at the playhead.
    fn stage_to_source(&self, clip: &Clip, x: f64, y: f64) -> [f64; 2] {
        let footprint = self.footprint(clip);
        let (width, height) = self.output_size();
        let (width, height) = (f64::from(width.max(1)), f64::from(height.max(1)));
        let dx = (x - footprint.cx) * width;
        let dy = (y - footprint.cy) * height;
        let (sin, cos) = footprint.rotation.to_radians().sin_cos();
        let along = dx * cos + dy * sin;
        let down = -dx * sin + dy * cos;
        let px = along / (footprint.w * width).max(1e-6) + 0.5;
        let py = down / (footprint.h * height).max(1e-6) + 0.5;
        let mapping = concat_vision::Mapping {
            crop: clip
                .crop
                .map(|crop| {
                    [
                        crop.left as f32,
                        crop.top as f32,
                        crop.right as f32,
                        crop.bottom as f32,
                    ]
                })
                .unwrap_or([0.0; 4]),
            flip_h: clip.flip_h,
            flip_v: clip.flip_v,
        };
        let (u, v) = mapping.source_of(px as f32, py as f32);
        let (u, v) = (f64::from(u), f64::from(v));
        // A stabilized picture is drawn through its correction: the point
        // under the brush is where the correction reads the frame from.
        match self.stabilize_correction(clip) {
            Some((correction, aspect)) => {
                let map = correction.at(self.source_at_playhead(clip));
                let (x, y) = map.apply(((u - 0.5) * aspect, v - 0.5));
                [x / aspect + 0.5, y + 0.5]
            }
            None => [u, v],
        }
    }

    /// The stroke in flight as the stage draws it: path commands over a
    /// 1000 × 1000 viewbox, the line's width as a fraction of the stage,
    /// and whether it is taking away. Empty between strokes.
    fn stroke_overlay(&self) -> (String, f32, bool) {
        let Gesture::Paint {
            clip,
            tool,
            size,
            screen,
            ..
        } = &self.gesture
        else {
            return self
                .pending_stroke
                .clone()
                .unwrap_or((String::new(), 0.0, false));
        };
        let Some((first, rest)) = screen.split_first() else {
            return (String::new(), 0.0, false);
        };
        let mut path = format!("M {:.1} {:.1}", first.0 * 1000.0, first.1 * 1000.0);
        // A single press still draws a dot: a line to where it already is,
        // with round caps.
        for (x, y) in rest.iter().chain(rest.is_empty().then_some(first)) {
            path.push_str(&format!(" L {:.1} {:.1}", x * 1000.0, y * 1000.0));
        }
        // The brush is `size` of the picture's width; on the stage that is
        // `size` of the picture's footprint.
        let width = self
            .clip(clip)
            .map(|clip| self.footprint(clip).w)
            .unwrap_or(1.0) as f32
            * *size as f32;
        let erase = matches!(
            tool,
            model::BrushTool::Eraser | model::BrushTool::SmartEraser
        );
        (path, width, erase)
    }

    // ── edits from menus and the tray ──

    /// Split at `at`: every selected clip the instant runs through, or every
    /// clip at all when nothing is selected.
    pub fn split_at(&mut self, at: f32, only_selected: bool) {
        let selection = self.selection.clone();
        let at = f64::from(at);
        let mut victims: Vec<String> = self.timeline().clips.iter().filter(|clip| {
            self.scoped_clip(clip) && self.scoped_collapsed(clip).is_none()
                && clip.start + f64::from(MIN_DURATION) < at
                && at < clip.start + clip.duration - f64::from(MIN_DURATION)
                && (!only_selected || selection.is_empty() || selection.contains(&clip.id))
                && !self.locked(&clip.track_id)
                && self.timeline().track(&clip.track_id).is_some_and(|t|t.visible)
        }).map(|clip|clip.id.clone()).collect();
        let groups:HashSet<String>=self.timeline().clips.iter().filter(|c|self.scoped_clip(c)
            && (!only_selected||selection.is_empty()||selection.contains(&c.id)))
            .filter_map(|c|self.scoped_collapsed(c).map(str::to_owned)).collect();
        if !groups.is_empty(){
            let Ok(nodes)=concat_project::compound::nodes(self.timeline())else{self.notify("Invalid compound hierarchy",true);return;};
            for group in groups{
                let Some(node)=nodes.get(&group)else{continue;};
                if at<=node.origin||at>=node.origin+node.duration{continue;}
                if node.member_ids.iter().any(|id|self.clip(id).is_none_or(|c|self.locked(&c.track_id)
                    || !self.timeline().track(&c.track_id).is_some_and(|t|t.visible))){
                    self.notify("A compound member is hidden or locked",true);return;
                }
                victims.extend(node.member_ids.iter().cloned());
            }
        }
        victims.sort();victims.dedup();
        if !victims.is_empty(){
            let mut command=Command::SplitClips{clip_ids:victims,time:at};
            if let Some(group)=self.compound_edit_scope.clone(){
                command=Command::EditCompoundChildren{
                    group_id:group,
                    locked_tracks:self.timeline().tracks.iter().filter(|track|!track.visible||self.locked(&track.id))
                        .map(|track|track.id.clone()).collect(),
                    command:Box::new(command),
                };
            }
            self.apply(command);
        }
    }

    /// Delete Left / Delete Right, CapCut's Q and W: the selected clips the
    /// playhead runs through lose everything before it, or everything
    /// after it, as one undo step. With nothing selected, the one clip
    /// under the playhead is cut; with several there and none chosen, a
    /// notice asks for one rather than guessing - a caption over the
    /// picture is as much "the clip" as the picture is. The lane closes
    /// behind the cut only on a magnetic timeline, as any trim's does.
    /// https://github.com/jub0t/Concat/issues/400
    pub fn delete_to_playhead(&mut self, side: PlayheadSide) {
        let at = f64::from(self.playhead);
        let edge = f64::from(MIN_DURATION);
        let under: Vec<String> = self
            .timeline()
            .clips
            .iter()
            .filter(|clip| {
                clip.start + edge < at
                    && at < clip.start + clip.duration - edge
                    && !self.locked(&clip.track_id)
            })
            .map(|clip| clip.id.clone())
            .collect();
        let targets: Vec<String> = if self.selection.is_empty() {
            if under.len() > 1 {
                self.notify(&t("studio.selectClipToCut"), true);
                return;
            }
            under
        } else {
            under
                .into_iter()
                .filter(|id| self.selection.contains(id))
                .collect()
        };
        self.delete_clips_to_playhead(&targets, side);
    }

    /// The cut itself, on these clips; see [`Self::delete_to_playhead`].
    /// A Delete Left ends with the playhead on the frame it was showing,
    /// which a magnetic cut has moved back to the clip's start.
    fn delete_clips_to_playhead(&mut self, ids: &[String], side: PlayheadSide) {
        let at = f64::from(self.playhead);
        let ids: Vec<String> = ids
            .iter()
            .filter(|id| {
                self.clip(id)
                    .is_some_and(|clip| !self.locked(&clip.track_id))
            })
            .cloned()
            .collect();
        let Some(command) = concat_project::delete_to_playhead(
            self.timeline(),
            &ids,
            at,
            side,
            self.magnetic(),
        ) else {
            self.notify(&t("studio.parkPlayheadInsideClip"), true);
            return;
        };
        self.flush_commit();
        self.apply(command);
        if side == PlayheadSide::Left {
            let start = ids
                .iter()
                .filter_map(|id| self.clip(id))
                .map(|clip| clip.start)
                .fold(f64::INFINITY, f64::min);
            if start.is_finite() && start < at {
                self.seek(start as f32);
            }
        }
    }

    /// Save Video Frame As: the frame under the playhead, drawn at the
    /// output's full size rather than the monitor's, written as a PNG
    /// where the person says - offered in the project's frames folder -
    /// and put in the bin, selected, so it can go straight onto a lane as
    /// a freeze frame. The dialog opens on the next turn of the loop, as
    /// every dialog reached from a right-click menu must.
    /// https://github.com/jub0t/Concat/issues/238
    pub fn save_frame_as(&mut self) {
        if self.playing {
            self.pause();
        }
        let Some((clips, settings)) = self.preview_clips_at(f64::from(self.playhead)) else {
            if self.flat_pending.is_some() {
                self.pending_frame_save = Some((self.revision, self.playhead));
            }
            return;
        };
        self.pending_frame_save = None;
        let Some(project_dir) = self
            .session
            .as_ref()
            .map(|session| std::path::PathBuf::from(session.path()))
        else {
            return;
        };
        let (width, height) = self.output_size();
        let spec = concat_host::preview::FrameSpec {
            time: f64::from(self.playhead),
            width,
            height,
            moving: false,
            proxy: false,
            color_space: self.project().active().video.color_space,
        };
        let monitor = self.host.monitor.clone();
        let out_dir = project_dir.join("frames");
        let suggested = format!(
            "frame-{}.png",
            frames_timecode(self.playhead, self.frame_rate()).replace(':', ".")
        );
        let title = t("lib.saveFrame");
        let family = t("lib.pngImage");
        // With the studio unborrowed too; see `host::after_dialog`.
        crate::host::after_dialog(
            move || {
                if cfg!(any(target_os = "android", target_os = "ios")) {
                    return Some(out_dir.join(&suggested));
                }
                let chosen = crate::platform::save_file(
                    &title,
                    &out_dir,
                    &suggested,
                    (family.as_str(), &["png"]),
                )?;
                Some(
                    if chosen
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
                    {
                        chosen
                    } else {
                        chosen.with_extension("png")
                    },
                )
            },
            move |studio, _, _, file| {
                let written = file.to_string_lossy().into_owned();
                studio.notify(&t("studio.savingFrame"), false);
                spawn_in_project(
                    move || -> Result<concat_host::media::MediaSummary, String> {
                        let pixels = monitor.frame(clips, &settings, spec)?;
                        let image = image::RgbaImage::from_raw(width, height, pixels)
                            .ok_or_else(|| "the frame came back the wrong size".to_owned())?;
                        if let Some(parent) = file.parent() {
                            std::fs::create_dir_all(parent).map_err(|error| {
                                format!("could not create {}: {error}", parent.display())
                            })?;
                        }
                        image.save(&file).map_err(|error| error.to_string())?;
                        concat_host::media::probe(&file.to_string_lossy())
                    },
                    move |studio, _, _, result| match result {
                        Ok(summary) => {
                            let item = summary.to_new_media();
                            let path = item.path.clone();
                            let minted = studio.apply(Command::AddMedia { item }).or_else(|| {
                                studio
                                    .project()
                                    .media
                                    .iter()
                                    .find(|item| item.path == path)
                                    .map(|item| item.id.clone())
                            });
                            studio.media.filter = MediaFilter::All;
                            studio.media.selected.clear();
                            if let Some(id) = minted {
                                studio.media.selected.insert(id);
                            }
                            studio.media_jump += 1;
                            studio.notify(&tf("studio.frameSaved", &[&written]), false);
                        }
                        Err(error) => {
                            log::warn!("save frame: {error}");
                            studio.notify(&tf("studio.couldNotSaveFrame", &[&error]), true);
                        }
                    },
                );
            },
        );
    }

    /// The volume line on clip `id` dragged to `gain`: written the way the
    /// inspector's knob writes it - the constant, or a key at the playhead
    /// once the volume rides - and committed as the knob's moves are, one
    /// undo step a drag. The clip need not be selected.
    pub fn clip_volume(&mut self, id: &str, gain: f32) {
        let Some(clip) = self.clip(id) else {
            return;
        };
        if self.locked(&clip.track_id) {
            return;
        }
        let at = place_in(clip, self.playhead);
        // An edit still waiting to land on other clips - words typed into a
        // title a moment ago - lands first; otherwise this drag took over
        // its echo and its targets, and the words went with them (audit
        // 2026-10-04, #9). The drag's own moves share one commit.
        if self.commit_pending && self.commit_targets != [id] {
            self.flush_commit();
        }
        self.commit_targets = vec![id.to_owned()];
        self.begin_echo();
        if let Some(clip) = self.echo_clip_mut(id) {
            write_keyable(
                clip,
                model::KeyProperty::Volume,
                f64::from(gain).clamp(0.0, 2.0),
                at,
            );
        }
        self.clip_commit();
    }

    /// The split tool pressed clip `id` at `seconds`: one cut, on the
    /// frame nearest the press, unless it is within a frame of either end
    /// or the lane is locked.
    /// https://github.com/jub0t/Concat/issues/241
    pub fn split_clip_at(&mut self, id: &str, seconds: f32) {
        let Some(clip) = self.clip(id).cloned() else { return; };
        if self.locked(&clip.track_id) { return; }
        let fps = f64::from(self.frame_rate().max(1.0));
        let at = (f64::from(seconds) * fps).round() / fps;
        let edge = f64::from(MIN_DURATION);
        let ids=if let Some(group)=self.scoped_collapsed(&clip){
            let Ok(nodes)=concat_project::compound::nodes(self.timeline())else{return;};
            let Some(node)=nodes.get(group)else{return;};
            if at<=node.origin+edge||at>=node.origin+node.duration-edge{return;}
            if node.member_ids.iter().any(|member|self.clip(member).is_none_or(|c|
                self.locked(&c.track_id)||!self.timeline().track(&c.track_id).is_some_and(|track|track.visible))){
                self.notify("A compound member is hidden or locked",true);return;
            }
            node.member_ids.clone()
        }else{
            if at<=clip.start+edge||at>=clip.start+clip.duration-edge{return;}
            vec![id.to_owned()]
        };
        self.flush_commit();
        let mut command=Command::SplitClips{clip_ids:ids,time:at};
        if let Some(group)=self.compound_edit_scope.clone(){
            command=Command::EditCompoundChildren{
                group_id:group,
                locked_tracks:self.timeline().tracks.iter().filter(|track|!track.visible||self.locked(&track.id))
                    .map(|track|track.id.clone()).collect(),
                command:Box::new(command),
            };
        }
        self.apply(command);
    }

    /// Delete: the selection goes, and the hole stays unless the timeline
    /// is magnetic.
    pub fn delete_selected(&mut self) {
        // A selected leaf or parent transition goes on its own, leaving a plain cut.
        if self.selected_parent_transition().is_some() || self.selected_transition().is_some() {
            self.remove_transition();
            return;
        }
        let magnetic = self.magnetic();
        self.remove_selected(magnetic);
    }

    /// Ripple delete (⇧⌫): the selection goes and each lane closes behind
    /// it, so a rough cut needs no dragging-left after every deletion.
    /// https://github.com/jub0t/Concat/issues/106
    pub fn ripple_delete_selected(&mut self) {
        if self.selected_parent_transition().is_some() || self.selected_transition().is_some() {
            self.remove_transition();
            return;
        }
        self.remove_selected(true);
    }

    fn remove_selected(&mut self, ripple: bool) {
        self.expand_timeline_groups();
        if self.selection.iter().any(|id|self.clip(id).is_some_and(|c|self.locked(&c.track_id))){self.notify("A selected group member is locked",true);return;}
        let doomed: Vec<String> = self
            .selection
            .iter()
            .filter(|id| {
                self.clip(id)
                    .is_some_and(|clip| !self.locked(&clip.track_id))
            })
            .cloned()
            .collect();
        if doomed.is_empty() {
            self.selection.clear();
            return;
        }
        // Keep the selection when the native transaction rejects deletion.
        // Clearing it before checking the result makes a failed edit look as
        // though the selected clips were successfully removed.
        match self.apply_result(Command::RemoveClips {
            clip_ids: doomed,
            ripple,
        }) {
            Ok(_) => self.selection.clear(),
            Err(error) => self.notify(&error, true),
        }
    }

    /// A freeze frame at the playhead on a picture clip.
    ///
    /// Video extracts a JPEG still into the project cache; images reuse their
    /// media. The engine command splits the clip, inserts the hold, and
    /// ripples the rest of the lane.
    pub fn freeze_at_playhead(&mut self) {
        let at = f64::from(self.playhead);
        let edge = f64::from(MIN_DURATION);
        let target = self
            .menu_target
            .clone()
            .or_else(|| self.sole_selection())
            .and_then(|id| self.clip(&id).cloned())
            .filter(|clip| {
                (clip.kind == model::ClipKind::Video || clip.kind == model::ClipKind::Image)
                    && !self.locked(&clip.track_id)
                    && at > clip.start + edge
                    && at < clip.start + clip.duration - edge
            });
        let Some(clip) = target else {
            self.notify("Park the playhead inside a picture clip to freeze", true);
            return;
        };

        let still = if clip.kind == model::ClipKind::Video {
            let Some(media) = self
                .project()
                .media
                .iter()
                .find(|item| item.id == clip.media_id)
            else {
                return;
            };
            let Some(session) = self.session.as_ref() else {
                return;
            };
            let project_path = session.path().to_owned();
            let source_time = clip.source_start + (at - clip.start) * clip.speed;
            let frame = match media::still_at(&media.path, source_time, 1280) {
                Ok(frame) => frame,
                Err(error) => {
                    self.notify(&error, true);
                    return;
                }
            };
            let bytes = match jpeg(&frame, 4) {
                Ok(bytes) => bytes,
                Err(error) => {
                    self.notify(&format!("{error}"), true);
                    return;
                }
            };
            let key = format!(
                "freeze-{}-{}.jpg",
                clip.id,
                (source_time * 1000.0).round() as i64
            );
            if let Err(error) = media::write_artwork(&project_path, &key, &bytes) {
                self.notify(&error, true);
                return;
            }
            let path = format!("{project_path}/cache/{key}");
            match media::probe(&path) {
                Ok(summary) => Some(summary.to_new_media()),
                Err(error) => {
                    self.notify(&error, true);
                    return;
                }
            }
        } else {
            None
        };

        let created = self.apply(Command::FreezeFrame {
            clip_id: clip.id,
            time: at,
            duration: Some(1.0),
            still,
        });
        if let Some(id) = created {
            self.selection = vec![id];
        }
    }

    /// A copy of `source` laid after it. Three commands, because a clip's
    /// in-point and length are set by trims, not by placement.
    /// Duplicate every unlocked selected clip (right-to-left by start so
    /// neighbours do not stack). Falls back to the menu target when the
    /// selection is empty.
    pub fn duplicate_selected(&mut self) {
        self.expand_timeline_groups();
        if self.selection.iter().any(|id|self.clip(id).is_some_and(|c|self.locked(&c.track_id))){self.notify("A selected group member is locked",true);return;}
        let mut sources: Vec<Clip> = self
            .selection
            .iter()
            .filter_map(|id| self.clip(id).cloned())
            .filter(|clip| !self.locked(&clip.track_id))
            .collect();
        #[allow(clippy::collapsible_if)]
        if sources.is_empty() && self.selection.is_empty() {
            if let Some(id) = self.menu_target.clone() {
                if let Some(clip) = self.clip(&id).cloned() {
                    if !self.locked(&clip.track_id) {
                        sources.push(clip);
                    }
                }
            }
        }
        if sources.is_empty() {
            return;
        }
        let ids=self.scoped_group_selection(&sources.iter().map(|c|c.id.clone()).collect::<Vec<_>>());
        if ids.iter().any(|id|self.clip(id).is_some_and(|c|self.locked(&c.track_id))){self.notify("A selected group member is locked",true);return;}
        sources=ids.iter().filter_map(|id|self.clip(id).cloned()).collect();
        if let Some(group)=&self.compound_edit_scope{for clip in &mut sources{concat_project::compound::detach_copy_scope(clip,group);}}
        if let Err(error)=concat_project::compound::snapshot_clipboard_styles(self.timeline(),&mut sources){self.notify(&error.to_string(),true);return;}
        let grouped=sources.iter().any(|c|concat_project::drag_edit::group_of(c).is_some());
        let first=sources.iter().map(|c|c.start).fold(f64::INFINITY,f64::min);
        let last=sources.iter().map(|c|c.start+c.duration).fold(0.0,f64::max);
        sources.sort_by(|left, right| right.start.total_cmp(&left.start));
        let copies=sources.into_iter().map(|mut source|{source.start+=if grouped{last-first}else{source.duration};source}).collect();
        if let Some(id)=self.apply(Command::CopyClips{copies}){self.selection=vec![id];self.expand_timeline_groups();}
    }

    /// A complete copy of `source`, as one undoable operation.
    pub fn duplicate(&mut self, source: &Clip) {
        if concat_project::drag_edit::group_of(source).is_some(){self.selection=vec![source.id.clone()];self.duplicate_selected();return;}
        let mut copy = source.clone();
        copy.start += copy.duration;
        if let Some(id) = self.apply(Command::CopyClips { copies: vec![copy] }) {
            self.selection = vec![id];
        }
    }

    /// Copy: the selected clips, or `anchor` alone when it is not among
    /// them - the clip a menu was opened on. Each is held with the row of
    /// its lane, so a paste into another timeline lands it on the same row
    /// there; the media is the project's, shared by every timeline. The
    /// held clips are kept in order of their start, the earliest first.
    pub fn copy_clips(&mut self, anchor: Option<&str>) {
        let mut ids: Vec<String> = self.selection.clone();
        if let Some(anchor) = anchor
            && !ids.iter().any(|id| id == anchor)
        {
            ids = vec![anchor.to_owned()];
        }
        let ids=self.scoped_group_selection(&ids);
        let tracks = &self.timeline().tracks;
        let mut held: Vec<Held> = ids
            .iter()
            .filter_map(|id| {
                let clip = self.clip(id)?.clone();
                let row = tracks.iter().position(|track| track.id == clip.track_id)?;
                Some(Held { row, clip })
            })
            .collect();
        if held.is_empty() {
            return;
        }
        held.sort_by(|left, right| {
            left.clip
                .start
                .total_cmp(&right.clip.start)
                .then(left.row.cmp(&right.row))
        });
        let mut snapshots:Vec<Clip>=held.iter().map(|entry|entry.clip.clone()).collect();
        if let Some(group)=&self.compound_edit_scope{for clip in &mut snapshots{concat_project::compound::detach_copy_scope(clip,group);}}
        if let Err(error)=concat_project::compound::snapshot_clipboard_styles(self.timeline(),&mut snapshots){
            self.notify(&error.to_string(),true);return;
        }
        for (entry,clip) in held.iter_mut().zip(snapshots){entry.clip=clip;}
        self.clipboard = held;
    }

    /// Paste: the held clips as a group, its shape kept, as one undo step.
    /// After `after` and on its lane - the clip a menu was opened on, or
    /// the one selected - with the rest of the group on the rows around it
    /// as they were copied; or, with nothing to follow, at the playhead on
    /// the rows they were copied from. In another timeline the rows are
    /// matched by number, which is what a paste between timelines wanted
    /// and never got: the held lane's id was the other timeline's, and the
    /// add was refused without a word (#290). The new clips are selected.
    pub fn paste_clips(&mut self, after: Option<&str>) {
        if self.clipboard.is_empty() {
            return;
        }
        let held = self.clipboard.clone();
        let first_row = held[0].row;
        let tracks: Vec<String> = self
            .timeline()
            .tracks
            .iter()
            .map(|track| track.id.clone())
            .collect();
        let (base, shift) = match after.and_then(|id| self.clip(id).cloned()) {
            Some(anchor) => {
                let row = tracks
                    .iter()
                    .position(|id| *id == anchor.track_id)
                    .unwrap_or(first_row);
                let shift =
                    isize::try_from(row).unwrap_or(0) - isize::try_from(first_row).unwrap_or(0);
                (anchor.start + anchor.duration, shift)
            }
            None => (f64::from(self.playhead), 0),
        };
        let plan = paste_plan(&held, base, shift, tracks.len(), &|row| {
            tracks.get(row).is_some_and(|id| self.locked(id))
        });
        let mut copies = Vec::new();
        for (held, place) in held.iter().zip(plan) {
            let Some((row, start)) = place else { return; };
            let mut copy = held.clip.clone();
            copy.track_id = tracks[row].clone();
            copy.start = start;
            copies.push(copy);
        }
        let before: std::collections::HashSet<_> = self.timeline().clips.iter().map(|c| c.id.clone()).collect();
        if self.apply(Command::CopyClips { copies }).is_some() {
            self.selection = self.timeline().clips.iter().filter(|c| !before.contains(&c.id)).map(|c| c.id.clone()).collect();
        }
    }

    /// What the tray's sound and word tools may do to the selection: one
    /// clip with sound for Captions to start on, one title for Speak to
    /// read. Hints, not gates - both sheets open without them.
    fn sound_tools(&self) -> (bool, bool) {
        let Some(clip) = self.sole_selection().and_then(|id| self.clip(&id)) else {
            return (false, false);
        };
        (
            self.clip_has_sound(clip),
            clip.kind == model::ClipKind::Text,
        )
    }

    /// What the selection offers the tray's picture verbs: a picture on an
    /// unlocked lane, to mirror or turn; with one clip selected, a video or
    /// a still the playhead is inside of, to freeze there; and one video
    /// or sound clip to reverse, while no reverse is running.
    fn transform_tools(&self) -> (bool, bool, bool) {
        let at = f64::from(self.playhead);
        let edge = f64::from(MIN_DURATION);
        let sole = self.selection.len() == 1;
        let mut picture = false;
        let mut freezable = false;
        let mut reversible = false;
        for clip in self.selection.iter().filter_map(|id| self.clip(id)) {
            if self.locked(&clip.track_id) {
                continue;
            }
            let video = clip.kind == model::ClipKind::Video;
            if sole
                && self.reverse_jobs.is_empty()
                && (video || clip.kind == model::ClipKind::Audio)
            {
                reversible = true;
            }
            if clip.kind == model::ClipKind::Audio {
                continue;
            }
            picture = true;
            if sole
                && (video || clip.kind == model::ClipKind::Image)
                && at > clip.start + edge
                && at < clip.start + clip.duration - edge
            {
                freezable = true;
            }
        }
        (picture, freezable, reversible)
    }

    /// Where a clip's sound is: whether it is a video clip whose sound is
    /// still on its picture, to take off, and whether it is a picture whose
    /// sound is off it - or that sound itself - to put back.
    fn sound_placement(&self, clip: &Clip) -> (bool, bool) {
        let detached = self
            .timeline()
            .clips
            .iter()
            .any(|other| other.detached_from.as_deref() == Some(clip.id.as_str()));
        let video = clip.kind == model::ClipKind::Video;
        (
            video && !detached,
            (video && detached)
                || (clip.kind == model::ClipKind::Audio && clip.detached_from.is_some()),
        )
    }

    /// Whether the clip has sound to transcribe: an audio clip, or a video
    /// clip whose file carries an audio stream. A silent video is not a
    /// sound source, however much it looks like one.
    pub(crate) fn clip_has_sound(&self, clip: &Clip) -> bool {
        match clip.kind {
            model::ClipKind::Audio => true,
            model::ClipKind::Video => self
                .project()
                .media_by_id(&clip.media_id)
                .is_some_and(|media| media.has_audio),
            _ => false,
        }
    }

    // ── projects ──

    /// Opens a project as the session and leaves the launch screen, or
    /// says why it could not.
    pub fn open_project(&mut self, info: ProjectInfo) -> Result<(), String> {
        log::info!("project: opening {}", info.path);
        match self
            .host
            .open_projects
            .claim(&info.path, concat_api::Holder::Window)
        {
            Ok(()) => {}
            Err(concat_api::Refusal::Here(_)) => {
                return Err(t("studio.projectOpenThroughRemote"));
            }
            Err(concat_api::Refusal::LockUnavailable(reason)) => {
                return Err(format!("Cannot safely open project: {reason}"));
            }
            // Another process has it - a second window, an agent's
            // `concat --mcp`, the CLI - and two saving one folder lose
            // each other's work.
            Err(concat_api::Refusal::Elsewhere(owner)) => {
                let pid = owner
                    .pid
                    .map(|pid| pid.to_string())
                    .unwrap_or_else(|| "?".to_owned());
                log::warn!("project: {} is held by process {pid}", info.path);
                return Err(tf("studio.projectOpenElsewhere", &[&pid]));
            }
        }
        match Session::open_info(&info) {
            Ok(session) => {
                if let Err(error) = projects::remember(&self.host.dirs.config, &info) {
                    log::warn!("{error}");
                }
                self.pause();
                // The proxies of media no longer in the project, or read
                // as a range they no longer are, go now: nothing else
                // sweeps cache/proxy.
                let project_dir = std::path::Path::new(session.path());
                let kept: HashSet<std::path::PathBuf> = session
                    .project()
                    .media
                    .iter()
                    .filter_map(|item| {
                        concat_host::proxy::path_for(
                            project_dir,
                            &item.path,
                            item.color_range.map(concat_export::engine_range),
                            item.color_space.is_hdr(),
                        )
                    })
                    .collect();
                let swept = concat_host::proxy::sweep(project_dir, &kept);
                if swept > 0 {
                    log::info!("{swept} stale proxies swept from {}", project_dir.display());
                }
                self.caption_preview.clear();
                self.clip_cancelled();
                self.cb_home=false;
                self.captions.restore_section_captions(std::path::Path::new(session.path()),session.project());
                self.session = Some(session);
                self.bulk_effects.clear();
                self.bulk_transitions.clear();
                crate::host::next_project_epoch();
                self.forget_art();
                self.art_failed.clear();
                self.art_stamp = None;
                self.proxied.clear();
                self.echo = None;
                self.dirty = false;
                self.project_name = info.name.clone();
                self.export.name = concat_project::naming::basename(&info.name);
                self.selection.clear();
                self.transition_selected = None;
                self.media.selected.clear();
                self.playhead = 0.0;
                self.handle(crate::panes::Msg::Timeline(
                    crate::panes::timeline::TimelineMsg::Reset,
                ));
                self.on_start = false;
                self.handle(crate::panes::Msg::Monitor(
                    crate::panes::monitor::MonitorMsg::Opened,
                ));
                self.recents = projects::recents(&self.host.dirs.config);
                self.host.monitor.clear();
                self.audition = None;
                self.revision += 1;
                self.invalidate_preview_plan();
                self.sync_audio();
                self.request_media_art();
                self.request_preview();
                self.ensure_cutouts();
                self.ensure_stabilizers();
                self.ensure_regions();

                // Effects this build no longer has, named once as the project
                // opens: their links stay in the clips, marked not installed.
                let retired = self
                    .session
                    .as_ref()
                    .map(|session| retired_effects(session.project()))
                    .unwrap_or_default();
                if !retired.is_empty() {
                    self.notify(&tf("studio.retiredEffects", &[&retired.join(", ")]), false);
                }
                // Effects that open as the ones standing in for them: the
                // document changes when it is next saved, so say so.
                let upgraded = self
                    .session
                    .as_ref()
                    .map(|session| upgraded_effects(session.upgraded()))
                    .unwrap_or_default();
                if !upgraded.is_empty() {
                    self.notify(
                        &tf("studio.upgradedEffects", &[&upgraded.join(", ")]),
                        false,
                    );
                }
                // Clips that played backwards or moved by a preset in an
                // earlier version, which this one does not read: named,
                // with the way back where there is one.
                let retired = self
                    .session
                    .as_ref()
                    .map(|session| session.retired().clone())
                    .unwrap_or_default();
                if !retired.reversed.is_empty() {
                    self.notify(
                        &tf("studio.clipsNowForwards", &[&few(&retired.reversed)]),
                        false,
                    );
                }
                if !retired.animated.is_empty() {
                    self.notify(
                        &tf("studio.clipsLostAnimations", &[&few(&retired.animated)]),
                        false,
                    );
                }

                // Log missing media to file for debugging
                if let Some(session) = &self.session {
                    let missing = session.project().missing_media();
                    if !missing.is_empty() {
                        let log_path = std::path::Path::new(&info.path)
                            .join("cache")
                            .join("missing_media.log");
                        if let Ok(mut file) = std::fs::File::create(&log_path) {
                            use std::io::Write;
                            let _ = writeln!(file, "{} media files missing:", missing.len());
                            for m in &missing {
                                let _ = writeln!(file, "  - {} ({})", m.name, m.path);
                            }
                        }

                        self.handle(crate::panes::Msg::Relink(
                            crate::panes::relink::RelinkMsg::Show(missing),
                        ));
                    }
                }
                Ok(())
            }
            Err(error) => {
                self.host.open_projects.release(&info.path);
                Err(error)
            }
        }
    }

    /// Clears all cached artwork and waveforms from the current project.
    pub fn clear_project_cache(&mut self) {
        let Some(path) = self
            .session
            .as_ref()
            .map(|session| session.path().to_string())
        else {
            return;
        };
        match concat_host::projects::clear_cache(&path) {
            Ok(count) => self.notify(&format!("Cleared {count} cache files"), false),
            Err(error) => self.notify(&format!("Cache clear failed: {error}"), true),
        }
        self.request_media_art();
        self.request_preview();
    }

    /// Saves, then closes the session and returns to the launch screen.
    ///
    /// A save that fails returns its reason and stops short of the close:
    /// the session, its running jobs and the autosave timer are left as they
    /// were, so a caller that was about to hide the window or quit can keep
    /// it up rather than drop unsaved work on the floor. Not untouched, to be
    /// exact - the close flushes a half-typed commit and pauses playback
    /// before it saves, and drains the audio engine's project mappings. A
    /// failed save keeps the session and other jobs, and restores timeline
    /// audio preparation. A failed audio drain prevents closing or recycling.
    pub fn close_project(&mut self) -> Result<(), String> {
        log::info!("project: closing {}", self.project_name);
        // Words still being typed land in the save, not on the floor.
        self.flush_commit();
        self.pause();
        // Audio owns mapped project files even while paused. Drain them before
        // finalization and before releasing the project claim to another client.
        if self.session.is_some() {
            if let Err(error) = self.host.playback.clear_project() {
                log::warn!("project: audio cleanup blocked close: {error}");
                self.notify(&error, true);
                return Err(error);
            }
        }
        // Saved before the remaining workers are cancelled: a close that cannot be
        // written is not a close, and the jobs it would have stopped are
        // not ours to throw away.
        if let Some(session) = self.session.as_mut() {
            let (path, document) = session.prepare_save(None);
            let ticket = projects::ticket();
            if let Err(error) = projects::save_ordered(&path, &document, ticket) {
                log::warn!("project: could not be saved, not closing: {error}");
                self.sync_audio();
                self.notify(&tf("studio.couldNotSave", &[&error]), true);
                return Err(error);
            }
        }
        self.release_project();
        Ok(())
    }

    /// Asks whether to quit though the project could not be saved: the
    /// window's ways out call it when `close_project` refused.
    pub fn offer_quit_without_saving(&mut self, error: String) {
        self.confirm = Some(Confirm::QuitWithoutSaving { error });
    }

    /// Lets the open project go, unsaved: what `close_project` does once
    /// the save has landed, and what quitting without saving does instead.
    fn release_project(&mut self) {
        self.host.cutouts.cancel();
        self.host.stabilizers.cancel();
        self.host.enhancers.cancel();
        self.host.reversers.cancel();
        self.enhance_jobs.clear();
        self.enhance_preview = None;
        self.enhance_previewing = None;
        self.enhance_ticked.clear();
        self.reverse_jobs.clear();
        self.cancel_merge();
        self.cutout_jobs.clear();
        self.stabilize_jobs.clear();
        self.stabilize_retry.clear();
        self.region_job = None;
        self.autosave.stop();
        // The launch screen's card for this project is read again: the
        // edit just made may have moved its first frame and its length.
        // The old poster stays up until the new one replaces it.
        let released_path = self.session.as_ref().map(|session| session.path().to_owned());
        if let Some(path) = released_path {
            self.lengths.remove(&path);
            // Stop this project's browser, server, render and PowerShell workers
            // after the save succeeds; failures stay visible and block deletion.
            if let Err(error) = concat_mcp::project_closed(&path) {
                let message = format!(
                    "Project closed, but some owned processes could not be stopped: {error}. Project deletion will remain blocked until cleanup succeeds."
                );
                log::warn!("{message}");
                self.notify(&message, true);
            }
        }
        if let Some(session) = self.session.as_ref() {
            self.host.open_projects.release(session.path());
        }
        self.caption_preview.clear();
        self.compound_edit_scope=None;
        self.session = None;
                self.bulk_effects.clear();
                self.bulk_transitions.clear();
        // Whatever a worker still brings back for this project is dropped
        // at delivery; the sheets that were waiting on one stop waiting.
        crate::host::next_project_epoch();
        self.forget_art();
        self.art_failed.clear();
        self.art_stamp = None;
        self.proxied.clear();
        self.captions.reset_groq(&self.host.transcriber);
        self.captions.running = false;
        self.captions.pace = Default::default();
        self.speech.running = false;
        self.speech.pace = Default::default();
        self.source = None;
        // A take running as the project closes stops, keeping its file;
        // the next project's speakers are not left silent.
        self.voiceover = Default::default();
        self.host.playback.set_muted(false);
        self.echo = None;
        self.dirty = false;
        self.selection.clear();
        self.transition_selected = None;
        self.clip_cancelled();
        self.handle(crate::panes::Msg::Monitor(
            crate::panes::monitor::MonitorMsg::Closed,
        ));
        self.host.monitor.clear();
        self.audition = None;
        self.revision += 1;
        self.invalidate_preview_plan();
        self.host
            .playback
            .set_clips(std::path::PathBuf::new(), Vec::new());
        self.on_start = true;
        self.refresh_home_projects();
    }

    /// Posters, and the running time, for the recents not yet looked at,
    /// read on a worker. A missing folder has neither to give.
    fn request_posters(&mut self) {
        let wanted: Vec<String> = self
            .recents
            .iter()
            .filter(|recent| recent.present)
            .map(|recent| recent.info.path.clone())
            .filter(|path| !self.lengths.contains_key(path) && !self.posters_pending.contains(path))
            .collect();
        for path in wanted {
            self.posters_pending.insert(path.clone());
            spawn(
                move || {
                    let cached = media::poster_cache(&path);
                    // A project with no poster - nothing on it, or nothing
                    // but black - keeps the film mark; see `poster_frame`.
                    let made = media::poster_frame(&path).is_ok();
                    let length = media::timeline_seconds(&path);
                    (path, made.then_some(cached), length)
                },
                |studio, _, _, (path, cached, length)| {
                    studio.posters_pending.remove(&path);
                    if let Some(poster) = cached.and_then(|cached| image_at(&cached)) {
                        studio.posters.insert(path.clone(), poster);
                    }
                    studio.lengths.insert(path, length);
                },
            );
        }
    }

    /// Routes one message to its pane and applies it. The pane is taken out
    /// of the studio for the duration, so its `update` can be handed the
    /// rest of the window without borrowing itself twice; a pane never
    /// reads its own slot on the studio.
    pub fn handle(&mut self, msg: crate::panes::Msg) {
        // The activity trail: what the person did, for the log. A burst
        // - a wheel's zooms - is one line and a count; see `Burst`.
        if let Some(activity) = crate::panes::activity(&msg) {
            self.note_activity(activity);
        }
        match msg {
            crate::panes::Msg::Export(msg) => {
                let mut pane = std::mem::take(&mut self.export);
                pane.update(msg, self);
                self.export = pane;
            }
            crate::panes::Msg::Settings(msg) => {
                let mut pane = std::mem::take(&mut self.settings);
                pane.update(msg, self);
                self.settings = pane;
            }
            crate::panes::Msg::Captions(msg) => {
                let mut pane = std::mem::take(&mut self.captions);
                pane.update(msg, self);
                self.captions = pane;
            }
            crate::panes::Msg::Speech(msg) => {
                let mut pane = std::mem::take(&mut self.speech);
                pane.update(msg, self);
                self.speech = pane;
            }
            crate::panes::Msg::Voiceover(msg) => {
                let mut pane = std::mem::take(&mut self.voiceover);
                pane.update(msg, self);
                self.voiceover = pane;
            }
            crate::panes::Msg::Sounds(msg) => {
                let mut pane = std::mem::take(&mut self.sounds);
                pane.update(msg, self);
                self.sounds = pane;
            }
            crate::panes::Msg::Relink(msg) => {
                let mut pane = std::mem::take(&mut self.relink);
                pane.update(msg, self);
                self.relink = pane;
            }
            crate::panes::Msg::Project(msg) => {
                let mut pane = std::mem::take(&mut self.project_sheet);
                pane.update(msg, self);
                self.project_sheet = pane;
            }
            crate::panes::Msg::Start(msg) => {
                let mut pane = std::mem::take(&mut self.start);
                pane.update(msg, self);
                self.start = pane;
            }
            crate::panes::Msg::Media(msg) => {
                let mut pane = std::mem::take(&mut self.media);
                pane.update(msg, self);
                self.media = pane;
            }
            crate::panes::Msg::Monitor(msg) => {
                let mut pane = std::mem::take(&mut self.monitor);
                pane.update(msg, self);
                self.monitor = pane;
            }
            crate::panes::Msg::Timeline(msg) => {
                let mut pane = std::mem::take(&mut self.lanes);
                pane.update(msg, self);
                self.lanes = pane;
            }
        }
    }

    // ── speech ──

    /// Packs the open project into the template library.
    /// Where the user's own looks live: one package folder each.
    pub fn looks_dir(dirs: &concat_host::dirs::AppDirs) -> std::path::PathBuf {
        dirs.config.join("effects")
    }

    /// Where the effect cards are kept: drawn once, read on every launch.
    pub fn cards_dir(dirs: &concat_host::dirs::AppDirs) -> std::path::PathBuf {
        dirs.data.join("cards")
    }

    /// Plans every picture package's card against the catalogue as it
    /// stands, sweeps away the cards no package draws any more, and draws
    /// the missing ones on a thread of their own, on a compositor isolated
    /// from the monitor on Windows and Vulkan - or, while a round is drawing already, asks
    /// for another when it ends.
    fn plan_cards(&mut self) {
        let dir = Self::cards_dir(&self.host.dirs);
        let cards = concat_host::cards::cards(Catalogue::builtin(), &dir);
        concat_host::cards::prune(&dir, &cards);
        self.card_paths = cards
            .iter()
            .map(|card| (card.id.clone(), card.path.clone()))
            .collect();
        let missing: Vec<concat_host::cards::Card> =
            cards.into_iter().filter(|card| !card.is_drawn()).collect();
        if missing.is_empty() {
            return;
        }
        if self.cards_busy {
            self.cards_again = true;
            return;
        }
        self.cards_busy = true;
        // DX12 background shader compilation/validation must not share the
        // window's device and error scopes. A bad card must not poison the
        // editor's rendering. Vulkan already opens its own device (#324).
        let compositor = if cfg!(windows) {
            None
        } else {
            self.host.monitor.off_thread()
        };
        let spawned = std::thread::Builder::new()
            .name("concat cards".to_owned())
            .spawn(move || {
                concat_host::cards::draw_all(&dir, &missing, compositor, |ids, done| {
                    crate::host::on_ui(move |studio, _, _| studio.cards_arrived(ids, done));
                });
            });
        if let Err(error) = spawned {
            log::warn!("cards: {error}");
            self.cards_busy = false;
        }
    }

    /// Cards have landed: `ids` are read again the next time the shelves
    /// are built. With `done` the round is over, and another is planned
    /// when the catalogue changed while it drew.
    fn cards_arrived(&mut self, ids: Vec<String>, done: bool) {
        {
            let mut art = self.look_art.borrow_mut();
            for id in &ids {
                art.remove(id);
            }
        }
        self.cards_drawn += ids.len() as u64;
        if done {
            self.cards_busy = false;
            if std::mem::take(&mut self.cards_again) {
                self.plan_cards();
            }
        }
    }

    /// Rebuilds the catalogue from the built-ins and the packages in
    /// `looks_dir`, and says in the window what would not load: the first
    /// reason and how many more, with every reason in the log, so an
    /// author sees a manifest or shader fault where they are looking
    /// rather than in a file they may not know exists. Returns how many
    /// failed. With `announce`, a clean reload is reported too, with the
    /// folder, which is how a newcomer learns where packages go.
    pub fn reload_packages(&mut self, announce: bool) -> usize {
        /// A custom package's shader runs once over a picture this many
        /// pixels a side before the package is offered: enough that a loop
        /// bounded in the thousands per pixel shows, and a real frame's
        /// worth of work does not.
        const TRIAL_SIDE: u32 = 512;
        /// How long that trial may take before the package is refused.
        const TRIAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
        let dir = Self::looks_dir(&self.host.dirs);
        // The trials run on a compositor of their own on the window's
        // device, never the monitor's: one that times out is dead from
        // then on, and a refused package must not take the preview with
        // it (audit 2026-10-04, #6). A dead one is replaced for the next.
        let monitor = &self.host.monitor;
        let mut trialist = None;
        let errors = Catalogue::install_with(&dir, &mut |package| {
            for pass in package.trial_passes() {
                if trialist.is_none() {
                    trialist = monitor.sibling();
                }
                let Some(gpu) = trialist.as_mut() else {
                    return Ok(());
                };
                let tried = gpu.trial_at(&pass, TRIAL_SIDE, TRIAL_TIMEOUT);
                if gpu.is_dead() {
                    trialist = None;
                }
                if let Err(why) = tried {
                    return Err(format!("its shader failed its trial: {why}"));
                }
            }
            Ok(())
        });
        for error in &errors {
            log::warn!("package: {error}");
        }
        // Every picture package's card: those drawn before are read as the
        // shelves need them, the rest drawn on a thread of their own.
        self.plan_cards();
        // A changed shader means a changed card: the stills are read again.
        self.look_art.borrow_mut().clear();
        // The folder as the watch will next see it, cards included, so a
        // reload does not read as a change and set off another.
        self.packages_seen = concat_effects::package_stamp(&dir);
        self.packages_pending = None;
        if let Some(first) = errors.first() {
            let message = if errors.len() == 1 {
                tf("studio.customPackageDidNot", &[first])
            } else {
                tf("studio.customPackagesDidNot", &[&errors.len(), first])
            };
            self.notify(&message, true);
        } else if announce {
            let count = Catalogue::builtin()
                .packages()
                .filter(|package| package.folder.is_some())
                .count();
            self.notify(
                &tf("studio.loadedCustomPackagesFrom", &[&count, &dir.display()]),
                false,
            );
        }
        errors.len()
    }

    /// Starts the watch on the effects folder: a poll every two seconds,
    /// and a reload once two polls in a row see the same changed folder.
    /// A package written or dropped in while the app runs then shows up on
    /// its own, and one that will not load says why, without a restart or
    /// the button.
    pub fn watch_packages(&mut self) {
        self.packages_watch.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(2),
            || {
                crate::host::Shell::with(|shell, app| {
                    let changed = shell.studio.borrow_mut().poll_packages();
                    if changed {
                        shell.studio.borrow_mut().refresh_art();
                        shell.studio.borrow().publish(&app, &shell.models);
                    }
                });
            },
        );
    }

    /// One tick of the watch: whether the catalogue was rebuilt.
    fn poll_packages(&mut self) -> bool {
        let now = concat_effects::package_stamp(&Self::looks_dir(&self.host.dirs));
        if now == self.packages_seen {
            self.packages_pending = None;
            return false;
        }
        if self.packages_pending != Some(now) {
            // Seen once; a copy may still be in progress. Next tick decides.
            self.packages_pending = Some(now);
            return false;
        }
        self.reload_packages(true);
        true
    }

    /// The Templates shelf saves appearance settings, never the project content.
    fn capture_animation_draft(&self)->Result<Option<concat_project::project_style::AnimationDraft>,String>{
        use concat_project::{animation_settings::{Settings,ui_endpoint},physics_motion::PhysicsControls,canvas_motion::SmartMotionExtra,project_style::AnimationDraft};
        let mut result=Ok(None);
        crate::host::Shell::with(|_,app|{
            let k=app.global::<Keyframes>();
            let raw=k.get_canvas_motion();
            let scales=k.get_smart_motion_scales();
            let settings=Settings{
                physics:PhysicsControls{strength:ui_endpoint(k.get_physics_strength(),0.1,2.0),
                    duration:ui_endpoint(k.get_physics_duration(),0.1,1.0),
                    speed:ui_endpoint(k.get_physics_speed(),0.25,3.0),
                    intensity:ui_endpoint(k.get_physics_intensity(),0.2,2.0)},
                canvas:bulk_presets::canvas_controls(&raw),
                corners:ui_endpoint(raw.corner_radius,0.0,0.2),
            };
            result=(||{
                let draft=AnimationDraft{selected:k.get_animation_selected(),phase:k.get_animation_phase(),
                    full:k.get_animation_full_index(),entrance:k.get_animation_in_index(),exit:k.get_animation_out_index(),
                    entrance_seconds:ui_endpoint(k.get_animation_in_seconds(),0.1,3600.0),
                    exit_seconds:ui_endpoint(k.get_animation_out_seconds(),0.1,3600.0),
                    smart:k.get_smart_motion_mode(),smart_scales:[scales.start as f64,scales.peak as f64,scales.end as f64],
                    smart_extra:SmartMotionExtra{rotation_degrees:scales.rotation as f64,easing:u8::try_from(scales.easing).map_err(|_|"Invalid easing")?,bezier:[scales.x1 as f64,scales.y1 as f64,scales.x2 as f64,scales.y2 as f64]},
                    settings:serde_json::to_value(settings).map_err(|e|e.to_string())?};
                draft.validate()?;Ok(Some(draft))
            })();
        });
        result
    }

    fn restore_animation_draft(draft:concat_project::project_style::AnimationDraft){
        use concat_project::canvas_motion::MotionEasing;
        let Ok(settings)=serde_json::from_value::<concat_project::animation_settings::Settings>(draft.settings)else{return;};
        let c=settings.canvas;
        let (sx,sy)=c.start_anchor.map_or((0.0,0.0),|v|(v[0],v[1]));
        let (ex,ey)=c.end_anchor.map_or((0.0,0.0),|v|(v[0],v[1]));
        crate::host::Shell::with(|_,app|{
            let k=app.global::<Keyframes>();
            k.set_animation_phase(draft.phase);k.set_animation_full_index(draft.full);
            k.set_animation_in_index(draft.entrance);k.set_animation_out_index(draft.exit);
            k.set_animation_in_seconds(draft.entrance_seconds as f32);k.set_animation_out_seconds(draft.exit_seconds as f32);
            k.set_animation_selected(draft.selected);k.set_smart_motion_mode(draft.smart);
            k.set_physics_strength(settings.physics.strength as f32);k.set_physics_duration(settings.physics.duration as f32);
            k.set_physics_speed(settings.physics.speed as f32);k.set_physics_intensity(settings.physics.intensity as f32);
            k.set_canvas_motion(CanvasMotionData{start_scale:c.start_scale as f32,middle_scale:c.middle_scale as f32,
                peak_time:c.peak_time as f32,auto_fit:c.auto_fit,end_scale:c.end_scale as f32,duration:c.duration_seconds as f32,
                delay:c.delay_seconds as f32,entry_seconds:c.entry_seconds as f32,hold_seconds:c.hold_seconds as f32,exit_seconds:c.exit_seconds as f32,
                focus_middle_x:c.focus_middle[0] as f32,focus_middle_y:c.focus_middle[1] as f32,focus_hold:c.focus_hold_seconds as f32,
                speed:c.speed as f32,strength:c.strength as f32,intensity:c.intensity as f32,blur:c.blur as f32,reverse:c.reverse,
                custom_anchors:c.start_anchor.is_some()||c.end_anchor.is_some(),start_x:sx as f32,start_y:sy as f32,end_x:ex as f32,end_y:ey as f32,
                easing:match c.easing{MotionEasing::Linear=>0,MotionEasing::Smooth=>1,MotionEasing::Cinematic=>2},
                seed:c.seed.min(i32::MAX as u64) as i32,corner_radius:settings.corners as f32});
            let e=draft.smart_extra;let [start,peak,end]=draft.smart_scales;
            k.set_smart_motion_scales(SmartMotionScales{start:start as f32,peak:peak as f32,end:end as f32,rotation:e.rotation_degrees as f32,
                easing:i32::from(e.easing),x1:e.bezier[0] as f32,y1:e.bezier[1] as f32,x2:e.bezier[2] as f32,y2:e.bezier[3] as f32});
            // Do not invoke restore-current: it reloads global defaults and
            // calls back into the Studio while the apply transaction is active.
        });
    }

    fn capture_project_style(&self)->Result<concat_project::project_style::ProjectStyle,String>{
        let session=self.session.as_ref().ok_or("No project is open")?;
        let mut style=concat_project::project_style::capture(session.project())?;
        let mut canvas_draft=None;
        crate::host::Shell::with(|_,app|{
            let panel=app.global::<CanvasPresets>();
            if let Ok(mut config)=concat_project::canvas_preset::Config::from_json(panel.get_profile().as_str()){
                config.headline.text.clear();config.badge.text.clear();config.adaptive_palette=None;
                canvas_draft=Some(config);
            }
        });
        let draft=concat_project::project_style::AuthoringSettings{
            transition_duration:self.transition_draft_duration,
            transition_intensity:self.transition_draft_intensity,
            selected_effect:self.effect_selected.as_deref().map(|id|self.effect_application(id)),
            animation:self.capture_animation_draft()?,
            canvas_draft,
        };
        draft.validate()?;
        style.authoring=Some(draft);
        Ok(style)
    }

    fn restore_project_style_authoring(&mut self,draft:Option<concat_project::project_style::AuthoringSettings>){
        let Some(draft)=draft else{return;};
        self.transition_draft_duration=draft.transition_duration;
        self.transition_draft_intensity=draft.transition_intensity;
        if let Some(effect)=draft.selected_effect.filter(|e|Self::effect_package(&e.id).is_some()){
            self.effect_drafts.insert(effect.id.clone(),effect.params);
            self.effect_selected=Some(effect.id);
        }
        if let Some(animation)=draft.animation{Self::restore_animation_draft(animation);}
        if let Some(mut config)=draft.canvas_draft{
            crate::host::Shell::with(|_,app|{
                // Keep destination draft labels; the template contains no words.
                if let Ok(old)=concat_project::canvas_preset::Config::from_json(app.global::<CanvasPresets>().get_profile().as_str()){
                    config.headline.text=old.headline.text;config.badge.text=old.badge.text;
                }
                crate::canvas_publish(&app,&config);
            });
        }
        // Do not save these values as application-wide defaults.
    }

    pub(crate) fn save_project_style(&mut self,name:&str) {
        self.flush_commit();
        let result=(||->Result<String,String>{
            let style=self.capture_project_style()?;
            let name=if name.trim().is_empty(){format!("{} style",self.project_name)}else{name.trim().to_owned()};
            templates::styles::save(&self.host.dirs.config,&name,style)?;
            Ok(format!("Saved project style: {name} (settings only)"))
        })();
        match result{Ok(message)=>self.notify(&message,false),Err(error)=>self.notify(&error,true)}
    }

    pub(crate) fn manage_project_style(&mut self,mode:&str,id:&str,name:&str){
        self.flush_commit();
        let result=(||->Result<serde_json::Value,String>{
            if self.session.is_none(){return Err("No project is open".into());}
            if self.compound_edit_scope.is_some(){return Err("Exit compound editing before changing a project style".into());}
            let style=if mode=="style_update"{Some(self.capture_project_style()?)}else{None};
            templates::styles::manage(&self.host.dirs.config,mode,id,name,style,None)
        })();
        match result{
            Ok(report)=>self.notify(&format!("Project template {}: {}",mode.trim_start_matches("style_"),report["name"].as_str().unwrap_or(id)),false),
            Err(error)=>self.notify(&error,true),
        }
    }

    pub(crate) fn apply_project_style(&mut self,name:&str) {
        self.flush_commit();
        let prepared=(||->Result<_,String>{
            if self.compound_edit_scope.is_some(){return Err("Exit compound editing before applying a project style".into());}
            let session=self.session.as_ref().ok_or("No project is open")?;
            let style=templates::styles::load(&self.host.dirs.config,name)?;
            let locked:Vec<String>=self.timeline().tracks.iter().filter(|t|self.locked(&t.id)).map(|t|t.id.clone()).collect();
            let plan=concat_api::native_production::project_style_plan(&style,session.project(),&locked)?;
            Ok((session.project().clone(),std::path::PathBuf::from(session.path()),plan))
        })();
        let (project,project_dir,mut plan)=match prepared{Ok(v)=>v,Err(e)=>{self.notify(&e,true);return;}};
        let revision=self.revision;
        let timeline_id=self.timeline().id.clone();
        let adaptive=plan.commands.iter().any(|c|matches!(c,Command::ApplyCanvasPreset{config,..} if config.background=="adaptive"));
        if adaptive{
            spawn_in_project(move ||{
                templates::styles::resolve_adaptive(&project,&project_dir,None,&mut plan)?;
                Ok::<_,String>(plan)
            },move |studio,_,_,result|{
                studio.flush_commit();
                if studio.revision!=revision||studio.timeline().id!=timeline_id||studio.compound_edit_scope.is_some(){
                    studio.notify("Project changed during style preparation; apply again.",true);return;
                }
                match result{Ok(plan)=>studio.commit_project_style(plan),Err(error)=>studio.notify(&error,true)}
            });
        }else{self.commit_project_style(plan);}
    }

    fn commit_project_style(&mut self,plan:concat_project::project_style::ApplyPlan){
        let message=format!("Applied style to {} targets; {} protected targets skipped",plan.targets,plan.skipped);
        match self.apply_result(Command::Batch{commands:plan.commands}){
            Ok(_)=>{self.restore_project_style_authoring(plan.authoring);self.notify(&message,false);},Err(error)=>self.notify(&error,true)
        }
    }

    pub fn save_template(&mut self) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let document = session.document();
        let settings = session.settings();
        let path = session.path().to_owned();
        let name = format!("{} template", self.project_name);
        let config = self.host.dirs.config.clone();
        spawn(
            move || templates::save(&config, &document, &settings, &path, &name),
            |studio, _, _, result| match result {
                Ok(info) => studio.notify(&tf("studio.savedTemplate", &[&info.name]), false),
                Err(error) => studio.notify(&error, true),
            },
        );
    }

    // ── notices ──

    /// Raises the bottom-right notice. Every caller is some other handler
    /// that has just done - or refused to do - the thing it is reporting, so
    /// this only records; the publish that handler was going to make anyway
    /// is what puts it on screen.
    pub fn notify(&mut self, message: &str, failed: bool) {
        self.toast.token += 1;
        self.toast.message = message.into();
        self.toast.failed = failed;
    }

    // ── publishing ──

    pub fn publish(&self, app: &App, models: &Models) {
        app.set_c_builder_home(self.cb_home);
        self.builder_publish_preview(app);
        app.set_cb_generating(self.cb_generation_cancel.is_some());
        app.set_cb_used_pending(self.cb_pending_used.is_some());
        app.set_cb_generated_project(self.cb_generated_project.as_str().into());
        app.set_cb_output_folder(self.cb_output_folder.as_str().into());
        self.publish_caption_preview(app);
        // The tray's three menu labels and the tooltips' bare-letter
        // hints, spelled from the keymap so a rebind moves the words
        // with the key. An action left unbound shows an em dash rather
        // than an empty bracket: there is a key, there just is not one
        // now.
        let hint = |id: &str| {
            let shown = keymap::label(&self.prefs, id);
            if shown.is_empty() {
                "—".to_owned()
            } else {
                shown
            }
        };
        let editor = app.global::<Editor>();
        editor.set_transition_sfx_enabled(self.project().transition_sfx_enabled());
        let canvas_stars = concat_project::canvas_preset::ACTIVE_PRESETS
            .into_iter()
            .map(|id| format!("canvas:{id}"))
            .map(|id| self.prefs.canvas_preset_favourites.iter().any(|held| held == &id))
            .collect::<Vec<_>>();
        app.global::<crate::ui::CanvasPresets>()
            .set_favourites(ModelRc::new(VecModel::from(canvas_stars)));
        editor.set_cb_media_folder(self.c_builder.folder.clone().into());
        editor.set_cb_intro_count(self.c_builder.intro_assets.len().min(i32::MAX as usize) as i32);
        editor.set_cb_narration(self.c_builder.narration.clone().into());
        editor.set_cb_project_folder(self.c_builder.project_folder.clone().into());
        editor.set_cb_duration(self.c_builder.duration.unwrap_or_default() as f32);
        editor.set_cb_status(self.c_builder.status.clone().into());
        editor.set_cb_generation_stage(self.c_builder.generation_stage.clone().into());
        editor.set_cb_generation_step(self.c_builder.generation_step);
        let readiness = self.c_builder_readiness(self.c_builder_profile(""));
        editor.set_cb_readiness_name(readiness.name);
        editor.set_cb_readiness_narration(readiness.narration);
        editor.set_cb_readiness_media(readiness.media);
        editor.set_cb_readiness_selection(readiness.selection);
        editor.set_cb_readiness_planning(readiness.planning);
        editor.set_cb_readiness_output(readiness.output);
        editor.set_cb_readiness_intro(readiness.intro);
        editor.set_cb_readiness_music(readiness.music);
        editor.set_cb_readiness_ready(readiness.ready);
        editor.set_cb_readiness_pending(readiness.pending);
        editor.set_cb_readiness_message(readiness.message.into());
        editor.set_cb_keywords(self.c_builder.keyword_summary.clone().into());
        editor.set_cb_image_count(self.c_builder.images().min(i32::MAX as usize) as i32);
        editor.set_cb_video_count(self.c_builder.videos().min(i32::MAX as usize) as i32);
        editor.set_cb_probed(self.c_builder.probed.min(i32::MAX as usize) as i32);
        editor.set_cb_reused(self.c_builder.reused.min(i32::MAX as usize) as i32);
        editor.set_cb_scan_done(self.c_builder.scan_done.min(i32::MAX as usize) as i32);
        editor.set_cb_scan_total(self.c_builder.scan_total.min(i32::MAX as usize) as i32);
        editor.set_cb_busy(self.c_builder.scanning);
        editor.set_cb_project_name(self.c_builder.project_name.as_str().into());
        editor.set_cb_project_intro_available(self.c_builder.project_intro_available);
        editor.set_cb_intro_enabled(self.c_builder.intro_settings.enabled);
        editor.set_cb_intro_automatic_duration(self.c_builder.intro_settings.automatic_duration);
        let intro_manual_display=if self.c_builder.intro_settings.manual_duration_seconds>0.0 {
            self.c_builder.intro_settings.manual_duration_seconds
        } else {
            self.c_builder.project_intro_auto_duration.max(self.c_builder.project_intro_narration_duration).max(2.0)
        };
        editor.set_cb_intro_manual_duration(format!("{:.2}",intro_manual_display).into());
        editor.set_cb_intro_min_clip_seconds(format!("{:.2}",self.c_builder.intro_settings.min_clip_seconds).into());
        editor.set_cb_intro_max_clip_seconds(format!("{:.2}",self.c_builder.intro_settings.max_clip_seconds).into());
        editor.set_cb_intro_narration_duration(self.c_builder.project_intro_narration_duration as f32);
        editor.set_cb_intro_auto_duration(self.c_builder.project_intro_auto_duration as f32);
        editor.set_cb_intro_settings_saved(self.c_builder.intro_settings_saved);
        editor.set_cb_music_enabled(self.c_builder.music_settings.enabled);
        editor.set_cb_music_normal_volume((self.c_builder.music_settings.normal_volume * 100.0) as f32);
        editor.set_cb_music_supporting_volume((self.c_builder.music_settings.supporting_volume * 100.0) as f32);
        editor.set_cb_planning_saved(self.c_builder.planning_settings_saved);
        editor.set_cb_music_saved(self.c_builder.music_settings_saved);
        editor.set_cb_name_save_status(self.c_builder.name_save_status.clone().into());
        editor.set_cb_name_preview(self.c_builder.naming_preview().into());
        let selection_profile=self.c_builder_profile("").unwrap_or_default();
        editor.set_cb_profile(serde_json::to_string_pretty(&selection_profile).unwrap_or_default().into());
        editor.set_cb_preview(self.c_builder.preview.clone().into());
        editor.set_cb_plan_opening((selection_profile.curve.first().map_or(0.65,|a|a.video)*100.).round() as f32);
        editor.set_cb_plan_closing((selection_profile.curve.last().map_or(0.05,|a|a.video)*100.).round() as f32);
        editor.set_cb_plan_intro(if self.c_builder.intro_assets.is_empty(){0.0}else{
            selection_profile.video_intro_seconds.min((self.c_builder.duration.unwrap_or(0.0)/3.0).floor() as u32) as f32
        });
        editor.set_cb_plan_image_min(format!("{}",selection_profile.image_seconds[0]).into());
        editor.set_cb_plan_image_max(format!("{}",selection_profile.image_seconds[1]).into());
        editor.set_cb_plan_video_min(format!("{}",selection_profile.video_seconds[0]).into());
        editor.set_cb_plan_video_max(format!("{}",selection_profile.video_seconds[1]).into());
        editor.set_cb_plan_max_videos(selection_profile.max_videos.to_string().into());
        editor.set_cb_plan_max_images(selection_profile.max_images.to_string().into());
        editor.set_cb_plan_repeat_limit(selection_profile.repeat_limit.to_string().into());
        editor.set_cb_plan_seed(selection_profile.seed.to_string().into());

        let(images,image_summary)=self.c_builder_keyword_rows(false,&selection_profile);
        let(videos,video_summary)=self.c_builder_keyword_rows(true,&selection_profile);
        sync(&models.cb_image_keywords, images);
        sync(&models.cb_video_keywords, videos);
        editor.set_cb_image_keywords(models.cb_image_keywords.clone().into());
        editor.set_cb_video_keywords(models.cb_video_keywords.clone().into());
        editor.set_cb_image_selection_summary(image_summary.into());editor.set_cb_video_selection_summary(video_summary.into());
        editor.set_cb_videos_enabled(selection_profile.media_selection.as_ref().is_some_and(|s|s.videos_enabled));
        editor.set_cb_overall_video_ratio(selection_profile.overall_video_percent.or(self.prefs.c_builder_video_ratio).unwrap_or(30).min(100) as f32);
        editor.set_keys_undo(hint("undo").into());
        editor.set_keys_redo(hint("redo").into());
        editor.set_keys_split(hint("split").into());
        editor.set_keys_split_tool(hint("split-tool").into());
        editor.set_keys_delete_left(hint("delete-left").into());
        editor.set_keys_delete_right(hint("delete-right").into());
        editor.set_keys_pan(hint("pan").into());
        editor.set_keys_preview_axis(hint("preview-axis").into());
        self.publish_lanes(app, models);
        self.publish_chrome(app, models);
        self.publish_dock(app, models);
    }

    pub fn publish_dock(&self, _app: &App, models: &Models) {
        let out = self.dock_layout();
        sync(&models.seats, out.seats);
        sync(&models.dividers, out.dividers);
        // A timeline put back while something plays brings its meters
        // with it; one taken away stops them at their next tick.
        self.wake_meters();
    }

    /// The window is a phone's: the lanes keep the playhead at their middle
    /// and glide under it. See `platform::phone` and `TimelinePane::centred`.
    pub fn set_phone(&mut self, phone: bool) {
        self.lanes.centred = phone;
        self.meters.phone = phone;
        let playhead = self.playhead;
        self.lanes.recentre(playhead);
    }

    /// Shows the compact dock, or the wide one, keeping whichever is put
    /// away whole; see `COMPACT_WIDTH`.
    pub fn set_compact(&mut self, compact: bool) {
        if compact != self.compact {
            std::mem::swap(&mut self.dock, &mut self.dock_aside);
            self.compact = compact;
        }
    }

    pub fn dock_layout(&self) -> DockLayout {
        let mut out = DockLayout::default();
        let (width, height) = self.workspace;
        if width > SEAT_GAP * 2.0 && height > SEAT_GAP * 2.0 {
            lay_out(
                &self.dock,
                (
                    SEAT_GAP,
                    SEAT_GAP,
                    width - 2.0 * SEAT_GAP,
                    height - 2.0 * SEAT_GAP,
                ),
                &mut out,
            );
        }
        out
    }

    pub fn split_extent(&self, index: usize) -> Option<f32> {
        self.dock_layout().extents.get(index).copied()
    }

    pub fn split_ratio(&self, index: usize) -> Option<f32> {
        match self.dock.at(&self.dock.split_path(index)?) {
            Dock::Split { ratio, .. } => Some(*ratio),
            _ => None,
        }
    }

    /// The monitor's picture alone: what a frame arriving during playback
    /// changes.
    pub fn publish_frame(&self, app: &App) {
        self.publish_caption_preview(app);
        app.global::<Editor>()
            .set_preview_frame(self.monitor.image.clone());
    }

    /// The timeline and the readouts that follow it: what runs on every
    /// event of a scrub, a drag, a trim or a knob.
    pub fn publish_lanes(&self, app: &App, models: &Models) {
        let editor = app.global::<Editor>();
        let project = self.project();
        sync(
            &models.tabs,
            project
                .timelines
                .iter()
                .map(|timeline| TimelineTabData {
                    id: timeline.id.as_str().into(),
                    name: if timeline.id==project.active_timeline_id&&self.compound_edit_scope.is_some(){format!("{} / Compound",timeline.name).into()}else{timeline.name.as_str().into()},
                })
                .collect(),
        );

        let timeline = self.timeline();
        let compounds = self.collapsed_compounds();
        let parent_transitions=concat_project::compound::parent_transitions(timeline).unwrap_or_default();
        let parent_boundaries=concat_project::compound::parent_transition_boundaries(timeline).unwrap_or_default();
        let heights = self.lane_heights_for_compounds(&compounds);
        let mut top = 0.0;
        sync(
            &models.tracks,
            timeline
                .tracks
                .iter()
                .rev()
                .zip(heights)
                .map(|(lane, height)| {
                    let row = TrackData {
                        id: lane.id.as_str().into(),
                        visible: lane.visible,
                        muted: lane.muted,
                        locked: self.locked(&lane.id),
                        size: self.lane_size(&lane.id),
                        height,
                        top,
                    };
                    top += height;
                    row
                })
                .collect(),
        );

        // Only the clips near the view: what the lanes show plus a screen
        // either side; see `TimelinePane::published_span`.
        let span = self.lanes.published_span();
        sync(
            &models.clips,
            timeline
                .clips
                .iter()
                .filter(|clip| {
                    if !self.scoped_clip(clip){return false;}
                    if let Some((anchor,start,duration,_))=self.scoped_collapsed(clip).and_then(|g|compounds.get(g)){
                        return anchor.id==clip.id&&crate::panes::timeline::TimelinePane::shows(span,*start as f32,*duration as f32);
                    }
                    crate::panes::timeline::TimelinePane::shows(span,clip.start as f32,clip.duration as f32)
                })
                .map(|clip| {
                    let collapsed=self.scoped_collapsed(clip);
                    let surface_id=collapsed.unwrap_or(clip.id.as_str());
                    let parent_transition=parent_transitions.get(surface_id).filter(|record|
                        parent_boundaries.iter().any(|boundary|
                            boundary.scope_id==record.scope_id
                            &&boundary.outgoing_id==record.outgoing_id
                            &&boundary.incoming_id==record.incoming_id
                            &&self.parent_surface_visible_in_scope(&boundary.outgoing_id)
                            &&self.parent_surface_visible_in_scope(&boundary.incoming_id)));
                    let transition_duration=if let Some(record)=parent_transition{
                        record.transition.duration as f32
                    }else if collapsed.is_some(){0.0}else{
                        clip.transition_in.as_ref().map(|transition|transition.duration as f32).unwrap_or(0.0)
                    };
                    let transition_selected=transition_duration>0.0
                        &&self.transition_selected.as_deref()==Some(surface_id);
                    if let Some((_,start,duration,count))=collapsed.and_then(|g|compounds.get(g)){
                        return ClipData{id:clip.id.as_str().into(),name:format!("Compound Clip ({count})").into(),
                            kind:ClipKind::Filter,row:self.row_of(&clip.track_id),start:*start as f32,duration:*duration as f32,
                            selected:self.selection.iter().any(|id|id==&clip.id),compound:true,
                            transition_selected,transition_duration,..Default::default()};
                    }
                    let wave =
                        if matches!(clip.kind, model::ClipKind::Audio | model::ClipKind::Video) {
                            self.wave(clip)
                        } else {
                            Default::default()
                        };
                    ClipData {
                        id: clip.id.as_str().into(),
                        name: clip.name.as_str().into(),
                        kind: kind_of(clip),
                        row: self.row_of(&clip.track_id),
                        start: clip.start as f32,
                        duration: clip.duration as f32,
                        selected: self.selection.iter().any(|id| id == &clip.id),
                        transition_selected,
                        compound: false,
                        fx: clip.video_effects.iter().any(|effect| effect.enabled),
                        transition_duration,
                        fade_in: clip.fade_in as f32,
                        fade_out: clip.fade_out as f32,
                        volume: clip.volume as f32,
                        text_body: clip
                            .text
                            .as_ref()
                            .map(|text| text.content.as_str())
                            .unwrap_or_default()
                            .into(),
                        wave: wave.0,
                        wave_from: wave.1,
                        wave_span: wave.2,
                        has_audio: self.clip_has_sound(clip),
                        strip: self.strip_of(clip),
                    }
                })
                .collect(),
        );

        // What is under the playhead. The topmost picture wins, the way the
        // compositor stacks them.
        let playhead = f64::from(self.playhead);
        let showing = timeline
            .clips
            .iter()
            .filter(|clip| {
                (clip.kind.is_visual()
                    || matches!(clip.kind, model::ClipKind::Text | model::ClipKind::Shape))
                    && clip.start <= playhead
                    && playhead < clip.start + clip.duration
            })
            .max_by_key(|clip| -self.row_of(&clip.track_id));
        editor.set_has_picture(showing.is_some());
        editor.set_preview_clip_name(
            showing
                .map(|clip| clip.name.as_str())
                .unwrap_or_default()
                .into(),
        );
        editor.set_preview_duration(self.duration());
        editor.set_playhead_free(!self.prefs.playhead_stops_at_end);
        editor.set_playing(self.playing);
        self.publish_frame(app);
        sync(&models.stage, self.stage_items());
        sync(&models.guides, self.stage_guides.clone());
        let (path, width, erase) = self.stroke_overlay();
        editor.set_stroke_path(path.into());
        editor.set_stroke_width(width);
        editor.set_stroke_erase(erase);
        editor.set_brush_tool(self.brush as i32);
        editor.set_brush_size(self.brush_size as f32);
        editor.set_painting(self.painting);

        editor.set_drop(match &self.drop {
            Some(plan) => DropData {
                active: true,
                kind: plan.kind,
                label: plan.label.as_str().into(),
                start: plan.start,
                duration: plan.duration,
                row: plan.row,
            },
            None => DropData::default(),
        });

        app.global::<crate::ui::TimelineDrag>().set_feedback(self.drag_feedback.clone());
        app.global::<crate::ui::TimelineDrag>().set_ripple(self.drag_ripple);
        app.global::<crate::ui::TimelineDrag>().set_duplicate(self.drag_duplicate);
        app.global::<crate::ui::TimelineDrag>().set_spacer(self.spacer_mode);
        app.global::<crate::ui::TimelineDrag>().set_group_selected(self.selection.iter().any(|id|self.clip(id).is_some_and(|c|concat_project::drag_edit::group_of(c).is_some())));
        let overlays=app.global::<crate::ui::OverlayControls>();
        // A live library edit may delete or rename the currently staged preset.
        if overlays.get_preset().as_str().strip_prefix("custom:").is_some_and(|name| !self.prefs.overlay_presets.contains_key(name)) {
            overlays.set_selected_custom("".into());
            overlays.set_preset("".into());
            overlays.set_preset_label(if overlays.get_smart_template_mode() { "Choose typography".into() } else { "Choose a preset".into() });
            overlays.set_template_fields(ModelRc::new(VecModel::from(Vec::<CatalogueEntryData>::new())));
        }
        let selected_group=self.selected_overlay_group().filter(|group|!overlays.get_smart_template_mode()||self.timeline().clips.iter().any(|clip|
            clip.kind==model::ClipKind::Text&&concat_project::drag_edit::group_of(clip)==Some(group.as_str())));
        overlays.set_typography_target(self.typography_save_target().map(|(id,_)|id).unwrap_or_default().into());
        let recipe=overlays.get_selected_custom();
        let recipe=self.prefs.overlay_presets.get(recipe.as_str());
        let counts=|scope|recipe.and_then(|recipe|self.typography_matching_targets(recipe,scope,overlays.get_typography_motion_mode()).ok())
            .map(|(targets,protected,incompatible)|(targets.len() as i32,(protected+incompatible) as i32)).unwrap_or_default();
        let (selected,selected_skipped)=counts(1);let (all,all_skipped)=counts(2);
        overlays.set_typography_selected_count(selected);
        overlays.set_typography_compatible_count(all);
        overlays.set_typography_selected_skipped(selected_skipped);
        overlays.set_typography_all_skipped(all_skipped);
        let master=recipe.and_then(|r|r["templateLinkId"].as_str());
        let mut linked=std::collections::BTreeSet::new();let mut selected_linked=std::collections::BTreeSet::new();
        let selected_groups=self.typography_target_groups(1).into_iter().collect::<std::collections::BTreeSet<_>>();
        for c in &self.timeline().clips{
            if let Some(link)=c.extra.get("concatTypographyLink"){
                let group=concat_project::drag_edit::group_of(c).unwrap_or(c.id.as_str()).to_owned();
                if master.is_some()&&link["id"].as_str()==master{linked.insert(group.clone());}
                if selected_groups.contains(&group){selected_linked.insert(group);}
            }
        }
        overlays.set_typography_linked_count(linked.len() as i32);
        overlays.set_typography_selected_linked_count(selected_linked.len() as i32);
        overlays.set_group_id(selected_group.unwrap_or_default().into());
        overlays.set_can_save_typography(self.typography_save_target().is_some());
        overlays.set_authored_text(!self.selection.is_empty()&&self.selection.iter().all(|id|self.clip(id).is_some_and(Self::typography_title)));
        let (instance_group,instance_fields)=self.selected_template_instance().unwrap_or_default();
        overlays.set_instance_typography(!instance_group.is_empty()&&self.timeline().clips.iter().any(|c|concat_project::compound::contains(c,&instance_group)&&c.extra.get("concatTypographyInstance").and_then(serde_json::Value::as_bool)==Some(true)));
        let old_fields=overlays.get_instance_fields();
        if overlays.get_instance_group().as_str()!=instance_group.as_str()||old_fields.row_count()!=instance_fields.len()||
            instance_fields.iter().enumerate().any(|(i,row)|old_fields.row_data(i).is_none_or(|old|
                old.id!=row.id||old.category!=row.category||old.description!=row.description||old.group!=row.group||old.name!=row.name)){
            overlays.set_instance_group(instance_group.into());
            overlays.set_instance_fields(ModelRc::new(VecModel::from(instance_fields)));
        }
        overlays.set_mask_target(self.selected_parent_id().is_none() && self.sole_selection()
            .and_then(|id| self.clip(&id)).is_some_and(|c| self.scoped_clip(c)
                && self.scoped_collapsed(c).is_none()
                && !self.locked(&c.track_id)
                && self.timeline().track(&c.track_id).is_some_and(|t| t.visible)
                && c.extra.get("concatOverlayMember").and_then(serde_json::Value::as_bool) == Some(true)
                && !c.extra.contains_key("canvasOwner")
                && matches!(c.kind, model::ClipKind::Image | model::ClipKind::Video | model::ClipKind::Text | model::ClipKind::Shape)));
        overlays.set_custom_names(ModelRc::new(VecModel::from(self.prefs.overlay_presets.iter().filter(|(_,recipe)|recipe["typographyOnly"]!=true).map(|(name,_)|SharedString::from(name.as_str())).collect::<Vec<_>>())));
        overlays.set_favourites(ModelRc::new(VecModel::from(self.prefs.overlay_favourites.iter().filter(|id|!id.strip_prefix("custom:").and_then(|name|self.prefs.overlay_presets.get(name)).is_some_and(|recipe|recipe["typographyOnly"]==true)).map(|s|SharedString::from(s.as_str())).collect::<Vec<_>>())));
        overlays.set_collection_names(ModelRc::new(VecModel::from(self.prefs.overlay_asset_collections.keys().map(|name|SharedString::from(name.as_str())).collect::<Vec<_>>())));
        let selected_collection=overlays.get_selected_collection();
        if !selected_collection.as_str().is_empty()&&!self.prefs.overlay_asset_collections.contains_key(selected_collection.as_str()){
            overlays.set_selected_collection("".into());
            overlays.set_collection_filter_enabled(false);
        }
        let selected_collection=overlays.get_selected_collection();
        let collection_filter=if overlays.get_collection_filter_enabled()&&!selected_collection.as_str().is_empty(){Some(selected_collection.to_string())}else{None};
        let cards=self.overlay_cards(overlays.get_section(),overlays.get_query().as_str(),collection_filter.as_deref(),overlays.get_availability_filter());
        let current=overlays.get_entries();
        if current.row_count()!=cards.len()||cards.iter().enumerate().any(|(i,c)|current.row_data(i).is_none_or(|old|old.id!=c.id||old.name!=c.name||old.favourite!=c.favourite||old.tags!=c.tags||old.user_tags!=c.user_tags||old.art!=c.art)){
            overlays.set_entries(ModelRc::new(VecModel::from(cards)));
        }
        self.publish_animation_timing(app);
        editor.set_selected_clip(self.selected());
        let ducking = app.global::<MusicDucking>();
        ducking.set_busy(self.ducking_epoch == Some(crate::host::project_epoch()));
        ducking.set_owned(self.sole_selection().and_then(|id| self.clip(&id)).is_some_and(concat_project::commands::owns_music_ducking));
        let labels: Vec<SharedString> = self.sole_selection().map(|id| self.ducking_tracks(&id))
            .unwrap_or_default().into_iter().map(|(label, _)| label.into()).collect();
        let shown = ducking.get_narration_tracks();
        if shown.row_count() != labels.len() || labels.iter().enumerate().any(|(i, label)| shown.row_data(i).as_ref() != Some(label)) {
            ducking.set_narration_tracks(ModelRc::new(VecModel::from(labels)));
        }
        let layout = self.selected();
        app.global::<crate::ui::Keyframes>().set_layout_clip(crate::ui::LayoutSelectionData {
            present:layout.present, editable:if let Some(group)=self.selected_parent_id(){self.timeline().clips.iter().filter(|c|concat_project::compound::contains(c,&group)).all(|c|!self.locked(&c.track_id)&&self.timeline().track(&c.track_id).is_some_and(|t|t.visible))}else{self.can_edit_layout()}, count:if self.selected_parent_id().is_some(){1}else{self.selection.len() as i32}, kind:layout.kind, scale:layout.scale, offset_x:layout.offset_x, offset_y:layout.offset_y, rotation:layout.rotation,opacity:layout.opacity,flip_h:layout.flip_h,flip_v:layout.flip_v,
        });
        editor.set_selected_transition(self.selected_transition_data());
        // The background and Fit and Fill, on their own global: the Details
        // panel, the Video panel and the phone all read it.
        self.publish_backdrop(app);
        // Written only when it differs: a fresh model is a change to every
        // binding that reads it, and this one is read on every publish.
        let labels = self.audio_track_labels();
        let shown = editor.get_audio_tracks();
        let same = shown.row_count() == labels.len()
            && labels
                .iter()
                .enumerate()
                .all(|(row, label)| shown.row_data(row).as_ref() == Some(label));
        if !same {
            editor.set_audio_tracks(slint::ModelRc::new(VecModel::from(labels)));
        }
        // The keyframe cluster's state, on its own global: every keyable row
        // in the inspector reads it, and none of them is threaded to.
        let parent_parameters=self.selected_parent_transition().map(|record|record.transition.params);
        let parameters=parent_parameters.as_ref().or_else(||self.selected_transition()
            .and_then(|clip|clip.transition_in.as_ref().map(|transition|&transition.params)));
        app.global::<crate::ui::TransitionControls>().set_params(parameters
            .and_then(|params|serde_json::to_string_pretty(params).ok()).unwrap_or_else(||"{}".into()).into());
        let keys = app.global::<Keyframes>();
        let physics_stars: Vec<bool> = (0..62).filter_map(bulk_presets::animation_favourite_id)
            .map(|preset| self.prefs.physics_motion_favourites.iter().any(|id| id == preset))
            .collect();
        keys.set_physics_favourites(slint::ModelRc::new(VecModel::from(physics_stars)));
        use concat_project::unified_motion::{self,Phase};
        let compatible=|phase|slint::ModelRc::new(VecModel::from((0..62).map(|i|unified_motion::compatible(i,phase)).collect::<Vec<bool>>()));
        keys.set_animation_in_compatible(compatible(Phase::In));
        keys.set_animation_out_compatible(compatible(Phase::Out));
        keys.set_animation_combo_compatible(compatible(Phase::Combo));
        // These stable particle package IDs use the same preference store as
        // effect-library stars, so Favorites browsing uses the same list.
        let particle_stars = [
            "stars", "gold-sparkles", "embers", "fireflies", "bokeh",
            "dust-motes", "snow", "rain", "ash", "light-leaks",
            "shooting-stars", "confetti",
            "black-dust", "dark-ash", "black-smoke", "dark-debris", "black-confetti", "dark-grunge", "dark-film-grain", "dark-ink",
        ].into_iter().map(|id| {
            self.prefs.favourites.iter().any(|saved| saved == &format!("concat.particles-{id}"))
        }).collect::<Vec<_>>();
        app.global::<crate::ui::ParticleBulk>()
            .set_favourites(slint::ModelRc::new(VecModel::from(particle_stars)));
        // The Keyframes panel: set whole, since a row holds a model of its
        // keys and cannot be compared for a diff.
        models.key_editor_rows.set_vec(self.key_editor_rows());
        app.global::<KeyEditor>().set_at(
            self.inspector_clip().as_ref().map_or(0.0, |clip| place_in(clip, self.playhead) as f32),
        );
        let rows = self.key_rows();
        keys.set_available(!rows.is_empty());
        sync(&models.key_rows, rows);
        let fonts = Some(self.fonts_fingerprint());
        let searched = Some({
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            (fonts, &self.font_query).hash(&mut hasher);
            hasher.finish()
        });
        if self.fonts_published.get() != fonts || self.font_search_published.get() != searched {
            self.fonts_published.set(fonts);
            self.font_search_published.set(searched);
            let families = self.font_families();
            let query = self.font_query.trim().to_lowercase();
            sync(
                &models.font_matches,
                families
                    .iter()
                    .filter(|family| query.is_empty() || family.to_lowercase().contains(&query))
                    .map(SharedString::from)
                    .collect(),
            );
            sync(
                &models.font_families,
                families.into_iter().map(SharedString::from).collect(),
            );
        }
        editor.set_inspector_jump_token(self.inspector_jump.0);
        editor.set_library_audition(self.audition_of().unwrap_or("").into());
        editor.set_inspector_jump_tab(self.inspector_jump.1.into());
        editor.set_inspector_jump_section(self.inspector_jump.2.into());
        let active = project
            .timelines
            .iter()
            .position(|timeline| timeline.id == project.active_timeline_id)
            .unwrap_or(0);
        editor.set_timeline_current_tab(active as i32);
        editor.set_playhead(self.playhead);
        sync(&models.key_marks, self.key_marks());
        editor.set_scroll_left(self.lanes.scroll_left);
        editor.set_seconds_per_pixel(self.lanes.seconds_per_pixel);
        let bounds=self.compound_view_bounds();
        editor.set_timeline_ruler_origin(bounds.map_or(0.0,|b|b.0));
        editor.set_timeline_ruler_end(bounds.map_or(-1.0,|b|b.1));
        editor.set_duration_seconds(bounds.map_or_else(||self.duration(),|b|b.1));
        editor.set_frame_rate(self.frame_rate());
        editor.set_tool(self.lanes.tool);
        editor.set_snap(self.lanes.snap);
        editor.set_magnetic(self.magnetic());
        editor.set_trim_follow(self.prefs.trim_follow);
        editor.set_meters_shown(self.prefs.meters_shown());
        editor.set_preview_axis(self.prefs.preview_axis);
        editor.set_preview_axis_audio(self.prefs.preview_axis_audio);
        editor.set_pan_mode(self.lanes.pan_mode);
        editor.set_selected_count(self.selection.len() as i32);
        // The tray's undo and redo buttons grey out on these; the Edit menu
        // asks the session itself when it opens.
        // https://github.com/jub0t/Concat/issues/154
        let (can_undo, can_redo) = self.session.as_ref().map_or((false, false), |session| {
            (session.can_undo(), session.can_redo())
        });
        editor.set_can_undo(can_undo);
        editor.set_can_redo(can_redo);
        let (sound_selected, title_selected) = self.sound_tools();
        editor.set_sound_selected(sound_selected);
        editor.set_title_selected(title_selected);
        let (picture_selected, freezable, reversible) = self.transform_tools();
        editor.set_picture_selected(picture_selected);
        editor.set_freezable(freezable);
        editor.set_reversible(reversible);
        editor.set_merge_label(self.merge_label().into());
        editor.set_merge_blocked_because(match self.merge_blocked() {
            Some(reason) => reason.into(),
            None => SharedString::new(),
        });

        // The selected clip's chains, as the inspector's two stacks.
        let inspected=self.inspector_clip();
        let (video, audio) = match inspected.as_ref() {
            Some(clip) => (
                clip.video_effects
                    .iter()
                    .enumerate()
                    .map(|(index, effect)| EffectData {
                        id: index as i32 + 1,
                        name: label_of(&effect.id).into(),
                        audio: false,
                    })
                    .collect(),
                clip.filters
                    .iter()
                    .enumerate()
                    .map(|(index, filter)| EffectData {
                        id: index as i32 + 1000,
                        name: label_of(&filter.id).into(),
                        audio: true,
                    })
                    .collect(),
            ),
            None => (Vec::new(), Vec::new()),
        };
        sync(&models.video_effects, video);
        sync(&models.audio_effects, audio);

        // The same chains as the inspector's stacks see them: a row per
        // link and a row per knob, from the catalogue's manifests.
        let inspected_clip=inspected.as_ref();
        let (visual, visual_params, sound, sound_params) =
            match inspected_clip {
                Some(clip) => {
                    let (visual, visual_params) = chain_rows(&clip.video_effects);
                    let (sound, sound_params) = chain_rows(&clip.filters);
                    (visual, visual_params, sound, sound_params)
                }
                None => (Vec::new(), Vec::new(), Vec::new(), Vec::new()),
            };
        sync(&models.applied_visual, visual);
        sync(&models.visual_params, visual_params);
        sync(
            &models.visual_colours,
            match inspected_clip {
                Some(clip) if !cfg!(windows) => chain_colours(&clip.video_effects),
                _ => Vec::new(),
            },
        );
        sync(&models.applied_audio, sound);
        sync(&models.audio_params, sound_params);
        sync(
            &models.adjust_params,
            match inspected_clip {
                Some(clip) if graded(clip.kind) => {
                    adjust_rows(&clip.video_effects, self.inspector_key_point().map(|(_, at)| at))
                }
                _ => Vec::new(),
            },
        );

        // The wheels and curves: the chain's by link, the colour panel's
        // keyable at the playhead. Each curve's points go into the model
        // kept for it.
        let clip = inspected_clip;
        let (visual_wheels, visual_curves) = if cfg!(windows) {
            Default::default()
        } else {
            clip.map_or_else(Default::default, |clip| chain_grading(&clip.video_effects))
        };
        let (adjust_wheels, adjust_curves) = match (clip, Catalogue::builtin().get(ADJUST_ID)) {
            (Some(clip), Some(package)) if graded(clip.kind) => grading_rows(
                package,
                clip.video_effects
                    .iter()
                    .find(|entry| entry.id == ADJUST_ID),
                -1,
                Some(self.inspector_key_point().map(|(_, at)| at)),
            ),
            _ => Default::default(),
        };
        let placed = |curves: Vec<(CurveData, Vec<CurvePointData>)>| -> Vec<CurveData> {
            let mut kept = models.curve_points.borrow_mut();
            curves
                .into_iter()
                .map(|(mut curve, points)| {
                    let model = Rc::clone(
                        kept.entry((curve.entry, curve.key.to_string()))
                            .or_insert_with(|| Rc::new(VecModel::default())),
                    );
                    sync(&model, points);
                    curve.points = ModelRc::from(model);
                    curve
                })
                .collect()
        };
        sync(&models.adjust_wheels, adjust_wheels);
        sync(&models.adjust_curves, placed(adjust_curves));
        // The chain's, one group a link, in chain order, each group's list
        // the model kept for its link.
        let visual_curves = placed(visual_curves);
        let mut entries: Vec<i32> = visual_wheels
            .iter()
            .map(|wheel| wheel.entry)
            .chain(visual_curves.iter().map(|curve| curve.entry))
            .collect();
        entries.sort_unstable();
        entries.dedup();
        let (mut wheel_groups, mut curve_groups) = (Vec::new(), Vec::new());
        for entry in entries {
            let wheels: Vec<WheelData> = visual_wheels
                .iter()
                .filter(|wheel| wheel.entry == entry)
                .cloned()
                .collect();
            if !wheels.is_empty() {
                let model = Rc::clone(
                    models
                        .link_wheels
                        .borrow_mut()
                        .entry(entry)
                        .or_insert_with(|| Rc::new(VecModel::default())),
                );
                sync(&model, wheels);
                wheel_groups.push(WheelGroupData {
                    entry,
                    wheels: ModelRc::from(model),
                });
            }
            let curves: Vec<CurveData> = visual_curves
                .iter()
                .filter(|curve| curve.entry == entry)
                .cloned()
                .collect();
            if !curves.is_empty() {
                let model = Rc::clone(
                    models
                        .link_curves
                        .borrow_mut()
                        .entry(entry)
                        .or_insert_with(|| Rc::new(VecModel::default())),
                );
                sync(&model, curves);
                curve_groups.push(CurveGroupData {
                    entry,
                    curves: ModelRc::from(model),
                });
            }
        }
        sync(&models.visual_wheels, wheel_groups);
        sync(&models.visual_curves, curve_groups);
    }

    // ── the effect libraries ──

    /// The view state of one library, or None for a shelf index the panel
    /// should never have sent.
    fn library_at(&mut self, shelf: i32) -> Option<&mut LibraryView> {
        self.library.get_mut(usize::try_from(shelf).ok()?)
    }

    /// The search box was typed in. A live query searches every shelf, so
    /// the strip is put away while one is running - see `shelves`.
    pub fn library_query(&mut self, shelf: i32, text: &str) {
        if let Some(view) = self.library_at(shelf) {
            view.query = text.to_owned();
        }
    }

    /// A shelf was picked. Typing and then picking a shelf means the shelf,
    /// so the query goes.
    pub fn library_group(&mut self, shelf: i32, index: i32) {
        if let Some(view) = self.library_at(shelf) {
            view.group = index.max(0);
            view.category.clear();
            view.query.clear();
            view.favourites = false;
        }
    }

    /// A category pill was picked.
    pub fn library_category(&mut self, shelf: i32, category: &str) {
        if let Some(view) = self.library_at(shelf) {
            view.category = category.to_owned();
            view.group = -1;
            if shelf == 1 && category.starts_with("Effects:") {
                view.favourites = false;
            } else {
                view.query.clear();
            }
        }
    }

    /// The star chip. Turning it on clears the query for the same reason
    /// picking a shelf does: two filters at once is a list nobody can
    /// predict the contents of.
    pub fn library_favourites(&mut self, shelf: i32, on: bool) {
        if let Some(view) = self.library_at(shelf) {
            view.favourites = on;
            // The transition sidebar switches views of the same search.
            if shelf != 3 {
                view.query.clear();
            }
        }
    }

    /// Star or unstar a package, and remember it. Not per library: a star is
    /// a fact about the package.
    pub fn library_favourite(&mut self, id: &str, on: bool) {
        let held = self.prefs.favourites.iter().any(|held| held == id);
        if on && !held {
            self.prefs.favourites.push(id.to_owned());
        } else if !on && held {
            self.prefs.favourites.retain(|held| held != id);
        } else {
            return;
        }
        self.prefs.save(&self.host.dirs);
    }

    // ── keyframes ──

    /// The keyable property a field names, or None for a field that is a
    /// constant and stays one.
    pub fn key_property_of(field: ClipField) -> Option<model::KeyProperty> {
        Some(match field {
            ClipField::Scale => model::KeyProperty::Scale,
            ClipField::OffsetX => model::KeyProperty::OffsetX,
            ClipField::OffsetY => model::KeyProperty::OffsetY,
            ClipField::Rotation => model::KeyProperty::Rotation,
            ClipField::Opacity => model::KeyProperty::Opacity,
            ClipField::Volume => model::KeyProperty::Volume,
            ClipField::MaskX => model::KeyProperty::MaskX,
            ClipField::MaskY => model::KeyProperty::MaskY,
            ClipField::MaskWidth => model::KeyProperty::MaskWidth,
            ClipField::MaskHeight => model::KeyProperty::MaskHeight,
            ClipField::MaskRotation => model::KeyProperty::MaskRotation,
            ClipField::MaskRoundness => model::KeyProperty::MaskRoundness,
            ClipField::MaskFeather => model::KeyProperty::MaskFeather,
            ClipField::MaskExpansion => model::KeyProperty::MaskExpansion,
            ClipField::MaskOpacity => model::KeyProperty::MaskOpacity,
            _ => return None,
        })
    }

    /// The selected clip and where the playhead is inside it, `0..=1`, or
    /// None when there is no sole selection or the playhead is outside it.
    ///
    /// Outside is not clamped to an end: a key put on from outside the clip
    /// would land on its first or last frame, which is never what the person
    /// pressing the diamond meant.
    pub fn key_point(&self) -> Option<(&Clip, f64)> {
        let clip = self.sole_selection().and_then(|id| self.clip(&id))?;
        if clip.duration <= 0.0 {
            return None;
        }
        let local = f64::from(self.playhead) - clip.start;
        (0.0..=clip.duration)
            .contains(&local)
            .then(|| (clip, local / clip.duration))
    }

    /// The keyframe cluster's six rows, in the order the `Keyframes` global
    /// indexes them. Empty when nothing can be keyed, which is what greys
    /// every cluster in the inspector at once.
    pub fn key_rows(&self) -> Vec<ClipKeyData> {
        let Some((clip, at)) = self.inspector_key_point() else {
            return Vec::new();
        };
        model::KeyProperty::ALL
            .iter()
            .map(|&property| {
                let (prev, next) = clip.keys_around(property, at);
                ClipKeyData {
                    field: key_field_of(property),
                    keyed: clip.is_keyed(property),
                    here: clip.key_at(property, at).is_some(),
                    prev: prev.is_some(),
                    next: next.is_some(),
                }
            })
            .collect()
    }

    /// The Keyframes pane's rows: the six properties of the selected clip,
    /// and every Adjust knob of it that carries keys, each with its keys
    /// along the clip - where, what value as a fraction of the knob's
    /// range, and the ease into it - what the knob is worth at the
    /// playhead, and the ride over the clip as a path for the curve view.
    pub fn key_editor_rows(&self) -> Vec<KeyRowData> {
        let inspected=self.inspector_clip();
        let Some(clip) = inspected.as_ref() else {
            return Vec::new();
        };
        let at = place_in(clip, self.playhead);
        let near = |a: f64, b: f64| (a - b).abs() <= model::KEY_EPSILON;
        // A run of keys as marks: each with its value as a fraction of the
        // range and the ease into it, and the ride as a path - a hold to
        // the first key, a cubic per segment (the ease's control points are
        // exactly the curve's, in time and value), a hold after the last.
        let marks_and_curve = |keys: &[(f64, f64, model::KeyEase)],
                               to_fraction: &dyn Fn(f64) -> f64|
         -> (ModelRc<KeyMarkData>, String, i32) {
            let marks: Vec<KeyMarkData> = keys
                .iter()
                .enumerate()
                .map(|(index, (key_at, value, ease))| {
                    let [x1, y1, x2, y2] = ease.0;
                    KeyMarkData {
                        at: *key_at as f32,
                        here: near(*key_at, at),
                        value: to_fraction(*value).clamp(0.0, 1.0) as f32,
                        ease_x1: x1 as f32,
                        ease_y1: y1 as f32,
                        ease_x2: x2 as f32,
                        ease_y2: y2 as f32,
                        eased: index > 0,
                    }
                })
                .collect();
            let mut curve = String::new();
            if let (Some(first), Some(last)) = (marks.first(), marks.last()) {
                let y = |value: f32| 1.0 - value;
                curve.push_str(&format!(
                    "M 0 {:.4} L {:.4} {:.4}",
                    y(first.value),
                    first.at,
                    y(first.value)
                ));
                for pair in marks.windows(2) {
                    let (a, b) = (&pair[0], &pair[1]);
                    let (dx, dy) = (b.at - a.at, b.value - a.value);
                    curve.push_str(&format!(
                        " C {:.4} {:.4} {:.4} {:.4} {:.4} {:.4}",
                        a.at + b.ease_x1 * dx,
                        y(a.value + b.ease_y1 * dy),
                        a.at + b.ease_x2 * dx,
                        y(a.value + b.ease_y2 * dy),
                        b.at,
                        y(b.value)
                    ));
                }
                curve.push_str(&format!(" L 1 {:.4}", y(last.value)));
            }
            // The key the ease menu edits: the one at the playhead, else
            // the next, when it has a key behind it to ease from.
            let ease_index = marks
                .iter()
                .position(|mark| mark.eased && f64::from(mark.at) >= at - model::KEY_EPSILON)
                .map_or(-1, |index| index as i32);
            (ModelRc::new(VecModel::from(marks)), curve, ease_index)
        };
        let mut rows = Vec::new();
        for property in model::KeyProperty::ALL {
            if self.selected_parent_id().is_some()&&property==model::KeyProperty::Volume{continue;}
            if cfg!(windows)
                && (property.is_mask()
                    || property == model::KeyProperty::Volume
                    || !matches!(
                        clip.kind,
                        model::ClipKind::Video | model::ClipKind::Image | model::ClipKind::Layer
                    ))
            {
                continue;
            }
            // The mask's numbers are rows only while there is a mask, or
            // keys left from one: seven rows of nothing otherwise.
            if property.is_mask() && clip.mask.is_none() && !clip.is_keyed(property) {
                continue;
            }
            // The same ranges and units as the inspector's knobs. The level
            // knob speaks decibels, floored where silence is.
            let (label, minimum, maximum, step, default_value, fmt, unit, unit_scale) =
                match property {
                    model::KeyProperty::Scale => (
                        t("common.scale"),
                        0.05,
                        8.0,
                        0.01,
                        1.0,
                        ParamFormat::Fraction,
                        "%",
                        100.0,
                    ),
                    model::KeyProperty::OffsetX => (
                        t("common.positionX"),
                        -1.0,
                        1.0,
                        0.005,
                        0.0,
                        ParamFormat::Centred,
                        "%",
                        100.0,
                    ),
                    model::KeyProperty::OffsetY => (
                        t("common.positionY"),
                        -1.0,
                        1.0,
                        0.005,
                        0.0,
                        ParamFormat::Centred,
                        "%",
                        100.0,
                    ),
                    model::KeyProperty::Rotation => (
                        t("common.rotation"),
                        -180.0,
                        180.0,
                        1.0,
                        0.0,
                        ParamFormat::Degrees,
                        "°",
                        1.0,
                    ),
                    model::KeyProperty::Opacity => (
                        t("common.opacity"),
                        0.0,
                        1.0,
                        0.01,
                        1.0,
                        ParamFormat::Fraction,
                        "%",
                        100.0,
                    ),
                    model::KeyProperty::Volume => (
                        t("common.level"),
                        -60.0,
                        24.0,
                        0.5,
                        0.0,
                        ParamFormat::Gain,
                        "",
                        1.0,
                    ),
                    model::KeyProperty::MaskX => (
                        tf("mask.row", &[&t("common.positionX")]),
                        -model::ClipMask::MAX_OFFSET,
                        model::ClipMask::MAX_OFFSET,
                        0.005,
                        0.0,
                        ParamFormat::Centred,
                        "%",
                        100.0,
                    ),
                    model::KeyProperty::MaskY => (
                        tf("mask.row", &[&t("common.positionY")]),
                        -model::ClipMask::MAX_OFFSET,
                        model::ClipMask::MAX_OFFSET,
                        0.005,
                        0.0,
                        ParamFormat::Centred,
                        "%",
                        100.0,
                    ),
                    model::KeyProperty::MaskWidth => (
                        tf("mask.row", &[&t("common.width")]),
                        0.01,
                        4.0,
                        0.01,
                        0.66,
                        ParamFormat::Fraction,
                        "%",
                        100.0,
                    ),
                    model::KeyProperty::MaskHeight => (
                        tf("mask.row", &[&t("common.height")]),
                        0.01,
                        4.0,
                        0.01,
                        0.66,
                        ParamFormat::Fraction,
                        "%",
                        100.0,
                    ),
                    model::KeyProperty::MaskRotation => (
                        tf("mask.row", &[&t("common.rotation")]),
                        -180.0,
                        180.0,
                        1.0,
                        0.0,
                        ParamFormat::Degrees,
                        "°",
                        1.0,
                    ),
                    model::KeyProperty::MaskRoundness => (
                        tf("mask.row", &[&t("mask.roundness")]),
                        0.0,
                        1.0,
                        0.01,
                        0.0,
                        ParamFormat::Fraction,
                        "%",
                        100.0,
                    ),
                    model::KeyProperty::MaskFeather => (
                        tf("mask.row", &[&t("clipInspector.feather")]),
                        0.0,
                        1.0,
                        0.01,
                        0.0,
                        ParamFormat::Fraction,
                        "%",
                        100.0,
                    ),
                    model::KeyProperty::MaskExpansion => (
                        tf("mask.row", &[&t("mask.expansion")]),
                        -1.0, 1.0, 0.01, 0.0, ParamFormat::Centred, "%", 100.0,
                    ),
                    model::KeyProperty::MaskOpacity => (
                        tf("mask.row", &[&t("mask.opacity")]),
                        0.0, 1.0, 0.01, 1.0, ParamFormat::Fraction, "%", 100.0,
                    ),
                };
            let to_knob = |value: f64| knob_value(property, value);
            let keys: Vec<(f64, f64, model::KeyEase)> = clip
                .keys_on(property)
                .map(|key| (key.at, to_knob(key.value), key.ease))
                .collect();
            let (marks, curve, ease_index) =
                marks_and_curve(&keys, &|value| (value - minimum) / (maximum - minimum));
            let (prev, next) = clip.keys_around(property, at);
            rows.push(KeyRowData {
                field: key_field_of(property),
                param: SharedString::default(),
                label: label.into(),
                keys: marks,
                state: ClipKeyData {
                    field: key_field_of(property),
                    keyed: !keys.is_empty(),
                    here: clip.key_at(property, at).is_some(),
                    prev: prev.is_some(),
                    next: next.is_some(),
                },
                value: to_knob(shown(clip, property, at)) as f32,
                minimum: minimum as f32,
                maximum: maximum as f32,
                step,
                default_value,
                fmt,
                unit: unit.into(),
                unit_scale,
                curve: curve.into(),
                ease_index,
            });
        }
        if !cfg!(windows)
            && let Some(link) = clip
                .video_effects
                .iter()
                .find(|entry| entry.id == ADJUST_ID)
        {
            let inside = self.inspector_key_point().map(|(_, at)| at);
            for row in adjust_rows(&clip.video_effects, inside) {
                if !row.keyed {
                    continue;
                }
                let keys: Vec<(f64, f64, model::KeyEase)> = link
                    .keys_on(&row.key)
                    .iter()
                    .map(|key| (key.at, key.value, key.ease))
                    .collect();
                let (minimum, maximum) = (f64::from(row.min), f64::from(row.max));
                let (marks, curve, ease_index) = marks_and_curve(&keys, &|value| {
                    if maximum > minimum {
                        (value - minimum) / (maximum - minimum)
                    } else {
                        0.5
                    }
                });
                rows.push(KeyRowData {
                    field: ClipField::Scale,
                    param: row.key.clone(),
                    label: row.label.clone(),
                    keys: marks,
                    state: ClipKeyData {
                        field: ClipField::Scale,
                        keyed: true,
                        here: row.here,
                        prev: row.prev,
                        next: row.next,
                    },
                    value: row.value,
                    minimum: row.min,
                    maximum: row.max,
                    step: row.step,
                    default_value: row.default_value,
                    fmt: row.fmt,
                    unit: row.unit.clone(),
                    unit_scale: 1.0,
                    curve: curve.into(),
                    ease_index,
                });
            }
            // A wheel that rides is one row, drawn from its master's keys;
            // its puck's keys sit at the same instants and move with them.
            if let Some(package) = Catalogue::builtin().get(ADJUST_ID) {
                let (wheels, _) = grading_rows(package, Some(link), -1, Some(inside));
                for wheel in wheels.into_iter().filter(|wheel| wheel.keyed) {
                    let [_, _, master] = grading::wheel_keys(&wheel.key);
                    let keys: Vec<(f64, f64, model::KeyEase)> = link
                        .keys_on(&master)
                        .iter()
                        .map(|key| (key.at, key.value, key.ease))
                        .collect();
                    let (minimum, maximum) = (f64::from(wheel.min), f64::from(wheel.max));
                    let (marks, curve, ease_index) = marks_and_curve(&keys, &|value| {
                        if maximum > minimum {
                            (value - minimum) / (maximum - minimum)
                        } else {
                            0.5
                        }
                    });
                    rows.push(KeyRowData {
                        field: ClipField::Scale,
                        param: master.as_str().into(),
                        label: wheel.label.clone(),
                        keys: marks,
                        state: ClipKeyData {
                            field: ClipField::Scale,
                            keyed: true,
                            here: wheel.here,
                            prev: wheel.prev,
                            next: wheel.next,
                        },
                        value: wheel.master,
                        minimum: wheel.min,
                        maximum: wheel.max,
                        step: 0.01,
                        default_value: wheel.default_value,
                        fmt: format_of(""),
                        unit: SharedString::default(),
                        unit_scale: 1.0,
                        curve: curve.into(),
                        ease_index,
                    });
                }
            }
        }
        rows
    }

    /// Moves the key at `from` to `to` and gives it `fraction` of its
    /// row's range, keeping its ease: a drag of a handle in the curve view.
    pub fn drag_key(&mut self, field: ClipField, param: &str, from: f32, to: f32, fraction: f32) {
        let inspected=self.inspector_clip();
        let Some(clip) = inspected.as_ref() else {
            return;
        };
        let clip_id = clip.id.clone();
        let (from, to) = (f64::from(from), f64::from(to).clamp(0.0, 1.0));
        let fraction = f64::from(fraction).clamp(0.0, 1.0);
        let commands = if param.is_empty() {
            let Some(property) = Self::key_property_of(field) else {
                return;
            };
            let Some(index) = clip.key_at(property, from) else {
                return;
            };
            let (minimum, maximum) = knob_range(property);
            let value = model_value(property, minimum + fraction * (maximum - minimum));
            let ease = clip.keys[index].ease;
            vec![
                Command::ClearClipKey {
                    clip_id: clip_id.clone(),
                    property,
                    at: from,
                },
                Command::SetClipKey {
                    clip_id,
                    property,
                    at: to,
                    value,
                    ease,
                },
            ]
        } else {
            let Some(entry) = clip
                .video_effects
                .iter()
                .position(|entry| entry.id == ADJUST_ID)
            else {
                return;
            };
            let link = &clip.video_effects[entry];
            let Some(index) = link.key_at(param, from) else {
                return;
            };
            let Some(row) = adjust_rows(&clip.video_effects, Some(from))
                .into_iter()
                .find(|row| row.key == param)
            else {
                return;
            };
            let (minimum, maximum) = (f64::from(row.min), f64::from(row.max));
            let value = minimum + fraction * (maximum - minimum);
            let ease = link.keys_on(param)[index].ease;
            let mut commands = vec![
                Command::ClearEffectKey {
                    clip_id: clip_id.clone(),
                    entry,
                    key: param.to_owned(),
                    at: from,
                },
                Command::SetEffectKey {
                    clip_id: clip_id.clone(),
                    entry,
                    key: param.to_owned(),
                    at: to,
                    value,
                    ease,
                },
            ];
            commands.extend(partners_moved(link, &clip_id, entry, param, from, to));
            commands
        };
        self.apply_inspector_key_commands(commands,None);
    }

    /// The selected clip's keys as instants on the timeline, every property
    /// and Adjust knob together, one diamond per instant: what the ruler
    /// draws while exactly one clip is selected (#188).
    pub fn key_marks(&self) -> Vec<f32> {
        let inspected=self.inspector_clip();
        let Some(clip) = inspected.as_ref() else {
            return Vec::new();
        };
        let mut ats: Vec<f64> = model::KeyProperty::ALL
            .iter()
            .flat_map(|&property| clip.keys_on(property).map(|key| key.at))
            .collect();
        if let Some(link) = clip
            .video_effects
            .iter()
            .find(|entry| entry.id == ADJUST_ID)
        {
            ats.extend(link.keys.values().flatten().map(|key| key.at));
        }
        ats.sort_by(f64::total_cmp);
        ats.dedup_by(|a, b| (*a - *b).abs() <= model::KEY_EPSILON);
        ats.iter()
            .map(|at| (clip.start + at * clip.duration) as f32)
            .collect()
    }

    /// Moves every key of the selected clip that sits at the instant
    /// `from` to the instant `to`, as one undo step: what a dragged ruler
    /// diamond does.
    pub fn move_keys_at(&mut self, from: f32, to: f32) {
        let inspected=self.inspector_clip();
        let Some(clip) = inspected.as_ref() else {
            return;
        };
        if clip.duration <= 0.0 {
            return;
        }
        let clip_id = clip.id.clone();
        let from_at = (f64::from(from) - clip.start) / clip.duration;
        let to_at = ((f64::from(to) - clip.start) / clip.duration).clamp(0.0, 1.0);
        let mut commands = Vec::new();
        for property in model::KeyProperty::ALL {
            let Some(index) = clip.key_at(property, from_at) else {
                continue;
            };
            let key = &clip.keys[index];
            commands.push(Command::ClearClipKey {
                clip_id: clip_id.clone(),
                property,
                at: key.at,
            });
            commands.push(Command::SetClipKey {
                clip_id: clip_id.clone(),
                property,
                at: to_at,
                value: key.value,
                ease: key.ease,
            });
        }
        if let Some(entry) = clip
            .video_effects
            .iter()
            .position(|entry| entry.id == ADJUST_ID)
        {
            let link = &clip.video_effects[entry];
            for name in link.keys.keys() {
                let Some(index) = link.key_at(name, from_at) else {
                    continue;
                };
                let key = &link.keys_on(name)[index];
                commands.push(Command::ClearEffectKey {
                    clip_id: clip_id.clone(),
                    entry,
                    key: name.clone(),
                    at: key.at,
                });
                commands.push(Command::SetEffectKey {
                    clip_id: clip_id.clone(),
                    entry,
                    key: name.clone(),
                    at: to_at,
                    value: key.value,
                    ease: key.ease,
                });
            }
        }
        if !commands.is_empty() {
            self.apply_inspector_key_commands(commands,None);
        }
    }

    /// Moves the playhead to `at` of the selected clip, `0..1`.
    pub fn jump_to_key(&mut self, at: f32) {
        let inspected=self.inspector_clip();
        let Some(clip) = inspected.as_ref() else {
            return;
        };
        let (start, duration) = (clip.start, clip.duration);
        self.seek((start + f64::from(at).clamp(0.0, 1.0) * duration) as f32);
    }

    /// Moves the key at `from` to `to` on a property, or on the Adjust
    /// knob `param` names: the same value and ease at the new place, as
    /// one undo step.
    pub fn move_key(&mut self, field: ClipField, param: &str, from: f32, to: f32) {
        let inspected=self.inspector_clip();
        let Some(clip) = inspected.as_ref() else {
            return;
        };
        let clip_id = clip.id.clone();
        let (from, to) = (f64::from(from), f64::from(to).clamp(0.0, 1.0));
        let commands = if param.is_empty() {
            let Some(property) = Self::key_property_of(field) else {
                return;
            };
            let Some(index) = clip.key_at(property, from) else {
                return;
            };
            let key = &clip.keys[index];
            let (value, ease) = (key.value, key.ease);
            vec![
                Command::ClearClipKey {
                    clip_id: clip_id.clone(),
                    property,
                    at: from,
                },
                Command::SetClipKey {
                    clip_id,
                    property,
                    at: to,
                    value,
                    ease,
                },
            ]
        } else {
            let Some(entry) = clip
                .video_effects
                .iter()
                .position(|entry| entry.id == ADJUST_ID)
            else {
                return;
            };
            let link = &clip.video_effects[entry];
            let Some(index) = link.key_at(param, from) else {
                return;
            };
            let key = &link.keys_on(param)[index];
            let (value, ease) = (key.value, key.ease);
            let mut commands = vec![
                Command::ClearEffectKey {
                    clip_id: clip_id.clone(),
                    entry,
                    key: param.to_owned(),
                    at: from,
                },
                Command::SetEffectKey {
                    clip_id: clip_id.clone(),
                    entry,
                    key: param.to_owned(),
                    at: to,
                    value,
                    ease,
                },
            ];
            commands.extend(partners_moved(link, &clip_id, entry, param, from, to));
            commands
        };
        self.apply_inspector_key_commands(commands,None);
    }

    /// Sets the ease into the key at `at`. A drag of the curve editor is
    /// many of these, folded into one undo step.
    pub fn set_key_ease(&mut self, field: ClipField, param: &str, at: f32, ease: [f32; 4]) {
        let inspected=self.inspector_clip();
        let Some(clip) = inspected.as_ref() else {
            return;
        };
        let clip_id = clip.id.clone();
        let at = f64::from(at);
        let ease = model::KeyEase(ease.map(f64::from)).sane();
        let command = if param.is_empty() {
            let Some(property) = Self::key_property_of(field) else {
                return;
            };
            let Some(index) = clip.key_at(property, at) else {
                return;
            };
            Command::SetClipKey {
                clip_id,
                property,
                at,
                value: clip.keys[index].value,
                ease,
            }
        } else {
            let Some(entry) = clip
                .video_effects
                .iter()
                .position(|entry| entry.id == ADJUST_ID)
            else {
                return;
            };
            let link = &clip.video_effects[entry];
            if link.key_at(param, at).is_none() {
                return;
            }
            let mut commands: Vec<Command> = std::iter::once(param.to_owned())
                .chain(wheel_partners(param))
                .filter_map(|name| {
                    let index = link.key_at(&name, at)?;
                    Some(Command::SetEffectKey {
                        clip_id: clip_id.clone(),
                        entry,
                        value: link.keys_on(&name)[index].value,
                        key: name,
                        at,
                        ease,
                    })
                })
                .collect();
            if commands.len() == 1 {
                commands.remove(0)
            } else {
                Command::Batch { commands }
            }
        };
        self.apply_inspector_key_commands(vec![command],Some("ease"));
    }

    /// Moves the playhead to the nearest key behind (-1) or ahead (+1) on
    /// any knob of the selected clip.
    pub fn step_any_key(&mut self, delta: i32) {
        let Some((clip, at)) = self.inspector_key_point() else {
            return;
        };
        let mut candidates: Vec<f64> = model::KeyProperty::ALL
            .iter()
            .flat_map(|&property| clip.keys_on(property).map(|key| key.at))
            .collect();
        if let Some(link) = clip
            .video_effects
            .iter()
            .find(|entry| entry.id == ADJUST_ID)
        {
            candidates.extend(link.keys.values().flatten().map(|key| key.at));
        }
        let target = if delta < 0 {
            candidates
                .iter()
                .copied()
                .filter(|&key_at| key_at < at - model::KEY_EPSILON)
                .reduce(f64::max)
        } else {
            candidates
                .iter()
                .copied()
                .filter(|&key_at| key_at > at + model::KEY_EPSILON)
                .reduce(f64::min)
        };
        let Some(target) = target else {
            return;
        };
        let (start, duration) = (clip.start, clip.duration);
        self.seek((start + target * duration) as f32);
    }

    /// Takes every key off the selected clip: its properties and its
    /// Adjust knobs, as one undo step.
    pub fn clear_all_keys(&mut self) {
        let inspected=self.inspector_clip();
        let Some(clip) = inspected.as_ref() else {
            return;
        };
        let clip_id = clip.id.clone();
        let mut commands: Vec<Command> = model::KeyProperty::ALL
            .iter()
            .filter(|&&property| clip.is_keyed(property))
            .map(|&property| Command::ClearClipKeys {
                clip_id: clip_id.clone(),
                property,
            })
            .collect();
        if let Some(entry) = clip
            .video_effects
            .iter()
            .position(|entry| entry.id == ADJUST_ID)
        {
            for key in clip.video_effects[entry].keys.keys() {
                commands.push(Command::ClearEffectKeys {
                    clip_id: clip_id.clone(),
                    entry,
                    key: key.clone(),
                });
            }
        }
        if !commands.is_empty() {
            self.apply_inspector_key_commands(commands,None);
        }
    }

    /// Puts a key on the field at the playhead, or takes off the one there.
    ///
    /// The value a new key gets is whatever the property is worth at that
    /// instant - the constant on a clip with no keys, and the ride's own
    /// value on one that has them. That is what makes the diamond safe to
    /// press: it never moves the picture, it only says "hold this here".
    pub fn toggle_key(&mut self, field: ClipField) {
        if self.selected_parent_id().is_some(){
            self.flush_commit();
            let Some((group,mut clip))=self.parent_inspector_clip() else{return;};
            let Some(property)=Self::key_property_of(field).filter(|p|matches!(p,model::KeyProperty::Scale|model::KeyProperty::OffsetX|model::KeyProperty::OffsetY|model::KeyProperty::Rotation|model::KeyProperty::Opacity)||p.is_mask()&&clip.mask.is_some()) else{return;};
            let local=f64::from(self.playhead)-clip.start;
            if clip.duration<=0.0||!(0.0..=clip.duration).contains(&local){return;}
            let at=local/clip.duration;
            if clip.key_at(property,at).is_some(){clip.clear_key(property,at);}else{
                let value=clip.value_at(property,at);
                let ease=clip.keys_on(property).rfind(|k|k.at<at).map_or(model::KeyEase::LINEAR,|k|k.ease);
                clip.set_key(property,at,value,ease);
            }
            self.commit_parent_clip(group,clip);return;
        }
        let Some(property) = Self::key_property_of(field) else {
            return;
        };
        let Some((clip, at)) = self.key_point() else {
            return;
        };
        let clip_id = clip.id.clone();
        let command = if clip.key_at(property, at).is_some() {
            Command::ClearClipKey {
                clip_id,
                property,
                at,
            }
        } else {
            let value = clip.value_at(property, at);
            // The ease of whichever key this one is joining behind, so
            // laying a run of keys down does not alternate between shapes.
            // The first key on a property has nothing to inherit and gets
            // the straight line.
            let ease = clip
                .keys_on(property)
                .rfind(|key| key.at < at)
                .map_or(model::KeyEase::LINEAR, |key| key.ease);
            Command::SetClipKey {
                clip_id,
                property,
                at,
                value,
                ease,
            }
        };
        self.apply(command);
    }

    /// Adds a preset as ordinary clip keys and shows a frame in its range.
    pub fn apply_motion_preset(&mut self,field:ClipField){
        use concat_project::unified_motion::Phase;
        let (index,phase)=match field{
            ClipField::Scale=>(6,Phase::Combo),ClipField::OffsetX=>(7,Phase::Combo),ClipField::Opacity=>(8,Phase::In),_=>return,
        };
        self.apply_quick_unified(index,phase);
    }
    fn apply_quick_unified(&mut self,index:i32,phase:concat_project::unified_motion::Phase){
        self.flush_commit();
        if self.selected_parent_id().is_some(){
            self.apply_parent_motion(&serde_json::json!({"mode":"unified","presetIndex":index,"settings":{"phase":phase.name()}}));return;
        }
        let Some(clip)=self.sole_selection().and_then(|id|self.clip(&id))else{self.notify(&t("studio.selectVideoImageClip"),true);return;};
        if self.locked(&clip.track_id)||!self.timeline().track(&clip.track_id).is_some_and(|track|track.visible){
            self.notify(&t("studio.motionPresetLocked"),true);return;
        }
        let geometry=concat_project::unified_motion::Geometry::for_clip(self.project(),clip);
        let preview=clip.start+(clip.duration*0.15).min(1.2)*0.5;
        match concat_project::unified_motion::command_with_geometry(clip,self.frame_seconds(),phase,Some(index),geometry){
            Ok(Some(command))=>{self.apply(command);self.seek(preview as f32);},
            Ok(None)=>{},
            Err(message)=>self.notify(&message,true),
        }
    }
    pub fn toggle_physics_favourite(&mut self, index: i32) {
        let Some(id) = bulk_presets::animation_favourite_id(index) else { return };
        if self.prefs.physics_motion_favourites.iter().any(|entry| entry == id) {
            self.prefs.physics_motion_favourites.retain(|entry| entry != id);
        } else {
            self.prefs.physics_motion_favourites.push(id.to_owned());
        }
        self.prefs.save(&self.host.dirs);
    }

    /// Toggle a stable Canvas preset preference, never a project edit.
    pub fn toggle_canvas_preset_favourite(&mut self, preset: i32) {
        if !concat_project::canvas_preset::ACTIVE_PRESETS.contains(&(preset as u32)) { return; }
        let id = format!("canvas:{preset}");
        if self.prefs.canvas_preset_favourites.iter().any(|key| key == &id) {
            self.prefs.canvas_preset_favourites.retain(|key| key != &id);
        } else {
            self.prefs.canvas_preset_favourites.push(id);
        }
        self.prefs.save(&self.host.dirs);
    }

    /// Takes every key off a field, leaving it its constant.
    pub fn clear_keys_on(&mut self, field: ClipField) {
        if self.selected_parent_id().is_some(){
            self.flush_commit();
            let Some((group,mut clip))=self.parent_inspector_clip() else{return;};
            if let Some(property)=Self::key_property_of(field){clip.clear_keys(property);self.commit_parent_clip(group,clip);}
            return;
        }
        let Some(property) = Self::key_property_of(field) else {
            return;
        };
        let Some(clip_id) = self.sole_selection() else {
            return;
        };
        self.apply(Command::ClearClipKeys { clip_id, property });
    }

    /// Moves the playhead to this field's previous (-1) or next (+1) key.
    pub fn step_key(&mut self, field: ClipField, delta: i32) {
        if let Some((_,clip))=self.parent_inspector_clip(){
            if let Some(property)=Self::key_property_of(field){
                let at=place_in(&clip,self.playhead);let (prev,next)=clip.keys_around(property,at);
                if let Some(target)=if delta<0{prev}else{next}{self.seek((clip.start+target*clip.duration) as f32);}
            }return;
        }
        let Some(property) = Self::key_property_of(field) else {
            return;
        };
        let Some((clip, at)) = self.key_point() else {
            return;
        };
        let (start, duration) = (clip.start, clip.duration);
        let (prev, next) = clip.keys_around(property, at);
        let Some(target) = (if delta < 0 { prev } else { next }) else {
            return;
        };
        self.seek((start + target * duration) as f32);
    }

    /// The audio tracks the Audio panel offers for the selection: one label
    /// per track of the selected clip's media when it has more than one,
    /// else nothing - a file with one track has nothing to choose.
    fn audio_track_labels(&self) -> Vec<SharedString> {
        let Some(item) = self
            .sole_selection()
            .and_then(|id| self.clip(&id))
            .and_then(|clip| self.project().media_by_id(&clip.media_id))
        else {
            return Vec::new();
        };
        if item.audio_tracks.len() < 2 {
            return Vec::new();
        }
        item.audio_tracks
            .iter()
            .enumerate()
            .map(|(position, track)| audio_track_label(track, position).into())
            .collect()
    }

    /// The selection, flattened for the inspector: exactly one clip or
    /// nothing.
    /// The selected transition, as the inspector's panel for it shows it.
    fn selected_transition_data(&self) -> crate::ui::SelectedTransitionData {
        if let Some(record)=self.selected_parent_transition(){
            let transition=&record.transition;
            let name=Catalogue::builtin().get(&transition.id)
                .map(|package|package.manifest.effect.name.clone())
                .unwrap_or_else(||label_of(&transition.id));
            let into=concat_project::compound::nodes(self.timeline()).ok()
                .and_then(|mut nodes|nodes.remove(&record.incoming_id))
                .map(|node|format!("Compound Clip ({})",node.member_ids.len()))
                .or_else(||self.clip(&record.incoming_id).map(|clip|clip.name.clone()))
                .unwrap_or_else(||"Parent surface".into());
            return crate::ui::SelectedTransitionData{
                present:true,id:record.incoming_id.into(),name:name.into(),
                duration:transition.duration as f32,
                intensity:transition.intensity.unwrap_or(
                    if matches!(transition.id.as_str(),"concat.fade-black"|"concat.fade-white"){1.0}else{0.7}
                ) as f32,
                intensity_supported:transition.id.starts_with("concat.")
                    && !matches!(transition.id.as_str(),"concat.cross-dissolve"|"concat.blur-dissolve")
                    && gpu_catalogue_has("transitions",&transition.id),
                into:into.into(),
            };
        }
        let Some(clip)=self.selected_transition() else{return Default::default();};
        let transition=clip.transition_in.as_ref().expect("held to one");
        let name=Catalogue::builtin().get(&transition.id)
            .map(|package|package.manifest.effect.name.clone())
            .unwrap_or_else(||label_of(&transition.id));
        crate::ui::SelectedTransitionData{
            present:true,id:clip.id.as_str().into(),name:name.into(),duration:transition.duration as f32,
            intensity:transition.intensity.unwrap_or(
                if matches!(transition.id.as_str(),"concat.fade-black"|"concat.fade-white"){1.0}else{0.7}
            ) as f32,
            intensity_supported:transition.id.starts_with("concat.")
                && !matches!(transition.id.as_str(),"concat.cross-dissolve"|"concat.blur-dissolve")
                && gpu_catalogue_has("transitions",&transition.id),
            into:clip.name.as_str().into(),
        }
    }

    fn selected(&self) -> SelectedClipData {
        if self.selected_parent_id().is_some(){
            let Some((id,clip))=self.parent_inspector_clip() else{return SelectedClipData::default();};
            let at=place_in(&clip,self.playhead);
            return SelectedClipData{present:true,batch:1,batch_volume:false,id:id.into(),name:"Compound Clip".into(),
                kind:ClipKind::Image,duration:clip.duration as f32,frame_width:self.output_size().0 as i32,frame_height:self.output_size().1 as i32,
                scale:shown(&clip,model::KeyProperty::Scale,at) as f32,offset_x:shown(&clip,model::KeyProperty::OffsetX,at) as f32,
                offset_y:shown(&clip,model::KeyProperty::OffsetY,at) as f32,rotation:shown(&clip,model::KeyProperty::Rotation,at) as f32,
                opacity:shown(&clip,model::KeyProperty::Opacity,at) as f32,stretch_x:clip.stretch_x as f32,stretch_y:clip.stretch_y as f32,
                mask:clip.mask.and_then(|mask|model::MaskShape::ALL.iter().position(|s|*s==mask.shape)).map_or(-1,|i|i as i32),
                mask_invert:clip.mask.is_some_and(|m|m.invert),mask_x:shown(&clip,model::KeyProperty::MaskX,at) as f32,mask_y:shown(&clip,model::KeyProperty::MaskY,at) as f32,
                mask_width:shown(&clip,model::KeyProperty::MaskWidth,at) as f32,mask_height:shown(&clip,model::KeyProperty::MaskHeight,at) as f32,
                mask_rotation:shown(&clip,model::KeyProperty::MaskRotation,at) as f32,mask_roundness:shown(&clip,model::KeyProperty::MaskRoundness,at) as f32,mask_feather:shown(&clip,model::KeyProperty::MaskFeather,at) as f32,
                mask_expansion:shown(&clip,model::KeyProperty::MaskExpansion,at) as f32,mask_opacity:shown(&clip,model::KeyProperty::MaskOpacity,at) as f32,
                ..Default::default()};
        }
        // Titles share their styling controls; a sound batch exposes volume
        // alone, using the first unlocked clip as the displayed reference.
        let mut targets = self.edit_targets();
        let batch_volume = targets.is_empty();
        if batch_volume {
            targets = self.volume_targets();
        }
        let Some(clip) = targets.first().and_then(|id| self.clip(id)) else {
            return SelectedClipData::default();
        };
        // A keyed property shows what it is worth at the playhead, which is
        // what the knob edits.
        let at = place_in(clip, self.playhead);
        let text = clip.text.clone().unwrap_or_default();
        // Where the family sits in the picker's list; none when nothing on
        // this machine has it, which the picker shows in red.
        let family_row = self
            .font_families()
            .iter()
            .position(|family| family.eq_ignore_ascii_case(text.font_family.trim_matches('"')));
        let fill = colour_of(&text.color);
        let stroke = colour_of(&text.stroke_color);
        let plate = colour_of(&text.background);
        let analysis = clip.cutout.as_ref().and_then(|cutout| {
            self.cutout_jobs
                .get(&Self::analysis_key(&clip.media_id, cutout.subject))
                .copied()
        });
        let mut enhance = self.enhance_readout(clip);
        let steady = self.stabilize_readout(clip);
        let enhance_preview = enhance.preview.is_some();
        let (enhance_before, enhance_after, enhance_estimate) =
            enhance.preview.take().unwrap_or_default();
        SelectedClipData {
            present: true,
            batch: targets.len() as i32,
            batch_volume,
            frame_width: self.output_size().0 as i32,
            frame_height: self.output_size().1 as i32,
            id: clip.id.as_str().into(),
            name: clip.name.as_str().into(),
            kind: kind_of(clip),
            duration: clip.duration as f32,
            transition_id: clip
                .transition_in
                .as_ref()
                .map(|transition| transition.id.as_str())
                .unwrap_or_default()
                .into(),
            transition_name: clip
                .transition_in
                .as_ref()
                .and_then(|transition| Catalogue::builtin().get(&transition.id))
                .map(|package| package.manifest.effect.name.clone())
                .unwrap_or_default()
                .into(),
            transition_duration: clip
                .transition_in
                .as_ref()
                .map(|transition| transition.duration as f32)
                .unwrap_or(0.5),
            scale: shown(clip, model::KeyProperty::Scale, at) as f32,
            offset_x: shown(clip, model::KeyProperty::OffsetX, at) as f32,
            offset_y: shown(clip, model::KeyProperty::OffsetY, at) as f32,
            rotation: shown(clip, model::KeyProperty::Rotation, at) as f32,
            stretch_x: clip.stretch_x as f32,
            stretch_y: clip.stretch_y as f32,
            opacity: shown(clip, model::KeyProperty::Opacity, at) as f32,
            volume: shown(clip, model::KeyProperty::Volume, at) as f32,
            audio_track: self
                .project()
                .media_by_id(&clip.media_id)
                .map_or(0, |item| item.audio_track_position(clip.audio_stream))
                as i32,
            speed: clip.speed as f32,
            preserve_pitch: clip.preserve_pitch,
            flip_h: clip.flip_h,
            flip_v: clip.flip_v,
            blend: concat_core::Blend::ALL
                .iter()
                .position(|mode| *mode == concat_core::Blend::parse(&clip.blend))
                .unwrap_or(0) as i32,
            crop_left: clip.crop.map(|crop| crop.left as f32).unwrap_or(0.0),
            crop_top: clip.crop.map(|crop| crop.top as f32).unwrap_or(0.0),
            crop_right: clip.crop.map(|crop| crop.right as f32).unwrap_or(0.0),
            crop_bottom: clip.crop.map(|crop| crop.bottom as f32).unwrap_or(0.0),
            mask: clip
                .mask
                .and_then(|mask| model::MaskShape::ALL.iter().position(|s| *s == mask.shape))
                .map_or(-1, |index| index as i32),
            mask_invert: clip.mask.is_some_and(|mask| mask.invert),
            mask_x: shown(clip, model::KeyProperty::MaskX, at) as f32,
            mask_y: shown(clip, model::KeyProperty::MaskY, at) as f32,
            mask_width: shown(clip, model::KeyProperty::MaskWidth, at) as f32,
            mask_height: shown(clip, model::KeyProperty::MaskHeight, at) as f32,
            mask_rotation: shown(clip, model::KeyProperty::MaskRotation, at) as f32,
            mask_roundness: shown(clip, model::KeyProperty::MaskRoundness, at) as f32,
            mask_feather: shown(clip, model::KeyProperty::MaskFeather, at) as f32,
            mask_expansion: shown(clip, model::KeyProperty::MaskExpansion, at) as f32,
            mask_opacity: shown(clip, model::KeyProperty::MaskOpacity, at) as f32,
            fade_in: clip.fade_in as f32,
            fade_out: clip.fade_out as f32,
            content: text.content.as_str().into(),
            font_family: text.font_family.trim_matches('"').into(),
            family_row: family_row.unwrap_or(0) as i32,
            font_missing: family_row.is_none()
                && !text.font_family.trim_matches('"').trim().is_empty(),
            font_size: text.font_size as f32,
            font_weight: text.font_weight as f32,
            italic: text.italic,
            fill,
            fill_hex: hex_of(fill).into(),
            align: align_of(text.align),
            text_opacity: text.opacity as f32,
            stroke_width: text.stroke_width as f32,
            stroke,
            stroke_hex: hex_of(stroke).into(),
            stroke_opacity: f32::from(stroke.alpha()) / 255.0,
            shadow: text.shadow,
            plate,
            plate_hex: hex_of(plate).into(),
            plated: plate.alpha() > 0,
            plate_opacity: f32::from(plate.alpha()) / 255.0,
            plate_radius: text.background_radius as f32,
            plate_padding_x: text.background_padding_x as f32,
            plate_padding_y: text.background_padding_y as f32,
            decoration_kind: text.decoration.as_ref().map(|a|a.kind).unwrap_or_else(||model::TextAccent::default().kind) as i32,
            decoration_width: text.decoration.as_ref().map(|a|a.width).unwrap_or_else(||model::TextAccent::default().width) as f32,
            decoration_height: text.decoration.as_ref().map(|a|a.height).unwrap_or_else(||model::TextAccent::default().height) as f32,
            decoration_spacing: text.decoration.as_ref().map(|a|a.spacing).unwrap_or_else(||model::TextAccent::default().spacing) as f32,
            decoration_offset_x: text.decoration.as_ref().map(|a|a.offset_x).unwrap_or_else(||model::TextAccent::default().offset_x) as f32,
            decoration_offset_y: text.decoration.as_ref().map(|a|a.offset_y).unwrap_or_else(||model::TextAccent::default().offset_y) as f32,
            decoration_opacity: text.decoration.as_ref().map(|a|a.opacity).unwrap_or_else(||model::TextAccent::default().opacity) as f32,
            decoration_feather: text.decoration.as_ref().map(|a|a.feather).unwrap_or_else(||model::TextAccent::default().feather) as f32,
            decoration_color: colour_of(&text.decoration.as_ref().map(|a|a.color.clone()).unwrap_or_else(||model::TextAccent::default().color)),
            backdrop_kind: text.backdrop.as_ref().map(|a|a.kind).unwrap_or_else(||model::TextAccent::backdrop().kind) as i32,
            backdrop_width: text.backdrop.as_ref().map(|a|a.width).unwrap_or_else(||model::TextAccent::backdrop().width) as f32,
            backdrop_height: text.backdrop.as_ref().map(|a|a.height).unwrap_or_else(||model::TextAccent::backdrop().height) as f32,
            backdrop_spacing: text.backdrop.as_ref().map(|a|a.spacing).unwrap_or_else(||model::TextAccent::backdrop().spacing) as f32,
            backdrop_offset_x: text.backdrop.as_ref().map(|a|a.offset_x).unwrap_or_else(||model::TextAccent::backdrop().offset_x) as f32,
            backdrop_offset_y: text.backdrop.as_ref().map(|a|a.offset_y).unwrap_or_else(||model::TextAccent::backdrop().offset_y) as f32,
            backdrop_opacity: text.backdrop.as_ref().map(|a|a.opacity).unwrap_or_else(||model::TextAccent::backdrop().opacity) as f32,
            backdrop_feather: text.backdrop.as_ref().map(|a|a.feather).unwrap_or_else(||model::TextAccent::backdrop().feather) as f32,
            backdrop_color: colour_of(&text.backdrop.as_ref().map(|a|a.color.clone()).unwrap_or_else(||model::TextAccent::backdrop().color)),
            line_height: text.line_height as f32,
            tracking: text.tracking as f32,
            text_width: text.max_width as f32,
            text_height: text.max_height as f32,
            cutout: match &clip.cutout {
                None => 0,
                Some(cutout) if cutout.mode == model::CutoutMode::Auto => 1,
                Some(_) => 2,
            },
            cutout_feather: clip
                .cutout
                .as_ref()
                .map(|cutout| cutout.feather as f32)
                .unwrap_or(model::DEFAULT_FEATHER as f32),
            cutout_strokes: clip
                .cutout
                .as_ref()
                .map(|cutout| cutout.strokes.len() as i32)
                .unwrap_or(0),
            cutout_subject: clip
                .cutout
                .as_ref()
                .map(|cutout| match cutout.subject {
                    model::Subject::Auto => 0,
                    model::Subject::Person => 1,
                    model::Subject::Object => 2,
                })
                .unwrap_or(0),
            cutout_progress: analysis.map(|(_, fraction)| fraction).unwrap_or(-1.0),
            cutout_fetching: analysis.is_some_and(|(fetching, _)| fetching),
            cutout_empty: self.cutout_empty(clip),
            stabilize: clip.stabilize.is_some(),
            stabilize_smoothness: clip.stabilize.unwrap_or_default().smoothness as f32,
            stabilize_max_zoom: clip.stabilize.unwrap_or_default().max_zoom as f32,
            stabilize_tripod: clip.stabilize.is_some_and(|stabilize| stabilize.tripod),
            stabilize_progress: self
                .stabilize_jobs
                .get(&clip.media_id)
                .copied()
                .filter(|_| clip.stabilize.is_some())
                .unwrap_or(-1.0),
            stabilize_zoom: steady.map_or(-1.0, |(zoom, _)| zoom as f32),
            stabilize_needed: steady.map_or(-1.0, |(_, needed)| needed as f32),
            enhance_progress: self
                .enhance_jobs
                .get(&clip.id)
                .map(|(_, fraction)| *fraction)
                .unwrap_or(-1.0),
            enhance_fetching: self
                .enhance_jobs
                .get(&clip.id)
                .is_some_and(|(fetching, _)| *fetching),
            reverse_progress: self.reverse_jobs.get(&clip.id).copied().unwrap_or(-1.0),
            enhance_linked: clip.enhanced.is_some(),
            enhance_on: self.enhance_ticked(clip),
            enhance_busy: !self.enhance_jobs.is_empty() || self.enhance_previewing.is_some(),
            enhance_size: enhance.size,
            enhance_auto: enhance.auto as i32,
            enhance_fits_2x: enhance.fits_2x,
            enhance_fits_4x: enhance.fits_4x,
            enhance_size_note: enhance.size_note.into(),
            enhance_strength: self.enhance_strength,
            enhance_previewing: self
                .enhance_previewing
                .as_ref()
                .is_some_and(|(id, _, _)| *id == clip.id),
            enhance_preview_fetch: self
                .enhance_previewing
                .as_ref()
                .filter(|(id, fetching, _)| *id == clip.id && *fetching)
                .map(|(_, _, fraction)| *fraction)
                .unwrap_or(-1.0),
            enhance_preview,
            enhance_before,
            enhance_after,
            enhance_estimate: enhance_estimate.into(),
        }
    }

    /// What the Enhance section shows for `clip` beyond its switch: the
    /// sizes its file can take, the preview made for it at the section's
    /// settings, if there is one, and what a whole run would cost.
    fn enhance_readout(&self, clip: &Clip) -> EnhanceReadout {
        let mut readout = EnhanceReadout::default();
        let Some(media) = self.enhance_source(clip) else {
            return readout;
        };
        let (width, height) = (media.width.unwrap_or(0), media.height.unwrap_or(0));
        let limit = concat_vision::enhance::LONGEST_SIDE;
        let factor = self.enhance_factor(&media);
        readout.auto = concat_vision::enhance::factor_for(width, height);
        readout.fits_2x = concat_vision::enhance::fits(width, height, 2);
        readout.fits_4x = concat_vision::enhance::fits(width, height, 4);
        // The row shows what will happen: Auto as Auto, and an ask this
        // file cannot take as the size it falls to.
        readout.size = match (self.enhance_size, factor) {
            (0, _) => 0,
            (_, 1) => 1,
            (_, 2) => 2,
            _ => 3,
        };
        readout.size_note = if !readout.fits_2x {
            tf("studio.enhanceOnlyRestore", &[&width.max(height), &limit])
        } else if !readout.fits_4x {
            tf(
                "studio.enhanceNoFourTimes",
                &[&(width * 4), &(height * 4), &limit],
            )
        } else {
            String::new()
        };
        readout.preview = self
            .enhance_preview_for(clip, &media, factor)
            .map(|preview| {
                // The model's work on the whole file - every frame of it,
                // not only the span the clip shows - at the warm tile time
                // the preview measured.
                let frames = if clip.kind == model::ClipKind::Image {
                    1.0
                } else {
                    media.duration.unwrap_or(0.0) * media.frame_rate.unwrap_or(30.0)
                };
                let per_frame = preview.tile_seconds * preview.tiles_per_frame as f64;
                let total = concat_host::enhance::estimate_seconds(
                    preview.tile_seconds,
                    preview.tiles_per_frame,
                    frames,
                );
                let estimate = if clip.kind == model::ClipKind::Image {
                    tf(
                        "studio.enhanceEstimateStill",
                        &[&crate::format::span(total)],
                    )
                } else {
                    tf(
                        "studio.enhanceEstimate",
                        &[
                            &crate::format::span(total),
                            &format!("{:.0}", frames.max(1.0)),
                            &format!("{per_frame:.1}"),
                        ],
                    )
                };
                (preview.before.clone(), preview.after.clone(), estimate)
            });
        readout
    }

    /// The source instant of `clip` under the playhead, held to the clip.
    fn source_at_playhead(&self, clip: &Clip) -> f64 {
        let along = (f64::from(self.playhead) - clip.start).clamp(0.0, clip.duration);
        clip.source_start + along * clip.speed
    }

    /// Whether the cutout model found nothing at the playhead's frame of
    /// `clip`, so the picture is showing as shot. Only an automatic cutout
    /// says so: a custom one is whatever was painted.
    fn cutout_empty(&self, clip: &Clip) -> bool {
        let Some(cutout) = clip.cutout.as_ref() else {
            return false;
        };
        if cutout.mode != model::CutoutMode::Auto {
            return false;
        }
        let (Some(session), Some(media)) = (
            self.session.as_ref(),
            self.project().media_by_id(&clip.media_id),
        ) else {
            return false;
        };
        let project = std::path::Path::new(session.path());
        let store = concat_vision::MaskStore::open(&concat_vision::mask_dir(
            project,
            &media.path,
            cutout.subject,
        ));
        store
            .mask_at(self.source_at_playhead(clip))
            .is_some_and(|mask| mask.is_blank())
    }

    /// Starts reading the first smart stroke whose region is not there
    /// yet, unless one is being read. Called after every change, and by
    /// the finished job for whatever is next.
    pub fn ensure_regions(&mut self) {
        if self.region_job.is_some() || self.host.brushes.is_busy() {
            return;
        }
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let project = std::path::PathBuf::from(session.path());
        let mut next: Option<(String, RegionRequest)> = None;
        let mut tripped = Vec::new();
        'clips: for clip in &self.timeline().clips {
            let Some(cutout) = clip.cutout.as_ref() else {
                continue;
            };
            if cutout.mode != model::CutoutMode::Custom || !clip.kind.is_visual() {
                continue;
            }
            let Some(media) = self.project().media_by_id(&clip.media_id) else {
                continue;
            };
            // The source the clip shows, as the mask analysis reckons it.
            let range = (
                clip.source_start,
                clip.source_start + clip.duration * clip.speed.max(0.0625),
            );
            for stroke in &cutout.strokes {
                let request = RegionRequest {
                    project: project.clone(),
                    media_path: media.path.clone(),
                    media_size: (media.width.unwrap_or(0), media.height.unwrap_or(0)),
                    still: media.kind == model::MediaKind::Image,
                    subject: cutout.subject,
                    ranges: vec![range],
                    stroke: stroke.clone(),
                };
                if !request.outstanding() {
                    continue;
                }
                // The app died reading this one last time: reading it
                // again by itself closed the app on every open, with the
                // project shut inside. Painting the stroke again reads it.
                if request.tripped() {
                    tripped.push(request.dir());
                    continue;
                }
                next = Some((Self::analysis_key(&media.id, cutout.subject), request));
                break 'clips;
            }
        }
        for dir in tripped {
            if self.tripped_strokes.insert(dir) {
                log::warn!("smart brush: a stroke the app closed while reading is skipped");
                self.notify(&t("studio.smartBrushSkipped"), true);
            }
        }
        let Some((key, request)) = next else {
            return;
        };
        self.region_job = Some(key.clone());
        self.cutout_jobs.entry(key.clone()).or_insert((false, 0.0));
        let brushes = Arc::clone(&self.host.brushes);
        let epoch = crate::host::project_epoch();
        spawn_in_project(
            move || {
                let reporting = key.clone();
                let result = brushes.read(&request, &mut |progress| {
                    let now = match progress {
                        concat_host::cutout::Progress::Fetching { received, total } => {
                            (true, received as f32 / total.max(1) as f32)
                        }
                        concat_host::cutout::Progress::Analysing(fraction) => (false, fraction),
                    };
                    let key = reporting.clone();
                    on_ui_in_project(epoch, move |studio, _, _| {
                        if let Some(held) = studio.cutout_jobs.get_mut(&key) {
                            *held = now;
                        }
                    });
                });
                (key, result)
            },
            |studio, _, _, (key, result)| {
                studio.region_job = None;
                studio.cutout_jobs.remove(&key);
                studio.pending_stroke = None;
                match result {
                    Ok(()) => {
                        studio.request_preview();
                        studio.ensure_regions();
                    }
                    Err(error) if error.contains("cancelled") => {}
                    Err(error) => studio.notify(&tf("studio.smartBrush", &[&error]), true),
                }
            },
        );
    }

    /// The menus, the dialogs, the bin and the engine lists.
    pub fn publish_chrome(&self, app: &App, models: &Models) {
        let template_editor = app.global::<Editor>();
        let styles=templates::styles::list(&self.host.dirs.config).into_iter().map(slint::SharedString::from).collect::<Vec<_>>();
        let previous=template_editor.get_project_style_names();
        if previous.row_count()!=styles.len()||styles.iter().enumerate().any(|(i,n)|previous.row_data(i).as_ref()!=Some(n)) {
            template_editor.set_project_style_names(ModelRc::new(VecModel::from(styles)));
        }
        let selected = template_editor.get_smart_template_selected();
        let names = self.smart_template_names(0);
        let custom = self.smart_template_names(1);
        let favourites = self.smart_template_names(2);
        for (current, next, category) in [
            (template_editor.get_smart_template_names(), names, 0),
            (template_editor.get_custom_template_names(), custom, 1),
            (template_editor.get_favorite_template_names(), favourites, 2),
        ] {
            if current.row_count() != next.len() || next.iter().enumerate().any(|(i,n)| current.row_data(i).as_ref() != Some(n)) {
                let model = ModelRc::new(VecModel::from(next));
                match category {
                    0 => template_editor.set_smart_template_names(model),
                    1 => template_editor.set_custom_template_names(model),
                    _ => template_editor.set_favorite_template_names(model),
                }
            }
        }
        if selected != template_editor.get_smart_template_loaded() {
            if let Ok((sample, motion, effects)) = self.smart_template_defaults(selected.as_str()) {
                template_editor.set_smart_template_sample(sample);
                template_editor.set_smart_template_motion(motion);
                template_editor.set_smart_template_effects(effects);
            }
            let draft=self.smart_recipe(selected.as_str()).ok()
                .and_then(|recipe|serde_json::to_string_pretty(&recipe).ok()).unwrap_or_default();
            template_editor.set_smart_template_recipe_draft(draft.into());
            template_editor.set_smart_template_loaded(selected.clone());
        }
        if !selected.is_empty() && self.smart_template_defaults(selected.as_str()).is_err() {
            template_editor.set_smart_template_selected("".into());
            template_editor.set_smart_template_loaded("".into());
            template_editor.set_smart_template_recipe_draft("".into());
        }
        template_editor.set_smart_template_is_custom(self.is_custom_smart_template(selected.as_str()));
        let effect_panel = app.global::<ParticleBulk>();
        let (params, colours) = self.effect_draft_rows();
        effect_panel.set_draft_id(self.effect_selected.as_deref().unwrap_or("").into());
        effect_panel.set_draft_params(ModelRc::new(VecModel::from(params)));
        effect_panel.set_draft_colours(ModelRc::new(VecModel::from(colours)));
        let editor = app.global::<Editor>();
        #[cfg(windows)]
        {
            let profile = app.global::<crate::ui::GpuCompatibility>();
            profile.set_video_effects(!gpu_catalogue_ids("video_effects").is_empty());
            profile.set_transitions(!gpu_catalogue_ids("transitions").is_empty());
        }

        // The language, when it changed: one property the whole tree
        // reads, written only when it differs so nothing re-evaluates
        // for nothing.
        let words = app.global::<I18n>();
        let lang = SharedString::from(i18n::current());
        if words.get_lang() != lang {
            words.set_lang(lang);
        }

        // The catalogue's shelves. The groups are built in and never change;
        // the entries are whatever each library's search, shelf and star let
        // through, so they are rebuilt here and `sync` makes an unchanged
        // one a no-op.
        let starred = &self.prefs.favourites;
        let stamp = ShelfStamp {
            catalogue: std::ptr::from_ref(Catalogue::builtin()) as usize,
            cards: self.cards_drawn,
            lang: i18n::current(),
            views: self
                .library
                .iter()
                .map(|view| {
                    (
                        view.query.clone(),
                        view.group,
                        view.favourites,
                        view.category.clone(),
                    )
                })
                .collect(),
            favourites: starred.clone(),
        };
        if self.shelf_stamp.borrow().as_ref() != Some(&stamp) {
            // The looks made from tables are the Adjustments page's, not
            // the Filters page's.
            // Looks is a single grid; preserve search and Favorites while
            // ignoring any previous category or group selection.
            let looks_view = LibraryView {
                group: -1,
                category: String::new(),
                ..self.library[0].clone()
            };
            let (groups, entries) = shelves(
                SHELF_KINDS[0],
                &looks_view,
                starred,
                &self.look_art,
                &self.card_paths,
                |package| (!cfg!(windows) || gpu_catalogue_has("filters", package.id())) && !is_lut(package),
            );
            sync(&models.filter_groups, groups);
            sync(&models.catalogue_filters, entries);
            // The fixed built-in cinematic library, independent of other shelves.
            let every = LibraryView {
                group: -1,
                ..LibraryView::default()
            };
            let (_, entries) = shelves(
                SHELF_KINDS[0],
                &every,
                starred,
                &self.look_art,
                &self.card_paths,
                |package| concat_effects::cinematic_luts::contains(package.id()),
            );
            let favorites = entries.iter().filter(|entry| entry.favourite).cloned().collect::<Vec<_>>();
            sync(&models.catalogue_lut_favorites, favorites);
            sync(&models.catalogue_luts, entries);
            // Curated color-grading presets reuse the built-in LUT artwork;
            // the preset itself combines this LUT with native Adjust values.
            let grade_entries = COLOR_GRADE_CATALOGUE.iter().filter_map(|(id, name, description, art_id)| {
                let package = Catalogue::builtin().get(*art_id)?;
                Some(CatalogueEntryData {
                    id: (*id).into(),
                    name: (*name).into(),
                    category: "Color Grading".into(),
                    group: 0,
                    description: (*description).into(),
                    favourite: starred.iter().any(|held| held.as_str() == *id),
                    tags: String::new().into(),
                    user_tags: String::new().into(),
                    art: package_art(package, &self.look_art, &self.card_paths),
                })
            }).collect::<Vec<_>>();
            sync(&models.catalogue_color_grading, grade_entries);
            app.global::<Editor>().set_adjustment_art(
                Catalogue::builtin()
                    .get(ADJUST_ID)
                    .map(|package| package_art(package, &self.look_art, &self.card_paths))
                    .unwrap_or_default(),
            );
            let (groups, entries) = shelves(
                SHELF_KINDS[1],
                &self.library[1],
                starred,
                &self.look_art,
                &self.card_paths,
                |package| !cfg!(windows) || gpu_catalogue_has("video_effects", package.id()),
            );
            sync(&models.effect_groups, groups);
            sync(&models.catalogue_effects, entries);
            let (groups, entries) = shelves(
                SHELF_KINDS[2],
                &self.library[2],
                starred,
                &self.look_art,
                &self.card_paths,
                |_| !cfg!(windows),
            );
            sync(&models.audio_groups, groups);
            sync(&models.catalogue_audio, entries);
            // Transitions have just All and Favorites; keep the original
            // package categories for inspector metadata, not browsing filters.
            let transitions_view = LibraryView {
                group: -1,
                category: String::new(),
                ..self.library[3].clone()
            };
            let (groups, entries) = shelves(
                SHELF_KINDS[3],
                &transitions_view,
                starred,
                &self.look_art,
                &self.card_paths,
                |package| !cfg!(windows) || gpu_catalogue_has("transitions", package.id()),
            );
            sync(&models.transition_groups, groups);
            sync(&models.catalogue_transitions, entries);
            *self.shelf_stamp.borrow_mut() = Some(stamp);
        }
        sync(
            &models.library_views,
            self.library
                .iter()
                .map(|view| LibraryViewData {
                    query: view.query.as_str().into(),
                    group: view.group,
                    favourites: view.favourites,
                    category: view.category.as_str().into(),
                })
                .collect(),
        );

        app.set_on_start(self.on_start);
        app.set_project_name(self.project_name.as_str().into());
        app.set_project_status(
            if self.dirty {
                "unsaved changes"
            } else {
                "saved"
            }
            .into(),
        );
        app.set_toast(ToastData {
            token: self.toast.token,
            message: self.toast.message.as_str().into(),
            failed: self.toast.failed,
        });
        app.set_start(self.start.data());
        app.set_recents_total(self.recents.len() as i32);
        sync(
            &models.recents,
            crate::panes::start::shown(&self.recents, &self.start.query, self.start.sort)
                .into_iter()
                .map(|recent| {
                    let project = &recent.info;
                    RecentProjectData {
                        path: project.path.as_str().into(),
                        name: project.name.as_str().into(),
                        detail: format!(
                            "{} × {} · {}",
                            project.width,
                            project.height,
                            rate_label(project.rate_num, project.rate_den)
                        )
                        .into(),
                        // When it was last worked on, which is what a
                        // person means by recent; when it was last opened
                        // where the file keeps no time.
                        when: when_phrase(recent.edited_at.unwrap_or(project.opened_at)).into(),
                        length: self
                            .lengths
                            .get(&project.path)
                            .copied()
                            .flatten()
                            .filter(|seconds| *seconds > 0.0)
                            .map(running_time)
                            .unwrap_or_default()
                            .into(),
                        ratio: project.width as f32 / project.height.max(1) as f32,
                        missing: !recent.present,
                        poster: self.posters.get(&project.path).cloned().unwrap_or_default(),
                    }
                })
                .collect(),
        );

        // The Text page's presets: the look each card draws its name in.
        // All of them for the phone's one shelf; on the desktop, Styles
        // has the Latin ones and Languages, under it, the rest.
        let cards: Vec<TextPresetData> = self
            .text_presets
            .iter()
            .map(|preset| {
                let plate = colour_of(&preset.style.background);
                TextPresetData {
                    id: preset.id.as_str().into(),
                    name: preset.name.as_str().into(),
                    language: preset.language.as_str().into(),
                    sample: preset.sample.as_str().into(),
                    family: preset.style.font_family.trim_matches('"').into(),
                    weight: preset.style.font_weight.round() as i32,
                    italic: preset.style.italic,
                    fill: colour_of(&preset.style.color),
                    plate,
                    plated: plate.alpha() > 0,
                    stroke: colour_of(&preset.style.stroke_color),
                    stroke_width: preset.style.stroke_width as f32,
                    align: align_of(preset.style.align),
                }
            })
            .collect();
        let latin = |card: &TextPresetData| card.language.eq_ignore_ascii_case("latin");
        sync(
            &models.style_presets,
            cards.iter()
                .filter(|card| if cfg!(windows) {
                    concat_api::caption_presets::is_caption(card.id.as_str())
                } else {
                    latin(card)
                })
                .cloned()
                .collect(),
        );
        sync(
            &models.language_presets,
            cards.iter().filter(|card| !latin(card)).cloned().collect(),
        );
        sync(&models.text_presets, cards);

        // The bin.
        // The Media shelves count the imports; what the editor made is
        // counted on its own shelf under Generated. See MediaBin::shows.
        let items = &self.project().media;
        sync(&models.media, self.media.rows(self));
        let imported = |kind: Option<model::MediaKind>| {
            items
                .iter()
                .filter(|item| item.origin.is_none() && kind.is_none_or(|kind| item.kind == kind))
                .count() as i32
        };
        editor.set_media_count_all(imported(None));
        editor.set_media_count_video(imported(Some(model::MediaKind::Video)));
        editor.set_media_count_audio(imported(Some(model::MediaKind::Audio)));
        editor.set_media_count_images(imported(Some(model::MediaKind::Image)));
        editor.set_media_count_speech(
            items
                .iter()
                .filter(|item| item.origin == Some(model::MediaOrigin::Speech))
                .count() as i32,
        );
        editor.set_media_count_processed(
            items
                .iter()
                .filter(|item| item.origin == Some(model::MediaOrigin::Processed))
                .count() as i32,
        );
        editor.set_media_selected_count(self.media.selected.len() as i32);
        editor.set_media_filter(self.media.filter);
        editor.set_media_query(self.media.query.as_str().into());
        editor.set_media_jump_token(self.media_jump);
        editor.set_importing(false);

        let (width, height) = self.output_size();
        editor.set_output_width(width as i32);
        editor.set_output_height(height as i32);
        editor.set_ratio_index(
            OUTPUTS
                .iter()
                .position(|size| *size == (width as i32, height as i32))
                .map_or(-1, |index| index as i32),
        );
        editor.set_quality_index(self.quality_of() as i32);

        // The Details panel, and the sheet its Modify button opens. The
        // frame, rate and duration are the active timeline's, and the panel
        // says so by name; the name and folder are the project's.
        let folder: SharedString = self
            .session
            .as_ref()
            .map(|session| session.path().to_owned())
            .unwrap_or_else(|| "—".to_owned())
            .into();
        let timeline_name: SharedString = self.timeline().name.as_str().into();
        editor.set_project_name(self.project_name.as_str().into());
        editor.set_project_folder(folder.clone());
        editor.set_timeline_name(timeline_name.clone());
        editor.set_project_output(format!("{width} × {height}").into());
        editor.set_project_rate(format!("{:.2} fps", self.frame_rate()).into());
        editor.set_project_duration(frames_timecode(self.duration(), self.frame_rate()).into());
        editor.set_count_media(self.project().media.len() as i32);
        editor.set_count_tracks(self.timeline().tracks.len() as i32);
        editor.set_count_clips(self.timeline().clips.len() as i32);
        app.set_project_sheet(self.project_sheet.data(self));

        let rows = self.menu();
        editor.set_menu_height(Self::menu_height(&rows));
        sync(&models.menu, rows);
        editor.set_menu_token(self.menu_token);

        app.set_export(self.export.data(self));
        app.set_settings(self.settings.data(self));
        sync(&models.transcribers, self.settings.transcriber_rows());
        sync(&models.voices, self.settings.voice_rows());
        sync(&models.versions, self.settings.version_rows());
        sync(&models.version_details, self.settings.version_details());
        app.set_relink(self.relink.data());
        app.set_confirm(self.confirm_data());

        // The speech sheets, and the lists they choose from.
        let transcribers = installed(&self.settings.transcribers);
        sync(
            &models.caption_models,
            transcribers
                .iter()
                .map(|model| SharedString::from(model.name.as_str()))
                .collect(),
        );
        app.set_captions(self.captions.data(self));
        let voices = installed(&self.settings.voices);
        sync(
            &models.speech_models,
            voices
                .iter()
                .map(|model| SharedString::from(model.name.as_str()))
                .collect(),
        );
        sync(
            &models.speech_model_details,
            self.speech.model_detail_rows(self),
        );
        sync(&models.speakers, self.speech.speaker_rows());
        sync(&models.speaker_details, self.speech.speaker_detail_rows());
        sync(&models.speaker_avatars, self.speech.speaker_avatar_rows());
        sync(&models.speech_samples, self.speech.sample_rows(self));
        sync(
            &models.speech_sample_waves,
            self.speech.sample_wave_rows(self),
        );
        sync(
            &models.speech_sample_details,
            self.speech.sample_detail_rows(self),
        );
        app.set_speech(self.speech.data(self));
        // The Audio page.
        sync(&models.sounds_mine, self.sounds.mine());
        sync(&models.sounds_builtin, self.sounds.builtin_rows());
        sync(&models.sounds_concat, self.sounds.concat_rows());
        {
            use crate::panes::sounds::ConcatState;
            let page = app.global::<crate::ui::Sounds>();
            page.set_concat_state(match self.sounds.concat {
                ConcatState::Idle => 0,
                ConcatState::Loading => 1,
                ConcatState::Ready => 2,
                ConcatState::Soon => 3,
                ConcatState::Offline => 4,
            });
            page.set_concat_category(self.sounds.category as i32);
        }
        app.global::<crate::ui::Sounds>()
            .set_importing(self.sounds.importing);
        let (saved, builtin, styles, ready) = self.voice_cards();
        sync(&models.voices_saved, saved);
        sync(&models.voices_builtin, builtin);
        sync(&models.voice_styles, styles);
        app.global::<crate::ui::Sounds>().set_voices_ready(ready);
        self.publish_source(app);
        sync(&models.voiceover_devices, self.voiceover.device_rows());
        app.set_voiceover(self.voiceover.data(self));
        editor.set_recording(self.voiceover.recording());
        editor.set_captions_open(self.captions.open);
        editor.set_groq_running(self.captions.caption_batch_busy());
        editor.set_caption_batch_progress(self.captions.section_progress().into());
        editor.set_caption_retry_available(self.captions.section_retry_available());
        editor.set_speech_open(self.speech.open);
        editor.set_voiceover_open(self.voiceover.is_open());

        let bar = self.menu_bar();
        app.set_app_menu_height(Self::menu_height(&bar));
        sync(&models.bar, bar);
        app.set_app_menu_token(self.menu_bar_token);
        app.set_open_menu(self.open_menu);
    }

    /// Asks the workers for anything the launch screen or the bin is
    /// missing. Separate from `publish` because it mutates.
    pub fn refresh_art(&mut self) {
        // Called after every callback, the pointer stream included. The
        // scan over every media item - stats for proxies, JPEGs read back,
        // decodes queued - runs when the document, the screen or what is
        // pending changed, and is one comparison otherwise. The lanes'
        // cell strips follow the view, which moves on that stream, so
        // they are asked for every time; that walk is hash lookups
        // (audit 2026-09-23, #11).
        let stamp = (
            self.revision,
            self.on_start,
            self.art_pending.len() + self.posters_pending.len(),
            // Proxies switched on in Settings are seen to at once.
            self.prefs.proxies,
        );
        if self.art_stamp == Some(stamp) {
            if !self.on_start {
                self.request_window_art();
            }
            return;
        }
        self.art_stamp = Some(stamp);
        if self.on_start {
            self.request_posters();
        } else {
            self.assign_media_rows();
            self.request_media_art();
        }
    }

    /// The right-click menu: the bin card's when it was opened on one,
    /// else the clip's.
    fn menu(&self) -> Vec<MenuItemData> {
        if let Some(id) = self.menu_media.as_deref() {
            return self.media_menu(id);
        }
        let Some(clip) = self.menu_target.as_ref().and_then(|id| self.clip(id)) else {
            return Vec::new();
        };
        let locked = self.locked(&clip.track_id);
        let playhead = f64::from(self.playhead);
        let straddled = clip.start < playhead && playhead < clip.start + clip.duration;

        let action =
            |id: &str, label: String, glyph: Glyph, shortcut: &str, enabled: bool| MenuItemData {
                id: id.into(),
                label: label.into(),
                kind: MenuRow::Action,
                glyph,
                shortcut: shortcut.into(),
                enabled,
                danger: false,
                checkable: false,
                checked: false,
            };
        let check = |id: &str, label: &str, shortcut: &str, on: bool, enabled: bool| MenuItemData {
            id: id.into(),
            label: label.into(),
            kind: MenuRow::Action,
            glyph: Glyph::None,
            shortcut: shortcut.into(),
            enabled,
            danger: false,
            checkable: true,
            checked: on,
        };
        let rule = || MenuItemData {
            kind: MenuRow::Separator,
            ..Default::default()
        };

        if self.compound_edit_scope.is_some()&&self.scoped_collapsed(clip).is_some(){return vec![action("enter-compound","Edit Nested Contents".into(),Glyph::Fold,"",!locked),action("reset-compound-style","Reset Parent Appearance".into(),Glyph::None,"",!locked),action("exit-compound","Return to Parent Timeline".into(),Glyph::Fold,"",true)];}
        if self.scoped_collapsed(clip).is_some(){
            if concat_project::drag_edit::visible_compound_group(clip)!=concat_project::drag_edit::group_of(clip){
                return vec![action("enter-compound","Edit Nested Contents".into(),Glyph::Fold,"",!locked),action("reset-compound-style","Reset Parent Appearance".into(),Glyph::None,"",!locked),action("expand-group","Open Nested Compound".into(),Glyph::Fold,"",!locked),
                    action("collapse-parent-group","Collapse Parent Compound".into(),Glyph::Fold,"",!locked)];
            }
            return vec![
                action("enter-compound","Edit Compound Contents".into(),Glyph::Fold,"",!locked),
                action("reset-compound-style","Reset Parent Appearance".into(),Glyph::None,"",!locked),
                action("expand-group","Open Compound Clip".into(),Glyph::Fold,"",!locked),
                action("copy",t("common.copy"),Glyph::Copy,"",true),
                action("duplicate",t("studio.duplicate"),Glyph::Plus,"",!locked),
                action("delete",t("common.delete"),Glyph::None,"",!locked),
            ];
        }
        let mut rows = vec![
            action(
                "copy",
                t("common.copy"),
                Glyph::Copy,
                &keymap::label(&self.prefs, "copy"),
                true,
            ),
            action(
                "duplicate",
                t("studio.duplicate"),
                Glyph::Plus,
                &keymap::label(&self.prefs, "duplicate"),
                !locked,
            ),
            action(
                "paste",
                t("studio.paste"),
                Glyph::Plus,
                &keymap::label(&self.prefs, "paste"),
                !self.clipboard.is_empty(),
            ),
            rule(),
            action(
                "split",
                t("studio.splitAtPlayhead"),
                Glyph::Split,
                &keymap::label(&self.prefs, "split"),
                straddled && !locked,
            ),
            // CapCut's Delete Left and Right, here as on the keys; on a
            // phone, whose More is this menu, the only way to them.
            action(
                "delete-left",
                t("shortcuts.deleteLeft"),
                Glyph::None,
                &keymap::label(&self.prefs, "delete-left"),
                straddled && !locked,
            ),
            action(
                "delete-right",
                t("shortcuts.deleteRight"),
                Glyph::None,
                &keymap::label(&self.prefs, "delete-right"),
                straddled && !locked,
            ),
            action(
                "merge",
                self.merge_label(),
                Glyph::Merge,
                "",
                self.merge_blocked().is_none(),
            ),
            action(
                "freeze",
                "Freeze frame".into(),
                Glyph::Frame,
                &keymap::label(&self.prefs, "freeze"),
                straddled
                    && !locked
                    && (clip.kind == model::ClipKind::Video || clip.kind == model::ClipKind::Image),
            ),
        ];
        if self.compound_edit_scope.is_some(){rows.insert(0,action("exit-compound","Return to Parent Timeline".into(),Glyph::Fold,"",true));}
        else {
            let ids = self.scoped_group_selection(&self.selection);
            let eligible = (2..=512).contains(&ids.len()) && ids.iter().all(|id|
                self.clip(id).is_some_and(|c| !self.locked(&c.track_id)
                    && self.timeline().track(&c.track_id).is_some_and(|t| t.visible)
                    && ["canvasOwner", "gpuCaptionSource", "captionWords"].iter().all(|k| !c.extra.contains_key(*k))));
            if eligible {
                rows.insert(0,action("create-compound","Create Compound Clip".into(),Glyph::Fold,"",true));
            }
        }
        if !cfg!(windows) {
            // The row opens the clip's local Enhance model in the inspector.
            rows.push(action(
                "enhance",
                t("common.enhance"),
                Glyph::Sparkle,
                "",
                !locked
                    && (clip.kind == model::ClipKind::Video || clip.kind == model::ClipKind::Image),
            ));
        }
        rows.push(rule());
        // The picture sized to the frame, whole or covering it: beside the
        // inspector's two buttons, where a vertical cut is assembled clip
        // by clip.
        if clip.kind.is_visual() {
            let frameable = !locked
                && self
                    .project()
                    .media_by_id(&clip.media_id)
                    .and_then(|media| {
                        clip.framing_scale(
                            model::Framing::Fit,
                            (media.width, media.height),
                            self.output_size(),
                            0.0,
                        )
                    })
                    .is_some();
            rows.push(action(
                "fit",
                t("studio.fitToFrame"),
                Glyph::Fit,
                "",
                frameable,
            ));
            rows.push(action(
                "fill",
                t("studio.fillFrame"),
                Glyph::Maximize,
                "",
                frameable,
            ));
            rows.push(rule());
        }
        // One slot, two verbs: the sound is either on its picture or off it.
        // Shown on every video clip, so the verb is where a person looks for
        // it, and greyed rather than gone when the file has no sound.
        let (can_detach, can_reattach) = self.sound_placement(clip);
        if can_reattach {
            rows.push(action(
                "reattach",
                t("studio.reattachAudio"),
                Glyph::Merge,
                "",
                !locked,
            ));
            rows.push(rule());
        } else if clip.kind == model::ClipKind::Video {
            rows.push(action(
                "detach",
                t("studio.detachAudio"),
                Glyph::Waveform,
                "",
                !locked && can_detach && self.clip_has_sound(clip),
            ));
            rows.push(rule());
        }
        // The clip's sound, written out as it plays, as a file of its own
        // in the bin. For anything with sound in it; a clip whose track is
        // muted still renders, since the file is the clip's and not the
        // mix's.
        if clip.kind == model::ClipKind::Audio || clip.kind == model::ClipKind::Video {
            rows.push(action(
                "export-audio",
                t("studio.exportAudio"),
                Glyph::Waveform,
                "",
                self.clip_has_sound(clip),
            ));
            // What is said in it, as titles on the timeline: the captions
            // sheet, opened on this clip. Here so the transcriber is found
            // where the sound is, not only on the tray (#302). The captions
            // land on a text lane above, not on this clip's track, so a
            // locked track does not grey it.
            rows.push(action(
                "captions",
                t("captions.generateCaptions"),
                Glyph::TextMark,
                "",
                self.clip_has_sound(clip),
            ));
            rows.push(rule());
        }
        let audible = clip.kind != model::ClipKind::Image;
        rows.push(check(
            "mute",
            &t("studio.mute"),
            &keymap::label(&self.prefs, "mute"),
            clip.volume <= 0.0,
            !locked && audible,
        ));
        rows.push(action("replace-file", "Replace Media (Keep Slot)".into(), Glyph::None, &keymap::label(&self.prefs,"replace-media"), !locked && clip.kind.is_visual()));
        rows.push(action("close-gap", "Close Gap at Playhead".into(), Glyph::None, "", !locked));
        rows.push(action("close-gaps", "Close All Internal Gaps on Track".into(), Glyph::None, "", !locked));
        rows.push(check("lock", &t("studio.lockTrack"), "", locked, true));
        rows.push(rule());
        rows.push(MenuItemData {
            id: "delete".into(),
            label: t("common.delete").into(),
            kind: MenuRow::Action,
            glyph: Glyph::Trash,
            shortcut: keymap::label(&self.prefs, "delete").into(),
            enabled: !locked,
            danger: true,
            checkable: false,
            checked: false,
        });
        // One Delete, not a Delete and a Ripple Delete: whether a delete
        // closes the gap is the tray's magnetic switch, a setting of the
        // timeline rather than a choice to make at every clip.
        rows
    }

    /// The right-click menu for a card in the bin: the file's verbs, and
    /// the one attribute a file has that every clip cut from it inherits.
    ///
    /// A picture's colour range is the media's rather than any clip's -
    /// the fix for a file that lies about its levels is a fact about the
    /// file - so it is set here, off the card, the way Resolve keeps Clip
    /// Attributes off the media pool, and not in a clip's inspector where
    /// it read as a property of the cut. Auto is the file's tag, and the
    /// codec's convention where there is none; see
    /// `concat_media::ColorRange::implied`.
    /// https://github.com/jub0t/Concat/issues/103
    fn media_menu(&self, id: &str) -> Vec<MenuItemData> {
        let Some(item) = self.project().media_by_id(id) else {
            return Vec::new();
        };
        let action = |id: &str, label: String, glyph: Glyph, danger: bool| MenuItemData {
            id: id.into(),
            label: label.into(),
            kind: MenuRow::Action,
            glyph,
            shortcut: "".into(),
            enabled: true,
            danger,
            checkable: false,
            checked: false,
        };
        // The levels go where a shortcut would: the number is what the
        // word means, and a person who knows one knows the other.
        let check = |id: &str, label: String, levels: &str, on: bool| MenuItemData {
            id: id.into(),
            label: label.into(),
            kind: MenuRow::Action,
            glyph: Glyph::None,
            shortcut: levels.into(),
            enabled: true,
            danger: false,
            checkable: true,
            checked: on,
        };
        let rule = || MenuItemData {
            kind: MenuRow::Separator,
            ..Default::default()
        };
        let mut rows = vec![
            action("add", t("studio.addAtPlayhead"), Glyph::Plus, false),
            action("insert-ripple", "Ripple Insert at Playhead (visual tracks only)".into(), Glyph::Plus, false),
            action("insert-overwrite", "Overwrite at Playhead (destination track)".into(), Glyph::Plus, false),
            action("replace-slot", "Replace Selected Clip — Keep Duration and Edits".into(), Glyph::None, false),
            action("replace-reset", "Replace Selected Clip — Keep Duration, Reset Edits".into(), Glyph::None, false),
            action("replace-ripple", "Replace Selected Clip — Source Duration (Ripple)".into(), Glyph::None, false),
            rule(),
        ];
        if item.kind != model::MediaKind::Audio
            && (!cfg!(windows) || item.color_range.is_some())
        {
            let range = item.color_range;
            rows.push(MenuItemData {
                label: t("common.colourRange").to_uppercase().into(),
                kind: MenuRow::Label,
                ..Default::default()
            });
            rows.push(check("range-auto", t("common.auto"), "", range.is_none()));
            if !cfg!(windows) {
                rows.push(check(
                    "range-limited",
                    t("common.limited"),
                    "16-235",
                    range == Some(model::ColorRange::Limited),
                ));
                rows.push(check(
                    "range-full",
                    t("common.full"),
                    "0-255",
                    range == Some(model::ColorRange::Full),
                ));
            }
            rows.push(rule());
        }
        rows.push(action("remove", t("common.remove"), Glyph::Trash, true));
        rows
    }

    /// A row of a bin card's menu, for the media it was opened on.
    pub(crate) fn c_builder_rules_directory(&self)->std::path::PathBuf {
        #[cfg(windows)]
        if let Some(root)=dirs::desktop_dir().map(|path|path.join("Scene builder")).filter(|path|path.is_dir()) {
            return root;
        }
        self.host.dirs.config.clone()
    }
    pub(crate) fn refresh_c_builder_learned_rules(&mut self) {
        match crate::c_builder::load_intelligence_rules(&self.c_builder_rules_directory()) {
            Ok(rules)=>{
                self.c_builder.learned_image_rules=rules.images;
                self.c_builder.learned_video_rules=rules.videos;
                self.c_builder.learned_videos_enabled=rules.videos_enabled;
            }
            Err(error)=>self.notify(&format!("Could not refresh shared C Builder learning rules: {error}"),true),
        }
    }
    pub(crate) fn c_builder_readiness(
        &self,
        profile_result: Result<concat_project::planning::Profile, String>,
    ) -> CBuilderReadiness {
        let name=!self.c_builder.effective_name().trim().is_empty();
        let duration=self.c_builder.duration.filter(|value|value.is_finite()&&*value>0.0);
        let narration_path=std::path::PathBuf::from(&self.c_builder.narration);
        let narration=!self.c_builder.narration.trim().is_empty()&&narration_path.is_file()&&duration.is_some();
        let explicit_json=!self.c_builder.narration_json.trim().is_empty();
        let json_path=if explicit_json{std::path::PathBuf::from(&self.c_builder.narration_json)}
            else{narration_path.with_extension("json")};
        let narration_json_ready=if let Some(package)=self.c_builder.project_package.as_ref(){package.files_unchanged()}else{match std::fs::symlink_metadata(&json_path){
            Ok(meta)=>meta.is_file()&&!meta.file_type().is_symlink()&&self.c_builder.narration_analysis.is_some(),
            Err(error) if error.kind()==std::io::ErrorKind::NotFound=>!explicit_json,
            Err(_)=>false,
        }};

        let scanning=self.c_builder.scanning&&self.cb_generation_cancel.is_none();
        let narration_matching_pending=self.c_builder.narration_analysis.is_some()&&self.c_builder.narration_alignment.is_none();
        let pending=scanning||self.c_builder.intro_scanning||narration_matching_pending;
        let media_folder=std::path::PathBuf::from(&self.c_builder.folder);
        let media=!scanning&&media_folder.is_dir()&&!self.c_builder.assets.is_empty();

        let mut profile_error=None;
        let mut profile=match profile_result{Ok(profile)=>Some(profile),Err(error)=>{profile_error=Some(error);None}};
        let mut eligible_intro_assets=self.c_builder.intro_assets.clone();
        if let Some(profile)=profile.as_mut(){
            if self.c_builder.intro_assets.is_empty(){profile.video_intro_seconds=0;}
            if let Err(error)=crate::c_builder_intelligence::prepare_profile_with_alignment(
                profile,self.c_builder.narration_alignment.as_ref(),self.prefs.c_builder_video_ratio.unwrap_or(30)){
                profile_error=Some(error);
            }
            let intro_root=std::path::PathBuf::from(&self.c_builder.intro_folder);
            if self.c_builder.project_intro_available&&!intro_root.as_os_str().is_empty(){
                let project_name=self.c_builder.effective_name();
                match self.c_builder.project_package.as_ref().filter(|p|p.root.is_some()).map(|p|p.intro(self.c_builder.intro_settings))
                    .unwrap_or_else(||crate::c_builder::load_project_intro_from_root(&intro_root,project_name.as_str(),self.c_builder.intro_settings)){
                    Ok(Some(project_intro))=>{
                        let fixed:std::collections::BTreeSet<_>=project_intro.clips.iter().map(|clip|clip.asset.path.as_str()).collect();
                        eligible_intro_assets.retain(|asset|!fixed.contains(asset.path.as_str()));
                    },
                    Ok(None)=>{},
                    Err(error)=>profile_error=Some(error),
                }
            }
            if profile.video_intro_seconds>0&&eligible_intro_assets.is_empty(){
                profile_error=Some("No unused intro videos remain after excluding the project's fixed intro media".into());
            }
        }

        let mut planning=false;
        if let (Some(profile),Some(duration))=(profile.as_ref(),duration){
            if profile_error.is_none()&&profile.validate().is_ok(){
                match crate::c_builder_intelligence::plan_profile(
                    &self.c_builder.assets,
                    (!eligible_intro_assets.is_empty()).then_some(eligible_intro_assets.as_slice()),
                    duration,"","",profile,self.c_builder.narration_alignment.as_ref()){
                    Ok(_)=>planning=true,
                    Err(error)=>profile_error=Some(error),
                }
            }
        }

        let selection=if planning&&media{
            profile.as_ref().and_then(|profile|profile.media_selection.as_ref()).is_some_and(|selection|{
                let image_selected=self.c_builder.assets.iter().any(|asset|asset.kind=="image"
                    &&selection.images.get(&asset.keyword).is_some_and(|row|row.selected&&row.weight>0));
                let min_video=profile.as_ref().map_or(0.0,|profile|profile.video_seconds[0]);
                let video_selected=selection.videos_enabled&&self.c_builder.assets.iter().any(|asset|{
                    asset.kind=="video"&&asset.duration.is_some_and(|seconds|seconds.is_finite()&&seconds>=min_video)
                        &&selection.videos.get(&asset.keyword).is_some_and(|row|row.selected&&row.weight>0)
                });
                image_selected||video_selected
            })
        }else{false};

        let wants_video_intro=profile.as_ref().is_some_and(|profile|profile.video_intro_seconds>0&&!eligible_intro_assets.is_empty());
        let intro=if !self.c_builder.intro_settings.enabled{0}
            else if self.c_builder.intro_scanning{2}
            else if wants_video_intro{
                let valid=profile.as_ref().is_some_and(|profile|{
                    let selected=eligible_intro_assets.iter().any(|asset|asset.kind=="video");
                    let duration_valid=duration.is_some_and(|duration|f64::from(profile.video_intro_seconds)<=(duration/3.0).floor());
                    let normal=std::path::PathBuf::from(&self.c_builder.folder);
                    let intro_root=std::path::PathBuf::from(&self.c_builder.intro_folder);
                    selected&&duration_valid&&crate::check_cb_libraries(&normal,&intro_root).is_ok()
                });
                if valid{1}else{3}
            }else if self.c_builder.project_intro_available{1}else{0};

        let output_path=std::path::PathBuf::from(&self.cb_output_folder);
        let output=c_builder_output_folder_available(&output_path);
        let music_available=crate::c_builder_selected_music_source(&self.c_builder).get("available").and_then(|v|v.as_bool()).unwrap_or(false);
        let music=if !self.c_builder.music_settings.enabled{0}else if music_available{1}else{2};
        let ready=self.c_builder.input_error.is_empty()&&name&&narration&&narration_json_ready&&media&&selection&&planning&&output
            &&intro!=2&&intro!=3&&!pending&&self.cb_pending_used.is_none()&&self.cb_generation_cancel.is_none();
        let message=if !self.c_builder.input_error.is_empty(){self.c_builder.input_error.clone()}
            else if pending{"Waiting for media scanning or narration matching to finish".to_owned()}
            else if self.cb_pending_used.is_some(){"Retry the blocked used-media step before generating another timeline".to_owned()}
            else if !name{"Enter a valid project name".to_owned()}
            else if !narration{"Select a valid narration audio file".to_owned()}
            else if !narration_json_ready{"Selected narration JSON is missing or invalid; choose a valid JSON transcript before generating".to_owned()}
            else if !media{"Select and scan a media folder containing usable files".to_owned()}
            else if !selection{"Select at least one eligible image or enabled video keyword with a positive share".to_owned()}
            else if !planning{profile_error.unwrap_or_else(||"The current media and timeline constraints cannot produce a valid plan".to_owned())}
            else if intro==3{"No usable, non-conflicting intro videos are available for this project".to_owned()}
            else if !output{"Choose an output folder that exists or can be created".to_owned()}
            else if self.cb_generation_cancel.is_some(){"Generation is already in progress".to_owned()}
            else{"Ready to generate".to_owned()};
        CBuilderReadiness{name,narration,media,selection,planning,output,intro,music,pending,ready,message}
    }

    fn c_builder_profile(&self,json:&str)->Result<concat_project::planning::Profile,String> {
        let source=if json.trim().is_empty(){self.c_builder.profile_json.as_str()}else{json};
        if source.trim().is_empty(){Ok(Default::default())}else{concat_project::planning::Profile::from_json(source)}
    }
    pub fn set_c_builder_keyword(&mut self,json:&str,video:bool,keyword:&str,selected:bool,weight:i32) {
        if self.c_builder.scanning{return;}
        if !self.c_builder.assets.iter().any(|a|a.keyword==keyword&&(a.kind=="video")==video){
            self.notify("Media keyword is no longer available; refresh the library",true);return;
        }
        let mut profile=match self.c_builder_profile(json){Ok(p)=>p,Err(e)=>{self.notify(&e,true);return;}};
        let selection=profile.media_selection.get_or_insert_with(Default::default);
        let normalized_weight=weight.clamp(0,100) as u32;
        selection.change_keyword(video,keyword,selected,normalized_weight);
        // change_keyword redistributes the full 100% budget among peers.
        // Persist the whole resulting allocation, not only the slider's row.
        let rows=if video{&selection.videos}else{&selection.images};
        if video {
            self.c_builder.manual_video_overrides.extend(rows.iter().map(|(name,row)|(name.clone(),row.clone())));
            self.c_builder.learned_video_rules.extend(rows.iter().map(|(name,row)|(crate::c_builder::learned_keyword_key(name),row.clone())));
        } else {
            self.c_builder.manual_image_overrides.extend(rows.iter().map(|(name,row)|(name.clone(),row.clone())));
            self.c_builder.learned_image_rules.extend(rows.iter().map(|(name,row)|(crate::c_builder::learned_keyword_key(name),row.clone())));
        }
        // A deliberate user edit takes precedence over any later background scan completion.
        if !selected { self.c_builder.forget_keyword_weight(video, keyword); }
        self.c_builder.profile_json=serde_json::to_string_pretty(&profile).unwrap_or_default();
        if let Err(error)=crate::c_builder::save_intelligence_rules(&self.c_builder_rules_directory(),&self.c_builder) {
            self.notify(&format!("Keyword choice applied, but learning rule could not be saved: {error}"),true);
        }
        self.c_builder.preview.clear();self.c_builder.preview_shots.clear();
        self.apply_within("c-builder-media-selection",Command::SetPlanningProfile {profile:serde_json::to_value(profile).unwrap_or_default()});
    }
    pub fn equalize_c_builder_keywords(&mut self,json:&str,video:bool) {
        self.allocate_c_builder_keywords(json,video,false);
    }
    pub fn select_all_c_builder_keywords(&mut self,json:&str,video:bool) {
        self.allocate_c_builder_keywords(json,video,true);
    }
    fn allocate_c_builder_keywords(&mut self,json:&str,video:bool,select_all:bool) {
        if self.c_builder.scanning{return;}
        let mut profile=match self.c_builder_profile(json){Ok(p)=>p,Err(e)=>{self.notify(&e,true);return;}};
        let min_video=profile.video_seconds[0];
        let selection=profile.media_selection.get_or_insert_with(Default::default);
        if select_all {
            // Match the eligible groups shown by c_builder_keyword_rows. Publish
            // once so Select All is one undoable selection transaction.
            let entries=if video{&mut selection.videos}else{&mut selection.images};
            let keywords:std::collections::BTreeSet<_>=self.c_builder.assets.iter()
                .filter(|asset|(asset.kind=="video")==video
                    &&(!video||asset.duration.is_some_and(|seconds|seconds.is_finite()&&seconds>=min_video)))
                .map(|asset|asset.keyword.clone()).collect();
            for (keyword,row) in entries.iter_mut() {
                if !keywords.contains(keyword) { row.selected=false;row.weight=0; }
            }
            for keyword in keywords {
                entries.entry(keyword).or_default().selected=true;
            }
        }
        selection.equalize(video);
        let rows=if video{&selection.videos}else{&selection.images};
        if video {
            self.c_builder.manual_video_overrides.extend(rows.iter().map(|(keyword,row)|(keyword.clone(),row.clone())));
            self.c_builder.learned_video_rules.extend(rows.iter().map(|(keyword,row)|(crate::c_builder::learned_keyword_key(keyword),row.clone())));
        } else {
            self.c_builder.manual_image_overrides.extend(rows.iter().map(|(keyword,row)|(keyword.clone(),row.clone())));
            self.c_builder.learned_image_rules.extend(rows.iter().map(|(keyword,row)|(crate::c_builder::learned_keyword_key(keyword),row.clone())));
        }
        self.c_builder.profile_json=serde_json::to_string_pretty(&profile).unwrap_or_default();
        if let Err(error)=crate::c_builder::save_intelligence_rules(&self.c_builder_rules_directory(),&self.c_builder) {
            self.notify(&format!("Keyword weights applied, but learning rule could not be saved: {error}"),true);
        }
        self.c_builder.preview.clear();self.c_builder.preview_shots.clear();
        self.apply_within("c-builder-media-selection",Command::SetPlanningProfile {profile:serde_json::to_value(profile).unwrap_or_default()});
    }
    pub fn set_c_builder_videos_enabled(&mut self,json:&str,on:bool) {
        if self.c_builder.scanning{return;}
        let mut profile=match self.c_builder_profile(json){Ok(p)=>p,Err(e)=>{self.notify(&e,true);return;}};
        let selection=profile.media_selection.get_or_insert_with(Default::default);
        selection.normalize();
        selection.videos_enabled=on;
        self.c_builder.manual_videos_enabled=Some(on);
        self.c_builder.learned_videos_enabled=Some(on);
        self.c_builder.profile_json=serde_json::to_string_pretty(&profile).unwrap_or_default();
        if let Err(error)=crate::c_builder::save_intelligence_rules(&self.c_builder_rules_directory(),&self.c_builder) {
            self.notify(&format!("Video preference applied, but learning rule could not be saved: {error}"),true);
        }
        self.c_builder.preview.clear();self.c_builder.preview_shots.clear();
        self.apply_within("c-builder-media-selection",Command::SetPlanningProfile {profile:serde_json::to_value(profile).unwrap_or_default()});
    }
    fn c_builder_keyword_rows(&self,video:bool,profile:&concat_project::planning::Profile)->(Vec<crate::ui::CBuilderKeywordData>,String) {
        let min_video=profile.video_seconds[0];
        let mut groups=std::collections::BTreeMap::<&str,usize>::new();
        for asset in self.c_builder.assets.iter().filter(|asset|(asset.kind=="video")==video
            &&(!video||asset.duration.is_some_and(|seconds|seconds.is_finite()&&seconds>=min_video))){
            *groups.entry(&asset.keyword).or_default()+=1;
        }
        let mut selection=profile.media_selection.clone().unwrap_or_default();
        selection.normalize();
        let mut effective=profile.clone();
        effective.media_selection=Some(selection.clone());
        let mut required_by_group=HashMap::<String,usize>::new();
        let duration=self.c_builder.duration.filter(|value|value.is_finite()&&*value>0.0);
        let mut intro_assets=self.c_builder.intro_assets.clone();
        let intro_root=std::path::PathBuf::from(&self.c_builder.intro_folder);
        if self.c_builder.project_intro_available&&!intro_root.as_os_str().is_empty(){
            let project_name=self.c_builder.effective_name();
            if let Ok(Some(project_intro))=crate::c_builder::load_project_intro_from_root(
                &intro_root,project_name.as_str(),self.c_builder.intro_settings){
                let fixed:std::collections::BTreeSet<_>=project_intro.clips.iter().map(|clip|clip.asset.path.as_str()).collect();
                intro_assets.retain(|asset|!fixed.contains(asset.path.as_str()));
            }
        }
        if let Some(duration)=duration{
            if let Ok((shots,_))=crate::c_builder_intelligence::plan_profile(
                &self.c_builder.assets,(!intro_assets.is_empty()).then_some(intro_assets.as_slice()),
                duration,"","",&effective,self.c_builder.narration_alignment.as_ref()){
                let intro_us=u64::from(effective.video_intro_seconds).saturating_mul(1_000_000);
                for shot in shots.into_iter().filter(|shot|shot.start_us>=intro_us&&(shot.asset.kind=="video")==video){
                    *required_by_group.entry(shot.asset.keyword).or_default()+=1;
                }
            }
        }
        let selections=if video{&selection.videos}else{&selection.images};
        let rows:Vec<_>=groups.into_iter().map(|(keyword,available)|{
            let selected=selections.get(keyword);
            crate::ui::CBuilderKeywordData{keyword:keyword.into(),
                available:available.min(i32::MAX as usize) as i32,
                required:required_by_group.get(keyword).copied().unwrap_or(0).min(i32::MAX as usize) as i32,
                selected:selected.is_some_and(|row|row.selected),
                weight:selected.filter(|row|row.selected).map_or_else(||self.c_builder.remembered_keyword_weight(video,keyword) as f32,|row|row.weight as f32)}
        }).collect();
        let count=rows.iter().filter(|row|row.selected&&row.weight>0.).count();
        let total:u32=rows.iter().filter(|row|row.selected&&row.weight>0.).map(|row|row.weight as u32).sum();
        let summary=if count==0{"0 active groups · select a keyword to allocate the 100% budget".into()}
            else{format!("{count} active groups · {total}% allocated · percentages are selection probabilities")};
        (rows,summary)
    }

    /// Replace a clip from a project-owned copy, keeping the source file untouched.
    fn replace_media_file(&mut self, clip_id: String) {
        let Some(project_path) = self.session.as_ref().map(|session| session.path().to_owned()) else {
            return;
        };
        let expected_project_path = project_path.clone();
        crate::host::pick_files_then(
            "Replace clip media".into(),
            Some(("Images and Videos".into(), &["jpg", "jpeg", "png", "webp", "mp4", "mov", "mkv", "webm"])),
            move |studio, _, _, paths| {
                if studio.session.as_ref().is_none_or(|session| session.path() != expected_project_path.as_str()) {
                    return;
                }
                if let Some(path) = paths.into_iter().next() {
                    crate::host::spawn_in_project(
                        move || -> Result<PreparedMediaReplacement, String> {
                            let source = concat_host::media::probe(&path.to_string_lossy())?;
                            if source.kind == concat_project::model::MediaKind::Audio {
                                return Err("Choose an image or video".into());
                            }
                            let display_name = source.to_new_media().name;
                            let is_image = source.kind == concat_project::model::MediaKind::Image;
                            let project = std::path::PathBuf::from(project_path).canonicalize()
                                .map_err(|e| format!("Could not resolve project folder: {e}"))?;
                            let copied = concat_host::media::copy_to_project(&project, &source.path)?;
                            let destination = copied.path.clone();
                            let source_path = copied.source_path.clone();
                            let content_sha256 = copied.sha256.clone();
                            let created = copied.created_file;
                            let mut cleanup = PendingStudioMediaCopy::default();
                            if created {
                                cleanup.path = Some(destination.clone());
                            }
                            let destination_text = destination.to_str()
                                .ok_or_else(|| "project media path is not valid Unicode".to_owned())?;
                            let summary = if created || destination != std::path::PathBuf::from(&source.path) {
                                concat_host::media::probe(destination_text)?
                            } else {
                                source
                            };
                            let mut item = summary.to_new_media();
                            item.name = display_name;
                            let provenance = if is_image {
                                Some(concat_host::media::make_provenance(&source_path, &content_sha256, None)?)
                            } else {
                                None
                            };
                            Ok(PreparedMediaReplacement { item, cleanup, provenance })
                        },
                        move |studio, _, _, result| match result {
                            Ok(prepared) => {
                                if let Some(track_id) = studio.clip(&clip_id).map(|clip| clip.track_id.clone()) {
                                    let (tracks, locked_tracks) = studio.edit_scope(&track_id);
                                    let command = Command::ReplaceMediaFromFile {
                                        clip_id,
                                        item: prepared.item,
                                        use_source_duration: false,
                                        keep_edits: true,
                                        tracks,
                                        locked_tracks,
                                        linked_audio: false,
                                        provenance: prepared.provenance,
                                    };
                                    let mut cleanup = prepared.cleanup;
                                    match studio.apply_result(command) {
                                        Ok(_) => cleanup.keep(),
                                        Err(error) => studio.notify(&error, true),
                                    }
                                }
                            }
                            Err(error) => studio.notify(&error, true),
                        },
                    );
                }
            },
        );
    }

    /// The project's override of the user's default magnetic editing preference.
    pub fn magnetic(&self) -> bool {
        if self.compound_edit_scope.is_some(){return false;}
        self.timeline().extra.get("magnetic").and_then(serde_json::Value::as_bool)
            .unwrap_or(self.prefs.magnetic)
    }

    /// Audio lanes may be empty at the playhead while still containing a
    /// continuous narration elsewhere. They are never a default visual target.
    fn visual_lane(&self, id: &str) -> bool {
        !self.timeline().clips.iter().any(|clip|
            clip.track_id == id && clip.kind == model::ClipKind::Audio)
            && self.timeline().track(id).is_some_and(|track| {
                track.extra.get("audioOnly").and_then(serde_json::Value::as_bool) != Some(true)
                    && !["kind", "type", "mediaKind", "contentType"].iter().any(|key| {
                        track.extra.get(*key).and_then(serde_json::Value::as_str)
                            .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(),
                                "audio" | "audio-only" | "audio_only" | "sound"))
                    })
            })
    }

    fn edit_scope(&self, destination: &str) -> (Vec<String>, Vec<String>) {
        let mut tracks: Vec<String> = self.selection.iter().filter_map(|id| self.clip(id))
            .map(|c| c.track_id.clone()).collect();
        tracks.push(destination.to_owned()); tracks.sort(); tracks.dedup();
        let locked = self.timeline().tracks.iter().filter(|t| self.locked(&t.id)).map(|t|t.id.clone()).collect();
        (tracks, locked)
    }

    pub fn media_action(&mut self, id: &str, action: &str) {
        log::info!("media menu: {action} on {id}");
        let Some(row) = self.media.row_of(id) else {
            return;
        };
        if self.project().media_by_id(id).is_none() {
            return;
        }
        let range = |range| Command::SetMediaColorRange {
            media_id: id.to_owned(),
            range,
        };
        match action {
            "insert-ripple" | "insert-overwrite" => {
                let visual = self.project().media_by_id(id)
                    .is_some_and(|item| item.kind != model::MediaKind::Audio);
                let destination = self.selection.iter().filter_map(|id| self.clip(id))
                    .find(|clip| !self.locked(&clip.track_id)
                        && (!visual || (clip.kind.is_visual() && self.visual_lane(&clip.track_id))))
                    .map(|clip| clip.track_id.clone())
                    .or_else(|| self.timeline().tracks.iter()
                        .find(|t| !self.locked(&t.id) && (!visual || self.visual_lane(&t.id)))
                        .map(|t| t.id.clone()));
                if let Some(track_id) = destination {
                    let (mut tracks, locked_tracks) = self.edit_scope(&track_id);
                    if action == "insert-overwrite" { tracks = vec![track_id.clone()]; }
                    self.apply(Command::InsertMedia { media_id: id.to_owned(), track_id, tracks, locked_tracks,
                        time: f64::from(self.playhead), overwrite: action == "insert-overwrite",
                        linked_audio: false });
                }
            }
            "replace-slot" | "replace-reset" | "replace-ripple" => {
                if let Some(clip_id) = self.sole_selection() {
                    if let Some(track_id) = self.clip(&clip_id).map(|c| c.track_id.clone()) {
                        let (tracks, locked_tracks) = self.edit_scope(&track_id);
                        self.apply(Command::ReplaceMediaInSlot { clip_id, media_id: id.to_owned(),
                            use_source_duration: action == "replace-ripple", keep_edits: action != "replace-reset",
                            tracks, locked_tracks, linked_audio: false });
                    }
                } else { self.notify("Select one timeline clip to replace", true); }
            }
            "add" => self.place_at_playhead(&format!("media:{row}")),
            "remove" => self.handle(crate::panes::Msg::Media(
                crate::panes::media_bin::MediaMsg::Remove(row),
            )),
            "range-auto" => {
                self.apply(range(None));
            }
            "range-limited" => {
                self.apply(range(Some(model::ColorRange::Limited)));
            }
            "range-full" => {
                self.apply(range(Some(model::ColorRange::Full)));
            }
            _ => {}
        }
    }

    pub fn menu_height(rows: &[MenuItemData]) -> f32 {
        let metrics = |kind: MenuRow| match kind {
            MenuRow::Action => 26.0,
            MenuRow::Label => 24.0,
            MenuRow::Separator => 9.0,
        };
        rows.iter().map(|row| metrics(row.kind)).sum::<f32>() + 12.0
    }

    fn menu_bar(&self) -> Vec<MenuItemData> {
        let row =
            |id: &str, label: String, glyph: Glyph, shortcut: &str, enabled: bool| MenuItemData {
                id: id.into(),
                label: label.into(),
                kind: MenuRow::Action,
                glyph,
                shortcut: shortcut.into(),
                enabled,
                danger: false,
                checkable: false,
                checked: false,
            };
        let rule = || MenuItemData {
            kind: MenuRow::Separator,
            ..Default::default()
        };
        let check = |id: &str, label: &str, on: bool| MenuItemData {
            id: id.into(),
            label: label.into(),
            kind: MenuRow::Action,
            glyph: Glyph::None,
            shortcut: "".into(),
            enabled: true,
            danger: false,
            checkable: true,
            checked: on,
        };
        let selected = self.selection.len();
        let playhead = f64::from(self.playhead);
        let straddled = self.timeline().clips.iter().any(|clip| {
            clip.start + f64::from(MIN_DURATION) < playhead
                && playhead < clip.start + clip.duration - f64::from(MIN_DURATION)
        });
        let (can_undo, can_redo) = self.session.as_ref().map_or((false, false), |session| {
            (session.can_undo(), session.can_redo())
        });
        let has_selection_media = !self.media.selected.is_empty();

        match self.open_menu {
            0 => vec![
                row(
                    "add-selected",
                    t("studio.addSelectedToTimeline"),
                    Glyph::Plus,
                    "",
                    has_selection_media,
                ),
                row(
                    "open",
                    t("studio.openProject"),
                    Glyph::Import,
                    &platform::keys(&["Control", "O"]),
                    true,
                ),
                row(
                    "import",
                    t("studio.importMedia"),
                    Glyph::Import,
                    &keymap::label(&self.prefs, "import"),
                    true,
                ),
                row(
                    "save",
                    t("studio.save"),
                    Glyph::Import,
                    &keymap::label(&self.prefs, "save"),
                    true,
                ),
                row(
                    "export",
                    t("studio.export"),
                    Glyph::Export,
                    &keymap::label(&self.prefs, "export"),
                    !self.timeline().clips.is_empty(),
                ),
                #[cfg(windows)]
                row(
                    "prepare-zip-only",
                    "Prepare ZIP Only (Offline)...".to_string(),
                    Glyph::Export,
                    &keymap::label(&self.prefs, "prepare-zip-only"),
                    self.session.is_some(),
                ),
                row(
                    "template",
                    t("studio.saveAsTemplate"),
                    Glyph::Slot,
                    "",
                    true,
                ),
                row("speech", t("studio.textToSpeech"), Glyph::Volume, "", true),
                row(
                    "clear-cache",
                    t("studio.clearProjectCache"),
                    Glyph::None,
                    "",
                    true,
                ),
                rule(),
                // The last row is each platform's own word for leaving:
                // Close Window on a Mac, where ⌘W is it; Exit on Windows,
                // where Ctrl+Shift+Q and Alt+F4 quit; Quit on Linux, with Ctrl+Q. Off the Mac
                // Ctrl+W closes the document instead, which is the project.
                row(
                    "close-project",
                    t("studio.closeProject"),
                    Glyph::Import,
                    &if platform::MACOS {
                        String::new()
                    } else {
                        platform::keys(&["Control", "W"])
                    },
                    true,
                ),
                MenuItemData {
                    id: "close-window".into(),
                    label: if platform::MACOS {
                        t("studio.closeWindow")
                    } else if cfg!(windows) {
                        t("studio.exit")
                    } else {
                        t("studio.quit")
                    }
                    .into(),
                    kind: MenuRow::Action,
                    glyph: Glyph::Close,
                    shortcut: if platform::MACOS {
                        platform::keys(&["Control", "W"])
                    } else if cfg!(windows) {
                        platform::keys(&["Control", "Shift", "Q"])
                    } else {
                        platform::keys(&["Control", "Q"])
                    }
                    .into(),
                    enabled: true,
                    danger: true,
                    checkable: false,
                    checked: false,
                },
            ],
            1 => vec![
                row(
                    "undo",
                    t("studio.undo"),
                    Glyph::Undo,
                    &keymap::label(&self.prefs, "undo"),
                    can_undo,
                ),
                row(
                    "redo",
                    t("studio.redo"),
                    Glyph::Redo,
                    &keymap::label(&self.prefs, "redo"),
                    can_redo,
                ),
                rule(),
                row(
                    "split",
                    t("studio.splitAtPlayhead"),
                    Glyph::Razor,
                    &keymap::label(&self.prefs, "split"),
                    straddled,
                ),
                MenuItemData {
                    id: "delete".into(),
                    label: if selected > 1 {
                        tf("studio.deleteClips", &[&selected])
                    } else {
                        t("studio.deleteClip")
                    }
                    .into(),
                    kind: MenuRow::Action,
                    glyph: Glyph::Trash,
                    shortcut: keymap::label(&self.prefs, "delete").into(),
                    enabled: selected > 0,
                    danger: true,
                    checkable: false,
                    checked: false,
                },
                rule(),
                MenuItemData {
                    id: "snap".into(),
                    label: t("common.snapToEdges").into(),
                    kind: MenuRow::Action,
                    glyph: Glyph::None,
                    shortcut: keymap::label(&self.prefs, "snap").into(),
                    enabled: true,
                    danger: false,
                    checkable: true,
                    checked: self.lanes.snap,
                },
                MenuItemData {
                    id: "magnetic".into(),
                    label: t("common.magneticTimeline").into(),
                    kind: MenuRow::Action,
                    glyph: Glyph::None,
                    shortcut: "".into(),
                    enabled: true,
                    danger: false,
                    checkable: true,
                    checked: self.magnetic(),
                },
            ],
            2 => vec![
                row(
                    "zoom-in",
                    t("common.zoomIn"),
                    Glyph::Plus,
                    &keymap::label(&self.prefs, "zoom-in"),
                    true,
                ),
                row(
                    "zoom-out",
                    t("common.zoomOut"),
                    Glyph::Minus,
                    &keymap::label(&self.prefs, "zoom-out"),
                    true,
                ),
                rule(),
                check("sort-added", "Sort by: Added", self.media.sort == 0),
                check("sort-name", "Sort by: Name", self.media.sort == 1),
                check("sort-kind", "Sort by: Type", self.media.sort == 2),
                rule(),
                row(
                    "start",
                    t("common.goToStart"),
                    Glyph::SkipBack,
                    &keymap::label(&self.prefs, "start"),
                    true,
                ),
                row(
                    "end",
                    t("common.goToEnd"),
                    Glyph::SkipForward,
                    &keymap::label(&self.prefs, "end"),
                    true,
                ),
            ],
            _ => Vec::new(),
        }
    }

    /// The clip's track flags, as one command per flag that changed, plus
    /// the lock, which is the window's.
    pub fn track_flags(&mut self, row: i32, visible: bool, muted: bool, locked: bool) {
        let Some(track) = self.row_track(row).cloned() else {
            return;
        };
        let mut commands = Vec::new();
        if track.visible != visible {
            commands.push(Command::SetTrackFlag {
                track_id: track.id.clone(),
                flag: TrackFlag::Visible,
                value: visible,
            });
        }
        if track.muted != muted {
            commands.push(Command::SetTrackFlag {
                track_id: track.id.clone(),
                flag: TrackFlag::Muted,
                value: muted,
            });
        }
        let view = self.lanes.lane_view.entry(track.id.clone()).or_default();
        view.locked = locked;
        if locked {
            let doomed: Vec<String> = self
                .timeline()
                .clips
                .iter()
                .filter(|clip| clip.track_id == track.id)
                .map(|clip| clip.id.clone())
                .collect();
            self.selection.retain(|held| !doomed.contains(held));
        }
        match commands.len() {
            0 => {}
            1 => {
                self.apply(commands.remove(0));
            }
            _ => {
                self.apply(Command::Batch { commands });
            }
        }
    }

    pub fn set_lane_size(&mut self, row: i32, size: TrackSize) {
        if let Some(id) = self.row_track(row).map(|track| track.id.clone()) {
            self.lanes.lane_view.entry(id).or_default().size = size;
        }
    }

    /// A quarter turn clockwise on every selected picture, at the playhead:
    /// a keyed rotation gets a key there and a constant one turns whole, as
    /// the stage's own rotate grip writes it. One undo step for the lot.
    pub fn rotate_selected(&mut self) {
        self.flush_commit();
        let playhead = self.playhead;
        let ids: Vec<String> = self
            .selection
            .iter()
            .filter(|id| {
                self.clip(id).is_some_and(|clip| {
                    clip.kind != model::ClipKind::Audio && !self.locked(&clip.track_id)
                })
            })
            .cloned()
            .collect();
        let mut commands = Vec::new();
        for id in ids {
            let Some(before) = self.clip(&id).cloned() else {
                continue;
            };
            let mut after = before.clone();
            let at = place_in(&after, playhead);
            // Kept in the inspector's range, wrapping rather than stopping,
            // as the grip does.
            let next = (shown(&after, model::KeyProperty::Rotation, at) + 90.0 + 180.0)
                .rem_euclid(360.0)
                - 180.0;
            write_keyable(&mut after, model::KeyProperty::Rotation, next, at);
            if after.rotation != before.rotation {
                commands.push(Command::SetClipTransform {
                    clip_id: id.clone(),
                    scale: Some(after.scale),
                    offset_x: Some(after.offset_x),
                    offset_y: Some(after.offset_y),
                    rotation: Some(after.rotation),
                    stretch_x: Some(after.stretch_x),
                    stretch_y: Some(after.stretch_y),
                });
            }
            commands.extend(key_commands(&id, &before, &after));
        }
        match commands.len() {
            0 => {}
            1 => {
                self.apply(commands.remove(0));
            }
            _ => {
                self.apply(Command::Batch { commands });
            }
        }
    }

    pub fn toggle_flip_h(&mut self) {
        if self.selection.is_empty() {
            return;
        }
        let commands: Vec<Command> = self
            .selection
            .iter()
            .filter_map(|id| {
                self.clip(id).map(|clip| Command::UpdateClip {
                    clip_id: id.clone(),
                    patch: ClipPatch {
                        flip_h: Some(!clip.flip_h),
                        ..Default::default()
                    },
                })
            })
            .collect();
        if !commands.is_empty() {
            self.apply(Command::Batch { commands });
        }
    }

    pub fn toggle_lock(&mut self, track_id: &str) {
        let view = self.lanes.lane_view.entry(track_id.to_owned()).or_default();
        view.locked = !view.locked;
        if view.locked {
            let doomed: Vec<String> = self
                .timeline()
                .clips
                .iter()
                .filter(|clip| clip.track_id == track_id)
                .map(|clip| clip.id.clone())
                .collect();
            self.selection.retain(|held| !doomed.contains(held));
        }
    }

    /// Changes the active timeline's output size from the monitor's picker.
    /// An edit like any other - undoable, and this timeline's alone.
    pub fn set_output(&mut self, index: usize) {
        let (width, height) = OUTPUTS[index.min(OUTPUTS.len() - 1)];
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let video = model::VideoSettings {
            width: width as u32,
            height: height as u32,
            ..session.video()
        };
        let timeline_id = self.project().active_timeline_id.clone();
        self.apply(Command::SetTimelineVideo { timeline_id, video });
        self.request_preview();
    }

    // ── the keyboard, and the menu's verbs ──

    /// A chord from the window's key table; see `Editor.shortcut`. The view
    /// chords - zoom, the playhead's ends, the sheets - go through the app
    /// menu's own handler in lib.rs, so a key and the row that advertises
    /// it are one thing.
    pub fn shortcut(&mut self, action: &str) {
        log::info!("shortcut: {action}");
        match action {
            "insert-media" => {
                if let Some(id)=self.project().media.iter().find(|m|self.media.selected.contains(&m.id)).map(|m|m.id.clone()) {self.media_action(&id,"insert-ripple");}
                else {self.notify("Select a media-library item to insert",true);}
            }
            "replace-media"=>if let Some(id)=self.sole_selection(){self.replace_media_file(id);},
            "close-gap"=>if let Some(id)=self.sole_selection(){self.clip_action(&id,action);},
            "close-gaps"=>self.close_all_track_gaps(false),
            "close-all-gaps"=>self.close_all_track_gaps(true),
            "spacer"=>{self.clip_cancelled();self.spacer_mode=!self.spacer_mode;if self.spacer_mode{self.drag_ripple=false;self.drag_duplicate=false;self.lanes.tool=TimelineTool::Select;}},
            "group-clips"=>self.change_clip_group(true),
            "ungroup-clips"=>self.change_clip_group(false),
            "magnetic"=>{self.handle(crate::panes::Msg::Timeline(crate::panes::timeline::TimelineMsg::MagneticToggled));}

            // The selected clips when there are any, as the tray's button
            // and the menu split: the chord cut every track under the
            // playhead whatever was selected, titles and music with it.
            "split" => {
                let at = self.playhead;
                self.split_at(at, true);
            }
            "split-selected" => {
                let at = self.playhead;
                self.split_at(at, true);
            }
            // B: the razor, on and off.
            "split-tool" => {
                self.lanes.tool = if self.lanes.tool == TimelineTool::Split {
                    TimelineTool::Select
                } else {
                    TimelineTool::Split
                };
            }
            // Q / W, as in CapCut: the clip loses what is left, or right,
            // of the playhead.
            "delete-left" => self.delete_to_playhead(PlayheadSide::Left),
            "delete-right" => self.delete_to_playhead(PlayheadSide::Right),
            "select-all" => self.select_all(),
            // The phone's way out of the clip tools: nothing selected, the
            // way a press on an empty lane leaves it.
            "deselect" => {
                self.flush_commit();
                self.selection.clear();
                self.transition_selected = None;
            }
            // ⇧⌫, from the key table; plain ⌫ comes in as its own callback.
            "ripple-delete" => self.ripple_delete_selected(),
            // Copy takes the whole selection; see `copy_clips`.
            "copy" => self.copy_clips(None),
            "duplicate" => {
                if !self.selection.is_empty() { self.duplicate_selected(); }
            }
            "mute" => {
                if let Some(id) = self.sole_selection() {
                    self.clip_action(&id, action);
                }
            }
            // The tray's picture verbs. Mirror is the flip the H key does,
            // without the setting that gates the key: a button on the tray
            // is not a key someone might press by accident.
            "mirror" => self.toggle_flip_h(),
            "rotate" => self.rotate_selected(),
            "reverse" => {
                if let Some(id) = self.sole_selection() {
                    self.reverse_clip(&id);
                }
            }
            "freeze" => {
                self.menu_target = None;
                self.freeze_at_playhead();
            }
            // After the selected clip, on its lane, as the menu does; with
            // nothing selected, at the playhead on the rows copied from.
            "paste" => {
                let after = self.sole_selection();
                self.paste_clips(after.as_deref());
            }
            _ => {}
        }
    }

    /// One of the clip menu's verbs on clip `id`. The menu's rows and the
    /// keyboard's chords both land here, so a shortcut and the row that
    /// advertises it cannot disagree.
    /// Takes a video clip's sound off onto a lane of its own, and selects
    /// what came off: the lane it lands on may be a new one, out of view,
    /// and a detach that changed nothing anyone could see read as one that
    /// did nothing. One that cannot happen says why instead of nothing.
    /// https://github.com/jub0t/Concat/issues/310
    fn detach_audio(&mut self, clip: &Clip) {
        let has_audio = self
            .project()
            .media_by_id(&clip.media_id)
            .is_some_and(|media| media.has_audio);
        let detached = self
            .timeline()
            .clips
            .iter()
            .any(|other| other.detached_from.as_deref() == Some(clip.id.as_str()));
        let detach = Command::DetachAudio {
            clip_id: clip.id.clone(),
        };
        let command = match detach_plan(clip, has_audio, detached) {
            DetachPlan::NoSound => {
                self.notify(&t("studio.detachNoSound"), false);
                return;
            }
            DetachPlan::Already => {
                self.notify(&t("studio.detachAlready"), false);
                return;
            }
            DetachPlan::Detach => detach,
            // Its sound was taken off once and that clip deleted, which
            // left the picture silent with nothing to reattach. Unmuted
            // and taken off again, as one step: the sound comes back as a
            // clip, which is what was asked for.
            DetachPlan::Again => Command::Batch {
                commands: vec![
                    Command::UpdateClip {
                        clip_id: clip.id.clone(),
                        patch: ClipPatch {
                            muted: Some(false),
                            ..Default::default()
                        },
                    },
                    detach,
                ],
            },
        };
        let token = self.toast.token;
        let previous: HashSet<String> = self.timeline().clips.iter().map(|other| other.id.clone()).collect();
        self.apply(command);
        let sounds: Vec<String> = self
            .timeline()
            .clips
            .iter()
            .filter(|other| !previous.contains(&other.id) && (
                other.detached_from.as_deref() == Some(clip.id.as_str())
                || other.extra.get("detachedAudioSource").and_then(serde_json::Value::as_str) == Some(clip.id.as_str())
            ))
            .map(|other| other.id.clone())
            .collect();
        if sounds.is_empty() {
            // A failure has said so already.
            if self.toast.token == token {
                self.notify(&t("studio.detachNoSound"), false);
            }
            return;
        }
        self.transition_selected = None;
        self.selection = sounds;
    }

    pub fn clip_action(&mut self, id: &str, action: &str) {
        log::info!("clip menu: {action} on {id}");
        let Some(clip) = self.clip(id).cloned() else {
            return;
        };
        if action=="enter-compound"{self.open_compound_scope(id);return;}
        if action=="exit-compound"{self.exit_compound_scope();return;}
        if action=="reset-compound-style"{
            self.flush_commit();
            let Some(group_id)=self.scoped_collapsed(&clip).map(str::to_owned)else{return;};
            let locked_tracks=self.timeline().tracks.iter().filter(|t|!t.visible||self.locked(&t.id)).map(|t|t.id.clone()).collect();
            self.apply(Command::SetCompoundStyle{group_id,style:Some(Default::default()),locked_tracks});return;
        }
        if self.scoped_collapsed(&clip).is_some()
            && !matches!(action,"expand-group"|"collapse-parent-group"|"copy"|"duplicate"|"delete"|"ripple-delete"|"split"){
            self.notify("Open the compound clip before editing its contents",true);return;
        }
        match action {
            "create-compound" => {
                self.clip_cancelled();
                let ids = self.scoped_group_selection(&self.selection);
                let locked_tracks = self.timeline().tracks.iter()
                    .filter(|t| !t.visible || self.locked(&t.id)).map(|t| t.id.clone()).collect();
                match self.apply_result(Command::SetClipGroupCollapsed {
                    clip_ids: ids.clone(), locked_tracks, collapsed: true,
                }) {
                    Ok(_) => self.selection = ids,
                    Err(error) => self.notify(&error, true),
                }
            }
            "collapse-group"|"expand-group"|"collapse-parent-group"=>{
                self.selection=vec![id.to_owned()];self.set_compound_collapsed(action!="expand-group");
            }
            "copy" => self.copy_clips(Some(id)),
            "duplicate" => self.duplicate_selected(),
            // Pasted after the clip that was right-clicked, on its lane.
            "paste" => self.paste_clips(Some(id)),
            "split" => {
                let at = self.playhead;
                self.flush_commit();
                self.selection = vec![id.to_owned()];
                self.split_at(at, true);
            }
            "freeze" => self.freeze_at_playhead(),
            // The clip right-clicked, or the selection when it is one of
            // it, as Delete takes it.
            "delete-left" | "delete-right" => {
                let ids =
                    if self.selection.len() > 1 && self.selection.iter().any(|held| held == id) {
                        self.selection.clone()
                    } else {
                        vec![id.to_owned()]
                    };
                let side = if action == "delete-left" {
                    PlayheadSide::Left
                } else {
                    PlayheadSide::Right
                };
                self.delete_clips_to_playhead(&ids, side);
            }
            "merge" => self.merge(),
            // On the clip that was right-clicked, which becomes the
            // selection, as Enhance's row makes it.
            "fit" | "fill" => {
                self.flush_commit();
                self.selection = vec![id.to_owned()];
                self.transition_selected = None;
                self.frame_selected(action == "fill");
            }
            // The menu opens the clip's Enhance in the inspector, where its
            // switch starts it and later turns it off and on again.
            "enhance" => {
                self.flush_commit();
                self.selection = vec![id.to_owned()];
                self.transition_selected = None;
                self.inspector_jump = (self.inspector_jump.0 + 1, "Video", "Enhance");
            }
            "export-audio" => self.export_clip_audio(id),
            "detach" => self.detach_audio(&clip),
            "reattach" => {
                self.apply(Command::ReattachAudio {
                    clip_id: id.to_owned(),
                });
            }
            "mute" => {
                let volume = if clip.volume <= 0.0 { 1.0 } else { 0.0 };
                self.apply(Command::UpdateClip {
                    clip_id: id.to_owned(),
                    patch: ClipPatch {
                        volume: Some(volume),
                        ..Default::default()
                    },
                });
            }
            "replace-file" => self.replace_media_file(id.to_owned()),
            "close-gap" | "close-gaps" => {
                let (_, locked_tracks) = self.edit_scope(&clip.track_id);
                self.apply(Command::CloseTrackGaps { track_id: clip.track_id.clone(), locked_tracks,
                    at: if action == "close-gap" { Some(f64::from(self.playhead)) } else { None } });
            }
            "lock" => self.toggle_lock(&clip.track_id),
            // A clip that is part of the selection takes the selection with
            // it: Delete on one of five selected clips means the five.
            "delete" | "ripple-delete" => {
                let ripple = action == "ripple-delete" || self.magnetic();
                if concat_project::drag_edit::group_of(&clip).is_some() || (self.selection.len() > 1 && self.selection.iter().any(|held| held == id)) {
                    if !self.selection.iter().any(|held|held==id){self.selection=vec![id.to_owned()];}
                    self.remove_selected(ripple);
                } else {
                    self.apply(Command::RemoveClips {
                        clip_ids: vec![id.to_owned()],
                        ripple,
                    });
                }
                self.menu_target = None;
            }
            _ => {}
        }
    }

    /// Every clip on an unlocked lane.
    pub fn select_all(&mut self) {
        self.flush_commit();
        self.selection = self
            .timeline()
            .clips
            .iter()
            .filter(|clip| self.scoped_clip(clip)&&!self.locked(&clip.track_id))
            .map(|clip| clip.id.clone())
            .collect();
    }

    /// Tab `from` dropped at `slot`, a position counted over the strip as
    /// it stands; the command counts with the tab already removed.
    pub fn move_timeline(&mut self, from: i32, slot: i32) {
        let Some(from) = usize::try_from(from).ok() else {
            return;
        };
        let Some(timeline) = self.project().timelines.get(from) else {
            return;
        };
        let id = timeline.id.clone();
        let slot = slot.max(0) as usize;
        let index = if from < slot { slot - 1 } else { slot };
        if index == from {
            return;
        }
        self.apply(Command::MoveTimeline {
            timeline_id: id,
            index,
        });
    }
}

/// How a detach goes, or why it cannot; see [`detach_plan`].
#[derive(Debug, PartialEq, Eq)]
enum DetachPlan {
    /// The sound comes off.
    Detach,
    /// The picture is still muted by a detach whose sound clip has since
    /// been deleted: it is unmuted, then its sound comes off.
    Again,
    /// Not a video, or its file has no sound.
    NoSound,
    /// Its sound is on the timeline already, detached.
    Already,
}

/// How a detach of `clip` goes, given whether its file has sound and
/// whether a sound detached from it is on the timeline. `DetachAudio`
/// itself changes nothing when it cannot happen, and says nothing; the
/// last two answers are what the window says instead.
fn detach_plan(clip: &Clip, has_audio: bool, detached: bool) -> DetachPlan {
    if clip.kind != model::ClipKind::Video || !has_audio {
        DetachPlan::NoSound
    } else if detached {
        DetachPlan::Already
    } else if clip.muted == Some(true) {
        DetachPlan::Again
    } else {
        DetachPlan::Detach
    }
}

/// Whether a move puts any clip somewhere other than where `before` has
/// it: another lane, or another start. A drag works in `f32` seconds, so a
/// start is compared as the drag holds it; one that only went through that
/// rounding has not moved.
fn moved_any<'a>(moves: &[ClipMove], before: impl Fn(&str) -> Option<&'a Clip>) -> bool {
    moves.iter().any(|wanted| {
        before(&wanted.clip_id).is_some_and(|clip| {
            clip.track_id != wanted.track_id || clip.start as f32 != wanted.start as f32
        })
    })
}

/// The clips a flattened edit makes audible, as playback takes them:
/// through the exporter's own cut into pieces, so a curve or a reverse
/// sounds in the window as it will in the file.
pub(crate) fn audio_specs(clips: &[concat_export::ExportClip]) -> Vec<ClipSpec> {
    clips
        .iter()
        .filter(|clip| {
            !clip.muted
                && (clip.kind == concat_export::ClipKind::Audio
                    || (clip.kind == concat_export::ClipKind::Video
                        && clip.has_audio.unwrap_or(true)))
        })
        // Through the exporter's own cut into pieces, so a curve or a
        // reverse sounds in the window as it will in the file.
        .flat_map(concat_export::audio_pieces)
        .map(|piece| ClipSpec {
            path: piece.path.to_string_lossy().into_owned(),
            audio_stream: piece.stream.map(|index| index as u32),
            start: piece.start,
            duration: piece.duration,
            source_start: piece.source_start,
            volume: piece.volume as f32,
            volume_curve: piece
                .volume_curve
                .keys()
                .iter()
                .map(|key| concat_host::playback::GainKey {
                    at: key.at,
                    gain: key.value,
                    ease: [key.ease.x1, key.ease.y1, key.ease.x2, key.ease.y2],
                })
                .collect(),
            fade_in: piece.fade_in,
            fade_out: piece.fade_out,
            speed: piece.speed,
            preserve_pitch: piece.preserve_pitch,
            chain: piece.filter_chain,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        Command, Footprint, Studio, adjust_key_names, chain_colours, chain_rows, custom_frame,
        custom_rate, fps_of, grading_rows, home_folder, key_commands, packed, place_in, shown,
        wheel_partners, write_keyable,
    };

    #[test]
    fn typography_colors_preserve_wording_and_accent_geometry() {
        let current=serde_json::json!({"content":"KEEP THESE WORDS","fontSize":0.05,"color":"#FFFFFF",
            "decoration":{"kind":2,"width":0.42,"height":0.007,"color":"#FF0000"},"backdrop":null});
        let preset=serde_json::json!({"content":"PRESET WORDS","fontSize":0.09,"color":"#FFFF00",
            "decoration":{"kind":1,"width":0.8,"height":0.03,"color":"#00FF00"},
            "backdrop":{"kind":1,"color":"#000000"}});
        let patch=Studio::typography_style_patch(&preset,&current,0);
        assert!(!patch.contains_key("content"));assert!(!patch.contains_key("fontSize"));
        assert!(!patch.contains_key("backdrop"));
        assert_eq!(patch["decoration"]["width"],0.42);
        assert_eq!(patch["decoration"]["kind"],2);
        assert_eq!(patch["decoration"]["color"],"#00FF00");
    }

    #[test]
    fn typography_full_style_clears_absent_accents_without_copying_content() {
        let current=serde_json::json!({"content":"ORIGINAL","decoration":{"kind":2},"backdrop":{"kind":1}});
        let preset=serde_json::json!({"content":"REPLACEMENT","fontFamily":"Inter","fontWeight":700});
        let patch=Studio::typography_style_patch(&preset,&current,2);
        assert!(!patch.contains_key("content"));
        assert!(patch["decoration"].is_null());assert!(patch["backdrop"].is_null());
        let font=Studio::typography_style_patch(&preset,&current,1);
        assert!(!font.contains_key("decoration"));assert!(!font.contains_key("backdrop"));
    }

    #[test]
    fn particle_browser_shows_only_relevant_controls() {
        let common = ["density", "size", "speed", "opacity", "scope", "blend_mode"];
        let cases: [(&str, &[&str]); 12] = [
            ("stars", &["twinkle"]),
            ("gold-sparkles", &["glow"]),
            ("embers", &["glow"]),
            ("fireflies", &["glow"]),
            ("bokeh", &[]),
            ("dust-motes", &[]),
            ("snow", &[]),
            ("rain", &["direction"]),
            ("ash", &[]),
            ("light-leaks", &["glow"]),
            ("shooting-stars", &["direction"]),
            ("confetti", &[]),
        ];
        for (slug, extras) in cases {
            let id = format!("concat.particles-{slug}");
            for key in common {
                assert!(super::particle_browser_param_visible(&id, key), "{id}: {key}");
            }
            for key in ["glow", "direction", "twinkle"] {
                assert_eq!(super::particle_browser_param_visible(&id, key), extras.contains(&key), "{id}: {key}");
            }
            for key in ["seed", "size_variance", "lifetime", "fade", "red", "green", "blue", "points", "start", "end"] {
                assert!(!super::particle_browser_param_visible(&id, key), "{id}: {key}");
            }
        }
    }

    /// A pasted group keeps its shape from `base` on, its rows shifted
    /// and held inside the lanes it lands in, a locked row passed over
    /// for the nearest open one; with no lane at all nothing lands.
    #[test]
    fn a_paste_keeps_the_groups_shape_and_lands_on_rows_that_exist() {
        use concat_project::model::{Clip, ClipKind};
        let held = |row: usize, start: f64| super::Held {
            row,
            clip: Clip::blank("c", "t", ClipKind::Video, "c", start, 1.0),
        };
        let group = [held(1, 4.0), held(2, 5.5), held(0, 9.0)];
        let none = |_: usize| false;
        // At the playhead on the rows copied from.
        let plan = super::paste_plan(&group, 10.0, 0, 4, &none);
        assert_eq!(
            plan,
            vec![Some((1, 10.0)), Some((2, 11.5)), Some((0, 15.0))]
        );
        // After an anchor on row 3: the earliest lands there, the rest
        // keep their distance in rows, held inside the four lanes.
        let plan = super::paste_plan(&group, 20.0, 2, 4, &none);
        assert_eq!(
            plan,
            vec![Some((3, 20.0)), Some((3, 21.5)), Some((2, 25.0))]
        );
        // Another timeline with two lanes: rows past the end fold back.
        let plan = super::paste_plan(&group, 0.0, 0, 2, &none);
        assert_eq!(plan, vec![Some((1, 0.0)), Some((1, 1.5)), Some((0, 5.0))]);
        // A locked row is passed over for the nearest open one.
        let plan = super::paste_plan(&group, 0.0, 0, 4, &|row| row == 1);
        assert_eq!(plan, vec![Some((0, 0.0)), Some((2, 1.5)), Some((0, 5.0))]);
        // No lanes, nothing lands; every lane locked, nothing lands.
        assert!(
            super::paste_plan(&group, 0.0, 0, 0, &none)
                .iter()
                .all(Option::is_none)
        );
        assert!(
            super::paste_plan(&group, 0.0, 0, 2, &|_| true)
                .iter()
                .all(Option::is_none)
        );
    }

    /// A copy of a split clip's tail, laid right after it, shows the
    /// tail's frames at the tail's speed - not the file's opening frames,
    /// which it showed when the whole file was laid over the halves (#335).
    #[test]
    fn a_copy_of_a_split_tail_shows_the_tails_frames() {
        use concat_project::Editor;
        use concat_project::commands::NewMedia;
        use concat_project::model::MediaKind;
        for speed in [1.0, 2.0] {
            let mut editor = Editor::new();
            let item = NewMedia {
                path: "/a.mp4".to_owned(),
                name: "a.mp4".to_owned(),
                duration: Some(10.0),
                kind: MediaKind::Video,
                width: Some(1920),
                height: Some(1080),
                frame_rate: Some(30.0),
                frame_rate_fraction: Some("30/1".to_owned()),
                video_codec: Some("h264".to_owned()),
                audio_codec: None,
                has_audio: false,
                audio_tracks: Vec::new(),
                origin: None,
                color_space: Default::default(),
            };
            let apply =
                |editor: &mut Editor, command| editor.apply(command).expect("applies").created_id;
            let media_id = apply(&mut editor, Command::AddMedia { item }).expect("media");
            let track_id = editor.project().active().tracks[0].id.clone();
            let add = |start| Command::AddClip {
                media_id: media_id.clone(),
                track_id: track_id.clone(),
                start,
                ripple: false,
            };
            let whole = apply(&mut editor, add(0.0)).expect("clip");
            apply(
                &mut editor,
                Command::SetClipSpeed {
                    clip_id: whole.clone(),
                    speed,
                },
            );
            apply(
                &mut editor,
                Command::SplitClips {
                    clip_ids: vec![whole],
                    time: 2.0,
                },
            );
            let tail = editor.project().active().clips[1].clone();
            let end = tail.start + tail.duration;

            let placed = apply(&mut editor, add(end)).expect("copy");
            let placed = editor
                .project()
                .active()
                .clip(&placed)
                .expect("placed")
                .clone();
            let commands = super::copy_commands(&tail, &placed, &track_id, end);
            apply(&mut editor, Command::Batch { commands });

            let copy = editor.project().active().clip(&placed.id).expect("copy");
            assert_eq!(
                (copy.start, copy.duration, copy.source_start, copy.speed),
                (end, tail.duration, tail.source_start, speed),
                "at speed {speed}"
            );
        }
    }

    /// A detach that cannot happen has a reason to give, and a picture
    /// left muted by a deleted sound clip detaches again.
    #[test]
    fn a_detach_says_why_it_cannot_happen() {
        use super::{DetachPlan, detach_plan};
        use concat_project::model::{Clip, ClipKind};
        let video = Clip::blank("v", "t", ClipKind::Video, "v", 0.0, 2.0);
        assert_eq!(detach_plan(&video, true, false), DetachPlan::Detach);
        assert_eq!(detach_plan(&video, false, false), DetachPlan::NoSound);
        assert_eq!(detach_plan(&video, true, true), DetachPlan::Already);
        let silenced = Clip {
            muted: Some(true),
            ..video.clone()
        };
        assert_eq!(detach_plan(&silenced, true, false), DetachPlan::Again);
        assert_eq!(detach_plan(&silenced, true, true), DetachPlan::Already);
        let sound = Clip::blank("a", "t", ClipKind::Audio, "a", 0.0, 2.0);
        assert_eq!(detach_plan(&sound, true, false), DetachPlan::NoSound);
    }

    /// A click on a clip is a move to where it already is, and is no edit;
    /// a start that only went through the drag's `f32` is no move either.
    #[test]
    fn a_click_moves_nothing() {
        use concat_project::commands::ClipMove;
        use concat_project::model::{Clip, ClipKind};
        let clip = Clip::blank("c", "t", ClipKind::Video, "c", 1.1, 2.0);
        let before = |id: &str| (id == "c").then_some(&clip);
        let to = |start: f64, track: &str| {
            vec![ClipMove {
                clip_id: "c".into(),
                start,
                track_id: track.into(),
            }]
        };
        assert!(!super::moved_any(&to(1.1, "t"), before));
        assert!(!super::moved_any(&to(f64::from(1.1_f32), "t"), before));
        assert!(super::moved_any(&to(1.2, "t"), before));
        assert!(super::moved_any(&to(1.1, "u"), before));
        // A clip that has gone is not a move.
        let gone = vec![ClipMove {
            clip_id: "x".into(),
            start: 9.0,
            track_id: "t".into(),
        }];
        assert!(!super::moved_any(&gone, before));
    }

    /// A wheel is keyed as one knob: named by itself or by any of its own
    /// keys, it keys its puck and master; its master's key takes the puck's
    /// with it in the keyframes pane; any other knob keys alone.
    #[test]
    fn a_wheel_keys_as_one_knob() {
        let names = |key: &str| -> Vec<String> {
            adjust_key_names(key)
                .into_iter()
                .map(|(name, _)| name)
                .collect()
        };
        assert_eq!(names("lift"), ["lift.x", "lift.y", "lift.m"]);
        assert_eq!(names("gain.x"), ["gain.x", "gain.y", "gain.m"]);
        assert_eq!(names("exposure"), ["exposure"]);
        assert_eq!(wheel_partners("gamma.m"), ["gamma.x", "gamma.y"]);
        assert!(wheel_partners("gamma.x").is_empty());
        assert!(wheel_partners("exposure").is_empty());
    }

    /// The Adjust panel's wheels and curves come from its manifest: three
    /// wheels at rest and four straight curves on a clip that carries
    /// nothing, and a link's own values where it holds them.
    #[test]
    fn the_adjust_panel_draws_its_wheels_and_curves() {
        use concat_project::model::AppliedFilter;
        let package = concat_effects::Catalogue::builtin()
            .get("concat.adjust")
            .expect("a built-in");
        let (wheels, curves) = grading_rows(package, None, -1, Some(None));
        assert_eq!(
            wheels.iter().map(|w| w.key.as_str()).collect::<Vec<_>>(),
            ["lift", "gamma", "gain"]
        );
        assert!(
            wheels
                .iter()
                .all(|w| w.x == 0.0 && w.y == 0.0 && w.master == 0.0 && w.keyable)
        );
        assert_eq!(
            curves
                .iter()
                .map(|(c, _)| c.key.as_str())
                .collect::<Vec<_>>(),
            ["luma", "red", "green", "blue"]
        );
        assert!(curves.iter().all(|(_, points)| points.is_empty()));
        let mut link = AppliedFilter::new("concat.adjust");
        link.params.insert("gain.x".to_owned(), 0.25);
        link.params.insert("gain.m".to_owned(), -0.5);
        crate::grading::set_curve_point(&mut link.params, "red", -1, 0.5, 0.6);
        let (wheels, curves) = grading_rows(package, Some(&link), -1, None);
        assert_eq!((wheels[2].x, wheels[2].master), (0.25, -0.5));
        assert!(!wheels[2].keyable, "a stack's wheels take no keys");
        assert_eq!(curves[1].1.len(), 3, "the ends and the point put down");
    }

    /// A colour knob is a swatch in the stack, not a slider: broadcast
    /// green at the chroma key's default, and a colour picked is packed into
    /// the knob's number as the shader unpacks it, and read back the same.
    #[test]
    fn a_colour_knob_is_a_swatch() {
        use concat_project::model::AppliedFilter;
        let mut link = AppliedFilter::new("concat.chroma-key");
        let (_, knobs) = chain_rows(std::slice::from_ref(&link));
        assert!(knobs.iter().all(|knob| knob.key != "color"), "no slider");
        assert!(knobs.iter().any(|knob| knob.key == "similarity"));
        let colours = chain_colours(std::slice::from_ref(&link));
        assert_eq!(colours.len(), 1);
        assert_eq!(colours[0].key, "color");
        assert_eq!(
            colours[0].value,
            slint::Color::from_argb_u8(255, 0x00, 0xb1, 0x40)
        );
        let blue = slint::Color::from_argb_u8(255, 0x00, 0x47, 0xbb);
        link.params.insert("color".to_owned(), packed(blue));
        assert_eq!(link.params["color"], f64::from(0x0047_bbffu32));
        assert_eq!(chain_colours(&[link])[0].value, blue);
    }

    /// A typed frame is even on both sides and inside the limits.
    #[test]
    fn a_typed_frame_is_even_and_bounded() {
        assert_eq!(custom_frame(1920.0, 1080.0), (1920, 1080));
        assert_eq!(custom_frame(1081.0, 1079.0), (1082, 1080));
        assert_eq!(custom_frame(3.0, 99999.0), (16, 8192));
        assert_eq!(custom_frame(f32::NAN, -5.0), (16, 16));
    }

    /// A typed rate is the exact fraction: the NTSC ones as cameras record
    /// them, the rest to a thousandth in lowest terms, within the limits.
    #[test]
    fn a_typed_rate_is_an_exact_fraction() {
        assert_eq!(custom_rate(29.97), (30000, 1001));
        assert_eq!(custom_rate(23.976), (24000, 1001));
        assert_eq!(custom_rate(59.94), (60000, 1001));
        assert_eq!(custom_rate(30.0), (30, 1));
        assert_eq!(custom_rate(12.5), (25, 2));
        assert_eq!(custom_rate(0.2), (1, 1));
        assert_eq!(custom_rate(1000.0), (240, 1));
        assert!((fps_of(30000, 1001) - 29.97).abs() < 0.001);
    }

    const FRAME: (u32, u32) = (1920, 1080);

    /// A suggested folder sits under the home directory, with the
    /// platform's separators throughout, and is never empty on a machine
    /// that has a home: the launch sheet's Location starts from it.
    #[test]
    fn home_folder_is_under_home_with_native_separators() {
        let home = std::env::home_dir().expect("a home directory");
        let folder = std::path::PathBuf::from(home_folder("Desktop/Concat"));
        assert_eq!(folder, home.join("Desktop").join("Concat"));
        #[cfg(windows)]
        assert!(!folder.to_string_lossy().contains('/'));
    }

    /// A quarter turn swaps the bounds' pixel extents, which in fractions
    /// of a 16:9 frame is not a swap of the numbers.
    #[test]
    fn half_bounds_follow_the_turn() {
        let flat = Footprint {
            cx: 0.5,
            cy: 0.5,
            w: 0.5,
            h: 0.5,
            rotation: 0.0,
        };
        let (hw, hh) = flat.half_bounds(FRAME);
        assert!((hw - 0.25).abs() < 1e-9 && (hh - 0.25).abs() < 1e-9);
        let turned = Footprint {
            rotation: 90.0,
            ..flat
        };
        let (hw, hh) = turned.half_bounds(FRAME);
        // 540px tall becomes 540px wide: 270px each side of 1920.
        assert!((hw - 270.0 / 1920.0).abs() < 1e-9);
        assert!((hh - 480.0 / 1080.0).abs() < 1e-9);
    }

    /// The nearest pair inside the pull wins, and nothing outside it pulls.
    #[test]
    fn snap_picks_the_nearest_target_inside_the_pull() {
        // Centre 0.5 sits just off the frame's centre; the left edge at
        // 0.2 is nearer to another picture's edge at 0.21.
        let features = [0.2, 0.5, 0.8];
        let hit = Studio::stage_snap(features, &[0.0, 0.505, 1.0, 0.21], 0.02).unwrap();
        assert!((hit.0 - 0.005).abs() < 1e-9 && (hit.1 - 0.505).abs() < 1e-9);
        assert!(Studio::stage_snap(features, &[0.3, 0.6], 0.02).is_none());
    }

    /// A fitted 16:9 picture at rest covers the frame exactly.
    #[test]
    fn footprint_contains_an_unturned_box() {
        let box_ = Footprint {
            cx: 0.5,
            cy: 0.5,
            w: 0.5,
            h: 0.5,
            rotation: 0.0,
        };
        assert!(box_.contains(0.5, 0.5, FRAME));
        assert!(box_.contains(0.26, 0.26, FRAME));
        assert!(!box_.contains(0.24, 0.5, FRAME));
        assert!(!box_.contains(0.5, 0.76, FRAME));
    }

    /// Turned a quarter, a wide box stands tall: a point that was inside
    /// along the width is outside, and one above the old top edge is inside.
    /// The test is in pixels, which is where the turn happens — a fraction
    /// across is not the same distance as a fraction down.
    #[test]
    fn footprint_turns_in_pixels() {
        let box_ = Footprint {
            cx: 0.5,
            cy: 0.5,
            w: 0.5,
            h: 0.2,
            rotation: 90.0,
        };
        // Half the width is 480px, half the height 108px. After the turn
        // the box reaches 480px up and down and 108px either side.
        assert!(box_.contains(0.5, 0.5 + 400.0 / 1080.0, FRAME));
        assert!(!box_.contains(0.5, 0.5 + 500.0 / 1080.0, FRAME));
        assert!(box_.contains(0.5 + 100.0 / 1920.0, 0.5, FRAME));
        assert!(!box_.contains(0.5 + 120.0 / 1920.0, 0.5, FRAME));
    }

    /// The turn is clockwise, as the compositor's is. The unturned top-right
    /// corner sits at (480, -270) from the centre; turned thirty degrees
    /// clockwise in y-down pixels it lands at about (551, +6) - it has swung
    /// *down* past the centre line. A point just inside that corner is in
    /// the box, and its mirror above the line is not; turned the other way
    /// both answers would flip.
    #[test]
    fn footprint_turns_clockwise() {
        let box_ = Footprint {
            cx: 0.5,
            cy: 0.5,
            w: 0.5,
            h: 0.5,
            rotation: 30.0,
        };
        let x = 0.5 + 540.0 / 1920.0;
        assert!(box_.contains(x, 0.5 + 6.0 / 1080.0, FRAME));
        assert!(!box_.contains(x, 0.5 - 6.0 / 1080.0, FRAME));
    }

    /// A knob over a property with no keys writes the constant; over one
    /// that rides, it writes the key at the playhead and leaves the
    /// constant alone. The echo's keys then become one command each.
    /// A batch's position and turn move by the knob's change and its scale
    /// by the knob's factor; the first clip, the knob's reference, lands on
    /// the knob's value, and a field that is not a placement is set outright.
    #[test]
    fn a_batch_keeps_its_shape_about_the_first_clip() {
        use super::{ClipField, batch_value, relative_property};
        // The first clip was at 0.1 and the knob now reads 0.3: everyone
        // moves right by 0.2.
        assert_eq!(batch_value(ClipField::OffsetX, 0.3, 0.1, 0.1), 0.3);
        assert!((batch_value(ClipField::OffsetX, 0.3, 0.1, -0.5) - -0.3).abs() < 1e-12);
        assert_eq!(batch_value(ClipField::Rotation, 90.0, 0.0, 45.0), 135.0);
        // Scale is a factor: the first doubled, so the second doubles.
        assert_eq!(batch_value(ClipField::Scale, 2.0, 1.0, 0.5), 1.0);
        // A size is a size for every title in the batch.
        assert_eq!(batch_value(ClipField::FontSize, 0.08, 0.05, 0.02), 0.08);
        assert_eq!(relative_property(ClipField::FontSize), None);
        // Volume is absolute: different starting gains land on the same level.
        assert_eq!(relative_property(ClipField::Volume), None);
        for current in [0.0, 0.25, 1.0, 2.0] {
            assert_eq!(batch_value(ClipField::Volume, 0.5, 1.0, current), 0.5);
        }
    }

    #[test]
    fn a_keyed_property_is_written_as_a_key_and_committed_as_commands() {
        use concat_project::model::{Clip, ClipKind, KeyEase, KeyProperty};
        let before = Clip::blank("c1", "t1", ClipKind::Video, "clip", 0.0, 10.0);
        let mut after = before.clone();
        write_keyable(&mut after, KeyProperty::Scale, 2.0, 0.5);
        assert_eq!(after.scale, 2.0, "no keys: the constant");
        assert!(key_commands("c1", &before, &after).is_empty());

        after.set_key(KeyProperty::Scale, 0.25, 1.0, KeyEase::LINEAR);
        write_keyable(&mut after, KeyProperty::Scale, 3.0, 0.75);
        assert_eq!(after.scale, 2.0, "keyed: the constant is left alone");
        assert_eq!(after.value_at(KeyProperty::Scale, 0.75), 3.0);
        assert_eq!(shown(&after, KeyProperty::Scale, 0.75), 3.0);
        let commands = key_commands("c1", &before, &after);
        assert_eq!(commands.len(), 2, "one per key: {commands:?}");
        assert!(commands.iter().all(|command| matches!(
            command,
            Command::SetClipKey {
                property: KeyProperty::Scale,
                ..
            }
        )));

        let mut gone = after.clone();
        gone.clear_key(KeyProperty::Scale, 0.25);
        let commands = key_commands("c1", &after, &gone);
        assert!(
            matches!(commands.as_slice(), [Command::ClearClipKey { at, .. }] if (*at - 0.25).abs() < 1e-9),
            "{commands:?}"
        );
        assert_eq!(place_in(&after, 2.5), 0.25);
        assert_eq!(place_in(&after, 12.0), 1.0, "held to the end");
    }

    /// A batch level lands on every clip as the inspector commits it - one
    /// batch of each clip's commands - and one undo takes all of it back:
    /// the plain clip's level and the keyed clip's whole ride, with no key
    /// left behind at the playhead.
    #[test]
    fn a_batch_level_is_one_undo_step_for_every_clip() {
        use concat_project::model::{KeyEase, KeyProperty, MediaKind};
        let mut editor = concat_project::Editor::new();
        let media_id = editor
            .apply(Command::AddMedia {
                item: concat_project::commands::NewMedia {
                    path: "/a.wav".to_owned(),
                    name: "a.wav".to_owned(),
                    duration: Some(10.0),
                    kind: MediaKind::Audio,
                    width: None,
                    height: None,
                    frame_rate: None,
                    frame_rate_fraction: None,
                    video_codec: None,
                    audio_codec: Some("pcm".to_owned()),
                    has_audio: true,
                    audio_tracks: Vec::new(),
                    origin: None,
                    color_space: Default::default(),
                },
            })
            .expect("adds")
            .created_id
            .expect("id");
        let track_id = editor.project().active().tracks[0].id.clone();
        let mut ids = Vec::new();
        for start in [0.0, 20.0] {
            let id = editor
                .apply(Command::AddClip {
                    media_id: media_id.clone(),
                    track_id: track_id.clone(),
                    start,
                    ripple: false,
                })
                .expect("adds")
                .created_id
                .expect("id");
            ids.push(id);
        }
        // The second rides: full, then faded out.
        for (at, value) in [(0.0, 1.0), (1.0, 0.0)] {
            editor
                .apply(Command::SetClipKey {
                    clip_id: ids[1].clone(),
                    property: KeyProperty::Volume,
                    at,
                    value,
                    ease: KeyEase::LINEAR,
                })
                .expect("keys");
        }
        editor.end_gesture();
        let document = editor.project().clone();

        let mut commands = Vec::new();
        for id in &ids {
            let before = document.active().clip(id).expect("clip");
            let mut after = before.clone();
            crate::batch_volume::set_level(&mut after, before, 0.5, 0.0);
            commands.extend(super::clip_commands(id, before, &after));
        }
        editor.apply(Command::Batch { commands }).expect("applies");
        let clip = |editor: &concat_project::Editor, id: &str| {
            editor.project().active().clip(id).expect("clip").clone()
        };
        assert_eq!(clip(&editor, &ids[0]).volume, 0.5);
        let keyed = clip(&editor, &ids[1]);
        let ride: Vec<f64> = keyed
            .keys_on(KeyProperty::Volume)
            .map(|key| key.value)
            .collect();
        assert_eq!(ride, vec![0.5, 0.0], "the ride moved, no key was added");

        assert!(editor.undo());
        for id in &ids {
            assert_eq!(
                clip(&editor, id),
                *document.active().clip(id).expect("clip"),
                "one undo puts {id} back"
            );
        }
    }
}

#[cfg(test)]
mod overlay_thumbnail_cache_tests {
    use super::*;

    #[test]
    fn thumbnail_cache_round_trips_and_regenerates_corrupt_entries() {
        let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let data=std::env::temp_dir().join(format!("scenebuilder-thumb-cache-{}-{stamp}",std::process::id()));
        let pixels=vec![255u8;2*2*4];
        Studio::write_overlay_thumbnail_cache(&data,"cache-test",&pixels,2,2).unwrap();
        assert_eq!(Studio::read_overlay_thumbnail_cache(&data,"cache-test"),Some((pixels.clone(),2,2)));
        let path=Studio::overlay_thumbnail_cache_path(&data,"cache-test");
        std::fs::write(&path,b"corrupt cache").unwrap();
        assert!(Studio::read_overlay_thumbnail_cache(&data,"cache-test").is_none());
        Studio::write_overlay_thumbnail_cache(&data,"cache-test",&pixels,2,2).unwrap();
        assert_eq!(Studio::read_overlay_thumbnail_cache(&data,"cache-test"),Some((pixels,2,2)));
        let _=std::fs::remove_dir_all(data);
    }
}


#[cfg(test)]
mod live_hyperframes_media_path_tests {
    use super::*;

    #[test]
    fn hidden_hyperframes_source_does_not_block_native_preview() {
        let project = concat_project::model::Project::new();
        let mut native = concat_export::ExportClip::blank(concat_export::ClipKind::Video, 0.0, 5.0, 0);
        native.path = "native.mp4".into();
        let mut hidden = concat_export::ExportClip::blank(concat_export::ClipKind::Layer, 0.0, 5.0, 1);
        hidden.path = "hyperframes://missing-workspace".into();
        hidden.hidden = true;
        let original = vec![native, hidden];
        let mut clips = original.clone();
        // No project folder or workspace needs to exist when the source is
        // hidden. The native footage and the hidden flag must survive intact.
        expand_hyperframes_timeline_clips(&project, Path::new("missing-project"), &mut clips)
            .expect("hidden HyperFrames must not prevent a native preview");
        assert_eq!(clips, original);
    }

    #[test]
    fn live_inspection_accepts_only_the_exact_job_owned_render() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir()
            .join(format!("scene-builder-hyperframes-live-{}-{stamp}", std::process::id()));
        let renders = root.join("HyperFrames").join("renders");
        std::fs::create_dir_all(&renders).unwrap();
        let job = "hf-job-123";
        let owned = renders.join(format!("scene-builder-{job}.mp4"));
        std::fs::write(&owned, b"verified render fixture").unwrap();

        let accepted = validate_live_hyperframes_render_file(
            root.to_str().unwrap(), owned.to_str().unwrap(), job,
        ).expect("session-owned render");
        assert_eq!(accepted, owned.canonicalize().unwrap());

        let wrong_job = validate_live_hyperframes_render_file(
            root.to_str().unwrap(), owned.to_str().unwrap(), "hf-other-job",
        );
        assert!(wrong_job.is_err(), "job IDs must bind to the exact filename");

        let outside = root.join("outside.mp4");
        std::fs::write(&outside, b"outside fixture").unwrap();
        assert!(validate_live_hyperframes_render_file(
            root.to_str().unwrap(), outside.to_str().unwrap(), job,
        ).is_err(), "renders outside HyperFrames/renders must be refused");

        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn live_inspection_refuses_symlinked_render_files() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir()
            .join(format!("scene-builder-hyperframes-symlink-{}-{stamp}", std::process::id()));
        let renders = root.join("HyperFrames").join("renders");
        std::fs::create_dir_all(&renders).unwrap();
        let job = "hf-job-456";
        let real = renders.join("real.mp4");
        let link = renders.join(format!("scene-builder-{job}.mp4"));
        std::fs::write(&real, b"render fixture").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(validate_live_hyperframes_render_file(
            root.to_str().unwrap(), link.to_str().unwrap(), job,
        ).is_err(), "symlinked render files must be refused");

        let _ = std::fs::remove_dir_all(root);
    }
}
