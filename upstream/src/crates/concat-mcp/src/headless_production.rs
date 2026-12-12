// SPDX-License-Identifier: AGPL-3.0-or-later
use concat_api::{Api,ApiError,ErrorCode,Reply};
use concat_api::native_production::{self,NativeEditor,SavedEditor};
use serde_json::{Value,json};
use std::collections::HashSet;
use crate::production;
fn invalid(s:&str)->ApiError{ApiError::invalid(s)}
fn refused(s:&str)->ApiError{ApiError::new(ErrorCode::Refused,s)}
fn checked(name:&str,args:&Value)->Result<(),ApiError>{
    let contract=production::schema(name);
    crate::schema::check(&contract,args,&contract,name).map_err(ApiError::invalid)
}
// Read only the persisted favorite lists. No GUI preference writes; changed
// favorites between dry-run and commit are caught by candidate revision.
fn favorite_preferences(api:&Api)->Value{
    use std::io::Read;
    let path=api.dirs().config.join("settings.json");
    let Ok(file)=std::fs::File::open(path) else{return json!({});};
    let mut bytes=Vec::new();
    if file.take(1024*1024+1).read_to_end(&mut bytes).is_err()||bytes.len()>1024*1024{return json!({});}
    let Ok(value)=serde_json::from_slice::<Value>(&bytes) else{return json!({});};
    json!({"favourites":value["favourites"],"physicsMotionFavourites":value["physicsMotionFavourites"],"canvasPresetFavourites":value["canvasPresetFavourites"],"overlayPresets":value["overlayPresets"],"overlayFavourites":value["overlayFavourites"],"animationPresetSettings":value["animationPresetSettings"],"animationPresetDefaults":value["animationPresetDefaults"]})
}
#[derive(Default)]
pub struct State;
impl State{
    pub fn inspect(&mut self,api:&mut Api,path:&str,action:&str,args:&Value)->Result<Value,ApiError>{
        checked(action,args)?;
        let mut view=api.production_snapshot(path)?;
        view["headless"]=json!(true);
        if action=="preset_catalogue"{
            let family_name=args["family"].as_str().ok_or_else(||invalid("Missing family"))?;
            let family=crate::capabilities::CatalogueFamily::parse(family_name)
                .ok_or_else(||invalid("Unsupported Headless preset family"))?;
            let mut entries=match family {
                crate::capabilities::CatalogueFamily::ProjectStyle => json!(concat_host::templates::styles::catalogue(&api.dirs().config,args["includeSettings"]==true).map_err(ApiError::failed)?),
                crate::capabilities::CatalogueFamily::EditingTemplate => json!(production::smart_templates::catalogue(&api.dirs().config,args["includeSettings"]==true)?),
                crate::capabilities::CatalogueFamily::OverlayAsset => {
                let mut rows=native_production::project_overlay_asset_catalogue(&api.dirs().config,std::path::Path::new(path))?;
                let lib=production::overlay_library::load(&api.dirs().config)?;
                if let Some(items)=rows.as_array_mut(){
                    for row in items{
                        let favorite_id=row["id"].as_str().map(|id|if row["mediaKind"]=="video"{format!("video:{id}")}else{format!("png:{id}")});
                        row["favorite"]=json!(favorite_id.as_ref().is_some_and(|id|lib.favourites.iter().any(|saved|saved==id)));
                    }
                }
                rows
                },
                crate::capabilities::CatalogueFamily::Overlay => native_production::overlay_catalogue(args["includeSettings"]==true),
                crate::capabilities::CatalogueFamily::Sfx => json!(concat_api::sfx::catalogue(&api.dirs().config)?),
                crate::capabilities::CatalogueFamily::Caption => {
                    let settings=args["includeSettings"]==true;
                    let mut rows=concat_api::caption_presets::builtin_caption_catalogue(settings)?;
                    rows.extend(concat_api::caption_presets::list(&api.dirs().config)?.iter().map(|p|p.catalogue(settings)));
                    json!(rows)
                },
                crate::capabilities::CatalogueFamily::Animation |
                crate::capabilities::CatalogueFamily::Canvas |
                crate::capabilities::CatalogueFamily::Transition |
                crate::capabilities::CatalogueFamily::Effect |
                crate::capabilities::CatalogueFamily::Particle |
                crate::capabilities::CatalogueFamily::Adjustment |
                crate::capabilities::CatalogueFamily::Typography |
                crate::capabilities::CatalogueFamily::Font |
                crate::capabilities::CatalogueFamily::TextPosition |
                crate::capabilities::CatalogueFamily::TextMotion |
                crate::capabilities::CatalogueFamily::TextHighlight |
                crate::capabilities::CatalogueFamily::TextHierarchy |
                crate::capabilities::CatalogueFamily::TextDecoration |
                crate::capabilities::CatalogueFamily::TextBackdrop =>
                    native_production::saved_catalogue(family.as_str(),args["includeSettings"]==true)?,
            };
            let mut prefs=favorite_preferences(api);
            if matches!(family,crate::capabilities::CatalogueFamily::Overlay|crate::capabilities::CatalogueFamily::OverlayAsset){
                let lib=production::overlay_library::load(&api.dirs().config)?;
                prefs["overlayFavourites"]=json!(lib.favourites);
                if family==crate::capabilities::CatalogueFamily::Overlay{
                    if let Some(rows)=entries.as_array_mut(){
                        let custom=serde_json::to_value(&lib.templates).map_err(|e|ApiError::failed(e.to_string()))?;
                        rows.extend(native_production::custom_overlay_catalogue(&custom,args["includeSettings"]==true));
                    }
                }
            }
            if let Some(rows)=entries.as_array_mut().filter(|_|!matches!(family,crate::capabilities::CatalogueFamily::Sfx|crate::capabilities::CatalogueFamily::EditingTemplate|crate::capabilities::CatalogueFamily::ProjectStyle|crate::capabilities::CatalogueFamily::OverlayAsset)){for row in rows{let key=match family{crate::capabilities::CatalogueFamily::Animation=>"physicsMotionFavourites",crate::capabilities::CatalogueFamily::Canvas=>"canvasPresetFavourites",crate::capabilities::CatalogueFamily::Overlay=>"overlayFavourites",_=>"favourites"};let starred=prefs[key].as_array().is_some_and(|ids|ids.contains(&row["id"]));row["favorite"]=json!(starred);}}
            let mut collections=Vec::new();
            if args.get("availability").is_some()&&family!=crate::capabilities::CatalogueFamily::OverlayAsset{return Err(invalid("Availability filtering applies only to overlay-asset catalogues"));}
            if matches!(family,crate::capabilities::CatalogueFamily::Overlay|crate::capabilities::CatalogueFamily::OverlayAsset){
                let lib=production::overlay_library::load(&api.dirs().config)?;
                if let Some(rows)=entries.as_array_mut(){
                    production::overlay_library::decorate_catalogue(rows,&lib,
                        if family==crate::capabilities::CatalogueFamily::OverlayAsset{"png:"}else{""});
                }
                collections=production::overlay_library::collection_catalogue(&lib);
                if let Some(selected)=args["collection"].as_str(){
                    let rows=entries.as_array_mut().ok_or_else(||invalid("Missing overlay catalogue"))?;
                    production::overlay_library::filter_collection(rows,&lib,family.as_str(),selected)?;
                }
                if let Some(selected)=args["availability"].as_str(){let rows=entries.as_array_mut().ok_or_else(||invalid("Missing overlay catalogue"))?;production::overlay_library::filter_availability(rows,selected)?;}
            }else if args.get("collection").is_some(){
                return Err(invalid("Collections apply only to overlay and overlay-asset catalogues"));
            }
            if family==crate::capabilities::CatalogueFamily::Animation && args["includeSettings"]==true{
                if let Some(rows)=entries.as_array_mut(){
                    for row in rows.iter_mut(){
                        if row.get("smartMotion").is_some(){
                            let index=row["presetIndex"].as_i64().and_then(|i|i32::try_from(i).ok()).ok_or_else(||invalid("Invalid Smart Motion index"))?;
                            row["smartMotion"]["settings"]=native_production::smart_motion_catalogue_settings(&prefs,index)?;
                        }
                    }
                }
            }
            let query=args["query"].as_str().unwrap_or("").to_lowercase();
            let rows:Vec<_>=entries.as_array().into_iter().flatten().filter(|e|e.to_string().to_lowercase().contains(&query)).cloned().collect();
            let offset=args["offset"].as_u64().unwrap_or(0) as usize;let limit=args["limit"].as_u64().unwrap_or(50) as usize;
            let page:Vec<_>=rows.iter().skip(offset).take(limit).cloned().collect();let next=offset.saturating_add(page.len());
            return Ok(json!({"family":args["family"],"entries":page,"total":rows.len(),"offset":offset,"nextOffset":(next<rows.len()).then_some(next),"collections":collections,"revision":production::revision(&view["project"]),"capability":crate::capabilities::catalogue_family_report("headless",family.as_str())}));
        }
        if args["selectedOnly"]==true{return Err(refused("Headless has no GUI selection; specify clip IDs or track/time scope"));}
        let mut out=production::inspect(action,&view,args)?;
        if action=="editing_capabilities"{
            crate::capabilities::decorate_editing_capabilities(&mut out,"headless");
            out["guiSelection"]=json!(false);
            out["note"]=json!("Use deterministic native presets, including replay-stable random modes and persisted starred presets. Headless has no GUI selection; adaptive Canvas uses original source pixels within authorized roots; built-in caption configuration is revision-bound. Local GPU preflight is not deployed render verification.");
        }
        Ok(out)
    }

