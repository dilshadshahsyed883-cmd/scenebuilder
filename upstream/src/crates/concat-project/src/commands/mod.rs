// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! Every edit operation, as data.
//!
//! A [`Command`] is what the window sends; [`apply`] is the one place its
//! meaning lives. The clamps and tolerances documented on each variant are
//! the contract the window's gesture echo mirrors and tests against.

use std::collections::HashSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::model::{
    AppliedFilter, AudioTrack, Background, Clip, ClipKind, ClipMask, ColorRange, ColorSpace, Crop,
    CustomFont, Cutout, CutoutMode, Enhanced, Framing, KeyEase, KeyProperty, MediaItem, MediaKind,
    MediaOrigin, MediaProvenance, Project, ShapeStyle, SpeedPoint, Stabilize, Stroke, TextStyle, Timeline, Track,
    Transition, VideoSettings,
};

pub(crate) mod audio;
pub use audio::owns_music_ducking;
mod clips;
pub(crate) fn reconcile_compound_retime(before:&Project,after:&mut Project){clips::reconcile_transition_links(before,after);}
mod editing;
pub use clips::{PlayheadSide, consolidation_clips, delete_to_playhead, why_not_merge};
mod media;
mod properties;
mod timelines;
mod tracks;

/// Fallback length for media whose container reports no duration.
const UNKNOWN_DURATION: f64 = 5.0;
/// How long a still lasts when first placed. Editorial default, not a fact.
const DEFAULT_IMAGE_DURATION: f64 = 5.0;
/// How long a title lasts when first placed.
const DEFAULT_TEXT_DURATION: f64 = 4.0;
/// How long a layer covers when first placed. Editorial default, not a fact.
const DEFAULT_LAYER_DURATION: f64 = 5.0;
/// Default hold for a freeze frame when the caller omits duration.
const DEFAULT_FREEZE_DURATION: f64 = 1.0;
pub(crate) use crate::model::ranges::{
    MAX_OFFSET, MAX_SCALE, MAX_SPEED, MAX_STRETCH, MIN_CLIP_DURATION, MIN_SCALE, MIN_SPEED,
    MIN_STRETCH, wrap_rotation,
};

/// Which end of a clip a trim drags. The two are not symmetric: see
/// [`Command::TrimClip`].
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrimEdge {
    /// The head. Trimming here moves the in-point with the edge, so the
    /// remaining frames stay where they were on the timeline.
    Start,
    /// The tail. Trimming here only lengthens or shortens the clip.
    End,
}

/// Which per-track toggle a [`Command::SetTrackFlag`] flips.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackFlag {
    /// [`Track::visible`]: whether the track's video reaches the composite.
    Visible,
    /// [`Track::muted`]: whether the track's audio is silenced.
    Muted,
}

/// Where one clip is going, in a multi-clip move.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipMove {
    /// The clip to move. An unknown id is skipped, not an error - the rest
    /// of the batch of moves still lands.
    pub clip_id: String,
    /// New timeline position in seconds, floored at 0.
    pub start: f64,
    /// Destination track. An unknown id moves the clip in time but leaves it
    /// on its current track.
    pub track_id: String,
}

/// Host-decoded narration activity, expressed in original source seconds.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuckingActivity {
    /// Narration clip identity.
    pub clip_id: String,
    /// Original media identity.
    pub media_id: String,
    /// Selected audio stream.
    pub audio_stream: Option<u32>,
    /// Start of the analyzed source window.
    pub source_start: f64,
    /// End of the analyzed source window.
    pub source_end: f64,
    /// Ordered nonoverlapping active source intervals.
    pub spans: Vec<(f64, f64)>,
}

/// A partial update to one clip. Every field optional; `transition_in` and
/// `text` are double-optional so "clear it" and "leave it alone" stay
/// distinct on the wire (absent = untouched, null = cleared).
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipPatch {
    /// Replace only a native shape's fill paint, preserving geometry and animation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape_fill: Option<String>,
    /// Replace only a native shape's stroke paint, preserving stroke width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape_stroke: Option<String>,
    /// Explicit identity of a native overlay layer; independent of its editable display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay_member: Option<bool>,
    /// Persistent typography link and last synchronized style; JSON null detaches.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present_json_value")]
    pub typography_link: Option<serde_json::Value>,
    /// Identifies a native Typography insertion independently of its optional link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typography_instance: Option<bool>,
    /// Editable gradient parameters for an overlay image layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay_gradient: Option<serde_json::Value>,
    /// New display name, taken verbatim. A later `text` patch overwrites it
    /// with the title's first line.
    pub name: Option<String>,
    /// New gain; floored at 0, deliberately not capped at 1 - boosting quiet
    /// footage is legitimate.
    pub volume: Option<f64>,
    /// New fade-in length in seconds, floored at 0.
    pub fade_in: Option<f64>,
    /// New fade-out length in seconds, floored at 0.
    pub fade_out: Option<f64>,
    /// New opacity, clamped into 0..=1.
    pub opacity: Option<f64>,
    /// New pitch-preservation setting, taken as sent.
    pub preserve_pitch: Option<bool>,
    /// Whether the clip's own sound is silenced: true mutes it, false lets
    /// it play again. A detach sets this on the video it took the sound
    /// from, so this is also how a video whose detached sound was later
    /// deleted gets its voice back.
    #[serde(default)]
    pub muted: Option<bool>,
    /// Mirror left to right.
    #[serde(default)]
    pub flip_h: Option<bool>,
    /// Mirror top to bottom.
    #[serde(default)]
    pub flip_v: Option<bool>,
    /// The blend mode's name; empty is normal.
    #[serde(default)]
    pub blend: Option<String>,
    /// The crop, same three-way wire semantics as `transition_in`: absent
    /// leaves it alone, null takes it off, a value replaces it.
    #[serde(
        default,
        with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "schema", schemars(with = "Option<Crop>"))]
    pub crop: Option<Option<Crop>>,
    /// The mask, same three-way wire semantics as `crop`: absent leaves it
    /// alone, null takes it off, a value replaces it, tidied on the way in.
    /// Its keys are the clip's own (`setClipKey` with `maskX` and on), and
    /// stay when it is taken off, for a mask put back on to ride again.
    #[serde(
        default,
        with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "schema", schemars(with = "Option<ClipMask>"))]
    pub mask: Option<Option<ClipMask>>,
    /// Wholesale replacement of the audio filter chain - the UI sends the
    /// full list, not a diff.
    pub filters: Option<Vec<AppliedFilter>>,
    /// Wholesale replacement of the video effect chain, like `filters`.
    pub video_effects: Option<Vec<AppliedFilter>>,
    /// The transition on the cut into the clip: absent leaves it alone,
    /// null clears it, a value replaces it.
    #[serde(
        default,
        with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "schema", schemars(with = "Option<Transition>"))]
    pub transition_in: Option<Option<Transition>>,
    /// Exact owned random transition signature persisted in a clip's extras.
    /// Absence leaves ownership alone (manual edits invalidate a mismatch),
    /// null releases ownership (manual Apply/Clear), value stamps an owned draw.
    #[serde(
        default,
        with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "schema", schemars(with = "Option<Transition>"))]
    pub random_transition_signature: Option<Option<Transition>>,
    /// The title styling, same three-way wire semantics as `transition_in`.
    /// Setting a style also renames the clip after its first line.
    #[serde(
        default,
        with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "schema", schemars(with = "Option<TextStyle>"))]
    pub text: Option<Option<TextStyle>>,
    /// Which of the media's audio streams the clip plays, by stream index:
    /// absent leaves it alone, null goes back to the file's first, a value
    /// names one. See `Clip::audio_stream`.
    #[serde(
        default,
        with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "schema", schemars(with = "Option<u32>"))]
    pub audio_stream: Option<Option<u32>>,
    /// The clip's own background over the timeline's: absent leaves it
    /// alone, null goes back to following the timeline's, a value - black
    /// included - is the clip's own. See `Clip::background`.
    #[serde(
        default,
        with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "schema", schemars(with = "Option<Background>"))]
    pub background: Option<Option<Background>>,
}

/// Preserve a present JSON null as a value; an omitted field uses serde's default.
fn present_json_value<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<serde_json::Value>, D::Error> {
    serde_json::Value::deserialize(deserializer).map(Some)
}

/// `Option<Option<T>>` over JSON: absent → None, null → Some(None).
mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<T: Serialize, S: Serializer>(
        value: &Option<Option<T>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(inner) => inner.serialize(serializer),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Option<T>>, D::Error> {
        Option::<T>::deserialize(deserializer).map(Some)
    }
}

/// A media item as probed by the host, before the model mints its id.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewMedia {
    /// Absolute path on disk. Adding a path already in the bin is a no-op,
    /// so re-imports cannot duplicate media.
    pub path: String,
    /// Display name for the bin, normally the file's basename.
    pub name: String,
    /// Seconds, or None when the container did not report one - clips of
    /// such media get a five-second fallback length.
    pub duration: Option<f64>,
    /// What the host's probe decided the file is.
    pub kind: MediaKind,
    /// Pixel width, when the probe found one.
    pub width: Option<u32>,
    /// Pixel height, same terms as `width`.
    pub height: Option<u32>,
    /// Frames per second as a decimal, for display.
    pub frame_rate: Option<f64>,
    /// The exact rate fraction the engine works in, e.g. "30000/1001".
    pub frame_rate_fraction: Option<String>,
    /// Codec name as probed, e.g. "h264". Informational.
    pub video_codec: Option<String>,
    /// Codec of the embedded audio, when there is any.
    pub audio_codec: Option<String>,
    /// Whether the file carries an audio stream.
    pub has_audio: bool,
    /// Every audio stream, in file order; see `MediaItem::audio_tracks`.
    /// Defaulted so a caller from before the list can still add media.
    #[serde(default)]
    pub audio_tracks: Vec<AudioTrack>,
    /// What made the file, when the editor did; see `MediaItem::origin`.
    /// Defaulted so an import, and a caller from before origins, says
    /// nothing.
    #[serde(default)]
    pub origin: Option<MediaOrigin>,
    /// What the probe found the picture recorded in; see
    /// `MediaItem::color_space`. Defaulted, for a caller from before it,
    /// to SDR.
    #[serde(default)]
    pub color_space: ColorSpace,
}

