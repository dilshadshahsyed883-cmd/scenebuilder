// SPDX-License-Identifier: AGPL-3.0-or-later
//! Adaptive three-slot authoring. Native keys are the only renderer contract.
//! The old generators are used as motion-curve primitives, never as separate
//! authoring commands or as sources of background, mask or layout changes.
#![allow(missing_docs)]
use crate::{Command,model::{Clip,ClipKind,ClipKey,KeyEase,KeyProperty,ranges}};
use crate::motion_preset::{self,MotionPreset,PresetError};
use crate::physics_motion::{PhysicsPreset,PhysicsControls};
use crate::canvas_motion::{CanvasMotionPreset,CanvasMotionControls};
use serde::{Deserialize,Serialize};
use serde_json::{Value,json};

pub const ID:&str="motion.unified";
const CHANNELS:[KeyProperty;5]=[KeyProperty::Scale,KeyProperty::OffsetX,KeyProperty::OffsetY,KeyProperty::Rotation,KeyProperty::Opacity];
const MAX_KEYS:usize=2048;
const SAMPLES_PER_SECOND:f64=60.0;
// The supported 30 FPS output cannot display motion in a single frame.
// Keep this duration policy independent of the editing/preview frame rate.
const MIN_MOTION_SECONDS:f64=1.0/30.0;

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Phase{In,Out,Combo}
impl Phase{
    pub fn parse(s:&str)->Option<Self>{match s{"in"=>Some(Self::In),"out"=>Some(Self::Out),"combo"=>Some(Self::Combo),_=>None}}
    pub fn name(self)->&'static str{match self{Self::In=>"in",Self::Out=>"out",Self::Combo=>"combo"}}
}
#[derive(Clone,Copy)]
enum Curve{Basic(MotionPreset),Physics(PhysicsPreset),Path(CanvasMotionPreset)}
fn curve(i:i32)->Option<Curve>{
    use MotionPreset::*;
    Some(match i{
        0..=5=>Curve::Physics(PhysicsPreset::from_index(i)?),
        6=>Curve::Basic(PushIn),7=>Curve::Basic(PanRight),8=>Curve::Basic(FadeIn),
        9..=29=>Curve::Path(CanvasMotionPreset::from_index(i-9)?),
        30..=36=>Curve::Physics(PhysicsPreset::from_index(i-24)?),
        37=>Curve::Basic(PushOut),38=>Curve::Basic(PanLeft),39=>Curve::Basic(PanUp),
        40=>Curve::Basic(PanDown),41=>Curve::Basic(FadeOut),42=>Curve::Basic(RotateLeft),
        43=>Curve::Basic(RotateRight),44=>Curve::Basic(OpacityPulse),
        45..=61=>Curve::Path(CanvasMotionPreset::from_index(i-24)?),_=>return None,
    })
}
pub fn preset_id(i:i32)->Option<&'static str>{Some(match curve(i)?{
    Curve::Basic(p)=>p.id(),Curve::Physics(p)=>p.id(),Curve::Path(p)=>p.id()
})}
const COMBO_CYCLE_SECONDS:f64=7.0;
pub fn image_only(index:i32)->bool{matches!(index,59..=61)}
fn whole_shot_camera_move(index:i32)->bool{image_only(index)}
fn combo_reference_seconds(index:i32,middle:f64)->f64{
    if whole_shot_camera_move(index){middle.max(MIN_MOTION_SECONDS)}else{COMBO_CYCLE_SECONDS}
}
type MotionSegment=(Phase,Slot,f64,f64);
fn nominal_seconds(index:i32)->f64{
    match curve(index){
        Some(Curve::Physics(_))=>1.6,
        Some(Curve::Path(_))=>1.4,
        Some(Curve::Basic(_))=>0.8,
        None=>0.8,
    }
}
/// Schedule each phase at its authored duration. IN is anchored to the clip
/// start, OUT to the clip end, and COMBO occupies only the unclaimed middle.
/// If the edges overlap, they remain independent and are composed by raw_at;
/// the clip boundary truncates either gesture without changing its speed.
fn schedule_segments(duration:f64,slots:&Slots)->Result<(Vec<MotionSegment>,f64,f64),String>{
    let in_duration=slots.entrance.map_or(0.0,|slot|nominal_seconds(slot.preset_index)/slots.speed);
    let out_duration=slots.out.map_or(0.0,|slot|nominal_seconds(slot.preset_index)/slots.speed);
    let in_end=if slots.entrance.is_some(){in_duration.min(duration)}else{0.0};
    let out_start=if slots.out.is_some(){(duration-out_duration).max(0.0)}else{duration};
    let gap=(out_start-in_end).max(0.0);
    let mut segments:Vec<MotionSegment>=Vec::new();
    if let Some(slot)=slots.entrance{
        if in_end>0.0{segments.push((Phase::In,slot,0.0,in_end));}
    }
    if let Some(slot)=slots.combo.filter(|_|gap>MIN_MOTION_SECONDS){
        if whole_shot_camera_move(slot.preset_index){
            // Camera moves traverse the available Combo span once; shared speed
            // controls progress and the completed pose holds to the OUT edge.
            segments.push((Phase::Combo,slot,in_end,out_start));
        }else{
            let cycle_seconds=COMBO_CYCLE_SECONDS/slots.speed;
            let cycles=(gap/cycle_seconds).ceil();
            if cycles>((MAX_KEYS-1)/5) as f64{
                return Err(error("Clip exceeds native seamless-cycle sampling budget"));
            }
            let mut first=in_end;
            while first<out_start-1e-9{
                let end=(first+cycle_seconds).min(out_start);
                if end<=first{break;}
                segments.push((Phase::Combo,slot,first,end));
                first=end;
            }
        }
    }
    if let Some(slot)=slots.out{
        if out_start<duration{segments.push((Phase::Out,slot,out_start,duration));}
    }
    Ok((segments,in_end,out_start))
}
/// Phase-specific library membership. These are intentionally curated rather
/// than exposing every curve in every slot:
/// - IN contains arrival, reveal and settle gestures.
/// - OUT contains departure, directional exit and disappearance gestures.
/// - COMBO contains loops, returns and continuous journeys.
///
/// A small number of gestures are shared where their native trajectory is
/// meaningful in more than one phase (for example a spring settle or a
/// directional slide). New presets should be added to the phase(s) they were
/// designed for, not automatically enabled everywhere.
pub fn compatible(i:i32,phase:Phase)->bool{
    if curve(i).is_none(){return false;}
    match phase{
        // Spring/impact arrivals, basic reveal, corner/zoom/slide entrances,
        // and authored paths that settle into the neutral pose.
        Phase::In=>matches!(i,
            0|2|3|4|6|7|8
            |9..=16
            |18..=23
            |25
            |30|32|33|36
            |45|47
        ),
        // Exit-specific paths are named by their actual departure direction
        // in the library; the shared slide primitives are phase-remapped.
        Phase::Out=>matches!(i,
            17|18..=21
            |30|32|36
            |37..=43
        ),
        // Oscillators, breathing/return cycles and multi-point journeys.
        Phase::Combo=>matches!(i,
            1|2|5
            |24|26..=29
            |31|34|35|44
            |46|48..=61
        ),
    }
}
#[derive(Clone,Copy,Debug,PartialEq,Eq,Serialize,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct Slot{pub preset_index:i32}
fn default_speed()->f64{1.0}
fn is_default_speed(speed:&f64)->bool{*speed==1.0}
#[derive(Clone,Debug,PartialEq,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slots{
    #[serde(rename="in",default,skip_serializing_if="Option::is_none")]pub entrance:Option<Slot>,
    #[serde(default,skip_serializing_if="Option::is_none")]pub out:Option<Slot>,
    #[serde(default,skip_serializing_if="Option::is_none")]pub combo:Option<Slot>,
    /// One shared playback-rate multiplier for every mathematical motion family.
    #[serde(default="default_speed",skip_serializing_if="is_default_speed")]pub speed:f64,
}
impl Default for Slots{
    fn default()->Self{Self{entrance:None,out:None,combo:None,speed:1.0}}
}
impl Slots{
    pub fn get(&self,p:Phase)->Option<Slot>{match p{Phase::In=>self.entrance,Phase::Out=>self.out,Phase::Combo=>self.combo}}
    pub fn set(&mut self,p:Phase,v:Option<Slot>){match p{Phase::In=>self.entrance=v,Phase::Out=>self.out=v,Phase::Combo=>self.combo=v}}
    pub fn empty(&self)->bool{self.entrance.is_none()&&self.out.is_none()&&self.combo.is_none()}
    pub fn patch(&mut self,value:&Value)->Result<(),String>{
        let patch=value.as_object().filter(|m|!m.is_empty()).ok_or_else(||error("Supply an animation slot"))?;
        for (name,raw) in patch{
            let phase=Phase::parse(name).ok_or_else(||error("Unknown animation phase"))?;
            let slot=if raw.is_null(){None}else{
                let i=raw["presetIndex"].as_i64().and_then(|n|i32::try_from(n).ok()).filter(|i|compatible(*i,phase)).ok_or_else(||error("Incompatible animation preset"))?;
                Some(Slot{preset_index:i})
            };
            self.set(phase,slot);
        }
        Ok(())
    }
    pub fn valid(&self)->bool{
        self.speed.is_finite()&&(0.25..=3.0).contains(&self.speed)
            &&[Phase::In,Phase::Out,Phase::Combo].into_iter().all(|p|self.get(p).is_none_or(|s|compatible(s.preset_index,p)))
    }
}
pub fn saved(clip:&Clip)->Option<Slots>{
    let owner=motion_preset::generated_ownership(clip)?;
    if owner.preset!=ID{return None;}
    serde_json::from_value(owner.recipe?.get("slotSettings")?.clone()).ok()
}
/// Fitted source and aperture geometry, in output width/height units.
#[derive(Clone,Copy,Debug,PartialEq,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Geometry{aspect:f64,source_width:f64,source_height:f64,aperture_width:f64,aperture_height:f64}
impl Geometry{
    pub fn for_size(clip:&Clip,source:(u32,u32),output:(u32,u32))->Option<Self>{
        if source.0==0||source.1==0||output.0==0||output.1==0{return None;}
        let crop=clip.crop.unwrap_or_default().tidy();
        let w=f64::from(source.0)*(1.0-crop.left-crop.right);
        let h=f64::from(source.1)*(1.0-crop.top-crop.bottom);
        if w<=0.0||h<=0.0{return None;}
        let ow=f64::from(output.0);let oh=f64::from(output.1);
        let fit=(ow/w).min(oh/h);
        let (aw,ah)=crate::canvas_viewport::Viewport::of(clip).map_or((1.0,1.0),|v|(v.width/v.scale,v.height/v.scale));
        let geometry=Self{aspect:ow/oh,source_width:w*fit/ow*clip.stretch_x,source_height:h*fit/oh*clip.stretch_y,aperture_width:aw,aperture_height:ah};
        geometry.valid().then_some(geometry)
    }
    pub fn for_clip(project:&crate::Project,clip:&Clip)->Option<Self>{
        let media=project.media_by_id(&clip.media_id)?;
        let video=project.active().video;
        Self::for_size(clip,(media.width?,media.height?),(video.width,video.height))
    }
    fn valid(self)->bool{
        [self.aspect,self.source_width,self.source_height,self.aperture_width,self.aperture_height].into_iter().all(|v|v.is_finite()&&v>0.0&&v<=10000.0)
    }
}
fn recipe(frame:f64,slots:&Slots,base:&Clip,geometry:Option<Geometry>)->Value{
    json!({"version":1,"frameSeconds":frame,"slotSettings":slots,"bakedDuration":base.duration,"baseTransform":CHANNELS.map(|p|base.constant(p)),"geometry":geometry})
}
fn recipe_geometry(raw:&Value)->Option<Geometry>{
    serde_json::from_value::<Geometry>(raw["geometry"].clone()).ok().filter(|g|g.valid())
}
pub fn preferred(index:i32,phase:Phase,seconds:f64)->bool{
    compatible(index,phase)&&(seconds>=3.0||matches!(index,6..=16|18..=21|24|27|37..=44|59..=61))
}
pub(crate) fn validated_recipe(clip:&Clip,generated:&[ClipKey],raw:Option<&Value>)->bool{
    let Some(raw)=raw else{return false;};
    let Some(frame)=raw["frameSeconds"].as_f64()else{return false;};
    let Ok(slots)=serde_json::from_value::<Slots>(raw["slotSettings"].clone())else{return false;};
    let geometry=recipe_geometry(raw);
    if slots.empty()||raw!=&recipe(frame,&slots,clip,geometry)||clip.extra.contains_key("canvasOwner")||clip.extra.contains_key("concatOverlayMember"){return false;}
    let mut base=clip.clone();base.keys.clear();
    keys_with_geometry(&base,frame,&slots,geometry).is_ok_and(|expected|expected.as_slice()==generated)
}
// Zero velocity and acceleration at both ends of the neutral blend.
fn smooth(t:f64)->f64{crate::motion_math::smootherstep(t)}
fn error(s:&str)->String{s.to_owned()}

