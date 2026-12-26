use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub mod probe;
pub mod verified;

use crate::types::CoreResult;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind")]
pub enum BusEvent {
    SessionStart { mode: String },
    PromptSent { gear: String, msg_count: usize },
    ReplyDone {
        chars: usize,
        reasoning_chars: usize,
        finish_reason: String,
        cache_n: u32,
        prompt_n: u32,
        predicted_n: u32,
        tok_per_sec_x10: u32,
    },
    Error { source: String, message: String },
}

pub struct EventBus {
    trace_path: Option<PathBuf>,
    writer: Option<BufWriter<File>>,
    count: usize,
}

impl EventBus {
    pub fn new(traces_dir: Option<&Path>, max_traces: usize) -> CoreResult<Self> {
        let (trace_path, writer) = match traces_dir {
            Some(dir) => {
                fs::create_dir_all(dir)
                    .map_err(|e| format!("failed to create trace directory {}: {e}", dir.display()))?;
                if max_traces > 0 {
                    prune_old_traces(dir, max_traces.saturating_sub(1));
                }
                let millis = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                let path = dir.join(format!("trace_{millis}_{}.jsonl", std::process::id()));
                let file = File::create(&path)
                    .map_err(|e| format!("failed to create trace {}: {e}", path.display()))?;
                (Some(path), Some(BufWriter::new(file)))
            }
            None => (None, None),
        };
        Ok(Self {
            trace_path,
            writer,
            count: 0,
        })
    }

    pub fn emit(&mut self, event: BusEvent) {
        self.count += 1;
        if let Some(w) = self.writer.as_mut()
            && let Ok(line) = serde_json::to_string(&event) {
                let _ = writeln!(w, "{line}");
                let _ = w.flush();
            }
    }

    pub fn trace_path(&self) -> Option<&Path> {
        self.trace_path.as_deref()
    }

    pub fn count(&self) -> usize {
        self.count
    }
}

fn prune_old_traces(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(Option<SystemTime>, usize, String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if !p.is_file() {
                return None;
            }
            let name = p.file_name()?.to_str()?.to_string();
            if name.starts_with("trace_") && name.ends_with(".jsonl") {
                let mtime = e.metadata().and_then(|m| m.modified()).ok();
                let len = name.len();
                Some((mtime, len, name, p))
            } else {
                None
            }
        })
        .collect();

    if files.len() <= keep {
        return;
    }
    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
    let remove_count = files.len() - keep;
    for (_, _, _, path) in files.into_iter().take(remove_count) {
        let _ = fs::remove_file(path);
    }
}

pub fn replay_trace(path: &Path) -> CoreResult<Vec<BusEvent>> {
    let file = File::open(path)
        .map_err(|e| format!("failed to open trace {}: {e}", path.display()))?;
    let reader = BufReader::new(file);
    let mut events = Vec::new();
    for (idx, line) in reader.lines().enumerate() {
        let line = line.map_err(|e| format!("read error at line {}: {e}", idx + 1))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let ev: BusEvent = serde_json::from_str(trimmed)
            .map_err(|e| format!("invalid event at line {}: {e}", idx + 1))?;
        events.push(ev);
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_replay_and_prune_traces() {
        let dir = std::env::temp_dir().join(format!("ai_core_bus_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        File::create(dir.join("trace_0001_1.jsonl")).unwrap();
        File::create(dir.join("trace_0002_1.jsonl")).unwrap();
        File::create(dir.join("trace_0003_1.jsonl")).unwrap();

        let mut bus = EventBus::new(Some(&dir), 2).unwrap();
        let ev1 = BusEvent::SessionStart { mode: "free-chat".into() };
        let ev2 = BusEvent::ReplyDone {
            chars: 42,
            reasoning_chars: 120,
            finish_reason: "stop".into(),
            cache_n: 80,
            prompt_n: 16,
            predicted_n: 12,
            tok_per_sec_x10: 776,
        };
        bus.emit(ev1.clone());
        bus.emit(ev2.clone());
        assert_eq!(bus.count(), 2);

        let remaining: Vec<_> = fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(remaining.len(), 2);

        let path = bus.trace_path().unwrap().to_path_buf();
        let replayed = replay_trace(&path).unwrap();
        assert_eq!(replayed, vec![ev1, ev2]);
        let _ = fs::remove_dir_all(&dir);
    }
}
