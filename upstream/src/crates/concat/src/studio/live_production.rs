// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use concat_api::{ApiError, ErrorCode, Reply};
use serde_json::{Value, json};

use sha2::{Digest, Sha256};

const MAX_LIVE_BATCH_RECEIPTS: usize = 4096;

enum ReceiptLookup<'a> {
    Missing,
    Replay(&'a Value),
    PayloadConflict,
    Stale(&'a Value),
}

fn receipt_key(project_path: &str, id: &str) -> String {
    format!("{project_path}\0{id}")
}

fn resolved_batch_id(
    spec: &Value,
    project_path: &str,
    expected_revision: &str,
) -> Result<String, ApiError> {
    if let Some(value) = spec.get("batchId") {
        return value
            .as_str()
            .filter(|id| !id.trim().is_empty() && id.len() <= 128)
            .map(str::to_owned)
            .ok_or_else(|| {
                ApiError::invalid("batchId must be a nonempty string of at most 128 bytes")
            });
    }
    let fingerprint = payload_fingerprint(
        spec,
        &[
            "batchId",
            "expectedRevision",
            "dryRun",
            "expectedCandidateRevision",
            "includeCandidate",
        ],
    )?;
    let identity = serde_json::json!({
        "projectPath": project_path,
        "expectedRevision": expected_revision,
        "payloadFingerprint": fingerprint
    });
    Ok(format!(
        "auto-batch-{}",
        payload_fingerprint(&identity, &[])?
    ))
}

fn resolved_operation_id(
    operation: &Value,
    project_path: &str,
    expected_revision: &str,
    index: usize,
) -> Result<String, ApiError> {
    if let Some(value) = operation.get("operationId") {
        return value
            .as_str()
            .filter(|id| !id.trim().is_empty() && id.len() <= 128)
            .map(str::to_owned)
            .ok_or_else(|| {
                ApiError::invalid("operationId must be a nonempty string of at most 128 bytes")
            });
    }
    let fingerprint = payload_fingerprint(operation, &["operationId"])?;
    let identity = serde_json::json!({
        "projectPath": project_path,
        "expectedRevision": expected_revision,
        "index": index,
        "operationFingerprint": fingerprint
    });
    Ok(format!("auto-op-{}", payload_fingerprint(&identity, &[])?))
}

fn requires_live_revision(action: &str) -> bool {
    matches!(
        action,
        "bulk_animation" | "bulk_transition" | "bulk_effects" | "bulk_canvas" | "bulk_adjustment"
    )
}

fn required_expected_revision(spec: &Value) -> Result<&str, ApiError> {
    spec.get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|revision| !revision.trim().is_empty() && revision.len() <= 128)
        .ok_or_else(|| {
            ApiError::invalid(
                "Every batch_edit call requires the current nonempty expectedRevision",
            )
        })
}

/// JSON object keys are serialized in a stable order by serde_json's map.
/// Excluding the revision allows a committed request to be retried with its
/// original stable ID after the project has advanced to the receipt revision.
fn canonical_json(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let mut sorted = std::collections::BTreeMap::new();
            for (key, value) in fields {
                sorted.insert(key.clone(), canonical_json(value));
            }
            let mut canonical = serde_json::Map::new();
            for (key, value) in sorted {
                canonical.insert(key, value);
            }
            Value::Object(canonical)
        }
        Value::Array(values) => Value::Array(values.iter().map(canonical_json).collect()),
        _ => value.clone(),
    }
}

fn payload_fingerprint(value: &Value, excluded_fields: &[&str]) -> Result<String, ApiError> {
    let mut payload = value.clone();
    if let Some(fields) = payload.as_object_mut() {
        for field in excluded_fields {
            fields.remove(*field);
        }
    }
    let canonical = canonical_json(&payload);
    let bytes =
        serde_json::to_vec(&canonical).map_err(|error| ApiError::failed(error.to_string()))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn lookup_receipt<'a>(
    entry: Option<&'a (String, String, Value)>,
    project_path: &str,
    fingerprint: &str,
    current_revision: &str,
) -> ReceiptLookup<'a> {
    let Some((saved_path, saved_fingerprint, receipt)) = entry else {
        return ReceiptLookup::Missing;
    };
    if saved_path != project_path || saved_fingerprint != fingerprint {
        return ReceiptLookup::PayloadConflict;
    }
    if receipt["candidateRevision"].as_str() != Some(current_revision) {
        return ReceiptLookup::Stale(receipt);
    }
    ReceiptLookup::Replay(receipt)
}

fn receipt_conflict(kind: &str, id: &str) -> ApiError {
    refused(&format!(
        "{kind} {id} was already used with a different payload; use a new stable ID"
    ))
    .with_data(serde_json::json!({"batchReport":{
        "status":"id_conflict","receiptType":kind,"receiptId":id,
        "committed":false,"safeToRetry":false
    }}))
}

fn stale_receipt_refusal(
    kind: &str,
    id: &str,
    receipt: &Value,
    current_revision: &str,
) -> ApiError {
    let saved_revision = receipt["candidateRevision"].as_str().unwrap_or("unknown");
    refused(&format!(
        "{kind} {id} is stale: the project changed after it was committed; inspect and plan again"
    ))
    .with_data(serde_json::json!({"batchReport":{
        "status":"stale_receipt","receiptType":kind,"receiptId":id,
        "candidateRevision":saved_revision,"currentRevision":current_revision,
        "committed":false,"safeToRetry":false
    }}))
}

fn replayed_operation_report(operation_id: &str, operation: &Value, receipt: &Value) -> Value {
    serde_json::json!({
        "operationId":operation_id,
        "action":operation["action"],
        "status":"already_applied",
        "report":receipt["report"],
        "skipped":true,
        "replayed":true,
        "originalChanged":receipt["changed"]
    })
}

fn operation_counts(reports: &[Value]) -> Value {
    let changed = reports
        .iter()
        .filter(|report| matches!(report["status"].as_str(), Some("applied" | "validated")))
        .count();
    let skipped = reports
        .iter()
        .filter(|report| {
            matches!(
                report["status"].as_str(),
                Some("skipped" | "already_applied")
            )
        })
        .count();
    let refused_count = reports
        .iter()
        .filter(|report| report["status"] == "refused")
        .count();
    serde_json::json!({
        "requested":reports.len(),
        "changed":changed,
        "skipped":skipped,
        "refused":refused_count
    })
}

fn rollback_batch_error(
    batch_id: Option<&str>,
    error: &ApiError,
    failed_operation: Option<usize>,
    operation_ids: &[String],
    operations: &[Value],
    replayed: &[Option<Value>],
    progress: &[Option<Value>],
    original_revision: &str,
) -> ApiError {
    let mut rows = Vec::with_capacity(operations.len());
    let mut safe_to_retry = Vec::new();

    for index in 0..operations.len() {
        if let Some(receipt) = replayed[index].as_ref() {
            let mut row =
                replayed_operation_report(&operation_ids[index], &operations[index], receipt);
            row["safeToRetry"] = serde_json::json!(false);
            rows.push(row);
        } else if failed_operation == Some(index) {
            rows.push(serde_json::json!({
                "operationId":operation_ids[index],
                "action":operations[index]["action"],
                "status":"refused",
                "reason":error.message,
                "safeToRetry":false
            }));
        } else if let Some(mut row) = progress[index].clone() {
            // A successful no-op is not rolled back and must not be offered
            // as resumable work. Only edits that were actually staged can be
            // retried after the enclosing transaction restores its checkpoint.
            let retryable = failed_operation.is_some()
                && matches!(row["status"].as_str(), Some("applied" | "validated"));
            if row["status"] == "skipped" {
                row["rolledBack"] = serde_json::json!(false);
                row["safeToRetry"] = serde_json::json!(false);
            } else {
                row["status"] = serde_json::json!("rolled_back");
                row["rolledBack"] = serde_json::json!(true);
                row["safeToRetry"] = serde_json::json!(retryable);
                if retryable {
                    safe_to_retry.push(operation_ids[index].clone());
                }
            }
            rows.push(row);
        } else {
            rows.push(serde_json::json!({
                "operationId":operation_ids[index],
                "action":operations[index]["action"],
                "status":"not_attempted",
                "safeToRetry":failed_operation.is_some()
            }));
            if failed_operation.is_some() {
                safe_to_retry.push(operation_ids[index].clone());
            }
        }
    }

    let skipped = rows
        .iter()
        .filter(|row| matches!(row["status"].as_str(), Some("skipped" | "already_applied")))
        .count();
    let can_retry = !safe_to_retry.is_empty();
    let report = serde_json::json!({
        "batchId":batch_id,
        "status":"rolled_back",
        "operationCount":rows.len(),
        "operations":rows,
        "requested":rows.len(),
        "changed":0,
        "skipped":skipped,
        "refused":1,
        "failedOperationId":failed_operation.map(|index| operation_ids[index].clone()),
        "failure":error.message,
        "originalRevision":original_revision,
        "safeToRetryOperationIds":safe_to_retry,
        "committed":false,
        "singleUndo":false,
        "autosaveScheduled":false,
        "safeToRetry":can_retry
    });
    refused(&format!(
        "Batch {} rolled back: {}",
        batch_id.unwrap_or("unspecified"),
        error.message
    ))
    .with_data(serde_json::json!({"batchReport":report}))
}

#[path = "gpu_preflight.rs"]
mod gpu_preflight;
#[path = "live_text_color.rs"]
mod live_text_color;

fn invalid(message: &str) -> ApiError {
    ApiError::invalid(message)
}

/// Explicit candidate-bound operations must be reproducible on the same
/// project. Existing unbound GUI and MCP random modes retain their behavior.
fn candidate_replay_mode(spec: &Value) -> bool {
    !matches!(
        spec["mode"].as_str(),
        Some("random" | "favorites" | "canvas_random" | "canvas_favorites")
    )
}

fn native_replay_random(spec: &Value) -> bool {
    matches!(
        (spec["action"].as_str(), spec["mode"].as_str()),
        (
            Some("bulk_animation"),
            Some(
                "random"
                    | "favorites"
                    | "canvas_random"
                    | "canvas_favorites"
                    | "smart_random"
                    | "smart_favorites"
                    | "unified_random"
                    | "unified_favorites"
            )
        ) | (Some("bulk_transition"), Some("random" | "favorites"))
            | (Some("bulk_effects"), Some("random"))
    )
}

fn candidate_effect_seed(before: &Value, spec: &Value) -> u64 {
    let revision = concat_mcp::production::revision(before);
    let key = spec.to_string();
    revision
        .bytes()
        .chain(std::iter::once(0))
        .chain(key.bytes())
        .fold(0xcbf29ce484222325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        })
}
fn refused(message: &str) -> ApiError {
    ApiError::new(ErrorCode::Refused, message)
}

// Do not silently ignore a supplied preset or duration in an incompatible mode.
fn validate_mode_fields(action: &str, mode: &str, spec: &Value) -> Result<(), ApiError> {
    let incompatible = match action {
        "bulk_animation" => {
            (!matches!(mode, "apply" | "smart_apply" | "unified")
                && spec.get("presetIndex").is_some())
                || (!matches!(
                    mode,
                    "apply"
                        | "random"
                        | "favorites"
                        | "canvas_random"
                        | "in_out"
                        | "smart_apply"
                        | "smart_random"
                        | "smart_favorites"
                        | "unified"
                        | "unified_random"
                        | "unified_favorites"
                        | "unified_remove"
                ) && spec.get("settings").is_some())
                || (!matches!(mode, "apply" | "smart_apply")
                    && spec.get("durationSeconds").is_some())
        }
        "bulk_transition" => {
            (mode != "apply" && spec.get("presetId").is_some())
                || (mode == "remove" && spec.get("duration").is_some())
                || (mode != "apply"
                    && (spec.get("settings").is_some() || spec.get("intensity").is_some()))
        }
        "bulk_effects" => {
            (!matches!(mode, "particle" | "apply" | "remove_preset")
                && spec.get("presetId").is_some())
                || (!matches!(mode, "particle" | "apply") && spec.get("settings").is_some())
        }
        "bulk_canvas" => {
            mode != "apply"
                && (spec.get("presetNumber").is_some() || spec.get("settings").is_some())
        }
        "bulk_adjustment" => !matches!(mode, "set" | "canvas") && spec.get("settings").is_some(),
        "bulk_audio" => match mode {
            "gain" => spec.get("keys").is_some() || spec.get("durationSeconds").is_some(),
            "keyframes" => spec.get("volume").is_some() || spec.get("durationSeconds").is_some(),
            "fade_in" | "fade_out" => spec.get("volume").is_some() || spec.get("keys").is_some(),
            _ => true,
        },
        _ => false,
    };
    if incompatible {
        return Err(invalid(
            "Supplied fields are incompatible with the requested mode",
        ));
    }
    Ok(())
}

// Use manifest bounds and discrete values, rather than accepting arbitrary renderer parameters.
use concat_api::native_production::{animation_override, effect_chain_edit, effect_overrides};
// Partial per-edit Canvas overrides reuse the native config and its validation.
use concat_api::native_production::canvas_override;

// Compare the actual native edit on the GUI thread, not two remote reads.
use concat_api::native_production::{production_report, resolve_native_targets};
fn compact_reply(view: &Value) -> Result<Reply, ApiError> {
    Ok(Reply::Document(
        serde_json::json!({"productionCompact":concat_mcp::production::compact_edit(view)?}),
    ))
}

fn reported_view(
    before: &Value,
    mut result: Value,
    ids: &[String],
    transaction: bool,
) -> Result<Reply, ApiError> {
    let report = production_report(before, &result["project"], ids);
    if transaction {
        return Ok(Reply::Document(
            serde_json::json!({"productionReport":report}),
        ));
    }
    result["productionReport"] = report;
    compact_reply(&result)
}

