// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! Tool input schemas, cut out of the API's own.
//!
//! [`concat_api::request_schema`] is the schema of every request, made by
//! `schemars` from the types: one alternative per method, and every type
//! a request carries under `$defs`. A tool that is a method takes that
//! method's alternative with `method` taken out; a tool that is one edit
//! command takes that command's alternative with `op` taken out and the
//! project's `path` put in. Nothing here describes a field: a field's
//! type, range and description are what its Rust type and doc comment
//! say, so a tool's schema changes when - and only when - the API does.
//!
//! References are inlined, because not every MCP client follows `$ref`;
//! the one that cannot be, the edit command a batch nests inside itself,
//! stays a reference with its definition carried along under `$defs`.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

/// The API's request schema, ready to cut tools out of.
pub struct Schemas {
    /// Every type a request carries, by name.
    defs: Map<String, Value>,
    /// Each method's alternative.
    methods: Vec<Value>,
}

impl Schemas {
    /// Generates the API's schema and indexes it.
    pub fn generate() -> Schemas {
        Schemas::from_root(concat_api::request_schema())
    }

    fn from_root(mut root: Value) -> Schemas {
        let defs = match root.get_mut("$defs").map(Value::take) {
            Some(Value::Object(defs)) => defs,
            _ => Map::new(),
        };
        let methods = alternatives(&root);
        Schemas { defs, methods }
    }

    /// The arguments of `method`, as a self-contained schema: the
    /// method's params, without `method`. `None` for a method the API does
    /// not have.
    pub fn method(&self, method: &str) -> Option<Value> {
        let variant = self
            .methods
            .iter()
            .find(|variant| tag_of(variant, "method") == Some(method))?;
        Some(self.finish(without(variant.clone(), "method")))
    }

    /// The arguments of the edit command `op`, plus the project's `path`
    /// it is applied to. `None` for a command the API does not have.
    pub fn command(&self, op: &str) -> Option<Value> {
        let variant = self
            .commands()
            .into_iter()
            .find(|variant| tag_of(variant, "op") == Some(op))?;
        let mut schema = without(variant, "op");
        add_required(&mut schema, "path", self.path_property());
        Some(self.finish(schema))
    }

    /// One type's schema by its Rust name - a `TextStyle`, say - inlined,
    /// for a tool that builds its own arguments around it.
    pub fn def(&self, name: &str) -> Option<Value> {
        let def = self.defs.get(name)?.clone();
        let mut kept = BTreeSet::new();
        let inlined = inline(def, &self.defs, &mut vec![name.to_owned()], &mut kept);
        // A type that nests itself would need its definitions carried; none
        // a tool builds around does, and `finish` is for whole schemas.
        Some(inlined)
    }

    /// Every edit command's alternative.
    fn commands(&self) -> Vec<Value> {
        self.defs
            .get("Command")
            .map(alternatives)
            .unwrap_or_default()
    }

    /// The `path` every project method takes, as the API describes it.
    fn path_property(&self) -> Value {
        self.method("project.get")
            .and_then(|schema| schema.pointer("/properties/path").cloned())
            .unwrap_or_else(|| json!({ "type": "string", "description": "The project folder." }))
    }

    /// Inlines every reference that can be, and carries the definitions of
    /// those that cannot. The carried ones - the whole edit vocabulary,
    /// for a tool that takes any command - are kept as the API writes
    /// them, each type once and referred to, with every description cut
    /// to its first sentence: complete, and a few thousand tokens of an
    /// agent's context rather than twenty.
    fn finish(&self, schema: Value) -> Value {
        let mut kept = BTreeSet::new();
        let mut schema = inline(schema, &self.defs, &mut Vec::new(), &mut kept);
        if schema.get("type").is_none() {
            schema["type"] = json!("object");
        }
        if !kept.is_empty() {
            let mut defs = Map::new();
            let mut pending: Vec<String> = kept.into_iter().collect();
            while let Some(name) = pending.pop() {
                if defs.contains_key(&name) {
                    continue;
                }
                let Some(def) = self.defs.get(&name) else {
                    continue;
                };
                let body = compact(def.clone());
                pending.extend(
                    references(&body)
                        .into_iter()
                        .filter(|other| !defs.contains_key(other)),
                );
                defs.insert(name, body);
            }
            schema["$defs"] = Value::Object(defs);
        }
        schema
    }
}

