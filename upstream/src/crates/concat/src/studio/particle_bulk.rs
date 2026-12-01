// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
pub(super) const IDS: [&str; 20] = [
    "stars",
    "gold-sparkles",
    "embers",
    "fireflies",
    "bokeh",
    "dust-motes",
    "snow",
    "rain",
    "ash",
    "light-leaks",
    "shooting-stars",
    "confetti",
    "black-dust", "dark-ash", "black-smoke", "dark-debris", "black-confetti", "dark-grunge", "dark-film-grain", "dark-ink",
];
/// Stable catalogue IDs, shared by the native callback and live MCP.
pub(super) fn particle_preset_index(id: &str) -> Option<i32> {
    let name = id.strip_prefix("concat.particles-")?;
    IDS.iter().position(|candidate| *candidate == name).map(|i| i as i32)
}

fn without_particles(chain: &[model::AppliedFilter]) -> Vec<model::AppliedFilter> {
    chain.iter().filter(|entry| !entry.id.starts_with("concat.particles-")).cloned().collect()
}

impl Studio {
    /// Remove only particle overlays from the selected original media.
    pub(super) fn clear_particles_selected(&mut self) {
        self.flush_commit();
        // A collapsed selection is a parent surface, not a list of child targets.
        // Production transactions already supply explicit native clip IDs.
        if !self.production_transaction {
            if self.selected_parent_id().is_some() {
                let Some((id, mut clip)) = self.parent_inspector_clip() else {
                    self.notify("Select a visual compound to clear parent particles.", true);
                    return;
                };
                let effects = without_particles(&clip.video_effects);
                if effects != clip.video_effects {
                    clip.video_effects = effects;
                    self.commit_parent_clip(id, clip);
                } else {
                    self.notify("No particle overlays on the compound parent", false);
                }
                return;
            }
            if self.timeline().clips.iter().any(|c| self.selection.contains(&c.id) && self.scoped_collapsed(c).is_some()) {
                self.notify("Select one compound parent or open its contents to clear child particles.", true);
                return;
            }
        }
        let commands: Vec<_> = self.timeline().clips.iter().filter(|clip|
            self.selection.contains(&clip.id)
            && (self.production_transaction || self.scoped_clip(clip))
            && matches!(clip.kind, model::ClipKind::Image | model::ClipKind::Video)
            && !clip.extra.contains_key("canvasOwner")
            && !self.locked(&clip.track_id)
            && self.timeline().track(&clip.track_id).is_some_and(|t| t.visible)
        ).filter_map(|clip| {
            let effects = without_particles(&clip.video_effects);
            (effects.len() != clip.video_effects.len()).then(|| Command::UpdateClip {
                clip_id: clip.id.clone(),
                patch: ClipPatch { video_effects: Some(effects), ..Default::default() },
            })
        }).collect();
        if commands.is_empty() {
            self.notify("No particle overlays to remove on selected original media", false);
            return;
        }
        self.apply(Command::Batch { commands });
    }

    pub fn apply_particle_bulk(
        &mut self,
        preset: i32,
        selected_only: bool,
        images: bool,
        videos: bool,
    ) {
        let Some(id) = IDS.get(preset as usize) else {
            self.notify("Choose a valid particle preset and target type", true);
            return;
        };
        if !images && !videos {
            self.notify("Choose a valid particle preset and target type", true);
            return;
        }
        let id = format!("concat.particles-{id}");
        if selected_only && self.selection.is_empty() {
            self.notify("Select timeline media first", true);
            return;
        }
        self.flush_commit();
        let seed = crate::c_builder::random_seed();
        if !self.production_transaction && selected_only {
            if self.selected_parent_id().is_some() {
                let Some((group, mut clip)) = self.parent_inspector_clip() else {
                    self.notify("Select a visual compound for parent particles.", true);
                    return;
                };
                let mut entry = self.effect_application(&id);
                let draw = group.bytes().fold(seed, |s, b| s.wrapping_mul(0x100000001b3) ^ u64::from(b));
                entry.params.entry("seed".into()).or_insert((draw % 65536) as f64);
                if !concat_project::particle_validation::valid(&entry) {
                    self.notify("Particle parameters violate native worker constraints.", true);
                    return;
                }
                model::upsert_effect(&mut clip.video_effects, entry);
                self.commit_parent_clip(group, clip);
                return;
            }
            if self.timeline().clips.iter().any(|c| self.selection.contains(&c.id) && self.scoped_collapsed(c).is_some()) {
                self.notify("Select one compound parent or open its contents to apply child particles.", true);
                return;
            }
        }
        let mut skipped_compounds = false;
        let mut commands = Vec::new();
        for clip in &self.timeline().clips {
            if !((images && clip.kind == model::ClipKind::Image)
                || (videos && clip.kind == model::ClipKind::Video))
                || clip.extra.contains_key("canvasOwner")
                || (!self.production_transaction && !self.scoped_clip(clip))
                || self.locked(&clip.track_id)
                || self
                    .timeline()
                    .track(&clip.track_id)
                    .is_none_or(|t| !t.visible)
                || (selected_only && !self.selection.contains(&clip.id))
            {
                continue;
            }
            if !self.production_transaction && self.scoped_collapsed(clip).is_some() {
                skipped_compounds = true;
                continue;
            }
            let draw = clip
                .id
                .bytes()
                .fold(seed, |s, b| s.wrapping_mul(0x100000001b3) ^ u64::from(b));
            let mut effects = clip.video_effects.clone();
            // The shared upsert enforces one particle preset per clip and preserves unrelated effects.
            let mut entry = self.effect_application(&id);
            // Preserve deterministic per-clip random seeds unless this preset
            // has an explicitly edited/saved seed override.
            if !entry.params.contains_key("seed") {
                entry.params.insert("seed".into(), (draw % 65536) as f64);
            }
            if !concat_project::particle_validation::valid(&entry) {
                self.notify("Particle parameters violate native worker constraints.", true);
                return;
            }
            model::upsert_effect(&mut effects, entry);
            commands.push(Command::UpdateClip {
                clip_id: clip.id.clone(),
                patch: ClipPatch {
                    video_effects: Some(effects),
                    ..Default::default()
                },
            });
        }
        if commands.is_empty() {
            self.notify(if skipped_compounds { "Select a compound parent or open its contents to apply particles." } else { "No unlocked matching images or videos" }, true);
            return;
        }
        let before = self.revision;
        self.apply(Command::Batch { commands });
        if skipped_compounds && self.revision != before {
            self.notify("Particles applied to visible media; collapsed compounds were skipped.", false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_particle_ids_and_particle_only_clear() {
        assert_eq!(particle_preset_index("concat.particles-snow"), Some(6));
        assert_eq!(particle_preset_index("concat.particles-rain"), Some(7));
        assert_eq!(particle_preset_index("snow"), None);
        assert_eq!(particle_preset_index("concat.particles-unknown"), None);
        let color = model::AppliedFilter::new("concat.color");
        let other = model::AppliedFilter::new("concat.other");
        let chain = vec![color.clone(), model::AppliedFilter::new("concat.particles-snow"), other.clone(), model::AppliedFilter::new("concat.particles-rain")];
        assert_eq!(without_particles(&chain), vec![color, other]);
    }
}
