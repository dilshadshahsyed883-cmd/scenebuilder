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
pub const PARENT_GEOMETRY_KEY:&str="concatCompoundGeometryV1";
#[cfg_attr(feature="schema",derive(schemars::JsonSchema))]
#[derive(Clone,Copy,Debug,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct CompoundGeometry{pub start:f64,pub duration:f64}
impl CompoundGeometry{
    pub fn validate(&self)->Result<(),CommandError>{
        if !self.start.is_finite()||!self.duration.is_finite()||self.start<0.0
            ||self.duration<crate::model::ranges::MIN_CLIP_DURATION
            ||self.start+self.duration>crate::model::ranges::MAX_TIME{
            return Err(refused("Invalid compound parent time window"));
        }
        Ok(())
    }
}
pub fn parent_geometries(t:&Timeline)->Result<BTreeMap<String,CompoundGeometry>,CommandError>{
    let Some(raw)=t.extra.get(PARENT_GEOMETRY_KEY)else{return Ok(BTreeMap::new());};
    let geometries:BTreeMap<String,CompoundGeometry>=serde_json::from_value(raw.clone()).map_err(|_|refused("Invalid compound parent geometry"))?;
    if geometries.len()>512{return Err(refused("Too many compound parent geometries"));}
    for (id,geometry) in &geometries{
        if id.is_empty()||id.len()>128{return Err(refused("Invalid compound geometry identity"));}
        geometry.validate()?;
    }
    Ok(geometries)
}
fn write_parent_geometries(t:&mut Timeline,geometries:&BTreeMap<String,CompoundGeometry>)->Result<(),CommandError>{
    if geometries.is_empty(){t.extra.remove(PARENT_GEOMETRY_KEY);}
    else{t.extra.insert(PARENT_GEOMETRY_KEY.into(),serde_json::to_value(geometries).map_err(|_|refused("Cannot serialize compound geometry"))?);}
    Ok(())
}
fn content_origin(t:&Timeline,node:&CompoundNode)->Option<f64>{
    node.member_ids.iter().filter_map(|id|t.clip(id).map(|clip|clip.start))
        .min_by(f64::total_cmp)
}
pub fn nodes(t:&Timeline)->Result<BTreeMap<String,CompoundNode>,CommandError>{
    let mut nodes=BTreeMap::<String,CompoundNode>::new();
    for c in &t.clips{
        let ids=path(c);let mut seen=HashSet::new();
        if !ids.is_empty() && (!c.start.is_finite() || !c.duration.is_finite() || c.start<0.0 || c.duration<crate::model::ranges::MIN_CLIP_DURATION || !(c.start+c.duration).is_finite() || c.start+c.duration>crate::model::ranges::MAX_TIME){return Err(refused("Invalid compound member timing"));}
        for (i,id) in ids.iter().enumerate(){
            if ids.len()>17||id.is_empty()||id.len()>128||!seen.insert(id){return Err(refused("Invalid or cyclic compound hierarchy"));}
            if t.clip(id).is_some()||t.track(id).is_some(){
                return Err(refused("Compound group identity collides with a clip or track"));
            }
            let parent=ids.get(i+1).cloned();
            let node=nodes.entry(id.clone()).or_insert_with(||CompoundNode{id:id.clone(),parent_id:parent.clone(),child_groups:vec![],direct_clip_ids:vec![],member_ids:vec![],origin:c.start,duration:c.duration});
            if node.parent_id!=parent{return Err(refused("Compound node has multiple parents"));}
            let end=(node.origin+node.duration).max(c.start+c.duration);
            node.origin=node.origin.min(c.start);node.duration=end-node.origin;
            if node.member_ids.contains(&c.id){return Err(refused("Duplicate compound member identity"));}
            node.member_ids.push(c.id.clone());
            if i==0{node.direct_clip_ids.push(c.id.clone());}else if !node.child_groups.contains(&ids[i-1]){node.child_groups.push(ids[i-1].clone());}
        }
    }
    for node in nodes.values_mut(){
        if node.member_ids.len()>512{return Err(refused("Compound exceeds 512 members"));}
        node.member_ids.sort();node.direct_clip_ids.sort();node.child_groups.sort();
    }
    let geometries=parent_geometries(t)?;
    for (id,geometry) in geometries{
        let Some(node)=nodes.get_mut(&id)else{continue;}; // temporary scoped detachment
        geometry.validate()?;
        let end=geometry.start+geometry.duration;
        if !node.member_ids.iter().filter_map(|child|t.clip(child)).any(|clip|
            clip.start<end-1e-9&&clip.start+clip.duration>geometry.start+1e-9){
            return Err(refused("Compound parent window does not intersect its contents"));
        }
        node.origin=geometry.start;node.duration=geometry.duration;
    }
    Ok(nodes)
}

/// A transition owned by a boundary in a parent timeline. The incoming
/// surface is the stable key, so a seam can have at most one transition.
pub const PARENT_TRANSITIONS_KEY:&str="concatCompoundTransitionsV1";
#[cfg_attr(feature="schema",derive(schemars::JsonSchema))]
#[derive(Clone,Debug,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct ParentTransition{
    pub scope_id:Option<String>,pub outgoing_id:String,pub incoming_id:String,
    pub transition:crate::model::Transition,
}
#[derive(Clone,Debug,PartialEq)]
pub struct ParentSurface{
    pub id:String,pub parent_id:Option<String>,pub start:f64,pub duration:f64,
    pub track:usize,pub member_ids:Vec<String>,pub visual:bool,
}
#[derive(Clone,Debug,PartialEq)]
pub struct ParentTransitionBoundary{
    pub scope_id:Option<String>,pub outgoing_id:String,pub incoming_id:String,
    pub seam:f64,pub track:usize,
}
pub fn parent_transitions(t:&Timeline)->Result<BTreeMap<String,ParentTransition>,CommandError>{
    let Some(raw)=t.extra.get(PARENT_TRANSITIONS_KEY)else{return Ok(BTreeMap::new());};
    let values:BTreeMap<String,ParentTransition>=serde_json::from_value(raw.clone())
        .map_err(|_|refused("Invalid compound parent transitions"))?;
    if values.len()>512{return Err(refused("Too many compound parent transitions"));}
    for (key,value) in &values{
        if key.is_empty()||key.len()>128||key!=&value.incoming_id
            ||value.outgoing_id.is_empty()||value.outgoing_id.len()>128
            ||value.scope_id.as_ref().is_some_and(|id|id.is_empty()||id.len()>128){
            return Err(refused("Invalid compound transition identity"));
        }
        validate_parent_transition(&value.transition)?;
    }
    Ok(values)
}
fn write_parent_transitions(t:&mut Timeline,values:&BTreeMap<String,ParentTransition>)->Result<(),CommandError>{
    if values.is_empty(){t.extra.remove(PARENT_TRANSITIONS_KEY);}
    else{t.extra.insert(PARENT_TRANSITIONS_KEY.into(),serde_json::to_value(values)
        .map_err(|_|refused("Cannot serialize compound parent transitions"))?);}
    Ok(())
}
pub fn validate_parent_transition(value:&crate::model::Transition)->Result<(),CommandError>{
    if value.id.is_empty()||value.id.len()>128||!value.duration.is_finite()
        ||value.duration<crate::model::ranges::MIN_TRANSITION
        ||value.duration>crate::model::ranges::MAX_TIME
        ||value.intensity.is_some_and(|v|!v.is_finite()||!(0.0..=1.0).contains(&v))
        ||value.params.len()>64||value.params.values().any(|v|!v.is_finite()){
        return Err(refused("Invalid parent transition settings"));
    }
    Ok(())
}
fn parent_surface_with(t:&Timeline,id:&str,hierarchy:&BTreeMap<String,CompoundNode>,
    ranks:&BTreeMap<&str,usize>)->Result<ParentSurface,CommandError>{
    if let Some(node)=hierarchy.get(id){
        let members:Vec<_>=node.member_ids.iter().filter_map(|member|t.clip(member)).collect();
        let visual=members.iter().any(|clip|clip.kind.is_visual());
        let track=members.iter().filter(|clip|clip.kind.is_visual())
            .filter_map(|clip|ranks.get(clip.track_id.as_str()).copied()).max()
            .or_else(||members.iter().filter_map(|clip|ranks.get(clip.track_id.as_str()).copied()).max())
            .ok_or_else(||refused("Compound surface has no track"))?;
        return Ok(ParentSurface{id:id.into(),parent_id:node.parent_id.clone(),
            start:node.origin,duration:node.duration,track,member_ids:node.member_ids.clone(),visual});
    }
    let clip=t.clip(id).ok_or_else(||refused("Parent transition surface no longer exists"))?;
    let track=*ranks.get(clip.track_id.as_str()).ok_or_else(||refused("Parent transition track no longer exists"))?;
    Ok(ParentSurface{id:id.into(),parent_id:path(clip).first().cloned(),
        start:clip.start,duration:clip.duration,track,member_ids:vec![clip.id.clone()],visual:clip.kind.is_visual()})
}
pub fn parent_surface(t:&Timeline,id:&str)->Result<ParentSurface,CommandError>{
    let hierarchy=nodes(t)?;
    let ranks:BTreeMap<_,_>=t.tracks.iter().enumerate().map(|(i,track)|(track.id.as_str(),i)).collect();
    parent_surface_with(t,id,&hierarchy,&ranks)
}
pub fn parent_transition_boundary(t:&Timeline,scope_id:Option<&str>,outgoing_id:&str,
    incoming_id:&str,locked:&[String])->Result<ParentTransitionBoundary,CommandError>{
    if outgoing_id==incoming_id{return Err(refused("A parent transition needs two different surfaces"));}
    let hierarchy=nodes(t)?;
    let ranks:BTreeMap<_,_>=t.tracks.iter().enumerate().map(|(i,track)|(track.id.as_str(),i)).collect();
    let outgoing=parent_surface_with(t,outgoing_id,&hierarchy,&ranks)?;
    let incoming=parent_surface_with(t,incoming_id,&hierarchy,&ranks)?;
    if outgoing.parent_id.as_deref()!=scope_id||incoming.parent_id.as_deref()!=scope_id{
        return Err(refused("Parent transition surfaces must share one timeline scope"));
    }
    if !outgoing.visual||!incoming.visual{return Err(refused("Parent transitions require picture surfaces"));}
    if outgoing.track!=incoming.track{return Err(refused("Parent transition surfaces must occupy the same track"));}
    let seam=outgoing.start+outgoing.duration;
    let tolerance=0.5/t.video.rate().max(1.0);
    if !seam.is_finite()||(seam-incoming.start).abs()>tolerance{
        return Err(refused("Parent transition surfaces must meet at one boundary"));
    }
    if let Some(scope)=scope_id{
        let parent=hierarchy.get(scope).ok_or_else(||refused("Parent transition scope no longer exists"))?;
        if seam<parent.origin-tolerance||seam>parent.origin+parent.duration+tolerance{
            return Err(refused("Parent transition boundary is outside its visible parent window"));
        }
    }
    for member in outgoing.member_ids.iter().chain(incoming.member_ids.iter()){
        let Some(clip)=t.clip(member)else{continue;};
        if !clip.kind.is_visual(){continue;}
        let track=t.track(&clip.track_id).ok_or_else(||refused("Parent transition track no longer exists"))?;
        if locked.contains(&clip.track_id)||!track.visible
            ||track.extra.get("locked").and_then(serde_json::Value::as_bool)==Some(true){
            return Err(refused("Parent transition contains a hidden or locked track"));
        }
    }
    Ok(ParentTransitionBoundary{scope_id:scope_id.map(str::to_owned),
        outgoing_id:outgoing_id.into(),incoming_id:incoming_id.into(),seam,track:incoming.track})
}
pub fn boundary_for_clips(t:&Timeline,outgoing_clip:&str,incoming_clip:&str)
    ->Result<Option<ParentTransitionBoundary>,CommandError>{
    let outgoing=t.clip(outgoing_clip).ok_or_else(||refused("Outgoing clip no longer exists"))?;
    let incoming=t.clip(incoming_clip).ok_or_else(||refused("Incoming clip no longer exists"))?;
    let a=path(outgoing);let b=path(incoming);
    let common=a.iter().rev().zip(b.iter().rev()).take_while(|(x,y)|x==y).count();
    if common==0&&a.is_empty()&&b.is_empty(){return Ok(None);}
    let scope=if common==0{None}else{Some(a[a.len()-common].as_str())};
    let out_surface=if a.len()>common{a[a.len()-common-1].as_str()}else{outgoing.id.as_str()};
    let in_surface=if b.len()>common{b[b.len()-common-1].as_str()}else{incoming.id.as_str()};
    let boundary=parent_transition_boundary(t,scope,out_surface,in_surface,&[])?;
    let frame=0.5/t.video.rate().max(1.0);
    if (outgoing.start+outgoing.duration-incoming.start).abs()>frame
        ||(outgoing.start+outgoing.duration-boundary.seam).abs()>frame
        ||(incoming.start-boundary.seam).abs()>frame{return Ok(None);}
    Ok(Some(boundary))
}
fn parent_transition_fits(t:&Timeline,boundary:&ParentTransitionBoundary,duration:f64)->bool{
    let Some(scope)=boundary.scope_id.as_deref()else{return true;};
    let Ok(hierarchy)=nodes(t)else{return false;};
    let half=duration/2.0;
    let tolerance=0.5/t.video.rate().max(1.0);
    let mut current=Some(scope);
    while let Some(id)=current{
        let Some(parent)=hierarchy.get(id)else{return false;};
        if boundary.seam-half<parent.origin-tolerance
            ||boundary.seam+half>parent.origin+parent.duration+tolerance{return false;}
        current=parent.parent_id.as_deref();
    }
    true
}
pub fn parent_transition_boundaries(t:&Timeline)->Result<Vec<ParentTransitionBoundary>,CommandError>{
    let hierarchy=nodes(t)?;
    let ranks:BTreeMap<_,_>=t.tracks.iter().enumerate().map(|(i,track)|(track.id.as_str(),i)).collect();
    let mut scopes=std::collections::BTreeSet::<Option<String>>::new();scopes.insert(None);
    for node in hierarchy.values(){scopes.insert(Some(node.id.clone()));}
    let tolerance=0.5/t.video.rate().max(1.0);let mut result=Vec::new();
    for scope in scopes{
        let mut surfaces=Vec::new();
        for clip in &t.clips{
            let surface=parent_surface_with(t,&clip.id,&hierarchy,&ranks)?;
            if surface.parent_id==scope&&surface.visual{surfaces.push(surface);}
        }
        for node in hierarchy.values(){
            if node.parent_id==scope&&node.member_ids.iter().filter_map(|id|t.clip(id)).any(|c|c.kind.is_visual()){
                surfaces.push(parent_surface_with(t,&node.id,&hierarchy,&ranks)?);
            }
        }
        surfaces.sort_by(|a,b|a.track.cmp(&b.track).then(a.start.total_cmp(&b.start)).then(a.id.cmp(&b.id)));
        for pair in surfaces.windows(2){
            let (a,b)=(&pair[0],&pair[1]);
            if a.track==b.track&&(a.start+a.duration-b.start).abs()<=tolerance{
                let boundary=ParentTransitionBoundary{scope_id:scope.clone(),outgoing_id:a.id.clone(),
                    incoming_id:b.id.clone(),seam:a.start+a.duration,track:b.track};
                if parent_transition_fits(t,&boundary,0.0){result.push(boundary);}
            }
        }
    }
    result.sort_by(|a,b|a.seam.total_cmp(&b.seam).then(a.track.cmp(&b.track)).then(a.incoming_id.cmp(&b.incoming_id)));
    Ok(result)
}
pub fn parent_transition(t:&Timeline,incoming_id:&str)->Option<ParentTransition>{
    parent_transitions(t).ok()?.get(incoming_id).cloned()
}
fn clear_leaf_boundary_transitions(t:&mut Timeline,boundary:&ParentTransitionBoundary)->Result<(),CommandError>{
    let candidates:Vec<_>=t.clips.iter().filter(|c|c.kind.is_visual()&&c.transition_in.is_some())
        .map(|c|c.id.clone()).collect();let mut clear=HashSet::new();
    for incoming_id in candidates{
        let Some(incoming)=t.clip(&incoming_id)else{continue;};
        let previous=t.clips.iter().filter(|other|other.id!=incoming.id&&other.track_id==incoming.track_id
            &&other.kind.is_visual()&&other.start<incoming.start-1e-6)
            .max_by(|a,b|a.start.total_cmp(&b.start).then(a.id.cmp(&b.id)));
        let Some(previous)=previous else{continue;};
        if let Some(found)=boundary_for_clips(t,&previous.id,&incoming.id)?{
            if found.scope_id==boundary.scope_id&&found.outgoing_id==boundary.outgoing_id
                &&found.incoming_id==boundary.incoming_id{clear.insert(incoming_id);}
        }
    }
    for clip in &mut t.clips{if clear.contains(&clip.id){let clip=Arc::make_mut(clip);
        clip.transition_in=None;clip.extra.remove("concatRandomTransition");}}
    Ok(())
}
/// Translate stored parent windows when every member of a parent is moved
/// by the same drag displacement. Partial child edits deliberately leave the
/// parent's independent window untouched.
pub fn translate_parent_windows_for_drag(
    before:&Timeline,
    after:&mut Timeline,
    moved_ids:&HashSet<String>,
)->Result<(),CommandError>{
    if moved_ids.is_empty(){return Ok(());}
    let hierarchy=nodes(before)?;
    let mut geometries=parent_geometries(before)?;
    let mut changed=false;
    for (group_id,geometry) in geometries.iter_mut(){
        let Some(node)=hierarchy.get(group_id)else{continue;};
        if node.member_ids.is_empty()||!node.member_ids.iter().all(|id|moved_ids.contains(id)){continue;}
        let mut displacement:Option<f64>=None;
        let mut uniform=true;
        for member_id in &node.member_ids{
            let (Some(old),Some(new))=(before.clip(member_id),after.clip(member_id))else{
                uniform=false;break;
            };
            let delta=new.start-old.start;
            if let Some(first)=displacement{
                if (first-delta).abs()>1e-6{uniform=false;break;}
            }else{displacement=Some(delta);}
        }
        if !uniform{continue;}
        let Some(delta)=displacement.filter(|delta|delta.abs()>1e-6)else{continue;};
        let shifted=CompoundGeometry{start:geometry.start+delta,duration:geometry.duration};
        shifted.validate()?;
        *geometry=shifted;
        changed=true;
    }
    if changed{
        write_parent_geometries(after,&geometries)?;
        nodes(after)?;
    }
    // Do not prune here: DragClips is also planned against detached compound
    // snapshots. The owning restore path validates parent seams after rejoin.
    Ok(())
}

