// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deterministic first-pass documentary script analysis.
//! Editorial suggestions only: no source fetching, asset creation, timeline edits or rendering.
use concat_api::ApiError;
use serde_json::{json, Value};

const MAX_SCRIPT_BYTES: usize = 400_000;
const DEFAULT_MAX_SCENES: usize = 40;
const HARD_MAX_SCENES: usize = 80;
const LONG_BLOCK_WORDS: usize = 110;
const SCENE_CHUNK_WORDS: usize = 85;

struct Candidate {
    key: &'static str,
    score: usize,
    reason: &'static str,
    searches: &'static [&'static str],
    treatments: &'static [&'static str],
    assets: &'static [&'static str],
}

pub(super) fn analyze(args: &Value) -> Result<Value, ApiError> {
    let script = args.get("script").and_then(Value::as_str).unwrap_or("");
    if script.trim().is_empty() {
        return Err(ApiError::invalid("The documentary script must not be empty."));
    }
    if script.len() > MAX_SCRIPT_BYTES {
        return Err(ApiError::invalid(format!("The script exceeds the {MAX_SCRIPT_BYTES}-byte limit.")));
    }
    let max_scenes = args.get("maxScenes").and_then(Value::as_u64)
        .unwrap_or(DEFAULT_MAX_SCENES as u64).clamp(1, HARD_MAX_SCENES as u64) as usize;
    let style = match args.get("style").and_then(Value::as_str) {
        Some("cinematic") => "cinematic",
        Some("minimal") => "minimal",
        _ => "balanced",
    };

    let raw = split_script(script);
    if raw.is_empty() {
        return Err(ApiError::invalid("No readable narration text was found."));
    }
    let source_segment_count = raw.len();
    let segments = merge_to_limit(raw, max_scenes);
    let total = segments.len();
    let scenes: Vec<Value> = segments.iter().enumerate()
        .map(|(i, segment)| analyze_segment(segment, i + 1, total, style)).collect();

    let mut warnings = vec![
        "Deterministic first-pass recommendations only; review before editing.".to_owned(),
        "Use verified narration timestamps for exact timing; no scene durations are invented.".to_owned(),
        "Resolve registry search terms with hyperframes_catalog before installing components.".to_owned(),
    ];
    if source_segment_count > total {
        warnings.push(format!("Adjacent text segments were grouped to respect the {max_scenes}-scene limit."));
    }

    Ok(json!({
        "analysisMode":"deterministic_first_pass",
        "style":style,
        "scriptWordCount":word_count(script),
        "sourceSegmentCount":source_segment_count,
        "sceneCount":total,
        "maxScenes":max_scenes,
        "segmentsGrouped":source_segment_count > total,
        "scenes":scenes,
        "warnings":warnings,
        "readOnly":true
    }))
}

fn split_script(script: &str) -> Vec<String> {
    let mut output = Vec::new();
    let mut current = String::new();
    for line in script.lines() {
        let line = line.trim();
        if line.is_empty() {
            if !current.is_empty() {
                output.extend(split_long_block(&current));
                current.clear();
            }
        } else {
            if !current.is_empty() { current.push(' '); }
            current.push_str(line);
        }
    }
    if !current.is_empty() { output.extend(split_long_block(&current)); }
    output
}

fn split_long_block(block: &str) -> Vec<String> {
    if word_count(block) <= LONG_BLOCK_WORDS { return vec![block.trim().to_owned()]; }
    let sentences = split_sentences(block);
    if sentences.len() <= 1 { return split_by_words(block, SCENE_CHUNK_WORDS); }

    let mut output = Vec::new();
    let mut current = String::new();
    let mut count = 0usize;
    for sentence in sentences {
        let n = word_count(&sentence);
        if !current.is_empty() && count + n > SCENE_CHUNK_WORDS {
            output.push(current.trim().to_owned());
            current.clear();
            count = 0;
        }
        if n > SCENE_CHUNK_WORDS {
            if !current.is_empty() {
                output.push(current.trim().to_owned());
                current.clear();
                count = 0;
            }
            output.extend(split_by_words(&sentence, SCENE_CHUNK_WORDS));
        } else {
            if !current.is_empty() { current.push(' '); }
            current.push_str(&sentence);
            count += n;
        }
    }
    if !current.is_empty() { output.push(current.trim().to_owned()); }
    output
}