// Resolve the mutation scope directly against native clips. No second
// full-project serialization or per-target linear search is needed.
fn readable_preset_name(id: &str) -> String {
    id.rsplit('.')
        .next()
        .unwrap_or(id)
        .split('-')
        .map(|word| {
            let mut chars = word.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().to_string() + chars.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn catalogue_page(entries: Vec<Value>, args: &Value) -> Result<Value, ApiError> {
    concat_mcp::catalogue::page(entries, args).map_err(|error| invalid(&error))
}

impl Studio {
    pub(crate) fn smart_recipe(&self, name: &str) -> Result<Value, String> {
        concat_mcp::production::smart_templates::get(&self.host.dirs.config, name)
            .map_err(|e| e.message)
    }
    pub(crate) fn smart_template_names(&self, category: i32) -> Vec<slint::SharedString> {
        concat_mcp::production::smart_templates::catalogue(&self.host.dirs.config, false)
            .unwrap_or_default()
            .iter()
            .filter(|r| {
                category == 0
                    || category == 1 && r["custom"] == true
                    || category == 2 && r["favorite"] == true
            })
            .filter_map(|r| r["name"].as_str().map(slint::SharedString::from))
            .collect()
    }
    pub(crate) fn is_custom_smart_template(&self, name: &str) -> bool {
        concat_mcp::production::smart_templates::catalogue(&self.host.dirs.config, false)
            .unwrap_or_default()
            .iter()
            .any(|r| r["name"].as_str() == Some(name) && r["custom"] == true)
    }

    pub(crate) fn section_template(
        &self,
        name: &str,
    ) -> Option<concat_project::section_template::SectionTemplate> {
        let recipe = self.smart_recipe(name).ok()?;
        if recipe["sectionTemplate"] != true {
            return None;
        }
        serde_json::from_value(recipe).ok()
    }

    pub(crate) fn smart_template_defaults(&self, name: &str) -> Result<(i32, bool, bool), String> {
        let recipe = self.smart_recipe(name)?;
        if recipe["sectionTemplate"] == true {
            return Ok((100, true, true));
        }
        let ops = recipe["operations"].as_array().ok_or("Invalid recipe")?;
        Ok((
            recipe["samplePercent"].as_i64().unwrap_or(100) as i32,
            ops.iter().any(|op| op["action"] == "bulk_animation"),
            ops.iter().any(|op| {
                matches!(
                    op["action"].as_str(),
                    Some(
                        "bulk_effects"
                            | "bulk_color"
                            | "bulk_transition"
                            | "bulk_canvas"
                            | "bulk_adjustment"
                    )
                )
            }),
        ))
    }

    fn configured_smart_recipe(
        &self,
        name: &str,
        percent: i32,
        motion: bool,
        effects: bool,
    ) -> Result<Value, String> {
        if !(1..=100).contains(&percent) {
            return Err("Invalid sampling percentage".into());
        }
        let mut recipe = self.smart_recipe(name)?;
        recipe["samplePercent"] = serde_json::json!(percent);
        let ops = recipe["operations"]
            .as_array_mut()
            .ok_or("Invalid template operations")?;
        ops.retain(|op| match op["action"].as_str() {
            Some("bulk_animation") => motion,
            Some(
                "bulk_effects" | "bulk_color" | "bulk_transition" | "bulk_canvas"
                | "bulk_adjustment",
            ) => effects,
            _ => true,
        });
        if ops.is_empty() {
            return Err("Enable at least one available operation".into());
        }
        Ok(recipe)
    }

    pub(crate) fn smart_template_edit(
        &mut self,
        mode: &str,
        id: &str,
        name: &str,
        percent: i32,
        motion: bool,
        effects: bool,
    ) {
        let result = (|| -> Result<(), String> {
            let mut spec = serde_json::json!({"mode":mode,"id":id,"name":name,"confirm":true});
            if matches!(mode, "save" | "update") {
                if let Some(template) = self.section_template(id) {
                    // Save = copy the section template; Update = recapture
                    // section values from the current project.
                    spec["recipe"] = if mode == "update" {
                        let captured = concat_project::section_template::capture(
                            self.project(),
                            id,
                        )?;
                        serde_json::to_value(captured).map_err(|e| e.to_string())?
                    } else {
                        serde_json::to_value(template).map_err(|e| e.to_string())?
                    };
                } else {
                    spec["recipe"] = self.configured_smart_recipe(id, percent, motion, effects)?;
                }
            }
            concat_mcp::production::smart_templates::edit(&self.host.dirs.config, &spec)
                .map_err(|e| e.message)?;
            Ok(())
        })();
        match result {
            Ok(()) => self.notify("Editing template library updated", false),
            Err(e) => self.notify(&e, true),
        }
    }

    fn apply_smart_recipe(&mut self, recipe: Value) -> Result<String, String> {
        self.flush_commit();
        let path = self
            .session
            .as_ref()
            .ok_or("Project closed")?
            .path()
            .to_owned();
        let args = serde_json::json!({"path":path,"recipe":recipe});
        let Reply::Document(plan) = self
            .live_inspect("recipe_plan", &args)
            .map_err(|e| e.message)?
        else {
            return Err("Recipe planner returned no document".into());
        };
        let mut batch = plan["batch"].clone();
        let fields = batch
            .as_object_mut()
            .ok_or("Recipe planner returned no batch")?;
        fields.remove("path");
        fields.insert("action".to_owned(), serde_json::json!("batch_edit"));
        let Reply::Document(dry) = self.live_production(batch.clone()).map_err(|e| e.message)?
        else {
            return Err("Template dry-run returned no report".into());
        };
        let candidate = dry["productionCompact"]["batchReport"]["candidateRevision"]
            .as_str()
            .ok_or("Template dry-run returned no candidate revision")?;
        batch["dryRun"] = serde_json::json!(false);
        batch["expectedCandidateRevision"] = serde_json::json!(candidate);
        let Reply::Document(applied) = self.live_production(batch).map_err(|e| e.message)? else {
            return Err("Template apply returned no report".into());
        };
        let skipped = plan["operations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r.get("skipped").is_some())
            .count();
        let report = &applied["productionCompact"]["batchReport"];
        let changed: u64 = report["operations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r["report"]["changed"].as_u64())
            .sum();
        let requested: u64 = report["operations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r["report"]["requested"].as_u64())
            .sum();
        Ok(format!(
            "Applied template: {changed}/{requested} operation targets changed; {skipped} empty scopes skipped"
        ))
    }

    pub(crate) fn apply_smart_template(
        &mut self,
        name: &str,
        percent: i32,
        motion: bool,
        effects: bool,
    ) {
        if self.section_template(name).is_some() {
            self.apply_section_template(name, [true; 6]);
            return;
        }
        let result = self
            .configured_smart_recipe(name, percent, motion, effects)
            .and_then(|recipe| self.apply_smart_recipe(recipe));
        match result {
            Ok(message) => self.notify(&message, false),
            Err(error) => self.notify(&error, true),
        }
    }

    /// One-click section template apply: sections compile to native
    /// commands and land as a single Batch (one Undo). The inspector
    /// report lists every enabled section as applied/skipped with its
    /// reason; music ducking is outside the batch, so it is reported
    /// as a separate step rather than claimed.
    pub(crate) fn apply_section_template(&mut self, name: &str, enabled: [bool; 6]) {
        self.flush_commit();
        let result = (|| -> Result<String, String> {
            if self.session.is_none() {
                return Err("No project is open".into());
            }
            if self.compound_edit_scope.is_some() {
                return Err("Exit compound editing before applying a template".into());
            }
            let template = self
                .section_template(name)
                .ok_or("Unknown section template")?;
            let locked: Vec<String> = self
                .timeline()
                .tracks
                .iter()
                .filter(|t| self.locked(&t.id))
                .map(|t| t.id.clone())
                .collect();
            let plan = concat_project::section_template::plan(
                &template,
                self.project(),
                &locked,
                enabled,
            )?;
            let enabled_count = enabled.iter().filter(|on| **on).count().max(1);
            let done = plan.reports.iter().filter(|r| r.applied > 0).count();
            let mut lines: Vec<String> = plan.reports.iter().map(|r| r.line()).collect();
            if enabled[5] && template.sections.audio.is_some() {
                lines.push("Ducking alag step hai — music ducking batch mein nahi lagi".into());
            }
            self.section_template_progress = done as f32 / enabled_count as f32;
            if plan.commands.is_empty() {
                self.section_template_report = lines.join("\n");
                self.section_template_check =
                    concat_project::section_template::export_check(&template, self.project()).line;
                return Err(format!(
                    "Template se kuch apply nahi hua — {}",
                    lines.join("; ")
                ));
            }
            self.apply_result(Command::Batch {
                commands: plan.commands,
            })?;
            self.section_template_report = lines.join("\n");
            self.section_template_check =
                concat_project::section_template::export_check(&template, self.project()).line;
            Ok(format!(
                "Template applied: {} clips, ek Undo step. {}",
                plan.affected, self.section_template_check
            ))
        })();
        match result {
            Ok(message) => self.notify(&message, false),
            Err(error) => self.notify(&error, true),
        }
    }

    /// Save Template from Current Project: capture section values only.
    /// `update_id` recaptures over an existing custom template.
    pub(crate) fn save_section_template_from_project(
        &mut self,
        name: &str,
        update_id: Option<&str>,
    ) {
        self.flush_commit();
        let result = (|| -> Result<String, String> {
            if self.session.is_none() {
                return Err("No project is open".into());
            }
            let dest = update_id.unwrap_or(name).trim();
            if dest.is_empty() {
                return Err("Template ka naam likho".into());
            }
            let captured = concat_project::section_template::capture(self.project(), dest)?;
            let spec = serde_json::json!({
                "mode": if update_id.is_some() { "update" } else { "save" },
                "id": update_id.unwrap_or(""),
                "name": dest,
                "confirm": true,
                "recipe": serde_json::to_value(captured).map_err(|e| e.to_string())?,
            });
            concat_mcp::production::smart_templates::edit(&self.host.dirs.config, &spec)
                .map_err(|e| e.message)?;
            Ok(format!("Template saved from project: {dest}"))
        })();
        match result {
            Ok(message) => self.notify(&message, false),
            Err(error) => self.notify(&error, true),
        }
    }

    pub(crate) fn smart_template_advanced(
        &mut self,
        mode: &str,
        id: &str,
        name: &str,
        draft: &str,
    ) {
        let result = (|| -> Result<String, String> {
            if draft.len() > 256 * 1024 {
                return Err("Recipe draft exceeds 256 KiB".into());
            }
            let recipe: Value =
                serde_json::from_str(draft).map_err(|e| format!("Invalid recipe JSON: {e}"))?;
            match mode {
                "apply" => self.apply_smart_recipe(recipe),
                "save" | "update" => {
                    let spec = serde_json::json!({"mode":mode,"id":id,"name":name,"confirm":true,"recipe":recipe});
                    concat_mcp::production::smart_templates::edit(&self.host.dirs.config, &spec)
                        .map_err(|e| e.message)?;
                    Ok("Advanced editing template saved".into())
                }
                _ => Err("Unknown advanced template action".into()),
            }
        })();
        match result {
            Ok(message) => self.notify(&message, false),
            Err(error) => self.notify(&error, true),
        }
    }

    fn live_preset_catalogue(&self, args: &Value) -> Result<Reply, ApiError> {
        use serde_json::json;
        let fields = args
            .as_object()
            .ok_or_else(|| invalid("Catalogue arguments must be an object"))?;
        if fields.keys().any(|k| {
            !matches!(
                k.as_str(),
                "path"
                    | "family"
                    | "query"
                    | "collection"
                    | "availability"
                    | "offset"
                    | "limit"
                    | "includeSettings"
            )
        }) {
            return Err(invalid("Unknown catalogue argument"));
        }
        let settings = match args.get("includeSettings") {
            None => false,
            Some(v) => v
                .as_bool()
                .ok_or_else(|| invalid("includeSettings must be boolean"))?,
        };
        let family_name = args["family"]
            .as_str()
            .ok_or_else(|| invalid("Missing preset family"))?;
        let family = concat_mcp::capabilities::CatalogueFamily::parse(family_name)
            .ok_or_else(|| invalid("Unsupported Live preset family"))?;
        let mut entries = Vec::new();
        match family {
            concat_mcp::capabilities::CatalogueFamily::EditingTemplate => {
                entries = concat_mcp::production::smart_templates::catalogue(
                    &self.host.dirs.config,
                    settings,
                )?;
            }
            concat_mcp::capabilities::CatalogueFamily::ProjectStyle => {
                entries =
                    concat_host::templates::styles::catalogue(&self.host.dirs.config, settings)
                        .map_err(ApiError::failed)?;
            }
            concat_mcp::capabilities::CatalogueFamily::OverlayAsset => {
                let project_path = std::path::PathBuf::from(
                    self.session
                        .as_ref()
                        .map(|session| session.path())
                        .ok_or_else(|| refused("Project closed"))?,
                );
                entries = concat_api::native_production::project_overlay_asset_catalogue(
                    &self.host.dirs.config,
                    &project_path,
                )?
                .as_array()
                .cloned()
                .ok_or_else(|| invalid("Missing PNG catalogue"))?;
                let lib = concat_mcp::production::overlay_library::load(&self.host.dirs.config)?;
                for row in &mut entries {
                    let favorite_id = row["id"].as_str().map(|id| {
                        if row["mediaKind"] == "video" {
                            format!("video:{id}")
                        } else {
                            format!("png:{id}")
                        }
                    });
                    row["favorite"] = json!(
                        favorite_id
                            .as_ref()
                            .is_some_and(|id| lib.favourites.iter().any(|saved| saved == id))
                    );
                }
            }
            concat_mcp::capabilities::CatalogueFamily::Overlay => {
                entries = concat_api::native_production::overlay_catalogue(settings)
                    .as_array()
                    .cloned()
                    .ok_or_else(|| invalid("Missing overlay catalogue"))?;
                let lib = concat_mcp::production::overlay_library::load(&self.host.dirs.config)?;
                let custom = serde_json::to_value(&lib.templates)
                    .map_err(|e| ApiError::failed(e.to_string()))?;
                entries.extend(concat_api::native_production::custom_overlay_catalogue(
                    &custom, settings,
                ));
                for row in &mut entries {
                    row["favorite"] = json!(
                        row["id"]
                            .as_str()
                            .is_some_and(|id| lib.favourites.iter().any(|s| s == id))
                    );
                }
            }
            concat_mcp::capabilities::CatalogueFamily::Sfx => {
                entries = concat_api::sfx::catalogue(&self.host.dirs.config)?;
            }
            concat_mcp::capabilities::CatalogueFamily::Typography
            | concat_mcp::capabilities::CatalogueFamily::Font
            | concat_mcp::capabilities::CatalogueFamily::TextPosition
            | concat_mcp::capabilities::CatalogueFamily::TextMotion
            | concat_mcp::capabilities::CatalogueFamily::TextHighlight
            | concat_mcp::capabilities::CatalogueFamily::TextHierarchy
            | concat_mcp::capabilities::CatalogueFamily::TextDecoration
            | concat_mcp::capabilities::CatalogueFamily::TextBackdrop => {
                entries = concat_api::typography::catalogue(family.as_str(), settings)?
                    .as_array()
                    .cloned()
                    .ok_or_else(|| invalid("Missing typography catalogue"))?;
            }
            concat_mcp::capabilities::CatalogueFamily::Adjustment => {
                entries = live_text_color::adjustment_catalogue()?
                    .as_array()
                    .cloned()
                    .ok_or_else(|| invalid("Missing adjustment catalogue"))?;
            }
            concat_mcp::capabilities::CatalogueFamily::Animation => {
                entries = concat_api::native_production::saved_catalogue("animation", settings)?
                    .as_array()
                    .cloned()
                    .ok_or_else(|| invalid("Missing animation catalogue"))?;
                for entry in &mut entries {
                    if let Some(id) = entry["id"].as_str() {
                        entry["name"] = json!(readable_preset_name(id));
                    }
                    entry["favorite"] = json!(entry["id"].as_str().is_some_and(|id| {
                        self.prefs.physics_motion_favourites.iter().any(|f| f == id)
                    }));
                }
            }
            concat_mcp::capabilities::CatalogueFamily::Canvas => {
                use concat_project::canvas_preset::{ACTIVE_PRESETS, Config};
                for number in ACTIVE_PRESETS {
                    let Some(config) = Config::editor_default(number) else {
                        continue;
                    };
                    let name = match number {
                        1 => "Canvas 1",
                        3 => "Adaptive Blur",
                        4 => "Gallery Mat",
                        5 => "Floating Card",
                        6 => "Photo Print",
                        13 => "Diagonal Cut",
                        15 => "Browser Window",
                        16 => "Taped Memory",
                        18 => "Broken Grid",
                        10 => "Arch Window",
                        17 => "Orbital Frame",
                        _ => "Canvas preset",
                    };
                    let id = format!("canvas:{number}");
                    let mut entry = json!({"id":id,"name":name,"presetNumber":number,"tool":"bulk_canvas","mode":"apply",
                        "favorite":self.prefs.canvas_preset_favourites.contains(&id),
                        "adaptiveRequiresGui":config.background=="adaptive",
                        "defaultApplySupported":config.background!="adaptive"});
                    if settings {
                        let value = serde_json::to_value(config)
                            .map_err(|e| ApiError::failed(e.to_string()))?;
                        let schema = concat_mcp::production::schema("bulk_canvas");
                        let mut controls = serde_json::Map::new();
                        if let Some(keys) = schema
                            .pointer("/properties/settings/properties")
                            .and_then(Value::as_object)
                        {
                            for key in keys.keys() {
                                if let Some(v) = value.get(key) {
                                    controls.insert(key.clone(), v.clone());
                                }
                            }
                        }
                        entry["settings"] = Value::Object(controls);
                    }
                    entries.push(entry);
                }
            }
            concat_mcp::capabilities::CatalogueFamily::Transition
            | concat_mcp::capabilities::CatalogueFamily::Effect
            | concat_mcp::capabilities::CatalogueFamily::Particle => {
                let transition = family == concat_mcp::capabilities::CatalogueFamily::Transition;
                let kind = if transition {
                    PackageKind::Transition
                } else {
                    PackageKind::Effect
                };
                for package in Catalogue::builtin().packages().filter(|p| {
                    p.kind() == kind
                        || (family == concat_mcp::capabilities::CatalogueFamily::Effect
                            && concat_effects::cinematic_luts::contains(p.id()))
                }) {
                    let id = package.id();
                    let particle = super::particle_bulk::particle_preset_index(id).is_some();
                    if family == concat_mcp::capabilities::CatalogueFamily::Particle && !particle {
                        continue;
                    }
                    if family == concat_mcp::capabilities::CatalogueFamily::Effect && particle {
                        continue;
                    }
                    if !gpu_catalogue_has(
                        if transition {
                            "transitions"
                        } else {
                            "video_effects"
                        },
                        id,
                    ) {
                        continue;
                    }
                    let random = !transition
                        && !particle
                        && super::bulk_presets::gpu_effect_preset(id).is_some();
                    let explicit = transition
                        || Studio::effect_package(id).is_some()
                        || concat_effects::cinematic_luts::contains(id);
                    let meta = &package.manifest.effect;
                    let mut entry = json!({"id":id,"name":&meta.name,"category":&meta.category,
                        "favorite":self.prefs.favourites.iter().any(|f| f==id),
                        "tool":if transition {"bulk_transition"} else {"bulk_effects"},
                        "mode":if transition {"apply"} else if particle {"particle"} else if explicit {"apply"} else if random {"random"} else {"gui_only"},
                        "explicitPresetSupported":explicit,"customSettingsSupported":explicit,"randomPool":transition || random});
                    if transition && !matches!(id, "concat.cross-dissolve" | "concat.blur-dissolve")
                    {
                        entry["intensityRange"] = json!([0.0, 1.0]);
                    }
                    if settings {
                        entry["parameters"] = json!(package.manifest.params.iter().map(|p|json!({"key":&p.key,"label":&p.label,
                            "min":p.min,"max":p.max,"default":p.default,"step":p.step,"unit":&p.unit,
                            "compound":p.kind.is_compound(),"scalarOverrideSupported":explicit && !p.kind.is_compound() && p.kind!=ParamType::Color && (!transition || p.key!="intensity"),"values":&p.values})).collect::<Vec<_>>());
                    }
                    if settings && concat_effects::cinematic_luts::contains(id) {
                        entry["parameters"] = json!([{"key":"intensity","label":"Intensity","min":0,"max":100,"default":75,"step":1,"unit":"%","compound":false,"scalarOverrideSupported":true,"values":[]}]);
                    }
                    entries.push(entry);
                }
            }
            concat_mcp::capabilities::CatalogueFamily::Caption => {
                // Use the same shipped + user-managed caption catalogue as
                // Headless so SB Controller sees identical IDs and settings.
                entries = concat_api::caption_presets::builtin_caption_catalogue(settings)?;
                entries.extend(
                    concat_api::caption_presets::list(&self.host.dirs.config)?
                        .iter()
                        .map(|preset| preset.catalogue(settings)),
                );
            }
        }
        // Keep the fingerprint tied to the complete native family, not
        // the currently selected collection or availability subset.
        let fingerprint_entries = entries.clone();
        if args.get("availability").is_some()
            && family != concat_mcp::capabilities::CatalogueFamily::OverlayAsset
        {
            return Err(invalid(
                "Availability filtering applies only to overlay-asset catalogues",
            ));
        }
        let mut collections = Vec::new();
        if matches!(
            family,
            concat_mcp::capabilities::CatalogueFamily::Overlay
                | concat_mcp::capabilities::CatalogueFamily::OverlayAsset
        ) {
            let lib = concat_mcp::production::overlay_library::load(&self.host.dirs.config)?;
            concat_mcp::production::overlay_library::decorate_catalogue(
                &mut entries,
                &lib,
                if family == concat_mcp::capabilities::CatalogueFamily::OverlayAsset {
                    "png:"
                } else {
                    ""
                },
            );
            collections = concat_mcp::production::overlay_library::collection_catalogue(&lib);
            if let Some(selected) = args["collection"].as_str() {
                concat_mcp::production::overlay_library::filter_collection(
                    &mut entries,
                    &lib,
                    family.as_str(),
                    selected,
                )?;
            }
            if let Some(selected) = args["availability"].as_str() {
                concat_mcp::production::overlay_library::filter_availability(
                    &mut entries,
                    selected,
                )?;
            }
        } else if args.get("collection").is_some() {
            return Err(invalid(
                "Collections apply only to overlay and overlay-asset catalogues",
            ));
        }
        // Match Headless MCP: text-family favourites use the shared persisted
        // favourite IDs, including custom caption presets. Read only.
        if matches!(
            family,
            concat_mcp::capabilities::CatalogueFamily::Caption
                | concat_mcp::capabilities::CatalogueFamily::Typography
                | concat_mcp::capabilities::CatalogueFamily::Font
                | concat_mcp::capabilities::CatalogueFamily::TextPosition
                | concat_mcp::capabilities::CatalogueFamily::TextMotion
                | concat_mcp::capabilities::CatalogueFamily::TextHighlight
                | concat_mcp::capabilities::CatalogueFamily::TextHierarchy
                | concat_mcp::capabilities::CatalogueFamily::TextDecoration
                | concat_mcp::capabilities::CatalogueFamily::TextBackdrop
        ) {
            for row in &mut entries {
                let starred = row["id"]
                    .as_str()
                    .is_some_and(|id| self.prefs.favourites.iter().any(|saved| saved == id));
                row["favorite"] = json!(starred);
            }
        }
        let mut page = concat_mcp::catalogue::page_with_fingerprint(
            entries, fingerprint_entries, args,
        ).map_err(|error| invalid(&error))?;
        page["collections"] = json!(collections);
        page["capability"] =
            concat_mcp::capabilities::catalogue_family_report("live", family.as_str());
        page["revision"] = json!(concat_mcp::production::revision(
            &serde_json::to_value(self.project()).map_err(|error| ApiError::failed(error.to_string()))?
        ));
        page["gpuBulkFormatReady"] =
            json!(self.timeline().video == model::VideoSettings::default());
        page["note"] = json!(
            "Native catalogue discovery only. Individual target eligibility and authored protections still apply. Parameter metadata does not imply MCP override support."
        );
        Ok(Reply::Document(page))
    }

    pub(super) fn live_inspect(&self, action: &str, args: &Value) -> Result<Reply, ApiError> {
        if action == "hyperfame_sync_snapshot" {
            let project = serde_json::to_value(self.project()).map_err(|e| ApiError::failed(e.to_string()))?;
            let revision = concat_mcp::production::revision(&project);
            let mut snapshot = json!({"version":1, "snapshotVersion":2,
                "appVersion":env!("CARGO_PKG_VERSION"), "build":env!("BUILD_SOURCE_SHA"),
                "revision":revision, "timelineId":self.timeline().id});
            // Capture the document on the same GUI turn as its revision.
            // Polls for an unchanged revision stay small.
            if args["includeDocument"].as_bool() == Some(true)
                && args["knownRevision"].as_str() != snapshot["revision"].as_str() {
                let session = self.session.as_ref().ok_or_else(|| refused("Project closed"))?;
                snapshot["document"] = session.document();
            }
            return Ok(Reply::Document(snapshot));
        }
        if action == "narration_status" {
            if !args
                .as_object()
                .is_some_and(|o| o.keys().all(|k| k == "path"))
            {
                return Err(invalid("Unexpected narration status field"));
            }
            return Ok(Reply::Document(self.captions.narration_status(self)));
        }
        if action == "narration_normalization_preview" {
            if !args.as_object().is_some_and(|o| {
                o.keys()
                    .all(|k| matches!(k.as_str(), "path" | "sourceClipId" | "filename"))
            }) {
                return Err(invalid("Unexpected narration preview field"));
            }
            let source = args["sourceClipId"]
                .as_str()
                .ok_or_else(|| invalid("Specify sourceClipId"))?;
            let filename = match args.get("filename") {
                Some(v) => Some(v.as_str().ok_or_else(|| invalid("Invalid filename"))?),
                None => None,
            };
            return self
                .captions
                .narration_normalization_preview(self, source, filename)
                .map(Reply::Document)
                .map_err(ApiError::failed);
        }
        if action == "narration_read" {
            if !args.as_object().is_some_and(|o| {
                o.keys().all(|k| {
                    matches!(
                        k.as_str(),
                        "path" | "sourceClipId" | "offset" | "limit" | "includeWords"
                    )
                })
            }) {
                return Err(invalid("Unexpected narration read field"));
            }
            let source = args["sourceClipId"]
                .as_str()
                .ok_or_else(|| invalid("Specify sourceClipId"))?;
            let offset = match args.get("offset") {
                Some(v) => v
                    .as_u64()
                    .filter(|n| *n <= concat_mcp::production::MAX_NARRATION_OFFSET as u64)
                    .ok_or_else(|| invalid("Invalid offset"))? as usize,
                None => 0,
            };
            let limit = match args.get("limit") {
                Some(v) => v
                    .as_u64()
                    .filter(|n| (1..=concat_mcp::production::MAX_NARRATION_PAGE as u64).contains(n))
                    .ok_or_else(|| invalid("Invalid limit"))? as usize,
                None => 50,
            };
            let words = match args.get("includeWords") {
                Some(v) => v.as_bool().ok_or_else(|| invalid("Invalid includeWords"))?,
                None => false,
            };
            let mut page = self
                .captions
                .narration_read(self, source, offset, limit, words)
                .map_err(ApiError::failed)?;
            let project = serde_json::to_value(self.project())
                .map_err(|e| ApiError::failed(e.to_string()))?;
            page["revision"] = serde_json::json!(concat_mcp::production::revision(&project));
            return Ok(Reply::Document(page));
        }
        if action == "preset_catalogue" {
            return self.live_preset_catalogue(args);
        }
        if action == "editor_readiness" {
            if !args
                .as_object()
                .is_some_and(|fields| fields.keys().all(|key| key == "path"))
            {
                return Err(invalid("Unexpected editor readiness field"));
            }
            if self.session.is_none() {
                return Err(refused("Project closed"));
            }
            let mut busy_reasons = Vec::new();
            let active_drag = self.echo.is_some() || self.drag_request.is_some();
            let active_gesture = self.gesture.blocks_live_edit();
            let modal_dialog = self.confirm.is_some() || self.export.open;
            if active_drag {
                busy_reasons.push(json!({"state":"active_drag","recovery":"Finish or cancel the current drag in the editor, then retry."}));
            }
            if self.commit_pending {
                busy_reasons.push(json!({"state":"pending_commit","recovery":"Wait for the current timeline commit to finish, then retry."}));
            }
            if self.playing {
                busy_reasons.push(json!({"state":"playback","recovery":"Pause playback in the editor, then retry. MCP will not stop playback."}));
            }
            if self.voiceover.recording() {
                busy_reasons.push(json!({"state":"recording","recovery":"Finish or stop the recording in the editor, then retry. MCP will not stop it."}));
            }
            if active_gesture {
                busy_reasons.push(json!({"state":"active_gesture","recovery":"Finish or cancel the active editor gesture, then retry."}));
            }
            if self.confirm.is_some() {
                busy_reasons.push(json!({"state":"confirmation_dialog","recovery":"Resolve the open confirmation dialog in the editor, then retry."}));
            }
            if self.cb_home {
                busy_reasons.push(json!({"state":"c_builder_home","recovery":"Return to the timeline from C Builder Home, then retry."}));
            }
            if self.export.open {
                busy_reasons.push(json!({"state":"export_dialog","recovery":"Close or finish the export dialog in the editor, then retry."}));
            }
            let project = serde_json::to_value(self.project())
                .map_err(|error| ApiError::failed(error.to_string()))?;
            let revision = concat_mcp::production::revision(&project);
            return Ok(Reply::Document(json!({
                "mode":"live",
                "guiState":"available",
                "readyForMutation":busy_reasons.is_empty(),
                "playback":{"active":self.playing},
                "activeDrag":{"active":active_drag},
                "activeGesture":{"active":active_gesture},
                "recording":{"active":self.voiceover.recording()},
                "modalDialog":{"active":modal_dialog,"confirmation":self.confirm.is_some(),"export":self.export.open},
                "pendingCommit":{"active":self.commit_pending},
                "cBuilderHome":{"active":self.cb_home},
                "busyReasons":busy_reasons,
                "revision":revision,
                "snapshotOnly":true,
                "mutationRechecksReadiness":true,
                "note":"Read-only snapshot. GUI state can change immediately; every mutation rechecks readiness on the UI thread before changing the project."
            })));
        }
        let session = self
            .session
            .as_ref()
            .ok_or_else(|| refused("Project closed"))?;
        let mut view =
            serde_json::to_value(session.view()).map_err(|e| ApiError::failed(e.to_string()))?;
        view["guiSelection"] = serde_json::json!(&self.selection);
        let editable: Vec<_> = self
            .timeline()
            .tracks
            .iter()
            .filter(|t| t.visible && !self.locked(&t.id))
            .map(|t| &t.id)
            .collect();
        view["editableTrackIds"] = serde_json::json!(editable);
        let mut result = concat_mcp::production::inspect(action, &view, args)?;
        result["revision"] = json!(concat_mcp::production::revision(
            &serde_json::to_value(self.project()).map_err(|error| ApiError::failed(error.to_string()))?
        ));
        if action == "editing_capabilities" {
            concat_mcp::capabilities::decorate_editing_capabilities(&mut result, "live");
        }
        Ok(Reply::Document(result))
    }

    /// Execute only explicitly allowlisted legacy native commands inside the
    /// existing production checkpoint. No new command engine or nested transaction.
    fn live_visual_pacing(&mut self, spec: &Value) -> Result<Reply, ApiError> {
        if !self.production_transaction {
            return Err(refused("Pacing requires the production transaction"));
        }
        concat_mcp::production::validate_pacing(spec)?;
        concat_api::native_production::NativeEditor::live_visual_pacing(self, spec)
    }
    fn live_native_commands(&mut self, spec: &Value) -> Result<Reply, ApiError> {
        if !self.production_transaction {
            return Err(refused("Native command groups require a production batch"));
        }
        concat_mcp::production::native_command_targets(&spec["commands"])?;
        concat_api::native_production::NativeEditor::live_native_commands(self, spec)
    }

    /// A bounded GUI-thread transaction with stable batch and operation
    /// receipts. Retries are idempotent while the project remains at the
    /// exact revision produced by the original commit.
    fn live_batch(&mut self, spec: &Value) -> Result<Reply, ApiError> {
        let fields = spec
            .as_object()
            .ok_or_else(|| invalid("Expected batch object"))?;
        if fields.keys().any(|key| {
            !matches!(
                key.as_str(),
                "action"
                    | "operations"
                    | "batchId"
                    | "expectedRevision"
                    | "minimumFontSizePx"
                    | "requireAll"
                    | "dryRun"
                    | "includeCandidate"
                    | "expectedCandidateRevision"
                    | "requireGpuPreflight"
            )
        }) {
            return Err(invalid("Unknown batch field"));
        }
        if self.production_transaction {
            return Err(refused("Nested production transaction"));
        }

        let raw_operations = spec["operations"]
            .as_array()
            .filter(|operations| {
                (1..=concat_mcp::production::MAX_BATCH_OPERATIONS).contains(&operations.len())
            })
            .ok_or_else(|| {
                invalid(&format!(
                    "Supply 1 to {} scoped operations",
                    concat_mcp::production::MAX_BATCH_OPERATIONS
                ))
            })?;
        let expected_revision = required_expected_revision(spec)?;
        let project_path = self
            .session
            .as_ref()
            .ok_or_else(|| refused("Project closed"))?
            .path()
            .to_owned();
        let batch_id = Some(resolved_batch_id(spec, &project_path, expected_revision)?);

        let require_all = match spec.get("requireAll") {
            None => false,
            Some(value) => value
                .as_bool()
                .ok_or_else(|| invalid("requireAll must be boolean"))?,
        };
        let dry_run = match spec.get("dryRun") {
            None => false,
            Some(value) => value
                .as_bool()
                .ok_or_else(|| invalid("dryRun must be boolean"))?,
        };
        let include_candidate = match spec.get("includeCandidate") {
            None => false,
            Some(value) => value
                .as_bool()
                .ok_or_else(|| invalid("includeCandidate must be boolean"))?,
        };
        if include_candidate && !dry_run {
            return Err(invalid("Candidate manifests require dryRun"));
        }
        let expected_candidate = match spec.get("expectedCandidateRevision") {
            None => None,
            Some(value) => Some(
                value
                    .as_str()
                    .ok_or_else(|| invalid("expectedCandidateRevision must be a string"))?,
            ),
        };
        let require_gpu = match spec.get("requireGpuPreflight") {
            None => false,
            Some(value) => value
                .as_bool()
                .ok_or_else(|| invalid("requireGpuPreflight must be boolean"))?,
        };
        if require_gpu && !dry_run && expected_candidate.is_none() {
            return Err(refused(
                "GPU-gated commit requires the original and dry-run candidate revisions",
            ));
        }

        let mut operation_ids = Vec::with_capacity(raw_operations.len());
        let mut stable_operation_ids = Vec::with_capacity(raw_operations.len());
        let mut operation_fingerprints = Vec::with_capacity(raw_operations.len());
        let mut clean_operations = Vec::with_capacity(raw_operations.len());
        for (index, raw) in raw_operations.iter().enumerate() {
            let stable_id = resolved_operation_id(raw, &project_path, expected_revision, index)?;
            let id = stable_id.clone();
            if operation_ids.contains(&id) {
                return Err(invalid("operationId values must be unique within a batch"));
            }
            operation_ids.push(id);
            stable_operation_ids.push(Some(stable_id));
            operation_fingerprints.push(payload_fingerprint(raw, &["operationId"])?);
            let mut operation = raw.clone();
            operation
                .as_object_mut()
                .ok_or_else(|| invalid("Every batch operation must be an object"))?
                .remove("operationId");
            clean_operations.push(operation);
        }

        let before = serde_json::to_value(self.project())
            .map_err(|error| ApiError::failed(error.to_string()))?;
        let current_revision = concat_mcp::production::revision(&before);
        let batch_fingerprint = payload_fingerprint(spec, &["batchId", "expectedRevision"])?;
        let batch_key = batch_id.as_deref().map(|id| receipt_key(&project_path, id));

        // Check the whole-batch receipt before the expectedRevision guard. A
        // successful retry necessarily carries the old expectedRevision.
        if let (Some(id), Some(key)) = (batch_id.as_deref(), batch_key.as_ref()) {
            match lookup_receipt(
                self.batch_receipts.get(key),
                &project_path,
                &batch_fingerprint,
                &current_revision,
            ) {
                ReceiptLookup::Replay(receipt) => {
                    let mut report = receipt.clone();
                    let mut rows = report["operations"].as_array().cloned().unwrap_or_default();
                    for row in &mut rows {
                        row["status"] = serde_json::json!("already_applied");
                        row["skipped"] = serde_json::json!(true);
                        row["replayed"] = serde_json::json!(true);
                    }
                    let counts = operation_counts(&rows);
                    report["operations"] = serde_json::json!(rows);
                    report["status"] = serde_json::json!("replayed");
                    report["replayed"] = serde_json::json!(true);
                    report["originallyCommitted"] = serde_json::json!(true);
                    report["committed"] = serde_json::json!(false);
                    report["singleUndo"] = serde_json::json!(false);
                    report["autosaveScheduled"] = serde_json::json!(false);
                    report["requested"] = counts["requested"].clone();
                    report["changed"] = counts["changed"].clone();
                    report["skipped"] = counts["skipped"].clone();
                    report["refused"] = counts["refused"].clone();
                    let mut result = serde_json::to_value(
                        self.session
                            .as_ref()
                            .expect("live batch retains its session")
                            .view(),
                    )
                    .map_err(|error| ApiError::failed(error.to_string()))?;
                    result["batchReport"] = report;
                    return compact_reply(&result);
                }
                ReceiptLookup::PayloadConflict => return Err(receipt_conflict("batchId", id)),
                ReceiptLookup::Stale(receipt) => {
                    return Err(stale_receipt_refusal(
                        "batchId",
                        id,
                        receipt,
                        &current_revision,
                    ));
                }
                ReceiptLookup::Missing => {}
            }
        }

        // Operation receipts also support resuming a batch with a new batchId:
        // completed operations are skipped, and only unseen operations stage.
        let mut replayed_operations: Vec<Option<Value>> = vec![None; raw_operations.len()];
        for (index, stable_id) in stable_operation_ids.iter().enumerate() {
            let Some(id) = stable_id.as_deref() else {
                continue;
            };
            let key = receipt_key(&project_path, id);
            match lookup_receipt(
                self.operation_receipts.get(&key),
                &project_path,
                &operation_fingerprints[index],
                &current_revision,
            ) {
                ReceiptLookup::Replay(receipt) => {
                    replayed_operations[index] = Some(receipt.clone())
                }
                ReceiptLookup::PayloadConflict => return Err(receipt_conflict("operationId", id)),
                ReceiptLookup::Stale(receipt) => {
                    return Err(stale_receipt_refusal(
                        "operationId",
                        id,
                        receipt,
                        &current_revision,
                    ));
                }
                ReceiptLookup::Missing => {}
            }
        }

        let pending_indices: Vec<usize> = (0..clean_operations.len())
            .filter(|index| replayed_operations[*index].is_none())
            .collect();

        if pending_indices.is_empty() {
            let reports: Vec<Value> = raw_operations
                .iter()
                .enumerate()
                .map(|(index, _)| {
                    replayed_operation_report(
                        &operation_ids[index],
                        &clean_operations[index],
                        replayed_operations[index]
                            .as_ref()
                            .expect("all operations have receipts"),
                    )
                })
                .collect();
            let counts = operation_counts(&reports);
            let report = serde_json::json!({
                "batchId":batch_id,
                "status":"replayed",
                "replayed":true,
                "originallyCommitted":true,
                "operationCount":reports.len(),
                "operations":reports,
                "requested":counts["requested"],
                "changed":counts["changed"],
                "skipped":counts["skipped"],
                "refused":counts["refused"],
                "dryRun":dry_run,
                "committed":false,
                "singleUndo":false,
                "autosaveScheduled":false,
                "candidateRevision":current_revision
            });
            if let (Some(key), Some(_id)) = (batch_key.as_ref(), batch_id.as_deref()) {
                if !self.batch_receipts.contains_key(key)
                    && self.batch_receipts.len() >= MAX_LIVE_BATCH_RECEIPTS
                {
                    return Err(refused(
                        "Live batch receipt capacity reached; restart the editor before starting another identified batch",
                    ));
                }
                self.batch_receipts.insert(
                    key.clone(),
                    (
                        project_path.clone(),
                        batch_fingerprint.clone(),
                        report.clone(),
                    ),
                );
            }
            let mut result = serde_json::to_value(
                self.session
                    .as_ref()
                    .expect("live batch retains its session")
                    .view(),
            )
            .map_err(|error| ApiError::failed(error.to_string()))?;
            result["batchReport"] = report;
            return compact_reply(&result);
        }

        let new_operation_receipt_count = stable_operation_ids
            .iter()
            .enumerate()
            .filter(|(index, id)| id.is_some() && replayed_operations[*index].is_none())
            .count();
        if self
            .operation_receipts
            .len()
            .saturating_add(new_operation_receipt_count)
            > MAX_LIVE_BATCH_RECEIPTS
        {
            return Err(refused(
                "Live operation receipt capacity reached; restart the editor before starting another identified batch",
            ));
        }
        if let Some(key) = batch_key.as_ref() {
            if !self.batch_receipts.contains_key(key)
                && self.batch_receipts.len() >= MAX_LIVE_BATCH_RECEIPTS
            {
                return Err(refused(
                    "Live batch receipt capacity reached; restart the editor before starting another identified batch",
                ));
            }
        }

        if expected_revision != current_revision.as_str() {
            return Err(refused("Project revision changed; inspect and plan again"));
        }

        let pending_clean_operations: Vec<Value> = pending_indices
            .iter()
            .map(|index| clean_operations[*index].clone())
            .collect();
        let resolved_pending = concat_mcp::production::overlay_library::resolve_operations(
            &self.host.dirs.config,
            &pending_clean_operations,
        )?;
        let mut operations = clean_operations.clone();
        for (index, operation) in pending_indices.iter().zip(resolved_pending) {
            operations[*index] = operation;
        }

        let candidate_bound = dry_run || expected_candidate.is_some() || require_gpu;
        let parent_edit = pending_indices.iter().any(|index| {
            let operation = &operations[*index];
            operation["action"] == "native_commands"
                && operation["commands"].as_array().is_some_and(|rows| {
                    rows.iter().any(|row| {
                        matches!(
                            row["op"].as_str(),
                            Some(
                                "setCompoundStyle"
                                    | "applyCompoundMotion"
                                    | "applyCompoundEffect"
                                    | "retimeCompound"
                            )
                        )
                    })
                })
        });
        if (parent_edit
            || pending_indices.iter().any(|index| {
                operations[*index].get("compoundGroupId").is_some()
                    && operations[*index]["action"] != "native_commands"
            }))
            && !dry_run
            && expected_candidate.is_none()
        {
            return Err(refused(
                "Compound parent or scoped bulk commit requires the original revision and dry-run candidate revision",
            ));
        }

        let mut native_work = 0usize;
        for index in &pending_indices {
            let operation = &operations[*index];
            if matches!(
                operation["action"].as_str(),
                Some("overlay_add" | "overlay_group")
            ) {
                concat_mcp::production::validate_overlay_operation(operation)?;
                native_work = native_work
                    .saturating_add(concat_mcp::production::overlay_operation_cost(operation));
            }
            if operation["action"] == "clip_group" {
                native_work = native_work.saturating_add(512);
            }
            if operation.get("compoundGroupId").is_some()
                && operation["action"] != "native_commands"
            {
                native_work = native_work
                    .saturating_add(operation["clipIds"].as_array().map_or(512, Vec::len));
            }
            if matches!(
                operation["action"].as_str(),
                Some("sfx_add" | "adjustment_layer_add")
            ) {
                native_work = native_work.saturating_add(2);
            }
            if operation["action"] == "visual_pacing" {
                concat_mcp::production::validate_pacing(operation)?;
                native_work = native_work.saturating_add(
                    operation["spans"]
                        .as_array()
                        .map_or(0, Vec::len)
                        .saturating_mul(3),
                );
            }
            if matches!(
                operation["action"].as_str(),
                Some("text_add" | "text_edit" | "text_remove" | "text_group")
            ) {
                concat_mcp::production::validate_text_operation(operation)?;
                let targets = operation["clipIds"].as_array().map_or(
                    if operation.get("target").is_some() {
                        concat_mcp::production::MAX_BULK_CLIPS
                    } else {
                        1
                    },
                    Vec::len,
                );
                let keys = operation["keys"].as_array().map_or(0, Vec::len);
                native_work = native_work.saturating_add(targets.saturating_mul(
                    keys + 2
                        + if operation["replaceMotion"] == true {
                            5
                        } else {
                            0
                        },
                ));
            }
            if operation["action"] == "bulk_audio" {
                let targets = operation["clipIds"]
                    .as_array()
                    .map_or(concat_mcp::production::MAX_BULK_CLIPS, Vec::len);
                let keys = operation["keys"].as_array().map_or(0, Vec::len);
                native_work = native_work.saturating_add(targets.saturating_mul(keys.max(1)));
            }
            if operation["action"] == "native_commands" {
                concat_mcp::production::native_command_targets(&operation["commands"])?;
                for command in operation["commands"]
                    .as_array()
                    .ok_or_else(|| invalid("Expected native commands"))?
                {
                    native_work = native_work.saturating_add(
                        command["moves"]
                            .as_array()
                            .or_else(|| command["request"]["moves"].as_array())
                            .or_else(|| command["clipIds"].as_array())
                            .map_or_else(
                                || {
                                    if command["op"] == "insertMedia" {
                                        512
                                    } else {
                                        1
                                    }
                                },
                                Vec::len,
                            ),
                    );
                }
            }
            if native_work > concat_mcp::production::MAX_BATCH_NATIVE_COMMANDS {
                return Err(invalid(
                    "Native command workload exceeds 8192; split the plan",
                ));
            }
            if candidate_bound
                && !candidate_replay_mode(operation)
                && !native_replay_random(operation)
            {
                return Err(invalid(
                    "Candidate-bound batches require explicit deterministic preset modes",
                ));
            }
            let action = operation["action"].as_str().unwrap_or("");
            if !concat_mcp::capabilities::supports_batch_action(action, "live")
                || operation.get("expectedRevision").is_some()
            {
                return Err(invalid(
                    "Only supported scoped operations are allowed; put expectedRevision on the batch",
                ));
            }
            if let Some(kind) = operation
                .pointer("/target/kind")
                .and_then(serde_json::Value::as_str)
            {
                if let Some(reason) = concat_mcp::capabilities::batch_target_refusal(action, kind) {
                    return Err(invalid(&reason));
                }
            }
        }

        let checkpoint = self
            .session
            .as_ref()
            .ok_or_else(|| refused("Project closed"))?
            .transaction_checkpoint();
        let revision = self.revision;
        let selection = self.selection.clone();
        let transition_selection = self.transition_selected.clone();
        let duration = self.transition_draft_duration;
        let last_commit = self.last_commit.clone();
        let toast = (
            self.toast.token,
            self.toast.message.clone(),
            self.toast.failed,
        );
        let effects = self.bulk_effects.clone();
        let transitions = self.bulk_transitions.clone();
        let mut progress_reports: Vec<Option<Value>> = vec![None; operations.len()];
        let mut active_operation: Option<usize> = None;
        self.production_transaction = true;

        let staged = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<
            (Vec<Value>, String, Option<Value>, Option<Value>, Option<Value>), ApiError
        > {
            let mut reports = Vec::with_capacity(operations.len());
            for (index, operation) in operations.iter().enumerate() {
                if let Some(receipt) = replayed_operations[index].as_ref() {
                    let report = replayed_operation_report(
                        &operation_ids[index],
                        &clean_operations[index],
                        receipt,
                    );
                    progress_reports[index] = Some(report.clone());
                    reports.push(report);
                    continue;
                }

                active_operation = Some(index);
                let reply = if operation["action"] == "native_commands" {
                    self.live_native_commands(operation)
                } else if operation["action"] == "visual_pacing" {
                    self.live_visual_pacing(operation)
                } else if operation["action"] == "overlay_group" {
                    concat_api::native_production::NativeEditor::native_overlay_group(self, operation)
                } else if operation["action"] == "overlay_add" {
                    let config = self.host.dirs.config.clone();
                    let project_dir = std::path::PathBuf::from(
                        self.session.as_ref().ok_or_else(|| refused("Project closed"))?.path()
                    );
                    concat_api::native_production::NativeEditor::native_typography_overlay_add(
                        self, operation, &config, &project_dir, None
                    )
                } else if operation["action"] == "clip_group" {
                    concat_api::native_production::NativeEditor::native_clip_group(self, operation)
                } else if operation["action"] == "adjustment_layer_add" {
                    concat_api::native_production::NativeEditor::native_adjustment_layer_add(self, operation)
                } else if operation["action"] == "sfx_add" {
                    concat_api::native_production::NativeEditor::native_sfx_add(self, operation)
                } else if operation["action"] == "bulk_color" {
                    self.live_color_operation(operation)
                } else if operation["action"] == "bulk_audio" {
                    concat_api::native_production::NativeEditor::live_audio_operation(self, operation)
                } else if matches!(operation["action"].as_str(), Some("text_add" | "text_edit" | "text_remove" | "text_group")) {
                    self.live_text_operation(operation)
                } else if operation.get("compoundGroupId").is_some() || native_replay_random(operation) {
                    if operation.get("compoundGroupId").is_some() {
                        let action = operation["action"].as_str().ok_or_else(|| invalid("Missing action"))?;
                        if !matches!(action, "bulk_animation" | "bulk_transition" | "bulk_effects" | "bulk_adjustment" | "bulk_audio") {
                            return Err(invalid("Unsupported scoped bulk action"));
                        }
                        validate_mode_fields(action, operation["mode"].as_str().ok_or_else(|| invalid("Missing mode"))?, operation)?;
                    }
                    let prefs = serde_json::json!({
                        "favourites":&self.prefs.favourites,
                        "physicsMotionFavourites":&self.prefs.physics_motion_favourites,
                        "canvasPresetFavourites":&self.prefs.canvas_preset_favourites,
                        "animationPresetSettings":&self.prefs.animation_preset_settings,
                        "animationPresetDefaults":&self.prefs.animation_preset_defaults
                    });
                    concat_api::native_production::NativeEditor::saved_preset_operation(
                        self, operation, &prefs, std::path::Path::new(""), &[]
                    )
                } else {
                    self.live_production_operation(operation.clone(), candidate_bound)
                }.map_err(|error| refused(&format!(
                    "Batch {} operation {} ({}) refused: {}. The atomic transaction was rolled back; earlier staged operations were not committed and later operations were not attempted.",
                    batch_id.as_deref().unwrap_or("unspecified"),
                    index + 1,
                    operation_ids[index],
                    error.message
                )))?;

                let Reply::Document(view) = reply else {
                    return Err(invalid("Missing bulk operation report"));
                };
                let report = &view["productionReport"];
                let changed = report["changed"].as_u64().unwrap_or(0);
                let requested = report["requested"].as_u64().unwrap_or(0);
                let optional_preset = !require_all && matches!(operation["action"].as_str(),
                    Some("bulk_canvas" | "bulk_animation" | "bulk_transition" | "bulk_effects" | "bulk_adjustment" | "bulk_audio"));
                if (changed == 0 && !optional_preset) || (require_all && changed != requested) {
                    return Err(refused(&format!(
                        "Batch {} operation {} ({}) did not change the required targets; the atomic transaction was rolled back.",
                        batch_id.as_deref().unwrap_or("unspecified"),
                        index + 1,
                        operation_ids[index]
                    )));
                }
                let operation_report = serde_json::json!({
                    "operationId":operation_ids[index],
                    "action":operation["action"],
                    "status":if changed == 0 { "skipped" } else if dry_run { "validated" } else { "applied" },
                    "report":report,
                    "skipped":changed == 0
                });
                progress_reports[index] = Some(operation_report.clone());
                reports.push(operation_report);
                active_operation = None;
            }

            let minimum_font_size_audit = if let Some(value) = spec.get("minimumFontSizePx") {
                let minimum = value.as_f64().filter(|number| number.is_finite())
                    .ok_or_else(|| invalid("minimumFontSizePx must be a finite pixel value"))?;
                let report = concat_api::native_production::NativeEditor::minimum_font_size_report(self, minimum)?;
                if report["violationCount"].as_u64().unwrap_or(0) > 0 {
                    return Err(refused(&format!(
                        "Minimum text size guard rejected the batch: {}",
                        report["violations"]
                    )));
                }
                Some(report)
            } else {
                None
            };

            let candidate = serde_json::to_value(self.project()).map_err(|error| ApiError::failed(error.to_string()))?;
            if candidate == before {
                return Err(refused("Batch made no net change"));
            }
            let candidate_revision = concat_mcp::production::revision(&candidate);
            if expected_candidate.is_some_and(|expected| expected != candidate_revision.as_str()) {
                return Err(refused("Staged candidate changed; dry-run and validate again"));
            }
            if include_candidate && serde_json::to_vec(&candidate)
                .map_err(|error| ApiError::failed(error.to_string()))?.len() > concat_mcp::production::MAX_CANDIDATE_BYTES {
                return Err(refused("Candidate manifest exceeds the 64 MiB response limit"));
            }
            let gpu_receipt = if require_gpu && !dry_run {
                Some(gpu_preflight::validate(&candidate).map_err(|error| refused(&error))?)
            } else {
                None
            };
            Ok((
                reports,
                candidate_revision,
                include_candidate.then_some(candidate),
                gpu_receipt,
                minimum_font_size_audit
            ))
        })).unwrap_or_else(|_| Err(refused("Native production staging panicked")));

        self.production_transaction = false;
        let committed = self
            .session
            .as_mut()
            .expect("live batch retains the session")
            .finish_transaction(checkpoint, staged.is_ok() && !dry_run);
        self.revision = revision;
        self.transition_draft_duration = duration;
        if !committed {
            self.selection = selection;
            self.transition_selected = transition_selection;
            self.last_commit = last_commit;
            self.toast.token = toast.0;
            self.toast.message = toast.1;
            self.toast.failed = toast.2;
            self.bulk_effects = effects;
            self.bulk_transitions = transitions;

            if dry_run {
                return match staged {
                    Ok((reports, candidate_revision, candidate, _, minimum_font_size_audit)) => {
                        let counts = operation_counts(&reports);
                        let view = self
                            .session
                            .as_ref()
                            .expect("live batch retains the session")
                            .view();
                        let mut result = serde_json::to_value(view)
                            .map_err(|error| ApiError::failed(error.to_string()))?;
                        result["batchReport"] = serde_json::json!({
                            "batchId":batch_id,
                            "status":"validated",
                            "operationCount":reports.len(),
                            "operations":reports,
                            "requested":counts["requested"],
                            "changed":counts["changed"],
                            "skipped":counts["skipped"],
                            "refused":counts["refused"],
                            "minimumFontSizeAudit":minimum_font_size_audit,
                            "dryRun":true,
                            "committed":false,
                            "singleUndo":false,
                            "autosaveScheduled":false,
                            "gpuVerified":false,
                            "gpuPreflightRequired":require_gpu,
                            "candidateRevision":candidate_revision,
                            "note":"Native staged changes rolled back. GPU gate runs on commit; no rendering was performed."
                        });
                        if let Some(candidate) = candidate {
                            result["batchReport"]["candidateManifest"] = candidate;
                        }
                        compact_reply(&result)
                    }
                    Err(error) => Err(rollback_batch_error(
                        batch_id.as_deref(),
                        &error,
                        active_operation,
                        &operation_ids,
                        &clean_operations,
                        &replayed_operations,
                        &progress_reports,
                        &current_revision,
                    )),
                };
            }

            return Err(match staged {
                Err(error) => rollback_batch_error(
                    batch_id.as_deref(),
                    &error,
                    active_operation,
                    &operation_ids,
                    &clean_operations,
                    &replayed_operations,
                    &progress_reports,
                    &current_revision,
                ),
                Ok(_) => {
                    let error = refused("Batch made no net change; rolled back");
                    rollback_batch_error(
                        batch_id.as_deref(),
                        &error,
                        active_operation,
                        &operation_ids,
                        &clean_operations,
                        &replayed_operations,
                        &progress_reports,
                        &current_revision,
                    )
                }
            });
        }

        let (reports, candidate_revision, _, gpu_receipt, minimum_font_size_audit) =
            staged.expect("committed only on success");
        let counts = operation_counts(&reports);
        let mut batch_report = serde_json::json!({
            "batchId":batch_id,
            "status":"committed",
            "operationCount":reports.len(),
            "operations":reports,
            "requested":counts["requested"],
            "changed":counts["changed"],
            "skipped":counts["skipped"],
            "refused":counts["refused"],
            "minimumFontSizeAudit":minimum_font_size_audit,
            "dryRun":false,
            "committed":true,
            "singleUndo":true,
            "autosaveScheduled":true,
            "candidateRevision":candidate_revision,
            "gpuVerified":false,
            "gpuPreflightRequired":require_gpu
        });

        if let Some(receipt) = gpu_receipt.as_ref() {
            batch_report["gpuPreflight"] = receipt.clone();
        }

        // Record receipts immediately after the native transaction commits,
        // before publishing or serializing a response that the caller may miss.
        for (index, stable_id) in stable_operation_ids.iter().enumerate() {
            let Some(id) = stable_id.as_deref() else {
                continue;
            };
            if replayed_operations[index].is_some() {
                continue;
            }
            let key = receipt_key(&project_path, id);
            self.operation_receipts.insert(
                key,
                (
                    project_path.clone(),
                    operation_fingerprints[index].clone(),
                    serde_json::json!({
                        "candidateRevision":candidate_revision,
                        "action":clean_operations[index]["action"],
                        "report":reports[index]["report"],
                        "changed":reports[index]["report"]["changed"],
                        "requested":reports[index]["report"]["requested"]
                    }),
                ),
            );
        }
        if let Some(key) = batch_key {
            self.batch_receipts
                .insert(key, (project_path, batch_fingerprint, batch_report.clone()));
        }

        self.after_change();
        self.notify("Production batch committed as one undo step.", false);
        let view = self
            .session
            .as_ref()
            .expect("live batch retains the session")
            .view();
        let mut result =
            serde_json::to_value(view).map_err(|error| ApiError::failed(error.to_string()))?;
        result["batchReport"] = batch_report;
        compact_reply(&result)
    }

    pub(super) fn live_production(&mut self, spec: Value) -> Result<Reply, ApiError> {
        if spec["action"].as_str() == Some("hyperfame_sync") {
            if spec["version"].as_u64() != Some(1) || self.compound_edit_scope.is_some() {
                return Err(refused("HyperFame sync requires the main timeline and protocol v1"));
            }
            let project = serde_json::to_value(self.project()).map_err(|e| ApiError::failed(e.to_string()))?;
            if required_expected_revision(&spec)? != concat_mcp::production::revision(&project) {
                return Err(refused("Project revision changed; retry HyperFame sync"));
            }
            let path = std::path::PathBuf::from(self.session.as_ref().ok_or_else(|| refused("Project closed"))?.path());
            if path.file_name().and_then(|n| n.to_str()) != Some("Scene_Builder_Export") {
                return Err(refused("HyperFame sync only edits its exported Scene Builder project"));
            }
            let root = path.parent().ok_or_else(|| refused("Missing HyperFame source folder"))?
                .canonicalize().map_err(|e| ApiError::failed(e.to_string()))?;
            let locked: Vec<String> = self.timeline().tracks.iter().filter(|t| self.locked(&t.id))
                .map(|t| t.id.clone()).collect();
            let changed = self.session.as_mut().ok_or_else(|| refused("Project closed"))?
                .apply_hyperfame_sync(&spec, &locked, &root).map_err(|e| refused(&e))?;
            if changed { self.last_commit = None; self.caption_preview.clear(); self.after_change(); }
            let project = serde_json::to_value(self.project()).map_err(|e| ApiError::failed(e.to_string()))?;
            return Ok(Reply::Document(json!({"version":1,"committed":true,"changed":changed,
                "revision":concat_mcp::production::revision(&project)})));
        }
        if spec["action"].as_str() == Some("batch_edit") {
            return self.live_batch(&spec);
        }
        self.live_production_operation(spec, false)
    }

    fn live_production_operation(
        &mut self,
        spec: Value,
        candidate_bound: bool,
    ) -> Result<Reply, ApiError> {
        let fields = spec
            .as_object()
            .ok_or_else(|| invalid("Expected an operation object"))?;
        let action = spec["action"]
            .as_str()
            .ok_or_else(|| invalid("Missing action"))?;
        if action == "smart_template_library" {
            if self.production_transaction {
                return Err(refused("Edit template library outside timeline batches"));
            }
            if fields.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "action"
                        | "mode"
                        | "id"
                        | "name"
                        | "recipe"
                        | "favorite"
                        | "confirm"
                        | "expectedRevision"
                )
            }) {
                return Err(invalid("Unknown editing-template library field"));
            }
            self.flush_commit();
            let before = serde_json::to_value(self.project())
                .map_err(|e| ApiError::failed(e.to_string()))?;
            if spec["expectedRevision"].as_str()
                != Some(concat_mcp::production::revision(&before).as_str())
            {
                return Err(refused("Read and confirm current project revision"));
            }
            if matches!(
                spec["mode"].as_str(),
                Some("style_update" | "style_rename" | "style_delete" | "style_favorite")
            ) {
                if spec["confirm"] != true {
                    return Err(invalid("Confirm project style library change"));
                }
                if self.compound_edit_scope.is_some() {
                    return Err(refused("Exit compound editing before using project styles"));
                }
                let mode = spec["mode"].as_str().expect("validated mode");
                let id = spec["id"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing project style ID"))?;
                let style = if mode == "style_update" {
                    Some(self.capture_project_style().map_err(ApiError::failed)?)
                } else {
                    None
                };
                let mut report = concat_host::templates::styles::manage(
                    &self.host.dirs.config,
                    mode,
                    id,
                    spec["name"].as_str().unwrap_or(""),
                    style,
                    spec["favorite"].as_bool(),
                )
                .map_err(ApiError::failed)?;
                report["revision"] = serde_json::json!(concat_mcp::production::revision(&before));
                return Ok(Reply::Document(report));
            }
            if matches!(spec["mode"].as_str(), Some("style_save" | "style_apply")) {
                if spec["confirm"] != true {
                    return Err(invalid("Confirm project style action"));
                }
                if self.compound_edit_scope.is_some() {
                    return Err(refused("Exit compound editing before using project styles"));
                }
                let name = spec["name"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing project style name"))?;
                let config = &self.host.dirs.config;
                if spec["mode"] == "style_save" {
                    let style = self.capture_project_style().map_err(ApiError::failed)?;
                    concat_host::templates::styles::save(config, name, style)
                        .map_err(ApiError::failed)?;
                    return Ok(Reply::Document(
                        serde_json::json!({"name":name,"saved":true,"projectChanged":false,"revision":concat_mcp::production::revision(&before)}),
                    ));
                }
                let style =
                    concat_host::templates::styles::load(config, name).map_err(ApiError::failed)?;
                let locked: Vec<String> = self
                    .timeline()
                    .tracks
                    .iter()
                    .filter(|t| self.locked(&t.id))
                    .map(|t| t.id.clone())
                    .collect();
                let mut plan = concat_api::native_production::project_style_plan(
                    &style,
                    self.project(),
                    &locked,
                )
                .map_err(ApiError::failed)?;
                let path = self
                    .session
                    .as_ref()
                    .ok_or_else(|| refused("No project is open"))?
                    .path();
                concat_host::templates::styles::resolve_adaptive(
                    self.project(),
                    std::path::Path::new(path),
                    None,
                    &mut plan,
                )
                .map_err(ApiError::failed)?;
                let (targets, skipped) = (plan.targets, plan.skipped);
                self.apply_result(Command::Batch {
                    commands: plan.commands,
                })
                .map_err(ApiError::failed)?;
                let restored = plan.authoring.is_some();
                self.restore_project_style_authoring(plan.authoring);
                let after = serde_json::to_value(self.project())
                    .map_err(|e| ApiError::failed(e.to_string()))?;
                return Ok(Reply::Document(
                    serde_json::json!({"name":name,"targets":targets,"skipped":skipped,"authoringDraftsRestored":restored,"revision":concat_mcp::production::revision(&after),"projectChanged":before!=after}),
                ));
            }
            return concat_mcp::production::smart_templates::edit(&self.host.dirs.config, &spec)
                .map(Reply::Document);
        }
        if action == "caption_preset_library" {
            if self.production_transaction {
                return Err(refused("Edit preset library outside production batches"));
            }
            if fields.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "action"
                        | "mode"
                        | "id"
                        | "name"
                        | "sourceClipId"
                        | "clipIds"
                        | "wordGroup"
                        | "confirm"
                        | "expectedRevision"
                )
            }) {
                return Err(invalid("Unknown caption preset library field"));
            }
            if spec["confirm"] != true {
                return Err(invalid("Confirm caption preset library action"));
            }
            self.flush_commit();
            let before = serde_json::to_value(self.project())
                .map_err(|e| ApiError::failed(e.to_string()))?;
            if spec["expectedRevision"].as_str()
                != Some(concat_mcp::production::revision(&before).as_str())
            {
                return Err(refused("Read and confirm current project revision"));
            }
            if spec["mode"] == "apply" {
                if concat_api::caption_presets::pending_gpu_request(self.project()) {
                    return Err(refused(
                        "Finish or clear the pending GPU caption request before applying a custom look",
                    ));
                }
                let id = spec["id"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing preset ID"))?;
                let preset = concat_api::caption_presets::get(&self.host.dirs.config, id)?;
                let mut ids = std::collections::HashSet::new();
                let mut commands = Vec::new();
                for value in spec["clipIds"]
                    .as_array()
                    .filter(|a| !a.is_empty() && a.len() <= concat_mcp::production::MAX_BULK_CLIPS)
                    .ok_or_else(|| invalid("Specify caption clip IDs"))?
                {
                    let id = value
                        .as_str()
                        .ok_or_else(|| invalid("Invalid caption ID"))?;
                    if !ids.insert(id) {
                        return Err(invalid("Duplicate caption target"));
                    }
                    let clip = self
                        .clip(id)
                        .filter(|c| {
                            !self.locked(&c.track_id)
                                && self
                                    .timeline()
                                    .track(&c.track_id)
                                    .is_some_and(|t| t.visible)
                        })
                        .ok_or_else(|| refused("Caption target missing, hidden or locked"))?;
                    commands.extend(preset.commands(clip)?);
                    if commands.len() > 2048 {
                        return Err(invalid("Split caption batch into smaller groups"));
                    }
                }
                let scope: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
                if let Some(regroup) = preset.regroup_command(self.project(), &scope)? {
                    commands.push(regroup);
                }
                self.apply_result(Command::Batch { commands })
                    .map_err(ApiError::failed)?;
                return Ok(Reply::Document(
                    serde_json::json!({"applied":ids.len(),"presetId":preset.id,"revision":concat_mcp::production::revision(&serde_json::to_value(self.project()).map_err(|e|ApiError::failed(e.to_string()))?)}),
                ));
            }
            let source = spec["sourceClipId"].as_str().and_then(|id| self.clip(id));
            let result = concat_api::caption_presets::edit(&self.host.dirs.config, &spec, source)?;
            self.reload_custom_caption_presets();
            return Ok(Reply::Document(result));
        }
        if action == "overlay_preset_library" {
            if self.production_transaction {
                return Err(refused("Edit overlay library outside production batches"));
            }
            if fields.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "action"
                        | "mode"
                        | "id"
                        | "name"
                        | "groupId"
                        | "typography"
                        | "favorite"
                        | "tags"
                        | "assetId"
                        | "confirm"
                        | "expectedRevision"
                )
            }) {
                return Err(invalid("Unknown overlay library field"));
            }
            if spec["confirm"] != true {
                return Err(invalid("Confirm overlay library change"));
            }
            self.flush_commit();
            let before = serde_json::to_value(self.project())
                .map_err(|e| ApiError::failed(e.to_string()))?;
            if spec["expectedRevision"].as_str()
                != Some(concat_mcp::production::revision(&before).as_str())
            {
                return Err(refused("Read and confirm current project revision"));
            }
            let recipe = if matches!(spec["mode"].as_str(), Some("save" | "update")) {
                let group = spec["groupId"]
                    .as_str()
                    .ok_or_else(|| invalid("Specify an overlay group ID"))?;
                let typography = spec["typography"] == true;
                let grouped =
                    !typography
                        || !self.timeline().clips.iter().any(|c| {
                            c.id == group && concat_project::drag_edit::group_of(c).is_none()
                        });
                if self
                    .timeline()
                    .clips
                    .iter()
                    .filter(|c| {
                        if grouped {
                            concat_project::drag_edit::group_of(c) == Some(group)
                        } else {
                            c.id == group
                        }
                    })
                    .any(|c| {
                        self.locked(&c.track_id)
                            || !self
                                .timeline()
                                .track(&c.track_id)
                                .is_some_and(|t| t.visible)
                    })
                {
                    return Err(refused("Overlay group contains hidden or locked clips"));
                }
                let mut recipe = if typography {
                    concat_api::native_production::typography_snapshot(
                        self.project(),
                        group,
                        grouped,
                        &self.host.dirs.config,
                    )?
                } else {
                    concat_api::native_production::overlay_snapshot(
                        self.project(),
                        group,
                        &self.host.dirs.config,
                    )?
                };
                if spec["mode"] == "update" {
                    concat_mcp::production::overlay_library::remap_update_slots(
                        &self.host.dirs.config,
                        self.project(),
                        group,
                        grouped,
                        typography,
                        spec["id"].as_str().unwrap_or(""),
                        &mut recipe,
                    )?;
                }
                if typography && spec["mode"] == "save" {
                    recipe["typographyOnly"] = serde_json::json!(true);
                }
                Some(recipe)
            } else {
                None
            };
            let result = concat_mcp::production::overlay_library::edit(
                &self.host.dirs.config,
                &spec,
                recipe,
            )?;
            let lib = concat_mcp::production::overlay_library::load(&self.host.dirs.config)?;
            self.prefs.overlay_presets = lib.templates;
            self.prefs.overlay_favourites = lib.favourites;
            return Ok(Reply::Document(result));
        }
        if action == "overlay_gradient_edit" {
            if self.production_transaction {
                return Err(refused("Edit gradient outside timeline batches"));
            }
            if fields.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "action" | "clipId" | "gradient" | "confirm" | "expectedRevision"
                )
            }) {
                return Err(invalid("Unknown gradient edit field"));
            }
            if spec["confirm"] != true {
                return Err(invalid("Confirm gradient edit"));
            }
            self.flush_commit();
            let before = serde_json::to_value(self.project())
                .map_err(|e| ApiError::failed(e.to_string()))?;
            if spec["expectedRevision"].as_str()
                != Some(concat_mcp::production::revision(&before).as_str())
            {
                return Err(refused("Read and confirm current project revision"));
            }
            let id = spec["clipId"]
                .as_str()
                .ok_or_else(|| invalid("Missing overlay clip ID"))?;
            self.replace_overlay_gradient(id, &spec["gradient"])
                .map_err(ApiError::failed)?;
            return Ok(Reply::Document(
                serde_json::json!({"clipId":id,"gradient":spec["gradient"],"revision":concat_mcp::production::revision(&serde_json::to_value(self.project()).map_err(|e|ApiError::failed(e.to_string()))?)}),
            ));
        }
        if action == "overlay_asset_prepare" {
            if self.production_transaction {
                return Err(refused("Prepare overlay assets outside timeline batches"));
            }
            if fields.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "action" | "id" | "gradient" | "name" | "confirm" | "expectedRevision"
                )
            }) {
                return Err(invalid("Unknown PNG preparation field"));
            }
            if let Some(expected) = spec.get("expectedRevision") {
                let before = serde_json::to_value(self.project())
                    .map_err(|e| ApiError::failed(e.to_string()))?;
                if expected.as_str() != Some(concat_mcp::production::revision(&before).as_str()) {
                    return Err(refused("Project revision changed"));
                }
            }
            let session = self
                .session
                .as_ref()
                .ok_or_else(|| refused("Project closed"))?;
            return concat_api::native_production::prepare_overlay_asset(
                &self.host.dirs.config,
                std::path::Path::new(session.path()),
                &spec,
            )
            .map(Reply::Document);
        }
        if action == "sfx_library" {
            if self.production_transaction {
                return Err(refused(
                    "Prepare local sounds outside timeline batch transactions",
                ));
            }
            if fields.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "action" | "mode" | "id" | "favorite" | "confirm" | "expectedRevision"
                )
            }) {
                return Err(invalid("Unknown SFX library field"));
            }
            if let Some(expected) = spec.get("expectedRevision") {
                let before = serde_json::to_value(self.project())
                    .map_err(|e| ApiError::failed(e.to_string()))?;
                if expected.as_str() != Some(concat_mcp::production::revision(&before).as_str()) {
                    return Err(refused("Project revision changed"));
                }
            }
            return concat_api::sfx::edit_library(&self.host.dirs.config, &spec)
                .map(Reply::Document);
        }
        if action == "narration_import" {
            if fields.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "action"
                        | "sourceClipId"
                        | "confirmImport"
                        | "filename"
                        | "applyCaptions"
                        | "presetId"
                )
            }) {
                return Err(invalid("Unknown narration import field"));
            }
            if spec["confirmImport"].as_bool() != Some(true) {
                return Err(refused(
                    "Explicit local transcript import approval required",
                ));
            }
            let source = spec["sourceClipId"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .ok_or_else(|| invalid("Specify sourceClipId"))?;
            let filename = match spec.get("filename") {
                Some(v) => Some(v.as_str().ok_or_else(|| invalid("Invalid filename"))?),
                None => None,
            };
            let mut pane = std::mem::take(&mut self.captions);
            let apply = spec["applyCaptions"].as_bool().unwrap_or(false);
            let preset = spec["presetId"].as_str();
            let result = pane
                .narration_import(self, source, filename)
                .and_then(|mut imported| {
                    if apply {
                        pane.apply_imported_captions(self, source, preset)?;
                        imported["captionsApplied"] = serde_json::json!(true);
                    }
                    Ok(imported)
                });
            self.captions = pane;
            return result.map(Reply::Document).map_err(ApiError::failed);
        }
        if action == "narration_export" {
            if fields
                .keys()
                .any(|k| !matches!(k.as_str(), "action" | "sourceClipId" | "confirmExport"))
            {
                return Err(invalid("Unknown narration export field"));
            }
            if spec["confirmExport"].as_bool() != Some(true) {
                return Err(refused(
                    "Explicit local transcript export approval required",
                ));
            }
            let source = spec["sourceClipId"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .ok_or_else(|| invalid("Specify sourceClipId"))?;
            return self
                .captions
                .narration_export(self, source)
                .map(Reply::Document)
                .map_err(ApiError::failed);
        }
        if action == "narration_sections" {
            if fields.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "action" | "mode" | "confirmUpload" | "expectedRevision"
                )
            }) {
                return Err(invalid("Unknown section-caption field"));
            }
            if spec["confirmUpload"] != true {
                return Err(refused(
                    "Approve Groq upload when matching section transcripts are unavailable",
                ));
            }
            if let Some(expected) = spec.get("expectedRevision") {
                let before = serde_json::to_value(self.project())
                    .map_err(|e| ApiError::failed(e.to_string()))?;
                if expected.as_str() != Some(concat_mcp::production::revision(&before).as_str()) {
                    return Err(refused("Project revision changed; inspect again"));
                }
            }
            let retry = match spec["mode"].as_str().unwrap_or("generate") {
                "generate" => false,
                "retry_failed" => true,
                _ => return Err(invalid("Invalid section-caption mode")),
            };
            let mut pane = std::mem::take(&mut self.captions);
            let result = pane.start_section_captions(self, retry);
            self.captions = pane;
            result.map_err(ApiError::failed)?;
            return Ok(Reply::Document(self.captions.narration_status(self)));
        }
        if matches!(action, "narration_transcribe" | "narration_cancel") {
            let allowed: &[&str] = if action == "narration_transcribe" {
                &[
                    "action",
                    "sourceClipId",
                    "confirmUpload",
                    "applyCaptions",
                    "expectedRevision",
                ]
            } else {
                &["action"]
            };
            if fields.keys().any(|k| !allowed.contains(&k.as_str())) {
                return Err(invalid("Unknown narration operation field"));
            }
            if action == "narration_cancel" {
                if !self.captions.caption_batch_busy() {
                    return Err(refused("No active Groq narration job"));
                }
                self.captions.cancel_groq(&self.host.transcriber);
                return Ok(Reply::Document(self.captions.narration_status(self)));
            }
            if spec["confirmUpload"].as_bool() != Some(true) {
                return Err(refused("Explicit Groq audio upload approval is required"));
            }
            if let Some(expected) = spec.get("expectedRevision") {
                let before = serde_json::to_value(self.project())
                    .map_err(|e| ApiError::failed(e.to_string()))?;
                if expected.as_str() != Some(concat_mcp::production::revision(&before).as_str()) {
                    return Err(refused("Project revision changed; inspect again"));
                }
            }
            let source = spec["sourceClipId"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .ok_or_else(|| invalid("Specify the exact narration sourceClipId"))?;
            let apply = match spec.get("applyCaptions") {
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| invalid("Invalid applyCaptions"))?,
                None => false,
            };
            let mut pane = std::mem::take(&mut self.captions);
            let result = pane.start_groq(self, Some(source.to_owned()), apply);
            self.captions = pane;
            result.map_err(ApiError::failed)?;
            return Ok(Reply::Document(self.captions.narration_status(self)));
        }
        let allowed: &[&str] = match action {
            "bulk_animation" => &[
                "action",
                "clipIds",
                "target",
                "mode",
                "presetIndex",
                "settings",
                "durationSeconds",
            ],
            "bulk_transition" => &[
                "action",
                "clipIds",
                "target",
                "mode",
                "presetId",
                "duration",
                "settings",
                "intensity",
            ],
            "bulk_effects" => &[
                "action", "clipIds", "target", "mode", "presetId", "settings",
            ],
            "bulk_canvas" => &[
                "action",
                "clipIds",
                "target",
                "mode",
                "presetNumber",
                "settings",
            ],
            "bulk_adjustment" => &["action", "clipIds", "target", "mode", "settings"],
            "caption_configure" => &[
                "action",
                "presetId",
                "fontSizePx",
                "wordGroup",
                "lineSpacing",
                "maxLines",
                "wordSpacingPx",
            ],
            "c_builder_plan" => &["action", "profile"],
            _ => return Err(invalid("Unknown production action")),
        };
        if fields
            .keys()
            .any(|key| key != "expectedRevision" && !allowed.contains(&key.as_str()))
        {
            return Err(invalid("Unknown operation field"));
        }
        let before =
            serde_json::to_value(self.project()).map_err(|e| ApiError::failed(e.to_string()))?;
        let revision_required = requires_live_revision(action);
        let expected = spec.get("expectedRevision").and_then(Value::as_str);
        if revision_required && expected.is_none() {
            return Err(refused(
                "expectedRevision is required for every Live bulk commit; inspect the current project before editing",
            ));
        }
        if let Some(expected) = expected {
            if expected != concat_mcp::production::revision(&before) {
                return Err(refused("Project revision changed; inspect and plan again"));
            }
        }
        // Both explicit seconds and independent IN/OUT use the same native
        // composer as saved sessions. A direct Live call needs a compact
        // project response, whereas a transaction needs only its report.
        if action == "bulk_animation" {
            let mode = spec["mode"]
                .as_str()
                .ok_or_else(|| invalid("Missing animation mode"))?;
            validate_mode_fields(action, mode, &spec)?;
            let prefs = serde_json::json!({"physicsMotionFavourites":&self.prefs.physics_motion_favourites,"animationPresetSettings":&self.prefs.animation_preset_settings,"animationPresetDefaults":&self.prefs.animation_preset_defaults});
            let reply = concat_api::native_production::NativeEditor::saved_preset_operation(
                self,
                &spec,
                &prefs,
                std::path::Path::new(""),
                &[],
            )?;
            if self.production_transaction {
                return Ok(reply);
            }
            let Reply::Document(report) = reply else {
                return Err(invalid("Missing animation report"));
            };
            if report["productionReport"]["changed"].as_u64().unwrap_or(0) == 0 {
                return Err(refused("No eligible animation change"));
            }
            let session = self
                .session
                .as_ref()
                .ok_or_else(|| refused("Project closed"))?;
            let mut view = serde_json::to_value(session.view())
                .map_err(|e| ApiError::failed(e.to_string()))?;
            view["productionReport"] = report["productionReport"].clone();
            return compact_reply(&view);
        }
        let mut report_targets = Vec::new();
        if action == "c_builder_plan" {
            let profile = spec
                .get("profile")
                .filter(|v| v.is_object())
                .ok_or_else(|| invalid("Supply the complete native planning profile"))?
                .clone();
            let view = self
                .apply_result(Command::SetPlanningProfile { profile })
                .map_err(ApiError::failed)?;
            let result = serde_json::to_value(view).map_err(|e| ApiError::failed(e.to_string()))?;
            return compact_reply(&result);
        }
        if action == "caption_configure" {
            let preset = spec["presetId"]
                .as_str()
                .filter(|p| p.starts_with("cuda-caption."))
                .ok_or_else(|| invalid("Supply a CUDA caption preset ID"))?;
            if self.compound_view_bounds().is_some() {
                return Err(refused(
                    "Return to the main timeline before configuring captions",
                ));
            }
            let commands = {
                let editable = self
                    .timeline()
                    .tracks
                    .iter()
                    .filter(|t| t.visible && !self.locked(&t.id))
                    .map(|t| t.id.as_str())
                    .collect::<std::collections::HashSet<_>>();
                concat_api::caption_presets::builtin_caption_commands_with_options(
                    self.project(),
                    preset,
                    &editable,
                    &spec,
                )?
            };
            if commands.len() > 2048 {
                return Err(invalid(
                    "Caption configuration exceeds bounded native workload",
                ));
            }
            self.apply_result(Command::Batch { commands })
                .map_err(ApiError::failed)?;
        } else {
            let targets = {
                let timeline = self.timeline();
                let editable = timeline
                    .tracks
                    .iter()
                    .filter(|t| t.visible && !self.locked(&t.id))
                    .map(|t| t.id.as_str())
                    .collect::<std::collections::HashSet<_>>();
                resolve_native_targets(timeline, &self.selection, &editable, &spec)?
            };
            report_targets = targets.clone();
            let mode = spec["mode"]
                .as_str()
                .ok_or_else(|| invalid("Missing mode"))?;
            validate_mode_fields(action, mode, &spec)?;
            let number = spec["presetNumber"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok());
            let preset = spec["presetId"].as_str();
            let duration = match spec.get("duration") {
                None => 0.9,
                Some(v) => v
                    .as_f64()
                    .ok_or_else(|| invalid("Duration must be a number"))?,
            };
            match action {
                "bulk_transition" if mode == "remove" => {}
                "bulk_transition"
                    if matches!(mode, "random" | "favorites")
                        && (0.1..=10.0).contains(&duration) => {}
                "bulk_transition"
                    if mode == "apply"
                        && preset.is_some_and(|id| !id.is_empty())
                        && (0.1..=10.0).contains(&duration) => {}
                "bulk_effects"
                    if matches!(mode, "random" | "remove" | "remove_particles")
                        && preset.is_none() => {}
                "bulk_effects"
                    if mode == "particle"
                        && preset
                            .and_then(super::particle_bulk::particle_preset_index)
                            .is_some() => {}
                "bulk_effects"
                    if matches!(mode, "apply" | "remove_preset")
                        && preset.is_some_and(|id| !id.is_empty()) => {}
                "bulk_canvas" if mode == "remove" && spec.get("settings").is_none() => {}
                "bulk_adjustment" if matches!(mode, "set" | "canvas" | "fit" | "fill") => {}
                "bulk_canvas"
                    if mode == "apply"
                        && number.is_some_and(|n| {
                            concat_project::canvas_preset::ACTIVE_PRESETS.contains(&n)
                        }) => {}
                _ => return Err(invalid("Unsupported mode or preset")),
            }
            let adjustment = if action == "bulk_adjustment" {
                match mode {
                    "set" | "canvas" => {
                        let settings = spec
                            .get("settings")
                            .and_then(Value::as_object)
                            .filter(|o| !o.is_empty() && o.values().all(|v| !v.is_null()))
                            .ok_or_else(|| {
                                invalid("Supply nonempty adjustment settings without null values")
                            })?;
                        let parsed: super::bulk_presets::ScopedAdjustment =
                            serde_json::from_value(Value::Object(settings.clone()))
                                .map_err(|e| invalid(&format!("Invalid adjustment: {e}")))?;
                        if !parsed.valid(mode == "canvas") {
                            return Err(invalid("Adjustment fields incompatible or out of range"));
                        }
                        Some(parsed)
                    }
                    _ if spec.get("settings").is_none() => None,
                    _ => return Err(invalid("Fit/Fill do not accept settings")),
                }
            } else {
                None
            };
            if action == "bulk_effects" && matches!(mode, "apply" | "particle" | "remove_preset") {
                let id = preset.expect("validated effect ID");
                let remove = mode == "remove_preset";
                // Removing an existing obsolete effect is safe; applying requires a supported package.
                let overrides = if remove {
                    std::collections::BTreeMap::new()
                } else {
                    effect_overrides(id, spec.get("settings"))?
                };
                let base = if remove {
                    AppliedFilter::new(id)
                } else {
                    self.effect_application(id)
                };
                if !remove {
                    let mut candidate = base.clone();
                    candidate.params.extend(overrides.clone());
                    if !concat_project::particle_validation::valid(&candidate) {
                        return Err(invalid(
                            "Particle parameters violate native worker constraints",
                        ));
                    }
                }
                let targets: std::collections::HashSet<_> =
                    targets.iter().map(String::as_str).collect();
                let seed = if candidate_bound {
                    candidate_effect_seed(&before, &spec)
                } else {
                    crate::c_builder::random_seed()
                };
                let commands: Vec<_> = self
                    .timeline()
                    .clips
                    .iter()
                    .filter(|c| targets.contains(c.id.as_str()))
                    .filter_map(|c| {
                        let draw =
                            c.id.bytes()
                                .fold(seed, |s, b| s.wrapping_mul(0x100000001b3) ^ u64::from(b));
                        effect_chain_edit(&c.video_effects, &base, &overrides, remove, draw).map(
                            |effects| Command::UpdateClip {
                                clip_id: c.id.clone(),
                                patch: ClipPatch {
                                    video_effects: Some(effects),
                                    ..Default::default()
                                },
                            },
                        )
                    })
                    .collect();
                if commands.is_empty() {
                    return Err(refused(
                        "No eligible effect changes; existing values or authored parameter keys protected",
                    ));
                }
                let view = self
                    .apply_result(Command::Batch { commands })
                    .map_err(ApiError::failed)?;
                let result =
                    serde_json::to_value(view).map_err(|e| ApiError::failed(e.to_string()))?;
                if before == result["project"] {
                    return Err(refused("No effect project change"));
                }
                return reported_view(
                    &before,
                    result,
                    &report_targets,
                    self.production_transaction,
                );
            }
            if action == "bulk_canvas" && mode == "apply" {
                let config = canvas_override(number.unwrap_or_default(), spec.get("settings"))?;
                let locked_tracks = self
                    .timeline()
                    .tracks
                    .iter()
                    .filter(|t| self.locked(&t.id))
                    .map(|t| t.id.clone())
                    .collect();
                let view = self
                    .apply_result(Command::ApplyCanvasPreset {
                        config,
                        targets,
                        locked_tracks,
                    })
                    .map_err(ApiError::failed)?;
                let result =
                    serde_json::to_value(view).map_err(|e| ApiError::failed(e.to_string()))?;
                if before == result["project"] {
                    return Err(refused(
                        "No Canvas project change; inspect eligibility and existing settings",
                    ));
                }
                return reported_view(
                    &before,
                    result,
                    &report_targets,
                    self.production_transaction,
                );
            }
            let transition_controls = if action == "bulk_transition"
                && mode == "apply"
                && (spec.get("settings").is_some() || spec.get("intensity").is_some())
            {
                Some(concat_api::native_production::transition_overrides(
                    preset.expect("validated transition ID"),
                    spec.get("settings"),
                    spec.get("intensity"),
                )?)
            } else {
                None
            };
            let selection = std::mem::replace(&mut self.selection, targets);
            let transition_selection = self.transition_selected.take();
            let old_duration = self.transition_draft_duration;
            match (action, mode) {
                ("bulk_transition", "remove") => self.clear_transitions_scoped(true, true, true),
                ("bulk_transition", "apply") => {
                    self.transition_draft_duration = duration;
                    if let Some((intensity, params)) = transition_controls {
                        self.apply_transition_scoped_with_controls(
                            preset.unwrap_or_default(),
                            true,
                            true,
                            true,
                            intensity,
                            &params,
                        );
                    } else {
                        self.apply_transition_scoped(preset.unwrap_or_default(), true, true, true);
                    }
                }
                ("bulk_transition", "random") => {
                    if spec.get("duration").is_some() {
                        self.transition_draft_duration = duration;
                    }
                    self.apply_random_gpu_transitions(true, true, true, false);
                }
                ("bulk_transition", "favorites") => {
                    if spec.get("duration").is_some() {
                        self.transition_draft_duration = duration;
                    }
                    self.apply_random_gpu_transitions(true, true, true, true);
                }
                ("bulk_effects", "random") => {
                    self.apply_random_gpu_effects_scoped(true, true, true)
                }
                ("bulk_effects", "remove") => self.clear_visual_effects_scoped(true, true, true),
                ("bulk_effects", "remove_particles") => self.clear_particles_selected(),
                ("bulk_canvas", "remove") => self.clear_canvas_presets(true, true, true, true),
                ("bulk_adjustment", "set" | "canvas") => self.apply_scoped_adjustment(
                    adjustment.as_ref().expect("validated adjustment"),
                    mode == "canvas",
                ),
                ("bulk_adjustment", "fit" | "fill") => self.apply_bulk_gpu_transform(
                    if mode == "fit" { 4 } else { 5 },
                    true,
                    true,
                    true,
                    true,
                    1.0,
                    0.0,
                    0.0,
                    0.0,
                ),
                _ => unreachable!("validated operation"),
            }
            self.transition_draft_duration = old_duration;
            let surviving = self
                .timeline()
                .clips
                .iter()
                .map(|clip| clip.id.as_str())
                .collect::<std::collections::HashSet<_>>();
            let restored = selection
                .into_iter()
                .filter(|id| surviving.contains(id.as_str()))
                .collect();
            self.selection = restored;
            self.transition_selected = transition_selection.filter(|id| {
                self.clip(id)
                    .is_some_and(|clip| clip.transition_in.is_some())
                    || self.parent_transition_for_surface(id).is_some()
            });
        }
        let session = self
            .session
            .as_ref()
            .ok_or_else(|| refused("Project closed"))?;
        let result =
            serde_json::to_value(session.view()).map_err(|e| ApiError::failed(e.to_string()))?;
        if before == result["project"] {
            return Err(refused(
                "No project change; check native eligibility, existing settings or Concat notification",
            ));
        }
        if report_targets.is_empty() {
            compact_reply(&result)
        } else {
            reported_view(
                &before,
                result,
                &report_targets,
                self.production_transaction,
            )
        }
    }
}

