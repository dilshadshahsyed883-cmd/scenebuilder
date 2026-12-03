// SPDX-License-Identifier: AGPL-3.0-or-later
//! Editable GPU caption artifacts. This module validates speech timings, never guesses them.
use crate::Command;
use crate::model::{CaptionWord, Clip, TextStyle};
use serde::Deserialize;

/// Versioned result returned by the configured Concat worker.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Artifact {
    /// Supported result schema.
    pub version: u32,
    /// Source clip in the uploaded project snapshot.
    pub source_clip_id: String,
    /// Timeline start of the source clip, in milliseconds.
    pub timeline_start_ms: u64,
    /// The selected caption look, independent from recognition cache identity.
    pub preset: String,
    /// Phrase cues, timed relative to source clip playback.
    pub cues: Vec<ArtifactCue>,
}
/// One phrase and its speech-derived word intervals.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactCue {
    /// Inclusive cue start relative to the source clip.
    pub start_ms: u64,
    /// Exclusive cue end relative to the source clip.
    pub end_ms: u64,
    /// Displayed phrase.
    pub text: String,
    /// Word intervals relative to the source clip (not the cue).
    #[serde(default)]
    pub words: Vec<CaptionWord>,
}
/// Validate optional grouping without changing legacy documents.
pub fn group_range(value: Option<&serde_json::Value>) -> Result<Option<(usize, usize)>, String> {
    let Some(value)=value else { return Ok(None); };
    let min=value.get("min").and_then(serde_json::Value::as_u64).ok_or("Missing minimum caption words")?;
    let max=value.get("max").and_then(serde_json::Value::as_u64).ok_or("Missing maximum caption words")?;
    if !value.as_object().is_some_and(|o|o.len()==2) || min<1 || max>20 || min>max { return Err("Caption word range must satisfy 1 <= min <= max <= 20".into()); }
    Ok(Some((min as usize,max as usize)))
}

