// SPDX-License-Identifier: AGPL-3.0-or-later
//! One mode-aware contract for production MCP tools.
//!
//! The registry is built from the same tool catalogue and input schemas that
//! drive tools/list and request validation. It supplies mode policy, target
//! scope, revision/permission requirements, parameter metadata and render
//! verification state to every capability surface.

use std::collections::HashSet;
use std::sync::OnceLock;

use serde_json::{json, Map, Value};

use crate::tools::{Action, Tool};

const LIVE_HEADLESS: &[&str] = &["live", "headless"];
const PROJECT_READ: &[&str] = &["live", "headless", "window"];
const LIVE_ONLY: &[&str] = &["live"];
const HEADLESS_ONLY: &[&str] = &["headless"];
const NO_BATCH: &[&str] = &[];

pub const BATCH_PRESET_ACTIONS: &[&str] = &[
    "bulk_animation",
    "bulk_transition",
    "bulk_effects",
    "bulk_canvas",
    "bulk_adjustment",
    "bulk_color",
];

pub const BATCH_ACTIONS: &[&str] = &[
    "native_commands",
    "visual_pacing",
    "text_add",
    "text_edit",
    "text_remove",
    "text_group",
    "overlay_add",
    "overlay_group",
    "clip_group",
    "adjustment_layer_add",
    "sfx_add",
    "bulk_color",
    "bulk_adjustment",
    "bulk_canvas",
    "bulk_animation",
    "bulk_transition",
    "bulk_effects",
];

pub const CATALOGUE_FAMILIES: &[&str] = &[
    "animation",
    "canvas",
    "transition",
    "effect",
    "particle",
    "caption",
    "adjustment",
    "typography",
    "font",
    "text-position",
    "text-motion",
    "text-highlight",
    "text-hierarchy",
    "text-decoration",
    "text-backdrop",
    "sfx",
    "overlay",
    "overlay-asset",
    "editing-template",
    "project-style",
];

const NO_TARGETS: &[&str] = &[];
const PROJECT: &[&str] = NO_TARGETS;
const PROJECT_COMPOUND: &[&str] = &["compound"];
const PRESET: &[&str] = NO_TARGETS;
const EDITOR: &[&str] = NO_TARGETS;
const CONTRACT: &[&str] = NO_TARGETS;
const ASSET: &[&str] = NO_TARGETS;
const IMAGE: &[&str] = &["image"];
const IMAGE_VIDEO: &[&str] = &["image", "video"];
const VISUAL_COMPOUND: &[&str] = &["image", "video", "compound"];
const VISUAL_TYPES: &[&str] = &["image", "video", "text", "shape"];
const AUDIO_TEXT: &[&str] = &["audio", "text"];
const AUDIO_VIDEO: &[&str] = &["audio", "video"];
const AUDIO_VISUAL: &[&str] = &["audio", "image", "video"];
const AUDIO_ASSET: &[&str] = NO_TARGETS;
const TEXT_VISUAL: &[&str] = &["text", "image", "video"];
const OVERLAY_TYPES: &[&str] = &["image", "video", "text", "shape", "compound"];
const ALL_CLIP_TYPES: &[&str] = &["image", "video", "text", "audio", "shape", "compound"];
const PROJECT_MEDIA: &[&str] = NO_TARGETS;

#[derive(Clone, Copy)]
struct Policy {
    direct_modes: &'static [&'static str],
    batch_modes: &'static [&'static str],
    target_types: &'static [&'static str],
    target_scope: &'static str,
    preview_support: &'static str,
    export_support: &'static str,
    gpu_compatibility: &'static str,
}

macro_rules! policy {
    ($modes:expr, $batch:expr, $targets:expr, $scope:expr, $preview:expr, $export:expr, $gpu:expr) => {
        Policy {
            direct_modes: $modes,
            batch_modes: $batch,
            target_types: $targets,
            target_scope: $scope,
            preview_support: $preview,
            export_support: $export,
            gpu_compatibility: $gpu,
        }
    };
}