#[cfg(test)]
mod production_report_tests {
    use super::*;
    #[test]
    fn candidate_bound_particle_seed_is_repeatable_and_random_modes_are_refused() {
        let before = serde_json::json!({"timelines":[]});
        let op = serde_json::json!({"action":"bulk_effects","mode":"particle","presetId":"concat.particles-rain","clipIds":["a"]});
        let seed = candidate_effect_seed(&before, &op);
        assert_eq!(seed, candidate_effect_seed(&before, &op));
        assert!(candidate_replay_mode(&op));
        let rain = AppliedFilter::new("concat.particles-rain");
        let one = effect_chain_edit(&[], &rain, &Default::default(), false, seed).unwrap();
        let two = effect_chain_edit(
            &[],
            &rain,
            &Default::default(),
            false,
            candidate_effect_seed(&before, &op),
        )
        .unwrap();
        assert_eq!(one, two);
        for mode in ["random", "favorites", "canvas_random", "canvas_favorites"] {
            assert!(!candidate_replay_mode(&serde_json::json!({"mode":mode})));
        }
    }

    #[test]
    fn effect_chain_edits_preserve_other_effects_and_authored_keys() {
        let contrast = AppliedFilter::new("concat.contrast");
        let mut exposure = AppliedFilter::new("concat.exposure");
        exposure.params.insert("stops".into(), 0.5);
        let chain = vec![contrast.clone(), exposure.clone()];
        let overrides = std::collections::BTreeMap::from([("stops".into(), 1.0)]);
        let changed = effect_chain_edit(&chain, &exposure, &overrides, false, 0).unwrap();
        assert_eq!(changed[0], contrast);
        assert_eq!(changed[1].params["stops"], 1.0);
        assert_eq!(
            effect_chain_edit(&changed, &exposure, &Default::default(), true, 0).unwrap(),
            vec![contrast.clone()]
        );
        exposure.keys.insert(
            "stops".into(),
            vec![model::ParamKey {
                at: 0.0,
                value: 0.5,
                ease: model::KeyEase::LINEAR,
            }],
        );
        let keyed = vec![contrast, exposure.clone()];
        assert!(effect_chain_edit(&keyed, &exposure, &overrides, false, 0).is_none());
        assert!(effect_chain_edit(&keyed, &exposure, &Default::default(), true, 0).is_none());
        let snow = AppliedFilter::new("concat.particles-snow");
        let rain = AppliedFilter::new("concat.particles-rain");
        let updated = effect_chain_edit(&[snow], &rain, &Default::default(), false, 42).unwrap();
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].id, "concat.particles-rain");
        assert_eq!(updated[0].params["seed"], 42.0);
    }
    #[test]
    fn catalogue_search_and_pagination_are_bounded() {
        let entries = vec![
            serde_json::json!({"id":"motion.push-in","name":"Push In"}),
            serde_json::json!({"id":"motion.push-out","name":"Push Out"}),
            serde_json::json!({"id":"motion.fade","name":"Fade"}),
        ];
        let page = catalogue_page(
            entries.clone(),
            &serde_json::json!({"family":"animation","query":"PUSH","limit":1}),
        )
        .unwrap();
        assert_eq!(page["total"], 2);
        assert_eq!(page["entries"][0]["id"], "motion.push-in");
        assert_eq!(page["nextOffset"], 1);
        let page = catalogue_page(
            entries.clone(),
            &serde_json::json!({"family":"animation","query":"push","offset":1,"limit":1}),
        )
        .unwrap();
        assert_eq!(page["entries"][0]["id"], "motion.push-out");
        assert!(page["nextOffset"].is_null());
        assert!(catalogue_page(entries, &serde_json::json!({"limit":101})).is_err());
        let tagged = vec![
            serde_json::json!({"id":"png:torn-paper","name":"Torn paper","family":"overlay-asset","category":"Paper","tags":["documentary","paper"]}),
        ];
        let page = catalogue_page(
            tagged,
            &serde_json::json!({"family":"overlay-asset","query":"documentary"}),
        )
        .unwrap();
        assert_eq!(page["total"], 1);
        assert_eq!(page["entries"][0]["id"], "png:torn-paper");
    }
    #[test]
    fn native_scope_matches_timeline_order_and_protects_nonoriginals() {
        let mut timeline = model::Project::new().active().clone();
        for (id, track, kind, start) in [
            ("b", "T1", model::ClipKind::Video, 4.0),
            ("a", "T1", model::ClipKind::Image, 0.0),
            ("g", "T1", model::ClipKind::Image, 1.0),
            ("hidden", "T2", model::ClipKind::Image, 0.0),
            ("audio", "T1", model::ClipKind::Audio, 0.0),
        ] {
            let mut clip = model::Clip::blank(id.to_owned(), track, kind, id, start, 2.0);
            if id == "g" {
                clip.extra
                    .insert("canvasOwner".into(), serde_json::json!("a"));
            }
            timeline.clips.push(std::sync::Arc::new(clip));
        }
        let editable = ["T1"].into_iter().collect();
        let selection = vec!["b".to_owned(), "g".to_owned()];
        let get = |spec| resolve_native_targets(&timeline, &selection, &editable, &spec);
        assert_eq!(
            get(serde_json::json!({"target":{"kind":"both"}})).unwrap(),
            vec!["a", "b"]
        );
        assert_eq!(
            get(serde_json::json!({"target":{"selectedOnly":true}})).unwrap(),
            vec!["b"]
        );
        assert_eq!(
            get(serde_json::json!({"target":{"kind":"both","start":2,"end":5}})).unwrap(),
            vec!["b"]
        );
        assert_eq!(
            get(serde_json::json!({"clipIds":["b","a"]})).unwrap(),
            vec!["b", "a"]
        );
        for spec in [
            serde_json::json!({"clipIds":["g"]}),
            serde_json::json!({"clipIds":["hidden"]}),
            serde_json::json!({"clipIds":["a","a"]}),
            serde_json::json!({"target":{"selectedOnly":false}}),
        ] {
            assert!(get(spec).is_err());
        }
    }

    #[test]
    fn incompatible_mode_fields_fail_closed() {
        for (action, mode, spec) in [
            (
                "bulk_animation",
                "random",
                serde_json::json!({"presetIndex":9}),
            ),
            (
                "bulk_animation",
                "remove",
                serde_json::json!({"settings":{"strength":1.0}}),
            ),
            (
                "bulk_transition",
                "favorites",
                serde_json::json!({"presetId":"cross-fade"}),
            ),
            (
                "bulk_transition",
                "remove",
                serde_json::json!({"duration":0.9}),
            ),
            (
                "bulk_transition",
                "random",
                serde_json::json!({"settings":{"speed":2}}),
            ),
            (
                "bulk_transition",
                "remove",
                serde_json::json!({"intensity":0.5}),
            ),
            (
                "bulk_effects",
                "random",
                serde_json::json!({"presetId":null}),
            ),
            (
                "bulk_canvas",
                "remove",
                serde_json::json!({"presetNumber":1}),
            ),
            (
                "bulk_adjustment",
                "fit",
                serde_json::json!({"settings":{"scale":2}}),
            ),
        ] {
            assert!(validate_mode_fields(action, mode, &spec).is_err());
        }
        assert!(
            validate_mode_fields(
                "bulk_transition",
                "random",
                &serde_json::json!({"duration":1.2})
            )
            .is_ok()
        );
        assert!(
            validate_mode_fields(
                "bulk_canvas",
                "apply",
                &serde_json::json!({"presetNumber":1,"settings":{"radius":0.02}})
            )
            .is_ok()
        );
        assert!(
            validate_mode_fields("bulk_audio", "gain", &serde_json::json!({"volume":1.5})).is_ok()
        );
        assert!(
            validate_mode_fields(
                "bulk_audio",
                "keyframes",
                &serde_json::json!({"keys":[{"at":0.0,"value":0.0}]})
            )
            .is_ok()
        );
        assert!(
            validate_mode_fields(
                "bulk_audio",
                "fade_in",
                &serde_json::json!({"durationSeconds":0.4})
            )
            .is_ok()
        );
        assert!(
            validate_mode_fields(
                "bulk_audio",
                "gain",
                &serde_json::json!({"volume":1.0,"keys":[{"at":0.0,"value":1.0}]})
            )
            .is_err()
        );
        assert!(
            validate_mode_fields(
                "bulk_audio",
                "fade_out",
                &serde_json::json!({"durationSeconds":0.2,"volume":1.0})
            )
            .is_err()
        );
    }

    #[test]
    fn advanced_settings_preserve_unset_values_and_reject_wrong_family() {
        let defaults = concat_project::animation_settings::Settings::default();
        let basic = animation_override(
            defaults.clone(),
            &serde_json::json!({"strength":1.5,"duration":0.4,"auto_fit":false}),
            false,
        )
        .unwrap();
        assert_eq!(basic.physics.duration, 0.4);
        assert_eq!(basic.physics.speed, defaults.physics.speed);
        assert!(!basic.canvas.auto_fit);
        let canvas = animation_override(defaults.clone(), &serde_json::json!({"duration_seconds":4.0,"auto_fit":false,"corners":0.1,"start_anchor":[-0.3,0.3]}), true).unwrap();
        assert_eq!(canvas.canvas.duration_seconds, 4.0);
        assert_eq!(canvas.corners, 0.1);
        assert_eq!(canvas.canvas.start_anchor, Some([-0.3, 0.3]));
        for (overrides, family) in [
            (serde_json::json!({"duration":4.0}), false),
            (serde_json::json!({"duration":0.5}), true),
            (serde_json::json!({"corners":0.5}), true),
            (serde_json::json!({"auto_fit":"false"}), false),
            (serde_json::json!({"unknown":1}), true),
        ] {
            assert!(animation_override(defaults.clone(), &overrides, family).is_err());
        }
    }

    #[test]
    fn custom_canvas_settings_are_scoped_and_validated() {
        use concat_project::canvas_preset::{ACTIVE_PRESETS, Config};
        let number = ACTIVE_PRESETS[0];
        let base = Config::editor_default(number).unwrap();
        let custom = canvas_override(number, Some(&serde_json::json!({"background":"color","backgroundColor":"#123456","radius":0.02,"borderWidth":0.01}))).unwrap();
        assert_eq!(custom.background_color, "#123456");
        assert_eq!(custom.radius, 0.02);
        assert_eq!(custom.foreground, base.foreground);
        assert_eq!(Config::editor_default(number).unwrap(), base);
        for settings in [
            serde_json::json!({"radius":0.9}),
            serde_json::json!({"foreground":{"width":2.0}}),
            serde_json::json!({"backgroundColor":"bad"}),
            serde_json::json!({"preset":20}),
            serde_json::json!({"adaptivePalette":["#000000","#ffffff"]}),
            serde_json::json!({"pictureSize":200}),
            serde_json::json!({"pictureSize":90,"foreground":{"x":0.1}}),
            serde_json::json!({"bleedEdge":"left"}),
            serde_json::json!({"background":"adaptive"}),
        ] {
            assert!(canvas_override(number, Some(&settings)).is_err());
        }
    }

    #[test]
    fn counts_companion_changes_without_counting_reordering() {
        let before = serde_json::json!({"activeTimelineId":"t","timelines":[{"id":"t","clips":[{"id":"a"},{"id":"b"},{"id":"g","canvasOwner":"a","duration":2}]}]});
        let after = serde_json::json!({"activeTimelineId":"t","timelines":[{"id":"t","clips":[{"id":"b"},{"id":"g","canvasOwner":"a","duration":3},{"id":"a"}]}]});
        let report = production_report(&before, &after, &["a".into(), "b".into()]);
        assert_eq!(report["requested"], 2);
        assert_eq!(report["changed"], 1);
        assert_eq!(report["unchanged"], 1);
        assert_eq!(report["unchangedSample"], serde_json::json!(["b"]));
    }
}

