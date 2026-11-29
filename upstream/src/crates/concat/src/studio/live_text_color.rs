// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native title and grading operations inside the production checkpoint.
use super::*;
use serde_json::{Value,json};

fn number(v:&Value,min:f64,max:f64)->Result<f64,ApiError>{
    v.as_f64().filter(|n|n.is_finite()&&*n>=min&&*n<=max)
        .ok_or_else(||invalid("Numeric value outside native bounds"))
}

fn title_style(base:&TextStyle,patch:&Value)->Result<TextStyle,ApiError>{
    let mut value=serde_json::to_value(base).map_err(|e|ApiError::failed(e.to_string()))?;
    for (key,entry) in patch.as_object().ok_or_else(||invalid("Text style must be an object"))? {
        if matches!(key.as_str(),"color"|"strokeColor"|"background") {
            let color=entry.as_str().ok_or_else(||invalid("Expected hex color"))?;
            if !(key=="background"&&color.is_empty()) &&
                !(matches!(color.len(),7|9)&&color.starts_with('#')&&color[1..].bytes().all(|b|b.is_ascii_hexdigit())){
                return Err(invalid("Use #RRGGBB or #RRGGBBAA"));
            }
        }
        if key=="content" && entry.as_str().is_none_or(|s|s.trim().is_empty()){
            return Err(invalid("Text cannot be blank"));
        }
        value[key]=entry.clone();
    }
    let style:TextStyle=serde_json::from_value(value).map_err(|e|invalid(&format!("Invalid text style: {e}")))?;
    Ok(style.tidy())
}

fn is_title(c:&model::Clip)->bool {
    c.kind==model::ClipKind::Text && !c.extra.contains_key("canvasOwner")
        && !c.extra.contains_key("gpuCaptionSource") && !c.extra.contains_key("captionWords")
        && c.text.as_ref().is_some_and(|t|!t.karaoke&&t.karaoke_words.is_empty())
}
fn title_commands(id:&str,op:&Value)->Result<Vec<Command>,ApiError>{
    let mut commands=Vec::new();
    if let Some(t)=op.get("transform"){
        commands.push(Command::SetClipTransform{clip_id:id.to_owned(),scale:t["scale"].as_f64(),
            offset_x:t["offsetX"].as_f64(),offset_y:t["offsetY"].as_f64(),rotation:t["rotation"].as_f64(),
            stretch_x:None,stretch_y:None});
    }
    if let Some(keys)=op["keys"].as_array(){
        for key in keys {
            let mut raw=key.clone();
            raw["op"]=json!("setClipKey");raw["clipId"]=json!(id);
            let property=raw["property"].as_str().ok_or_else(||invalid("Missing key property"))?;
            let (lo,hi)=match property{"scale"=>(0.05,8.0),"opacity"=>(0.0,1.0),"offsetX"|"offsetY"=>(-3.0,3.0),"rotation"=>(-180.0,180.0),_=>return Err(invalid("Unsupported title key"))};
            number(&raw["value"],lo,hi)?;
            if let Some(ease)=raw["ease"].as_array(){
                number(&ease[0],0.0,1.0)?;number(&ease[2],0.0,1.0)?;
                number(&ease[1],-10.0,10.0)?;number(&ease[3],-10.0,10.0)?;
            }
            let command=serde_json::from_value(raw).map_err(|e|invalid(&format!("Invalid title key: {e}")))?;
            commands.push(command);
        }
    }
    Ok(commands)
}

pub(super) fn adjustment_catalogue()->Result<Value,ApiError>{
    let package=Studio::effect_package("concat.adjust").ok_or_else(||invalid("Native Adjust package unavailable"))?;
    let entries:Vec<_>=package.manifest.params.iter().map(|p|{
        let kind=match p.kind{ParamType::Float=>"scalar",ParamType::Wheel=>"wheel",ParamType::Curve=>"curve",_=>"unsupported"};
        let mut item=json!({"id":p.key,"name":p.label,"family":"adjustment","category":p.group,
            "type":kind,"min":p.min,"max":p.max,"default":p.default,"unit":p.unit,"step":p.step,
            "tool":"batch_edit","action":"bulk_color","reset":null});
        if p.kind==ParamType::Wheel{item["wheel"]=json!({"x":[-1,1],"y":[-1,1],"master":[p.min,p.max],"constraint":"unit disc"});}
        if p.kind==ParamType::Curve{item["curve"]=json!({"maxPoints":concat_effects::manifest::MAX_CURVE_POINTS,"coordinates":[0,1],"encoding":"array of {x,y}, strictly increasing x"});}
        item
    }).collect();
    Ok(json!(entries))
}

