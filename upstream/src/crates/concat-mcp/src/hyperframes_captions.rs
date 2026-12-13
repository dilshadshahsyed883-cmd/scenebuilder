// SPDX-License-Identifier: AGPL-3.0-or-later
//! Timed caption composition support for the Scene Builder HyperFrames MCP.
use super::{
    canonical_project, checked_input_file, compose, ensure_workspace, failed, format_seconds,
    invalid, number_arg, project_dimensions, project_view, string_arg, unique_token,
    validate_span, ApiError, Backend, MAX_HTML_BYTES,
};
use serde_json::{json, Value};
use std::{fs, path::Path};

const MAX_CAPTION_WORDS: usize = 20_000;
const MAX_TRANSCRIPT_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug)]
struct CaptionWord {
    text: String,
    start: f64,
    end: f64,
    page_break_after: bool,
}

pub(super) fn schema() -> Value {
    json!({
        "type":"object",
        "properties":{
            "path":{"type":"string","minLength":1,"maxLength":4096},
            "transcript":{"type":"string","minLength":1,"maxLength":4096,
                "description":"Project-local JSON (including Remotion Caption[] with startMs/endMs and pageBreakAfter), SRT or VTT. Word-level JSON preserves supplied timings; multiword cues receive estimated per-word timing."},
            "start":{"type":"number","minimum":0,"maximum":86400},
            "style":{"type":"string","enum":["clean","highlight","karaoke","editorial"]},
            "fontSize":{"type":"integer","minimum":12,"maximum":200,"description":"Caption font size in pixels; defaults to 50."},
            "bottomMargin":{"type":"integer","minimum":0,"maximum":600},
            "minWords":{"type":"integer","minimum":1,"maximum":10,"description":"Preferred minimum group size when feasible; groups are balanced under maxWords, while sentence, pause or explicit page breaks may produce shorter groups."},
            "maxWords":{"type":"integer","minimum":1,"maximum":10},
            "pause":{"type":"number","minimum":0,"maximum":3},
            "trackIndex":{"type":"integer","minimum":0,"maximum":1024}
        },
        "required":["path","transcript"],
        "additionalProperties":false
    })
}

fn timestamp(value: &str) -> Result<f64, ApiError> {
    let normalized = value.trim().replace(',', ".");
    let parts: Vec<&str> = normalized.split(':').collect();
    let (hours, minutes, seconds) = match parts.as_slice() {
        [minutes, seconds] => (0u64, minutes.parse::<u64>(), seconds.parse::<f64>()),
        [hours, minutes, seconds] => (
            hours.parse::<u64>().map_err(|_| invalid("Subtitle timestamp has invalid hours"))?,
            minutes.parse::<u64>(),
            seconds.parse::<f64>(),
        ),
        _ => return Err(invalid(format!("Invalid subtitle timestamp: {value:?}"))),
    };
    let minutes = minutes.map_err(|_| invalid("Subtitle timestamp has invalid minutes"))?;
    let seconds = seconds.map_err(|_| invalid("Subtitle timestamp has invalid seconds"))?;
    if minutes >= 60 || !seconds.is_finite() || !(0.0..60.0).contains(&seconds) {
        return Err(invalid(format!("Subtitle timestamp is out of range: {value:?}")));
    }
    let total = hours as f64 * 3600.0 + minutes as f64 * 60.0 + seconds;
    if !total.is_finite() || total < 0.0 || total > 86400.0 {
        return Err(invalid("Subtitle timestamps must be between zero and 24 hours"));
    }
    Ok(total)
}