impl concat_api::native_production::NativeEditor for Studio {
    fn project(&self) -> &Project {
        Studio::project(self)
    }
    fn locked(&self, track: &str) -> bool {
        Studio::locked(self, track)
    }
    fn selection(&self) -> &[String] {
        &self.selection
    }
    fn apply_result(
        &mut self,
        command: Command,
    ) -> Result<concat_host::session::EditorView, String> {
        Studio::apply_result(self, command)
    }
}

#[cfg(test)]
mod batch_retry_receipt_tests {
    use super::*;

    #[test]
    fn every_direct_live_bulk_edit_family_requires_a_revision_guard() {
        for action in [
            "bulk_animation",
            "bulk_transition",
            "bulk_effects",
            "bulk_canvas",
            "bulk_adjustment",
        ] {
            assert!(
                requires_live_revision(action),
                "{action} must be revision-bound"
            );
        }
        assert!(!requires_live_revision("editing_capabilities"));
        assert!(!requires_live_revision("preview_frames_start"));
    }

    #[test]
    fn omitted_batch_and_operation_ids_are_deterministic_and_revision_bound() {
        let spec = serde_json::json!({
            "expectedRevision":"revision-1",
            "operations":[{"action":"bulk_audio","mode":"gain","volume":1.0}]
        });
        assert_eq!(required_expected_revision(&spec).unwrap(), "revision-1");
        let batch_a = resolved_batch_id(&spec, "/project", "revision-1").unwrap();
        let batch_b = resolved_batch_id(&spec, "/project", "revision-1").unwrap();
        assert_eq!(batch_a, batch_b);
        let dry_run_spec = serde_json::json!({
            "expectedRevision":"revision-1",
            "dryRun":true,
            "includeCandidate":true,
            "expectedCandidateRevision":"candidate-1",
            "operations":[{"action":"bulk_audio","mode":"gain","volume":1.0}]
        });
        assert_eq!(
            batch_a,
            resolved_batch_id(&dry_run_spec, "/project", "revision-1").unwrap()
        );
        assert_ne!(
            batch_a,
            resolved_batch_id(&spec, "/project", "revision-2").unwrap()
        );
        assert_ne!(
            batch_a,
            resolved_batch_id(&spec, "/another-project", "revision-1").unwrap()
        );
        let changed_spec = serde_json::json!({
            "expectedRevision":"revision-1",
            "operations":[{"action":"bulk_audio","mode":"gain","volume":2.0}]
        });
        assert_ne!(
            batch_a,
            resolved_batch_id(&changed_spec, "/project", "revision-1").unwrap()
        );

        let operation = serde_json::json!({"action":"bulk_audio","mode":"gain","volume":1.0});
        let operation_a = resolved_operation_id(&operation, "/project", "revision-1", 0).unwrap();
        let operation_b = resolved_operation_id(&operation, "/project", "revision-1", 0).unwrap();
        assert_eq!(operation_a, operation_b);
        assert_ne!(
            operation_a,
            resolved_operation_id(&operation, "/project", "revision-2", 0).unwrap()
        );
        assert_ne!(
            operation_a,
            resolved_operation_id(&operation, "/project", "revision-1", 1).unwrap()
        );

        assert_eq!(
            resolved_batch_id(
                &serde_json::json!({"batchId":"caller-batch"}),
                "/project",
                "revision-1"
            )
            .unwrap(),
            "caller-batch"
        );
        assert_eq!(
            resolved_operation_id(
                &serde_json::json!({"operationId":"caller-operation"}),
                "/project",
                "revision-1",
                0
            )
            .unwrap(),
            "caller-operation"
        );
        assert!(
            resolved_batch_id(&serde_json::json!({"batchId":""}), "/project", "revision-1")
                .is_err()
        );
        assert!(
            resolved_operation_id(
                &serde_json::json!({"operationId":7}),
                "/project",
                "revision-1",
                0
            )
            .is_err()
        );
        assert!(required_expected_revision(&serde_json::json!({})).is_err());
    }

