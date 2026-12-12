// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable project-style settings, not a project document. No media, text
//! content, source clip IDs, source timing, or layer placement is persisted.
//! Application compiles to the existing native undoable command engine.
use crate::{Command, Project};
use crate::commands::ClipPatch;
use crate::model::{AppliedFilter, Background, Clip, ClipKind, ClipMask, TextStyle, Transition};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const MAX_VARIANTS: usize = 128;
const MAX_CLIPS: usize = 8192;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// Reusable project appearance and authoring settings.
pub struct ProjectStyle {
    /// Version of the stored style format.
    pub version: u32,
    // Pools contain distinct settings only, never the source sequence/count.
    /// Appearance examples indexed by clip role.
    pub roles: BTreeMap<String, Vec<Appearance>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Optional caption preset settings.
    pub caption_preset: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Optional timeline background.
    pub timeline_background: Option<Background>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Stored compound appearance settings.
    pub compound_styles: Vec<crate::compound::CompoundStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Optional editor authoring settings.
    pub authoring: Option<AuthoringSettings>,
}

/// Optional inspector drafts: settings only, never GUI clip selections.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct AuthoringSettings {
    /// Default transition duration in seconds.
    pub transition_duration: f64,
    /// Optional default transition intensity.
    pub transition_intensity: Option<f64>,
    /// Optional selected effect and its parameters.
    pub selected_effect: Option<AppliedFilter>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    /// Optional animation draft settings.
    pub animation: Option<AnimationDraft>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    /// Optional canvas preset draft.
    pub canvas_draft: Option<crate::canvas_preset::Config>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