pub fn set_parent_transition(project:&mut Project,scope_id:Option<String>,outgoing_id:String,
    incoming_id:String,transition:Option<crate::model::Transition>,locked:&[String])
    ->Result<Outcome,CommandError>{
    let mut staged=project.clone();let timeline=staged.active_mut();let mut values=parent_transitions(timeline)?;
    if let Some(transition)=transition{
        validate_parent_transition(&transition)?;
        let boundary=parent_transition_boundary(timeline,scope_id.as_deref(),&outgoing_id,&incoming_id,locked)?;
        let outgoing=parent_surface(timeline,&outgoing_id)?;let incoming=parent_surface(timeline,&incoming_id)?;
        if transition.duration>outgoing.duration.min(incoming.duration)+1e-6{
            return Err(refused("Parent transition exceeds one of its surfaces"));
        }
        if !parent_transition_fits(timeline,&boundary,transition.duration){
            return Err(refused("Parent transition exceeds its visible parent window"));
        }
        let record=ParentTransition{scope_id:boundary.scope_id.clone(),outgoing_id:outgoing_id.clone(),
            incoming_id:incoming_id.clone(),transition};
        if values.get(&incoming_id)==Some(&record){return Ok(Outcome::default());}
        values.insert(incoming_id.clone(),record);clear_leaf_boundary_transitions(timeline,&boundary)?;
    }else{
        if values.get(&incoming_id).is_none_or(|old|old.scope_id!=scope_id||old.outgoing_id!=outgoing_id){
            return Ok(Outcome::default());
        }
        values.remove(&incoming_id);
    }
    write_parent_transitions(timeline,&values)?;*project=staged;
    Ok(Outcome{created_id:None,applied:true})
}
pub fn prune_parent_transitions(t:&mut Timeline){
    let Ok(values)=parent_transitions(t)else{return;};
    let mut valid=BTreeMap::new();
    for (_,mut record) in values{
        let (Ok(outgoing),Ok(incoming))=(parent_surface(t,&record.outgoing_id),parent_surface(t,&record.incoming_id))else{continue;};
        if outgoing.parent_id!=incoming.parent_id
            ||record.transition.duration>outgoing.duration.min(incoming.duration)+1e-6{continue;}
        // Grouping and ungrouping changes the owning parent timeline without
        // changing the boundary's surface identities. Rebind only when both
        // endpoints now share one actual scope and the complete transition
        // still fits every visible ancestor window.
        let actual_scope=outgoing.parent_id.as_deref();
        let candidates=[record.scope_id.as_deref(),actual_scope];
        let mut accepted=None;
        for scope in candidates{
            let Ok(boundary)=parent_transition_boundary(t,scope,&record.outgoing_id,&record.incoming_id,&[])else{continue;};
            if parent_transition_fits(t,&boundary,record.transition.duration){
                accepted=Some(boundary.scope_id);break;
            }
        }
        let Some(scope_id)=accepted else{continue;};
        record.scope_id=scope_id;
        if !valid.contains_key(&record.incoming_id){
            valid.insert(record.incoming_id.clone(),record);
        }
    }
    let _=write_parent_transitions(t,&valid);
}

/// Independent parent geometry is separate from child clip geometry and appearance.
/// A geometry record trims or shifts the visible parent window without moving children.
pub fn set_parent_geometry(project:&mut Project,id:&str,geometry:Option<CompoundGeometry>,locked:&[String])->Result<Outcome,CommandError>{
    let hierarchy=nodes(project.active())?;
    let node=hierarchy.get(id).ok_or_else(||refused("Compound no longer exists"))?;
    if node.member_ids.is_empty()||node.member_ids.len()>512{return Err(refused("Compound requires 1–512 members"));}
    if project.active().clips.iter().any(|clip|clip.id==id)
        ||project.active().tracks.iter().any(|track|track.id==id)
        ||project.media.iter().any(|media|media.id==id)
        ||project.timelines.iter().any(|timeline|timeline.id==id){
        return Err(refused("Compound parent ID collides with another project object"));
    }
    if project.timelines.iter().any(|timeline|timeline.id!=project.active_timeline_id
        &&timeline.clips.iter().any(|clip|clip.id==id||contains(clip,id))){
        return Err(refused("Compound parent ID is already used in another timeline"));
    }
    if project.active().clips.iter().filter(|clip|node.member_ids.contains(&clip.id)).any(|clip|
        locked.contains(&clip.track_id)||!project.active().track(&clip.track_id).is_some_and(|track|
            track.visible&&track.extra.get("locked").and_then(serde_json::Value::as_bool)!=Some(true))){
        return Err(refused("Compound contains a hidden or locked track"));
    }
    let mut geometries=parent_geometries(project.active())?;
    let mut styles=parent_styles(project.active())?;
    match geometry{
        Some(value)=>{
            value.validate()?;
            if geometries.get(id)==Some(&value){return Ok(Outcome::default());}
            geometries.insert(id.to_owned(),value);
        }
        None=>{if geometries.remove(id).is_none(){return Ok(Outcome::default());}}
    }
    if geometries.len()>512{return Err(refused("Too many compound parent geometries"));}
    let mut staged=project.clone();
    write_parent_geometries(staged.active_mut(),&geometries)?;
    let next=nodes(staged.active())?;
    let window=next.get(id).ok_or_else(||refused("Missing compound window"))?;
    // Existing leaf-owned and parent-owned boundary cuts cannot silently
    // migrate when a parent window changes. Refuse only if this edit would
    // invalidate a transition that references this surface or its scope.
    for incoming in &staged.active().clips{
        let Some(cut)=incoming.transition_in.as_ref()else{continue;};
        let Some(outgoing)=staged.active().clips.iter().filter(|c|
            c.track_id==incoming.track_id&&c.start<incoming.start-1e-6)
            .max_by(|a,b|a.start.total_cmp(&b.start))else{continue;};
        let enters=contains(incoming,id)&&!contains(outgoing,id);
        let exits=contains(outgoing,id)&&!contains(incoming,id);
        if (enters&&(incoming.start-window.origin).abs()>1e-6)
            ||(exits&&(incoming.start-window.origin-window.duration).abs()>1e-6)
            ||((enters||exits)&&cut.duration>window.duration+1e-6){
            return Err(refused("Remove the existing boundary transition before changing the compound seam"));
        }
    }
    for record in parent_transitions(staged.active())?.values().filter(|record|{
        let nested_scope=record.scope_id.as_deref().is_some_and(|scope|{
            let mut current=Some(scope);
            while let Some(candidate)=current{
                if candidate==id{return true;}
                current=next.get(candidate).and_then(|node|node.parent_id.as_deref());
            }
            false
        });
        nested_scope||record.outgoing_id==id||record.incoming_id==id
    }){
        let boundary=parent_transition_boundary(staged.active(),record.scope_id.as_deref(),
            &record.outgoing_id,&record.incoming_id,&[])?;
        let outgoing=parent_surface(staged.active(),&record.outgoing_id)?;
        let incoming=parent_surface(staged.active(),&record.incoming_id)?;
        if record.transition.duration>outgoing.duration.min(incoming.duration)+1e-6
            ||!parent_transition_fits(staged.active(),&boundary,record.transition.duration){
            return Err(refused("Remove the existing parent transition before changing this compound boundary"));
        }
    }
    if let Some(style)=styles.get_mut(id){
        if style.has_animation() && (node.origin!=window.origin||node.duration!=window.duration){
            style.animation_clock=Some(style.clock(node.duration).rewindow(node.origin,window.origin)?);
        }
    }
    write_styles(staged.active_mut(),&styles)?;
    render_specs(staged.active())?;
    *project=staged;
    Ok(Outcome{created_id:None,applied:true})
}
/// Validate persisted parent geometry, appearance and transition contracts
/// using the authoritative hierarchy and transition-boundary helpers.
pub fn validate_parent_contract(t:&Timeline)->Result<(),CommandError>{
    let hierarchy=nodes(t)?;
    render_specs(t)?;
    for record in parent_transitions(t)?.values(){
        // Orphan records remain inert until the next successful editor
        // mutation prunes them; malformed records still fail parsing.
        let outgoing_exists=hierarchy.contains_key(&record.outgoing_id)||t.clip(&record.outgoing_id).is_some();
        let incoming_exists=hierarchy.contains_key(&record.incoming_id)||t.clip(&record.incoming_id).is_some();
        let scope_exists=record.scope_id.as_deref().is_none_or(|scope|hierarchy.contains_key(scope));
        if !outgoing_exists||!incoming_exists||!scope_exists{continue;}
        let boundary=parent_transition_boundary(t,record.scope_id.as_deref(),
            &record.outgoing_id,&record.incoming_id,&[])?;
        let outgoing=parent_surface(t,&record.outgoing_id)?;
        let incoming=parent_surface(t,&record.incoming_id)?;
        if record.transition.duration>outgoing.duration.min(incoming.duration)+1e-6
            ||!parent_transition_fits(t,&boundary,record.transition.duration){
            return Err(refused("Invalid compound parent transition window"));
        }
    }
    Ok(())
}
/// Explicit parent appearance is separate from ordinary grouping and from
/// editable child settings. It is opt-in; legacy groups have no render node.
pub const PARENT_STYLES_KEY:&str="concatCompoundStylesV1";

#[cfg_attr(feature="schema",derive(schemars::JsonSchema))]
#[derive(Clone,Debug,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase",default,deny_unknown_fields)]
pub struct CompoundStyle{
    pub scale:f64,pub offset_x:f64,pub offset_y:f64,pub rotation:f64,
    pub stretch_x:f64,pub stretch_y:f64,pub opacity:f64,
    pub keys:Vec<crate::model::ClipKey>,
    pub effects:Vec<crate::model::AppliedFilter>,
    /// Native shape mask, evaluated on the isolated parent surface.
    #[serde(skip_serializing_if="Option::is_none")]
    pub mask:Option<crate::model::ClipMask>,
    /// Native generated-motion ownership; renderer uses only the actual keys.
    #[serde(skip_serializing_if="Option::is_none")]
    pub motion:Option<serde_json::Value>,
    /// Independent authored time domain, relative to the visible parent start.
    #[serde(skip_serializing_if="Option::is_none")]
    pub animation_clock:Option<CompoundAnimationClock>,
}
impl Default for CompoundStyle{
    fn default()->Self{Self{scale:1.0,offset_x:0.0,offset_y:0.0,rotation:0.0,
        stretch_x:1.0,stretch_y:1.0,opacity:1.0,keys:vec![],effects:vec![],mask:None,motion:None,animation_clock:None}}
}
impl CompoundStyle{
    pub fn has_animation(&self)->bool{
        !self.keys.is_empty()||self.motion.is_some()||self.effects.iter().any(|effect|!effect.keys.is_empty())
    }
    pub fn clock(&self,duration:f64)->CompoundAnimationClock{
        self.animation_clock.unwrap_or(CompoundAnimationClock{offset:0.0,duration})
    }
    /// A transient native authoring target, never inserted into the timeline.
    /// Generated keys share the existing authored domain when one is present.
    pub fn motion_target(&self,duration:f64)->Result<Clip,CommandError>{
        self.validate()?;
        if !duration.is_finite()||duration<crate::model::ranges::MIN_CLIP_DURATION||duration>crate::model::ranges::MAX_TIME{return Err(refused("Invalid compound motion duration"));}
        let mut clip=Clip::blank("","",crate::model::ClipKind::Image,"Compound",0.0,self.clock(duration).duration);
        clip.scale=self.scale;clip.offset_x=self.offset_x;clip.offset_y=self.offset_y;
        clip.rotation=self.rotation;clip.stretch_x=self.stretch_x;clip.stretch_y=self.stretch_y;
        clip.opacity=self.opacity;clip.mask=self.mask.clone();clip.keys=self.keys.clone();
        clip.video_effects=self.effects.clone();
        if let Some(motion)=&self.motion{clip.extra.insert(crate::motion_preset::OWNERSHIP_KEY.into(),motion.clone());}
        clip.sort_keys();
        Ok(clip)
    }
    /// Copy only parent authoring channels from a transient native target.
    pub fn update_from_target(&mut self,clip:Clip){
        self.scale=clip.scale;self.offset_x=clip.offset_x;self.offset_y=clip.offset_y;
        self.rotation=clip.rotation;self.stretch_x=clip.stretch_x;self.stretch_y=clip.stretch_y;
        self.opacity=clip.opacity;self.keys=clip.keys;self.effects=clip.video_effects;
        self.mask=clip.mask;self.motion=clip.extra.get(crate::motion_preset::OWNERSHIP_KEY).cloned();
    }
    fn with_motion_keys(&self,keys:Vec<crate::model::ClipKey>)->Result<Self,CommandError>{
        if keys.iter().any(|key|self.keys.iter().any(|old|old.property==key.property)){
            return Err(refused("Compound animation conflicts with existing parent keys"));
        }
        let mut style=self.clone();
        style.keys.extend(keys);
        style.keys.sort_by(|a,b|a.property.name().cmp(b.property.name()).then_with(||a.at.total_cmp(&b.at)));
        style.validate()?;
        Ok(style)
    }
    /// Generate native Basic motion without touching child clips.
    pub fn with_basic_motion(&self,preset:crate::motion_preset::MotionPreset,duration:f64,frame:f64,strength:f64,active_fraction:f64,speed:f64)->Result<Self,CommandError>{
        let target=self.motion_target(duration)?;
        let (keys,_)=preset.keys_with(&target,frame,strength,active_fraction,speed)
            .map_err(|_|refused("Native Basic motion cannot be applied to this compound"))?;
        self.with_motion_keys(keys)
    }
    /// Generate native Physics motion on the parent only.
    pub fn with_physics_motion(&self,preset:crate::physics_motion::PhysicsPreset,duration:f64,frame:f64,controls:crate::physics_motion::PhysicsControls)->Result<Self,CommandError>{
        let target=self.motion_target(duration)?;
        let (keys,_)=preset.keys_with(&target,frame,controls)
            .map_err(|_|refused("Native Physics motion cannot be applied to this compound"))?;
        self.with_motion_keys(keys)
    }
    /// Generate the native Canvas motion key tracks on the parent surface.
    /// Canvas layout/background authoring is separate from motion keys.
    pub fn with_canvas_motion(&self,preset:crate::canvas_motion::CanvasMotionPreset,duration:f64,frame:f64,controls:crate::canvas_motion::CanvasMotionControls)->Result<Self,CommandError>{
        let target=self.motion_target(duration)?;
        let keys=preset.keys(&target,frame,controls)
            .map_err(|_|refused("Native Canvas motion cannot be applied to this compound"))?;
        self.with_motion_keys(keys)
    }
    pub fn validate(&self)->Result<(),CommandError>{
        use crate::model::KeyProperty::*;
        if let Some(clock)=self.animation_clock{clock.validate()?;}
        fn between(n:f64,lo:f64,hi:f64)->bool{n.is_finite()&&n>=lo&&n<=hi}
        if !between(self.scale,0.01,100.0)||!between(self.stretch_x,0.1,10.0)
            ||!between(self.stretch_y,0.1,10.0)||!between(self.offset_x,-10.0,10.0)
            ||!between(self.offset_y,-10.0,10.0)||!between(self.rotation,-36000.0,36000.0)
            ||!between(self.opacity,0.0,1.0)||self.keys.len()>2048||self.effects.len()>128{
            return Err(refused("Compound parent style exceeds supported bounds"));
        }
        let valid_mask_number=|property:crate::model::KeyProperty,value:f64|match property{
            MaskX|MaskY=>between(value,-crate::model::ClipMask::MAX_OFFSET,crate::model::ClipMask::MAX_OFFSET),
            MaskWidth|MaskHeight=>between(value,crate::model::ClipMask::MIN_SIZE,crate::model::ClipMask::MAX_SIZE),
            MaskRotation=>between(value,-36000.0,36000.0),
            MaskRoundness|MaskFeather|MaskOpacity=>between(value,0.0,1.0),
            MaskExpansion=>between(value,-1.0,1.0),
            _=>false,
        };
        if let Some(mask)=&self.mask{
            for property in crate::model::KeyProperty::MASK{
                if !mask.get(property).is_some_and(|value|valid_mask_number(property,value)){
                    return Err(refused("Invalid compound parent mask"));
                }
            }
        }
        for key in &self.keys{
            let valid=match key.property{
                Scale=>between(key.value,0.01,100.0),
                OffsetX|OffsetY=>between(key.value,-10.0,10.0),
                Rotation=>between(key.value,-36000.0,36000.0),
                Opacity=>between(key.value,0.0,1.0),
                property if property.is_mask()=>self.mask.is_some()&&valid_mask_number(property,key.value),
                _=>false,
            };
            if !valid||!between(key.at,0.0,1.0)||key.ease.0.iter().any(|v|!v.is_finite()){
                return Err(refused("Invalid compound parent keyframe"));
            }
        }
        if let Some(motion)=&self.motion{
            let owned:crate::motion_preset::GeneratedOwnership=serde_json::from_value(motion.clone()).map_err(|_|refused("Invalid compound motion ownership"))?;
            if owned.version!=1||owned.preset.len()>128||owned.keys.len()>2048||owned.keys.iter().any(|k|!k.at.is_finite()||!k.value.is_finite()||!(0.0..=1.0).contains(&k.at)||k.ease.0.iter().any(|v|!v.is_finite())){
                return Err(refused("Invalid compound motion ownership"));
            }
        }
        for e in &self.effects{
            if e.id.is_empty()||e.id.len()>128||e.params.values().any(|v|!v.is_finite())
                ||e.keys.values().flatten().any(|k|!k.at.is_finite()||!k.value.is_finite()||k.at<0.0||k.at>1.0||k.ease.0.iter().any(|v|!v.is_finite())){
                return Err(refused("Invalid compound parent effect"));
            }
        }
        Ok(())
    }
}
#[derive(Clone,Debug,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase")]
pub struct CompoundRenderSpec{
    pub id:String,pub origin:f64,pub duration:f64,pub track:usize,pub style:CompoundStyle,
}
/// Decode the one canonical persisted parent appearance map. An absent key
/// means a legacy grouping-only timeline, never an implicit render surface.
pub fn parent_styles(t:&Timeline)->Result<BTreeMap<String,CompoundStyle>,CommandError>{
    let Some(raw)=t.extra.get(PARENT_STYLES_KEY)else{return Ok(BTreeMap::new());};
    let styles:BTreeMap<String,CompoundStyle>=serde_json::from_value(raw.clone()).map_err(|_|refused("Invalid compound parent styles"))?;
    if styles.len()>512{return Err(refused("Too many compound parent styles"));}
    for (id,style) in &styles{
        if id.is_empty()||id.len()>128{return Err(refused("Invalid compound parent identity"));}
        style.validate()?;
    }
    Ok(styles)
}
pub(crate) fn write_styles(t:&mut Timeline,styles:&BTreeMap<String,CompoundStyle>)->Result<(),CommandError>{
    if styles.is_empty(){t.extra.remove(PARENT_STYLES_KEY);}
    else{let value=serde_json::to_value(styles).map_err(|_|refused("Cannot serialize compound parent styles"))?;
        t.extra.insert(PARENT_STYLES_KEY.into(),value);}
    Ok(())
}
/// A native undoable edit changes only the parent appearance, not the child clips.
/// None disables parent compositing; Some(default()) explicitly enables it.
pub fn set_parent_style(project:&mut Project,id:&str,style:Option<CompoundStyle>,locked:&[String])->Result<Outcome,CommandError>{
    let t=project.active();
    let hierarchy=nodes(t)?;
    let node=hierarchy.get(id).ok_or_else(||refused("Compound no longer exists"))?;
    if node.member_ids.is_empty()||node.member_ids.len()>512{return Err(refused("Compound requires 1–512 members"));}
    if t.clips.iter().any(|c|c.id==id)||t.tracks.iter().any(|track|track.id==id)||project.media.iter().any(|m|m.id==id)||project.timelines.iter().any(|timeline|timeline.id==id){
        return Err(refused("Compound parent ID collides with another object"));
    }
    if project.timelines.iter().any(|other|other.id!=t.id&&other.clips.iter().any(|c|contains(c,id)||c.id==id)){
        return Err(refused("Compound parent ID is already used in another timeline"));
    }
    if t.clips.iter().any(|c|contains(c,id)&&(locked.contains(&c.track_id)
        ||!t.track(&c.track_id).is_some_and(|track|track.visible
            &&track.extra.get("locked").and_then(serde_json::Value::as_bool)!=Some(true)))){
        return Err(refused("Compound contains a hidden or locked track"));
    }
    let mut styles=parent_styles(t)?;
    if let Some(style)=style{
        style.validate()?;
        if styles.get(id)==Some(&style){return Ok(Outcome::default());}
        styles.insert(id.to_owned(),style);
        if styles.len()>512{return Err(refused("Too many compound parent styles"));}
        // Reject an incompatible active render hierarchy before committing a parent edit.
        render_specs_with_styles(t,&styles)?;
    }else if styles.remove(id).is_none(){return Ok(Outcome::default());}
    render_specs_with_styles(t,&styles)?;
    write_styles(project.active_mut(),&styles)?;
    Ok(Outcome{created_id:None,applied:true})
}
fn validate_detached_audio_clips(audio:&Clip,source:&Clip)->Result<(),CommandError>{
    if audio.kind!=crate::model::ClipKind::Audio||source.kind!=crate::model::ClipKind::Video
        ||audio.track_id==source.track_id||path(audio)!=path(source)
        ||audio.start<source.start-1e-6
        ||audio.start+audio.duration>source.start+source.duration+1e-6{
        return Err(refused("Detached audio must remain inside its linked video in the same compound"));
    }
    Ok(())
}
fn validate_detached_audio_pair(t:&Timeline,audio:&Clip,source_id:&str,members:&HashSet<&str>)->Result<(),CommandError>{
    let source=t.clip(source_id).filter(|clip|members.contains(clip.id.as_str()))
        .ok_or_else(||refused("Include the linked video source in the compound"))?;
    validate_detached_audio_clips(audio,source)
}

