// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! The monitor: the frame at the playhead, one request at a time.
//!
//! The pane owns the picture, the busy and wanted flags that serialise
//! requests, the quality tier per timeline, and the worker that draws a
//! frame. What goes into the frame - the flattened clips with their
//! titles, a look being auditioned, a cutout being painted - is the
//! controller's to say, and the pane asks it for that list. A request
//! while one is out waits for it, and the newest wins; a frame that
//! could not be drawn says so once per project and then stops repeating
//! itself.
//!
//! The stage's gestures - pressing, dragging and releasing a picture on
//! the monitor - are not here: one [`crate::studio::Gesture`] spans the
//! stage and the lanes, so they live with the timeline's.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use concat_core::animate::{Animation, Ease, Key, Track};
use concat_core::timeline::Transform;
use concat_host::preview::FrameSpec;
use concat_project::model::Project;

use crate::host::{spawn_detached, spawn_frame};
use crate::i18n::tf;
use crate::panes::Msg;
use crate::studio::Studio;

/// Everything that can happen to the monitor.
pub enum MonitorMsg {
    /// The frame at the playhead is wanted.
    Request,
    /// The worker is done: a frame, or why not.
    Frame(Result<Picture, String>, FrameSpec),
    /// The quality picker: 0 full, 1 half, 2 quarter.
    QualityChanged(i32),
    /// A project opened: the monitor starts clean and may complain again.
    Opened,
    /// A project-local HyperFrames source changed while the monitor was paused.
    WorkspaceChanged,
    /// The project closed: nothing to show.
    Closed,
}

impl std::fmt::Debug for MonitorMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Request => write!(f, "Request"),
            Self::Frame(result, spec) => write!(
                f,
                "Frame({}, {spec:?})",
                match result {
                    Ok(Picture::Sources(_)) => "sources".to_owned(),
                    Ok(Picture::Pixels(_, w, h)) => format!("{w}x{h} pixels"),
                    Err(error) => format!("error {error:?}"),
                }
            ),
            Self::QualityChanged(index) => write!(f, "QualityChanged({index})"),
            Self::Opened => write!(f, "Opened"),
            Self::WorkspaceChanged => write!(f, "WorkspaceChanged"),
            Self::Closed => write!(f, "Closed"),
        }
    }
}

/// A monitor frame on its way to the window.
pub enum Picture {
    /// Decoded and placed, waiting to be drawn on the window's own device -
    /// which happens back on this thread, never on the worker that decoded
    /// it. See `Monitor::texture_of`.
    Sources(concat_export::PreviewSources),
    /// Raw RGBA, to be uploaded.
    Pixels(Vec<u8>, u32, u32),
}

/// The monitor's state.
struct HyperFramesWatch {
    roots: Vec<String>,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub struct MonitorPane {
    /// The last frame drawn.
    pub image: slint::Image,
    hyperframes_watch: Option<HyperFramesWatch>,
    busy: bool,
    wanted: bool,
    /// Said once per project: a monitor that cannot decode says so, and
    /// then stops repeating itself.
    failed: bool,
    /// 0 Full, 1 Half, 2 Quarter of the output size, by timeline id. Kept
    /// per timeline because the cost it trades against is the timeline's
    /// frame - a 4K cut wants the quarter setting that a 1080p cut beside
    /// it does not - and the trade is the window's, not the document's,
    /// so it is remembered here and not saved.
    quality: HashMap<String, usize>,
    /// When the request out now was sent.
    asked: Option<std::time::Instant>,
    /// How the frames of the current playback arrived.
    cadence: Cadence,
}

/// How smoothly a playback's frames reached the monitor: one line in the
/// log when it stops, so a stutter is a number and not an impression.
#[derive(Default, Debug, PartialEq)]
struct Cadence {
    shown: u32,
    /// Frames showing the same timeline frame as the one before.
    repeated: u32,
    /// Timeline frames that passed without ever being shown.
    skipped: u32,
    /// The longest a request waited for its frame.
    worst: std::time::Duration,
    last: Option<i64>,
}

impl Cadence {
    /// Counts a frame of the timeline frame `index` that took `wait`.
    fn count(&mut self, index: i64, wait: std::time::Duration) {
        self.shown += 1;
        self.worst = self.worst.max(wait);
        match self.last {
            Some(last) if index == last => self.repeated += 1,
            Some(last) if index > last + 1 => {
                self.skipped += u32::try_from(index - last - 1).unwrap_or(u32::MAX);
            }
            _ => {}
        }
        self.last = Some(index);
    }

