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
const MAX_INTERVALS:usize=2048/CHANNELS.len()-1;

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
        45..=58=>Curve::Path(CanvasMotionPreset::from_index(i-24)?),_=>return None,
    })
}
pub fn preset_id(i:i32)->Option<&'static str>{Some(match curve(i)?{
    Curve::Basic(p)=>p.id(),Curve::Physics(p)=>p.id(),Curve::Path(p)=>p.id()
})}
// Directional and cyclic curves have phase-compatible variants; the two
// explicit fades remain entrance/exit-only. Stable IDs are shared by variants.
pub fn compatible(i:i32,phase:Phase)->bool{
    curve(i).is_some()&&match i{8=>phase==Phase::In,41=>phase==Phase::Out,_=>true}
}
#[derive(Clone,Copy,Debug,PartialEq,Eq,Serialize,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct Slot{pub preset_index:i32}
#[derive(Clone,Debug,Default,PartialEq,Eq,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slots{
    #[serde(rename="in",default,skip_serializing_if="Option::is_none")]pub entrance:Option<Slot>,
    #[serde(default,skip_serializing_if="Option::is_none")]pub out:Option<Slot>,
    #[serde(default,skip_serializing_if="Option::is_none")]pub combo:Option<Slot>,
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
    pub fn valid(&self)->bool{[Phase::In,Phase::Out,Phase::Combo].into_iter().all(|p|self.get(p).is_none_or(|s|compatible(s.preset_index,p)))}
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
    compatible(index,phase)&&(seconds>=3.0||matches!(index,6..=16|18..=21|24|27|37..=44))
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
fn smooth(t:f64)->f64{t*t*t*(10.0+t*(-15.0+6.0*t))}
// Monotonic time warp: retain the original first derivative at the moving
// edge, but arrive at the neutral handoff with zero velocity and acceleration.
fn settle(t:f64)->f64{t+t*t*t*(1.0-t)*(4.0-3.0*t)}
fn error(s:&str)->String{s.to_owned()}

