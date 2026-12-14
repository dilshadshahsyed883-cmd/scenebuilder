// SPDX-License-Identifier: AGPL-3.0-or-later
//! Narration-aware keyword matching and shot alignment for C Builder.
//! Matching is deliberately constrained to keyword groups already present in
//! the scanned media library; transcript text can never create a media group.
use crate::c_builder::{Asset, Shot};
use concat_project::planning::{KeywordSelection, MediaSelection, Profile};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, hash_map::DefaultHasher},
    fs,
    hash::{Hash, Hasher},
    path::Path,
};

#[derive(Clone, Debug)]
pub struct TranscriptSegment {
    pub id: String,
    pub has_source_id: bool,
    pub start_us: u64,
    pub end_us: u64,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct NarrationAnalysis {
    pub segments: Vec<TranscriptSegment>,
    pub context: String,
    pub signature: String,
    pub has_segment_ids: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SegmentKeywords {
    pub start_us: u64,
    pub end_us: u64,
    pub groups: BTreeSet<String>,
}

#[derive(Clone, Debug, Default)]
pub struct KeywordAlignment {
    pub segments: Vec<SegmentKeywords>,
    pub image_scores: BTreeMap<String, u64>,
    pub video_scores: BTreeMap<String, u64>,
    pub matched_groups: usize,
    /// Match confidence keyed by transcript interval and media keyword (0–100).
    pub confidence_by_segment: BTreeMap<(u64, u64, String), u8>,
    /// Distinct media terms whose phonetic code collides with another term.
    /// Fuzzy matching is disabled for these terms; exact matches still work.
    pub ambiguous_phonetic_terms: usize,
}

fn time_us(row: &Value, seconds_key: &str, millis_key: &str, duration_us: u64) -> Option<u64> {
    if let Some(value) = row.get(millis_key).and_then(Value::as_f64).filter(|value| value.is_finite() && *value >= 0.0) {
        return (value <= duration_us as f64 / 1000.0 + 1.0)
            .then(|| (value * 1000.0).round().min(duration_us as f64) as u64);
    }
    let seconds_name=format!("{seconds_key}Seconds");
    let seconds = row.get(&seconds_name).or_else(||row.get(seconds_key))?.as_f64()?;
    (seconds.is_finite() && seconds >= 0.0 && seconds * 1_000_000.0 <= duration_us as f64 + 1000.0)
        .then(|| (seconds * 1_000_000.0).round().min(duration_us as f64) as u64)
}

fn transcript_rows(value: &Value) -> Option<&Vec<Value>> {
    crate::c_builder_input::transcript_rows(value)
}

/// Read the audio's same-stem JSON sidecar. A missing sidecar is normal and
/// leaves the existing non-intelligent C Builder workflow unchanged.
/// Canonical parser and validator for every C Builder narration-JSON consumer.
/// The sidecar is optional; when present, every row must pass the same validation.
pub fn load_for_audio(audio: &Path, duration_seconds: f64) -> Result<Option<NarrationAnalysis>, String> {
    if !duration_seconds.is_finite() || duration_seconds <= 0.0 || duration_seconds > 86_400.0 {
        return Err("Narration duration is outside the supported range".into());
    }
    let path=audio.with_extension("json");
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind()==std::io::ErrorKind::NotFound=>Ok(None),
        // Only an absent automatic sidecar is optional. Explicit selections,
        // unreadable files, invalid JSON and unsafe files still report errors.
        _=>load_from_json_path(&path,duration_seconds),
    }
}

/// Load a reusable narration transcript JSON selected independently of the
/// audio filename. Both automatic sidecars and explicit selections share the
/// same canonical validation and matching parser.
pub fn load_from_json_path(json_path: &Path, duration_seconds: f64) -> Result<Option<NarrationAnalysis>, String> {
    if !duration_seconds.is_finite() || duration_seconds <= 0.0 || duration_seconds > 86_400.0 {
        return Err("Narration duration is outside the supported range".into());
    }
    let metadata = match fs::symlink_metadata(json_path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err("Selected narration JSON was not found".into()),
        Err(error) => return Err(format!("Could not inspect narration JSON: {error}")),
        Ok(metadata) => metadata,
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("Narration JSON must be a regular, non-symlink file".into());
    }
    if metadata.len() > 16 * 1024 * 1024 {
        return Err("Narration JSON exceeds the 16 MiB processing limit".into());
    }
    let bytes = fs::read(json_path).map_err(|error| format!("Could not read narration JSON: {error}"))?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("Narration JSON is invalid: {error}"))?;
    let normalized = crate::c_builder_input::transcript_payload(&value);
    let duration_us = (duration_seconds * 1_000_000.0).round() as u64;
    let rows = transcript_rows(&normalized).ok_or("Narration JSON contains no segments, cues or sourceSegments")?;
    if rows.is_empty() || rows.len() > 100_000 {
        return Err("Narration JSON has an invalid segment count".into());
    }
    let mut segments = Vec::with_capacity(rows.len());
    let mut previous_start = 0_u64;
    let mut has_segment_ids = true;
    for (index, row) in rows.iter().enumerate() {
        let text = row.get("text").or_else(|| row.get("caption")).or_else(|| row.get("content"))
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty() && text.len() <= 8192)
            .ok_or_else(|| format!("Segment {index} has missing, empty or oversized caption text"))?;
        let start_us = time_us(row, "start", "startMs", duration_us)
            .ok_or_else(|| format!("Segment {index} has an invalid start timestamp"))?;
        let end_us = time_us(row, "end", "endMs", duration_us)
            .ok_or_else(|| format!("Segment {index} has an invalid end timestamp"))?;
        // Segments must be ordered by start time, but their end times may
        // overlap or nest. Matching later unions intervals to avoid double-counting.
        if end_us <= start_us || start_us < previous_start {
            return Err(format!("Segment {index} has invalid, unordered or reversed timestamps"));
        }
        let source_id = row.get("id").or_else(|| row.get("segmentId"))
            .map(|value| value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string()))
            .filter(|id| !id.trim().is_empty());
        if source_id.is_none() { has_segment_ids = false; }
        segments.push(TranscriptSegment {
            id: source_id.clone().unwrap_or_else(|| format!("segment-{}", index + 1)),
            has_source_id: source_id.is_some(),
            start_us, end_us, text: text.to_owned(),
        });
        previous_start = start_us;
    }
    let context = ["title", "topic", "subject", "description"]
        .iter().filter_map(|key| normalized.get(*key).and_then(Value::as_str))
        .collect::<Vec<_>>().join(" ");
    let context = context.chars().take(8192).collect::<String>();
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    Ok(Some(NarrationAnalysis {
        segments, context, signature: format!("{:016x}", hasher.finish()), has_segment_ids,
    }))
}

fn tokens(input: &str) -> Vec<String> {
    let mut output = Vec::new();
    let mut word = String::new();
    for character in input.chars().flat_map(char::to_lowercase) {
        if character.is_alphanumeric() {
            word.push(character);
        } else if !word.is_empty() {
            output.push(std::mem::take(&mut word));
        }
    }
    if !word.is_empty() { output.push(word); }
    output
}

fn edit_distance_within(left: &str, right: &str, limit: usize) -> bool {
    if left == right { return true; }
    if left.chars().count().abs_diff(right.chars().count()) > limit { return false; }
    let a: Vec<char> = left.chars().collect();
    let b: Vec<char> = right.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        current[0] = i + 1;
        let mut row_min = current[0];
        for (j, cb) in b.iter().enumerate() {
            current[j + 1] = (previous[j + 1] + 1)
                .min(current[j] + 1)
                .min(previous[j] + usize::from(ca != cb));
            row_min = row_min.min(current[j + 1]);
        }
        if row_min > limit { return false; }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.len()] <= limit
}

fn adjacent_transposition(left: &str, right: &str) -> bool {
    let a=left.chars().collect::<Vec<_>>();
    let b=right.chars().collect::<Vec<_>>();
    if a.len()!=b.len() || a.len()<4 {return false;}
    let differences=a.iter().zip(&b).enumerate()
        .filter_map(|(index,(left,right))|(left!=right).then_some(index))
        .collect::<Vec<_>>();
    differences.len()==2
        && differences[1]==differences[0]+1
        && a[differences[0]]==b[differences[1]]
        && a[differences[1]]==b[differences[0]]
}

fn phonetic_code(word: &str) -> String {
    let mut chars = word.chars().filter(|character| character.is_ascii_alphabetic());
    let Some(first) = chars.next() else { return String::new(); };
    let mut code = String::new();
    code.push(first.to_ascii_uppercase());
    let mut previous = match first.to_ascii_lowercase() {
        'b'|'f'|'p'|'v' => 1, 'c'|'g'|'j'|'k'|'q'|'s'|'x'|'z' => 2,
        'd'|'t' => 3, 'l' => 4, 'm'|'n' => 5, 'r' => 6, _ => 0,
    };
    for character in chars {
        let digit = match character.to_ascii_lowercase() {
            'b'|'f'|'p'|'v' => 1, 'c'|'g'|'j'|'k'|'q'|'s'|'x'|'z' => 2,
            'd'|'t' => 3, 'l' => 4, 'm'|'n' => 5, 'r' => 6, _ => 0,
        };
        if digit != 0 && digit != previous {
            code.push(char::from_digit(digit, 10).unwrap_or('0'));
        }
        previous = digit;
        if code.len() == 4 { break; }
    }
    while code.len() < 4 { code.push('0'); }
    code
}

fn token_match_confidence(keyword: &str, caption: &str, allow_fuzzy: bool) -> u8 {
    if keyword == caption { return 100; }
    if !allow_fuzzy { return 0; }
    let keyword_len = keyword.chars().count();
    let caption_len = caption.chars().count();
    if keyword_len.min(caption_len) < 4 { return 0; }
    let limit = if keyword_len.max(caption_len) >= 9 { 2 } else { 1 };
    if edit_distance_within(keyword, caption, limit) { return 92; }
    if adjacent_transposition(keyword,caption) { return 90; }
    if keyword_len >= 5 && caption_len >= 5 {
        let left=phonetic_code(keyword);
        let right=phonetic_code(caption);
        if !left.is_empty() && left==right { return 72; }
    }
    0
}

#[derive(Clone, Copy, Debug)]
struct PhraseMatch {
    end: usize,
    confidence: u8,
}