/// Every edit, as the window sends it: a tagged `op` plus camelCase
/// fields. [`apply`] is the single place each variant's meaning lives; the
/// notes here state the contract - clamps, tolerances, what gets minted -
/// so a caller need not read `apply` to know what a command will do.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
// A clip patch carries a whole text style, which is the largest variant by
// a couple of hundred bytes. Commands are made one at a time and kept only
// in the undo history, where a few hundred bytes each is nothing; boxing
// the patch would cost every caller for a saving nobody would measure.
#[allow(clippy::large_enum_variant)]
pub enum Command {
    /// Imports a file into the bin, minting an "m" id. A path already
    /// present is a tolerated no-op that mints nothing.
    AddMedia {
        /// The probed file, as described by the host.
        item: NewMedia,
    },
    /// Internal host-only import command. The serialized API accepts only
    /// caller claims through media.import; clients cannot forge recorded facts.
    /// Duplicate paths remain idempotent; existing provenance is never overwritten.
    #[serde(skip)]
    AddMediaWithProvenance {
        /// The probed file, as described by the host.
        item: NewMedia,
        /// Caller claims and importer-recorded facts, kept separately.
        provenance: MediaProvenance,
    },
    /// Removes a bin item and every clip referencing it, on *all* timelines
    /// - a clip whose media is gone would linger as a dead reference.
    RemoveMedia {
        /// The bin item to remove. An unknown id is a no-op.
        media_id: String,
    },
    /// Marks a bin item as a template slot (or back to ordinary media),
    /// which is what [`Command::FillSlot`] requires of its target.
    SetMediaPlaceholder {
        /// The bin item to mark. An unknown id is a no-op.
        media_id: String,
        /// True to make it a slot, false to make it ordinary media again.
        placeholder: bool,
    },
    /// Swaps the user's file into a template slot in place. The slot keeps
    /// its id so clips keep working; start, duration and speed stay the
    /// template's, while the in-point resets and each clip's kind and name
    /// follow the new file, across all timelines. Errs if the id is unknown
    /// or the item is not a placeholder.
    FillSlot {
        /// The slot being filled - must have `placeholder` set.
        media_id: String,
        /// The user's file that takes the slot's place.
        item: NewMedia,
    },
    /// Several commands as one atomic edit: applied to a staged copy and
    /// committed only if every one succeeds, then recorded as a single undo
    /// step. The outcome carries the last id minted inside.
    Batch {
        /// The commands, applied in order. Nesting is legal.
        commands: Vec<Command>,
    },
    /// Places a clip of `media_id` on a named track, minting a "c" id.
    /// Duration comes from the media (five seconds for a still or unknown
    /// length); errs if the media or track no longer exists.
    AddClip {
        /// The bin item to cut from.
        media_id: String,
        /// The lane to place it on.
        track_id: String,
        /// Timeline position in seconds, floored at 0.
        start: f64,
        /// When true and the drop would overlap something on this track,
        /// every clip at or after `start` is shifted right by the new
        /// clip's duration, so the drop lands without covering anything.
        /// False for programmatic adds, true for a drop from the bin.
        #[serde(default)]
        ripple: bool,
    },
    /// [`Command::AddClip`] without naming a lane: lands on the lowest
    /// track with nothing in the clip's span, falling back to the bottom
    /// track (overlap and all) rather than refusing.
    AddClipAtFirstFree {
        /// The bin item to cut from.
        media_id: String,
        /// Timeline position in seconds, floored at 0.
        start: f64,
    },
    /// Several bin items one after another on one lane, as one step: what
    /// a selection of cards dragged from the bin, or added at the playhead,
    /// lands as. Each clip starts where the one before it ends. Naming a
    /// lane puts the run there, each clip placed as [`Command::AddClip`]
    /// places one with the same `ripple`; without one, the run goes on the
    /// lowest lane free for its whole length, a new one when none is.
    AddClipsInSequence {
        /// The bin items, in the order they are laid down.
        media_ids: Vec<String>,
        /// The lane, or None for the lowest one free for the whole run.
        #[serde(default)]
        track_id: Option<String>,
        /// Where the first clip starts, in seconds, floored at 0.
        start: f64,
        /// On a named lane, make room as a drop does rather than take the
        /// nearest gap.
        #[serde(default)]
        ripple: bool,
    },
    /// Places a title: a clip with no media behind it, named after the
    /// text's first line, minting a "c" id.
    AddTextClip {
        /// The lane to place it on. None picks the first free track like
        /// [`Command::AddClipAtFirstFree`]; naming a vanished track errs.
        track_id: Option<String>,
        /// When `track_id` is None and this is true, the clip lands on the
        /// first free lane *above* the highest one occupied over its span,
        /// minting a new lane at the top when every one above is taken.
        /// What the editor sets for a caption and for a title alike, so
        /// words sit over the video rather than under it; false keeps the
        /// bottom-first walk of [`Command::AddClipAtFirstFree`]. Ignored
        /// when `track_id` names a track.
        #[serde(default)]
        above: bool,
        /// Timeline position in seconds, floored at 0.
        start: f64,
        /// The words and their look. None means [`TextStyle::default`].
        style: Option<TextStyle>,
        /// Seconds on the timeline; the editorial default when absent. Here
        /// so a caption run can land as one batch instead of add-then-trim
        /// per clip - a batch cannot trim a clip whose id it cannot know yet.
        #[serde(default)]
        duration: Option<f64>,
        /// Vertical placement as a frame-height fraction, clamped like
        /// SetClipTransform. Lower thirds are made of this.
        #[serde(default)]
        offset_y: Option<f64>,
    },
    /// Places independently authored text using the same native title placement.
    /// The ownership marker excludes it from speech-caption preset operations.
    AddAuthoredTextClip {
        /// Destination track identifier.
        track_id: Option<String>,
        #[serde(default)]
        /// Whether to place the new item above existing clips.
        above: bool,
        /// Start time on the timeline in seconds.
        start: f64,
        /// Optional appearance settings.
        style: Option<TextStyle>,
        #[serde(default)]
        /// Duration in seconds, when explicitly supplied.
        duration: Option<f64>,
        #[serde(default)]
        /// Vertical offset from the frame centre.
        offset_y: Option<f64>,
    },
    /// Places a shape: a clip with no media behind it that draws one
    /// figure over the picture, minting a "c" id. Lands the way a title
    /// does - above the picture - since a shape is drawn over it.
    AddShapeClip {
        /// The lane to place it on; None picks a lane as `above` says, as
        /// [`Command::AddTextClip`] does.
        track_id: Option<String>,
        /// See [`Command::AddTextClip::above`].
        #[serde(default)]
        above: bool,
        /// Timeline position in seconds, floored at 0.
        start: f64,
        /// The figure and its paint. None means [`ShapeStyle::default`].
        style: Option<ShapeStyle>,
        /// Seconds on the timeline; the editorial default when absent.
        #[serde(default)]
        duration: Option<f64>,
        /// What the lane calls it: the figure's name in the interface's
        /// language, which the document cannot know.
        name: String,
    },
    /// Places a layer: a look or an effect over a span of the timeline that
    /// treats everything beneath it. No media; the chain starts as the one
    /// package named, at its defaults, and the clip's opacity is how hard it
    /// is applied.
    AddLayerClip {
        /// The lane to place it on. None picks the first free lane *above*
        /// the highest one occupied over its span, minting one at the top
        /// when every lane above is taken: a layer treats what is beneath
        /// it, so one under the picture would treat nothing.
        track_id: Option<String>,
        /// Timeline position in seconds, floored at 0.
        start: f64,
        /// Seconds on the timeline; the editorial default when absent.
        #[serde(default)]
        duration: Option<f64>,
        /// The package the layer applies, e.g. "concat.warm".
        effect_id: String,
        /// What the lane calls it.
        name: String,
    },
    /// Internal host-only source clip for a live HyperFrames HTML workspace.
    /// The workspace path is validated by the Live host before this command is built.
    #[serde(skip)]
    AddHyperFramesClip {
        workspace: String,
        start: f64,
        duration: f64,
        source_start: f64,
        speed: f64,
    },
    /// Copies complete clip snapshots atomically, minting identities and
    /// remapping links within the copied group. Placement uses each snapshot's lane/start.
    CopyClips {
        /// Same-project clip snapshots at their requested destinations.
        #[cfg_attr(feature = "schema", schemars(with = "Vec<serde_json::Value>"))]
        copies: Vec<Clip>,
    },
    /// Gives a clip a speed curve, or takes it away. The source covered is
    /// held constant, as a speed change does, so the clip's timeline length
    /// follows the curve's mean; `speed` is kept at that mean.
    SetClipSpeedCurve {
        /// The clip to retime.
        clip_id: String,
        /// The curve, or None for a constant rate at the current mean.
        curve: Option<Vec<SpeedPoint>>,
    },
    /// Replace a reviewed generated animation, recording ownership in the same undo step.
    ApplyGeneratedMotion {
        /// Target original image/video clip.
        clip_id: String,
        /// Exact preflight signature; a changed target fails atomically.
        expected_keys: Vec<crate::model::ClipKey>,
        /// Replacement editable keys.
        keys: Vec<crate::model::ClipKey>,
        /// Stable preset ID.
        preset: String,
        /// Canvas blur and generated mask; None restores unchanged preset-owned styling.
        canvas_style: Option<(f64, Option<ClipMask>)>,
        /// Versioned exact authoring inputs, optional for legacy callers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recipe: Option<serde_json::Value>,
    },
    /// Explicit None action. Clears exactly owned generated motion and no manual keys.
    ClearGeneratedMotion {
        /// Target clip identifier.
        clip_id: String,
        /// Preflight key signature, checked again when the command executes.
        expected_keys: Vec<crate::model::ClipKey>,
    },
    /// Puts a key on one property at one point of a clip, replacing
    /// whichever key on that property was already within a hair of it.
    ///
    /// The value is the property's own - the number the inspector shows -
    /// not the relative factor the engine plays; see `model::ClipKey`.
    SetClipKey {
        /// The clip.
        clip_id: String,
        /// Which property is being keyed.
        property: KeyProperty,
        /// Where in the clip, `0..=1`.
        at: f64,
        /// The value there.
        value: f64,
        /// How the key is approached from the one before it.
        #[serde(default)]
        ease: KeyEase,
    },
    /// Takes the key at `at` off one property, if there is one there. The
    /// other half of the diamond: a filled diamond clicked is this.
    ClearClipKey {
        /// The clip.
        clip_id: String,
        /// Which property.
        property: KeyProperty,
        /// Where in the clip the key to remove sits, `0..=1`.
        at: f64,
    },
    /// Takes every key off one property, returning it to its constant.
    ClearClipKeys {
        /// The clip.
        clip_id: String,
        /// Which property.
        property: KeyProperty,
    },
    /// Puts a key on one parameter of one link of a clip's picture chain,
    /// replacing whichever key on it was already within a hair of `at`.
    /// The value is the parameter's own; the package's range is the
    /// caller's to keep, the model not knowing it.
    SetEffectKey {
        /// The clip.
        clip_id: String,
        /// Which link, as an index into `video_effects`. Out of range is a
        /// no-op.
        entry: usize,
        /// The parameter's manifest key.
        key: String,
        /// Where in the clip, `0..=1`.
        at: f64,
        /// The value there.
        value: f64,
        /// How the key is approached from the one before it.
        #[serde(default)]
        ease: KeyEase,
    },
    /// Takes the key at `at` off one parameter of one link, if there is one.
    ClearEffectKey {
        /// The clip.
        clip_id: String,
        /// Which link, as an index into `video_effects`.
        entry: usize,
        /// The parameter's manifest key.
        key: String,
        /// Where in the clip the key to remove sits, `0..=1`.
        at: f64,
    },
    /// Takes every key off one parameter of one link, returning it to the
    /// value it holds.
    ClearEffectKeys {
        /// The clip.
        clip_id: String,
        /// Which link, as an index into `video_effects`.
        entry: usize,
        /// The parameter's manifest key.
        key: String,
    },
    /// Sets or clears a picture's cutout: the mask that takes its
    /// background away. Tidied on the way in; see [`Cutout::tidy`].
    SetClipCutout {
        /// The clip. An unknown id is a no-op.
        clip_id: String,
        /// The cutout, or None to take it off.
        cutout: Option<Cutout>,
    },
    /// Turns a picture's stabilization on, sets its settings, or takes it
    /// off. Tidied on the way in; see [`Stabilize::tidy`]. The camera's
    /// movement is measured by the host the first time a clip of the
    /// media asks for it; until then the clip shows as shot.
    SetClipStabilize {
        /// The clip. An unknown id is a no-op.
        clip_id: String,
        /// The settings, or None to take stabilization off.
        stabilize: Option<Stabilize>,
    },
    /// Paints one stroke onto a clip's cutout. A clip with no cutout gets a
    /// custom one; an automatic cutout becomes custom, since a stroke is a
    /// correction to it. A stroke with no points is a no-op.
    AddCutoutStroke {
        /// The clip. An unknown id is a no-op.
        clip_id: String,
        /// The stroke, in source fractions.
        stroke: Stroke,
    },
    /// Frame-aligned insert. Visual inserts never edit independent audio by default.
    /// Set linked_audio only for an intentional multi-lane linked A/V edit.
    InsertMedia {
        /// Source media identifier.
        media_id: String,
        /// Destination track identifier.
        track_id: String,
        /// Ordered track identifiers available to the edit.
        tracks: Vec<String>,
        /// Track identifiers protected from editing.
        locked_tracks: Vec<String>,
        /// Timeline time in seconds.
        time: f64,
        /// Whether overlapping destination clips may be replaced.
        overwrite: bool,
        #[serde(default)]
        /// Whether linked audio participates in the edit.
        linked_audio: bool,
    },
    /// Probe/import a replacement source and update the slot atomically, retaining one Undo.
    ReplaceMediaFromFile {
        /// Target clip identifier.
        clip_id: String,
        /// Media metadata to add or use as the replacement.
        item: NewMedia,
        /// Whether to use the source media duration.
        use_source_duration: bool,
        /// Whether to preserve existing clip edits.
        keep_edits: bool,
        /// Ordered track identifiers available to the edit.
        tracks: Vec<String>,
        /// Track identifiers protected from editing.
        locked_tracks: Vec<String>,
        #[serde(default)]
        /// Whether linked audio participates in the edit.
        linked_audio: bool,
        /// Host-generated facts only; never accepted from serialized commands.
        #[serde(skip)]
        provenance: Option<MediaProvenance>,
    },
    /// Replaces a visual source, optionally resizing its slot and rippling the explicit scope.
    ReplaceMediaInSlot {
        /// Target clip identifier.
        clip_id: String,
        /// Source media identifier.
        media_id: String,
        /// Whether to use the source media duration.
        use_source_duration: bool,
        /// Whether to preserve existing clip edits.
        keep_edits: bool,
        /// Ordered track identifiers available to the edit.
        tracks: Vec<String>,
        /// Track identifiers protected from editing.
        locked_tracks: Vec<String>,
        #[serde(default)]
        /// Whether linked audio participates in the edit.
        linked_audio: bool,
    },
    /// Closes internal visual gaps only. `at` selects the gap under the playhead; None closes all.
    CloseTrackGaps {
    /// Destination track identifier.
    track_id: String,
    /// Track identifiers protected from editing.
    locked_tracks: Vec<String>,
    /// Optional timeline position in seconds.
    at: Option<f64> },
    /// Compact the entire visual track to zero, including leading whitespace.
    CloseAllTrackGaps {
    /// Destination track identifier.
    track_id: String,
    /// Track identifiers protected from editing.
    locked_tracks: Vec<String> },
    /// Create or remove a persistent clip group in one undo step.
    SetClipGroup {
    /// Explicit target clip identifiers.
    clip_ids: Vec<String>,
    /// Track identifiers protected from editing.
    locked_tracks: Vec<String>,
    /// Whether the selected clips should form a group.
    grouped: bool },
    /// Collapse or expand a persistent group without changing its contents.
    SetClipGroupCollapsed {
    /// Explicit target clip identifiers.
    clip_ids: Vec<String>,
    /// Track identifiers protected from editing.
    locked_tracks: Vec<String>,
    /// Whether to collapse the compound in the timeline.
    collapsed: bool },
    /// Open or collapse one explicit node of a persistent nested compound hierarchy.
    SetNestedClipGroupCollapsed {
    /// Target compound group identifier.
    group_id:String,
    /// Track identifiers protected from editing.
    locked_tracks:Vec<String>,
    /// Whether to collapse the compound in the timeline.
    collapsed:bool },
    /// Replace or disable the persistent appearance of an existing compound parent.
    SetCompoundStyle {
    /// Target compound group identifier.
    group_id:String,
    /// Optional appearance settings.
    style:Option<crate::compound::CompoundStyle>, #[serde(default)]
    /// Track identifiers protected from editing.
    locked_tracks:Vec<String> },
    /// Set or clear an independent parent time window without moving child clips.
    SetCompoundGeometry {
    /// Target compound group identifier.
    group_id:String,
    /// Optional compound geometry settings.
    geometry:Option<crate::compound::CompoundGeometry>, #[serde(default)]
    /// Track identifiers protected from editing.
    locked_tracks:Vec<String> },
    /// Set or clear a transition owned by a boundary in its parent timeline.
    SetParentTransition {
    /// Optional compound scope identifier.
    scope_id:Option<String>,
    /// Outgoing clip identifier.
    outgoing_id:String,
    /// Incoming clip identifier.
    incoming_id:String,
    /// Optional transition to apply at the boundary.
    transition:Option<crate::model::Transition>, #[serde(default)]
    /// Track identifiers protected from editing.
    locked_tracks:Vec<String> },
    /// Apply a relative uniform playback-rate factor to an existing compound.
    RetimeCompound {
    /// Target compound group identifier.
    group_id:String,
    /// Requested scaling factor.
    factor:f64, #[serde(default)]
    /// Track identifiers protected from editing.
    locked_tracks:Vec<String> },
    /// Edit children of one compound without affecting the outer timeline.
    EditCompoundChildren {
    /// Target compound group identifier.
    group_id:String,
    /// Track identifiers protected from editing.
    locked_tracks:Vec<String>,
    /// Native edit to apply within this scope.
    command:Box<Command> },
    /// Applies a declarative canvas composition to selected source clips in one undo step.
    ApplyCanvasPreset {
    /// Canvas preset configuration.
    config: crate::canvas_preset::Config,
    /// Number or identifiers of applicable targets.
    targets: Vec<String>,
    /// Track identifiers protected from editing.
    locked_tracks: Vec<String> },
    /// Apply to exactly the targets whose authored conflicts the user confirmed.
    ApplyCanvasPresetConfirmed {
    /// Canvas preset configuration.
    config: crate::canvas_preset::Config,
    /// Number or identifiers of applicable targets.
    targets: Vec<String>,
    /// Track identifiers protected from editing.
    locked_tracks: Vec<String> },
    /// Clear only Canvas-owned layout data and companions from eligible media.
    ClearCanvasPresets {
    /// Number or identifiers of applicable targets.
    targets: Vec<String>,
    /// Track identifiers protected from editing.
    locked_tracks: Vec<String> },
    /// Apply an edit with the editor's current track locks, including indirect changes.
    ProtectTrackLocks {
        /// Timeline owning these track identifiers.
        timeline_id: String,
        /// Locked lanes excluded from automatic placement and protected from mutation.
        locked_tracks: Vec<String>,
        /// The ordinary existing edit.
        command: Box<Command>,
    },
    /// Protect locked Canvas companion tracks, including implicit lifecycle changes.
    ProtectCanvasTracks {
    /// Target timeline identifier.
    timeline_id: String,
    /// Track identifiers protected from editing.
    locked_tracks: Vec<String>,
    /// Native edit to apply within this scope.
    command: Box<Command> },
    /// Import exact returned words once, replacing only the matching generated captions.
    ImportGpuCaptions {
    /// Caption artifact to import.
    artifact: serde_json::Value },
    /// Selects or clears a GPU caption task in the existing project package.
    SetGpuCaptionRequest {
    /// Optional request parameters associated with this edit.
    request: Option<serde_json::Value> },
    /// Undoable project-wide GPU caption styling. Does not create caption clips.
    SetCaptionPresetSettings {
    /// Native settings to preserve or apply.
    settings: serde_json::Value },
    /// Repartition explicitly selected generated captions without changing project defaults.
    RegroupCaptions {
    /// Explicit target clip identifiers.
    clip_ids: Vec<String>,
    /// Minimum words in a caption group.
    min_words: usize,
    /// Maximum words in a caption group.
    max_words: usize },
    /// Persists a validated per-project runtime C Builder profile.
    SetPlanningProfile {
    /// Planning profile stored with the project.
    profile: serde_json::Value },
    /// Persists the independent magnetic-edit setting with this timeline.
    SetTimelineMagnetic {
    /// Whether this setting is enabled.
    enabled: bool },
    /// Enable or disable transition-owned sounds without changing media audio.
    SetTransitionSfx {
    /// Whether this setting is enabled.
    enabled: bool },
    /// Commit a timeline drag, guarding links/locks and magnetically closing only newly vacated contiguous slots.
    ScopedMoveClips {
    /// Requested clip movements.
    moves: Vec<ClipMove>,
    /// Track identifiers protected from editing.
    locked_tracks: Vec<String>,
    /// Whether magnetic editing is enabled.
    magnetic: bool },
    /// Exact, previewable native drag/reorder; never relocates silently to a nearby gap.
    DragClips {
    /// Optional request parameters associated with this edit.
    request: crate::drag_edit::DragRequest },
    /// Repositions any number of clips in one edit - one undo step for a
    /// whole multi-selection drag. Unknown clips and tracks are tolerated
    /// per [`ClipMove`].
    MoveClips {
        /// Where each clip is going.
        moves: Vec<ClipMove>,
    },
    /// Drags one edge of a clip. A head trim moves the in-point with the
    /// edge (scaled by speed) so the remaining pixels do not slide; either
    /// edge stops at the sixtieth-of-a-second minimum duration. An unknown
    /// clip is a no-op.
    TrimClip {
        /// The clip to trim.
        clip_id: String,
        /// Which edge is being dragged.
        edge: TrimEdge,
        /// Signed seconds of timeline the edge moves: positive drags the
        /// head right (shortening) or the tail right (lengthening).
        delta: f64,
        /// When true the lane closes up behind the trim - the magnetic
        /// timeline. A tail trim moves every later clip on the track by
        /// the change in length. A head trim keeps the clip where it was
        /// (the in-point moves, the start does not) and moves every later
        /// clip by what was cut or restored, so the trimmed clip and the
        /// one behind it stay touching. False trims the clip alone.
        /// https://github.com/jub0t/Concat/issues/106
        #[serde(default)]
        ripple: bool,
    },
    /// Cuts each named clip in two at one playhead time. The head keeps the
    /// id and the transition; the tail is minted fresh and stays
    /// source-continuous. A clip the time misses (or grazes within the
    /// minimum duration) is skipped.
    SplitClips {
        /// The clips under the playhead - normally the selection.
        clip_ids: Vec<String>,
        /// The cut point, in timeline seconds.
        time: f64,
    },
    /// Points a clip at another file - the enhanced or reversed copy of
    /// its media - adding the file to the bin first when it is not there.
    /// The clip's length, looks and name are kept, and its in-point unless
    /// `source_start` moves it: an enhanced copy stands in for the original
    /// frame for frame, a reversed one covers the span the clip showed and
    /// starts at its own zero. The bin keeps the original, since other
    /// clips may show it and undo may want it back. An unknown clip is a
    /// no-op.
    ReplaceClipMedia {
        /// The clip to re-point.
        clip_id: String,
        /// The probed copy, as described by the host.
        item: NewMedia,
        /// A new in-point in the copy, in seconds, floored at 0. Absent
        /// keeps the clip's.
        #[serde(default)]
        source_start: Option<f64>,
        /// The copy is the clip's Enhance: the clip keeps the media it
        /// showed before as the original, so Enhance can be switched off
        /// (see [`Command::SetClipEnhanced`]). Any other copy - a reversed
        /// one - ends the clip's Enhance, which was of the media now gone.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        enhanced: bool,
    },
    /// Shows a clip's enhanced copy, or its original again. A no-op for a
    /// clip Enhance has not made a copy for.
    SetClipEnhanced {
        /// The clip.
        clip_id: String,
        /// The copy when true, the original when false.
        on: bool,
    },
    /// A freeze frame at `time`: splits `clip_id`, inserts a still of
    /// `duration` on the same track, and ripples later clips on that track
    /// by `duration`. Video needs a probed `still` (host-extracted jpg);
    /// image clips may omit it and reuse their media. Audio and text are
    /// no-ops. `created_id` is the freeze clip.
    FreezeFrame {
        /// The picture clip under the playhead.
        clip_id: String,
        /// Timeline playhead; must fall strictly inside the clip.
        time: f64,
        /// Editorial length of the hold. Floored at [`MIN_CLIP_DURATION`];
        /// when absent or non-positive, uses [`DEFAULT_FREEZE_DURATION`].
        #[serde(default)]
        duration: Option<f64>,
        /// Probed still file. Required for video; ignored for image when
        /// reusing the existing media.
        #[serde(default)]
        still: Option<NewMedia>,
    },
    /// Rejoins split pieces into the earliest piece, which keeps its id.
    /// Errs with a user-facing sentence ([`why_not_merge`]) unless the
    /// pieces sit on one track, come from one file at one speed, touch
    /// within a microsecond, and are still in source order.
    MergeClips {
        /// The pieces to rejoin, any order.
        clip_ids: Vec<String>,
    },
    /// Replaces selected video clips with their host-rendered media, as one
    /// undoable edit. Keeps the earliest clip's id, track and timeline span;
    /// resets baked properties. The host must render only these clips first.
    ConsolidateClips {
        /// Two or more video clips on one track, in any order.
        clip_ids: Vec<String>,
        /// The completed, probed render stored in the project media folder.
        item: NewMedia,
    },
    /// Deletes clips from the active timeline. Unknown ids are ignored.
    RemoveClips {
        /// The clips to delete.
        clip_ids: Vec<String>,
        /// When true the deletion leaves no gap: on each track, every clip
        /// that starts after a removed span moves left by the length of the
        /// removed spans before it. A track the deletion never touched
        /// stays where it is, so a picture going from one lane does not
        /// pull the sound on another - the magnetic track, which is
        /// what was asked for. False leaves the hole.
        /// https://github.com/jub0t/Concat/issues/106
        #[serde(default)]
        ripple: bool,
    },
    /// Applies a [`ClipPatch`]: only the fields present change, with the
    /// clamps documented on the patch. An unknown clip is a no-op.
    UpdateClip {
        /// The clip to patch.
        clip_id: String,
        /// Which properties change, and to what.
        patch: ClipPatch,
    },
    /// Sets or removes a shape mask while making the incoming-transition
    /// interaction explicit. Combining adds mask-opacity reveal keys without
    /// replacing any existing transition or unrelated keyframes.
    SetClipMask {
        /// The clip to mask.
        clip_id: String,
        /// A ClipMask object, or null to remove the mask.
        mask: serde_json::Value,
        /// Required when the clip already has an incoming transition.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transition_behavior: Option<crate::model::MaskTransitionBehavior>,
        /// Normalized clip progress where the combined reveal starts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entrance_start_at: Option<f64>,
        /// Normalized clip progress where the combined reveal completes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entrance_end_at: Option<f64>,
    },
    /// Changes playback rate while holding the amount of source covered
    /// constant - the clip's timeline duration is what stretches, which is
    /// what makes this a speed change rather than a trim.
    SetClipSpeed {
        /// The clip to retime. An unknown id is a no-op.
        clip_id: String,
        /// The new rate, clamped into 0.0625..=16 (the engine's range).
        speed: f64,
    },
    /// Adjusts the picture's placement. Each field is optional so a drag
    /// can send just the axis it moved; absent fields stay put.
    SetClipTransform {
        /// The clip to place. An unknown id is a no-op.
        clip_id: String,
        /// New scale, clamped into 0.05..=8.
        scale: Option<f64>,
        /// New horizontal offset as a frame-width fraction, clamped to ±3.
        offset_x: Option<f64>,
        /// New vertical offset as a frame-height fraction, clamped to ±3.
        offset_y: Option<f64>,
        /// New rotation in degrees, wrapped into (-180, 180] so a full drag
        /// never accumulates turns.
        rotation: Option<f64>,
        /// New width multiplier beyond the scale, clamped into 0.1..=10.
        #[serde(default)]
        stretch_x: Option<f64>,
        /// New height multiplier, on the same terms.
        #[serde(default)]
        stretch_y: Option<f64>,
    },
    /// Sizes a picture to the frame in one step: fitted whole inside it,
    /// or covering it, centred either way and unstretched (see
    /// [`crate::model::framing_scale`]; a turned picture is sized as turned).
    /// A scale or a position with keys gets a key at `at` rather than a new
    /// constant, the way every edit of a keyed property lands, so the rest
    /// of the ride is left as it was. Missing media and invalid dimensions
    /// are refused. Optional focal coordinates are fractions of the visible
    /// post-crop picture; (0.5, 0.5) resets to the centred framing.
    FrameClip {
        /// The clip to size.
        clip_id: String,
        /// Fit or fill.
        framing: Framing,
        /// Where in the clip, `0..=1`, a keyed property takes its key.
        #[serde(default)]
        at: f64,
        /// Horizontal point of the cropped picture to align to frame centre, 0 left to 1 right.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        focal_x: Option<f64>,
        /// Vertical point of the cropped picture to align to frame centre, 0 top to 1 bottom.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        focal_y: Option<f64>,
    },
    /// Pulls a video clip's sound out into its own audio clip on a free
    /// lane (minting one if none is free), muting the video and moving its
    /// audio filters to the sound. A no-op unless the clip is an unmuted
    /// video whose media has audio and is not already detached.
    DetachAudio {
        /// The video clip to detach from.
        clip_id: String,
    },
    /// Extract sound onto independent native audio clips retaining original media.
    /// Mutes the video without linking audio to later visual edits.
    ExtractAudio {
        /// Target clip identifier.
        clip_id: String,
    },
    /// Generate linear music-volume keyframes from explicitly selected narration clip spans.
    /// Duck gain is a multiplier of the music's existing constant gain; attack/release are seconds.
    /// Replaces intact generated ducking only; refuses authored automation.
    ApplyMusicDucking {
        /// Music clips to attenuate.
        music_clip_ids: Vec<String>,
        /// Narration clips that drive attenuation.
        narration_clip_ids: Vec<String>,
        /// Linear gain to apply during speech.
        duck_gain: f64,
        /// Attenuation attack duration in seconds.
        attack_seconds: f64,
        /// Attenuation release duration in seconds.
        release_seconds: f64,
    },
    /// Decode selected narration and generate ducking from audible waveform activity.
    /// Use a dBFS RMS threshold, minimum active duration, and attack/release in seconds.
    /// The host supplies fresh activity; callers omit that field.
    ApplySpeechDucking {
        /// Music clips to attenuate.
        music_clip_ids: Vec<String>,
        /// Narration clips that drive attenuation.
        narration_clip_ids: Vec<String>,
        /// Linear gain to apply during speech.
        duck_gain: f64,
        /// Attenuation attack duration in seconds.
        attack_seconds: f64,
        /// Attenuation release duration in seconds.
        release_seconds: f64,
        /// Speech detection threshold in decibels.
        threshold_db: f64,
        /// Minimum speech activity duration in seconds.
        minimum_speech_seconds: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        /// Optional precomputed speech activity.
        activity: Option<Vec<DuckingActivity>>,
    },
    /// Remove only intact generated ducking keys, preserving the base gain and other properties.
    ClearMusicDucking {
    /// Music clips to attenuate.
    music_clip_ids: Vec<String> },
    /// Undoes a detach: deletes the detached sound clip(s), unmutes the
    /// video and hands the sound's filters back. Accepts either the video's
    /// id or the sound's; a no-op when either side is gone.
    ReattachAudio {
        /// The video clip - or its detached sound.
        clip_id: String,
    },
    /// Adds a lane, minting a "t" id: on top of the stack, or with
    /// `bottom` under every other lane. Absent is the top, which is what
    /// the command did before it could do anything else.
    AddTrack {
        /// Under every other lane rather than on top of them.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        bottom: bool,
    },
    /// Deletes a lane and every clip on it. Errs at the floor of one track.
    RemoveTrack {
        /// The lane to delete.
        track_id: String,
    },
    /// Removes an owned empty lane atomically; refuses if content arrived or
    /// it is the final lane. Used by failed-import rollback.
    RemoveEmptyTrack {
        /// The lane to delete if still empty.
        track_id: String,
    },
    /// Flips one of a track's two toggles. An unknown id is a no-op.
    SetTrackFlag {
        /// The lane to change.
        track_id: String,
        /// Which toggle: visibility or mute.
        flag: TrackFlag,
        /// The new setting.
        value: bool,
    },
    /// Adds a fresh timeline - four new lanes, "Timeline N" after the
    /// highest in use - and makes it active. Mints a "tl" id.
    AddTimeline,
    /// Deletes a timeline, moving the active tab to a neighbour if it was
    /// this one. Errs at the floor of one timeline.
    RemoveTimeline {
        /// The timeline to delete. An unknown id is a no-op.
        timeline_id: String,
    },
    /// Sets a timeline's output frame and rate. A term no frame could have,
    /// such as a zero dimension or a zero rate, is refused as a no-op rather
    /// than clamped: there is no nearest real size to a zero.
    SetTimelineVideo {
        /// The timeline. An unknown id is a no-op.
        timeline_id: String,
        /// The frame and the rate, together.
        video: VideoSettings,
    },
    /// Sets what fills a timeline's frame behind the pictures on its lowest
    /// picture lane; see `Timeline::background_of`. Tidied first: an amount
    /// held to `0..=1`, a colour that does not read made black.
    SetTimelineBackground {
        /// The timeline. An unknown id is a no-op.
        timeline_id: String,
        /// The background.
        background: Background,
    },
    /// Renames a timeline tab. Whitespace-only names are ignored so a tab
    /// can never end up blank; unknown ids are tolerated.
    RenameTimeline {
        /// The timeline to rename.
        timeline_id: String,
        /// The new tab label; trimmed before it lands.
        name: String,
    },
    /// Switches which timeline subsequent commands act on. An unknown id
    /// leaves the selection where it was.
    SelectTimeline {
        /// The timeline to switch to.
        timeline_id: String,
    },
    /// Moves a timeline tab to a new position in the strip. Which timeline
    /// is active does not change - only the order of the tabs.
    MoveTimeline {
        /// The timeline to move. An unknown id is a no-op.
        timeline_id: String,
        /// Where it lands among its siblings, 0-based, counted with the
        /// timeline already removed from its old slot. Clamped to the end.
        index: usize,
    },
    /// Registers a font file for titles. A path already registered is a
    /// no-op, so re-adding cannot duplicate.
    AddFont {
        /// The family name titles will refer to.
        family: String,
        /// Where the font file lives on disk.
        path: String,
    },
    /// Unregisters a font family. Clips keep the family name: the face may
    /// come back when the file does.
    RemoveFont {
        /// The family to unregister.
        family: String,
    },
    /// Updates a media item's path on disk (relink). An unknown id is a no-op.
    UpdateMediaPath {
        /// The media item to update.
        media_id: String,
        /// The new absolute path on disk.
        new_path: String,
    },
    /// Says what levels a media file's picture really spans, over whatever
    /// the file claims: the fix for a screen recording written full range
    /// and tagged nothing, which plays grey where it should be black, or a
    /// video-range file tagged full, which crushes its shadows. Reaches
    /// every clip of the media, on every timeline, in the monitor and the
    /// export alike. An unknown id is a no-op.
    /// https://github.com/jub0t/Concat/issues/103
    SetMediaColorRange {
        /// The bin item.
        media_id: String,
        /// `limited` or `full`, or None to go back to reading the file's
        /// own tag.
        range: Option<ColorRange>,
    },
}