fn policy(name: &str) -> Option<Policy> {
    Some(match name {
        "preset_catalogue" => policy!(
            LIVE_HEADLESS, NO_BATCH, NO_TARGETS,
            "Read-only catalogue query. A selected family/collection identifies library rows, not timeline clip targets.",
            "catalogue_metadata_only",
            "not_applicable_until_asset_or_preset_is_applied",
            "per_family_and_entry_profile"
        ),
        "gpu_zip_prepare" | "gpu_zip_status" | "gpu_zip_cancel" => policy!(
            HEADLESS_ONLY, NO_BATCH, NO_TARGETS,
            "Project package and offline GPU-preflight state; this is not a render operation.",
            "offline_package_preflight_only",
            "offline_gpu_package_not_render",
            "preflight_only_not_render_verification"
        ),
        "narration_sections" => policy!(
            LIVE_HEADLESS, NO_BATCH, AUDIO_TEXT,
            "Scans explicit project narration sources and may create native text captions; supporting media, intro and music are excluded.",
            "preview_frame_after_caption_generation",
            "native_project_export_pipeline_after_caption_generation",
            "native_caption_renderer_path_not_verified"
        ),
        "narration_transcribe" => policy!(
            LIVE_HEADLESS, NO_BATCH, AUDIO_TEXT,
            "One exact sourceClipId; applyCaptions controls native text creation and confirmUpload authorizes any missing-source cloud upload.",
            "preview_frame_only_when_captions_are_applied",
            "local_transcript_json_and_native_project_export_when_captions_are_applied",
            "native_caption_renderer_path_not_verified"
        ),
        "narration_status" | "narration_cancel" => policy!(
            LIVE_HEADLESS, NO_BATCH, NO_TARGETS,
            "Current narration job state only; no clip target is edited.",
            "not_applicable",
            "not_applicable",
            "not_applicable"
        ),
        "narration_read" | "narration_normalization_preview" => policy!(
            LIVE_HEADLESS, NO_BATCH, &["audio"],
            "One exact narration sourceClipId and its validated local transcript; normalization preview is in-memory only.",
            "transcript_data_only_no_video_preview",
            "not_applicable",
            "not_applicable"
        ),
        "narration_import" => policy!(
            LIVE_HEADLESS, NO_BATCH, AUDIO_TEXT,
            "One exact narration sourceClipId; optional applyCaptions creates editable text captions. Original JSON is not rewritten.",
            "preview_frame_after_caption_import_when_applied",
            "native_project_export_pipeline_when_captions_are_applied",
            "native_caption_renderer_path_not_verified"
        ),
        "narration_export" => policy!(
            LIVE_HEADLESS, NO_BATCH, &["audio"],
            "Exports the validated transcript for the exact narration source to a new local JSON file.",
            "not_applicable",
            "local_narration_json_export_only",
            "not_applicable"
        ),
        "project_summary" => policy!(
            PROJECT_READ, NO_BATCH, PROJECT_COMPOUND,
            "Project overview and paged compound-group metadata; does not change GUI selection.",
            "structural_inspection_only",
            "not_applicable",
            "not_applicable"
        ),
        "clips_select" => policy!(
            PROJECT_READ, NO_BATCH, ALL_CLIP_TYPES,
            "Explicit kind, track, time or compound scope. selectedOnly is Live-only; audio, shape, layer and overlay filters are inspection scopes, not picture bulk targets.",
            "structural_inspection_only",
            "not_applicable",
            "not_applicable"
        ),
        "editing_capabilities" => policy!(
            PROJECT_READ, NO_BATCH, NO_TARGETS,
            "Reports the registered tool contract for the connected backend mode.",
            "contract_metadata_only",
            "not_applicable",
            "not_applicable"
        ),
        "editor_readiness" => policy!(
            LIVE_HEADLESS, NO_BATCH, NO_TARGETS,
            "Live reports GUI-thread readiness; Headless reports that GUI readiness is unsupported.",
            "gui_state_snapshot_only",
            "not_applicable",
            "not_applicable"
        ),
        "editing_quality" => policy!(
            PROJECT_READ, NO_BATCH, ALL_CLIP_TYPES,
            "Project-wide structural timeline findings across picture, audio, text, shape and compound data; no perceptual or GPU analysis.",
            "structural_inspection_only",
            "not_applicable",
            "not_applicable"
        ),
        "text_placement_plan" => policy!(
            PROJECT_READ, NO_BATCH, TEXT_VISUAL,
            "Requires caller-supplied normalized text bounds and protected frame regions; it does not detect faces or render frames.",
            "requires_caller_supplied_preview_samples",
            "not_applicable",
            "not_applicable"
        ),
        "narration_sync_plan" => policy!(
            LIVE_HEADLESS, NO_BATCH, AUDIO_VISUAL,
            "Read-only plan from verified narration audio cues and explicit image/video/SFX scopes.",
            "plan_only_use_preview_frame_after_apply",
            "not_applicable",
            "per_operation_profile_not_verified"
        ),
        "recipe_plan" => policy!(
            LIVE_HEADLESS, NO_BATCH, ALL_CLIP_TYPES,
            "Compiles explicit operations into a revision-bound batch; does not execute the recipe.",
            "plan_only_use_preview_frame_after_apply",
            "not_applicable",
            "per_operation_profile_not_verified"
        ),
        "timeline_validate" => policy!(
            PROJECT_READ, NO_BATCH, ALL_CLIP_TYPES,
            "Project-wide structural validation of picture, audio, text, shape and compound timeline data.",
            "structural_inspection_only",
            "not_applicable",
            "not_applicable"
        ),
        "batch_edit" => policy!(
            LIVE_HEADLESS, NO_BATCH, ALL_CLIP_TYPES,
            "Explicit scoped operations only. Per-operation target types, settings, units and compound rules are reported in batchOperationCapabilities.",
            "preview_frame_or_preview_frames_after_commit",
            "native_project_export_pipeline_operation_dependent",
            "operation_and_preset_specific_not_verified"
        ),
        "smart_template_library" => policy!(
            LIVE_HEADLESS, NO_BATCH, NO_TARGETS,
            "Persistent template library; style_apply changes compatible project settings, not selected clip IDs. Mutations require the declared revision and confirmation.",
            "preview_frame_after_style_apply_only",
            "native_project_export_pipeline_after_style_apply",
            "renderer_feature_dependent_not_verified"
        ),
        "caption_preset_library" => policy!(
            LIVE_HEADLESS, NO_BATCH, &["text"],
            "Explicit authored caption clip IDs or sourceClipId; generated captions and locked/hidden targets are protected.",
            "preview_frame_after_apply",
            "native_project_export_pipeline",
            "caption_preset_profile_not_verified"
        ),
        "overlay_preset_library" => policy!(
            LIVE_HEADLESS, NO_BATCH, NO_TARGETS,
            "Shared overlay preset/tag/collection library operations only; the tool does not edit the timeline or apply an overlay.",
            "not_applicable_library_only",
            "not_applicable_library_only",
            "not_applicable_until_a_saved_overlay_is_applied"
        ),
        "overlay_gradient_edit" => policy!(
            LIVE_HEADLESS, NO_BATCH, IMAGE,
            "One exact editable overlay image clip; preserves timing, grouping, transforms and animation.",
            "preview_frame_after_apply",
            "native_project_export_pipeline",
            "not_applicable"
        ),
        "overlay_asset_prepare" => policy!(
            LIVE_HEADLESS, NO_BATCH, NO_TARGETS,
            "Prepares a local project/shared-library asset; it does not insert the asset into the timeline.",
            "asset_preview_after_media_import",
            "not_applicable_until_imported_into_a_project",
            "per_asset_export_profile_not_verified"
        ),
        "sfx_library" => policy!(
            LIVE_HEADLESS, NO_BATCH, NO_TARGETS,
            "Prepares a local SFX library asset or changes its favourite flag; timeline placement is a separate batch_edit operation.",
            "local_audio_asset_inspection_only",
            "local_audio_asset_only_not_project_render",
            "not_applicable"
        ),
        "bulk_animation" => policy!(
            LIVE_ONLY, LIVE_HEADLESS, VISUAL_COMPOUND,
            "Direct calls are Live-only. Headless supports this action only inside batch_edit.operations; picture targets and compound scopes remain explicit.",
            "preview_frame_after_apply",
            "native_project_export_pipeline_renderer_profile_dependent",
            "animation_preset_profile_not_verified"
        ),
        "bulk_transition" => policy!(
            LIVE_ONLY, LIVE_HEADLESS, VISUAL_COMPOUND,
            "Direct calls are Live-only. Headless supports this action only inside batch_edit.operations; incoming-cut and parent-boundary rules apply.",
            "preview_frame_after_apply",
            "native_project_export_pipeline_renderer_profile_dependent",
            "transition_preset_profile_not_verified"
        ),
        "bulk_effects" => policy!(
            LIVE_ONLY, LIVE_HEADLESS, VISUAL_COMPOUND,
            "Direct calls are Live-only. Headless supports this action only inside batch_edit.operations; authored effect keys and unsupported parameters remain protected.",
            "preview_frame_after_apply",
            "native_project_export_pipeline_renderer_profile_dependent",
            "effect_preset_profile_not_verified"
        ),
        "bulk_adjustment" => policy!(
            LIVE_ONLY, LIVE_HEADLESS, VISUAL_COMPOUND,
            "Direct calls are Live-only. Headless supports this action only inside batch_edit.operations; fit/fill and media-dimension guards apply.",
            "preview_frame_after_apply",
            "native_project_export_pipeline_renderer_feature_dependent",
            "renderer_feature_profile_not_verified"
        ),
        "bulk_canvas" => policy!(
            LIVE_ONLY, LIVE_HEADLESS, IMAGE_VIDEO,
            "Direct calls are Live-only. Headless supports this action only inside batch_edit.operations; adaptive Canvas and authored-conflict restrictions still apply.",
            "preview_frame_after_apply",
            "native_project_export_pipeline_canvas_profile_dependent",
            "canvas_preset_profile_not_verified"
        ),
        "caption_configure" => policy!(
            LIVE_HEADLESS, NO_BATCH, &["text"],
            "Explicit caption IDs/configuration; Headless requires the current expectedRevision; no GPU render is started.",
            "preview_frame_after_configuration",
            "gpu_caption_configuration_only_no_export_started",
            "cuda_caption_worker_profile_not_verified"
        ),
        "project_home_list" => policy!(
            LIVE_ONLY, NO_BATCH, NO_TARGETS,
            "Read-only Home project-card inventory and configured creation location.",
            "not_applicable",
            "not_applicable",
            "not_applicable"
        ),
        "project_home_open" => policy!(
            LIVE_ONLY, NO_BATCH, NO_TARGETS,
            "Opens one exact Home project card after user approval; refuses while another project is open.",
            "not_applicable",
            "opens_existing_project_no_render",
            "not_applicable"
        ),
        "project_home_create" => policy!(
            LIVE_ONLY, NO_BATCH, NO_TARGETS,
            "Creates and opens a new project in the configured Home folder; never overwrites.",
            "not_applicable",
            "creates_native_project_no_render",
            "not_applicable"
        ),
        "c_builder_headless_inspect" => policy!(
            HEADLESS_ONLY, NO_BATCH, NO_TARGETS,
            "Read-only inspection of authorized shared folders, source media, transcripts and project instructions.",
            "inventory_and_plan_inputs_only",
            "not_applicable",
            "not_applicable"
        ),
        "c_builder_headless_generate" => policy!(
            HEADLESS_ONLY, NO_BATCH, NO_TARGETS,
            "Creates a generated native project from the inspected folder inputs and journals source archival; this is not a video render.",
            "native_project_plan_preview_not_rendered_frame",
            "generated_project_not_video_render",
            "not_applicable"
        ),
        "c_builder_status" => policy!(
            LIVE_ONLY, NO_BATCH, NO_TARGETS,
            "Reads the active Live C Builder Home job state.",
            "job_state_only",
            "not_applicable",
            "not_applicable"
        ),
        "c_builder_plan" => policy!(
            LIVE_ONLY, NO_BATCH, NO_TARGETS,
            "Builds a native shot plan from the current C Builder Home inputs without executing it.",
            "native_shot_plan_only",
            "not_applicable",
            "not_applicable"
        ),
        "c_builder_preview" => policy!(
            LIVE_ONLY, NO_BATCH, NO_TARGETS,
            "Previews or rerolls a native shot plan; this is not a rendered video frame.",
            "native_shot_plan_preview_not_rendered_frame",
            "not_applicable",
            "not_applicable"
        ),
        "c_builder_execute" => policy!(
            LIVE_ONLY, NO_BATCH, NO_TARGETS,
            "Executes the approved C Builder plan and creates a generated native project.",
            "native_project_created_no_rendered_preview",
            "generated_project_not_video_render",
            "not_applicable"
        ),
        "c_builder_cancel" => policy!(
            LIVE_ONLY, NO_BATCH, NO_TARGETS,
            "Cancels the active C Builder Home job.",
            "job_state_only",
            "not_applicable",
            "not_applicable"
        ),
        "c_builder_retry_used" => policy!(
            LIVE_ONLY, NO_BATCH, NO_TARGETS,
            "Retries the approved source-file archival transaction.",
            "file_operation_status_only",
            "not_applicable",
            "not_applicable"
        ),
        "c_builder_open_generated" => policy!(
            LIVE_ONLY, NO_BATCH, NO_TARGETS,
            "Opens the last generated project after explicit user approval.",
            "not_applicable",
            "opens_generated_project_no_render",
            "not_applicable"
        ),
        "compositing_inspect" => policy!(
            PROJECT_READ, NO_BATCH, VISUAL_TYPES,
            "One selected visual clip at one timeline instant or bounded range; pixel verification still requires preview_frame.",
            "analysis_only_preview_frame_required_for_pixels",
            "not_applicable",
            "preview_renderer_path_not_certified"
        ),
        "framing_plan" => policy!(
            PROJECT_READ, NO_BATCH, IMAGE_VIDEO,
            "Pure geometry calculation from source/canvas dimensions and explicit fit/fill parameters.",
            "calculation_only",
            "not_applicable",
            "not_applicable"
        ),
        "mask_geometry" => policy!(
            PROJECT_READ, NO_BATCH, IMAGE_VIDEO,
            "Pure geometry calculation from decoded source/canvas dimensions and the composed transform.",
            "calculation_only",
            "not_applicable",
            "not_applicable"
        ),
        _ => return None,
    })
}

