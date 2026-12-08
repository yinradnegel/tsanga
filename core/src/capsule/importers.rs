use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use serde::Deserialize;

use crate::abi::CoreResult;
use crate::capsule::api_schema::{ApiSchema, CapClass, CapMethod};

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

#[derive(Deserialize, Default)]
struct GodotRawDump {
    #[serde(default)]
    header: GodotRawHeader,
    #[serde(default)]
    builtin_classes: Vec<GodotRawBuiltin>,
    #[serde(default)]
    classes: Vec<GodotRawClass>,
    #[serde(default)]
    singletons: Vec<GodotRawSingleton>,
    #[serde(default)]
    utility_functions: Vec<GodotRawBuiltinMethod>,
}

#[derive(Deserialize, Default)]
struct GodotRawHeader {
    #[serde(default)]
    version_full_name: String,
}

#[derive(Deserialize, Default)]
struct GodotRawSingleton {
    #[serde(default)]
    name: String,
    #[serde(rename = "type", default)]
    type_name: String,
}

#[derive(Deserialize, Default)]
struct GodotRawArg {
    #[serde(default)]
    name: String,
    #[serde(rename = "type", default)]
    type_name: String,
    #[serde(default)]
    default_value: Option<String>,
}

#[derive(Deserialize, Default)]
struct GodotRawRet {
    #[serde(rename = "type", default)]
    type_name: String,
}

#[derive(Deserialize, Default)]
struct GodotRawBuiltinMethod {
    #[serde(default)]
    name: String,
    #[serde(default)]
    return_type: String,
    #[serde(default)]
    arguments: Vec<GodotRawArg>,
    #[serde(default)]
    is_vararg: bool,
}

#[derive(Deserialize, Default)]
struct GodotRawMember {
    #[serde(default)]
    name: String,
    #[serde(rename = "type", default)]
    type_name: String,
}

#[derive(Deserialize, Default)]
struct GodotRawConstant {
    #[serde(default)]
    name: String,
    #[serde(default)]
    value: serde_json::Value,
}

#[derive(Deserialize, Default)]
struct GodotRawConstructor {
    #[serde(default)]
    arguments: Vec<GodotRawArg>,
}

#[derive(Deserialize, Default)]
struct GodotRawBuiltin {
    #[serde(default)]
    name: String,
    #[serde(default)]
    methods: Vec<GodotRawBuiltinMethod>,
    #[serde(default)]
    members: Vec<GodotRawMember>,
    #[serde(default)]
    constants: Vec<GodotRawConstant>,
    #[serde(default)]
    constructors: Vec<GodotRawConstructor>,
}

#[derive(Deserialize, Default)]
struct GodotRawClassMethod {
    #[serde(default)]
    name: String,
    #[serde(default)]
    return_value: Option<GodotRawRet>,
    #[serde(default)]
    arguments: Vec<GodotRawArg>,
    #[serde(default)]
    is_static: bool,
    #[serde(default)]
    is_vararg: bool,
}

#[derive(Deserialize, Default)]
struct GodotRawSignal {
    #[serde(default)]
    name: String,
    #[serde(default)]
    arguments: Vec<GodotRawArg>,
}

#[derive(Deserialize, Default)]
struct GodotRawClass {
    #[serde(default)]
    name: String,
    #[serde(default)]
    inherits: String,
    #[serde(default)]
    methods: Vec<GodotRawClassMethod>,
    #[serde(default)]
    signals: Vec<GodotRawSignal>,
    #[serde(default)]
    properties: Vec<GodotRawMember>,
    #[serde(default)]
    constants: Vec<GodotRawConstant>,
}