/// What a command produced, beyond the new state: the ids it minted, so the
/// UI can select what it just created, and whether anything changed at all.
#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    /// The id of what the command created - a clip, track, timeline, or
    /// media item - or, for a batch, the last id minted inside it. Absent
    /// when nothing was created, including tolerated no-ops.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_id: Option<String>,
    /// Whether the command actually changed the project. A tolerated no-op -
    /// a missing id, a field set to the value it already had - succeeds but
    /// reports false, which is how the editor knows not to record an undo
    /// snapshot for it. For a batch: whether any member changed anything.
    #[serde(default)]
    pub applied: bool,
}

/// Why a command was refused. Every variant renders through `Display` as the
/// exact user-facing sentence the UI shows - byte for byte the strings
/// the window treats as the contract; the enum only gives
/// those sentences names a host can match on.
#[derive(Clone, PartialEq, Eq, Debug, thiserror::Error)]
pub enum CommandError {
    /// An edit needs a compatible scope or source.
    #[error("{reason}")]
    UnsafeEdit {
    /// Reason the edit cannot be applied.
    reason: String },
    /// [`Command::FillSlot`] named a media id no longer in the bin.
    #[error("That template slot no longer exists.")]
    SlotGone,
    /// [`Command::FillSlot`] targeted ordinary media rather than a slot.
    #[error("That media is not a template slot.")]
    NotASlot,
    /// A clip-placing command named media no longer in the bin.
    #[error("That media is no longer in the bin.")]
    MediaGone,
    /// A clip-placing command named a track no longer on the timeline.
    #[error("That track no longer exists.")]
    TrackGone,
    /// A first-free-track placement found a timeline with no tracks at all.
    #[error("There are no tracks.")]
    NoTracks,
    /// [`Command::MergeClips`] was refused, for whichever [`why_not_merge`]
    /// reason applied.
    #[error("{reason}")]
    CannotMerge {
        /// The [`why_not_merge`] sentence, verbatim.
        reason: String,
    },
    /// [`Command::RemoveTrack`] would have deleted the last track.
    #[error("A timeline needs at least one track.")]
    LastTrack,
    /// [`Command::RemoveTimeline`] would have deleted the last timeline.
    #[error("A project needs at least one timeline.")]
    LastTimeline,
    /// A number in the command is NaN or infinite. No edit means one, and
    /// one stored would poison every duration and key that touched it.
    #[error("A number in that edit is not finite.")]
    NotANumber,
}