// Sample the existing distinctive motion math into a reusable native track.
// Curves are authored against a clean copy, using adaptive amplitude only.
struct Template {
    clip:Clip,
    physics:Option<(PhysicsPreset,PhysicsControls)>,
    attenuation:f64,
}
fn template(base:&Clip,index:i32,seconds:f64,aspect:f64)->Result<Template,String>{
    let mut local=base.clone();
    local.keys.clear();
    // The primitive is a normalized curve, not an output-frame simulation.
    // Keep its resolution independent of timeline FPS and short-clip length.
    local.duration=seconds;
    let frame=seconds/120.0;
    // Below the minimum practical gesture length, displacement must fall
    // quadratically with time: linear attenuation alone keeps velocity
    // bounded but lets acceleration explode on sub-second phase allocations.
    let requested_strength=if whole_shot_camera_move(index){1.0}else{
        (base.duration.min(seconds*2.0)/5.0).min(1.0)*(seconds/0.35).min(1.0)
    };
    let strength=requested_strength.max(0.1);
    let mut physics=None;
    let result=match curve(index).ok_or_else(||error("Unknown animation preset"))?{
        Curve::Basic(p)=>{
            let a=if matches!(p,MotionPreset::FadeIn|MotionPreset::FadeOut){1.0}else{strength};
            p.keys_with(&local,frame,a,1.0,1.0).map(|x|x.0)
        },
        Curve::Physics(p)=>{
            // Keep oscillations in real time: a short edge is a smaller,
            // simpler gesture, never three compressed spring cycles.
            let controls=PhysicsControls{strength,speed:(seconds/2.4).clamp(0.25,1.0),..Default::default()};
            physics=Some((p,PhysicsControls{strength:requested_strength.max(0.1),..controls}));
            p.keys_with(&local,frame,controls).map(|x|x.0)
        },
        Curve::Path(p)=>{
            use CanvasMotionPreset::*;
            let scales=match p{
                SlowPushIn=>[1.0,1.025,1.05],
                GentlePan=>[1.0,1.0,1.0],
                PullOut=>[1.05,1.025,1.0],
                BreathingLoop=>[1.0,1.055,1.0],
                FloatingLoop=>[1.04,1.055,1.04],
                Documentary=>[1.0,1.045,1.09],
                CenterPop=>[1.0,1.16,1.0],
                SpringSettle=>[1.12,1.035,1.0],
                PushPullZoom=>[1.0,1.14,1.0],
                ZoomLeft|ZoomCenter|ZoomRight=>[1.0,1.08,1.16],
                FadeScale=>[1.14,1.045,1.0],
                _=>[1.08,1.13,1.02],
            };
            let controls=CanvasMotionControls{
                start_scale:1.0+(scales[0]-1.0)*strength,middle_scale:1.0+(scales[1]-1.0)*strength,
                end_scale:1.0+(scales[2]-1.0)*strength,
                strength:if p==GentlePan{1.0}else{0.65*strength},
                focus_hold_seconds:0.0,blur:0.0,easing:crate::canvas_motion::MotionEasing::Cinematic,
                seed:base.id.bytes().fold(0u64,|h,b|h.wrapping_mul(31).wrapping_add(u64::from(b))),
                ..CanvasMotionControls::smart_defaults()
            };
            p.curve_keys(&local,frame,controls,aspect)
        }
    };
    local.keys=match result{Ok(keys)=>keys,Err(PresetError::NoChange)=>Vec::new(),Err(e)=>return Err(format!("Motion curve: {e:?}"))};
    // The primitive's minimum accepted strength is not a minimum speed.
    // Below it, attenuate spatial displacement proportionally to real time.
    let attenuation=requested_strength/strength;
    if attenuation<1.0{
        for key in &mut local.keys{
            if key.property!=KeyProperty::Opacity{
                let neutral=base.constant(key.property);
                key.value=neutral+(key.value-neutral)*attenuation;
            }
        }
    }
    local.sort_keys();
    if matches!(curve(index),Some(Curve::Path(_))){smooth_primitive(&mut local);}
    Ok(Template{clip:local,physics,attenuation})
}
fn channel(local:&Template,p:KeyProperty,t:f64)->f64{
    let clip=&local.clip;
    if let Some((preset,controls))=local.physics{
        let value=preset.sample(clip,p,t,controls);
        // Match the below-minimum-strength attenuation used for baked curves.
        return clip.constant(p)+(value-clip.constant(p))*local.attenuation;
    }
    let end=clip.keys_on(p).last().map_or(0.0,|k|k.at);
    clip.value_at(p,t*end)
}
// An oscillator, damped release or multi-leg journey already has its own
// chronology. Reversing it doubles the cadence and can turn decay into
// growing oscillation or replay an impact backwards. Only simple directional
// curves need a forward/reverse traversal for their Combo variant.
fn single_traversal(index:i32)->bool{
    matches!(curve(index),Some(Curve::Basic(MotionPreset::OpacityPulse)
        |Curve::Physics(_)
        |Curve::Path(CanvasMotionPreset::BoomerangReturn|CanvasMotionPreset::BreathingLoop
            |CanvasMotionPreset::FloatingLoop|CanvasMotionPreset::InHoldOut|CanvasMotionPreset::PushPullZoom
            |CanvasMotionPreset::CenterPop|CanvasMotionPreset::SpringSettle
            |CanvasMotionPreset::MagneticDock|CanvasMotionPreset::PinballJourney
            |CanvasMotionPreset::CornerRelay|CanvasMotionPreset::OrbitIn|CanvasMotionPreset::SpiralZoom
            |CanvasMotionPreset::FocusJourney|CanvasMotionPreset::StaircaseMotion
            |CanvasMotionPreset::WaveSurf|CanvasMotionPreset::RailSwitch|CanvasMotionPreset::Alternating)))
}
fn preferred_samples(index:i32)->usize{
    match curve(index){
        Some(Curve::Physics(_))=>24,
        Some(Curve::Path(_))=>16,
        _=>8,
    }
}
fn pose(base:&Clip,local:&Template,phase:Phase,t:f64,geometry:Option<Geometry>,index:i32)->[f64;5]{
    let mut result=[0.0;5];
    for (n,p) in CHANNELS.into_iter().enumerate(){
        let neutral=base.constant(p);
        let start=channel(local,p,0.0);
        let end=channel(local,p,1.0);
        // Scale offsets are additive in log space; rotation remains unwrapped
        // because these primitives author relative turns, not orientations.
        let encode=|v:f64|if p==KeyProperty::Scale{v.max(ranges::MIN_SCALE).ln()}else{v};
        let decode=|v:f64|if p==KeyProperty::Scale{v.exp()}else{v};
        let origin=encode(neutral);
        let raw=|q:f64|encode(channel(local,p,q.clamp(0.0,1.0)));
        let jets=|q:f64|{
            let h=0.0001;
            let (x,y,z)=if q<=h{(raw(q),raw(q+h),raw(q+2.0*h))}
                else if q>=1.0-h{(raw(q-2.0*h),raw(q-h),raw(q))}
                else{(raw(q-h),raw(q),raw(q+h))};
            let v=if q<=h{(-3.0*x+4.0*y-z)/(2.0*h)}
                else if q>=1.0-h{(3.0*z-4.0*y+x)/(2.0*h)}else{(z-x)/(2.0*h)};
            [raw(q),v,(z-2.0*y+x)/(h*h)]
        };
        let value=match phase{
            Phase::In|Phase::Out=>{
                // Anchor the gesture spatially, never reverse its clock. A
                // rightward pan still moves right in either phase; decay and
                // gravity retain their causal direction.
                let anchor=if phase==Phase::In{encode(end)}else{encode(start)};
                let value=raw(t)+origin-anchor;
                if phase==Phase::In && t>0.82{
                    let mut from=jets(0.82);from[0]+=origin-anchor;
                    crate::motion_math::quintic((t-0.82)/0.18,0.18,from,[origin,0.0,0.0])
                }else if phase==Phase::Out && t<0.18{
                    let mut to=jets(0.18);to[0]+=origin-anchor;
                    crate::motion_math::quintic(t/0.18,0.18,[origin,0.0,0.0],to)
                }else{value}
            },
            Phase::Combo=>{
                if whole_shot_camera_move(index){
                    // One-way camera moves reach their final pose and hold;
                    // unlike loops, they do not recover to the starting frame.
                    raw(t)
                }else if t>=1.0{
                    // Make closure exact, even when the analytic endpoint
                    // comparison or the quintic accumulates rounding error.
                    raw(0.0)
                }else if single_traversal(index){
                    // Preserve the forward physics/path choreography. Close
                    // only the final recovery, matching position, velocity and
                    // acceleration at the launch pose instead of forcing rest.
                    let head=jets(0.0);let tail=jets(1.0);
                    let periodic=(0..3).all(|i|(head[i]-tail[i]).abs()<1e-5);
                    if periodic||t<=0.8{raw(t)}else{
                        crate::motion_math::quintic((t-0.8)/0.2,0.2,jets(0.8),head)
                    }
                }else{
                    let u=0.5-0.5*(std::f64::consts::TAU*t).cos();
                    raw(u)
                }
            }
        };
        let value=decode(value);
        result[n]=value;
    }
    result[0]=result[0].clamp(ranges::MIN_SCALE,ranges::MAX_SCALE);
    if geometry.is_none(){
        // Wait for actual dimensions rather than claiming safe framing.
        result[1]=base.offset_x;result[2]=base.offset_y;result[3]=base.rotation;
    }
    if phase==Phase::Out{
        result[4]=base.opacity*(1.0-smooth(t));
    }else if phase==Phase::In && channel(local,KeyProperty::Opacity,1.0)<1e-9 && base.opacity>0.0{
        result[4]=base.opacity*smooth(t);
    }
    result[1]=result[1].clamp(-ranges::MAX_OFFSET,ranges::MAX_OFFSET);
    result[2]=result[2].clamp(-ranges::MAX_OFFSET,ranges::MAX_OFFSET);
    result[3]=result[3].clamp(-360.0,360.0);
    result[4]=result[4].clamp(0.0,1.0);
    result
}
// Monotone cubic Hermite tangents using the nonuniform sample intervals.
// Native timing curves can encode these exactly with x controls at 1/3 and
// 2/3. Shared tangents remove linear-segment velocity breaks without adding
// overshoot beyond the intentionally sampled extrema.
type Sample=(f64,[f64;5],bool);
// A convex sufficient condition for preserving the intersection of the
// original picture and aperture. Bound that intersection in the original
// picture axes, then use |sin(turn)| <= |turn| and |cos(turn)| <= 1.
// The fixed travel bound covers every control point in the sample hull.
struct Coverage {
    neutral:[f64;5],
    aspect:f64,
    sin:f64,
    cos:f64,
    half:[f64;2],
    bounds:[f64;2],
    travel:[f64;2],
}
impl Coverage {
    fn new(base:&Clip,g:Geometry,samples:&[Sample])->Self{
        let neutral=CHANNELS.map(|p|base.constant(p));
        let (sin,cos)=base.rotation.to_radians().sin_cos();
        let half=[g.source_width*g.aspect*0.5,g.source_height*0.5];
        let ax=g.aperture_width*g.aspect*0.5;
        let ay=g.aperture_height*0.5;
        let bx=base.offset_x*g.aspect;
        let by=base.offset_y;
        let bounds=[
            (half[0]*base.scale).min(ax*cos.abs()+ay*sin.abs()+(bx*cos+by*sin).abs()),
            (half[1]*base.scale).min(ax*sin.abs()+ay*cos.abs()+(-bx*sin+by*cos).abs()),
        ];
        let dx=samples.iter().map(|(_,v,_)|((v[1]-neutral[1])*g.aspect).abs()).fold(0.0_f64,f64::max);
        let dy=samples.iter().map(|(_,v,_)|(v[2]-neutral[2]).abs()).fold(0.0_f64,f64::max);
        // Bounds in the original picture axes. Independent channel handles
        // can combine x/y extrema, so bound the whole control rectangle, not
        // just the sampled pairs. This is tighter than a radial bound.
        let travel=[dx*cos.abs()+dy*sin.abs(),dx*sin.abs()+dy*cos.abs()];
        Self{neutral,aspect:g.aspect,sin,cos,half,bounds,travel}
    }
    fn required(&self,v:[f64;5])->[f64;2]{
        let dx=(v[1]-self.neutral[1])*self.aspect;
        let dy=v[2]-self.neutral[2];
        let tx=(dx*self.cos+dy*self.sin).abs();
        let ty=(-dx*self.sin+dy*self.cos).abs();
        let turn=(v[3]-self.neutral[3]).to_radians().abs();
        [
            (self.bounds[0]+tx+(self.bounds[1]+self.travel[1])*turn)/self.half[0],
            (self.bounds[1]+ty+(self.bounds[0]+self.travel[0])*turn)/self.half[1],
        ]
    }
    fn plan(&self,samples:&mut [Sample])->f64{
        let original:Vec<_>=samples.iter().map(|s|s.1).collect();
        let attenuate=|v:[f64;5],fraction:f64|{
            let mut pose=v;
            pose[0]=crate::motion_math::log_lerp(self.neutral[0],v[0],fraction);
            for n in 1..4{pose[n]=self.neutral[n]+(v[n]-self.neutral[n])*fraction;}
            pose
        };
        let fits=|fraction:f64|original.iter().all(|v|{
            let pose=attenuate(*v,fraction);
            let needed=self.required(pose);
            pose[0].max(needed[0]).max(needed[1])<=ranges::MAX_SCALE
        });
        let mut fraction=1.0;
        if !fits(fraction){
            let (mut lo,mut hi)=(0.0,1.0);
            for _ in 0..32{
                let mid=(lo+hi)*0.5;
                if fits(mid){lo=mid;}else{hi=mid;}
            }
            fraction=lo;
        }
        // Predict the required scale at each knot rather than magnifying
        // every frame by the worst pose's gain. The later convex control-hull
        // constraint certifies the intervening cubic, while shared tangents
        // smooth the varying correction. Equal cycle poses get equal scale.
        for (sample,source) in samples.iter_mut().zip(original){
            sample.1=attenuate(source,fraction);
            let needed=self.required(sample.1);
            sample.1[0]=sample.1[0].max(needed[0]).max(needed[1]).min(ranges::MAX_SCALE);
        }
        fraction
    }
    fn contains(&self,v:[f64;5])->bool{
        let needed=self.required(v);
        needed.into_iter().all(|need|need<=v[0]+1e-12)
    }
}
// The native x controls are 1/3 and 2/3, so all channels share a
// parameter. Their vector-valued cubic lies in the convex hull of its
// four control poses. Use the exact same controls for proof and encoding.
fn control_value(from:f64,to:f64,slope:f64,h:f64,at_end:bool)->f64{
    let delta=to-from;
    if delta==0.0{return from;}
    let fraction=(slope*h/delta/3.0).clamp(0.0,1.0);
    from+delta*if at_end{1.0-fraction}else{fraction}
}
fn tangent(samples:&[Sample],i:usize,n:usize)->f64{
    if samples[i].2{return 0.0;}
    let secant=|a:usize,b:usize|(samples[b].1[n]-samples[a].1[n])/(samples[b].0-samples[a].0);
    if i==0{return secant(0,1);}
    if i+1==samples.len(){return secant(i-1,i);}
    let before=secant(i-1,i);
    let after=secant(i,i+1);
    if before==0.0||after==0.0||before.signum()!=after.signum(){return 0.0;}
    let h0=samples[i].0-samples[i-1].0;
    let h1=samples[i+1].0-samples[i].0;
    let w0=2.0*h1+h0;let w1=h1+2.0*h0;
    (w0+w1)/(w0/before+w1/after)
}
// Solve the cubic-spline derivative equations on monotonic runs, with
// extrema and explicit rest tangents pinned. Accept a run only if every
// cubic's control values stay between its sampled endpoints. Otherwise
// retain the shape-preserving Hermite tangents, not spline overshoot.
fn smooth_tangents(samples:&[Sample],n:usize)->Vec<f64>{
    let mut slopes:Vec<f64>=(0..samples.len()).map(|i|tangent(samples,i,n)).collect();
    let mut first=0;
    for end in 1..samples.len(){
        if end+1<samples.len()&&slopes[end]!=0.0{continue;}
        let count=end-first-1;
        if count>0{
            let mut upper=vec![0.0;count];
            let mut solution=vec![0.0;count];
            for k in 0..count{
                let i=first+k+1;
                let h0=samples[i].0-samples[i-1].0;
                let h1=samples[i+1].0-samples[i].0;
                let left=h1/(h0+h1);
                let right=h0/(h0+h1);
                let d0=(samples[i].1[n]-samples[i-1].1[n])/h0;
                let d1=(samples[i+1].1[n]-samples[i].1[n])/h1;
                let mut rhs=3.0*(left*d0+right*d1);
                if k==0{rhs-=left*slopes[first];}
                if k+1==count{rhs-=right*slopes[end];}
                let diag=if k==0{2.0}else{
                    rhs-=left*solution[k-1];
                    2.0-left*upper[k-1]
                };
                upper[k]=right/diag;
                solution[k]=rhs/diag;
            }
            for k in (0..count-1).rev(){
                solution[k]-=upper[k]*solution[k+1];
            }
            let candidate=|i:usize|if i==first||i==end{slopes[i]}else{solution[i-first-1]};
            let safe=(first..end).all(|i|{
                let d=(samples[i+1].1[n]-samples[i].1[n])/(samples[i+1].0-samples[i].0);
                let a=candidate(i);
                let b=candidate(i+1);
                if d==0.0{a==0.0&&b==0.0}else{
                    (0.0..=3.0).contains(&(a/d))&&(0.0..=3.0).contains(&(b/d))
                }
            });
            if safe{slopes[first+1..end].copy_from_slice(&solution);}
        }
        first=end;
    }
    // Extrema and rest points partition the exact spline solve above. A
    // pinned tangent can still have different acceleration on either side.
    // Refine the neighboring free derivatives by bounded least squares over
    // all junction equations. Every coordinate update lowers the weighted
    // squared acceleration residual, without moving the sampled poses,
    // changing a rest tangent, or introducing new extrema.
    let last=samples.len()-1;
    let mut equations=vec![(0.0,0.0,0.0,0.0);samples.len()];
    let mut bounds=vec![(0.0,0.0);samples.len()];
    for i in 1..last{
        let h0=samples[i].0-samples[i-1].0;
        let h1=samples[i+1].0-samples[i].0;
        let left=h1/(h0+h1);
        let right=h0/(h0+h1);
        let d0=(samples[i].1[n]-samples[i-1].1[n])/h0;
        let d1=(samples[i+1].1[n]-samples[i].1[n])/h1;
        // Weight by inverse interval length, with a finite cap for very
        // close authored knots; this is proportional to physical acceleration.
        let weight=(1.0/h0+1.0/h1).min(1e4);
        equations[i]=(left,right,3.0*(left*d0+right*d1),weight);
        if !samples[i].2&&d0!=0.0&&d1!=0.0&&d0.signum()==d1.signum(){
            let limit=3.0*d0.abs().min(d1.abs())*d0.signum();
            bounds[i]=(limit.min(0.0),limit.max(0.0));
        }
    }
    for sweep in 0..8{
        for step in 1..last{
            let i=if sweep%2==0{step}else{last-step};
            let (lo,hi)=bounds[i];
            if lo==hi{continue;}
            let mut gradient=0.0;
            let mut curvature=0.0;
            for j in i.saturating_sub(1).max(1)..=(i+1).min(last-1){
                let (left,right,target,weight)=equations[j];
                let residual=(left*slopes[j-1]+2.0*slopes[j]+right*slopes[j+1]-target)*weight;
                let coefficient=(if j<i{right}else if j>i{left}else{2.0})*weight;
                gradient+=coefficient*residual;
                curvature+=coefficient*coefficient;
            }
            if curvature>0.0{
                slopes[i]=(slopes[i]-gradient/curvature).clamp(lo,hi);
            }
        }
    }
    slopes
}
fn hermite_ease(from:f64,to:f64,h:f64,departure:f64,arrival:f64)->KeyEase{
    let delta=to-from;
    if delta==0.0{return KeyEase::LINEAR;}
    KeyEase([1.0/3.0,(departure*h/delta/3.0).clamp(0.0,1.0),
        2.0/3.0,(1.0-arrival*h/delta/3.0).clamp(0.0,1.0)])
}
// Path primitives already use sampled native keys. Give those samples shared
// derivatives before measuring their boundary state: differentiating a linear
// sample corner would invent an arbitrarily large acceleration for a handoff.
fn smooth_primitive(clip:&mut Clip){
    let times:Vec<_>=clip.keys_on(KeyProperty::Scale).map(|k|k.at).collect();
    if times.len()<2{return;}
    let samples:Vec<Sample>=times.iter().enumerate().map(|(i,&at)|
        (at,CHANNELS.map(|p|clip.value_at(p,at)),i==0||i+1==times.len())).collect();
    let slopes:[Vec<f64>;5]=std::array::from_fn(|n|smooth_tangents(&samples,n));
    for key in &mut clip.keys{
        let Some(n)=CHANNELS.iter().position(|p|*p==key.property)else{continue;};
        let Some(i)=times.iter().position(|at|*at==key.at)else{continue;};
        if i>0{key.ease=hermite_ease(samples[i-1].1[n],samples[i].1[n],
            times[i]-times[i-1],slopes[n][i-1],slopes[n][i]);}
    }
}
fn push_sample(samples:&mut Vec<Sample>,at:f64,value:[f64;5],rest:bool){
    if let Some(last)=samples.last_mut().filter(|last|last.0==at){
        last.1=value;
        last.2|=rest;
    }else{
        samples.push((at,value,rest));
    }
}
// The exposed endpoints of ordinary eased motions are at rest; explicitly
// impulsive and inertial presets retain their own edge velocity.
fn eased_edge(index:i32)->bool{
    matches!(curve(index),Some(Curve::Basic(_)|Curve::Path(_)
        |Curve::Physics(PhysicsPreset::SpringZoom|PhysicsPreset::Pendulum
            |PhysicsPreset::GravityBounce|PhysicsPreset::ElasticPop|PhysicsPreset::SpringSlide|PhysicsPreset::TumbleSettle)))
}
pub fn keys(base:&Clip,frame:f64,slots:&Slots)->Result<Vec<ClipKey>,String>{
    keys_with_geometry(base,frame,slots,None)
}
fn keys_with_geometry(base:&Clip,frame:f64,slots:&Slots,geometry:Option<Geometry>)->Result<Vec<ClipKey>,String>{
    if !matches!(base.kind,ClipKind::Image|ClipKind::Video)||!slots.valid()||!frame.is_finite()||frame<=0.0
        ||!base.duration.is_finite()||base.duration<=0.0||!(ranges::MIN_SCALE..=ranges::MAX_SCALE).contains(&base.scale)
        {return Err(error("Invalid animation target, transform or timing"));}
    let duration=base.duration;
    if duration<=MIN_MOTION_SECONDS||slots.empty(){return Ok(Vec::new());}
    // A full turn is visually equivalent, but baking a primitive against a
    // baseline near +/-360 can flatten its angular motion at the key limit.
    // Recenter only the authoring copy; untouched rotation emits no track.
    let normalized;
    let base=if base.rotation.abs()>300.0{
        normalized={
            let mut clip=base.clone();
            clip.rotation=(clip.rotation+180.0).rem_euclid(360.0)-180.0;
            clip
        };
        &normalized
    }else{base};
    // Keep each edge at its real playback duration. If IN and OUT overlap,
    // both continue at the selected speed; COMBO is omitted because it has no
    // unclaimed middle interval. A partial final COMBO traversal is cut at the
    // OUT boundary instead of being stretched to fill the remaining time.
    let (segments,in_end,out_start)=schedule_segments(duration,slots)?;
    let middle=(out_start-in_end).max(0.0);
    let has_combo=segments.iter().any(|segment|segment.0==Phase::Combo);
    if segments.is_empty(){return Ok(Vec::new());}
    if has_combo&&slots.combo.is_some_and(|slot|image_only(slot.preset_index))&&geometry.is_none(){
        return Err(error("Image camera moves require known source dimensions to verify safe coverage."));
    }
    // Reserve room for neutral gaps and endpoints. Distribute remaining
    // samples by each segment's unmet demand, not equally by phase count.
    // Build each primitive once. Count the union of potentially animated
    // channels rather than charging every preset for all five tracks.
    let aspect=geometry.map_or(1.0,|g|g.aspect);
    let combo_seconds=slots.combo.map_or(COMBO_CYCLE_SECONDS,|slot|combo_reference_seconds(slot.preset_index,middle));
    // Build each curve at its family-neutral reference duration. Playback
    // speed changes only the segment's timeline allocation, never amplitude,
    // trajectory geometry, spring energy or easing shape.
    let templates=[
        slots.entrance.map(|slot|template(base,slot.preset_index,nominal_seconds(slot.preset_index),aspect)).transpose()?,
        slots.combo.filter(|_|has_combo).map(|slot|template(base,slot.preset_index,combo_seconds,aspect)).transpose()?,
        slots.out.map(|slot|template(base,slot.preset_index,nominal_seconds(slot.preset_index),aspect)).transpose()?,
    ];
    let mut active=[false;5];
    for (phase,slot,first,end) in &segments{
        let group_index=match phase{Phase::In=>0,Phase::Combo=>1,Phase::Out=>2};
        let local=templates[group_index].as_ref().expect("scheduled phase template");
        let reference_seconds=match phase{
            Phase::In|Phase::Out=>nominal_seconds(slot.preset_index),
            Phase::Combo=>combo_seconds,
        };
        let progress_end=((end-first)*slots.speed/reference_seconds).clamp(0.0,1.0);
        for i in 0..=24{
            let value=pose(base,local,*phase,progress_end*i as f64/24.0,geometry,slot.preset_index);
            for n in 0..5{active[n]|=(value[n]-base.constant(CHANNELS[n])).abs()>1e-10;}
        }
    }
    if geometry.is_some()&&active[1..4].iter().any(|v|*v){active[0]=true;}
    // A scale-only primitive can still need geometry correction due to
    // rounding of rotated coordinates. Untouched axes are omitted below.
    let channels=active.into_iter().filter(|v|*v).count();
    if channels==0{return Ok(Vec::new());}
    let extra:usize=segments.iter().map(|(phase,_,_,_)|{
        let group=match phase{Phase::In=>0,Phase::Combo=>1,Phase::Out=>2};
        templates[group].as_ref().and_then(|t|t.physics).map_or(0,|(p,c)|p.impacts(c).len())
    }).sum();
    let budget=(MAX_KEYS/channels).saturating_sub(3+extra+segments.len()*2);
    // Allocate once per phase group. Every COMBO traversal uses the same
    // reference curve and sample count; the final traversal may be cut short.
    let groups:[Phase;3]=[Phase::In,Phase::Combo,Phase::Out];
    let mut counts=[0usize;3];
    let mut desired=[0usize;3];
    let mut steps=[0usize;3];
    for (phase,slot,first,end) in &segments{
        let g=groups.iter().position(|p|p==phase).unwrap();
        let span=end-first;
        counts[g]+=1;
        steps[g]=if *phase==Phase::Combo{5}else{2};
        desired[g]=((span*SAMPLES_PER_SECOND).ceil() as usize)
            .max(preferred_samples(slot.preset_index)).min(budget);
    }
    let mut used:usize=(0..3).map(|i|steps[i]*counts[i]).sum();
    if used>budget{return Err(error("Clip exceeds native seamless-cycle sampling budget"));}
    while used<budget{
        let next=(0..3).filter(|&i|counts[i]>0&&steps[i]<desired[i]&&counts[i]<=budget-used)
            .max_by(|&i,&j|(desired[i]*steps[j]).cmp(&(desired[j]*steps[i])));
        let Some(i)=next else{break;};
        steps[i]+=1;used+=counts[i];
    }
    let neutral=CHANNELS.map(|p|base.constant(p));
    let group=|phase:Phase|groups.iter().position(|p|*p==phase).unwrap();
    let raw_at=|at:f64|{
        let mut combined=neutral;
        let mut scale_log=neutral[0].max(ranges::MIN_SCALE).ln();
        let mut opacity_factor=1.0;
        let mut active=false;
        // Half-open segments prevent a repeated COMBO seam from being applied
        // twice. At the clip's final boundary, include the final segment.
        for (phase,slot,first,_) in segments.iter().filter(|segment|{
            at>=segment.2&&(at<segment.3||(at==duration&&at==segment.3))
        }){
            let progress=match *phase{
                Phase::In|Phase::Out=>(at-*first)*slots.speed/nominal_seconds(slot.preset_index),
                Phase::Combo=>(at-*first)*slots.speed/combo_reference_seconds(slot.preset_index,middle),
            }.clamp(0.0,1.0);
            let value=pose(base,templates[group(*phase)].as_ref().expect("phase template"),
                *phase,progress,geometry,slot.preset_index);
            // Overlapping IN/OUT gestures compose as independent transforms:
            // scale multiplies in log space, position/rotation offsets add,
            // and opacity fades multiply. A single active phase is unchanged.
            scale_log+=value[0].max(ranges::MIN_SCALE).ln()-neutral[0].max(ranges::MIN_SCALE).ln();
            for n in 1..4{combined[n]+=value[n]-neutral[n];}
            if neutral[4]>1e-10{opacity_factor*=value[4]/neutral[4];}
            active=true;
        }
        if active{
            combined[0]=scale_log.exp().clamp(ranges::MIN_SCALE,ranges::MAX_SCALE);
            combined[1]=combined[1].clamp(-ranges::MAX_OFFSET,ranges::MAX_OFFSET);
            combined[2]=combined[2].clamp(-ranges::MAX_OFFSET,ranges::MAX_OFFSET);
            combined[3]=combined[3].clamp(-360.0,360.0);
            combined[4]=(neutral[4]*opacity_factor).clamp(0.0,1.0);
        }
        combined
    };
    // Quintic handoffs span both phases. No mandatory neutral stop is inserted
    // between an entrance and an already moving Combo, or before its exit.
    let bridges:Vec<_>=segments.windows(2)
        .filter(|pair|pair[0].0!=pair[1].0&&pair[0].3==pair[1].2).map(|pair|{
        let boundary=pair[0].3;
        let radius=0.12_f64.min((pair[0].3-pair[0].2)*0.18).min((pair[1].3-pair[1].2)*0.18);
        (boundary-radius,boundary+radius)
    }).collect();
    let evaluate=|at:f64|{
        if let Some(&(first,end))=bridges.iter().find(|&&(first,end)|at>=first&&at<=end){
            let h=((end-first)*0.001).min(0.0001);
            let left=[raw_at(first-h),raw_at(first),raw_at(first+h)];
            let right=[raw_at(end-h),raw_at(end),raw_at(end+h)];
            std::array::from_fn(|n|{
                let coord=|v:[f64;5]|if n==0{v[n].max(ranges::MIN_SCALE).ln()}else{v[n]};
                let jet=|p:[[f64;5];3]|{
                    let [x,y,z]=p.map(coord);
                    [y,(z-x)/(2.0*h),(z-2.0*y+x)/(h*h)]
                };
                let value=crate::motion_math::quintic((at-first)/(end-first),end-first,jet(left),jet(right));
                match n{
                    0=>value.exp().clamp(ranges::MIN_SCALE,ranges::MAX_SCALE),
                    1|2=>value.clamp(-ranges::MAX_OFFSET,ranges::MAX_OFFSET),
                    3=>value.clamp(-360.0,360.0),
                    _=>value.clamp(0.0,1.0),
                }
            })
        }else{raw_at(at)}
    };
    let mut knots=Vec::new();
    let mut impact_times=Vec::new();
    for &(phase,slot,first,end) in &segments{
        let count=steps[group(phase)];
        for i in 0..=count{
            let at=if i==count{end}else{first+(end-first)*i as f64/count as f64};
            let epsilon=duration*1e-10;
            let complete=match phase{
                Phase::In|Phase::Out=>(end-first)+epsilon>=nominal_seconds(slot.preset_index)/slots.speed,
                Phase::Combo=>(end-first)+epsilon>=combo_reference_seconds(slot.preset_index,middle)/slots.speed,
            };
            let rest=(at==0.0&&phase==Phase::In&&out_start>epsilon&&eased_edge(slot.preset_index))
                ||(at==end&&phase==Phase::In&&complete&&!has_combo
                    &&end<=out_start+epsilon&&(end==duration||middle>0.0))
                ||(at==first&&phase==Phase::Out&&!has_combo&&first>=in_end-epsilon
                    &&(middle>0.0||(first==0.0&&slots.entrance.is_none())));
            knots.push((at,rest));
        }
        if let Some((preset,controls))=templates[group(phase)].as_ref().and_then(|t|t.physics){
            for t in preset.impacts(controls){
                if (phase==Phase::Combo&&t>0.8)||(phase==Phase::In&&t>0.82)||(phase==Phase::Out&&t<0.18){continue;}
                let traversal_seconds=match phase{
                    Phase::In|Phase::Out=>nominal_seconds(slot.preset_index)/slots.speed,
                    Phase::Combo=>combo_reference_seconds(slot.preset_index,middle)/slots.speed,
                };
                let at=first+traversal_seconds*t;
                if at<=end+duration*1e-10{
                    if !bridges.iter().any(|&(a,b)|at>=a&&at<=b){impact_times.push(at.min(end));}
                    knots.push((at.min(end),false));
                }
            }
        }
    }
    for &(first,end) in &bridges{knots.extend([(first,false),(end,false)]);}
    knots.extend([(0.0,false),(duration,false)]);
    // Uniform samples can land within floating-point noise of a phase,
    // bridge or ballistic-impact knot. Canonicalize to the meaningful time
    // before differentiating; exact seam identity and distinct wire times
    // are both more important than an almost coincident extra sample.
    let mut fixed:Vec<f64>=segments.iter().flat_map(|s|[s.2,s.3]).collect();
    fixed.extend([0.0,duration]);
    fixed.extend(bridges.iter().flat_map(|&(a,b)|[a,b]));
    fixed.extend(impact_times.iter().copied());
    let epsilon=duration*1e-10;
    for (at,_) in &mut knots{
        if let Some(&exact)=fixed.iter().find(|&&fixed_at|(fixed_at-*at).abs()<=epsilon){
            *at=exact;
        }
    }
    knots.sort_by(|a,b|a.0.total_cmp(&b.0));
    let mut samples=Vec::new();
    for (at,rest) in knots{
        push_sample(&mut samples,at,evaluate(at),rest);
    }
    let coverage=geometry.map(|g|Coverage::new(base,g,&samples));
    if let Some(coverage)=&coverage{
        let fraction=coverage.plan(&mut samples);
        if slots.combo.is_some_and(|slot|image_only(slot.preset_index))&&fraction<1.0-1e-6{
            return Err(format!("Image camera move refused: only {:.1}% of the requested motion fits safe source coverage.",fraction*100.0));
        }
    }
    let mut tangents:[Vec<f64>;5]=std::array::from_fn(|n|smooth_tangents(&samples,n));
    let mut incoming=tangents.clone();
    for (i,sample) in samples.iter().enumerate(){
        if i==0||i+1==samples.len()||!impact_times.contains(&sample.0){continue;}
        // Impacts alone may have unequal incoming/outgoing velocity. Keep
        // gravity's corners rather than converting every impact to a rest key.
        let n=2;
        incoming[n][i]=(sample.1[n]-samples[i-1].1[n])/(sample.0-samples[i-1].0);
        tangents[n][i]=(samples[i+1].1[n]-sample.1[n])/(samples[i+1].0-sample.0);
    }
    if let Some(coverage)=&coverage{
        // If an independently eased handle would leave the convex safe
        // region, shorten the shared spatial tangent on that knot until
        // both of its adjacent handles are safe. Zero is always feasible.
        // Both sides use the same multiplier, preserving C1 continuity.
        for i in 0..samples.len(){
            let safe=|factor:f64|{
                let current=samples[i].1;
                let control=|other:usize,at_end:bool|{
                    let h=(samples[other].0-samples[i].0).abs();
                    std::array::from_fn(|n|{
                        let slope=if at_end{incoming[n][i]}else{tangents[n][i]}*factor;
                        if at_end{control_value(samples[other].1[n],current[n],slope,h,true)}
                        else{control_value(current[n],samples[other].1[n],slope,h,false)}
                    })
                };
                (i==0||coverage.contains(control(i-1,true)))
                    && (i+1==samples.len()||coverage.contains(control(i+1,false)))
            };
            if !safe(1.0){
                let (mut lo,mut hi)=(0.0,1.0);
                for _ in 0..24{
                    let mid=(lo+hi)*0.5;
                    if safe(mid){lo=mid;}else{hi=mid;}
                }
                for slopes in tangents.iter_mut().take(4){slopes[i]*=lo;}
                for slopes in incoming.iter_mut().take(4){slopes[i]*=lo;}
            }
        }
    }
    // Repeated Combo knots have the same analytic pose. Make the encoded
    // one-sided endpoint derivatives agree as well, including exposed clip
    // ends, after coverage limiting. A common smaller tangent preserves all
    // monotonic and convex-hull constraints already established above.
    let mut seam_times:Vec<f64>=segments.windows(2)
        .filter(|p|p[0].0==Phase::Combo&&p[1].0==Phase::Combo)
        .map(|p|p[0].3).collect();
    if segments.first().is_some_and(|p|p.0==Phase::Combo&&!whole_shot_camera_move(p.1.preset_index)){
        seam_times.push(segments[0].2);
    }
    if let Some((Phase::Combo,slot,first,end))=segments.last(){
        let progress=(*end-*first)*slots.speed/combo_reference_seconds(slot.preset_index,middle);
        if !whole_shot_camera_move(slot.preset_index)&&(progress-1.0).abs()<1e-8{seam_times.push(*end);}
    }
    let seams:Vec<usize>=seam_times.iter()
        .filter_map(|at|samples.iter().position(|s|s.0==*at)).collect();
    if seams.len()>1{
        let common:[f64;5]=std::array::from_fn(|n|{
            let mut slope=tangents[n][seams[0]];
            for &i in &seams{
                for v in [tangents[n][i],incoming[n][i]]{
                    if slope==0.0||v==0.0||slope.signum()!=v.signum(){slope=0.0;}
                    else if v.abs()<slope.abs(){slope=v;}
                }
            }
            slope
        });
        // Independent coordinate reductions can move a handle outside the
        // coupled aperture hull. Recheck the common vector at every seam.
        let safe=|factor:f64|coverage.as_ref().is_none_or(|c|seams.iter().all(|&i|{
            let control=|other:usize,at_end:bool|{
                let h=(samples[other].0-samples[i].0).abs();
                std::array::from_fn(|n|{
                    let slope=common[n]*factor;
                    if at_end{control_value(samples[other].1[n],samples[i].1[n],slope,h,true)}
                    else{control_value(samples[i].1[n],samples[other].1[n],slope,h,false)}
                })
            };
            (i==0||c.contains(control(i-1,true)))&&(i+1==samples.len()||c.contains(control(i+1,false)))
        }));
        let mut factor=1.0;
        if !safe(factor){
            let (mut lo,mut hi)=(0.0,1.0);
            for _ in 0..24{
                let mid=(lo+hi)*0.5;
                if safe(mid){lo=mid;}else{hi=mid;}
            }
            factor=lo;
        }
        for &i in &seams{
            for n in 0..5{
                let slope=common[n]*if n<4{factor}else{1.0};
                tangents[n][i]=slope;incoming[n][i]=slope;
            }
        }
    }
    let mut keys=Vec::new();
    for (n,property) in CHANNELS.into_iter().enumerate(){
        // Omit untouched channels rather than claiming unrelated transform keys.
        if samples.iter().all(|(_,v,_)|(v[n]-neutral[n]).abs()<1e-10){continue;}
        let slopes=&tangents[n];
        for (i,&(at,value,_)) in samples.iter().enumerate(){
            let ease=if i==0{KeyEase::LINEAR}else{
                let (previous,from,_)=samples[i-1];
                hermite_ease(from[n],value[n],at-previous,slopes[i-1],incoming[n][i])
            };
            keys.push(ClipKey{property,at:at/duration,value:value[n],ease});
        }
    }
    if keys.len()>MAX_KEYS{return Err(error("Native animation key budget exceeded"));}
    keys.sort_by(|a,b|(a.property as u8).cmp(&(b.property as u8)).then_with(||a.at.total_cmp(&b.at)));
    Ok(keys)
}
pub fn command_for_slots(clip:&Clip,frame:f64,slots:&Slots)->Result<Command,String>{
    let geometry=motion_preset::generated_ownership(clip).and_then(|o|o.recipe).as_ref().and_then(recipe_geometry);
    command_for_slots_with_geometry(clip,frame,slots,geometry)
}
pub fn command_for_slots_with_geometry(clip:&Clip,frame:f64,slots:&Slots,geometry:Option<Geometry>)->Result<Command,String>{
    if clip.extra.contains_key("canvasOwner")||clip.extra.contains_key("concatOverlayMember"){return Err(error("Generated companion and overlay layers are protected"));}
    if !slots.valid(){return Err(error("Preset is incompatible with the selected phase"));}
    let owner=motion_preset::generated_ownership(clip);
    if !clip.keys.is_empty()&&owner.is_none(){return Err(error("Manual animation keys are protected"));}
    if owner.as_ref().is_some_and(|o|o.style.is_some()){return Err(error("Clear legacy styled animation before authoring independent motion"));}
    if slots.empty(){return Ok(Command::ClearGeneratedMotion{clip_id:clip.id.clone(),expected_keys:clip.keys.clone()});}
    let mut base=clip.clone();base.keys.clear();
    Ok(Command::ApplyGeneratedMotion{clip_id:clip.id.clone(),expected_keys:clip.keys.clone(),
        keys:keys_with_geometry(&base,frame,slots,geometry)?,preset:ID.into(),canvas_style:None,recipe:Some(recipe(frame,slots,clip,geometry))})
}
pub fn command(clip:&Clip,frame:f64,phase:Phase,index:Option<i32>)->Result<Option<Command>,String>{
    let geometry=motion_preset::generated_ownership(clip).and_then(|o|o.recipe).as_ref().and_then(recipe_geometry);
    command_with_geometry(clip,frame,phase,index,geometry)
}
pub fn command_with_geometry(clip:&Clip,frame:f64,phase:Phase,index:Option<i32>,geometry:Option<Geometry>)->Result<Option<Command>,String>{
    let mut slots=saved(clip).unwrap_or_default();
    if index.is_none()&&slots.get(phase).is_none(){return Ok(None);}
    slots.set(phase,index.map(|preset_index|Slot{preset_index}));
    Ok(Some(command_for_slots_with_geometry(clip,frame,&slots,geometry)?))
}
/// Apply a phase preset using the single shared animation-speed control.
pub fn command_with_geometry_speed(clip:&Clip,frame:f64,phase:Phase,index:i32,geometry:Option<Geometry>,speed:f64)->Result<Command,String>{
    if !speed.is_finite()||!(0.25..=3.0).contains(&speed){return Err(error("Animation speed must be between 0.25x and 3.0x"));}
    let mut slots=saved(clip).unwrap_or_default();
    slots.speed=speed;
    slots.set(phase,Some(Slot{preset_index:index}));
    command_for_slots_with_geometry(clip,frame,&slots,geometry)
}
/// Recompute all active phase timings on trim/split without touching manual keys.
pub(crate) fn rebake(clip:&mut Clip,owned:&mut motion_preset::GeneratedOwnership,duration:f64,frame:f64)->Option<()>{
    if owned.preset!=ID{return None;}
    let raw=owned.recipe.as_ref()?;
    let slots:Slots=serde_json::from_value(raw["slotSettings"].clone()).ok()?;
    let mut base=clip.clone();base.keys.clear();base.duration=duration;
    let geometry=recipe_geometry(raw);
    clip.keys=keys_with_geometry(&base,frame,&slots,geometry).ok()?;
    clip.sort_keys();
    owned.recipe=Some(recipe(frame,&slots,&base,geometry));
    Some(())
}

