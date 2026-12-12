// SPDX-License-Identifier: AGPL-3.0-or-later
//! Convert provider word timestamps to the existing GPU transcript contract.
use serde_json::{Value, json};

/// Parse and validate the entire narration without an API call or cache write.
/// Segment-only narration supports phrase captions; never synthesize word timing.
/// The chosen narration clip's playback duration is the authoritative bound.
pub fn import_transcript(value:&Value,limit:u64)->Result<Value,String>{
    if limit==0 {return Err("Invalid narration duration".into());}
    if value["timeBase"].is_null() {
        if value.get("words").is_some() {
            let imported=import_raw_words(value,limit)?;
            if let Some(segments)=value.get("segments").or_else(||value.get("cues")).or_else(||value.get("sourceSegments")) {
                import_segments(segments,limit)?;
            }
            return Ok(imported);
        }
        return import_segments(value,limit);
    }
    if value["timeBase"].as_str()!=Some("source-clip-playback-ms")
        || value["durationMs"].as_u64()!=Some(limit) {
        return Err("Narration JSON does not match the selected narration duration".into());
    }
    if value["timing"]=="segment-timestamps" {
        return import_segments(value,limit);
    }
    if limit>14_400_000 || !valid_transcript(value,limit) {
        return Err("Invalid caption JSON or timing does not match the selected narration duration".into());
    }
    let cues:Vec<_>=value["cues"].as_array().ok_or("Missing cues")?.iter().map(|cue|{
        let words:Vec<_>=cue["words"].as_array().expect("validated words").iter()
            .map(|word|json!({"text":word["text"],"startMs":word["startMs"],"endMs":word["endMs"]})).collect();
        json!({"startMs":cue["startMs"],"endMs":cue["endMs"],"text":cue["text"],"words":words})
    }).collect();
    let mut imported=json!({"version":1,"timing":"imported-word-timestamps","cues":cues});
    // Preserve report and original segment metadata from generated sidecars.
    if let Some(segments)=value.get("sourceSegments") {
        import_segments(segments,limit)?;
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

/// Raw provider timestamps belong to the original media clock, while portable
/// caption JSON belongs to the exact clip playback clock. Validate before
/// projecting; never stretch the full transcript to fit a trimmed clip.
pub fn import_transcript_for_clip(value:&Value,media_duration:Option<f64>,
    source_start:f64,playback_duration:f64,speed:f64)->Result<Value,String>{
    if !source_start.is_finite() || source_start<0.0 || !playback_duration.is_finite()
        || playback_duration<=0.0 || playback_duration>14400.0
        || !speed.is_finite() || !(0.01..=100.0).contains(&speed) {
        return Err("Invalid narration playback window".into());
    }
    let limit=(playback_duration*1000.0).round() as u64;
    if limit==0 {return Err("Invalid narration duration".into());}
    if !value["timeBase"].is_null(){return import_transcript(value,limit);}
    let original=media_duration.filter(|v|v.is_finite()&&*v>0.0&&*v<=14400.0)
        .ok_or("Original narration media duration is unavailable")?;
    let original_limit=(original*1000.0).round() as u64;
    let window_end=source_start+playback_duration*speed;
    if !window_end.is_finite() || window_end>original+0.05 || source_start>=original {
        return Err("Narration playback window exceeds original media duration".into());
    }
    let full=import_transcript(value,original_limit)?;
    if source_start==0.0 && speed==1.0 && limit==original_limit {return Ok(full);}
    let project=|a:u64,b:u64|->Result<Option<(u64,u64)>,String>{
        let start=(a as f64/1000.0).max(source_start);
        let end=(b as f64/1000.0).min(window_end);
        if end<=start{return Ok(None);}
        let x=(((start-source_start)/speed)*1000.0).round().clamp(0.0,limit as f64) as u64;
        let y=(((end-source_start)/speed)*1000.0).round().clamp(0.0,limit as f64) as u64;
        if y<=x{return Err("Narration interval cannot be represented at this playback speed".into());}
        Ok(Some((x,y)))
    };
    let cues=full["cues"].as_array().ok_or("Missing validated narration cues")?;
    let mut mapped=if full["timing"]=="segment-timestamps" {
        let mut segments=Vec::new();
        for cue in cues {
            if let Some((a,b))=project(cue["startMs"].as_u64().ok_or("Missing segment start")?,
                cue["endMs"].as_u64().ok_or("Missing segment end")?)? {
                segments.push(json!({"startMs":a,"endMs":b,"text":cue["text"]}));
            }
        }
        import_segments(&json!(segments),limit)?
    }else{
        let mut words=Vec::new();
        for cue in cues {
            for word in cue["words"].as_array().ok_or("Missing validated words")? {
                if let Some((a,b))=project(word["startMs"].as_u64().ok_or("Missing word start")?,
                    word["endMs"].as_u64().ok_or("Missing word end")?)? {
                    words.push(json!({"text":word["text"],"startMs":a,"endMs":b}));
                }
            }
        }
        let mut transcript=make_transcript(&words)?;
        transcript["timing"]=json!("imported-word-timestamps");
        if !valid_transcript(&transcript,limit){return Err("Invalid projected narration timings".into());}
        transcript
    };
    if let Some(report)=full.get("normalization"){mapped["normalization"]=report.clone();}
    // Source segments use original-media time, so do not attach them to a
    // playback-clock portable export.
    Ok(mapped)
}

/// Project a complete narration transcript onto one source-time window.
/// This is used by C Builder when supporting clips split a narration into parts.
pub fn import_transcript_window(value:&Value,original_duration:f64,source_start:f64,
    playback_duration:f64,speed:f64)->Result<Value,String>{
    if !original_duration.is_finite()||original_duration<=0.0||original_duration>14400.0
        ||!source_start.is_finite()||source_start<0.0||!playback_duration.is_finite()
        ||playback_duration<=0.0||playback_duration>14400.0
        ||!speed.is_finite()||!(0.01..=100.0).contains(&speed){
        return Err("Invalid narration source window".into());
    }
    let original_limit=(original_duration*1000.0).round() as u64;
    let full=import_transcript(value,original_limit)?;
    project_full_transcript(full,original_duration,source_start,playback_duration,speed)
}
fn project_full_transcript(full:Value,original_duration:f64,source_start:f64,
    playback_duration:f64,speed:f64)->Result<Value,String>{
    let limit=(playback_duration*1000.0).round() as u64;
    if limit==0{return Err("Invalid narration duration".into());}
    let window_end=source_start+playback_duration*speed;
    if !window_end.is_finite()||window_end>original_duration+0.05||source_start>=original_duration{
        return Err("Narration playback window exceeds original media duration".into());
    }
    if source_start==0.0&&speed==1.0&&limit==(original_duration*1000.0).round() as u64{return Ok(full);}
    let project=|a:u64,b:u64|->Result<Option<(u64,u64)>,String>{
        let start=(a as f64/1000.0).max(source_start);
        let end=(b as f64/1000.0).min(window_end);
        if end<=start{return Ok(None);}
        let x=(((start-source_start)/speed)*1000.0).round().clamp(0.0,limit as f64) as u64;
        let y=(((end-source_start)/speed)*1000.0).round().clamp(0.0,limit as f64) as u64;
        if y<=x{return Err("Narration interval cannot be represented at this playback speed".into());}
        Ok(Some((x,y)))
    };
    let cues=full["cues"].as_array().ok_or("Missing validated narration cues")?;
    let mut mapped=if full["timing"]=="segment-timestamps"{
        let mut segments=Vec::new();
        for cue in cues{
            if let Some((a,b))=project(cue["startMs"].as_u64().ok_or("Missing segment start")?,
                cue["endMs"].as_u64().ok_or("Missing segment end")?)?{
                segments.push(json!({"startMs":a,"endMs":b,"text":cue["text"]}));
            }
        }
        if segments.is_empty(){json!({"version":1,"timing":"segment-timestamps","cues":[]})}
        else{import_segments(&json!(segments),limit)?}
    }else{
        let mut words=Vec::new();
        for cue in cues{
            for word in cue["words"].as_array().ok_or("Missing validated words")?{
                if let Some((a,b))=project(word["startMs"].as_u64().ok_or("Missing word start")?,
                    word["endMs"].as_u64().ok_or("Missing word end")?)?{
                    words.push(json!({"text":word["text"],"startMs":a,"endMs":b}));
                }
            }
        }
        if words.is_empty(){json!({"version":1,"timing":"imported-word-timestamps","cues":[]})}
        else{
            let mut transcript=make_transcript(&words)?;
            transcript["timing"]=json!("imported-word-timestamps");
            if !valid_transcript(&transcript,limit){return Err("Invalid projected narration timings".into());}
            transcript
        }
    };
    if let Some(report)=full.get("normalization"){mapped["normalization"]=report.clone();}
    mapped["timeBase"]=json!("source-clip-playback-ms");mapped["durationMs"]=json!(limit);
    Ok(mapped)
}

#[cfg(test)]
mod clip_import_tests {
    use super::*;
    #[test]
    fn original_clock_trim_split_and_speed() {
        let raw=json!({"duration":10.0,"words":[
            {"word":"before","start":0.0,"end":1.0},
            {"word":"inside","start":3.0,"end":4.0},
            {"word":"edge","start":5.5,"end":7.0},
            {"word":"after","start":8.0,"end":9.0}]});
        let before=raw.clone();
        let t=import_transcript_for_clip(&raw,Some(10.0),2.0,2.0,2.0).unwrap();
        let words:Vec<_>=t["cues"].as_array().unwrap().iter()
            .flat_map(|c|c["words"].as_array().unwrap().iter()).collect();
        assert_eq!(words.len(),2);
        assert_eq!(words[0]["startMs"],500);
        assert_eq!(words[0]["endMs"],1000);
        assert_eq!(words[1]["startMs"],1750);
        assert_eq!(words[1]["endMs"],2000);
        assert!(valid_transcript(&t,2000));
        assert_eq!(raw,before);
        assert!(import_transcript_for_clip(&raw,Some(9.0),2.0,2.0,2.0).is_err());
        assert!(import_transcript_for_clip(&raw,Some(10.0),9.0,2.0,1.0).is_err());
    }
    #[test]
    fn trim_from_zero_uses_full_media_duration() {
        let raw=json!({"duration":1091.474,"words":[
            {"word":"opening","start":0.22,"end":0.32},
            {"word":"ending","start":1090.6655,"end":1091.474}]});
        let t=import_transcript_for_clip(&raw,Some(1091.496),0.0,31.6932,1.0).unwrap();
        assert_eq!(t["cues"][0]["text"],"opening");
        assert!(valid_transcript(&t,31693));
    }
}

/// Timed phrases from a shared narration sidecar; never invent word timing.
/// Phrase-only timing supports regular subtitles without karaoke alignment.
fn import_segments(value:&Value,duration:u64)->Result<Value,String>{
    let rows=value.get("segments").and_then(Value::as_array)
        .or_else(||value.get("cues").and_then(Value::as_array))
        .or_else(||value.get("sourceSegments").and_then(Value::as_array))
        .or_else(||value.as_array()).ok_or("No timed narration segments")?;
    if rows.is_empty()||rows.len()>1_000_000{return Err("Invalid segment count".into());}
    let mut cues=Vec::new();
    let mut prev=0;
    for row in rows {
        let ms=|seconds:&str,millis:&str|->Option<u64>{
            if let Some(value)=row.get(millis){
                let value=value.as_f64()?;
                return (value.is_finite()&&value>=0.0&&value<=duration as f64+0.5)
                    .then(||value.round().min(duration as f64) as u64);
            }
            let seconds_name=format!("{seconds}Seconds");
            let s=row.get(&seconds_name).or_else(||row.get(seconds))?.as_f64()?;
            (s.is_finite()&&s>=0.0&&s*1000.0<=duration as f64+0.5).then(||(s*1000.0).round() as u64)
        };
        let start=ms("start","startMs").ok_or("Missing segment start")?;
        let end=ms("end","endMs").ok_or("Missing segment end")?;
        let text=row.get("text").or_else(||row.get("caption")).or_else(||row.get("content"))
            .and_then(Value::as_str).filter(|s|!s.trim().is_empty()&&s.len()<=8192).ok_or("Invalid segment text")?;
        if start<prev||end<=start||end>duration{return Err("Invalid, unordered or out-of-range segments".into());}
        prev=end;
        cues.push(json!({"startMs":start,"endMs":end,"text":text,"words":[]}));
    }
    Ok(json!({"version":1,"timing":"segment-timestamps","cues":cues}))
}

pub fn append_words(
    words: &Value, offset: f64, window: f64, speed: f64,
    limit: u64, output: &mut Vec<Value>,
) -> Result<(), String> {
    let words = words.as_array().ok_or("Groq did not return word timestamps")?;
    if !offset.is_finite() || offset < 0.0 || !window.is_finite() || window <= 0.0
        || !speed.is_finite() || speed <= 0.0 || words.len() > 100_000 {
        return Err("Invalid Groq word timing context".into());
    }
    let mut staged = output.clone();
    for (index,word) in words.iter().enumerate() {
        let text = word["word"].as_str().ok_or("Groq word text missing")?.trim();
        let start = word["start"].as_f64().ok_or("Groq word start missing")?;
        let end = word["end"].as_f64().ok_or("Groq word end missing")?;
        if text.is_empty() || text.len() > 1024 || !start.is_finite() || !end.is_finite()
            || start < -0.05 || end < start || end > window + 0.05 {
            return Err(format!("Invalid Groq word timestamp at index {index}: start={start:.6}s end={end:.6}s window={window:.6}s (maximum boundary repair 0.050s)"));
        }
        let chunk_end = (((offset + window) / speed * 1000.0).round() as u64).min(limit);
        if start > window + 0.05 || end < 0.0 {
            return Err(format!("Invalid Groq word timestamp at index {index}: start={start:.6}s end={end:.6}s window={window:.6}s"));
        }
        let start=start.max(0.0).min(window);
        let end=end.min(window);
        let (mut first,mut last) = rounded_interval(
            (offset + start) / speed * 1000.0,
            (offset + end.min(window)) / speed * 1000.0, chunk_end);
        // Provider zero-length words retain order using at most one local ms.
        // A word at the audio endpoint can borrow the final millisecond.
        if first==last && first==chunk_end && chunk_end>0 {first-=1;last=chunk_end;}
        append_normalized(&mut staged,text,first,last,chunk_end,250)
            .map_err(|_|format!("Groq word {index} requires excessive overlap repair: start={start:.6}s end={end:.6}s window={window:.6}s"))?;
        if staged.len() > 100_000 { return Err("Too many Groq words".into()); }
    }
    *output=staged;
    Ok(())
}

/// Normalize one decoded provider chunk. Fall back only to validated phrase
/// intervals supplied by the provider; never infer per-word timing from text.
pub fn provider_chunk(response:&Value,offset:f64,window:f64,speed:f64,limit:u64)->Result<Value,String>{
    let mut words=Vec::new();
    let word_error=match append_words(&response["words"],offset,window,speed,limit,&mut words)
        .and_then(|()|make_transcript(&words)) {
        Ok(transcript) if valid_transcript(&transcript,limit)=>return Ok(transcript),
        Ok(_)=>"Groq words failed final timing validation".to_owned(),
        Err(error)=>error,
    };
    // Context must be checked even if no words were returned.
    if !offset.is_finite() || offset<0.0 || !window.is_finite() || window<=0.0
        || !speed.is_finite() || speed<=0.0 || limit==0 {
        return Err("Invalid Groq phrase timing context".into());
    }
    let mut transcript=import_segments(response,(window*1000.0).round() as u64)
        .map_err(|error|format!("{word_error}; phrase fallback unavailable: {error}"))?;
    let mut previous=0;
    for cue in transcript["cues"].as_array_mut().ok_or("Missing provider phrases")? {
        let a=((offset*1000.0+cue["startMs"].as_u64().ok_or("Missing phrase start")? as f64)/speed).round() as u64;
        let b=((offset*1000.0+cue["endMs"].as_u64().ok_or("Missing phrase end")? as f64)/speed).round() as u64;
        let b=b.min(limit);
        if a<previous || b<=a || a>=limit {return Err(format!("{word_error}; invalid projected phrase interval"));}
        cue["startMs"]=json!(a);cue["endMs"]=json!(b);previous=b;
    }
    transcript["fallbackReason"]=json!(word_error);
    Ok(transcript)
}

/// Phrase and word transcripts share the same bounded cache and placement clock.
pub fn valid_caption_transcript(value:&Value,limit:u64)->bool{
    if value["timing"]=="segment-timestamps" {
        value["version"]==1 && import_segments(value,limit).is_ok()
    }else{valid_transcript(value,limit)}
}

// Keep the public transcript in playback milliseconds. Positive sub-ms
// intervals can collapse under nearest-ms rounding; retain their enclosing
// millisecond when it exists inside the narration.
fn rounded_interval(start: f64, end: f64, limit: u64) -> (u64,u64) {
    let a = (start.round() as u64).min(limit);
    let z = (end.round() as u64).min(limit);
    if z > a { (a,z) } else {
        ((start.floor() as u64).min(limit), (end.ceil() as u64).min(limit))
    }
}

// Keep word order and the narration bound. For minor provider overlaps with
// no surviving tail, share the previous interval where possible, or reserve
// one millisecond locally. Do not ripple ordinary timings or hide large errors.
fn append_normalized(output: &mut Vec<Value>, text: &str, start: u64, end: u64,
                     limit: u64, tolerance: u64) -> Result<(), ()> {
    let previous = output.last().and_then(|w|w["endMs"].as_u64()).unwrap_or(0);
    if start.saturating_add(tolerance) < previous || start >= limit || end > limit {
        return Err(());
    }
    // At a touching boundary or an overlap of at most one centisecond,
    // prefer shortening the previous word by up to 10 ms, rather than
    // shifting the incoming word. Never collapse the previous word.
    const BOUNDARY_SLACK_MS: u64 = 10;
    if start <= previous && previous - start <= BOUNDARY_SLACK_MS && end > start
        && let Some(prior) = output.last_mut() {
            let p = prior["startMs"].as_u64().ok_or(())?;
            let shortened = previous.saturating_sub(BOUNDARY_SLACK_MS)
                .max(p.saturating_add(1));
            if shortened <= start && shortened < previous {
                prior["endMs"] = json!(shortened);
                output.push(json!({"text":text,"startMs":start,"endMs":end}));
                return Ok(());
            }
        }
    let mut a = start.max(previous);
    let mut z = end;
    if z <= a {
        if let Some(prior) = output.last_mut() {
            let p = prior["startMs"].as_u64().ok_or(())?;
            // Split a contained/identical interval without moving later words.
            // The combined original end is preserved.
            let lo = start.max(p.saturating_add(1));
            let hi = previous.saturating_sub(1);
            if end <= previous && lo <= hi {
                let desired = start.saturating_add(end.saturating_sub(start)/2);
                a = desired.clamp(lo,hi);
                z = previous;
                prior["endMs"] = json!(a);
            }
        }
        if z <= a {
            // A short run of collapsed boundaries can use a single free ms.
            // The tolerance check above bounds cumulative drift.
            if a >= limit { return Err(()); }
            z = a + 1;
        }
    }
    output.push(json!({"text":text,"startMs":a,"endMs":z}));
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
    if cues.len() > 1_000_000 { return Err("Too many Groq caption cues".into()); }
    Ok(json!({"version":1,"timing":"provided-word-timestamps","cues":cues}))
}

fn cue(words: &[Value]) -> Value {
    let text = words.iter().map(|w| w["text"].as_str().unwrap_or("")).collect::<Vec<_>>().join(" ");
    json!({"startMs":words[0]["startMs"],"endMs":words[words.len()-1]["endMs"],"text":text,"words":words})
}

pub fn valid_transcript(value: &Value, limit: u64) -> bool {
    let Some(cues) = value["cues"].as_array() else { return false; };
    if value["version"].as_u64()!=Some(1) || cues.is_empty() || cues.len()>1_000_000 { return false; }
    let mut previous_end=0;
    for cue in cues {
        let (Some(start),Some(end),Some(text),Some(words))=(cue["startMs"].as_u64(),cue["endMs"].as_u64(),cue["text"].as_str(),cue["words"].as_array()) else {return false;};
        if start<previous_end || end<=start || end>limit || text.trim().is_empty() || text.len()>8192 || words.is_empty() || words.len()>10_000 {return false;}
        let mut word_end=start;
        for word in words {
            let (Some(a),Some(b),Some(t))=(word["startMs"].as_u64(),word["endMs"].as_u64(),word["text"].as_str()) else {return false;};
            if a<word_end || b<=a || b>end || t.trim().is_empty() || t.len()>1024 {return false;}
            word_end=b;
        }
        previous_end=end;
    }
    true
}

/// Maximum individual endpoint repair for raw ASR, in milliseconds.
/// Beyond this bound the transcript needs review rather than speculative alignment.
const MAX_RAW_REPAIR_MS: f64 = 1000.0;

/// Normalize the raw endpoint sequence by bounded least-squares isotonic
/// regression. Subtract the mandatory one-ms word durations so a monotone
/// solution enforces nonoverlap and positive duration. Pool only conflicting
/// neighbors; already valid integral timings stay unchanged. O(n) space/time.
fn repair_raw_endpoints(raw: &[f64], limit: u64) -> Vec<u64> {
    struct Block { first: usize, last: usize, sum: f64, count: usize }
    let mut blocks: Vec<Block> = Vec::new();
    for (i, &v) in raw.iter().enumerate() {
        let offset = i.div_ceil(2);
        blocks.push(Block { first: i, last: i, sum: v - offset as f64, count: 1 });
        while blocks.len() > 1 {
            let n = blocks.len();
            if blocks[n-2].sum / blocks[n-2].count as f64
                <= blocks[n-1].sum / blocks[n-1].count as f64 { break; }
            let b = blocks.pop().expect("nonempty");
            let a = blocks.last_mut().expect("preceding block");
            a.last = b.last; a.sum += b.sum; a.count += b.count;
        }
    }
    let upper = (limit - (raw.len()/2) as u64) as f64;
    let mut result = vec![0; raw.len()];
    for b in blocks {
        let level = (b.sum / b.count as f64).round().clamp(0.0, upper) as u64;
        for (i, value) in result.iter_mut().enumerate().take(b.last + 1).skip(b.first) { *value = level + i.div_ceil(2) as u64; }
    }
    result
}

/// Raw verbose ASR word timestamps are seconds from the original untrimmed
/// audio. Repair numeric artifacts before strict validation. The input is
/// borrowed, never rewritten; the same deterministic result feeds every importer.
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
    if raw.len() as u64 > limit {
        return Err("Narration has insufficient milliseconds for its word count".into());
    }
    let mut endpoints=Vec::with_capacity(raw.len()*2);
    let mut texts=Vec::with_capacity(raw.len());
    let (mut overlaps,mut backwards,mut invalid,mut bounds)=(0usize,0usize,0usize,0usize);
    let mut previous: Option<(f64,f64)>=None;
    for (i,word) in raw.iter().enumerate() {
        let text=word["word"].as_str().or_else(||word["text"].as_str())
            .filter(|t|!t.trim().is_empty()&&t.len()<=1024)
            .ok_or_else(||format!("Missing or invalid word text at index {i}"))?;
        let read=|key:&str|word[key].as_f64().map(|v|v*1000.0).filter(|v|v.is_finite())
            .ok_or_else(||format!("Missing or nonfinite {key} at word index {i}"));
        let a=read("start")?; let z=read("end")?;
        if let Some((pa,pz))=previous {
            if a<pz {overlaps+=1;}
            if a<pa || z<pz {backwards+=1;}
        }
        if z<=a {invalid+=1;}
        for v in [a,z] {
            if v<0.0 || v>limit as f64 {bounds+=1;}
            if v < -MAX_RAW_REPAIR_MS || v > limit as f64 + MAX_RAW_REPAIR_MS {
                return Err(format!("Unrecoverable word {i}: timestamp {v} ms outside audio repair bound"));
            }
        }
        previous=Some((a,z));
        endpoints.extend([a,z]); texts.push(text);
    }
    let repaired=repair_raw_endpoints(&endpoints,limit);
    let mut max_adjustment=0.0f64;
    let mut corrected=0usize;
    for (i,(&before,&after)) in endpoints.iter().zip(&repaired).enumerate() {
        let delta=(before-after as f64).abs();
        max_adjustment=max_adjustment.max(delta);
        if delta>0.000001 {corrected+=1;}
        if delta>MAX_RAW_REPAIR_MS {
            return Err(format!("Unrecoverable word {}: requires {:.3} ms timing adjustment (maximum {} ms); overlaps={overlaps}, backward={backwards}, invalidDuration={invalid}, outOfBounds={bounds}",i/2,delta,MAX_RAW_REPAIR_MS));
        }
    }
    let words:Vec<_>=texts.iter().enumerate().map(|(i,text)|
        json!({"text":text,"startMs":repaired[2*i],"endMs":repaired[2*i+1]})).collect();
    let mut transcript=make_transcript(&words)?;
    transcript["timing"]=json!("imported-word-timestamps");
    if !valid_transcript(&transcript,limit){return Err("Invalid normalized word timings after repair".into());}
    // Keep provider segment information for planning/audit without treating
    // potentially raw nested word timings as normalized karaoke cues.
    if let Some(segments)=value.get("segments") {transcript["sourceSegments"]=segments.clone();}
    transcript["normalization"]=json!({
        "originalWordCount":raw.len(),"overlapCount":overlaps,"backwardTimestampCount":backwards,
        "invalidDurationCount":invalid,"outOfBoundsTimestampCount":bounds,
        "correctedTimestampCount":corrected,"maximumTimingAdjustmentMs":max_adjustment,
        "remainingValidationErrors":[],"normalizationReady":true,"timelineTimingReady":true,
        "repairLimitMs":MAX_RAW_REPAIR_MS
    });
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
    fn centisecond_boundary_slack_preserves_incoming_word_start() {
        let raw=json!([
            {"word":"one","start":0.0,"end":0.20},
            {"word":"two","start":0.19,"end":0.40},
            {"word":"three","start":0.40,"end":0.60},
            {"word":"four","start":0.65,"end":0.80}
        ]);
        let mut words=vec![];
        append_words(&raw,0.0,1.0,1.0,1000,&mut words).unwrap();
        assert_eq!(words[0]["endMs"],190);
        assert_eq!(words[1]["startMs"],190);
        assert_eq!(words[1]["endMs"],390);
        assert_eq!(words[2]["startMs"],400);
        assert_eq!(words[2]["endMs"],600);
        assert_eq!(words[3]["startMs"],650);
        assert!(valid_transcript(&make_transcript(&words).unwrap(),1000));
        let imported=import_raw_words(&json!({"words":raw}),1000).unwrap();
        assert_eq!(imported["cues"][0]["words"][0]["endMs"],195);
        assert_eq!(imported["cues"][0]["words"][1]["startMs"],195);
    }
    #[test]
    fn centisecond_slack_never_collapses_a_short_word() {
        let mut words=vec![];
        append_words(&json!([
            {"word":"a","start":0.010,"end":0.012},
            {"word":"b","start":0.012,"end":0.020}
        ]),0.0,1.0,1.0,1000,&mut words).unwrap();
        assert_eq!(words[0]["startMs"],10);
        assert_eq!(words[0]["endMs"],11);
        assert_eq!(words[1]["startMs"],12);
        assert!(valid_transcript(&make_transcript(&words).unwrap(),1000));
    }
    #[test]
    fn contained_word_and_submillisecond_word_are_preserved() {
        let mut words=vec![];
        append_words(&json!([
            {"word":"one","start":0.0,"end":0.4},
            {"word":"two","start":0.30,"end":0.35},
            {"word":"three","start":0.5001,"end":0.5002}
        ]),0.0,1.0,1.0,1000,&mut words).unwrap();
        assert_eq!(words.len(),3);
        assert_eq!(words[0]["endMs"],words[1]["startMs"]);
        assert_eq!(words[1]["endMs"],400);
        assert_eq!(words[2]["startMs"],500);
        assert_eq!(words[2]["endMs"],501);
        assert!(valid_transcript(&make_transcript(&words).unwrap(),1000));
    }
    #[test]
    fn contained_word_at_narration_end_and_raw_import() {
        let raw=json!([{"word":"one","start":0.75,"end":1.0},
                       {"word":"two","start":0.90,"end":1.0}]);
        let mut words=vec![];
        append_words(&raw,0.0,1.0,1.0,1000,&mut words).unwrap();
        assert_eq!(words[1]["endMs"],1000);
        assert!(valid_transcript(&make_transcript(&words).unwrap(),1000));
        assert!(valid_transcript(&import_raw_words(&json!({"words":raw}),1000).unwrap(),1000));
    }
    #[test]
    fn invalid_or_missing_word_timing_is_never_invented() {
        assert!(append_words(&json!(null),0.0,2.0,1.0,2000,&mut vec![]).is_err());
        assert!(append_words(&json!([{"word":"x","start":1.0,"end":1.0}]),0.0,2.0,1.0,2000,&mut vec![]).is_ok());
        assert!(!valid_transcript(&json!({"version":1,"cues":[{"startMs":0,"endMs":500,"text":"x","words":[]}]}),2000));
    }
    #[test]
    fn raw_repair_recovers_overlaps_backwards_collapsed_and_audio_boundary() {
        let raw=json!({"duration":4.0,"segments":[{"start":0.0,"end":4.0,"text":"example"}],
            "words":[{"word":"a","start":0.1,"end":1.0},
            {"word":"b","start":0.28,"end":1.3},{"word":"c","start":0.25,"end":0.25},
            {"word":"d","start":1.8,"end":1.7},{"word":"e","start":3.8,"end":4.1}]});
        let before=raw.clone();
        let repaired=import_raw_words(&raw,4000).unwrap();
        assert_eq!(raw,before);
        assert!(valid_transcript(&repaired,4000));
        assert_eq!(repaired["sourceSegments"],raw["segments"]);
        assert_eq!(repaired["normalization"]["originalWordCount"],5);
        assert_eq!(repaired["normalization"]["invalidDurationCount"],2);
        assert_eq!(repaired["normalization"]["outOfBoundsTimestampCount"],1);
        assert_eq!(repaired,import_raw_words(&raw,4000).unwrap());
        let words:Vec<Value>=repaired["cues"].as_array().unwrap().iter().flat_map(|c|
            c["words"].as_array().unwrap().iter()).map(|w|json!({
                "word":w["text"],"start":w["startMs"].as_u64().unwrap() as f64/1000.0,
                "end":w["endMs"].as_u64().unwrap() as f64/1000.0})).collect();
        let again=import_raw_words(&json!({"words":words}),4000).unwrap();
        assert_eq!(again["cues"],repaired["cues"]);
        assert_eq!(again["normalization"]["correctedTimestampCount"],0);
    }
    #[test]
    fn rejects_words_outside_source_or_overlapping() {
        assert!(!valid_transcript(&json!({"version":1,"cues":[{"startMs":0,"endMs":500,"text":"x","words":[{"text":"x","startMs":0,"endMs":501}]}]}),2000));
        let mut words=vec![];
        assert!(append_words(&json!([{"word":"x","start":0.0,"end":0.9},{"word":"y","start":0.1,"end":0.8}]),0.0,2.0,1.0,2000,&mut words).is_err());
    }
}

#[cfg(test)]
 mod shared_import_tests {
     use super::*;
     #[test]
     fn segment_import_validates_entire_narration_and_round_trips(){
         let raw=json!({"segments":[{"start":0,"end":1,"text":"opening"},{"start":900,"end":901,"text":"ending"}]});
         let good=import_transcript(&raw,901_000).unwrap();
         assert_eq!(good["timing"],"segment-timestamps");
         assert_eq!(good["cues"][1]["words"],json!([]));
         let mut portable=good.clone();
         portable["timeBase"]=json!("source-clip-playback-ms");
         portable["durationMs"]=json!(901_000);
         assert_eq!(import_transcript(&portable,901_000).unwrap(),good);
         assert!(import_transcript(&portable,900_000).is_err());
         let mut invalid=raw;
         invalid["segments"][1]["end"]=json!(899);
         assert!(import_transcript(&invalid,901_000).is_err());
     }
 }


/// Build native editable captions without requiring fabricated word alignment.
pub fn local_caption_artifact(transcript:&Value,source:&str,start:u64,preset:Option<&str>)->Result<Value,String>{
    let phrases=transcript["timing"]=="segment-timestamps";
    let cues=transcript["cues"].as_array().ok_or("Missing caption cues")?;
    let limit=cues.iter().filter_map(|c|c["endMs"].as_u64()).max().ok_or("Missing caption duration")?;
    if !valid_caption_transcript(transcript,limit){return Err("Invalid caption transcript timing".into());}
    let preset=preset.unwrap_or("cuda-caption.karaoke-highlight");
    // Word-only looks cannot run on phrase timings. Preserve other native looks.
    let preset=if phrases && matches!(preset,"purple-word"|"cuda-caption.karaoke-highlight"|"cuda-caption.preset-1-purple-word"){
        "cuda-caption.classic-subtitle"
    }else{preset};
    Ok(json!({"version":1,"sourceClipId":source,"timelineStartMs":start,
        "preset":preset,"phraseTiming":phrases,"cues":cues}))
}

#[cfg(test)]
mod provider_regressions {
    use super::*;
    #[test]
    fn cloud_zero_words_and_tiny_boundary_errors_are_bounded_and_atomic(){
        let raw=json!([
            {"word":"opening","start":-0.01,"end":0.20},
            {"word":"point","start":0.20,"end":0.20},
            {"word":"end","start":0.95,"end":1.02},
            {"word":"stop","start":1.0,"end":1.0}
        ]);
        let mut words=vec![];
        append_words(&raw,0.0,1.0,1.0,1000,&mut words).unwrap();
        assert_eq!(words.len(),4);
        assert!(valid_transcript(&make_transcript(&words).unwrap(),1000));
        assert_eq!(words[0]["startMs"],0);
        assert_eq!(words[3]["endMs"],1000);
        let before=words.clone();
        let error=append_words(&json!([{"word":"bad","start":0.8,"end":1.06}]),0.0,1.0,1.0,1000,&mut words).unwrap_err();
        assert!(error.contains("index 0"));assert!(error.contains("window=1.000000"));
        assert_eq!(words,before);
    }
    #[test]
    fn phrase_fallback_uses_only_provider_times_and_preserves_playback_clock(){
        let response=json!({"words":[{"word":"bad","start":0.0,"end":20.0}],
            "segments":[{"start":0.2,"end":0.8,"text":"Real phrase"}]});
        let t=provider_chunk(&response,2.0,1.0,2.0,2000).unwrap();
        assert_eq!(t["timing"],"segment-timestamps");
        assert_eq!(t["cues"][0]["startMs"],1100);
        assert_eq!(t["cues"][0]["endMs"],1400);
        assert_eq!(t["cues"][0]["words"],json!([]));
        let a=local_caption_artifact(&t,"source",3000,None).unwrap();
        assert_eq!(a["preset"],"cuda-caption.classic-subtitle");
        assert_eq!(a["timelineStartMs"],3000);
        assert!(provider_chunk(&json!({"text":"no timings"}),0.0,1.0,1.0,1000).is_err());
        assert!(provider_chunk(&json!({"segments":[{"start":0.0,"end":0.7,"text":"a"},{"start":0.6,"end":0.9,"text":"b"}]}),0.0,1.0,1.0,1000).is_err());
    }
    #[test]
    fn exact_word_timing_keeps_karaoke_and_corrupted_timing_stays_rejected(){
        let t=provider_chunk(&json!({"words":[{"word":"actual","start":0.1,"end":0.5}]}),0.0,1.0,1.0,1000).unwrap();
        assert_eq!(local_caption_artifact(&t,"v1",0,None).unwrap()["preset"],"cuda-caption.karaoke-highlight");
        assert!(provider_chunk(&json!({"words":[{"word":"bad","start":1.0,"end":0.5}]}),0.0,1.0,1.0,1000).is_err());
        assert!(provider_chunk(&json!({"words":[{"word":"bad","start":"NaN","end":0.5}]}),0.0,1.0,1.0,1000).is_err());
    }
}


#[cfg(test)]
mod section_clock_regressions {
    use super::*;
    #[test]
    fn projected_section_sidecar_is_not_trimmed_or_speed_scaled_twice(){
        let raw=json!({"segments":[{"start":2.0,"end":4.0,"text":"Inside section"}]});
        let projected=import_transcript_window(&raw,10.0,2.0,2.0,2.0).unwrap();
        assert_eq!(projected["timeBase"],"source-clip-playback-ms");assert_eq!(projected["durationMs"],2000);
        let imported=import_transcript_for_clip(&projected,Some(10.0),2.0,2.0,2.0).unwrap();
        assert_eq!(imported["cues"][0]["startMs"],0);assert_eq!(imported["cues"][0]["endMs"],1000);
    }
}
