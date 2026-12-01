//! Standalone type generation script for Lingua providers
//!
//! Usage: cargo run --bin generate-types -- [provider]

use big_serde_json as serde_json;
use std::path::PathBuf;
use tool_generator::{generate_all_tool_code, replace_tool_struct_with_enum};

mod schema_converter;
mod tool_generator;
mod typesafe;

fn quicktype_binary() -> Result<PathBuf, Box<dyn std::error::Error>> {
    if let Some(binary) = std::env::var_os("LINGUA_QUICKTYPE_BIN") {
        return Ok(PathBuf::from(binary));
    }

    let binary_name = if cfg!(windows) {
        "quicktype.cmd"
    } else {
        "quicktype"
    };
    let binary = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tools/quicktype/node_modules/.bin")
        .join(binary_name);

    if binary.is_file() {
        return Ok(binary);
    }

    Err(format!(
        "Lingua's pinned quicktype binary is missing at {}. Run `pnpm install` from the repository root",
        binary.display()
    )
    .into())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("❌ Type generation failed: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();

    let provider = if args.len() > 1 {
        &args[1]
    } else {
        println!("Usage: {} [provider]", args[0]);
        println!("Providers: openai, openai-decisions, anthropic, google, typesafe, all");
        std::process::exit(1);
    };

    println!("🔄 Generating types for provider: {}", provider);

    match provider.as_str() {
        "openai" => generate_openai_types()?,
        "openai-decisions" => generate_openai_decisions_types(args.get(2).map(String::as_str))?,
        "anthropic" => generate_anthropic_types()?,
        "google" => generate_google_discovery_types()?,
        "typesafe" => typesafe::generate()?,
        "all" => {
            generate_openai_types()?;
            generate_openai_decisions_types(None)?;
            generate_anthropic_types()?;
            generate_google_discovery_types()?;
            typesafe::generate()?;
        }
        _ => {
            println!("❌ Unknown provider: {}", provider);
            println!(
                "Available providers: openai, openai-decisions, anthropic, google, typesafe, all"
            );
            std::process::exit(1);
        }
    }

    println!("✅ Type generation completed successfully!");
    Ok(())
}

fn generate_openai_types() -> Result<(), Box<dyn std::error::Error>> {
    println!("📦 Generating OpenAI types from OpenAPI spec using quicktype...");

    let spec_file_path = "specs/openai/openapi.yml";

    let openai_spec = match std::fs::read_to_string(spec_file_path) {
        Ok(content) => content,
        Err(e) => {
            return Err(format!("failed to read OpenAPI spec at {spec_file_path}: {e}").into());
        }
    };

    println!("🔍 Parsing YAML OpenAPI spec...");

    let schema: serde_json::Value = match yaml_serde::from_str(&openai_spec) {
        Ok(value) => value,
        Err(e) => return Err(format!("failed to parse OpenAPI spec as YAML: {e}").into()),
    };

    let schemas = schema.get("components").and_then(|c| c.get("schemas"));

    if let Some(_schemas) = schemas {
        println!("✅ Found OpenAI components/schemas section");

        // Generate essential OpenAI types for chat completion APIs using quicktype
        println!("🏗️  Generating essential OpenAI types for chat completions");
        generate_openai_specific_types(&openai_spec)?;
    } else {
        return Err("no components/schemas section found in OpenAPI spec".into());
    }

    Ok(())
}

const OPENAI_DECISIONS_SPEC_PATH: &str = "specs/openai/decisions.yml";
const OPENAI_DECISIONS_PATH: &str = "/decisions";
const OPENAI_DECISIONS_ROOT_TYPES: [&str; 2] = ["DecisionRequest", "DecisionResponse"];

/// Generate OpenAI Decisions API types from `specs/openai/decisions.yml`.
///
/// With `source_spec`, first refresh that file from a full OpenAI OpenAPI spec by
/// copying the `/decisions` path and the schemas its request and response use.
fn generate_openai_decisions_types(
    source_spec: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(source_spec) = source_spec {
        write_openai_decisions_spec(source_spec)?;
    }
    println!("📦 Generating OpenAI Decisions types from {OPENAI_DECISIONS_SPEC_PATH}...");
    let spec: serde_json::Value =
        yaml_serde::from_str(&std::fs::read_to_string(OPENAI_DECISIONS_SPEC_PATH)?)?;
    let schemas = decisions_schema_closure(&spec)?;
    let definitions: serde_json::Map<String, serde_json::Value> = schemas
        .into_iter()
        .map(|(name, schema)| (name, fix_openai_schema_refs(&schema)))
        .collect();
    let root_schema = serde_json::json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "title": "OpenaiDecisionsSchemas",
        "type": "object",
        "properties": {
            "decision_request": {"$ref": "#/definitions/DecisionRequest"},
            "decision_response": {"$ref": "#/definitions/DecisionResponse"}
        },
        "definitions": definitions
    });

    let schema_file = tempfile::Builder::new()
        .prefix("openai_decisions_schemas")
        .suffix(".json")
        .tempfile()?;
    std::fs::write(
        schema_file.path(),
        serde_json::to_string_pretty(&root_schema)?,
    )?;
    let output = std::process::Command::new(quicktype_binary()?)
        .args([
            "--src-lang",
            "schema",
            "--lang",
            "rust",
            "--derive-debug",
            "--derive-clone",
            "--derive-partial-eq",
            "--visibility",
            "public",
            "--density",
            "dense",
            "--top-level",
            "OpenaiDecisionsSchemas",
        ])
        .arg(schema_file.path())
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "quicktype failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }

    let dest_path = "crates/lingua/src/providers/openai/decisions_generated.rs";
    std::fs::write(
        dest_path,
        post_process_quicktype_output_for_openai_decisions(&String::from_utf8(output.stdout)?),
    )?;
    let _ = std::process::Command::new("cargo")
        .args(["fmt", "--", dest_path])
        .output();
    println!("📝 Generated OpenAI Decisions types to: {dest_path}");
    Ok(())
}

fn decisions_schema_closure(
    spec: &serde_json::Value,
) -> Result<serde_json::Map<String, serde_json::Value>, Box<dyn std::error::Error>> {
    let all_schemas = spec
        .get("components")
        .and_then(|components| components.get("schemas"))
        .and_then(serde_json::Value::as_object)
        .ok_or("no components/schemas section found in OpenAPI spec")?;
    let mut schemas = serde_json::Map::new();
    let mut processed = std::collections::HashSet::new();
    for root in OPENAI_DECISIONS_ROOT_TYPES {
        if !all_schemas.contains_key(root) {
            return Err(format!("OpenAPI spec has no {root} schema").into());
        }
        add_openai_schema_with_dependencies(root, all_schemas, &mut schemas, &mut processed);
    }
    let mut sorted: Vec<_> = schemas.into_iter().collect();
    sorted.sort_by(|(a, _), (b, _)| a.cmp(b));
    Ok(sorted.into_iter().collect())
}

fn write_openai_decisions_spec(source_spec: &str) -> Result<(), Box<dyn std::error::Error>> {
    println!("✂️  Extracting the Decisions API from {source_spec}...");
    let spec: serde_json::Value = yaml_serde::from_str(&std::fs::read_to_string(source_spec)?)?;
    let path_item = spec
        .get("paths")
        .and_then(|paths| paths.get(OPENAI_DECISIONS_PATH))
        .ok_or("OpenAPI spec has no /decisions path")?;
    let excerpt = serde_json::json!({
        "openapi": spec.get("openapi"),
        "info": spec.get("info"),
        "servers": spec.get("servers"),
        "paths": { OPENAI_DECISIONS_PATH: path_item },
        "components": { "schemas": decisions_schema_closure(&spec)? }
    });
    let excerpt: ::serde_json::Value = ::serde_json::from_str(&serde_json::to_string(&excerpt)?)?;
    std::fs::write(OPENAI_DECISIONS_SPEC_PATH, yaml_serde::to_string(&excerpt)?)?;
    println!("📝 Wrote {OPENAI_DECISIONS_SPEC_PATH}");
    Ok(())
}

fn post_process_quicktype_output_for_openai_decisions(quicktype_output: &str) -> String {
    let mut processed = quicktype_output.replace(
        "use serde::{Serialize, Deserialize};",
        "use serde::{Deserialize, Serialize};\nuse ts_rs::TS;",
    );
    processed = format!(
        "// Generated OpenAI Decisions API types using quicktype\n// Source: specs/openai/decisions.yml\n#![allow(clippy::large_enum_variant)]\n#![allow(clippy::doc_lazy_continuation)]\n\n{processed}"
    );
    processed = ensure_serde_json_imports(&processed);
    processed = processed.replace(
        "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]",
        "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]",
    );
    processed = add_export_path_to_all_ts_types(&processed, "openai/");
    processed = add_ts_type_annotations(&processed);
    processed = processed.replace(
        "HashMap<String, Option<serde_json::Value>>",
        "serde_json::Map<String, serde_json::Value>",
    );
    processed = processed.replace(
        "AnythingMap(serde_json::Map<String, serde_json::Value>)",
        "#[ts(type = \"Record<string, unknown>\")]\n    AnythingMap(serde_json::Map<String, serde_json::Value>)",
    );
    processed = processed.replace(
        "AnythingMapArray(Vec<serde_json::Map<String, serde_json::Value>>)",
        "#[ts(type = \"Array<Record<string, unknown>>\")]\n    AnythingMapArray(Vec<serde_json::Map<String, serde_json::Value>>)",
    );
    if !processed.contains("HashMap<") {
        processed = processed.replace("use std::collections::HashMap;\n", "");
    }
    processed = add_serde_skip_if_none(&processed);
    processed = processed.replace(
        "pub struct PromptCacheOptions {",
        "#[ts(optional_fields)]\npub struct PromptCacheOptions {",
    );
    // Answers always carry `name`, which is null for unnamed questions.
    processed.replace(
        "pub struct AnswerResource {\n    #[serde(skip_serializing_if = \"Option::is_none\")]\n    pub name: Option<String>,",
        "pub struct AnswerResource {\n    pub name: Option<String>,",
    )
}

fn generate_anthropic_types() -> Result<(), Box<dyn std::error::Error>> {
    println!("📦 Generating Anthropic types from OpenAPI spec...");

    let spec_file_path = "specs/anthropic/openapi.yml";

    let anthropic_spec = std::fs::read_to_string(spec_file_path).map_err(|error| {
        format!(
            "failed to read Anthropic OpenAPI spec at {spec_file_path}: {error}. Run `./pipelines/generate-provider-types.sh anthropic` to download the spec first"
        )
    })?;

    println!("🔍 Parsing JSON OpenAPI spec...");

    let schema: serde_json::Value = serde_json::from_str(&anthropic_spec)
        .map_err(|error| format!("failed to parse Anthropic OpenAPI spec as JSON: {error}"))?;

    let schemas = schema.get("components").and_then(|c| c.get("schemas"));

    if let Some(_schemas) = schemas {
        println!("✅ Found Anthropic components/schemas section");

        // Generate essential Anthropic types for messages API using quicktype
        println!("🏗️  Generating essential Anthropic types for messages API");
        generate_anthropic_specific_types(&anthropic_spec)?;
    } else {
        return Err("no components/schemas section found in Anthropic OpenAPI spec".into());
    }

    Ok(())
}

fn generate_openai_specific_types(openai_spec: &str) -> Result<(), Box<dyn std::error::Error>> {
    println!("🏗️  Using quicktype for OpenAI type generation...");

    // Extract OpenAI OpenAPI spec
    let full_spec: serde_json::Value =
        yaml_serde::from_str(openai_spec).expect("Failed to parse OpenAI OpenAPI spec");

    generate_openai_types_with_quicktype(&serde_json::to_string_pretty(&full_spec)?)?;
    println!("✅ OpenAI types generated successfully with quicktype");
    Ok(())
}