/// Every `#/$defs/` name `schema` refers to.
fn references(schema: &Value) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut stack = vec![schema];
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(object) => {
                if let Some(Value::String(reference)) = object.get("$ref")
                    && let Some(name) = reference.strip_prefix("#/$defs/")
                {
                    found.insert(name.to_owned());
                }
                stack.extend(object.values());
            }
            Value::Array(items) => stack.extend(items.iter()),
            _ => {}
        }
    }
    found
}

/// Compact generated schema annotations, not the input vocabulary.
/// Property names and literal JSON values (including enums, const and
/// scalar defaults) are data, not schemas; never recurse into them.
pub(crate) fn compact(schema: Value) -> Value {
    match schema {
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .filter(|(key, value)| {
                    !(key == "title" && value.is_string())
                        && !(key == "default" && (value.is_object() || value.is_array()))
                })
                .map(|(key, value)| {
                    let value = match (key.as_str(), value) {
                        ("description", Value::String(text)) => Value::String(first_sentence(&text)),
                        ("properties" | "patternProperties" | "$defs" | "dependentSchemas",
                            Value::Object(children)) => Value::Object(
                                children.into_iter().map(|(name, child)| (name, compact(child))).collect()
                            ),
                        ("oneOf" | "anyOf" | "allOf" | "prefixItems", Value::Array(items)) =>
                            Value::Array(items.into_iter().map(compact).collect()),
                        ("items" | "additionalProperties" | "unevaluatedProperties" |
                            "unevaluatedItems" | "propertyNames" | "contains" | "not" |
                            "if" | "then" | "else", child) => compact(child),
                        (_, literal) => literal,
                    };
                    (key, value)
                })
                .collect(),
        ),
        other => other,
    }
}

/// Visit actual JSON Schema nodes, never literal enum/const/default data or
/// the names of properties. A false return skips that node's descendants.
fn walk_schema_mut(node: &mut Value, visit: &mut impl FnMut(&mut Value) -> bool) {
    if !visit(node) { return; }
    let Some(fields) = node.as_object_mut() else { return; };
    for (key, value) in fields {
        match key.as_str() {
            "properties" | "patternProperties" | "dependentSchemas" => {
                if let Some(children) = value.as_object_mut() {
                    for child in children.values_mut() { walk_schema_mut(child, visit); }
                }
            }
            "oneOf" | "anyOf" | "allOf" | "prefixItems" => {
                if let Some(children) = value.as_array_mut() {
                    for child in children { walk_schema_mut(child, visit); }
                }
            }
            "items" | "additionalProperties" | "unevaluatedProperties" |
            "unevaluatedItems" | "propertyNames" | "contains" | "not" |
            "if" | "then" | "else" => walk_schema_mut(value, visit),
            _ => {}
        }
    }
}

/// Share exact repeated sub-schemas in the large production batch contract.
/// No validation rules or guidance are removed. Only introduce a local
/// reference when the serialized contract becomes smaller; other tool
/// schemas remain inline. Definitions can refer only to earlier definitions.
pub(crate) fn share_repeated_batch_nodes(root: Value) -> Value {
    if root.get("$defs").is_some() { return root; }
    share_discovery_nodes(root)
}

