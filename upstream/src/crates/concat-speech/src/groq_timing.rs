// SPDX-License-Identifier: AGPL-3.0-or-later
//! Convert provider word timestamps to the existing GPU transcript contract.
use serde_json::{Value, json};

pub fn append_words(
    words: &Value, offset: f64, window: f64, speed: f64,
    limit: u64, output: &mut Vec<Value>,
) -> Result<(), String> {
    let words = words.as_array().ok_or("Groq did not return word timestamps")?;
    if !offset.is_finite() || offset < 0.0 || !window.is_finite() || window <= 0.0
        || !speed.is_finite() || speed <= 0.0 || words.len() > 100_000 {
        return Err("Invalid Groq word timing context".into());
    }
    let mut previous = output.last().and_then(|word| word["endMs"].as_u64()).unwrap_or(0);
    for word in words {
        let text = word["word"].as_str().ok_or("Groq word text missing")?.trim();
        let start = word["start"].as_f64().ok_or("Groq word start missing")?;
        let end = word["end"].as_f64().ok_or("Groq word end missing")?;
        if text.is_empty() || text.len() > 1024 || !start.is_finite() || !end.is_finite()
            || start < 0.0 || end <= start || end > window + 0.05 {
            return Err("Invalid Groq word timestamp".into());
        }
        let raw_start = ((offset + start) / speed * 1000.0).round() as u64;
        let last = (((offset + end.min(window)) / speed * 1000.0).round() as u64).min(limit);
        // Whisper can return a tiny overlap at a word boundary. Shorten only
        // the overlapping head; never invent a duration or shift later words.
        let first = raw_start.max(previous);
        if last <= first || raw_start.saturating_add(250) < previous {
            return Err("Groq returned overlapping or unrepresentable word timing".into());
        }
        output.push(json!({"text":text,"startMs":first,"endMs":last}));
        previous = last;
        if output.len() > 100_000 { return Err("Too many Groq words".into()); }
    }
    Ok(())
}

pub fn make_transcript(words: &[Value]) -> Result<Value, String> {
    if words.is_empty() { return Err("No speech returned by Groq".into()); }
    let mut cues = Vec::new();
    let mut group: Vec<Value> = Vec::new();
    for word in words {
        let split = group.last().is_some_and(|last| {
            group.len() >= 8
                || word["startMs"].as_u64().unwrap_or(0).saturating_sub(last["endMs"].as_u64().unwrap_or(0)) > 500
                || last["text"].as_str().is_some_and(|s| s.ends_with('.') || s.ends_with('!') || s.ends_with('?'))
        });
        if split { cues.push(cue(&group)); group.clear(); }
        group.push(word.clone());
    }
    if !group.is_empty() { cues.push(cue(&group)); }
    if cues.len() > 20_000 { return Err("Too many Groq caption cues".into()); }
    Ok(json!({"version":1,"timing":"provided-word-timestamps","cues":cues}))
}

fn cue(words: &[Value]) -> Value {
    let text = words.iter().map(|w| w["text"].as_str().unwrap_or("")).collect::<Vec<_>>().join(" ");
    json!({"startMs":words[0]["startMs"],"endMs":words[words.len()-1]["endMs"],"text":text,"words":words})
}

pub fn valid_transcript(value: &Value, limit: u64) -> bool {
    let Some(cues) = value["cues"].as_array() else { return false; };
    if value["version"].as_u64()!=Some(1) || cues.is_empty() || cues.len()>20_000 { return false; }
    let mut prev=0;
    for cue in cues {
        let (Some(start),Some(end),Some(text),Some(words))=(cue["startMs"].as_u64(),cue["endMs"].as_u64(),cue["text"].as_str(),cue["words"].as_array()) else {return false;};
        if start<prev || end<=start || end>limit || text.trim().is_empty() || text.len()>8192 || words.is_empty() || words.len()>10_000 {return false;}
        let mut word_end=start;
        for word in words {
            let (Some(a),Some(b),Some(t))=(word["startMs"].as_u64(),word["endMs"].as_u64(),word["text"].as_str()) else {return false;};
            if a<word_end || b<=a || b>end || t.trim().is_empty() || t.len()>1024 {return false;}
            word_end=b;
        }
        prev=end;
    }
    true
}

