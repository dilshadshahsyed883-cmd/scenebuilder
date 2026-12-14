// SPDX-License-Identifier: AGPL-3.0-or-later
//! One mode-aware contract for production MCP tools.
//!
//! The registry is built from the same tool catalogue and input schemas that
//! drive tools/list and request validation. It supplies mode policy, target
//! scope, revision/permission requirements, parameter metadata and render
//! verification state to every capability surface.

use std::collections::HashSet;
use std::sync::OnceLock;

use serde_json::{Map, Value, json};

use crate::tools::Action;

const LIVE_HEADLESS: &[&str] = &["live", "headless"];
const PROJECT_READ: &[&str] = &["live", "headless", "window"];
const LIVE_ONLY: &[&str] = &["live"];
const HEADLESS_ONLY: &[&str] = &["headless"];
const LIVE_ONLY_BATCH_ACTIONS: &[&str] = &["bulk_audio"];
const NO_BATCH: &[&str] = &[];

pub const BATCH_PRESET_ACTIONS: &[&str] = &[
    "bulk_animation",
    "bulk_transition",
    "bulk_effects",
    "bulk_canvas",
    "bulk_adjustment",
    "bulk_color",
    "bulk_audio",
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
    "bulk_audio",
];

macro_rules! catalogue_families {
    ($( $variant:ident => $name:literal ),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum CatalogueFamily {
            $( $variant ),+
        }

        impl CatalogueFamily {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub const fn as_str(self) -> &'static str {
                match self {
                    $( Self::$variant => $name ),+
                }
            }

            pub fn parse(value: &str) -> Option<Self> {
                match value {
                    $( $name => Some(Self::$variant) ),+,
                    _ => None,
                }
            }
        }

        pub const CATALOGUE_FAMILIES: &[&str] = &[$($name),+];
    };
}

catalogue_families! {
    Animation => "animation",
    Canvas => "canvas",
    Transition => "transition",
    Effect => "effect",
    Particle => "particle",
    Caption => "caption",
    Adjustment => "adjustment",
    Typography => "typography",
    Font => "font",
    TextPosition => "text-position",
    TextMotion => "text-motion",
    TextHighlight => "text-highlight",
    TextHierarchy => "text-hierarchy",
    TextDecoration => "text-decoration",
    TextBackdrop => "text-backdrop",
    Sfx => "sfx",
    Overlay => "overlay",
    OverlayAsset => "overlay-asset",
    EditingTemplate => "editing-template",
    ProjectStyle => "project-style",
}

const NO_TARGETS: &[&str] = &[];
const PROJECT_COMPOUND: &[&str] = &["compound"];
const IMAGE: &[&str] = &["image"];
const AUDIO_ONLY: &[&str] = &["audio"];
const IMAGE_VIDEO: &[&str] = &["image", "video"];
const VISUAL_COMPOUND: &[&str] = &["image", "video", "compound"];
const VISUAL_TYPES: &[&str] = &["image", "video", "text", "shape"];
const AUDIO_TEXT: &[&str] = &["audio", "text"];
const AUDIO_VISUAL: &[&str] = &["audio", "image", "video"];
const TEXT_VISUAL: &[&str] = &["text", "image", "video"];
const OVERLAY_TYPES: &[&str] = &["image", "video", "text", "shape", "compound"];
const ALL_CLIP_TYPES: &[&str] = &["image", "video", "text", "audio", "shape", "compound"];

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

fn gpu_verification_status(compatibility: &str) -> &'static str {
    if compatibility.starts_with("not_applicable") {
        "not_applicable"
    } else {
        "not_verified"
    }
}

fn batch_limits() -> Value {
    json!({
        "maxOperations": crate::production::MAX_BATCH_OPERATIONS,
        "maxNativeCommandsPerGroup": crate::production::MAX_NATIVE_COMMANDS,
        "maxNativeWorkUnitsPerBatch": crate::production::MAX_BATCH_NATIVE_COMMANDS
    })
}