fn generate_openai_types_with_quicktype(
    openapi_spec: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("🔍 Parsing OpenAI OpenAPI spec...");

    let spec: serde_json::Value = serde_json::from_str(openapi_spec)?;

    // Extract essential OpenAI schemas for chat completions
    let essential_schemas = create_essential_openai_schemas(&spec);
    println!("🏗️  Generating OpenAI types with quicktype...");

    // Create a temporary JSON schema file for quicktype
    let temp_schema_path = std::env::temp_dir().join("openai_schemas.json");
    std::fs::write(
        &temp_schema_path,
        serde_json::to_string_pretty(&essential_schemas)?,
    )?;

    // Use quicktype to generate types
    let output = std::process::Command::new(quicktype_binary()?)
        .arg("--src-lang")
        .arg("schema")
        .arg("--lang")
        .arg("rust")
        .arg("--derive-debug")
        .arg("--derive-clone")
        .arg("--derive-partial-eq")
        .arg("--visibility")
        .arg("public")
        .arg("--density")
        .arg("dense")
        .arg(&temp_schema_path)
        .output();

    let quicktype_output = match output {
        Ok(output) => {
            if output.status.success() {
                String::from_utf8(output.stdout)?
            } else {
                return Err(format!(
                    "quicktype failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                )
                .into());
            }
        }
        Err(e) => return Err(format!("Failed to run quicktype: {}", e).into()),
    };

    // Clean up temp file
    let _ = std::fs::remove_file(&temp_schema_path);

    // Post-process the quicktype output
    let mut processed_output = post_process_quicktype_output_for_openai(&quicktype_output);

    // Quicktype generates a flat `pub struct Tool` with all fields optional, but the
    // OpenAPI spec defines Tool as a discriminated union (anyOf with a "type" tag).
    // We replace quicktype's struct with a proper Rust enum using #[serde(tag = "type")]
    // so each tool variant (function, web_search, code_interpreter, etc.) serializes
    // correctly with its specific fields.
    if let Ok(tool_code) = generate_all_tool_code("openai", &spec) {
        processed_output = replace_tool_struct_with_enum(&processed_output, &tool_code);
    }

    let dest_path = "crates/lingua/src/providers/openai/generated.rs";

    // Create directory if needed
    if let Some(parent) = std::path::Path::new(dest_path).parent() {
        std::fs::create_dir_all(parent)?;
    }

    // Write generated types
    std::fs::write(dest_path, &processed_output)?;

    // Format with cargo fmt
    let _ = std::process::Command::new("cargo")
        .args(["fmt", "--", dest_path])
        .output();

    println!("📝 Generated OpenAI types to: {}", dest_path);

    Ok(())
}

fn create_essential_openai_schemas(spec: &serde_json::Value) -> serde_json::Value {
    // Simplified approach: just specify input/output types, let dependency resolution handle the rest
    let chat_request_type = "CreateChatCompletionRequest";
    let chat_response_type = "CreateChatCompletionResponse";
    let chat_stream_response_type = "CreateChatCompletionStreamResponse";
    let responses_request_type = "CreateResponse";
    let responses_response_type = "Response";

    let default_map = serde_json::Map::new();
    let mut all_schemas = spec
        .get("components")
        .and_then(|c| c.get("schemas"))
        .and_then(|s| s.as_object())
        .unwrap_or(&default_map)
        .clone();

    all_schemas
        .get_mut("InputItem")
        .and_then(|schema| schema.get_mut("oneOf"))
        .and_then(serde_json::Value::as_array_mut)
        .expect("OpenAI input item schema must be a union")
        .push(serde_json::json!({
            "$ref": "#/components/schemas/BetaAgentMessageItemParam"
        }));

    let mut essential_schemas = serde_json::Map::new();
    let mut processed = std::collections::HashSet::new();

    // Add chat completion types with their dependencies
    add_openai_schema_with_dependencies(
        chat_request_type,
        &all_schemas,
        &mut essential_schemas,
        &mut processed,
    );
    add_openai_schema_with_dependencies(
        chat_response_type,
        &all_schemas,
        &mut essential_schemas,
        &mut processed,
    );
    add_openai_schema_with_dependencies(
        chat_stream_response_type,
        &all_schemas,
        &mut essential_schemas,
        &mut processed,
    );

    // Add responses API types with their dependencies
    add_openai_schema_with_dependencies(
        responses_request_type,
        &all_schemas,
        &mut essential_schemas,
        &mut processed,
    );
    add_openai_schema_with_dependencies(
        responses_response_type,
        &all_schemas,
        &mut essential_schemas,
        &mut processed,
    );

    // Fix all $ref paths to point to #/definitions/ instead of #/components/schemas/
    let mut fixed_schemas = serde_json::Map::new();
    for (name, schema) in essential_schemas {
        fixed_schemas.insert(name, fix_openai_schema_refs(&schema));
    }

    // Create a clean root schema with separated input/output types for both APIs
    let root_schema = serde_json::json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "oneOf": [
            {
                "title": "ChatCompletionTypes",
                "type": "object",
                "properties": {
                    "chat_request": {"$ref": "#/definitions/CreateChatCompletionRequest"},
                    "chat_response": {"$ref": "#/definitions/CreateChatCompletionResponse"},
                    "chat_stream_response": {"$ref": "#/definitions/CreateChatCompletionStreamResponse"}
                }
            },
            {
                "title": "ResponsesTypes",
                "type": "object",
                "properties": {
                    "responses_request": {"$ref": "#/definitions/CreateResponse"},
                    "responses_response": {"$ref": "#/definitions/Response"}
                }
            }
        ],
        "definitions": fixed_schemas
    });

    root_schema
}

fn add_openai_schema_with_dependencies(
    type_name: &str,
    all_schemas: &serde_json::Map<String, serde_json::Value>,
    essential_schemas: &mut serde_json::Map<String, serde_json::Value>,
    processed: &mut std::collections::HashSet<String>,
) {
    if processed.contains(type_name) {
        return;
    }

    processed.insert(type_name.to_string());

    if let Some(schema) = all_schemas.get(type_name) {
        essential_schemas.insert(type_name.to_string(), schema.clone());

        let mut refs = std::collections::HashSet::new();
        extract_schema_refs(schema, &mut refs);

        for ref_name in refs {
            add_openai_schema_with_dependencies(
                &ref_name,
                all_schemas,
                essential_schemas,
                processed,
            );
        }
    }
}

fn fix_openai_schema_refs(schema: &serde_json::Value) -> serde_json::Value {
    match schema {
        serde_json::Value::Object(obj) => {
            let mut fixed_obj = serde_json::Map::new();

            for (key, value) in obj {
                if key == "$ref" {
                    if let Some(ref_str) = value.as_str() {
                        if ref_str.starts_with("#/components/schemas/") {
                            let new_ref =
                                ref_str.replace("#/components/schemas/", "#/definitions/");
                            fixed_obj.insert(key.clone(), serde_json::Value::String(new_ref));
                        } else {
                            fixed_obj.insert(key.clone(), value.clone());
                        }
                    } else {
                        fixed_obj.insert(key.clone(), value.clone());
                    }
                } else {
                    fixed_obj.insert(key.clone(), fix_openai_schema_refs(value));
                }
            }

            serde_json::Value::Object(fixed_obj)
        }
        serde_json::Value::Array(arr) => {
            let fixed_arr: Vec<serde_json::Value> =
                arr.iter().map(fix_openai_schema_refs).collect();
            serde_json::Value::Array(fixed_arr)
        }
        other => other.clone(),
    }
}

// Extract schema references helper function (used by both OpenAI and Anthropic)
fn extract_schema_refs(value: &serde_json::Value, refs: &mut std::collections::HashSet<String>) {
    match value {
        serde_json::Value::Object(obj) => {
            // Check for $ref
            if let Some(ref_value) = obj.get("$ref")
                && let Some(ref_str) = ref_value.as_str()
                && let Some(type_name) = extract_type_name_from_ref(ref_str)
            {
                refs.insert(type_name);
            }

            // Recurse into all object values
            for (_, v) in obj {
                extract_schema_refs(v, refs);
            }
        }
        serde_json::Value::Array(arr) => {
            // Recurse into all array elements
            for item in arr {
                extract_schema_refs(item, refs);
            }
        }
        _ => {}
    }
}

fn extract_type_name_from_ref(ref_str: &str) -> Option<String> {
    // Extract type name from refs like "#/components/schemas/ChatCompletionRequestMessage"
    ref_str
        .rfind('/')
        .map(|last_slash| ref_str[last_slash + 1..].to_string())
}

fn generate_anthropic_specific_types(
    anthropic_spec: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("🏗️  Using quicktype for Anthropic type generation...");

    // Extract Anthropic OpenAPI spec
    let full_spec: serde_json::Value = serde_json::from_str(anthropic_spec)?;

    generate_anthropic_types_with_quicktype(&serde_json::to_string_pretty(&full_spec)?)?;
    println!("✅ Anthropic types generated successfully with quicktype");
    Ok(())
}

fn generate_anthropic_types_with_quicktype(
    openapi_spec: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("🔍 Parsing Anthropic OpenAPI spec...");

    let spec: serde_json::Value = serde_json::from_str(openapi_spec)?;

    // Extract essential Anthropic schemas for messages API
    let essential_schemas = create_essential_anthropic_schemas(&spec);

    println!("🏗️  Generating Anthropic types with quicktype...");

    // Create a temporary JSON schema file for quicktype
    let temp_schema_path = std::env::temp_dir().join("anthropic_schemas.json");
    let schema_json = serde_json::to_string_pretty(&essential_schemas)?;

    std::fs::write(&temp_schema_path, &schema_json)?;

    // Use quicktype to generate types - specify just one main type to avoid merging
    let output = std::process::Command::new(quicktype_binary()?)
        .arg("--src-lang")
        .arg("schema")
        .arg("--lang")
        .arg("rust")
        .arg("--derive-debug")
        .arg("--derive-clone")
        .arg("--derive-partial-eq")
        .arg("--visibility")
        .arg("public")
        .arg("--density")
        .arg("dense")
        .arg(&temp_schema_path)
        .output();

    let quicktype_output = match output {
        Ok(output) => {
            if output.status.success() {
                String::from_utf8(output.stdout)?
            } else {
                return Err(format!(
                    "quicktype failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                )
                .into());
            }
        }
        Err(e) => return Err(format!("Failed to run quicktype: {}", e).into()),
    };

    // Clean up temp file
    let _ = std::fs::remove_file(&temp_schema_path);

    // Post-process the quicktype output
    let mut processed_output = post_process_quicktype_output_for_anthropic(&quicktype_output)?;

    // Quicktype generates a flat `pub struct Tool` with all fields optional, but the
    // OpenAPI spec defines Tool as a discriminated union (oneOf with a "type" tag).
    // We replace quicktype's struct with a proper Rust enum using #[serde(tag = "type")]
    // so each tool variant (custom, computer, text_editor, etc.) serializes correctly
    // with its specific fields.
    if let Ok(tool_code) = generate_all_tool_code("anthropic", &spec) {
        processed_output = replace_tool_struct_with_enum(&processed_output, &tool_code);
    }
    processed_output = add_anthropic_tool_search_tool_variants(&processed_output);

    let dest_path = "crates/lingua/src/providers/anthropic/generated.rs";

    // Create directory if needed
    if let Some(parent) = std::path::Path::new(dest_path).parent() {
        std::fs::create_dir_all(parent)?;
    }

    // Write generated types
    std::fs::write(dest_path, &processed_output)?;

    // Format with cargo fmt
    let _ = std::process::Command::new("cargo")
        .args(["fmt", "--", dest_path])
        .output();

    println!("📝 Generated Anthropic types to: {}", dest_path);

    Ok(())
}

fn create_essential_anthropic_schemas(spec: &serde_json::Value) -> serde_json::Value {
    // Automated approach: Preprocess schema to separate request/response types
    preprocess_anthropic_schema_for_separation(spec)
}

fn preprocess_anthropic_schema_for_separation(spec: &serde_json::Value) -> serde_json::Value {
    println!("🔧 Preprocessing Anthropic schema for request/response separation...");

    let default_map = serde_json::Map::new();
    let all_schemas = spec
        .get("components")
        .and_then(|c| c.get("schemas"))
        .and_then(|s| s.as_object())
        .unwrap_or(&default_map);

    // Step 1: Analyze endpoints to identify request vs response schemas
    let (request_schemas, response_schemas) = analyze_anthropic_endpoints(spec);

    println!(
        "🔍 Identified {} request schemas, {} response schemas",
        request_schemas.len(),
        response_schemas.len()
    );

    let mut separated_schemas = serde_json::Map::new();

    // Step 2: Recursively add all dependencies for the original schemas.
    // Tool schemas will be pulled in automatically via $ref links from CreateMessageParams.
    for schema_name in &request_schemas {
        add_dependencies_recursively(schema_name, all_schemas, &mut separated_schemas);
    }
    for schema_name in &response_schemas {
        add_dependencies_recursively(schema_name, all_schemas, &mut separated_schemas);
    }

    // Step 3: Now clean the main request/response schemas to remove conflicting fields
    for schema_name in &request_schemas {
        if let Some(schema) = separated_schemas.get(schema_name) {
            let cleaned_schema = remove_response_fields_from_schema(schema);
            separated_schemas.insert(schema_name.clone(), cleaned_schema);
        }
    }

    for schema_name in &response_schemas {
        if let Some(schema) = separated_schemas.get(schema_name) {
            let cleaned_schema = remove_request_fields_from_schema(schema);
            separated_schemas.insert(schema_name.clone(), cleaned_schema);
        }
    }

    // Step 5: Create root schema with separated types
    // Use a different approach: create separate top-level object types to avoid merging
    let root_schema = serde_json::json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "oneOf": [
            {
                "title": "RequestType",
                "type": "object",
                "properties": {
                    "request": {"$ref": "#/definitions/CreateMessageParams"}
                }
            },
            {
                "title": "ResponseType",
                "type": "object",
                "properties": {
                    "response": {"$ref": "#/definitions/Message"}
                }
            },
        ],
        "definitions": separated_schemas
    });

    root_schema
}