#[derive(Clone)]
struct Entry {
    name: &'static str,
    title: &'static str,
    read_only: bool,
    destructive: bool,
    idempotent: bool,
    policy: Policy,
    schema: Value,
}

impl Entry {
    fn supported_directly(&self, mode: &str) -> bool {
        self.policy.direct_modes.contains(&mode)
    }

    fn revision_requirements(&self) -> Value {
        let properties = self.schema.get("properties").and_then(Value::as_object);
        let required: Vec<&str> = self.schema["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let status = |field: &str| -> &'static str {
            if !properties.is_some_and(|items| items.contains_key(field)) {
                "not_present"
            } else if required.contains(&field) {
                "required"
            } else {
                "conditional"
            }
        };
        let confirmation_fields: Vec<&str> = [
            "confirm",
            "confirmUpload",
            "confirmImport",
            "confirmExport",
            "confirmArchiveUsed",
        ]
        .into_iter()
        .filter(|field| properties.is_some_and(|items| items.contains_key(*field)))
        .collect();
        json!({
            "expectedRevision": status("expectedRevision"),
            "expectedCandidateRevision": status("expectedCandidateRevision"),
            "confirmationFields": confirmation_fields
        })
    }

    fn accepted_modes(&self) -> Value {
        let mode = &self.schema["properties"]["mode"];
        if let Some(values) = mode.get("enum") {
            values.clone()
        } else if let Some(value) = mode.get("const") {
            json!([value])
        } else {
            json!([])
        }
    }