fn matched_phrase_matches(
    phrase: &[String],
    caption: &[String],
    ambiguous_phonetic_tokens: &BTreeSet<String>,
) -> Vec<PhraseMatch> {
    let mut matches = Vec::new();
    if phrase.is_empty() || caption.is_empty() { return matches; }
    let mut start = 0usize;
    while start < caption.len() {
        let mut cursor = start;
        let mut last_match = None;
        let mut phrase_confidence = 100u8;
        let mut matched = true;
        for word in phrase {
            let end = (cursor + 3).min(caption.len());
            let allow_fuzzy = !ambiguous_phonetic_tokens.contains(word);
            let found = (cursor..end)
                .filter_map(|index| {
                    let confidence=token_match_confidence(word,&caption[index],allow_fuzzy);
                    (confidence>0).then_some((index,confidence))
                })
                .max_by(|left,right| left.1.cmp(&right.1).then_with(|| right.0.cmp(&left.0)));
            if let Some((index,confidence)) = found {
                cursor = index + 1;
                last_match = Some(index);
                phrase_confidence = phrase_confidence.min(confidence);
            } else {
                matched = false;
                break;
            }
        }
        if matched {
            if let Some(index) = last_match {
                matches.push(PhraseMatch{end:index,confidence:phrase_confidence});
            }
            // Advance past the complete match so one spoken name is not
            // counted again from each of the preceding two window positions.
            start = cursor;
        } else {
            start += 1;
        }
    }
    matches
}


fn safe_phrase_acronym(acronym: &str) -> bool {
    acronym.chars().count() >= 3
        && !matches!(acronym,
            "all" | "and" | "are" | "but" | "can" | "few" | "for" | "get" |
            "got" | "had" | "has" | "her" | "him" | "his" | "how" | "its" |
            "let" | "new" | "not" | "now" | "old" | "one" | "our" | "out" |
            "own" | "say" | "see" | "she" | "the" | "too" | "use" | "was" |
            "way" | "who" | "why" | "yes" | "yet" | "you")
}

fn occurrence_matches(
    phrase: &[String],
    caption: &[String],
    ambiguous_phonetic_tokens: &BTreeSet<String>,
) -> (u64, u8) {
    if phrase.is_empty() || caption.is_empty() { return (0, 0); }
    // Multi-word initials are accepted only when they are long enough to be
    // a meaningful acronym. Two-letter initials such as "IS", "AS" and "NO"
    // collide with ordinary words and must never create media matches.
    if phrase.len() >= 2 {
        let acronym = phrase.iter().filter_map(|word| word.chars().next()).collect::<String>();
        if safe_phrase_acronym(&acronym) && caption.iter().any(|word| *word == acronym) {
            return (1, 96);
        }
    }
    // Also match a short media-group acronym against the spoken expanded name.
    if phrase.len() == 1 && phrase[0].chars().count() >= 2 && phrase[0].chars().count() <= 6 {
        for start in 0..caption.len() {
            for length in 2..=5 {
                let end = start.saturating_add(length);
                if end > caption.len() { break; }
                let acronym = caption[start..end].iter()
                    .filter_map(|word| word.chars().next())
                    .collect::<String>();
                if acronym == phrase[0] { return (1, 96); }
            }
        }
    }
    let matches=matched_phrase_matches(phrase,caption,ambiguous_phonetic_tokens);
    if matches.is_empty() { return (0, 0); }
    let confidence=matches.iter().map(|matched|u64::from(matched.confidence)).sum::<u64>()
        / matches.len() as u64;
    (matches.len() as u64,confidence as u8)
}

fn occurrence_count_exact_tokens(phrase: &[String], caption: &[String]) -> u64 {
    occurrence_matches(phrase,caption,&BTreeSet::new()).0
}

fn occurrence_count_exact(keyword: &str, caption: &[String]) -> u64 {
    occurrence_count_exact_tokens(&tokens(keyword), caption)
}
/// Alias fallback for callers that have no competing media-group vocabulary.
/// The full library matcher below applies the stricter uniqueness check itself.
fn occurrence_count(keyword: &str, caption: &[String]) -> u64 {
    let count = occurrence_count_exact(keyword, caption);
    if count > 0 { return count; }
    let phrase = tokens(keyword);
    if phrase.len() > 1 {
        if let Some(last) = phrase.last().filter(|word| word.chars().count() >= 5) {
            // A surname-only reference may match the exact surname. Fuzzy
            // phonetic aliases are resolved in match_assets only after a
            // full-name occurrence establishes the transcript's spelling.
            return caption.iter().filter(|word| word.as_str() == last.as_str()).count() as u64;
        }
    }
    0
}


/// Shared matcher used by JSON analysis and weighted media alignment.
pub fn caption_matches_group(caption: &str, group: &str) -> bool {
    occurrence_count(group, &tokens(caption)) > 0
}

fn emphasis(text: &str) -> bool {
    let words = tokens(text);
    const EMPHASIS: &[&str] = &[
        "important", "importance", "key", "main", "major", "central", "crucial",
        "significant", "decisive", "decision", "announced", "revealed", "controversy",
        "turning", "reason", "because", "breakthrough",
    ];
    words.iter().any(|word| EMPHASIS.contains(&word.as_str()))
}

fn union_duration_us(mut ranges: Vec<(u64, u64)>) -> u64 {
    ranges.sort_unstable();
    let mut total = 0_u64;
    let mut active: Option<(u64, u64)> = None;
    for (start, end) in ranges {
        if end <= start { continue; }
        match active {
            Some((lo, hi)) if start <= hi => active = Some((lo, hi.max(end))),
            Some((lo, hi)) => {
                total = total.saturating_add(hi.saturating_sub(lo));
                active = Some((start, end));
            }
            None => active = Some((start, end)),
        }
    }
    if let Some((lo, hi)) = active {
        total = total.saturating_add(hi.saturating_sub(lo));
    }
    total
}

pub fn match_assets(analysis: &NarrationAnalysis, assets: &[Asset]) -> KeywordAlignment {
    let mut groups = BTreeMap::<String, (bool, bool)>::new();
    for asset in assets {
        let entry = groups.entry(asset.keyword.clone()).or_default();
        if asset.kind == "image" { entry.0 = true; }
        if asset.kind == "video" { entry.1 = true; }
    }
    // Tokenize every media group once. Large narration JSON files may contain
    // tens of thousands of segments, so avoid repeating keyword normalization
    // and phrase tokenization inside the segment-by-group matching loop.
    let group_phrases=groups.keys().map(|keyword|(keyword.clone(),tokens(keyword)))
        .collect::<BTreeMap<_,_>>();

    // A phonetic code shared by distinct media terms is ambiguous. Keep exact
    // spelling matches, but disable all fuzzy matching for those terms so a
    // spoken near-match cannot activate two unrelated media groups.
    let mut phonetic_owners=BTreeMap::<String,BTreeSet<String>>::new();
    for word in group_phrases.values().flat_map(|phrase|phrase.iter()) {
        if word.chars().count() >= 5 {
            let code=phonetic_code(word);
            if !code.is_empty() {
                phonetic_owners.entry(code).or_default().insert(word.clone());
            }
        }
    }
    let ambiguous_phonetic_tokens=phonetic_owners.values()
        .filter(|owners|owners.len()>1)
        .flat_map(|owners|owners.iter().cloned())
        .collect::<BTreeSet<_>>();

    // A misspelled surname is accepted only after the same spelling has been
    // observed as part of a successful full-name match in this narration.
    let mut alias_variants = BTreeMap::<String, BTreeSet<String>>::new();
    for (keyword, phrase) in &group_phrases {
        if phrase.len() > 1 {
            if let Some(last) = phrase.last().filter(|word| word.chars().count() >= 5) {
                alias_variants.entry(keyword.clone()).or_default().insert(last.clone());
            }
        }
    }

    // Resolve full phrases first and learn only the final-token spellings that
    // occur in those full-phrase matches. Potential surname-only fuzzy matches
    // are held until the learned variants can be proven unique across the library.
    let mut segment_matches = vec![BTreeMap::<String, u64>::new(); analysis.segments.len()];
    let mut segment_confidence = vec![BTreeMap::<String, u8>::new(); analysis.segments.len()];
    let mut pending_alias_matches = Vec::<(usize, String, BTreeMap<String, (u64, u8)>)>::new();
    for (segment_index, segment) in analysis.segments.iter().enumerate() {
        let caption = tokens(&segment.text);
        for keyword in groups.keys() {
            let phrase = &group_phrases[keyword];
            let (match_count,confidence)=occurrence_matches(phrase,&caption,&ambiguous_phonetic_tokens);
            if match_count > 0 {
                segment_matches[segment_index].insert(keyword.clone(), match_count);
                segment_confidence[segment_index].insert(keyword.clone(),confidence);
                if phrase.len() > 1 {
                    if let Some(variants) = alias_variants.get_mut(keyword) {
                        for matched in matched_phrase_matches(phrase,&caption,&ambiguous_phonetic_tokens) {
                            variants.insert(caption[matched.end].clone());
                        }
                    }
                }
            } else if let Some(last) = phrase.last()
                .filter(|last| phrase.len() > 1 && last.chars().count() >= 5)
            {
                let mut candidates = BTreeMap::<String, (u64, u8)>::new();
                let allow_fuzzy=!ambiguous_phonetic_tokens.contains(last);
                for word in &caption {
                    let confidence=token_match_confidence(last,word,allow_fuzzy);
                    if confidence>0 {
                        let entry=candidates.entry(word.clone()).or_default();
                        entry.0=entry.0.saturating_add(1);
                        entry.1=entry.1.max(confidence);
                    }
                }
                if !candidates.is_empty() {
                    pending_alias_matches.push((segment_index, keyword.clone(), candidates));
                }
            }
        }
    }

    // A learned spelling must still be unique across all available media groups.
    let mut alias_variant_owners = BTreeMap::<String, usize>::new();
    for variants in alias_variants.values() {
        for variant in variants {
            *alias_variant_owners.entry(variant.clone()).or_default() += 1;
        }
    }
    for (segment_index, keyword, candidates) in pending_alias_matches {
        let Some(variants) = alias_variants.get(&keyword) else { continue; };
        let mut count=0u64;
        let mut confidence_total=0u128;
        for (candidate,(occurrences,confidence)) in candidates {
            if variants.contains(&candidate)
                && alias_variant_owners.get(&candidate).copied() == Some(1)
            {
                count=count.saturating_add(occurrences);
                confidence_total=confidence_total.saturating_add(
                    u128::from(occurrences)*u128::from(confidence)
                );
            }
        }
        if count>0 {
            segment_matches[segment_index].insert(keyword.clone(),count);
            segment_confidence[segment_index].insert(
                keyword,
                (confidence_total/u128::from(count)).min(100) as u8
            );
        }
    }

    let mut alignment = KeywordAlignment::default();
    alignment.ambiguous_phonetic_terms=ambiguous_phonetic_tokens.len();
    let mut quarters = BTreeMap::<String, BTreeSet<u8>>::new();
    let mut coverage = BTreeMap::<String, u64>::new();
    let mut duration_ranges = BTreeMap::<String, Vec<(u64, u64)>>::new();
    let mut mentions = BTreeMap::<String, u64>::new();
    let mut emphasized = BTreeMap::<String, u64>::new();
    let context_tokens = tokens(&analysis.context);
    let duration = analysis.segments.iter().map(|segment|segment.end_us).max().unwrap_or(1).max(1);

    for (segment_index, segment) in analysis.segments.iter().enumerate() {
        let matched = SegmentKeywords {
            start_us: segment.start_us,
            end_us: segment.end_us,
            groups: segment_matches[segment_index].keys().cloned().collect(),
        };
        for (keyword, count) in &segment_matches[segment_index] {
            let confidence=segment_confidence[segment_index].get(keyword).copied().unwrap_or(100);
            alignment.confidence_by_segment
                .entry((segment.start_us,segment.end_us,keyword.clone()))
                .and_modify(|existing|*existing=(*existing).max(confidence))
                .or_insert(confidence);
            *coverage.entry(keyword.clone()).or_default() += 1;
            duration_ranges.entry(keyword.clone()).or_default()
                .push((segment.start_us, segment.end_us));
            *mentions.entry(keyword.clone()).or_default() += *count;
            let quarter = ((segment.start_us.saturating_mul(4) / duration).min(3)) as u8;
            quarters.entry(keyword.clone()).or_default().insert(quarter);
            if emphasis(&segment.text) {
                *emphasized.entry(keyword.clone()).or_default() += 1;
            }
        }
        alignment.segments.push(matched);
    }

    // Transcript segments can overlap (speaker overlap, duplicated caption rows).
    // Count the union of matched intervals so overlapping captions do not inflate
    // a keyword's importance or distort its automatic percentage.
    let duration_coverage = duration_ranges.into_iter()
        .map(|(keyword, ranges)| (keyword, union_duration_us(ranges)))
        .collect::<BTreeMap<_, _>>();
    for (keyword, (has_images, has_videos)) in groups {
        let frequency = mentions.get(&keyword).copied().unwrap_or(0);
        if frequency == 0 { continue; }
        let coverage_score = coverage.get(&keyword).copied().unwrap_or(0);
        let spread = quarters.get(&keyword).map_or(0, |set| set.len() as u64);
        let emphasis_score = emphasized.get(&keyword).copied().unwrap_or(0);
        let phrase = &group_phrases[&keyword];
        let context_exact = occurrence_matches(phrase,&context_tokens,&ambiguous_phonetic_tokens).0;
        let context_count = if context_exact > 0 {
            context_exact
        } else {
            alias_variants.get(&keyword).map_or(0, |variants| {
                context_tokens.iter().filter(|word| {
                    variants.contains(*word)
                        && alias_variant_owners.get(*word).copied() == Some(1)
                }).count() as u64
            })
        };
        let story_context_score = context_count.saturating_mul(5);
        // Approximate time-on-topic from matched transcript segments. The cap
        // prevents one unusually long caption from overwhelming every other signal.
        let duration_score = (duration_coverage.get(&keyword).copied().unwrap_or(0) / 1_000_000).min(120);
        // Frequency + coverage + time-on-topic + spread + contextual emphasis + story metadata.
        let base_score = frequency.saturating_mul(2)
            .saturating_add(coverage_score.saturating_mul(3))
            .saturating_add(duration_score)
            .saturating_add(spread.saturating_mul(2))
            .saturating_add(emphasis_score.saturating_mul(2))
            .saturating_add(story_context_score)
            .max(1);
        // Confidence scales the complete group score, not just mention count,
        // so a weak phonetic match cannot receive the same automatic share as
        // an exact transcript match.
        let (confidence_total,matched_duration)=alignment.confidence_by_segment.iter()
            .filter(|((_,_,matched_keyword),_)|matched_keyword==&keyword)
            .fold((0u128,0u128),|(weighted,total),((start,end,_),confidence)|{
                let duration=u128::from((*end).saturating_sub(*start));
                (weighted.saturating_add(duration.saturating_mul(u128::from(*confidence))),
                    total.saturating_add(duration))
            });
        let average_confidence=if matched_duration>0 {
            (confidence_total/matched_duration).min(100) as u64
        } else { 100 };
        let score=base_score.saturating_mul(average_confidence).saturating_add(50)/100;
        if has_images { alignment.image_scores.insert(keyword.clone(), score); }
        if has_videos { alignment.video_scores.insert(keyword, score); }
    }
    alignment.matched_groups = alignment.image_scores.keys().chain(alignment.video_scores.keys())
        .collect::<BTreeSet<_>>().len();
    alignment
}

