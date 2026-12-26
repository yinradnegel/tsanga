use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

const WHOLE_FILE_MAX_BYTES: usize = 3400;
const CHUNK_TARGET_BYTES: usize = 1400;
const CHUNK_MAX_LINES: usize = 40;
const CHUNK_OVERLAP_LINES: usize = 6;
const MAX_LINE_DISPLAY_BYTES: usize = 1500;
const MAX_CANDIDATES_CHECKED: usize = 24;

#[derive(Debug, Clone)]
pub struct ChunkSource<'a> {
    pub file_idx: usize,
    pub rel_path: &'a str,
    pub abs_path: &'a Path,
    pub is_code: bool,
    pub raw: &'a str,
}

#[derive(Debug, Clone)]
struct ChunkMeta {
    file_idx: usize,
    rel_path: String,
    abs_path: PathBuf,
    start_line: usize,
    end_line: usize,
    total_lines: usize,
    whole: bool,
    is_code: bool,
    table_header: Option<String>,
    doc_len: u32,
    terms: Vec<(u32, u16)>,
}

#[derive(Debug, Clone, Default)]
pub struct Bm25Index {
    term_ids: HashMap<String, u32>,
    df: Vec<u32>,
    chunks: Vec<ChunkMeta>,
    avgdl: f64,
}

