use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

pub mod call_check;
pub mod import_godot;
pub mod import_json;

use crate::types::CoreResult;

const MAGIC: &[u8; 8] = b"TSCAP001";
const MAX_CAP_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_CAP_STR_BYTES: usize = 16 * 1024;
const MAX_CAP_ITEMS: usize = 65_536;

#[derive(Debug, Clone)]
pub struct CapMethod {
    pub name: String,
    pub sig: String,
    pub min_args: u8,
    pub max_args: u8,
}

#[derive(Debug, Clone)]
pub struct CapClass {
    pub name: String,
    pub inherits: String,
    pub methods: Vec<CapMethod>,
    pub signals: Vec<String>,
    pub properties: Vec<String>,
    pub constants: Vec<String>,
    pub constructors: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ApiSchema {
    pub version: String,
    pub classes: Vec<CapClass>,
    pub singletons: Vec<(String, String)>,
    pub utility_functions: Vec<(String, u8, u8)>,
}

pub use call_check::SyntaxRules;

pub fn is_binary_capsule(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 8];
    f.read_exact(&mut magic).is_ok() && &magic == MAGIC
}

impl ApiSchema {
    pub fn save(&self, path: &Path) -> CoreResult<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create capsule dir {}: {e}", parent.display()))?;
        }
        let file = File::create(path)
            .map_err(|e| format!("failed to create {}: {e}", path.display()))?;
        let mut w = BufWriter::new(file);
        w.write_all(MAGIC).map_err(io_err)?;
        write_str(&mut w, &self.version)?;
        write_u32(&mut w, self.singletons.len() as u32)?;
        for (name, ty) in &self.singletons {
            write_str(&mut w, name)?;
            write_str(&mut w, ty)?;
        }
        write_u32(&mut w, self.utility_functions.len() as u32)?;
        for (name, min_a, max_a) in &self.utility_functions {
            write_str(&mut w, name)?;
            w.write_all(&[*min_a, *max_a]).map_err(io_err)?;
        }
        write_u32(&mut w, self.classes.len() as u32)?;
        for c in &self.classes {
            write_str(&mut w, &c.name)?;
            write_str(&mut w, &c.inherits)?;
            write_u32(&mut w, c.methods.len() as u32)?;
            for m in &c.methods {
                write_str(&mut w, &m.name)?;
                write_str(&mut w, &m.sig)?;
                w.write_all(&[m.min_args, m.max_args]).map_err(io_err)?;
            }
            write_u32(&mut w, c.signals.len() as u32)?;
            for s in &c.signals {
                write_str(&mut w, s)?;
            }
            write_u32(&mut w, c.properties.len() as u32)?;
            for p in &c.properties {
                write_str(&mut w, p)?;
            }
            write_u32(&mut w, c.constants.len() as u32)?;
            for k in &c.constants {
                write_str(&mut w, k)?;
            }
            write_u32(&mut w, c.constructors.len() as u32)?;
            for ct in &c.constructors {
                write_str(&mut w, ct)?;
            }
        }
        w.flush().map_err(io_err)
    }

    pub fn load(path: &Path) -> CoreResult<Self> {
        let meta = fs::metadata(path)
            .map_err(|e| format!("failed to inspect {}: {e}", path.display()))?;
        if meta.len() > MAX_CAP_FILE_BYTES {
            return Err(format!("capsule {} exceeds 32 MiB limit", path.display()));
        }
        let file = File::open(path)
            .map_err(|e| format!("failed to open {}: {e}", path.display()))?;
        let mut r = BufReader::new(file);
        let mut magic = [0u8; 8];
        r.read_exact(&mut magic).map_err(io_err)?;
        if &magic != MAGIC {
            return Err(format!("invalid or outdated capsule header in {} (expected TSCAP001)", path.display()));
        }
        let version = read_str(&mut r)?;
        let s_len = read_count(&mut r, "singletons")?;
        let mut singletons = Vec::with_capacity(s_len);
        for _ in 0..s_len {
            singletons.push((read_str(&mut r)?, read_str(&mut r)?));
        }
        let u_len = read_count(&mut r, "utilities")?;
        let mut utility_functions = Vec::with_capacity(u_len);
        for _ in 0..u_len {
            let name = read_str(&mut r)?;
            let mut b = [0u8; 2];
            r.read_exact(&mut b).map_err(io_err)?;
            utility_functions.push((name, b[0], b[1]));
        }
        let c_len = read_count(&mut r, "classes")?;
        let mut classes = Vec::with_capacity(c_len);
        for _ in 0..c_len {
            let name = read_str(&mut r)?;
            let inherits = read_str(&mut r)?;
            let m_len = read_count(&mut r, "methods")?;
            let mut methods = Vec::with_capacity(m_len);
            for _ in 0..m_len {
                let mname = read_str(&mut r)?;
                let msig = read_str(&mut r)?;
                let mut b = [0u8; 2];
                r.read_exact(&mut b).map_err(io_err)?;
                methods.push(CapMethod {
                    name: mname,
                    sig: msig,
                    min_args: b[0],
                    max_args: b[1],
                });
            }
            let sig_len = read_count(&mut r, "signals")?;
            let mut signals = Vec::with_capacity(sig_len);
            for _ in 0..sig_len {
                signals.push(read_str(&mut r)?);
            }
            let p_len = read_count(&mut r, "properties")?;
            let mut properties = Vec::with_capacity(p_len);
            for _ in 0..p_len {
                properties.push(read_str(&mut r)?);
            }
            let k_len = read_count(&mut r, "constants")?;
            let mut constants = Vec::with_capacity(k_len);
            for _ in 0..k_len {
                constants.push(read_str(&mut r)?);
            }
            let ct_len = read_count(&mut r, "constructors")?;
            let mut constructors = Vec::with_capacity(ct_len);
            for _ in 0..ct_len {
                constructors.push(read_str(&mut r)?);
            }
            classes.push(CapClass {
                name,
                inherits,
                methods,
                signals,
                properties,
                constants,
                constructors,
            });
        }
        Ok(Self {
            version,
            classes,
            singletons,
            utility_functions,
        })
    }

    pub fn find_class(&self, name: &str) -> Option<&CapClass> {
        self.classes
            .binary_search_by(|c| c.name.as_str().cmp(name))
            .ok()
            .map(|idx| &self.classes[idx])
    }

    pub fn class_chain(&self, name: &str) -> Vec<&CapClass> {
        let mut chain = Vec::new();
        let mut cur = name;
        let mut seen = BTreeSet::new();
        while !cur.is_empty() && seen.insert(cur.to_string()) {
            let Some(c) = self.find_class(cur) else {
                break;
            };
            chain.push(c);
            cur = c.inherits.as_str();
        }
        chain
    }

    pub fn find_method(&self, class_or_singleton: &str, method: &str) -> Option<&CapMethod> {
        let resolved = self
            .singletons
            .iter()
            .find(|(n, _)| n == class_or_singleton)
            .map(|(_, t)| t.as_str())
            .unwrap_or(class_or_singleton);
        for c in self.class_chain(resolved) {
            if let Some(m) = c.methods.iter().find(|m| m.name == method) {
                return Some(m);
            }
        }
        None
    }

    pub fn has_member(&self, class_or_singleton: &str, member: &str) -> bool {
        let resolved = self
            .singletons
            .iter()
            .find(|(n, _)| n == class_or_singleton)
            .map(|(_, t)| t.as_str())
            .unwrap_or(class_or_singleton);
        self.class_chain(resolved).into_iter().any(|c| {
            c.methods.iter().any(|m| m.name == member)
                || c.properties
                    .iter()
                    .any(|p| p.split(':').next().map(str::trim) == Some(member))
                || c.signals
                    .iter()
                    .any(|s| s.split('(').next().map(str::trim) == Some(member))
                || c.constants
                    .iter()
                    .any(|k| k.split('=').next().map(str::trim) == Some(member))
        })
    }

    pub fn format_class_detail(&self, class_name: &str) -> Option<String> {
        let resolved = self
            .singletons
            .iter()
            .find(|(n, _)| n == class_name)
            .map(|(_, t)| t.as_str())
            .unwrap_or(class_name);
        let chain = self.class_chain(resolved);
        let head = chain.first()?;
        let mut out = format!("{} ({})\n", head.name, self.version);
        if chain.len() > 1 {
            let parents: Vec<&str> = chain.iter().skip(1).map(|c| c.name.as_str()).collect();
            out.push_str(&format!("inherits: {}\n", parents.join(" -> ")));
        }
        if !head.constructors.is_empty() {
            out.push_str(&format!("constructors: {}\n", head.constructors.join(", ")));
        }
        if !head.constants.is_empty() {
            out.push_str(&format!("constants: {}\n", head.constants.join(", ")));
        }
        if !head.properties.is_empty() {
            out.push_str(&format!("properties: {}\n", head.properties.join(", ")));
        }
        if !head.signals.is_empty() {
            out.push_str(&format!("signals: {}\n", head.signals.join(", ")));
        }
        out.push_str("methods:\n");
        for m in &head.methods {
            out.push_str(&format!("  {}\n", m.sig));
        }
        Some(out)
    }

    pub fn format_brief_for_query(
        &self,
        primary_refs: &[String],
        secondary_refs: &[String],
        query: &str,
        max_bytes: usize,
    ) -> String {
        let keywords: Vec<String> = query
            .to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|w| w.len() >= 3)
            .map(str::to_string)
            .collect();
        let ordered = self.select_brief_classes(primary_refs, secondary_refs, &keywords);
        let mut out = format!("API ({}):\n", self.version);
        for cls_name in ordered {
            let Some(c) = self.find_class(&cls_name) else {
                continue;
            };
            let line = format_class_brief(c, &keywords);
            if out.len() + line.len() > max_bytes {
                break;
            }
            out.push_str(&line);
        }
        out
    }

    fn select_brief_classes(
        &self,
        primary_refs: &[String],
        secondary_refs: &[String],
        keywords: &[String],
    ) -> Vec<String> {
        let singletons: HashMap<&str, &str> = self
            .singletons
            .iter()
            .map(|(n, t)| (n.as_str(), t.as_str()))
            .collect();
        let mut selected = BTreeSet::new();
        let mut ordered = Vec::new();
        for r in primary_refs {
            let resolved = singletons.get(r.as_str()).copied().unwrap_or(r.as_str());
            if let Some(c) = self.find_class(resolved) {
                if selected.insert(c.name.clone()) {
                    ordered.push(c.name.clone());
                }
                self.push_matching_ancestors(&c.name, keywords, &mut selected, &mut ordered);
            }
        }
        self.push_matching_singletons(keywords, &mut selected, &mut ordered);
        for r in secondary_refs {
            let resolved = singletons.get(r.as_str()).copied().unwrap_or(r.as_str());
            if let Some(c) = self.find_class(resolved)
                && selected.insert(c.name.clone()) {
                    ordered.push(c.name.clone());
                }
        }
        self.push_property_types(&mut selected, &mut ordered);
        ordered
    }

    fn push_matching_ancestors(
        &self,
        class_name: &str,
        keywords: &[String],
        selected: &mut BTreeSet<String>,
        ordered: &mut Vec<String>,
    ) {
        if keywords.is_empty() {
            return;
        }
        let mut anc_scored: Vec<(usize, String)> = self
            .class_chain(class_name)
            .into_iter()
            .skip(1)
            .filter_map(|anc| {
                let hits = anc
                    .methods
                    .iter()
                    .filter(|m| keywords.iter().any(|kw| m.name.contains(kw)))
                    .count();
                (hits > 0).then(|| (hits, anc.name.clone()))
            })
            .collect();
        anc_scored.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, anc_name) in anc_scored.into_iter().take(2) {
            if selected.insert(anc_name.clone()) {
                ordered.push(anc_name);
            }
        }
    }

    fn push_matching_singletons(
        &self,
        keywords: &[String],
        selected: &mut BTreeSet<String>,
        ordered: &mut Vec<String>,
    ) {
        if keywords.is_empty() {
            return;
        }
        let mut s_scored: Vec<(usize, &str)> = self
            .singletons
            .iter()
            .filter_map(|(sname, tname)| {
                let c = self.find_class(tname)?;
                let s_low = sname.to_ascii_lowercase();
                let mut sc = 0usize;
                for kw in keywords {
                    if s_low.contains(kw) {
                        sc += 50;
                    }
                    sc += c.methods.iter().filter(|m| m.name.contains(kw)).count() * 10;
                }
                (sc > 0).then_some((sc, tname.as_str()))
            })
            .collect();
        s_scored.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, tname) in s_scored.into_iter().take(2) {
            if selected.insert(tname.to_string()) {
                ordered.push(tname.to_string());
            }
        }
    }

    fn push_property_types(&self, selected: &mut BTreeSet<String>, ordered: &mut Vec<String>) {
        let prop_types: Vec<String> = ordered
            .iter()
            .filter_map(|name| self.find_class(name))
            .flat_map(|c| c.properties.iter())
            .filter_map(|p| p.split(':').nth(1).map(str::trim))
            .filter(|ty| !matches!(*ty, "String" | "str") && ty.starts_with(|c: char| c.is_ascii_uppercase()))
            .map(str::to_string)
            .collect();
        for ty in prop_types {
            if self.find_class(&ty).is_some() && selected.insert(ty.clone()) {
                ordered.push(ty);
            }
        }
    }

    pub fn hints_for_error(&self, err_text: &str) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for token in err_text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
            if token.len() >= 4
                && token.starts_with(|c: char| c.is_ascii_uppercase())
                && self.has_class_or_singleton(token)
                && seen.insert(token.to_string())
            {
                let h = self.member_hints(token);
                if !h.is_empty() {
                    out.push(format!("{token}{h}"));
                }
            }
        }
        out
    }

    pub(super) fn member_hints(&self, class_or_singleton: &str) -> String {
        let resolved = self
            .singletons
            .iter()
            .find(|(n, _)| n == class_or_singleton)
            .map(|(_, t)| t.as_str())
            .unwrap_or(class_or_singleton);
        let Some(c) = self.find_class(resolved) else {
            return String::new();
        };
        let mut parts = Vec::new();
        if !c.constructors.is_empty() {
            let cts: Vec<&str> = c.constructors.iter().take(6).map(String::as_str).collect();
            parts.push(format!("ctors: {}", cts.join("; ")));
        }
        if !c.constants.is_empty() {
            let cs: Vec<&str> = c.constants.iter().take(8).map(String::as_str).collect();
            parts.push(format!("constants: {}", cs.join(", ")));
        }
        if !c.properties.is_empty() {
            let ps: Vec<&str> = c.properties.iter().take(6).map(String::as_str).collect();
            parts.push(format!("properties: {}", ps.join(", ")));
        }
        if !c.methods.is_empty() {
            let ms: Vec<&str> = c.methods.iter().take(8).map(|m| m.name.as_str()).collect();
            parts.push(format!("methods: {}", ms.join(", ")));
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!(" ({})", parts.join("; "))
        }
    }

    pub(super) fn has_class_or_singleton(&self, name: &str) -> bool {
        self.find_class(name).is_some() || self.singletons.iter().any(|(n, _)| n == name)
    }

    pub fn total_methods(&self) -> usize {
        self.classes.iter().map(|c| c.methods.len()).sum()
    }
}