fn adjustment_chain(chain:&[AppliedFilter],settings:&Value)->Result<Vec<AppliedFilter>,ApiError>{
    let package=Studio::effect_package("concat.adjust").ok_or_else(||invalid("Native Adjust package unavailable"))?;
    let fields=settings.as_object().filter(|o|!o.is_empty()&&o.len()<=20).ok_or_else(||invalid("Supply native adjustment settings"))?;
    let mut next=chain.to_vec();
    if next.iter().filter(|e|e.id=="concat.adjust").count()>1{return Err(refused("Duplicate Adjust links; resolve in editor first"));}
    let index=next.iter().position(|e|e.id=="concat.adjust");
    let mut entry=index.map(|i|next[i].clone()).unwrap_or_else(||AppliedFilter::new("concat.adjust"));
    for (key,value) in fields {
        let p=package.manifest.params.iter().find(|p|p.key==*key).ok_or_else(||invalid("Unknown native adjustment key"))?;
        let prefix=format!("{key}.");
        if entry.keys.iter().any(|(held,keys)|!keys.is_empty()&&(held==key||held.starts_with(&prefix))){
            return Err(refused("Authored adjustment keyframes protected; edit them explicitly"));
        }
        match p.kind {
            ParamType::Float=>{
                if value.is_null(){entry.params.remove(key);}
                else{entry.params.insert(key.clone(),number(value,p.min,p.max)?);}
            }
            ParamType::Wheel=>{
                let [x,y,m]=grading::wheel_keys(key);
                if value.is_null(){for k in [&x,&y,&m]{entry.params.remove(k);}continue;}
                let obj=value.as_object().filter(|o|!o.is_empty()&&o.keys().all(|k|matches!(k.as_str(),"x"|"y"|"master")))
                    .ok_or_else(||invalid("Wheel expects x, y, master"))?;
                let nx=if let Some(v)=obj.get("x"){number(v,-1.0,1.0)?}else{entry.params.get(&x).copied().unwrap_or(0.0)};
                let ny=if let Some(v)=obj.get("y"){number(v,-1.0,1.0)?}else{entry.params.get(&y).copied().unwrap_or(0.0)};
                if nx*nx+ny*ny>1.00000001{return Err(invalid("Wheel puck must be inside unit disc"));}
                if obj.contains_key("x"){entry.params.insert(x,nx);}
                if obj.contains_key("y"){entry.params.insert(y,ny);}
                if let Some(v)=obj.get("master"){entry.params.insert(m,number(v,p.min,p.max)?);}
            }
            ParamType::Curve=>{
                grading::clear_curve(&mut entry.params,key);
                if value.is_null(){continue;}
                let points=value.as_array().filter(|a|(2..=concat_effects::manifest::MAX_CURVE_POINTS).contains(&a.len()))
                    .ok_or_else(||invalid("Curve needs 2–8 points or null reset"))?;
                let mut prev=-1.0;
                for (i,point) in points.iter().enumerate(){
                    if !point.as_object().is_some_and(|o|o.len()==2&&o.contains_key("x")&&o.contains_key("y")){return Err(invalid("Curve point requires x and y"));}
                    let x=number(&point["x"],0.0,1.0)?;let y=number(&point["y"],0.0,1.0)?;
                    if x<=prev{return Err(invalid("Curve x coordinates must be strictly increasing"));}
                    prev=x;
                    if grading::set_curve_point(&mut entry.params,key,i as i32,x,y).is_none(){return Err(invalid("Native curve rejected point"));}
                }
            }
            _=>return Err(invalid("Unsupported native adjustment parameter type")),
        }
    }
    if let Some(i)=index {
        // Remove an empty active default link; keep bypassed links and keys.
        if entry.params.is_empty()&&entry.keys.is_empty()&&entry.enabled{next.remove(i);}
        else{next[i]=entry;}
    }else if !entry.params.is_empty(){next.insert(0,entry);}
    Ok(next)
}