impl Artifact {
    /// Repartition validated exact words; no new timings, no crossing long pauses.
    pub fn regroup(&mut self, min: usize, max: usize) -> Result<(), String> {
        if min<1 || max>20 || min>max { return Err("Invalid caption word range".into()); }
        let mut words=Vec::new();
        let mut previous_end=0u64;
        for cue in &self.cues {
            if cue.start_ms<previous_end||cue.end_ms<=cue.start_ms{return Err("Invalid or overlapping caption cue".into());}
            previous_end=cue.end_ms;
            if cue.words.is_empty() || cue.text.split_whitespace().collect::<Vec<_>>().join(" ") != cue.words.iter().map(|w|w.text.as_str()).collect::<Vec<_>>().join(" ") { return Err("Regrouping requires matching word-level caption text".into()); }
            let mut prev=cue.start_ms;
            for w in &cue.words {
                if w.start_ms<prev || w.end_ms<=w.start_ms || w.end_ms>cue.end_ms {return Err("Invalid caption word interval".into());}
                prev=w.end_ms;
                words.push(w.clone());
            }
        }
        let mut result=Vec::new();
        {
            let run=&words;
            let mut start=0;
            while start<run.len() {
                let mut end=start+1;
                while end<run.len() && run[end].start_ms.saturating_sub(run[end-1].end_ms)<=500 { end+=1; }
                let count=end-start;
                let lower=count.div_ceil(max);
                let upper=(count/min).max(lower);
                let target=(min+max)/2;
                let groups=((count+target/2)/target).clamp(lower,upper);
                let base=count/groups;
                let extra=count%groups;
                let mut at=start;
                for i in 0..groups {
                    let size=base+usize::from(i<extra);
                    let part=&run[at..at+size];
                    result.push(ArtifactCue{start_ms:part[0].start_ms,end_ms:part[size-1].end_ms,text:part.iter().map(|w|w.text.as_str()).collect::<Vec<_>>().join(" "),words:part.to_vec()});
                    at+=size;
                }
                start=end;
            }
        }
        self.cues=result;
        Ok(())
    }
    /// Validate a bounded artifact and translate into ordinary editable text clips.
    /// All commands belong in one atomic batch/Undo operation.
    pub fn commands(&self) -> Result<Vec<Command>, String> {
        if self.version != 1
            || self.source_clip_id.is_empty()
            || self.cues.is_empty()
            || self.cues.len() > 100_000
            || self.timeline_start_ms > 86_400_000
        {
            return Err("Invalid GPU caption artifact version, source or cue count".into());
        }
        // Returned artifacts can carry any native gallery ID. Legacy worker
        // aliases remain supported for retrying previously rendered ZIPs.
        if !matches!(self.preset.as_str(),
            "purple-word" | "yellow-bar" | "classic" |
            "cuda-caption.classic-subtitle" | "cuda-caption.bold-highlight" |
            "cuda-caption.cinematic-title" | "cuda-caption.minimal-clean" |
            "cuda-caption.news-alert" | "cuda-caption.modern-accent" |
            "cuda-caption.karaoke-highlight" |
            "cuda-caption.preset-1-purple-word" |
            "cuda-caption.preset-2-yellow-bar"
        ) {
            return Err("Unsupported GPU caption preset".into());
        }
        let mut previous = 0;
        self.cues
            .iter()
            .map(|cue| {
                if cue.start_ms < previous
                    || cue.end_ms <= cue.start_ms
                    || cue.end_ms > 86_400_000
                    || cue.text.trim().is_empty()
                    || cue.text.len() > 8192
                {
                    return Err("Invalid or overlapping GPU caption interval".into());
                }
                previous = cue.end_ms;
                let purple = matches!(self.preset.as_str(),
                    "purple-word" | "cuda-caption.preset-1-purple-word" |
                    "cuda-caption.karaoke-highlight");
                let yellow = matches!(self.preset.as_str(),
                    "yellow-bar" | "cuda-caption.preset-2-yellow-bar");
                let mut style = TextStyle {
                    content: cue.text.to_uppercase(),
                    font_family: "Inter".into(),
                    font_weight: 900.0,
                    font_size: 0.053,
                    color: if yellow { "#000000" } else { "#ffffff" }.into(),
                    background: if yellow { "#ffff00" } else { "" }.into(),
                    stroke_width: if yellow { 0.0 } else { 0.004 },
                    shadow: !yellow,
                    karaoke: purple,
                    karaoke_background: if purple { "#a020f0" } else { "" }.into(),
                    ..TextStyle::default()
                };
                if !cue.words.is_empty() {
                    style.karaoke_words = cue
                        .words
                        .iter()
                        .map(|word| {
                            Ok(CaptionWord {
                                text: word.text.to_uppercase(),
                                start_ms: word
                                    .start_ms
                                    .checked_sub(cue.start_ms)
                                    .ok_or("Word starts before its phrase")?,
                                end_ms: word
                                    .end_ms
                                    .checked_sub(cue.start_ms)
                                    .ok_or("Word ends before its phrase")?,
                            })
                        })
                        .collect::<Result<Vec<_>, String>>()?;
                    style.validate_caption_words((cue.end_ms - cue.start_ms) as f64 / 1000.0)?;
                } else if purple {
                    return Err(
                        "Purple word highlighting requires actual speech word timestamps".into(),
                    );
                }
                Ok(Command::AddTextClip {
                    track_id: None,
                    above: true,
                    start: (self.timeline_start_ms + cue.start_ms) as f64 / 1000.0,
                    duration: Some((cue.end_ms - cue.start_ms) as f64 / 1000.0),
                    offset_y: Some(0.35),
                    style: Some(style),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn artifact_import_preserves_exact_words_and_source_placement() {
        let result:Artifact=serde_json::from_value(serde_json::json!({"version":1,"sourceClipId":"voice1","timelineStartMs":2000,"preset":"purple-word","cues":[{"startMs":500,"endMs":1500,"text":"But happened","words":[{"text":"But","startMs":500,"endMs":750},{"text":"happened","startMs":900,"endMs":1500}]}]})).unwrap();
        let commands = result.commands().unwrap();
        let Command::AddTextClip {
            start,
            style: Some(style),
            ..
        } = &commands[0]
        else {
            panic!("native text command")
        };
        assert_eq!(*start, 2.5);
        assert_eq!(style.content, "BUT HAPPENED");
        assert_eq!(style.karaoke_words[1].start_ms, 400);
        assert_eq!(style.karaoke_background, "#a020f0");
    }
    #[test]
    fn native_caption_artifacts_use_safe_bottom_position() {
        for preset in [
            "yellow-bar", "cuda-caption.preset-2-yellow-bar",
            "classic", "cuda-caption.classic-subtitle",
            "cuda-caption.news-alert", "cuda-caption.bold-highlight",
        ] {
            let result = Artifact {
                version: 1,
                source_clip_id: "voice1".into(),
                timeline_start_ms: 0,
                preset: preset.into(),
                cues: vec![ArtifactCue {
                    start_ms: 0,
                    end_ms: 1000,
                    text: "Example".into(),
                    words: vec![],
                }],
            };
            let commands = result.commands().expect("native GPU preset supported");
            let Command::AddTextClip { offset_y, style: Some(style), .. } = &commands[0]
                else { panic!("one editable caption clip") };
            assert_eq!(*offset_y, Some(0.35));
            if preset.contains("yellow") {
                assert_eq!(style.background, "#ffff00");
                assert_eq!(style.color, "#000000");
            }
        }
    }

    #[test]
    fn purple_rejects_guessed_missing_and_overlapping_words() {
        let mut result = Artifact {
            version: 1,
            source_clip_id: "v1".into(),
            timeline_start_ms: 0,
            preset: "purple-word".into(),
            cues: vec![ArtifactCue {
                start_ms: 0,
                end_ms: 1000,
                text: "A B".into(),
                words: vec![],
            }],
        };
        assert!(result.commands().is_err());
        result.cues[0].words = vec![
            CaptionWord {
                text: "A".into(),
                start_ms: 0,
                end_ms: 700,
            },
            CaptionWord {
                text: "B".into(),
                start_ms: 500,
                end_ms: 1000,
            },
        ];
        assert!(result.commands().is_err());
        result.preset = "yellow-bar".into();
        result.cues[0].words.clear();
        assert!(result.commands().is_ok());
    }
}

/// Convert an accurately timed phrase into private render windows, preserving
/// one editable project clip. Speech gaps deliberately have no active word.
pub fn render_segments(clip: &Clip) -> Result<Vec<Clip>, String> {
    let Some(mut style) = clip
        .text
        .clone()
        .filter(|s| !s.karaoke_background.is_empty() || (s.karaoke && (!s.karaoke_words.is_empty() || clip.extra.contains_key("captionWords"))))
    else {
        return Ok(vec![clip.clone()]);
    };
    if style.karaoke_words.is_empty() {
        if let Some(words) = clip.extra.get("captionWords") {
            style.karaoke_words = serde_json::from_value(words.clone())
                .map_err(|e| format!("Invalid caption word data: {e}"))?;
        }
    }
    style.validate_caption_words(clip.duration)?;
    let mut boundaries = vec![(0.0, None)];
    for (index, word) in style.karaoke_words.iter().enumerate() {
        boundaries.push((word.start_ms as f64 / 1000.0, Some(index)));
        boundaries.push((word.end_ms as f64 / 1000.0, None));
    }
    boundaries.push((clip.duration, None));
    boundaries.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut result = Vec::new();
    for window in boundaries.windows(2) {
        let (start, active) = window[0];
        let end = window[1].0;
        if end <= start {
            continue;
        }
        let mut segment = clip.clone();
        segment.rewindow_keys(clip.duration, start, end);
        segment.start = clip.start + start;
        segment.duration = end - start;
        let mut text = style.clone();
        text.karaoke_word = active;
        segment.text = Some(text);
        result.push(segment);
    }
    Ok(result)
}

#[cfg(test)]
mod render_tests {
    use super::*;
    use crate::model::ClipKind;
    #[test]
    fn phrase_windows_use_exact_word_edges_and_leave_speech_gaps_unhighlighted() {
        let mut clip = Clip::blank("cap1", "T4", ClipKind::Text, "phrase", 2.0, 1.0);
        clip.text = Some(TextStyle {
            content: "BUT HAPPENED".into(),
            karaoke_background: "#a020f0".into(),
            karaoke_words: vec![
                CaptionWord {
                    text: "BUT".into(),
                    start_ms: 100,
                    end_ms: 300,
                },
                CaptionWord {
                    text: "HAPPENED".into(),
                    start_ms: 450,
                    end_ms: 900,
                },
            ],
            ..TextStyle::default()
        });
        let before = serde_json::to_value(&clip).unwrap();
        let windows = render_segments(&clip).unwrap();
        assert_eq!(windows.len(), 5);
        assert_eq!(windows[0].text.as_ref().unwrap().karaoke_word, None);
        assert_eq!(windows[1].text.as_ref().unwrap().karaoke_word, Some(0));
        assert_eq!(windows[3].text.as_ref().unwrap().karaoke_word, Some(1));
        assert!((windows[1].start - 2.1).abs() < 1e-9);
        assert!((windows[1].duration - 0.2).abs() < 1e-9);
        assert_eq!(before, serde_json::to_value(&clip).unwrap());
        assert!(
            !serde_json::to_string(&windows[1])
                .unwrap()
                .contains("karaokeWord\"")
        );
        clip.text.as_mut().unwrap().karaoke_words.clear();
        assert!(render_segments(&clip).is_err());
    }
}
