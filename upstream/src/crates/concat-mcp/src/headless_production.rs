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
#[derive(Default)]
pub struct State;
impl State{
    pub fn inspect(&mut self,api:&mut Api,path:&str,action:&str,args:&Value)->Result<Value,ApiError>{
        checked(action,args)?;
        let view=api.production_snapshot(path)?;
        if action=="preset_catalogue"{
            let entries=native_production::saved_catalogue(args["family"].as_str().ok_or_else(||invalid("Missing family"))?,args["includeSettings"]==true)?;
            let query=args["query"].as_str().unwrap_or("").to_lowercase();
            let rows:Vec<_>=entries.as_array().into_iter().flatten().filter(|e|e.to_string().to_lowercase().contains(&query)).cloned().collect();
            let offset=args["offset"].as_u64().unwrap_or(0) as usize;let limit=args["limit"].as_u64().unwrap_or(50) as usize;
            let page:Vec<_>=rows.iter().skip(offset).take(limit).cloned().collect();let next=offset.saturating_add(page.len());
            return Ok(json!({"family":args["family"],"entries":page,"total":rows.len(),"offset":offset,"nextOffset":(next<rows.len()).then_some(next),"revision":production::revision(&view["project"])}));
        }
        if args["selectedOnly"]==true{return Err(refused("Headless has no GUI selection; specify clip IDs or track/time scope"));}
        let mut out=production::inspect(action,&view,args)?;
        if action=="editing_capabilities"{out["backend"]=json!("headless");out["headless"]=json!(true);out["supportedBatchActions"]=json!(["native_commands","visual_pacing","text_add","text_edit","text_remove","bulk_color","bulk_adjustment","bulk_canvas","bulk_animation","bulk_transition","bulk_effects"]);out["supportedBatchOperations"]=json!(["native_commands","visual_pacing","text_add","text_edit","text_remove","bulk_color","bulk_adjustment","bulk_canvas","bulk_animation","bulk_transition","bulk_effects"]);out["guiSelection"]=json!(false);out["note"]=json!("Use explicit deterministic native presets. Headless has no GUI selection or favorites; caption configuration and adaptive Canvas remain unavailable. Local GPU preflight is not deployed render verification.");}
        Ok(out)
    }

    pub fn mutate(&mut self,api:&mut Api,path:&str,spec:&Value)->Result<Value,ApiError>{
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
        let ops=args["operations"].as_array().ok_or_else(||invalid("Missing operations"))?;
        let mut work=0usize;
        for op in ops{
            let cost=match op["action"].as_str(){
                Some("native_commands")=>{production::native_command_targets(&op["commands"])?;
                    op["commands"].as_array().into_iter().flatten().map(|c|c["moves"].as_array().map_or(1,Vec::len)).sum()},
                Some("visual_pacing")=>{production::validate_pacing(op)?;op["spans"].as_array().map_or(0,Vec::len)*3},
                Some("text_add"|"text_edit"|"text_remove")=>{production::validate_text_operation(op)?;
                    op["clipIds"].as_array().map_or(1,Vec::len)*(2+op["keys"].as_array().map_or(0,Vec::len))},
                Some("bulk_color"|"bulk_adjustment"|"bulk_canvas"|"bulk_animation"|"bulk_transition"|"bulk_effects")=>{
                    if op["target"]["selectedOnly"]==true{return Err(refused("No GUI selection in headless mode"));}
                    op["clipIds"].as_array().map_or(1024,Vec::len)
                }
                _=>return Err(refused("Preset operation has no headless implementation yet")),
            };
            work=work.saturating_add(cost);
        }
        if work>production::MAX_BATCH_NATIVE_COMMANDS{return Err(invalid("Headless batch exceeds bounded native workload"));}
        let out=api.production_transaction(path,dry,|session|{
            let mut editor=SavedEditor{session,editable};
            let mut reports=Vec::new();
            for op in ops{
                let reply=match op["action"].as_str(){
                    Some("native_commands")=>editor.live_native_commands(op),
                    Some("visual_pacing")=>editor.live_visual_pacing(op),
                    Some("text_add"|"text_edit"|"text_remove")=>editor.live_text_operation(op),
                    Some("bulk_color")=>editor.live_color_operation(op),
                    _=>editor.saved_preset_operation(op),
                }?;
                let Reply::Document(value)=reply else{return Err(invalid("Missing production report"));};
                let report=&value["productionReport"];
                let changed=report["changed"].as_u64().unwrap_or(0);
                // Only an explicitly best-effort preset scope may skip a
                // validated no-op. Invalid commands, locked tracks, and
                // actual native errors still abort the complete transaction.
                let optional_preset=args["requireAll"]==false && matches!(op["action"].as_str(),
                    Some("bulk_canvas"|"bulk_animation"|"bulk_transition"|"bulk_effects"|"bulk_adjustment"));
                if (changed==0&&!optional_preset)||(args["requireAll"]==true&&report["requested"].as_u64()!=Some(changed)){
                    return Err(refused("Batch did not change all required targets"));
                }
                reports.push(json!({"action":op["action"],"report":report,"skipped":changed==0}));
            }
            let project=serde_json::to_value(editor.project()).map_err(|e|ApiError::failed(e.to_string()))?;
            if project==view["project"]{return Err(refused("Batch made no net change"));}
            let actual=production::revision(&project);
            if candidate.is_some_and(|v|v!=actual){return Err(refused("Candidate revision differs; rerun dry run"));}
            let receipt=if gpu&&!dry{Some(concat_api::gpu_preflight::validate(&project).map_err(ApiError::failed)?)}else{None};
            let mut result=json!({"revision":if dry{revision.clone()}else{actual.clone()},"batchReport":{
                "operationCount":reports.len(),"operations":reports,"dryRun":dry,"committed":!dry,"singleUndo":!dry,
                "saved":!dry,"candidateRevision":actual,"gpuPreflightRequired":gpu,"gpuVerified":false
            }});
            if let Some(receipt)=receipt{result["batchReport"]["gpuPreflight"]=receipt;}
            if include{
                if serde_json::to_vec(&project).map_err(|e|ApiError::failed(e.to_string()))?.len()>8*1024*1024{return Err(refused("Candidate exceeds 8 MiB"));}
                result["batchReport"]["candidateManifest"]=project;
            }
            Ok(result)
        })?;
        Ok(out)
    }

}