fn percentages(scores: &BTreeMap<String, u64>) -> BTreeMap<String, u32> {
    if scores.is_empty() { return BTreeMap::new(); }
    let total: u128 = scores.values().map(|score| *score as u128).sum();
    if total == 0 { return BTreeMap::new(); }
    let mut rows: Vec<(String, u32, u128)> = scores.iter().map(|(name, score)| {
        let numerator = *score as u128 * 100;
        (name.clone(), (numerator / total) as u32, numerator % total)
    }).collect();
    let allocated: u32 = rows.iter().map(|row| row.1).sum();
    let mut order: Vec<usize> = (0..rows.len()).collect();
    order.sort_by(|a, b| rows[*b].2.cmp(&rows[*a].2).then_with(|| rows[*a].0.cmp(&rows[*b].0)));
    for index in order.into_iter().take((100 - allocated) as usize) { rows[index].1 += 1; }
    rows.into_iter().map(|(name, weight, _)| (name, weight)).collect()
}

pub fn automatic_selection(alignment: &KeywordAlignment, videos_enabled: bool) -> MediaSelection {
    let mut selection = MediaSelection { videos_enabled, ..Default::default() };
    for (keyword, weight) in percentages(&alignment.image_scores) {
        selection.images.insert(keyword, KeywordSelection { selected: true, weight });
    }
    for (keyword, weight) in percentages(&alignment.video_scores) {
        selection.videos.insert(keyword, KeywordSelection { selected: true, weight });
    }
    selection.normalize();
    selection
}

/// Prepare the same authored profile for Home, Live MCP and Headless MCP.
/// A present selection is explicit (including unchecked groups), so automatic
/// matching may initialize a missing selection but must never replace one.
/// Prepare a profile using a previously computed narration alignment.
/// Interactive callers must use this variant so fuzzy matching never blocks
/// the UI or repeats work already completed by the narration/library workers.
pub fn prepare_profile_with_alignment(
    profile: &mut Profile,
    alignment: Option<&KeywordAlignment>,
    fallback_video_percent: u32,
) -> Result<(), String> {
    profile.validate()?;
    if profile.media_selection.is_none() {
        profile.media_selection = Some(match alignment {
            Some(alignment) => automatic_selection(alignment, !alignment.video_scores.is_empty()),
            None => MediaSelection::default(),
        });
    }
    profile.media_selection.as_mut().expect("selection prepared").normalize();
    if let Some(selection) = profile.intro_selection.as_mut() { selection.normalize(); }
    // Store the authored percentage even while videos are disabled. The planner
    // applies the temporary zero-video constraint without erasing this setting.
    profile.overall_video_percent.get_or_insert(fallback_video_percent.min(100));
    profile.validate()
}

/// Convenience path for headless callers that do not have a UI worker cache.
/// Interactive GUI/MCP entry points should call prepare_profile_with_alignment.
pub fn prepare_profile(
    profile: &mut Profile,
    assets: &[Asset],
    analysis: Option<&NarrationAnalysis>,
    fallback_video_percent: u32,
) -> Result<Option<KeywordAlignment>, String> {
    let alignment = analysis.map(|analysis| match_assets(analysis, assets));
    prepare_profile_with_alignment(profile, alignment.as_ref(), fallback_video_percent)?;
    Ok(alignment)
}

/// All adapters share source selection, deterministic alignment and reporting.
/// Alignment changes visuals only; narration and shot boundaries stay intact.
pub fn plan_profile(
    assets: &[Asset],
    intro_assets: Option<&[Asset]>,
    duration: f64,
    image_weights: &str,
    video_weights: &str,
    profile: &Profile,
    alignment: Option<&KeywordAlignment>,
) -> Result<(Vec<Shot>, String), String> {
    let mut effective = profile.clone();
    if effective.media_selection.as_ref().is_some_and(|selection| !selection.videos_enabled) {
        effective.overall_video_percent = Some(0);
    }
    let (mut shots, mut summary) = crate::c_builder::plan_profile_with_intro(
        assets, intro_assets, duration, image_weights, video_weights, &effective,
    )?;
    if let Some(alignment) = alignment {
        let unmatched = unmatched_shots(&shots, assets, intro_assets, alignment, &effective);
        let count = align_shots(&mut shots, assets, intro_assets, alignment, &effective);
        if count > 0 { summary.push_str(&format!("\nNarration-aligned shots: {count}")); }
        if alignment.ambiguous_phonetic_terms>0 {
            summary.push_str(&format!(
                "\nAmbiguity guard: {} media keyword terms share phonetic codes; fuzzy matches for those terms were ignored.",
                alignment.ambiguous_phonetic_terms
            ));
        }
        if let Some(selection)=effective.media_selection.as_ref() {
            let offset_us=u64::from(effective.video_intro_seconds).saturating_mul(1_000_000);
            summary.push_str("\nSelection reasoning (first 12 body shots):");
            let mut explained=0usize;
            for (index,shot) in shots.iter().enumerate() {
                if explained>=12 {break;}
                if shot.start_us<offset_us
                    || effective.pins.iter().any(|pin|pin.start_us<shot.end_us()
                        && pin.start_us.saturating_add(pin.duration_us)>shot.start_us) {
                    continue;
                }
                let is_video=shot.asset.kind=="video";
                if is_video&&!selection.videos_enabled {continue;}
                let selected=if is_video{&selection.videos}else{&selection.images};
                let weights=overlapping_group_weights(shot,alignment,offset_us);
                if let Some(overlap)=weights.get(&shot.asset.keyword).copied()
                    .filter(|overlap|*overlap>0)
                    .filter(|_|selected.get(&shot.asset.keyword).is_some_and(|row|row.selected&&row.weight>0)) {
                    let row=&selected[&shot.asset.keyword];
                    let confidence=overlapping_group_confidence(shot,alignment,&shot.asset.keyword,offset_us);
                    summary.push_str(&format!(
                        "\nShot {}: {} matches narration for {:.1}s ({}% match confidence; {}% selection share).",
                        index+1,shot.asset.keyword,overlap as f64/1_000_000.0,confidence,row.weight
                    ));
                } else {
                    summary.push_str(&format!(
                        "\nShot {}: {} retained as fallback; no selected matching keyword covered this narration interval.",
                        index+1,shot.asset.keyword
                    ));
                }
                explained+=1;
            }
        }
        if unmatched > 0 {
            summary.push_str(&format!(
                "\nNo narration-matched asset was available for {unmatched} shots; existing planner footage was retained where no related match existed."
            ));
        }
    }
    let unavoidable_repeats=deduplicate_video_repeats(
        &mut shots,assets,intro_assets,&effective
    );
    if unavoidable_repeats>0 {
        summary.push_str(&format!(
            "\nVideo repeats unavoidable: {unavoidable_repeats} shots have no unused same-keyword clip long enough."
        ));
    }
    // Revalidate after every intelligence rewrite. Matching may change media
    // and trims, but must never damage exact timeline coverage or source bounds.
    crate::c_builder::validate(&shots,(duration*1_000_000.0).round() as u64)?;
    Ok((shots, summary))
}