fn format_class_brief(c: &CapClass, keywords: &[String]) -> String {
    let mut line = if c.inherits.is_empty() {
        format!("- {}", c.name)
    } else {
        format!("- {} : {}", c.name, c.inherits)
    };
    let mut ranked_methods: Vec<(usize, &str)> = c
        .methods
        .iter()
        .map(|m| {
            let mut sc = keywords.iter().filter(|kw| m.name.contains(kw.as_str())).count() * 20;
            if c.methods.len() <= 24 {
                sc += 1;
            }
            (sc, m.sig.as_str())
        })
        .collect();
    ranked_methods.sort_by_key(|a| std::cmp::Reverse(a.0));
    let methods: Vec<&str> = ranked_methods.into_iter().take(10).map(|(_, s)| s).collect();
    if !methods.is_empty() {
        line.push_str(" | methods: ");
        line.push_str(&methods.join("; "));
    }
    if !c.properties.is_empty() {
        let props: Vec<&str> = c.properties.iter().take(8).map(String::as_str).collect();
        line.push_str(" | props: ");
        line.push_str(&props.join(", "));
    }
    if !c.constructors.is_empty() {
        let ctors: Vec<&str> = c.constructors.iter().take(6).map(String::as_str).collect();
        line.push_str(" | ctors: ");
        line.push_str(&ctors.join("; "));
    }
    if !c.constants.is_empty() {
        let consts: Vec<&str> = c.constants.iter().take(8).map(String::as_str).collect();
        line.push_str(" | consts: ");
        line.push_str(&consts.join(", "));
    }
    if !c.signals.is_empty() {
        let sigs: Vec<&str> = c.signals.iter().take(6).map(String::as_str).collect();
        line.push_str(" | signals: ");
        line.push_str(&sigs.join(", "));
    }
    line.push('\n');
    line
}