fn is_abbreviation(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    matches!(lower.as_str(),
        "mr." | "mrs." | "ms." | "dr." | "prof." | "sr." | "jr." | "st." |
        "vs." | "e." | "i." | "e.g." | "i.e." | "u.s." | "u.k." |
        "no." | "fig." | "inc." | "ltd." | "etc."
    ) || (token.len() == 2 && token.ends_with('.')
        && token.chars().next().map(|c| c.is_ascii_uppercase()).unwrap_or(false))
}

fn split_sentences(text: &str) -> Vec<String> {
    let mut output = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        current.push(ch);
        if !matches!(ch, '.' | '!' | '?') { continue; }

        if ch == '.' {
            let previous = current.chars().rev().nth(1);
            let next = chars.peek().copied();
            let is_decimal = previous.map(|c| c.is_ascii_digit()).unwrap_or(false)
                && next.map(|c| c.is_ascii_digit()).unwrap_or(false);
            let token = current.split_whitespace().last().unwrap_or("");
            if is_decimal || is_abbreviation(token) { continue; }
        }

        while matches!(chars.peek(), Some(&'"') | Some(&'”') | Some(&'’') | Some(&')') | Some(&']')) {
            if let Some(ch) = chars.next() { current.push(ch); }
        }
        if chars.peek().map(|c| c.is_whitespace()).unwrap_or(true) {
            if !current.trim().is_empty() { output.push(current.trim().to_owned()); }
            current.clear();
        }
    }
    if !current.trim().is_empty() { output.push(current.trim().to_owned()); }
    output
}

fn split_by_words(text: &str, limit: usize) -> Vec<String> {
    let mut output = Vec::new();
    let mut current = Vec::new();
    for word in text.split_whitespace() {
        current.push(word);
        if current.len() >= limit {
            output.push(current.join(" "));
            current.clear();
        }
    }
    if !current.is_empty() { output.push(current.join(" ")); }
    output
}

fn merge_to_limit(segments: Vec<String>, limit: usize) -> Vec<String> {
    if segments.len() <= limit { return segments; }
    let total = segments.len();
    let size = limit.max(1);
    let mut groups = vec![String::new(); size];
    for (i, segment) in segments.into_iter().enumerate() {
        let bucket = i * size / total;
        if !groups[bucket].is_empty() { groups[bucket].push_str("\n\n"); }
        groups[bucket].push_str(&segment);
    }
    groups.into_iter().filter(|s| !s.is_empty()).collect()
}

fn word_count(text: &str) -> usize { text.split_whitespace().count() }

fn normalize_phrase(text: &str) -> String {
    let mut normalized = String::new();
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            if pending_space && !normalized.is_empty() { normalized.push(' '); }
            pending_space = false;
            normalized.extend(ch.to_lowercase());
        } else {
            pending_space = true;
        }
    }
    normalized
}

