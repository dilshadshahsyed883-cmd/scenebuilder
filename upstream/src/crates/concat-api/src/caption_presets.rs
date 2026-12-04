// SPDX-License-Identifier: AGPL-3.0-or-later
//! User-named caption looks. One local library shared by GUI and both MCP modes.
//! Native TextStyle and ordinary clip commands remain the sole editing engine.
use crate::ApiError;
use concat_project::{Command, model::{Clip, ClipKind, ClipKey, KeyProperty, TextAlign, TextStyle}};
use concat_project::commands::ClipPatch;
use serde::{Serialize,Deserialize};
use serde_json::{Value,json};
use std::{fs,path::{Path,PathBuf},io::Write};
/// A title's fields, every one optional, laid over the default style.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PresetStyle {
    content: Option<String>,
    font_family: Option<String>,
    font_size: Option<f64>,
    font_weight: Option<f64>,
    italic: Option<bool>,
    color: Option<String>,
    karaoke: Option<bool>,
    karaoke_color: Option<String>,
    karaoke_background: Option<String>,
    align: Option<String>,
    opacity: Option<f64>,
    stroke_width: Option<f64>,
    stroke_color: Option<String>,
    shadow: Option<bool>,
    background: Option<String>,
    background_radius: Option<f64>,
    background_padding_x: Option<f64>,
    background_padding_y: Option<f64>,
    line_height: Option<f64>,
    tracking: Option<f64>,
    word_spacing: Option<f64>,
    max_lines: Option<u32>,
    max_width: Option<f64>,
    max_height: Option<f64>,
}

impl PresetStyle {
    pub fn over(self, name: &str) -> TextStyle {
        let base = TextStyle::default();
        TextStyle {
            decoration:None, backdrop:None, background_fit:true,
            content: self.content.unwrap_or_else(|| name.to_owned()),
            font_family: self
                .font_family
                .unwrap_or_else(|| "Hanken Grotesk".to_owned()),
            font_size: self.font_size.unwrap_or(base.font_size).clamp(0.005, 1.0),
            font_weight: self
                .font_weight
                .unwrap_or(base.font_weight)
                .clamp(100.0, 900.0),
            italic: self.italic.unwrap_or(false),
            color: self.color.unwrap_or(base.color),
            karaoke: self.karaoke.unwrap_or(false),
            karaoke_color: self.karaoke_color.unwrap_or_default(),
            karaoke_background: self.karaoke_background.unwrap_or_default(),
            karaoke_words: Vec::new(),
            karaoke_word: None,
            align: match self.align.as_deref() {
                Some("left") => TextAlign::Left,
                Some("right") => TextAlign::Right,
                _ => TextAlign::Center,
            },
            opacity: self.opacity.unwrap_or(1.0).clamp(0.0, 1.0),
            stroke_width: self.stroke_width.unwrap_or(0.0).max(0.0),
            stroke_color: self.stroke_color.unwrap_or(base.stroke_color),
            shadow: self.shadow.unwrap_or(true),
            background: self.background.unwrap_or_default(),
            background_radius: self
                .background_radius
                .unwrap_or(base.background_radius)
                .max(0.0),
            background_padding_x: self
                .background_padding_x
                .unwrap_or(base.background_padding_x)
                .max(0.0),
            background_padding_y: self
                .background_padding_y
                .unwrap_or(base.background_padding_y)
                .max(0.0),
            line_height: self.line_height.unwrap_or(base.line_height).max(0.5),
            tracking: self.tracking.unwrap_or(0.0),
            word_spacing: self.word_spacing.unwrap_or(0.0).clamp(0.0,0.1),
            max_lines: self.max_lines.unwrap_or(0).min(3),
            max_width: self.max_width.unwrap_or(0.0).max(0.0),
            max_height: self.max_height.unwrap_or(0.0).max(0.0),
        }
    }
}


