// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! What a placed clip looks and sounds like: its patchable fields, speed, transform, keys and cutout.
//!
//! One arm per command, exactly as [`super::apply`] routes them here;
//! everything these arms share lives in the parent module.

use super::*;

/// Applies one of this module's commands. Any other is a routing error.
pub(super) fn apply(
    project: &mut Project,
    _mint: &mut IdMint,
    command: Command,
) -> Result<Outcome, CommandError> {
    match command {
        Command::ApplyGeneratedMotion { clip_id, expected_keys, keys, preset, canvas_style, recipe } => {
            let Some(clip) = project.active_mut().clip_mut(&clip_id) else {
                return Ok(Outcome::default());
            };
            let applied = crate::motion_preset::replace_generated_with_recipe(clip, &expected_keys, keys, preset, canvas_style, recipe)?;
            Ok(Outcome { created_id: None, applied })
        }

        Command::ClearGeneratedMotion { clip_id, expected_keys } => {
            let Some(clip) = project.active_mut().clip_mut(&clip_id) else {
                return Ok(Outcome::default());
            };
            let applied = crate::motion_preset::clear_generated(clip, &expected_keys)?;
            Ok(Outcome { created_id: None, applied })
        }

        Command::UpdateClip { clip_id, patch } => {
            let timeline = project.active_mut();
            let Some(clip) = timeline.clip_mut(&clip_id) else {
                return Ok(Outcome::default());
            };
            if patch.video_effects.as_ref().is_some_and(|effects| !crate::model::valid_cinematic_luts(effects)) {
                return Err(CommandError::UnsafeEdit { reason: "Invalid cinematic LUT chain: only one known LUT, intensity 0–100, no keys".into() });
            }
            if patch.video_effects.as_ref().is_some_and(|effects| effects.iter().any(|e| e.id.starts_with("concat.lut-")))
                && !matches!(clip.kind, ClipKind::Image | ClipKind::Video | ClipKind::Layer) {
                return Err(CommandError::UnsafeEdit { reason: "Cinematic LUTs require picture media or a visual layer".into() });
            }
            // Audio has no picture; adjustment layers currently apply stack-wide
            // treatments without a mask consumer. Reject rather than silently ignore.
            // A null mask remains valid for legacy cleanup.
            if matches!(clip.kind, crate::model::ClipKind::Audio | crate::model::ClipKind::Layer)
                && patch.mask.as_ref().is_some_and(|m| m.is_some()) {
                return Err(CommandError::UnsafeEdit { reason: "This clip kind has no native shape mask consumer".into() });
            }
            let mut applied = false;
            if patch.shape_fill.is_some() || patch.shape_stroke.is_some() {
                let valid = |s: &str| s.is_empty() || (matches!(s.len(),7|9) && s.starts_with('#') && s.as_bytes()[1..].iter().all(|b|b.is_ascii_hexdigit()));
                if clip.kind != ClipKind::Shape || clip.shape.is_none() ||
                    patch.shape_fill.as_deref().is_some_and(|s|!valid(s)) ||
                    patch.shape_stroke.as_deref().is_some_and(|s|!valid(s)) {
                    return Err(CommandError::UnsafeEdit{reason:"Shape paint requires a native shape and valid hex colors".into()});
                }
                let shape = clip.shape.as_mut().expect("validated shape");
                if let Some(fill)=patch.shape_fill {applied |= assign(&mut shape.fill,fill);}
                if let Some(stroke)=patch.shape_stroke {applied |= assign(&mut shape.stroke,stroke);}
            }
            if let Some(member) = patch.overlay_member {
                if member && (!matches!(clip.kind, crate::model::ClipKind::Image | crate::model::ClipKind::Video | crate::model::ClipKind::Shape | crate::model::ClipKind::Text | crate::model::ClipKind::Layer)
                    || clip.extra.contains_key("canvasOwner") || clip.extra.contains_key("gpuCaptionSource") || clip.extra.contains_key("captionWords")) {
                    return Err(CommandError::UnsafeEdit { reason:"Protected clip cannot become an overlay member".into() });
                }
                let old=clip.extra.remove("concatOverlayMember");
                if member {clip.extra.insert("concatOverlayMember".into(),serde_json::Value::Bool(true));}
                else{applied|=clip.extra.remove("concatTypographyLink").is_some();applied|=clip.extra.remove("concatTypographyInstance").is_some();}
                applied |= old.as_ref()!=clip.extra.get("concatOverlayMember");
            }
            if let Some(instance)=patch.typography_instance{
                if instance&&clip.extra.get("concatOverlayMember").and_then(serde_json::Value::as_bool)!=Some(true){return Err(CommandError::UnsafeEdit{reason:"Typography instance must be a native composition layer".into()});}
                if instance{applied|=clip.extra.insert("concatTypographyInstance".into(),serde_json::Value::Bool(true)).as_ref()!=Some(&serde_json::Value::Bool(true));}
                else{applied|=clip.extra.remove("concatTypographyInstance").is_some();}
            }
            if let Some(link)=patch.typography_link{
                let title=clip.kind==ClipKind::Text&&clip.text.as_ref().is_some_and(|t|!t.karaoke&&t.karaoke_words.is_empty());
                if (!title&&clip.extra.get("concatOverlayMember").and_then(serde_json::Value::as_bool)!=Some(true))
                    || !matches!(clip.kind,crate::model::ClipKind::Text|crate::model::ClipKind::Shape)
                    || clip.extra.contains_key("canvasOwner")||clip.extra.contains_key("gpuCaptionSource")||clip.extra.contains_key("captionWords")
                    || crate::caption_preview::caption_hidden(clip){
                    return Err(CommandError::UnsafeEdit{reason:"Protected typography link target".into()});
                }
                if link.is_null(){applied|=clip.extra.remove("concatTypographyLink").is_some();}
                else{
                    if link.as_object().is_none_or(|m| m.len() != 3)
                        || !link["id"].as_str().is_some_and(|v|!v.is_empty()&&v.len()<=128)
                        || link["slot"].as_u64().is_none_or(|v| v >= 24)
                        || !link["baseline"].is_object() || link.to_string().len()>8192 {
                        return Err(CommandError::UnsafeEdit{reason:"Invalid typography link".into()});
                    }
                    applied|=clip.extra.insert("concatTypographyLink".into(),link.clone()).as_ref()!=Some(&link);
                }
            }
            if let Some(g)=patch.overlay_gradient{
                let color=|key:&str|g[key].as_str().is_some_and(|s|matches!(s.len(),7|9)&&s.starts_with('#')&&s.as_bytes()[1..].iter().all(|b|b.is_ascii_hexdigit()));
                if clip.kind!=crate::model::ClipKind::Image||clip.extra.get("concatOverlayMember").and_then(serde_json::Value::as_bool)!=Some(true)
                    ||!color("from")||!color("to")||!g["angle"].as_f64().is_some_and(|n|n.is_finite()&&(-360.0..=360.0).contains(&n))
                    ||g.as_object().is_none_or(|o| o.len() != 3){return Err(CommandError::UnsafeEdit{reason:"Invalid editable overlay gradient".into()});}
                applied|=clip.extra.insert("concatOverlayGradient".into(),g.clone()).as_ref()!=Some(&g);
            }
            if let Some(name) = patch.name {
                applied |= assign(&mut clip.name, name);
            }
            if let Some(volume) = patch.volume {
                applied |= assign(&mut clip.volume, volume.max(0.0));
            }
            if let Some(fade_in) = patch.fade_in {
                applied |= assign(&mut clip.fade_in, fade_in.max(0.0));
            }
            if let Some(fade_out) = patch.fade_out {
                applied |= assign(&mut clip.fade_out, fade_out.max(0.0));
            }
            if let Some(opacity) = patch.opacity {
                applied |= assign(&mut clip.opacity, opacity.clamp(0.0, 1.0));
            }
            if let Some(preserve) = patch.preserve_pitch {
                applied |= assign(&mut clip.preserve_pitch, preserve);
            }
            if let Some(muted) = patch.muted {
                // Unmuted is the absent value, so a document never carries
                // a `muted: false` that means the same as nothing.
                applied |= assign(&mut clip.muted, muted.then_some(true));
            }
            if let Some(flip) = patch.flip_h {
                applied |= assign(&mut clip.flip_h, flip);
            }
            if let Some(flip) = patch.flip_v {
                applied |= assign(&mut clip.flip_v, flip);
            }
            if let Some(blend) = patch.blend {
                let blend = if blend == "normal" {
                    String::new()
                } else {
                    blend
                };
                applied |= assign(&mut clip.blend, blend);
            }
            if let Some(crop) = patch.crop {
                let crop = crop.map(Crop::tidy).filter(|crop| !crop.is_none());
                applied |= assign(&mut clip.crop, crop);
            }
            if let Some(mask) = patch.mask {
                applied |= assign(&mut clip.mask, mask.map(ClipMask::tidy));
            }
            if let Some(filters) = patch.filters {
                applied |= assign(&mut clip.filters, filters);
            }
            if let Some(effects) = patch.video_effects {
                applied |= assign(&mut clip.video_effects, effects);
            }
            if let Some(transition) = patch.transition_in {
                applied |= assign(&mut clip.transition_in, transition);
            }
            if let Some(signature) = patch.random_transition_signature {
                // A saved owned signature is compared with the *current* cut
                // on the next random action. Hand-editing the cut leaves this
                // marker behind, so the mismatch protects that manual edit.
                let marker = "concatRandomTransition";
                let next = signature.map(|cut| serde_json::to_value(cut)
                    .expect("serializable transition signature"));
                if clip.extra.get(marker) != next.as_ref() {
                    applied = true;
                    if let Some(value) = next {
                        clip.extra.insert(marker.to_owned(), value);
                    } else {
                        clip.extra.remove(marker);
                    }
                }
            }
            if let Some(text) = patch.text {
                // The name follows the words, like addTextClip snapshots it.
                if let Some(style) = &text {
                    applied |= assign(&mut clip.name, first_line(&style.content));
                }
                applied |= assign(&mut clip.text, text);
            }
            if let Some(stream) = patch.audio_stream {
                applied |= assign(&mut clip.audio_stream, stream);
            }
            if let Some(background) = patch.background {
                applied |= assign(&mut clip.background, background.map(Background::tidy));
            }
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::SetClipSpeed { clip_id, speed } => {
            let timeline = project.active_mut();
            let Some(clip) = timeline.clip_mut(&clip_id) else {
                return Ok(Outcome::default());
            };
            // The amount of source covered is held constant - that is what
            // makes this a speed change rather than a trim.
            let next = speed.clamp(MIN_SPEED, MAX_SPEED);
            let source_covered = clip.duration * clip.speed;
            let old_end = clip.start + clip.duration;
            // Bitwise so no assignment is short-circuited away. A rate set
            // by hand is a constant rate: the curve goes.
            let applied = assign(&mut clip.speed, next)
                | assign(
                    &mut clip.duration,
                    (source_covered / next).max(MIN_CLIP_DURATION),
                )
                | assign(&mut clip.speed_curve, None);
            // Slowed down, the clip grows into what follows it: the rest of
            // the lane moves along by the growth, as a freeze frame's does,
            // rather than being covered.
            let (track_id, start, duration) = (clip.track_id.clone(), clip.start, clip.duration);
            let grow = start + duration - old_end;
            if grow > 0.0 && !timeline.is_free(&track_id, start, duration, &[&clip_id]) {
                for other in timeline.clips_where(|other| {
                    other.id != clip_id
                        && other.track_id == track_id
                        && other.start >= old_end - crate::placement::TOUCH
                }) {
                    other.start += grow;
                }
            }
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::SetClipCutout { clip_id, cutout } => {
            let timeline = project.active_mut();
            let Some(clip) = timeline.clip_mut(&clip_id) else {
                return Ok(Outcome::default());
            };
            let applied = assign(&mut clip.cutout, cutout.map(Cutout::tidy));
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::SetClipStabilize { clip_id, stabilize } => {
            let timeline = project.active_mut();
            let Some(clip) = timeline.clip_mut(&clip_id) else {
                return Ok(Outcome::default());
            };
            // Only footage has a camera that moved: a still, a title, a
            // shape or a layer has nothing to steady.
            if clip.kind != ClipKind::Video && stabilize.is_some() {
                return Ok(Outcome::default());
            }
            let applied = assign(&mut clip.stabilize, stabilize.map(Stabilize::tidy));
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::AddCutoutStroke { clip_id, stroke } => {
            let timeline = project.active_mut();
            let Some(clip) = timeline.clip_mut(&clip_id) else {
                return Ok(Outcome::default());
            };
            let Some(stroke) = stroke.tidy() else {
                return Ok(Outcome::default());
            };
            let cutout = clip.cutout.get_or_insert_with(Cutout::auto);
            cutout.mode = CutoutMode::Custom;
            cutout.strokes.push(stroke);
            Ok(Outcome {
                created_id: None,
                applied: true,
            })
        }

        Command::SetClipKey {
            clip_id,
            property,
            at,
            value,
            ease,
        } => {
            let timeline = project.active_mut();
            let Some(clip) = timeline.clip_mut(&clip_id) else {
                return Ok(Outcome::default());
            };
            if !at.is_finite() || !value.is_finite() {
                return Ok(Outcome::default());
            }
            if property.is_mask() && matches!(clip.kind, crate::model::ClipKind::Audio | crate::model::ClipKind::Layer) {
                return Err(CommandError::UnsafeEdit { reason: "This clip kind has no native shape mask keyframe consumer".into() });
            }
            // Clamped the way the field itself is, so a key can never hold a
            // value the constant would have been refused. The clamps are the
            // ones ClipPatch applies; keeping them here as well is what stops
            // a key being the back door round them.
            let value = match property {
                KeyProperty::Scale => value.clamp(MIN_SCALE, MAX_SCALE),
                KeyProperty::Opacity => value.clamp(0.0, 1.0),
                // No ceiling, matching ClipPatch: the level fader goes to
                // +24 dB because quiet material needs it, and a key is the
                // same value at a different instant.
                KeyProperty::Volume => value.max(0.0),
                KeyProperty::OffsetX | KeyProperty::OffsetY | KeyProperty::Rotation => value,
                mask => ClipMask::clamp(mask, value),
            };
            let before = clip.keys.clone();
            clip.set_key(property, at, value, ease);
            Ok(Outcome {
                created_id: None,
                applied: clip.keys != before,
            })
        }

        Command::ClearClipKey {
            clip_id,
            property,
            at,
        } => {
            let timeline = project.active_mut();
            let Some(clip) = timeline.clip_mut(&clip_id) else {
                return Ok(Outcome::default());
            };
            let applied = clip.clear_key(property, at);
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::ClearClipKeys { clip_id, property } => {
            let timeline = project.active_mut();
            let Some(clip) = timeline.clip_mut(&clip_id) else {
                return Ok(Outcome::default());
            };
            let applied = clip.clear_keys(property);
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::SetEffectKey {
            clip_id,
            entry,
            key,
            at,
            value,
            ease,
        } => {
            let timeline = project.active_mut();
            let Some(link) = timeline
                .clip_mut(&clip_id)
                .and_then(|clip| clip.video_effects.get_mut(entry))
            else {
                return Ok(Outcome::default());
            };
            if !at.is_finite() || !value.is_finite() {
                return Ok(Outcome::default());
            }
            if link.id.starts_with("concat.lut-") {
                return Err(CommandError::UnsafeEdit { reason: "Cinematic LUT intensity is not keyframed".into() });
            }
            let before = link.keys.clone();
            link.set_key(&key, at, value, ease);
            Ok(Outcome {
                created_id: None,
                applied: link.keys != before,
            })
        }

        Command::ClearEffectKey {
            clip_id,
            entry,
            key,
            at,
        } => {
            let timeline = project.active_mut();
            let Some(link) = timeline
                .clip_mut(&clip_id)
                .and_then(|clip| clip.video_effects.get_mut(entry))
            else {
                return Ok(Outcome::default());
            };
            let applied = link.clear_key(&key, at);
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::ClearEffectKeys {
            clip_id,
            entry,
            key,
        } => {
            let timeline = project.active_mut();
            let Some(link) = timeline
                .clip_mut(&clip_id)
                .and_then(|clip| clip.video_effects.get_mut(entry))
            else {
                return Ok(Outcome::default());
            };
            let applied = link.clear_keys(&key);
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::SetClipSpeedCurve { clip_id, curve } => {
            let timeline = project.active_mut();
            let Some(clip) = timeline.clip_mut(&clip_id) else {
                return Ok(Outcome::default());
            };
            let curve = curve.filter(|points| crate::speed::curve_of(points).is_some());
            let source_covered = clip.duration * clip.speed;
            let mean = curve
                .as_ref()
                .map(|points| crate::speed::mean_of(points))
                .unwrap_or(clip.speed)
                .clamp(MIN_SPEED, MAX_SPEED);
            let applied = assign(&mut clip.speed_curve, curve)
                | assign(&mut clip.speed, mean)
                | assign(
                    &mut clip.duration,
                    (source_covered / mean).max(MIN_CLIP_DURATION),
                );
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::SetClipTransform {
            clip_id,
            scale,
            offset_x,
            offset_y,
            rotation,
            stretch_x,
            stretch_y,
        } => {
            let timeline = project.active_mut();
            let Some(clip) = timeline.clip_mut(&clip_id) else {
                return Ok(Outcome::default());
            };
            let mut applied = false;
            if let Some(scale) = scale {
                applied |= assign(&mut clip.scale, scale.clamp(MIN_SCALE, MAX_SCALE));
            }
            if let Some(offset) = offset_x {
                applied |= assign(&mut clip.offset_x, offset.clamp(-MAX_OFFSET, MAX_OFFSET));
            }
            if let Some(offset) = offset_y {
                applied |= assign(&mut clip.offset_y, offset.clamp(-MAX_OFFSET, MAX_OFFSET));
            }
            if let Some(rotation) = rotation {
                applied |= assign(&mut clip.rotation, wrap_rotation(rotation));
            }
            if let Some(stretch) = stretch_x {
                applied |= assign(&mut clip.stretch_x, stretch.clamp(MIN_STRETCH, MAX_STRETCH));
            }
            if let Some(stretch) = stretch_y {
                applied |= assign(&mut clip.stretch_y, stretch.clamp(MIN_STRETCH, MAX_STRETCH));
            }
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::SetClipMask {
            clip_id,
            mask,
            transition_behavior,
            entrance_start_at,
            entrance_end_at,
        } => {
            let clip=project.active_mut().clip_mut(&clip_id).ok_or_else(||CommandError::UnsafeEdit {
                reason:"The mask target no longer exists; re-read the selected clips".into()
            })?;
            let has_incoming_transition=clip.transition_in.is_some();
            let behavior=match transition_behavior {
                Some(value)=>value,
                None if has_incoming_transition=>return Err(CommandError::UnsafeEdit {
                    reason:"This clip already has an incoming transition. Choose transitionBehavior preserve, replace or combine before adding the mask.".into()
                }),
                None=>crate::model::MaskTransitionBehavior::Preserve,
            };
            let next_mask=if mask.is_null(){None}else{
                let parsed=serde_json::from_value::<crate::model::ClipMask>(mask)
                    .map_err(|error|CommandError::UnsafeEdit {
                        reason:format!("The mask geometry is invalid: {error}")
                    })?;
                Some(parsed.tidy())
            };
            if behavior!=crate::model::MaskTransitionBehavior::Combine
                &&(entrance_start_at.is_some()||entrance_end_at.is_some()) {
                return Err(CommandError::UnsafeEdit {
                    reason:"entranceStartAt and entranceEndAt are only valid with transitionBehavior combine".into()
                });
            }
            if behavior==crate::model::MaskTransitionBehavior::Combine {
                if next_mask.is_none() {
                    return Err(CommandError::UnsafeEdit { reason:"A combined entrance reveal requires a mask object".into() });
                }
                if clip.is_keyed(KeyProperty::MaskOpacity) {
                    return Err(CommandError::UnsafeEdit {
                        reason:"The mask already has maskOpacity keyframes. They were preserved; clear or reposition them before requesting a combined entrance.".into()
                    });
                }
                if next_mask.as_ref().is_some_and(|value|value.opacity<=0.0) {
                    return Err(CommandError::UnsafeEdit {
                        reason:"A combined entrance needs a visible mask opacity above zero; use preserve for a fully bypassed mask.".into()
                    });
                }
                let default_end=clip.transition_in.as_ref()
                    .map(|transition|transition.duration/clip.duration.max(1.0/60.0))
                    .filter(|value|value.is_finite()&&*value>0.0)
                    .unwrap_or(0.25).clamp(0.01,1.0);
                let start=entrance_start_at.unwrap_or(0.0);
                let end=entrance_end_at.unwrap_or(default_end);
                if !start.is_finite()||!end.is_finite()
                    ||start<0.0||end>1.0||start>=end {
                    return Err(CommandError::UnsafeEdit {
                        reason:"Combined mask entrance needs 0 <= entranceStartAt < entranceEndAt <= 1".into()
                    });
                }
                let before=clip.clone();
                clip.mask=next_mask;
                let start_opacity=clip.mask.as_ref().map_or(1.0,|value|value.opacity);
                clip.set_key(KeyProperty::MaskOpacity,start,start_opacity,KeyEase::IN_OUT);
                clip.set_key(KeyProperty::MaskOpacity,end,0.0,KeyEase::IN_OUT);
                return Ok(Outcome { created_id:None, applied:*clip!=before });
            }
            let before=clip.clone();
            clip.mask=next_mask;
            if behavior==crate::model::MaskTransitionBehavior::Replace {
                clip.transition_in=None;
            }
            Ok(Outcome { created_id:None, applied:*clip!=before })
        }
        Command::FrameClip {
            clip_id,
            framing,
            at,
            focal_x,
            focal_y,
        } => {
            if !at.is_finite() || !(0.0..=1.0).contains(&at) {
                return Err(CommandError::UnsafeEdit { reason: "Fit/Fill key time must be between 0 and 1 of the clip".into() });
            }
            let (frame, clip_snapshot, media_width, media_height) = {
                let timeline = project.active();
                let frame = (timeline.video.width, timeline.video.height);
                if frame.0 == 0 || frame.1 == 0 {
                    return Err(CommandError::UnsafeEdit { reason: "Timeline dimensions are invalid; set a valid output size before framing media".into() });
                }
                let clip = timeline.clip(&clip_id).ok_or_else(||CommandError::UnsafeEdit {
                    reason:"The framing target no longer exists; re-read the selected clips".into()
                })?;
                if !matches!(clip.kind,crate::model::ClipKind::Image|crate::model::ClipKind::Video) {
                    return Err(CommandError::UnsafeEdit { reason: "Fit/Fill only supports original image and video clips".into() });
                }
                let media = project.media_by_id(&clip.media_id).ok_or(CommandError::MediaGone)?;
                let width = media.width.filter(|value|*value>0).ok_or_else(||CommandError::UnsafeEdit {
                    reason:format!("Source width is missing or invalid for {}; re-probe or reimport the media",clip.name)
                })?;
                let height = media.height.filter(|value|*value>0).ok_or_else(||CommandError::UnsafeEdit {
                    reason:format!("Source height is missing or invalid for {}; re-probe or reimport the media",clip.name)
                })?;
                (frame,clip.clone(),width,height)
            };
            let media=(Some(media_width),Some(media_height));
            let scale=clip_snapshot.framing_scale(framing,media,frame,at).ok_or_else(||CommandError::UnsafeEdit {
                reason:"The source dimensions or crop geometry cannot be framed safely".into()
            })?;
            let crop=clip_snapshot.crop.unwrap_or_default().tidy();
            let picture=(
                f64::from(media_width)*(1.0-crop.left-crop.right),
                f64::from(media_height)*(1.0-crop.top-crop.bottom),
            );
            let rotation=clip_snapshot.value_at(KeyProperty::Rotation,at);
            let has_focal=focal_x.is_some()||focal_y.is_some();
            let (offset_x,offset_y)=if has_focal {
                if crate::canvas_viewport::Viewport::of(&clip_snapshot).is_some() {
                    return Err(CommandError::UnsafeEdit { reason:"Canvas viewport focal framing is not supported yet; clear the viewport or use its native foreground controls".into() });
                }
                let focal=(focal_x.unwrap_or(0.5),focal_y.unwrap_or(0.5));
                if !focal.0.is_finite()||!focal.1.is_finite()
                    ||!(0.0..=1.0).contains(&focal.0)||!(0.0..=1.0).contains(&focal.1) {
                    return Err(CommandError::UnsafeEdit { reason:"Focal coordinates must be fractions from 0 to 1 of the cropped picture".into() });
                }
                let (x,y)=crate::model::framing_focal_offset(picture,frame,scale,rotation,focal)
                    .ok_or_else(||CommandError::UnsafeEdit { reason:"The focal point cannot be resolved for this source geometry".into() })?;
                if x.abs()>crate::model::ranges::MAX_OFFSET||y.abs()>crate::model::ranges::MAX_OFFSET {
                    return Err(CommandError::UnsafeEdit { reason:"That focal point would move the picture beyond the native ±3-frame offset range; choose a nearer point".into() });
                }
                (x,y)
            } else {
                (0.0,0.0)
            };
            if framing==Framing::Fill
                &&crate::canvas_viewport::Viewport::of(&clip_snapshot).is_none()
                &&!crate::model::framing_covers_canvas(picture,frame,scale,rotation,(offset_x,offset_y)) {
                return Err(CommandError::UnsafeEdit { reason:"The requested fill or focal point would expose blank canvas; choose a nearer focal point or revise the crop/rotation".into() });
            }
            let clip=project.active_mut().clip_mut(&clip_id).ok_or_else(||CommandError::UnsafeEdit {
                reason:"The framing target disappeared before the edit could be applied".into()
            })?;
            let before=clip.clone();
            clip.write_at(KeyProperty::Scale,scale,at);
            clip.write_at(KeyProperty::OffsetX,offset_x,at);
            clip.write_at(KeyProperty::OffsetY,offset_y,at);
            // A stretch is a picture pulled out of its shape, and neither a
            // fit nor a fill is: both are the picture as it was shot.
            clip.stretch_x=1.0;
            clip.stretch_y=1.0;
            Ok(Outcome { created_id:None, applied:*clip!=before })
        }

        _ => unreachable!("commands::apply routes only this module's commands here"),
    }
}

#[cfg(test)]
mod mask_transition_behavior_tests {
    use super::*;
    use std::sync::Arc;

    fn project_with_incoming_transition() -> Project {
        let mut project=Project::new();
        let mut clip=Clip::blank("c1","T1",ClipKind::Video,"clip",0.0,5.0);
        clip.transition_in=Some(Transition {
            timing: Default::default(),
            id:"cross-fade".into(),
            duration:1.0,
            intensity:None,
            params:Default::default(),
        });
        project.active_mut().clips.push(Arc::new(clip));
        project
    }

    fn set_mask(behavior:Option<crate::model::MaskTransitionBehavior>)->Command {
        Command::SetClipMask {
            clip_id:"c1".into(),
            mask:serde_json::json!({"shape":"circle"}),
            transition_behavior:behavior,
            entrance_start_at:None,
            entrance_end_at:None,
        }
    }

    #[test]
    fn an_existing_incoming_transition_requires_an_explicit_policy() {
        let mut project=project_with_incoming_transition();
        let before=project.clone();
        let result=apply(&mut project,&mut IdMint::default(),set_mask(None));
        assert!(result.is_err());
        assert_eq!(project,before);
    }

    #[test]
    fn preserve_keeps_the_transition_and_replace_removes_only_that_transition() {
        let mut preserved=project_with_incoming_transition();
        apply(&mut preserved,&mut IdMint::default(),
            set_mask(Some(crate::model::MaskTransitionBehavior::Preserve))).unwrap();
        assert_eq!(preserved.active().clips[0].transition_in.as_ref().unwrap().id,"cross-fade");
        assert!(preserved.active().clips[0].mask.is_some());

        let mut replaced=project_with_incoming_transition();
        apply(&mut replaced,&mut IdMint::default(),
            set_mask(Some(crate::model::MaskTransitionBehavior::Replace))).unwrap();
        assert!(replaced.active().clips[0].transition_in.is_none());
        assert!(replaced.active().clips[0].mask.is_some());
    }

    #[test]
    fn combine_keeps_transition_and_adds_only_mask_opacity_reveal_keys() {
        let mut project=project_with_incoming_transition();
        apply(&mut project,&mut IdMint::default(),
            set_mask(Some(crate::model::MaskTransitionBehavior::Combine))).unwrap();
        let clip=&project.active().clips[0];
        assert_eq!(clip.transition_in.as_ref().unwrap().id,"cross-fade");
        let mask_keys: Vec<_> = clip.keys_on(KeyProperty::MaskOpacity).collect();
        assert_eq!(mask_keys.len(),2);
        assert_eq!(mask_keys[0].value,1.0);
        assert_eq!(mask_keys[1].value,0.0);
        assert_eq!(clip.keys_on(KeyProperty::Opacity).count(),0);
    }

    #[test]
    fn combine_rejects_invisible_masks_and_invalid_entrance_ranges() {
        let mut invisible=project_with_incoming_transition();
        let mut command=set_mask(Some(crate::model::MaskTransitionBehavior::Combine));
        if let Command::SetClipMask{mask,..}=&mut command {
            *mask=serde_json::json!({"shape":"circle","opacity":0.0});
        }
        assert!(apply(&mut invisible,&mut IdMint::default(),command).is_err());

        let mut invalid_time=project_with_incoming_transition();
        let mut command=set_mask(Some(crate::model::MaskTransitionBehavior::Combine));
        if let Command::SetClipMask{entrance_start_at,entrance_end_at,..}=&mut command {
            *entrance_start_at=Some(0.5);
            *entrance_end_at=Some(0.2);
        }
        assert!(apply(&mut invalid_time,&mut IdMint::default(),command).is_err());
    }

    #[test]
    fn combine_refuses_to_overwrite_existing_mask_opacity_keys() {
        let mut project=project_with_incoming_transition();
        let clip=project.active_mut().clip_mut("c1").unwrap();
        clip.set_key(KeyProperty::MaskOpacity,0.4,0.6,KeyEase::LINEAR);
        let before=project.clone();
        let result=apply(&mut project,&mut IdMint::default(),
            set_mask(Some(crate::model::MaskTransitionBehavior::Combine)));
        assert!(result.is_err());
        assert_eq!(project,before);
    }
}