/// Shared dependency closure for clipboard and drag duplication. Every
/// copied companion must retain its canonical source and timing contract.
pub(crate) fn validate_copy_dependencies(copies:&[Clip])->Result<(),CommandError>{
    let by_id:std::collections::HashMap<&str,&Clip>=copies.iter()
        .map(|clip|(clip.id.as_str(),clip)).collect();
    for clip in copies{
        if let Some(source_id)=clip.detached_from.as_deref(){
            let source=by_id.get(source_id).ok_or_else(||refused("Copy detached audio together with its linked video source"))?;
            validate_detached_audio_clips(clip,source)?;
        }
        if let Some(owner_id)=clip.extra.get("canvasOwner"){
            let owner_id=owner_id.as_str().filter(|id|!id.is_empty())
                .ok_or_else(||refused("Invalid Canvas owner identity"))?;
            let owner=by_id.get(owner_id).ok_or_else(||refused("Copy a Canvas companion together with its owner"))?;
            if owner.id==clip.id||owner.extra.contains_key("canvasOwner")
                ||(owner.start-clip.start).abs()>1e-6||(owner.duration-clip.duration).abs()>1e-6{
                return Err(refused("Canvas companion must remain aligned with its owner"));
            }
            if matches!(clip.kind,crate::model::ClipKind::Video|crate::model::ClipKind::Image)
                &&((owner.source_start-clip.source_start).abs()>1e-6
                    ||(owner.speed-clip.speed).abs()>1e-6||owner.speed_curve!=clip.speed_curve){
                return Err(refused("Canvas source companion must match its owner"));
            }
        }
        if let Some(source_id)=clip.extra.get("gpuCaptionSource"){
            let source_id=source_id.as_str().filter(|id|!id.is_empty())
                .ok_or_else(||refused("Invalid caption source identity"))?;
            let source=by_id.get(source_id).ok_or_else(||refused("Copy a linked caption together with its source"))?;
            if source.id==clip.id||clip.start<source.start-1e-6||clip.start+clip.duration>source.start+source.duration+1e-6{
                return Err(refused("Caption must remain inside its linked source interval"));
            }
        }
        if let Some(saved)=clip.extra.get("canvasOriginal"){
            serde_json::from_value::<Clip>(saved.clone()).map_err(|_|refused("Invalid Canvas restoration snapshot"))?;
        }
        if clip.extra.contains_key("captionWords")&&clip.text.as_ref().is_none_or(|text|text.karaoke_words.is_empty()){
            return Err(refused("Caption metadata has no canonical word timings"));
        }
        if let Some(text)=clip.text.as_ref().filter(|text|!text.karaoke_words.is_empty()){
            text.validate_caption_words(clip.duration).map_err(|error|refused(&error))?;
            if let Some(raw)=clip.extra.get("captionWords"){
                if serde_json::to_value(&text.karaoke_words).ok().as_ref()!=Some(raw){
                    return Err(refused("Caption timing metadata disagrees with canonical words"));
                }
            }
        }
    }
    Ok(())
}
/// Retiming is relative to the current parent duration. Apply the same
/// affine time mapping to every child, including nested groups and audio.
pub fn retime_parent(project:&mut Project,id:&str,factor:f64,locked:&[String])->Result<Outcome,CommandError>{
    use crate::model::{ClipKind,ranges::{MIN_SPEED,MAX_SPEED,MIN_CLIP_DURATION,MAX_TIME}};
    if !factor.is_finite()||!(MIN_SPEED..=MAX_SPEED).contains(&factor){return Err(refused("Invalid compound speed factor"));}
    let hierarchy=nodes(project.active())?;
    let node=hierarchy.get(id).ok_or_else(||refused("Compound no longer exists"))?;
    if !(1..=512).contains(&node.member_ids.len()){return Err(refused("Compound requires 1–512 members"));}
    if factor==1.0{return Ok(Outcome::default());}
    let mut styles=parent_styles(project.active())?;
    let mut ancestor=node.parent_id.as_ref();
    while let Some(parent)=ancestor {
        if styles.get(parent).is_some_and(|style|!style.keys.is_empty()||style.motion.is_some()
            ||style.effects.iter().any(|effect|!effect.keys.is_empty())){
            return Err(refused("Retime the enclosing animated compound or edit its appearance first"));
        }
        ancestor=hierarchy.get(parent).and_then(|n|n.parent_id.as_ref());
    }
    let members:HashSet<_>=node.member_ids.iter().map(String::as_str).collect();
    let mut staged=project.clone();
    let touched:HashSet<String>=project.active().clips.iter().filter(|c|members.contains(c.id.as_str())).map(|c|c.track_id.clone()).collect();
    for c in &project.active().clips{
        let inside=members.contains(c.id.as_str());
        if inside{
            if locked.contains(&c.track_id)||!project.active().track(&c.track_id).is_some_and(|t|t.visible&&t.extra.get("locked").and_then(serde_json::Value::as_bool)!=Some(true)){
                return Err(refused("Compound contains hidden or locked tracks"));
            }
            if let Some(source)=c.detached_from.as_deref(){
                validate_detached_audio_pair(project.active(),c,source,&members)?;
            }
            if let Some(saved)=c.extra.get("canvasOriginal"){
                serde_json::from_value::<Clip>(saved.clone()).map_err(|_|refused("Invalid canvas restoration snapshot"))?;
            }
            if let Some(owner)=c.extra.get("canvasOwner"){
                let owner=owner.as_str().filter(|id|members.contains(*id))
                    .and_then(|id|project.active().clip(id))
                    .ok_or_else(||refused("Include the canvas owner before retiming"))?;
                if owner.id==c.id||owner.extra.contains_key("canvasOwner")||
                    (owner.start-c.start).abs()>1e-6||(owner.duration-c.duration).abs()>1e-6{
                    return Err(refused("Canvas companion must be aligned with its owner before retiming"));
                }
                if matches!(c.kind,ClipKind::Video|ClipKind::Image)&&
                    ((owner.source_start-c.source_start).abs()>1e-6||(owner.speed-c.speed).abs()>1e-6||owner.speed_curve!=c.speed_curve){
                    return Err(refused("Canvas source companion must match its owner before retiming"));
                }
            }
            if let Some(source)=c.extra.get("gpuCaptionSource"){
                let source_id=source.as_str().filter(|id|members.contains(*id)&&*id!=c.id)
                    .ok_or_else(||refused("Include a distinct caption source in the compound before retiming"))?;
                let linked=project.active().clip(source_id)
                    .ok_or_else(||refused("Include the caption source in the compound before retiming"))?;
                if c.start<linked.start-1e-6||c.start+c.duration>linked.start+linked.duration+1e-6{
                    return Err(refused("Caption lies outside its linked source interval"));
                }
            }
            if c.extra.contains_key("captionWords")&&c.text.as_ref().is_none_or(|text|text.karaoke_words.is_empty()){
                return Err(refused("Caption timing metadata has no canonical word timings"));
            }
            if let Some(text)=c.text.as_ref().filter(|text|!text.karaoke_words.is_empty()){
                text.validate_caption_words(c.duration).map_err(|e|refused(&e))?;
                if let Some(raw)=c.extra.get("captionWords"){
                    if serde_json::to_value(&text.karaoke_words).ok().as_ref()!=Some(raw){
                        return Err(refused("Caption timing metadata disagrees with canonical words"));
                    }
                }
            }
        }else if c.detached_from.as_ref().is_some_and(|source|members.contains(source.as_str()))||
            ["canvasOwner","gpuCaptionSource"].iter().any(|k|c.extra.get(*k).and_then(serde_json::Value::as_str).is_some_and(|source|members.contains(source))){
            return Err(refused("Compound retiming would affect linked clips outside the scope"));
        }
    }
    for c in &mut staged.active_mut().clips{
        if !members.contains(c.id.as_str()){continue;}
        let untouched=crate::canvas_preset::untouched_companion(c);
        let c=Arc::make_mut(c);
        c.start=node.origin+(c.start-node.origin)/factor;
        c.duration/=factor;
        if !c.start.is_finite()||!c.duration.is_finite()||c.start<0.0||c.duration<MIN_CLIP_DURATION||c.start+c.duration>MAX_TIME{
            return Err(refused("Compound speed exceeds native timeline bounds"));
        }
        if matches!(c.kind,ClipKind::Video|ClipKind::Audio){
            c.speed*=factor;
            if !c.speed.is_finite()||!(MIN_SPEED..=MAX_SPEED).contains(&c.speed){return Err(refused("Compound speed exceeds child media rate bounds"));}
            if let Some(curve)=&mut c.speed_curve{
                for point in curve{point.speed*=factor;
                    if !point.speed.is_finite()||!(MIN_SPEED..=MAX_SPEED).contains(&point.speed){return Err(refused("Compound speed exceeds child curve rate bounds"));}
                }
            }
        }
        // Speech timings are local milliseconds, unlike normalized visual
        // keys. Scale both canonical words and their persisted mirror.
        if let Some(text)=c.text.as_mut().filter(|text|!text.karaoke_words.is_empty()){
            for word in &mut text.karaoke_words{
                word.start_ms=(word.start_ms as f64/factor).round() as u64;
                word.end_ms=(word.end_ms as f64/factor).round() as u64;
            }
            text.validate_caption_words(c.duration).map_err(|e|refused(&e))?;
            if c.extra.contains_key("captionWords"){
                c.extra.insert("captionWords".into(),serde_json::to_value(&text.karaoke_words).map_err(|e|refused(&e.to_string()))?);
            }
        }
        c.fade_in/=factor;c.fade_out/=factor;
        if !c.fade_in.is_finite()||!c.fade_out.is_finite()||c.fade_in<0.0||c.fade_out<0.0{
            return Err(refused("Compound speed produces invalid audio fades"));
        }
        if let Some(cut)=&mut c.transition_in{
            cut.duration/=factor;
            if !cut.duration.is_finite()||cut.duration<crate::model::ranges::MIN_TRANSITION{return Err(refused("Compound speed makes a transition too short"));}
            c.extra.remove("concatRandomTransition");
        }
        if untouched{crate::canvas_preset::stamp_companion(c);}
    }
    // Explicit descendant windows must follow the same affine mapping as
    // their contents. Leaving them at their old absolute positions changes
    // the nested composition and its normalized animation time domain.
    let mut geometries=parent_geometries(staged.active())?;
    for (group,geometry) in &mut geometries {
        let mut current=Some(group.as_str());
        let mut inside=false;
        while let Some(candidate)=current {
            if candidate==id {inside=true;break;}
            current=hierarchy.get(candidate).and_then(|n|n.parent_id.as_deref());
        }
        if inside {
            let updated=CompoundGeometry{
                start:node.origin+(geometry.start-node.origin)/factor,
                duration:geometry.duration/factor,
            };
            updated.validate()?;
            *geometry=updated;
        }
    }
    write_parent_geometries(staged.active_mut(),&geometries)?;
    for (group,style) in &mut styles{
        let mut current=Some(group.as_str());
        while let Some(candidate)=current{
            if candidate==id{
                if let Some(clock)=style.animation_clock{
                    style.animation_clock=Some(clock.retimed(factor)?);
                }
                break;
            }
            current=hierarchy.get(candidate).and_then(|n|n.parent_id.as_deref());
        }
    }
    write_styles(staged.active_mut(),&styles)?;
    // Parent-owned cuts inside the retimed subtree follow the same affine
    // clock. A cut crossing the subtree boundary is preserved only if its
    // visible surfaces still meet exactly after retiming.
    let group_inside=|candidate:&str|{
        let mut current=Some(candidate);
        while let Some(value)=current{
            if value==id{return true;}
            current=hierarchy.get(value).and_then(|parent|parent.parent_id.as_deref());
        }
        false
    };
    let surface_inside=|surface:&str|{
        if hierarchy.contains_key(surface){group_inside(surface)}else{members.contains(surface)}
    };
    let mut transitions=parent_transitions(staged.active())?;
    for record in transitions.values_mut(){
        let internal=record.scope_id.as_deref().is_some_and(|scope|group_inside(scope))
            &&surface_inside(&record.outgoing_id)&&surface_inside(&record.incoming_id);
        if internal{
            record.transition.duration/=factor;
            validate_parent_transition(&record.transition)?;
        }
        let boundary=parent_transition_boundary(staged.active(),record.scope_id.as_deref(),
            &record.outgoing_id,&record.incoming_id,&[])
            .map_err(|_|refused("Compound retime would invalidate a parent transition boundary"))?;
        let outgoing=parent_surface(staged.active(),&record.outgoing_id)?;
        let incoming=parent_surface(staged.active(),&record.incoming_id)?;
        if record.transition.duration>outgoing.duration.min(incoming.duration)+1e-6
            ||!parent_transition_fits(staged.active(),&boundary,record.transition.duration){
            return Err(refused("Compound retime would invalidate a parent transition window"));
        }
    }
    write_parent_transitions(staged.active_mut(),&transitions)?;
    // Validate actual lane geometry and native transition seams without
    // requiring rigid displacement (retiming intentionally changes spacing).
    drag_edit::collisions(&staged,Some(&touched))?;
    drag_edit::transition_seams(project,&staged,&touched)?;
    // The regular reconciliation path must not silently alter outside clips.
    crate::commands::reconcile_compound_retime(project,&mut staged);
    for c in &project.active().clips{
        if !members.contains(c.id.as_str())&&staged.active().clip(&c.id)!=Some(c.as_ref()){
            return Err(refused("Compound speed would change an outside transition"));
        }
        if members.contains(c.id.as_str())&&c.transition_in.is_some()&&staged.active().clip(&c.id).is_none_or(|v|v.transition_in.is_none()){
            return Err(refused("Compound speed would remove an authored transition"));
        }
    }
    let next=nodes(staged.active())?;
    if next.get(id).is_none_or(|n|(n.origin-node.origin).abs()>1e-6||(n.duration-node.duration/factor).abs()>1e-6){
        return Err(refused("Compound speed did not preserve the requested parent span"));
    }
    render_specs(staged.active())?;
    *project=staged;
    Ok(Outcome{created_id:None,applied:true})
}
fn copy_mapped_parent_transitions(before:&Timeline,after:&mut Timeline,
    groups:&std::collections::HashMap<String,String>,clips:&std::collections::HashMap<String,String>)->Result<(),CommandError>{
    if groups.is_empty()&&clips.is_empty(){return Ok(());}
    let source=parent_transitions(before)?;
    let mut destination=parent_transitions(after)?;
    let map_surface=|id:&str|groups.get(id).or_else(||clips.get(id)).cloned();
    for record in source.values(){
        let (Some(outgoing_id),Some(incoming_id))=(map_surface(&record.outgoing_id),map_surface(&record.incoming_id))else{continue;};
        let scope_id=match record.scope_id.as_deref(){
            Some(old)=>{let Some(mapped)=groups.get(old)else{continue;};Some(mapped.clone())}
            None=>None,
        };
        if destination.contains_key(&incoming_id){continue;}
        let Ok(boundary)=parent_transition_boundary(after,scope_id.as_deref(),&outgoing_id,&incoming_id,&[])else{continue;};
        let Ok(outgoing)=parent_surface(after,&outgoing_id)else{continue;};
        let Ok(incoming)=parent_surface(after,&incoming_id)else{continue;};
        if record.transition.duration>outgoing.duration.min(incoming.duration)+1e-6
            ||!parent_transition_fits(after,&boundary,record.transition.duration){continue;}
        destination.insert(incoming_id.clone(),ParentTransition{
            scope_id:boundary.scope_id,outgoing_id,incoming_id,transition:record.transition.clone()
        });
    }
    write_parent_transitions(after,&destination)
}
/// Preserve styles when a complete group is copied with fresh group IDs.
/// Partial selections remain ordinary grouping-only copies.
pub fn copy_parent_styles(before:&Timeline,after:&mut Timeline,groups:&std::collections::HashMap<String,String>,clips:&std::collections::HashMap<String,String>)->Result<(),CommandError>{
    let source_styles=parent_styles(before)?;
    let source_geometry=parent_geometries(before)?;
    let mut styles=parent_styles(after)?;
    let mut geometries=parent_geometries(after)?;
    let hierarchy=nodes(before)?;
    let destination_hierarchy=nodes(after)?;
    for (old,new) in groups{
        if hierarchy.get(old).is_some_and(|node|node.member_ids.iter().all(|id|clips.contains_key(id))){
            if let Some(style)=source_styles.get(old).cloned(){styles.insert(new.clone(),style);}
            if let (Some(geometry),Some(source),Some(destination))=
                (source_geometry.get(old),hierarchy.get(old),destination_hierarchy.get(new)){
                let source_origin=content_origin(before,source).ok_or_else(||refused("Missing source compound content"))?;
                let destination_origin=content_origin(after,destination).ok_or_else(||refused("Missing copied compound content"))?;
                geometries.insert(new.clone(),CompoundGeometry{
                    start:destination_origin+(geometry.start-source_origin),
                    duration:geometry.duration,
                });
            }
        }
    }
    if styles.len()>512||geometries.len()>512{return Err(refused("Too many compound parent records"));}
    write_parent_geometries(after,&geometries)?;
    nodes(after)?;
    render_specs_with_styles(after,&styles)?;
    write_styles(after,&styles)?;
    copy_mapped_parent_transitions(before,after,groups,clips)
}
/// Copying a child from an open parent does not copy that enclosing parent.
pub fn detach_copy_scope(clip:&mut Clip,group:&str){
    let mut ids=path(clip);
    if let Some(at)=ids.iter().position(|id|id==group){
        ids.truncate(at);
        let collapsed=drag_edit::collapsed_group_ids(clip);
        set_path(clip,ids,collapsed);
    }
}
/// Transient clipboard-only metadata. Never persist it on a pasted clip.
pub const CLIPBOARD_STYLES_KEY:&str="concatCompoundClipboardStylesV1";
#[derive(Clone,Copy,Debug,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct ClipboardGeometry{offset:f64,duration:f64}
/// Capture appearance at copy time, even if the source is later edited or deleted.
pub fn snapshot_clipboard_styles(t:&Timeline,copies:&mut [Clip])->Result<(),CommandError>{
    let selected:HashSet<_>=copies.iter().map(|c|c.id.clone()).collect();
    let mut styles=parent_styles(t)?;
    let geometries=parent_geometries(t)?;
    let hierarchy=nodes(t)?;
    styles.retain(|id,_|copies.iter().any(|c|contains(c,id))&&hierarchy.get(id).is_some_and(|node|node.member_ids.iter().all(|id|selected.contains(id))));
    let geometry_snapshot:BTreeMap<String,ClipboardGeometry>=geometries.into_iter().filter_map(|(id,geometry)|{
        let node=hierarchy.get(&id)?;
        if !copies.iter().any(|c|contains(c,&id))||!node.member_ids.iter().all(|child|selected.contains(child)){return None;}
        let origin=content_origin(t,node)?;
        Some((id,ClipboardGeometry{offset:geometry.start-origin,duration:geometry.duration}))
    }).collect();
    let transitions=parent_transitions(t)?.into_iter().filter(|(_,record)|{
        let included=|id:&str|hierarchy.get(id).map_or_else(||selected.contains(id),|node|
            node.member_ids.iter().all(|member|selected.contains(member)));
        let scope_included=record.scope_id.as_deref().is_none_or(|id|hierarchy.get(id)
            .is_some_and(|node|node.member_ids.iter().all(|member|selected.contains(member))));
        included(&record.outgoing_id)&&included(&record.incoming_id)&&scope_included
    }).collect::<BTreeMap<_,_>>();
    let snapshot=serde_json::json!({"styles":styles,"geometry":geometry_snapshot,"transitions":transitions});
    if let Some(clip)=copies.first_mut(){clip.extra.insert(CLIPBOARD_STYLES_KEY.into(),snapshot);}
    Ok(())
}
/// Restore only remapped groups present in the copied snapshots, keeping
/// destination parent records intact.
pub fn paste_clipboard_styles(t:&mut Timeline,raw:serde_json::Value,groups:&std::collections::HashMap<String,String>,clips:&std::collections::HashMap<String,String>)->Result<(),CommandError>{
    let (snapshot,geometry_snapshot,transition_snapshot):(BTreeMap<String,CompoundStyle>,BTreeMap<String,ClipboardGeometry>,BTreeMap<String,ParentTransition>)=
        if raw.get("styles").is_some()||raw.get("geometry").is_some()||raw.get("transitions").is_some(){
            (serde_json::from_value(raw.get("styles").cloned().unwrap_or_else(||serde_json::json!({}))).map_err(|_|refused("Invalid compound clipboard styles"))?,
             serde_json::from_value(raw.get("geometry").cloned().unwrap_or_else(||serde_json::json!({}))).map_err(|_|refused("Invalid compound clipboard geometry"))?,
             serde_json::from_value(raw.get("transitions").cloned().unwrap_or_else(||serde_json::json!({}))).map_err(|_|refused("Invalid compound clipboard transitions"))?)
        }else{
            (serde_json::from_value(raw).map_err(|_|refused("Invalid compound clipboard styles"))?,BTreeMap::new(),BTreeMap::new())
        };
    if snapshot.len()>512||geometry_snapshot.len()>512||transition_snapshot.len()>512{return Err(refused("Too many compound clipboard records"));}
    let mut styles=parent_styles(t)?;
    let mut geometries=parent_geometries(t)?;
    let hierarchy=nodes(t)?;
    for (old,style) in snapshot{
        style.validate()?;
        let Some(id)=groups.get(&old) else{continue;};
        if !hierarchy.get(id).is_some_and(|node|!node.member_ids.is_empty()&&node.member_ids.len()<=512){return Err(refused("Incomplete compound clipboard group"));}
        styles.insert(id.clone(),style);
    }
    for (old,geometry) in geometry_snapshot{
        if !geometry.offset.is_finite()||!geometry.duration.is_finite()
            ||geometry.duration<crate::model::ranges::MIN_CLIP_DURATION{
            return Err(refused("Invalid compound clipboard geometry"));
        }
        let Some(id)=groups.get(&old)else{continue;};
        let node=hierarchy.get(id).ok_or_else(||refused("Incomplete compound clipboard geometry"))?;
        let value=CompoundGeometry{start:node.origin+geometry.offset,duration:geometry.duration};
        value.validate()?;
        geometries.insert(id.clone(),value);
    }
    if styles.len()>512||geometries.len()>512{return Err(refused("Too many compound parent records"));}
    write_parent_geometries(t,&geometries)?;
    nodes(t)?;
    render_specs_with_styles(t,&styles)?;
    write_styles(t,&styles)?;
    let mut transitions=parent_transitions(t)?;
    for record in transition_snapshot.values(){
        let map_surface=|id:&str|groups.get(id).or_else(||clips.get(id)).cloned();
        let (Some(outgoing_id),Some(incoming_id))=(map_surface(&record.outgoing_id),map_surface(&record.incoming_id))else{continue;};
        let scope_id=match record.scope_id.as_deref(){
            Some(old)=>{let Some(mapped)=groups.get(old)else{continue;};Some(mapped.clone())}
            None=>None,
        };
        if transitions.contains_key(&incoming_id){continue;}
        let Ok(boundary)=parent_transition_boundary(t,scope_id.as_deref(),&outgoing_id,&incoming_id,&[])else{continue;};
        let Ok(outgoing)=parent_surface(t,&outgoing_id)else{continue;};
        let Ok(incoming)=parent_surface(t,&incoming_id)else{continue;};
        if record.transition.duration>outgoing.duration.min(incoming.duration)+1e-6
            ||!parent_transition_fits(t,&boundary,record.transition.duration){continue;}
        transitions.insert(incoming_id.clone(),ParentTransition{scope_id:boundary.scope_id,
            outgoing_id,incoming_id,transition:record.transition.clone()});
    }
    write_parent_transitions(t,&transitions)?;
    Ok(())
}
/// Remove records whose last member disappeared, only after a committed
/// outer editor operation. Never prune inside temporary detached scopes.
pub fn prune_orphan_styles(t:&mut Timeline){
    if let Ok(mut styles)=parent_styles(t){
        let count=styles.len();
        styles.retain(|id,_|t.clips.iter().any(|c|contains(c,id)));
        if count!=styles.len(){let _=write_styles(t,&styles);}
    }
    if let Ok(mut geometries)=parent_geometries(t){
        let count=geometries.len();
        geometries.retain(|id,_|t.clips.iter().any(|c|contains(c,id)));
        if count!=geometries.len(){let _=write_parent_geometries(t,&geometries);}
    }
    prune_parent_transitions(t);
}
/// Convert absolute timeline seconds into parent-local seconds.
impl CompoundNode{
    pub fn local_time(&self,absolute:f64)->f64{absolute-self.origin}
    pub fn absolute_time(&self,local:f64)->f64{self.origin+local}
}
/// Authored animation clock, independent of the visible composition window.
/// The offset is measured from the visible window's start to animation zero.
/// A negative offset represents a window trimmed into an existing animation.
#[cfg_attr(feature="schema",derive(schemars::JsonSchema))]
#[derive(Clone,Copy,Debug,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct CompoundAnimationClock{
    pub offset:f64,
    pub duration:f64,
}
impl CompoundAnimationClock{
    pub fn validate(&self)->Result<(),CommandError>{
        use crate::model::ranges::{MIN_CLIP_DURATION,MAX_TIME};
        if !self.offset.is_finite()||self.offset.abs()>MAX_TIME
            ||!self.duration.is_finite()||self.duration<MIN_CLIP_DURATION||self.duration>MAX_TIME{
            return Err(refused("Invalid compound animation clock"));
        }
        Ok(())
    }
    pub fn progress_at(&self,visible_local:f64)->f64{
        ((visible_local-self.offset)/self.duration).clamp(0.0,1.0)
    }
    /// Preserve authored time when the visible window changes its start.
    pub fn rewindow(self,old_start:f64,new_start:f64)->Result<Self,CommandError>{
        let next=Self{offset:self.offset+old_start-new_start,..self};
        next.validate()?;
        Ok(next)
    }
    /// Apply the same affine speed mapping as the parent composition.
    pub fn retimed(self,factor:f64)->Result<Self,CommandError>{
        if !factor.is_finite()||factor<=0.0{return Err(refused("Invalid compound animation speed"));}
        let next=Self{offset:self.offset/factor,duration:self.duration/factor};
        next.validate()?;
        Ok(next)
    }
}
impl CompoundRenderSpec{
    /// The authored domain is independent of the visible composition window.
    pub fn animation_clock(&self)->CompoundAnimationClock{
        self.style.clock(self.duration)
    }
    /// Normalized local progress for the existing native keyframe evaluator.
    pub fn progress_at(&self,absolute:f64)->f64{
        self.animation_clock().progress_at(absolute-self.origin)
    }
}
/// Build render descriptors from the persisted, explicitly enabled parent
/// styles and the canonical group hierarchy. Stale styles do not activate
/// unrelated clips; callers may prune orphaned ids on a subsequent edit.
pub fn render_specs(t:&Timeline)->Result<BTreeMap<String,CompoundRenderSpec>,CommandError>{
    render_specs_with_styles(t,&parent_styles(t)?)
}
fn render_specs_with_styles(t:&Timeline,styles:&BTreeMap<String,CompoundStyle>)->Result<BTreeMap<String,CompoundRenderSpec>,CommandError>{
    let hierarchy=nodes(t)?;
    // Geometry-only parents must also own a visible render window.
    // Do not persist a synthetic style or activate ordinary groups.
    let mut active_styles=styles.clone();
    for id in parent_geometries(t)?.keys(){
        active_styles.entry(id.clone()).or_default();
    }
    // Parent transitions need isolated endpoint surfaces even when the
    // groups have no explicit appearance. Activate each valid endpoint and
    // every ancestor up to the shared scope with the neutral parent style.
    for record in parent_transitions(t)?.values(){
        let Ok(boundary)=parent_transition_boundary(t,record.scope_id.as_deref(),
            &record.outgoing_id,&record.incoming_id,&[])else{continue;};
        let (Ok(outgoing),Ok(incoming))=(parent_surface(t,&record.outgoing_id),parent_surface(t,&record.incoming_id))
            else{continue;};
        if record.transition.duration>outgoing.duration.min(incoming.duration)+1e-6
            ||!parent_transition_fits(t,&boundary,record.transition.duration){continue;}
        for surface_id in [&record.outgoing_id,&record.incoming_id]{
            if let Some(node)=hierarchy.get(surface_id){
                let mut current=Some(node.id.as_str());
                while let Some(id)=current{
                    active_styles.entry(id.to_owned()).or_default();
                    current=hierarchy.get(id).and_then(|parent|parent.parent_id.as_deref());
                }
            }else if let Some(clip)=t.clip(surface_id){
                for id in path(clip){active_styles.entry(id).or_default();}
            }
        }
        if let Some(scope)=record.scope_id.as_deref(){
            let mut current=Some(scope);
            while let Some(id)=current{
                let Some(node)=hierarchy.get(id)else{break;};
                active_styles.entry(id.to_owned()).or_default();
                current=node.parent_id.as_deref();
            }
        }
    }
    if active_styles.is_empty(){return Ok(BTreeMap::new());}
    let ranks:BTreeMap<_,_>=t.tracks.iter().enumerate().map(|(i,track)|(track.id.as_str(),i)).collect();
    let mut specs=BTreeMap::new();
    for (id,style) in &active_styles{
        let Some(node)=hierarchy.get(id)else{continue;};
        style.validate()?;
        if node.member_ids.iter().any(|id|t.clip(id).is_none_or(|c|!ranks.contains_key(c.track_id.as_str()))){
            return Err(refused("Compound render member has no track"));
        }
        let track=node.member_ids.iter().filter_map(|id|t.clip(id)).filter(|c|c.kind!=crate::model::ClipKind::Audio)
            .filter_map(|c|ranks.get(c.track_id.as_str()).copied()).max()
            // Audio-only parents still need a timing descriptor, but never
            // allocate a picture surface because no visual leaf references it.
            .or_else(||node.member_ids.iter().filter_map(|id|t.clip(id))
                .filter_map(|c|ranks.get(c.track_id.as_str()).copied()).max());
        if let Some(track)=track{
            specs.insert(id.clone(),CompoundRenderSpec{id:id.clone(),origin:node.origin,duration:node.duration,track,style:style.clone()});
        }
    }
    // Match the desktop and CUDA renderer limit without rejecting legacy,
    // grouping-only ancestors that do not allocate a compositing surface.
    if t.clips.iter().any(|c|path(c).iter().filter(|id|specs.contains_key(*id)).count()>16){
        return Err(refused("Compound render depth exceeds 16"));
    }
    Ok(specs)
}
/// Outermost-to-innermost activated parents for a clip.
pub fn render_path(c:&Clip,specs:&BTreeMap<String,CompoundRenderSpec>)->Vec<CompoundRenderSpec>{
    path(c).iter().rev().filter_map(|id|specs.get(id).cloned()).collect()
}
/// Detect complete collapsed parents targeted by a timeline split.
pub fn split_roots(t:&Timeline,ids:&[String],time:f64)->Result<HashSet<String>,CommandError>{
    if !time.is_finite() || time < 0.0 || time>crate::model::ranges::MAX_TIME { return Err(refused("Invalid compound split time")); }
    let selected:HashSet<_>=ids.iter().map(String::as_str).collect();
    let hierarchy=nodes(t)?;
    let mut roots=HashSet::new();
    for c in &t.clips{
        if !selected.contains(c.id.as_str()){continue;}
        if let Some(group)=drag_edit::visible_compound_group(c){
            let node=hierarchy.get(group).ok_or_else(||refused("Missing compound split target"))?;
            if time>node.origin&&time<node.origin+node.duration{
                if !node.member_ids.iter().all(|id|selected.contains(id.as_str())){return Err(refused("Select the complete compound before splitting"));}
                roots.insert(group.to_owned());
            }
        }
    }
    if roots.is_empty(){return Ok(roots);}
    let members:HashSet<_>=t.clips.iter().filter(|c|roots.iter().any(|id|contains(c,id))).map(|c|c.id.as_str()).collect();
    for c in &t.clips{
        if members.contains(c.id.as_str()){
            // Detached audio can be shorter than its source, but both sides
            // must remain contained in the same compound and be split together.
            if let Some(source)=c.detached_from.as_deref(){
                validate_detached_audio_pair(t,c,source,&members)?;
            }
            // Generated Canvas companions are parent-owned and must stay exactly aligned.
            if let Some(owner)=c.extra.get("canvasOwner").and_then(serde_json::Value::as_str){
                let parent=t.clip(owner).filter(|p|members.contains(p.id.as_str())&&p.id!=c.id&&!p.extra.contains_key("canvasOwner"))
                    .ok_or_else(||refused("Include a distinct Canvas owner before splitting the compound"))?;
                if (parent.start-c.start).abs()>1e-6||(parent.duration-c.duration).abs()>1e-6{
                    return Err(refused("Split nonaligned Canvas companions explicitly"));
                }
                if matches!(c.kind,crate::model::ClipKind::Video|crate::model::ClipKind::Image)
                    &&((parent.source_start-c.source_start).abs()>1e-6
                        ||(parent.speed-c.speed).abs()>1e-6||parent.speed_curve!=c.speed_curve){
                    return Err(refused("Canvas source companion must match its owner before splitting"));
                }
            }
            if let Some(source)=c.extra.get("gpuCaptionSource").and_then(serde_json::Value::as_str){
                let parent=t.clip(source).filter(|p|members.contains(p.id.as_str())&&p.id!=c.id)
                    .ok_or_else(||refused("Include a distinct caption source before splitting the compound"))?;
                if c.start<parent.start-1e-6||c.start+c.duration>parent.start+parent.duration+1e-6{
                    return Err(refused("Caption lies outside its linked source interval"));
                }
            }
            for key in ["canvasOwner","gpuCaptionSource"]{
                if c.extra.get(key).is_some_and(|v|!v.is_string()){
                    return Err(refused("Invalid linked source identity"));
                }
            }
            if let Some(saved)=c.extra.get("canvasOriginal"){
                serde_json::from_value::<Clip>(saved.clone()).map_err(|_|refused("Invalid canvas restoration snapshot"))?;
            }
            if c.extra.contains_key("captionWords")&&c.text.as_ref().is_none_or(|s|s.karaoke_words.is_empty()){
                return Err(refused("Caption metadata has no canonical word timings"));
            }
            if let Some(text)=c.text.as_ref().filter(|s|!s.karaoke_words.is_empty()){
                text.validate_caption_words(c.duration).map_err(|e|refused(&e))?;
                if let Some(raw)=c.extra.get("captionWords"){
                    if serde_json::to_value(&text.karaoke_words).ok().as_ref()!=Some(raw){
                        return Err(refused("Caption timing metadata disagrees with canonical words"));
                    }
                }
            }
             if !t.track(&c.track_id).is_some_and(|track|track.visible
                &&track.extra.get("locked").and_then(serde_json::Value::as_bool)!=Some(true)){
                return Err(refused("Compound split contains a hidden or locked track"));
            }
        }
        if !members.contains(c.id.as_str())&&(c.detached_from.as_ref().is_some_and(|id|members.contains(id.as_str()))||
            ["canvasOwner","gpuCaptionSource"].iter().any(|key|c.extra.get(*key).and_then(serde_json::Value::as_str).is_some_and(|id|members.contains(id)))){
            return Err(refused("Split linked compound contents explicitly"));
        }
    }
    Ok(roots)
}
/// Partition the native split's leaves. Crossing nested nodes receive fresh
/// right-side IDs; parent key windows reuse the native clip evaluator.
pub fn finish_split(before:&Timeline,after:&mut Timeline,mint:&mut IdMint,roots:&HashSet<String>,time:f64)->Result<Option<String>,CommandError>{
    if roots.is_empty(){return Ok(None);}
    let old_nodes=nodes(before)?;
    let old_geometries=parent_geometries(before)?;
    let old_transitions=parent_transitions(before)?;
    let mut crossing=BTreeMap::<String,(usize,usize)>::new();
    let mut right_clip=None;
    for c in &after.clips{
        let ids=path(c);
        let Some(root)=ids.iter().rposition(|id|roots.contains(id))else{continue;};
        if c.start<time-1e-6&&c.start+c.duration>time+1e-6{return Err(refused("Compound split would leave a sub-frame child fragment"));}
        let right=c.start>=time-1e-6;
        if right&&right_clip.as_ref().is_none_or(|id:&String|c.id.as_str()<id.as_str()){right_clip=Some(c.id.clone());}
        for id in &ids[..=root]{
            let counts=crossing.entry(id.clone()).or_default();
            if right{counts.1+=1;}else{counts.0+=1;}
        }
    }
    let mut remap=BTreeMap::new();
    for (id,(left,right)) in crossing{
        if left>0&&right>0{
            remap.insert(id,mint.next("g"));
        }
    }
    if roots.iter().any(|id|!remap.contains_key(id)){return Err(refused("Compound split requires content on both sides"));}
    for c in &mut after.clips{
        if c.start<time-1e-6{continue;}
        let ids=path(c);
        if !ids.iter().any(|id|roots.contains(id)){continue;}
        let mapped=ids.into_iter().map(|id|remap.get(&id).cloned().unwrap_or(id)).collect();
        let collapsed=drag_edit::collapsed_group_ids(c).into_iter().map(|id|remap.get(&id).cloned().unwrap_or(id)).collect();
        set_path(Arc::make_mut(c),mapped,collapsed);
    }
    let mut geometries=parent_geometries(after)?;
    for (old,new) in &remap{
        if let Some(original)=old_geometries.get(old).copied(){
            let right_start=time.max(original.start);
            let left_end=time.min(original.start+original.duration);
            if left_end-original.start<crate::model::ranges::MIN_CLIP_DURATION
                ||original.start+original.duration-right_start<crate::model::ranges::MIN_CLIP_DURATION{
                return Err(refused("Compound split creates a sub-minimum parent window"));
            }
            geometries.insert(old.clone(),CompoundGeometry{start:original.start,duration:left_end-original.start});
            geometries.insert(new.clone(),CompoundGeometry{start:right_start,duration:original.start+original.duration-right_start});
        }
    }
    write_parent_geometries(after,&geometries)?;
    let new_nodes=nodes(after)?;
    let mut styles=parent_styles(after)?;
    for (old,new) in &remap{
        let Some(style)=styles.get(old).cloned()else{continue;};
        let original=old_nodes.get(old).ok_or_else(||refused("Missing original compound"))?;
        for id in [old.clone(),new.clone()]{
            let node=new_nodes.get(&id).ok_or_else(||refused("Missing split compound"))?;
            let mut windowed=style.clone();
            if let Some(clock)=style.animation_clock{
                windowed.animation_clock=Some(clock.rewindow(original.origin,node.origin)?);
            }else{
                let mut target=style.motion_target(original.duration)?;
                target.rewindow_keys(original.duration,node.origin-original.origin,node.origin+node.duration-original.origin);
                windowed.update_from_target(target);
            }
            windowed.validate()?;
            styles.insert(id,windowed);
        }
    }
    if styles.len()>512{return Err(refused("Too many compound parent styles"));}
    render_specs_with_styles(after,&styles)?;
    write_styles(after,&styles)?;
    nodes(after)?;
    // A split may move one side of an existing parent boundary into a newly
    // minted right-hand parent. Rebind the transition to the unique remapped
    // surfaces/scope that still meet at the original seam; never leave a
    // stale incoming-surface key behind.
    let mut transitions=BTreeMap::new();
    let candidates=|id:&str|->Vec<String>{
        let mut values=vec![id.to_owned()];
        if let Some(mapped)=remap.get(id){values.push(mapped.clone());}
        values
    };
    for record in old_transitions.values(){
        // If the split lands exactly on an authored parent seam, promote
        // that transition to the boundary between the resulting parent
        // surfaces. When several enclosing parents split together, promote
        // to the highest remapped ancestor so both surfaces share one scope.
        if let Some(scope)=record.scope_id.as_deref(){
            if remap.contains_key(scope)
                &&parent_transition_boundary(before,Some(scope),&record.outgoing_id,&record.incoming_id,&[])
                    .is_ok_and(|boundary|(boundary.seam-time).abs()<=0.5/before.video.rate().max(1.0)){
                let mut surface=scope.to_owned();
                while let Some(parent)=old_nodes.get(&surface).and_then(|node|node.parent_id.as_deref()){
                    if remap.contains_key(parent){surface=parent.to_owned();}else{break;}
                }
                if let Some(incoming_id)=remap.get(&surface).cloned(){
                    let scope_id=old_nodes.get(&surface).and_then(|node|node.parent_id.clone());
                    if !transitions.contains_key(&incoming_id){
                        if let Ok(boundary)=parent_transition_boundary(after,scope_id.as_deref(),&surface,&incoming_id,&[]){
                            if parent_transition_fits(after,&boundary,record.transition.duration)
                                &&parent_surface(after,&surface).ok().zip(parent_surface(after,&incoming_id).ok())
                                    .is_some_and(|(a,b)|record.transition.duration<=a.duration.min(b.duration)+1e-6){
                                transitions.insert(incoming_id.clone(),ParentTransition{scope_id:boundary.scope_id,
                                    outgoing_id:surface,incoming_id,transition:record.transition.clone()});
                                continue;
                            }
                        }
                    }
                }
            }
        }
        let scopes=match record.scope_id.as_deref(){
            Some(id)=>candidates(id).into_iter().map(Some).collect::<Vec<_>>(),
            None=>vec![None],
        };
        let mut rebound=None;
        'candidate: for scope in &scopes{
            for outgoing in candidates(&record.outgoing_id){
                for incoming in candidates(&record.incoming_id){
                    if transitions.contains_key(&incoming){continue;}
                    let Ok(boundary)=parent_transition_boundary(after,scope.as_deref(),&outgoing,&incoming,&[])else{continue;};
                    let Ok(a)=parent_surface(after,&outgoing)else{continue;};
                    let Ok(b)=parent_surface(after,&incoming)else{continue;};
                    if record.transition.duration>a.duration.min(b.duration)+1e-6
                        ||!parent_transition_fits(after,&boundary,record.transition.duration){continue;}
                    rebound=Some((boundary.scope_id,outgoing,incoming));
                    break 'candidate;
                }
            }
        }
        if let Some((scope_id,outgoing_id,incoming_id))=rebound{
            transitions.insert(incoming_id.clone(),ParentTransition{scope_id,outgoing_id,incoming_id,
                transition:record.transition.clone()});
        }
    }
    write_parent_transitions(after,&transitions)?;
    Ok(right_clip)
}
fn protected(c:&Clip)->bool{
    ["canvasOwner","canvasOriginal","gpuCaptionSource","captionWords","concatTypographyLink"].iter().any(|k|c.extra.contains_key(*k))||c.detached_from.is_some()
}
struct Scope{members:HashSet<String>,suffix:Vec<String>,collapsed:Vec<String>,start:f64,end:f64}
fn detach(project:&mut Project,group:&str,locked:&[String],linked_insert:bool)->Result<Scope,CommandError>{
    detach_for_edit(project,group,locked,linked_insert,false)
}
fn detach_for_edit(project:&mut Project,group:&str,locked:&[String],linked_insert:bool,hierarchy_only:bool)->Result<Scope,CommandError>{
    let nodes=nodes(project.active())?;
    let node=nodes.get(group).ok_or_else(||refused("Compound no longer exists"))?;
    if node.member_ids.is_empty()||node.member_ids.len()>512{return Err(refused("Compound must contain 1–512 clips"));}
    let members:HashSet<_>=node.member_ids.iter().cloned().collect();
    let first=project.active().clip(&node.member_ids[0]).ok_or(CommandError::MediaGone)?;
    let first_path=path(first);let at=first_path.iter().position(|g|g==group).ok_or(CommandError::MediaGone)?;
    let suffix=first_path[at..].to_vec();
    let collapsed=drag_edit::collapsed_group_ids(first).into_iter().filter(|g|suffix.contains(g)).collect::<Vec<_>>();
    for c in project.active().clips.iter().filter(|c|members.contains(&c.id)){
        let safe_link=linked_insert&&c.kind==crate::model::ClipKind::Audio&&c.detached_from.as_ref().is_some_and(|id|members.contains(id))
            &&["canvasOwner","canvasOriginal","gpuCaptionSource","captionWords","concatTypographyLink"].iter().all(|k|!c.extra.contains_key(*k));
        if (protected(c)&&!safe_link&&!hierarchy_only)||locked.contains(&c.track_id)||!project.active().track(&c.track_id).is_some_and(|t|t.visible&&t.extra.get("locked").and_then(serde_json::Value::as_bool)!=Some(true)){
            return Err(refused("Compound contains locked, hidden or linked clips"));
        }
        let p=path(c);let at=p.iter().position(|g|g==group).ok_or(CommandError::MediaGone)?;
        if p[at..]!=suffix[..]{return Err(refused("Inconsistent compound ancestry"));}
        let state=drag_edit::collapsed_group_ids(c).into_iter().filter(|g|suffix.contains(g)).collect::<Vec<_>>();
        if state!=collapsed{return Err(refused("Inconsistent compound collapse state"));}
    }
    if !hierarchy_only&&project.active().clips.iter().any(|c|!members.contains(&c.id)&&(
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
    let mut seen=HashSet::new();
    !request.moves.is_empty()&&request.moves.iter().all(|m|scope.members.contains(&m.clip_id)&&seen.insert(&m.clip_id))
}
fn scoped_targets(scope:&Scope,command:&Command)->bool{
    match command{
        Command::Batch{commands}=>commands.iter().all(|c|scoped_targets(scope,c)),
        Command::DragClips{request}=>drag_in_scope(scope,request),
        Command::MoveClips{moves}=>{
            let mut seen=HashSet::new();
            !moves.is_empty()&&moves.iter().all(|m|scope.members.contains(&m.clip_id)&&seen.insert(&m.clip_id))
        },
        Command::TrimClip{clip_id,..}|Command::ReplaceMediaInSlot{clip_id,..}|Command::ReplaceMediaFromFile{clip_id,..}|Command::ReplaceClipMedia{clip_id,..}|
        Command::UpdateClip{clip_id,..}|Command::SetClipTransform{clip_id,..}|Command::SetClipKey{clip_id,..}|Command::ClearClipKey{clip_id,..}|
        Command::ClearClipKeys{clip_id,..}|Command::SetEffectKey{clip_id,..}|Command::ClearEffectKey{clip_id,..}|Command::ClearEffectKeys{clip_id,..}|
        Command::ApplyGeneratedMotion{clip_id,..}|Command::ClearGeneratedMotion{clip_id,..}|Command::SetClipSpeed{clip_id,..}|Command::SetClipSpeedCurve{clip_id,..}|Command::FrameClip{clip_id,..}=>scope.members.contains(clip_id),
        Command::SplitClips{clip_ids,..}|Command::RemoveClips{clip_ids,..}|Command::SetClipGroup{clip_ids,..}|Command::SetClipGroupCollapsed{clip_ids,..}=>{
            let mut seen=HashSet::new();
            !clip_ids.is_empty()&&clip_ids.iter().all(|id|scope.members.contains(id)&&seen.insert(id))
        },
        _=>true,
    }
}
fn structural_group_edit(command:&Command)->bool{
    match command{
        Command::SetClipGroup{..}|Command::SetClipGroupCollapsed{..}=>true,
        Command::Batch{commands}=>commands.iter().any(structural_group_edit),
        _=>false,
    }
}
fn allowed(command:&Command)->bool{
    match command{
        Command::Batch{commands}=>!commands.is_empty()&&commands.len()<=512&&commands.iter().all(allowed)
            && !commands.iter().any(structural_group_edit),
        Command::SetClipGroup{..}|Command::SetClipGroupCollapsed{..}|Command::SetParentTransition{..}=>true,
        Command::DragClips{request}=>!request.magnetic,
        Command::InsertMedia{..}|Command::ReplaceMediaInSlot{linked_audio:false,..}|Command::ReplaceMediaFromFile{linked_audio:false,..}|Command::ReplaceClipMedia{..}|Command::CopyClips{..}|Command::MoveClips{..}|Command::TrimClip{..}|Command::SplitClips{..}|Command::RemoveClips{..}|
        Command::UpdateClip{..}|Command::SetClipTransform{..}|Command::SetClipKey{..}|Command::ClearClipKey{..}|
        Command::ClearClipKeys{..}|Command::SetEffectKey{..}|Command::ClearEffectKey{..}|Command::ClearEffectKeys{..}|
        Command::ApplyGeneratedMotion{..}|Command::ClearGeneratedMotion{..}|Command::SetClipSpeed{..}|Command::SetClipSpeedCurve{..}|Command::FrameClip{..}=>true,
        _=>false
    }
}
// Execute lane-wide operations against only the selected compound's children.
fn requires_isolation(command:&Command)->bool{
    match command{
        Command::Batch{commands}=>commands.iter().any(requires_isolation),
        Command::InsertMedia{..}|Command::ReplaceMediaInSlot{..}|Command::ReplaceMediaFromFile{..}|Command::CopyClips{..}|Command::TrimClip{ripple:true,..}|Command::RemoveClips{ripple:true,..}=>true,
        Command::DragClips{request}=>request.mode==drag_edit::DragMode::Ripple,
        _=>false,
    }
}
// Linked insertion is a single explicitly opted-in native ripple operation.
// It does not create a new detached soundtrack or shift unrelated narration.
fn linked_insert(command:&Command)->bool{
    match command{
        Command::InsertMedia{linked_audio:true,..}=>true,
        Command::Batch{commands} if commands.len()==1=>linked_insert(&commands[0]),
        _=>false,
    }
}
fn contains_linked_insert(command:&Command)->bool{
    match command{
        Command::InsertMedia{linked_audio:true,..}=>true,
        Command::Batch{commands}=>commands.iter().any(contains_linked_insert),
        _=>false,
    }
}
fn validate_audio_links(t:&crate::model::Timeline,scope:Option<&Scope>)->Result<(),CommandError>{
    for sound in &t.clips{
        if scope.is_some_and(|s|!s.members.contains(&sound.id)){continue;}
        if let Some(id)=&sound.detached_from{
            let video=t.clip(id).ok_or_else(||refused("Linked video source missing"))?;
            if sound.kind!=crate::model::ClipKind::Audio||video.kind!=crate::model::ClipKind::Video
                ||scope.is_some_and(|s|!s.members.contains(id))
                ||path(sound)!=path(video)||sound.track_id==video.track_id
                ||(sound.start-video.start).abs()>1e-6||(sound.duration-video.duration).abs()>1e-6
                ||(sound.source_start-video.source_start).abs()>1e-6||(sound.speed-video.speed).abs()>1e-6
                ||sound.speed_curve.is_some()||video.speed_curve.is_some(){
                return Err(refused("Linked insert requires aligned audio/video children in the same compound"));
            }
        }
    }
    Ok(())
}
fn validate_insert(project:&Project,scope:&Scope,locked:&[String],command:&Command)->Result<(),CommandError>{
    match command{
        Command::Batch{commands}=>{for c in commands{validate_insert(project,scope,locked,c)?;}},
        Command::ReplaceMediaInSlot{clip_id,tracks,..}|Command::ReplaceMediaFromFile{clip_id,tracks,..}=>{
            let clip=project.active().clip(clip_id).ok_or(CommandError::MediaGone)?;
            for id in tracks.iter().chain(std::iter::once(&clip.track_id)){
                if locked.contains(id)||!project.active().track(id).is_some_and(|t|t.visible&&t.extra.get("locked").and_then(serde_json::Value::as_bool)!=Some(true)){return Err(refused("Replacement lane is hidden or locked"));}
            }
        },
        Command::InsertMedia{media_id,track_id,tracks,time,linked_audio,overwrite,..}=>{
            let media=project.media_by_id(media_id).ok_or(CommandError::MediaGone)?;
            if !time.is_finite()||*time<scope.start-1e-6||*time>=scope.end{return Err(refused("Insert position is outside the compound span"));}
            for id in tracks.iter().chain(std::iter::once(track_id)){
                if locked.contains(id)||!project.active().track(id).is_some_and(|t|t.visible&&t.extra.get("locked").and_then(serde_json::Value::as_bool)!=Some(true)){return Err(refused("Insert lane is hidden or locked"));}
            }
            if media.kind!=crate::model::MediaKind::Audio&&project.active().clips.iter().any(|c|c.track_id==*track_id&&c.kind==crate::model::ClipKind::Audio){return Err(refused("Cannot insert visual media onto a narration lane"));}
            if *linked_audio{
                if *overwrite||media.kind==crate::model::MediaKind::Audio{return Err(refused("Linked compound insertion requires visual media and ripple mode"));}
                validate_audio_links(project.active(),Some(scope))?;
                let fps=project.active().video.rate();
                let cut=(*time*fps).round()/fps;
                for c in project.active().clips.iter().filter(|c|scope.members.contains(&c.id)&&c.start+c.duration>cut&&tracks.contains(&c.track_id)){
                    if c.kind==crate::model::ClipKind::Audio&&c.detached_from.is_none(){
                        return Err(refused("Linked insert cannot shift independent narration"));
                    }
                }
            }
        },
        _=>{}
    }
    Ok(())
}
fn isolate(project:&mut Project,scope:&Scope){
    project.active_mut().clips.retain(|c|scope.members.contains(&c.id));
}
fn rejoin(before:&Project,after:&mut Project,scope:&Scope)->Result<(),CommandError>{
    // Keep original clip ordering and preserve every outside Arc unchanged.
    let edited=std::mem::take(&mut after.active_mut().clips);
    let mut by_id=BTreeMap::new();
    for c in &edited{
        if by_id.insert(c.id.clone(),c.clone()).is_some()||(!scope.members.contains(&c.id)&&before.active().clip(&c.id).is_some()){return Err(refused("Compound edit generated a conflicting clip ID"));}
    }
    let mut merged=Vec::with_capacity(before.active().clips.len()+edited.len());
    for c in &before.active().clips{
        if !scope.members.contains(&c.id){merged.push(c.clone());}
        else if let Some(updated)=by_id.remove(&c.id){merged.push(updated);}
    }
    for c in edited{if by_id.remove(&c.id).is_some(){merged.push(c);}}
    after.active_mut().clips=merged;
    Ok(())
}
// Isolation and detachment temporarily hide groups from native pruning.
 // Recover only missing records that belong to ancestors or outside groups;
 // never resurrect a deleted child style or overwrite a changed record.
fn restore_detached_styles(before:&Project,after:&mut Project,scope:&Scope)->Result<(),CommandError>{
    let old=parent_styles(before.active())?;
    let hierarchy=nodes(before.active())?;
    let mut current=parent_styles(after.active())?;
    for (id,style) in old{
        if scope.suffix.contains(&id)||hierarchy.get(&id).is_some_and(|n|n.member_ids.iter().any(|child|!scope.members.contains(child))){
            match current.get(&id){
                Some(existing) if existing!=&style=>return Err(refused("Scoped edit changed a protected parent style")),
                Some(_)=>{},
                None=>{current.insert(id,style);}
            }
        }
    }
    write_styles(after.active_mut(),&current)
}
fn restore(before:&Project,after:&mut Project,scope:&Scope,locked:&[String],nested_split:bool)->Result<(),CommandError>{
    if !after.media.starts_with(&before.media)||before.fonts!=after.fonts||before.active_timeline_id!=after.active_timeline_id||before.extra!=after.extra
        ||before.timelines.len()!=after.timelines.len()||before.active().tracks!=after.active().tracks
        ||before.active().extra.iter().filter(|(k,_)|k.as_str()!=PARENT_STYLES_KEY).ne(after.active().extra.iter().filter(|(k,_)|k.as_str()!=PARENT_STYLES_KEY))
        ||before.active().video!=after.active().video
        ||before.active().background!=after.active().background{return Err(refused("Compound edit changed outside timeline state"));}
    for t in &before.timelines{if t.id!=before.active_timeline_id&&after.timelines.iter().find(|v|v.id==t.id)!=Some(t){return Err(refused("Compound edit changed another timeline"));}}
    for c in &before.active().clips{
        if !scope.members.contains(&c.id)&&after.active().clip(&c.id)!=Some(c.as_ref()){return Err(refused("Compound edit would change a clip outside the scope"));}
    }
    for media in after.media.iter().skip(before.media.len()){
        if !after.active().clips.iter().any(|c|c.media_id==media.id&&(scope.members.contains(&c.id)||before.active().clip(&c.id).is_none())){
            return Err(refused("Compound edit added unused media"));
        }
    }
    let mut touched=HashSet::new();let mut remaining=0;
    let mut all_ids=HashSet::new();
    if after.active().clips.iter().any(|c|!all_ids.insert(c.id.clone())){
        return Err(refused("Scoped edit produced duplicate clip identities"));
    }
    for c in &mut after.active_mut().clips{
        if !scope.members.contains(&c.id)&&before.active().clip(&c.id).is_some(){continue;}
        let unchanged=before.active().clip(&c.id).is_some_and(|old|{
            let mut restored=c.as_ref().clone();
            let mut ids=path(&restored);ids.extend(scope.suffix.iter().cloned());
            let mut collapsed=drag_edit::collapsed_group_ids(&restored);collapsed.extend(scope.collapsed.iter().cloned());
            set_path(&mut restored,ids,collapsed);
            old==&restored
        });
        let outside_parent_window=c.start<scope.start-1e-6||c.start+c.duration>scope.end+1e-6;
        if !c.start.is_finite()||!c.duration.is_finite()||c.duration<crate::model::ranges::MIN_CLIP_DURATION
            ||!(c.start+c.duration).is_finite()||c.start+c.duration>crate::model::ranges::MAX_TIME
            ||(outside_parent_window&&!unchanged)||locked.contains(&c.track_id){
            return Err(refused("Changed child exceeds the compound window or a locked lane"));
        }
        let c=Arc::make_mut(c);
        let mut ids=path(c);let mut collapsed=drag_edit::collapsed_group_ids(c);
        ids.extend(scope.suffix.iter().cloned());collapsed.extend(scope.collapsed.iter().cloned());set_path(c,ids,collapsed);
        touched.insert(c.id.clone());remaining+=1;
    }
    if remaining==0{return Err(refused("Keep at least one clip in a compound; delete the parent to remove it"));}
    if remaining>512{return Err(refused("Compound exceeds 512 clips"));}
    // Geometry is checked by the native edit; enforce no new collisions with
    // external clips even when a legacy operation would silently overlap.
    for c in after.active().clips.iter().filter(|c|touched.contains(&c.id)){
        if !after.active().track(&c.track_id).is_some_and(|t|t.visible
            &&t.extra.get("locked").and_then(serde_json::Value::as_bool)!=Some(true)){
            return Err(refused("Child moved to a hidden or locked lane"));
        }
        if after.active().clips.iter().any(|o|!touched.contains(&o.id)&&o.track_id==c.track_id&&o.start<c.start+c.duration-1e-6&&o.start+o.duration>c.start+1e-6){
            let old=before.active().clip(&c.id);
            if !old.is_some_and(|old|old.start==c.start&&old.duration==c.duration&&old.track_id==c.track_id){return Err(refused("Child edit overlaps a clip outside the compound"));}
        }
    }
    let hierarchy=nodes(after.active())?;
    let old_styles=parent_styles(before.active())?;
    let new_styles=parent_styles(after.active())?;
    let old_nodes=nodes(before.active())?;
    // Until parents own independent time windows, changing a styled ancestor's
    // derived bounds would silently retime its authored animation.
    for id in &scope.suffix {
        if old_styles.get(id).is_some_and(|style|!style.keys.is_empty()||style.motion.is_some()
            ||style.effects.iter().any(|effect|!effect.keys.is_empty())) {
            let old=old_nodes.get(id).ok_or_else(||refused("Missing original compound"))?;
            let new=hierarchy.get(id).ok_or_else(||refused("Missing restored compound"))?;
            if (old.origin-new.origin).abs()>1e-6||(old.duration-new.duration).abs()>1e-6 {
                return Err(refused("Child edit would change an animated parent's time window"));
            }
        }
    }
    if old_styles.iter().any(|(id,style)| {
        let deleted_inside = !hierarchy.contains_key(id)
            && old_nodes.get(id).is_some_and(|node|node.member_ids.iter().all(|child|scope.members.contains(child)));
        let split_inside=nested_split && !scope.suffix.contains(id)
            && old_nodes.get(id).is_some_and(|node|node.member_ids.iter().all(|child|scope.members.contains(child)))
            && hierarchy.get(id).is_some_and(|node|node.member_ids.iter().all(|child|touched.contains(child)));
        !deleted_inside && !split_inside && new_styles.get(id)!=Some(style)
    }){
        return Err(refused("Scoped child edit changed an existing parent appearance"));
    }
    // A complete duplicate or clipboard paste may mint a fresh parent style.
    // Only newly minted all-new child groups may extend the table; outside
    // and ancestor appearance remain untouched.
    for (id,_) in new_styles.iter().filter(|(id,_)|!old_styles.contains_key(*id)){
        let existing_child=old_nodes.get(id).is_some_and(|node|nested_split
            && !scope.suffix.contains(id)
            && node.member_ids.iter().all(|child|scope.members.contains(child))
            && new_styles.get(id)==Some(&CompoundStyle::default()));
        if (old_nodes.contains_key(id)&&!existing_child)
            ||!hierarchy.get(id).is_some_and(|node|node.member_ids.iter().all(|child|touched.contains(child)
                &&(nested_split||before.active().clip(child).is_none()))){
            return Err(refused("Scoped edit created an invalid compound parent appearance"));
        }
    }
    // Only prune after restoring the outer hierarchy, never while detached.
    prune_orphan_styles(after.active_mut());
    // A drag preview and a committed scoped edit must agree after the
    // detached ancestors are restored, including active render depth.
    render_specs(after.active())?;
    Ok(())
}
pub fn apply(project:&mut Project,mint:&mut IdMint,group:&str,locked:&[String],command:Command)->Result<Outcome,CommandError>{
    // Parent transitions edit the owning parent timeline, never a detached
    // child snapshot. Only boundaries inside the currently open hierarchy
    // are addressable from this scoped editor.
    if let Command::SetParentTransition{scope_id,outgoing_id,incoming_id,transition,locked_tracks}=&command{
        let hierarchy=nodes(project.active())?;
        let mut current=scope_id.as_deref();
        let mut inside=false;
        while let Some(candidate)=current{
            if candidate==group{inside=true;break;}
            current=hierarchy.get(candidate).and_then(|node|node.parent_id.as_deref());
        }
        if !inside{return Err(refused("Parent transition is outside the open compound"));}
        let mut all=locked_tracks.clone();all.extend_from_slice(locked);
        return set_parent_transition(project,scope_id.clone(),outgoing_id.clone(),
            incoming_id.clone(),transition.clone(),&all);
    }
    if let Command::Batch{commands}=&command{
        let contains_parent=commands.iter().any(|item|matches!(item,Command::SetParentTransition{..}));
        if contains_parent&&!commands.iter().all(|item|matches!(item,Command::SetParentTransition{..})){
            return Err(refused("Parent transitions must be isolated from child-edit batches"));
        }
        if !commands.is_empty()&&contains_parent{
            let mut staged=project.clone();let mut changed=false;
            for item in commands{
                let Command::SetParentTransition{scope_id,outgoing_id,incoming_id,transition,locked_tracks}=item else{unreachable!()};
                let hierarchy=nodes(staged.active())?;
                let mut current=scope_id.as_deref();let mut inside=false;
                while let Some(candidate)=current{
                    if candidate==group{inside=true;break;}
                    current=hierarchy.get(candidate).and_then(|node|node.parent_id.as_deref());
                }
                if !inside{return Err(refused("Parent transition is outside the open compound"));}
                let mut all=locked_tracks.clone();all.extend_from_slice(locked);
                changed|=set_parent_transition(&mut staged,scope_id.clone(),outgoing_id.clone(),
                    incoming_id.clone(),transition.clone(),&all)?.applied;
            }
            if changed{*project=staged;}
            return Ok(Outcome{created_id:None,applied:changed});
        }
    }
    // Independent extraction is deliberately not a normal isolated child
    // transaction: the audio belongs on the main timeline and may need a new
    // lane. Stage only this exact native operation, and preserve the hierarchy.
    if matches!(&command,Command::ExtractAudio{..}) {
        let mut staged=project.clone();let mut next=mint.clone();
        let outcome=commands::audio::apply_with_scope(&mut staged,&mut next,command,locked,Some(group))?;
        nodes(staged.active())?;render_specs(staged.active())?;
        if outcome.applied{*project=staged;*mint=next;}
        return Ok(outcome);
    }
    if !allowed(&command){return Err(refused("This edit is not available inside a compound; exit the compound first"));}
    let linked=linked_insert(&command);
    if contains_linked_insert(&command)&&!linked{return Err(refused("Linked insert must be a separate scoped operation"));}
    // Group/ungroup changes hierarchy only, so protected media links can
    // survive even when the linked source is outside the current scope.
    // Collapse and timing edits keep their existing stricter admission.
    let hierarchy_only=matches!(&command,Command::SetClipGroup{..});
    let mut staged=project.clone();let scope=detach_for_edit(&mut staged,group,locked,linked,hierarchy_only)?;
    if !scoped_targets(&scope,&command){return Err(refused("Edit source is outside the compound"));}
    validate_insert(project,&scope,locked,&command)?;
    let isolated=requires_isolation(&command);
    if isolated{isolate(&mut staged,&scope);}
    let original_children=staged.clone();
    fn can_partition(command:&Command)->bool{
        match command{
            Command::SplitClips{..}|Command::DragClips{request:DragRequest{mode:drag_edit::DragMode::Ripple,..}}=>true,
            Command::Batch{commands}=>commands.iter().any(can_partition),
            _=>false,
        }
    }
    let nested_split=can_partition(&command);
    let grouping=structural_group_edit(&command);
    let mut next=mint.clone();let outcome=commands::apply(&mut staged,&mut next,command)?;
    restore_detached_styles(project,&mut staged,&scope)?;
    if linked{validate_audio_links(staged.active(),None)?;}
    if isolated{
        let touched:HashSet<String>=original_children.active().clips.iter().chain(staged.active().clips.iter()).map(|c|c.track_id.clone()).collect();
        drag_edit::validate_exact_geometry(&original_children,&staged,&touched)?;
        rejoin(project,&mut staged,&scope)?;
    }
    restore(project,&mut staged,&scope,locked,nested_split||grouping)?;
    if hierarchy_only{
        if staged.active().clips.len()!=project.active().clips.len(){
            return Err(refused("Hierarchy edit changed clip identities"));
        }
        for old in &project.active().clips{
            let new=staged.active().clip(&old.id).ok_or_else(||refused("Hierarchy edit removed a clip"))?;
            let mut normalized=new.clone();
            set_path(&mut normalized,path(old),drag_edit::collapsed_group_ids(old));
            if &normalized!=old.as_ref(){
                return Err(refused("Hierarchy edit changed protected clip content or timing"));
            }
        }
    }
    if outcome.applied{*project=staged;*mint=next;}
    Ok(outcome)
}
pub fn plan_drag(project:&Project,group:&str,request:&DragRequest)->Result<DragPreview,CommandError>{
    if request.magnetic{return Err(refused("Global magnetic editing is not available inside a compound"));}
    let mut staged=project.clone();let scope=detach(&mut staged,group,&request.locked_tracks,false)?;
    if !drag_in_scope(&scope,request){return Err(refused("Drag source is outside the compound"));}
    let mut mint=IdMint::default();mint.adopt_project(project);
    let isolated=request.mode==drag_edit::DragMode::Ripple;
    if isolated{isolate(&mut staged,&scope);}
    let mut preview=drag_edit::plan_with_mint(&staged,request,&mut mint)?;
    if isolated{
        let touched:HashSet<String>=staged.active().clips.iter().chain(preview.project.active().clips.iter()).map(|c|c.track_id.clone()).collect();
        drag_edit::validate_exact_geometry(&staged,&preview.project,&touched)?;
        rejoin(project,&mut preview.project,&scope)?;
    }
    restore_detached_styles(project,&mut preview.project,&scope)?;
    restore(project,&mut preview.project,&scope,&request.locked_tracks,isolated)?;
    Ok(preview)
}

#[cfg(test)]
mod singleton_tests {
    use super::*;
    use crate::model::ClipKind;

    #[test]
    fn parent_style_rejects_hidden_track_even_without_caller_lock_list() {
        let mut p = Project::new();
        let mut clip = Clip::blank("a", "T1", ClipKind::Image, "still", 0.0, 2.0);
        set_path(&mut clip, vec!["g1".into()], vec!["g1".into()]);
        p.active_mut().clips.push(Arc::new(clip));
        p.active_mut().tracks.iter_mut().find(|t| t.id == "T1").unwrap().visible = false;
        let before = p.clone();
        assert!(set_parent_style(&mut p, "g1", Some(CompoundStyle::default()), &[]).is_err());
        assert_eq!(p, before);
    }

    #[test]
    fn scoped_edit_cannot_shorten_animated_parent_window() {
        let mut p=Project::new();let mut mint=IdMint::default();
        for (id,start) in [("a",0.0),("b",2.0)] {
            let mut c=Clip::blank(id,"T1",ClipKind::Image,"still",start,2.0);
            set_path(&mut c,vec!["outer".into()],vec!["outer".into()]);
            p.active_mut().clips.push(Arc::new(c));
        }
        mint.adopt_project(&p);
        // Test the scope guard directly using a staged geometry change.
        let mut staged=p.clone();
        let scope=detach(&mut staged,"outer",&[],false).unwrap();
        staged.active_mut().clips.retain(|c|c.id!="b");
        let mut styles=parent_styles(p.active()).unwrap();
        styles.insert("outer".into(),CompoundStyle{keys:vec![crate::model::ClipKey{
            property:crate::model::KeyProperty::Opacity,at:0.0,value:0.5,ease:Default::default()
        }],..Default::default()});
        write_styles(p.active_mut(),&styles).unwrap();
        write_styles(staged.active_mut(),&styles).unwrap();
        let error=restore(&p,&mut staged,&scope,&[],false).unwrap_err();
        assert!(matches!(error,CommandError::UnsafeEdit{reason} if reason.contains("time window")));
    }

    #[test]
    fn scoped_nested_split_preserves_outer_style() {
        let mut p=Project::new();let mut mint=IdMint::default();
        for (id,start) in [("a",0.0),("b",2.0)] {
            let mut c=Clip::blank(id,"T1",ClipKind::Image,"still",start,2.0);
            set_path(&mut c,vec!["inner".into(),"outer".into()],vec!["inner".into(),"outer".into()]);
            p.active_mut().clips.push(Arc::new(c));
        }
        mint.adopt_project(&p);
        let style=CompoundStyle{opacity:0.5,..Default::default()};
        set_parent_style(&mut p,"inner",Some(style.clone()),&[]).unwrap();
        set_parent_style(&mut p,"outer",Some(style.clone()),&[]).unwrap();
        apply(&mut p,&mut mint,"outer",&[],Command::SplitClips{clip_ids:vec!["a".into(),"b".into()],time:2.0}).unwrap();
        let styles=parent_styles(p.active()).unwrap();
        assert_eq!(styles.len(),3);
        assert_eq!(styles["outer"],style);
    }

    #[test]
    fn scoped_split_rejects_duplicate_and_external_targets() {
        let scope=Scope{members:HashSet::from(["a".to_owned()]),suffix:vec![],collapsed:vec![],start:0.0,end:2.0};
        for ids in [vec!["a".into(),"a".into()],vec!["a".into(),"b".into()]]{
            assert!(!scoped_targets(&scope,&Command::SplitClips{clip_ids:ids,time:1.0}));
        }
        assert!(scoped_targets(&scope,&Command::SplitClips{clip_ids:vec!["a".into()],time:1.0}));
    }

    #[test]
    fn detached_style_recovery_preserves_ancestor_and_outside_records() {
        let mut p=Project::new();
        for (id,group,start) in [("a","outer",0.0),("b","outside",3.0)]{
            let mut c=Clip::blank(id,"T1",ClipKind::Image,"still",start,2.0);
            set_path(&mut c,vec![group.into()],vec![group.into()]);
            p.active_mut().clips.push(Arc::new(c));
            set_parent_style(&mut p,group,Some(CompoundStyle{opacity:0.5,..Default::default()}),&[]).unwrap();
        }
        let mut staged=p.clone();
        let scope=detach(&mut staged,"outer",&[],false).unwrap();
        isolate(&mut staged,&scope);
        prune_orphan_styles(staged.active_mut());
        assert!(parent_styles(staged.active()).unwrap().is_empty());
        restore_detached_styles(&p,&mut staged,&scope).unwrap();
        assert_eq!(parent_styles(staged.active()).unwrap(),parent_styles(p.active()).unwrap());
    }

    #[test]
    fn parent_transition_endpoints_activate_neutral_render_surfaces(){
        use crate::model::Transition;
        let mut p=Project::new();
        let mut left=Clip::blank("left-child","T1",ClipKind::Image,"still",0.0,2.0);
        let mut right=Clip::blank("right-child","T1",ClipKind::Image,"still",2.0,2.0);
        set_path(&mut left,vec!["left".into()],vec!["left".into()]);
        set_path(&mut right,vec!["right".into()],vec!["right".into()]);
        p.active_mut().clips.extend([Arc::new(left),Arc::new(right)]);
        set_parent_transition(&mut p,None,"left".into(),"right".into(),Some(Transition{
            id:"cross-fade".into(),duration:0.4,intensity:None,params:Default::default(), timing: Default::default(),
        }),&[]).unwrap();
        let specs=render_specs(p.active()).unwrap();
        assert!(specs.contains_key("left"));
        assert!(specs.contains_key("right"));
        assert_eq!(specs["left"].style,CompoundStyle::default());
        assert_eq!(specs["right"].style,CompoundStyle::default());

        // A stale boundary must not leave synthetic render surfaces behind.
        p.active_mut().clips.retain(|clip|clip.id!="right-child");
        assert!(render_specs(p.active()).unwrap().is_empty());
    }

    #[test]
    fn parent_transition_activates_its_nested_scope_and_endpoint_ancestors(){
        use crate::model::Transition;
        let mut p=Project::new();
        let mut left=Clip::blank("left-child","T1",ClipKind::Image,"still",0.0,2.0);
        let mut right=Clip::blank("right-child","T1",ClipKind::Image,"still",2.0,2.0);
        set_path(&mut left,vec!["left".into(),"outer".into()],vec!["left".into(),"outer".into()]);
        set_path(&mut right,vec!["right".into(),"outer".into()],vec!["right".into(),"outer".into()]);
        p.active_mut().clips.extend([Arc::new(left),Arc::new(right)]);
        set_parent_transition(&mut p,Some("outer".into()),"left".into(),"right".into(),Some(Transition{
            id:"cross-fade".into(),duration:0.4,intensity:None,params:Default::default(), timing: Default::default(),
        }),&[]).unwrap();
        let specs=render_specs(p.active()).unwrap();
        for id in ["outer","left","right"]{assert!(specs.contains_key(id),"{id}");}
    }

    #[test]
    fn audio_only_parent_has_independent_render_clock(){
        let mut p=Project::new();
        let mut sound=Clip::blank("sound","T1",crate::model::ClipKind::Audio,"sound",0.0,4.0);
        set_path(&mut sound,vec!["g".into()],vec!["g".into()]);
        p.active_mut().clips.push(Arc::new(sound));
        set_parent_geometry(&mut p,"g",Some(CompoundGeometry{start:1.0,duration:2.0}),&[]).unwrap();
        let specs=render_specs(p.active()).unwrap();
        let path=render_path(p.active().clip("sound").unwrap(),&specs);
        assert_eq!(path.len(),1);
        assert_eq!((path[0].origin,path[0].duration),(1.0,2.0));
    }

    #[test]
    fn compound_group_ids_cannot_collide_with_clip_or_track_ids(){
        let mut clip_collision=Project::new();
        let mut clip=Clip::blank("g","T1",ClipKind::Image,"still",0.0,2.0);
        set_path(&mut clip,vec!["g".into()],vec!["g".into()]);
        clip_collision.active_mut().clips.push(Arc::new(clip));
        assert!(nodes(clip_collision.active()).is_err());

        let mut track_collision=Project::new();
        let mut clip=Clip::blank("clip","T1",ClipKind::Image,"still",0.0,2.0);
        set_path(&mut clip,vec!["T1".into()],vec!["T1".into()]);
        track_collision.active_mut().clips.push(Arc::new(clip));
        assert!(nodes(track_collision.active()).is_err());
    }

    #[test]
    fn independent_parent_geometry_changes_window_without_moving_children() {
        let mut p=Project::new();
        let mut clip=Clip::blank("a","T1",ClipKind::Image,"still",0.0,8.0);
        set_path(&mut clip,vec!["g".into()],vec!["g".into()]);
        p.active_mut().clips.push(Arc::new(clip));
        let before=p.active().clip("a").unwrap().clone();
        set_parent_geometry(&mut p,"g",Some(CompoundGeometry{start:2.0,duration:3.0}),&[]).unwrap();
        let node=nodes(p.active()).unwrap().remove("g").unwrap();
        assert_eq!((node.origin,node.duration),(2.0,3.0));
        let specs=render_specs(p.active()).unwrap();
        assert_eq!((specs["g"].origin,specs["g"].duration),(2.0,3.0));
        assert_eq!(specs["g"].style,CompoundStyle::default());
        assert!(parent_styles(p.active()).unwrap().is_empty());
        assert_eq!(p.active().clip("a").unwrap().start,before.start);
        assert_eq!(p.active().clip("a").unwrap().duration,before.duration);
        set_parent_geometry(&mut p,"g",None,&[]).unwrap();
        let node=nodes(p.active()).unwrap().remove("g").unwrap();
        assert_eq!((node.origin,node.duration),(0.0,8.0));
        assert!(render_specs(p.active()).unwrap().is_empty());
    }

    #[test]
    fn unchanged_children_outside_trimmed_parent_remain_valid_in_scope() {
        let mut p=Project::new();
        let mut clip=Clip::blank("a","T1",ClipKind::Image,"still",0.0,8.0);
        set_path(&mut clip,vec!["g".into()],vec!["g".into()]);
        p.active_mut().clips.push(Arc::new(clip));
        set_parent_geometry(&mut p,"g",Some(CompoundGeometry{start:2.0,duration:3.0}),&[]).unwrap();
        let mut staged=p.clone();
        let scope=detach(&mut staged,"g",&[],false).unwrap();
        restore(&p,&mut staged,&scope,&[],false).unwrap();
        let node=nodes(staged.active()).unwrap().remove("g").unwrap();
        assert_eq!((node.origin,node.duration),(2.0,3.0));
    }

    #[test]
    fn animation_clock_preserves_authored_progress_across_trim_and_extension() {
        let clock=CompoundAnimationClock{offset:0.0,duration:8.0};
        let trimmed=clock.rewindow(0.0,2.0).unwrap();
        assert_eq!(trimmed.progress_at(0.0),0.25);
        assert_eq!(trimmed.progress_at(2.0),0.5);
        assert_eq!(trimmed.rewindow(2.0,0.0).unwrap(),clock);
        let extended=clock.rewindow(2.0,0.0).unwrap();
        assert_eq!(extended.progress_at(0.0),0.0);
        assert_eq!(extended.progress_at(6.0),0.5);
    }

    #[test]
    fn animation_clock_retime_preserves_phase_and_rejects_invalid_values() {
        let clock=CompoundAnimationClock{offset:-2.0,duration:8.0};
        let faster=clock.retimed(2.0).unwrap();
        assert_eq!(faster.progress_at(1.0),clock.progress_at(2.0));
        assert_eq!(faster.progress_at(100.0),1.0);
        assert!(clock.retimed(0.0).is_err());
        assert!(clock.retimed(f64::NAN).is_err());
        assert!(clock.rewindow(0.0,f64::INFINITY).is_err());
    }

    #[test]
    fn animated_parent_window_changes_preserve_authored_time() {
        let mut p=Project::new();
        let mut clip=Clip::blank("a","T1",ClipKind::Image,"still",0.0,8.0);
        set_path(&mut clip,vec!["g".into()],vec!["g".into()]);
        p.active_mut().clips.push(Arc::new(clip));
        let style=CompoundStyle{keys:vec![crate::model::ClipKey{
            property:crate::model::KeyProperty::Opacity,at:0.0,value:0.5,ease:Default::default()
        }],..Default::default()};
        set_parent_style(&mut p,"g",Some(style.clone()),&[]).unwrap();
        set_parent_geometry(&mut p,"g",Some(CompoundGeometry{start:1.0,duration:4.0}),&[]).unwrap();
        let spec=render_specs(p.active()).unwrap().remove("g").unwrap();
        assert_eq!(spec.progress_at(2.0),0.25);
        assert_eq!(spec.style.keys,style.keys);
        assert_eq!(spec.style.animation_clock,Some(CompoundAnimationClock{offset:-1.0,duration:8.0}));
        set_parent_geometry(&mut p,"g",None,&[]).unwrap();
        let spec=render_specs(p.active()).unwrap().remove("g").unwrap();
        assert_eq!(spec.progress_at(2.0),0.25);
        assert_eq!(spec.style.keys,style.keys);
    }

    #[test]
    fn retiming_scales_an_explicit_parent_window_without_moving_its_origin() {
        let mut p=Project::new();
        let mut clip=Clip::blank("a","T1",ClipKind::Image,"still",0.0,8.0);
        set_path(&mut clip,vec!["g".into()],vec!["g".into()]);
        p.active_mut().clips.push(Arc::new(clip));
        set_parent_geometry(&mut p,"g",Some(CompoundGeometry{start:2.0,duration:4.0}),&[]).unwrap();
        retime_parent(&mut p,"g",2.0,&[]).unwrap();
        let node=nodes(p.active()).unwrap().remove("g").unwrap();
        assert_eq!((node.origin,node.duration),(2.0,2.0));
    }

    #[test]
    fn retime_aligned_canvas_companion_preserves_generated_identity(){
        let mut p=Project::new();
        let mut owner=Clip::blank("owner","T1",ClipKind::Image,"source",0.0,4.0);
        let saved=serde_json::to_value(&owner).unwrap();
        owner.extra.insert("canvasOriginal".into(),saved.clone());
        set_path(&mut owner,vec!["g".into()],vec!["g".into()]);
        let mut companion=Clip::blank("piece","T2",ClipKind::Image,"source",0.0,4.0);
        companion.extra.insert("canvasOwner".into(),serde_json::json!("owner"));
        set_path(&mut companion,vec!["g".into()],vec!["g".into()]);
        crate::canvas_preset::stamp_companion(&mut companion);
        p.active_mut().clips.extend([Arc::new(owner),Arc::new(companion)]);
        retime_parent(&mut p,"g",2.0,&[]).unwrap();
        let owner=p.active().clip("owner").unwrap();
        let companion=p.active().clip("piece").unwrap();
        assert_eq!((owner.duration,companion.duration),(2.0,2.0));
        assert_eq!(owner.extra["canvasOriginal"],saved);
        assert_eq!(companion.extra["canvasOwner"],"owner");
        assert!(crate::canvas_preset::untouched_companion(companion));
    }

    #[test]
    fn compound_split_rejects_canvas_companions_with_different_source_timing(){
        let mut project=Project::new();
        let mut owner=Clip::blank("owner","T1",ClipKind::Image,"source",0.0,4.0);
        let mut companion=Clip::blank("piece","T2",ClipKind::Image,"source",0.0,4.0);
        companion.speed=2.0;
        companion.extra.insert("canvasOwner".into(),serde_json::json!("owner"));
        set_path(&mut owner,vec!["g".into()],vec!["g".into()]);
        set_path(&mut companion,vec!["g".into()],vec!["g".into()]);
        project.active_mut().clips.extend([Arc::new(owner),Arc::new(companion)]);
        assert!(split_roots(project.active(),&["owner".into(),"piece".into()],2.0).is_err());
    }

    #[test]
    fn retime_caption_words_with_complete_source_scope(){
        let mut p=Project::new();
        let mut source=Clip::blank("source","T1",ClipKind::Image,"source",0.0,4.0);
        set_path(&mut source,vec!["g".into()],vec!["g".into()]);
        let mut caption=Clip::blank("caption","T2",ClipKind::Text,"caption",0.0,4.0);
        set_path(&mut caption,vec!["g".into()],vec!["g".into()]);
        let mut text=crate::model::TextStyle::default();
        text.content="hello world".into();
        text.karaoke_words=vec![
            crate::model::CaptionWord{text:"hello".into(),start_ms:0,end_ms:1000},
            crate::model::CaptionWord{text:"world".into(),start_ms:1000,end_ms:3000},
        ];
        caption.extra.insert("captionWords".into(),serde_json::to_value(&text.karaoke_words).unwrap());
        caption.extra.insert("gpuCaptionSource".into(),serde_json::json!("source"));
        caption.text=Some(text);
        p.active_mut().clips.extend([Arc::new(source),Arc::new(caption)]);
        retime_parent(&mut p,"g",2.0,&[]).unwrap();
        let caption=p.active().clip("caption").unwrap();
        let words=&caption.text.as_ref().unwrap().karaoke_words;
        assert_eq!((words[1].start_ms,words[1].end_ms),(500,1500));
        assert_eq!(caption.extra["captionWords"],serde_json::to_value(words).unwrap());
        assert_eq!(caption.extra["gpuCaptionSource"],"source");
    }

    #[test]
    fn retiming_parent_scales_transitions_owned_by_its_internal_timeline(){
        use crate::model::Transition;
        let mut p=Project::new();
        let mut a=Clip::blank("a","T1",ClipKind::Image,"still",0.0,2.0);
        let mut b=Clip::blank("b","T1",ClipKind::Image,"still",2.0,2.0);
        set_path(&mut a,vec!["left".into(),"outer".into()],vec!["left".into(),"outer".into()]);
        set_path(&mut b,vec!["right".into(),"outer".into()],vec!["right".into(),"outer".into()]);
        p.active_mut().clips.extend([Arc::new(a),Arc::new(b)]);
        let transition=Transition{id:"cross-fade".into(),duration:0.5,intensity:None,params:Default::default(), timing: Default::default(),};
        set_parent_transition(&mut p,Some("outer".into()),"left".into(),"right".into(),Some(transition),&[]).unwrap();
        retime_parent(&mut p,"outer",2.0,&[]).unwrap();
        let record=parent_transitions(p.active()).unwrap().remove("right").unwrap();
        assert_eq!(record.transition.duration,0.25);
        let boundary=parent_transition_boundary(p.active(),record.scope_id.as_deref(),
            &record.outgoing_id,&record.incoming_id,&[]).unwrap();
        assert!((boundary.seam-1.0).abs()<1e-6);
    }

    #[test]
    fn retiming_outer_parent_maps_nested_windows_and_preserves_animation_keys() {
        let mut p=Project::new();
        let mut clip=Clip::blank("a","T1",ClipKind::Image,"still",0.0,8.0);
        set_path(&mut clip,vec!["inner".into(),"outer".into()],vec!["inner".into(),"outer".into()]);
        p.active_mut().clips.push(Arc::new(clip));
        set_parent_geometry(&mut p,"inner",Some(CompoundGeometry{start:2.0,duration:4.0}),&[]).unwrap();
        let style=CompoundStyle{keys:vec![crate::model::ClipKey{
            property:crate::model::KeyProperty::Opacity,at:0.5,value:0.5,ease:Default::default()
        }],..Default::default()};
        set_parent_style(&mut p,"inner",Some(style.clone()),&[]).unwrap();
        retime_parent(&mut p,"outer",2.0,&[]).unwrap();
        let hierarchy=nodes(p.active()).unwrap();
        assert_eq!((hierarchy["inner"].origin,hierarchy["inner"].duration),(1.0,2.0));
        assert_eq!((hierarchy["outer"].origin,hierarchy["outer"].duration),(0.0,4.0));
        assert_eq!(parent_styles(p.active()).unwrap()["inner"],style);
    }

    #[test]
    fn copied_parent_geometry_keeps_its_local_offset() {
        let mut before=Project::new();
        let mut source=Clip::blank("a","T1",ClipKind::Image,"still",0.0,8.0);
        set_path(&mut source,vec!["g".into()],vec!["g".into()]);
        before.active_mut().clips.push(Arc::new(source));
        set_parent_geometry(&mut before,"g",Some(CompoundGeometry{start:2.0,duration:3.0}),&[]).unwrap();
        let mut after=Project::new();
        let mut copy=Clip::blank("b","T1",ClipKind::Image,"still",10.0,8.0);
        set_path(&mut copy,vec!["g2".into()],vec!["g2".into()]);
        after.active_mut().clips.push(Arc::new(copy));
        copy_parent_styles(&before.active().clone(),after.active_mut(),
            &std::collections::HashMap::from([("g".into(),"g2".into())]),
            &std::collections::HashMap::from([("a".into(),"b".into())])).unwrap();
        let node=nodes(after.active()).unwrap().remove("g2").unwrap();
        assert_eq!((node.origin,node.duration),(12.0,3.0));
    }

    #[test]
    fn parent_transitions_survive_complete_duplicate_and_clipboard_remapping(){
        use crate::model::Transition;
        let mut before=Project::new();
        let mut a=Clip::blank("a","T1",ClipKind::Image,"still",0.0,2.0);
        let mut b=Clip::blank("b","T1",ClipKind::Image,"still",2.0,2.0);
        set_path(&mut a,vec!["left".into(),"outer".into()],vec!["left".into(),"outer".into()]);
        set_path(&mut b,vec!["right".into(),"outer".into()],vec!["right".into(),"outer".into()]);
        before.active_mut().clips.extend([Arc::new(a.clone()),Arc::new(b.clone())]);
        let transition=Transition{id:"cross-fade".into(),duration:0.5,intensity:None,params:Default::default(), timing: Default::default(),};
        set_parent_transition(&mut before,Some("outer".into()),"left".into(),"right".into(),Some(transition.clone()),&[]).unwrap();

        let groups=std::collections::HashMap::from([
            ("outer".into(),"outer-copy".into()),("left".into(),"left-copy".into()),("right".into(),"right-copy".into())]);
        let clips=std::collections::HashMap::from([("a".into(),"a-copy".into()),("b".into(),"b-copy".into())]);
        let mut duplicate=before.clone();
        let mut ac=a.clone();ac.id="a-copy".into();ac.start=4.0;
        set_path(&mut ac,vec!["left-copy".into(),"outer-copy".into()],vec!["left-copy".into(),"outer-copy".into()]);
        let mut bc=b.clone();bc.id="b-copy".into();bc.start=6.0;
        set_path(&mut bc,vec!["right-copy".into(),"outer-copy".into()],vec!["right-copy".into(),"outer-copy".into()]);
        duplicate.active_mut().clips.extend([Arc::new(ac),Arc::new(bc)]);
        copy_parent_styles(before.active(),duplicate.active_mut(),&groups,&clips).unwrap();
        let copied=parent_transitions(duplicate.active()).unwrap();
        assert_eq!(copied["right-copy"].scope_id.as_deref(),Some("outer-copy"));
        assert_eq!(copied["right-copy"].outgoing_id,"left-copy");
        assert_eq!(copied["right-copy"].transition,transition);

        let mut clipboard=vec![a,b];
        snapshot_clipboard_styles(before.active(),&mut clipboard).unwrap();
        let raw=clipboard[0].extra.get(CLIPBOARD_STYLES_KEY).cloned().unwrap();
        let mut pasted=Project::new();
        pasted.active_mut().clips.extend(duplicate.active().clips.iter()
            .filter(|c|c.id=="a-copy"||c.id=="b-copy").cloned());
        paste_clipboard_styles(pasted.active_mut(),raw,&groups,&clips).unwrap();
        let restored=parent_transitions(pasted.active()).unwrap();
        assert_eq!(restored["right-copy"].outgoing_id,"left-copy");
        assert_eq!(restored["right-copy"].transition,transition);
    }

    #[test]
    fn deleting_a_parent_transition_surface_prunes_the_orphaned_record(){
        use crate::model::Transition;
        let mut p=Project::new();
        p.active_mut().clips.extend([
            Arc::new(Clip::blank("a","T1",ClipKind::Image,"still",0.0,2.0)),
            Arc::new(Clip::blank("b","T1",ClipKind::Image,"still",2.0,2.0)),
        ]);
        let transition=Transition{id:"cross-fade".into(),duration:0.5,intensity:None,params:Default::default(), timing: Default::default(),};
        set_parent_transition(&mut p,None,"a".into(),"b".into(),Some(transition),&[]).unwrap();
        p.active_mut().clips.retain(|clip|clip.id!="b");
        prune_parent_transitions(p.active_mut());
        assert!(parent_transitions(p.active()).unwrap().is_empty());
    }

    #[test]
    fn parent_transition_rebinds_when_its_surfaces_are_grouped_and_ungrouped(){
        use crate::model::Transition;
        let mut p=Project::new();
        p.active_mut().clips.extend([
            Arc::new(Clip::blank("a","T1",ClipKind::Image,"still",0.0,2.0)),
            Arc::new(Clip::blank("b","T1",ClipKind::Image,"still",2.0,2.0)),
        ]);
        let transition=Transition{id:"cross-fade".into(),duration:0.5,intensity:None,params:Default::default(), timing: Default::default(),};
        set_parent_transition(&mut p,None,"a".into(),"b".into(),Some(transition.clone()),&[]).unwrap();
        for id in ["a","b"]{set_path(p.active_mut().clip_mut(id).unwrap(),vec!["g".into()],vec!["g".into()]);}
        prune_parent_transitions(p.active_mut());
        assert_eq!(parent_transitions(p.active()).unwrap()["b"].scope_id.as_deref(),Some("g"));
        for id in ["a","b"]{set_path(p.active_mut().clip_mut(id).unwrap(),vec![],vec![]);}
        prune_parent_transitions(p.active_mut());
        let record=parent_transitions(p.active()).unwrap().remove("b").unwrap();
        assert_eq!(record.scope_id,None);
        assert_eq!(record.transition,transition);
    }

    #[test]
    fn parent_geometry_cannot_clip_an_authored_parent_transition_window(){
        use crate::model::Transition;
        let mut p=Project::new();
        let mut a=Clip::blank("a","T1",ClipKind::Image,"still",0.0,2.0);
        let mut b=Clip::blank("b","T1",ClipKind::Image,"still",2.0,2.0);
        set_path(&mut a,vec!["outer".into()],vec!["outer".into()]);
        set_path(&mut b,vec!["outer".into()],vec!["outer".into()]);
        p.active_mut().clips.extend([Arc::new(a),Arc::new(b)]);
        let transition=Transition{id:"cross-fade".into(),duration:0.5,intensity:None,params:Default::default(), timing: Default::default(),};
        set_parent_transition(&mut p,Some("outer".into()),"a".into(),"b".into(),Some(transition),&[]).unwrap();
        assert!(set_parent_geometry(&mut p,"outer",Some(CompoundGeometry{start:0.0,duration:2.1}),&[]).is_err());
        assert_eq!(nodes(p.active()).unwrap()["outer"].duration,4.0);
    }

    #[test]
    fn parent_geometry_rejects_windows_without_content_or_outside_bounds() {
        let mut p=Project::new();
        let mut clip=Clip::blank("a","T1",ClipKind::Image,"still",0.0,2.0);
        set_path(&mut clip,vec!["g".into()],vec!["g".into()]);
        p.active_mut().clips.push(Arc::new(clip));
        assert!(set_parent_geometry(&mut p,"g",Some(CompoundGeometry{start:3.0,duration:1.0}),&[]).is_err());
        assert!(set_parent_geometry(&mut p,"g",Some(CompoundGeometry{start:0.0,duration:f64::INFINITY}),&[]).is_err());
    }

    #[test]
    fn scoped_group_and_ungroup_preserve_outer_appearance() {
        let mut p=Project::new();let mut mint=IdMint::default();
        for (id,start) in [("a",0.0),("b",2.0)] {
            let mut c=Clip::blank(id,"T1",ClipKind::Image,"still",start,2.0);
            set_path(&mut c,vec!["outer".into()],vec!["outer".into()]);
            p.active_mut().clips.push(Arc::new(c));
        }
        mint.adopt_project(&p);
        let style=CompoundStyle{opacity:0.5,..Default::default()};
        set_parent_style(&mut p,"outer",Some(style.clone()),&[]).unwrap();
        let ids=vec!["a".into(),"b".into()];
        apply(&mut p,&mut mint,"outer",&[],Command::SetClipGroup{clip_ids:ids.clone(),locked_tracks:vec![],grouped:true}).unwrap();
        assert_eq!(nodes(p.active()).unwrap().len(),2);
        apply(&mut p,&mut mint,"outer",&[],Command::SetClipGroup{clip_ids:ids,locked_tracks:vec![],grouped:false}).unwrap();
        assert_eq!(nodes(p.active()).unwrap().len(),1);
        assert_eq!(parent_styles(p.active()).unwrap()["outer"],style);
    }

    #[test]
    fn scoped_grouping_preserves_external_links_and_typography(){
        let mut p=Project::new();let mut mint=IdMint::default();
        let source=Clip::blank("source","T1",ClipKind::Image,"source",0.0,2.0);
        p.active_mut().clips.push(Arc::new(source));
        for (id,start) in [("a",2.0),("b",4.0)]{
            let mut c=Clip::blank(id,"T1",ClipKind::Image,"layer",start,2.0);
            set_path(&mut c,vec!["outer".into()],vec!["outer".into()]);
            c.extra.insert("gpuCaptionSource".into(),serde_json::json!("source"));
            c.extra.insert("concatTypographyLink".into(),serde_json::json!({"id":"master","slot":0,"baseline":{}}));
            p.active_mut().clips.push(Arc::new(c));
        }
        mint.adopt_project(&p);
        let before=p.active().clips.clone();
        for grouped in [true,false]{
            apply(&mut p,&mut mint,"outer",&[],Command::SetClipGroup{clip_ids:vec!["a".into(),"b".into()],locked_tracks:vec![],grouped}).unwrap();
        }
        assert_eq!(p.active().clips,before);
    }

    #[test]
    fn scoped_move_requires_a_nonempty_selection() {
        let scope = Scope { members: HashSet::new(), suffix: vec![], collapsed: vec![], start: 0.0, end: 2.0 };
        assert!(!scoped_targets(&scope, &Command::MoveClips { moves: vec![] }));
    }

    #[test]
    fn compound_split_admits_aligned_caption_source_and_rejects_partial_scope(){
        let mut p=Project::new();
        let mut source=Clip::blank("a","T1",ClipKind::Image,"source",0.0,4.0);
        set_path(&mut source,vec!["g".into()],vec!["g".into()]);
        let mut caption=Clip::blank("b","T2",ClipKind::Text,"caption",0.0,4.0);
        set_path(&mut caption,vec!["g".into()],vec!["g".into()]);
        caption.extra.insert("gpuCaptionSource".into(),serde_json::json!("a"));
        p.active_mut().clips.extend([Arc::new(source),Arc::new(caption)]);
        assert!(split_roots(p.active(),&["a".into(),"b".into()],2.0).is_ok());
        assert!(split_roots(p.active(),&["a".into()],2.0).is_err());
        p.active_mut().clip_mut("b").unwrap().duration=3.0;
        assert!(split_roots(p.active(),&["a".into(),"b".into()],2.0).is_ok());
        p.active_mut().clip_mut("b").unwrap().duration=5.0;
        assert!(split_roots(p.active(),&["a".into(),"b".into()],2.0).is_err());
    }

    #[test]
    fn compound_split_accepts_crossing_speed_curve() {
        let mut p=Project::new();
        let mut clip=Clip::blank("a","T1",ClipKind::Video,"video",0.0,4.0);
        clip.speed_curve=Some(vec![crate::model::SpeedPoint{at:0.0,speed:0.5},crate::model::SpeedPoint{at:1.0,speed:1.5}]);
        set_path(&mut clip,vec!["g1".into()],vec!["g1".into()]);
        p.active_mut().clips.push(Arc::new(clip));
        assert!(split_roots(p.active(),&["a".into()],2.0).is_ok());
    }

    #[test]
    fn splitting_exactly_on_a_parent_transition_promotes_it_to_the_new_parent_seam(){
        use crate::model::Transition;
        let mut p=Project::new();
        let mut a=Clip::blank("a","T1",ClipKind::Image,"still",0.0,2.0);
        let mut b=Clip::blank("b","T1",ClipKind::Image,"still",2.0,2.0);
        set_path(&mut a,vec!["outer".into()],vec!["outer".into()]);
        set_path(&mut b,vec!["outer".into()],vec!["outer".into()]);
        p.active_mut().clips.extend([Arc::new(a),Arc::new(b)]);
        let transition=Transition{id:"cross-fade".into(),duration:0.5,intensity:None,params:Default::default(), timing: Default::default(),};
        set_parent_transition(&mut p,Some("outer".into()),"a".into(),"b".into(),Some(transition.clone()),&[]).unwrap();
        let before=p.active().clone();
        let roots=split_roots(&before,&["a".into(),"b".into()],2.0).unwrap();
        let mut after=before.clone();
        let mut mint=IdMint::default();mint.adopt_project(&p);
        finish_split(&before,&mut after,&mut mint,&roots,2.0).unwrap();
        let records=parent_transitions(&after).unwrap();
        assert_eq!(records.len(),1);
        let record=records.values().next().unwrap();
        assert_eq!(record.scope_id,None);
        assert_eq!(record.outgoing_id,"outer");
        assert_ne!(record.incoming_id,"outer");
        assert_eq!(record.transition,transition);
        assert!(parent_transition_boundary(&after,None,&record.outgoing_id,&record.incoming_id,&[]).is_ok());
    }

    #[test]
    fn splitting_a_parent_rebinds_transition_to_the_right_side_boundary(){
        use crate::model::Transition;
        let mut p=Project::new();
        let mut a=Clip::blank("a","T1",ClipKind::Image,"still",0.0,2.0);
        let mut b=Clip::blank("b","T1",ClipKind::Image,"still",2.0,2.0);
        set_path(&mut a,vec!["left".into(),"outer".into()],vec!["left".into(),"outer".into()]);
        set_path(&mut b,vec!["right".into(),"outer".into()],vec!["right".into(),"outer".into()]);
        p.active_mut().clips.extend([Arc::new(a),Arc::new(b)]);
        let transition=Transition{id:"cross-fade".into(),duration:0.5,intensity:None,params:Default::default(), timing: Default::default(),};
        set_parent_transition(&mut p,Some("outer".into()),"left".into(),"right".into(),Some(transition.clone()),&[]).unwrap();
        let before=p.active().clone();
        let roots=split_roots(&before,&["a".into(),"b".into()],1.0).unwrap();
        let mut after=before.clone();
        after.clip_mut("a").unwrap().duration=1.0;
        let mut right=before.clip("a").unwrap().clone();
        right.id="a-right".into();right.start=1.0;right.duration=1.0;
        after.clips.push(Arc::new(right));
        let mut mint=IdMint::default();mint.adopt_project(&p);
        finish_split(&before,&mut after,&mut mint,&roots,1.0).unwrap();
        let records=parent_transitions(&after).unwrap();
        assert_eq!(records.len(),1);
        let record=records.get("right").unwrap();
        let hierarchy=nodes(&after).unwrap();
        let outer=hierarchy.values().find(|node|node.member_ids.contains(&"a-right".to_owned())&&node.member_ids.contains(&"b".to_owned())).unwrap();
        let left=hierarchy.values().find(|node|node.member_ids.contains(&"a-right".to_owned())&&node.parent_id.as_deref()==Some(outer.id.as_str())).unwrap();
        assert_eq!(record.scope_id.as_deref(),Some(outer.id.as_str()));
        assert_eq!(record.outgoing_id,left.id);
        assert_eq!(record.transition,transition);
        assert!(parent_transition_boundary(&after,record.scope_id.as_deref(),&record.outgoing_id,&record.incoming_id,&[]).is_ok());
    }

    #[test]
    fn split_rejects_invalid_time() {
        let p = Project::new();
        for time in [f64::NAN, f64::INFINITY, -1.0] {
            assert!(split_roots(p.active(), &[], time).is_err());
        }
    }

    #[test]
    fn split_rejects_hidden_or_locked_compound_members() {
        let mut p = Project::new();
        for (id, start) in [("a", 0.0), ("b", 2.0)] {
            let mut clip = Clip::blank(id, "T1", ClipKind::Image, "still", start, 2.0);
            set_path(&mut clip, vec!["g1".into()], vec!["g1".into()]);
            p.active_mut().clips.push(Arc::new(clip));
        }
        let ids = vec!["a".into(), "b".into()];
        assert!(split_roots(p.active(), &ids, 2.0).is_ok());
        p.active_mut().tracks.iter_mut().find(|t| t.id == "T1").unwrap().visible = false;
        assert!(split_roots(p.active(), &ids, 2.0).is_err());
        let track = p.active_mut().tracks.iter_mut().find(|t| t.id == "T1").unwrap();
        track.visible = true;
        track.extra.insert("locked".into(), serde_json::json!(true));
        assert!(split_roots(p.active(), &ids, 2.0).is_err());
    }

    #[test]
    fn split_retains_single_member_parents_and_appearance() {
        let mut p = Project::new();
        let mut mint = IdMint::default();
        for (id, start) in [("a", 0.0), ("b", 2.0)] {
            let mut clip = Clip::blank(id, "T1", ClipKind::Image, "still", start, 2.0);
            set_path(&mut clip, vec!["g1".into()], vec!["g1".into()]);
            p.active_mut().clips.push(Arc::new(clip));
        }
        mint.adopt_project(&p);
        let style = CompoundStyle { opacity: 0.5, ..Default::default() };
        set_parent_style(&mut p, "g1", Some(style.clone()), &[]).unwrap();
        let before = p.active().clone();
        let roots = split_roots(&before, &["a".into(), "b".into()], 2.0).unwrap();
        finish_split(&before, p.active_mut(), &mut mint, &roots, 2.0).unwrap();
        let hierarchy = nodes(p.active()).unwrap();
        assert_eq!(hierarchy.len(), 2);
        assert!(hierarchy.values().all(|n| n.member_ids.len() == 1));
        let styles = parent_styles(p.active()).unwrap();
        assert_eq!(styles.len(), 2);
        for id in hierarchy.keys() {
            assert_eq!(styles[id].opacity, 0.5);
            assert!(drag_edit::compound_anchor(p.active(), id).is_some());
        }
    }
    
    #[test]
    fn retime_preserves_shorter_detached_audio_with_its_video(){
        let mut project=Project::new();
        let mut video=Clip::blank("video","T1",ClipKind::Video,"video-media",0.0,4.0);
        let mut audio=Clip::blank("audio","T2",ClipKind::Audio,"audio-media",0.5,1.5);
        audio.detached_from=Some("video".into());
        set_path(&mut video,vec!["g".into()],vec!["g".into()]);
        set_path(&mut audio,vec!["g".into()],vec!["g".into()]);
        project.active_mut().clips.extend([Arc::new(video),Arc::new(audio)]);
        assert!(retime_parent(&mut project,"g",2.0,&[]).unwrap().applied);
        let video=project.active().clip("video").unwrap();
        let audio=project.active().clip("audio").unwrap();
        assert!((video.duration-2.0).abs()<1e-6);
        assert!((audio.start-0.25).abs()<1e-6);
        assert!((audio.duration-0.75).abs()<1e-6);
        assert!((audio.speed-2.0).abs()<1e-6);
        assert_eq!(audio.detached_from.as_deref(),Some("video"));
    }

    #[test]
    fn split_accepts_shorter_detached_audio_when_both_dependencies_are_selected(){
        let mut project=Project::new();
        let mut video=Clip::blank("video","T1",ClipKind::Video,"video-media",0.0,4.0);
        let mut audio=Clip::blank("audio","T2",ClipKind::Audio,"audio-media",0.5,1.5);
        audio.detached_from=Some("video".into());
        set_path(&mut video,vec!["g".into()],vec!["g".into()]);
        set_path(&mut audio,vec!["g".into()],vec!["g".into()]);
        project.active_mut().clips.extend([Arc::new(video),Arc::new(audio)]);
        let roots=split_roots(project.active(),&["video".into(),"audio".into()],2.0).unwrap();
        assert!(roots.contains("g"));
    }

    #[test]
    fn generic_compound_child_edits_protect_linked_typography(){
        let mut project=Project::new();
        let mut title=Clip::blank("title","T1",ClipKind::Text,"",0.0,2.0);
        title.extra.insert("concatTypographyLink".into(),serde_json::json!({
            "id":"master","slot":0,"baseline":{}
        }));
        let mut background=Clip::blank("background","T1",ClipKind::Image,"still",2.0,2.0);
        set_path(&mut title,vec!["g".into()],vec!["g".into()]);
        set_path(&mut background,vec!["g".into()],vec!["g".into()]);
        project.active_mut().clips.extend([Arc::new(title),Arc::new(background)]);
        let mut mint=IdMint::default();mint.adopt_project(&project);
        let before=project.clone();
        let result=apply(&mut project,&mut mint,"g",&[],Command::SetClipTransform{
            clip_id:"title".into(),scale:Some(1.2),offset_x:None,offset_y:None,
            rotation:None,stretch_x:None,stretch_y:None
        });
        assert!(result.is_err());
        assert_eq!(project,before);
    }

}
