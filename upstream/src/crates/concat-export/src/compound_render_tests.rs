// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! End-to-end regression coverage for compound parent transitions.
//! These tests deliberately exercise the same compositor path used by the
//! monitor and exporter, with in-memory pictures so the result is repeatable.

use super::{
    CompoundPaths, ParentTransitionSpec, PreviewSources, TransitionSpan, composite_treated,
    resolve_compound_frame,
};
use concat_core::{
    frame::{Frame, Signal},
    time::{FrameRate, Rational},
    timeline::{Clip, MediaRef, Timeline, Track, TrackKind},
};
use concat_project::{
    compound::{CompoundRenderSpec, CompoundStyle},
    model::{AppliedFilter, ClipMask, MaskShape},
};
use concat_render::{FramePlan, PlannedLayer, WgpuCompositor};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

struct Fixture {
    plan: FramePlan,
    paths: CompoundPaths,
    surface_ids: HashMap<concat_core::timeline::ClipId, String>,
    transition: TransitionSpan,
}

fn solid(rgba: [u8; 4]) -> Arc<Frame> {
    let mut frame = Frame::transparent(16, 16);
    frame.fill(rgba);
    Arc::new(frame)
}

fn glyph(rgba: [u8; 4], left: u32, top: u32) -> Arc<Frame> {
    let mut frame = Frame::transparent(16, 16);
    for y in top..top + 3 {
        for x in left..left + 3 {
            frame.set_pixel(x, y, rgba);
        }
    }
    Arc::new(frame)
}

fn fixture(outer_style: CompoundStyle) -> Fixture {
    let mut ids = Timeline::new(16, 16, FrameRate::THIRTY);
    let out_background_track = ids.add_track(Track::new("outgoing picture", TrackKind::Video));
    let out_title_track = ids.add_track(Track::new("outgoing title", TrackKind::Video));
    let in_background_track = ids.add_track(Track::new("incoming picture", TrackKind::Video));
    let in_title_track = ids.add_track(Track::new("incoming title", TrackKind::Video));

    let out_background_id = ids
        .add_clip(
            out_background_track,
            Clip::new(
                MediaRef::new("outgoing-background"),
                Rational::ZERO,
                Rational::from_int(4),
            ),
        )
        .expect("outgoing background identity");
    let out_title_id = ids
        .add_clip(
            out_title_track,
            Clip::new(
                MediaRef::new("outgoing-title"),
                Rational::ZERO,
                Rational::from_int(4),
            ),
        )
        .expect("outgoing title identity");
    let in_background_id = ids
        .add_clip(
            in_background_track,
            Clip::new(
                MediaRef::new("incoming-background"),
                Rational::ZERO,
                Rational::from_int(4),
            ),
        )
        .expect("incoming background identity");
    let in_title_id = ids
        .add_clip(
            in_title_track,
            Clip::new(
                MediaRef::new("incoming-title"),
                Rational::ZERO,
                Rational::from_int(4),
            ),
        )
        .expect("incoming title identity");

    // The transition holds extend only the endpoint groups. The common
    // outer group retains its original authored window and animation clock.
    let outer = CompoundRenderSpec {
        id: "outer".into(),
        origin: 0.0,
        duration: 4.0,
        track: 2,
        style: outer_style,
    };
    let outgoing_group = CompoundRenderSpec {
        id: "outgoing-group".into(),
        origin: 0.0,
        duration: 2.5,
        track: 2,
        style: CompoundStyle::default(),
    };
    let incoming_group = CompoundRenderSpec {
        id: "incoming-group".into(),
        origin: 1.5,
        duration: 2.5,
        track: 2,
        style: CompoundStyle::default(),
    };
    let outgoing_path = vec![outer.clone(), outgoing_group];
    let incoming_path = vec![outer, incoming_group];
    let paths = HashMap::from([
        (out_background_id, outgoing_path.clone()),
        (out_title_id, outgoing_path),
        (in_background_id, incoming_path.clone()),
        (in_title_id, incoming_path),
    ]);
    let surface_ids = HashMap::from([
        (out_background_id, "outgoing-background".to_owned()),
        (out_title_id, "outgoing-title".to_owned()),
        (in_background_id, "incoming-background".to_owned()),
        (in_title_id, "incoming-title".to_owned()),
    ]);

    let mut out_background = PlannedLayer::picture(out_background_id, solid([255, 0, 0, 255]));
    out_background.track = 0;
    out_background.clip_start = Rational::ZERO;
    let mut out_title = PlannedLayer::picture(out_title_id, glyph([255, 255, 0, 255], 3, 3));
    out_title.track = 1;
    out_title.clip_start = Rational::ZERO;
    let mut in_background = PlannedLayer::picture(in_background_id, solid([0, 0, 255, 255]));
    in_background.track = 2;
    in_background.clip_start = Rational::new(3, 2);
    let mut in_title = PlannedLayer::picture(in_title_id, glyph([0, 255, 255, 255], 10, 10));
    in_title.track = 3;
    in_title.clip_start = Rational::new(3, 2);

    let plan = FramePlan {
        time: Rational::from_int(2),
        width: 16,
        height: 16,
        layers: vec![out_background, out_title, in_background, in_title],
        treatments: Vec::new(),
        output: Signal::Sdr,
    };
    let boundary = ParentTransitionSpec {
        timing: Default::default(),
        scope_id: Some("outer".into()),
        outgoing_id: "outgoing-group".into(),
        incoming_id: "incoming-group".into(),
        outgoing_group: true,
        incoming_group: true,
        seam: 2.0,
        track: 1,
        id: "concat.cross-dissolve".into(),
        duration: 1.0,
        params: BTreeMap::new(),
    };
    let transition = TransitionSpan {
        timing: Default::default(),
        start: Rational::new(3, 2),
        end: Rational::new(5, 2),
        to_track: 3,
        compound: true,
        id: "concat.cross-dissolve".into(),
        params: BTreeMap::new(),
        parent_boundary: Some(boundary),
    };
    Fixture {
        plan,
        paths,
        surface_ids,
        transition,
    }
}