/// Refresh intact generated motion within the existing undoable native edit.
pub(crate) fn refresh_clip(clip:&mut Clip,frame:f64,geometry:Option<Geometry>)->Result<bool,crate::CommandError>{
    let Some(mut owned)=motion_preset::generated_ownership(clip).filter(|o|o.preset==ID)else{return Ok(false);};
    let slots:Slots=serde_json::from_value(owned.recipe.as_ref().ok_or_else(||crate::CommandError::UnsafeEdit{reason:error("Missing animation recipe")})?["slotSettings"].clone())
        .map_err(|e|crate::CommandError::UnsafeEdit{reason:e.to_string()})?;
    let expected=recipe(frame,&slots,clip,geometry);
    if owned.recipe.as_ref()==Some(&expected){return Ok(false);}
    let mut base=clip.clone();base.keys.clear();
    clip.keys=keys_with_geometry(&base,frame,&slots,geometry).map_err(|reason|crate::CommandError::UnsafeEdit{reason})?;
    clip.sort_keys();
    owned.recipe=Some(expected);
    motion_preset::refresh_ownership(clip,owned);
    Ok(true)
}
pub(crate) fn refresh_project(before:&crate::Project,after:&mut crate::Project)->Result<(),crate::CommandError>{
    use std::sync::Arc;
    let media_sizes:std::collections::HashMap<_,_>=after.media.iter().filter_map(|m|Some((m.id.clone(),(m.width?,m.height?)))).collect();
    let before_sizes:std::collections::HashMap<_,_>=before.media.iter().filter_map(|m|Some((m.id.clone(),(m.width?,m.height?)))).collect();
    let geometry_changed=before_sizes!=media_sizes;
    for timeline in &mut after.timelines{
        if !geometry_changed&&before.timelines.iter().find(|t|t.id==timeline.id).is_some_and(|old|Arc::ptr_eq(old,timeline)){continue;}
        let frame=1.0/timeline.video.rate();
        let size=(timeline.video.width,timeline.video.height);
        let timeline=Arc::make_mut(timeline);
        for clip in &mut timeline.clips{
            if motion_preset::generated_ownership(clip).is_some_and(|o|o.preset==ID){
                let geometry=media_sizes.get(&clip.media_id).and_then(|source|Geometry::for_size(clip,*source,size));
                let _=refresh_clip(Arc::make_mut(clip),frame,geometry)?;
            }
        }
        if timeline.extra.contains_key(crate::compound::PARENT_STYLES_KEY){
            let nodes=crate::compound::nodes(timeline)?;
            let mut styles=crate::compound::parent_styles(timeline)?;
            let mut changed=false;
            for (id,style) in &mut styles{
                if style.motion.as_ref().and_then(|m|m["preset"].as_str())!=Some(ID){continue;}
                if let Some(node)=nodes.get(id){
                    let mut target=style.motion_target(node.duration)?;
                    let geometry=Geometry::for_size(&target,size,size);
                    if refresh_clip(&mut target,frame,geometry)?{
                        style.update_from_target(target);style.validate()?;changed=true;
                    }
                }
            }
            if changed{crate::compound::write_styles(timeline,&styles)?;}
        }
    }
    Ok(())
}


