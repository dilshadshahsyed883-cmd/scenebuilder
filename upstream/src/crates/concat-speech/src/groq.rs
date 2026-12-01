// SPDX-License-Identifier: AGPL-3.0-or-later
//! Groq cloud narration transcription; no desktop ASR model is loaded.
use crate::{JobStage,groq_timing::{append_words,make_transcript,valid_transcript}};
use concat_media::{AudioDecoder,AudioOptions,SampleFormat};
use serde_json::{Value,json};
use std::{fs,io::{Read,Write},path::{Path,PathBuf},sync::atomic::{AtomicBool,Ordering},time::Duration};
pub const MODEL:&str="whisper-large-v3-turbo";

/// Validate a portable caption export without an API call or cache write.
/// The chosen narration clip's playback duration is the authoritative bound.
pub fn import_transcript(value:&Value,limit:u64)->Result<Value,String>{
    if value["timeBase"].is_null() && value.get("words").is_some() {
        return import_raw_words(value,limit);
    }
    if limit==0 || limit>14_400_000
        || value["timeBase"].as_str()!=Some("source-clip-playback-ms")
        || value["durationMs"].as_u64()!=Some(limit)
        || !valid_transcript(value,limit) {
        return Err("Invalid caption JSON or timing does not match the selected narration duration".into());
    }
    let cues:Vec<_>=value["cues"].as_array().ok_or("Missing cues")?.iter().map(|cue|{
        let words:Vec<_>=cue["words"].as_array().expect("validated words").iter()
            .map(|word|json!({"text":word["text"],"startMs":word["startMs"],"endMs":word["endMs"]})).collect();
        json!({"startMs":cue["startMs"],"endMs":cue["endMs"],"text":cue["text"],"words":words})
    }).collect();
    let mut imported=json!({"version":1,"timing":"imported-word-timestamps","cues":cues});
    // Preserve report and original segment metadata from generated sidecars.
    if let Some(segments)=value.get("sourceSegments").filter(|v|v.is_array()) {
        imported["sourceSegments"]=segments.clone();
    }
    // A portable file can carry a historical report, but never echo arbitrary
    // caller-controlled objects or errors into MCP diagnostic responses.
    if let Some(report)=value.get("normalization").filter(|v|v.is_object()) {
        let mut bounded=json!({"remainingValidationErrors":[],"normalizationReady":true,
            "timelineTimingReady":true,"historicalReport":true});
        for key in ["originalWordCount","overlapCount","backwardTimestampCount","invalidDurationCount",
                    "outOfBoundsTimestampCount","correctedTimestampCount","maximumTimingAdjustmentMs","repairLimitMs"] {
            if let Some(n)=report.get(key).filter(|v|v.as_f64().is_some_and(|n|n.is_finite()&&n>=0.0)) {
                bounded[key]=n.clone();
            }
        }
        imported["normalization"]=bounded;
    }
    Ok(imported)
}

pub use crate::groq_timing::import_raw_words;

/// Produce a bounded diagnostic-only response; never return the full source
/// transcript or claim a failed parse is ready for timeline timing.
pub fn normalization_preview(result:Result<Value,String>)->Value {
    match result {
        Ok(value)=>{
            let word_count=value["cues"].as_array().map(|cues|cues.iter().map(|c|
                c["words"].as_array().map_or(0,Vec::len)).sum::<usize>()).unwrap_or(0);
            let report=value.get("normalization").cloned().unwrap_or_else(||json!({
                "originalWordCount":word_count,"overlapCount":0,"backwardTimestampCount":0,
                "invalidDurationCount":0,"outOfBoundsTimestampCount":0,
                "correctedTimestampCount":0,"maximumTimingAdjustmentMs":0,
                "remainingValidationErrors":[],"normalizationReady":true,"timelineTimingReady":true
            }));
            json!({"preview":true,"normalizationReady":true,"timelineTimingReady":true,"normalization":report})
        }
        Err(error)=>json!({"preview":true,"normalizationReady":false,"timelineTimingReady":false,
            "remainingValidationErrors":[error]})
    }
}

/// Wrap already validated cues for the existing native editable caption engine.
pub fn local_caption_artifact(transcript:&Value,source:&str,start:u64,preset:Option<&str>)->Value{
    json!({"version":1,"sourceClipId":source,"timelineStartMs":start,
        "preset":preset.unwrap_or("cuda-caption.karaoke-highlight"),"cues":transcript["cues"]})
}