fn analyze_anthropic_endpoints(spec: &serde_json::Value) -> (Vec<String>, Vec<String>) {
    let mut request_schemas = Vec::new();
    let mut response_schemas = Vec::new();

    // Analyze the /v1/messages endpoint
    if let Some(paths) = spec.get("paths")
        && let Some(messages_path) = paths.get("/v1/messages")
        && let Some(post_op) = messages_path.get("post")
    {
        // Extract request schema from requestBody
        if let Some(request_body) = post_op.get("requestBody")
            && let Some(content) = request_body.get("content")
            && let Some(json_content) = content.get("application/json")
            && let Some(schema) = json_content.get("schema")
            && let Some(schema_ref) = schema.get("$ref")
            && let Some(schema_name) =
                extract_schema_name_from_ref(schema_ref.as_str().unwrap_or(""))
        {
            request_schemas.push(schema_name);
        }

        // Extract response schemas from responses
        if let Some(responses) = post_op.get("responses")
            && let Some(success_response) = responses.get("200")
            && let Some(content) = success_response.get("content")
            && let Some(json_content) = content.get("application/json")
            && let Some(schema) = json_content.get("schema")
            && let Some(schema_ref) = schema.get("$ref")
            && let Some(schema_name) =
                extract_schema_name_from_ref(schema_ref.as_str().unwrap_or(""))
        {
            response_schemas.push(schema_name);
        }
    }

    println!("🔍 Found request schemas: {:?}", request_schemas);
    println!("🔍 Found response schemas: {:?}", response_schemas);

    (request_schemas, response_schemas)
}

fn extract_schema_name_from_ref(ref_str: &str) -> Option<String> {
    // Extract schema name from "#/components/schemas/CreateMessageParams"
    ref_str
        .rfind('/')
        .map(|last_slash| ref_str[last_slash + 1..].to_string())
}

fn remove_response_fields_from_schema(schema: &serde_json::Value) -> serde_json::Value {
    let mut cleaned_schema = schema.clone();

    // Fields that should NOT be in request schemas
    let response_only_fields = [
        "id",
        "created",
        "choices",
        "usage",
        "system_fingerprint",
        "content",
        "role",
        "stop_reason",
        "stop_sequence",
        "type",
    ];

    if let Some(properties) = cleaned_schema.get_mut("properties")
        && let Some(props_obj) = properties.as_object_mut()
    {
        for field_name in &response_only_fields {
            props_obj.remove(*field_name);
        }
    }

    // Remove response fields from required array
    if let Some(required) = cleaned_schema.get_mut("required")
        && let Some(required_array) = required.as_array_mut()
    {
        required_array.retain(|item| {
            if let Some(field_name) = item.as_str() {
                !response_only_fields.contains(&field_name)
            } else {
                true
            }
        });
    }

    cleaned_schema
}

fn remove_request_fields_from_schema(schema: &serde_json::Value) -> serde_json::Value {
    let mut cleaned_schema = schema.clone();

    // Fields that should NOT be in response schemas
    let request_only_fields = [
        "messages",
        "max_tokens",
        "temperature",
        "top_p",
        "top_k",
        "stream",
        "stop_sequences",
        "system",
        "tools",
        "tool_choice",
        "frequency_penalty",
        "presence_penalty",
        "logit_bias",
        "user",
    ];

    if let Some(properties) = cleaned_schema.get_mut("properties")
        && let Some(props_obj) = properties.as_object_mut()
    {
        for field_name in &request_only_fields {
            props_obj.remove(*field_name);
        }
    }

    // Remove request fields from required array
    if let Some(required) = cleaned_schema.get_mut("required")
        && let Some(required_array) = required.as_array_mut()
    {
        required_array.retain(|item| {
            if let Some(field_name) = item.as_str() {
                !request_only_fields.contains(&field_name)
            } else {
                true
            }
        });
    }

    cleaned_schema
}

fn add_dependencies_recursively(
    schema_name: &str,
    all_schemas: &serde_json::Map<String, serde_json::Value>,
    separated_schemas: &mut serde_json::Map<String, serde_json::Value>,
) {
    // Skip if already processed
    if separated_schemas.contains_key(schema_name) {
        return;
    }

    // Add the schema itself
    if let Some(schema) = all_schemas.get(schema_name) {
        let fixed_schema = fix_anthropic_schema_refs(schema);
        separated_schemas.insert(schema_name.to_string(), fixed_schema.clone());

        // Find all references in this schema and recursively add them
        let mut refs = std::collections::HashSet::new();
        extract_schema_refs(&fixed_schema, &mut refs);

        for ref_name in refs {
            add_dependencies_recursively(&ref_name, all_schemas, separated_schemas);
        }
    }
}

fn fix_anthropic_schema_refs(schema: &serde_json::Value) -> serde_json::Value {
    match schema {
        serde_json::Value::Object(obj) => {
            let mut fixed_obj = serde_json::Map::new();

            for (key, value) in obj {
                if key == "$ref" {
                    if let Some(ref_str) = value.as_str() {
                        // Fix the reference path
                        if ref_str.starts_with("#/components/schemas/") {
                            let new_ref =
                                ref_str.replace("#/components/schemas/", "#/definitions/");
                            fixed_obj.insert(key.clone(), serde_json::Value::String(new_ref));
                        } else {
                            fixed_obj.insert(key.clone(), value.clone());
                        }
                    } else {
                        fixed_obj.insert(key.clone(), value.clone());
                    }
                } else {
                    let fixed_value = fix_anthropic_schema_refs(value);

                    if key == "type"
                        && fixed_value == serde_json::Value::String("unknown".to_string())
                        && obj.get("$ref").is_some()
                    {
                        continue;
                    } else if key == "type" && fixed_value.is_null() {
                        if obj.get("enum").is_some() {
                            fixed_obj.insert(
                                key.clone(),
                                serde_json::Value::String("string".to_string()),
                            );
                        } else if obj.get("anyOf").is_some() || obj.get("oneOf").is_some() {
                            continue; // Skip null type for union types
                        } else {
                            fixed_obj.insert(
                                key.clone(),
                                serde_json::Value::String("object".to_string()),
                            );
                        }
                    } else {
                        fixed_obj.insert(key.clone(), fixed_value);
                    }
                }
            }

            serde_json::Value::Object(fixed_obj)
        }
        serde_json::Value::Array(arr) => {
            let fixed_arr: Vec<serde_json::Value> =
                arr.iter().map(fix_anthropic_schema_refs).collect();
            serde_json::Value::Array(fixed_arr)
        }
        other => other.clone(),
    }
}

/// Ensures serde_json imports are present after the last use statement
/// This handles the case where imports need to be added after header prepending
fn ensure_serde_json_imports(content: &str) -> String {
    // Check if imports already exist
    if content.contains("use crate::serde_json;") {
        return content.to_string();
    }

    let lines: Vec<&str> = content.lines().collect();
    let mut new_lines = Vec::new();
    let mut imports_added = false;

    for (i, line) in lines.iter().enumerate() {
        new_lines.push(line.to_string());

        // Add serde_json imports after the last use statement
        if !imports_added && line.starts_with("use ") && !line.contains("crate::serde_json") {
            // Check if next line is also a use statement (not a comment or blank)
            let next_is_use = lines
                .get(i + 1)
                .map(|l| l.trim_start().starts_with("use "))
                .unwrap_or(false);

            if !next_is_use {
                // This is the last use statement, add serde_json module import
                // Note: We only import the module, not Value specifically, to avoid name conflicts
                // with provider-defined Value types
                new_lines.push("use crate::serde_json;".to_string());
                imports_added = true;
            }
        }
    }

    new_lines.join("\n")
}

fn post_process_quicktype_output_for_anthropic(quicktype_output: &str) -> Result<String, String> {
    let mut processed = quicktype_output.to_string();

    // Add ts-rs import
    let lines: Vec<&str> = processed.lines().collect();
    let mut new_lines = Vec::new();
    let mut ts_import_added = false;

    for (i, line) in lines.iter().enumerate() {
        new_lines.push(line.to_string());

        // Add ts-rs import after the last use statement
        if !ts_import_added && line.starts_with("use ") {
            // Check if next line is also a use statement
            let next_is_use = lines
                .get(i + 1)
                .map(|l| l.starts_with("use "))
                .unwrap_or(false);
            if !next_is_use {
                // This is the last use statement, add ts-rs import
                new_lines.push("use ts_rs::TS;".to_string());
                // Note: serde_json imports are added later by ensure_serde_json_imports()
                ts_import_added = true;
            }
        }
    }
    processed = new_lines.join("\n");

    // Add proper header with clippy allows for generated code
    processed = format!(
        "// Generated Anthropic types using quicktype\n// Essential types for Elmir Anthropic integration\n#![allow(non_camel_case_types)]\n#![allow(clippy::large_enum_variant)]\n#![allow(clippy::doc_lazy_continuation)]\n\n{}",
        processed
    );

    // Ensure serde_json imports are present after the header
    // This fixes the import location after header prepending
    processed = ensure_serde_json_imports(&processed);

    // Add TS derive to all structs and enums
    processed = processed.replace(
        "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]",
        "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]",
    );

    // Add export_to path to all derived TS types so they export to the correct subdirectory
    // Note that we add this to *all* derived TS types so that any transitive dependencies
    // that get exported also land in this directory
    processed = add_export_path_to_all_ts_types(&processed, "anthropic/");

    // Only export entry point types that are actually used in our public API
    // ts-rs will automatically export their transitive dependencies to the same directory
    let entry_points = vec![
        "InputMessage", // Used by linguaToAnthropicMessages
    ];
    processed = add_ts_export_to_types(&processed, &entry_points, "anthropic/");

    // Fix HashMap to serde_json::Map for proper JavaScript object serialization
    // This ensures that JSON objects serialize to plain JS objects {} instead of Maps
    processed = processed.replace(
        "HashMap<String, Option<serde_json::Value>>",
        "serde_json::Map<String, serde_json::Value>",
    );
    processed = processed.replace(
        "HashMap<String, serde_json::Value>",
        "serde_json::Map<String, serde_json::Value>",
    );
    processed = processed.replace(
        "AnythingMap(serde_json::Map<String, serde_json::Value>)",
        "#[ts(type = \"Record<string, unknown>\")]\n    AnythingMap(serde_json::Map<String, serde_json::Value>)",
    );
    processed = processed.replace(
        "pub allowed_callers: Option<Vec<serde_json::Value>>,",
        "pub allowed_callers: Option<Vec<AllowedCaller>>,",
    );
    // Remove HashMap import if it's no longer needed
    processed = processed.replace("use std::collections::HashMap;\n", "");

    // Add ts-rs type annotations for serde_json types to generate better TypeScript.
    // This must happen after HashMap-to-Map replacements so nested map fields are covered.
    processed = add_ts_type_annotations(&processed);

    // Fix specific type mappings that quicktype might miss - be very specific to avoid over-replacement
    // Only replace serde_json::Value in error_code fields, not in general input/properties fields
    processed = processed.replace(
        "pub error_code: serde_json::Value",
        "pub error_code: WebSearchToolResultErrorCode",
    );

    // Ensure proper serde attributes for discriminated unions
    if processed.contains("ContentBlock") && processed.contains("#[derive(") {
        processed = processed.replace(
            "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]\npub enum ContentBlock",
            "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]\n#[serde(tag = \"type\")]\npub enum ContentBlock"
        );
    }

    // Add serde skip_serializing_if for Optional fields
    processed = add_serde_skip_if_none(&processed);

    // Pin the names quicktype invents for merged/anonymous schemas so that spec
    // restructuring does not rename Lingua's provider API surface.
    processed = stabilize_anthropic_generated_names(&processed)?;

    Ok(processed)
}

/// Public Anthropic type names, keyed by the structural name quicktype derives today.
///
/// quicktype names a merged `oneOf` member or an anonymous subschema from its position
/// in the document rather than from its schema title, so relocating a subschema renames
/// a Rust type whose wire shape never moved, and frees the vacated name to rebind to an
/// unrelated schema. Pinning the emitted name keeps the public surface addressable and
/// turns the next restructuring into a generation-time failure.
const ANTHROPIC_PUBLIC_TYPE_NAMES: &[(&str, &str)] = &[
    // Request message content, renamed when the request block union was relocated.
    ("InputMessageContent", "MessageContent"),
    ("InputMessageRole", "MessageRole"),
    ("Block", "InputContentBlock"),
    ("BlockType", "InputContentBlockType"),
    ("BlockContent", "InputContentBlockContent"),
    // `Block` was vacated by the rename above and rebound to the tool-result block.
    ("ContentElement", "Block"),
    ("TBlock", "RequestTextBlock"),
    ("Content", "Base64ImageSourceContent"),
    ("ContainerClass", "Container"),
    ("StopDetails", "RefusalStopDetails"),
    ("StopDetailsType", "RefusalStopDetailsType"),
    // Per-member toolset configuration, named from the merged browser/computer schemas.
    ("ErToolsetConfigs", "ToolsetConfigs"),
    ("ErDoubleClickConfig", "DoubleClickConfig"),
    ("ErHoldKeyConfig", "HoldKeyConfig"),
    ("ErKeyConfig", "KeyConfig"),
    ("ErLeftClickConfig", "LeftClickConfig"),
    ("ErLeftClickDragConfig", "LeftClickDragConfig"),
    ("ErLeftMouseDownConfig", "LeftMouseDownConfig"),
    ("ErLeftMouseUpConfig", "LeftMouseUpConfig"),
    ("ErMiddleClickConfig", "MiddleClickConfig"),
    ("ErMouseMoveConfig", "MouseMoveConfig"),
    ("ErRightClickConfig", "RightClickConfig"),
    ("ErScreenshotConfig", "ScreenshotConfig"),
    ("ErScrollConfig", "ScrollConfig"),
    ("ErTripleClickConfig", "TripleClickConfig"),
    ("ErTypeConfig", "TypeConfig"),
    ("ErWaitConfig", "WaitConfig"),
    ("ErZoomConfig", "ZoomConfig"),
];

