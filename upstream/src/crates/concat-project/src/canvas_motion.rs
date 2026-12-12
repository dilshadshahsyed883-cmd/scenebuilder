// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canvas motion is baked into the same editable native keys used by both renderers.
//! Backdrop and caption/badge layers are intentionally independent of these keys.
#![allow(missing_docs)]
use crate::Command;
use crate::model::{Background, Clip, ClipKey, KeyEase, KeyProperty};
use crate::motion_preset::PresetError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanvasMotionPreset {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    CenterPop,
    ZoomLeft,
    ZoomCenter,
    ZoomRight,
    ReverseCorner,
    SlideLeft,
    SlideRight,
    SlideTop,
    SlideBottom,
    Diagonal,
    SpringSettle,
    Documentary,
    FadeScale,
    Alternating,
    BreathingLoop,
    InHoldOut,
    FocusJourney,
    OrbitIn,
    SpiralZoom,
    SCurveGlide,
    BoomerangReturn,
    PushPullZoom,
    FloatingLoop,
    EdgeSweep,
    ArcDrift,
    PinballJourney,
    CornerRelay,
    StaircaseMotion,
    WaveSurf,
    MagneticDock,
    RailSwitch,
    SlowPushIn,
    GentlePan,
    PullOut,
}
impl CanvasMotionPreset {
    pub const ALL: [Self; 35] = [
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
        Self::CenterPop,
        Self::ZoomLeft,
        Self::ZoomCenter,
        Self::ZoomRight,
        Self::ReverseCorner,
        Self::SlideLeft,
        Self::SlideRight,
        Self::SlideTop,
        Self::SlideBottom,
        Self::Diagonal,
        Self::SpringSettle,
        Self::Documentary,
        Self::FadeScale,
        Self::Alternating,
        Self::BreathingLoop,
        Self::InHoldOut,
        Self::FocusJourney,
        Self::OrbitIn,
        Self::SpiralZoom,
        Self::SCurveGlide,
        Self::BoomerangReturn,
        Self::PushPullZoom,
        Self::FloatingLoop,
        Self::EdgeSweep,
        Self::ArcDrift,
        Self::PinballJourney,
        Self::CornerRelay,
        Self::StaircaseMotion,
        Self::WaveSurf,
        Self::MagneticDock,
        Self::RailSwitch,
    ];
    /// Camera moves exposed in the unified Animations tab, not the legacy Canvas shelf.
    pub const ANIMATION_ONLY: [Self; 3] = [Self::SlowPushIn, Self::GentlePan, Self::PullOut];