    #[test]
    fn batch_fingerprint_ignores_only_retry_envelope_fields() {
        let first = serde_json::json!({
            "action":"batch_edit",
            "batchId":"batch-a",
            "expectedRevision":"before",
            "operations":[{"action":"bulk_audio","operationId":"audio-1","mode":"gain","volume":0.8}]
        });
        let retry = serde_json::json!({
            "action":"batch_edit",
            "batchId":"batch-b",
            "expectedRevision":"after",
            "operations":[{"action":"bulk_audio","operationId":"audio-1","mode":"gain","volume":0.8}]
        });
        assert_eq!(
            payload_fingerprint(&first, &["batchId", "expectedRevision"]).unwrap(),
            payload_fingerprint(&retry, &["batchId", "expectedRevision"]).unwrap()
        );
        let reordered = serde_json::json!({
            "operations":[{"volume":0.8,"mode":"gain","operationId":"audio-1","action":"bulk_audio"}],
            "expectedRevision":"another-revision",
            "batchId":"different-batch",
            "action":"batch_edit"
        });
        assert_eq!(
            payload_fingerprint(&first, &["batchId", "expectedRevision"]).unwrap(),
            payload_fingerprint(&reordered, &["batchId", "expectedRevision"]).unwrap()
        );
        let changed = serde_json::json!({
            "action":"batch_edit",
            "batchId":"batch-a",
            "expectedRevision":"before",
            "operations":[{"action":"bulk_audio","operationId":"audio-1","mode":"gain","volume":0.9}]
        });
        assert_ne!(
            payload_fingerprint(&first, &["batchId", "expectedRevision"]).unwrap(),
            payload_fingerprint(&changed, &["batchId", "expectedRevision"]).unwrap()
        );
    }