    fn parameter_contract(&self) -> Value {
        let required: Vec<&str> = self.schema["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let parameters: Vec<Value> = self.schema["properties"]
            .as_object()
            .into_iter()
            .flat_map(|properties| properties.iter())
            .map(|(name, rule)| {
                let mut item = compact_rule(rule, 0);
                item["name"] = json!(name);
                item["required"] = json!(required.contains(&name.as_str()));
                item
            })
            .collect();
        json!({
            "required": required,
            "acceptedModes": self.accepted_modes(),
            "parameters": parameters
        })
    }

    fn report(&self, mode: &str) -> Value {
        let revision = self.revision_requirements();
        let parameters = self.parameter_contract();
        let gpu_verification = if self.policy.gpu_compatibility == "not_applicable" {
            "not_applicable"
        } else {
            "not_verified"
        };
        json!({
            "name": self.name,
            "title": self.title,
            "supported": self.supported_directly(mode),
            "directModes": self.policy.direct_modes,
            "batchModes": self.policy.batch_modes,
            "targetTypes": self.policy.target_types,
            "targetScope": self.policy.target_scope,
            "readOnly": self.read_only,
            "destructive": self.destructive,
            "idempotent": self.idempotent,
            "revisionRequirements": revision,
            "permissionRequirements": {
                "projectAccess": if self.read_only { "read_only" } else { "write" },
                "liveEditGrantRequiredForMutation": !self.read_only && self.policy.direct_modes.contains(&"live"),
                "explicitConfirmationFields": revision["confirmationFields"]
            },
            "acceptedModes": self.accepted_modes(),
            "batchActions": if self.name == "batch_edit" { BATCH_ACTIONS } else { NO_BATCH },
            "batchOperationModes": if self.name == "batch_edit" {
                collect_batch_operation_modes(&self.schema)
            } else {
                json!({})
            },
            "parameters": parameters["parameters"],
            "previewSupport": self.policy.preview_support,
            "exportSupport": self.policy.export_support,
            "gpuCompatibility": self.policy.gpu_compatibility,
            "gpuVerification": gpu_verification,
            "gpuVerified": false
        })
    }

    fn schema_extension(&self) -> Value {
        json!({
            "registryVersion": 1,
            "directModes": self.policy.direct_modes,
            "batchModes": self.policy.batch_modes,
            "targetTypes": self.policy.target_types,
            "targetScope": self.policy.target_scope,
            "readOnly": self.read_only,
            "destructive": self.destructive,
            "revisionRequirements": self.revision_requirements(),
            "batchActions": if self.name == "batch_edit" { BATCH_ACTIONS } else { NO_BATCH },
            "acceptedModes": self.accepted_modes(),
            "previewSupport": self.policy.preview_support,
            "exportSupport": self.policy.export_support,
            "gpuCompatibility": self.policy.gpu_compatibility,
            "gpuVerification": if self.policy.gpu_compatibility == "not_applicable" { "not_applicable" } else { "not_verified" },
            "gpuVerified": false
        })
    }
}

fn compact_rule(rule: &Value, depth: usize) -> Value {
    let mut result = Map::new();
    for key in [
        "type",
        "enum",
        "const",
        "$ref",
        "minimum",
        "maximum",
        "exclusiveMinimum",
        "exclusiveMaximum",
        "multipleOf",
        "minLength",
        "maxLength",
        "minItems",
        "maxItems",
        "minProperties",
        "maxProperties",
        "default",
        "unit",
        "format",
        "description",
        "pattern",
        "required",
    ] {
        if let Some(value) = rule.get(key) {
            result.insert(key.to_owned(), value.clone());
        }
    }
    if depth < 2 {
        if let Some(properties) = rule.get("properties").and_then(Value::as_object) {
            let nested = properties
                .iter()
                .map(|(name, child)| (name.clone(), compact_rule(child, depth + 1)))
                .collect::<Map<String, Value>>();
            result.insert("properties".to_owned(), Value::Object(nested));
        }
        if let Some(items) = rule.get("items") {
            result.insert("items".to_owned(), compact_rule(items, depth + 1));
        }
        if let Some(additional) = rule.get("additionalProperties") {
            result.insert(
                "additionalProperties".to_owned(),
                if additional.is_object() { compact_rule(additional, depth + 1) } else { additional.clone() },
            );
        }
        for key in ["oneOf", "anyOf", "allOf"] {
            if let Some(choices) = rule.get(key).and_then(Value::as_array) {
                result.insert(
                    key.to_owned(),
                    Value::Array(choices.iter().map(|child| compact_rule(child, depth + 1)).collect()),
                );
            }
        }
    }
    Value::Object(result)
}

fn collect_batch_operation_modes(schema: &Value) -> Value {
    fn walk(
        node: &Value,
        definitions: Option<&Map<String, Value>>,
        modes: &mut Map<String, Value>,
        visited: &mut HashSet<String>,
    ) {
        if let Some(reference) = node.get("$ref").and_then(Value::as_str) {
            if let Some(name) = reference.strip_prefix("#/$defs/") {
                if visited.insert(name.to_owned()) {
                    if let Some(definition) = definitions.and_then(|defs| defs.get(name)) {
                        walk(definition, definitions, modes, visited);
                    }
                }
            }
            return;
        }
        if let Some(action) = node.pointer("/properties/action/const").and_then(Value::as_str) {
            let accepted = node.pointer("/properties/mode/enum")
                .cloned()
                .or_else(|| node.pointer("/properties/mode/const").map(|value| json!([value])))
                .unwrap_or_else(|| json!([]));
            modes.insert(action.to_owned(), accepted);
        }
        if let Some(properties) = node.get("properties").and_then(Value::as_object) {
            for value in properties.values() {
                walk(value, definitions, modes, visited);
            }
        }
        if let Some(items) = node.get("items") {
            walk(items, definitions, modes, visited);
        }
        for key in ["oneOf", "anyOf", "allOf"] {
            if let Some(values) = node.get(key).and_then(Value::as_array) {
                for value in values {
                    walk(value, definitions, modes, visited);
                }
            }
        }
    }
    let definitions = schema.get("$defs").and_then(Value::as_object);
    let mut modes = Map::new();
    let mut visited = HashSet::new();
    walk(schema, definitions, &mut modes, &mut visited);
    if let Some(definitions) = definitions {
        for (name, definition) in definitions {
            if visited.insert(name.clone()) {
                walk(definition, Some(definitions), &mut modes, &mut visited);
            }
        }
    }
    Value::Object(modes)
}

pub struct Registry {
    entries: Vec<Entry>,
}

impl Registry {
    fn build() -> Registry {
        let mut entries = Vec::new();
        let mut names = HashSet::new();
        for tool in crate::tools::catalogue() {
            if let Action::Production(name) = tool.action {
                let capability = policy(name)
                    .unwrap_or_else(|| panic!("production tool {name} has no capability policy"));
                assert!(names.insert(name), "duplicate production capability for {name}");
                entries.push(Entry {
                    name,
                    title: tool.title,
                    read_only: tool.read_only,
                    destructive: tool.destructive,
                    idempotent: tool.idempotent,
                    policy: capability,
                    schema: crate::production::schema(name),
                });
            }
        }
        Registry { entries }
    }