fn policy(name: &str) -> Option<Policy> {
    Some(match name {
        "hyperframes_doctor" => policy!(
            PROJECT_READ, NO_BATCH, NO_TARGETS,
            "Checks local HyperFrames prerequisites without changing project state.",
            "environment_metadata_only", "not_applicable", "not_applicable"
        ),
        "powershell_execute" | "powershell_status" | "powershell_stop" => policy!(
            LIVE_HEADLESS, NO_BATCH, NO_TARGETS,
            "Runs a caller-confirmed local PowerShell script as the existing Windows user, restricted to a Scene Builder project working directory. Jobs are session-scoped, bounded and explicitly cancellable; no elevation or global environment changes.",
            "process_status_and_bounded_output_only",
            "not_applicable",
            "not_applicable"
        ),
        "hyperframes_add_source" => policy!(
            LIVE_ONLY, NO_BATCH, NO_TARGETS,
            "Attaches or reuses the validated project-local HyperFrames workspace as a native source for the integrated Scene Builder monitor. The GUI host enforces edit permission, project identity, workspace containment and current revision.",
            "native_monitor_preview_from_editable_html_without_intermediate_video",
            "attachment_only_final_export_not_verified",
            "not_applicable_attachment_does_not_verify_gpu"
        ),
        "hyperframes_media_probe" | "hyperframes_media_filmstrip" => policy!(
            LIVE_ONLY, NO_BATCH, NO_TARGETS,
            "Read-only metadata or sampled-frame inspection of a completed HyperFrames render owned by this MCP session; the GUI host revalidates the project-local path and job filename.",
            "render_metadata_or_sampled_filmstrip",
            "not_applicable",
            "not_applicable"
        ),
        "hyperframes_project" | "hyperframes_context" | "hyperframes_media_audit"
        | "hyperframes_prepare_sources" | "hyperframes_catalog" | "hyperframes_add"
        | "hyperframes_compose" | "hyperframes_motion_assert" | "hyperframes_check"
        | "hyperframes_media" | "hyperframes_captions" | "hyperframes_render"
        | "hyperframes_render_status" | "hyperframes_render_cancel"
        | "hyperframes_preview_start" | "hyperframes_preview_status" | "hyperframes_preview_stop" => policy!(
            LIVE_HEADLESS, NO_BATCH, NO_TARGETS,
            "Project-scoped HyperFrames workspace operation; declared schemas govern file replacement, revision checks and render insertion. ChatGPT makes editorial decisions.",
            "hyperframes_quality_checks_and_scene_builder_preview_after_import",
            "flattened_muted_media_then_native_project_export",
            "browser_gpu_required_mp4_hardware_mov_explicit_software_not_verified"
        ),
        "preset_catalogue" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            NO_TARGETS,
            "Read-only catalogue query. A selected family/collection identifies library rows, not timeline clip targets.",
            "catalogue_metadata_only",
            "not_applicable_until_asset_or_preset_is_applied",
            "per_family_and_entry_profile"
        ),
        "gpu_zip_prepare" => policy!(
            HEADLESS_ONLY,
            NO_BATCH,
            NO_TARGETS,
            "Creates a local project package and runs offline GPU worker preflight; this is not a video render.",
            "offline_package_preflight_only",
            "offline_gpu_package_not_render",
            "local_preflight_profile_only_not_render_verification"
        ),
        "gpu_zip_status" | "gpu_zip_cancel" => policy!(
            HEADLESS_ONLY,
            NO_BATCH,
            NO_TARGETS,
            "Reads or cancels the offline GPU package/preflight job; it does not inspect or execute a render.",
            "job_state_only",
            "not_applicable",
            "not_applicable_job_control"
        ),
        "narration_sections" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            AUDIO_TEXT,
            "Scans explicit project narration sources and may create native text captions; supporting media, intro and music are excluded.",
            "preview_frame_after_caption_generation",
            "native_project_export_pipeline_after_caption_generation",
            "native_caption_renderer_path_not_verified"
        ),
        "narration_transcribe" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            AUDIO_TEXT,
            "One exact sourceClipId; applyCaptions controls native text creation and confirmUpload authorizes any missing-source cloud upload.",
            "preview_frame_only_when_captions_are_applied",
            "local_transcript_json_and_native_project_export_when_captions_are_applied",
            "native_caption_renderer_path_not_verified"
        ),
        "narration_status" | "narration_cancel" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            NO_TARGETS,
            "Current narration job state only; no clip target is edited.",
            "not_applicable",
            "not_applicable",
            "not_applicable"
        ),
        "narration_read" | "narration_normalization_preview" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            &["audio"],
            "One exact narration sourceClipId and its validated local transcript; normalization preview is in-memory only.",
            "transcript_data_only_no_video_preview",
            "not_applicable",
            "not_applicable"
        ),
        "narration_import" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            AUDIO_TEXT,
            "One exact narration sourceClipId; optional applyCaptions creates editable text captions. Original JSON is not rewritten.",
            "preview_frame_after_caption_import_when_applied",
            "native_project_export_pipeline_when_captions_are_applied",
            "native_caption_renderer_path_not_verified"
        ),
        "narration_export" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            &["audio"],
            "Exports the validated transcript for the exact narration source to a new local JSON file.",
            "not_applicable",
            "local_narration_json_export_only",
            "not_applicable"
        ),
        "project_summary" => policy!(
            PROJECT_READ,
            NO_BATCH,
            PROJECT_COMPOUND,
            "Project overview and paged compound-group metadata; does not change GUI selection.",
            "structural_inspection_only",
            "not_applicable",
            "not_applicable"
        ),
        "clips_select" => policy!(
            PROJECT_READ,
            NO_BATCH,
            ALL_CLIP_TYPES,
            "Explicit kind, track, time or compound scope. selectedOnly is Live-only; audio, shape, layer and overlay filters are inspection scopes, not picture bulk targets.",
            "structural_inspection_only",
            "not_applicable",
            "not_applicable"
        ),
        "editing_capabilities" => policy!(
            PROJECT_READ,
            NO_BATCH,
            NO_TARGETS,
            "Reports the registered tool contract for the connected backend mode.",
            "contract_metadata_only",
            "not_applicable",
            "not_applicable"
        ),
        "editor_readiness" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            NO_TARGETS,
            "Live reports GUI-thread readiness; Headless reports that GUI readiness is unsupported.",
            "gui_state_snapshot_only",
            "not_applicable",
            "not_applicable"
        ),
        "editing_quality" => policy!(
            PROJECT_READ,
            NO_BATCH,
            ALL_CLIP_TYPES,
            "Project-wide structural timeline findings across picture, audio, text, shape and compound data; no perceptual or GPU analysis.",
            "structural_inspection_only",
            "not_applicable",
            "not_applicable"
        ),
        "text_placement_plan" => policy!(
            PROJECT_READ,
            NO_BATCH,
            TEXT_VISUAL,
            "Requires caller-supplied normalized text bounds and protected frame regions; it does not detect faces or render frames.",
            "requires_caller_supplied_preview_samples",
            "not_applicable",
            "not_applicable"
        ),
        "narration_sync_plan" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            AUDIO_VISUAL,
            "Read-only plan from verified narration audio cues and explicit image/video/SFX scopes.",
            "plan_only_use_preview_frame_after_apply",
            "not_applicable",
            "not_applicable_plan_only"
        ),
        "recipe_plan" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            ALL_CLIP_TYPES,
            "Compiles explicit operations into a revision-bound batch; does not execute the recipe.",
            "plan_only_use_preview_frame_after_apply",
            "not_applicable",
            "per_operation_profile_not_verified"
        ),
        "timeline_validate" => policy!(
            PROJECT_READ,
            NO_BATCH,
            ALL_CLIP_TYPES,
            "Project-wide structural validation of picture, audio, text, shape and compound timeline data.",
            "structural_inspection_only",
            "not_applicable",
            "not_applicable"
        ),
        "batch_edit" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            ALL_CLIP_TYPES,
            "Explicit scoped operations only. Per-operation target types, settings, units and compound rules are reported in batchOperationCapabilities.",
            "preview_frame_or_preview_frames_after_commit",
            "native_project_export_pipeline_operation_dependent",
            "operation_and_preset_specific_not_verified"
        ),
        "smart_template_library" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            NO_TARGETS,
            "Persistent template library; style_apply changes compatible project settings, not selected clip IDs. Mutations require the declared revision and confirmation.",
            "preview_frame_after_style_apply_only",
            "native_project_export_pipeline_after_style_apply",
            "renderer_feature_dependent_not_verified"
        ),
        "caption_preset_library" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            &["text"],
            "Explicit authored caption clip IDs or sourceClipId; generated captions and locked/hidden targets are protected.",
            "preview_frame_after_apply",
            "native_project_export_pipeline",
            "caption_preset_profile_not_verified"
        ),
        "overlay_preset_library" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            NO_TARGETS,
            "Shared overlay preset/tag/collection library operations only; the tool does not edit the timeline or apply an overlay.",
            "not_applicable_library_only",
            "not_applicable_library_only",
            "not_applicable_until_a_saved_overlay_is_applied"
        ),
        "overlay_gradient_edit" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            IMAGE,
            "One exact editable overlay image clip; preserves timing, grouping, transforms and animation.",
            "preview_frame_after_apply",
            "native_project_export_pipeline",
            "not_applicable"
        ),
        "overlay_asset_prepare" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            NO_TARGETS,
            "Prepares a local project/shared-library asset; it does not insert the asset into the timeline.",
            "asset_preview_after_media_import",
            "not_applicable_until_imported_into_a_project",
            "per_asset_export_profile_not_verified"
        ),
        "sfx_library" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            NO_TARGETS,
            "Prepares a local SFX library asset or changes its favourite flag; timeline placement is a separate batch_edit operation.",
            "local_audio_asset_inspection_only",
            "local_audio_asset_only_not_project_render",
            "not_applicable"
        ),
        "bulk_animation" => policy!(
            LIVE_ONLY,
            LIVE_HEADLESS,
            IMAGE_VIDEO,
            "Standalone Live calls accept explicit original image/video clip IDs or a target filter. Compound child scope is supported only inside batch_edit.operations.",
            "preview_frame_after_apply",
            "native_project_export_pipeline_renderer_profile_dependent",
            "animation_preset_profile_not_verified"
        ),
        "bulk_transition" => policy!(
            LIVE_ONLY,
            LIVE_HEADLESS,
            IMAGE_VIDEO,
            "Standalone Live calls accept explicit original incoming image/video clip IDs or a target filter. Compound child scope is supported only inside batch_edit.operations; parent-boundary transitions require native_commands.",
            "preview_frame_after_apply",
            "native_project_export_pipeline_renderer_profile_dependent",
            "transition_preset_profile_not_verified"
        ),
        "bulk_effects" => policy!(
            LIVE_ONLY,
            LIVE_HEADLESS,
            IMAGE_VIDEO,
            "Standalone Live calls accept explicit original image/video clip IDs or a target filter. Compound child scope is supported only inside batch_edit.operations; authored effect keys and unsupported parameters remain protected.",
            "preview_frame_after_apply",
            "native_project_export_pipeline_renderer_profile_dependent",
            "effect_preset_profile_not_verified"
        ),
        "bulk_adjustment" => policy!(
            LIVE_ONLY,
            LIVE_HEADLESS,
            IMAGE_VIDEO,
            "Standalone Live calls accept explicit original image/video clip IDs or a target filter. Compound child scope is supported only inside batch_edit.operations and is refused for mode=canvas.",
            "preview_frame_after_apply",
            "native_project_export_pipeline_renderer_feature_dependent",
            "renderer_feature_profile_not_verified"
        ),
        "bulk_canvas" => policy!(
            LIVE_ONLY,
            LIVE_HEADLESS,
            IMAGE_VIDEO,
            "Standalone Live and batch calls accept image/video targets only; compound child scope is unsupported. Adaptive Canvas and authored-conflict restrictions still apply.",
            "preview_frame_after_apply",
            "native_project_export_pipeline_canvas_profile_dependent",
            "canvas_preset_profile_not_verified"
        ),
        "caption_configure" => policy!(
            LIVE_HEADLESS,
            NO_BATCH,
            &["text"],
            "Explicit caption IDs/configuration; Headless requires the current expectedRevision; no GPU render is started.",
            "preview_frame_after_configuration",
            "gpu_caption_configuration_only_no_export_started",
            "cuda_caption_worker_profile_not_verified"
        ),
        "project_home_list" => policy!(
            LIVE_ONLY,
            NO_BATCH,
            NO_TARGETS,
            "Read-only Home project-card inventory and configured creation location.",
            "not_applicable",
            "not_applicable",
            "not_applicable"
        ),
        "project_home_open" => policy!(
            LIVE_ONLY,
            NO_BATCH,
            NO_TARGETS,
            "Opens one exact Home project card after user approval; refuses while another project is open.",
            "not_applicable",
            "opens_existing_project_no_render",
            "not_applicable"
        ),
        "project_home_create" => policy!(
            LIVE_ONLY,
            NO_BATCH,
            NO_TARGETS,
            "Creates and opens a new project in the configured Home folder; never overwrites.",
            "not_applicable",
            "creates_native_project_no_render",
            "not_applicable"
        ),
        "c_builder_headless_inspect" => policy!(
            HEADLESS_ONLY,
            NO_BATCH,
            NO_TARGETS,
            "Read-only inspection of authorized shared folders, source media, transcripts and project instructions.",
            "inventory_and_plan_inputs_only",
            "not_applicable",
            "not_applicable"
        ),
        "c_builder_headless_generate" => policy!(
            HEADLESS_ONLY,
            NO_BATCH,
            NO_TARGETS,
            "Creates a generated native project from the inspected folder inputs and journals source archival; this is not a video render.",
            "native_project_plan_preview_not_rendered_frame",
            "generated_project_not_video_render",
            "not_applicable"
        ),
        "c_builder_status" => policy!(
            LIVE_ONLY,
            NO_BATCH,
            NO_TARGETS,
            "Reads the active Live C Builder Home job state.",
            "job_state_only",
            "not_applicable",
            "not_applicable"
        ),
        "c_builder_plan" => policy!(
            LIVE_ONLY,
            NO_BATCH,
            NO_TARGETS,
            "Builds a native shot plan from the current C Builder Home inputs without executing it.",
            "native_shot_plan_only",
            "not_applicable",
            "not_applicable"
        ),
        "c_builder_preview" => policy!(
            LIVE_ONLY,
            NO_BATCH,
            NO_TARGETS,
            "Previews or rerolls a native shot plan; this is not a rendered video frame.",
            "native_shot_plan_preview_not_rendered_frame",
            "not_applicable",
            "not_applicable"
        ),
        "c_builder_execute" => policy!(
            LIVE_ONLY,
            NO_BATCH,
            NO_TARGETS,
            "Executes the approved C Builder plan and creates a generated native project.",
            "native_project_created_no_rendered_preview",
            "generated_project_not_video_render",
            "not_applicable"
        ),
        "c_builder_cancel" => policy!(
            LIVE_ONLY,
            NO_BATCH,
            NO_TARGETS,
            "Cancels the active C Builder Home job.",
            "job_state_only",
            "not_applicable",
            "not_applicable"
        ),
        "c_builder_retry_used" => policy!(
            LIVE_ONLY,
            NO_BATCH,
            NO_TARGETS,
            "Retries the approved source-file archival transaction.",
            "file_operation_status_only",
            "not_applicable",
            "not_applicable"
        ),
        "c_builder_open_generated" => policy!(
            LIVE_ONLY,
            NO_BATCH,
            NO_TARGETS,
            "Opens the last generated project after explicit user approval.",
            "not_applicable",
            "opens_generated_project_no_render",
            "not_applicable"
        ),
        "compositing_inspect" => policy!(
            PROJECT_READ,
            NO_BATCH,
            VISUAL_TYPES,
            "One selected visual clip at one timeline instant or bounded range; pixel verification still requires preview_frame.",
            "analysis_only_preview_frame_required_for_pixels",
            "not_applicable",
            "preview_renderer_path_not_certified"
        ),
        "framing_plan" => policy!(
            PROJECT_READ,
            NO_BATCH,
            IMAGE_VIDEO,
            "Pure geometry calculation from source/canvas dimensions and explicit fit/fill parameters.",
            "calculation_only",
            "not_applicable",
            "not_applicable"
        ),
        "mask_geometry" => policy!(
            PROJECT_READ,
            NO_BATCH,
            IMAGE_VIDEO,
            "Pure geometry calculation from decoded source/canvas dimensions and the composed transform.",
            "calculation_only",
            "not_applicable",
            "not_applicable"
        ),
        _ => return None,
    })
}

