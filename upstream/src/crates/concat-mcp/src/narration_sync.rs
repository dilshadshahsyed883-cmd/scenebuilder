// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only narration cue planner. Reuses the existing transcript, recipe
//! compiler, native keyframe engine and native audio clips. No cloud call.
use crate::{backend::Backend,production};
use concat_api::{ApiError,ErrorCode,Request};
use serde_json::{Value,json};
use std::collections::{BTreeMap,HashSet};
fn invalid(s:&str)->ApiError{ApiError::invalid(s)}
fn refused(s:&str)->ApiError{ApiError::new(ErrorCode::Refused,s)}

pub fn schema()->Value{
    json!({"type":"object","properties":{
        "path":{"type":"string","minLength":1,"maxLength":4096},
        "sourceClipId":{"type":"string","minLength":1,"maxLength":128},
        "visualTrackId":{"type":"string","minLength":1,"maxLength":128},
        "sfxTrackId":{"type":"string","minLength":1,"maxLength":128},
        "expectedRevision":{"type":"string"},
        "replaceOwnedMotion":{"type":"boolean"},
        "maxAlignmentSeconds":{"type":"number","minimum":0,"maximum":2},
        "moments":{"type":"array","minItems":1,"maxItems":32,"items":{
            "type":"object","properties":{"cueIndex":{"type":"integer","minimum":0,"maximum":19999},
                "intent":{"type":"string","enum":["auto","opening","reveal","emphasis","transition","reflective","closing"]}},
            "required":["cueIndex"],"additionalProperties":false}}
    },"required":["path","sourceClipId","visualTrackId","moments"],"additionalProperties":false})
}
#[derive(Clone,Copy)]
struct Choice{intent:&'static str,preset:i32,sound:&'static str,exit:bool}
fn choice(text:&str,intent:&str)->Choice{
    let lower=text.to_lowercase();
    let intent=if intent!="auto"{intent}else if lower.contains("unforgettable")||lower.contains("shock")||lower.contains("reveal")||lower.contains("unexpected"){"reveal"}
    else if lower.contains("thank")||lower.contains("inspiration")||lower.contains("dream")||lower.contains("heart"){"reflective"}
    else if lower.contains("meanwhile")||lower.contains("next")||lower.contains("then"){"transition"}
    else if lower.contains("finally")||lower.contains("together")||lower.contains("goodbye"){"closing"}
    else{"emphasis"};
    match intent{
        "opening"=>Choice{intent:"opening",preset:8,sound:"sfx.riser",exit:false},
        "reveal"=>Choice{intent:"reveal",preset:6,sound:"sfx.impact",exit:false},
        "transition"=>Choice{intent:"transition",preset:7,sound:"sfx.whoosh",exit:false},
        "reflective"=>Choice{intent:"reflective",preset:4,sound:"sfx.chime",exit:false},
        "closing"=>Choice{intent:"closing",preset:41,sound:"sfx.whoosh",exit:true},
        _=>Choice{intent:"emphasis",preset:37,sound:"sfx.pop",exit:false},
    }
}
// Prefer short intent-matched additions; retain the original preset as a
// fallback. Choose an imported sound if it fits, otherwise suggest an asset.
fn sound_candidates(selected:Choice)->Vec<&'static str>{
    let variants:&[&str]=match selected.intent{
        "opening"=>&["sfx.pack-riser-08","sfx.pack-riser-01","sfx.pack-riser-03"],
        "reveal"=>&["sfx.pack-impact-01","sfx.pack-impact-03","sfx.pack-impact-02"],
        "transition"=>&["sfx.pack-whoosh-04","sfx.pack-transition-02","sfx.pack-whoosh-01"],
        "reflective"=>&["sfx.pack-chime-02","sfx.pack-chime-04","sfx.pack-chime-01"],
        "closing"=>&["sfx.pack-transition-08","sfx.pack-whoosh-08","sfx.pack-whoosh-01"],
        _=>&["sfx.pack-pop-05","sfx.pack-pop-01","sfx.pack-click-03","sfx.pack-typing-04"],
    };
    variants.iter().copied().chain(std::iter::once(selected.sound)).collect()
}
fn num(c:&Value,k:&str)->f64{c[k].as_f64().unwrap_or(0.0)}
fn end(c:&Value)->f64{num(c,"start")+num(c,"duration")}
fn overlap(a:f64,b:f64,c:f64,d:f64)->bool{a<d-1e-6&&b>c+1e-6}