/// The GUI and headless backend read the same shipped preset definitions.
#[derive(Deserialize)]
struct ShippedCaption {
    id: String,
    name: String,
    #[serde(default)]
    style: PresetStyle,
}
const SHIPPED_CAPTIONS: &[&str] = &[
    include_str!("../../concat/text-presets/cuda-bold-highlight/preset.toml"),
    include_str!("../../concat/text-presets/cuda-cinematic-title/preset.toml"),
    include_str!("../../concat/text-presets/cuda-classic-subtitle/preset.toml"),
    include_str!("../../concat/text-presets/cuda-karaoke-highlight/preset.toml"),
    include_str!("../../concat/text-presets/cuda-minimal-clean/preset.toml"),
    include_str!("../../concat/text-presets/cuda-modern-accent/preset.toml"),
    include_str!("../../concat/text-presets/cuda-news-alert/preset.toml"),
    include_str!("../../concat/text-presets/cuda-preset-1-purple-word/preset.toml"),
    include_str!("../../concat/text-presets/cuda-preset-2-yellow-bar/preset.toml"),
];
fn shipped_caption(raw:&str)->Result<ShippedCaption,ApiError>{
    toml::from_str(raw).map_err(fail)
}
pub fn builtin_caption_catalogue(settings:bool)->Result<Vec<Value>,ApiError>{
    SHIPPED_CAPTIONS.iter().map(|raw|{
        let file=shipped_caption(raw)?;
        let mut row=json!({"id":file.id,"name":file.name,"family":"caption","tool":"caption_configure","custom":false});
        if settings{let mut style=file.style.over(&file.name);if style.max_width==0.0{style.max_width=0.88;}row["style"]=serde_json::to_value(style).map_err(fail)?;}
        Ok(row)
    }).collect()
}
pub fn builtin_caption_style(project:&concat_project::model::Project,id:&str)->Result<TextStyle,ApiError>{
    for raw in SHIPPED_CAPTIONS {
        let file=shipped_caption(raw)?;
        if file.id!=id{continue;}
        if let Some(style)=project.extra.get("captionPreset").filter(|old|old["presetId"]==id)
            .and_then(|old|old.get("style")).and_then(|v|serde_json::from_value::<TextStyle>(v.clone()).ok()){
            return Ok(style);
        }
        let mut style=file.style.over(&file.name);
        if style.max_width==0.0{style.max_width=0.88;}
        return Ok(style);
    }
    Err(invalid("Unknown built-in CUDA caption preset"))
}
/// Shared saved settings and worker request; preserve the selected narration and native look.
pub fn gpu_caption_configuration(project:&concat_project::model::Project,preset:&str,style:&TextStyle)->Vec<Command>{
    let range=concat_project::gpu_captions::group_range(project.extra.get("captionPreset").and_then(|v|v.get("wordGroup"))).ok().flatten();
    gpu_caption_configuration_with_range(project,preset,style,range)
}