    #[test]
    fn operation_fingerprint_ignores_id_but_binds_the_operation_payload() {
        let first = serde_json::json!({"operationId":"op-a","action":"text_add","trackId":"T1","start":0.0});
        let retry = serde_json::json!({"operationId":"op-b","action":"text_add","trackId":"T1","start":0.0});
        let changed = serde_json::json!({"operationId":"op-a","action":"text_add","trackId":"T2","start":0.0});
        assert_eq!(
            payload_fingerprint(&first, &["operationId"]).unwrap(),
            payload_fingerprint(&retry, &["operationId"]).unwrap()
        );
        assert_ne!(
            payload_fingerprint(&first, &["operationId"]).unwrap(),
            payload_fingerprint(&changed, &["operationId"]).unwrap()
        );
    }

    #[test]
    fn receipts_replay_only_for_same_project_payload_and_result_revision() {
        let receipt = serde_json::json!({"candidateRevision":"after"});
        let entry = ("project-a".to_owned(), "fingerprint".to_owned(), receipt);
        assert!(matches!(
            lookup_receipt(Some(&entry), "project-a", "fingerprint", "after"),
            ReceiptLookup::Replay(_)
        ));
        assert!(matches!(
            lookup_receipt(Some(&entry), "project-a", "other", "after"),
            ReceiptLookup::PayloadConflict
        ));
        assert!(matches!(
            lookup_receipt(Some(&entry), "project-b", "fingerprint", "after"),
            ReceiptLookup::PayloadConflict
        ));
        assert!(matches!(
            lookup_receipt(Some(&entry), "project-a", "fingerprint", "intervening"),
            ReceiptLookup::Stale(_)
        ));
        assert!(matches!(
            lookup_receipt(None, "project-a", "fingerprint", "after"),
            ReceiptLookup::Missing
        ));
    }