    pub fn from_index(index: i32) -> Option<Self> {
        let index = usize::try_from(index).ok()?;
        Self::ALL.get(index).copied().or_else(|| {
            index.checked_sub(Self::ALL.len())
                .and_then(|extra| Self::ANIMATION_ONLY.get(extra).copied())
        })
    }
    pub const fn id(self) -> &'static str {
        match self {
            Self::TopLeft => "canvas-motion.top-left",
            Self::TopRight => "canvas-motion.top-right",
            Self::BottomLeft => "canvas-motion.bottom-left",
            Self::BottomRight => "canvas-motion.bottom-right",
            Self::CenterPop => "canvas-motion.center-pop",
            Self::ZoomLeft => "canvas-motion.zoom-left",
            Self::ZoomCenter => "canvas-motion.zoom-center",
            Self::ZoomRight => "canvas-motion.zoom-right",
            Self::ReverseCorner => "canvas-motion.reverse-corner",
            Self::SlideLeft => "canvas-motion.slide-left",
            Self::SlideRight => "canvas-motion.slide-right",
            Self::SlideTop => "canvas-motion.slide-top",
            Self::SlideBottom => "canvas-motion.slide-bottom",
            Self::Diagonal => "canvas-motion.diagonal",
            Self::SpringSettle => "canvas-motion.spring-settle",
            Self::Documentary => "canvas-motion.documentary",
            Self::FadeScale => "canvas-motion.fade-scale",
            Self::Alternating => "canvas-motion.alternating",
            Self::BreathingLoop => "canvas-motion.breathing-loop",
            Self::InHoldOut => "canvas-motion.in-hold-out",
            Self::FocusJourney => "canvas-motion.focus-journey",
            Self::OrbitIn => "canvas-motion.orbit-in",
            Self::SpiralZoom => "canvas-motion.spiral-zoom",
            Self::SCurveGlide => "canvas-motion.s-curve-glide",
            Self::BoomerangReturn => "canvas-motion.boomerang-return",
            Self::PushPullZoom => "canvas-motion.push-pull-zoom",
            Self::FloatingLoop => "canvas-motion.floating-loop",
            Self::EdgeSweep => "canvas-motion.edge-sweep",
            Self::ArcDrift => "canvas-motion.arc-drift",
            Self::PinballJourney => "canvas-motion.pinball-journey",
            Self::CornerRelay => "canvas-motion.corner-relay",
            Self::StaircaseMotion => "canvas-motion.staircase-motion",
            Self::WaveSurf => "canvas-motion.wave-surf",
            Self::MagneticDock => "canvas-motion.magnetic-dock",
            Self::RailSwitch => "canvas-motion.rail-switch",
            Self::SlowPushIn => "canvas-motion.slow-push-in",
            Self::GentlePan => "canvas-motion.gentle-pan",
            Self::PullOut => "canvas-motion.pull-out",
        }
    }
    pub fn anchors(self, seed: u64) -> ([f64; 2], [f64; 2]) {
        match self {
            Self::TopLeft | Self::ReverseCorner => ([-0.32, -0.32], [0.0, 0.0]),
            Self::TopRight => ([0.32, -0.32], [0.0, 0.0]),
            Self::BottomLeft => ([-0.32, 0.32], [0.0, 0.0]),
            Self::BottomRight => ([0.32, 0.32], [0.0, 0.0]),
            Self::ZoomLeft => ([-0.32, 0.0], [-0.04, 0.0]),
            Self::ZoomRight => ([0.32, 0.0], [0.04, 0.0]),
            Self::SlideLeft => ([-0.38, 0.0], [0.0, 0.0]),
            Self::SlideRight => ([0.38, 0.0], [0.0, 0.0]),
            Self::SlideTop => ([0.0, -0.38], [0.0, 0.0]),
            Self::SlideBottom => ([0.0, 0.38], [0.0, 0.0]),
            Self::Diagonal => ([-0.32, -0.32], [0.04, 0.04]),
            Self::Documentary => ([-0.03, 0.0], [0.03, 0.0]),
            Self::GentlePan => ([-0.015, 0.0], [0.015, 0.0]),
            Self::FocusJourney => ([-0.32, 0.0], [0.32, 0.0]),
            Self::SpringSettle => ([-0.18, 0.04], [0.0, 0.0]),
            // A boomerang must actually leave its launch point before
            // returning. The shared center scale peak is independent.
            Self::BoomerangReturn => ([-0.3, -0.12], [0.3, 0.18]),
            Self::Alternating => {
                if seed.is_multiple_of(2) {
                    ([-0.32, -0.32], [0.0, 0.0])
                } else {
                    ([0.32, 0.32], [0.0, 0.0])
                }
            }
            _ => ([0.0, 0.0], [0.0, 0.0]),
        }
    }

    /// Sample each clip independently over its playable trimmed timeline
    /// duration. Auto Fit never uses the original media file's length.
    /// All presets use the same start/peak/end scale envelope while retaining
    /// their own spatial trajectories and opacity character.
    pub fn keys(
        self,
        clip: &Clip,
        frame: f64,
        controls: CanvasMotionControls,
    ) -> Result<Vec<ClipKey>, PresetError> {
        self.keys_impl(clip, frame, controls, None, false, false, 1.0)
    }

    /// Reproduce the immutable v1 compact recipe, including its original timing.
    pub(crate) fn keys_legacy_recipe(
        self, clip: &Clip, frame: f64, controls: CanvasMotionControls,
    ) -> Result<Vec<ClipKey>, PresetError> {
        self.keys_impl(clip, frame, controls, None, true, false, 1.0)
    }

    /// Independent Smart Motion: scale is relative to the existing content
    /// transform, and the background, mask and fixed Canvas viewport are not
    /// changed. The legacy inset motion path remains byte-for-byte compatible.
    pub fn smart_keys(
        self,
        clip: &Clip,
        frame: f64,
        controls: CanvasMotionControls,
    ) -> Result<Vec<ClipKey>, PresetError> {
        self.smart_keys_with(clip, frame, controls, SmartMotionExtra::default())
    }

    pub fn smart_keys_with(self, clip:&Clip, frame:f64, controls:CanvasMotionControls, extra:SmartMotionExtra)->Result<Vec<ClipKey>,PresetError>{
        self.keys_impl(clip,frame,controls,Some(extra),false,false,1.0)
    }

    /// Unconstrained primitive for unified choreography. Coverage is solved once
    /// for the complete sequence, rather than clipping this path at each pose.
    pub(crate) fn curve_keys(self, clip:&Clip, frame:f64, controls:CanvasMotionControls, aspect:f64)->Result<Vec<ClipKey>,PresetError>{
        self.keys_impl(clip,frame,controls,Some(SmartMotionExtra::default()),false,true,aspect)
    }

    fn keys_impl(
        self,
        clip: &Clip,
        frame: f64,
        controls: CanvasMotionControls,
        extra: Option<SmartMotionExtra>,
        legacy_recipe: bool,
        primitive: bool,
        path_aspect: f64,
    ) -> Result<Vec<ClipKey>, PresetError> {
        let independent=extra.is_some();
        if extra.is_some_and(|v|!v.valid()){return Err(PresetError::NoChange);}
        if extra.is_some_and(|v|v.rotation_degrees!=0.0) && clip.is_keyed(KeyProperty::Rotation){return Err(PresetError::AlreadyKeyed);}
        if !clip.kind.is_visual() {
            return Err(PresetError::NeedsPicture);
        }
        if !clip.duration.is_finite() || !frame.is_finite() || frame <= 0.0
            || clip.duration < frame * 2.0
        {
            return Err(PresetError::TooShort);
        }
        if [
            KeyProperty::Scale, KeyProperty::OffsetX,
            KeyProperty::OffsetY, KeyProperty::Opacity,
        ].iter().any(|property| clip.is_keyed(*property)) {
            return Err(PresetError::AlreadyKeyed);
        }
        let valid = if independent { controls.valid_smart() } else { controls.valid() };
        if !valid {
            return Err(PresetError::NoChange);
        }
        let last = (clip.duration / frame - 1e-9).ceil() - 1.0;
        // A genuine start / middle / end envelope needs three visible
        // frames. Two frames cannot contain all three distinct checkpoints.
        if !last.is_finite() || last < 2.0 || last > i32::MAX as f64 {
            return Err(PresetError::TooShort);
        }
        // Auto Fit is exactly the clip's visible start to last frame. Manual
        // Duration may complete early; the remaining clip holds final values.
        let delay = if controls.auto_fit { 0.0 } else {
            (controls.delay_seconds / frame).round().clamp(0.0, last - 1.0)
        };
        let end = if controls.auto_fit { last } else {
            (delay + (controls.duration_seconds / frame).round().max(1.0)).min(last)
        };
        if end - delay < 2.0 {
            return Err(PresetError::TooShort);
        }
        let peak_frame = (delay + (end - delay) * controls.peak_time).round();
        let peak_frame = if legacy_recipe { peak_frame.clamp(delay, end) }
            else { peak_frame.clamp(delay + 1.0, end - 1.0) };
        let (mut from, mut to) = self.anchors(controls.seed);
        if let Some(value) = controls.start_anchor { from = value; }
        if let Some(value) = controls.end_anchor { to = value; }
        if matches!(self, Self::BreathingLoop | Self::FloatingLoop | Self::PushPullZoom) {
            from = [0.0, 0.0];
            to = [0.0, 0.0];
        }
        let samples = if matches!(self, Self::BreathingLoop | Self::FloatingLoop
            | Self::PinballJourney | Self::WaveSurf | Self::SpiralZoom) { 240 } else { 96 };
        // Independent IN/OUT can contain two five-channel motions; keep
        // both phases within the existing 2048-key native contract.
        let samples=if independent{samples.min(190)}else{samples};
        let steps = ((end - delay) as usize).min(samples).max(1);
        let mut frames: Vec<f64> = (0..=steps)
            .map(|i| (delay + i as f64 * (end - delay) / steps as f64).round())
            .collect();
        frames.extend([0.0, delay, peak_frame, end, last]);
        let in_hold_out = if self == Self::InHoldOut {
            let active = end - delay;
            let mut entry = if controls.auto_fit {
                (active * 0.25).round().max(1.0)
            } else { (controls.entry_seconds / frame).round().max(1.0) };
            let mut exit = if controls.auto_fit {
                (active * 0.25).round().max(1.0)
            } else { (controls.exit_seconds / frame).round().max(1.0) };
            // Fit both phases into the available visible frame interval.
            // Keep at least one frame for each, preserving their relative duration.
            if !legacy_recipe && entry + exit > active {
                entry = (active * (entry / (entry + exit))).round().clamp(1.0, active - 1.0);
                exit = active - entry;
            }
            let exit_at = if controls.auto_fit || controls.hold_seconds == 0.0 {
                (end - exit).max(delay + entry)
            } else {
                (delay + entry + (controls.hold_seconds / frame).round())
                    .min(end - exit)
            };
            frames.extend([delay + entry, exit_at, (exit_at + exit).min(end)]);
            Some((entry, exit, exit_at))
        } else { None };
        frames.sort_by(f64::total_cmp);
        frames.dedup();
        let ease = |u: f64| -> f64 {
            let u = u.clamp(0.0, 1.0);
            if let Some(extra)=extra {
                let ease=match extra.easing {
                    1=>Some(KeyEase::IN),
                    2=>Some(KeyEase::OUT),
                    3=>Some(KeyEase::IN_OUT),
                    7=>Some(KeyEase(extra.bezier)),
                    _=>None,
                };
                if let Some(ease)=ease{return concat_core::animate::Ease::from(ease).apply(u).clamp(0.0,1.0);}
                if (4..=6).contains(&extra.easing){
                    if u==0.0||u==1.0{return u;}
                    // Sample bounded timing profiles into the existing native
                    // keys, not a new renderer or interpolation format.
                    let q=match extra.easing{
                        4=>{let n=7.5625;let d=2.75;
                            if u<1.0/d{n*u*u}else if u<2.0/d{let t=u-1.5/d;n*t*t+0.75}
                            else if u<2.5/d{let t=u-2.25/d;n*t*t+0.9375}
                            else{let t=u-2.625/d;n*t*t+0.984375}},
                        5=>1.0-crate::motion_math::spring(u,1.0,0.0,4.0,std::f64::consts::TAU*2.5)
                            *(1.0-crate::motion_math::smootherstep(u)),
                        _=>1.0-crate::motion_math::spring(u,1.0,0.0,3.0,std::f64::consts::TAU*1.5)
                            *(1.0-crate::motion_math::smootherstep(u)),
                    };
                    // Spring/elastic timing must be allowed past the target.
                    // The supported transform bounds are applied to the pose,
                    // not used to erase characteristic easing overshoot.
                    return q;
                }
            }
            match controls.easing {
                MotionEasing::Linear => u,
                MotionEasing::Smooth => u * u * (3.0 - 2.0 * u),
                MotionEasing::Cinematic => crate::motion_math::smootherstep(u),
            }
        };
        let mut keys = Vec::with_capacity(frames.len() * if extra.is_some_and(|v|v.rotation_degrees!=0.0){5}else{4});
        for f in frames {
            let u = ((f - delay) / (end - delay)).clamp(0.0, 1.0);
            let peak = ((peak_frame - delay) / (end - delay)).clamp(0.01, 0.99);
            let (start, finish, leg) = if u <= peak {
                (controls.start_scale, controls.middle_scale, ease(u / peak))
            } else {
                (controls.middle_scale, controls.end_scale,
                    ease((u - peak) / (1.0 - peak)))
            };
            let mut scale = if primitive { crate::motion_math::log_lerp(start,finish,leg) }
                else { start + (finish - start) * leg };
            if primitive && matches!(self,Self::ZoomLeft|Self::ZoomCenter|Self::ZoomRight|Self::Documentary|Self::FadeScale){
                // A continuous camera push has no artificial stop at the
                // inspector's middle checkpoint.
                scale=crate::motion_math::log_lerp(controls.start_scale,controls.end_scale,ease(u));
            }
            // Fade supplemental impulses into/out of their checkpoints.
            // Keep the original motion through the middle of each leg.
            let gate=crate::motion_math::smootherstep;
            let checkpoint_gate=|q:f64|gate(q/0.15)*gate((1.0-q)/0.15);
            if self == Self::CenterPop {
                // A fast impulse followed by a softer settle, unlike the
                // ordinary centered Zoom. The pulse is zero at checkpoints.
                let q = if u <= peak { u / peak }
                    else { (u - peak) / (1.0 - peak) };
                scale += (if primitive { controls.strength } else { 1.0 }) * if u <= peak {
                    0.10 * (std::f64::consts::PI * q).sin() * (1.0 - q)*checkpoint_gate(q)
                } else {
                    0.035 * (2.0 * std::f64::consts::PI * q).sin() * (1.0 - q)*checkpoint_gate(q)
                };
            } else if self == Self::SpringSettle {
                // The spring has a damped overshoot/return, not a second copy
                // of centered Zoom; both endpoints and the peak are exact.
                let q = if u <= peak { u / peak }
                    else { (u - peak) / (1.0 - peak) };
                scale += (if primitive { controls.strength } else { 1.0 }) * 0.075 * (3.0 * std::f64::consts::PI * q).sin()
                    * (-2.0 * q).exp() * (1.0 - q)*checkpoint_gate(q);
            } else if self == Self::PushPullZoom {
                // Alternating inward/outward impulse within each leg. The
                // universal Start/Peak/End values remain intact.
                let q = if u <= peak { u / peak }
                    else { (u - peak) / (1.0 - peak) };
                scale += (if primitive { controls.strength } else { 1.0 }) * 0.075 * (2.0 * std::f64::consts::PI * q).sin()
                    * (std::f64::consts::PI * q).sin()*checkpoint_gate(q);
            }
            if self == Self::BreathingLoop {
                // Exactly zero supplemental pulse at start, peak and end.
                // The integer wave count makes restarts repeat-safe.
                let cycles = ((clip.duration * controls.speed
                    / controls.duration_seconds).round() as i32).clamp(1, 12) as f64;
                let wave = (std::f64::consts::TAU * cycles * u).sin().powi(2);
                let envelope = u * (1.0 - u) * (u - peak).abs()
                    * gate((u-peak).abs()/0.1);
                scale += 0.12 * controls.strength * wave * envelope;
            }
            if primitive && self==Self::CenterPop && u<0.18{
                scale *= (-0.04*controls.strength*(std::f64::consts::PI*u/0.18).sin().powi(2)).exp();
            }
            scale = if primitive { scale.clamp(0.5,2.0) }
                else if independent { scale.clamp(1.0, 2.0) } else { scale.clamp(0.05, 1.0) };
            let reverse = controls.reverse ^ (self == Self::ReverseCorner);
            let path_time = if reverse { 1.0 - u } else { u };
            // Speed changes trajectory cadence but never shortens Auto Fit or
            // moves the scale peak. Both path endpoints remain deterministic.
            let t = ease(if primitive { path_time } else { path_time.powf(1.0 / controls.speed) });
            let interpolate = |a: [f64;2], b: [f64;2], q: f64| -> [f64;2] {
                [a[0] + (b[0] - a[0]) * q, a[1] + (b[1] - a[1]) * q]
            };
            let path_at = |t:f64| match self {
                Self::OrbitIn => {
                    let radius = 0.3 * (1.0 - t);
                    [radius * (1.5 * std::f64::consts::PI * t).cos(),
                        radius * (1.5 * std::f64::consts::PI * t).sin()]
                }
                Self::SpiralZoom => {
                    let angle = 3.0 * std::f64::consts::PI * t;
                    [0.32 * (1.0 - t) * angle.cos(),
                        0.32 * (1.0 - t) * angle.sin()]
                }
                Self::SCurveGlide => [-0.3 + 0.6 * t,
                    0.2 * (2.0 * t - 1.0) * (std::f64::consts::PI * t).sin()],
                Self::BoomerangReturn => {
                    let reach = 1.0 - (2.0 * t - 1.0).abs();
                    interpolate(from, to, ease(reach))
                }
                Self::PushPullZoom => [0.0, 0.0],
                Self::FloatingLoop => {
                    let cycles = if primitive { (clip.duration/3.0).clamp(0.2,2.0) }
                        else { (controls.speed * 2.0).round().clamp(1.0, 5.0) };
                    [0.12 * (std::f64::consts::TAU * cycles * t).sin(),
                        0.06 * ((std::f64::consts::TAU * cycles * t).cos() - 1.0)]
                }
                Self::EdgeSweep => [-0.38 + 0.76 * t, 0.0],
                Self::ArcDrift => [-0.3 + 0.6 * t,
                    -0.22 * (std::f64::consts::PI * t).sin()],
                Self::PinballJourney => {
                    let spots = [[-0.3,-0.25],[0.3,0.25],[-0.3,0.25],[0.0,0.0]];
                    let leg = t * 3.0;
                    let n = (leg.floor() as usize).min(spots.len()-2);
                    interpolate(spots[n], spots[n+1], ease(leg - n as f64))
                }
                Self::CornerRelay => {
                    let spots = [[-0.3,-0.3],[0.3,-0.3],[0.3,0.3],[-0.3,0.3],[0.0,0.0]];
                    let leg = t * 4.0;
                    let n = (leg.floor() as usize).min(spots.len()-2);
                    interpolate(spots[n], spots[n+1], ease(leg - n as f64))
                }
                Self::StaircaseMotion => {
                    let q = t * 6.0;
                    let step = (q.floor() as i32).min(5);
                    let next = ease(((q - step as f64) / 0.75).clamp(0.0,1.0));
                    let x = -0.3 + ((step + 1) / 2) as f64 * 0.2
                        + if step % 2 == 0 { 0.2 * next } else { 0.0 };
                    let y = -0.3 + (step / 2) as f64 * 0.2
                        + if step % 2 != 0 { 0.2 * next } else { 0.0 };
                    [x.min(0.3),y.min(0.3)]
                }
                Self::WaveSurf => [-0.35 + 0.7 * t,
                    0.15 * (4.0 * std::f64::consts::PI * t).sin()],
                Self::MagneticDock => {
                    let x = if t < 0.25 { 0.32 * ease(t / 0.25) }
                        else if t < 0.6 { 0.32 }
                        else { 0.32 * (1.0 - ease((t-0.6)/0.4)) };
                    [x, 0.0]
                }
                Self::RailSwitch => [-0.34 + 0.68 * t,
                    -0.22 + 0.44 * ease(((t - 0.42) / 0.16).clamp(0.0,1.0))],
                Self::FocusJourney => {
                    let hold = if controls.auto_fit {
                        (controls.focus_hold_seconds / clip.duration).clamp(0.0, 0.8)
                    } else {
                        (controls.focus_hold_seconds / controls.duration_seconds).clamp(0.0, 0.8)
                    };
                    let span = (1.0 - hold) / 2.0;
                    if t < span {
                        interpolate(from, controls.focus_middle, ease(t / span))
                    } else if t < span + hold {
                        controls.focus_middle
                    } else {
                        interpolate(controls.focus_middle, to, ease((t - span - hold)/span))
                    }
                }
                Self::Alternating => {
                    let base = interpolate(from, to, t);
                    [base[0] + 0.08 * (2.0 * std::f64::consts::PI * t).sin() * (1.0-t),
                        base[1] + 0.04 * (4.0 * std::f64::consts::PI * t).sin() * (1.0-t)]
                }
                Self::SpringSettle => {
                    let damp = (0.5 / controls.intensity).clamp(0.2, 0.95);
                    let decay=12.0*damp;
                    let frequency=12.0*(1.0-damp*damp).sqrt();
                    let residual=crate::motion_math::spring(t,1.0,0.0,decay,frequency);
                    // The spring begins at rest. Fade only the residual
                    // with pinned derivatives instead of snapping at t=1.
                    let settle=crate::motion_math::smootherstep(t);
                    let spring=1.0-residual*(1.0-settle);
                    interpolate(from, to, spring)
                }
                _ => interpolate(from, to, t),
            };
            let t = if primitive && matches!(self, Self::SCurveGlide|Self::ArcDrift|Self::OrbitIn|Self::SpiralZoom|Self::WaveSurf) {
                // Offset X is measured in output widths and Y in heights.
                // Measure physical screen distance, not square normalized
                // coordinates, when equalizing speed along curved paths.
                crate::motion_math::arc_parameter(|q|{
                    let [x,y]=path_at(q);
                    [x*path_aspect,y]
                },t)
            } else { t };
            let path = path_at(t);
            let (scale, x, y) = if independent {
                // Retain the authored baseline (e.g. video scale 130%, Y +9).
                // Conservative zoom-derived travel budget; exact crop coverage
                // remains dependent on source aspect and the fixed viewport.
                let base = clip.scale.clamp(crate::model::ranges::MIN_SCALE, crate::model::ranges::MAX_SCALE);
                let target = (base * scale).clamp(crate::model::ranges::MIN_SCALE, crate::model::ranges::MAX_SCALE);
                let room = ((target / base - 1.0) / 2.0).max(0.0);
                let limit = crate::model::ranges::MAX_OFFSET;
                let travel = |v:f64| if primitive { v } else { v.clamp(-room,room) };
                (target,
                    (clip.offset_x + travel(path[0] * controls.strength)).clamp(-limit, limit),
                    (clip.offset_y + travel(path[1] * controls.strength)).clamp(-limit, limit))
            } else {
                let room = (1.0 - scale) / 2.0;
                (scale, (path[0] * controls.strength).clamp(-room, room),
                    (path[1] * controls.strength).clamp(-room, room))
            };
            let opacity = if self == Self::FadeScale {
                clip.opacity * ease(u)
            } else if let Some((entry, exit, exit_at)) = in_hold_out {
                clip.opacity * ease((f - delay) / entry)
                    * (1.0 - ease((f - exit_at) / exit))
            } else { clip.opacity };
            if let Some(extra)=extra.filter(|v|v.rotation_degrees!=0.0){
                let tilt=if u<=peak{ease(u/peak)}else{1.0-ease((u-peak)/(1.0-peak))};
                keys.push(ClipKey{property:KeyProperty::Rotation,at:f*frame/clip.duration,
                    value:(clip.rotation+extra.rotation_degrees*tilt).clamp(-360.0,360.0),ease:KeyEase::LINEAR});
            }
            for (property, value) in [
                (KeyProperty::Scale, scale),
                (KeyProperty::OffsetX, x),
                (KeyProperty::OffsetY, y),
                (KeyProperty::Opacity, opacity),
            ] {
                keys.push(ClipKey {
                    property, at: f * frame / clip.duration,
                    value, ease: KeyEase::LINEAR,
                });
            }
        }
        let mut canonical = clip.clone();
        canonical.keys = keys;
        canonical.sort_keys();
        Ok(canonical.keys)
    }
    /// Build an undoable independent native animation. Keep a separate stable
    /// ownership namespace so Canvas layout changes do not delete Smart Motion.
    /// Legacy styled Canvas motion must be resolved explicitly before switching.
    pub fn smart_command(
        self,
        clip: &Clip,
        frame: f64,
        controls: CanvasMotionControls,
    ) -> Result<Command, PresetError> {
        self.smart_command_with(clip,frame,controls,SmartMotionExtra::default())
    }

    pub fn smart_command_with(self,clip:&Clip,frame:f64,controls:CanvasMotionControls,extra:SmartMotionExtra)->Result<Command,PresetError>{
        if clip.extra.contains_key("canvasOwner")
            || crate::motion_preset::generated_ownership(clip).is_some_and(|owned| owned.style.is_some())
        {
            return Err(PresetError::AlreadyKeyed);
        }
        let base = crate::motion_preset::preset_base(clip, std::iter::empty())
            .ok_or(PresetError::AlreadyKeyed)?;
        let keys = self.smart_keys_with(&base, frame, controls,extra)?;
        Ok(Command::ApplyGeneratedMotion {
            clip_id: clip.id.clone(),
            expected_keys: clip.keys.clone(),
            keys,
            preset: self.id().replacen("canvas-motion.", "smart-motion.", 1),
            canvas_style: None,
            recipe: Some(serde_json::json!({"version": 1, "mode": "independent", "frame": frame, "controls": controls,"extra":extra})),
        })
    }

    pub fn command(
        self,
        clip: &Clip,
        frame: f64,
        controls: CanvasMotionControls,
    ) -> Result<Command, PresetError> {
        let keys = self.keys(clip, frame, controls)?;
        let mut commands: Vec<_> = keys
            .into_iter()
            .map(|k| Command::SetClipKey {
                clip_id: clip.id.clone(),
                property: k.property,
                at: k.at,
                value: k.value,
                ease: k.ease,
            })
            .collect();
        commands.push(Command::UpdateClip {
            clip_id: clip.id.clone(),
            patch: crate::commands::ClipPatch {
                background: Some(Some(Background::Blur {
                    amount: controls.blur,
                })),
                ..Default::default()
            },
        });
        Ok(Command::Batch { commands })
    }
}
/// Additional independent-motion controls; legacy Canvas recipes are unchanged.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default,deny_unknown_fields)]
pub struct SmartMotionExtra {
    /// Relative peak tilt in degrees; returns to the authored rotation.
    pub rotation_degrees:f64,
    /// 0 = existing; 1–3 cubic; 4–6 bounce/elastic/spring; 7 custom cubic.
    pub easing:u8,
    pub bezier:[f64;4],
}
impl Default for SmartMotionExtra{
    fn default()->Self{Self{rotation_degrees:0.0,easing:0,bezier:[0.42,0.0,0.58,1.0]}}
}
impl SmartMotionExtra {
    pub fn valid(self)->bool{self.rotation_degrees.is_finite()&&(-45.0..=45.0).contains(&self.rotation_degrees)&&self.easing<=7
        && self.bezier.iter().all(|v|v.is_finite()&&(0.0..=1.0).contains(v))}
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MotionEasing {
    Linear,
    Smooth,
    Cinematic,
}
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct CanvasMotionControls {
    pub start_scale: f64,
    /// Shared three-checkpoint scale curve, independent of spatial trajectory.
    #[serde(default = "default_middle_scale")]
    pub middle_scale: f64,
    /// Relative progress for the peak, between 20% and 80%.
    #[serde(default = "default_peak_time")]
    pub peak_time: f64,
    /// Default: scale the active duration to each visible timeline clip.
    #[serde(default = "default_auto_fit")]
    pub auto_fit: bool,
    pub end_scale: f64,
    pub duration_seconds: f64,
    pub entry_seconds: f64,
    /// Zero means automatically hold until exit begins near the clip end.
    pub hold_seconds: f64,
    pub exit_seconds: f64,
    pub focus_middle: [f64; 2],
    pub focus_hold_seconds: f64,
    pub delay_seconds: f64,
    pub speed: f64,
    pub strength: f64,
    pub intensity: f64,
    pub blur: f64,
    pub reverse: bool,
    pub start_anchor: Option<[f64; 2]>,
    pub end_anchor: Option<[f64; 2]>,
    pub easing: MotionEasing,
    pub seed: u64,
}
fn default_middle_scale() -> f64 { 1.0 }
fn default_peak_time() -> f64 { 0.5 }
fn default_auto_fit() -> bool { true }

impl Default for CanvasMotionControls {
    fn default() -> Self {
        Self {
            start_scale: 0.90,
            middle_scale: 1.0,
            peak_time: 0.5,
            auto_fit: true,
            end_scale: 0.90,
            duration_seconds: 3.0,
            entry_seconds: 0.5,
            hold_seconds: 0.0,
            exit_seconds: 0.5,
            focus_middle: [0.0, 0.0],
            focus_hold_seconds: 0.5,
            delay_seconds: 0.0,
            speed: 1.0,
            strength: 1.0,
            intensity: 1.0,
            blur: 0.65,
            reverse: false,
            start_anchor: None,
            end_anchor: None,
            easing: MotionEasing::Smooth,
            seed: 0,
        }
    }
}
impl CanvasMotionControls {
    /// Defaults for independent motion, relative to the existing clip scale.
    pub fn smart_defaults() -> Self {
        Self { start_scale: 1.0, middle_scale: 1.12, end_scale: 1.04,
            strength: 0.65, ..Self::default() }
    }