fn strip_markup(value: &str) -> String {
    let mut output = String::new();
    let mut inside_tag = false;
    for character in value.chars() {
        match character {
            '<' => inside_tag = true,
            '>' if inside_tag => inside_tag = false,
            _ if !inside_tag => output.push(character),
            _ => {}
        }
    }
    output.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn append_words(
    words: &mut Vec<CaptionWord>,
    text: &str,
    start: f64,
    end: f64,
    page_break_after: bool,
    estimated: &mut bool,
) -> Result<(), ApiError> {
    if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start || end > 86400.0 {
        return Err(invalid("Every caption cue must have finite timestamps with 0 <= start < end <= 86400"));
    }
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.is_empty() {
        return Ok(());
    }
    if tokens.len() > 1 {
        *estimated = true;
    }
    let token_count = tokens.len();
    let span = (end - start) / token_count as f64;
    for (index, token) in tokens.into_iter().enumerate() {
        if words.len() >= MAX_CAPTION_WORDS {
            return Err(invalid(format!("Transcript exceeds the {MAX_CAPTION_WORDS}-word caption limit")));
        }
        words.push(CaptionWord {
            text: token.to_owned(),
            start: start + index as f64 * span,
            end: start + (index + 1) as f64 * span,
            page_break_after: page_break_after && index + 1 == token_count,
        });
    }
    Ok(())
}

fn json_number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str().and_then(|text| text.parse::<f64>().ok()))
}

fn entries(value: &Value) -> Option<&Vec<Value>> {
    if let Some(array) = value.as_array() {
        return Some(array);
    }
    let object = value.as_object()?;
    for key in ["words", "segments", "transcript", "captions"] {
        if let Some(array) = object.get(key).and_then(Value::as_array).filter(|array| !array.is_empty()) {
            return Some(array);
        }
    }
    object.get("result").and_then(entries)
}