fn gpu() -> Option<WgpuCompositor> {
    let compositor = WgpuCompositor::new();
    if compositor.is_none() {
        assert!(
            std::env::var_os("CONCAT_REQUIRE_GPU").is_none(),
            "CONCAT_REQUIRE_GPU is set and no GPU adapter is usable"
        );
        eprintln!("no usable GPU adapter; skipping compound composition test");
    }
    compositor
}

fn preview_and_export(fixture: &Fixture) -> Option<(Frame, Frame)> {
    let mut compositor = gpu()?;
    let frame_duration = Rational::new(1, 30);
    let sources = PreviewSources {
        plan: fixture.plan.clone(),
        compound_paths: fixture.paths.clone(),
        treatments: Vec::new(),
        transitions: vec![fixture.transition.clone()],
        surface_ids: fixture.surface_ids.clone(),
        external_sources: HashMap::new(),
        frame_duration,
        temporal_frame: None,
    };
    let preview = sources
        .try_composite(&mut compositor)
        .expect("preview compound composition");

    // This is the export preparation path, including its clock offset. Zero
    // keeps the synthetic frame directly comparable with the paused monitor.
    let (export_plan, treatments, root, _scoped) = resolve_compound_frame(
        &mut compositor,
        &fixture.plan,
        &fixture.paths,
        &fixture.surface_ids,
        &[],
        &[fixture.transition.clone()],
        Rational::ZERO,
        frame_duration,
    )
    .expect("export compound composition plan");
    let export = composite_treated(&mut compositor, export_plan, &treatments, &root);
    Some((preview, export))
}

fn assert_frame_parity(preview: &Frame, export: &Frame) {
    assert_eq!(preview.pixels().len(), export.pixels().len());
    for (index, (a, b)) in preview
        .pixels()
        .chunks_exact(4)
        .zip(export.pixels().chunks_exact(4))
        .enumerate()
    {
        for channel in 0..4 {
            let difference = (i32::from(a[channel]) - i32::from(b[channel])).abs();
            assert!(
                difference <= 1,
                "pixel {index} channel {channel}: preview {a:?}, export {b:?}"
            );
        }
    }
}

#[test]
fn nested_parent_boundary_transition_composites_rasterized_titles_and_matches_export() {
    let fixture = fixture(CompoundStyle::default());
    let Some((preview, export)) = preview_and_export(&fixture) else {
        return;
    };
    assert_frame_parity(&preview, &export);

    let background = preview.pixel(8, 8).expect("background pixel");
    assert!(
        background[0] > 100 && background[2] > 100 && background[1] < 12,
        "the two nested group backgrounds must cross-dissolve: {background:?}"
    );
    let outgoing_title = preview.pixel(4, 4).expect("outgoing title pixel");
    assert!(
        outgoing_title[1] > 100,
        "the rasterized outgoing title must remain in its group surface: {outgoing_title:?}"
    );
    let incoming_title = preview.pixel(11, 11).expect("incoming title pixel");
    assert!(
        incoming_title[1] > 100,
        "the rasterized incoming title must remain in its group surface: {incoming_title:?}"
    );
}

#[test]
fn parent_colour_effect_and_feathered_mask_survive_preview_and_export() {
    let mut style = CompoundStyle::default();
    style.effects.push(AppliedFilter::new("concat.mono"));
    let mut mask = ClipMask::of(MaskShape::Circle);
    mask.feather = 0.3;
    style.mask = Some(mask);

    let fixture = fixture(style);
    let Some((preview, export)) = preview_and_export(&fixture) else {
        return;
    };
    assert_frame_parity(&preview, &export);

    let centre = preview.pixel(8, 8).expect("masked centre");
    assert!(
        centre[0] > 0
            && (i32::from(centre[0]) - i32::from(centre[1])).abs() <= 2
            && (i32::from(centre[1]) - i32::from(centre[2])).abs() <= 2,
        "the parent colour adjustment must apply to the composed surface: {centre:?}"
    );

    let edge = (10..16)
        .filter_map(|x| preview.pixel(x, 8))
        .find(|pixel| pixel[0] > 0 && pixel[0] < centre[0].saturating_sub(4))
        .expect("a feathered parent-mask edge between full coverage and transparent");
    assert!(
        (i32::from(edge[0]) - i32::from(edge[1])).abs() <= 2
            && (i32::from(edge[1]) - i32::from(edge[2])).abs() <= 2,
        "feathered edge retains the parent colour treatment: {edge:?}"
    );
    let outside = preview.pixel(0, 0).expect("outside mask");
    assert_eq!(
        &outside[..3],
        &[0, 0, 0],
        "the mask must remove the outer surface"
    );
}