    /// Reuse all legacy validation except the independent zoom envelope.
    pub fn valid_smart(self) -> bool {
        [self.start_scale, self.middle_scale, self.end_scale].into_iter()
            .all(|v| v.is_finite() && (1.0..=2.0).contains(&v))
            && Self { start_scale: 1.0, middle_scale: 1.0, end_scale: 1.0, ..self }.valid()
    }

    pub fn valid(self) -> bool {
        // Older saved values below the new inspector's 40% floor remain
        // loadable rather than being silently discarded on upgrade.
        [self.start_scale, self.end_scale]
            .iter()
            .all(|v| v.is_finite() && (0.05..=1.0).contains(v))
            && self.middle_scale.is_finite()
            && (0.5..=1.0).contains(&self.middle_scale)
            && self.peak_time.is_finite()
            && (0.2..=0.8).contains(&self.peak_time)
            && self.duration_seconds.is_finite()
            && self.duration_seconds > 0.0
            && self.duration_seconds <= 3600.0
            && [self.entry_seconds, self.exit_seconds].iter()
                .all(|v| v.is_finite() && *v > 0.0 && *v <= 3600.0)
            && self.hold_seconds.is_finite()
            && (0.0..=3600.0).contains(&self.hold_seconds)
            && self.focus_hold_seconds.is_finite()
            && (0.0..=3600.0).contains(&self.focus_hold_seconds)
            && self.focus_middle.into_iter()
                .all(|v| v.is_finite() && (-0.45..=0.45).contains(&v))
            && self.delay_seconds.is_finite()
            && self.delay_seconds >= 0.0
            && self.delay_seconds <= 3600.0
            && self.speed.is_finite()
            && (0.25..=3.0).contains(&self.speed)
            && self.strength.is_finite()
            && (0.0..=2.0).contains(&self.strength)
            && self.intensity.is_finite()
            && (0.2..=2.0).contains(&self.intensity)
            && self.blur.is_finite()
            && (0.0..=1.0).contains(&self.blur)
            && [self.start_anchor, self.end_anchor]
                .into_iter()
                .flatten()
                .flatten()
                .all(|v| v.is_finite() && (-0.45..=0.45).contains(&v))
    }
}

/// Full-source rounded rectangle in the native mask's shorter-side units.
/// Very wide/tall sources exceeding the native mask limits remain unmasked.
pub fn rounded_mask(width: u32, height: u32, radius: f64) -> Option<crate::model::ClipMask> {
    use crate::model::{ClipMask, MaskShape};
    if width == 0 || height == 0 || !radius.is_finite() || !(0.0..=0.2).contains(&radius) {
        return None;
    }
    let short = f64::from(width.min(height));
    let w = f64::from(width) / short;
    let h = f64::from(height) / short;
    if w > ClipMask::MAX_SIZE || h > ClipMask::MAX_SIZE {
        return None;
    }
    let mut mask = ClipMask::of(MaskShape::Rectangle);
    mask.width = w;
    mask.height = h;
    mask.roundness = (2.0 * radius).clamp(0.0, 1.0);
    mask.feather = 0.0;
    Some(mask)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ClipKind, Project};
    use crate::{DocumentSettings, Editor};
    use std::sync::Arc;