/// Optional project-level phrase grouping; absence preserves legacy cue boundaries.
pub fn gpu_caption_configuration_with_range(project:&concat_project::model::Project,preset:&str,style:&TextStyle,range:Option<(usize,usize)>)->Vec<Command>{
    let mut commands=Vec::new();
    let mut wire_style = serde_json::to_value(style).unwrap_or_default();
    if let Some(fields) = wire_style.as_object_mut() {
        fields.remove("content");
        fields.remove("karaokeWords");
        fields.remove("karaokeWord");
    }
    // Keep the complete editable native style in captionPreset, but
    // transmit only renderer-supported fields to the Salad worker.
    // The worker's v1 validator rejects native-only fields such as
    // italic, align and tracking.
    let mut gpu_style = wire_style.clone();
    if let Some(fields) = gpu_style.as_object_mut() {
        fields.retain(|field, _| matches!(field.as_str(),
            "fontFamily" | "fontSize" | "fontWeight" | "color" |
            "strokeColor" | "strokeWidth" | "shadow" | "opacity" |
            "background" | "backgroundRadius" | "backgroundPaddingX" |
            "backgroundPaddingY" | "backgroundFit" | "decoration" | "backdrop" | "karaoke" | "karaokeColor" |
            "karaokeBackground" | "maxWidth" | "maxHeight" | "lineHeight" | "wordSpacing" | "maxLines"
        ));
    }
    let position = project.extra.get("captionPreset")
        .filter(|old| old.get("presetId").and_then(|p| p.as_str()) == Some(preset))
        .and_then(|old| old.get("position")).cloned()
        .unwrap_or_else(|| serde_json::json!({
            "anchor": "bottom-center", "offsetX": 0.0,
            "offsetY": 0.35, "safeMargin": 0.08
        }));
    // The worker takes normalized frame coordinates rather than the
    // native offset-from-centre representation of the saved preset.
    let gpu_position = serde_json::json!({
        "x": (0.5 + position.get("offsetX")
            .and_then(serde_json::Value::as_f64).unwrap_or(0.0)).clamp(0.0, 1.0),
        "y": (0.5 + position.get("offsetY")
            .and_then(serde_json::Value::as_f64).unwrap_or(0.35)).clamp(0.0, 1.0)
    });
    let existing_source = project.extra.get("gpuCaptionRequest")
        .and_then(|req| req.get("sourceClipId"))
        .and_then(|id| id.as_str())
        .filter(|id| project.active().clip(id).is_some_and(|c|
            matches!(c.kind, ClipKind::Audio | ClipKind::Video)))
        .map(str::to_owned);
    let narration = project.active().clips.iter()
        .find(|c| c.kind == ClipKind::Audio)
        .map(|c| c.id.clone());
    let video_with_sound = project.active().clips.iter()
        .find(|c| c.kind == ClipKind::Video
            && project.media.iter().any(|m|
                m.id == c.media_id && m.has_audio))
        .map(|c| c.id.clone());
    let source_id = existing_source.or(narration).or(video_with_sound);
    let mut settings = serde_json::json!({
            "version": 1, "presetId": preset,
            "generateOnGpu": true, "style": wire_style,
            "position": position, "sourceClipId": source_id
        });
    if let Some((min,max))=range { settings["wordGroup"]=serde_json::json!({"min":min,"max":max}); }
    commands.push(Command::SetCaptionPresetSettings { settings });
    if let Some(source_id) = source_id {
        // Preserve the exact one-of-nine gallery selection. PR #76
        // supports native IDs; collapsing them to classic loses style.
        let mut request=serde_json::json!({
                "version": 1, "sourceClipId": source_id,
                "model": "small", "language": null,
                "wordTimestamps": true, "preset": preset,
                "renderAfter": true, "style": gpu_style,
                "position": gpu_position
            });
        if let Some((min,max))=range { request["wordGroup"]=serde_json::json!({"min":min,"max":max}); }
        commands.push(Command::SetGpuCaptionRequest { request:Some(request) });
    } else {
        // The project setting still saves before narration exists;
        // do not hand the current worker an invalid sourceClipId.
        commands.push(Command::SetGpuCaptionRequest { request: None });
    }

    commands
}
/// Headless has no GUI selection. Only positively identified editable captions are restyled.
pub fn builtin_caption_commands(project:&concat_project::model::Project,preset:&str,editable:&std::collections::HashSet<&str>)->Result<Vec<Command>,ApiError>{
    builtin_caption_commands_with_options(project,preset,editable,&Value::Null)
}