    pub fn mutate(&mut self,api:&mut Api,path:&str,spec:&Value)->Result<Value,ApiError>{
        if spec["action"]=="smart_template_library"{
            let mut args=spec.clone();args.as_object_mut().ok_or_else(||invalid("Invalid template action"))?.remove("action");
            args["path"]=json!(path);checked("smart_template_library",&args)?;
            let view=api.production_snapshot(path)?;
            if args["expectedRevision"].as_str()!=Some(production::revision(&view["project"]).as_str()){return Err(refused("Read and confirm current project revision"));}
            let config=api.dirs().config.canonicalize().map_err(|e|ApiError::failed(e.to_string()))?;
            if !api.roots().iter().any(|root|config.starts_with(root)){return Err(refused("Editing-template library outside authorized roots"));}
            if matches!(args["mode"].as_str(),Some("style_update"|"style_rename"|"style_delete"|"style_favorite")){
                let mode=args["mode"].as_str().expect("validated mode");
                let id=args["id"].as_str().ok_or_else(||invalid("Missing project style ID"))?;
                let style=if mode=="style_update"{
                    let project:concat_project::Project=serde_json::from_value(view["project"].clone()).map_err(|e|ApiError::failed(e.to_string()))?;
                    Some(concat_project::project_style::capture(&project).map_err(ApiError::failed)?)
                }else{None};
                let mut report=concat_host::templates::styles::manage(&config,mode,id,args["name"].as_str().unwrap_or(""),style,args["favorite"].as_bool()).map_err(ApiError::failed)?;
                report["revision"]=json!(production::revision(&view["project"]));
                return Ok(report);
            }
            if matches!(args["mode"].as_str(),Some("style_save"|"style_apply")){
                let name=args["name"].as_str().ok_or_else(||invalid("Missing project style name"))?;
                let project:concat_project::Project=serde_json::from_value(view["project"].clone()).map_err(|e|ApiError::failed(e.to_string()))?;
                if args["mode"]=="style_save" {
                    let style=concat_project::project_style::capture(&project).map_err(ApiError::failed)?;
                    concat_host::templates::styles::save(&config,name,style).map_err(ApiError::failed)?;
                    return Ok(json!({"name":name,"saved":true,"projectChanged":false,"revision":production::revision(&view["project"])}));
                }
                let style=concat_host::templates::styles::load(&config,name).map_err(ApiError::failed)?;
                let editable:HashSet<&str>=view["editableTrackIds"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                let locked:Vec<String>=project.active().tracks.iter().filter(|t|!editable.contains(t.id.as_str())).map(|t|t.id.clone()).collect();
                let mut plan=concat_api::native_production::project_style_plan(&style,&project,&locked).map_err(ApiError::failed)?;
                concat_host::templates::styles::resolve_adaptive(&project,std::path::Path::new(path),Some(api.roots()),&mut plan).map_err(ApiError::failed)?;
                let (targets,skipped)=(plan.targets,plan.skipped);
                let expected=production::revision(&view["project"]);
                return api.production_transaction(path,false,|session|{
                    let before=serde_json::to_value(session.project()).map_err(|e|ApiError::failed(e.to_string()))?;
                    if production::revision(&before)!=expected{return Err(refused("Project revision changed before style application"));}
                    let command=concat_project::Command::ProtectTrackLocks{timeline_id:session.project().active().id.clone(),locked_tracks:locked,command:Box::new(concat_project::Command::Batch{commands:plan.commands})};
                    session.apply(command).map_err(ApiError::failed)?;
                    let after=serde_json::to_value(session.project()).map_err(|e|ApiError::failed(e.to_string()))?;
                    Ok(json!({"name":name,"targets":targets,"skipped":skipped,"saved":true,"authoringSettings":plan.authoring,"authoringDraftsRestored":false,"revision":production::revision(&after),"projectChanged":before!=after}))
                });
            }
            return production::smart_templates::edit(&config,&args);
        }
        if spec["action"]=="caption_configure"{
            let mut args=spec.clone();args.as_object_mut().ok_or_else(||invalid("Invalid caption configuration"))?.remove("action");
            args["path"]=json!(path);checked("caption_configure",&args)?;
            let view=api.production_snapshot(path)?;
            if args["expectedRevision"].as_str()!=Some(production::revision(&view["project"]).as_str()){return Err(refused("Read and confirm current project revision"));}
            let preset=args["presetId"].as_str().ok_or_else(||invalid("Missing CUDA caption preset"))?;
            let project:concat_project::model::Project=serde_json::from_value(view["project"].clone()).map_err(|e| ApiError::failed(e.to_string()))?;
            let editable:HashSet<&str>=view["editableTrackIds"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let commands=concat_api::caption_presets::builtin_caption_commands_with_options(&project,preset,&editable,&args)?;
            if commands.len()>2048{return Err(invalid("Caption configuration exceeds bounded native workload"));}
            return api.production_transaction(path,false,|session|{
                session.apply(concat_project::Command::Batch{commands}).map_err(ApiError::failed)?;
                Ok(json!({"presetId":preset,"saved":true,"revision":production::revision(&serde_json::to_value(session.project()).map_err(|e| ApiError::failed(e.to_string()))?)}))
            });
        }
        if spec["action"]=="caption_preset_library"{
            let mut args=spec.clone();args.as_object_mut().ok_or_else(||invalid("Invalid preset action"))?.remove("action");
            args["path"]=json!(path);checked("caption_preset_library",&args)?;
            let view=api.production_snapshot(path)?;
            if args["expectedRevision"].as_str()!=Some(production::revision(&view["project"]).as_str()){return Err(refused("Read and confirm current project revision"));}
            let config=api.dirs().config.canonicalize().map_err(|e|ApiError::failed(e.to_string()))?;
            if !api.roots().iter().any(|root|config.starts_with(root)){return Err(refused("Caption preset library outside authorized roots"));}
            let project:concat_project::model::Project=serde_json::from_value(view["project"].clone()).map_err(|e|ApiError::failed(e.to_string()))?;
            if args["mode"]=="apply"{
                if concat_api::caption_presets::pending_gpu_request(&project){return Err(refused("Finish or clear the pending GPU caption request before applying a custom look"));}
                let id=args["id"].as_str().ok_or_else(||invalid("Missing preset ID"))?;
                let preset=concat_api::caption_presets::get(&config,id)?;
                let editable:HashSet<&str>=view["editableTrackIds"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                let mut ids=HashSet::new();let mut commands=Vec::new();
                for value in args["clipIds"].as_array().filter(|a|!a.is_empty()&&a.len()<=production::MAX_BULK_CLIPS).ok_or_else(||invalid("Specify caption clip IDs"))?{
                    let id=value.as_str().ok_or_else(||invalid("Invalid caption ID"))?;
                    if !ids.insert(id){return Err(invalid("Duplicate caption target"));}
                    let clip=project.active().clip(id).filter(|c|editable.contains(c.track_id.as_str())).ok_or_else(||refused("Caption target missing, hidden or locked"))?;
                    commands.extend(preset.commands(clip)?);
                    if commands.len()>2048{return Err(invalid("Split caption batch into smaller groups"));}
                }
                let count=ids.len();
                let scope:Vec<String>=ids.iter().map(|id|id.to_string()).collect();
                if let Some(regroup)=preset.regroup_command(&project,&scope)?{commands.push(regroup);}
                return api.production_transaction(path,false,|session|{
                    session.apply(concat_project::Command::Batch{commands}).map_err(ApiError::failed)?;
                    Ok(json!({"applied":count,"presetId":preset.id,"revision":production::revision(&serde_json::to_value(session.project()).map_err(|e|ApiError::failed(e.to_string()))?),"saved":true}))
                });
            }
            let source=args["sourceClipId"].as_str().and_then(|id|project.active().clip(id));
            return concat_api::caption_presets::edit(&config,&args,source);
        }
        if spec["action"]=="overlay_preset_library"{
            let mut args=spec.clone();args.as_object_mut().ok_or_else(||invalid("Invalid overlay library action"))?.remove("action");
            args["path"]=json!(path);checked("overlay_preset_library",&args)?;
            let view=api.production_snapshot(path)?;
            if args["expectedRevision"].as_str()!=Some(production::revision(&view["project"]).as_str()){return Err(refused("Read and confirm current project revision"));}
            let config=api.dirs().config.canonicalize().map_err(|e|ApiError::failed(e.to_string()))?;
            if !api.roots().iter().any(|root|config.starts_with(root)){return Err(refused("Overlay library outside authorized roots"));}
            let recipe=if matches!(args["mode"].as_str(),Some("save"|"update")){
                let group=args["groupId"].as_str().ok_or_else(||invalid("Specify an overlay group ID"))?;
                let project:concat_project::model::Project=serde_json::from_value(view["project"].clone()).map_err(|e|ApiError::failed(e.to_string()))?;
                let editable:HashSet<&str>=view["editableTrackIds"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                let typography=args["typography"]==true;
                let grouped=!typography||!project.active().clips.iter().any(|c|c.id==group&&concat_project::drag_edit::group_of(c).is_none());
                for c in project.active().clips.iter().filter(|c|if grouped{concat_project::drag_edit::group_of(c)==Some(group)}else{c.id==group}){
                    if !editable.contains(c.track_id.as_str()){return Err(refused("Overlay group contains hidden or locked clips"));}
                    if matches!(c.kind,concat_project::model::ClipKind::Image|concat_project::model::ClipKind::Video){
                        let media=project.media_by_id(&c.media_id).ok_or_else(||refused("Overlay media missing"))?;
                        let source=std::path::Path::new(&media.path).canonicalize().map_err(|e|ApiError::failed(e.to_string()))?;
                        if !api.roots().iter().any(|root|source.starts_with(root)){return Err(refused("Overlay media outside authorized roots"));}
                    }
                }
                let mut recipe=if typography{native_production::typography_snapshot(&project,group,grouped,&config)?}else{native_production::overlay_snapshot(&project,group,&config)?};
                if args["mode"]=="update"{
                    production::overlay_library::remap_update_slots(&config,&project,group,grouped,typography,args["id"].as_str().unwrap_or(""),&mut recipe)?;
                }
                if typography&&args["mode"]=="save"{recipe["typographyOnly"]=json!(true);}
                Some(recipe)
            }else{None};
            return production::overlay_library::edit(&config,&args,recipe);
        }
        if spec["action"]=="overlay_gradient_edit"{
            let mut args=spec.clone();args.as_object_mut().ok_or_else(||invalid("Invalid gradient edit"))?.remove("action");
            args["path"]=json!(path);checked("overlay_gradient_edit",&args)?;
            let view=api.production_snapshot(path)?;
            if args["expectedRevision"].as_str()!=Some(production::revision(&view["project"]).as_str()){return Err(refused("Read and confirm current project revision"));}
            let config=api.dirs().config.canonicalize().map_err(|e|ApiError::failed(e.to_string()))?;
            let project_dir=std::path::Path::new(path).canonicalize().map_err(|e|ApiError::failed(e.to_string()))?;
            if !api.roots().iter().any(|root|config.starts_with(root))||!api.roots().iter().any(|root|project_dir.starts_with(root)){return Err(refused("Gradient path outside authorized roots"));}
            let id=args["clipId"].as_str().ok_or_else(||invalid("Missing overlay clip ID"))?;
            let editable:HashSet<&str>=view["editableTrackIds"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let project:concat_project::model::Project=serde_json::from_value(view["project"].clone()).map_err(|e|ApiError::failed(e.to_string()))?;
            if !project.active().clip(id).is_some_and(|c|editable.contains(c.track_id.as_str())){return Err(refused("Overlay layer missing, hidden or locked"));}
            let command=native_production::overlay_gradient_edit_command(&project,&config,&project_dir,id,&args["gradient"])?;
            return api.production_transaction(path,false,|session|{
                session.apply(command).map_err(ApiError::failed)?;
                Ok(json!({"clipId":id,"gradient":args["gradient"],"saved":true,"revision":production::revision(&serde_json::to_value(session.project()).map_err(|e|ApiError::failed(e.to_string()))?)}))
            });
        }
        if spec["action"]=="overlay_asset_prepare"{
            let mut args=spec.clone();args.as_object_mut().ok_or_else(||invalid("Invalid asset action"))?.remove("action");
            args["path"]=json!(path);checked("overlay_asset_prepare",&args)?;
            let view=api.production_snapshot(path)?;
            if let Some(expected)=args.get("expectedRevision"){if expected.as_str()!=Some(production::revision(&view["project"]).as_str()){return Err(refused("Project revision changed"));}}
            let project=std::path::Path::new(path).canonicalize().map_err(|e|ApiError::failed(e.to_string()))?;
            if !api.roots().iter().any(|root|project.starts_with(root)){return Err(refused("Overlay project outside authorized roots"));}
            let config=api.dirs().config.canonicalize().map_err(|e|ApiError::failed(e.to_string()))?;
            if !api.roots().iter().any(|root|config.starts_with(root)){return Err(refused("Shared overlay library outside authorized roots"));}
            return native_production::prepare_overlay_asset(&api.dirs().config,&project,&args);
        }
        if spec["action"]=="sfx_library"{
            let mut args=spec.clone();args.as_object_mut().ok_or_else(||invalid("Invalid library action"))?.remove("action");
            args["path"]=json!(path);checked("sfx_library",&args)?;
            let view=api.production_snapshot(path)?;
            if let Some(expected)=args.get("expectedRevision"){if expected.as_str()!=Some(production::revision(&view["project"]).as_str()){return Err(refused("Project revision changed"));}}
            let config=api.dirs().config.canonicalize().map_err(|e|ApiError::failed(e.to_string()))?;
            if !api.roots().iter().any(|root|config.starts_with(root)){return Err(refused("Local SFX library outside authorized roots"));}
            return concat_api::sfx::edit_library(&config,&args);
        }
        if spec["action"]!="batch_edit"{return Err(refused("Use revision-bound batch_edit for headless production"));}
        let mut args=spec.clone();args.as_object_mut().ok_or_else(||invalid("Invalid batch"))?.remove("action");
        args["path"]=json!(path);checked("batch_edit",&args)?;
        self.batch(api,path,&args)
    }
    fn batch(&mut self,api:&mut Api,path:&str,args:&Value)->Result<Value,ApiError>{
        let view=api.production_snapshot(path)?;
        let revision=production::revision(&view["project"]);
        if args["expectedRevision"].as_str()!=Some(revision.as_str()){return Err(refused("Read the current project revision and pass expectedRevision"));}
        let dry=args["dryRun"]==true;
        let candidate=args["expectedCandidateRevision"].as_str();
        if !dry&&candidate.is_none(){return Err(refused("Commit requires the revision returned by a dry run"));}
        let include=args["includeCandidate"]==true;
        if include&&!dry{return Err(invalid("includeCandidate requires dryRun"));}
        let gpu=args["requireGpuPreflight"]==true;
        let editable:HashSet<String>=view["editableTrackIds"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
        let raw_ops=args["operations"].as_array().ok_or_else(||invalid("Missing operations"))?;
        let batch_id = args.get("batchId").map(|value| {
            value.as_str().filter(|id| !id.trim().is_empty() && id.len() <= 128)
                .map(str::to_owned).ok_or_else(||invalid("batchId must be a nonempty string of at most 128 bytes"))
        }).transpose()?;
        let mut operation_ids = Vec::with_capacity(raw_ops.len());
        let mut clean_ops = Vec::with_capacity(raw_ops.len());
        for (index, raw) in raw_ops.iter().enumerate() {
            let id = match raw.get("operationId") {
                Some(value) => value.as_str().filter(|id| !id.trim().is_empty() && id.len() <= 128)
                    .map(str::to_owned).ok_or_else(||invalid("operationId must be a nonempty string of at most 128 bytes"))?,
                None => format!("operation-{}",index+1),
            };
            if operation_ids.contains(&id) {return Err(invalid("operationId values must be unique within a batch"));}
            operation_ids.push(id);
            let mut operation=raw.clone();
            operation.as_object_mut().ok_or_else(||invalid("Every batch operation must be an object"))?
                .remove("operationId");
            clean_ops.push(operation);
        }
        if production::overlay_library::needs_resolution(&clean_ops){
            let config=api.dirs().config.canonicalize().map_err(|e|ApiError::failed(e.to_string()))?;
            if !api.roots().iter().any(|root|config.starts_with(root)){return Err(refused("Overlay library outside authorized roots"));}
        }
        let resolved_ops=production::overlay_library::resolve_operations(&api.dirs().config,&clean_ops)?;
        let ops=&resolved_ops;
        let mut work=0usize;
        for op in ops{
            let action=op["action"].as_str().unwrap_or("");
            if !crate::capabilities::supports_batch_action(action,"headless"){return Err(refused(&format!("Unsupported Headless batch operation: {action}")));}
            if let Some(kind)=op.pointer("/target/kind").and_then(Value::as_str) {
                if let Some(reason)=crate::capabilities::batch_target_refusal(action,kind) {
                    return Err(refused(&reason));
                }
            }
            let cost=match op["action"].as_str(){
                Some("native_commands")=>{production::native_command_targets(&op["commands"])?;
                    op["commands"].as_array().into_iter().flatten().map(|c|c["moves"].as_array().or_else(||c["request"]["moves"].as_array()).or_else(||c["clipIds"].as_array()).map_or_else(||if c["op"]=="insertMedia"{512}else{1},Vec::len)).sum()},
                Some("overlay_add")=>{production::validate_overlay_operation(op)?;production::overlay_operation_cost(op)},
                Some("overlay_group")=>{production::validate_overlay_operation(op)?;production::overlay_operation_cost(op)},
                Some("clip_group")=>512,
                Some("adjustment_layer_add")=>2,
                Some("sfx_add")=>2,
                Some("visual_pacing")=>{production::validate_pacing(op)?;op["spans"].as_array().map_or(0,Vec::len)*3},
                Some("text_add"|"text_edit"|"text_remove"|"text_group")=>{production::validate_text_operation(op)?;
                    op["clipIds"].as_array().map_or(1,Vec::len)*(2+op["keys"].as_array().map_or(0,Vec::len)+if op["replaceMotion"]==true{5}else{0})},
                Some("bulk_color"|"bulk_adjustment"|"bulk_canvas"|"bulk_animation"|"bulk_transition"|"bulk_effects")=>{
                    if op["target"]["selectedOnly"]==true{return Err(refused("No GUI selection in headless mode"));}
                    op["clipIds"].as_array().map_or(production::MAX_BULK_CLIPS,Vec::len)
                }
                _=>return Err(refused("Preset operation has no headless implementation yet")),
            };
            work=work.saturating_add(cost);
        }
        if work>production::MAX_BATCH_NATIVE_COMMANDS{return Err(invalid("Headless batch exceeds bounded native workload"));}
        let prefs=favorite_preferences(api);
        let roots=api.roots().to_vec();
        let config=api.dirs().config.clone();
        let project_dir=std::path::PathBuf::from(path);
        let out=api.production_transaction(path,dry,|session|{
            let mut editor=SavedEditor{session,editable};
            let mut reports=Vec::new();
            for (index,op) in ops.iter().enumerate(){
                let result=match op["action"].as_str(){
                    Some("native_commands")=>editor.live_native_commands(op),
                    Some("visual_pacing")=>editor.live_visual_pacing(op),
                    Some("overlay_add")=>editor.native_typography_overlay_add(op,&config,&project_dir,Some(&roots)),
                    Some("overlay_group")=>editor.native_overlay_group(op),
                    Some("clip_group")=>editor.native_clip_group(op),
                    Some("adjustment_layer_add")=>editor.native_adjustment_layer_add(op),
                    Some("sfx_add")=>editor.native_sfx_add(op),
                    Some("text_add"|"text_edit"|"text_remove"|"text_group")=>editor.live_text_operation(op),
                    Some("bulk_color")=>editor.live_color_operation(op),
                    _=>editor.saved_preset_operation(op,&prefs,&project_dir,&roots),
                };
                let reply=result.map_err(|error|refused(&format!(
                    "Batch {} operation {} ({}) failed: {}; the atomic transaction was rolled back.",
                    batch_id.as_deref().unwrap_or("unspecified"),index+1,operation_ids[index],error.message
                )))?;
                let Reply::Document(value)=reply else{return Err(invalid("Missing production report"));};
                let report=&value["productionReport"];
                let changed=report["changed"].as_u64().unwrap_or(0);
                // Only an explicitly best-effort preset scope may skip a
                // validated no-op. Invalid commands, locked tracks, and
                // actual native errors still abort the complete transaction.
                let optional_preset=args["requireAll"]==false && matches!(op["action"].as_str(),
                    Some("bulk_canvas"|"bulk_animation"|"bulk_transition"|"bulk_effects"|"bulk_adjustment"));
                if (changed==0&&!optional_preset)||(args["requireAll"]==true&&report["requested"].as_u64()!=Some(changed)){
                    return Err(refused(&format!(
                        "Batch {} operation {} ({}) did not change all required targets; the atomic transaction was rolled back.",
                        batch_id.as_deref().unwrap_or("unspecified"),index+1,operation_ids[index]
                    )));
                }
                reports.push(json!({
                    "operationId":operation_ids[index],
                    "action":op["action"],
                    "status":if changed==0 {"skipped"} else if dry {"validated"} else {"applied"},
                    "report":report,
                    "skipped":changed==0
                }));
            }
            let minimum_font_size_audit = if let Some(value)=args.get("minimumFontSizePx") {
                let minimum=value.as_f64().filter(|n|n.is_finite())
                    .ok_or_else(||invalid("minimumFontSizePx must be a finite pixel value"))?;
                let report=editor.minimum_font_size_report(minimum)?;
                if report["violationCount"].as_u64().unwrap_or(0)>0 {
                    return Err(refused(&format!("Minimum text size guard rejected the batch: {}",report["violations"])));
                }
                Some(report)
            } else {None};
            let project=serde_json::to_value(editor.project()).map_err(|e|ApiError::failed(e.to_string()))?;
            if project==view["project"]{return Err(refused("Batch made no net change"));}
            let actual=production::revision(&project);
            if candidate.is_some_and(|v|v!=actual){return Err(refused("Candidate revision differs; rerun dry run"));}
            let receipt=if gpu&&!dry{Some(concat_api::gpu_preflight::validate(&project).map_err(ApiError::failed)?)}else{None};
            let mut result=json!({"revision":if dry{revision.clone()}else{actual.clone()},"batchReport":{
                "batchId":batch_id,"status":if dry {"validated"} else {"committed"},
                "operationCount":reports.len(),"operations":reports,"minimumFontSizeAudit":minimum_font_size_audit,
                "dryRun":dry,"committed":!dry,"singleUndo":!dry,
                "saved":!dry,"candidateRevision":actual,"gpuPreflightRequired":gpu,"gpuVerified":false
            }});
            if let Some(receipt)=receipt{result["batchReport"]["gpuPreflight"]=receipt;}
            if include{
                if serde_json::to_vec(&project).map_err(|e|ApiError::failed(e.to_string()))?.len()>production::MAX_CANDIDATE_BYTES{return Err(refused("Candidate exceeds 64 MiB"));}
                result["batchReport"]["candidateManifest"]=project;
            }
            Ok(result)
        })?;
        Ok(out)
    }

}