/// Raw verbose ASR JSON: word timings are seconds from the original,
/// untrimmed audio. Normalize only overlapping starts, never invent words
/// or extend their end. Allow one frame of duration rounding.
pub fn import_raw_words(value:&Value,limit:u64)->Result<Value,String>{
    if limit==0 || limit>14_400_000 {return Err("Invalid narration duration".into());}
    if let Some(duration)=value.get("duration") {
        let seconds=duration.as_f64().filter(|v|v.is_finite()&&*v>0.0)
            .ok_or("Invalid raw narration duration")?;
        if (seconds*1000.0-limit as f64).abs()>50.0 {
            return Err("Raw JSON duration does not match selected narration".into());
        }
    }
    let raw=value["words"].as_array().filter(|w|!w.is_empty()&&w.len()<=100_000)
        .ok_or("Raw narration requires actual word timestamps")?;
    let mut words=Vec::with_capacity(raw.len());
    let mut previous=0u64;
    for word in raw {
        let text=word["word"].as_str().or_else(||word["text"].as_str())
            .map(str::trim).filter(|t|!t.is_empty()&&t.len()<=1024).ok_or("Missing word text")?;
        let start=word["start"].as_f64().filter(|v|v.is_finite()&&*v>=0.0).ok_or("Invalid word start")?;
        let end=word["end"].as_f64().filter(|v|v.is_finite()&&*v>start&&*v*1000.0<=limit as f64+50.0).ok_or("Invalid word end")?;
        let raw_start=(start*1000.0).round() as u64;
        let a=raw_start.max(previous);
        let z=((end*1000.0).round() as u64).min(limit);
        if raw_start.saturating_add(500)<previous||z<=a{return Err("Raw word timing overlaps excessively or has no remaining duration".into());}
        words.push(json!({"text":text,"startMs":a,"endMs":z}));
        previous=z;
    }
    let mut transcript=make_transcript(&words)?;
    transcript["timing"]=json!("imported-word-timestamps");
    if !valid_transcript(&transcript,limit){return Err("Invalid normalized word timings".into());}
    Ok(transcript)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn real_words_offset_speed_and_overlap() {
        let mut words=vec![];
        append_words(&json!([{"word":"Hello","start":0.0,"end":0.6},{"word":"world.","start":0.55,"end":1.0}]),2.0,2.0,2.0,2000,&mut words).unwrap();
        assert_eq!(words[0]["startMs"],1000);
        assert_eq!(words[1]["startMs"],1300);
        let t=make_transcript(&words).unwrap();
        assert!(valid_transcript(&t,2000));
        assert_eq!(t["cues"][0]["text"],"Hello world.");
        assert_eq!(t["cues"][0]["endMs"],1500);
    }
    #[test]
    fn invalid_or_missing_word_timing_is_never_invented() {
        assert!(append_words(&json!(null),0.0,2.0,1.0,2000,&mut vec![]).is_err());
        assert!(append_words(&json!([{"word":"x","start":1.0,"end":1.0}]),0.0,2.0,1.0,2000,&mut vec![]).is_err());
        assert!(!valid_transcript(&json!({"version":1,"cues":[{"startMs":0,"endMs":500,"text":"x","words":[]}]}),2000));
    }
    #[test]
    fn rejects_words_outside_source_or_overlapping() {
        assert!(!valid_transcript(&json!({"version":1,"cues":[{"startMs":0,"endMs":500,"text":"x","words":[{"text":"x","startMs":0,"endMs":501}]}]}),2000));
        let mut words=vec![];
        assert!(append_words(&json!([{"word":"x","start":0.0,"end":0.9},{"word":"y","start":0.1,"end":0.8}]),0.0,2.0,1.0,2000,&mut words).is_err());
    }
}