/// Struct fields quicktype names after the structural name of their owner, listed as
/// `(quicktype struct, quicktype field, public field)`. The wire name lives in
/// `#[serde(rename = ...)]`, so only the Rust identifier moves.
const ANTHROPIC_PUBLIC_FIELD_NAMES: &[(&str, &str, &str)] = &[
    ("Block", "block_type", "input_content_block_type"),
    ("TBlock", "t_block_type", "request_text_block_type"),
    (
        "StopDetails",
        "stop_details_type",
        "refusal_stop_details_type",
    ),
    (
        "ErToolsetConfigs",
        "er_toolset_configs_type",
        "toolset_configs_type",
    ),
];

/// Enum variants quicktype names after the structural name of their payload, listed as
/// `(quicktype enum, quicktype variant, public variant)`. These unions are `untagged`,
/// so the variant identifier carries no wire meaning.
const ANTHROPIC_PUBLIC_VARIANT_NAMES: &[(&str, &str, &str)] = &[
    (
        "InputMessageContent",
        "BlockArray",
        "InputContentBlockArray",
    ),
    ("BlockContent", "ContentElementArray", "BlockArray"),
    ("System", "TBlockArray", "RequestTextBlockArray"),
];

/// Name shapes quicktype falls back to when it has no schema title to work from. A type
/// matching one of these has been named after the document's structure, so it would
/// rebind on the next restructuring; it must be pinned in
/// [`ANTHROPIC_PUBLIC_TYPE_NAMES`] instead of being exported.
fn is_structural_placeholder_type_name(type_name: &str) -> bool {
    let filler_prefixed = type_name
        .strip_prefix("Er")
        .is_some_and(|rest| rest.starts_with(|character: char| character.is_ascii_uppercase()));

    filler_prefixed || type_name.ends_with("Class") || type_name.ends_with("Element")
}

/// Keeps the Anthropic generated API surface stable across quicktype naming churn.
///
/// Every rename is required: when quicktype stops emitting a structural name, or the
/// public name it should take is already occupied, generation fails instead of silently
/// shipping a renamed or rebound public type.
fn stabilize_anthropic_generated_names(processed: &str) -> Result<String, String> {
    let mut processed = processed.to_string();

    for (struct_name, current_field, public_field) in ANTHROPIC_PUBLIC_FIELD_NAMES {
        let renamed = rename_struct_field(&processed, struct_name, current_field, public_field);
        if renamed == processed {
            return Err(format!(
                "Anthropic generated name normalization: quicktype no longer emits field `{current_field}` on `{struct_name}`; re-pin it against the current output"
            ));
        }
        processed = renamed;
    }

    for (enum_name, current_variant, public_variant) in ANTHROPIC_PUBLIC_VARIANT_NAMES {
        let renamed = rename_enum_variant(&processed, enum_name, current_variant, public_variant);
        if renamed == processed {
            return Err(format!(
                "Anthropic generated name normalization: quicktype no longer emits variant `{current_variant}` on `{enum_name}`; re-pin it against the current output"
            ));
        }
        processed = renamed;
    }

    processed = rename_anthropic_public_types(&processed)?;

    let unpinned: Vec<&str> = anthropic_defined_type_names(&processed)
        .into_iter()
        .filter(|type_name| is_structural_placeholder_type_name(type_name))
        .collect();
    if !unpinned.is_empty() {
        return Err(format!(
            "Anthropic generated name normalization: quicktype derived {} from document structure; add them to ANTHROPIC_PUBLIC_TYPE_NAMES",
            unpinned.join(", ")
        ));
    }

    Ok(processed)
}

/// Applies [`ANTHROPIC_PUBLIC_TYPE_NAMES`] in a single pass so that names which swap
/// places (`Block` -> `InputContentBlock` while `ContentElement` -> `Block`) resolve
/// against the original output rather than an intermediate state.
fn rename_anthropic_public_types(processed: &str) -> Result<String, String> {
    let renames: std::collections::HashMap<&str, &str> =
        ANTHROPIC_PUBLIC_TYPE_NAMES.iter().copied().collect();

    for (structural_name, public_name) in ANTHROPIC_PUBLIC_TYPE_NAMES {
        if !contains_rust_type_definition(processed, structural_name) {
            return Err(format!(
                "Anthropic generated name normalization: quicktype no longer emits `{structural_name}`; re-pin `{public_name}` against the current output"
            ));
        }
        if !renames.contains_key(public_name)
            && contains_rust_type_definition(processed, public_name)
        {
            return Err(format!(
                "Anthropic generated name normalization: `{public_name}` is already defined, so renaming `{structural_name}` would collide"
            ));
        }
    }

    Ok(rename_rust_identifiers(processed, &renames))
}

fn anthropic_defined_type_names(source: &str) -> Vec<&str> {
    source
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim_start();
            ["pub struct ", "pub enum ", "pub type "]
                .iter()
                .find_map(|prefix| trimmed.strip_prefix(prefix))
        })
        .map(|rest| {
            rest.split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
                .next()
                .unwrap_or_default()
        })
        .filter(|type_name| !type_name.is_empty())
        .collect()
}

/// Rewrites whole Rust identifiers in type position.
///
/// Comments and string literals are left alone so that prose and
/// `#[serde(rename = "...")]` wire names are never touched, and the leading identifier
/// of an enum variant is left alone because `rename_all` derives its wire value from
/// that identifier — renaming it would move the wire shape, not just the Rust name.
fn rename_rust_identifiers(
    source: &str,
    renames: &std::collections::HashMap<&str, &str>,
) -> String {
    let mut rewritten_lines = Vec::new();
    let mut enum_body_depth = 0usize;

    for line in source.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") {
            rewritten_lines.push(line.to_string());
            continue;
        }

        let declares_variant =
            enum_body_depth > 0 && trimmed.starts_with(|character: char| character.is_uppercase());
        rewritten_lines.push(rename_identifiers_in_line(line, renames, declares_variant));

        if enum_body_depth == 0 {
            if trimmed.starts_with("pub enum ") {
                enum_body_depth = trimmed.matches('{').count();
            }
        } else {
            enum_body_depth += trimmed.matches('{').count();
            enum_body_depth = enum_body_depth.saturating_sub(trimmed.matches('}').count());
        }
    }

    rewritten_lines.join("\n")
}

fn rename_identifiers_in_line(
    line: &str,
    renames: &std::collections::HashMap<&str, &str>,
    skip_leading_identifier: bool,
) -> String {
    let mut rewritten = String::with_capacity(line.len());
    let mut identifier = String::new();
    let mut seen_identifier = false;
    let mut in_string = false;
    let mut escaped = false;

    let flush = |identifier: &mut String, seen_identifier: &mut bool, out: &mut String| {
        if identifier.is_empty() {
            return;
        }
        let keep_as_is = skip_leading_identifier && !*seen_identifier;
        *seen_identifier = true;
        if keep_as_is {
            out.push_str(identifier);
        } else {
            out.push_str(
                renames
                    .get(identifier.as_str())
                    .copied()
                    .unwrap_or(identifier),
            );
        }
        identifier.clear();
    };

    for character in line.chars() {
        if in_string {
            rewritten.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }

        if character.is_alphanumeric() || character == '_' {
            identifier.push(character);
            continue;
        }

        flush(&mut identifier, &mut seen_identifier, &mut rewritten);
        rewritten.push(character);
        if character == '"' {
            in_string = true;
        }
    }

    flush(&mut identifier, &mut seen_identifier, &mut rewritten);

    rewritten
}

fn add_anthropic_tool_search_tool_variants(processed: &str) -> String {
    // Nothing to do if the tool_search variants are already wired into the Tool enum.
    if processed.contains("ToolSearchToolBm25(ToolSearchTool)") {
        return processed.to_string();
    }

    let tool_search_struct = r#"#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ToolSearchTool {
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
}

"#;

    // quicktype now emits its own `ToolSearchTool` struct (the spec references
    // tool_search tools directly), so only inject our definition when it is missing
    // to avoid producing a duplicate type.
    let mut with_struct = processed.to_string();
    if !with_struct.contains("pub struct ToolSearchTool") {
        with_struct = with_struct.replace(
            "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]\n#[serde(tag = \"type\")]\n#[ts(export_to = \"anthropic/\")]\npub enum Tool {",
            &format!(
                "{}#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]\n#[serde(tag = \"type\")]\n#[ts(export_to = \"anthropic/\")]\npub enum Tool {{",
                tool_search_struct
            ),
        );
    }

    // Inject the tool_search variants immediately before the untagged `Custom` fallback.
    // Anchoring on the `Custom` variant (rather than a specific web_search version) keeps
    // this robust as the spec keeps adding new dated server-tool variants to the enum.
    with_struct.replace(
        "    #[serde(untagged)]\n    Custom(CustomTool),",
        "    #[serde(rename = \"tool_search_tool_bm25\")]\n    ToolSearchToolBm25(ToolSearchTool),\n\n    #[serde(rename = \"tool_search_tool_bm25_20251119\")]\n    ToolSearchToolBm2520251119(ToolSearchTool),\n\n    #[serde(rename = \"tool_search_tool_regex\")]\n    ToolSearchToolRegex(ToolSearchTool),\n\n    #[serde(rename = \"tool_search_tool_regex_20251119\")]\n    ToolSearchToolRegex20251119(ToolSearchTool),\n\n    #[serde(untagged)]\n    Custom(CustomTool),",
    )
}