/// Measure how much of a planned shot is covered by each narration keyword.
/// A shot can span multiple transcript segments; the longest relevant overlap
/// should win instead of whichever segment happens to contain its midpoint.
fn overlapping_group_weights(
    shot: &Shot,
    alignment: &KeywordAlignment,
    narration_offset_us: u64,
) -> BTreeMap<String, u128> {
    let mut ranges = BTreeMap::<String, Vec<(u64, u64)>>::new();
    // Planner shot times include the optional video-only prefix; transcript
    // timestamps begin at the first narration frame, after that prefix.
    let shot_start = shot.start_us.saturating_sub(narration_offset_us);
    let shot_end = shot.end_us().saturating_sub(narration_offset_us);
    for segment in &alignment.segments {
        let overlap_start = shot_start.max(segment.start_us);
        let overlap_end = shot_end.min(segment.end_us);
        if overlap_end <= overlap_start {
            continue;
        }
        for keyword in &segment.groups {
            ranges.entry(keyword.clone()).or_default().push((overlap_start, overlap_end));
        }
    }
    ranges.into_iter().map(|(keyword, intervals)| {
        (keyword, u128::from(union_duration_us(intervals)))
    }).collect()
}

fn overlapping_group_confidence(
    shot: &Shot,
    alignment: &KeywordAlignment,
    keyword: &str,
    narration_offset_us: u64,
) -> u8 {
    let shot_start=shot.start_us.saturating_sub(narration_offset_us);
    let shot_end=shot.end_us().saturating_sub(narration_offset_us);
    let mut weighted=0u128;
    let mut total=0u128;
    for segment in &alignment.segments {
        if !segment.groups.contains(keyword) { continue; }
        let start=shot_start.max(segment.start_us);
        let end=shot_end.min(segment.end_us);
        if end<=start { continue; }
        let overlap=u128::from(end-start);
        let confidence=u128::from(alignment.confidence_by_segment
            .get(&(segment.start_us,segment.end_us,keyword.to_owned())).copied().unwrap_or(100));
        weighted=weighted.saturating_add(overlap.saturating_mul(confidence));
        total=total.saturating_add(overlap);
    }
    if total==0 { 0 } else { (weighted/total).min(100) as u8 }
}

/// Rank candidates by timeline variety, prior use, trim waste and resolution.
/// The seed only chooses between assets with identical quality, keeping rerolls
/// deterministic without allowing a weaker asset to beat a better one.
fn preferred_asset<'a>(
    pool: &[&'a Asset],
    shot: &Shot,
    is_video: bool,
    image_usage: &BTreeMap<String, usize>,
    video_usage: &BTreeMap<String, usize>,
    seed: u64,
    shot_index: usize,
) -> Option<&'a Asset> {
    let mut ranked = pool.iter().map(|asset| {
        let usage = if is_video {
            video_usage.get(&asset.path).copied().unwrap_or(0)
        } else {
            image_usage.get(&asset.path).copied().unwrap_or(0)
        };
        let other_timeline_uses = usage.saturating_sub(
            if asset.path == shot.asset.path { 1 } else { 0 }
        );
        let trim_waste_us = if is_video {
            asset.duration
                .filter(|duration| duration.is_finite() && *duration > 0.0)
                .map(|duration| (duration * 1_000_000.0).round() as u64)
                .unwrap_or(0)
                .saturating_sub(shot.duration_us)
        } else {
            0
        };
        let pixels = u64::from(asset.width.unwrap_or(0))
            .saturating_mul(u64::from(asset.height.unwrap_or(0)));
        let frame_rate_milli=asset.frame_rate
            .filter(|fps|fps.is_finite()&&*fps>0.0)
            .map(|fps|(fps.min(240.0)*1000.0).round() as u64)
            .unwrap_or(0);
        (*asset, other_timeline_uses, asset.used_count, trim_waste_us, pixels, frame_rate_milli)
    }).collect::<Vec<_>>();

    ranked.sort_by(|left, right| {
        left.1.cmp(&right.1)
            .then_with(|| left.2.cmp(&right.2))
            .then_with(|| left.3.cmp(&right.3))
            .then_with(|| right.4.cmp(&left.4))
            .then_with(|| right.5.cmp(&left.5))
            .then_with(|| left.0.path.cmp(&right.0.path))
    });

    let best = ranked.first()?;
    let tied = ranked.iter().take_while(|row| {
        row.1 == best.1 && row.2 == best.2 && row.3 == best.3
            && row.4 == best.4 && row.5 == best.5
    }).count();
    let choice = (seed.wrapping_add((shot_index as u64).wrapping_mul(17)) % tied as u64) as usize;
    Some(ranked[choice].0)
}

/// Pick a deterministic, center-biased subclip window. Avoiding the extreme
/// first/last frames reduces accidental black frames and hard cut-ins while
/// preserving reproducible previews for a fixed seed.
fn choose_video_trim(max_speed:1.0,trim_us:u64,seed:u64,shot_index:usize)->u64{
    if max_trim_us==0{return 0;}
    let margin=max_trim_us/4;
    let range=max_trim_us.saturating_sub(margin.saturating_mul(2)).saturating_add(1);
    margin.saturating_add(seed.wrapping_add((shot_index as u64).wrapping_mul(7919))%range)
}

/// Remove avoidable repeated video sources even when no narration JSON is
/// available. Replacement stays within the same selected keyword group so the
/// anti-repeat rule never trades relevance for unrelated footage.
fn deduplicate_video_repeats(
    shots: &mut [Shot],
    assets: &[Asset],
    intro_assets: Option<&[Asset]>,
    profile: &Profile,
) -> usize {
    let offset_us=u64::from(profile.video_intro_seconds).saturating_mul(1_000_000);
    let mut remaining_usage=BTreeMap::<String,usize>::new();
    for shot in shots.iter().filter(|shot|shot.asset.kind=="video") {
        *remaining_usage.entry(shot.asset.path.clone()).or_default()+=1;
    }
    let mut seen=BTreeSet::<String>::new();
    let mut unavoidable=0usize;
    for (shot_index,shot) in shots.iter_mut().enumerate() {
        if shot.asset.kind!="video" {continue;}
        let original_path=shot.asset.path.clone();
        let remove_old=if let Some(count)=remaining_usage.get_mut(&original_path) {
            *count=count.saturating_sub(1);
            *count==0
        } else {false};
        if remove_old {remaining_usage.remove(&original_path);}
        let is_intro=shot.start_us<offset_us;
        let source_pool=if is_intro {intro_assets.unwrap_or(&[])} else {assets};
        let selection=if is_intro {
            profile.intro_selection.as_ref().map(|value|&value.videos)
        } else {
            profile.media_selection.as_ref().map(|value|&value.videos)
        };
        let pinned=profile.pins.iter().any(|pin|pin.start_us<shot.end_us()
            && pin.start_us.saturating_add(pin.duration_us)>shot.start_us);
        let repeated=!seen.insert(original_path.clone());
        if !repeated || pinned {continue;}
        let Some(selection)=selection else {unavoidable=unavoidable.saturating_add(1);continue;};
        let pool=source_pool.iter().filter(|asset|{
            asset.kind=="video" && asset.keyword==shot.asset.keyword
                && asset.path!=original_path
                && !seen.contains(&asset.path)
                && !remaining_usage.contains_key(&asset.path)
                && selection.get(&asset.keyword).is_some_and(|row|row.selected&&row.weight>0)
                && asset.duration.is_some_and(|duration|{
                    duration.is_finite() && duration*1_000_000.0+1.0>=shot.duration_us as f64
                })
        }).collect::<Vec<_>>();
        let Some(asset)=preferred_asset(
            &pool,shot,true,&BTreeMap::new(),&remaining_usage,profile.seed,shot_index
        ) else {
            unavoidable=unavoidable.saturating_add(1);
            continue;
        };
        let asset=asset.clone();
        let source_us=(asset.duration.unwrap_or(0.0)*1_000_000.0).round() as u64;
        let max_trim=source_us.saturating_sub(shot.duration_us);
        shot.trim_us=choose_video_trim(max_trim,profile.seed,shot_index);
        shot.asset=asset;
        seen.insert(shot.asset.path.clone());
    }
    unavoidable
}