#[cfg(test)]
mod phase_catalogue_tests {
    use super::*;

    fn indices(phase:Phase)->Vec<i32>{
        (0..62).filter(|index|compatible(*index,phase)).collect()
    }

    #[test]
    fn phase_libraries_are_curated_and_not_the_same_collection(){
        let incoming=indices(Phase::In);
        let outgoing=indices(Phase::Out);
        let continuous=indices(Phase::Combo);

        assert_ne!(incoming,outgoing);
        assert_ne!(incoming,continuous);
        assert_ne!(outgoing,continuous);

        assert!(incoming.contains(&8)); // Fade In
        assert!(!outgoing.contains(&8));
        assert!(outgoing.contains(&41)); // Fade Out
        assert!(!incoming.contains(&41));
        assert!(continuous.contains(&27)); // Breathing Loop
        assert!(!incoming.contains(&27));
        assert!(!outgoing.contains(&27));
    }


    #[test]
    fn four_second_clip_preserves_each_family_duration_and_does_not_stretch_combo(){
        let close=|actual:f64,expected:f64|{
            assert!((actual-expected).abs()<1e-8,"expected {expected}, got {actual}");
        };
        let cases=[
            (8,41,27,0.8,3.2),  // Basic: 0.8s IN and OUT.
            (0,30,27,1.6,2.4),  // Physics: 1.6s IN and OUT.
            (9,18,27,1.4,2.6),  // Canvas: 1.4s IN and OUT.
        ];
        for (incoming,outgoing,combo,in_end,out_start) in cases{
            let slots=Slots{
                entrance:Some(Slot{preset_index:incoming}),
                out:Some(Slot{preset_index:outgoing}),
                combo:Some(Slot{preset_index:combo}),
                speed:1.0,
            };
            let (segments,actual_in_end,actual_out_start)=schedule_segments(4.0,&slots).unwrap();
            close(actual_in_end,in_end);
            close(actual_out_start,out_start);
            let middle:Vec<_>=segments.iter().filter(|segment|segment.0==Phase::Combo).collect();
            assert_eq!(middle.len(),1);
            close(middle[0].2,in_end);
            close(middle[0].3,out_start);
            assert!(middle[0].3-middle[0].2<COMBO_CYCLE_SECONDS);
        }
    }