impl Bm25Index {
    pub fn build(sources: &[ChunkSource<'_>]) -> Self {
        let mut idx = Self::default();
        let mut scratch = String::with_capacity(64);
        for src in sources {
            idx.append_file_chunks(src, &mut scratch);
        }
        idx.recompute_stats();
        idx
    }

    pub fn update_incremental(
        &mut self,
        ordered_files: &[(PathBuf, String, bool)],
        fresh_texts: &HashMap<PathBuf, String>,
    ) {
        let mut by_path: HashMap<PathBuf, Vec<ChunkMeta>> = HashMap::new();
        for ch in self.chunks.drain(..) {
            by_path.entry(ch.abs_path.clone()).or_default().push(ch);
        }

        let mut next_chunks = Vec::new();
        let mut scratch = String::with_capacity(64);
        for (file_idx, (abs_path, rel_path, is_code)) in ordered_files.iter().enumerate() {
            if let Some(raw) = fresh_texts.get(abs_path) {
                let src = ChunkSource {
                    file_idx,
                    rel_path,
                    abs_path,
                    is_code: *is_code,
                    raw,
                };
                self.append_file_chunks_into(&src, &mut scratch, &mut next_chunks);
            } else if let Some(mut old_chunks) = by_path.remove(abs_path) {
                for ch in &mut old_chunks {
                    ch.file_idx = file_idx;
                    ch.rel_path.clone_from(rel_path);
                    ch.is_code = *is_code;
                }
                next_chunks.extend(old_chunks);
            }
        }
        self.chunks = next_chunks;
        self.recompute_stats();
    }

    fn append_file_chunks(&mut self, src: &ChunkSource<'_>, scratch: &mut String) {
        let mut added = Vec::new();
        self.append_file_chunks_into(src, scratch, &mut added);
        self.chunks.extend(added);
    }

    fn append_file_chunks_into(
        &mut self,
        src: &ChunkSource<'_>,
        scratch: &mut String,
        out: &mut Vec<ChunkMeta>,
    ) {
        let lines: Vec<&str> = src.raw.lines().collect();
        let total_lines = lines.len();
        if total_lines == 0 {
            return;
        }

        if src.raw.len() <= WHOLE_FILE_MAX_BYTES {
            let (doc_len, terms) = self.index_text(src.raw, scratch);
            out.push(ChunkMeta {
                file_idx: src.file_idx,
                rel_path: src.rel_path.to_string(),
                abs_path: src.abs_path.to_path_buf(),
                start_line: 1,
                end_line: total_lines,
                total_lines,
                whole: true,
                is_code: src.is_code,
                table_header: None,
                doc_len,
                terms,
            });
            return;
        }

        let ext = Path::new(src.rel_path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");
        let is_table = matches!(ext, "csv" | "tsv") && total_lines > 2;
        let table_header = is_table.then(|| lines[0].to_string());
        let mut pos = if is_table { 1 } else { 0 };

        while pos < total_lines {
            let start_idx = pos;
            let mut end_idx = pos;
            let mut bytes = 0usize;
            while end_idx < total_lines && (end_idx - start_idx) < CHUNK_MAX_LINES {
                let line_cost = lines[end_idx].len().min(MAX_LINE_DISPLAY_BYTES) + 8;
                if end_idx > start_idx && bytes + line_cost > CHUNK_TARGET_BYTES {
                    break;
                }
                bytes += line_cost;
                end_idx += 1;
            }
            let slice_text = lines[start_idx..end_idx].join("\n");
            let (doc_len, terms) = self.index_text(&slice_text, scratch);
            out.push(ChunkMeta {
                file_idx: src.file_idx,
                rel_path: src.rel_path.to_string(),
                abs_path: src.abs_path.to_path_buf(),
                start_line: start_idx + 1,
                end_line: end_idx,
                total_lines,
                whole: false,
                is_code: src.is_code,
                table_header: table_header.clone(),
                doc_len,
                terms,
            });
            if end_idx >= total_lines {
                break;
            }
            let step = (end_idx - start_idx).saturating_sub(CHUNK_OVERLAP_LINES).max(1);
            pos = start_idx + step;
        }
    }

    fn index_text(&mut self, text: &str, scratch: &mut String) -> (u32, Vec<(u32, u16)>) {
        let mut doc_len = 0u32;
        let mut counts: BTreeMap<u32, u16> = BTreeMap::new();
        for_each_token(text, scratch, |tok| {
            doc_len = doc_len.saturating_add(1);
            let tid = if let Some(&id) = self.term_ids.get(tok) {
                id
            } else {
                let id = self.df.len() as u32;
                self.term_ids.insert(tok.to_string(), id);
                self.df.push(0);
                id
            };
            let c = counts.entry(tid).or_insert(0);
            *c = c.saturating_add(1);
        });
        (doc_len, counts.into_iter().collect())
    }

    fn recompute_stats(&mut self) {
        self.df.fill(0);
        let mut total_len: u64 = 0;
        for ch in &self.chunks {
            total_len += u64::from(ch.doc_len);
            for &(tid, _) in &ch.terms {
                if let Some(slot) = self.df.get_mut(tid as usize) {
                    *slot = slot.saturating_add(1);
                }
            }
        }
        self.avgdl = if self.chunks.is_empty() {
            0.0
        } else {
            (total_len as f64) / (self.chunks.len() as f64)
        };
    }

    fn score_chunks(&self, query: &str) -> Vec<(f64, usize)> {
        let q_lower = query.to_lowercase();
        let mut q_ids = Vec::new();
        let mut seen_ids = BTreeSet::new();
        let mut scratch = String::with_capacity(64);
        for_each_token(query, &mut scratch, |tok| {
            if let Some(&tid) = self.term_ids.get(tok)
                && seen_ids.insert(tid) {
                    q_ids.push(tid);
                }
        });

        let n_docs = self.chunks.len() as f64;
        let avgdl = self.avgdl.max(1.0);
        let k1 = 1.5_f64;
        let b = 0.75_f64;

        let mut scored: Vec<(f64, usize)> = self
            .chunks
            .iter()
            .enumerate()
            .map(|(idx, ch)| {
                let mut bm25 = 0.0_f64;
                let dl = f64::from(ch.doc_len).max(1.0);
                for &tid in &q_ids {
                    if let Ok(pos) = ch.terms.binary_search_by_key(&tid, |(id, _)| *id) {
                        let tf = f64::from(ch.terms[pos].1);
                        let df = f64::from(self.df[tid as usize]);
                        let idf = (1.0 + (n_docs - df + 0.5) / (df + 0.5)).ln();
                        let denom = tf + k1 * (1.0 - b + b * (dl / avgdl));
                        bm25 += idf * ((tf * (k1 + 1.0)) / denom);
                    }
                }
                let p_boost = path_boost(&ch.rel_path, &q_lower);
                let eff_boost = if bm25 > 0.0 { p_boost } else { p_boost * 0.25 };
                (bm25 + eff_boost, idx)
            })
            .collect();

        scored.sort_by(|a, b_item| {
            let ca = &self.chunks[a.1];
            let cb = &self.chunks[b_item.1];
            b_item
                .0
                .total_cmp(&a.0)
                .then_with(|| cb.is_code.cmp(&ca.is_code))
                .then_with(|| ca.rel_path.cmp(&cb.rel_path))
                .then_with(|| ca.start_line.cmp(&cb.start_line))
        });
        scored
    }

    pub fn ranked_paths(&self, query: &str, all_files: &[(String, bool)]) -> Vec<String> {
        let mut best_by_path: HashMap<&str, f64> = HashMap::new();
        for (total, idx) in self.score_chunks(query) {
            let rel = self.chunks[idx].rel_path.as_str();
            let entry = best_by_path.entry(rel).or_insert(0.0);
            if total > *entry {
                *entry = total;
            }
        }

        let mut ranked: Vec<(f64, bool, &str)> = all_files
            .iter()
            .map(|(rel, is_code)| {
                let sc = best_by_path.get(rel.as_str()).copied().unwrap_or(0.0);
                (sc, *is_code, rel.as_str())
            })
            .collect();
        ranked.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(b.2))
        });
        ranked.into_iter().map(|(_, _, r)| r.to_string()).collect()
    }

    pub fn select_focused(&self, query: &str, max_total_bytes: usize) -> (String, BTreeSet<String>) {
        if self.chunks.is_empty() || max_total_bytes == 0 {
            return (String::new(), BTreeSet::new());
        }

        let scored = self.score_chunks(query);
        let max_score = scored.first().map_or(0.0, |x| x.0);
        let mut file_order: Vec<usize> = Vec::new();
        let mut file_ranges: BTreeMap<usize, Vec<(usize, usize)>> = BTreeMap::new();
        let mut file_meta: BTreeMap<usize, &ChunkMeta> = BTreeMap::new();
        let mut file_rendered: BTreeMap<usize, String> = BTreeMap::new();
        let mut cached_texts: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        let mut total_bytes = 0usize;
        let mut checked = 0usize;

        for (score, chunk_idx) in scored {
            if max_score > 0.0 && score <= 0.0 && !file_ranges.is_empty() {
                break;
            }
            if checked >= MAX_CANDIDATES_CHECKED && !file_ranges.is_empty() {
                break;
            }
            let ch = &self.chunks[chunk_idx];
            if max_score > 0.0 && !file_ranges.is_empty() {
                let threshold = if ch.whole { max_score * 0.08 } else { max_score * 0.15 };
                if score < threshold {
                    continue;
                }
            }
            checked += 1;

            if let std::collections::btree_map::Entry::Vacant(e) = cached_texts.entry(ch.file_idx) {
                let Ok(raw) = fs::read_to_string(&ch.abs_path) else {
                    continue;
                };
                e.insert(raw.lines().map(str::to_string).collect());
            }

            let mut next_ranges = file_ranges.get(&ch.file_idx).cloned().unwrap_or_default();
            if !try_insert_or_merge_range(&mut next_ranges, ch.start_line, ch.end_line, ch.whole) {
                continue;
            }
            let Some(lines) = cached_texts.get(&ch.file_idx) else {
                continue;
            };
            let next_block = render_file_ranges(&next_ranges, ch, lines);
            let old_len = file_rendered.get(&ch.file_idx).map_or(0, String::len);
            let next_total = total_bytes - old_len + next_block.len();
            if next_total <= max_total_bytes {
                if !file_order.contains(&ch.file_idx) {
                    file_order.push(ch.file_idx);
                }
                total_bytes = next_total;
                file_ranges.insert(ch.file_idx, next_ranges);
                file_meta.insert(ch.file_idx, ch);
                file_rendered.insert(ch.file_idx, next_block);
            }
        }

        let mut included_whole = BTreeSet::new();
        let mut out = String::with_capacity(total_bytes);
        for fidx in &file_order {
            if let Some(block) = file_rendered.get(fidx) {
                out.push_str(block);
            }
            if let (Some(ranges), Some(meta)) = (file_ranges.get(fidx), file_meta.get(fidx))
                && ranges.len() == 1 && ranges[0].0 == 1 && ranges[0].1 >= meta.total_lines {
                    included_whole.insert(meta.rel_path.clone());
                }
        }
        (out, included_whole)
    }
}