/// Mints ids. Owned by the editor so restored projects advance it past every
/// id a file already uses - the collision class `adoptProject` fixed in the
/// UI is prevented here instead.
#[derive(Clone, Default, Debug)]
pub struct IdMint {
    counter: u64,
}

impl IdMint {
    /// The next fresh id: the prefix ("c", "t", "tl", "m") plus a counter
    /// shared across all prefixes, so no two ids ever share a number.
    pub fn next(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("{prefix}{}", self.counter)
    }

    /// Advances the counter past `id`'s numeric suffix, if it has one.
    pub fn adopt(&mut self, id: &str) {
        let digits: String = id
            .chars()
            .rev()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        if let Ok(value) = digits.parse::<u64>() {
            self.counter = self.counter.max(value);
        }
    }

    /// Adopts every id a restored project uses - media, timelines, tracks,
    /// clips - so nothing minted afterwards can collide with the file.
    pub fn adopt_project(&mut self, project: &Project) {
        for item in &project.media {
            self.adopt(&item.id);
        }
        for timeline in &project.timelines {
            self.adopt(&timeline.id);
            for track in &timeline.tracks {
                self.adopt(&track.id);
            }
            if let Some(styles)=timeline.extra.get(crate::compound::PARENT_STYLES_KEY).and_then(serde_json::Value::as_object){
                for id in styles.keys(){self.adopt(id);}
            }
            for clip in &timeline.clips {
                self.adopt(&clip.id);
                if let Some(group)=crate::drag_edit::group_of(clip){self.adopt(group);}
                for group in crate::drag_edit::group_ancestors(clip){self.adopt(group);}
            }
        }
    }
}