    #[test]
    fn slow_edges_overlap_without_being_compressed_or_forcing_combo(){
        let slots=Slots{
            entrance:Some(Slot{preset_index:8}),
            out:Some(Slot{preset_index:41}),
            combo:Some(Slot{preset_index:27}),
            speed:0.25,
        };
        let (segments,in_end,out_start)=schedule_segments(4.0,&slots).unwrap();
        assert!((in_end-3.2).abs()<1e-8);
        assert!((out_start-0.8).abs()<1e-8);
        assert_eq!(segments.len(),2);
        assert_eq!(segments[0].0,Phase::In);
        assert_eq!(segments[1].0,Phase::Out);
        assert!(segments[1].2<segments[0].3);
    }

    #[test]
    fn shared_speed_changes_combo_cycle_duration_without_stretching(){
        let slots=Slots{
            entrance:Some(Slot{preset_index:8}),
            out:Some(Slot{preset_index:41}),
            combo:Some(Slot{preset_index:27}),
            speed:2.0,
        };
        let (segments,_,_)=schedule_segments(10.0,&slots).unwrap();
        let middle:Vec<_>=segments.iter().filter(|segment|segment.0==Phase::Combo).collect();
        assert_eq!(middle.len(),3);
        assert!((middle[0].3-middle[0].2-COMBO_CYCLE_SECONDS/2.0).abs()<1e-8);
        assert!((middle[1].3-middle[1].2-COMBO_CYCLE_SECONDS/2.0).abs()<1e-8);
        assert!((middle[2].3-middle[2].2-2.2).abs()<1e-8);
    }