fn post_process_quicktype_output_for_openai(quicktype_output: &str) -> String {
    let mut processed = quicktype_output.to_string();

    // Add ts-rs import
    let lines: Vec<&str> = processed.lines().collect();
    let mut new_lines = Vec::new();
    let mut ts_import_added = false;

    for (i, line) in lines.iter().enumerate() {
        new_lines.push(line.to_string());

        // Add ts-rs import after the last use statement
        if !ts_import_added && line.starts_with("use ") {
            // Check if next line is also a use statement
            let next_is_use = lines
                .get(i + 1)
                .map(|l| l.starts_with("use "))
                .unwrap_or(false);
            if !next_is_use {
                // This is the last use statement, add ts-rs import
                new_lines.push("use ts_rs::TS;".to_string());
                ts_import_added = true;
            }
        }
    }
    processed = new_lines.join("\n");

    // Add proper header with clippy allows for generated code
    processed = format!(
        "// Generated OpenAI types using quicktype\n// Essential types for Elmir OpenAI integration\n#![allow(clippy::large_enum_variant)]\n#![allow(clippy::doc_lazy_continuation)]\n\n{}",
        processed
    );

    // Ensure serde_json imports are present after the header
    // This fixes the import location after header prepending
    processed = ensure_serde_json_imports(&processed);

    // Add TS derive to all structs and enums
    processed = processed.replace(
        "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]",
        "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]",
    );

    // Add export_to path to all derived TS types so they export to the correct subdirectory
    // Note that we add this to *all* derived TS types so that any transitive dependencies
    // that get exported also land in this directory
    processed = add_export_path_to_all_ts_types(&processed, "openai/");

    // Add ts-rs type annotations for serde_json types to generate better TypeScript
    // This must happen AFTER we add the TS derives and export_to
    processed = add_ts_type_annotations(&processed);

    // Fix HashMap to serde_json::Map for proper JavaScript object serialization,
    // and avoid tuple enum variants containing Option<serde_json::Value>, which
    // ts-rs cannot derive without a field-level #[ts(type = ...)] annotation.
    processed = processed.replace(
        "HashMap<String, Option<serde_json::Value>>",
        "serde_json::Map<String, serde_json::Value>",
    );
    processed = processed.replace(
        "HashMap<String, serde_json::Value>",
        "serde_json::Map<String, serde_json::Value>",
    );
    processed = processed.replace(
        "AnythingMap(serde_json::Map<String, serde_json::Value>)",
        "#[ts(type = \"Record<string, unknown>\")]\n    AnythingMap(serde_json::Map<String, serde_json::Value>)",
    );

    // Only export entry point types that are actually used in our public API
    // ts-rs will automatically export their transitive dependencies to the same directory
    let entry_points = vec![
        "ChatCompletionRequestMessage", // Used by linguaToChatCompletionsMessages
        "InputItem",                    // Used by linguaToResponsesMessages
    ];
    processed = add_ts_export_to_types(&processed, &entry_points, "openai/");

    // Fix doctest JSON examples that fail to compile
    processed = processed.replace(
        "    /// ```\n    /// [\n    /// { x: 100, y: 200 },\n    /// { x: 200, y: 300 }\n    /// ]",
        "    /// ```json\n    /// [\n    /// { \"x\": 100, \"y\": 200 },\n    /// { \"x\": 200, \"y\": 300 }\n    /// ]"
    );

    // Add serde skip_serializing_if for Optional fields
    processed = add_serde_skip_if_none(&processed);

    // quicktype renames the `none` reasoning effort to `ReasoningEffortNone` to
    // avoid clashing with Option::None. The enum carries `#[serde(rename_all =
    // "snake_case")]`, so restoring the stable `None` variant keeps the same wire
    // value ("none") and the identifier the typed adapter expects. `max` is now
    // present natively in the synchronized spec, so it no longer needs injection.
    processed = processed.replace(
        "    #[serde(rename = \"none\")]\n    ReasoningEffortNone,",
        "    None,",
    );

    // GPT-5.6 programmatic tool calling (program / program_output items and the
    // programmatic_tool_calling tool) is now present natively in the synchronized
    // spec, so it no longer needs manual variant injection. The spec also carries
    // the `fingerprint` field and a native `ToolCallCaller` (direct | program)
    // discriminated union, which quicktype emits as InputItemDirectToolCallCaller /
    // OutputItemDirectToolCallCaller. The typed adapter in convert.rs bridges both
    // generated caller types to the universal ToolCaller.

    // Fix any specific type mappings that quicktype might miss for OpenAI
    // Fix call_id fields that quicktype incorrectly generates as serde_json::Value
    processed = processed.replace(
        "pub call_id: Option<serde_json::Value>,",
        "pub call_id: Option<String>,",
    );

    // Fix output field that quicktype incorrectly generates as Refusal instead of String
    // This is specific to function call outputs where output should be a plain string
    processed = processed.replace(
        "pub output: Option<Refusal>,",
        "pub output: Option<String>,",
    );

    // Add automatic rename_all for enums that need consistent snake_case naming
    processed = processed.replace(
        "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]\npub enum InputItemType {",
        "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]\n#[serde(rename_all = \"snake_case\")]\npub enum InputItemType {"
    );

    processed = processed.replace(
        "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]\npub enum OutputItemType {",
        "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]\n#[serde(rename_all = \"snake_case\")]\npub enum OutputItemType {"
    );

    // Make output_item_type field optional to handle cases where original data doesn't have it
    processed = processed.replace(
        "pub output_item_type: OutputItemType,",
        "#[serde(skip_serializing_if = \"Option::is_none\")]\n    pub output_item_type: Option<OutputItemType>,"
    );
    processed = processed.replace(
        "ContentInputItemContentListArray(Vec<ContentInputItemContentList>),",
        "InputContentArray(Vec<ContentInputItemContentList>),",
    );
    processed = processed.replace(
        "InputImage,\n    #[serde(rename = \"input_text\")]",
        "InputImage,\n    #[serde(rename = \"input_audio\")]\n    InputAudio,\n    #[serde(rename = \"input_text\")]",
    );
    processed = processed.replace(
        "    pub refusal: Option<String>,\n}\n\n/// An annotation that applies to a span of output text.",
        "    pub refusal: Option<String>,\n    /// The audio input to the model.\n    #[serde(skip_serializing_if = \"Option::is_none\")]\n    pub input_audio: Option<InputAudio>,\n}\n\n/// An annotation that applies to a span of output text.",
    );
    processed = processed.replace(
        "    pub refusal: Option<String>,\n    /// Opaque encrypted content.\n    #[serde(skip_serializing_if = \"Option::is_none\")]\n    pub encrypted_content: Option<String>,\n}\n\n/// An annotation that applies to a span of output text.",
        "    pub refusal: Option<String>,\n    /// The audio input to the model.\n    #[serde(skip_serializing_if = \"Option::is_none\")]\n    pub input_audio: Option<InputAudio>,\n    /// Opaque encrypted content.\n    #[serde(skip_serializing_if = \"Option::is_none\")]\n    pub encrypted_content: Option<String>,\n}\n\n/// An annotation that applies to a span of output text.",
    );

    processed = rename_enum_variant(&processed, "Arguments", "PurpleString", "String");
    processed = rename_enum_variant(&processed, "InputParam", "PurpleString", "String");
    processed = rename_enum_variant(&processed, "PredictionContent", "PurpleString", "String");
    processed = rename_enum_variant(
        &processed,
        "InputItemContent",
        "ContentInputItemContentListArray",
        "InputContentArray",
    );
    processed = rename_enum_variant(&processed, "InputItemContent", "PurpleString", "String");
    processed = rename_enum_variant(&processed, "Output", "PurpleString", "String");
    processed = rename_enum_variant(&processed, "OutputUnion", "PurpleString", "String");
    processed = rename_enum_variant(
        &processed,
        "OutputUnion",
        "OutputInputItemContentListArray",
        "FluffyInputContentArray",
    );
    processed = rename_enum_variant(
        &processed,
        "ChatCompletionRequestMessageContent",
        "PurpleContentPartArray",
        "ChatCompletionRequestMessageContentPartArray",
    );
    processed = rename_enum_variant(
        &processed,
        "ChatCompletionRequestMessageContent",
        "PurpleString",
        "String",
    );
    processed = rename_enum_variant(
        &processed,
        "InputItemListContent",
        "InputItemContentListElementArray",
        "InputContentArray",
    );
    processed = rename_enum_variant(&processed, "InputItemListContent", "PurpleString", "String");
    processed = rename_enum_variant(&processed, "InputItemListOutput", "PurpleString", "String");
    processed = rename_enum_variant(&processed, "OutputOutput", "PurpleString", "String");
    processed = rename_enum_variant(&processed, "ReasoningEffort", "ReasoningEffortNone", "None");
    processed = make_struct_field_optional(&processed, "OutputItem", "output_item_type");

    // The synchronized spec marks `cache_write_tokens` as a required member of the
    // Responses API `input_tokens_details`, but real OpenAI responses omit it when
    // no input tokens were written to the cache. Tolerate its absence (defaulting to
    // 0) so genuine provider payloads keep parsing, while still emitting it on
    // serialization so outbound payloads satisfy the spec's required constraint. The
    // Chat Completions counterpart is already `Option<i64>`, so this only targets the
    // required Responses `i64` field.
    processed = processed.replace(
        "    pub cache_write_tokens: i64,",
        "    #[serde(default)]\n    pub cache_write_tokens: i64,",
    );

    processed = add_openai_compatibility_aliases(&processed);

    processed = processed
        .replace("BetaDetailEnum", "DetailEnum")
        .replace("PurplePromptCacheBreakpoint", "PromptCacheBreakpoint");

    processed
}

fn add_openai_compatibility_aliases(processed: &str) -> String {
    let mut aliases = Vec::new();

    let compatibility_aliases = [
        (
            "ChatCompletionRequestMessageContentPart",
            "PurpleContentPart",
        ),
        ("ContentPart", "FluffyContentPart"),
        ("ContentOutputContentList", "InputItemContentListElement"),
        ("InputItemAction", "InputItemListAction"),
        ("InputItemContent", "InputItemListContent"),
        (
            "InputItemLocalEnvironmentParam",
            "InputItemListLocalEnvironmentParam",
        ),
        ("InputItemRole", "InputItemListRole"),
        ("InputItemTool", "InputItemListTool"),
        ("InputItemType", "InputItemListType"),
        ("Output", "InputItemListOutput"),
        ("OutputItemAction", "OutputAction"),
        ("OutputItemTool", "InputItemListTool"),
        ("OutputUnion", "OutputOutput"),
        ("Result", "InputItemListResult"),
        ("InputItemListResult", "ResultElement"),
        ("OutputResult", "ResultElement"),
        ("WebSearchContextSize", "SearchContextSize"),
    ];

    for (alias, target) in compatibility_aliases {
        if !contains_rust_type_definition(processed, alias)
            && contains_rust_type_definition(processed, target)
        {
            aliases.push(format!("pub type {alias} = {target};"));
        }
    }

    if !contains_rust_type_definition(processed, "OutputItemType")
        && let Some(output_item_type) =
            find_struct_field_type(processed, "OutputItem", "output_item_type")
    {
        aliases.push(format!(
            "pub type OutputItemType = {};",
            strip_option_type(&output_item_type)
        ));
    }

    if !contains_rust_type_definition(processed, "Instructions") {
        aliases.push("pub type Instructions = InputParam;".to_string());
    }
    if !contains_rust_type_definition(processed, "InputContent") {
        let input_content = [
            "InputItemContentListElement",
            "ContentInputItemContentList",
            "ContentOutputContentList",
        ]
        .into_iter()
        .find(|name| contains_rust_type_definition(processed, name));
        if let Some(input_content) = input_content {
            aliases.push(format!("pub type InputContent = {input_content};"));
        }
    }
    if !contains_rust_type_definition(processed, "InputItemContentListType")
        && let Some(content_list_type_name) =
            find_enum_with_variants(processed, &["InputText", "OutputText"])
    {
        aliases.push(format!(
            "pub type InputItemContentListType = {content_list_type_name};"
        ));
    }
    if !contains_rust_type_definition(processed, "FunctionCallItemStatus") {
        aliases.push("pub type FunctionCallItemStatus = Status;".to_string());
    }

    if aliases.is_empty() {
        return processed.to_string();
    }

    format!(
        "{processed}\n\n// Compatibility aliases for names used by Lingua's hand-written adapters.\n{}\n",
        aliases.join("\n")
    )
}

fn contains_rust_type_definition(source: &str, type_name: &str) -> bool {
    source.lines().any(|line| {
        let trimmed = line.trim_start();
        ["pub struct ", "pub enum ", "pub type "]
            .iter()
            .any(|prefix| {
                trimmed.strip_prefix(prefix).is_some_and(|rest| {
                    rest.starts_with(type_name) && type_name_boundary(rest, type_name)
                })
            })
    })
}

fn type_name_boundary(rest: &str, type_name: &str) -> bool {
    rest[type_name.len()..]
        .chars()
        .next()
        .is_none_or(|character| {
            character == ' ' || character == '{' || character == '=' || character == '<'
        })
}

fn rename_enum_variant(
    source: &str,
    enum_name: &str,
    current_variant: &str,
    compatibility_variant: &str,
) -> String {
    let mut output = Vec::new();
    let mut in_target_enum = false;
    let mut brace_depth = 0usize;

    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(&format!("pub enum {enum_name} ")) {
            in_target_enum = true;
            brace_depth = trimmed.matches('{').count();
            output.push(line.to_string());
            continue;
        }

        if in_target_enum {
            brace_depth += trimmed.matches('{').count();
            brace_depth = brace_depth.saturating_sub(trimmed.matches('}').count());
            let renamed = line.replacen(current_variant, compatibility_variant, 1);
            output.push(renamed);
            if brace_depth == 0 {
                in_target_enum = false;
            }
        } else {
            output.push(line.to_string());
        }
    }

    output.join("\n")
}

/// Renames one field of one struct, leaving identically named fields of other
/// structs alone. The wire name is carried by `#[serde(rename = ...)]`, so this
/// only moves the Rust-side identifier.
fn rename_struct_field(
    source: &str,
    struct_name: &str,
    current_field: &str,
    compatibility_field: &str,
) -> String {
    let mut output = Vec::new();
    let mut in_target_struct = false;
    let mut brace_depth = 0usize;

    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(&format!("pub struct {struct_name} ")) {
            in_target_struct = true;
            brace_depth = trimmed.matches('{').count();
            output.push(line.to_string());
            continue;
        }

        if in_target_struct {
            brace_depth += trimmed.matches('{').count();
            brace_depth = brace_depth.saturating_sub(trimmed.matches('}').count());
            output.push(line.replacen(
                &format!("pub {current_field}:"),
                &format!("pub {compatibility_field}:"),
                1,
            ));
            if brace_depth == 0 {
                in_target_struct = false;
            }
        } else {
            output.push(line.to_string());
        }
    }

    output.join("\n")
}

fn make_struct_field_optional(source: &str, struct_name: &str, field_name: &str) -> String {
    let mut output = Vec::new();
    let mut in_target_struct = false;
    let mut brace_depth = 0usize;

    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(&format!("pub struct {struct_name} ")) {
            in_target_struct = true;
            brace_depth = trimmed.matches('{').count();
            output.push(line.to_string());
            continue;
        }

        if in_target_struct {
            brace_depth += trimmed.matches('{').count();
            brace_depth = brace_depth.saturating_sub(trimmed.matches('}').count());
            if let Some(field_type) = rust_field_type(trimmed, field_name) {
                let indent = line.len() - line.trim_start().len();
                if !output
                    .last()
                    .is_some_and(|previous: &String| previous.contains("skip_serializing_if"))
                {
                    output.push(format!(
                        "{}#[serde(skip_serializing_if = \"Option::is_none\")]",
                        " ".repeat(indent)
                    ));
                }
                if field_type.starts_with("Option<") {
                    output.push(line.to_string());
                } else {
                    output.push(line.replace(
                        &format!("pub {field_name}: {field_type},"),
                        &format!("pub {field_name}: Option<{field_type}>,"),
                    ));
                }
            } else {
                output.push(line.to_string());
            }
            if brace_depth == 0 {
                in_target_struct = false;
            }
        } else {
            output.push(line.to_string());
        }
    }

    output.join("\n")
}