#[derive(Clone, Copy)]
struct BatchOperationPolicy {
    destructive: bool,
    target_types: &'static [&'static str],
    target_scope: &'static str,
    preview_support: &'static str,
    export_support: &'static str,
    gpu_compatibility: &'static str,
    execution_constraints: &'static [&'static str],
}

macro_rules! operation_policy {
    ($destructive:expr, $targets:expr, $scope:expr, $preview:expr, $export:expr, $gpu:expr, $constraints:expr) => {
        BatchOperationPolicy {
            destructive: $destructive,
            target_types: $targets,
            target_scope: $scope,
            preview_support: $preview,
            export_support: $export,
            gpu_compatibility: $gpu,
            execution_constraints: $constraints,
        }
    };
}

fn operation_policy(action: &str) -> Option<BatchOperationPolicy> {
    Some(match action {
        "native_commands" => operation_policy!(
            true,
            ALL_CLIP_TYPES,
            "Explicit command clip/media/track IDs or shared kind/track/time/selection target filters. Parent operations use groupId; child-scoped commands require compoundGroupId.",
            "timeline_readback_and_preview_frame_after_visual_changes",
            "native_project_export_pipeline",
            "command_and_renderer_path_specific_not_verified",
            &[
                "Only native command schema operations are accepted.",
                "Target filters guard every explicit clip target and use the same kind/track/time/selection rules as text operations.",
                "Parent operations must be one command and cannot use compoundGroupId.",
                "Commands requiring child isolation need compoundGroupId.",
                "Destination tracks must be visible and unlocked.",
                "Persistent audio extraction is not supported in batch_edit."
            ]
        ),
        "visual_pacing" => operation_policy!(
            true,
            AUDIO_VISUAL,
            "One narration sourceClipId and trackId plus explicit image/video span clipIds.",
            "preview_frame_after_timing_changes",
            "native_project_export_pipeline",
            "not_applicable_timing_operation",
            &[
                "Narration source cannot also be a visual span.",
                "Duplicate visual spans are rejected.",
                "Track and duration validation occurs before mutation."
            ]
        ),
        "text_add" => operation_policy!(
            false,
            &["text"],
            "Creates one authored Text clip on an explicit visible unlocked destination track at the requested start/duration.",
            "preview_frame_after_apply",
            "native_project_export_pipeline",
            "native_text_renderer_path_not_verified",
            &[
                "Destination track must be visible and unlocked.",
                "Requested time span must be free.",
                "Generated captions and baked footage text are not authored Text targets."
            ]
        ),
        "text_edit" => operation_policy!(
            true,
            &["text"],
            "Edits authored Text clips by explicit IDs or the shared target filter; compound children require compoundGroupId.",
            "preview_frame_after_apply",
            "native_project_export_pipeline",
            "native_text_renderer_path_not_verified",
            &[
                "Targets must be independent authored Text clips.",
                "Target tracks must be visible and unlocked.",
                "Generated captions are protected.",
                "Manual key and timing protections apply."
            ]
        ),
        "text_remove" => operation_policy!(
            true,
            &["text"],
            "Removes authored Text clips by explicit IDs or the shared target filter; compound children require compoundGroupId.",
            "preview_frame_after_apply",
            "native_project_export_pipeline",
            "native_text_renderer_path_not_verified",
            &[
                "Targets must be independent authored Text clips.",
                "Target tracks must be visible and unlocked.",
                "Generated captions are protected."
            ]
        ),
        "text_group" => operation_policy!(
            true,
            &["text"],
            "Groups or ungroups top-level authored Text clips by explicit IDs or the shared target filter; compound children are refused.",
            "preview_frame_after_apply",
            "native_project_export_pipeline",
            "native_text_renderer_path_not_verified",
            &[
                "All member IDs must be valid authored Text clips.",
                "Locked or hidden members are refused."
            ]
        ),
        "overlay_add" => operation_policy!(
            false,
            OVERLAY_TYPES,
            "Creates an explicit overlay composition at start/duration from a native preset or authored layers; media IDs must already be imported.",
            "preview_frame_after_apply",
            "native_project_export_pipeline",
            "overlay_layer_renderer_path_not_verified",
            &[
                "Use one native presetId or explicit layers.",
                "Prepare and import media before referencing mediaId.",
                "Composition remains editable; no flattening."
            ]
        ),
        "overlay_group" => operation_policy!(
            true,
            OVERLAY_TYPES,
            "Edits an exact native overlay group and its explicit members; members may be authored text, shape, image/video or the native blur layer.",
            "preview_frame_after_apply",
            "native_project_export_pipeline",
            "overlay_layer_renderer_path_not_verified",
            &[
                "Only native overlay members on visible unlocked tracks are accepted.",
                "Group transforms refuse authored spatial keys.",
                "Collapsed groups require parent transforms."
            ]
        ),
        "clip_group" => operation_policy!(
            true,
            ALL_CLIP_TYPES,
            "Groups, ungroups, collapses or expands explicit native clip IDs or a compound group.",
            "timeline_readback_and_preview_frame_for_visual_members",
            "native_project_export_pipeline",
            "not_applicable_structural_operation",
            &[
                "Every clip ID must exist and be unique.",
                "Group membership and compound hierarchy are validated before mutation."
            ]
        ),
        "adjustment_layer_add" => operation_policy!(
            false,
            NO_TARGETS,
            "Creates an adjustment layer on an explicit destination track/time; no existing clip is targeted.",
            "preview_frame_after_apply",
            "native_project_export_pipeline",
            "adjustment_layer_renderer_path_not_verified",
            &[
                "Destination track must be visible and unlocked.",
                "Layer duration and position must be valid for the active timeline."
            ]
        ),
        "sfx_add" => operation_policy!(
            false,
            &["audio"],
            "Creates one audio clip from an imported mediaId on an explicit audio track at the requested start/gain.",
            "timeline_readback_only_audio_playback_preview_not_exposed_by_batch_edit",
            "native_project_export_pipeline",
            "not_applicable_audio_timing_operation",
            &[
                "mediaId must identify an imported audio asset.",
                "trackId must identify a visible unlocked audio track.",
                "start is timeline seconds; volume is linear gain."
            ]
        ),
        "bulk_audio" => operation_policy!(
            true,
            AUDIO_ONLY,
            "Explicit audio clip IDs or the shared audio target filter; optional compoundGroupId scopes child edits in the connected Live editor.",
            "timeline_readback_after_apply_audio_playback_preview_not_exposed_by_batch_edit",
            "native_project_export_pipeline",
            "not_applicable_native_audio_operation",
            &[
                "Live only; Headless does not advertise or execute this operation.",
                "Gain edits preserve existing volume keys and unrelated audio fields.",
                "Volume keys use normalized clip progress; fade lengths use seconds.",
                "Targets must be audio clips on visible unlocked tracks."
            ]
        ),
        "bulk_color" => operation_policy!(
            true,
            VISUAL_COMPOUND,
            "Explicit original image/video clip IDs or target filter; compoundGroupId enables isolated child-scope edits.",
            "preview_frame_after_apply",
            "native_project_export_pipeline_renderer_profile_dependent",
            "native_adjustment_gpu_profile_not_verified",
            &[
                "Only original image/video clips on visible unlocked tracks are eligible.",
                "Authored adjustment parameter keys are protected.",
                "Compound child scope is supported."
            ]
        ),
        "bulk_adjustment" => operation_policy!(
            true,
            VISUAL_COMPOUND,
            "Explicit original image/video clip IDs or target filter; compoundGroupId works except for mode=canvas.",
            "preview_frame_after_apply",
            "native_project_export_pipeline_renderer_profile_dependent",
            "renderer_feature_profile_not_verified",
            &[
                "Only original image/video clips on visible unlocked tracks are eligible.",
                "Missing media or zero source dimensions are refused for fit/fill.",
                "compoundGroupId is refused for mode=canvas.",
                "Fill must not expose blank canvas."
            ]
        ),
        "bulk_canvas" => operation_policy!(
            true,
            IMAGE_VIDEO,
            "Explicit original image/video clip IDs or target filter; compound child scope is unsupported.",
            "preview_frame_after_apply",
            "native_project_export_pipeline_canvas_profile_dependent",
            "canvas_preset_profile_not_verified",
            &[
                "Only original image/video clips on visible unlocked tracks are eligible.",
                "compoundGroupId is not accepted.",
                "Adaptive Canvas requires authorized original source pixels.",
                "Authored Canvas conflicts are protected."
            ]
        ),
        "bulk_animation" => operation_policy!(
            true,
            VISUAL_COMPOUND,
            "Explicit original image/video clip IDs or target filter; compoundGroupId enables isolated child-scope edits.",
            "preview_frame_after_apply",
            "native_project_export_pipeline_renderer_profile_dependent",
            "animation_preset_profile_not_verified",
            &[
                "Only original image/video clips on visible unlocked tracks are eligible.",
                "Manual animation keys are protected.",
                "Compound child scope is supported."
            ]
        ),
        "bulk_transition" => operation_policy!(
            true,
            VISUAL_COMPOUND,
            "Explicit original incoming image/video clip IDs or target filter; compoundGroupId enables isolated child-scope transitions.",
            "preview_frame_after_apply",
            "native_project_export_pipeline_renderer_profile_dependent",
            "transition_preset_profile_not_verified",
            &[
                "Only eligible original incoming picture clips are accepted.",
                "Native cut adjacency and frame-alignment rules apply.",
                "Compound parent-boundary transitions use native_commands parent operations."
            ]
        ),
        "bulk_effects" => operation_policy!(
            true,
            VISUAL_COMPOUND,
            "Explicit original image/video clip IDs or target filter; compoundGroupId enables isolated child-scope effects.",
            "preview_frame_after_apply",
            "native_project_export_pipeline_renderer_profile_dependent",
            "effect_preset_profile_not_verified",
            &[
                "Only original image/video clips on visible unlocked tracks are eligible.",
                "Only catalogue-supported effect/particle IDs and scalar settings are accepted.",
                "Authored effect chains and parameter keys are protected."
            ]
        ),
        _ => return None,
    })
}