    #[test]
    fn short_clip_truncates_both_edges_at_its_boundary(){
        let slots=Slots{
            entrance:Some(Slot{preset_index:0}),
            out:Some(Slot{preset_index:30}),
            combo:Some(Slot{preset_index:27}),
            speed:0.25,
        };
        let (segments,in_end,out_start)=schedule_segments(1.0,&slots).unwrap();
        assert_eq!(in_end,1.0);
        assert_eq!(out_start,0.0);
        assert_eq!(segments.len(),2);
        assert!(segments.iter().all(|segment|segment.2==0.0&&segment.3==1.0));
    }

    #[test]
    fn combo_repeats_only_at_its_real_cycle_duration_and_cuts_the_last_cycle(){
        let slots=Slots{
            entrance:Some(Slot{preset_index:8}),
            out:Some(Slot{preset_index:41}),
            combo:Some(Slot{preset_index:27}),
            speed:1.0,
        };
        let (segments,_,_)=schedule_segments(10.0,&slots).unwrap();
        let middle:Vec<_>=segments.iter().filter(|segment|segment.0==Phase::Combo).collect();
        assert_eq!(middle.len(),2);
        assert!((middle[0].3-middle[0].2-COMBO_CYCLE_SECONDS).abs()<1e-8);
        assert!((middle[1].3-middle[1].2-1.4).abs()<1e-8);
    }