/// A one-line label for a block of text.
fn first_line(content: &str) -> String {
    let line = content
        .lines()
        .find(|candidate| !candidate.trim().is_empty())
        .unwrap_or("Text")
        .trim();
    let label: String = line.chars().take(40).collect();
    if label.is_empty() {
        "Text".to_owned()
    } else {
        label
    }
}

/// "Track 5" from the highest number already in use, not from the count.
/// Only names of the exact shape `"{name} N"` count: a renamed "Timeline 2
/// v10" is somebody's own name, not a number in the sequence.
fn next_numbered(name: &str, existing: impl Iterator<Item = String>) -> String {
    let highest = existing
        .filter_map(|candidate| {
            candidate
                .strip_prefix(name)
                .and_then(|rest| rest.strip_prefix(' '))
                .and_then(|digits| digits.parse::<u64>().ok())
        })
        .max()
        .unwrap_or(0);
    format!("{name} {}", highest + 1)
}

impl Command {
    /// True for a command that changes what the person is looking at, not
    /// the edit: which timeline tab is showing and the order of the tabs.
    /// Saved with the document, never recorded in undo history.
    pub fn is_view_state(&self) -> bool {
        matches!(
            self,
            Command::SelectTimeline { .. } | Command::MoveTimeline { .. }
        )
    }

