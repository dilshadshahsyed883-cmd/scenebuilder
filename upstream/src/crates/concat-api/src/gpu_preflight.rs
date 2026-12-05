// SPDX-License-Identifier: AGPL-3.0-or-later
//! Optional fail-closed manifest validation against a locally configured pinned worker image.
//! No renderer changes, remote credentials, media mounts, or image pulls.
use serde_json::{Value,json};
use sha2::{Digest,Sha256};
use std::{io::{Read,Write},process::{Command,Stdio},time::{Duration,Instant}};

const LIMIT:usize=8*1024*1024;
const RECEIPT_LIMIT:usize=8192;
const SCRIPT:&str=r#"
import hashlib,json,sys
try:
    from cloud_render.scenebuilder.hybrid.project import validate_gpu_manifest
except ModuleNotFoundError as exc:
    if exc.name not in ("cloud_render", "cloud_render.scenebuilder"):
        raise
    from cloud_render.concat.hybrid.project import validate_gpu_manifest
raw=sys.stdin.buffer.read(8*1024*1024+1)
if len(raw)>8*1024*1024: raise ValueError("manifest too large")
document=json.loads(raw)
timelines=document.get("timelines") or [document]
active=next((item for item in timelines if item.get("id")==document.get("activeTimelineId")), timelines[0])
if active.get("concatCompoundStylesV1") or active.get("concatCompoundGeometryV1"):
    # Old pinned planners can validate the leaves while ignoring the parent.
    # Require the explicit contract marker before accepting a styled project.
    from cloud_render.scenebuilder.hybrid.contract import COMPOUND_PARENT_VERSION
    if COMPOUND_PARENT_VERSION != 1: raise ValueError("compound parent rendering contract mismatch")
    if active.get("concatCompoundGeometryV1") or any(
        isinstance(style,dict) and style.get("animationClock") is not None
        for style in active.get("concatCompoundStylesV1",{}).values()
    ):
        from cloud_render.scenebuilder.hybrid.contract import COMPOUND_INDEPENDENT_TIMING_VERSION
        if COMPOUND_INDEPENDENT_TIMING_VERSION != 1: raise ValueError("compound independent timing contract mismatch")
validate_gpu_manifest(document)
print(json.dumps({"manifestAccepted":True,"inputSha256":hashlib.sha256(raw).hexdigest()}))
"#;