pub fn plan(args:&Value,backend:&mut dyn Backend)->Result<Value,ApiError>{
    let contract=schema();crate::schema::check(&contract,args,&contract,"narration_sync_plan").map_err(ApiError::invalid)?;
    let path=args["path"].as_str().ok_or_else(||invalid("Missing project path"))?.to_owned();
    let view=backend.call(Request::ProjectGet{path:path.clone()})?;
    let original_revision=production::revision(&view["project"]);
    if args.get("expectedRevision").is_some_and(|v|v.as_str()!=Some(original_revision.as_str())){
        return Err(refused("Project changed since narration analysis"));
    }
    let timeline=production::active(&view)?;
    let clips=timeline["clips"].as_array().ok_or_else(||invalid("Missing timeline clips"))?;
    let tracks=timeline["tracks"].as_array().ok_or_else(||invalid("Missing timeline tracks"))?;
    let visual=args["visualTrackId"].as_str().expect("validated track");
    let sfx_track=args["sfxTrackId"].as_str();
    if sfx_track==Some(visual){return Err(invalid("Use a separate sound effects track"));}
    let valid_track=|id:&str|tracks.iter().any(|t|t["id"]==id&&t["visible"]!=false&&t["locked"]!=true);
    if !valid_track(visual)||sfx_track.is_some_and(|id|!valid_track(id)||tracks.iter().any(|t|t["id"]==id&&t["muted"]==true)){
        return Err(refused("Missing or non-editable target track"));
    }
    let source=args["sourceClipId"].as_str().expect("validated source");
    if !clips.iter().any(|c|c["id"]==source&&c["trackId"]!=visual&&sfx_track.is_none_or(|t|c["trackId"]!=t)&&matches!(c["kind"].as_str(),Some("audio"|"video"))){
        return Err(refused("Choose separate narration and editing tracks"));
    }
    let source_clip=clips.iter().find(|c|c["id"]==source).expect("validated source");
    let max_skew=args["maxAlignmentSeconds"].as_f64().unwrap_or(0.75);
    let replace=args["replaceOwnedMotion"]==true;
    let media=view["project"]["media"].as_array().ok_or_else(||invalid("Missing media table"))?;
    let picture_end=clips.iter().filter(|c|production::original(c)).map(end).fold(0.0_f64,f64::max);
    let mut pages=BTreeMap::<usize,Value>::new();
    let mut seen=HashSet::new();
    let mut moments=Vec::new();
    for m in args["moments"].as_array().expect("validated moments"){
        let index=m["cueIndex"].as_u64().expect("validated cue") as usize;
        if !seen.insert(index){return Err(invalid("Duplicate narration cue"));}
        let offset=(index/100)*100;
        if !pages.contains_key(&offset){
            let page=backend.call(Request::LiveInspect{path:path.clone(),action:"narration_read".into(),
                args:json!({"path":path,"sourceClipId":source,"offset":offset,"limit":100})})?;
            if page["revision"].as_str()!=Some(original_revision.as_str())||page["sourceClipId"].as_str()!=Some(source){
                return Err(refused("Narration or project revision changed; reread transcript"));
            }
            pages.insert(offset,page);
        }
        let page=&pages[&offset];
        let cue=page["cues"].get(index-offset).ok_or_else(||invalid("Narration cue index out of range"))?;
        let start=cue["startMs"].as_u64().ok_or_else(||invalid("Missing actual cue timestamp"))? as f64/1000.0;
        let finish=cue["endMs"].as_u64().ok_or_else(||invalid("Missing actual cue end"))? as f64/1000.0;
        if finish<=start{return Err(invalid("Invalid narration cue interval"));}
        let time=num(source_clip,"start")+start;
        let text=cue["text"].as_str().ok_or_else(||invalid("Missing narration phrase"))?.to_owned();
        let selected=choice(&text,m["intent"].as_str().unwrap_or("auto"));
        moments.push((index,time,finish-start,text,selected));
    }
    moments.sort_by(|a,b|a.1.total_cmp(&b.1).then_with(||a.0.cmp(&b.0)));
    let mut operations=Vec::new();let mut report=Vec::new();let mut chosen=HashSet::<String>::new();
    let mut sounds=Vec::<(f64,f64)>::new();
    let mut required_sfx=HashSet::<String>::new();
    for (index,time,cue_duration,text,selected) in moments{
        let mut row=json!({"cueIndex":index,"timeSeconds":time,"text":text,"intent":selected.intent,"suggestedSfx":selected.sound});
        let duration=(cue_duration*0.45).clamp(0.2,0.8);
        let closest=clips.iter().filter(|c|production::original(c)&&c["trackId"]==visual)
            .filter(|c|num(c,"duration")>duration+0.08)
            .filter(|c|{
                let id=c["id"].as_str().unwrap_or("");
                let keyed=c["keys"].as_array().is_some_and(|k|!k.is_empty())||c.get("generatedMotionV1").is_some();
                !chosen.contains(id)&&(!keyed||replace&&c.get("generatedMotionV1").is_some())
            })
            .map(|c|{
                let at=if selected.exit{end(c)-duration}else{num(c,"start")};
                (c,at,(at-time).abs())
            }).filter(|(_,_,skew)|*skew<=max_skew)
            .min_by(|a,b|a.2.total_cmp(&b.2).then_with(||a.0["id"].as_str().cmp(&b.0["id"].as_str())));
        if let Some((clip,at,skew))=closest{
            let id=clip["id"].as_str().ok_or_else(||invalid("Missing visual clip ID"))?;
            let slot=json!({"presetIndex":selected.preset,"durationSeconds":duration,
                "settings":{"strength":if selected.intent=="opening"||selected.exit{1.0}else{0.55}}});
            let settings=if selected.exit{json!({"out":slot})}else{json!({"in":slot})};
            operations.push(json!({"action":"bulk_animation","mode":"in_out","clipIds":[id],"settings":settings}));
            chosen.insert(id.to_owned());
            row["animation"]=json!({"clipId":id,"presetIndex":selected.preset,"startsAt":at,"cueSkewSeconds":skew,"durationSeconds":duration});
        }else{row["animationSkipped"]=json!("No eligible unowned clip edge inside alignment tolerance");}
        if let Some(track)=sfx_track{
            let fits=|len:f64|{
                let finish=time+len;
                len.is_finite()&&len>0.0&&finish<=picture_end+1e-6
                    &&!clips.iter().any(|c|c["trackId"]==track&&overlap(time,finish,num(c,"start"),end(c)))
                    &&!sounds.iter().any(|(a,b)|overlap(time,finish,*a,*b))
            };
            let mut candidates=sound_candidates(selected);
            let target=(cue_duration*0.45).clamp(0.08,0.8);
            candidates.sort_by(|a,b|{
                let distance=|id:&str|(concat_api::sfx::duration_seconds(id).unwrap_or(f64::INFINITY)-target).abs();
                distance(a).total_cmp(&distance(b))
            });
            let imported=|id:&str|{
                let filename=format!("{}.wav",id);
                media.iter().find(|m|m["kind"]=="audio"&&m["placeholder"]!=true&&m["path"].as_str().is_some_and(|p|p.rsplit(['\\','/']).next()==Some(filename.as_str())))
            };
            let ready=candidates.iter().find_map(|&id|imported(id).filter(|m|fits(num(m,"duration"))).map(|m|(id,m)));
            if let Some((id,m))=ready{
                let gain=concat_api::sfx::default_volume(id).ok_or_else(||invalid("Unknown built-in sound"))?;
                operations.push(json!({"action":"sfx_add","mediaId":m["id"],"trackId":track,"start":time,"volume":gain}));
                sounds.push((time,time+num(m,"duration")));
                row["suggestedSfx"]=json!(id);
                row["sfx"]=json!({"id":id,"mediaId":m["id"],"start":time,"volume":gain});
            }else if let Some(&id)=candidates.iter().find(|&&id|imported(id).is_none()&&concat_api::sfx::duration_seconds(id).is_some_and(|len|fits(len))){
                required_sfx.insert(id.to_owned());
                row["suggestedSfx"]=json!(id);
                row["sfxSkipped"]=json!("Prepare and import this built-in sound, then replan");
            }else{
                row["sfxSkipped"]=json!("No intent-matched sound fits the unoccupied visual timeline span");
            }
        }
        report.push(row);
    }
    let mut missing:Vec<_>=required_sfx.into_iter().collect();missing.sort();
    let mut result=json!({"revision":original_revision,"moments":report,"missingSfx":missing,
        "selectionMethod":"Explicit semantic intent or deterministic phrase keywords; no additional AI call",
        "note":"SFX uses actual cue start. Animation aligns to a nearby eligible clip edge with reported skew; neither source clips nor narration are moved. Dry-run before commit."});
    if !operations.is_empty(){
        let plan=backend.call(Request::LiveInspect{path:path.clone(),action:"recipe_plan".into(),args:json!({"path":path,
            "expectedRevision":original_revision,"recipe":{"version":1,"name":"Narration synchronized motion and sound","seed":"narration-sync-v1","operations":operations}})})?;
        result["plan"]=plan;
    }
    Ok(result)
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test] fn cue_intents_use_existing_catalogue_and_audio_ids(){
        assert_eq!(choice("An unforgettable reveal","auto").sound,"sfx.impact");
        assert_eq!(choice("Then we arrived","transition").preset,7);
        assert!(choice("Closing","closing").exit);
        assert!(concat_api::sfx::default_volume(choice("A dream","auto").sound).is_some());
        assert!(!overlap(1.0,2.0,2.0,3.0));
    }
}