    /// True when any number in the command is NaN or infinite. JSON cannot
    /// spell one, but a caller in Rust can, and `NaN.clamp()` is NaN: one
    /// stored would poison every duration and key it touched, and the
    /// document reader would only repair it on the next load.
    pub fn has_non_finite(&self) -> bool {
        fn bad(values: impl IntoIterator<Item = f64>) -> bool {
            values.into_iter().any(|value| !value.is_finite())
        }
        fn bad_stroke(stroke: &Stroke) -> bool {
            bad([stroke.size]) || bad(stroke.at) || stroke.points.iter().any(|point| bad(*point))
        }
        fn bad_chain(chain: &[AppliedFilter]) -> bool {
            chain.iter().any(|entry| {
                bad(entry.params.values().copied())
                    || entry
                        .keys
                        .values()
                        .flatten()
                        .any(|key| bad([key.at, key.value]) || bad(key.ease.0))
            })
        }
        match self {
            Command::CopyClips { copies } => copies.iter().any(|c| {
                bad([c.start, c.duration, c.source_start, c.speed, c.scale, c.opacity, c.volume])
                    || bad_chain(&c.filters) || bad_chain(&c.video_effects)
                    || c.keys.iter().any(|k| bad([k.at, k.value]) || bad(k.ease.0))
            }),
            Command::Batch { commands } => commands.iter().any(Command::has_non_finite),
            Command::ProtectCanvasTracks {command,..} | Command::ProtectTrackLocks {command,..} | Command::EditCompoundChildren {command,..} => command.has_non_finite(),
            Command::InsertMedia { time, .. } => bad([*time]),
            Command::CloseTrackGaps { at, .. } => bad(*at),
            Command::AddMedia { item }
            | Command::AddMediaWithProvenance { item, .. }
            | Command::ReplaceMediaFromFile { item, .. }
            | Command::FillSlot { item, .. }
            | Command::ConsolidateClips { item, .. } => bad(item.duration) || bad(item.frame_rate),
            Command::AddClip { start, .. }
            | Command::AddClipAtFirstFree { start, .. }
            | Command::AddClipsInSequence { start, .. } => bad([*start]),
            Command::AddShapeClip {
                start,
                duration,
                style,
                ..
            } => {
                bad([*start])
                    || bad(*duration)
                    || style
                        .iter()
                        .any(|style| bad([style.size, style.stroke_width, style.width, style.height, style.corner_radius]))
            }
            Command::AddTextClip {
                start,
                duration,
                offset_y,
                style,
                ..
            } | Command::AddAuthoredTextClip {
                start,
                duration,
                offset_y,
                style,
                ..
            } => {
                bad([*start])
                    || bad(*duration)
                    || bad(*offset_y)
                    || style.iter().any(|style| {
                        bad([
                            style.font_size,
                            style.font_weight,
                            style.opacity,
                            style.stroke_width,
                            style.line_height,
                            style.tracking,
                            style.word_spacing,
                            style.max_width,
                            style.max_height,
                        ])
                    })
            }
            Command::AddLayerClip {
                start, duration, ..
            } => bad([*start]) || bad(*duration),
            Command::AddHyperFramesClip { start, duration, source_start, speed, .. } =>
                bad([*start, *duration, *source_start, *speed]),
            Command::SetClipSpeedCurve { curve, .. } => bad(curve
                .iter()
                .flatten()
                .flat_map(|point| [point.at, point.speed])),
            Command::SetClipKey {
                at, value, ease, ..
            }
            | Command::SetEffectKey {
                at, value, ease, ..
            } => bad([*at, *value]) || bad(ease.0),
            Command::ClearClipKey { at, .. } | Command::ClearEffectKey { at, .. } => bad([*at]),
            Command::SetClipCutout { cutout, .. } => cutout.as_ref().is_some_and(|cutout| {
                bad([cutout.feather]) || cutout.strokes.iter().any(bad_stroke)
            }),
            Command::AddCutoutStroke { stroke, .. } => bad_stroke(stroke),
            Command::SetClipStabilize { stabilize, .. } => stabilize
                .as_ref()
                .is_some_and(|stabilize| bad([stabilize.smoothness, stabilize.max_zoom])),
            Command::MoveClips { moves } | Command::ScopedMoveClips { moves, .. } => bad(moves.iter().map(|wanted| wanted.start)),
            Command::DragClips {request} => bad(request.moves.iter().map(|wanted|wanted.start)),
            Command::TrimClip { delta, .. } => bad([*delta]),
            Command::SplitClips { time, .. } => bad([*time]),
            Command::FreezeFrame { time, duration, .. } => bad([*time]) || bad(*duration),
            Command::ReplaceClipMedia {
                item, source_start, ..
            } => bad(item.duration) || bad(item.frame_rate) || bad(*source_start),
            Command::ClearGeneratedMotion { expected_keys, .. } =>
                expected_keys.iter().any(|key| bad([key.at, key.value]) || bad(key.ease.0)),
            Command::ApplyGeneratedMotion { expected_keys, keys, canvas_style, .. } => {
                expected_keys.iter().chain(keys).any(|key| bad([key.at, key.value]) || bad(key.ease.0))
                    || canvas_style.as_ref().is_some_and(|(blur, mask)| {
                        bad([*blur]) || mask.as_ref().is_some_and(|m|
                            bad([m.x, m.y, m.width, m.height, m.rotation, m.roundness, m.feather, m.expansion, m.opacity]))
                    })
            }
            Command::UpdateClip { patch, .. } => {
                bad(patch.volume)
                    || bad(patch.fade_in)
                    || bad(patch.fade_out)
                    || bad(patch.opacity)
                    || patch
                        .crop
                        .iter()
                        .flatten()
                        .any(|crop| bad([crop.left, crop.top, crop.right, crop.bottom]))
                    || patch.mask.iter().flatten().any(|mask| {
                        bad([
                            mask.x,
                            mask.y,
                            mask.width,
                            mask.height,
                            mask.rotation,
                            mask.roundness,
                            mask.feather,
                            mask.expansion,
                            mask.opacity,
                        ])
                    })
                    || patch.filters.as_deref().is_some_and(bad_chain)
                    || patch.video_effects.as_deref().is_some_and(bad_chain)
                    || patch
                        .transition_in
                        .iter()
                        .flatten()
                        .any(|tr| bad([tr.duration]) || bad(tr.params.values().copied()))
                    || matches!(
                        patch.background,
                        Some(Some(Background::Blur { amount })) if !amount.is_finite()
                    )
                    || patch.text.iter().flatten().any(|style| {
                        bad([
                            style.font_size,
                            style.font_weight,
                            style.opacity,
                            style.stroke_width,
                            style.line_height,
                            style.tracking,
                            style.word_spacing,
                            style.max_width,
                            style.max_height,
                        ])
                    })
            }
            Command::SetClipSpeed { speed, .. } => bad([*speed]),
            Command::ApplyMusicDucking { duck_gain, attack_seconds, release_seconds, .. } => bad([*duck_gain, *attack_seconds, *release_seconds]),
            Command::ApplySpeechDucking { duck_gain, attack_seconds, release_seconds, threshold_db, minimum_speech_seconds, .. } => bad([*duck_gain, *attack_seconds, *release_seconds, *threshold_db, *minimum_speech_seconds]),
            Command::RetimeCompound { factor, .. } => bad([*factor]),
            Command::SetParentTransition { transition:Some(value), .. } => bad([value.duration])
                || value.intensity.is_some_and(|v|!v.is_finite())
                || bad(value.params.values().copied()),
            Command::FrameClip { at, .. } => bad([*at]),
            Command::SetClipMask { entrance_start_at, entrance_end_at, .. } =>
                bad(entrance_start_at.iter().chain(entrance_end_at.iter()).copied()),
            Command::SetTimelineBackground {
                background: Background::Blur { amount },
                ..
            } => bad([*amount]),
            Command::SetClipTransform {
                scale,
                offset_x,
                offset_y,
                rotation,
                stretch_x,
                stretch_y,
                ..
            } => bad([scale, offset_x, offset_y, rotation, stretch_x, stretch_y]
                .into_iter()
                .flatten()
                .copied()),
            _ => false,
        }
    }
}