pub fn import_godot_api(godot_bin: &Path, work_dir: &Path, out_cap: &Path) -> CoreResult<ApiSchema> {
    if !godot_bin.is_file() {
        return Err(format!("godot binary not found: {}", godot_bin.display()));
    }
    let dump_dir = work_dir.join("_api_dump");
    let _ = fs::remove_dir_all(&dump_dir);
    fs::create_dir_all(&dump_dir)
        .map_err(|e| format!("failed to create dump dir {}: {e}", dump_dir.display()))?;

    let status = Command::new(godot_bin)
        .args(["--headless", "--dump-extension-api"])
        .current_dir(&dump_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("failed to execute {}: {e}", godot_bin.display()))?;

    let json_path = dump_dir.join("extension_api.json");
    if !status.success() || !json_path.is_file() {
        let _ = fs::remove_dir_all(&dump_dir);
        return Err(format!("--dump-extension-api failed (status: {status})"));
    }

    let raw_bytes = fs::read(&json_path)
        .map_err(|e| format!("failed to read {}: {e}", json_path.display()))?;
    let _ = fs::remove_dir_all(&dump_dir);

    let dump: GodotRawDump = serde_json::from_slice(&raw_bytes)
        .map_err(|e| format!("failed to parse extension_api.json: {e}"))?;

    let mut classes = Vec::with_capacity(dump.classes.len() + dump.builtin_classes.len());

    for b in dump.builtin_classes {
        if b.name.is_empty() {
            continue;
        }
        let methods = b
            .methods
            .into_iter()
            .map(|m| {
                let (min_args, max_args) = arg_bounds(&m.arguments, m.is_vararg);
                let args = fmt_args(&m.arguments, m.is_vararg);
                let ret = if m.return_type.is_empty() { "void" } else { &m.return_type };
                let sig = format!("{}({args}) -> {ret}", m.name);
                CapMethod { name: m.name, sig, min_args, max_args }
            })
            .collect();
        let properties = b.members.into_iter().map(|p| format!("{}: {}", p.name, p.type_name)).collect();
        let constants = format_constants(b.constants);
        let constructors = b
            .constructors
            .into_iter()
            .map(|ct| format!("{}({})", b.name, fmt_args(&ct.arguments, false)))
            .collect();
        classes.push(CapClass {
            name: b.name,
            inherits: String::new(),
            methods,
            signals: Vec::new(),
            properties,
            constants,
            constructors,
        });
    }

    for c in dump.classes {
        if c.name.is_empty() {
            continue;
        }
        let methods = c
            .methods
            .into_iter()
            .map(|m| {
                let (min_args, max_args) = arg_bounds(&m.arguments, m.is_vararg);
                let args = fmt_args(&m.arguments, m.is_vararg);
                let ret = m
                    .return_value
                    .as_ref()
                    .map(|r| r.type_name.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("void");
                let prefix = if m.is_static { "static " } else { "" };
                let sig = format!("{prefix}{}({args}) -> {ret}", m.name);
                CapMethod { name: m.name, sig, min_args, max_args }
            })
            .collect();
        let signals = c
            .signals
            .into_iter()
            .map(|s| format!("{}({})", s.name, fmt_args(&s.arguments, false)))
            .collect();
        let properties = c.properties.into_iter().map(|p| format!("{}: {}", p.name, p.type_name)).collect();
        let constants = format_constants(c.constants);
        classes.push(CapClass {
            name: c.name,
            inherits: c.inherits,
            methods,
            signals,
            properties,
            constants,
            constructors: Vec::new(),
        });
    }

    classes.sort_by(|a, b| a.name.cmp(&b.name));
    let singletons = dump.singletons.into_iter().map(|s| (s.name, s.type_name)).collect();
    let utility_functions = dump
        .utility_functions
        .into_iter()
        .filter(|u| !u.name.is_empty())
        .map(|u| {
            let (min_a, max_a) = arg_bounds(&u.arguments, u.is_vararg);
            (u.name, min_a, max_a)
        })
        .collect();

    let api = ApiSchema {
        version: dump.header.version_full_name,
        classes,
        singletons,
        utility_functions,
    };
    api.save(out_cap)?;
    Ok(api)
}

fn arg_bounds(args: &[GodotRawArg], is_vararg: bool) -> (u8, u8) {
    let min_a = args.iter().filter(|a| a.default_value.is_none()).count().min(254) as u8;
    let max_a = if is_vararg { 255 } else { args.len().min(254) as u8 };
    (min_a, max_a)
}

fn format_constants(raw: Vec<GodotRawConstant>) -> Vec<String> {
    raw.into_iter()
        .filter(|c| !c.name.is_empty())
        .map(|c| match c.value {
            serde_json::Value::String(s) if !s.is_empty() && s.len() <= 32 => format!("{} = {s}", c.name),
            serde_json::Value::Number(n) => format!("{} = {n}", c.name),
            _ => c.name,
        })
        .collect()
}

fn fmt_args(args: &[GodotRawArg], is_vararg: bool) -> String {
    let mut parts: Vec<String> = args
        .iter()
        .map(|a| match &a.default_value {
            Some(def) if !def.is_empty() => format!("{}: {} = {def}", a.name, a.type_name),
            _ => format!("{}: {}", a.name, a.type_name),
        })
        .collect();
    if is_vararg {
        parts.push("...".to_string());
    }
    parts.join(", ")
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
