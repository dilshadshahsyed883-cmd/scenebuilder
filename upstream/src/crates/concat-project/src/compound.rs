// SPDX-License-Identifier: AGPL-3.0-or-later
//! Compound hierarchy and guarded editing of child clips without flattening.
#![allow(missing_docs)]
use crate::{commands::{self,Command,CommandError,IdMint,Outcome},drag_edit::{self,DragRequest,DragPreview},model::{Clip,Project,Timeline}};
use std::{collections::{BTreeMap,HashSet},sync::Arc};
use serde::{Serialize,Deserialize};
fn refused(reason:&str)->CommandError{CommandError::UnsafeEdit{reason:reason.into()}}
fn path(c:&Clip)->Vec<String>{drag_edit::group_ancestors(c).into_iter().chain(drag_edit::group_of(c)).map(str::to_owned).collect()}
fn set_path(c:&mut Clip,mut ids:Vec<String>,collapsed:Vec<String>){
    c.extra.remove(drag_edit::GROUP_KEY);
    if let Some(outer)=ids.pop(){c.extra.insert(drag_edit::GROUP_KEY.into(),serde_json::json!(outer));}
    drag_edit::set_group_ancestors(c,ids);
    drag_edit::set_collapsed_group_ids(c,collapsed);
}
pub fn contains(c:&Clip,group:&str)->bool{drag_edit::clip_in_group(c,group)}
pub fn child_group<'a>(c:&'a Clip,group:&str)->Option<&'a str>{
    let ids=drag_edit::group_ancestors(c).into_iter().chain(drag_edit::group_of(c)).collect::<Vec<_>>();
    let at=ids.iter().position(|g|*g==group)?;
    at.checked_sub(1).and_then(|i|ids.get(i).copied())
}
pub fn visible_child<'a>(c:&'a Clip,group:&str)->Option<&'a str>{
    let ids=drag_edit::group_ancestors(c).into_iter().chain(drag_edit::group_of(c)).collect::<Vec<_>>();
    let at=ids.iter().position(|g|*g==group)?;
    ids[..at].iter().rev().copied().find(|g|drag_edit::is_group_collapsed(c,g))
}
pub fn expand_selection(t:&Timeline,group:&str,ids:&[String])->Vec<String>{
    let selected:HashSet<_>=ids.iter().map(String::as_str).collect();
    let nodes:HashSet<_>=t.clips.iter().filter(|c|contains(c,group)&&selected.contains(c.id.as_str())).filter_map(|c|child_group(c,group)).collect();
    t.clips.iter().filter(|c|contains(c,group)&&(selected.contains(c.id.as_str())||child_group(c,group).is_some_and(|g|nodes.contains(g)))).map(|c|c.id.clone()).collect()
}
/// Canonical, deterministic node descriptor shared by the editor and future
/// compositors. Child positions are absolute; origin defines local time zero.
#[derive(Clone,Debug,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase")]
pub struct CompoundNode{
    pub id:String,pub parent_id:Option<String>,pub child_groups:Vec<String>,
    pub direct_clip_ids:Vec<String>,pub member_ids:Vec<String>,pub origin:f64,pub duration:f64,
}
pub fn nodes(t:&Timeline)->Result<BTreeMap<String,CompoundNode>,CommandError>{
    let mut nodes=BTreeMap::<String,CompoundNode>::new();
    for c in &t.clips{
        let ids=path(c);let mut seen=HashSet::new();
        for (i,id) in ids.iter().enumerate(){
            if ids.len()>17||!seen.insert(id){return Err(refused("Invalid or cyclic compound hierarchy"));}
            let parent=ids.get(i+1).cloned();
            let node=nodes.entry(id.clone()).or_insert_with(||CompoundNode{id:id.clone(),parent_id:parent.clone(),child_groups:vec![],direct_clip_ids:vec![],member_ids:vec![],origin:c.start,duration:c.duration});
            if node.parent_id!=parent{return Err(refused("Compound node has multiple parents"));}
            let end=(node.origin+node.duration).max(c.start+c.duration);
            node.origin=node.origin.min(c.start);node.duration=end-node.origin;
            node.member_ids.push(c.id.clone());
            if i==0{node.direct_clip_ids.push(c.id.clone());}else if !node.child_groups.contains(&ids[i-1]){node.child_groups.push(ids[i-1].clone());}
        }
    }Ok(nodes)
}
fn protected(c:&Clip)->bool{
    ["canvasOwner","canvasOriginal","gpuCaptionSource","captionWords"].iter().any(|k|c.extra.contains_key(*k))||c.detached_from.is_some()
}
struct Scope{members:HashSet<String>,suffix:Vec<String>,collapsed:Vec<String>,start:f64,end:f64}
fn detach(project:&mut Project,group:&str,locked:&[String])->Result<Scope,CommandError>{
    let nodes=nodes(project.active())?;
    let node=nodes.get(group).ok_or_else(||refused("Compound no longer exists"))?;
    if node.member_ids.len()<2||node.member_ids.len()>512{return Err(refused("Compound must contain 2–512 clips"));}
    let members:HashSet<_>=node.member_ids.iter().cloned().collect();
    let first=project.active().clip(&node.member_ids[0]).ok_or(CommandError::MediaGone)?;
    let first_path=path(first);let at=first_path.iter().position(|g|g==group).ok_or(CommandError::MediaGone)?;
    let suffix=first_path[at..].to_vec();
    let collapsed=drag_edit::collapsed_group_ids(first).into_iter().filter(|g|suffix.contains(g)).collect::<Vec<_>>();
    for c in project.active().clips.iter().filter(|c|members.contains(&c.id)){
        if protected(c)||locked.contains(&c.track_id)||!project.active().track(&c.track_id).is_some_and(|t|t.visible){
            return Err(refused("Compound contains locked, hidden or linked clips"));
        }
        let p=path(c);let at=p.iter().position(|g|g==group).ok_or(CommandError::MediaGone)?;
        if p[at..]!=suffix[..]{return Err(refused("Inconsistent compound ancestry"));}
        let state=drag_edit::collapsed_group_ids(c).into_iter().filter(|g|suffix.contains(g)).collect::<Vec<_>>();
        if state!=collapsed{return Err(refused("Inconsistent compound collapse state"));}
    }
    if project.active().clips.iter().any(|c|!members.contains(&c.id)&&(
        c.detached_from.as_ref().is_some_and(|id|members.contains(id))||["canvasOwner","gpuCaptionSource"].iter().any(|k|c.extra.get(*k).and_then(serde_json::Value::as_str).is_some_and(|id|members.contains(id))))){
        return Err(refused("Compound has linked layers outside the edit scope"));
    }
    let scope=Scope{members,suffix,collapsed,start:node.origin,end:node.origin+node.duration};
    for c in &mut project.active_mut().clips{
        if !scope.members.contains(&c.id){continue;}
        let c=Arc::make_mut(c);let mut ids=path(c);ids.truncate(ids.len()-scope.suffix.len());
        let state=drag_edit::collapsed_group_ids(c);set_path(c,ids,state);
    }
    Ok(scope)
}
fn drag_in_scope(scope:&Scope,request:&DragRequest)->bool{
    !request.moves.is_empty()&&request.moves.iter().all(|m|scope.members.contains(&m.clip_id))
}
fn scoped_drag_targets(scope:&Scope,command:&Command)->bool{
    match command{
        Command::Batch{commands}=>commands.iter().all(|c|scoped_drag_targets(scope,c)),
        Command::DragClips{request}=>drag_in_scope(scope,request),
        _=>true,
    }
}
fn allowed(command:&Command)->bool{
    match command{
        Command::Batch{commands}=>!commands.is_empty()&&commands.len()<=512&&commands.iter().all(allowed),
        Command::DragClips{request}=>request.mode==drag_edit::DragMode::Free&&!request.magnetic,
        Command::MoveClips{..}|Command::TrimClip{ripple:false,..}|Command::SplitClips{..}|Command::RemoveClips{ripple:false,..}|
        Command::UpdateClip{..}|Command::SetClipTransform{..}|Command::SetClipKey{..}|Command::ClearClipKey{..}|
        Command::ClearClipKeys{..}|Command::SetEffectKey{..}|Command::ClearEffectKey{..}|Command::ClearEffectKeys{..}|
        Command::ApplyGeneratedMotion{..}|Command::ClearGeneratedMotion{..}|Command::SetClipSpeed{..}|Command::SetClipSpeedCurve{..}|Command::FrameClip{..}=>true,
        _=>false
    }
}
fn restore(before:&Project,after:&mut Project,scope:&Scope,locked:&[String])->Result<(),CommandError>{
    if before.media!=after.media||before.fonts!=after.fonts||before.active_timeline_id!=after.active_timeline_id||before.extra!=after.extra
        ||before.timelines.len()!=after.timelines.len()||before.active().tracks!=after.active().tracks
        ||before.active().extra!=after.active().extra||before.active().video!=after.active().video
        ||before.active().background!=after.active().background{return Err(refused("Compound edit changed outside timeline state"));}
    for t in &before.timelines{if t.id!=before.active_timeline_id&&after.timelines.iter().find(|v|v.id==t.id)!=Some(t){return Err(refused("Compound edit changed another timeline"));}}
    for c in &before.active().clips{
        if !scope.members.contains(&c.id)&&after.active().clip(&c.id)!=Some(c.as_ref()){return Err(refused("Compound edit would change a clip outside the scope"));}
    }
    let mut touched=HashSet::new();let mut remaining=0;
    for c in &mut after.active_mut().clips{
        if !scope.members.contains(&c.id)&&before.active().clip(&c.id).is_some(){continue;}
        if c.start<scope.start-1e-6||c.start+c.duration>scope.end+1e-6||locked.contains(&c.track_id){
            return Err(refused("Child edit exceeds the compound span or a locked lane"));
        }
        let c=Arc::make_mut(c);
        let mut ids=path(c);let mut collapsed=drag_edit::collapsed_group_ids(c);
        ids.extend(scope.suffix.iter().cloned());collapsed.extend(scope.collapsed.iter().cloned());set_path(c,ids,collapsed);
        touched.insert(c.id.clone());remaining+=1;
    }
    if remaining<2{return Err(refused("Keep at least two clips in a compound; ungroup first"));}
    if remaining>512{return Err(refused("Compound exceeds 512 clips"));}
    // Geometry is checked by the native edit; enforce no new collisions with
    // external clips even when a legacy operation would silently overlap.
    for c in after.active().clips.iter().filter(|c|touched.contains(&c.id)){
        if !after.active().track(&c.track_id).is_some_and(|t|t.visible){return Err(refused("Child moved to a hidden lane"));}
        if after.active().clips.iter().any(|o|!touched.contains(&o.id)&&o.track_id==c.track_id&&o.start<c.start+c.duration-1e-6&&o.start+o.duration>c.start+1e-6){
            let old=before.active().clip(&c.id);
            if !old.is_some_and(|old|old.start==c.start&&old.duration==c.duration&&old.track_id==c.track_id){return Err(refused("Child edit overlaps a clip outside the compound"));}
        }
    }
    nodes(after.active())?;
    Ok(())
}
pub fn apply(project:&mut Project,mint:&mut IdMint,group:&str,locked:&[String],command:Command)->Result<Outcome,CommandError>{
    if !allowed(&command){return Err(refused("This edit is not available inside a compound; exit the compound first"));}
    let mut staged=project.clone();let scope=detach(&mut staged,group,locked)?;
    if !scoped_drag_targets(&scope,&command){return Err(refused("Drag source is outside the compound"));}
    let mut next=mint.clone();let outcome=commands::apply(&mut staged,&mut next,command)?;
    restore(project,&mut staged,&scope,locked)?;
    if outcome.applied{*project=staged;*mint=next;}
    Ok(outcome)
}
pub fn plan_drag(project:&Project,group:&str,request:&DragRequest)->Result<DragPreview,CommandError>{
    if request.magnetic||request.mode!=drag_edit::DragMode::Free{return Err(refused("Compound editing uses free non-ripple drag"));}
    let mut staged=project.clone();let scope=detach(&mut staged,group,&request.locked_tracks)?;
    if !drag_in_scope(&scope,request){return Err(refused("Drag source is outside the compound"));}
    let mut preview=drag_edit::plan(&staged,request)?;
    restore(project,&mut preview.project,&scope,&request.locked_tracks)?;
    Ok(preview)
}