/// Count eligible body shots for which no selected narration-matched asset
/// exists. These shots retain the original planner selection and are reported
/// in the preview instead of being silently presented as narration-aligned.
fn unmatched_shots(
    shots: &[Shot],
    assets: &[Asset],
    intro_assets: Option<&[Asset]>,
    alignment: &KeywordAlignment,
    profile: &Profile,
) -> usize {
    let Some(selection)=profile.media_selection.as_ref() else { return 0; };
    let offset_us=u64::from(profile.video_intro_seconds).saturating_mul(1_000_000);
    let mut video_usage=BTreeMap::<String,usize>::new();
    for shot in shots.iter().filter(|shot|shot.asset.kind=="video") {
        *video_usage.entry(shot.asset.path.clone()).or_default()+=1;
    }
    let mut unmatched=0usize;
    for shot in shots {
        if shot.start_us<offset_us
            || intro_assets.is_some_and(|pool|pool.iter().any(|asset|asset.path==shot.asset.path))
            || profile.pins.iter().any(|pin|pin.start_us<shot.end_us()
                && pin.start_us.saturating_add(pin.duration_us)>shot.start_us) {
            continue;
        }
        let is_video=shot.asset.kind=="video";
        if !is_video && shot.asset.kind!="image" {continue;}
        if is_video && !selection.videos_enabled {continue;}
        let selected=if is_video{&selection.videos}else{&selection.images};
        let weights=overlapping_group_weights(shot,alignment,offset_us);
        let has_candidate=weights.iter().any(|(keyword,overlap)|{
            if *overlap==0 || !selected.get(keyword).is_some_and(|row|row.selected&&row.weight>0)
                || overlapping_group_confidence(shot,alignment,keyword,offset_us)<MIN_NARRATION_MATCH_CONFIDENCE {
                return false;
            }
            assets.iter().any(|asset|{
                asset.keyword==*keyword && asset.kind==shot.asset.kind
                    && (!is_video || asset.path==shot.asset.path || !video_usage.contains_key(&asset.path))
                    && (!is_video || asset.duration.is_some_and(|duration|{
                        duration.is_finite() && duration*1_000_000.0+1.0>=shot.duration_us as f64
                    }))
            })
        });
        if !has_candidate {unmatched=unmatched.saturating_add(1);}
    }
    unmatched
}

/// Confidence below this level is treated as ambiguous and cannot replace a planned shot.
const MIN_NARRATION_MATCH_CONFIDENCE: u8 = 35;

/// Reassign only the visual source of each already-planned shot. Shot timing,
/// image/video mix, duration settings and the native timeline engine remain
/// owned by the existing planner. Intro-library clips are never replaced.
/// Matching is overlap-aware, and replacement assets are ranked for variety,
/// prior use, trim efficiency and available resolution.
pub fn align_shots(
    shots: &mut [Shot],
    assets: &[Asset],
    intro_assets: Option<&[Asset]>,
    alignment: &KeywordAlignment,
    profile: &Profile,
) -> usize {
    let Some(selection) = profile.media_selection.as_ref() else { return 0; };
    let mut aligned = 0usize;
    let narration_offset_us = u64::from(profile.video_intro_seconds).saturating_mul(1_000_000);

    // Reserve the complete existing plan before replacing anything. This keeps
    // future video shots protected and lets image ranking avoid needless repeats.
    let mut video_usage = BTreeMap::<String, usize>::new();
    let mut image_usage = BTreeMap::<String, usize>::new();
    for shot in shots.iter() {
        if shot.asset.kind == "video" {
            *video_usage.entry(shot.asset.path.clone()).or_default() += 1;
        } else if shot.asset.kind == "image" {
            *image_usage.entry(shot.asset.path.clone()).or_default() += 1;
        }
    }

    let mut previous_keyword: Option<String> = None;
    for (shot_index, shot) in shots.iter_mut().enumerate() {
        // Never narration-align the video-only prefix. Body shot times are
        // translated back to narration time by overlapping_group_weights.
        if shot.start_us < narration_offset_us {
            continue;
        }
        if intro_assets.is_some_and(|pool| pool.iter().any(|asset| asset.path == shot.asset.path)) {
            continue;
        }
        let current_keyword=shot.asset.keyword.clone();
        if profile.pins.iter().any(|pin| pin.start_us < shot.end_us()
            && pin.start_us.saturating_add(pin.duration_us) > shot.start_us) {
            previous_keyword=Some(current_keyword.clone());
            continue;
        }

        let is_video = shot.asset.kind == "video";
        if !is_video && shot.asset.kind != "image" {
            previous_keyword=Some(current_keyword.clone());
            continue;
        }
        if is_video && !selection.videos_enabled {
            previous_keyword=Some(current_keyword.clone());
            continue;
        }

        let selected = if is_video { &selection.videos } else { &selection.images };
        let group_weights = overlapping_group_weights(shot, alignment, narration_offset_us);
        let mut candidates: Vec<(String, u128, Vec<&Asset>)> = Vec::new();

        for (keyword, overlap_us) in group_weights {
            let Some(row) = selected.get(&keyword).filter(|row| row.selected && row.weight > 0) else {
                continue;
            };
            let confidence=overlapping_group_confidence(shot,alignment,&keyword,narration_offset_us);
            if confidence < MIN_NARRATION_MATCH_CONFIDENCE { continue; }
            let pool: Vec<&Asset> = assets.iter().filter(|asset| {
                asset.keyword == keyword
                    && asset.kind == shot.asset.kind
                    && (!is_video || asset.path == shot.asset.path || !video_usage.contains_key(&asset.path))
                    && (!is_video || asset.duration.is_some_and(|duration| {
                        duration.is_finite() && duration * 1_000_000.0 + 1.0 >= shot.duration_us as f64
                    }))
            }).collect();
            let group_weight = overlap_us.saturating_mul(u128::from(row.weight))
                .saturating_mul(u128::from(confidence)) / 100;
            if group_weight > 0 && !pool.is_empty() {
                candidates.push((keyword, group_weight, pool));
            }
        }

        // When multiple relevant groups cover the same shot, soften an
        // immediate same-subject repeat. If it is the only available match,
        // relevance wins and the group remains eligible at full strength.
        let has_alternative = candidates.iter()
            .any(|(keyword, _, _)| previous_keyword.as_deref() != Some(keyword.as_str()));
        let total = candidates.iter().fold(0_u128, |sum, (keyword, weight, _)| {
            let adjusted=if has_alternative && previous_keyword.as_deref()==Some(keyword.as_str()) {
                (*weight/2).max(1)
            } else { *weight };
            sum.saturating_add(adjusted)
        });
        if total == 0 {
            previous_keyword=Some(current_keyword.clone());
            continue;
        }
        let mut roll = u128::from(
            profile.seed.wrapping_add((shot_index as u64 + 1).wrapping_mul(0x9E3779B97F4A7C15))
        ) % total;
        let mut chosen = None;
        for candidate in &candidates {
            let weight=if has_alternative && previous_keyword.as_deref()==Some(candidate.0.as_str()) {
                (candidate.1/2).max(1)
            } else { candidate.1 };
            if roll < weight {
                chosen = Some(candidate);
                break;
            }
            roll -= weight;
        }
        let Some((_, _, pool)) = chosen else {
            previous_keyword=Some(current_keyword.clone());
            continue;
        };
        let Some(asset) = preferred_asset(
            pool, shot, is_video, &image_usage, &video_usage, profile.seed, shot_index
        ) else {
            previous_keyword=Some(current_keyword.clone());
            continue;
        };
        let asset = asset.clone();

        if is_video {
            let source_us = (asset.duration.unwrap_or(0.0) * 1_000_000.0).round() as u64;
            let max_trim = source_us.saturating_sub(shot.duration_us);
            shot.trim_us = choose_video_trim(max_trim,profile.seed,shot_index);
        } else {
            shot.trim_us = 0;
        }

        if asset.path != shot.asset.path {
            if is_video {
                let remove_old={
                    let count=video_usage.get_mut(&shot.asset.path).expect("planned video reserved");
                    *count-=1;
                    *count==0
                };
                if remove_old {video_usage.remove(&shot.asset.path);}
                *video_usage.entry(asset.path.clone()).or_default()+=1;
            } else {
                let remove_old={
                    let count=image_usage.get_mut(&shot.asset.path).expect("planned image reserved");
                    *count-=1;
                    *count==0
                };
                if remove_old {image_usage.remove(&shot.asset.path);}
                *image_usage.entry(asset.path.clone()).or_default()+=1;
            }
        }
        shot.asset = asset;
        previous_keyword = Some(shot.asset.keyword.clone());
        aligned += 1;
    }
    aligned
}