fn io_err(e: std::io::Error) -> String {
    format!("capsule I/O error: {e}")
}

fn write_u32(w: &mut impl Write, v: u32) -> CoreResult<()> {
    w.write_all(&v.to_le_bytes()).map_err(io_err)
}

fn write_str(w: &mut impl Write, s: &str) -> CoreResult<()> {
    write_u32(w, s.len() as u32)?;
    w.write_all(s.as_bytes()).map_err(io_err)
}

fn read_u32(r: &mut impl Read) -> CoreResult<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b).map_err(io_err)?;
    Ok(u32::from_le_bytes(b))
}

fn read_count(r: &mut impl Read, label: &str) -> CoreResult<usize> {
    let count = read_u32(r)? as usize;
    if count > MAX_CAP_ITEMS {
        return Err(format!("capsule {label} count {count} exceeds limit {MAX_CAP_ITEMS}"));
    }
    Ok(count)
}

fn read_str(r: &mut impl Read) -> CoreResult<String> {
    let len = read_u32(r)? as usize;
    if len > MAX_CAP_STR_BYTES {
        return Err(format!("capsule string length {len} exceeds limit {MAX_CAP_STR_BYTES}"));
    }
    let mut b = vec![0u8; len];
    r.read_exact(&mut b).map_err(io_err)?;
    String::from_utf8(b).map_err(|e| format!("invalid UTF-8 in capsule: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_roundtrip_and_syntax_driven_checks() {
        let api = ApiSchema {
            version: "TestEngine 1.0".into(),
            singletons: vec![("Input".into(), "Input".into())],
            utility_functions: vec![("print".into(), 0, 255)],
            classes: vec![
                CapClass {
                    name: "Actor".into(),
                    inherits: String::new(),
                    methods: vec![CapMethod {
                        name: "step".into(),
                        sig: "step() -> void".into(),
                        min_args: 0,
                        max_args: 0,
                    }],
                    signals: Vec::new(),
                    properties: Vec::new(),
                    constants: Vec::new(),
                    constructors: Vec::new(),
                },
                CapClass {
                    name: "Input".into(),
                    inherits: String::new(),
                    methods: vec![CapMethod {
                        name: "pressed".into(),
                        sig: "pressed(name: str) -> bool".into(),
                        min_args: 1,
                        max_args: 1,
                    }],
                    signals: Vec::new(),
                    properties: Vec::new(),
                    constants: Vec::new(),
                    constructors: Vec::new(),
                },
            ],
        };
        let p = std::env::temp_dir().join(format!("tsanga_cap_{}.cap", std::process::id()));
        api.save(&p).unwrap();
        let loaded = ApiSchema::load(&p).unwrap();
        let _ = fs::remove_file(&p);

        let syn = SyntaxRules::default();
        let bad = loaded.check_code_calls(&syn, &["Actor".into()], &["tick".into()], "func tick():\n\tmissing_fn()\n\tInput.pressed()\n");
        assert_eq!(bad.len(), 2);

        let ok = loaded.check_code_calls(&syn, &["Actor".into()], &["tick".into()], "signal hit(n)\n@export_range(0, 10) var v = 1\nfunc tick():\n\tif Input.pressed(\"jump\"):\n\t\tstep()\n");
        assert!(ok.is_empty(), "unexpected: {:?}", ok);

        let corrupt = std::env::temp_dir().join(format!("tsanga_corrupt_{}.cap", std::process::id()));
        let mut raw = Vec::from(*MAGIC);
        raw.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        fs::write(&corrupt, raw).unwrap();
        assert!(ApiSchema::load(&corrupt).is_err());
        let _ = fs::remove_file(&corrupt);
    }
}