/// Lossless, tool-local schema deduplication. Existing definitions keep their
/// names and recursive references; new definitions never overwrite them.
/// Runtime schemas are not changed by discovery-only callers.
pub(crate) fn share_discovery_nodes(mut root: Value) -> Value {
    // Only local, ordinary JSON Schema references can be moved safely.
    // Do not relocate a nested resource or a dynamically scoped reference.
    let encoded = root.to_string();
    if ["\"$id\":", "\"$anchor\":", "\"$dynamicAnchor\":", "\"$dynamicRef\":"]
        .iter().any(|key| encoded.contains(*key)) { return root; }
    let mut original_defs = match root.as_object_mut().and_then(|fields| fields.remove("$defs")) {
        Some(Value::Object(defs)) => defs,
        Some(other) => { root["$defs"] = other; return root; }
        None => Map::new(),
    };
    let mut defs = Map::new();
    let mut index = 0usize;
    // Leave the root and existing definition roots intact. Visit only their
    // actual schema descendants, never property names or literal data.
    fn descendants(node: &mut Value, visit: &mut impl FnMut(&mut Value) -> bool) {
        let mut first = true;
        walk_schema_mut(node, &mut |child| {
            if first { first = false; true } else { visit(child) }
        });
    }
    loop {
        let mut counts = std::collections::BTreeMap::<String, usize>::new();
        let mut count = |node: &mut Value| {
            if node.is_object() && node.get("$ref").is_none() {
                let encoded = node.to_string();
                if encoded.len() >= 64 { *counts.entry(encoded).or_default() += 1; }
            }
            true
        };
        descendants(&mut root, &mut count);
        for def in original_defs.values_mut() { descendants(def, &mut count); }
        let name = loop {
            let name = format!("s{index}");
            index += 1;
            if !original_defs.contains_key(&name) && !defs.contains_key(&name) { break name; }
        };
        let reference = json!({"$ref": format!("#/$defs/{name}")});
        let ref_len = reference.to_string().len();
        let best = counts.into_iter().filter(|(_, n)| *n > 1)
            .filter_map(|(encoded, n)| {
                let saved = ((n - 1) * encoded.len())
                    .saturating_sub(n * ref_len + name.len() + 20);
                (saved >= 32).then_some((saved, encoded))
            }).max();
        let Some((_, encoded)) = best else { break; };
        let definition: Value = serde_json::from_str(&encoded).expect("schema serialized");
        let mut replace = |node: &mut Value| {
            if *node == definition {
                *node = reference.clone();
                false
            } else { true }
        };
        descendants(&mut root, &mut replace);
        for def in original_defs.values_mut() { descendants(def, &mut replace); }
        defs.insert(name, definition);
    }
    original_defs.extend(defs);
    if !original_defs.is_empty() { root["$defs"] = Value::Object(original_defs); }
    root
}

/// Expand only newly introduced discovery references, leaving the API's
/// original (possibly recursive) definitions and references untouched.
#[cfg(test)]
pub(crate) fn expand_discovery_nodes(original: &Value, mut advertised: Value) -> Value {
    let original_defs = original.get("$defs").and_then(Value::as_object);
    let added: Map<String, Value> = advertised.get("$defs").and_then(Value::as_object)
        .map(|defs| defs.iter().filter(|(name, _)| !original_defs.is_some_and(|old| old.contains_key(*name)))
            .map(|(name, body)| (name.clone(), body.clone())).collect())
        .unwrap_or_default();
    fn expand(node: &mut Value, added: &Map<String, Value>) {
        walk_schema_mut(node, &mut |child| {
            if let Some(body) = child.as_object().filter(|fields| fields.len() == 1)
                .and_then(|fields| fields.get("$ref")).and_then(Value::as_str)
                .and_then(|reference| reference.strip_prefix("#/$defs/"))
                .and_then(|name| added.get(name)) {
                *child = body.clone();
                expand(child, added);
                false
            } else { true }
        });
    }
    expand(&mut advertised, &added);
    if let Some(defs) = advertised.get_mut("$defs").and_then(Value::as_object_mut) {
        for name in added.keys() { defs.remove(name); }
        for body in defs.values_mut() { expand(body, &added); }
        if defs.is_empty() && original_defs.is_none() {
            advertised.as_object_mut().expect("object schema").remove("$defs");
        }
    }
    advertised
}

/// The first sentence of a doc comment, on one line.
fn first_sentence(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let sentence = match flat.find(". ") {
        Some(end) => &flat[..=end],
        None => &flat,
    };
    // Discovery annotations are hints, not validation constraints. Bound long
    // generated prose so new tools do not exhaust the shared catalogue budget.
    // Prefer a word boundary, and never split a UTF-8 character.
    const MAX_DESCRIPTION_BYTES: usize = 80;
    if sentence.len() <= MAX_DESCRIPTION_BYTES {
        return sentence.to_owned();
    }
    let mut end = MAX_DESCRIPTION_BYTES - 3;
    while !sentence.is_char_boundary(end) { end -= 1; }
    let prefix = &sentence[..end];
    let clipped = prefix.rsplit_once(' ').map_or(prefix, |(before, _)| {
        if before.len() >= end / 2 { before } else { prefix }
    });
    format!("{}...", clipped.trim_end())
}