    #[test]
    fn one_speed_control_changes_timing_across_all_motion_families(){
        let clip=Clip::blank("speed","T1",ClipKind::Video,"video",0.0,6.0);
        for index in [8,0,9] { // Basic Fade In, Physics Spring Zoom, Canvas Top-left
            let make=|speed:f64|{
                let mut slots=Slots::default();
                slots.entrance=Some(Slot{preset_index:index});
                slots.speed=speed;
                keys_with_geometry(&clip,1.0/30.0,&slots,None).unwrap()
            };
            let slow=make(0.5);
            let normal=make(1.0);
            let fast=make(2.0);
            assert_ne!(slow,normal,"preset {index} ignored slower speed");
            assert_ne!(normal,fast,"preset {index} ignored faster speed");
        }
    }

    #[test]
    fn speed_is_persisted_and_legacy_slot_recipes_default_to_normal_rate(){
        let mut slots=Slots::default();
        slots.entrance=Some(Slot{preset_index:8});
        slots.speed=2.0;
        let saved=serde_json::to_value(&slots).unwrap();
        assert_eq!(saved["speed"].as_f64(),Some(2.0));
        let restored:Slots=serde_json::from_value(saved).unwrap();
        assert_eq!(restored.speed,2.0);
        let legacy:Slots=serde_json::from_value(json!({"in":{"presetIndex":8}})).unwrap();
        assert_eq!(legacy.speed,1.0);
    }