fn expand_local_refs(
    node: &Value,
    definitions: Option<&Map<String, Value>>,
    active: &mut HashSet<String>,
) -> Value {
    if let Some(reference) = node.get("$ref").and_then(Value::as_str) {
        if let Some(name) = reference.strip_prefix("#/$defs/") {
            if !active.contains(name) {
                if let Some(definition) = definitions.and_then(|defs| defs.get(name)) {
                    active.insert(name.to_owned());
                    let expanded = expand_local_refs(definition, definitions, active);
                    active.remove(name);
                    return expanded;
                }
            }
        }
        return node.clone();
    }
    match node {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), expand_local_refs(value, definitions, active)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|value| expand_local_refs(value, definitions, active))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn collect_batch_operation_capabilities(schema: &Value) -> Value {
    fn walk(
        node: &Value,
        definitions: Option<&Map<String, Value>>,
        visited: &mut HashSet<String>,
        output: &mut Map<String, Value>,
    ) {
        if let Some(reference) = node.get("$ref").and_then(Value::as_str) {
            if let Some(name) = reference.strip_prefix("#/$defs/") {
                if visited.insert(name.to_owned()) {
                    if let Some(definition) = definitions.and_then(|defs| defs.get(name)) {
                        walk(definition, definitions, visited, output);
                    }
                }
            }
            return;
        }
        if let Some(action) = node
            .pointer("/properties/action/const")
            .and_then(Value::as_str)
        {
            let policy = operation_policy(action).unwrap_or_else(|| {
                panic!("batch action {action} has no operation capability policy")
            });
            let expanded = expand_local_refs(node, definitions, &mut HashSet::new());
            let required: Vec<&str> = expanded["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let parameters: Vec<Value> = expanded["properties"]
                .as_object()
                .into_iter()
                .flat_map(|properties| properties.iter())
                .map(|(name, rule)| {
                    let mut parameter = compact_rule(rule, 0);
                    parameter["name"] = json!(name);
                    parameter["required"] = json!(required.contains(&name.as_str()));
                    parameter
                })
                .collect();
            let mode = &expanded["properties"]["mode"];
            let accepted_modes = mode
                .get("enum")
                .cloned()
                .or_else(|| mode.get("const").map(|value| json!([value])))
                .unwrap_or_else(|| json!([]));
            let gpu_verification = if policy.gpu_compatibility.starts_with("not_applicable") {
                "not_applicable"
            } else {
                "not_verified"
            };
            output.insert(action.to_owned(), json!({
                "action": action,
                "supportedModes": if LIVE_ONLY_BATCH_ACTIONS.contains(&action) { LIVE_ONLY } else { LIVE_HEADLESS },
                "targetTypes": policy.target_types,
                "targetScope": policy.target_scope,
                "readOnly": false,
                "destructive": policy.destructive,
                "revisionRequirements": {
                    "expectedRevision": "inherited_from_batch",
                    "expectedCandidateRevision": "inherited_from_batch",
                    "headlessCommit": "requires_expectedRevision_and_successful_dryRun_candidate",
                    "liveConditional": "stable_ids_minimum_font_guard_compound_scope_or_gpu_preflight_require_revisions"
                },
                "permissionRequirements": {
                    "live": "Live MCP edit grant; target tracks must be visible and unlocked",
                    "headless": "Project/config paths must be within authorized roots; target tracks must be visible and unlocked"
                },
                "acceptedModes": accepted_modes,
                "required": required,
                "parameters": parameters,
                "previewSupport": policy.preview_support,
                "exportSupport": policy.export_support,
                "gpuCompatibility": policy.gpu_compatibility,
                "gpuVerification": gpu_verification,
                "gpuVerified": false,
                "executionConstraints": policy.execution_constraints
            }));
        }
        if let Some(fields) = node.as_object() {
            for (key, value) in fields {
                if key != "$defs" {
                    walk(value, definitions, visited, output);
                }
            }
        } else if let Some(items) = node.as_array() {
            for value in items {
                walk(value, definitions, visited, output);
            }
        }
    }
    let definitions = schema.get("$defs").and_then(Value::as_object);
    let mut visited = HashSet::new();
    let mut output = Map::new();
    walk(schema, definitions, &mut visited, &mut output);
    if let Some(definitions) = definitions {
        for (name, definition) in definitions {
            if visited.insert(name.clone()) {
                walk(definition, Some(definitions), &mut visited, &mut output);
            }
        }
    }
    Value::Object(output)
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

    fn project_access(&self) -> &'static str {
        match self.name {
            "smart_template_library"
            | "caption_preset_library"
            | "narration_transcribe"
            | "narration_import" => "mode_dependent",
            "overlay_preset_library"
            | "overlay_asset_prepare"
            | "sfx_library"
            | "gpu_zip_prepare"
            | "narration_export" => "read_only",
            "gpu_zip_cancel"
            | "narration_cancel"
            | "project_home_list"
            | "c_builder_status"
            | "c_builder_headless_inspect"
            | "c_builder_plan"
            | "c_builder_preview"
            | "c_builder_cancel"
            | "c_builder_retry_used" => "not_required",
            "project_home_open"
            | "project_home_create"
            | "c_builder_headless_generate"
            | "c_builder_execute"
            | "c_builder_open_generated" => "project_lifecycle",
            _ if self.read_only => "read_only",
            _ => "write",
        }
    }

    fn track_restrictions(&self) -> Value {
        match self.name {
            "bulk_animation" | "bulk_transition" | "bulk_effects" | "bulk_adjustment"
            | "bulk_canvas" => json!({
                "visibleTracksRequired": true,
                "unlockedTracksRequired": true,
                "eligibleTargets": "Original image/video clips; generated Canvas companions are excluded."
            }),
            "caption_configure" => json!({
                "visibleTracksRequired": true,
                "unlockedTracksRequired": true,
                "eligibleTargets": "Explicit editable caption text clips."
            }),
            "caption_preset_library" => json!({
                "visibleTracksRequiredForApply": true,
                "unlockedTracksRequiredForApply": true,
                "condition": "Track checks apply only to mode=apply; save/update reads an explicit source clip and does not edit the timeline."
            }),
            "overlay_gradient_edit" => json!({
                "visibleTracksRequired": true,
                "unlockedTracksRequired": true,
                "eligibleTargets": "One exact editable overlay image clip."
            }),
            "overlay_preset_library" => json!({
                "visibleTracksRequiredForSaveOrUpdate": true,
                "unlockedTracksRequiredForSaveOrUpdate": true,
                "condition": "Track checks apply when save/update reads an explicit group; other modes are library-only."
            }),
            "batch_edit" => json!({
                "scope": "per_operation",
                "details": "See batchOperationCapabilities.executionConstraints."
            }),
            _ if self.read_only || self.policy.target_types.is_empty() => {
                json!({ "status": "not_applicable" })
            }
            _ => json!({ "status": "operation_specific" }),
        }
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
        let mut result = json!({
            "expectedRevision": status("expectedRevision"),
            "expectedCandidateRevision": status("expectedCandidateRevision"),
            "confirmationFields": confirmation_fields
        });
        let (revision_scope, revision_source) = match self.name {
            "c_builder_headless_generate" => (
                "shared_folder_inventory",
                "c_builder_headless_inspect.revision",
            ),
            "c_builder_plan"
            | "c_builder_preview"
            | "c_builder_execute"
            | "c_builder_cancel"
            | "c_builder_retry_used"
            | "c_builder_open_generated" => {
                ("c_builder_home_state", "c_builder_status.builderRevision")
            }
            "hyperframes_prepare_sources" | "hyperframes_render" => (
                "project_content", "hyperframes_context.revision",
            ),
            "hyperframes_add_source" => (
                "project_content", "fresh project_get snapshot; GUI host rechecks before attachment",
            ),
            _ if status("expectedRevision") != "not_present" => {
                ("project_content", "project_summary.revision")
            }
            _ => ("not_applicable", "not_applicable"),
        };
        result["expectedRevisionScope"] = json!(revision_scope);
        result["expectedRevisionSource"] = json!(revision_source);
        result["expectedCandidateRevisionScope"] = json!(if self.name == "batch_edit" {
            "staged_project_candidate"
        } else {
            "not_applicable"
        });
        result["expectedCandidateRevisionSource"] = json!(if self.name == "batch_edit" {
            "batchReport.candidateRevision from a successful dry-run"
        } else {
            "not_applicable"
        });
        if self.name == "batch_edit" {
            result["conditions"] = json!({
                "expectedRevision": {
                    "headless": "Required for every dry-run and commit.",
                    "live": "Required when batchId or operationId is supplied, minimumFontSizePx is used, a compound parent/scoped commit is made, or GPU preflight gates a commit."
                },
                "expectedCandidateRevision": {
                    "headless": "Required for every commit after a successful dry-run.",
                    "live": "Required for compound parent/scoped commits and GPU-preflight-gated commits."
                },
                "dryRun": {
                    "headless": "A successful dry-run is required before commit.",
                    "live": "Optional for ordinary batches; required to obtain the candidate revision for compound parent/scoped or GPU-preflight-gated commits."
                }
            });
        } else if self.name == "caption_configure" {
            result["conditions"] = json!({
                "expectedRevision": {
                    "headless": "Required for every caption configuration mutation.",
                    "live": "Optional; if supplied it must match the current project revision."
                }
            });
        }
        result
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

    fn batch_target_contract(
        &self,
    ) -> (
        &'static [&'static str],
        &'static str,
        &'static [&'static str],
    ) {
        if let Some(policy) = operation_policy(self.name) {
            (
                policy.target_types,
                policy.target_scope,
                policy.execution_constraints,
            )
        } else if self.name == "batch_edit" {
            (
                ALL_CLIP_TYPES,
                "Per-operation target scope; see batchOperationCapabilities.",
                NO_BATCH,
            )
        } else {
            (NO_TARGETS, "not_supported", NO_BATCH)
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
        let (batch_target_types, batch_target_scope, batch_execution_constraints) =
            self.batch_target_contract();
        let gpu_verification = gpu_verification_status(self.policy.gpu_compatibility);
        json!({
            "name": self.name,
            "title": self.title,
            "supported": self.supported_directly(mode),
            "directModes": self.policy.direct_modes,
            "batchModes": self.policy.batch_modes,
            "targetTypes": self.policy.target_types,
            "directTargetTypes": self.policy.target_types,
            "targetScope": self.policy.target_scope,
            "executionConstraints": [self.policy.target_scope],
            "batchTargetTypes": batch_target_types,
            "batchTargetScope": batch_target_scope,
            "batchExecutionConstraints": batch_execution_constraints,
            "readOnly": self.read_only,
            "destructive": self.destructive,
            "idempotent": self.idempotent,
            "revisionRequirements": revision,
            "permissionRequirements": {
                "projectAccess": self.project_access(),
                "liveEditGrantRequiredForMutation": !self.read_only && (self.policy.direct_modes.contains(&"live") || self.policy.batch_modes.contains(&"live")),
                "headlessAuthorizedRootsRequiredForMutation": !self.read_only && (self.policy.direct_modes.contains(&"headless") || self.policy.batch_modes.contains(&"headless")),
                "targetTrackVisibility": if !self.read_only && !self.policy.target_types.is_empty() { "required_when_timeline_targets_are_mutated" } else { "not_applicable_or_operation_specific" },
                "targetTrackLock": if !self.read_only && !self.policy.target_types.is_empty() { "unlocked_tracks_required_when_timeline_targets_are_mutated" } else { "not_applicable_or_operation_specific" },
                "explicitConfirmationFields": revision["confirmationFields"]
            },
            "trackRestrictions": self.track_restrictions(),
            "acceptedModes": self.accepted_modes(),
            "batchActions": if self.name == "batch_edit" { supported_batch_actions(mode) } else { NO_BATCH.to_vec() },
            "batchOperationModes": if self.name == "batch_edit" {
                collect_batch_operation_modes_for_mode(&self.schema, mode)
            } else {
                json!({})
            },
            "batchOperationCapabilities": if self.name == "batch_edit" {
                collect_batch_operation_capabilities_for_mode(&self.schema, mode)
            } else {
                json!({})
            },
            "batchLimits": if self.name == "batch_edit" { batch_limits() } else { json!({}) },
            "parameters": parameters["parameters"],
            "previewSupport": self.policy.preview_support,
            "exportSupport": self.policy.export_support,
            "gpuCompatibility": self.policy.gpu_compatibility,
            "gpuVerification": gpu_verification,
            "gpuVerified": false
        })
    }

    fn schema_extension(&self, mode: &str) -> Value {
        let (batch_target_types, batch_target_scope, batch_execution_constraints) =
            self.batch_target_contract();
        json!({
            "registryVersion": 1,
            "directModes": self.policy.direct_modes,
            "batchModes": self.policy.batch_modes,
            "targetTypes": self.policy.target_types,
            "directTargetTypes": self.policy.target_types,
            "targetScope": self.policy.target_scope,
            "executionConstraints": [self.policy.target_scope],
            "batchTargetTypes": batch_target_types,
            "batchTargetScope": batch_target_scope,
            "batchExecutionConstraints": batch_execution_constraints,
            "readOnly": self.read_only,
            "destructive": self.destructive,
            "revisionRequirements": self.revision_requirements(),
            "permissionRequirements": {
                "projectAccess": self.project_access(),
                "liveEditGrantRequiredForMutation": !self.read_only && (self.policy.direct_modes.contains(&"live") || self.policy.batch_modes.contains(&"live")),
                "headlessAuthorizedRootsRequiredForMutation": !self.read_only && (self.policy.direct_modes.contains(&"headless") || self.policy.batch_modes.contains(&"headless")),
                "targetTrackVisibility": if !self.read_only && !self.policy.target_types.is_empty() { "required_when_timeline_targets_are_mutated" } else { "not_applicable_or_operation_specific" },
                "targetTrackLock": if !self.read_only && !self.policy.target_types.is_empty() { "unlocked_tracks_required_when_timeline_targets_are_mutated" } else { "not_applicable_or_operation_specific" }
            },
            "trackRestrictions": self.track_restrictions(),
            "parameters": self.parameter_contract()["parameters"],
            "batchActions": if self.name == "batch_edit" { supported_batch_actions(mode) } else { NO_BATCH.to_vec() },
            "batchOperationCapabilities": if self.name == "batch_edit" {
                collect_batch_operation_capabilities_for_mode(&self.schema, mode)
            } else {
                json!({})
            },
            "batchLimits": if self.name == "batch_edit" { batch_limits() } else { json!({}) },
            "acceptedModes": self.accepted_modes(),
            "previewSupport": self.policy.preview_support,
            "exportSupport": self.policy.export_support,
            "gpuCompatibility": self.policy.gpu_compatibility,
            "gpuVerification": gpu_verification_status(self.policy.gpu_compatibility),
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
    if depth < 4 {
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
                if additional.is_object() {
                    compact_rule(additional, depth + 1)
                } else {
                    additional.clone()
                },
            );
        }
        for key in ["oneOf", "anyOf", "allOf"] {
            if let Some(choices) = rule.get(key).and_then(Value::as_array) {
                result.insert(
                    key.to_owned(),
                    Value::Array(
                        choices
                            .iter()
                            .map(|child| compact_rule(child, depth + 1))
                            .collect(),
                    ),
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
        if let Some(action) = node
            .pointer("/properties/action/const")
            .and_then(Value::as_str)
        {
            let accepted = node
                .pointer("/properties/mode/enum")
                .cloned()
                .or_else(|| {
                    node.pointer("/properties/mode/const")
                        .map(|value| json!([value]))
                })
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

fn collect_batch_operation_modes_for_mode(schema: &Value, mode: &str) -> Value {
    let mut result = collect_batch_operation_modes(schema);
    if let Some(actions) = result.as_object_mut() {
        actions.retain(|action, _| supports_batch_action(action, mode));
    }
    result
}

fn collect_batch_operation_capabilities_for_mode(schema: &Value, mode: &str) -> Value {
    let mut result = collect_batch_operation_capabilities(schema);
    if let Some(actions) = result.as_object_mut() {
        actions.retain(|action, _| supports_batch_action(action, mode));
    }
    result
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
                assert!(
                    names.insert(name),
                    "duplicate production capability for {name}"
                );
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
        let available: Vec<&str> = self
            .entries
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
            "batchActionCount": supported_batch_actions(mode).len(),
            "batchActionRegistryVersion": 1,
            "batchLimits": batch_limits(),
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
            json!(
                self.entries
                    .iter()
                    .map(|entry| entry.report(mode))
                    .collect::<Vec<_>>()
            ),
        );
        Value::Object(result)
    }

    pub fn schema_extension(&self, name: &str, mode: &str) -> Option<Value> {
        self.entry(name).map(|entry| entry.schema_extension(mode))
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
        return Some(format!(
            "Production tool {name} has no registered capability; refusing an unclassified execution path."
        ));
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
        ("preset_catalogue", "window") => {
            "Window mode does not expose the native preset catalogue; use Live or Headless MCP."
        }
        ("editor_readiness", "window") => {
            "Window mode cannot access the GUI-thread readiness snapshot; use explicit Live MCP."
        }
        ("recipe_plan", "window") => "Recipe planning requires Live or Headless MCP.",
        _ => "The connected backend does not expose this execution path.",
    };
    Some(format!(
        "{name} is unavailable in {mode} mode. {detail} Supported direct modes: {supported}."
    ))
}

/// Validate an explicit target filter against the same operation policy used
/// by capability reporting. "both" is a selector for image + video, not a
/// separate clip kind; "any" is allowed only for operations covering every
/// native clip kind.
/// Validate a standalone production target against its direct capability policy.
/// This is intentionally distinct from batch_target_refusal: a batch action may
/// accept compound child scope even when its standalone tool schema does not.
pub fn direct_target_refusal(name: &str, kind: &str) -> Option<String> {
    let entry = registry().entry(name)?;
    let supported_types = entry.policy.target_types;
    let supported = match kind {
        "both" => supported_types.contains(&"image") && supported_types.contains(&"video"),
        "any" => ALL_CLIP_TYPES
            .iter()
            .all(|target| supported_types.contains(target)),
        other => supported_types.contains(&other),
    };
    if supported {
        None
    } else {
        let description = if supported_types.is_empty() {
            "no existing direct clip targets".to_owned()
        } else {
            supported_types.join(", ")
        };
        Some(format!(
            "{name} does not support direct target kind '{kind}'. Supported direct target types: {description}."
        ))
    }
}

/// Validate an explicit batch target against the same operation policy used
/// by batch capability reporting. "both" is a selector for image + video, not
/// a separate clip kind; "any" is allowed only for operations covering every
/// native clip kind.
pub fn batch_target_refusal(action: &str, kind: &str) -> Option<String> {
    let Some(policy) = operation_policy(action) else {
        return None;
    };
    let supported = match kind {
        "both" => policy.target_types.contains(&"image") && policy.target_types.contains(&"video"),
        "any" => ALL_CLIP_TYPES
            .iter()
            .all(|target| policy.target_types.contains(target)),
        other => policy.target_types.contains(&other),
    };
    if supported {
        None
    } else {
        let supported_types = if policy.target_types.is_empty() {
            "no existing clip targets".to_owned()
        } else {
            policy.target_types.join(", ")
        };
        Some(format!(
            "{action} does not support target kind '{kind}'. Supported target types: {supported_types}."
        ))
    }
}

pub fn supports_batch_action(action: &str, mode: &str) -> bool {
    BATCH_ACTIONS.contains(&action)
        && operation_policy(action).is_some()
        && if LIVE_ONLY_BATCH_ACTIONS.contains(&action) {
            LIVE_ONLY.contains(&mode)
        } else {
            LIVE_HEADLESS.contains(&mode)
        }
}

pub fn supported_batch_actions(mode: &str) -> Vec<&'static str> {
    BATCH_ACTIONS
        .iter()
        .copied()
        .filter(|action| supports_batch_action(action, mode))
        .collect()
}

pub fn supports_catalogue_family(mode: &str, family: &str) -> bool {
    LIVE_HEADLESS.contains(&mode) && CatalogueFamily::parse(family).is_some()
}

pub fn catalogue_families_for_mode(mode: &str) -> Vec<&'static str> {
    if LIVE_HEADLESS.contains(&mode) {
        CatalogueFamily::ALL
            .iter()
            .map(|family| family.as_str())
            .collect()
    } else {
        Vec::new()
    }
}

pub fn catalogue_family_report(mode: &str, family: &str) -> Value {
    let (preview, export, gpu) = match family {
        "animation" | "canvas" | "transition" | "effect" | "particle" | "adjustment" => (
            "catalogue_metadata_only",
            "native_project_export_pipeline_after_apply",
            "per_entry_gpu_profile_not_verified",
        ),
        "caption" => (
            "catalogue_metadata_only",
            "native_caption_or_gpu_caption_export_path_after_apply",
            "per_entry_caption_profile_not_verified",
        ),
        "overlay" => (
            "catalogue_metadata_only",
            "native_project_export_pipeline_after_overlay_add",
            "overlay_layer_renderer_path_not_verified",
        ),
        "overlay-asset" => (
            "asset_metadata_only_preview_after_prepare_and_import",
            "asset_only_until_imported_into_a_project",
            "per_asset_export_profile_not_verified",
        ),
        "typography" | "font" | "text-position" | "text-motion" | "text-highlight"
        | "text-hierarchy" | "text-decoration" | "text-backdrop" => (
            "catalogue_metadata_only_preview_after_text_add",
            "native_project_export_pipeline_after_text_add",
            "native_text_renderer_path_not_verified",
        ),
        "sfx" => (
            "local_audio_asset_inspection_only",
            "local_audio_asset_only_not_project_render",
            "not_applicable",
        ),
        "editing-template" | "project-style" => (
            "template_metadata_only_preview_after_apply",
            "native_project_export_pipeline_after_apply",
            "renderer_feature_dependent_not_verified",
        ),
        _ => ("unsupported_family", "not_applicable", "not_applicable"),
    };
    let supported = supports_catalogue_family(mode, family);
    let gpu_verification = gpu_verification_status(gpu);
    json!({
        "family": family,
        "supported": supported,
        "supportedModes": if supported { LIVE_HEADLESS } else { NO_BATCH },
        "previewSupport": preview,
        "exportSupport": export,
        "gpuCompatibility": gpu,
        "gpuVerification": gpu_verification,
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
        "expectedRevision": "Required for every Live and Headless batch dry-run and commit. Live uses stable batch/operation receipts for idempotent retry and refuses stale work after intervening edits.",
        "expectedCandidateRevision": "Headless: every commit after a successful dry-run. Live: compound parent/scoped and GPU-preflight-gated commits.",
        "dryRun": "Headless commits require a successful dry-run; Live parent/scoped and GPU-preflight-gated commits require candidate binding.",
        "limits": batch_limits(),
        "liveOnlyActions": LIVE_ONLY_BATCH_ACTIONS,
        "retrySafety": "In-session batchId and operationId receipts prevent duplicate native edits; stale receipts refuse after intervening project changes. After process restart, expectedRevision rejects stale retries.",
        "liveUndo": "one undo step for a successful batch"
    });
    out["maxBatchOperations"] = json!(crate::production::MAX_BATCH_OPERATIONS);
    out["maxNativeCommandsPerGroup"] = json!(crate::production::MAX_NATIVE_COMMANDS);
    out["maxBatchNativeWorkUnits"] = json!(crate::production::MAX_BATCH_NATIVE_COMMANDS);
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
                assert!(
                    policy(name).is_some(),
                    "missing capability policy for {name}"
                );
                assert!(seen.insert(name), "duplicate production tool {name}");
            }
        }
        assert_eq!(registry().entries.len(), seen.len());
    }

    #[test]
    fn headless_bulk_actions_are_batch_only_when_not_directly_supported() {
        for action in [
            "bulk_animation",
            "bulk_transition",
            "bulk_effects",
            "bulk_adjustment",
            "bulk_canvas",
        ] {
            assert!(
                !registry()
                    .entry(action)
                    .unwrap()
                    .supported_directly("headless")
            );
            assert!(supports_batch_action(action, "headless"));
            assert!(
                mode_refusal(action, "headless")
                    .unwrap()
                    .contains("batch_edit.operations")
            );
        }
    }

    #[test]
    fn live_audio_batch_action_is_not_advertised_to_headless() {
        assert!(supports_batch_action("bulk_audio", "live"));
        assert!(!supports_batch_action("bulk_audio", "headless"));
        assert!(supported_batch_actions("live").contains(&"bulk_audio"));
        assert!(!supported_batch_actions("headless").contains(&"bulk_audio"));
        let live = registry().entry("batch_edit").unwrap().report("live");
        let headless = registry().entry("batch_edit").unwrap().report("headless");
        assert!(
            live["batchOperationCapabilities"]
                .get("bulk_audio")
                .is_some()
        );
        assert!(
            headless["batchOperationCapabilities"]
                .get("bulk_audio")
                .is_none()
        );
    }

    #[test]
    fn batch_schema_action_allowlist_matches_runtime_registry() {
        let schema = crate::production::schema("batch_edit");
        let report = collect_batch_operation_modes(&schema);
        let found: HashSet<&str> = report
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let expected: HashSet<&str> = BATCH_ACTIONS.iter().copied().collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn window_mode_does_not_advertise_unavailable_native_inspection_paths() {
        assert!(
            !registry()
                .entry("preset_catalogue")
                .unwrap()
                .supported_directly("window")
        );
        assert!(
            !registry()
                .entry("editor_readiness")
                .unwrap()
                .supported_directly("window")
        );
        assert!(mode_refusal("preset_catalogue", "window").is_some());
        assert!(mode_refusal("editor_readiness", "window").is_some());
    }

    #[test]
    fn gpu_profile_compatibility_never_claims_a_verified_render() {
        let report = registry().report("live");
        for tool in report["tools"].as_array().into_iter().flatten() {
            assert_eq!(tool["gpuVerified"], false);
            if !tool["gpuCompatibility"]
                .as_str()
                .unwrap_or("")
                .starts_with("not_applicable")
            {
                assert_eq!(tool["gpuVerification"], "not_verified");
            }
        }
    }

    #[test]
    fn batch_schema_modes_and_parameter_units_are_exposed_from_the_schema() {
        let transition = registry().entry("bulk_transition").unwrap().report("live");
        assert!(
            transition["acceptedModes"]
                .as_array()
                .is_some_and(|modes| modes.contains(&json!("apply")))
        );
        let intensity = transition["parameters"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|parameter| parameter["name"] == "intensity")
            .unwrap();
        assert_eq!(intensity["minimum"], 0);
        assert_eq!(intensity["maximum"], 1);
    }

    #[test]
    fn every_batch_action_has_a_target_and_execution_policy() {
        for action in BATCH_ACTIONS {
            let policy = operation_policy(action)
                .unwrap_or_else(|| panic!("missing batch policy for {action}"));
            assert!(policy.target_types.iter().all(|kind| matches!(
                *kind,
                "image" | "video" | "text" | "audio" | "shape" | "compound"
            )));
        }
    }

    #[test]
    fn batch_operation_capabilities_match_the_exposed_schema_and_runtime_allowlist() {
        let schema = crate::production::schema("batch_edit");
        let capabilities = collect_batch_operation_capabilities(&schema);
        let found: HashSet<&str> = capabilities
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let expected: HashSet<&str> = BATCH_ACTIONS.iter().copied().collect();
        assert_eq!(found, expected);
        assert!(
            capabilities["bulk_adjustment"]["executionConstraints"]
                .as_array()
                .unwrap()
                .iter()
                .any(|constraint| constraint
                    .as_str()
                    .is_some_and(|text| text.contains("mode=canvas")))
        );
        assert_eq!(
            capabilities["bulk_canvas"]["targetTypes"],
            json!(["image", "video"])
        );
        assert_eq!(capabilities["sfx_add"]["targetTypes"], json!(["audio"]));
    }

    #[test]
    fn target_type_reporting_uses_only_supported_clip_kinds() {
        let valid: HashSet<&str> = ["image", "video", "text", "audio", "shape", "compound"]
            .into_iter()
            .collect();
        for entry in &registry().entries {
            assert!(
                entry
                    .policy
                    .target_types
                    .iter()
                    .all(|kind| valid.contains(kind)),
                "{} reports a non-clip target type",
                entry.name
            );
        }
    }

    #[test]
    fn batch_edit_is_not_advertised_in_window_mode() {
        assert!(
            !registry()
                .entry("batch_edit")
                .unwrap()
                .supported_directly("window")
        );
        assert!(mode_refusal("batch_edit", "window").is_some());
    }

    #[test]
    fn revision_conditions_distinguish_project_and_builder_revision_sources() {
        let requirements = registry()
            .entry("batch_edit")
            .unwrap()
            .revision_requirements();
        assert!(
            requirements["conditions"]["expectedRevision"]["headless"]
                .as_str()
                .unwrap()
                .contains("every")
        );
        assert!(
            requirements["conditions"]["expectedCandidateRevision"]["headless"]
                .as_str()
                .unwrap()
                .contains("every commit")
        );
        assert_eq!(requirements["expectedRevisionScope"], "project_content");
        assert_eq!(
            requirements["expectedRevisionSource"],
            "project_summary.revision"
        );
        assert_eq!(
            requirements["expectedCandidateRevisionScope"],
            "staged_project_candidate"
        );

        let caption = registry()
            .entry("caption_configure")
            .unwrap()
            .revision_requirements();
        assert!(
            caption["conditions"]["expectedRevision"]["headless"]
                .as_str()
                .unwrap()
                .contains("Required")
        );

        let home = registry()
            .entry("c_builder_execute")
            .unwrap()
            .revision_requirements();
        assert_eq!(home["expectedRevisionScope"], "c_builder_home_state");
        assert_eq!(
            home["expectedRevisionSource"],
            "c_builder_status.builderRevision"
        );

        let shared = registry()
            .entry("c_builder_headless_generate")
            .unwrap()
            .revision_requirements();
        assert_eq!(shared["expectedRevisionScope"], "shared_folder_inventory");
        assert_eq!(
            shared["expectedRevisionSource"],
            "c_builder_headless_inspect.revision"
        );
    }

    #[test]
    fn permissions_distinguish_project_writes_from_local_library_and_lifecycle_actions() {
        assert_eq!(
            registry().entry("bulk_effects").unwrap().report("live")["permissionRequirements"]["projectAccess"],
            "write"
        );
        assert_eq!(
            registry()
                .entry("overlay_preset_library")
                .unwrap()
                .report("live")["permissionRequirements"]["projectAccess"],
            "read_only"
        );
        assert_eq!(
            registry().entry("sfx_library").unwrap().report("headless")["permissionRequirements"]["projectAccess"],
            "read_only"
        );
        assert_eq!(
            registry()
                .entry("c_builder_execute")
                .unwrap()
                .report("live")["permissionRequirements"]["projectAccess"],
            "project_lifecycle"
        );
    }

    #[test]
    fn track_lock_and_visibility_requirements_are_explicit() {
        let bulk = registry().entry("bulk_animation").unwrap().report("live");
        assert_eq!(
            bulk["permissionRequirements"]["targetTrackVisibility"],
            "required_when_timeline_targets_are_mutated"
        );
        assert_eq!(
            bulk["permissionRequirements"]["targetTrackLock"],
            "unlocked_tracks_required_when_timeline_targets_are_mutated"
        );
        assert_eq!(bulk["trackRestrictions"]["visibleTracksRequired"], true);
        assert_eq!(bulk["trackRestrictions"]["unlockedTracksRequired"], true);

        let batch = registry().entry("batch_edit").unwrap().report("headless");
        assert_eq!(batch["trackRestrictions"]["scope"], "per_operation");
    }

    #[test]
    fn catalogue_family_enum_is_the_single_complete_family_registry() {
        let enum_names: Vec<&str> = CatalogueFamily::ALL
            .iter()
            .map(|family| family.as_str())
            .collect();
        assert_eq!(enum_names.as_slice(), CATALOGUE_FAMILIES);
        for family in CatalogueFamily::ALL {
            assert_eq!(CatalogueFamily::parse(family.as_str()), Some(*family));
        }
    }

    #[test]
    fn catalogue_family_contracts_are_complete_for_every_advertised_family_and_mode() {
        for mode in ["live", "headless"] {
            for family in CATALOGUE_FAMILIES {
                let report = catalogue_family_report(mode, family);
                assert_eq!(report["supported"], true, "missing {mode} family {family}");
                assert_eq!(report["supportedModes"], json!(LIVE_HEADLESS));
                for field in [
                    "previewSupport",
                    "exportSupport",
                    "gpuCompatibility",
                    "gpuVerification",
                ] {
                    assert!(
                        report[field]
                            .as_str()
                            .is_some_and(|value| !value.is_empty()),
                        "missing {field} for {mode} family {family}"
                    );
                }
                assert_eq!(report["gpuVerified"], false);
                assert_eq!(
                    report["gpuVerification"],
                    json!(gpu_verification_status(
                        report["gpuCompatibility"].as_str().unwrap()
                    ))
                );
            }
        }
        assert!(catalogue_families_for_mode("window").is_empty());
        assert_eq!(
            catalogue_family_report("window", "animation")["supported"],
            false
        );
    }

    #[test]
    fn standalone_bulk_targets_are_separate_from_batch_compound_targets() {
        for action in [
            "bulk_animation",
            "bulk_transition",
            "bulk_effects",
            "bulk_adjustment",
            "bulk_canvas",
        ] {
            let entry = registry().entry(action).unwrap();
            let schema = crate::production::schema(action);
            let direct_kinds = schema
                .pointer("/properties/target/properties/kind/enum")
                .and_then(Value::as_array)
                .expect("standalone target-kind enum");
            assert_eq!(
                direct_kinds,
                &vec![json!("image"), json!("video"), json!("both")],
                "{action} standalone schema changed"
            );
            assert!(
                schema["properties"].get("compoundGroupId").is_none(),
                "{action} standalone schema must not accept compoundGroupId"
            );
            assert_eq!(
                entry.policy.target_types, IMAGE_VIDEO,
                "{action} direct capability must match its standalone schema"
            );

            let report = entry.report("live");
            assert_eq!(report["targetTypes"], json!(["image", "video"]));
            assert_eq!(report["directTargetTypes"], json!(["image", "video"]));
            let batch = operation_policy(action).unwrap();
            assert_eq!(report["batchTargetTypes"], json!(batch.target_types));
            assert_eq!(report["batchTargetScope"], json!(batch.target_scope));
            assert_eq!(
                report["batchExecutionConstraints"],
                json!(batch.execution_constraints)
            );
            assert_eq!(report["batchModes"], json!(LIVE_HEADLESS));
            assert_eq!(entry.report("headless")["supported"], false);
            assert!(
                mode_refusal(action, "headless")
                    .unwrap()
                    .contains("batch_edit.operations")
            );
        }

        for action in [
            "bulk_animation",
            "bulk_transition",
            "bulk_effects",
            "bulk_adjustment",
        ] {
            assert!(
                operation_policy(action)
                    .unwrap()
                    .target_types
                    .contains(&"compound")
            );
        }
        assert!(
            !operation_policy("bulk_canvas")
                .unwrap()
                .target_types
                .contains(&"compound")
        );
    }

    #[test]
    fn batch_preset_settings_and_modes_are_exposed_from_the_actual_schema() {
        let schema = crate::production::schema("batch_edit");
        let capabilities = collect_batch_operation_capabilities(&schema);
        for action in [
            "bulk_animation",
            "bulk_transition",
            "bulk_effects",
            "bulk_color",
            "bulk_adjustment",
            "bulk_canvas",
        ] {
            let operation = &capabilities[action];
            assert!(
                operation["acceptedModes"].as_array().is_some(),
                "missing accepted modes for {action}"
            );
            let settings = operation["parameters"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|parameter| parameter["name"] == "settings")
                .unwrap_or_else(|| panic!("missing settings metadata for {action}"));
            assert!(
                settings["unit"]
                    .as_str()
                    .is_some_and(|unit| !unit.is_empty()),
                "missing settings units for {action}"
            );
        }
    }

    #[test]
    fn library_only_overlay_presets_do_not_claim_a_gpu_render_verification_path() {
        let report = registry()
            .entry("overlay_preset_library")
            .unwrap()
            .report("live");
        assert_eq!(report["gpuVerification"], "not_applicable");
        assert_eq!(report["previewSupport"], "not_applicable_library_only");
        assert_eq!(report["exportSupport"], "not_applicable_library_only");
    }

    #[test]
    fn batch_operation_contract_exposes_units_from_the_actual_schema() {
        let schema = crate::production::schema("batch_edit");
        let report = collect_batch_operation_capabilities(&schema);
        let transition = report["bulk_transition"]["parameters"].as_array().unwrap();
        let duration = transition.iter().find(|p| p["name"] == "duration").unwrap();
        assert_eq!(duration["unit"], "seconds");
        let adjustment = report["bulk_adjustment"]["parameters"].as_array().unwrap();
        let at = adjustment.iter().find(|p| p["name"] == "at").unwrap();
        assert_eq!(at["unit"], "normalized_clip_progress_0_to_1");
    }

    #[test]
    fn window_mode_read_only_planning_is_reported_separately_from_mutation() {
        assert!(
            registry()
                .entry("text_placement_plan")
                .unwrap()
                .supported_directly("window")
        );
        assert!(
            !registry()
                .entry("batch_edit")
                .unwrap()
                .supported_directly("window")
        );
    }

    #[test]
    fn batch_limits_match_the_runtime_constants() {
        let limits = registry().entry("batch_edit").unwrap().report("live")["batchLimits"].clone();
        assert_eq!(
            limits["maxOperations"],
            crate::production::MAX_BATCH_OPERATIONS
        );
        assert_eq!(
            limits["maxNativeCommandsPerGroup"],
            crate::production::MAX_NATIVE_COMMANDS
        );
        assert_eq!(
            limits["maxNativeWorkUnitsPerBatch"],
            crate::production::MAX_BATCH_NATIVE_COMMANDS
        );
    }

    #[test]
    fn direct_and_batch_target_validation_use_their_own_capability_scopes() {
        for action in [
            "bulk_animation",
            "bulk_transition",
            "bulk_effects",
            "bulk_adjustment",
        ] {
            assert_eq!(direct_target_refusal(action, "image"), None);
            assert_eq!(direct_target_refusal(action, "both"), None);
            assert!(
                direct_target_refusal(action, "compound")
                    .unwrap()
                    .contains("Supported direct target types: image, video")
            );
            assert_eq!(batch_target_refusal(action, "compound"), None);
        }
        assert!(direct_target_refusal("bulk_canvas", "compound").is_some());
        assert!(batch_target_refusal("bulk_canvas", "compound").is_some());
        assert_eq!(direct_target_refusal("clips_select", "any"), None);
    }

    #[test]
    fn batch_target_filters_use_the_same_target_policy_as_reporting() {
        assert_eq!(batch_target_refusal("bulk_canvas", "both"), None);
        assert!(
            batch_target_refusal("bulk_canvas", "text")
                .unwrap()
                .contains("image, video")
        );
        assert_eq!(batch_target_refusal("sfx_add", "audio"), None);
        assert!(batch_target_refusal("sfx_add", "video").is_some());
        assert_eq!(batch_target_refusal("clip_group", "any"), None);
        assert!(batch_target_refusal("adjustment_layer_add", "image").is_some());
    }
    #[test]
    fn hyperframes_native_source_attachment_is_live_only() {
        let entry = registry().entry("hyperframes_add_source").unwrap();
        assert!(entry.supported_directly("live"));
        assert!(!entry.supported_directly("headless"));
        assert!(!entry.supported_directly("window"));
        assert!(mode_refusal("hyperframes_add_source", "headless").is_some());
        assert!(mode_refusal("hyperframes_add_source", "window").is_some());
    }


}