/// Assigns `value` into `slot`, reporting whether that changed anything.
/// This is how command arms notice a field being set to the value it already
/// holds - which must count as "nothing happened" ([`Outcome::applied`]
/// false), or the undo history would record phantom edits.
fn assign<T: PartialEq>(slot: &mut T, value: T) -> bool {
    if *slot == value {
        false
    } else {
        *slot = value;
        true
    }
}

/// Applies one command. Errors are [`CommandError`]s, each rendering as a
/// user-meaningful sentence; a command that legitimately does nothing (a
/// no-op rename, an out-of-range split) returns Ok with no created id and
/// [`Outcome::applied`] false.
pub fn apply(
    project: &mut Project,
    mint: &mut IdMint,
    command: Command,
) -> Result<Outcome, CommandError> {
    // Compound scopes already stage their native commands and validate the
    // entire outer timeline. Reconcile again on a private snapshot, then
    // reject any outside transition/companion change before publishing it.
    if let Command::EditCompoundChildren{group_id,..}=&command {
        let group_id=group_id.clone();
        let mut staged=project.clone();
        let mut next=mint.clone();
        let outcome=apply_inner(&mut staged,&mut next,command)?;
        if outcome.applied {
            crate::canvas_preset::reconcile_companions(project,&mut staged);
            clips::reconcile_transition_links(project,&mut staged);
            for c in &project.active().clips{
                if !crate::compound::contains(c,&group_id)&&staged.active().clip(&c.id)!=Some(c.as_ref()){
                    return Err(CommandError::UnsafeEdit{reason:"Compound edit changes an outside transition or companion".into()});
                }
            }
            *project=staged;
            *mint=next;
        }
        return Ok(outcome);
    }
    // Whole-project snapshots share Arcs, so normal edits on Canvas groups
    // can reconcile dependent timing/deletion transactionally at this boundary.
    if project.timelines.iter().any(|t|t.extra.contains_key(crate::compound::PARENT_TRANSITIONS_KEY) || t.clips.iter().any(|c|c.extra.contains_key("canvasOwner") || c.extra.contains_key("canvasOriginal") || c.detached_from.is_some() || c.transition_in.is_some())) {
        let mut staged = project.clone();
        let mut next=mint.clone();
        let outcome = apply_inner(&mut staged,&mut next,command)?;
        if outcome.applied {
            crate::canvas_preset::reconcile_companions(project,&mut staged);
            clips::reconcile_transition_links(project, &mut staged);
            // A surviving sound becomes independent when its parent is deleted.
            // Keep its audio and caption metadata; only release the missing link.
            for timeline in &mut staged.timelines {
                let ids: HashSet<_> = timeline.clips.iter().map(|c| c.id.clone()).collect();
                for clip in Arc::make_mut(timeline).clips_where(|c| c.detached_from.as_ref().is_some_and(|id| !ids.contains(id))) {
                    clip.detached_from = None;
                }
            }
        }
        if outcome.applied {
            *project = staged;
            *mint=next;
        }
        Ok(outcome)
    } else { apply_inner(project,mint,command) }
}

// Only these commands leave clip identities, placement, source timing,
// transition adjacency and Canvas ownership unchanged. Keep structural and mixed
// batches on the original per-command reconciliation path.
fn is_visual_property_edit(command: &Command) -> bool {
    match command {
        // A transition parameter patch does not move the cut or its neighbor.
        Command::UpdateClip { .. }
        | Command::ApplyGeneratedMotion { .. }
        | Command::ClearGeneratedMotion { .. }
        | Command::SetClipTransform { .. }
        | Command::FrameClip { .. }
        | Command::SetClipMask { .. } => true,
        _ => false,
    }
}

// Carry locks into automatic lane choice; all other indirect changes are
// checked against the original locked-lane snapshot by the outer wrapper.
fn apply_with_track_locks(project: &mut Project, mint: &mut IdMint, command: Command, locked: &[String]) -> Result<Outcome, CommandError> {
    match command {
        Command::Batch { commands } => {
            if commands.iter().all(is_visual_property_edit) {
                // The outer lock wrapper still verifies every protected lane.
                return apply(project, mint, Command::Batch { commands });
            }
            let mut staged=project.clone();
            let mut next_mint=mint.clone();
            let mut outcome = Outcome::default();
            for command in commands {
                let next = apply_with_track_locks(&mut staged, &mut next_mint, command, locked)?;
                outcome.applied |= next.applied;
                if next.created_id.is_some() { outcome.created_id = next.created_id; }
            }
            if outcome.applied{*project=staged;*mint=next_mint;}
            Ok(outcome)
        }
        Command::SetCompoundStyle {group_id,style,locked_tracks} => {
            let mut all=locked_tracks;all.extend_from_slice(locked);
            crate::compound::set_parent_style(project,&group_id,style,&all)
        }
        Command::SetCompoundGeometry {group_id,geometry,locked_tracks} => {
            let mut all=locked_tracks;all.extend_from_slice(locked);
            crate::compound::set_parent_geometry(project,&group_id,geometry,&all)
        }
        Command::SetParentTransition {scope_id,outgoing_id,incoming_id,transition,locked_tracks} => {
            let mut all=locked_tracks;all.extend_from_slice(locked);
            crate::compound::set_parent_transition(project,scope_id,outgoing_id,incoming_id,transition,&all)
        }
        Command::RetimeCompound {group_id,factor,locked_tracks} => {
            let mut all=locked_tracks;all.extend_from_slice(locked);
            crate::compound::retime_parent(project,&group_id,factor,&all)
        }
        command @ (Command::AddClipAtFirstFree {..} | Command::AddClipsInSequence {..}
            | Command::AddTextClip {..} | Command::AddAuthoredTextClip {..} | Command::AddShapeClip {..}
            | Command::AddLayerClip {..} | Command::AddHyperFramesClip {..}) =>
            clips::apply_with_locks(project, mint, command, locked),
        command @ (Command::DetachAudio {..} | Command::ExtractAudio {..} | Command::ApplyMusicDucking {..} | Command::ApplySpeechDucking {..} | Command::ClearMusicDucking {..}) => audio::apply_with_locks(project, mint, command, locked),
        Command::EditCompoundChildren{group_id,locked_tracks,command} => {
            let mut all=locked_tracks;all.extend_from_slice(locked);
            apply(project,mint,Command::EditCompoundChildren{group_id,locked_tracks:all,command})
        },
        command => apply(project, mint, command),
    }
}