    /// Logs what was counted and starts over.
    fn report(&mut self, fps: f64) {
        if self.shown > 0 {
            log::info!(
                "playback: {} frames shown at {fps:.3} fps, {} repeated, {} skipped, \
                 worst wait {} ms",
                self.shown,
                self.repeated,
                self.skipped,
                self.worst.as_millis(),
            );
        }
        *self = Self::default();
    }
}

impl MonitorPane {
    fn stop_hyperframes_watch(&mut self) {
        if let Some(watch) = self.hyperframes_watch.take() {
            watch.cancel.store(false, Ordering::Release);
        }
    }

    /// Keeps a single project-local watcher alive while a HyperFrames source
    /// is on the timeline. Its baseline is taken on the frame worker before
    /// capture, so edits made while paused request a fresh monitor frame.
    fn prepare_hyperframes_watch(
        &mut self,
        clips: &[concat_export::ExportClip],
    ) -> Option<(Vec<String>, Arc<AtomicBool>)> {
        let mut roots = clips
            .iter()
            .filter_map(|clip| {
                let workspace = clip.path.strip_prefix("hyperframes://")?;
                Path::new(workspace).parent().map(|root| root.to_string_lossy().into_owned())
            })
            .collect::<Vec<_>>();
        roots.sort();
        roots.dedup();
        if roots.is_empty() {
            self.stop_hyperframes_watch();
            return None;
        }
        if self.hyperframes_watch.as_ref().is_some_and(|watch| {
            watch.roots == roots && watch.cancel.load(Ordering::Acquire)
        }) {
            return None;
        }
        self.stop_hyperframes_watch();
        let cancel = Arc::new(AtomicBool::new(true));
        self.hyperframes_watch = Some(HyperFramesWatch {
            roots: roots.clone(),
            cancel: Arc::clone(&cancel),
        });
        Some((roots, cancel))
    }

    /// Applies one message. The studio is the rest of the window; while
    /// this runs the studio's copy of the pane is a blank it must not read.
    pub fn update(&mut self, msg: MonitorMsg, studio: &mut Studio) {
        match msg {
            MonitorMsg::Request => self.request(studio),
            MonitorMsg::Frame(result, spec) => {
                self.busy = false;
                let fps = studio.project().active().video.rate();
                let wait = self.asked.take().map(|at| at.elapsed()).unwrap_or_default();
                if spec.moving && result.is_ok() {
                    self.cadence
                        .count((spec.time * fps + 1e-6).floor() as i64, wait);
                } else if !spec.moving {
                    self.cadence.report(fps);
                }
                let picture = match result {
                    // Drawn here and not on the worker: this is the event
                    // loop, the one thread the window's renderer submits
                    // from, and a second thread submitting beside it hangs
                    // the GPU - see `Monitor::texture_of`.
                    Ok(Picture::Sources(sources)) => studio
                        .host
                        .monitor
                        .texture_of(&sources, spec)
                        .and_then(|texture| {
                            slint::Image::try_from(texture)
                                .map_err(|error| format!("preview texture: {error}"))
                        }),
                    Ok(Picture::Pixels(bytes, width, height)) => {
                        let buffer =
                            slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                                &bytes, width, height,
                            );
                        Ok(slint::Image::from_rgba8(buffer))
                    }
                    Err(error) => Err(error),
                };
                match picture {
                    Ok(image) => self.image = image,
                    Err(error) => {
                        log::warn!("preview: {error}");
                        if !self.failed {
                            self.failed = true;
                            studio.notify(&tf("monitor.previewFailed", &[&error]), true);
                        }
                    }
                }
                if self.wanted {
                    self.request(studio);
                }
            }
            MonitorMsg::QualityChanged(index) => {
                let id = studio.project().active_timeline_id.clone();
                self.quality.insert(id, (index.max(0) as usize).min(2));
                self.request(studio);
            }
            MonitorMsg::Opened => {
                self.stop_hyperframes_watch();
                self.failed = false;
            }
            MonitorMsg::WorkspaceChanged => {
                self.stop_hyperframes_watch();
                self.request(studio);
            }
            MonitorMsg::Closed => {
                self.stop_hyperframes_watch();
                self.image = slint::Image::default();
            }
        }
    }