fn find_struct_field_type(source: &str, struct_name: &str, field_name: &str) -> Option<String> {
    let mut in_target_struct = false;
    let mut brace_depth = 0usize;

    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(&format!("pub struct {struct_name} ")) {
            in_target_struct = true;
            brace_depth = trimmed.matches('{').count();
            continue;
        }
        if !in_target_struct {
            continue;
        }

        brace_depth += trimmed.matches('{').count();
        brace_depth = brace_depth.saturating_sub(trimmed.matches('}').count());
        if let Some(field_type) = rust_field_type(trimmed, field_name) {
            return Some(field_type.to_string());
        }
        if brace_depth == 0 {
            return None;
        }
    }

    None
}

fn rust_field_type<'a>(line: &'a str, field_name: &str) -> Option<&'a str> {
    line.strip_prefix(&format!("pub {field_name}: "))
        .and_then(|field_type| field_type.strip_suffix(','))
}

fn strip_option_type(field_type: &str) -> &str {
    field_type
        .strip_prefix("Option<")
        .and_then(|inner| inner.strip_suffix('>'))
        .unwrap_or(field_type)
}

/// Add #[ts(export_to = "...")] to all TS-enabled type definitions
fn add_export_path_to_all_ts_types(content: &str, export_path: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let mut result_lines = Vec::new();
    let mut pending_export_to: Option<&str> = None;
    let mut has_ts_export_to = false;

    for line in lines {
        // Step 1: Check if this line has #[derive(..., TS)]
        if line.contains("#[derive(") && line.contains("TS") {
            pending_export_to = Some(export_path);
            has_ts_export_to = false; // Reset for new type
        }

        // Step 2: Check if there's already a ts(export_to) attribute
        if line.contains("#[ts(export_to") || line.contains("#[ts(export,") {
            has_ts_export_to = true;
        }

        // Step 3: Check if we hit a type definition
        if line.starts_with("pub struct ") || line.starts_with("pub enum ") {
            if let Some(path) = pending_export_to.take() {
                // Step 4: Only add export_to if not already present
                if !has_ts_export_to {
                    result_lines.push(format!("#[ts(export_to = \"{}\")]", path));
                }
            }
            has_ts_export_to = false; // Reset for next type
        }

        result_lines.push(line.to_string());
    }

    result_lines.join("\n")
}

/// Add #[ts(export, export_to = "...")] to specific type definitions
/// Replaces the existing export_to attribute with one that has the export flag
fn add_ts_export_to_types(content: &str, type_names: &[&str], export_dir: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let mut result_lines = Vec::new();
    let mut export_to_line_index: Option<usize> = None;

    for line in lines {
        // Step 1: Track when we see #[ts(export_to = "...")]
        if line.contains("#[ts(export_to =") {
            export_to_line_index = Some(result_lines.len());
        }

        // Step 3: Check if we hit a type definition
        if line.starts_with("pub struct ") || line.starts_with("pub enum ") {
            // Extract the type name
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3 {
                let type_name = parts[2].trim_end_matches(" {").trim_end_matches('<');

                // Step 4: If this is an entry point type, replace the export_to line
                if type_names.contains(&type_name) {
                    if let Some(index) = export_to_line_index.take() {
                        // Replace the previous #[ts(export_to = "...")] with the export version
                        result_lines[index] =
                            format!("#[ts(export, export_to = \"{}\")]", export_dir);
                    }
                } else {
                    // Clear the flag - not an entry point
                    export_to_line_index = None;
                }
            }
        }

        result_lines.push(line.to_string());
    }

    result_lines.join("\n")
}

/// Add #[ts(type = "...")] annotations for serde_json types to generate better TypeScript
fn add_ts_type_annotations(content: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let mut result_lines = Vec::new();

    for i in 0..lines.len() {
        let line = lines[i];

        // Check if this line contains a pub field with serde_json types
        // Use the full line text, not split parts, since types can contain spaces
        if line.trim_start().starts_with("pub ") && line.ends_with(",") {
            // Check if the previous line already has a ts attribute
            let prev_line = if i > 0 { lines[i - 1].trim() } else { "" };
            let has_ts_attr = prev_line.starts_with("#[ts(");

            // Determine if we need to add ts annotation
            // Check the FULL line for serde_json::Value (handles complex generic types)
            let needs_ts_annotation = line.contains("serde_json::Value");

            if needs_ts_annotation {
                // Get the indentation level from the current line
                let indent = line.len() - line.trim_start().len();
                let ts_attr = format!("{}#[ts(type = \"unknown\")]", " ".repeat(indent));

                // Add the ts attribute BEFORE the field line unless it's already present
                if !has_ts_attr {
                    result_lines.push(ts_attr);
                }
            }
        }

        result_lines.push(line.to_string());
    }

    result_lines.join("\n")
}

/// Add #[serde(skip_serializing_if = "Option::is_none")] to all Option<T> fields
fn add_serde_skip_if_none(content: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let mut result_lines = Vec::new();

    for i in 0..lines.len() {
        let line = lines[i];

        // Check if this line contains a pub field with Option<T> (but not nested Options)
        if line.trim_start().starts_with("pub ") && line.ends_with(",") {
            // More precise matching: field type must START with Option<
            let field_parts: Vec<&str> = line.split_whitespace().collect();
            if field_parts.len() >= 3 {
                let field_type = field_parts[2].trim_end_matches(',');
                if field_type.starts_with("Option<") {
                    // FIX: Check if the PREVIOUS line already has the skip_serializing_if attribute
                    // Serde attributes come BEFORE the field they annotate
                    let prev_line = if i > 0 { lines[i - 1].trim() } else { "" };
                    if !prev_line.contains("skip_serializing_if") {
                        // Get the indentation level from the current line
                        let indent = line.len() - line.trim_start().len();
                        let serde_attr = format!(
                            "{}#[serde(skip_serializing_if = \"Option::is_none\")]",
                            " ".repeat(indent)
                        );
                        result_lines.push(serde_attr);
                    }
                }
            }
        }

        result_lines.push(line.to_string());
    }

    result_lines.join("\n")
}

fn generate_google_discovery_types() -> Result<(), Box<dyn std::error::Error>> {
    println!("📦 Generating Google types from Discovery JSON spec...");

    let spec_file_path = "specs/google/discovery.json";

    let discovery_spec = match std::fs::read_to_string(spec_file_path) {
        Ok(content) => content,
        Err(e) => {
            panic!(
                "❌ Failed to read Discovery spec at {}: {}",
                spec_file_path, e
            );
        }
    };

    println!("🔍 Parsing Discovery JSON spec...");

    let spec: serde_json::Value = match serde_json::from_str(&discovery_spec) {
        Ok(value) => value,
        Err(e) => {
            panic!("❌ Failed to parse Discovery spec as JSON: {}", e);
        }
    };

    let schemas = spec.get("schemas");

    if let Some(_schemas) = schemas {
        println!("✅ Found Google Discovery schemas section");
        generate_google_types_with_quicktype(&spec)?;
    } else {
        panic!("❌ No schemas section found in Discovery spec");
    }

    Ok(())
}

fn generate_google_types_with_quicktype(
    spec: &serde_json::Value,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("🏗️  Generating Google types with quicktype...");

    let essential_schemas = create_essential_google_schemas(spec)?;

    let temp_schema_path = std::env::temp_dir().join("google_schemas.json");
    let schema_json =
        serde_json::to_string_pretty(&essential_schemas).expect("Failed to serialize schemas");
    std::fs::write(&temp_schema_path, &schema_json).expect("Failed to write temp schema");

    let quicktype = quicktype_binary()?;
    let output = std::process::Command::new(quicktype)
        .arg("--src-lang")
        .arg("schema")
        .arg("--lang")
        .arg("rust")
        .arg("--derive-debug")
        .arg("--derive-clone")
        .arg("--derive-partial-eq")
        .arg("--visibility")
        .arg("public")
        .arg("--density")
        .arg("dense")
        .arg(&temp_schema_path)
        .output();

    let quicktype_output = match output {
        Ok(output) => {
            if output.status.success() {
                String::from_utf8(output.stdout).expect("Invalid UTF-8 from quicktype")
            } else {
                return Err(format!(
                    "quicktype failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                )
                .into());
            }
        }
        Err(e) => {
            return Err(format!("failed to run quicktype: {e}").into());
        }
    };

    let _ = std::fs::remove_file(&temp_schema_path);

    let processed_output = post_process_quicktype_output_for_google(&quicktype_output);

    let dest_path = "crates/lingua/src/providers/google/generated.rs";

    if let Some(parent) = std::path::Path::new(dest_path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    std::fs::write(dest_path, &processed_output).expect("Failed to write generated types");

    let _ = std::process::Command::new("cargo")
        .args(["fmt", "--", dest_path])
        .output();

    println!("📝 Generated Google types to: {}", dest_path);
    println!("✅ Google Discovery types generated and formatted");
    Ok(())
}

fn create_essential_google_schemas(spec: &serde_json::Value) -> Result<serde_json::Value, String> {
    let default_map = serde_json::Map::new();
    let all_schemas = spec
        .get("schemas")
        .and_then(|s| s.as_object())
        .unwrap_or(&default_map);

    let mut essential_schemas = serde_json::Map::new();
    let mut processed = std::collections::HashSet::new();

    // Root types for the Generative Language API
    let root_types = ["GenerateContentRequest", "GenerateContentResponse"];

    for root_type in &root_types {
        add_google_schema_with_dependencies(
            root_type,
            all_schemas,
            &mut essential_schemas,
            &mut processed,
        );
    }

    // Discovery schema ids can include internal protobuf package prefixes. Keep those
    // prefixes out of Lingua's public Rust and TypeScript APIs while preserving references.
    let mut public_names = std::collections::HashMap::new();
    let mut source_names_by_public_name = std::collections::HashMap::new();
    for source_name in essential_schemas.keys() {
        let public_name = google_public_schema_name(source_name)?;
        if let Some(existing_source_name) =
            source_names_by_public_name.insert(public_name.clone(), source_name.clone())
        {
            return Err(format!(
                "Google schema name normalization collision: '{existing_source_name}' and \
                 '{source_name}' both map to public name '{public_name}'"
            ));
        }
        public_names.insert(source_name.clone(), public_name);
    }

    // Convert all Discovery-format schemas to JSON Schema format.
    let mut fixed_schemas = serde_json::Map::new();
    for (source_name, mut schema) in essential_schemas {
        rewrite_google_schema_refs(&mut schema, &public_names);
        let public_name = public_names
            .get(&source_name)
            .expect("all essential Google schemas should have a public name")
            .clone();
        fixed_schemas.insert(
            public_name,
            convert_discovery_schema_to_json_schema(&schema),
        );
    }

    let root_schema = serde_json::json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "oneOf": [
            {
                "title": "GoogleTypes",
                "type": "object",
                "properties": {
                    "request": {"$ref": "#/definitions/GenerateContentRequest"},
                    "response": {"$ref": "#/definitions/GenerateContentResponse"}
                }
            }
        ],
        "definitions": fixed_schemas
    });

    Ok(root_schema)
}

fn google_public_schema_name(source_name: &str) -> Result<String, String> {
    let public_name = match source_name.strip_prefix("V1main") {
        Some(name) => name,
        None => source_name,
    };
    if public_name.is_empty() {
        return Err(format!(
            "Google schema id '{source_name}' has no public name after removing its V1main prefix"
        ));
    }
    Ok(public_name.to_string())
}

fn rewrite_google_schema_refs(
    value: &mut serde_json::Value,
    public_names: &std::collections::HashMap<String, String>,
) {
    match value {
        serde_json::Value::Object(object) => {
            if let Some(reference) = object.get_mut("$ref")
                && let Some(reference_value) = reference.as_str()
            {
                let rewritten_reference = if reference_value.starts_with('#') {
                    extract_type_name_from_ref(reference_value).and_then(|source_name| {
                        public_names
                            .get(&source_name)
                            .map(|public_name| format!("#/definitions/{public_name}"))
                    })
                } else {
                    public_names.get(reference_value).cloned()
                };
                if let Some(rewritten_reference) = rewritten_reference {
                    *reference = serde_json::Value::String(rewritten_reference);
                }
            }
            for child in object.values_mut() {
                rewrite_google_schema_refs(child, public_names);
            }
        }
        serde_json::Value::Array(array) => {
            for child in array {
                rewrite_google_schema_refs(child, public_names);
            }
        }
        _ => {}
    }
}

