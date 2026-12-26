use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::types::CoreResult;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifiedEdit {
    pub file: String,
    pub start_line: usize,
    pub end_line: usize,
    pub replace: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifiedEntry {
    pub timestamp_ms: u128,
    pub capsules: Vec<String>,
    pub task: String,
    pub plan: String,
    pub edits: Vec<VerifiedEdit>,
    pub oracle: String,
}

pub fn save_verified(
    dir: &Path,
    capsules: &[String],
    task: &str,
    plan: &str,
    edits: &[VerifiedEdit],
    oracle: &str,
) -> CoreResult<PathBuf> {
    fs::create_dir_all(dir)
        .map_err(|e| format!("failed to create verified dir {}: {e}", dir.display()))?;
    let path = dir.join("verified.jsonl");
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let entry = VerifiedEntry {
        timestamp_ms,
        capsules: capsules.to_vec(),
        task: task.to_string(),
        plan: plan.to_string(),
        edits: edits.to_vec(),
        oracle: oracle.to_string(),
    };
    let line = serde_json::to_string(&entry)
        .map_err(|e| format!("failed to serialize verified entry: {e}"))?;
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let mut w = BufWriter::new(file);
    writeln!(w, "{line}").map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    w.flush().map_err(|e| format!("failed to flush {}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_verified_jsonl_entry() {
        let dir = std::env::temp_dir().join(format!("ai_flywheel_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let edits = vec![VerifiedEdit {
            file: "scripts/player.gd".into(),
            start_line: 6,
            end_line: 9,
            replace: "func f():\n\tpass".into(),
        }];
        let p = save_verified(&dir, &["godot4".into()], "add jump", "update fn", &edits, "godot-headless").unwrap();
        let raw = fs::read_to_string(&p).unwrap();
        let parsed: VerifiedEntry = serde_json::from_str(raw.trim()).unwrap();
        assert_eq!(parsed.task, "add jump");
        assert_eq!(parsed.edits, edits);
        let _ = fs::remove_dir_all(&dir);
    }
}