/// The alternatives of a tagged enum's schema: `oneOf`, or `anyOf`.
fn alternatives(schema: &Value) -> Vec<Value> {
    ["oneOf", "anyOf"]
        .iter()
        .find_map(|key| schema.get(*key).and_then(Value::as_array))
        .cloned()
        .unwrap_or_default()
}

/// The constant an alternative's tag property holds.
fn tag_of<'a>(variant: &'a Value, tag: &str) -> Option<&'a str> {
    let property = variant.pointer(&format!("/properties/{tag}"))?;
    property.get("const").and_then(Value::as_str).or_else(|| {
        property
            .get("enum")
            .and_then(Value::as_array)
            .and_then(|values| values.first())
            .and_then(Value::as_str)
    })
}

/// An alternative without its tag: the property and its requirement.
fn without(mut variant: Value, tag: &str) -> Value {
    if let Some(properties) = variant.get_mut("properties").and_then(Value::as_object_mut) {
        properties.remove(tag);
    }
    if let Some(required) = variant.get_mut("required").and_then(Value::as_array_mut) {
        required.retain(|name| name.as_str() != Some(tag));
        if required.is_empty() {
            variant
                .as_object_mut()
                .map(|object| object.remove("required"));
        }
    }
    if variant.get("properties").is_none() {
        variant["properties"] = json!({});
    }
    variant
}

/// Adds a required property to an object schema.
fn add_required(schema: &mut Value, name: &str, property: Value) {
    schema["properties"][name] = property;
    let mut names = vec![json!(name)];
    if let Some(Value::Array(rest)) = schema.get_mut("required").map(Value::take) {
        names.extend(
            rest.into_iter()
                .filter(|other| other.as_str() != Some(name)),
        );
    }
    schema["required"] = Value::Array(names);
}

/// The types that stay references, defined once under `$defs`: the edit
/// command, which nests inside itself and is large enough that a tool
/// taking one should not carry it twice.
const SHARED: &[&str] = &["Command"];