    fn entry(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.name == name)
    }

    pub fn summary(&self, mode: &str) -> Value {
        let available: Vec<&str> = self.entries
            .iter()
            .filter(|entry| entry.supported_directly(mode))
            .map(|entry| entry.name)
            .collect();
        json!({
            "registryVersion": 1,
            "contractVersion": 2,
            "mode": mode,
            "toolCount": self.entries.len(),
            "availableToolCount": available.len(),
            "availableTools": available,
            "batchActions": supported_batch_actions(mode),
            "catalogueFamilies": catalogue_families_for_mode(mode),
            "gpu": {
                "compatibility": "preset_and_renderer_feature_specific",
                "verification": "not_verified",
                "gpuVerified": false,
                "note": "A profile/preflight capability is not evidence of a successful deployed GPU render."
            }
        })
    }

    pub fn report(&self, mode: &str) -> Value {
        let mut result = self.summary(mode).as_object().cloned().unwrap_or_default();
        result.insert(
            "tools".to_owned(),
            json!(self.entries.iter().map(|entry| entry.report(mode)).collect::<Vec<_>>()),
        );
        Value::Object(result)
    }

    pub fn schema_extension(&self, name: &str) -> Option<Value> {
        self.entry(name).map(Entry::schema_extension)
    }
}