/// Editor draft for independently selected animation phases.
pub struct AnimationDraft {
    /// Selected animation category index.
    pub selected:i32,
    /// Selected animation phase index.
    pub phase:i32,
    /// Selected full-duration animation index.
    pub full:i32,
    /// Selected entrance animation index.
    pub entrance:i32,
    /// Selected exit animation index.
    pub exit:i32,
    /// Entrance duration in seconds.
    pub entrance_seconds:f64,
    /// Exit duration in seconds.
    pub exit_seconds:f64,
    /// Whether smart animation is enabled.
    pub smart:bool,
    /// Scale controls for the smart animation.
    pub smart_scales:[f64;3],
    /// Additional smart animation controls.
    pub smart_extra:crate::canvas_motion::SmartMotionExtra,
    // Native typed settings are canonicalized at capture and validation.
    /// Native settings to preserve or apply.
    pub settings:Value,
}
impl AnimationDraft {
    /// Validate the stored settings before applying them.
    pub fn validate(&self)->Result<(),String>{
        if [self.selected,self.full,self.entrance,self.exit].into_iter().any(|n|!(-1..=58).contains(&n))
            ||!(0..=2).contains(&self.phase)
            ||[self.entrance_seconds,self.exit_seconds].into_iter().any(|v|!v.is_finite()||!(0.1..=3600.0).contains(&v))
            ||self.smart_scales.iter().any(|v|!v.is_finite()||!(1.0..=2.0).contains(v))
            ||!self.smart_extra.valid(){return Err("Invalid animation draft selection or controls".into());}
        let parsed:crate::animation_settings::Settings=serde_json::from_value(self.settings.clone()).map_err(|e|e.to_string())?;
        if !parsed.valid()||serde_json::to_value(parsed).map_err(|e|e.to_string())?!=self.settings{
            return Err("Invalid or noncanonical animation draft settings".into());
        }
        Ok(())
    }
}
impl AuthoringSettings {
    /// Validate the stored settings before applying them.
    pub fn validate(&self)->Result<(),String>{
        if !self.transition_duration.is_finite()||!(0.1..=5.0).contains(&self.transition_duration)
            ||self.transition_intensity.is_some_and(|v|!v.is_finite()||!(0.0..=1.0).contains(&v)){
            return Err("Invalid transition draft controls".into());
        }
        if let Some(animation)=&self.animation{animation.validate()?;}
        if let Some(canvas)=&self.canvas_draft{
            canvas.validate()?;
            if !canvas.headline.text.is_empty()||!canvas.badge.text.is_empty()||canvas.adaptive_palette.is_some()||!portable_id(&canvas.headline.font_family)||!portable_id(&canvas.badge.font_family){return Err("Nonportable Canvas draft content".into());}
        }
        if let Some(effect)=&self.selected_effect
            && (!portable_id(&effect.id)||!effect.keys.is_empty()||effect.params.len()>128
                ||effect.params.iter().any(|(k,v)|!portable_id(k)||!v.is_finite())){
                return Err("Invalid portable effect draft controls".into());
            }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// Reusable appearance settings for a clip role.
pub struct Appearance {
    scale: f64, x: f64, y: f64, rotation: f64, stretch_x: f64, stretch_y: f64,
    opacity: f64, flip_h: bool, flip_v: bool, blend: String,
    effects: Vec<AppliedFilter>,
    filters: Vec<AppliedFilter>,
    // Only media-independent backgrounds and native geometric masks.
    background: Option<Background>,
    mask: Option<ClipMask>,
    text_style: Option<Value>,
    shape_fill: Option<String>,
    shape_stroke: Option<String>,
    // Native motion preset inputs; never source-baked keyframes or seed.
    motion: Option<MotionSettings>,
    // Cut styling is stored separately from the source cut's placement.
    transition: Option<Transition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    canvas: Option<crate::canvas_preset::Config>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    keys: Vec<crate::model::ClipKey>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MotionSettings {
    preset: String, controls: Value, corner_radius: Option<f64>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    smart_extra: Option<crate::canvas_motion::SmartMotionExtra>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    slot_settings: Option<Value>,
}
fn portable_slots(value:&Value)->Option<Value>{
    let input=value.as_object()?;
    if let Ok(slots)=serde_json::from_value::<crate::unified_motion::Slots>(value.clone()){
        if !slots.empty()&&slots.valid(){return serde_json::to_value(slots).ok();}
        return None;
    }
    if input.is_empty()||input.keys().any(|k|!matches!(k.as_str(),"in"|"out")){return None;}
    let mut slots=serde_json::Map::new();
    for (phase,slot) in input{
        if slot.is_null(){continue;}
        let index=slot["presetIndex"].as_i64()?;
        let duration=slot["durationSeconds"].as_f64()?;
        if !(0..=58).contains(&index)||!(0.1..=3600.0).contains(&duration){return None;}
        let mut out=json!({"presetIndex":index,"durationSeconds":duration,"smart":slot["smart"].as_bool().unwrap_or(false)});
        if let Some(settings)=slot.get("settings").filter(|v|!v.is_null()){
            let mut map=serde_json::Map::new();
            for (key,v) in settings.as_object()?{
                // Native controls only; no free-form metadata or source references.
                let scalar=matches!(key.as_str(),"strength"|"speed"|"intensity"|"start_scale"|"middle_scale"|"end_scale"|"peak_time"|"entry_seconds"|"hold_seconds"|"exit_seconds"|"focus_hold_seconds"|"delay_seconds"|"reverse");
                let pair=matches!(key.as_str(),"focus_middle"|"start_anchor"|"end_anchor");
                if (scalar && (v.is_number()||v.is_boolean()))
                    || (pair && (v.is_null()||v.as_array().is_some_and(|a|a.len()==2&&a.iter().all(Value::is_number))))
                    || (key=="easing" && v.as_str().is_some_and(|s|matches!(s,"Linear"|"Smooth"|"Cinematic"))) {map.insert(key.clone(),v.clone());}
                else if key=="smart_extra"{
                    let mut extra=serde_json::Map::new();
                    for (k,x) in v.as_object()?{
                        if matches!(k.as_str(),"rotation_degrees"|"easing")&&x.is_number()||k=="bezier"&&x.as_array().is_some_and(|a|a.len()==4&&a.iter().all(Value::is_number)){
                            extra.insert(k.clone(),x.clone());
                        }else{return None;}
                    }
                    map.insert(key.clone(),Value::Object(extra));
                }else{return None;}
            }
            if !map.is_empty(){out["settings"]=Value::Object(map);}
        }
        slots.insert(phase.clone(),out);
    }
    (!slots.is_empty()).then_some(Value::Object(slots))
}

fn role(c: &Clip) -> Option<&'static str> {
    if c.extra.contains_key("canvasOwner") { return None; }
    let overlay = c.extra.get("concatOverlayMember").and_then(Value::as_bool) == Some(true);
    Some(match c.kind {
        ClipKind::Audio => return None, // narration and music are content
        ClipKind::Image if overlay => "overlayImage",
        ClipKind::Video if overlay => "overlayVideo",
        ClipKind::Image => "image",
        ClipKind::Video => "video",
        ClipKind::Text if c.extra.contains_key("gpuCaptionSource") || c.extra.contains_key("captionWords")
            || c.text.as_ref().is_some_and(|s| s.karaoke || !s.karaoke_words.is_empty()) => "caption",
        ClipKind::Text if overlay => "overlayText",
        ClipKind::Text => "title",
        ClipKind::Shape if overlay => "overlayShape",
        ClipKind::Shape => "shape",
        ClipKind::Layer if overlay => "overlayLayer",
        ClipKind::Layer => "layer",
    })
}

fn portable_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && !s.contains('/') && !s.contains('\\') && !s.chars().any(char::is_control)
}
fn portable_background(b: &Background) -> bool { !matches!(b, Background::Image { .. }) }
fn style_only(style: &TextStyle) -> Result<Value, String> {
    let mut value = serde_json::to_value(style).map_err(|e|e.to_string())?;
    if !portable_id(&style.font_family) { return Err("Text font must be a portable family name".into()); }
    let fields = value.as_object_mut().ok_or("Invalid text style")?;
    fields.remove("content");
    fields.remove("karaokeWords");
    Ok(value)
}
fn decode_text(value: &Value, target: &TextStyle) -> Result<TextStyle, String> {
    if value.get("content").is_some() || value.get("karaokeWords").is_some() {
        return Err("Project style must not contain caption or title content".into());
    }
    let mut style: TextStyle = serde_json::from_value(value.clone()).map_err(|e|e.to_string())?;
    if !portable_id(&style.font_family) { return Err("Invalid portable font family".into()); }
    style.content = target.content.clone();
    style.karaoke_words = target.karaoke_words.clone();
    style.karaoke_word = None;
    Ok(style.tidy())
}
fn portable_chain(chain: &[AppliedFilter]) -> Result<Vec<AppliedFilter>, String> {
    if chain.len() > 128 || chain.iter().any(|e|!portable_id(&e.id)) {
        return Err("Effect chain contains an unsupported asset reference".into());
    }
    Ok(chain.to_vec())
}
fn caption_config(value: &Value) -> Result<Value, String> {
    let preset = value["presetId"].as_str().filter(|s|s.starts_with("cuda-caption.") && portable_id(s))
        .ok_or("Invalid caption preset ID")?;
    let mut raw = value["style"].clone();
    let fields = raw.as_object_mut().ok_or("Missing caption style")?;
    fields.remove("content"); fields.remove("karaokeWords");
    let style: TextStyle = serde_json::from_value(raw).map_err(|e|e.to_string())?;
    let y = value["position"]["offsetY"].as_f64().filter(|y|(0.0..=0.45).contains(y)).ok_or("Invalid caption position")?;
    if value["version"] != 1 || value["generateOnGpu"] != true || value["position"]["anchor"] != "bottom-center" {
        return Err("Unsupported caption preset".into());
    }
    let mut result = json!({"version":1,"presetId":preset,"generateOnGpu":true,
        "style":style_only(&style)?,"position":{"anchor":"bottom-center","offsetY":y}});
    if let Some((min,max)) = crate::gpu_captions::group_range(value.get("wordGroup"))? {
        result["wordGroup"] = json!({"min":min,"max":max});
    }
    Ok(result)
}

fn capture_motion(c: &Clip) -> Option<MotionSettings> {
    let owner = crate::motion_preset::generated_ownership(c)?;
    let recipe = owner.recipe.as_ref()?;
    if recipe["version"] != 1 {return None;}
    if let Some(slots)=recipe.get("slotSettings"){
        return Some(MotionSettings{preset:owner.preset,controls:Value::Null,corner_radius:None,
            smart_extra:None,slot_settings:Some(portable_slots(slots)?)});
    }
    let smart=owner.preset.starts_with("smart-motion.");
    let smart_extra=if smart{
        let extra:crate::canvas_motion::SmartMotionExtra=serde_json::from_value(recipe["extra"].clone()).ok()?;
        if !extra.valid(){return None;}Some(extra)
    }else{None};
    let controls = if smart || crate::canvas_motion::CanvasMotionPreset::ALL.into_iter().any(|p| p.id() == owner.preset) {
        let mut controls: crate::canvas_motion::CanvasMotionControls = serde_json::from_value(recipe["controls"].clone()).ok()?;
        if !(if smart{controls.valid_smart()}else{controls.valid()}) { return None; }
        controls.seed = 0;
        serde_json::to_value(controls).ok()?
    } else {
        let controls: crate::physics_motion::PhysicsControls = serde_json::from_value(recipe["controls"].clone()).ok()?;
        if !controls.valid() { return None; }
        serde_json::to_value(controls).ok()?
    };
    let corner_radius = owner.style.as_ref().and_then(|s|s.applied_mask.as_ref()).map(|m|m.roundness/2.0);
    Some(MotionSettings { preset:owner.preset, controls, corner_radius,smart_extra,slot_settings:None })
}

fn portable_canvas(c:&Clip)->Result<Option<crate::canvas_preset::Config>,String>{
    let Some(value)=c.extra.get("canvasPreset") else{return Ok(None);};
    let mut cfg:crate::canvas_preset::Config=serde_json::from_value(value.clone()).map_err(|e|e.to_string())?;
    cfg.validate()?;
    // The native adaptive palette is sampled from the original pixels;
    // retain the adaptive choice but never retain the sampled colors.
    cfg.adaptive_palette=None;
    cfg.headline.text.clear();cfg.badge.text.clear();
    if !portable_id(&cfg.headline.font_family)||!portable_id(&cfg.badge.font_family){
        return Err("Canvas font must be a portable family name".into());
    }
    Ok(Some(cfg))
}

fn capture_appearance(c: &Clip) -> Result<Appearance, String> {
    let canvas=portable_canvas(c)?;
    let motion = capture_motion(c);
    let owned = crate::motion_preset::generated_ownership(c).and_then(|o|o.style);
    let background = if canvas.is_some() || owned.as_ref().is_some_and(|s|s.owns_background && s.applied_background==c.background) {
        None
    } else { c.background.clone().filter(portable_background) };
    let mask = if canvas.is_some() || owned.as_ref().is_some_and(|s|s.owns_mask && s.applied_mask==c.mask) {None} else {c.mask};
    let text_style = c.text.as_ref().map(style_only).transpose()?;
    let transition = c.transition_in.clone().filter(|t|portable_id(&t.id));
    let keys=if motion.is_none()&&canvas.is_none(){c.keys.iter().copied().filter(|k|k.property!=crate::model::KeyProperty::Volume).collect()}else{Vec::new()};
    Ok(Appearance { scale:c.scale,x:c.offset_x,y:c.offset_y,rotation:c.rotation,
        stretch_x:c.stretch_x,stretch_y:c.stretch_y,opacity:c.opacity,flip_h:c.flip_h,flip_v:c.flip_v,
        blend:c.blend.clone(),effects:portable_chain(&c.video_effects)?,filters:portable_chain(&c.filters)?,
        background,mask,text_style,shape_fill:c.shape.as_ref().map(|s|s.fill.clone()),
        shape_stroke:c.shape.as_ref().map(|s|s.stroke.clone()),motion,transition,canvas,keys })
}

/// Capture reusable appearance settings from a project.
pub fn capture(project: &Project) -> Result<ProjectStyle, String> {
    let timeline = project.active();
    let mut roles: BTreeMap<String,Vec<Appearance>> = BTreeMap::new();
    for c in &timeline.clips {
        let Some(role)=role(c) else {continue;};
        let mut style=capture_appearance(c)?;
        // Canvas geometry is resolved from the layout settings on the
        // destination; do not retain a source-aspect-dependent fit transform.
        if style.canvas.is_some(){
            style.scale=1.0;style.x=0.0;style.y=0.0;style.rotation=0.0;
            style.stretch_x=1.0;style.stretch_y=1.0;
        }
        let pool=roles.entry(role.into()).or_default();
        if !pool.contains(&style) {pool.push(style);}
        if pool.len()>MAX_VARIANTS {return Err("Too many distinct feature settings in one scope".into());}
    }
    // Canonical order is independent of the source clip sequence.
    for pool in roles.values_mut() {
        pool.sort_by_cached_key(|s|serde_json::to_string(s).unwrap_or_default());
    }
    // Parent appearances are independent of source compound identities.
    let mut compound_styles=Vec::new();
    for (_,mut parent) in crate::compound::parent_styles(timeline).map_err(|e|e.to_string())?{
        parent.effects=portable_chain(&parent.effects)?;
        // Native normalized keys are style controls, not timeline placement.
        // Never retain generated ownership snapshots/recipes with source identity.
        parent.motion=None;
        if !compound_styles.contains(&parent){compound_styles.push(parent);}
    }
    compound_styles.sort_by_cached_key(|s|serde_json::to_string(s).unwrap_or_default());
    if compound_styles.len()>MAX_VARIANTS{return Err("Too many compound styles".into());}
    let caption_preset=project.extra.get("captionPreset").map(caption_config).transpose()?;
    let timeline_background=portable_background(&timeline.background).then(||timeline.background.clone());
    if roles.is_empty() && compound_styles.is_empty() && caption_preset.is_none() && timeline_background.as_ref().is_none_or(Background::is_none) {
        return Err("No project feature settings to save".into());
    }
    Ok(ProjectStyle {version:1,roles,caption_preset,timeline_background,compound_styles,authoring:None})
}

/// Style application settings for one destination clip.
pub struct SlotPlan {
/// Base clip whose appearance is reused.
pub base:Clip,
/// Native settings to preserve or apply.
pub settings:Value}
/// Native edits and accounting for a style application.
pub struct ApplyPlan {
/// Native commands that apply the style.
pub commands: Vec<Command>,
/// Number or identifiers of applicable targets.
pub targets: usize,
/// Number of incompatible items skipped.
pub skipped: usize,
/// Per-clip style application plans.
pub slots:Vec<SlotPlan>,
/// Optional editor authoring settings.
pub authoring:Option<AuthoringSettings> }

/// Resolve destination scopes only at application time. Multiple distinct
/// settings for a role are cycled in canonical order, not by source media IDs
/// or original placement. Locked/generated Canvas/compound children are
/// protected; source timing and target text/word timing are never rewritten.
pub fn plan(style: &ProjectStyle, project: &Project, locked: &[String]) -> Result<ApplyPlan,String> {
    if style.version!=1 || style.compound_styles.len()>MAX_VARIANTS || style.roles.values().any(|v|v.is_empty()||v.len()>MAX_VARIANTS) {
        return Err("Unsupported project style schema".into());
    }
    if let Some(draft)=&style.authoring{draft.validate()?;}
    let timeline=project.active();
    if timeline.clips.len()>MAX_CLIPS {return Err("Project style exceeds native target limit".into());}
    let frame=1.0/timeline.video.rate().max(1.0);
    let mut commands=Vec::new();
    let mut slots=Vec::new();
    let mut targets=0;let mut skipped=0;
    let mut indices:BTreeMap<&str,usize>=BTreeMap::new();
    let mut clips:Vec<_>=timeline.clips.iter().collect();
    clips.sort_by(|a,b|a.start.total_cmp(&b.start).then_with(||a.id.cmp(&b.id)));
    for c in clips {
        let Some(role)=role(c) else {continue;};
        let Some(pool)=style.roles.get(role) else {continue;};
        if locked.contains(&c.track_id) || timeline.track(&c.track_id).is_none_or(|t|!t.visible)
            || (crate::drag_edit::group_of(c).is_some() && !role.starts_with("overlay"))
            || c.extra.contains_key("maskStack") || c.extra.contains_key("matteBinding") {
            skipped+=1;continue;
        }
        // Never overwrite manually authored keys or a manually edited preset.
        if !c.keys.is_empty() && crate::motion_preset::generated_ownership(c).is_none() {
            skipped+=1;continue;
        }
        if role.starts_with("overlay") && crate::drag_edit::group_of(c).is_some(){
            let group=crate::drag_edit::group_of(c).expect("grouped overlay");
            if timeline.clips.iter().filter(|other|crate::compound::contains(other,group)).any(|other|
                locked.contains(&other.track_id)||timeline.track(&other.track_id).is_none_or(|t|!t.visible)
                ||other.extra.contains_key("canvasOwner")||other.extra.contains_key("gpuCaptionSource")
                ||other.extra.contains_key("captionWords")||other.detached_from.is_some()){
                skipped+=1;continue;
            }
        }
        let index=indices.entry(role).or_default();
        let a=&pool[*index%pool.len()];*index+=1;
        // Existing authored Canvas layouts may only be changed by the
        // existing Canvas command. Never copy their generated companion IDs.
        if crate::motion_preset::has_canvas_preset(c)&&a.canvas.is_none()&&a.motion.as_ref().is_none_or(|m| m.preset != crate::unified_motion::ID){skipped+=1;continue;}
        let canvas=if let Some(config)=&a.canvas{
            if !c.kind.is_visual() {skipped+=1;continue;}
            let mut config=config.clone();
            if !config.headline.text.is_empty()||!config.badge.text.is_empty()||config.adaptive_palette.is_some(){
                return Err("Project style contains source Canvas content".into());
            }
            // Preserve existing destination label content if present. Never
            // create headline/badge copy from the source.
            if let Some(old)=c.extra.get("canvasPreset").and_then(|v|serde_json::from_value::<crate::canvas_preset::Config>(v.clone()).ok()){
                config.headline.text=old.headline.text;
                config.badge.text=old.badge.text;
            }
            if config.headline.text.is_empty(){config.headline.enabled=false;}
            if config.badge.text.is_empty(){config.badge.enabled=false;}
            config.validate()?;
            if !crate::canvas_preset::conflicts(project,std::slice::from_ref(&c.id)).is_empty(){
                skipped+=1;continue;
            }
            Some(config)
        }else{None};
        let mut patch=ClipPatch {opacity:Some(a.opacity),flip_h:Some(a.flip_h),flip_v:Some(a.flip_v),
            blend:Some(a.blend.clone()),video_effects:Some(portable_chain(&a.effects)?),
            filters:Some(portable_chain(&a.filters)?),..Default::default()};
        if let Some(b)=&a.background {
            if !portable_background(b) {return Err("Media-based background is not a project style setting".into());}
            patch.background=Some(Some(b.clone()));
        }
        if let Some(mask)=a.mask {patch.mask=Some(Some(mask));}
        if let (Some(value),Some(target))=(&a.text_style,&c.text) {
            patch.text=Some(Some(decode_text(value,target)?));
        }
        if c.kind==ClipKind::Shape {patch.shape_fill=a.shape_fill.clone();patch.shape_stroke=a.shape_stroke.clone();}
        if c.kind.is_visual() {
            // Resolve an adjacent incoming cut in the destination, not the source.
            let t=a.transition.as_ref().or_else(||pool.iter().find_map(|s|s.transition.as_ref()));
            if let Some(t)=t {
                if !portable_id(&t.id) {return Err("Invalid transition preset ID".into());}
                if let Some(prev)=timeline.clips.iter().find(|p|p.id!=c.id&&p.track_id==c.track_id
                    &&p.kind.is_visual()&&(p.start+p.duration-c.start).abs()<frame/2.0) {
                    let max=prev.duration.min(c.duration);
                    if max>=frame {
                        let mut t=t.clone();t.duration=t.duration.max(frame).min(max);
                        patch.transition_in=Some(Some(t));patch.random_transition_signature=Some(None);
                    }
                }
            }
        }
        // Retire an owned motion before applying new authored channels.
        // Otherwise restoring its old mask/background could undo the style patch.
        if canvas.is_none()&&a.motion.is_none()&&!a.keys.is_empty()
            &&crate::motion_preset::generated_ownership(c).is_some(){
            commands.push(Command::ClearGeneratedMotion{clip_id:c.id.clone(),expected_keys:c.keys.clone()});
        }
        let restores_label=patch.text.is_some();
        commands.push(Command::UpdateClip {clip_id:c.id.clone(),patch});
        // Text style updates normally derive the label from the words; a
        // style transfer must preserve the destination's existing label.
        if restores_label {
            commands.push(Command::UpdateClip{clip_id:c.id.clone(),patch:ClipPatch{
                name:Some(c.name.clone()),..Default::default()}});
        }
        if canvas.is_none()||a.motion.as_ref().is_some_and(|m|m.preset==crate::unified_motion::ID){commands.push(Command::SetClipTransform {clip_id:c.id.clone(),scale:Some(a.scale),
            offset_x:Some(a.x),offset_y:Some(a.y),rotation:Some(a.rotation),
            stretch_x:Some(a.stretch_x),stretch_y:Some(a.stretch_y)});}
        if let Some(m)=a.motion.as_ref().filter(|m|canvas.is_none()||m.preset==crate::unified_motion::ID) {
            if !c.kind.is_visual() {return Err("Motion preset requires a picture scope".into());}
            let mut base=(**c).clone();
            base.scale=a.scale;base.offset_x=a.x;base.offset_y=a.y;base.rotation=a.rotation;
            base.opacity=a.opacity;base.stretch_x=a.stretch_x;base.stretch_y=a.stretch_y;
            if let Some(settings)=&m.slot_settings{
                let settings=portable_slots(settings).ok_or("Invalid portable IN/OUT controls")?;
                slots.push(SlotPlan{base,settings});
            }else if let Some(extra)=m.smart_extra{
                let id=m.preset.replacen("smart-motion.","canvas-motion.",1);
                let preset=crate::canvas_motion::CanvasMotionPreset::ALL.into_iter().find(|p|p.id()==id).ok_or("Unknown Smart Motion preset")?;
                let mut controls:crate::canvas_motion::CanvasMotionControls=serde_json::from_value(m.controls.clone()).map_err(|e|e.to_string())?;
                if !controls.valid_smart()||!extra.valid(){return Err("Invalid Smart Motion controls".into());}
                controls.seed=c.id.bytes().fold(0u64,|h,b|h.wrapping_mul(31).wrapping_add(u64::from(b)));
                commands.push(preset.smart_command_with(&base,frame,controls,extra).map_err(|e|format!("Smart Motion: {e:?}"))?);
            }else{
            let mut recipe=crate::motion_wire::recipe(frame,m.controls.clone());
            let canvas_style=if crate::canvas_motion::CanvasMotionPreset::ALL.into_iter().any(|p| p.id() == m.preset) {
                let mut controls:crate::canvas_motion::CanvasMotionControls=serde_json::from_value(m.controls.clone()).map_err(|e|e.to_string())?;
                if !controls.valid(){return Err("Invalid Canvas motion settings".into());}
                // Seed is newly derived from the destination identity and is
                // never persisted in the portable template.
                controls.seed=c.id.bytes().fold(0u64,|h,b|h.wrapping_mul(31).wrapping_add(u64::from(b)));
                recipe=crate::motion_wire::recipe(frame,controls);
                let mask=m.corner_radius.and_then(|radius|project.media_by_id(&c.media_id)
                    .and_then(|media|Some((media.width?,media.height?)))
                    .and_then(|(w,h)|crate::canvas_motion::rounded_mask(w,h,radius)));
                Some((controls.blur,mask))
            } else {None};
            let keys=crate::motion_wire::regenerate(&serde_json::to_value(&base).map_err(|e|e.to_string())?,&m.preset,&recipe)
                .ok_or("Motion settings cannot be regenerated on the destination")?;
            commands.push(Command::ApplyGeneratedMotion{clip_id:c.id.clone(),expected_keys:c.keys.clone(),
                keys,preset:m.preset.clone(),canvas_style,recipe:Some(recipe)});
            }
        }else if canvas.is_none()&&!a.keys.is_empty(){
            if a.keys.len()>2048{return Err("Style keyframe budget exceeded".into());}
            for key in &a.keys{
                if key.property==crate::model::KeyProperty::Volume||key.property.is_mask()&&a.mask.is_none(){continue;}
                commands.push(Command::SetClipKey{clip_id:c.id.clone(),property:key.property,at:key.at,value:key.value,ease:key.ease});
            }
        }
        if let Some(config)=canvas {
            commands.push(Command::ApplyCanvasPreset{config,targets:vec![c.id.clone()],locked_tracks:locked.to_vec()});
        }
        targets+=1;
    }
    if !style.compound_styles.is_empty(){
        let nodes=crate::compound::nodes(timeline).map_err(|e|e.to_string())?;
        let current=crate::compound::parent_styles(timeline).map_err(|e|e.to_string())?;
        let mut eligible:Vec<_>=nodes.values().filter(|n|n.member_ids.len()>=2).collect();
        eligible.sort_by(|a,b|a.origin.total_cmp(&b.origin).then_with(||a.id.cmp(&b.id)));
        let mut index=0;
        for node in eligible{
            if node.member_ids.iter().any(|id|timeline.clip(id).is_none_or(|c|
                locked.contains(&c.track_id)||timeline.track(&c.track_id).is_none_or(|t|!t.visible)
                ||c.extra.contains_key("canvasOwner")||c.extra.contains_key("gpuCaptionSource")||c.kind==ClipKind::Audio))
                ||current.get(&node.id).is_some_and(|s|!s.keys.is_empty()){
                skipped+=1;continue;
            }
            let parent=style.compound_styles[index%style.compound_styles.len()].clone();index+=1;
            if parent.motion.is_some(){return Err("Nonportable compound motion ownership".into());}
            portable_chain(&parent.effects)?;parent.validate().map_err(|e|e.to_string())?;
            commands.push(Command::SetCompoundStyle{group_id:node.id.clone(),style:Some(parent),locked_tracks:locked.to_vec()});
            targets+=1;
        }
    }
    if let Some(value)=&style.caption_preset {
        commands.push(Command::SetCaptionPresetSettings{settings:caption_config(value)?});
    }
    if let Some(background)=&style.timeline_background {
        if !portable_background(background){return Err("Nonportable timeline background".into());}
        commands.push(Command::SetTimelineBackground{timeline_id:timeline.id.clone(),background:background.clone()});
    }
    if commands.is_empty(){return Err("No compatible editable destination settings".into());}
    Ok(ApplyPlan{commands,targets,skipped,slots,authoring:style.authoring.clone()})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn motion_style_capture_uses_catalogue_without_requiring_a_canvas_layout() {
        use crate::canvas_motion::{CanvasMotionControls, CanvasMotionPreset};
        for preset in CanvasMotionPreset::ALL {
            let mut clip = Clip::blank("source", "T1", ClipKind::Image, "image", 0.0, 8.0);
            let controls = CanvasMotionControls { seed: 42, ..Default::default() };
            let recipe = crate::motion_wire::recipe(1.0 / 30.0, controls);
            let keys = crate::motion_wire::regenerate(
                &serde_json::to_value(&clip).unwrap(), preset.id(), &recipe,
            ).unwrap();
            crate::motion_preset::replace_generated_with_recipe(
                &mut clip, &[], keys, preset.id().into(), None, Some(recipe),
            ).unwrap();
            assert!(!crate::motion_preset::has_canvas_preset(&clip));
            let captured = capture_motion(&clip).unwrap();
            assert_eq!(captured.preset, preset.id());
            assert_eq!(captured.controls["seed"], 0);
            let portable_recipe = crate::motion_wire::recipe(1.0 / 30.0, captured.controls);
            assert!(crate::motion_wire::regenerate(
                &serde_json::to_value(&clip).unwrap(), preset.id(), &portable_recipe,
            ).is_some());
        }
    }

    #[test]
    fn text_settings_never_contain_source_words() {
        let source = TextStyle { content: "PRIVATE SOURCE TRANSCRIPT".into(), font_size: 0.05, color: "#ffff00".into(), ..Default::default() };
        let saved=style_only(&source).unwrap();
        assert!(saved.get("content").is_none());
        assert!(saved.get("karaokeWords").is_none());
        assert!(!saved.to_string().contains("PRIVATE SOURCE TRANSCRIPT"));
        let destination = TextStyle { content: "DESTINATION WORDS".into(), ..Default::default() };
        let applied=decode_text(&saved,&destination).unwrap();
        assert_eq!(applied.content,destination.content);
        assert_eq!(applied.font_size,source.font_size);
        assert_eq!(applied.color,source.color);
    }
    #[test]
    fn canvas_settings_drop_source_labels_and_sampled_colors() {
        let mut clip=Clip::blank("source-clip", "source-track", ClipKind::Image, "source image", 0.0, 2.0);
        let mut config=crate::canvas_preset::Config::preset(1).unwrap();
        config.headline.text="PRIVATE HEADLINE".into();
        config.badge.text="PRIVATE BADGE".into();
        config.adaptive_palette=Some(["#112233".into(),"#445566".into()]);
        clip.extra.insert("canvasPreset".into(),serde_json::to_value(config).unwrap());
        let portable=portable_canvas(&clip).unwrap().unwrap();
        assert!(portable.headline.text.is_empty());
        assert!(portable.badge.text.is_empty());
        assert!(portable.adaptive_palette.is_none());
        let saved=serde_json::to_string(&portable).unwrap();
        assert!(!saved.contains("PRIVATE"));
        assert!(!saved.contains("source-clip"));
    }
    #[test]
    fn slot_settings_reject_source_identifiers() {
        let valid=json!({"in":{"presetIndex":8,"durationSeconds":0.8,"settings":{"strength":1.0}}});
        assert!(portable_slots(&valid).is_some());
        let invalid=json!({"in":{"presetIndex":8,"durationSeconds":0.8,"settings":{"mediaId":"source-media"}}});
        assert!(portable_slots(&invalid).is_none());
    }
    #[test]
    fn source_media_reference_cannot_be_a_background_setting() {
        assert!(!portable_background(&Background::Image{media_id:"source-media-id".into()}));
        assert!(portable_background(&Background::Blur{amount:0.65}));
    }
}