    #[test]
    fn independent_tilt_returns_to_baseline_and_uses_native_ease(){
        let mut clip=Clip::blank("smart","T1",ClipKind::Video,"video",0.0,4.0);
        clip.rotation=3.0;
        let keys=CanvasMotionPreset::TopLeft.smart_keys_with(&clip,1.0/30.0,CanvasMotionControls::smart_defaults(),
            SmartMotionExtra{rotation_degrees:12.0,easing:3,..Default::default()}).unwrap();
        let tilt:Vec<_>=keys.iter().filter(|k|k.property==KeyProperty::Rotation).collect();
        assert_eq!(tilt.first().unwrap().value,3.0);
        assert_eq!(tilt.last().unwrap().value,3.0);
        assert!(tilt.iter().any(|k|(k.value-15.0).abs()<1e-8));
    }

    #[test]
    fn independent_motion_retains_baseline_and_uses_no_canvas_style() {
        let mut clip = Clip::blank("smart", "T1", ClipKind::Video, "video", 0.0, 4.0);
        clip.scale = 1.3;
        clip.offset_y = 0.09;
        clip.background = Some(Background::Blur { amount: 0.7 });
        let controls = CanvasMotionControls::smart_defaults();
        let keys = CanvasMotionPreset::TopLeft.smart_keys(&clip, 1.0/30.0, controls).unwrap();
        let scales: Vec<_> = keys.iter().filter(|k| k.property == KeyProperty::Scale).collect();
        assert!((scales.first().unwrap().value - 1.3).abs() < 1e-9);
        assert!(scales.iter().all(|k| k.value >= 1.3));
        assert!(scales.iter().any(|k| k.value > 1.4));
        match CanvasMotionPreset::TopLeft.smart_command(&clip, 1.0/30.0, controls).unwrap() {
            Command::ApplyGeneratedMotion { preset, canvas_style, .. } => {
                assert_eq!(preset, "smart-motion.top-left");
                assert!(canvas_style.is_none());
            }
            _ => panic!("expected native generated motion"),
        }
    }