pub fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(Registry::build)
}

/// Read-only metadata comes from the canonical tool catalogue, not a second
/// manually maintained name list in the production request builder.
pub fn is_read_only(name: &str) -> bool {
    crate::tools::catalogue().iter().any(|tool| {
        matches!(tool.action, Action::Production(action) if action == name) && tool.read_only
    })
}

pub fn mode_refusal(name: &str, mode: &str) -> Option<String> {
    let Some(entry) = registry().entry(name) else {
        return Some(format!("Production tool {name} has no registered capability; refusing an unclassified execution path."));
    };
    if entry.supported_directly(mode) {
        return None;
    }
    if entry.policy.batch_modes.contains(&mode) {
        return Some(format!(
            "{name} is not available as a standalone tool in {mode} mode. Put the operation inside batch_edit.operations; Headless commits require expectedRevision, a dry run and expectedCandidateRevision."
        ));
    }
    let supported = entry.policy.direct_modes.join(", ");
    let detail = match (name, mode) {
        ("preset_catalogue", "window") =>
            "Window mode does not expose the native preset catalogue; use Live or Headless MCP.",
        ("editor_readiness", "window") =>
            "Window mode cannot access the GUI-thread readiness snapshot; use explicit Live MCP.",
        ("recipe_plan", "window") =>
            "Recipe planning requires Live or Headless MCP.",
        _ => "The connected backend does not expose this execution path.",
    };
    Some(format!(
        "{name} is unavailable in {mode} mode. {detail} Supported direct modes: {supported}."
    ))
}