// Sample the existing distinctive motion math into a reusable native track.
// Curves are authored against a clean copy, using adaptive amplitude only.
fn template(base:&Clip,index:i32,seconds:f64)->Result<Clip,String>{
    let mut local=base.clone();
    local.keys.clear();
    // The primitive is a normalized curve, not an output-frame simulation.
    // Keep its resolution independent of timeline FPS and short-clip length.
    local.duration=seconds;
    let frame=seconds/120.0;
    let strength=(base.duration.min(seconds*2.0)/5.0).clamp(0.20,1.0);
    let result=match curve(index).ok_or_else(||error("Unknown animation preset"))?{
        Curve::Basic(p)=>{
            let a=if matches!(p,MotionPreset::FadeIn|MotionPreset::FadeOut){1.0}else{strength};
            p.keys_with(&local,frame,a,1.0,1.0).map(|x|x.0)
        },
        Curve::Physics(p)=>p.keys_with(&local,frame,PhysicsControls{strength,..Default::default()}).map(|x|x.0),
        Curve::Path(p)=>{
            let controls=CanvasMotionControls{
                start_scale:1.0+0.08*strength,middle_scale:1.0+0.18*strength,
                end_scale:1.0+0.08*strength,strength:0.65*strength,
                focus_hold_seconds:0.0,blur:0.0,
                seed:base.id.bytes().fold(0u64,|h,b|h.wrapping_mul(31).wrapping_add(u64::from(b))),
                ..CanvasMotionControls::smart_defaults()
            };
            p.smart_keys(&local,frame,controls)
        }
    };
    local.keys=match result{Ok(keys)=>keys,Err(PresetError::NoChange)=>Vec::new(),Err(e)=>return Err(format!("Motion curve: {e:?}"))};
    local.sort_keys();
    Ok(local)
}
fn channel(clip:&Clip,p:KeyProperty,t:f64)->f64{
    let end=clip.keys_on(p).last().map_or(0.0,|k|k.at);
    clip.value_at(p,t*end)
}
// Largest continuous turn from the baseline that fits even the full
// uncut source rectangle at the scale ceiling. The aperture may be smaller.
fn turn_limit(ratio:f64,zoom_room:f64)->f64{
    if zoom_room<=1.0{return 0.0;}
    let reach=ratio.hypot(1.0);
    if zoom_room>=reach{return f64::INFINITY;}
    (ratio.atan()-(zoom_room/reach).clamp(-1.0,1.0).acos()).max(0.0)
}
fn soft_limit(value:f64,limit:f64)->f64{
    if limit<=0.0{return 0.0;}
    if !limit.is_finite(){return value;}
    let knee=0.9*limit;
    let magnitude=value.abs();
    if magnitude<=knee{return value;}
    let width=limit-knee;
    value.signum()*(knee+width*((magnitude-knee)/width).tanh())
}
// Curves that already return to their starting pose must not be traversed
// twice: doing so doubles their cadence and can erase the central pulse.
fn natural_return(index:i32)->bool{
    matches!(curve(index),Some(Curve::Basic(MotionPreset::OpacityPulse)
        |Curve::Physics(PhysicsPreset::FloatingBob|PhysicsPreset::OrbitMotion)
        |Curve::Path(CanvasMotionPreset::BoomerangReturn|CanvasMotionPreset::BreathingLoop
            |CanvasMotionPreset::FloatingLoop|CanvasMotionPreset::InHoldOut|CanvasMotionPreset::PushPullZoom)))
}
fn pose(base:&Clip,local:&Clip,phase:Phase,t:f64,geometry:Option<Geometry>,index:i32)->[f64;5]{
    let mut result=[0.0;5];
    // Keep all axes on the same direction of the original path.
    let distance=|t:f64|CHANNELS.into_iter().map(|p|{
        let d=channel(local,p,t)-base.constant(p);
        let d=match p{KeyProperty::Rotation=>d/90.0,KeyProperty::Scale=>d/base.scale.max(ranges::MIN_SCALE),_=>d};
        d*d
    }).sum::<f64>();
    let reverse=match phase{Phase::In=>distance(0.0)<distance(1.0),Phase::Out=>distance(0.0)>distance(1.0),Phase::Combo=>false};
    for (n,p) in CHANNELS.into_iter().enumerate(){
        let neutral=base.constant(p);
        let start=channel(local,p,0.0);
        let end=channel(local,p,1.0);
        let value=match phase{
            Phase::In|Phase::Out=>{
                let progress=if phase==Phase::In{settle(t)}else{1.0-settle(1.0-t)};
                let u=if reverse{1.0-progress}else{progress};
                let v=channel(local,p,u);
                let terminal=if phase==Phase::In{if reverse{start}else{end}}else if reverse{end}else{start};
                let blend=if phase==Phase::In{smooth(t)}else{smooth(1.0-t)};
                v+(neutral-terminal)*blend
            },
            Phase::Combo=>{
                // Smooth forward/reverse traversal, returning to the neutral
                // pose at both ends. There is no terminal hold or reset jump.
                let u=if natural_return(index){t}else{0.5-0.5*(std::f64::consts::TAU*t).cos()};
                let weight=smooth((2.0*t).min(2.0*(1.0-t)));
                neutral+(channel(local,p,u)-neutral)*weight
            }
        };
        result[n]=value;
    }
    result[0]=result[0].max(base.scale).min(ranges::MAX_SCALE);
    // Preserve the visible baseline region, not necessarily the full output:
    // contain-fitted portrait/landscape media can already have intentional bars.
    // Work in physical output units, including the authored rotation and crop.
    if let Some(g)=geometry{
        let bw=g.source_width*g.aspect*base.scale*0.5;
        let bh=g.source_height*base.scale*0.5;
        let half_x=g.source_width*g.aspect*0.5;let half_y=g.source_height*0.5;
        let zoom_room=ranges::MAX_SCALE/base.scale;
        let limit=turn_limit(half_y/half_x,zoom_room).min(turn_limit(half_x/half_y,zoom_room));
        let turn=(result[3].clamp(-360.0,360.0)-base.rotation).to_radians();
        result[3]=base.rotation+soft_limit(turn,limit).to_degrees();
        let (bs,bc)=base.rotation.to_radians().sin_cos();
        let (rs,rc)=result[3].to_radians().sin_cos();
        let ax=g.aperture_width*g.aspect*0.5;
        let ay=g.aperture_height*0.5;
        // The aperture rectangle and original picture both bound the region
        // to protect. Project both onto the animated picture's own axes.
        let dx=(result[1]-base.offset_x)*g.aspect;
        let dy=result[2]-base.offset_y;
        let relative_cos=(bc*rc+bs*rs).abs();
        let relative_sin=(bs*rc-bc*rs).abs();
        let bound_x=(bw*relative_cos+bh*relative_sin).min(ax*rc.abs()+ay*rs.abs()+(base.offset_x*g.aspect*rc+base.offset_y*rs).abs());
        let bound_y=(bw*relative_sin+bh*relative_cos).min(ax*rs.abs()+ay*rc.abs()+(-base.offset_x*g.aspect*rs+base.offset_y*rc).abs());
        let tx=dx*rc+dy*rs;let ty=-dx*rs+dy*rc;
        let needed=((bound_x+tx.abs())/half_x).max((bound_y+ty.abs())/half_y);
        result[0]=result[0].max(needed).min(ranges::MAX_SCALE);
        // The turn has already been limited continuously. Fit translation
        // to the remaining room without resetting unrelated pose channels.
        let room_x=(half_x*result[0]-bound_x).max(0.0);
        let room_y=(half_y*result[0]-bound_y).max(0.0);
        let tx=tx.clamp(-room_x,room_x);
        let ty=ty.clamp(-room_y,room_y);
        result[1]=base.offset_x+(tx*rc-ty*rs)/g.aspect;
        result[2]=base.offset_y+tx*rs+ty*rc;
    }else{
        // Without actual dimensions, zoom/opacity can be applied safely.
        // Suppress unbounded translation and turn until media probing completes.
        let travel=(result[1]-base.offset_x).abs().max((result[2]-base.offset_y).abs());
        result[0]=result[0].max(base.scale*(1.0+2.0*travel)).min(ranges::MAX_SCALE);
        result[1]=base.offset_x;
        result[2]=base.offset_y;
        result[3]=base.rotation;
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
fn tangent(samples:&[(usize,[f64;5])],i:usize,n:usize,rest:&std::collections::BTreeSet<usize>)->f64{
    if rest.contains(&samples[i].0){return 0.0;}
    let secant=|a:usize,b:usize|(samples[b].1[n]-samples[a].1[n])/(samples[b].0-samples[a].0) as f64;
    if i==0{return secant(0,1);}
    if i+1==samples.len(){return secant(i-1,i);}
    let before=secant(i-1,i);
    let after=secant(i,i+1);
    if before==0.0||after==0.0||before.signum()!=after.signum(){return 0.0;}
    let h0=(samples[i].0-samples[i-1].0) as f64;
    let h1=(samples[i+1].0-samples[i].0) as f64;
    let w0=2.0*h1+h0;let w1=h1+2.0*h0;
    (w0+w1)/(w0/before+w1/after)
}
pub fn keys(base:&Clip,frame:f64,slots:&Slots)->Result<Vec<ClipKey>,String>{
    keys_with_geometry(base,frame,slots,None)
}
fn keys_with_geometry(base:&Clip,frame:f64,slots:&Slots,geometry:Option<Geometry>)->Result<Vec<ClipKey>,String>{
    if !matches!(base.kind,ClipKind::Image|ClipKind::Video)||!slots.valid()||!frame.is_finite()||frame<=0.0
        ||!base.duration.is_finite()||base.duration<=0.0||!(ranges::MIN_SCALE..=ranges::MAX_SCALE).contains(&base.scale)
        {return Err(error("Invalid animation target, transform or timing"));}
    let count=(base.duration/frame-1e-9).ceil();
    if count<2.0||slots.empty(){return Ok(Vec::new());}
    if count>u32::MAX as f64{return Err(error("Animation frame budget exceeded"));}
    let last=count as usize-1;
    let automatic=((base.duration*0.15).min(1.2)/frame).round().min((1.2/frame).floor()) as usize;
    let a=if slots.entrance.is_some(){automatic.min(last/2)}else{0};
    let b=if slots.out.is_some(){automatic.min(last-a)}else{0};
    let middle=last-a-b;
    let mut segments:Vec<(Phase,Slot,usize,usize)>=Vec::new();
    if let Some(s)=slots.entrance.filter(|_|a>0){segments.push((Phase::In,s,0,a));}
    if let Some(s)=slots.combo.filter(|_|middle>1){
        let max_cycle=(7.0/frame+1e-9).floor() as usize;
        if max_cycle<2{return Err(error("Frame interval too large for a Combo cycle"));}
        let available=(base.duration-(a+b) as f64*frame).max(0.0);
        let cycles=((available/7.0-1e-9).ceil() as usize).max(middle.div_ceil(max_cycle)).max(1);
        if cycles.saturating_mul(2)>MAX_INTERVALS{return Err(error("Clip exceeds native seamless-cycle keyframe budget"));}
        for c in 0..cycles{
            let first=a+middle*c/cycles;
            let end=a+middle*(c+1)/cycles;
            if end>first{segments.push((Phase::Combo,s,first,end));}
        }
    }
    if let Some(s)=slots.out.filter(|_|b>0){segments.push((Phase::Out,s,last-b,last));}
    if segments.is_empty(){return Ok(Vec::new());}
    // Reserve endpoints and interior samples per segment before distributing
    // the remaining native key budget. Every cycle retains coverage.
    let per_segment=(MAX_INTERVALS.saturating_sub(2)/segments.len()).max(1);
    if per_segment<2&&segments.iter().any(|(phase,_,_,_)|*phase==Phase::Combo){
        return Err(error("Clip exceeds native seamless-cycle sampling budget"));
    }
    let mut samples=std::collections::BTreeMap::<usize,[f64;5]>::new();
    let mut rest=std::collections::BTreeSet::new();
    let neutral=CHANNELS.map(|p|base.constant(p));
    samples.insert(0,neutral);
    samples.insert(last,neutral);
    for (phase,slot,first,end) in segments{
        let span=end-first;
        let local=template(base,slot.preset_index,span as f64*frame)?;
        if phase!=Phase::In{rest.insert(first);}
        if phase!=Phase::Out{rest.insert(end);}
        // Preserve every visible frame when the native key budget permits;
        // do not downsample high-frequency physics to an unrelated 24 Hz grid.
        let steps=span.min(per_segment).max(1);
        for i in 0..=steps{
            let at=first+(span*i+steps/2)/steps;
            let t=(at-first) as f64/span as f64;
            let value=if (phase!=Phase::Out&&i==steps)||(phase!=Phase::In&&i==0){neutral}
                else{pose(base,&local,phase,t,geometry,slot.preset_index)};
            samples.insert(at,value);
        }
    }
    // Inactive middle intervals must not interpolate from an entrance
    // endpoint into an unrelated exit property.
    if a>0{samples.insert(a,neutral);}
    if b>0{samples.insert(last-b,neutral);}
    let samples:Vec<_>=samples.into_iter().collect();
    let mut keys=Vec::new();
    for (n,property) in CHANNELS.into_iter().enumerate(){
        // Omit untouched channels rather than claiming unrelated transform keys.
        if samples.iter().all(|(_,v)|(v[n]-neutral[n]).abs()<1e-10){continue;}
        let slopes:Vec<_>=(0..samples.len()).map(|i|tangent(&samples,i,n,&rest)).collect();
        for (i,&(at,value)) in samples.iter().enumerate(){
            let ease=if i==0{KeyEase::LINEAR}else{
                let (previous,from)=samples[i-1];
                let delta=value[n]-from[n];
                if delta==0.0{KeyEase::LINEAR}else{
                    let h=(at-previous) as f64;
                    let y1=(slopes[i-1]*h/delta/3.0).clamp(0.0,1.0);
                    let y2=(1.0-slopes[i]*h/delta/3.0).clamp(0.0,1.0);
                    KeyEase([1.0/3.0,y1,2.0/3.0,y2])
                }
            };
            keys.push(ClipKey{property,at:at as f64*frame/base.duration,value:value[n],ease});
        }
    }
    if keys.len()>2048{return Err(error("Native animation key budget exceeded"));}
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