    #[test]
    fn composed_phase_keys_stay_inside_clip_when_edges_overlap(){
        let clip=Clip::blank("overlap","T1",ClipKind::Video,"video",0.0,4.0);
        let slots=Slots{
            entrance:Some(Slot{preset_index:8}),
            out:Some(Slot{preset_index:41}),
            combo:Some(Slot{preset_index:27}),
            speed:0.25,
        };
        let keys=keys_with_geometry(&clip,1.0/30.0,&slots,None).unwrap();
        assert!(!keys.is_empty());
        assert!(keys.iter().all(|key|key.at>=0.0&&key.at<=1.0));
    }

    #[test]
    fn short_clips_remain_valid_when_animation_timing_exceeds_clip_length(){
        let clip=Clip::blank("short-speed","T1",ClipKind::Video,"video",0.0,0.5);
        for index in [8,0,9] {
            let mut slots=Slots::default();
            slots.entrance=Some(Slot{preset_index:index});
            slots.speed=0.25;
            assert!(!keys_with_geometry(&clip,1.0/30.0,&slots,None).unwrap().is_empty());
        }
        let mut combo=Slots::default();
        combo.combo=Some(Slot{preset_index:27});
        combo.speed=3.0;
        assert!(!keys_with_geometry(&clip,1.0/30.0,&combo,None).unwrap().is_empty());
    }

    #[test]
    fn every_existing_preset_has_an_explicit_phase_home(){
        for index in 0..62 {
            assert!(
                compatible(index,Phase::In)
                    || compatible(index,Phase::Out)
                    || compatible(index,Phase::Combo),
                "preset {index} is not assigned to any phase"
            );
        }
        for invalid in [-1,62,100] {
            assert!(!compatible(invalid,Phase::In));
            assert!(!compatible(invalid,Phase::Out));
            assert!(!compatible(invalid,Phase::Combo));
        }
    }

    #[test]
    fn image_camera_moves_are_combo_only_and_have_stable_ids(){
        let expected=["canvas-motion.slow-push-in","canvas-motion.gentle-pan","canvas-motion.pull-out"];
        for (offset,id) in expected.into_iter().enumerate(){
            let index=59+offset as i32;
            assert_eq!(preset_id(index),Some(id));
            assert!(image_only(index));
            assert!(compatible(index,Phase::Combo));
            assert!(!compatible(index,Phase::In));
            assert!(!compatible(index,Phase::Out));
        }
    }

    #[test]
    fn image_camera_moves_use_one_full_combo_span_and_preserve_direction(){
        let clip=Clip::blank("camera","T1",ClipKind::Image,"source",0.0,4.0);
        let make=|index:i32,geometry:Option<Geometry>|{
            let slots=Slots{combo:Some(Slot{preset_index:index}),..Slots::default()};
            keys_with_geometry(&clip,1.0/30.0,&slots,geometry).unwrap()
        };
        let geometry=Geometry::for_size(&clip,(1920,1080),(1920,1080)).unwrap();
        let push=make(59,Some(geometry));
        let pull=make(61,Some(geometry));
        let push_scale:Vec<_>=push.iter().filter(|key|key.property==KeyProperty::Scale).collect();
        let pull_scale:Vec<_>=pull.iter().filter(|key|key.property==KeyProperty::Scale).collect();
        assert!((push_scale.last().unwrap().value/push_scale.first().unwrap().value-1.05).abs()<1e-4);
        assert!((pull_scale.first().unwrap().value/pull_scale.last().unwrap().value-1.05).abs()<1e-4);
        let pan=make(60,Some(geometry));
        let x:Vec<_>=pan.iter().filter(|key|key.property==KeyProperty::OffsetX).collect();
        assert!((x.last().unwrap().value-x.first().unwrap().value-0.03).abs()<1e-4);
        assert!(x.first().unwrap().value<clip.offset_x&&x.last().unwrap().value>clip.offset_x);
        for speed in [0.5,1.0,2.0]{
            let slots=Slots{combo:Some(Slot{preset_index:59}),speed,..Slots::default()};
            let (segments,first,end)=schedule_segments(4.0,&slots).unwrap();
            assert_eq!(segments.len(),1);
            assert_eq!(segments[0].2,first);
            assert_eq!(segments[0].3,end);
            assert_eq!(end-first,4.0);
        }
    }
    #[test]
    fn image_camera_moves_require_dimensions_and_refuse_unsafe_coverage(){
        let clip=Clip::blank("camera-coverage","T1",ClipKind::Image,"source",0.0,4.0);
        let slots=Slots{combo:Some(Slot{preset_index:60}),..Slots::default()};
        let missing=keys_with_geometry(&clip,1.0/30.0,&slots,None).unwrap_err();
        assert!(missing.contains("source dimensions"));
        let unsafe_geometry=Geometry{aspect:1.0,source_width:0.001,source_height:0.001,aperture_width:1.0,aperture_height:1.0};
        let refused=keys_with_geometry(&clip,1.0/30.0,&slots,Some(unsafe_geometry)).unwrap_err();
        assert!(refused.contains("safe source coverage"));
        assert!(refused.contains("%"));
    }

}