    #[test]
    fn fewer_than_three_visible_frames_never_fake_a_middle_peak() {
        let frame=1.0/30.0;
        for duration in [frame,2.0*frame] {
            let clip=Clip::blank("short","T1",ClipKind::Image,"image",0.0,duration);
            assert_eq!(CanvasMotionPreset::TopLeft.keys(
                &clip,frame,CanvasMotionControls::default()),Err(PresetError::TooShort));
        }
        let clip=Clip::blank("three","T1",ClipKind::Video,"video",0.0,3.0*frame);
        let keys=CanvasMotionPreset::TopLeft.keys(
            &clip,frame,CanvasMotionControls::default()).unwrap();
        let scale: Vec<_>=keys.iter().filter(|key|key.property==KeyProperty::Scale).collect();
        assert_eq!(scale.first().unwrap().value,0.90);
        assert_eq!(scale.last().unwrap().value,0.90);
        assert!(scale.iter().any(|key|key.value==1.0));
    }

    #[test]
    fn all_canvas_presets_fit_visible_clip_and_share_start_peak_end_scale() {
        let frame = 1.0 / 30.0;
        for seconds in [2.0,4.0,6.0,10.0] {
            let clip=Clip::blank("c1","T1",ClipKind::Video,"video",0.0,seconds);
            let last=(seconds/frame-1e-9).ceil()-1.0;
            for preset in CanvasMotionPreset::ALL {
                let keys=preset.keys(&clip,frame,CanvasMotionControls::default()).unwrap();
                let scales: Vec<_>=keys.iter().filter(|k|k.property==KeyProperty::Scale).collect();
                assert!((scales.first().unwrap().value-0.90).abs()<1e-8,"{:?}",preset);
                assert!((scales.last().unwrap().value-0.90).abs()<1e-8,"{:?}",preset);
                assert!(scales.iter().any(|k|(k.at*seconds/frame-(last*0.5).round()).abs()<1e-6
                    && (k.value-1.0).abs()<1e-8),"{:?}",preset);
                assert!(scales.iter().all(|k|k.at>=0.0 && k.at<1.0));
            }
        }
    }