#[cfg(test)]
mod tests {
    use super::*;
    fn asset(path:&str,keyword:&str,kind:&str,duration:Option<f64>)->Asset{
        Asset{path:path.into(),keyword:keyword.into(),kind:kind.into(),size:100,modified_ns:1,
            duration,width:Some(1920),height:Some(1080),frame_rate:None,frame_rate_fraction:None,
            video_codec:None,audio_codec:None,has_audio:kind=="video",used_count:0}
    }
    fn parity_analysis() -> NarrationAnalysis {
        NarrationAnalysis {
            segments: vec![
                TranscriptSegment { id:"eagles".into(), has_source_id:true,
                    start_us:0, end_us:10_000_000, text:"Philadelphia Eagles".into() },
                TranscriptSegment { id:"cowboys".into(), has_source_id:true,
                    start_us:10_000_000, end_us:20_000_000, text:"Dallas Cowboys".into() },
            ],
            context:String::new(), signature:"parity".into(), has_segment_ids:true,
        }
    }
    #[test]
    fn shared_preparation_initializes_only_available_matches_and_preserves_explicit_choices() {
        let assets=vec![asset("e.jpg","Philadelphia Eagles","image",None),
            asset("c.jpg","Dallas Cowboys","image",None),asset("p.jpg","Packers","image",None)];
        let analysis=parity_analysis();
        let mut profile=Profile::default();
        let alignment=prepare_profile(&mut profile,&assets,Some(&analysis),30).unwrap().unwrap();
        assert_eq!(alignment.matched_groups,2);
        let selection=profile.media_selection.as_ref().unwrap();
        assert_eq!(selection.images.len(),2);
        assert_eq!(selection.images.values().map(|row|row.weight).sum::<u32>(),100);
        assert!(!selection.images.contains_key("Packers"));

        let selection=profile.media_selection.as_mut().unwrap();
        selection.images.insert("Philadelphia Eagles".into(),KeywordSelection{selected:false,weight:0});
        selection.images.insert("Dallas Cowboys".into(),KeywordSelection{selected:true,weight:100});
        profile.overall_video_percent=Some(67);
        profile.seed=91;
        let before=serde_json::to_value(&profile).unwrap();
        prepare_profile(&mut profile,&assets,Some(&analysis),12).unwrap();
        assert_eq!(serde_json::to_value(&profile).unwrap(),before);
    }
    #[test]
    fn shared_planning_aligns_visuals_without_changing_timing_or_authored_video_percentage() {
        let assets=vec![asset("e.jpg","Philadelphia Eagles","image",None),
            asset("c.jpg","Dallas Cowboys","image",None)];
        let analysis=parity_analysis();
        let mut profile=Profile::default();
        profile.image_seconds=[5.0,5.0];
        profile.repeat_limit=1;
        profile.overall_video_percent=Some(67);
        let alignment=prepare_profile(&mut profile,&assets,Some(&analysis),30).unwrap();
        let mut effective=profile.clone();
        effective.overall_video_percent=Some(0);
        let (unaligned,_)=crate::c_builder::plan_profile_with_intro(&assets,None,20.0,"","",&effective).unwrap();
        let (shots,_)=plan_profile(&assets,None,20.0,"","",&profile,alignment.as_ref()).unwrap();
        assert_eq!(shots.iter().map(|shot|(shot.start_us,shot.duration_us)).collect::<Vec<_>>(),
            unaligned.iter().map(|shot|(shot.start_us,shot.duration_us)).collect::<Vec<_>>());
        assert_eq!(shots.last().unwrap().end_us(),20_000_000);
        for shot in &shots {
            assert_eq!(shot.asset.keyword,if shot.start_us<10_000_000 {"Philadelphia Eagles"} else {"Dallas Cowboys"});
        }
        assert_eq!(profile.overall_video_percent,Some(67));
        assert_eq!(profile.curve.len(),4);
        let (again,_)=plan_profile(&assets,None,20.0,"","",&profile,alignment.as_ref()).unwrap();
        assert_eq!(shots.iter().map(|shot|&shot.asset.path).collect::<Vec<_>>(),
            again.iter().map(|shot|&shot.asset.path).collect::<Vec<_>>());
    }
    #[test]
    fn live_manual_selection_survives_later_automatic_matching_and_build_completion() {
        let assets=vec![asset("e.jpg","Philadelphia Eagles","image",None),
            asset("c.jpg","Dallas Cowboys","image",None)];
        let analysis=parity_analysis();
        let mut profile=Profile::default();
        prepare_profile(&mut profile,&assets,Some(&analysis),30).unwrap();
        let selection=profile.media_selection.as_mut().unwrap();
        selection.images.insert("Philadelphia Eagles".into(),KeywordSelection{selected:false,weight:0});
        selection.images.insert("Dallas Cowboys".into(),KeywordSelection{selected:true,weight:100});
        profile.overall_video_percent=Some(67);
        let mut state=crate::c_builder::State {
            assets,narration_analysis:Some(analysis),
            profile_json:serde_json::to_string(&profile).unwrap(),..Default::default()
        };
        state.remember_manual_selection(profile.media_selection.as_ref().unwrap());
        state.apply_narration_intelligence().unwrap();
        state.preserve_keyword_selections_after_build().unwrap();
        let restored=Profile::from_json(&state.profile_json).unwrap();
        assert_eq!(restored.media_selection,profile.media_selection);
        assert_eq!(restored.overall_video_percent,Some(67));
    }
    #[test]
    fn explicit_json_selection_is_independent_of_audio_filename_and_reusable() {
        let root=std::env::temp_dir().join(format!("cb-json-reusable-{}",std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir_all(&root).unwrap();
        let reusable=root.join("shared-transcript-template.json");
        fs::write(&reusable,serde_json::json!({
            "title":"Reusable sample",
            "segments":[
                {"id":"intro","start":0.0,"end":1.5,"text":"Opening narration"},
                {"id":"body","start":1.5,"end":3.0,"text":"Main narration"}
            ]
        }).to_string()).unwrap();

        // Neither audio filename nor a same-stem sidecar is required.
        let first=load_from_json_path(&reusable,3.0).unwrap().unwrap();
        let second=load_from_json_path(&reusable,3.0).unwrap().unwrap();
        assert_eq!(first.segments.len(),2);
        assert_eq!(first.segments[0].id,"intro");
        assert_eq!(first.segments[1].text,"Main narration");
        assert_eq!(first.signature,second.signature);
        assert_eq!(first.context,"Reusable sample");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn canonical_parser_accepts_supported_roots_and_preserves_ids() {
        let root=std::env::temp_dir().join(format!("cb-json-{}",std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir_all(&root).unwrap();
        let audio=root.join("narration.mp3");
        let sidecar=audio.with_extension("json");
        fs::write(&sidecar,serde_json::json!({
            "title":"Eagles season",
            "sourceSegments":[
                {"segmentId":"clip-01","startMs":0,"endMs":1500,"content":"The Fildelphia Eagles"},
                {"id":"clip-02","start":1.5,"end":3.0,"text":"The NFL season"}
            ]
        }).to_string()).unwrap();
        let parsed=load_for_audio(&audio,3.0).unwrap().unwrap();
        assert_eq!(parsed.segments.len(),2);
        assert_eq!(parsed.segments[0].id,"clip-01");
        assert_eq!(parsed.segments[1].id,"clip-02");
        assert!(parsed.has_segment_ids);
        assert!(caption_matches_group(&parsed.segments[0].text,"Philadelphia Eagles"));
        assert!(caption_matches_group(&parsed.segments[1].text,"National Football League"));
        fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn canonical_parser_rejects_any_invalid_row_instead_of_skipping_it() {
        let root=std::env::temp_dir().join(format!("cb-json-invalid-{}",std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir_all(&root).unwrap();
        let audio=root.join("narration.wav");
        fs::write(audio.with_extension("json"),serde_json::json!({
            "segments":[
                {"id":"good","start":0.0,"end":1.0,"text":"valid caption"},
                {"id":"bad","start":1.0,"end":2.0,"text":" "}
            ]
        }).to_string()).unwrap();
        let error=load_for_audio(&audio,3.0).unwrap_err();
        assert!(error.contains("missing, empty or oversized"));
        fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn punctuation_and_spelling_normalization_share_one_matcher() {
        assert!(caption_matches_group("THE Fildelphia-Eagles!", "Philadelphia Eagles"));
        assert!(caption_matches_group("NFL", "National Football League"));
        assert!(!caption_matches_group("the quarterback", "Jalen Hurts"));
    }
    #[test]
    fn matches_only_existing_groups_at_segment_level(){
        let analysis=NarrationAnalysis{
            segments:vec![
                TranscriptSegment{id:"one".into(),has_source_id:true,start_us:0,end_us:5_000_000,text:"Jalen Hurts leads the Eagles".into()},
                TranscriptSegment{id:"two".into(),has_source_id:true,start_us:5_000_000,end_us:10_000_000,text:"The quarterback celebrates".into()},
            ],context:String::new(),signature:"test".into(),has_segment_ids:true
        };
        let assets=vec![asset("/jalen.jpg","Jalen Hurts","image",None),asset("/eagles.mp4","Eagles","video",Some(8.0)),
            asset("/chiefs.jpg","Kansas City Chiefs","image",None)];
        let result=match_assets(&analysis,&assets);
        assert!(result.segments[0].groups.contains("Jalen Hurts"));
        assert!(result.segments[0].groups.contains("Eagles"));
        assert!(result.segments[1].groups.is_empty());
        assert!(!result.image_scores.contains_key("Kansas City Chiefs"));
    }
    #[test]
    fn recognizes_phonetic_variants_and_acronyms_without_creating_groups(){
        let analysis=NarrationAnalysis{
            segments:vec![
                TranscriptSegment{id:"one".into(),has_source_id:true,start_us:0,end_us:5_000_000,text:"The Fildelphia Eagles met the NFL".into()},
             ],context:String::new(),signature:"test".into(),has_segment_ids:true
        };
        let assets=vec![asset("/philly.jpg","Philadelphia Eagles","image",None),
            asset("/league.jpg","National Football League","image",None),
            asset("/other.jpg","Kansas City Chiefs","image",None)];
        let result=match_assets(&analysis,&assets);
        assert!(result.segments[0].groups.contains("Philadelphia Eagles"));
        assert!(result.segments[0].groups.contains("National Football League"));
        assert!(!result.segments[0].groups.contains("Kansas City Chiefs"));
    }
    #[test]
    fn phonetic_collisions_are_ignored_instead_of_matching_multiple_groups() {
        let analysis=NarrationAnalysis{
            segments:vec![TranscriptSegment{id:"collision".into(),has_source_id:true,
                start_us:0,end_us:5_000_000,text:"Jalen Herts was discussed".into()}],
            context:String::new(),signature:"phonetic-collision".into(),has_segment_ids:true
        };
        let assets=vec![
            asset("/hurts.jpg","Jalen Hurts","image",None),
            asset("/hertz.jpg","Jalen Hertz","image",None),
        ];
        let alignment=match_assets(&analysis,&assets);
        assert!(!alignment.segments[0].groups.contains("Jalen Hurts"));
        assert!(!alignment.segments[0].groups.contains("Jalen Hertz"));
        assert!(alignment.ambiguous_phonetic_terms>=2);
    }

    #[test]
    fn exact_spelling_wins_over_a_competing_phonetic_group() {
        let analysis=NarrationAnalysis{
            segments:vec![TranscriptSegment{id:"exact".into(),has_source_id:true,
                start_us:0,end_us:5_000_000,text:"Jalen Hertz was discussed".into()}],
            context:String::new(),signature:"phonetic-exact-winner".into(),has_segment_ids:true
        };
        let assets=vec![
            asset("/hurts.jpg","Jalen Hurts","image",None),
            asset("/hertz.jpg","Jalen Hertz","image",None),
        ];
        let alignment=match_assets(&analysis,&assets);
        assert!(!alignment.segments[0].groups.contains("Jalen Hurts"));
        assert!(alignment.segments[0].groups.contains("Jalen Hertz"));
        assert_eq!(alignment.confidence_by_segment[&(0,5_000_000,"Jalen Hertz".into())],100);
    }

    #[test]
    fn unique_phonetic_matches_are_retained_with_lower_confidence() {
        let analysis=NarrationAnalysis{
            segments:vec![TranscriptSegment{id:"phonetic".into(),has_source_id:true,
                start_us:0,end_us:5_000_000,text:"Jalen Hertz was discussed".into()}],
            context:String::new(),signature:"phonetic-confidence".into(),has_segment_ids:true
        };
        let assets=vec![asset("/hurts.jpg","Jalen Hurts","image",None)];
        let alignment=match_assets(&analysis,&assets);
        assert!(alignment.segments[0].groups.contains("Jalen Hurts"));
        let confidence=alignment.confidence_by_segment[&(0,5_000_000,"Jalen Hurts".into())];
        assert!(confidence<100);
        assert!(confidence>=70);
    }

    #[test]
    fn automatic_group_scores_are_scaled_by_match_confidence() {
        let analysis=NarrationAnalysis{
            segments:vec![
                TranscriptSegment{id:"exact".into(),has_source_id:true,start_us:0,end_us:5_000_000,
                    text:"Philadelphia Eagles".into()},
                TranscriptSegment{id:"fuzzy".into(),has_source_id:true,start_us:5_000_000,end_us:10_000_000,
                    text:"Dallaz Cowboys".into()},
            ],
            context:String::new(),signature:"confidence-weighted-scores".into(),has_segment_ids:true
        };
        let assets=vec![
            asset("/eagles.jpg","Philadelphia Eagles","image",None),
            asset("/cowboys.jpg","Dallas Cowboys","image",None),
        ];
        let alignment=match_assets(&analysis,&assets);
        assert_eq!(alignment.confidence_by_segment[&(0,5_000_000,"Philadelphia Eagles".into())],100);
        assert_eq!(alignment.confidence_by_segment[&(5_000_000,10_000_000,"Dallas Cowboys".into())],92);
        assert!(alignment.image_scores["Philadelphia Eagles"]>alignment.image_scores["Dallas Cowboys"]);
    }

    #[test]
    fn automatic_selection_allocates_images_and_videos_separately_to_one_hundred(){
        let mut alignment=KeywordAlignment::default();
        alignment.image_scores=BTreeMap::from([("A".into(),3),("B".into(),1)]);
        alignment.video_scores=BTreeMap::from([("A".into(),1),("C".into(),3)]);
        let selection=automatic_selection(&alignment,true);
        assert_eq!(selection.images.values().map(|row|row.weight).sum::<u32>(),100);
        assert_eq!(selection.videos.values().map(|row|row.weight).sum::<u32>(),100);
        assert!(selection.images.values().all(|row|row.selected));
        assert!(selection.videos.values().all(|row|row.selected));
    }
    #[test]
    fn automatic_percentages_are_deterministic_and_sum_to_one_hundred() {
        let scores=BTreeMap::from([("A".to_owned(),1),("B".to_owned(),2),("C".to_owned(),3)]);
        let first=percentages(&scores);
        let second=percentages(&scores);
        assert_eq!(first,second);
        assert_eq!(first,BTreeMap::from([("A".to_owned(),17),("B".to_owned(),33),("C".to_owned(),50)]));
        assert_eq!(first.values().sum::<u32>(),100);
    }
    #[test]
    fn alignment_respects_manual_deselection_and_video_enable_switch(){
        let alignment=KeywordAlignment{
            segments:vec![SegmentKeywords{start_us:0,end_us:5_000_000,groups:BTreeSet::from(["Jalen Hurts".to_owned()])}],
            image_scores:BTreeMap::new(),video_scores:BTreeMap::new(),matched_groups:1,
            confidence_by_segment:BTreeMap::new(),ambiguous_phonetic_terms:0
        };
        let source=asset("/generic.mp4","Generic","video",Some(10.0));
        let relevant=asset("/jalen.mp4","Jalen Hurts","video",Some(10.0));
        let assets=vec![source.clone(),relevant];
        let mut shots=vec![Shot{asset:source.clone(),start_us:0,duration_us:4_000_000,speed:1.0,trim_us:0}];
        let mut profile=Profile::default();
        let mut selection=MediaSelection::default();
        selection.videos_enabled=true;
        selection.videos.insert("Jalen Hurts".into(),KeywordSelection{selected:false,weight:0});
        profile.media_selection=Some(selection);
        assert_eq!(align_shots(&mut shots,&assets,None,&alignment,&profile),0);
        profile.media_selection.as_mut().unwrap().videos.get_mut("Jalen Hurts").unwrap().selected=true;
        profile.media_selection.as_mut().unwrap().videos_enabled=false;
        assert_eq!(align_shots(&mut shots,&assets,None,&alignment,&profile),0);
        assert_eq!(shots[0].asset.keyword,"Generic");
    }
    #[test]
    fn alignment_reserves_future_videos_and_never_reuses_replacements() {
        let a = asset("/a.mp4", "Generic", "video", Some(10.0));
        let b = asset("/b.mp4", "Eagles", "video", Some(10.0));
        let c = asset("/c.mp4", "Generic", "video", Some(10.0));
        let d = asset("/d.mp4", "Eagles", "video", Some(10.0));
        let assets = vec![a.clone(), b.clone(), c.clone(), d.clone()];
        let mut shots = vec![
            Shot { asset:a, start_us:0, duration_us:4_000_000, speed:1.0,trim_us:0 },
            Shot { asset:c, start_us:4_000_000, duration_us:4_000_000, speed:1.0,trim_us:0 },
            Shot { asset:b, start_us:8_000_000, duration_us:4_000_000, speed:1.0,trim_us:0 },
        ];
        let alignment = KeywordAlignment {
            segments: vec![SegmentKeywords { start_us:0, end_us:8_000_000,
                groups:BTreeSet::from(["Eagles".to_owned()]) }],
            ..Default::default()
        };
        let mut profile = Profile::default();
        let mut selection = MediaSelection::default();
        selection.videos_enabled = true;
        selection.videos.insert("Eagles".into(), KeywordSelection { selected:true, weight:100 });
        profile.media_selection = Some(selection);
        assert_eq!(align_shots(&mut shots, &assets, None, &alignment, &profile), 1);
        assert_eq!(shots[0].asset.path, d.path);
        assert_eq!(shots[1].asset.path, "/c.mp4");
        assert_eq!(shots[2].asset.path, "/b.mp4");
        assert_eq!(shots.iter().map(|shot| &shot.asset.path).collect::<BTreeSet<_>>().len(), 3);
        assert_eq!(shots[2].end_us(), 12_000_000);
    }
    #[test]
    fn alignment_skips_video_sources_shorter_than_planned_shot(){
        let alignment=KeywordAlignment{
            segments:vec![SegmentKeywords{start_us:0,end_us:8_000_000,groups:BTreeSet::from(["Eagles".to_owned()])}],
            image_scores:BTreeMap::new(),video_scores:BTreeMap::new(),matched_groups:1,
            confidence_by_segment:BTreeMap::new(),ambiguous_phonetic_terms:0
        };
        let source=asset("/generic.mp4","Generic","video",Some(10.0));
        let short=asset("/eagles-short.mp4","Eagles","video",Some(2.0));
        let assets=vec![source.clone(),short];
        let mut shots=vec![Shot{asset:source.clone(),start_us:0,duration_us:4_000_000,speed:1.0,trim_us:0}];
        let mut profile=Profile::default();
        let mut selection=MediaSelection::default();selection.videos_enabled=true;
        selection.videos.insert("Eagles".into(),KeywordSelection{selected:true,weight:100});
        profile.media_selection=Some(selection);
        assert_eq!(align_shots(&mut shots,&assets,None,&alignment,&profile),0);
        assert_eq!(shots[0].asset.keyword,"Generic");
    }
    #[test]
    fn alignment_never_replaces_project_intro_assets(){
        let alignment=KeywordAlignment{
            segments:vec![SegmentKeywords{start_us:0,end_us:5_000_000,groups:BTreeSet::from(["Jalen Hurts".to_owned()])}],
            image_scores:BTreeMap::new(),video_scores:BTreeMap::new(),matched_groups:1,
            confidence_by_segment:BTreeMap::new(),ambiguous_phonetic_terms:0
        };
        let intro=asset("/intro.mp4","Intro","video",Some(8.0));
        let relevant=asset("/jalen.mp4","Jalen Hurts","video",Some(8.0));
        let assets=vec![relevant];
        let mut shots=vec![Shot{asset:intro.clone(),start_us:0,duration_us:4_000_000,speed:1.0,trim_us:0}];
        let mut profile=Profile::default();let mut selection=MediaSelection::default();selection.videos_enabled=true;
        selection.videos.insert("Jalen Hurts".into(),KeywordSelection{selected:true,weight:100});profile.media_selection=Some(selection);
        assert_eq!(align_shots(&mut shots,&assets,Some(&[intro.clone()]),&alignment,&profile),0);
        assert_eq!(shots[0].asset.path,intro.path);
    }
    #[test]
    fn alignment_keeps_shots_outside_relevant_segment_unchanged(){
        let analysis=NarrationAnalysis{
            segments:vec![TranscriptSegment{id:"one".into(),has_source_id:true,start_us:0,end_us:5_000_000,text:"Jalen Hurts".into()}],
            context:String::new(),signature:"test".into(),has_segment_ids:true
        };
        let source=asset("/generic.jpg","Generic","image",None);
        let relevant=asset("/jalen.jpg","Jalen Hurts","image",None);
        let assets=vec![source.clone(),relevant];
        let alignment=match_assets(&analysis,&assets);
        let mut shots=vec![
            Shot{asset:source.clone(),start_us:0,duration_us:4_000_000,speed:1.0,trim_us:0},
            Shot{asset:source.clone(),start_us:6_000_000,duration_us:2_000_000,speed:1.0,trim_us:0},
        ];
        let mut profile=Profile::default();
        profile.media_selection=Some(automatic_selection(&alignment,false));
        let changed=align_shots(&mut shots,&assets,None,&alignment,&profile);
        assert_eq!(changed,1);
        assert_eq!(shots[0].asset.keyword,"Jalen Hurts");
        assert_eq!(shots[1].asset.keyword,"Generic");
    }
    #[test]
    fn alignment_uses_overlap_duration_when_a_shot_crosses_segment_boundaries() {
        let source = asset("/generic.jpg", "Generic", "image", None);
        let eagles = asset("/eagles.jpg", "Eagles", "image", None);
        let cowboys = asset("/cowboys.jpg", "Cowboys", "image", None);
        let assets = vec![source.clone(), eagles, cowboys];
        let alignment = KeywordAlignment {
            segments: vec![
                SegmentKeywords { start_us:0, end_us:5_000_000,
                    groups:BTreeSet::from(["Eagles".to_owned()]) },
                // The midpoint falls inside this tiny unmatched segment.
                SegmentKeywords { start_us:5_000_000, end_us:5_100_000,
                    groups:BTreeSet::from(["Packers".to_owned()]) },
                SegmentKeywords { start_us:5_100_000, end_us:10_000_000,
                    groups:BTreeSet::from(["Cowboys".to_owned()]) },
            ],
            ..Default::default()
        };
        let mut profile = Profile::default();
        let mut selection = MediaSelection::default();
        selection.images.insert("Eagles".into(), KeywordSelection { selected:true, weight:50 });
        selection.images.insert("Cowboys".into(), KeywordSelection { selected:true, weight:50 });
        profile.media_selection = Some(selection);
        let mut shots = vec![Shot { asset:source, start_us:0, duration_us:10_000_000, speed:1.0,trim_us:0 }];

        assert_eq!(align_shots(&mut shots, &assets, None, &alignment, &profile), 1);
        assert!(["Eagles", "Cowboys"].contains(&shots[0].asset.keyword.as_str()));
    }

    #[test]
    fn alignment_prefers_less_used_assets_and_then_higher_resolution() {
        let source = asset("/generic.jpg", "Generic", "image", None);
        let mut previously_used_4k = asset("/eagles-used-4k.jpg", "Eagles", "image", None);
        previously_used_4k.used_count = 4;
        previously_used_4k.width = Some(3840);
        previously_used_4k.height = Some(2160);
        let mut fresh_720 = asset("/eagles-fresh-720.jpg", "Eagles", "image", None);
        fresh_720.width = Some(1280);
        fresh_720.height = Some(720);
        let mut fresh_1080 = asset("/eagles-fresh-1080.jpg", "Eagles", "image", None);
        fresh_1080.width = Some(1920);
        fresh_1080.height = Some(1080);
        let assets = vec![source.clone(), previously_used_4k, fresh_720, fresh_1080];
        let alignment = KeywordAlignment {
            segments:vec![SegmentKeywords { start_us:0, end_us:5_000_000,
                groups:BTreeSet::from(["Eagles".to_owned()]) }],
            ..Default::default()
        };
        let mut profile = Profile::default();
        let mut selection = MediaSelection::default();
        selection.images.insert("Eagles".into(), KeywordSelection { selected:true, weight:100 });
        profile.media_selection = Some(selection);
        let mut shots = vec![Shot { asset:source, start_us:0, duration_us:5_000_000, speed:1.0,trim_us:0 }];

        assert_eq!(align_shots(&mut shots, &assets, None, &alignment, &profile), 1);
        assert_eq!(shots[0].asset.path, "/eagles-fresh-1080.jpg");
    }

    #[test]
    fn alignment_avoids_repeating_stills_when_another_matching_image_is_available() {
        let source = asset("/generic.jpg", "Generic", "image", None);
        let first = asset("/eagles-a.jpg", "Eagles", "image", None);
        let second = asset("/eagles-b.jpg", "Eagles", "image", None);
        let assets = vec![source.clone(), first, second];
        let alignment = KeywordAlignment {
            segments:vec![SegmentKeywords { start_us:0, end_us:8_000_000,
                groups:BTreeSet::from(["Eagles".to_owned()]) }],
            ..Default::default()
        };
        let mut profile = Profile::default();
        let mut selection = MediaSelection::default();
        selection.images.insert("Eagles".into(), KeywordSelection { selected:true, weight:100 });
        profile.media_selection = Some(selection);
        let mut shots = vec![
            Shot { asset:source.clone(), start_us:0, duration_us:4_000_000, speed:1.0,trim_us:0 },
            Shot { asset:source, start_us:4_000_000, duration_us:4_000_000, speed:1.0,trim_us:0 },
        ];

        assert_eq!(align_shots(&mut shots, &assets, None, &alignment, &profile), 2);
        assert_ne!(shots[0].asset.path, shots[1].asset.path);
    }

    #[test]
    fn alignment_prefers_video_clips_that_need_less_trimming() {
        let source = asset("/generic.mp4", "Generic", "video", Some(10.0));
        let long = asset("/eagles-long.mp4", "Eagles", "video", Some(20.0));
        let near = asset("/eagles-near.mp4", "Eagles", "video", Some(5.0));
        let assets = vec![source.clone(), long, near];
        let alignment = KeywordAlignment {
            segments:vec![SegmentKeywords { start_us:0, end_us:4_000_000,
                groups:BTreeSet::from(["Eagles".to_owned()]) }],
            ..Default::default()
        };
        let mut profile = Profile::default();
        let mut selection = MediaSelection::default();
        selection.videos_enabled = true;
        selection.videos.insert("Eagles".into(), KeywordSelection { selected:true, weight:100 });
        profile.media_selection = Some(selection);
        let mut shots = vec![Shot { asset:source, start_us:0, duration_us:4_000_000, speed:1.0,trim_us:0 }];

        assert_eq!(align_shots(&mut shots, &assets, None, &alignment, &profile), 1);
        assert_eq!(shots[0].asset.path, "/eagles-near.mp4");
    }

    #[test]
    fn automatic_keyword_scores_account_for_time_spent_on_each_topic() {
        let analysis = NarrationAnalysis {
            segments: vec![
                TranscriptSegment { id:"eagles".into(), has_source_id:true,
                    start_us:0, end_us:8_000_000, text:"Philadelphia Eagles".into() },
                TranscriptSegment { id:"cowboys".into(), has_source_id:true,
                    start_us:8_000_000, end_us:10_000_000, text:"Dallas Cowboys".into() },
            ],
            context:String::new(), signature:"duration-weighting".into(), has_segment_ids:true,
        };
        let assets = vec![
            asset("/eagles.jpg", "Philadelphia Eagles", "image", None),
            asset("/cowboys.jpg", "Dallas Cowboys", "image", None),
        ];

        let alignment = match_assets(&analysis, &assets);
        assert!(
            alignment.image_scores["Philadelphia Eagles"] > alignment.image_scores["Dallas Cowboys"]
        );
    }

    #[test]
    fn overlapping_caption_rows_do_not_double_count_keyword_duration() {
        let analysis = NarrationAnalysis {
            segments: vec![
                TranscriptSegment { id:"eagles-1".into(), has_source_id:true,
                    start_us:0, end_us:10_000_000, text:"Philadelphia Eagles".into() },
                TranscriptSegment { id:"eagles-2".into(), has_source_id:true,
                    start_us:5_000_000, end_us:15_000_000, text:"Philadelphia Eagles".into() },
                TranscriptSegment { id:"cowboys".into(), has_source_id:true,
                    start_us:15_000_000, end_us:37_000_000, text:"Dallas Cowboys".into() },
            ],
            context:String::new(), signature:"overlapping-captions".into(), has_segment_ids:true,
        };
        let assets = vec![
            asset("/eagles.jpg", "Philadelphia Eagles", "image", None),
            asset("/cowboys.jpg", "Dallas Cowboys", "image", None),
        ];

        let alignment = match_assets(&analysis, &assets);
        assert!(
            alignment.image_scores["Dallas Cowboys"] > alignment.image_scores["Philadelphia Eagles"]
        );
    }

    #[test]
    fn alignment_subtracts_video_only_intro_from_narration_timestamps() {
        let intro = asset("/intro.mp4", "Intro", "video", Some(5.0));
        let source = asset("/generic.jpg", "Generic", "image", None);
        let eagles = asset("/eagles.jpg", "Eagles", "image", None);
        let cowboys = asset("/cowboys.jpg", "Cowboys", "image", None);
        let assets = vec![source.clone(), eagles, cowboys];
        let intro_assets = vec![intro.clone()];
        let alignment = KeywordAlignment {
            segments: vec![
                SegmentKeywords { start_us:0, end_us:5_000_000,
                    groups:BTreeSet::from(["Eagles".to_owned()]) },
                SegmentKeywords { start_us:5_000_000, end_us:10_000_000,
                    groups:BTreeSet::from(["Cowboys".to_owned()]) },
            ],
            ..Default::default()
        };
        let mut profile = Profile::default();
        profile.video_intro_seconds = 5;
        let mut selection = MediaSelection::default();
        selection.images.insert("Eagles".into(), KeywordSelection { selected:true, weight:50 });
        selection.images.insert("Cowboys".into(), KeywordSelection { selected:true, weight:50 });
        profile.media_selection = Some(selection);
        let mut shots = vec![
            Shot { asset:intro.clone(), start_us:0, duration_us:5_000_000, speed:1.0,trim_us:0 },
            Shot { asset:source, start_us:5_000_000, duration_us:5_000_000, speed:1.0,trim_us:0 },
        ];

        assert_eq!(align_shots(&mut shots, &assets, Some(&intro_assets), &alignment, &profile), 1);
        assert_eq!(shots[0].asset.path, intro.path);
        assert_eq!(shots[1].asset.keyword, "Eagles");
    }

    #[test]
    fn alignment_uses_union_of_overlapping_caption_intervals_per_keyword() {
        let shot = Shot {
            asset:asset("/generic.jpg", "Generic", "image", None),
            start_us:0, duration_us:10_000_000, speed:1.0,trim_us:0,
        };
        let alignment = KeywordAlignment {
            segments:vec![
                SegmentKeywords { start_us:0, end_us:8_000_000,
                    groups:BTreeSet::from(["Eagles".to_owned(), "Cowboys".to_owned()]) },
                SegmentKeywords { start_us:5_000_000, end_us:10_000_000,
                    groups:BTreeSet::from(["Eagles".to_owned()]) },
            ],
            ..Default::default()
        };

        let weights = overlapping_group_weights(&shot, &alignment, 0);
        assert_eq!(weights["Eagles"], 10_000_000);
        assert_eq!(weights["Cowboys"], 8_000_000);
    }

}


#[cfg(test)]
mod audio_only_sidecar_tests {
    use super::*;
    #[test]
    fn missing_automatic_json_allows_manual_media_selection_but_explicit_missing_json_errors(){
        let root=std::env::temp_dir().join(format!("cb-audio-only-{}",crate::c_builder::random_seed()));
        fs::create_dir(&root).unwrap();let audio=root.join("voice.mp3");fs::write(&audio,b"audio fixture").unwrap();
        assert!(load_for_audio(&audio,10.0).unwrap().is_none());
        assert!(load_from_json_path(&audio.with_extension("json"),10.0).is_err());
        assert!(load_for_audio(&audio,0.0).is_err());
        let mut profile=Profile::default();
        profile.media_selection=Some(MediaSelection{images:BTreeMap::from([("tennis".into(),KeywordSelection{selected:true,weight:100})]),..Default::default()});
        let selection=profile.media_selection.clone();
        prepare_profile_with_alignment(&mut profile,None,30).unwrap();
        assert_eq!(profile.media_selection,selection);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn available_json_still_loads_for_matching_and_invalid_json_is_not_silenced(){
        let root=std::env::temp_dir().join(format!("cb-auto-json-{}",crate::c_builder::random_seed()));fs::create_dir(&root).unwrap();
        let audio=root.join("voice.mp3");let json=audio.with_extension("json");
        fs::write(&json,r#"{"segments":[{"start":0,"end":3,"text":"Philadelphia Eagles"}]}"#).unwrap();
        let analysis=load_for_audio(&audio,10.0).unwrap().unwrap();assert_eq!(analysis.segments[0].text,"Philadelphia Eagles");
        let image:Asset=serde_json::from_value(serde_json::json!({"path":"eagles.jpg","keyword":"Philadelphia Eagles","kind":"image","size":1,"modified_ns":1,"has_audio":false})).unwrap();
        let alignment=match_assets(&analysis,&[image]);
        assert!(alignment.image_scores.get("Philadelphia Eagles").is_some_and(|score|*score>0));
        fs::write(&json,b"not JSON").unwrap();assert!(load_for_audio(&audio,10.0).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