    /// The quality tier for the project's active timeline: 0 full, 1
    /// half, 2 quarter. Half until chosen.
    pub fn quality_of(&self, project: &Project) -> usize {
        self.quality
            .get(&project.active_timeline_id)
            .copied()
            .unwrap_or(1)
    }

    /// The frame's size at a quality tier: the output scaled, rounded to
    /// even dimensions, never smaller than two pixels a side.
    pub fn frame_size(quality: usize, (width, height): (u32, u32)) -> (u32, u32) {
        let scale = match quality {
            0 => 1.0,
            1 => 0.5,
            _ => 0.25,
        };
        let side = |px: u32| ((f64::from(px) * scale).round() as u32).max(2) & !1;
        (side(width), side(height))
    }

    /// Asks the engine for the frame at the playhead - or under the pointer,
    /// while the preview axis has it - one at a time.
    fn request(&mut self, studio: &mut Studio) {
        if studio.on_start || studio.session.is_none() {
            return;
        }
        if self.busy {
            self.wanted = true;
            return;
        }
        let (width, height) =
            Self::frame_size(self.quality_of(studio.project()), studio.output_size());
        let Some((clips, settings)) = studio.preview_clips() else {
            return;
        };
        let quality = self.quality_of(studio.project());
        let spec = FrameSpec {
            time: f64::from(studio.preview_time()),
            width,
            height,
            moving: studio.playing || studio.source.as_ref().is_some_and(|source| source.playing),
            // Playback reads the proxies at Half and Quarter; Full plays
            // the files themselves, or Full would be the proxy blurred up.
            // With proxies off in Settings it plays the files at every
            // quality, a proxy left from before included.
            proxy: studio.prefs.proxies
                && (studio.playing || studio.source.as_ref().is_some_and(|source| source.playing))
                && quality > 0,
            color_space: studio.project().active().video.color_space,
        };
        if !studio.playing {
            self.cadence.report(studio.project().active().video.rate());
        }
        let hyperframes_clips = clips.iter()
            .filter(|clip| clip.path.starts_with("hyperframes://"))
            .cloned()
            .collect::<Vec<_>>();
        let hyperframes_watch = self.prepare_hyperframes_watch(&hyperframes_clips);
        let base_clips = if hyperframes_clips.is_empty() {
            Arc::clone(&clips)
        } else {
            Arc::new(clips.iter()
                .filter(|clip| !clip.path.starts_with("hyperframes://"))
                .cloned()
                .collect())
        };
        let monitor = studio.host.monitor.clone();
        self.busy = true;
        self.wanted = false;
        self.asked = Some(std::time::Instant::now());
        spawn_frame(
            move || {
                if let Some((roots, cancel)) = hyperframes_watch {
                    let baseline = roots
                        .iter()
                        .filter_map(|root| {
                            concat_mcp::hyperframes_preview_revision(root)
                                .ok()
                                .map(|revision| (root.clone(), revision))
                        })
                        .collect::<HashMap<_, _>>();
                    if baseline.is_empty() {
                        cancel.store(false, Ordering::Release);
                    } else {
                        let _ = std::thread::spawn(move || {
                            while cancel.load(Ordering::Acquire) {
                                std::thread::sleep(Duration::from_millis(500));
                                if !cancel.load(Ordering::Acquire) {
                                    break;
                                }
                                let changed_roots = baseline
                                    .iter()
                                    .filter_map(|(root, previous)| {
                                        match concat_mcp::hyperframes_preview_revision(root) {
                                            Ok(current) if current == *previous => None,
                                            _ => Some(root.clone()),
                                        }
                                    })
                                    .collect::<Vec<_>>();
                                if !changed_roots.is_empty() {
                                    for root in &changed_roots {
                                        concat_mcp::hyperframes_preview_invalidate(root);
                                    }
                                    cancel.store(false, Ordering::Release);
                                    crate::host::spawn_in_project(
                                        || (),
                                        |studio, _, _, _| {
                                            studio.handle(Msg::Monitor(MonitorMsg::WorkspaceChanged));
                                        },
                                    );
                                    break;
                                }
                            }
                        });
                    }
                }
                // On the window's device the frame stays a texture; without
                // one it comes back as pixels and is uploaded here.
                let frame = if !hyperframes_clips.is_empty() {
                    monitor.frame_sources(Arc::clone(&base_clips), &settings, spec).and_then(|mut sources| {
                        for clip in &hyperframes_clips {
                            if clip.hidden || spec.time < clip.start || spec.time >= clip.start + clip.duration {
                                continue;
                            }
                            let Some(workspace) = clip.path.strip_prefix("hyperframes://") else { continue; };
                            let Some(project_root) = Path::new(workspace).parent() else {
                                return Err("HyperFrames workspace has no project root".to_owned());
                            };
                            let source_time = hyperframes_source_time(clip, spec.time);
                            let png = concat_mcp::hyperframes_preview_frame(
                                &project_root.to_string_lossy(),
                                source_time,
                                width,
                                height,
                                serde_json::Value::Null,
                            ).map_err(|error| error.to_string())?;
                            let mut overlay = image::load_from_memory(&png)
                                .map_err(|error| format!("HyperFrames PNG decode: {error}"))?
                                .to_rgba8();
                            if overlay.dimensions() != (width, height) {
                                overlay = image::imageops::resize(
                                    &overlay, width, height, image::imageops::FilterType::Lanczos3
                                );
                            }
                            let frame = concat_core::frame::Frame::from_rgba(
                                width, height, overlay.into_raw()
                            ).ok_or_else(|| "HyperFrames PNG did not match the monitor dimensions".to_owned())?;
                            let (transform, animated_opacity) = hyperframes_transform(clip, spec.time);
                            let elapsed = (spec.time - clip.start).clamp(0.0, clip.duration.max(0.0));
                            let mut opacity = clip.opacity.clamp(0.0, 1.0)
                                * f64::from(animated_opacity);
                            if clip.video_fade_in > 0.0 {
                                opacity *= (elapsed / clip.video_fade_in).clamp(0.0, 1.0);
                            }
                            let mut layer = concat_render::PlannedLayer::picture(
                                concat_render::detached_clip(),
                                Arc::new(frame),
                            );
                            layer.track = clip.track;
                            layer.transform = transform;
                            layer.flip_h = clip.flip_h;
                            layer.flip_v = clip.flip_v;
                            layer.opacity = opacity.clamp(0.0, 1.0) as f32;
                            sources.add_external_layer(layer)?;
                        }
                        if monitor.has_gpu() {
                            Ok(Picture::Sources(sources))
                        } else {
                            sources.pixels().map(|bytes| Picture::Pixels(bytes, width, height))
                        }
                    })
                } else if monitor.has_gpu() {
                    monitor
                        .frame_sources(Arc::clone(&base_clips), &settings, spec)
                        .map(Picture::Sources)
                } else {
                    monitor
                        .frame(Arc::clone(&base_clips), &settings, spec)
                        .map(|bytes| Picture::Pixels(bytes, width, height))
                };
                // Decode-ahead for whatever comes next, on a worker of its
                // own, so the frame goes to the window without waiting for
                // it and the next frame can start meanwhile. Playing, the
                // full window ahead: the scheduler adds only the frames it
                // has not queued yet, so asking for all of them each frame
                // costs nothing and keeps a slow decode from catching up
                // with the playhead.
                {
                    let monitor = monitor.clone();
                    let settings = settings.clone();
                    let ahead = if spec.moving {
                        concat_media::prefetch::AHEAD
                    } else {
                        2
                    };
                    spawn_detached(move || monitor.prefetch(base_clips, &settings, spec, ahead));
                }
                frame
            },
            move |studio, _, _, result| {
                studio.handle(Msg::Monitor(MonitorMsg::Frame(result, spec)));
            },
        );
    }
}