pub fn supports_batch_action(action: &str, mode: &str) -> bool {
    BATCH_ACTIONS.contains(&action) && LIVE_HEADLESS.contains(&mode)
}

pub fn supported_batch_actions(mode: &str) -> Vec<&'static str> {
    if LIVE_HEADLESS.contains(&mode) {
        BATCH_ACTIONS.to_vec()
    } else {
        Vec::new()
    }
}

pub fn supports_catalogue_family(mode: &str, family: &str) -> bool {
    LIVE_HEADLESS.contains(&mode) && CATALOGUE_FAMILIES.contains(&family)
}

pub fn catalogue_families_for_mode(mode: &str) -> Vec<&'static str> {
    if LIVE_HEADLESS.contains(&mode) {
        CATALOGUE_FAMILIES.to_vec()
    } else {
        Vec::new()
    }
}

pub fn catalogue_family_report(mode: &str, family: &str) -> Value {
    let profile_based = matches!(
        family,
        "animation" | "canvas" | "transition" | "effect" | "particle" | "caption" | "adjustment"
    );
    json!({
        "family": family,
        "supported": supports_catalogue_family(mode, family),
        "supportedModes": LIVE_HEADLESS,
        "previewSupport": "catalogue_metadata_only",
        "exportSupport": "not_applicable",
        "gpuCompatibility": if profile_based { "per_entry_gpu_profile" } else { "not_applicable" },
        "gpuVerification": if profile_based { "not_verified" } else { "not_applicable" },
        "gpuVerified": false
    })
}