fn try_insert_or_merge_range(
    ranges: &mut Vec<(usize, usize)>,
    start: usize,
    end: usize,
    whole: bool,
) -> bool {
    for r in ranges.iter_mut() {
        if start <= r.1 + 3 && end + 3 >= r.0 {
            r.0 = r.0.min(start);
            r.1 = r.1.max(end);
            merge_overlapping(ranges);
            return true;
        }
    }
    if !whole && ranges.len() >= 2 {
        return false;
    }
    ranges.push((start, end));
    ranges.sort_by_key(|r| r.0);
    true
}

fn merge_overlapping(ranges: &mut Vec<(usize, usize)>) {
    ranges.sort_by_key(|r| r.0);
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (s, e) in ranges.drain(..) {
        if let Some(last) = merged.last_mut()
            && s <= last.1 + 3 {
                last.1 = last.1.max(e);
                continue;
            }
        merged.push((s, e));
    }
    *ranges = merged;
}

fn render_file_ranges(ranges: &[(usize, usize)], meta: &ChunkMeta, lines: &[String]) -> String {
    let mut out = String::new();
    for &(start, end) in ranges {
        let s_idx = start.saturating_sub(1).min(lines.len());
        let e_idx = end.min(lines.len());
        if s_idx >= e_idx {
            continue;
        }
        if start == 1 && end >= meta.total_lines {
            out.push_str(&format!("--- BEGIN FILE: {} ---\n", meta.rel_path));
        } else {
            out.push_str(&format!(
                "--- BEGIN FILE: {} [lines {}..={} of {}] ---\n",
                meta.rel_path, start, e_idx, meta.total_lines
            ));
            if start > 1
                && let Some(hdr) = &meta.table_header {
                    out.push_str(&format!("L1: {}\n", clip_line(hdr)));
                }
        }
        for (offset, line) in lines[s_idx..e_idx].iter().enumerate() {
            out.push_str(&format!("L{}: {}\n", start + offset, clip_line(line)));
        }
        out.push_str(&format!("--- END FILE ({} lines) ---\n", meta.total_lines));
    }
    out
}

