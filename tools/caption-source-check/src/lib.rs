//! Exercise production Groq parsing, caches and editable captions without native
//! ASR/FFmpeg libraries, credentials, uploads, or a desktop window.
extern crate self as concat_host;
extern crate self as concat_media;
#[derive(Clone, Copy)]
pub enum JobStage { Reading, Working { done:f32, next:f32 } }
pub enum SampleFormat { F32 }
pub struct AudioOptions { pub start:Option<f64>, pub duration:Option<f64>, pub filters:Vec<String>, pub rate:u32, pub channels:u32, pub format:SampleFormat, pub stream:Option<usize> }
pub struct AudioDecoder;
impl AudioDecoder {
    pub fn open(_: &str,_:&AudioOptions)->Result<Self,String>{Err("Native audio decoding disabled in caption source tests".into())}
    pub fn collect_f32(&mut self)->Result<Vec<f32>,String>{unreachable!("no decoder in source tests")}
}
pub mod models {
    pub fn sha256(path:&std::path::Path)->Result<String,String>{
        use sha2::{Digest,Sha256};
        std::fs::read(path).map(|bytes|format!("{:x}",Sha256::digest(bytes))).map_err(|e|e.to_string())
    }
}
#[path="../../../upstream/src/crates/concat-speech/src/groq_timing.rs"]
pub mod groq_timing;
#[path="../../../upstream/src/crates/concat-speech/src/groq.rs"]
pub mod groq;

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::{Command, model::{Clip,ClipKind,Project}};
    use serde_json::json;
    #[test]
    fn phrase_fallback_places_trimmed_speed_adjusted_captions_and_replaces_only_its_source(){
        let raw=json!({"segments":[{"start":1.0,"end":2.0,"text":"First phrase"},{"start":3.0,"end":4.0,"text":"Second phrase"}]});
        let transcript=groq_timing::import_transcript_for_clip(&raw,Some(5.0),1.0,2.0,2.0).unwrap();
        assert_eq!(transcript["cues"][0]["startMs"],0);
        assert_eq!(transcript["cues"][0]["endMs"],500);
        assert_eq!(transcript["cues"][1]["startMs"],1000);
        let artifact=groq::local_caption_artifact(&transcript,"voice1",10_000,Some("cuda-caption.preset-1-purple-word")).unwrap();
        let parsed:concat_project::gpu_captions::Artifact=serde_json::from_value(artifact.clone()).unwrap();
        let commands=parsed.commands().unwrap();
        let Command::AddTextClip{start,duration,style:Some(style),..}=&commands[1] else {panic!("native caption")};
        assert_eq!(*start,11.0);assert_eq!(*duration,Some(0.5));
        assert!(!style.karaoke);assert!(style.karaoke_words.is_empty());
        let mut project=Project::new();
        let track=project.active().tracks[0].id.clone();
        let mut source=Clip::blank("voice1",&track,ClipKind::Audio,"voice",10.0,2.0);
        source.source_start=1.0;source.speed=2.0;source.media_id="audio1".into();
        project.media.push(serde_json::from_value(json!({"id":"audio1","path":"voice.mp3","kind":"audio","duration":5.0,"hasAudio":true})).unwrap());
        project.active_mut().clips.push(source.into());
        project.extra.insert("captionPreset".into(),json!({"presetId":"cuda-caption.classic-subtitle","wordGroup":{"min":2,"max":4}}));
        let mut editor=concat_project::Editor::from_document(&concat_project::to_document(&concat_project::DocumentSettings{name:"captions".into(),width:1920,height:1080,rate_num:30,rate_den:1},&project)).unwrap();
        editor.apply(Command::ImportGpuCaptions{artifact:artifact.clone()}).unwrap();
        editor.apply(Command::ImportGpuCaptions{artifact}).unwrap();
        assert_eq!(editor.project().active().clips.iter().filter(|c|c.extra.get("gpuCaptionSource")==Some(&json!("voice1"))).count(),2);
    }
}

#[path="../../../upstream/src/crates/concat/src/panes/caption_batch.rs"]
mod caption_batch;