/// Shared GUI-independent caption configuration, with optional native size and range.
pub fn builtin_caption_commands_with_options(project:&concat_project::model::Project,preset:&str,editable:&std::collections::HashSet<&str>,options:&Value)->Result<Vec<Command>,ApiError>{
    let mut style=builtin_caption_style(project,preset)?;
    if let Some(value)=options.get("fontSizePx") {
        let height=f64::from(project.active().video.height).max(6.0);
        let px=value.as_f64().filter(|v|v.is_finite()&&*v>=6.0&&*v<=height).ok_or_else(||invalid("Font size must be within 6 px and frame height"))?;
        style.font_size=(px/height).clamp(0.005,1.0);
    }
    if let Some(value)=options.get("maxLines") {
        style.max_lines=value.as_u64().filter(|v|*v<=3).ok_or_else(||invalid("Maximum lines must be 0–3"))? as u32;
    }
    if let Some(value)=options.get("wordSpacingPx") {
        let height=f64::from(project.active().video.height).max(1.0);
        let px=value.as_f64().filter(|v|v.is_finite()&&*v>=0.0&&*v<=height*0.1).ok_or_else(||invalid("Word spacing exceeds frame height limit"))?;
        style.word_spacing=px/height;
    }
    if let Some(value)=options.get("lineSpacing") {
        style.line_height=value.as_f64().filter(|v|v.is_finite()&&(0.5..=3.0).contains(v)).ok_or_else(||invalid("Line spacing must be between 0.5 and 3"))?;
    }
    let range=concat_project::gpu_captions::group_range(options.get("wordGroup").or_else(||project.extra.get("captionPreset").and_then(|v|v.get("wordGroup")))).map_err(fail)?;
    let restore_ids: Vec<String> = project.active().clips.iter()
        .filter(|c| editable.contains(c.track_id.as_str()) && concat_project::caption_preview::caption_hidden(c)
            && concat_project::caption_preview::caption_target(c)).map(|c| c.id.clone()).collect();
    let mut commands=Vec::new();
    if !restore_ids.is_empty() {
        commands.push(concat_project::caption_preview::visibility_command(restore_ids, false, true));
    }
    for clip in &project.active().clips {
        if clip.kind!=ClipKind::Text||!editable.contains(clip.track_id.as_str())||clip.extra.contains_key("canvasOwner")||
            !(clip.extra.contains_key("gpuCaptionSource")||clip.extra.contains_key("captionWords")||
              concat_project::caption_preview::caption_hidden(clip)||
              clip.text.as_ref().is_some_and(|t|!t.karaoke_words.is_empty())){continue;}
        let next=match concat_project::caption_preview::style_for_clip(clip,&style,preset){
            Ok(next)=>next,
            Err(_)=>{
                let mut plain=style.clone();plain.karaoke=false;plain.karaoke_background.clear();
                concat_project::caption_preview::style_for_clip(clip,&plain,preset).map_err(fail)?
            }
        };
        if clip.text.as_ref()!=Some(&next){
            commands.push(Command::UpdateClip{clip_id:clip.id.clone(),patch:ClipPatch{text:Some(Some(next)),..Default::default()}});
        }
    }
    let mut configuration=gpu_caption_configuration_with_range(project,preset,&style,range);
    if options.get("wordGroup").is_some(){
        let ids:Vec<_>=project.active().clips.iter().filter(|c|c.kind==ClipKind::Text&&editable.contains(c.track_id.as_str())&&c.extra.contains_key("gpuCaptionSource")&&!c.extra.contains_key("canvasOwner")).map(|c|c.id.clone()).collect();
        set_regroup_scope(&mut configuration,&ids);
    }
    commands.extend(configuration);
    Ok(commands)
}

/// The scope is a transient native operation argument, not saved preset metadata.
pub fn set_regroup_scope(commands:&mut [Command],ids:&[String]){
    if ids.is_empty(){return;}
    for command in commands{if let Command::SetCaptionPresetSettings{settings}=command{settings["regroupClipIds"]=serde_json::json!(ids);}}
}