impl Studio {
    pub(super) fn live_color_operation(&mut self,op:&Value)->Result<Reply,ApiError>{
        if !self.production_transaction{return Err(refused("Color operation requires production batch"));}
        if !op.as_object().is_some_and(|o|o.keys().all(|k|matches!(k.as_str(),"action"|"mode"|"clipIds"|"target"|"settings")))||op["mode"]!="set"{
            return Err(invalid("Invalid bulk_color fields"));
        }
        let ids={
            let timeline=self.timeline();
            let editable=timeline.tracks.iter().filter(|t|t.visible&&!self.locked(&t.id)).map(|t|t.id.as_str()).collect::<std::collections::HashSet<_>>();
            resolve_native_targets(timeline,&self.selection,&editable,op)?
        };
        let before=serde_json::to_value(self.project()).map_err(|e|ApiError::failed(e.to_string()))?;
        let mut commands=Vec::new();
        for id in &ids {
            let c=self.clip(id).ok_or_else(||refused("Color target disappeared"))?;
            let effects=adjustment_chain(&c.video_effects,&op["settings"])?;
            if effects!=c.video_effects {commands.push(Command::UpdateClip{clip_id:id.clone(),patch:ClipPatch{video_effects:Some(effects),..Default::default()}});}
        }
        if commands.is_empty(){return Err(refused("No adjustment change"));}
        let view=self.apply_result(Command::Batch{commands}).map_err(ApiError::failed)?;
        let result=serde_json::to_value(view).map_err(|e|ApiError::failed(e.to_string()))?;
        reported_view(&before,result,&ids,true)
    }