    #[test]
    fn every_canvas_entry_has_a_distinct_native_motion_signature() {
        let clip=Clip::blank("signature","T1",ClipKind::Video,"video",0.0,6.0);
        let variants=CanvasMotionPreset::ALL;
        let signatures: Vec<_>=variants.iter().map(|preset| {
            (*preset,preset.keys(&clip,1.0/30.0,CanvasMotionControls::default()).unwrap())
        }).collect();
        for (index,(first,a)) in signatures.iter().enumerate() {
            for (second,b) in signatures.iter().skip(index+1) {
                assert_ne!(a,b,"Canvas {:?} duplicates {:?}",first,second);
            }
        }
    }

    #[test]
    fn all_variants_are_native_deterministic_and_protect_authored_keys() {
        for kind in [ClipKind::Image, ClipKind::Video] {
            for preset in CanvasMotionPreset::ALL {
                let mut c = Clip::blank("c1", "T1", kind, "source", 2.0, 8.0);
                let keys = preset
                    .keys(&c, 1.0 / 30.0, CanvasMotionControls::default())
                    .unwrap();
                assert_eq!(
                    keys,
                    preset
                        .keys(&c, 1.0 / 30.0, CanvasMotionControls::default())
                        .unwrap()
                );
                assert!(
                    keys.iter()
                        .all(|k| k.value.is_finite() && k.at >= 0.0 && k.at < 1.0)
                );
                c.set_key(KeyProperty::OffsetY, 0.5, 0.1, KeyEase::LINEAR);
                assert_eq!(
                    preset.keys(&c, 1.0 / 30.0, CanvasMotionControls::default()),
                    Err(PresetError::AlreadyKeyed)
                );
            }
        }
    }
    #[test]
    fn center_pop_is_not_a_duplicate_of_fade_and_scale() {
        let clip = Clip::blank("c1", "T1", ClipKind::Image, "image", 0.0, 4.0);
        let controls = CanvasMotionControls::default();
        let center = CanvasMotionPreset::CenterPop.keys(&clip, 1.0 / 30.0, controls).unwrap();
        let fade = CanvasMotionPreset::FadeScale.keys(&clip, 1.0 / 30.0, controls).unwrap();
        let first_opacity = |keys: &Vec<ClipKey>| keys.iter()
            .find(|k| k.property == KeyProperty::Opacity && k.at == 0.0)
            .unwrap().value;
        assert_eq!(first_opacity(&center), clip.opacity);
        assert_eq!(first_opacity(&fade), 0.0);
        assert_ne!(center, fade);
    }