const PREFIX:&str="custom-caption.";
const LIMIT:usize=256;
fn fail(e:impl std::fmt::Display)->ApiError{ApiError::failed(e.to_string())}
fn invalid(s:&str)->ApiError{ApiError::invalid(s)}
pub fn is_custom(id:&str)->bool{
    id.strip_prefix(PREFIX).is_some_and(|s|!s.is_empty()&&s.len()<=64&&s.bytes().all(|c|c.is_ascii_hexdigit()||c==b'-'))
}
pub fn is_caption(id:&str)->bool{id.starts_with("cuda-caption.")||is_custom(id)}
/// A pending worker ASR request could replace styled existing captions.
pub fn pending_gpu_request(project:&concat_project::model::Project)->bool{
    project.extra.get("gpuCaptionRequest").is_some_and(|v|!v.is_null()&&v.get("enabled").and_then(Value::as_bool)!=Some(false))
}
#[derive(Clone,Debug,Serialize,Deserialize,PartialEq)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct Preset{
    pub id:String,pub name:String,pub style:TextStyle,
    pub offset_x:f64,pub offset_y:f64,pub scale:f64,pub rotation:f64,pub opacity:f64,
    /// IN/OUT and any native title motion, stored as editable normalized keys.
    pub keys:Vec<ClipKey>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub word_group:Option<Value>,
}
const CHANNELS:[KeyProperty;5]=[KeyProperty::Scale,KeyProperty::OffsetX,KeyProperty::OffsetY,KeyProperty::Rotation,KeyProperty::Opacity];
fn name(value:&str)->Result<String,ApiError>{
    let s=value.trim();
    if s.is_empty()||s.chars().count()>80||s.chars().any(char::is_control){return Err(invalid("Preset name must contain 1–80 printable characters"));}
    Ok(s.to_owned())
}
fn eligible(c:&Clip)->bool{c.kind==ClipKind::Text&&c.text.is_some()&&!c.extra.contains_key("canvasOwner")}
impl Preset{
    pub fn capture(id:String,label:&str,clip:&Clip)->Result<Self,ApiError>{
        if !eligible(clip){return Err(invalid("Choose an existing caption or independent text clip"));}
        let mut style=clip.text.clone().expect("eligible title");
        style.content.clear();style.karaoke_words.clear();style.karaoke_word=None;style.background_fit=true;
        let preset=Self{id,name:name(label)?,style,word_group:None,offset_x:clip.offset_x,offset_y:clip.offset_y,
            scale:clip.scale,rotation:clip.rotation,opacity:clip.opacity,
            keys:clip.keys.iter().filter(|k|CHANNELS.contains(&k.property)).copied().collect()};
        preset.validate()?;Ok(preset)
    }
    fn validate(&self)->Result<(),ApiError>{
        if !is_custom(&self.id){return Err(invalid("Invalid custom caption preset ID"));}
        name(&self.name)?;
        concat_project::gpu_captions::group_range(self.word_group.as_ref()).map_err(fail)?;
        if self.keys.len()>2048||!self.style.content.is_empty()||!self.style.karaoke_words.is_empty()||
            ![self.offset_x,self.offset_y,self.scale,self.rotation,self.opacity].iter().all(|v|v.is_finite())||
            !(-3.0..=3.0).contains(&self.offset_x)||!(-3.0..=3.0).contains(&self.offset_y)||
            !(0.05..=8.0).contains(&self.scale)||!(0.0..=1.0).contains(&self.opacity)||
            self.keys.iter().any(|k|!CHANNELS.contains(&k.property)||!k.at.is_finite()||
                !(0.0..=1.0).contains(&k.at)||!k.value.is_finite()||!k.ease.0.iter().all(|v|v.is_finite())){
            return Err(invalid("Invalid custom caption transform or motion"));
        }
        Ok(())
    }
    /// Same style transplant as built-in captions; never copy words or timing.
    pub fn staged(&self,source:&Clip)->Result<Clip,ApiError>{
        self.validate()?;
        if !eligible(source){return Err(invalid("Custom caption preset target is not an independent text clip"));}
        let mut clip=source.clone();
        clip.text=Some(concat_project::caption_preview::style_for_clip(source,&self.style,&self.id).map_err(fail)?);
        clip.offset_x=self.offset_x;clip.offset_y=self.offset_y;clip.scale=self.scale;
        clip.rotation=self.rotation;clip.opacity=self.opacity;
        clip.keys.retain(|k|!CHANNELS.contains(&k.property));
        for k in &self.keys{clip.set_key(k.property,k.at,k.value,k.ease);}
        Ok(clip)
    }
    /// Native commands, shared by GUI/Live/Headless. An explicit apply replaces
    /// title transform motion, never the target's start, duration or transcript.
    pub fn commands(&self,source:&Clip)->Result<Vec<Command>,ApiError>{
        let next=self.staged(source)?;
        let id=&source.id;
        let mut out=vec![Command::UpdateClip{clip_id:id.clone(),patch:ClipPatch{
            text:Some(next.text),opacity:Some(next.opacity),..Default::default()}}];
        for property in CHANNELS{
            if source.keys.iter().any(|k|k.property==property){out.push(Command::ClearClipKeys{clip_id:id.clone(),property});}
        }
        out.push(Command::SetClipTransform{clip_id:id.clone(),scale:Some(next.scale),offset_x:Some(next.offset_x),
            offset_y:Some(next.offset_y),rotation:Some(next.rotation),stretch_x:None,stretch_y:None});
        for k in &self.keys{out.push(Command::SetClipKey{clip_id:id.clone(),property:k.property,at:k.at,value:k.value,ease:k.ease});}
        Ok(out)
    }
    pub fn regroup_command(&self,project:&concat_project::model::Project,ids:&[String])->Result<Option<Command>,ApiError>{
        let Some((min,max))=concat_project::gpu_captions::group_range(self.word_group.as_ref()).map_err(fail)? else{return Ok(None);};
        let clip_ids:Vec<_>=ids.iter().filter(|id|project.active().clip(id).is_some_and(|c|c.extra.contains_key("gpuCaptionSource"))).cloned().collect();
        Ok((!clip_ids.is_empty()).then_some(Command::RegroupCaptions{clip_ids,min_words:min,max_words:max}))
    }
    pub fn catalogue(&self,settings:bool)->Value{
        let mut row=json!({"id":self.id,"name":self.name,"family":"caption","custom":true,"tool":"caption_preset_library","mode":"apply"});
        if settings{row["settings"]=serde_json::to_value(self).unwrap_or_default();}
        row
    }
}
fn root(config:&Path,create:bool)->Result<Option<PathBuf>,ApiError>{
    if create{fs::create_dir_all(config).map_err(fail)?;}
    let dir=config.join("caption-presets-v1");
    match fs::symlink_metadata(&dir){
        Ok(m) if m.is_dir()&&!m.file_type().is_symlink()=>{},
        Ok(_)=>return Err(invalid("Unsafe caption preset directory")),
        Err(e) if e.kind()==std::io::ErrorKind::NotFound&&!create=>return Ok(None),
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>fs::create_dir(&dir).map_err(fail)?,
        Err(e)=>return Err(fail(e)),
    }
    let dir=dir.canonicalize().map_err(fail)?;
    if dir.parent()!=Some(config.canonicalize().map_err(fail)?.as_path()){return Err(invalid("Redirected caption preset directory"));}
    Ok(Some(dir))
}
fn path(root:&Path,id:&str)->Result<PathBuf,ApiError>{
    if !is_custom(id){return Err(invalid("Only user-created caption presets can be modified"));}
    Ok(root.join(format!("{id}.json")))
}
fn read_file(p:&Path)->Result<Preset,ApiError>{
    let m=fs::symlink_metadata(p).map_err(fail)?;
    if !m.is_file()||m.file_type().is_symlink()||m.len()>1024*1024{return Err(invalid("Unsafe caption preset file"));}
    let value:Preset=serde_json::from_slice(&fs::read(p).map_err(fail)?).map_err(fail)?;
    value.validate()?;
    if p.file_stem().and_then(|s|s.to_str())!=Some(value.id.as_str()){return Err(invalid("Caption preset ID mismatch"));}
    Ok(value)
}
pub fn list(config:&Path)->Result<Vec<Preset>,ApiError>{
    let Some(root)=root(config,false)? else{return Ok(vec![]);};
    let mut out=Vec::new();
    for entry in fs::read_dir(root).map_err(fail)?{
        let p=entry.map_err(fail)?.path();
        if p.extension().and_then(|s|s.to_str())==Some("json"){
            // Surface corrupted library records rather than silently losing a user's preset.
            out.push(read_file(&p)?);
            if out.len()>LIMIT{return Err(invalid("Caption preset library exceeds limit"));}
        }
    }
    out.sort_by(|a,b|a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));
    Ok(out)
}
pub fn get(config:&Path,id:&str)->Result<Preset,ApiError>{
    let root=root(config,false)?.ok_or_else(||invalid("No custom caption presets"))?;
    read_file(&path(&root,id)?)
}
fn unique_id()->Result<String,ApiError>{
    let t=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(fail)?.as_nanos();
    Ok(format!("{PREFIX}{t:x}-{:x}",std::process::id()))
}
fn write(root:&Path,preset:&Preset,replace:bool)->Result<(),ApiError>{
    let dest=path(root,&preset.id)?;
    if replace{read_file(&dest)?;}else if dest.exists(){return Err(invalid("Caption preset ID collision"));}
    let tmp=root.join(format!(".{}.{}.tmp",preset.id,unique_id()?));
    let data=serde_json::to_vec_pretty(preset).map_err(fail)?;
    let result=(||{
        let mut f=fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(&data)?;f.sync_all()?;drop(f);
        fs::rename(&tmp,&dest)
    })();
    if result.is_err(){let _=fs::remove_file(&tmp);}
    result.map_err(fail)
}
/// Save/update capture a reviewed native clip; rename/delete do not mutate a project.
pub fn edit(config:&Path,spec:&Value,source:Option<&Clip>)->Result<Value,ApiError>{
    if spec["confirm"]!=true{return Err(invalid("Confirm caption preset library action"));}
    let mode=spec["mode"].as_str().ok_or_else(||invalid("Missing caption preset mode"))?;
    let label=||spec["name"].as_str().ok_or_else(||invalid("Specify a preset name"));
    let id=||spec["id"].as_str().ok_or_else(||invalid("Specify a custom preset ID"));
    let source=||source.ok_or_else(||invalid("Specify a source caption"));
    let mut preset=match mode{
        "save"=>Preset::capture(unique_id()?,label()?,source()?)?,
        "update"=>{let old=get(config,id()?)?;let mut next=Preset::capture(old.id,&old.name,source()?)?;next.word_group=old.word_group;next},
        "rename"=>{let mut old=get(config,id()?)?;old.name=name(label()?)?;old},
        "delete"=>{let old=get(config,id()?)?;let r=root(config,false)?.ok_or_else(||invalid("No custom presets"))?;
            fs::remove_file(path(&r,&old.id)?).map_err(fail)?;
            return Ok(json!({"deleted":old.id,"projectChanged":false}));},
        _=>return Err(invalid("Unknown caption preset library action")),
    };
    if matches!(mode,"save"|"update") {if let Some(group)=spec.get("wordGroup"){concat_project::gpu_captions::group_range(Some(group)).map_err(fail)?;preset.word_group=Some(group.clone());}}
    preset.style.background_fit=true;
    preset.validate()?;
    let existing=list(config)?;
    if mode=="save"&&existing.len()>=LIMIT{return Err(invalid("Caption preset library is full"));}
    if existing.iter().any(|p|p.id!=preset.id&&p.name.eq_ignore_ascii_case(&preset.name)){return Err(invalid("Caption preset name already exists"));}
    let r=root(config,true)?.ok_or_else(||invalid("Cannot open caption preset library"))?;
    write(&r,&preset,mode!="save")?;
    Ok(json!({"preset":preset,"projectChanged":false}))
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn library_crud_round_trips_without_changing_project(){
        let dir=tempfile::tempdir().unwrap();
        let mut clip=Clip::blank("c1","t",ClipKind::Text,"Words",0.0,2.0);
        clip.text=Some(TextStyle::default());
        let saved=edit(dir.path(),&json!({"mode":"save","name":"Editorial","confirm":true}),Some(&clip)).unwrap();
        let id=saved["preset"]["id"].as_str().unwrap();
        assert_eq!(list(dir.path()).unwrap().len(),1);
        assert!(edit(dir.path(),&json!({"mode":"save","name":"Editorial","confirm":true}),Some(&clip)).is_err());
        let renamed=edit(dir.path(),&json!({"mode":"rename","id":id,"name":"New name","confirm":true}),None).unwrap();
        assert_eq!(renamed["preset"]["id"],id);
        clip.offset_x=0.2;
        edit(dir.path(),&json!({"mode":"update","id":id,"confirm":true}),Some(&clip)).unwrap();
        let updated=get(dir.path(),id).unwrap();assert_eq!(updated.name,"New name");assert_eq!(updated.offset_x,0.2);
        assert!(edit(dir.path(),&json!({"mode":"delete","id":id,"confirm":false}),None).is_err());
        edit(dir.path(),&json!({"mode":"delete","id":id,"confirm":true}),None).unwrap();
        assert!(list(dir.path()).unwrap().is_empty());
    }

    #[test]fn capture_and_reuse_keeps_target_words_and_duration(){
        let mut source=Clip::blank("s","t",ClipKind::Text,"Source",0.0,4.0);
        let mut style=TextStyle::default();style.content="Source words".into();style.background="#223344".into();style.font_size=0.075;
        source.text=Some(style);source.offset_y=0.32;
        source.set_key(KeyProperty::Opacity,0.0,0.0,Default::default());
        source.set_key(KeyProperty::Opacity,0.2,1.0,Default::default());
        source.set_key(KeyProperty::Opacity,0.8,1.0,Default::default());
        source.set_key(KeyProperty::Opacity,1.0,0.0,Default::default());
        let p=Preset::capture("custom-caption.abc".into(),"Editorial",&source).unwrap();
        let mut target=source.clone();target.start=9.0;target.duration=2.0;target.text.as_mut().unwrap().content="Different words".into();
        let out=p.staged(&target).unwrap();
        assert_eq!(out.text.unwrap().content,"Different words");assert_eq!(out.start,9.0);assert_eq!(out.duration,2.0);
        assert_eq!(out.keys,source.keys);assert_eq!(out.offset_y,0.32);assert!(p.style.content.is_empty());
    }
}