/// `schema` with every `#/$defs/` reference replaced by its definition,
/// except one to a [`SHARED`] type or inside its own definition - which
/// stays, and is noted in `kept` - and with the `$schema` and `$defs` of a
/// root dropped.
fn inline(
    schema: Value,
    defs: &Map<String, Value>,
    stack: &mut Vec<String>,
    kept: &mut BTreeSet<String>,
) -> Value {
    match schema {
        Value::Object(mut object) => {
            object.remove("$schema");
            object.remove("$defs");
            if let Some(Value::String(reference)) = object.get("$ref")
                && let Some(name) = reference.strip_prefix("#/$defs/")
            {
                let name = name.to_owned();
                if SHARED.contains(&name.as_str())
                    || stack.contains(&name)
                    || !defs.contains_key(&name)
                {
                    kept.insert(name);
                    return Value::Object(object);
                }
                object.remove("$ref");
                stack.push(name.clone());
                let body = inline(defs[&name].clone(), defs, stack, kept);
                stack.pop();
                // What sat beside the reference - a field's own
                // description, its default - wins over the type's.
                let mut merged = match body {
                    Value::Object(body) => body,
                    other => return other,
                };
                for (key, value) in object {
                    let value = inline(value, defs, stack, kept);
                    merged.insert(key, value);
                }
                return Value::Object(merged);
            }
            Value::Object(
                object
                    .into_iter()
                    .map(|(key, value)| (key, inline(value, defs, stack, kept)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| inline(item, defs, stack, kept))
                .collect(),
        ),
        other => other,
    }
}

/// A small JSON Schema checker: enough of the 2020-12 vocabulary that
/// schemars writes - types, properties, required, items, enums and
/// constants, the three combinators, local references - to validate runtime tool arguments and test agreement with Rust types.
pub(crate) fn check(schema: &Value, value: &Value, root: &Value, at: &str) -> Result<(), String> {
    let fail = |why: String| Err(format!("{at}: {why}"));
    let Some(object) = schema.as_object() else {
        return match schema {
            Value::Bool(false) => fail("nothing is allowed here".to_owned()),
            _ => Ok(()),
        };
    };
    if let Some(Value::String(reference)) = object.get("$ref") {
        let name = reference.trim_start_matches("#/$defs/");
        let Some(def) = root.pointer(&format!("/$defs/{name}")) else {
            return fail(format!("no definition {name}"));
        };
        check(def, value, root, at)?;
    }
    if let Some(kind) = object.get("type") {
        let kinds: Vec<&str> = match kind {
            Value::String(kind) => vec![kind.as_str()],
            Value::Array(kinds) => kinds.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        let fits = |kind: &str| match kind {
            "object" => value.is_object(),
            "array" => value.is_array(),
            "string" => value.is_string(),
            "boolean" => value.is_boolean(),
            "null" => value.is_null(),
            "number" => value.is_number(),
            "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
            _ => true,
        };
        if !kinds.iter().any(|kind| fits(kind)) {
            return fail(format!("{value} is not {kinds:?}"));
        }
    }
    if let Some(constant) = object.get("const")
        && constant != value
    {
        return fail(format!("{value} is not {constant}"));
    }
    if let Some(Value::Array(allowed)) = object.get("enum")
        && !allowed.contains(value)
    {
        return fail(format!("{value} is not one of {allowed:?}"));
    }
    if let Some(number) = value.as_f64() {
        if let Some(minimum) = object.get("minimum").and_then(Value::as_f64)
            && number < minimum
        {
            return fail(format!("{number} is under {minimum}"));
        }
        if let Some(maximum) = object.get("maximum").and_then(Value::as_f64)
            && number > maximum
        {
            return fail(format!("{number} is over {maximum}"));
        }
    }
    let cardinality = match value {
        Value::Object(fields) => Some((fields.len(),"minProperties","maxProperties")),
        Value::Array(items) => Some((items.len(),"minItems","maxItems")),
        Value::String(s) => Some((s.chars().count(),"minLength","maxLength")),
        _ => None,
    };
    if let Some((count,min_key,max_key))=cardinality {
        if object.get(min_key).and_then(Value::as_u64).is_some_and(|min|(count as u64)<min) {
            return fail(format!("{count} is under {min_key}"));
        }
        if object.get(max_key).and_then(Value::as_u64).is_some_and(|max|(count as u64)>max) {
            return fail(format!("{count} is over {max_key}"));
        }
    }
    if let Value::Object(fields) = value {
        let properties = object.get("properties").and_then(Value::as_object);
        if let Some(Value::Array(required)) = object.get("required") {
            for name in required.iter().filter_map(Value::as_str) {
                if !fields.contains_key(name) {
                    return fail(format!("{name} is required"));
                }
            }
        }
        for (name, field) in fields {
            match properties.and_then(|properties| properties.get(name)) {
                Some(property) => check(property, field, root, &format!("{at}.{name}"))?,
                None => {
                    if let Some(extra) = object.get("additionalProperties") {
                        check(extra, field, root, &format!("{at}.{name}"))?;
                    } else if properties.is_some()
                        && object.get("oneOf").is_none()
                        && object.get("anyOf").is_none()
                        && object.get("allOf").is_none()
                    {
                        return fail(format!("{name} is not a field the schema knows"));
                    }
                }
            }
        }
    }
    if let (Value::Array(items), Some(item)) = (value, object.get("items")) {
        for (index, element) in items.iter().enumerate() {
            check(item, element, root, &format!("{at}[{index}]"))?;
        }
    }
    if let Some(Value::Array(all)) = object.get("allOf") {
        for part in all {
            check(part, value, root, at)?;
        }
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(Value::Array(choices)) = object.get(key) {
            let fitting = choices
                .iter()
                .filter(|choice| check(choice, value, root, at).is_ok())
                .count();
            let ok = if key == "oneOf" {
                fitting == 1
            } else {
                fitting >= 1
            };
            if !ok {
                let why: Vec<String> = choices
                    .iter()
                    .filter_map(|choice| check(choice, value, root, at).err())
                    .take(3)
                    .collect();
                return fail(format!("{fitting} alternatives of {key} fit: {why:?}"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_method_is_cut_out_without_its_tag_and_with_its_references_inlined() {
        let schemas = Schemas::generate();
        let open = schemas.method("project.open").expect("a method");
        assert_eq!(open["type"], "object");
        assert!(open["properties"].get("method").is_none());
        assert_eq!(open["required"], json!(["path"]));
        assert!(schemas.method("project.nope").is_none());
        let set_video = schemas.method("project.setVideo").expect("a method");
        assert!(
            set_video
                .pointer("/properties/video/properties/width")
                .is_some(),
            "VideoSettings inlined: {set_video}"
        );
        assert!(!set_video.to_string().contains("$ref"));
    }

    #[test]
    fn a_command_carries_the_project_path() {
        let schemas = Schemas::generate();
        let trim = schemas.command("trimClip").expect("a command");
        assert_eq!(
            trim.pointer("/properties/path/type"),
            Some(&json!("string"))
        );
        assert!(trim["properties"].get("op").is_none());
        let required = trim["required"].as_array().expect("required");
        assert!(required.contains(&json!("path")) && required.contains(&json!("clipId")));
        assert!(schemas.command("doTheThing").is_none());
    }

    #[test]
    fn compact_preserves_property_names_and_literal_constraints() {
        let schema = json!({
            "type": "object",
            "title": "Generated type name",
            "properties": {
                "title": {"type": "string", "description": "Display title. More detail."},
                "description": {"type": "string"},
                "default": {"type": "integer", "default": 3, "minimum": 0},
                "payload": {"const": {"title": "literal", "default": [1, 2]}}
            },
            "required": ["title", "default", "payload"],
            "additionalProperties": false
        });
        let shortened = compact(schema.clone());
        assert!(shortened.get("title").is_none());
        assert_eq!(shortened["properties"]["title"]["description"], "Display title.");
        assert_eq!(shortened["properties"]["description"]["type"], "string");
        assert_eq!(shortened["properties"]["default"], schema["properties"]["default"]);
        assert_eq!(shortened["properties"]["payload"], schema["properties"]["payload"]);
        assert_eq!(shortened["required"], schema["required"]);
        assert_eq!(shortened["additionalProperties"], false);
        let sample = json!({"title": "Hello", "default": 3,
            "payload": {"title": "literal", "default": [1, 2]}});
        assert!(check(&shortened, &sample, &shortened, "$").is_ok());
        assert!(check(&shortened, &json!({"default": 3}), &shortened, "$").is_err());
    }

    #[test]
    fn discovery_description_budget_is_utf8_safe_and_keeps_constraints() {
        let long = "é".repeat(100);
        let short = first_sentence(&long);
        assert!(short.len() <= 80 && short.ends_with("..."));
        assert_eq!(first_sentence("Keep this. Extra prose."), "Keep this.");
        let schema = json!({"type":"number","description":long,"minimum":0,"maximum":10});
        let result = compact(schema);
        assert_eq!(result["minimum"], 0);
        assert_eq!(result["maximum"], 10);
        assert!(check(&result, &json!(11), &result, "$").is_err());
    }

    #[test]
    fn repeated_batch_contract_keeps_validation_and_literal_values() {
        let shared = json!({"type":"object","properties":{"value":{"type":"number","minimum":0,"maximum":1,"description":"Required normalized value."}},"required":["value"],"additionalProperties":false});
        let original = json!({"type":"object","properties":{"a":shared,"b":shared,"c":shared,"literal":{"const":{"description":"literal","value":1}}},"required":["a","b","c","literal"],"additionalProperties":false});
        let compact = share_repeated_batch_nodes(original.clone());
        assert!(compact.to_string().len() < original.to_string().len());
        assert_eq!(compact["properties"]["literal"], original["properties"]["literal"]);
        assert!(compact["$defs"].as_object().unwrap().values().any(|value| value == &shared));
        let mut sample = json!({"a":{"value":0},"b":{"value":0.5},"c":{"value":1},"literal":{"description":"literal","value":1}});
        assert!(check(&compact,&sample,&compact,"$").is_ok());
        sample["b"]["value"]=json!(2);
        assert!(check(&compact,&sample,&compact,"$").is_err());
    }

    #[test]
    fn discovery_dedup_preserves_existing_recursive_definitions() {
        let shared = json!({"type":"object","properties":{"value":{"type":"number","minimum":0,"maximum":1,"description":"Required normalized value."}},"required":["value"],"additionalProperties":false});
        let original = json!({
            "type":"object",
            "properties":{"a":shared,"b":shared,"nested":{"$ref":"#/$defs/Command"}},
            "required":["a","b","nested"],
            "$defs":{
                "s0":{"type":"string"},
                "Command":{"type":"object","properties":{"payload":shared,"child":{"anyOf":[{"type":"null"},{"$ref":"#/$defs/Command"}]}},"required":["payload"]}
            }
        });
        let compact = share_discovery_nodes(original.clone());
        assert!(compact.to_string().len() < original.to_string().len());
        assert_eq!(compact["$defs"]["s0"], original["$defs"]["s0"]);
        assert_eq!(compact["properties"]["nested"], original["properties"]["nested"]);
        assert_eq!(expand_discovery_nodes(&original, compact.clone()), original);
        let valid = json!({"a":{"value":0},"b":{"value":0.5},"nested":{"payload":{"value":1},"child":{"payload":{"value":0.3}}}});
        let mut invalid = valid.clone();
        invalid["nested"]["child"]["payload"]["value"] = json!(2);
        for sample in [valid, invalid] {
            assert_eq!(check(&original,&sample,&original,"$").is_ok(), check(&compact,&sample,&compact,"$").is_ok());
        }
    }

    #[test]
    fn the_tool_list_fits_an_agents_context() {
        // Every tool's schema sits in the agent's context for the whole
        // session. Measured at about 100 KB in all, 41 KB of it the whole
        // edit vocabulary under edit_apply; a type that grows past these
        // is worth a look before it ships.
        let toolbox = crate::tools::Toolbox::new();
        let sizes: Vec<(String, usize)> = toolbox
            .list()
            .iter()
            .map(|tool| (tool["name"].to_string(), tool.to_string().len()))
            .collect();
        let total: usize = sizes.iter().map(|(_, size)| size).sum();
        let largest=sizes.iter().max_by_key(|(_, size)| *size).expect("nonempty discovery");
        eprintln!("MCP_DISCOVERY={} tools; {} bytes; largest {}: {} bytes",sizes.len(),total,largest.0,largest.1);
        let listed=toolbox.list();
        for name in ["c_builder_headless_inspect","c_builder_headless_generate","narration_import","narration_read","narration_status","narration_export","recipe_plan","batch_edit","preset_catalogue"] {
            assert_eq!(listed.iter().filter(|tool|tool["name"].as_str()==Some(name)).count(),1,"missing or duplicate {name}");
        }
        // The aggregate may grow as tools are added. The actual wire page
        // is the bounded contract; do not silently drop catalogue entries.
        if total >= crate::tools::DISCOVERY_WARNING_BYTES {
            eprintln!("MCP aggregate exceeds one page: {total} bytes");
        }
        let mut params = json!({"_meta":{"scenebuilder.toolsPageBytes":crate::tools::DISCOVERY_WARNING_BYTES}});
        let mut gathered = Vec::new();
        loop {
            let page = toolbox.list_page(&params).expect("valid discovery page");
            assert!(page.to_string().len() <= crate::tools::DISCOVERY_WARNING_BYTES, "default discovery page exceeds budget");
            gathered.extend(page["tools"].as_array().unwrap().iter().cloned());
            if let Some(cursor) = page["nextCursor"].as_str() {
                params = json!({"cursor":cursor});
            } else { break; }
        }
        assert_eq!(gathered, listed);
        for (name, size) in &sizes {
            assert!(*size + 128 <= crate::tools::DISCOVERY_WARNING_BYTES, "{name}: {size}");
        }
    }

    #[test]
    fn a_batch_keeps_the_one_reference_it_must_and_carries_its_definition() {
        let schemas = Schemas::generate();
        let batch = schemas.command("batch").expect("a command");
        assert_eq!(
            batch.pointer("/properties/commands/items/$ref"),
            Some(&json!("#/$defs/Command"))
        );
        let command = batch.pointer("/$defs/Command").expect("carried");
        assert!(
            command
                .get("oneOf")
                .or_else(|| command.get("anyOf"))
                .is_some()
        );
        let sample = json!({
            "path": "/p",
            "commands": [
                { "op": "addTrack" },
                { "op": "batch", "commands": [{ "op": "addTimeline" }] }
            ]
        });
        check(&batch, &sample, &batch, "batch").expect("fits");
    }
}