fn hyperframes_transform(
    clip: &concat_export::ExportClip,
    timeline_time: f64,
) -> (Transform, f32) {
    // Match the engine's clip-local animation clock and easing rather than
    // approximating keyframes in the browser.
    let fraction = if clip.duration.is_finite() && clip.duration > 0.0 && timeline_time.is_finite() {
        ((timeline_time - clip.start) / clip.duration).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let mut scale = Vec::new();
    let mut offset_x = Vec::new();
    let mut offset_y = Vec::new();
    let mut rotation = Vec::new();
    let mut opacity = Vec::new();
    for key in &clip.animation {
        let sampled = Key {
            at: key.at,
            value: key.value,
            ease: Ease::new(key.ease[0], key.ease[1], key.ease[2], key.ease[3]),
        };
        match key.property.as_str() {
            "scale" => scale.push(sampled),
            "offsetX" => offset_x.push(sampled),
            "offsetY" => offset_y.push(sampled),
            "rotation" => rotation.push(sampled),
            "opacity" => opacity.push(sampled),
            _ => {}
        }
    }

    let animation = Animation {
        scale: Track::new(scale),
        offset_x: Track::new(offset_x),
        offset_y: Track::new(offset_y),
        rotation: Track::new(rotation),
        opacity: Track::new(opacity),
        ..Animation::default()
    };
    let transform = animation.transform_at(
        Transform {
            scale: clip.scale,
            offset_x: clip.offset_x,
            offset_y: clip.offset_y,
            rotation: clip.rotation,
            stretch_x: clip.stretch_x,
            stretch_y: clip.stretch_y,
        },
        fraction,
    );
    (transform, animation.opacity_at(1.0, fraction))
}

fn hyperframes_source_time(clip: &concat_export::ExportClip, timeline_time: f64) -> f64 {
    let elapsed = (timeline_time - clip.start).clamp(0.0, clip.duration.max(0.0));
    if clip.speed_curve.is_empty() || clip.duration <= 0.0 {
        return clip.source_start + elapsed * clip.speed;
    }
    let fraction = (elapsed / clip.duration).clamp(0.0, 1.0);
    let mut points = clip.speed_curve.clone();
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    let speed_at = |at: f64| -> f64 {
        let Some(first) = points.first() else { return clip.speed; };
        if at <= first.0 { return first.1; }
        for pair in points.windows(2) {
            let (a_at, a_speed) = pair[0];
            let (b_at, b_speed) = pair[1];
            if at <= b_at {
                let span = (b_at - a_at).max(f64::EPSILON);
                let mix = ((at - a_at) / span).clamp(0.0, 1.0);
                return a_speed + (b_speed - a_speed) * mix;
            }
        }
        points.last().map(|point| point.1).unwrap_or(clip.speed)
    };
    let mut cursor = 0.0;
    let mut consumed = 0.0;
    while cursor < fraction {
        let next = points.iter().map(|point| point.0)
            .filter(|at| *at > cursor + 1e-9)
            .fold(fraction, f64::min)
            .min(fraction);
        let from_speed = speed_at(cursor);
        let to_speed = speed_at(next);
        consumed += (from_speed + to_speed) * 0.5 * (next - cursor);
        if next <= cursor { break; }
        cursor = next;
    }
    clip.source_start + clip.duration * consumed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_even_sided_and_never_vanishes() {
        assert_eq!(MonitorPane::frame_size(0, (1920, 1080)), (1920, 1080));
        assert_eq!(MonitorPane::frame_size(1, (1920, 1080)), (960, 540));
        assert_eq!(MonitorPane::frame_size(2, (1920, 1080)), (480, 270));
        // An odd output at half is rounded to even, as the encoder and the
        // chroma planes need.
        assert_eq!(MonitorPane::frame_size(1, (1001, 1001)), (500, 500));
        // Nothing gets smaller than two pixels a side, whatever the tier.
        assert_eq!(MonitorPane::frame_size(2, (1, 1)), (2, 2));
        assert_eq!(MonitorPane::frame_size(2, (0, 0)), (2, 2));
        // A tier past the picker's three is the smallest one.
        assert_eq!(MonitorPane::frame_size(9, (400, 400)), (100, 100));
    }

    #[test]
    fn a_cadence_counts_repeats_and_gaps() {
        let ms = std::time::Duration::from_millis;
        let mut cadence = Cadence::default();
        for (index, wait) in [(0, 10), (1, 12), (1, 40), (4, 8)] {
            cadence.count(index, ms(wait));
        }
        assert_eq!(cadence.shown, 4);
        assert_eq!(cadence.repeated, 1);
        assert_eq!(cadence.skipped, 2, "frames 2 and 3 never came");
        assert_eq!(cadence.worst, ms(40));
        cadence.report(30.0);
        assert_eq!(cadence, Cadence::default(), "a report starts over");
    }

    #[test]
    fn quality_is_half_until_chosen_and_kept_per_timeline() {
        let mut pane = MonitorPane::default();
        let mut project = Project {
            active_timeline_id: "a".to_owned(),
            ..Project::default()
        };
        assert_eq!(pane.quality_of(&project), 1);
        pane.quality.insert("a".to_owned(), 2);
        assert_eq!(pane.quality_of(&project), 2);
        project.active_timeline_id = "b".to_owned();
        assert_eq!(pane.quality_of(&project), 1, "another timeline has its own");
    }
}