fn clip_line(line: &str) -> String {
    if line.len() <= MAX_LINE_DISPLAY_BYTES {
        return line.to_string();
    }
    let mut cut = MAX_LINE_DISPLAY_BYTES;
    while cut > 0 && !line.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}...[truncated]", &line[..cut])
}

fn path_boost(rel_path: &str, q_lower: &str) -> f64 {
    if q_lower.is_empty() {
        return 0.0;
    }
    let p_lower = rel_path.to_lowercase();
    if q_lower.contains(&p_lower) {
        return 4.0;
    }
    if let Some(fname) = Path::new(&p_lower).file_name().and_then(|n| n.to_str()) {
        if q_lower.contains(fname) {
            return 3.0;
        }
        if let Some(stem) = Path::new(fname).file_stem().and_then(|s| s.to_str())
            && stem.chars().count() >= 3 && q_lower.contains(stem) {
                return 1.5;
            }
    }
    0.0
}

pub fn for_each_token<F: FnMut(&str)>(text: &str, scratch: &mut String, mut f: F) {
    scratch.clear();
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                scratch.push(lc);
            }
        } else if !scratch.is_empty() {
            if is_keep_token(scratch) {
                f(scratch.as_str());
            }
            scratch.clear();
        }
    }
    if is_keep_token(scratch) {
        f(scratch.as_str());
    }
    scratch.clear();
}

fn is_keep_token(tok: &str) -> bool {
    let chars = tok.chars().count();
    chars >= 2 || (chars == 1 && tok.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokenize_vec(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut scratch = String::new();
        for_each_token(text, &mut scratch, |tok| out.push(tok.to_string()));
        out
    }

    #[test]
    fn retrieves_needles_from_large_markdown_and_csv_with_header_and_merges_overlaps() {
        let dir = std::env::temp_dir().join(format!("tsanga_ret_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mut doc = String::new();
        for i in 1..=200 {
            if i == 172 {
                doc.push_str("Clause 12.06 Zone-4 fragile freight surcharge is 145 EUR max 18 kg.\n");
            } else {
                doc.push_str(&format!("Section {i:03} standard warehouse verification cold chain batch.\n"));
            }
        }
        let mut csv = String::from("timestamp_utc,node_id,status,latency_ms\n");
        for i in 1..=600 {
            if i == 520 {
                csv.push_str("2026-11-18T04:22:10Z,edge-eu-07,DEGRADED_DISK,942\n");
            } else {
                csv.push_str(&format!("2026-11-18T01:00:00Z,edge-us-01,HEALTHY,{}\n", i % 30));
            }
        }
        let doc_p = dir.join("policy.md");
        let csv_p = dir.join("metrics.csv");
        fs::write(&doc_p, &doc).unwrap();
        fs::write(&csv_p, &csv).unwrap();

        let idx = Bm25Index::build(&[
            ChunkSource { file_idx: 0, rel_path: "policy.md", abs_path: &doc_p, is_code: false, raw: &doc },
            ChunkSource { file_idx: 1, rel_path: "metrics.csv", abs_path: &csv_p, is_code: false, raw: &csv },
        ]);

        let (focused_doc, whole_doc) = idx.select_focused("What is the Clause 12.06 Zone-4 fragile surcharge?", 4096);
        assert!(focused_doc.contains("145 EUR"));
        assert!(focused_doc.contains("L172:"));
        assert!(!whole_doc.contains("policy.md"));
        assert_eq!(focused_doc.matches("L172:").count(), 1);

        let (focused_csv, _) = idx.select_focused("Which node_id had DEGRADED_DISK in metrics.csv?", 4096);
        assert!(focused_csv.contains("L1: timestamp_utc,node_id,status,latency_ms"));
        assert!(focused_csv.contains("L521: 2026-11-18T04:22:10Z,edge-eu-07,DEGRADED_DISK,942"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tokenizes_unicode_cyrillic_and_single_digits() {
        let toks = tokenize_vec("Ошибка Zone 4 ERR_CLOCK_409");
        assert!(toks.contains(&"ошибка".to_string()));
        assert!(toks.contains(&"zone".to_string()));
        assert!(toks.contains(&"4".to_string()));
        assert!(toks.contains(&"409".to_string()));
    }
}
