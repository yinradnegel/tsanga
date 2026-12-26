use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use serde::Deserialize;

use crate::sdk::{ApiSchema, CapClass, CapMethod};
use crate::types::CoreResult;

const MAX_GODOT_JSON_BYTES: u64 = 64 * 1024 * 1024;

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

    let meta = fs::metadata(&json_path)
        .map_err(|e| format!("failed to inspect {}: {e}", json_path.display()))?;
    if meta.len() > MAX_GODOT_JSON_BYTES {
        let _ = fs::remove_dir_all(&dump_dir);
        return Err("extension_api.json exceeds 64 MiB limit".into());
    }

    let raw_bytes = fs::read(&json_path)
        .map_err(|e| format!("failed to read {}: {e}", json_path.display()))?;
    let _ = fs::remove_dir_all(&dump_dir);

    let dump: GodotRawDump = serde_json::from_slice(&raw_bytes)
        .map_err(|e| format!("failed to parse extension_api.json: {e}"))?;

    let api = build_schema_from_dump(dump);
    api.save(out_cap)?;
    Ok(api)
}

fn build_schema_from_dump(dump: GodotRawDump) -> ApiSchema {
    let mut classes = Vec::with_capacity(dump.classes.len() + dump.builtin_classes.len());
    for b in dump.builtin_classes {
        if let Some(c) = convert_builtin(b) {
            classes.push(c);
        }
    }
    for c in dump.classes {
        if let Some(cls) = convert_class(c) {
            classes.push(cls);
        }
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
    ApiSchema {
        version: dump.header.version_full_name,
        classes,
        singletons,
        utility_functions,
    }
}

fn convert_builtin(b: GodotRawBuiltin) -> Option<CapClass> {
    if b.name.is_empty() {
        return None;
    }
    let methods = b
        .methods
        .into_iter()
        .map(|m| {
            let (min_args, max_args) = arg_bounds(&m.arguments, m.is_vararg);
            let args = fmt_args(&m.arguments, m.is_vararg);
            let ret = if m.return_type.is_empty() { "void" } else { &m.return_type };
            CapMethod { sig: format!("{}({args}) -> {ret}", m.name), name: m.name, min_args, max_args }
        })
        .collect();
    let properties = b.members.into_iter().map(|p| format!("{}: {}", p.name, p.type_name)).collect();
    let constants = format_constants(b.constants);
    let constructors = b
        .constructors
        .into_iter()
        .map(|ct| format!("{}({})", b.name, fmt_args(&ct.arguments, false)))
        .collect();
    Some(CapClass {
        name: b.name,
        inherits: String::new(),
        methods,
        signals: Vec::new(),
        properties,
        constants,
        constructors,
    })
}

fn convert_class(c: GodotRawClass) -> Option<CapClass> {
    if c.name.is_empty() {
        return None;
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
            CapMethod { sig: format!("{prefix}{}({args}) -> {ret}", m.name), name: m.name, min_args, max_args }
        })
        .collect();
    let signals = c
        .signals
        .into_iter()
        .map(|s| format!("{}({})", s.name, fmt_args(&s.arguments, false)))
        .collect();
    let properties = c.properties.into_iter().map(|p| format!("{}: {}", p.name, p.type_name)).collect();
    let constants = format_constants(c.constants);
    Some(CapClass {
        name: c.name,
        inherits: c.inherits,
        methods,
        signals,
        properties,
        constants,
        constructors: Vec::new(),
    })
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