#[cfg(test)]
mod import_tests {
    use super::*;
    #[test]
    fn raw_verbose_words_import_with_overlap_without_upload(){
        let raw=json!({"duration":2.0,"words":[{"word":"Hello","start":0.0,"end":0.8},
            {"word":"world.","start":0.32,"end":1.2}]});
        let imported=import_transcript(&raw,2000).unwrap();
        assert_eq!(imported["cues"][0]["words"][1]["startMs"],560);
        assert_eq!(imported["cues"][0]["words"][1]["endMs"],1200);
        assert!(import_transcript(&raw,1000).is_err());
        assert!(import_transcript(&json!({"words":[{"word":"A","start":0.0,"end":1.0},{"word":"B","start":0.1,"end":1.2}]}),2000).is_ok());
        assert!(import_transcript(&json!({"words":[{"word":"A","start":0.0,"end":10.0}]}),2000).is_err());
    }
    #[test]
    fn portable_caption_import_is_bounded_and_strips_unneeded_metadata(){
        let value=json!({"version":1,"projectName":"other","durationMs":2000,
            "timeBase":"source-clip-playback-ms","extra":"ignored",
            "cues":[{"startMs":0,"endMs":500,"text":"Hello",
            "words":[{"text":"Hello","startMs":0,"endMs":500}]}]});
        let imported=import_transcript(&value,2000).unwrap();
        assert_eq!(imported["cues"][0]["text"],"Hello");
        assert!(imported.get("projectName").is_none());
        assert!(import_transcript(&value,1000).is_err());
        let mut bad=value;
        bad["cues"][0]["words"][0]["endMs"]=json!(501);
        assert!(import_transcript(&bad,2000).is_err());
    }
}

const CACHE_FILE:&str="groq-transcript.json";
const MAX_RESPONSE:u64=16*1024*1024;
const CHUNK_SECONDS:f64=600.0;

#[derive(Clone,Debug)]
pub struct Request {
    pub path:String,
    pub project_dir:PathBuf,
    pub source_id:String,
    pub source_start:f64,
    pub duration:f64,
    pub speed:f64,
    pub audio_stream:Option<u32>,
    pub language:Option<String>,
}

fn validate_key(key:&str)->Result<(),String>{
    if key.starts_with("gsk_") && key.len()>=12 && key.len()<=512 && key.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'_') {Ok(())}
    else {Err("Enter a valid Groq API key".into())}
}

/// The Windows OS credential vault is scoped to the logged-in user. Other
/// platforms can use GROQ_API_KEY without saving any plaintext secret.
pub fn save_key(key:&str)->Result<(),String>{
    validate_key(key)?;
    #[cfg(windows)] { return credential::write(key); }
    #[cfg(not(windows))] { Err("Set GROQ_API_KEY in the environment on this platform".into()) }
}
fn key()->Result<String,String>{
    #[cfg(windows)]
    if let Some(value)=credential::read() { validate_key(&value)?;return Ok(value); }
    let value=std::env::var("GROQ_API_KEY").map_err(|_|"Configure Groq API key in Home > Settings > Transcriber".to_owned())?;
    validate_key(&value)?;
    Ok(value)
}
pub fn configured()->bool{key().is_ok()}