fn apply_inner(project: &mut Project, mint: &mut IdMint, command: Command) -> Result<Outcome, CommandError> {
    if command.has_non_finite() {
        return Err(CommandError::NotANumber);
    }
    match command {
        Command::SetTransitionSfx { enabled } => {
            let applied = project.transition_sfx_enabled() != enabled;
            if applied {
                project.extra.insert("transitionSfxEnabled".to_owned(), serde_json::Value::Bool(enabled));
            }
            Ok(Outcome { created_id: None, applied })
        }
        Command::Batch { commands } => {
            // All or nothing: apply to a staged copy and commit only a fully
            // successful run, so one bad command cannot leave a half-applied
            // batch behind (and the editor records it as one undo step).
            let mut staged = project.clone();
            let mut next_mint = mint.clone();
            let mut created = None;
            let mut applied = false;
            // Property-only edits cannot change relationships. Reconcile once
            // at the surrounding apply boundary instead of cloning and scanning
            // the entire project for every clip. Structural/mixed edits retain
            // their original per-command semantics and rollback.
            let property_only = commands.iter().all(is_visual_property_edit);
            for command in commands {
                let outcome = if property_only {
                    apply_inner(&mut staged, &mut next_mint, command)?
                } else {
                    apply(&mut staged, &mut next_mint, command)?
                };
                if outcome.created_id.is_some() {
                    created = outcome.created_id;
                }
                applied |= outcome.applied;
            }
            *project = staged;
            *mint = next_mint;
            Ok(Outcome {
                created_id: created,
                applied,
            })
        }

        Command::ProtectTrackLocks { timeline_id, locked_tracks, command } => {
            let mut staged = project.clone();
            let mut next = mint.clone();
            let outcome = apply_with_track_locks(&mut staged, &mut next, *command, &locked_tracks)?;
            // Automatic placement can ripple an owner without directly touching
            // its companion. Reconcile before checking protected lane snapshots.
            if outcome.applied { crate::canvas_preset::reconcile_companions(project, &mut staged); }
            if crate::canvas_preset::protected_tracks_changed(project, &staged, &timeline_id, &locked_tracks) {
                return Err(CommandError::UnsafeEdit { reason: "An affected track is locked; unlock it before editing".into() });
            }
            if outcome.applied{*project = staged;*mint = next;}
            Ok(outcome)
        }
        Command::ProtectCanvasTracks {timeline_id,locked_tracks,command} => {
            let mut staged = project.clone();
            let mut next = mint.clone();
            let outcome = apply(&mut staged,&mut next,*command)?;
            if crate::canvas_preset::protected_tracks_changed(project,&staged,&timeline_id,&locked_tracks) {
                return Err(CommandError::UnsafeEdit {reason:"A linked Canvas layer is on a locked track; unlock it before editing the group".into()});
            }
            if outcome.applied{*project = staged;*mint = next;}
            Ok(outcome)
        }
        Command::ClearCanvasPresets { targets, locked_tracks } =>
            crate::canvas_preset::clear(project, targets, locked_tracks),
        Command::ApplyCanvasPresetConfirmed {config,targets,locked_tracks} =>
            crate::canvas_preset::apply_with_confirmation(project,mint,config,targets,locked_tracks,true),
        Command::DragClips {request} => crate::drag_edit::apply(project,mint,request),
        Command::SetCompoundStyle {group_id,style,locked_tracks} => crate::compound::set_parent_style(project,&group_id,style,&locked_tracks),
        Command::SetCompoundGeometry {group_id,geometry,locked_tracks} => crate::compound::set_parent_geometry(project,&group_id,geometry,&locked_tracks),
        Command::SetParentTransition {scope_id,outgoing_id,incoming_id,transition,locked_tracks} => crate::compound::set_parent_transition(project,scope_id,outgoing_id,incoming_id,transition,&locked_tracks),
        Command::RetimeCompound {group_id,factor,locked_tracks} => crate::compound::retime_parent(project,&group_id,factor,&locked_tracks),
        Command::EditCompoundChildren {group_id,locked_tracks,command} => crate::compound::apply(project,mint,&group_id,&locked_tracks,*command),
        Command::ApplyCanvasPreset { config, targets, locked_tracks } => crate::canvas_preset::apply(project, mint, config, targets, locked_tracks),
        command @ (Command::InsertMedia { .. } | Command::ReplaceMediaInSlot { .. }
            | Command::CloseTrackGaps { .. } | Command::CloseAllTrackGaps { .. } | Command::SetClipGroup { .. } | Command::SetClipGroupCollapsed { .. } | Command::SetNestedClipGroupCollapsed { .. } | Command::SetTimelineMagnetic { .. } | Command::SetGpuCaptionRequest { .. } | Command::SetCaptionPresetSettings { .. } | Command::RegroupCaptions { .. } | Command::SetPlanningProfile { .. } | Command::ImportGpuCaptions { .. } | Command::ScopedMoveClips { .. } | Command::ReplaceMediaFromFile { .. }) => editing::apply(project, mint, command),
        command @ (Command::AddMedia { .. }
        | Command::AddMediaWithProvenance { .. }
        | Command::SetMediaPlaceholder { .. }
        | Command::FillSlot { .. }
        | Command::RemoveMedia { .. }
        | Command::AddFont { .. }
        | Command::RemoveFont { .. }
        | Command::UpdateMediaPath { .. }
        | Command::SetMediaColorRange { .. }) => media::apply(project, mint, command),
        command @ (Command::CopyClips { .. }
        | Command::AddClip { .. }
        | Command::AddClipAtFirstFree { .. }
        | Command::AddClipsInSequence { .. }
        | Command::AddTextClip { .. }
        | Command::AddAuthoredTextClip { .. }
        | Command::AddShapeClip { .. }
        | Command::AddLayerClip { .. }
        | Command::AddHyperFramesClip { .. }
        | Command::MoveClips { .. }
        | Command::TrimClip { .. }
        | Command::SplitClips { .. }
        | Command::FreezeFrame { .. }
        | Command::ReplaceClipMedia { .. }
        | Command::SetClipEnhanced { .. }
        | Command::MergeClips { .. }
        | Command::ConsolidateClips { .. }
        | Command::RemoveClips { .. }) => clips::apply(project, mint, command),
        command @ (Command::ApplyGeneratedMotion { .. } | Command::ClearGeneratedMotion { .. } | Command::UpdateClip { .. }
        | Command::SetClipSpeed { .. }
        | Command::SetClipCutout { .. }
        | Command::AddCutoutStroke { .. }
        | Command::SetClipStabilize { .. }
        | Command::SetClipKey { .. }
        | Command::ClearClipKey { .. }
        | Command::ClearClipKeys { .. }
        | Command::SetEffectKey { .. }
        | Command::ClearEffectKey { .. }
        | Command::ClearEffectKeys { .. }
        | Command::SetClipSpeedCurve { .. }
        | Command::SetClipTransform { .. }
        | Command::FrameClip { .. }
        | Command::SetClipMask { .. }) => properties::apply(project, mint, command),
        command @ (Command::DetachAudio { .. } | Command::ExtractAudio { .. } | Command::ReattachAudio { .. } | Command::ApplyMusicDucking { .. } | Command::ApplySpeechDucking { .. } | Command::ClearMusicDucking { .. }) => {
            audio::apply(project, mint, command)
        }
        command @ (Command::AddTrack { .. }
        | Command::RemoveTrack { .. }
        | Command::RemoveEmptyTrack { .. }
        | Command::SetTrackFlag { .. }) => tracks::apply(project, mint, command),
        command @ (Command::AddTimeline
        | Command::SetTimelineVideo { .. }
        | Command::SetTimelineBackground { .. }
        | Command::RemoveTimeline { .. }
        | Command::RenameTimeline { .. }
        | Command::SelectTimeline { .. }
        | Command::MoveTimeline { .. }) => timelines::apply(project, mint, command),
    }
}

#[cfg(test)]
mod bulk_property_reconciliation_tests {
    use super::*;

    #[test]
    fn failed_structural_batch_restores_id_mint() {
        let mut project = Project::new();
        for (id, start) in [("c1", 0.0), ("c2", 2.0)] {
            project.active_mut().clips.push(Arc::new(Clip::blank(
                id, "T1", ClipKind::Image, "still", start, 2.0,
            )));
        }
        let mut mint = IdMint::default();
        mint.adopt_project(&project);
        let before = project.clone();
        let mut expected = mint.clone();
        let ids = vec!["c1".to_owned(), "c2".to_owned()];
        let command = Command::Batch { commands: vec![
            Command::SetClipGroup { clip_ids: ids.clone(), locked_tracks: vec![], grouped: true },
            Command::SetClipGroupCollapsed { clip_ids: ids, locked_tracks: vec!["T1".into()], collapsed: true },
        ] };
        assert!(apply(&mut project, &mut mint, command).is_err());
        assert_eq!(project, before);
        assert_eq!(mint.next("g"), expected.next("g"));
    }

    #[test]
    fn property_batch_matches_sequential_reconciliation_and_rejects_invalid_patch() {
        let mut before = Project::new();
        for i in 0..4 {
            let mut clip = Clip::blank(
                format!("c{i}"), "T1", ClipKind::Image, "image",
                f64::from(i) * 3.0, 3.0,
            );
            // Exercise the reconciliation boundary even without a Canvas preset.
            if i == 0 { clip.detached_from = Some("missing-parent".into()); }
            before.active_mut().clips.push(Arc::new(clip));
        }
        let commands: Vec<_> = (0..4).map(|i| Command::UpdateClip {
            clip_id: format!("c{i}"),
            patch: ClipPatch { opacity: Some(0.5), ..Default::default() },
        }).collect();
        let mut sequential = before.clone();
        let mut batch = before;
        let mut mint = IdMint::default();
        for command in commands.clone() {
            apply(&mut sequential, &mut mint, command).unwrap();
        }
        apply(&mut batch, &mut mint, Command::Batch { commands: commands.clone() }).unwrap();
        assert_eq!(sequential.active().clips, batch.active().clips);

        let snapshot = batch.clone();
        let mut invalid = commands;
        invalid.push(Command::UpdateClip {
            clip_id: "c0".into(),
            patch: ClipPatch { opacity: Some(f64::NAN), ..Default::default() },
        });
        assert!(apply(&mut batch, &mut mint, Command::Batch { commands: invalid }).is_err());
        assert_eq!(snapshot.active().clips, batch.active().clips);
    }
}