fn append_json_item(
    words: &mut Vec<CaptionWord>,
    item: &Value,
    estimated: &mut bool,
) -> Result<(), ApiError> {
    let Some(object) = item.as_object() else { return Ok(()); };
    let page_break_after = object.get("pageBreakAfter")
        .or_else(|| object.get("page_break_after"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if let Some(nested_words) = object.get("words").and_then(Value::as_array).filter(|items| !items.is_empty()) {
        let previous_len = words.len();
        for word in nested_words {
            append_json_item(words, word, estimated)?;
        }
        if page_break_after && words.len() > previous_len {
            if let Some(last) = words.last_mut() {
                last.page_break_after = true;
            }
        }
        return Ok(());
    }

    let text = object.get("text").and_then(Value::as_str)
        .or_else(|| object.get("word").and_then(Value::as_str))
        .unwrap_or("");
    if text.trim().is_empty() {
        return Ok(());
    }

    let has_millisecond_times = object.contains_key("startMs")
        || object.contains_key("endMs")
        || object.contains_key("start_ms")
        || object.contains_key("end_ms");
    let (start, end) = if has_millisecond_times {
        let start = object.get("startMs").or_else(|| object.get("start_ms"))
            .and_then(json_number)
            .ok_or_else(|| invalid("Remotion caption entries with text must include numeric startMs and endMs"))?;
        let end = object.get("endMs").or_else(|| object.get("end_ms"))
            .and_then(json_number)
            .ok_or_else(|| invalid("Remotion caption entries with text must include numeric startMs and endMs"))?;
        (start / 1000.0, end / 1000.0)
    } else {
        let start = object.get("start").and_then(json_number)
            .ok_or_else(|| invalid("Transcript entries with text must include a numeric start time"))?;
        let end = object.get("end").and_then(json_number)
            .ok_or_else(|| invalid("Transcript entries with text must include a numeric end time"))?;
        (start, end)
    };

    append_words(words, text, start, end, page_break_after, estimated)
}

fn load_words(path: &Path) -> Result<(Vec<CaptionWord>, bool), ApiError> {
    let metadata = fs::metadata(path)
        .map_err(|error| failed(format!("Could not inspect transcript {}: {error}", path.display())))?;
    if metadata.len() > MAX_TRANSCRIPT_BYTES {
        return Err(invalid("Transcript file exceeds the 8 MiB limit"));
    }
    let raw = fs::read_to_string(path)
        .map_err(|error| failed(format!("Could not read transcript {} as UTF-8: {error}", path.display())))?;
    let raw = raw.trim_start_matches('\u{feff}');
    let is_subtitle = path.extension().and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("srt") || extension.eq_ignore_ascii_case("vtt"))
        || raw.trim_start().starts_with("WEBVTT");
    let mut words = Vec::new();
    let mut estimated = false;

    if is_subtitle {
        let normalized = raw.replace("\r\n", "\n");
        for block in normalized.split("\n\n") {
            let lines: Vec<&str> = block.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
            let Some(time_index) = lines.iter().position(|line| line.contains("-->")) else { continue; };
            let (left, right) = lines[time_index].split_once("-->")
                .ok_or_else(|| invalid("Subtitle cue has an invalid timing separator"))?;
            let start = timestamp(left.split_whitespace().next().unwrap_or(""))?;
            let end = timestamp(right.split_whitespace().next().unwrap_or(""))?;
            let cue_text = lines.iter().skip(time_index + 1)
                .filter(|line| !line.starts_with("NOTE"))
                .copied()
                .collect::<Vec<_>>()
                .join(" ");
            let cue_text = strip_markup(&cue_text);
            append_words(&mut words, &cue_text, start, end, false, &mut estimated)?;
        }
    } else {
        let payload: Value = serde_json::from_str(raw)
            .map_err(|error| invalid(format!("Transcript must be word-timed JSON, SRT or VTT: {error}")))?;
        let items = entries(&payload)
            .ok_or_else(|| invalid("Transcript JSON must contain a words, segments or transcript array"))?;
        for item in items {
            append_json_item(&mut words, item, &mut estimated)?;
        }
    }

    if words.is_empty() {
        return Err(invalid("No usable timed words were found in the transcript"));
    }
    words.sort_by(|left, right| left.start.total_cmp(&right.start).then(left.end.total_cmp(&right.end)));
    Ok((words, estimated))
}

fn ends_sentence(text: &str) -> bool {
    let trimmed = text.trim_end_matches(|character: char| {
        matches!(character, '"' | '\'' | ')' | ']' | '}' | '”' | '’')
    });
    trimmed.ends_with('.') || trimmed.ends_with('!') || trimmed.ends_with('?')
}

fn push_caption_groups(
    groups: &mut Vec<Vec<CaptionWord>>,
    run: &mut Vec<CaptionWord>,
    maximum: usize,
) {
    if run.is_empty() {
        return;
    }
    // Remotion-style pages are easier to read when a short remainder is balanced
    // across the preceding group instead of becoming a one-word tail.
    let group_count = (run.len() + maximum - 1) / maximum;
    let base_size = run.len() / group_count;
    let extra_words = run.len() % group_count;
    for group_index in 0..group_count {
        let group_size = base_size + if group_index < extra_words { 1 } else { 0 };
        groups.push(run.drain(..group_size).collect());
    }
}

fn group_words(
    words: &[CaptionWord],
    minimum: usize,
    maximum: usize,
    pause: f64,
) -> Result<Vec<Vec<CaptionWord>>, ApiError> {
    if minimum == 0 || maximum < minimum || maximum > 10 {
        return Err(invalid("Caption word limits must satisfy 1 <= minWords <= maxWords <= 10"));
    }
    if !pause.is_finite() || pause < 0.0 || pause > 3.0 {
        return Err(invalid("Caption pause must be finite and between zero and three seconds"));
    }
    let mut groups: Vec<Vec<CaptionWord>> = Vec::new();
    let mut current: Vec<CaptionWord> = Vec::new();
    for word in words {
        if let Some(previous) = current.last() {
            let gap = (word.start - previous.end).max(0.0);
            if pause > 0.0 && gap >= pause {
                push_caption_groups(&mut groups, &mut current, maximum);
            }
        }
        let sentence_end = ends_sentence(&word.text);
        current.push(word.clone());
        if sentence_end || word.page_break_after {
            push_caption_groups(&mut groups, &mut current, maximum);
        }
    }
    push_caption_groups(&mut groups, &mut current, maximum);
    Ok(groups)
}

fn escape_text(value: &str) -> String {
    value.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn build_html(
    composition_id: &str,
    groups: &[Vec<CaptionWord>],
    font_size: u64,
    bottom_margin: u64,
    style: &str,
) -> Result<(String, f64), ApiError> {
    if groups.is_empty() {
        return Err(invalid("No caption groups were generated from the transcript"));
    }
    let base_color = if style == "editorial" { "#fff4df" } else { "#ffffff" };
    let font_family = if style == "editorial" {
        "Georgia, 'Times New Roman', serif"
    } else {
        "Arial, sans-serif"
    };
    let active_background = if style == "highlight" { "rgba(255, 211, 78, .96)" } else { "transparent" };
    let active_color = if style == "highlight" { "#171717" } else { "#ffd34e" };
    let mut group_markup = String::new();
    let mut duration = 0.0f64;

    for (group_index, group) in groups.iter().enumerate() {
        let first = group.first().ok_or_else(|| invalid("Caption group cannot be empty"))?;
        let last = group.last().ok_or_else(|| invalid("Caption group cannot be empty"))?;
        let group_start = first.start;
        let group_end = (last.end + 0.12).max(group_start + 0.12);
        duration = duration.max(group_end);
        group_markup.push_str(&format!(
            "<div id=\"caption-group-{group_index:04}\" class=\"caption-group clip\" data-start=\"{}\" data-duration=\"{}\" data-track-index=\"0\">",
            format_seconds(group_start),
            format_seconds(group_end - group_start)
        ));
        for word in group {
            group_markup.push_str(&format!(
                "<span class=\"caption-word\" data-start=\"{}\" data-end=\"{}\">{}</span> ",
                format_seconds(word.start),
                format_seconds(word.end),
                escape_text(&word.text)
            ));
        }
        group_markup.push_str("</div>\n");
    }

    let html = format!(r#"<template>
  <style>
    #root {{ position: absolute; inset: 0; overflow: hidden; background: transparent; }}
    .caption-stage {{ position: absolute; inset: 0; pointer-events: none; }}
    .caption-group {{
      position: absolute; left: 5%; right: 5%; bottom: {bottom_margin}px;
      text-align: center; color: {base_color}; font-family: {font_family};
      font-size: {font_size}px; font-weight: 800; line-height: 1.16;
      letter-spacing: .005em; text-shadow: 0 3px 12px rgba(0,0,0,.82), 0 1px 2px rgba(0,0,0,.95);
      opacity: 0; white-space: normal;
    }}
    .caption-word {{ display: inline-block; margin: 0 .13em; padding: .025em .04em; }}
  </style>
  <div id="root" class="caption-stage" data-composition-id="{composition_id}">
    {group_markup}
  </div>
  <script>
    window.__timelines = window.__timelines || {{}};
    const captionTimeline = gsap.timeline({{ paused: true }});
    document.querySelectorAll(".caption-group").forEach((group) => {{
      const start = Number(group.dataset.start);
      const end = start + Number(group.dataset.duration);
      captionTimeline.fromTo(group, {{ opacity: 0, y: 14 }}, {{ opacity: 1, y: 0, duration: .16, ease: "power3.out" }}, start);
      if ("{style}" !== "clean") {{
        group.querySelectorAll(".caption-word").forEach((word) => {{
          const wordStart = Number(word.dataset.start);
          const wordEnd = Number(word.dataset.end);
          captionTimeline.set(word, {{ color: "{active_color}", backgroundColor: "{active_background}" }}, wordStart);
          captionTimeline.set(word, {{ color: "{base_color}", backgroundColor: "transparent" }}, wordEnd);
        }});
      }}
      captionTimeline.to(group, {{ opacity: 0, y: -6, duration: .12, ease: "power2.in" }}, Math.max(start, end - .12));
    }});
    window.__timelines["{composition_id}"] = captionTimeline;
  </script>
</template>
"#);
    if html.len() > MAX_HTML_BYTES {
        return Err(invalid(format!("Generated caption composition exceeds the {MAX_HTML_BYTES}-byte HTML limit")));
    }
    Ok((html, duration))
}

pub(super) fn run(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args, "path")?;
    let transcript = string_arg(&args, "transcript")?;
    let start = number_arg(&args, "start").unwrap_or(0.0);
    let style = args.get("style").and_then(Value::as_str).unwrap_or("highlight");
    if !["clean", "highlight", "karaoke", "editorial"].contains(&style) {
        return Err(invalid("style must be clean, highlight, karaoke or editorial"));
    }
    let font_size = args.get("fontSize").and_then(Value::as_u64).unwrap_or(50);
    if !(12..=200).contains(&font_size) {
        return Err(invalid("fontSize must be between 12 and 200 pixels"));
    }
    let bottom_margin = args.get("bottomMargin").and_then(Value::as_u64).unwrap_or(80);
    if bottom_margin > 600 {
        return Err(invalid("bottomMargin must be between zero and 600 pixels"));
    }
    let minimum = args.get("minWords").and_then(Value::as_u64).unwrap_or(3) as usize;
    let maximum = args.get("maxWords").and_then(Value::as_u64).unwrap_or(6) as usize;
    let pause = number_arg(&args, "pause").unwrap_or(0.15);
    let track_index = args.get("trackIndex").and_then(Value::as_u64).unwrap_or(0);
    if track_index > 1024 {
        return Err(invalid("trackIndex must be between zero and 1024"));
    }
    validate_span(start, 0.12)?;

    let view = project_view(backend, path)?;
    let root = canonical_project(path)?;
    let workspace = ensure_workspace(&root, &view)?;
    let transcript_path = checked_input_file(transcript, &root, &workspace)?;
    let (words, estimated) = load_words(&transcript_path)?;
    let groups = group_words(&words, minimum, maximum, pause)?;
    let (_width, height) = project_dimensions(&view);
    if bottom_margin >= height as u64 {
        return Err(invalid("bottomMargin must be smaller than the active timeline height"));
    }
    let composition_id = format!("captions-{}", unique_token());
    let (html, duration) = build_html(&composition_id, &groups, font_size, bottom_margin, style)?;
    if start + duration > 86400.0 {
        return Err(invalid("Caption overlay start plus duration must not exceed 86400 seconds"));
    }
    let mut result = compose(json!({
        "path":path,
        "compositionId":composition_id,
        "html":html,
        "start":start,
        "duration":duration,
        "trackIndex":track_index
    }), backend)?;
    result["wordCount"] = json!(words.len());
    result["groupCount"] = json!(groups.len());
    result["estimatedWordTimings"] = json!(estimated);
    result["timingQuality"] = json!(if estimated { "estimated_from_subtitle_cues_or_segments" } else { "word_level" });
    result["style"] = json!(style);
    result["fontSize"] = json!(font_size);
    result["bottomMargin"] = json!(bottom_margin);
    result["transcript"] = json!(transcript_path.to_string_lossy());
    if estimated {
        result["timingWarning"] = json!("Some or all words were timed by evenly dividing a multiword subtitle cue or transcript segment. Review caption sync before final export.");
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn schema_is_bounded_and_action_parameters_are_explicit() {
        let contract = schema();
        assert_eq!(contract["properties"]["fontSize"]["minimum"], 12);
        assert_eq!(contract["properties"]["fontSize"]["maximum"], 200);
        assert_eq!(contract["properties"]["maxWords"]["maximum"], 10);
        assert_eq!(contract["additionalProperties"], false);
    }

    #[test]
    fn subtitle_timestamps_support_srt_and_vtt_formats() {
        assert!((timestamp("00:00:01,250").unwrap() - 1.25).abs() < 0.0001);
        assert!((timestamp("00:01.250").unwrap() - 1.25).abs() < 0.0001);
        assert!((timestamp("01:02:03.500").unwrap() - 3723.5).abs() < 0.0001);
        assert!(timestamp("00:61.000").is_err());
        assert!(timestamp("bad-time").is_err());
    }

    #[test]
    fn subtitle_transcripts_are_split_into_estimated_word_timings() {
        let temp = tempdir().unwrap();
        let path = temp.path().join("captions.vtt");
        fs::write(&path, "WEBVTT\n\n00:00:01.000 --> 00:00:03.000\nHello <b>documentary</b> world.\n").unwrap();
        let (words, estimated) = load_words(&path).unwrap();
        assert!(estimated);
        assert_eq!(words.len(), 3);
        assert_eq!(words[0].text, "Hello");
        assert!((words[0].start - 1.0).abs() < 0.0001);
        assert!((words[2].end - 3.0).abs() < 0.0001);
    }

    #[test]
    fn word_level_json_preserves_supplied_timestamps() {
        let temp = tempdir().unwrap();
        let path = temp.path().join("words.json");
        fs::write(&path, r#"{"words":[{"word":"Exact","start":0.125,"end":0.375},{"text":"timing.","start":0.4,"end":0.8}]}"#).unwrap();
        let (words, estimated) = load_words(&path).unwrap();
        assert!(!estimated);
        assert_eq!(words.len(), 2);
        assert!((words[0].start - 0.125).abs() < 0.0001);
        assert!((words[1].end - 0.8).abs() < 0.0001);
    }

    #[test]
    fn remotion_caption_json_supports_millisecond_times_and_page_breaks() {
        let temp = tempdir().unwrap();
        let path = temp.path().join("remotion-captions.json");
        fs::write(&path, r#"{"captions":[
            {"text":"Hello there","startMs":0,"endMs":1000,"pageBreakAfter":true},
            {"text":"Welcome back","startMs":1000,"endMs":2000}
        ]}"#).unwrap();

        let (words, estimated) = load_words(&path).unwrap();
        assert!(estimated);
        assert_eq!(words.len(), 4);
        assert!((words[0].start - 0.0).abs() < 0.0001);
        assert!((words[1].end - 1.0).abs() < 0.0001);
        assert!(words[1].page_break_after);
        assert!(!words[3].page_break_after);

        let groups = group_words(&words, 3, 6, 0.15).unwrap();
        assert_eq!(groups.iter().map(Vec::len).collect::<Vec<_>>(), vec![2, 2]);
    }

    #[test]
    fn remotion_word_caption_json_preserves_exact_millisecond_word_times() {
        let temp = tempdir().unwrap();
        let path = temp.path().join("remotion-word-captions.json");
        fs::write(&path, r#"[{"text":"Exact","startMs":125,"endMs":375,"timestampMs":250,"confidence":0.98}]"#).unwrap();

        let (words, estimated) = load_words(&path).unwrap();
        assert!(!estimated);
        assert_eq!(words.len(), 1);
        assert_eq!(words[0].text, "Exact");
        assert!((words[0].start - 0.125).abs() < 0.0001);
        assert!((words[0].end - 0.375).abs() < 0.0001);
    }

    #[test]
    fn segment_json_estimates_word_timings_and_reads_nested_word_arrays() {
        let temp = tempdir().unwrap();
        let path = temp.path().join("segments.json");
        fs::write(&path, r#"{"result":{"segments":[{"text":"two words","start":1.0,"end":2.0},{"words":[{"word":"Exact","start":2.1,"end":2.4}]}]}}"#).unwrap();
        let (words, estimated) = load_words(&path).unwrap();
        assert!(estimated);
        assert_eq!(words.len(), 3);
        assert_eq!(words[2].text, "Exact");
    }

    #[test]
    fn caption_groups_respect_sentence_boundaries_and_word_limits() {
        let words = vec![
            CaptionWord { text:"One".into(), start:0.0, end:0.2, page_break_after:false },
            CaptionWord { text:"two".into(), start:0.21, end:0.4, page_break_after:false },
            CaptionWord { text:"three.".into(), start:0.41, end:0.7, page_break_after:false },
            CaptionWord { text:"Four".into(), start:0.71, end:0.9, page_break_after:false },
            CaptionWord { text:"five".into(), start:0.91, end:1.1, page_break_after:false },
            CaptionWord { text:"six".into(), start:1.11, end:1.3, page_break_after:false },
            CaptionWord { text:"seven".into(), start:1.31, end:1.5, page_break_after:false },
        ];
        let groups = group_words(&words, 3, 6, 0.15).unwrap();
        assert_eq!(groups.iter().map(Vec::len).collect::<Vec<_>>(), vec![3, 4]);
    }

    #[test]
    fn caption_groups_balance_the_final_remainder_without_crossing_maximum() {
        let words = (0..7).map(|index| CaptionWord {
            text: format!("word{index}"),
            start: index as f64 * 0.21,
            end: index as f64 * 0.21 + 0.18,
            page_break_after: false,
        }).collect::<Vec<_>>();
        let groups = group_words(&words, 3, 6, 0.15).unwrap();
        assert_eq!(groups.iter().map(Vec::len).collect::<Vec<_>>(), vec![4, 3]);
        assert!(groups.iter().all(|group| group.len() <= 6));
    }

    #[test]
    fn caption_groups_balance_many_words_without_oversized_or_tiny_tails() {
        let words = (0..13).map(|index| CaptionWord {
            text: format!("word{index}"),
            start: index as f64 * 0.21,
            end: index as f64 * 0.21 + 0.18,
            page_break_after: false,
        }).collect::<Vec<_>>();
        let groups = group_words(&words, 3, 6, 0.15).unwrap();
        assert_eq!(groups.iter().map(Vec::len).collect::<Vec<_>>(), vec![5, 4, 4]);
        assert!(groups.iter().all(|group| (3..=6).contains(&group.len())));
    }

    #[test]
    fn impossible_minimum_still_produces_balanced_caption_groups() {
        let words = (0..7).map(|index| CaptionWord {
            text: format!("word{index}"),
            start: index as f64 * 0.21,
            end: index as f64 * 0.21 + 0.18,
            page_break_after: false,
        }).collect::<Vec<_>>();
        let groups = group_words(&words, 6, 6, 0.15).unwrap();
        assert_eq!(groups.iter().map(Vec::len).collect::<Vec<_>>(), vec![4, 3]);
    }

    #[test]
    fn caption_groups_split_on_long_pauses() {
        let words = vec![
            CaptionWord { text:"First".into(), start:0.0, end:0.2, page_break_after:false },
            CaptionWord { text:"group".into(), start:0.21, end:0.4, page_break_after:false },
            CaptionWord { text:"continues".into(), start:0.41, end:0.7, page_break_after:false },
            CaptionWord { text:"then".into(), start:1.5, end:1.7, page_break_after:false },
        ];
        let groups = group_words(&words, 3, 6, 0.15).unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[1].len(), 1);
    }

    #[test]
    fn short_caption_groups_still_respect_pause_boundaries() {
        let words = vec![
            CaptionWord { text:"A".into(), start:0.0, end:0.2, page_break_after:false },
            CaptionWord { text:"short".into(), start:0.21, end:0.4, page_break_after:false },
            CaptionWord { text:"pause".into(), start:1.0, end:1.2, page_break_after:false },
            CaptionWord { text:"starts".into(), start:1.21, end:1.4, page_break_after:false },
            CaptionWord { text:"a".into(), start:1.41, end:1.5, page_break_after:false },
            CaptionWord { text:"new".into(), start:1.51, end:1.7, page_break_after:false },
        ];
        let groups = group_words(&words, 3, 6, 0.15).unwrap();
        assert_eq!(groups.iter().map(Vec::len).collect::<Vec<_>>(), vec![2, 4]);
    }

    #[test]
    fn caption_html_is_transparent_animated_and_escapes_transcript_text() {
        let groups = vec![vec![
            CaptionWord { text:"A".into(), start:0.0, end:0.2, page_break_after:false },
            CaptionWord { text:"<script>".into(), start:0.2, end:0.4, page_break_after:false },
            CaptionWord { text:"safe".into(), start:0.4, end:0.7, page_break_after:false },
        ]];
        let (html, duration) = build_html("captions-test", &groups, 50, 80, "highlight").unwrap();
        assert!(html.contains("background: transparent"));
        assert!(html.contains("gsap.timeline({ paused: true })"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(!html.contains("<script></script>"));
        assert!(html.contains("rgba(255, 211, 78, .96)"));
        assert!((duration - 0.82).abs() < 0.0001);
    }


    #[test]
    fn word_json_preserves_literal_angle_brackets_for_safe_html_escaping() {
        let temp = tempdir().unwrap();
        let path = temp.path().join("literal.json");
        fs::write(&path, r#"{"words":[{"text":"<spoken>","start":0.0,"end":0.4}]}"#).unwrap();
        let (words, estimated) = load_words(&path).unwrap();
        assert!(!estimated);
        assert_eq!(words[0].text, "<spoken>");
        let groups = vec![words];
        let (html, _) = build_html("captions-literal", &groups, 50, 80, "clean").unwrap();
        assert!(html.contains("&lt;spoken&gt;"));
    }

    #[test]
    fn caption_grouping_rejects_invalid_limits_and_timestamps() {
        let words = vec![CaptionWord { text:"word".into(), start:0.0, end:0.2, page_break_after:false }];
        assert!(group_words(&words, 0, 6, 0.15).is_err());
        assert!(group_words(&words, 4, 3, 0.15).is_err());
        assert!(group_words(&words, 1, 6, f64::NAN).is_err());
        let mut estimated = false;
        assert!(append_words(&mut Vec::new(), "word", 1.0, 1.0, false, &mut estimated).is_err());
    }
}