pub fn decorate_editing_capabilities(out: &mut Value, mode: &str) {
    let report = registry().report(mode);
    let available = report["availableTools"].clone();
    let batch_actions = json!(supported_batch_actions(mode));
    out["contractVersion"] = json!(2);
    out["backend"] = json!(mode);
    out["mode"] = json!(mode);
    out["headless"] = json!(mode == "headless");
    out["guiSelection"] = json!(mode == "live");
    out["toolCapabilities"] = report["tools"].clone();
    out["availableTools"] = available.clone();
    out["supportedDirectTools"] = available;
    out["supportedBatchActions"] = batch_actions.clone();
    out["supportedBatchOperations"] = batch_actions.clone();
    out["catalogueFamilies"] = json!(catalogue_families_for_mode(mode));
    out["batchExecution"] = json!({
        "tool": "batch_edit",
        "supportedModes": LIVE_HEADLESS,
        "actions": supported_batch_actions(mode),
        "expectedRevision": "required for stable IDs and every Headless batch",
        "headlessCommit": "dryRun followed by expectedCandidateRevision",
        "liveUndo": "one undo step for a successful batch"
    });
    out["gpu"] = report["gpu"].clone();
    out["gpuVerification"] = json!("not_verified");
    out["gpuVerified"] = json!(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_production_tool_has_one_capability_policy() {
        let mut seen = HashSet::new();
        for tool in crate::tools::catalogue() {
            if let Action::Production(name) = tool.action {
                assert!(policy(name).is_some(), "missing capability policy for {name}");
                assert!(seen.insert(name), "duplicate production tool {name}");
            }
        }
        assert_eq!(registry().entries.len(), seen.len());
    }

    #[test]
    fn headless_bulk_actions_are_batch_only_when_not_directly_supported() {
        for action in ["bulk_animation", "bulk_transition", "bulk_effects", "bulk_adjustment", "bulk_canvas"] {
            assert!(!registry().entry(action).unwrap().supported_directly("headless"));
            assert!(supports_batch_action(action, "headless"));
            assert!(mode_refusal(action, "headless").unwrap().contains("batch_edit.operations"));
        }
    }

    #[test]
    fn batch_schema_action_allowlist_matches_runtime_registry() {
        let schema = crate::production::schema("batch_edit");
        let report = collect_batch_operation_modes(&schema);
        let found: HashSet<&str> = report.as_object().unwrap().keys().map(String::as_str).collect();
        let expected: HashSet<&str> = BATCH_ACTIONS.iter().copied().collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn window_mode_does_not_advertise_unavailable_native_inspection_paths() {
        assert!(!registry().entry("preset_catalogue").unwrap().supported_directly("window"));
        assert!(!registry().entry("editor_readiness").unwrap().supported_directly("window"));
        assert!(mode_refusal("preset_catalogue", "window").is_some());
        assert!(mode_refusal("editor_readiness", "window").is_some());
    }

    #[test]
    fn gpu_profile_compatibility_never_claims_a_verified_render() {
        let report = registry().report("live");
        for tool in report["tools"].as_array().into_iter().flatten() {
            assert_eq!(tool["gpuVerified"], false);
            if tool["gpuCompatibility"] != "not_applicable" {
                assert_eq!(tool["gpuVerification"], "not_verified");
            }
        }
    }

    #[test]
    fn batch_schema_modes_and_parameter_units_are_exposed_from_the_schema() {
        let transition = registry().entry("bulk_transition").unwrap().report("live");
        assert!(transition["acceptedModes"].as_array().is_some_and(|modes| modes.contains(&json!("apply"))));
        let intensity = transition["parameters"].as_array().into_iter().flatten()
            .find(|parameter| parameter["name"] == "intensity").unwrap();
        assert_eq!(intensity["minimum"], 0);
        assert_eq!(intensity["maximum"], 1);
    }
}