    pub(super) fn live_text_operation(&mut self,op:&Value)->Result<Reply,ApiError>{
        if !self.production_transaction{return Err(refused("Text operation requires production batch"));}
        concat_mcp::production::validate_text_operation(op)?;
        let action=op["action"].as_str().ok_or_else(||invalid("Missing text action"))?;
        let before=serde_json::to_value(self.project()).map_err(|e|ApiError::failed(e.to_string()))?;
        if action=="text_add"{
            let track=op["trackId"].as_str().ok_or_else(||invalid("Missing text track"))?;
            if !self.timeline().tracks.iter().any(|t|t.id==track&&t.visible&&!self.locked(&t.id)){
                return Err(refused("Text destination must be a visible unlocked track"));
            }
            let start=number(&op["start"],0.0,14400.0)?;
            let duration=number(&op["duration"],0.017,14400.0)?;
            if start+duration>14400.0{return Err(invalid("Text exceeds supported timeline range"));}
            if op["style"]["content"].as_str().is_none_or(|s|s.trim().is_empty()){return Err(invalid("Supply title content"));}
            let style=title_style(&TextStyle::default(),&op["style"])?;
            let view=self.apply_result(Command::AddTextClip{track_id:Some(track.to_owned()),above:false,start,
                style:Some(style),duration:Some(duration),offset_y:None}).map_err(ApiError::failed)?;
            let id=view.created_id.ok_or_else(||refused("Native title creation did not return an ID"))?;
            let clip=self.clip(&id).ok_or_else(||refused("Title was not created"))?;
            if clip.track_id!=track||(clip.start-start).abs()>1e-6||(clip.duration-duration).abs()>1e-6{
                return Err(refused("Title span is occupied; choose a free overlay track"));
            }
            let commands=title_commands(&id,op)?;
            if !commands.is_empty(){self.apply_result(Command::Batch{commands}).map_err(ApiError::failed)?;}
            return Ok(Reply::Document(json!({"productionReport":{"requested":1,"changed":1,"createdClipId":id}})));
        }
        let raw=op["clipIds"].as_array().ok_or_else(||invalid("Missing title targets"))?;
        let mut seen=std::collections::HashSet::new();
        let mut ids=Vec::new();
        let mut commands=Vec::new();
        let mut expected_timing=None;
        let timing=op.get("start").is_some()||op.get("trackId").is_some()||op.get("duration").is_some();
        if timing&&raw.len()!=1{return Err(invalid("Title timing edits require one explicit clip"));}
        for v in raw {
            let id=v.as_str().ok_or_else(||invalid("Invalid title target"))?;
            if !seen.insert(id){return Err(invalid("Duplicate title target"));}
            let c=self.clip(id).filter(|c|is_title(c)).ok_or_else(||refused("Target is not an independent native title"))?;
            if !self.timeline().tracks.iter().any(|t|t.id==c.track_id&&t.visible&&!self.locked(&t.id)){
                return Err(refused("Title track is hidden or locked"));
            }
            ids.push(id.to_owned());
            if action=="text_edit"{
                if timing {
                    let start=op["start"].as_f64().unwrap_or(c.start);
                    let duration=op["duration"].as_f64().unwrap_or(c.duration);
                    let track=op["trackId"].as_str().unwrap_or(&c.track_id);
                    if start+duration>14400.0||!self.timeline().tracks.iter().any(|t|t.id==track&&t.visible&&!self.locked(&t.id)){
                        return Err(refused("Invalid title destination or timing"));
                    }
                    // Shorten before relocating, lengthen after relocating.
                    if duration<c.duration{
                        commands.push(Command::TrimClip{clip_id:id.to_owned(),edge:TrimEdge::End,delta:duration-c.duration,ripple:false});
                    }
                    if start!=c.start||track!=c.track_id.as_str(){
                        commands.push(Command::MoveClips{moves:vec![ClipMove{clip_id:id.to_owned(),track_id:track.to_owned(),start}]});
                    }
                    if duration>c.duration{
                        commands.push(Command::TrimClip{clip_id:id.to_owned(),edge:TrimEdge::End,delta:duration-c.duration,ripple:false});
                    }
                    expected_timing=Some((id.to_owned(),track.to_owned(),start,duration));
                }
                if let Some(style)=op.get("style"){
                    let text=title_style(c.text.as_ref().expect("title style"),style)?;
                    commands.push(Command::UpdateClip{clip_id:id.to_owned(),patch:ClipPatch{text:Some(Some(text)),..Default::default()}});
                }
                commands.extend(title_commands(id,op)?);
            }
        }
        if action=="text_remove"{commands.push(Command::RemoveClips{clip_ids:ids.clone(),ripple:false});}
        if commands.is_empty(){return Err(invalid("No title changes requested"));}
        let view=self.apply_result(Command::Batch{commands}).map_err(ApiError::failed)?;
        if let Some((id,track,start,duration))=expected_timing{
            let clip=self.clip(&id).ok_or_else(||refused("Title disappeared"))?;
            if clip.track_id!=track||(clip.start-start).abs()>1e-6||(clip.duration-duration).abs()>1e-6{
                return Err(refused("Requested exact title timing was not accepted"));
            }
        }
        let result=serde_json::to_value(view).map_err(|e|ApiError::failed(e.to_string()))?;
        reported_view(&before,result,&ids,true)
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn adjust_partial_preserves_other_links_and_parameters(){
        let mut adjust=AppliedFilter::new("concat.adjust");
        adjust.params.insert("contrast".into(),20.0);
        let other=AppliedFilter::new("concat.exposure");
        let next=adjustment_chain(&[adjust,other.clone()],&json!({"brightness":10,"gain":{"master":0.2},"red":[{"x":0,"y":0},{"x":1,"y":0.8}]})).unwrap();
        assert_eq!(next[0].params["contrast"],20.0);
        assert_eq!(next[0].params["brightness"],10.0);
        assert_eq!(next[0].params["gain.m"],0.2);
        assert_eq!(next[1],other);
        assert!(adjustment_chain(&next,&json!({"temperature":100})).is_err());
        assert!(adjustment_chain(&next,&json!({"gain":{"x":1,"y":1}})).is_err());
        let reset=adjustment_chain(&next,&json!({"brightness":null,"red":null})).unwrap();
        assert!(!reset[0].params.contains_key("brightness"));
        assert!(!reset[0].params.contains_key("red.0.x"));
    }
    #[test]
    fn partial_title_style_keeps_existing_font_and_rejects_invalid_colors(){
        let mut base=TextStyle::default();base.font_family="Hanken Grotesk".into();
        let edited=title_style(&base,&json!({"content":"Heading","color":"#ffcc00"})).unwrap();
        assert_eq!(edited.font_family,base.font_family);assert_eq!(edited.content,"Heading");
        assert!(title_style(&base,&json!({"color":"bad"})).is_err());
    }
}