fn agent()->ureq::Agent {
    ureq::AgentBuilder::new().redirects(0).timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(120)).timeout_write(Duration::from_secs(120)).build()
}
fn http_error(error:ureq::Error)->String{
    match error {
        ureq::Error::Status(401|403,_)=>"Groq authentication or permission failed".into(),
        ureq::Error::Status(413,_)=>"Groq audio upload exceeds the provider limit".into(),
        ureq::Error::Status(429,_)=>"Groq rate limit reached; try again later".into(),
        ureq::Error::Status(code,_)=>format!("Groq returned HTTP {code}"),
        _=>"Groq connection failed or timed out".into(),
    }
}
pub fn test_connection()->Result<(),String>{
    let key=key()?;
    let response=agent().get("https://api.groq.com/openai/v1/models")
        .set("Authorization",&format!("Bearer {key}")).call().map_err(http_error)?;
    let models:Value=serde_json::from_reader(response.into_reader().take(MAX_RESPONSE)).map_err(|_|"Invalid Groq model response")?;
    if models["data"].as_array().is_some_and(|rows| rows.iter().any(|m|m["id"].as_str()==Some(MODEL))) {Ok(())}
    else {Err("Groq transcription model is unavailable for this key".into())}
}
fn cancelled(cancel:&AtomicBool)->Result<(),String>{
    if cancel.load(Ordering::Relaxed){Err("Groq transcription cancelled".into())}else{Ok(())}
}
fn wav(samples:&[f32])->Result<Vec<u8>,String>{
    let length=u32::try_from(samples.len().checked_mul(2).ok_or("Audio too large")?).map_err(|_|"Audio too large")?;
    if length>20_000_000{return Err("Audio chunk exceeds size limit".into());}
    let mut data=Vec::with_capacity(length as usize+44);
    data.extend_from_slice(b"RIFF");data.extend_from_slice(&(length+36).to_le_bytes());data.extend_from_slice(b"WAVEfmt ");
    data.extend_from_slice(&16u32.to_le_bytes());data.extend_from_slice(&1u16.to_le_bytes());data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&16_000u32.to_le_bytes());data.extend_from_slice(&32_000u32.to_le_bytes());data.extend_from_slice(&2u16.to_le_bytes());data.extend_from_slice(&16u16.to_le_bytes());
    data.extend_from_slice(b"data");data.extend_from_slice(&length.to_le_bytes());
    for &s in samples { data.extend_from_slice(&((s.clamp(-1.0,1.0)*32767.0).round() as i16).to_le_bytes()); }
    Ok(data)
}
fn upload(audio:&[u8],language:Option<&str>,key:&str)->Result<Value,String>{
    let boundary=format!("concat-groq-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    let mut body=Vec::with_capacity(audio.len()+1024);
    for (name,value) in [("model",MODEL),("response_format","verbose_json"),("timestamp_granularities[]","word")]{
        write!(&mut body,"--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").map_err(|_|"Could not create Groq request")?;
    }
    if let Some(language)=language{
        write!(&mut body,"--{boundary}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\n{language}\r\n").map_err(|_|"Could not create Groq request")?;
    }
    write!(&mut body,"--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"narration.wav\"\r\nContent-Type: audio/wav\r\n\r\n").map_err(|_|"Could not create Groq request")?;
    body.extend_from_slice(audio);
    write!(&mut body,"\r\n--{boundary}--\r\n").map_err(|_|"Could not create Groq request")?;
    let response=agent().post("https://api.groq.com/openai/v1/audio/transcriptions")
        .set("Authorization",&format!("Bearer {key}")).set("Content-Type",&format!("multipart/form-data; boundary={boundary}"))
        .send_bytes(&body).map_err(http_error)?;
    serde_json::from_reader(response.into_reader().take(MAX_RESPONSE)).map_err(|_|"Invalid Groq transcription response".into())
}

fn read_cache(path:&Path,identity:&Value,limit:u64)->Option<Value>{
    let meta=fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len()>MAX_RESPONSE{return None;}
    let value:Value=serde_json::from_reader(fs::File::open(path).ok()?).ok()?;
    let fields=identity.as_object()?;
    if fields.iter().all(|(k,v)|value.get(k)==Some(v)) && valid_transcript(&value["transcript"],limit) {Some(value["transcript"].clone())}else{None}
}
fn write_cache(path:&Path,identity:Value,transcript:&Value)->Result<(),String>{
    let mut value=identity;
    value["transcript"]=transcript.clone();
    let data=serde_json::to_vec(&value).map_err(|_|"Could not encode Groq transcript")?;
    if data.len() as u64>MAX_RESPONSE{return Err("Groq transcript cache exceeds limit".into());}
    let pending=path.with_extension(format!("pending-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()));
    let result=(||->Result<(),String>{
        let mut file=fs::OpenOptions::new().write(true).create_new(true).open(&pending).map_err(|_|"Could not create transcript cache")?;
        file.write_all(&data).map_err(|_|"Could not write transcript cache")?;
        file.sync_all().map_err(|_|"Could not sync transcript cache")?;
        drop(file);
        fs::rename(&pending,path).map_err(|_|"Could not publish transcript cache".into())
    })();
    if result.is_err(){let _=fs::remove_file(pending);}
    result
}

pub fn transcribe(request:&Request,cancel:&AtomicBool,mut progress:impl FnMut(JobStage))->Result<Value,String>{
    let window=request.duration*request.speed;
    if !request.source_start.is_finite()||request.source_start<0.0||!request.duration.is_finite()||request.duration<=0.0||request.duration>14400.0
        ||!request.speed.is_finite()||request.speed<0.01||request.speed>100.0||!window.is_finite()||window>14400.0
        ||request.language.as_deref().is_some_and(|s|!(2..=3).contains(&s.len())||!s.bytes().all(|b|b.is_ascii_lowercase())) {
        return Err("Invalid narration window or language".into());
    }
    let limit=(request.duration*1000.0).round() as u64;
    progress(JobStage::Reading);
    cancelled(cancel)?;
    let sha=concat_host::models::sha256(Path::new(&request.path))?;
    let identity=json!({"version":1,"model":MODEL,"sourceClipId":request.source_id,"sha256":sha,"sourceStart":request.source_start,"duration":request.duration,"speed":request.speed,"audioStream":request.audio_stream,"language":request.language});
    let cache=request.project_dir.join(CACHE_FILE);
    if let Some(transcript)=read_cache(&cache,&identity,limit){cancelled(cancel)?;return Ok(transcript);}
    let key=key()?;
    let mut offset=0.0;
    let mut words=Vec::new();
    while offset<window{
        cancelled(cancel)?;
        let length=(window-offset).min(CHUNK_SECONDS);
        progress(JobStage::Working{done:(offset/window) as f32,next:((offset+length)/window) as f32});
        let mut decoder=AudioDecoder::open(&request.path,&AudioOptions{
            start:Some(request.source_start+offset),duration:Some(length),filters:Vec::new(),rate:16_000,channels:1,
            format:SampleFormat::F32,stream:request.audio_stream.map(|n|n as usize),
        }).map_err(|_|"Could not decode narration audio")?;
        let samples=decoder.collect_f32().map_err(|_|"Could not read narration audio")?;
        if samples.is_empty(){return Err("Narration contains no audio".into());}
        let audio=wav(&samples)?;
        drop(samples);
        cancelled(cancel)?;
        let response=upload(&audio,request.language.as_deref(),&key)?;
        cancelled(cancel)?;
        append_words(&response["words"],offset,length,request.speed,limit,&mut words)?;
        offset+=length;
    }
    let transcript=make_transcript(&words)?;
    if !valid_transcript(&transcript,limit){return Err("Groq transcript failed timing validation".into());}
    cancelled(cancel)?;
    if concat_host::models::sha256(Path::new(&request.path))?!=sha{return Err("Narration changed during transcription".into());}
    write_cache(&cache,identity,&transcript)?;
    Ok(transcript)
}

#[cfg(windows)]
mod credential{
    use std::{ffi::c_void,ptr};
    type Wide=*mut u16;
    #[repr(C)]
    struct Credential{
        flags:u32,kind:u32,target:Wide,comment:Wide,last_written:[u32;2],blob_size:u32,blob:*mut u8,persist:u32,attribute_count:u32,attributes:*mut c_void,target_alias:Wide,user:Wide,
    }
    #[link(name="advapi32")]
    unsafe extern "system"{
        fn CredWriteW(credential:*const Credential,flags:u32)->i32;
        fn CredReadW(target:*const u16,kind:u32,flags:u32,credential:*mut *mut Credential)->i32;
        fn CredFree(buffer:*mut c_void);
    }
    fn target()->Vec<u16>{"app.concat.editor/Groq".encode_utf16().chain(std::iter::once(0)).collect()}
    pub(super) fn write(key:&str)->Result<(),String>{
        let mut name=target();
        let mut user:Vec<u16>="Groq".encode_utf16().chain(std::iter::once(0)).collect();
        let mut bytes=key.as_bytes().to_vec();
        let credential=Credential{flags:0,kind:1,target:name.as_mut_ptr(),comment:ptr::null_mut(),last_written:[0;2],blob_size:bytes.len() as u32,blob:bytes.as_mut_ptr(),persist:2,attribute_count:0,attributes:ptr::null_mut(),target_alias:ptr::null_mut(),user:user.as_mut_ptr()};
        // All backing buffers remain valid for the synchronous WinCred call.
        let ok=unsafe{CredWriteW(&credential,0)};
        bytes.fill(0);
        if ok!=0{Ok(())}else{Err("Windows Credential Manager could not save Groq key".into())}
    }
    pub(super) fn read()->Option<String>{
        let mut raw: *mut Credential=ptr::null_mut();
        let target=target();
        // CredReadW owns the allocation until CredFree. Copy only a bounded blob.
        if unsafe{CredReadW(target.as_ptr(),1,0,&mut raw)}==0||raw.is_null(){return None;}
        let result=unsafe{
            let c=&*raw;
            let value=if c.blob_size>0&&c.blob_size<=512&&!c.blob.is_null(){
                std::str::from_utf8(std::slice::from_raw_parts(c.blob,c.blob_size as usize)).ok().map(str::to_owned)
            }else{None};
            CredFree(raw.cast());
            value
        };
        result
    }
}