    #[test]
    fn breathing_loop_returns_to_its_base_scale_at_the_last_visible_frame() {
        let clip = Clip::blank("c1", "T1", ClipKind::Video, "video", 0.0, 6.0);
        let keys = CanvasMotionPreset::BreathingLoop.keys(
            &clip, 1.0 / 30.0, CanvasMotionControls::default()
        ).unwrap();
        let scale: Vec<_> = keys.iter().filter(|k| k.property == KeyProperty::Scale).collect();
        assert!(scale.len() > 64);
        assert!((scale.first().unwrap().value - 0.90).abs() < 1e-8);
        assert!((scale.last().unwrap().value - 0.90).abs() < 1e-8);
        assert!(scale.iter().any(|k| k.value > 0.95));
        assert!(scale.iter().all(|k| k.value <= 1.0 && k.value >= 0.05));
        assert_eq!(CanvasMotionPreset::from_index(18), Some(CanvasMotionPreset::BreathingLoop));
        assert_eq!(CanvasMotionPreset::BreathingLoop.id(), "canvas-motion.breathing-loop");
    }

    #[test]
    fn in_hold_out_uses_independent_timing_and_auto_hold_by_default() {
        let clip = Clip::blank("c1", "T1", ClipKind::Image, "image", 0.0, 4.0);
        let frame = 1.0 / 30.0;
        let mut after = clip.clone();
        let keys = CanvasMotionPreset::InHoldOut.keys(
            &clip, frame, CanvasMotionControls::default()
        ).unwrap();
        for key in keys {
            after.set_key(key.property, key.at, key.value, key.ease);
        }
        assert_eq!(after.value_at(KeyProperty::Opacity, 0.0), 0.0);
        assert!(after.value_at(KeyProperty::Opacity, 0.05) > 0.0);
        assert!((after.value_at(KeyProperty::Opacity, 0.25) - clip.opacity).abs() < 1e-8);
        assert!(after.value_at(KeyProperty::Opacity, 0.8) < clip.opacity);
        assert!(after.value_at(KeyProperty::Opacity, 0.99) < clip.opacity);
        assert_eq!(CanvasMotionPreset::from_index(19), Some(CanvasMotionPreset::InHoldOut));

        let mut custom = clip.clone();
        for key in CanvasMotionPreset::InHoldOut.keys(
            &clip, frame, CanvasMotionControls {
                entry_seconds: 0.25, hold_seconds: 0.5, exit_seconds: 0.25,
                ..Default::default()
            }
        ).unwrap() {
            custom.set_key(key.property, key.at, key.value, key.ease);
        }
        // Auto Fit intentionally overrides manual Entry/Hold/Exit seconds.
        assert_eq!(custom.value_at(KeyProperty::Opacity, 0.0), 0.0);
        assert!(custom.value_at(KeyProperty::Opacity, 0.5) > 0.0);
    }