fn digest(s:&str)->bool {
    s.len()==64 && s.bytes().all(|b|b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn pinned(s:&str)->bool {
    s.split_once("@sha256:").is_some_and(|(repo,hash)| {
        if !repo.as_bytes().first().is_some_and(|b|b.is_ascii_lowercase()||b.is_ascii_digit()) {return false;}
        repo.len()<=256 && repo.bytes().all(|b|b.is_ascii_lowercase()||b.is_ascii_digit()||b"._:/-".contains(&b)) && digest(hash)
    })
}

fn docker(args:&[&str],input:Vec<u8>,timeout:Duration)->Result<Vec<u8>,String> {
    let mut command=Command::new("docker");
    command.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)] {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child=command.spawn().map_err(|_|"Docker preflight is unavailable on this computer".to_owned())?;
    let mut stdin=child.stdin.take().expect("piped stdin");
    let stdout=child.stdout.take().expect("piped stdout");
    let writer=std::thread::spawn(move||stdin.write_all(&input));
    let reader=std::thread::spawn(move||{
        let mut data=Vec::new();
        stdout.take((RECEIPT_LIMIT+1) as u64).read_to_end(&mut data)?;
        Ok::<Vec<u8>,std::io::Error>(data)
    });
    let deadline=Instant::now()+timeout;
    let status=loop {
        match child.try_wait() {
            Ok(Some(status))=>break status,
            Ok(None) if Instant::now()<deadline=>std::thread::sleep(Duration::from_millis(50)),
            _=>{
                let _=child.kill();let _=child.wait();
                return Err("Docker preflight timed out or failed".into());
            }
        }
    };
    if !status.success(){return Err("Pinned GPU planner refused the manifest or Docker failed".into());}
    writer.join().map_err(|_|"Docker stdin failed")?.map_err(|_|"Could not send manifest to Docker")?;
    let output=reader.join().map_err(|_|"Docker stdout failed")?.map_err(|_|"Could not read Docker receipt")?;
    if output.len()>RECEIPT_LIMIT{return Err("Oversized Docker receipt".into());}
    Ok(output)
}

fn image_id(record:&Value,image:&str)->Result<String,String>{
    let id=record["Id"].as_str().filter(|s|s.strip_prefix("sha256:").is_some_and(digest))
        .ok_or("Invalid local image ID")?;
    if !record["RepoDigests"].as_array().is_some_and(|rows|rows.iter().any(|v|v.as_str()==Some(image))) {
        return Err("Installed GPU image does not match configured digest".into());
    }
    Ok(id.to_owned())
}
fn verify_receipt(receipt:&Value,raw:&[u8])->Result<(),String>{
    let hash=format!("{:x}",Sha256::digest(raw));
    if receipt["manifestAccepted"].as_bool()!=Some(true)||receipt["inputSha256"].as_str()!=Some(hash.as_str()){
        return Err("GPU planner receipt did not match the exact staged manifest".into());
    }
    Ok(())
}

pub fn validate(candidate:&Value)->Result<Value,String>{
    // The owner configures this environment value, never an MCP argument.
    let image=std::env::var("CONCAT_GPU_PREFLIGHT_IMAGE")
        .map_err(|_|"Configure CONCAT_GPU_PREFLIGHT_IMAGE with the selected worker repository@sha256:digest".to_owned())?;
    if !pinned(&image){return Err("Configure an immutable worker digest, not a tag".into());}
    let raw=serde_json::to_vec(candidate).map_err(|e|e.to_string())?;
    if raw.len()>LIMIT{return Err("GPU manifest exceeds 8 MiB".into());}
    let result=docker(&["image","inspect","--format",r#"{"Id":{{json .Id}},"RepoDigests":{{json .RepoDigests}}}"#,&image],Vec::new(),Duration::from_secs(10))?;
    let record:Value=serde_json::from_slice(&result).map_err(|_|"Invalid Docker image metadata")?;
    let id=image_id(&record,&image)?;
    let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let name=format!("concat-preflight-{}-{stamp}",std::process::id());
    let response=docker(&["run","--rm","-i","--name",&name,"--pull=never","--network=none","--read-only",
        "--tmpfs","/tmp:rw,nosuid,nodev,size=64m","--cap-drop=ALL","--security-opt=no-new-privileges",
        "--entrypoint","/opt/venv/bin/python",&id,"-c",SCRIPT],raw.clone(),Duration::from_secs(90));
    let response=match response {Ok(value)=>value,Err(error)=>{
        let _=docker(&["rm","-f",&name],Vec::new(),Duration::from_secs(5));
        return Err(error);
    }};
    let receipt:Value=serde_json::from_slice(&response).map_err(|_|"Invalid GPU planner receipt")?;
    verify_receipt(&receipt,&raw)?;
    Ok(json!({"manifestAccepted":true,"imageDigestVerified":true,"imageReference":image,
        "imageId":id,"inputSha256":receipt["inputSha256"],"renderVerified":false,
        "deployedWorkerVerified":false,"scope":"local_pinned_worker_manifest_planner"}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requires_pinned_registry_and_exact_receipt(){
        let hash="a".repeat(64);
        let image=format!("ghcr.io/example/concat@sha256:{hash}");
        assert!(pinned(&image));
        assert!(pinned(&format!("ghcr.io/example/scenebuilder-gpu-candidate@sha256:{hash}")));
        assert!(!pinned("concat:latest"));
        assert!(!pinned(&format!("-bad@sha256:{hash}")));
        let id=format!("sha256:{}","b".repeat(64));
        assert_eq!(image_id(&json!({"Id":id,"RepoDigests":[image]}),&image).unwrap(),id);
        assert!(image_id(&json!({"Id":id,"RepoDigests":[]}),&image).is_err());
        let raw=b"{}";
        let receipt=json!({"manifestAccepted":true,"inputSha256":format!("{:x}",Sha256::digest(raw))});
        assert!(verify_receipt(&receipt,raw).is_ok());
        assert!(verify_receipt(&receipt,b"{ }").is_err());
    }
}
