// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded, text-only narration response. The caller validates source identity.
use serde_json::{Value,json};

pub fn page(transcript:&Value,offset:usize,limit:usize,include_words:bool)->Result<Value,String> {
    if !(1..=100).contains(&limit) || offset>20_000 {
        return Err("Narration page bounds are invalid".into());
    }
    let cues=transcript["cues"].as_array().ok_or("No narration transcript")?;
    if cues.is_empty() || cues.len()>20_000 {
        return Err("Invalid narration cue count".into());
    }
    let rows:Vec<_>=cues.iter().skip(offset).take(limit).map(|cue| {
        let mut item=json!({"startMs":cue["startMs"],"endMs":cue["endMs"],"text":cue["text"]});
        if include_words {item["words"]=cue["words"].clone();}
        item
    }).collect();
    let next=offset.saturating_add(rows.len());
    Ok(json!({"totalCues":cues.len(),"offset":offset,"nextOffset":if next<cues.len(){Some(next)}else{None},"cues":rows,"timeBase":"source-clip-playback-ms"}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pagination_and_word_opt_in() {
        let cue=json!({"startMs":0,"endMs":500,"text":"Hello","words":[{"text":"Hello","startMs":0,"endMs":500}]});
        let input=json!({"version":1,"cues":[cue.clone(),cue.clone(),cue]});
        let p=page(&input,0,2,false).unwrap();
        assert_eq!(p["nextOffset"],2);
        assert_eq!(p["totalCues"],3);
        assert!(p["cues"][0].get("words").is_none());
        let p=page(&input,2,2,true).unwrap();
        assert_eq!(p["nextOffset"],Value::Null);
        assert_eq!(p["cues"][0]["words"][0]["text"],"Hello");
    }
    #[test]
    fn invalid_page_and_end_of_transcript() {
        let input=json!({"cues":[{"text":"x","startMs":0,"endMs":5}]});
        assert!(page(&input,0,101,false).is_err());
        assert!(page(&input,20_001,1,false).is_err());
        assert_eq!(page(&input,1,1,false).unwrap()["cues"],json!([]));
    }
}