fn add_google_schema_with_dependencies(
    type_name: &str,
    all_schemas: &serde_json::Map<String, serde_json::Value>,
    essential_schemas: &mut serde_json::Map<String, serde_json::Value>,
    processed: &mut std::collections::HashSet<String>,
) {
    if processed.contains(type_name) {
        return;
    }

    processed.insert(type_name.to_string());

    let Some(schema) = all_schemas
        .get(type_name)
        .cloned()
        .or_else(|| google_missing_discovery_schema(type_name))
    else {
        return;
    };

    {
        // Strip top-level Discovery metadata fields (not valid JSON Schema)
        // Only strip "id" at the schema root level, not inside "properties"
        let mut cleaned = schema.clone();
        if let Some(obj) = cleaned.as_object_mut() {
            obj.remove("id");
        }
        essential_schemas.insert(type_name.to_string(), cleaned);

        // Find and add referenced types (Discovery uses bare $ref names)
        let mut refs = std::collections::HashSet::new();
        extract_discovery_refs(&schema, &mut refs);

        for ref_name in refs {
            add_google_schema_with_dependencies(
                &ref_name,
                all_schemas,
                essential_schemas,
                processed,
            );
        }
    }
}

fn google_missing_discovery_schema(type_name: &str) -> Option<serde_json::Value> {
    match type_name {
        // The live Google Discovery spec references MediaResolution from Part but does not
        // currently include a MediaResolution entry in schemas. Preserve the schema shape
        // from prior Discovery specs so generation can remain fully typed.
        "MediaResolution" => Some(serde_json::json!({
            "description": "Media resolution for the input media.",
            "type": "object",
            "properties": {
                "level": {
                    "description": "The media resolution level.",
                    "type": "string",
                    "enum": [
                        "MEDIA_RESOLUTION_UNSPECIFIED",
                        "MEDIA_RESOLUTION_LOW",
                        "MEDIA_RESOLUTION_MEDIUM",
                        "MEDIA_RESOLUTION_HIGH",
                        "MEDIA_RESOLUTION_ULTRA_HIGH"
                    ],
                    "enumDescriptions": [
                        "Media resolution has not been set.",
                        "Media resolution set to low.",
                        "Media resolution set to medium.",
                        "Media resolution set to high.",
                        "Media resolution set to ultra high."
                    ]
                }
            }
        })),
        _ => None,
    }
}

fn extract_discovery_refs(value: &serde_json::Value, refs: &mut std::collections::HashSet<String>) {
    match value {
        serde_json::Value::Object(obj) => {
            if let Some(ref_value) = obj.get("$ref")
                && let Some(ref_str) = ref_value.as_str()
            {
                // Discovery refs are bare type names (e.g., "Part", "Content")
                // not paths like "#/components/schemas/Part"
                if !ref_str.starts_with('#') {
                    refs.insert(ref_str.to_string());
                } else if let Some(type_name) = extract_type_name_from_ref(ref_str) {
                    refs.insert(type_name);
                }
            }
            for (_, v) in obj {
                extract_discovery_refs(v, refs);
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                extract_discovery_refs(item, refs);
            }
        }
        _ => {}
    }
}

fn convert_discovery_schema_to_json_schema(schema: &serde_json::Value) -> serde_json::Value {
    match schema {
        serde_json::Value::Object(obj) => {
            let mut fixed_obj = serde_json::Map::new();

            for (key, value) in obj {
                if key == "$ref" {
                    // Convert bare type name refs to JSON Schema #/definitions/ refs
                    if let Some(ref_str) = value.as_str() {
                        if !ref_str.starts_with('#') {
                            fixed_obj.insert(
                                key.clone(),
                                serde_json::Value::String(format!("#/definitions/{}", ref_str)),
                            );
                        } else {
                            fixed_obj.insert(key.clone(), value.clone());
                        }
                    } else {
                        fixed_obj.insert(key.clone(), value.clone());
                    }
                } else if key == "type" {
                    if let Some(type_str) = value.as_str() {
                        if type_str == "any" {
                            // Discovery "any" type -> empty schema (quicktype maps to serde_json::Value)
                            return serde_json::json!({});
                        } else {
                            fixed_obj.insert(key.clone(), value.clone());
                        }
                    } else {
                        fixed_obj.insert(key.clone(), value.clone());
                    }
                } else if key == "enumDescriptions" || key == "readOnly" {
                    // Skip Discovery-specific fields that aren't valid JSON Schema
                    continue;
                } else {
                    fixed_obj.insert(key.clone(), convert_discovery_schema_to_json_schema(value));
                }
            }

            serde_json::Value::Object(fixed_obj)
        }
        serde_json::Value::Array(arr) => {
            let fixed_arr: Vec<serde_json::Value> = arr
                .iter()
                .map(convert_discovery_schema_to_json_schema)
                .collect();
            serde_json::Value::Array(fixed_arr)
        }
        other => other.clone(),
    }
}

fn add_default_derive_to_structs(content: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let mut result_lines: Vec<String> = Vec::new();

    for i in 0..lines.len() {
        let line = lines[i];

        // Check if this is a derive line with our standard derives
        if line.contains("#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]") {
            // Look ahead to find if this type is a struct (skip attribute lines)
            let mut is_struct = false;
            for next_line in &lines[(i + 1)..] {
                let next = next_line.trim();
                if next.starts_with("pub struct ") {
                    is_struct = true;
                    break;
                } else if next.starts_with("pub enum ") {
                    break;
                } else if next.starts_with('#') || next.starts_with("///") || next.is_empty() {
                    continue;
                } else {
                    break;
                }
            }

            if is_struct {
                result_lines.push(line.replace(
                    "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]",
                    "#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]",
                ));
            } else {
                result_lines.push(line.to_string());
            }
        } else {
            result_lines.push(line.to_string());
        }
    }

    result_lines.join("\n")
}

fn post_process_quicktype_output_for_google(quicktype_output: &str) -> String {
    let mut processed = quicktype_output.to_string();

    // Add ts-rs import after the last use statement
    let lines: Vec<&str> = processed.lines().collect();
    let mut new_lines = Vec::new();
    let mut ts_import_added = false;

    for (i, line) in lines.iter().enumerate() {
        new_lines.push(line.to_string());

        if !ts_import_added && line.starts_with("use ") {
            let next_is_use = lines
                .get(i + 1)
                .map(|l| l.starts_with("use "))
                .unwrap_or(false);
            if !next_is_use {
                new_lines.push("use std::collections::HashMap;".to_string());
                new_lines.push("use ts_rs::TS;".to_string());
                ts_import_added = true;
            }
        }
    }
    processed = new_lines.join("\n");

    // Add header with clippy allows
    processed = format!(
        "// @generated by `make generate-provider-types PROVIDER=google`; do not edit directly.\n// Source: Google Generative Language API v1beta Discovery document.\n// Essential types for Lingua Google AI integration.\n#![allow(clippy::large_enum_variant)]\n#![allow(clippy::doc_lazy_continuation)]\n\n{}",
        processed
    );

    // Ensure serde_json imports
    processed = ensure_serde_json_imports(&processed);

    // Add TS derive to all types first
    processed = processed.replace(
        "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]",
        "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]",
    );

    // Add Default derive to structs (not enums)
    // We scan line by line: when we see a derive line, check if a later line is `pub struct`
    processed = add_default_derive_to_structs(&processed);

    // Add export_to path to all TS types
    processed = add_export_path_to_all_ts_types(&processed, "google/");

    // Add ts-rs type annotations for serde_json::Value fields
    processed = add_ts_type_annotations(&processed);

    // Export entry point types
    let entry_points = vec![
        "Content", // Used by conversion functions
    ];
    processed = add_ts_export_to_types(&processed, &entry_points, "google/");

    // Fix HashMap to serde_json::Map
    processed = processed.replace(
        "HashMap<String, Option<serde_json::Value>>",
        "serde_json::Map<String, serde_json::Value>",
    );
    processed = processed.replace(
        "HashMap<String, serde_json::Value>",
        "serde_json::Map<String, serde_json::Value>",
    );
    // Remove HashMap import if no remaining usages; otherwise deduplicate
    if !processed.contains("HashMap<") {
        processed = processed.replace("use std::collections::HashMap;\n", "");
    } else {
        // The import may appear twice (from quicktype + our injection); deduplicate
        processed = processed.replacen("use std::collections::HashMap;\n", "", 1);
    }

    // Add serde skip_serializing_if for Option fields
    processed = add_serde_skip_if_none(&processed);

    // Add lowercase serde aliases to the Type enum so it accepts both
    // "STRING" (Google native) and "string" (OpenAI JSON Schema) during deserialization
    processed = add_type_enum_lowercase_aliases(&processed);
    processed = add_enum_lowercase_aliases(&processed, "ThinkingLevel");

    // Preserve established public Rust variant names when quicktype disambiguates them.
    processed = preserve_google_public_enum_variant_names(&processed);

    // Google's Discovery spec represents Schema int64 fields as protobuf-JSON
    // strings. Accept numeric JSON Schema input too, while preserving string
    // serialization in the generated Google type.
    processed = add_google_schema_int64_deserializers(&processed);

    processed
}

/// Add lowercase serde aliases to Google's `Type` enum variants.
///
/// Google's API uses SCREAMING_SNAKE_CASE for schema types ("STRING", "OBJECT"),
/// but OpenAI tool parameters use standard JSON Schema lowercase ("string", "object").
/// Without aliases, deserializing `{"type": "string"}` into Google's `Schema` fails.
/// Adding aliases lets the enum accept both casings during deserialization while
/// still serializing as uppercase for outgoing Google requests.
fn add_type_enum_lowercase_aliases(content: &str) -> String {
    add_enum_lowercase_aliases(content, "Type")
}

fn add_enum_lowercase_aliases(content: &str, enum_name: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let mut result_lines: Vec<String> = Vec::new();
    let mut in_target_enum = false;
    let declaration = format!("pub enum {enum_name} {{");

    for line in &lines {
        let trimmed = line.trim();

        if trimmed.ends_with(&declaration) {
            in_target_enum = true;
            result_lines.push(line.to_string());
            continue;
        }

        if in_target_enum && trimmed == "}" {
            in_target_enum = false;
            result_lines.push(line.to_string());
            continue;
        }

        if in_target_enum {
            // quicktype renames variants that collide with Rust prelude names (e.g. the
            // `String` variant becomes `TypeString`) and emits an explicit
            // `#[serde(rename = "STRING")]`. Those renamed lines are skipped by the
            // bare-variant branch below, which would drop the lowercase JSON Schema alias.
            // Re-attach it here so the enum keeps accepting both "STRING" and "string".
            if let Some(wire) = single_word_serde_rename(trimmed) {
                let indent = line.len() - line.trim_start().len();
                result_lines.push(format!(
                    "{}#[serde(rename = \"{}\", alias = \"{}\")]",
                    " ".repeat(indent),
                    wire,
                    wire.to_lowercase()
                ));
                continue;
            }

            // Match bare variant lines like "    Array," (no existing serde attribute)
            let variant_name = trimmed.trim_end_matches(',');
            let is_bare_variant = !trimmed.is_empty()
                && !trimmed.starts_with('#')
                && !trimmed.starts_with('/')
                && trimmed.ends_with(',')
                && variant_name.chars().all(|c| c.is_alphanumeric());

            if is_bare_variant {
                // Skip if previous line already has a serde alias/rename
                let already_has_attr = result_lines
                    .last()
                    .is_some_and(|p| p.contains("serde(alias") || p.contains("serde(rename"));

                if !already_has_attr {
                    let indent = line.len() - line.trim_start().len();
                    result_lines.push(format!(
                        "{}#[serde(alias = \"{}\")]",
                        " ".repeat(indent),
                        variant_name.to_lowercase()
                    ));
                }
            }
        }

        result_lines.push(line.to_string());
    }

    result_lines.join("\n")
}

/// Restore established public Google enum variant names that quicktype may disambiguate.
fn preserve_google_public_enum_variant_names(content: &str) -> String {
    let mut current_enum: Option<&str> = None;
    let mut result_lines = Vec::new();

    for line in content.lines() {
        let trimmed = line.trim();

        current_enum = match trimmed {
            "pub enum Type {" => Some("Type"),
            "pub enum FunctionCallingConfigMode {" => Some("FunctionCallingConfigMode"),
            "}" => None,
            _ => current_enum,
        };

        let preserved_variant = match (current_enum, trimmed) {
            (Some("Type"), "TypeString,") => Some("String,"),
            (Some("FunctionCallingConfigMode"), "ModeNone,") => Some("None,"),
            _ => None,
        };

        if let Some(variant) = preserved_variant {
            let indent = line.len() - line.trim_start().len();
            result_lines.push(format!("{}{}", " ".repeat(indent), variant));
        } else {
            result_lines.push(line.to_string());
        }
    }

    result_lines.join("\n")
}

/// If `trimmed` is a serde rename attribute for a single all-uppercase word without an
/// existing alias (e.g. `#[serde(rename = "STRING")]`), return that wire word.
///
/// Used to re-attach lowercase JSON Schema aliases to `Type` variants that quicktype
/// renamed to avoid Rust prelude collisions. Composite wire names such as
/// `TYPE_UNSPECIFIED` (which never had a lowercase alias) are intentionally excluded.
fn single_word_serde_rename(trimmed: &str) -> Option<String> {
    if trimmed.contains("alias") {
        return None;
    }
    let inner = trimmed
        .strip_prefix("#[serde(rename = \"")?
        .strip_suffix("\")]")?;
    let is_single_uppercase_word =
        !inner.is_empty() && inner.chars().all(|c| c.is_ascii_uppercase());
    if is_single_uppercase_word {
        Some(inner.to_string())
    } else {
        None
    }
}