    #[test]
    fn receipt_keys_are_scoped_to_the_project() {
        assert_ne!(
            receipt_key("project-a", "batch-1"),
            receipt_key("project-b", "batch-1")
        );
    }

    #[test]
    fn rollback_report_marks_only_uncommitted_operations_safe_to_resume() {
        let error = ApiError::new(ErrorCode::Refused, "operation refused");
        let ids = vec!["op-1".to_owned(), "op-2".to_owned(), "op-3".to_owned()];
        let operations = vec![
            serde_json::json!({"action":"text_edit"}),
            serde_json::json!({"action":"bulk_audio"}),
            serde_json::json!({"action":"native_commands"}),
        ];
        let progress = vec![
            Some(serde_json::json!({"operationId":"op-1","action":"text_edit","status":"applied"})),
            None,
            None,
        ];
        let report_error = rollback_batch_error(
            Some("batch-1"),
            &error,
            Some(1),
            &ids,
            &operations,
            &[None, None, None],
            &progress,
            "revision-before",
        );
        let serialized = serde_json::to_value(report_error).unwrap();
        let report = &serialized["data"]["batchReport"];
        assert_eq!(report["status"], "rolled_back");
        assert_eq!(report["operations"][0]["status"], "rolled_back");
        assert_eq!(report["operations"][1]["status"], "refused");
        assert_eq!(report["operations"][2]["status"], "not_attempted");
        assert_eq!(
            report["safeToRetryOperationIds"],
            serde_json::json!(["op-1", "op-3"])
        );
        assert_eq!(report["safeToRetry"], true);
    }