fn hits<'a>(text: &str, terms: &'a [&'a str]) -> Vec<&'a str> {
    let normalized = format!(" {} ", normalize_phrase(text));
    terms.iter().copied().filter(|term| {
        let needle = format!(" {} ", normalize_phrase(term));
        !needle.trim().is_empty() && normalized.contains(&needle)
    }).collect()
}

fn years(text: &str) -> usize {
    text.split_whitespace().filter(|token| {
        let digits: String = token.chars().filter(char::is_ascii_digit).collect();
        digits.len() == 4 && digits.parse::<u32>()
            .map(|year| (1800..=2100).contains(&year)).unwrap_or(false)
    }).count()
}

fn numbers(text: &str) -> usize {
    text.split_whitespace().filter(|token| {
        if !token.chars().any(|c| c.is_ascii_digit()) { return false; }
        let digits: String = token.chars().filter(char::is_ascii_digit).collect();
        !(digits.len() == 4 && digits.parse::<u32>()
            .map(|year| (1800..=2100).contains(&year)).unwrap_or(false))
    }).count()
}

fn truncate(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() { format!("{head}…") } else { head }
}

fn title(text: &str) -> String {
    let first = split_sentences(text).into_iter().next().unwrap_or_else(|| text.to_owned());
    truncate(&first.split_whitespace().take(10).collect::<Vec<_>>().join(" "), 88)
}

fn analyze_segment(text: &str, index: usize, total: usize, style: &str) -> Value {
    let s = text.to_lowercase();
    let source = hits(&s, &[
        "newspaper","headline","article","report","tweet","post","social media",
        "press release","official statement","official document","court filing",
        "letter","interview","published","announcement","memo","filing","document","record"
    ]);
    let attribution = hits(&s, &[
        "according to","as reported by","the statement said","the report says",
        "in an interview","the document states","the article says"
    ]);
    let chronology = hits(&s, &[
        "first","then","later","afterward","afterwards","before","eventually",
        "finally","next","meanwhile","subsequently","by then","in the same year"
    ]);
    let data = hits(&s, &[
        "percent","percentage","million","billion","thousand","population","statistics",
        "data","rate","ratio","total","increased","decreased","rose","fell","growth",
        "revenue","cost","budget","average"
    ]);
    let geography = hits(&s, &[
        "map","route","border","capital","province","region","coast","river","mountain",
        "northern","southern","eastern","western","north","south","east","west",
        "located","distance","kilometer","kilometre","kilometers","kilometres"
    ]);
    let comparison = hits(&s, &[
        "versus","vs.","compared to","compared with","in contrast","unlike","whereas",
        "more than","less than","higher than","lower than","doubled","twice as"
    ]);
    let quote = hits(&s, &["said","stated","remarked","declared","quoted","quote","told reporters","told the"]);
    let people = hits(&s, &[
        "president","prime minister","minister","leader","founder","scientist","activist",
        "commander","historian","speaker","dr.","mr.","mrs.","professor","biography","born"
    ]);
    let process = hits(&s, &[
        "because","therefore","as a result","led to","resulted in","caused",
        "process","how it works","steps","system","mechanism","stages","works by"
    ]);

    let source_score = source.len() * 2 + attribution.len();
    let timeline_score = years(&s) * 2 + chronology.len();
    let numeric_count = numbers(&s);
    let data_score = if numeric_count > 0 && !data.is_empty() {
        numeric_count.min(4) + data.len()
    } else if data.len() >= 2 { data.len() } else { 0 };
    let map_score = geography.len();
    let comparison_score = comparison.len() * 2;
    let has_quotes = s.contains('"') || s.contains('“') || s.contains('”');
    let quote_score = quote.len() + if has_quotes { 2 } else { 0 };

    let candidates = [
        Candidate { key:"source_card", score:source_score,
            reason:"The narration refers to a publication, public statement, interview or document. Show the original source only after locating and verifying it.",
            searches:&["source-card","newspaper","social-post","document"],
            treatments:&["Recreate the verified source as a clean evidence card","Preserve author or publication attribution","Highlight only the relevant verified passage"],
            assets:&["Original source URL or document","Verified author or publication","Publication date where available"] },
        Candidate { key:"timeline", score:timeline_score,
            reason:"Dates or chronological language indicate that the sequence of events is important to understanding this passage.",
            searches:&["timeline","history","milestone","date"],
            treatments:&["Animate dated milestones in sequence","Connect events with a restrained timeline line"],
            assets:&["Verified event dates","Archival images for major milestones"] },
        Candidate { key:"statistics", score:data_score,
            reason:"Numbers appear alongside data or measurement language. Verify every value before turning it into a graphic.",
            searches:&["chart","statistics","counter","infographic"],
            treatments:&["Animate the key figure or comparison","Use a chart only when the underlying values are available"],
            assets:&["Verified numeric values","Units, timeframe and source for each statistic"] },
        Candidate { key:"map", score:map_score,
            reason:"Geographic language suggests that locations, borders or movement across places may be clearer on a map.",
            searches:&["map","geography","route","location"],
            treatments:&["Reveal verified locations with restrained markers","Animate a route only when its path is confirmed"],
            assets:&["Verified place names","Accurate map or geographic reference"] },
        Candidate { key:"comparison", score:comparison_score,
            reason:"The narration contrasts two or more things. A matched split-screen or side-by-side graphic may clarify the difference.",
            searches:&["comparison","split-screen","versus"],
            treatments:&["Use matched side-by-side framing","Keep labels and comparison units consistent"],
            assets:&["Verified material for each side of the comparison"] },
        Candidate { key:"quote", score:quote_score,
            reason:"Quotation marks or attribution language suggest that exact wording may deserve emphasis. Confirm the original wording and speaker first.",
            searches:&["quote","typography","text","source-card"],
            treatments:&["Use restrained quotation typography","Emphasize only the exact verified words"],
            assets:&["Verified quotation","Speaker and source attribution"] },
        Candidate { key:"portrait", score:people.len(),
            reason:"A public role or biographical reference suggests a portrait-led introduction or lower third.",
            searches:&["portrait","lower-third","profile"],
            treatments:&["Use an approved or archival portrait","Introduce the person with a concise lower third"],
            assets:&["Correct, approved portrait","Verified name and role"] },
        Candidate { key:"diagram", score:process.len(),
            reason:"Causal or process language suggests that a simple diagram could make the relationship or sequence easier to follow.",
            searches:&["diagram","process","flowchart","explainer"],
            treatments:&["Reveal the process one step at a time","Connect causes and outcomes with clear labels"],
            assets:&["Verified steps or relationships","Short labels for each stage"] }
    ];

    let mut best = &candidates[0];
    for item in candidates.iter().skip(1) {
        if item.score > best.score { best = item; }
    }
    let (primary, score, reason, searches, treatments, assets) = if best.score == 0 {
        ("broll",0usize,
         "No strong evidence, data, date, geography or comparison cue was detected. Use relevant supporting footage and restrained typography.",
         &["footage","image","parallax","background"][..],
         &["Choose footage that directly supports the narration","Use subtle camera movement only when it adds meaning"][..],
         &["Relevant, approved supporting footage or stills"][..])
    } else {
        (best.key,best.score,best.reason,best.searches,best.treatments,best.assets)
    };

    let confidence = if score == 0 { 0.38 } else { (0.52 + score as f64 * 0.07).min(0.93) };
    let confidence_label = if confidence >= 0.78 { "high" } else if confidence >= 0.58 { "medium" } else { "low" };
    let secondary: Vec<&'static str> = match (style, primary) {
        ("minimal", "broll") => vec!["clean_framing"],
        ("minimal", _) => vec!["supporting_footage"],
        ("cinematic", "source_card") => vec!["contextual_broll","subtle_paper_depth"],
        ("cinematic", "timeline") => vec!["archival_footage","restrained_camera_move"],
        ("cinematic", "statistics") => vec!["contextual_broll","restrained_number_emphasis"],
        ("cinematic", "map") => vec!["contextual_broll","subtle_map_depth"],
        ("cinematic", "comparison") => vec!["supporting_footage"],
        ("cinematic", "quote") => vec!["speaker_portrait_or_contextual_broll"],
        ("cinematic", "portrait") => vec!["slow_camera_push","nameplate"],
        ("cinematic", "diagram") => vec!["contextual_broll"],
        ("cinematic", _) => vec!["subtle_camera_motion","restrained_typography"],
        (_, "source_card") => vec!["contextual_broll"],
        (_, "timeline") => vec!["archival_footage"],
        (_, "statistics") => vec!["supporting_footage"],
        (_, "map") => vec!["contextual_broll"],
        (_, "comparison") => vec!["supporting_footage"],
        (_, "quote") => vec!["speaker_portrait_or_contextual_broll"],
        (_, "portrait") => vec!["nameplate"],
        (_, "diagram") => vec!["supporting_footage"],
        _ => vec!["restrained_typography"]
    };
    let role = if total == 1 { "opening_and_closing" }
        else if index == 1 { "opening" }
        else if index == total { "closing" }
        else { "body" };
    let (layout, visual_stack, cinematic_motion) = match primary {
        "source_card" => ("centered_evidence_card",
            &["contextual_background","verified_source_identity","verified_excerpt","focused_highlight"][..],
            "controlled_fade_and_subtle_highlight"),
        "timeline" => ("horizontal_event_timeline",
            &["archival_or_contextual_footage","date_markers","event_labels","connecting_line"][..],
            "staggered_marker_reveal"),
        "statistics" => ("data_hero",
            &["contextual_footage","hero_value","unit_and_timeframe","source_attribution"][..],
            "count_up_only_for_verified_values"),
        "map" => ("map_with_verified_markers",
            &["accurate_map","verified_location_markers","confirmed_route_if_applicable","place_labels"][..],
            "marker_reveal_route_only_if_verified"),
        "comparison" => ("matched_split_screen",
            &["left_visual","right_visual","matched_labels","comparison_emphasis"][..],
            "matched_split_reveal"),
        "quote" => ("quote_card",
            &["contextual_footage_or_portrait","verified_quote","speaker_attribution"][..],
            "gentle_quote_reveal"),
        "portrait" => ("portrait_and_lower_third",
            &["verified_portrait","nameplate","verified_role"][..],
            "slow_camera_push"),
        "diagram" => ("animated_process_diagram",
            &["process_nodes","connecting_arrows","short_labels"][..],
            "sequential_node_reveal"),
        _ => ("full_bleed_supporting_footage",
            &["supporting_footage","restrained_kinetic_typography"][..],
            "slow_push_or_parallax_when_justified")
    };
    let motion = if style == "minimal" { "static_or_soft_fade" }
        else if style == "balanced" { "subtle_reveal" }
        else { cinematic_motion };
    let motion_intensity = if style == "cinematic" && matches!(primary, "broll" | "portrait") {
        "medium"
    } else { "low" };
    let transition_searches: &[&str] = match role {
        "opening" => &["fade-in","dissolve"],
        "closing" | "opening_and_closing" => &["fade-out","dissolve"],
        _ => &["clean-cut","match-cut","cross-dissolve"]
    };

    json!({
        "sceneIndex":index,
        "sceneId":format!("scene-{index:02}"),
        "sceneRole":role,
        "title":title(text),
        "narrationText":text,
        "narrationExcerpt":truncate(text,520),
        "wordCount":word_count(text),
        "primaryVisual":primary,
        "secondaryVisuals":secondary,
        "composition":{
            "layout":layout,
            "visualStack":visual_stack,
            "motion":motion,
            "motionIntensity":motion_intensity,
            "transitionIn":if role == "opening" || role == "opening_and_closing" { "fade_from_black" } else { "cut_or_match_cut" },
            "transitionOut":if role == "closing" || role == "opening_and_closing" { "fade_to_black" } else { "cut_on_narrative_beat" }
        },
        "transitionSearches":transition_searches,
        "reason":reason,
        "visualTreatments":treatments,
        "recommendedAssets":assets,
        "registrySearches":searches,
        "detectedSignals":{
            "sources":source,
            "datesAndSequence":chronology,
            "data":data,
            "geography":geography,
            "comparison":comparison,
            "quotes":quote,
            "people":people,
            "process":process
        },
        "confidence":confidence,
        "confidenceLabel":confidence_label,
        "confidenceBasis":"heuristic_signal_strength",
        "confidenceNote":"This score measures the strength of matched wording cues. It is not factual confidence and does not verify any source or claim.",
        "verification":{
            "sourceRequired":source_score > 0,
            "quoteRequired":quote_score > 0,
            "dataRequired":data_score > 0,
            "locationRequired":map_score > 0,
            "note":"This planner does not verify external sources, quotations, identities, dates, locations or numerical claims."
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_reference_is_flagged_for_verification() {
        let result = analyze(&json!({"script":"The newspaper published an official report about the decision."})).unwrap();
        assert_eq!(result["scenes"][0]["primaryVisual"], "source_card");
        assert!(result["scenes"][0]["verification"]["sourceRequired"].as_bool().unwrap());
        assert!(result["scenes"][0].get("sourceUrl").is_none());
    }

    #[test]
    fn dates_and_chronology_select_a_timeline() {
        let result = analyze(&json!({"script":"First, the 1947 decision changed policy. Later, in 1948, the committee met again."})).unwrap();
        assert_eq!(result["scenes"][0]["primaryVisual"], "timeline");
    }

    #[test]
    fn data_language_and_numbers_select_statistics() {
        let result = analyze(&json!({"script":"Population rose to 3 million from 2 million, a 50 percent increase."})).unwrap();
        assert_eq!(result["scenes"][0]["primaryVisual"], "statistics");
        assert!(result["scenes"][0]["verification"]["dataRequired"].as_bool().unwrap());
    }

    #[test]
    fn geographic_language_selects_a_map() {
        let result = analyze(&json!({"script":"The route crossed the border into the northern province before reaching the capital."})).unwrap();
        assert_eq!(result["scenes"][0]["primaryVisual"], "map");
    }

    #[test]
    fn scene_limit_groups_segments_without_losing_words() {
        let script = "The first event changed the plan.\n\nThe second event followed soon after.\n\nThe third event changed the outcome.\n\nThe final event closed the sequence.";
        let result = analyze(&json!({"script":script,"maxScenes":2})).unwrap();
        assert_eq!(result["sceneCount"], 2);
        assert!(result["segmentsGrouped"].as_bool().unwrap());
        let planned = result["scenes"].as_array().unwrap().iter()
            .map(|scene| scene["wordCount"].as_u64().unwrap() as usize).sum::<usize>();
        assert_eq!(planned, word_count(script));
    }

    #[test]
    fn minimal_style_limits_secondary_visuals() {
        let result = analyze(&json!({"script":"The official report described the change.","style":"minimal"})).unwrap();
        assert!(result["scenes"][0]["secondaryVisuals"].as_array().unwrap().len() <= 1);
    }

    #[test]
    fn empty_script_is_rejected() {
        assert!(analyze(&json!({"script":"  "})).is_err());
    }

    #[test]
    fn keyword_matching_uses_word_boundaries() {
        let result = analyze(&json!({
            "script":"This documentary uses separate prose to explain the story."
        })).unwrap();
        assert_eq!(result["scenes"][0]["primaryVisual"], "broll");
        assert_eq!(result["scenes"][0]["detectedSignals"]["sources"].as_array().unwrap().len(), 0);
        assert_eq!(result["scenes"][0]["detectedSignals"]["data"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn sentence_splitting_preserves_common_abbreviations_and_decimals() {
        let sentences = split_sentences("Dr. Smith measured 2.5 units. The U.S. report followed.");
        assert_eq!(sentences, vec![
            "Dr. Smith measured 2.5 units.",
            "The U.S. report followed."
        ]);
    }

    #[test]
    fn full_scene_narration_is_preserved() {
        let script = "narration ".repeat(90);
        let result = analyze(&json!({"script":script})).unwrap();
        let narration = result["scenes"][0]["narrationText"].as_str().unwrap();
        assert_eq!(narration, script.trim());
        assert!(narration.len() > 520);
    }

    #[test]
    fn one_scene_is_marked_as_both_opening_and_closing() {
        let result = analyze(&json!({"script":"A short documentary opening."})).unwrap();
        assert_eq!(result["scenes"][0]["sceneRole"], "opening_and_closing");
        assert_eq!(result["scenes"][0]["composition"]["transitionIn"], "fade_from_black");
        assert_eq!(result["scenes"][0]["composition"]["transitionOut"], "fade_to_black");
    }
}