    #[test]
    fn focus_journey_reaches_and_holds_editable_middle_anchor() {
        let clip = Clip::blank("c1", "T1", ClipKind::Video, "video", 0.0, 4.0);
        let controls = CanvasMotionControls {
            focus_middle: [0.1, -0.1],
            focus_hold_seconds: 0.6,
            ..Default::default()
        };
        let keys = CanvasMotionPreset::FocusJourney.keys(&clip, 1.0 / 30.0, controls).unwrap();
        let mut after = clip.clone();
        for k in keys { after.set_key(k.property, k.at, k.value, k.ease); }
        // Full-size midpoint must be centered to avoid off-canvas clipping.
        assert!(after.value_at(KeyProperty::OffsetX, 0.5).abs() < 1e-8);
        assert!(after.value_at(KeyProperty::OffsetY, 0.5).abs() < 1e-8);
        assert!(after.value_at(KeyProperty::OffsetX, 0.25).abs() > 0.0);
        assert_eq!(CanvasMotionPreset::from_index(20), Some(CanvasMotionPreset::FocusJourney));
        assert_eq!(CanvasMotionPreset::FocusJourney.id(), "canvas-motion.focus-journey");
    }

    #[test]
    fn reverse_delay_and_round_trip_are_one_undo() {
        let mut c = Clip::blank("c1", "T1", ClipKind::Image, "source", 0.0, 6.0);
        c.media_id = "m1".into();
        let mut p = Project::new();
        p.media.push(crate::model::MediaItem {
            id: "m1".into(),
            path: "source.jpg".into(),
            kind: crate::model::MediaKind::Image,
            ..Default::default()
        });
        p.active_mut().clips.push(Arc::new(c.clone()));
        let settings = DocumentSettings {
            name: "Motion".into(),
            width: 1920,
            height: 1080,
            rate_num: 30,
            rate_den: 1,
        };
        let mut editor = Editor::from_document(&crate::doc::to_document(&settings, &p)).unwrap();
        let controls = CanvasMotionControls {
            reverse: true,
            delay_seconds: 0.5,
            ..Default::default()
        };
        editor
            .apply(
                CanvasMotionPreset::TopRight
                    .command(&c, 1.0 / 30.0, controls)
                    .unwrap(),
            )
            .unwrap();
        let clip = editor.project().active().clip("c1").unwrap();
        assert!((clip.value_at(KeyProperty::Scale, 0.0) - 0.90).abs() < 1e-8);
        let saved = editor.to_document(&settings);
        let restored = Editor::from_document(&saved).unwrap();
        assert_eq!(
            clip.keys,
            restored.project().active().clip("c1").unwrap().keys
        );
        assert!(editor.undo());
        assert!(
            editor
                .project()
                .active()
                .clip("c1")
                .unwrap()
                .keys
                .is_empty()
        );
        assert!(editor.redo());
    }
    #[test]
    fn long_clip_short_motion_has_frame_dense_active_interval() {
        let clip = Clip::blank("c1", "T1", ClipKind::Video, "video", 0.0, 600.0);
        let frame = 1.0 / 30.0;
        let keys = CanvasMotionPreset::ALL[0].keys(&clip, frame,
            CanvasMotionControls {auto_fit:false,duration_seconds:1.0, ..Default::default()}).unwrap();
        let scale: Vec<_> = keys.iter().filter(|k|k.property == KeyProperty::Scale).collect();
        for f in 0..=30 {
            assert!(scale.iter().any(|k| (k.at * clip.duration / frame - f as f64).abs() < 1e-8));
        }
        assert!(scale.len() <= 68);
    }

    #[test]
    fn anchor_validation_accepts_displayed_endpoints_and_rejects_outside() {
        for value in [-0.45,0.45] {
            assert!(CanvasMotionControls {start_anchor:Some([value,value]),end_anchor:Some([value,value]),..Default::default()}.valid());
        }
        for value in [-0.4501,0.4501,f64::NAN] {
            assert!(!CanvasMotionControls {start_anchor:Some([value,0.0]),..Default::default()}.valid());
        }
    }

}