    #[test]
    fn partial_failure_positions_report_only_safe_operations_for_resume() {
        let ids = vec![
            "op-1".to_owned(),
            "op-2".to_owned(),
            "op-3".to_owned(),
            "op-4".to_owned(),
        ];
        let operations = vec![
            serde_json::json!({"action":"text_edit"}),
            serde_json::json!({"action":"bulk_audio"}),
            serde_json::json!({"action":"native_commands"}),
            serde_json::json!({"action":"overlay_add"}),
        ];

        for failed_at in 0..operations.len() {
            let progress = (0..operations.len())
                .map(|index| {
                    (index < failed_at).then(|| {
                        serde_json::json!({
                            "operationId":ids[index],
                            "action":operations[index]["action"],
                            "status":"applied",
                            "report":{"changed":1,"requested":1}
                        })
                    })
                })
                .collect::<Vec<_>>();
            let error = ApiError::new(ErrorCode::Refused, "simulated operation refusal");
            let report_error = rollback_batch_error(
                Some("batch-partial"),
                &error,
                Some(failed_at),
                &ids,
                &operations,
                &[None, None, None, None],
                &progress,
                "revision-before",
            );
            let serialized = serde_json::to_value(report_error).unwrap();
            let report = &serialized["data"]["batchReport"];

            assert_eq!(report["status"], "rolled_back");
            assert_eq!(report["changed"], 0);
            assert_eq!(report["refused"], 1);
            assert_eq!(report["operations"][failed_at]["status"], "refused");

            let mut expected_retry = Vec::new();
            for index in 0..operations.len() {
                if index < failed_at {
                    assert_eq!(report["operations"][index]["status"], "rolled_back");
                    expected_retry.push(ids[index].clone());
                } else if index > failed_at {
                    assert_eq!(report["operations"][index]["status"], "not_attempted");
                    expected_retry.push(ids[index].clone());
                }
            }
            assert_eq!(
                report["safeToRetryOperationIds"],
                serde_json::to_value(expected_retry).unwrap()
            );
            assert_eq!(
                report["safeToRetry"],
                !report["safeToRetryOperationIds"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[test]
    fn partial_failure_preserves_committed_receipts_and_does_not_retry_noops() {
        let ids = vec![
            "committed-op".to_owned(),
            "staged-op".to_owned(),
            "noop-op".to_owned(),
            "failed-op".to_owned(),
            "pending-op".to_owned(),
        ];
        let operations = vec![
            serde_json::json!({"action":"text_edit"}),
            serde_json::json!({"action":"bulk_audio"}),
            serde_json::json!({"action":"bulk_effects"}),
            serde_json::json!({"action":"native_commands"}),
            serde_json::json!({"action":"overlay_add"}),
        ];
        let replayed = vec![
            Some(serde_json::json!({
                "candidateRevision":"revision-before",
                "changed":1,
                "report":{"changed":1,"requested":1}
            })),
            None,
            None,
            None,
            None,
        ];
        let progress = vec![
            None,
            Some(serde_json::json!({
                "operationId":"staged-op","action":"bulk_audio","status":"applied",
                "report":{"changed":1,"requested":1}
            })),
            Some(serde_json::json!({
                "operationId":"noop-op","action":"bulk_effects","status":"skipped",
                "skipped":true,"report":{"changed":0,"requested":1}
            })),
            None,
            None,
        ];
        let error = ApiError::new(ErrorCode::Refused, "simulated middle failure");
        let report_error = rollback_batch_error(
            Some("batch-mixed"),
            &error,
            Some(3),
            &ids,
            &operations,
            &replayed,
            &progress,
            "revision-before",
        );
        let serialized = serde_json::to_value(report_error).unwrap();
        let report = &serialized["data"]["batchReport"];

        assert_eq!(report["operations"][0]["status"], "already_applied");
        assert_eq!(report["operations"][0]["safeToRetry"], false);
        assert_eq!(report["operations"][1]["status"], "rolled_back");
        assert_eq!(report["operations"][1]["safeToRetry"], true);
        assert_eq!(report["operations"][2]["status"], "skipped");
        assert_eq!(report["operations"][2]["rolledBack"], false);
        assert_eq!(report["operations"][2]["safeToRetry"], false);
        assert_eq!(report["operations"][3]["status"], "refused");
        assert_eq!(report["operations"][4]["status"], "not_attempted");
        assert_eq!(
            report["safeToRetryOperationIds"],
            serde_json::json!(["staged-op", "pending-op"])
        );
        assert_eq!(report["requested"], 5);
        assert_eq!(report["changed"], 0);
        assert_eq!(report["skipped"], 2);
        assert_eq!(report["refused"], 1);
        assert_eq!(report["safeToRetry"], true);
    }

    #[test]
    fn post_staging_guard_failure_requires_replanning_not_blind_retry() {
        let ids = vec!["op-1".to_owned(), "op-2".to_owned()];
        let operations = vec![
            serde_json::json!({"action":"text_edit"}),
            serde_json::json!({"action":"bulk_audio"}),
        ];
        let progress = vec![
            Some(serde_json::json!({"operationId":"op-1","action":"text_edit","status":"applied"})),
            Some(
                serde_json::json!({"operationId":"op-2","action":"bulk_audio","status":"applied"}),
            ),
        ];
        let error = ApiError::new(ErrorCode::Refused, "candidate revision changed");
        let report_error = rollback_batch_error(
            Some("batch-guard"),
            &error,
            None,
            &ids,
            &operations,
            &[None, None],
            &progress,
            "revision-before",
        );
        let serialized = serde_json::to_value(report_error).unwrap();
        let report = &serialized["data"]["batchReport"];

        assert_eq!(report["operations"][0]["status"], "rolled_back");
        assert_eq!(report["operations"][1]["status"], "rolled_back");
        assert_eq!(report["safeToRetryOperationIds"], serde_json::json!([]));
        assert_eq!(report["safeToRetry"], false);
        assert_eq!(report["committed"], false);
        assert_eq!(report["autosaveScheduled"], false);
    }

    #[test]
    fn editor_partial_failure_rolls_back_then_retry_commits_as_one_undo_step() {
        use concat_project::{Command, Editor};
        use serde_json::json;

        let mut editor = Editor::new();
        let initial = editor.project().clone();
        editor
            .apply(Command::SetTimelineMagnetic { enabled: true })
            .unwrap();
        let before_batch = editor.project().clone();
        let checkpoint = editor.clone();

        editor.apply(Command::AddTrack { bottom: false }).unwrap();
        editor.apply(Command::AddTrack { bottom: false }).unwrap();
        let failure = editor.apply(Command::SetCaptionPresetSettings {
            settings: json!({
                "captionVisibility":"hide",
                "version":0,
                "all":true,
                "clipIds":[]
            }),
        });
        assert!(failure.is_err());

        assert!(!editor.finish_transaction(checkpoint, false));
        assert_eq!(editor.project(), &before_batch);
        assert!(editor.can_undo());

        // A retry starts from the restored checkpoint. Both staged edits are
        // committed together and one undo removes both, not one at a time.
        let retry_checkpoint = editor.clone();
        editor.apply(Command::AddTrack { bottom: false }).unwrap();
        editor.apply(Command::AddTrack { bottom: false }).unwrap();
        assert!(editor.finish_transaction(retry_checkpoint, true));
        assert_eq!(
            editor.project().active().tracks.len(),
            before_batch.active().tracks.len() + 2
        );

        assert!(editor.undo());
        assert_eq!(editor.project(), &before_batch);
        assert!(editor.undo());
        assert_eq!(editor.project(), &initial);
        assert!(!editor.can_undo());
    }

    #[test]
    fn aggregate_counts_distinguish_applied_and_replayed_operations() {
        let reports = vec![
            serde_json::json!({"status":"applied"}),
            serde_json::json!({"status":"already_applied"}),
            serde_json::json!({"status":"skipped"}),
            serde_json::json!({"status":"refused"}),
        ];
        let counts = operation_counts(&reports);
        assert_eq!(counts["requested"], 4);
        assert_eq!(counts["changed"], 1);
        assert_eq!(counts["skipped"], 2);
        assert_eq!(counts["refused"], 1);
    }
}
