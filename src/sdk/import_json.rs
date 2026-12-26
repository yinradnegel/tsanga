use std::fs;
use std::path::Path;

use serde::Deserialize;

use crate::sdk::{ApiSchema, CapClass, CapMethod};
use crate::types::CoreResult;

const MAX_IMPORT_JSON_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Deserialize, Default)]
struct JsonSchemaInput {
    #[serde(default)]
    version: String,
    #[serde(default)]
    singletons: Vec<JsonSingleton>,
    #[serde(default)]
    utility_functions: Vec<JsonUtil>,
    #[serde(default)]
    classes: Vec<JsonClass>,
}

#[derive(Deserialize, Default)]
struct JsonSingleton {
    #[serde(default)]
    name: String,
    #[serde(rename = "type", default)]
    type_name: String,
}

#[derive(Deserialize, Default)]
struct JsonUtil {
    #[serde(default)]
    name: String,
    #[serde(default)]
    min_args: u8,
    #[serde(default = "default_vararg_max")]
    max_args: u8,
}

fn default_vararg_max() -> u8 {
    255
}

#[derive(Deserialize, Default)]
struct JsonMethod {
    #[serde(default)]
    name: String,
    #[serde(default)]
    sig: String,
    #[serde(default)]
    min_args: u8,
    #[serde(default)]
    max_args: u8,
}

#[derive(Deserialize, Default)]
struct JsonClass {
    #[serde(default)]
    name: String,
    #[serde(default)]
    inherits: String,
    #[serde(default)]
    methods: Vec<JsonMethod>,
    #[serde(default)]
    signals: Vec<String>,
    #[serde(default)]
    properties: Vec<String>,
    #[serde(default)]
    constants: Vec<String>,
    #[serde(default)]
    constructors: Vec<String>,
}

pub fn import_json_api(json_path: &Path, out_cap: &Path) -> CoreResult<ApiSchema> {
    let meta = fs::metadata(json_path)
        .map_err(|e| format!("failed to inspect {}: {e}", json_path.display()))?;
    if meta.len() > MAX_IMPORT_JSON_BYTES {
        return Err(format!("schema JSON {} exceeds 64 MiB limit", json_path.display()));
    }
    let raw = fs::read(json_path)
        .map_err(|e| format!("failed to read {}: {e}", json_path.display()))?;
    let parsed: JsonSchemaInput = serde_json::from_slice(&raw)
        .map_err(|e| format!("invalid schema JSON {}: {e}", json_path.display()))?;

    let mut classes: Vec<CapClass> = parsed
        .classes
        .into_iter()
        .filter(|c| !c.name.is_empty())
        .map(|c| CapClass {
            name: c.name,
            inherits: c.inherits,
            methods: c
                .methods
                .into_iter()
                .map(|m| CapMethod {
                    sig: if m.sig.is_empty() { format!("{}()", m.name) } else { m.sig },
                    name: m.name,
                    min_args: m.min_args,
                    max_args: m.max_args,
                })
                .collect(),
            signals: c.signals,
            properties: c.properties,
            constants: c.constants,
            constructors: c.constructors,
        })
        .collect();
    classes.sort_by(|a, b| a.name.cmp(&b.name));

    let singletons = parsed
        .singletons
        .into_iter()
        .map(|s| (s.name, if s.type_name.is_empty() { String::new() } else { s.type_name }))
        .collect();
    let utility_functions = parsed
        .utility_functions
        .into_iter()
        .filter(|u| !u.name.is_empty())
        .map(|u| (u.name, u.min_args, u.max_args))
        .collect();

    let api = ApiSchema {
        version: if parsed.version.is_empty() { "Custom 1.0".into() } else { parsed.version },
        classes,
        singletons,
        utility_functions,
    };
    api.save(out_cap)?;
    Ok(api)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_generic_json_api_into_tscap() {
        let dir = std::env::temp_dir().join(format!("tsanga_imp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let json_p = dir.join("sdk.json");
        let cap_p = dir.join("sdk.cap");
        fs::write(
            &json_p,
            r#"{"version":"SDK 2.0","classes":[{"name":"Mesh","methods":[{"name":"split","sig":"split(n: int)","min_args":1,"max_args":1}]}]}"#,
        )
        .unwrap();
        let api = import_json_api(&json_p, &cap_p).unwrap();
        assert_eq!(api.version, "SDK 2.0");
        assert!(ApiSchema::load(&cap_p).unwrap().has_member("Mesh", "split"));
        let _ = fs::remove_dir_all(&dir);
    }
}