/// Returns the enum's identifier (e.g. "HilariousType") or `None`.
fn find_enum_with_variants(source: &str, required_variants: &[&str]) -> Option<String> {
    let mut current_enum: Option<String> = None;
    let mut matched_variants = std::collections::HashSet::new();
    let mut brace_depth: usize = 0;

    for line in source.lines() {
        let trimmed = line.trim();

        if let Some(rest) = trimmed.strip_prefix("pub enum ") {
            if let Some(name) = rest.split_whitespace().next() {
                let name = name.trim_end_matches('{').trim();
                if trimmed.contains('{') {
                    current_enum = Some(name.to_string());
                    matched_variants.clear();
                    brace_depth = 1;
                }
            }
            continue;
        }

        if current_enum.is_some() {
            brace_depth += trimmed.matches('{').count();
            brace_depth = brace_depth.saturating_sub(trimmed.matches('}').count());

            if brace_depth == 0 {
                if required_variants
                    .iter()
                    .all(|v| matched_variants.contains(*v))
                {
                    return current_enum;
                }
                current_enum = None;
                matched_variants.clear();
                continue;
            }

            // Check for variant like "    InputText," or "    InputText"
            let variant = trimmed.trim_end_matches(',');
            if variant.chars().all(|c| c.is_alphanumeric() || c == '_')
                && !variant.is_empty()
                && !variant.starts_with('#')
                && !variant.starts_with('/')
            {
                matched_variants.insert(variant.to_string());
            }
        }
    }

    None
}

fn add_google_schema_int64_deserializers(content: &str) -> String {
    const INT64_SCHEMA_FIELDS: &[&str] = &[
        "max_items",
        "min_items",
        "min_properties",
        "max_properties",
        "min_length",
        "max_length",
    ];

    let mut processed = content.to_string();
    let helper = r#"
fn deserialize_optional_i64_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum I64String {
        String(String),
        I64(i64),
        U64(u64),
    }

    Ok(Option::<I64String>::deserialize(deserializer)?.map(|value| match value {
        I64String::String(value) => value,
        I64String::I64(value) => value.to_string(),
        I64String::U64(value) => value.to_string(),
    }))
}
"#;

    if let Some(insert_at) = processed.find("#[derive(") {
        processed.insert_str(insert_at, helper);
    }

    let lines: Vec<&str> = processed.lines().collect();
    let mut result_lines = Vec::new();
    let mut in_schema = false;

    for line in lines {
        let trimmed = line.trim();

        if trimmed == "pub struct Schema {" || trimmed.ends_with("pub struct Schema {") {
            in_schema = true;
        } else if in_schema && trimmed == "}" {
            in_schema = false;
        }

        if in_schema
            && INT64_SCHEMA_FIELDS
                .iter()
                .any(|field| trimmed == format!("pub {field}: Option<String>,"))
        {
            let already_has_attr = result_lines
                .last()
                .is_some_and(|prev: &String| prev.contains("deserialize_optional_i64_string"));
            if !already_has_attr {
                let indent = line.len() - line.trim_start().len();
                result_lines.push(format!(
                    "{}#[serde(default, deserialize_with = \"deserialize_optional_i64_string\")]",
                    " ".repeat(indent)
                ));
            }
        }

        result_lines.push(line.to_string());
    }

    result_lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_compatibility_aliases_skip_generated_name_collisions() {
        let source = r#"pub struct Instructions {}
pub enum InputItemContentListType {
    InputText,
    OutputText,
}
pub enum HilariousType {
    InputText,
    OutputText,
}
pub struct ContentOutputContentList {}
pub struct Status {}
"#;

        let processed = add_openai_compatibility_aliases(source);

        assert!(!processed.contains("pub type Instructions ="));
        assert!(!processed.contains("pub type InputItemContentListType ="));
        assert!(processed.contains("pub type InputContent = ContentOutputContentList;"));
        assert!(processed.contains("pub type FunctionCallItemStatus = Status;"));
    }
}

#[cfg(test)]
mod anthropic_name_stabilization_tests {
    use super::{
        ANTHROPIC_PUBLIC_TYPE_NAMES, is_structural_placeholder_type_name,
        stabilize_anthropic_generated_names,
    };

    /// Mirrors the shape quicktype emits today: every structural name the rename table
    /// pins, with the three structurally named fields and variants in place.
    fn quicktype_output() -> String {
        let mut source = String::new();
        for (structural_name, _) in ANTHROPIC_PUBLIC_TYPE_NAMES {
            match *structural_name {
                "Block" => source.push_str(
                    "pub struct Block {\n    #[serde(rename = \"type\")]\n    pub block_type: BlockType,\n    pub content: Option<BlockContent>,\n}\n\n",
                ),
                "TBlock" => source.push_str(
                    "pub struct TBlock {\n    #[serde(rename = \"type\")]\n    pub t_block_type: SystemType,\n}\n\n",
                ),
                "StopDetails" => source.push_str(
                    "pub struct StopDetails {\n    #[serde(rename = \"type\")]\n    pub stop_details_type: StopDetailsType,\n}\n\n",
                ),
                "ErToolsetConfigs" => source.push_str(
                    "pub struct ErToolsetConfigs {\n    #[serde(rename = \"type\")]\n    pub er_toolset_configs_type: Option<ErTypeConfig>,\n}\n\n",
                ),
                "InputMessageContent" => source.push_str(
                    "pub enum InputMessageContent {\n    BlockArray(Vec<Block>),\n}\n\n",
                ),
                "BlockContent" => source.push_str(
                    "pub enum BlockContent {\n    ContentElementArray(Vec<ContentElement>),\n}\n\n",
                ),
                name => source.push_str(&format!("pub struct {name} {{\n}}\n\n")),
            }
        }
        source.push_str("pub enum System {\n    TBlockArray(Vec<TBlock>),\n}\n\n");
        // `rename_all` derives this enum's wire values from its variant identifiers.
        source.push_str(
            "pub enum Base64ImageSourceType {\n    Base64,\n    Content,\n    File,\n}\n",
        );
        source
    }

    #[test]
    fn stabilize_anthropic_generated_names_pins_public_block_type_names() {
        let processed = stabilize_anthropic_generated_names(&quicktype_output()).unwrap();

        // The request block keeps its public name and discriminator field.
        assert!(processed.contains("pub struct InputContentBlock {"));
        assert!(processed.contains("pub input_content_block_type: InputContentBlockType,"));
        // The name `Block` vacated above is rebound to the tool-result block, not left free.
        assert!(processed.contains("pub struct Block {\n}"));
        assert!(processed.contains("pub struct RequestTextBlock {"));
        assert!(processed.contains("pub request_text_block_type: SystemType,"));
        // Union variants follow their renamed payloads.
        assert!(processed.contains(
            "pub enum MessageContent {\n    InputContentBlockArray(Vec<InputContentBlock>),"
        ));
        assert!(
            processed.contains("pub enum InputContentBlockContent {\n    BlockArray(Vec<Block>),")
        );
        assert!(processed.contains("RequestTextBlockArray(Vec<RequestTextBlock>)"));
        assert!(processed.contains("pub struct Base64ImageSourceContent {"));
        assert!(processed.contains("pub struct Container {"));
        assert!(processed.contains("pub struct RefusalStopDetails {"));
        assert!(processed.contains("pub refusal_stop_details_type: RefusalStopDetailsType,"));
        assert!(processed.contains("pub struct ToolsetConfigs {"));
        assert!(processed.contains("pub toolset_configs_type: Option<TypeConfig>,"));

        // An enum variant is a wire value under `rename_all`, never a type reference.
        assert!(processed.contains("pub enum Base64ImageSourceType {\n    Base64,\n    Content,"));

        // Compatibility is achieved by pinning the emitted name, not by aliasing.
        assert!(!processed.contains("pub type "));
        for structural_name in ["ContentElement", "ContainerClass", "TBlock", "ErTypeConfig"] {
            assert!(
                !processed.contains(structural_name),
                "{structural_name} should have been renamed"
            );
        }
    }

    #[test]
    fn stabilize_anthropic_generated_names_rejects_structural_placeholder_names() {
        assert!(is_structural_placeholder_type_name("ErNewMemberConfig"));
        assert!(is_structural_placeholder_type_name("ContainerClass"));
        assert!(is_structural_placeholder_type_name("ContentElement"));
        assert!(!is_structural_placeholder_type_name("ErrorResponse"));

        let source = format!(
            "{}\npub struct ErNewMemberConfig {{\n}}\n",
            quicktype_output()
        );

        let error = stabilize_anthropic_generated_names(&source).unwrap_err();

        assert!(error.contains("ErNewMemberConfig"), "{error}");
        assert!(error.contains("ANTHROPIC_PUBLIC_TYPE_NAMES"), "{error}");
    }

    #[test]
    fn stabilize_anthropic_generated_names_fails_when_a_pinned_name_disappears() {
        let source =
            quicktype_output().replace("pub struct ContainerClass {", "pub struct Dropped {");

        let error = stabilize_anthropic_generated_names(&source).unwrap_err();

        assert!(error.contains("ContainerClass"), "{error}");
        assert!(error.contains("Container"), "{error}");
    }
}

#[cfg(test)]
mod google_post_process_tests {
    use super::{
        add_type_enum_lowercase_aliases, create_essential_google_schemas,
        extract_type_name_from_ref, preserve_google_public_enum_variant_names, serde_json,
    };

    fn discovery_spec_with_media_resolution_refs(refs: &[&str]) -> serde_json::Value {
        let properties = refs
            .iter()
            .enumerate()
            .map(|(index, reference)| {
                (
                    format!("mediaResolution{index}"),
                    serde_json::json!({ "$ref": reference }),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        let mut schemas = serde_json::Map::from_iter([
            (
                "GenerateContentRequest".to_string(),
                serde_json::json!({ "type": "object", "properties": properties }),
            ),
            (
                "GenerateContentResponse".to_string(),
                serde_json::json!({ "type": "object" }),
            ),
        ]);
        for reference in refs {
            let schema_name = if reference.starts_with('#') {
                extract_type_name_from_ref(reference).unwrap()
            } else {
                (*reference).to_string()
            };
            schemas.insert(
                schema_name,
                serde_json::json!({
                    "type": "object",
                    "properties": { "level": { "type": "string" } }
                }),
            );
        }
        serde_json::json!({ "schemas": schemas })
    }

    #[test]
    fn strips_google_v1main_schema_prefix_from_public_definitions_and_refs() {
        let spec = discovery_spec_with_media_resolution_refs(&["V1mainMediaResolution"]);

        let generated = create_essential_google_schemas(&spec).unwrap();
        let definitions = generated["definitions"].as_object().unwrap();

        assert!(definitions.contains_key("MediaResolution"));
        assert!(!definitions.contains_key("V1mainMediaResolution"));
        assert_eq!(
            definitions["GenerateContentRequest"]["properties"]["mediaResolution0"]["$ref"],
            "#/definitions/MediaResolution"
        );
    }

    #[test]
    fn strips_google_v1main_schema_prefix_from_fragment_refs() {
        let spec =
            discovery_spec_with_media_resolution_refs(&["#/definitions/V1mainMediaResolution"]);

        let generated = create_essential_google_schemas(&spec).unwrap();
        let definitions = generated["definitions"].as_object().unwrap();

        assert!(definitions.contains_key("MediaResolution"));
        assert!(!definitions.contains_key("V1mainMediaResolution"));
        assert_eq!(
            definitions["GenerateContentRequest"]["properties"]["mediaResolution0"]["$ref"],
            "#/definitions/MediaResolution"
        );
    }

    #[test]
    fn rejects_google_public_schema_name_collisions() {
        let spec = discovery_spec_with_media_resolution_refs(&[
            "MediaResolution",
            "V1mainMediaResolution",
        ]);

        let error = create_essential_google_schemas(&spec).unwrap_err();

        assert!(error.contains("Google schema name normalization collision"));
        assert!(error.contains("MediaResolution"));
        assert!(error.contains("V1mainMediaResolution"));
    }

    #[test]
    fn preserves_string_variant_when_quicktype_renames_it() {
        let input = r#"pub enum Type {
    #[serde(rename = "STRING")]
    TypeString,
}"#;

        let output = add_type_enum_lowercase_aliases(input);
        let output = preserve_google_public_enum_variant_names(&output);

        assert!(output.contains("#[serde(rename = \"STRING\", alias = \"string\")]\n    String,"));
        assert!(!output.contains("TypeString"));
    }

    #[test]
    fn preserves_function_calling_none_variant_when_quicktype_renames_it() {
        let input = r#"pub enum FunctionCallingConfigMode {
    #[serde(rename = "NONE")]
    ModeNone,
}"#;

        let output = preserve_google_public_enum_variant_names(input);

        assert!(output.contains("#[serde(rename = \"NONE\")]\n    None,"));
        assert!(!output.contains("ModeNone"));
    }
}
