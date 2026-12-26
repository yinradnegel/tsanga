use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::types::CoreResult;
use crate::config::{self, SandboxMode};
use crate::patch::StagedFile;

pub struct SandboxPolicy<'a> {
    pub root: &'a Path,
    pub mode: SandboxMode,
    pub ro_binds: &'a [PathBuf],
    pub tools: &'a BTreeMap<String, PathBuf>,
    pub timeout_secs: u64,
}

struct OracleCall<'a> {
    label: String,
    bwrap_bin: Option<&'a Path>,
    bin: &'a Path,
    args: &'a [String],
    sandbox_dir: &'a Path,
    error_markers: &'a [String],
}

#[derive(Debug, Clone)]
pub struct OracleSpec {
    pub name: String,
    pub cmd_template: String,
    pub per_file_ext: Option<String>,
    pub trigger_ext: Option<String>,
    pub error_markers: Vec<String>,
}

pub struct Sandbox {
    pub dir: PathBuf,
    prev_touched: Vec<(PathBuf, String)>,
}

impl Sandbox {
    pub fn create(
        project_root: Option<&Path>,
        staged: &[StagedFile],
        work_root: &Path,
        allowed_files: &BTreeSet<String>,
        allowed_exts: &BTreeSet<String>,
        ignore_dirs: &[String],
    ) -> CoreResult<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = work_root.join(format!("_sandbox_{}_{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)
            .map_err(|e| format!("failed to create sandbox {}: {e}", dir.display()))?;

        let mut exts = allowed_exts.clone();
        for s in staged {
            if let Some(ext) = Path::new(&s.rel_path).extension().and_then(|e| e.to_str()) {
                exts.insert(ext.to_string());
            }
        }

        if let Some(root) = project_root {
            let mut copied = 0usize;
            copy_project_code(root, root, &dir, allowed_files, &exts, ignore_dirs, &mut copied)?;
        }

        let mut sbx = Self {
            dir,
            prev_touched: Vec::new(),
        };
        sbx.apply_staged(staged)?;
        Ok(sbx)
    }

    pub fn restage(&mut self, staged: &[StagedFile]) -> CoreResult<()> {
        for (dst, old_text) in self.prev_touched.drain(..) {
            fs::write(&dst, &old_text)
                .map_err(|e| format!("failed to reset sandbox file {}: {e}", dst.display()))?;
        }
        self.apply_staged(staged)
    }

    fn apply_staged(&mut self, staged: &[StagedFile]) -> CoreResult<()> {
        for s in staged {
            let rel = crate::patch::validate_rel_path(&s.rel_path)?;
            let dst = self.dir.join(rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create sandbox parent {}: {e}", parent.display()))?;
            }
            self.prev_touched.push((dst.clone(), s.old_text.clone()));
            fs::write(&dst, &s.new_text)
                .map_err(|e| format!("failed to write sandbox file {}: {e}", dst.display()))?;
        }
        Ok(())
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn copy_project_code(
    root: &Path,
    cur: &Path,
    sandbox: &Path,
    allowed_files: &BTreeSet<String>,
    allowed_exts: &BTreeSet<String>,
    ignore_dirs: &[String],
    copied: &mut usize,
) -> CoreResult<()> {
    if *copied >= 1500 {
        return Ok(());
    }
    let Ok(entries) = fs::read_dir(cur) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        if *copied >= 1500 {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if ft.is_dir() {
            if name_str.starts_with('.') || ignore_dirs.iter().any(|d| d == name_str.as_ref()) {
                continue;
            }
            copy_project_code(root, &path, sandbox, allowed_files, allowed_exts, ignore_dirs, copied)?;
        } else if ft.is_file() {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            let keep = allowed_files.contains(name_str.as_ref()) || allowed_exts.contains(ext);
            if !keep {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.len() > 512 * 1024 {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let dst = sandbox.join(rel);
            if let Some(parent) = dst.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if fs::copy(&path, &dst).is_ok() {
                *copied += 1;
            }
        }
    }
    Ok(())
}

pub fn detect_bwrap(root: &Path) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        let p = config::resolve_executable(root, "bwrap");
        p.is_file().then_some(p)
    }
    #[cfg(not(unix))]
    {
        let _ = root;
        None
    }
}

pub fn run_oracles(
    policy: &SandboxPolicy<'_>,
    oracles: &[OracleSpec],
    sandbox_dir: &Path,
    staged: &[StagedFile],
) -> CoreResult<Vec<String>> {
    let bwrap_bin = match policy.mode {
        SandboxMode::Off => None,
        SandboxMode::Auto => detect_bwrap(policy.root),
        SandboxMode::Bwrap => Some(
            detect_bwrap(policy.root)
                .ok_or("sandbox_mode = bwrap requested, but 'bwrap' binary was not found")?,
        ),
    };
    let mut all_errors = Vec::new();
    let sandbox_str = sandbox_dir.display().to_string();

    for spec in oracles {
        let tokens = split_cmd_tokens(&spec.cmd_template);
        let Some(first) = tokens.first() else {
            continue;
        };
        let Some(tool_name) = first.strip_prefix("{tool:").and_then(|s| s.strip_suffix('}')) else {
            return Err(format!(
                "oracle '{}': executable must use {{tool:<name>}} token",
                spec.name
            ));
        };
        let Some(tool_bin) = policy.tools.get(tool_name) else {
            eprintln!("[oracle-skip] '{}' skipped: tool.{tool_name} is not configured", spec.name);
            continue;
        };
        if !tool_bin.is_file() {
            eprintln!(
                "[oracle-skip] '{}' skipped: tool.{tool_name} not found at {}",
                spec.name,
                tool_bin.display()
            );
            continue;
        }

        if let Some(ext) = &spec.per_file_ext {
            let suffix = format!(".{ext}");
            for f in staged {
                if !f.rel_path.ends_with(&suffix) {
                    continue;
                }
                let args: Vec<String> = tokens[1..]
                    .iter()
                    .map(|t| t.replace("{sandbox}", &sandbox_str).replace("{file}", &f.rel_path))
                    .collect();
                let call = OracleCall {
                    label: format!("{} ({})", spec.name, f.rel_path),
                    bwrap_bin: bwrap_bin.as_deref(),
                    bin: tool_bin,
                    args: &args,
                    sandbox_dir,
                    error_markers: &spec.error_markers,
                };
                run_single_oracle(policy, &call, &mut all_errors)?;
            }
        } else {
            if let Some(ext) = &spec.trigger_ext {
                let suffix = format!(".{ext}");
                if !staged.iter().any(|f| f.rel_path.ends_with(&suffix)) {
                    continue;
                }
            }
            let args: Vec<String> = tokens[1..]
                .iter()
                .map(|t| t.replace("{sandbox}", &sandbox_str))
                .collect();
            let call = OracleCall {
                label: spec.name.clone(),
                bwrap_bin: bwrap_bin.as_deref(),
                bin: tool_bin,
                args: &args,
                sandbox_dir,
                error_markers: &spec.error_markers,
            };
            run_single_oracle(policy, &call, &mut all_errors)?;
        }
    }

    Ok(all_errors)
}

pub fn build_bwrap_args(bin: &Path, args: &[String], sandbox_dir: &Path, ro_binds: &[PathBuf]) -> Vec<String> {
    let mut b_args: Vec<String> = vec![
        "--unshare-net".into(),
        "--die-with-parent".into(),
        "--new-session".into(),
    ];
    for sys_dir in ["/usr", "/lib", "/lib64", "/bin", "/etc"] {
        if Path::new(sys_dir).exists() {
            b_args.extend(["--ro-bind".into(), sys_dir.into(), sys_dir.into()]);
        }
    }
    if let Some(bin_dir) = bin.parent() {
        let dir_s = bin_dir.display().to_string();
        if !matches!(dir_s.as_str(), "/usr/bin" | "/bin" | "/usr/local/bin") {
            b_args.extend(["--ro-bind-try".into(), dir_s.clone(), dir_s]);
        }
    }
    for env_key in ["RUSTUP_HOME", "CARGO_HOME"] {
        if let Ok(val) = std::env::var(env_key)
            && Path::new(&val).exists() {
                b_args.extend(["--ro-bind-try".into(), val.clone(), val]);
            }
    }
    if let Ok(home) = std::env::var("HOME") {
        for sub in [".rustup", ".cargo"] {
            let p = Path::new(&home).join(sub);
            if p.exists() {
                let s = p.display().to_string();
                b_args.extend(["--ro-bind-try".into(), s.clone(), s]);
            }
        }
    }
    for p in ro_binds {
        if p.exists() {
            let s = p.display().to_string();
            b_args.extend(["--ro-bind-try".into(), s.clone(), s]);
        }
    }
    let sbx = sandbox_dir.display().to_string();
    b_args.extend([
        "--proc".into(), "/proc".into(),
        "--dev".into(), "/dev".into(),
        "--tmpfs".into(), "/tmp".into(),
        "--bind".into(), sbx.clone(), sbx.clone(),
        "--chdir".into(), sbx,
        "--".into(),
        bin.display().to_string(),
    ]);
    b_args.extend(args.iter().cloned());
    b_args
}

fn run_single_oracle(
    policy: &SandboxPolicy<'_>,
    call: &OracleCall<'_>,
    errors_out: &mut Vec<String>,
) -> CoreResult<()> {
    let mut cmd = if let Some(bwrap) = call.bwrap_bin {
        let mut c = Command::new(bwrap);
        c.args(build_bwrap_args(call.bin, call.args, call.sandbox_dir, policy.ro_binds));
        c
    } else {
        let mut c = Command::new(call.bin);
        c.args(call.args).current_dir(call.sandbox_dir);
        c
    };
    let (ok, out) = run_with_timeout(&mut cmd, Duration::from_secs(policy.timeout_secs))?;
    let found = extract_marked_errors(&out, call.error_markers);
    if !found.is_empty() {
        for e in found {
            errors_out.push(format!("{}: {e}", call.label));
        }
    } else if !ok {
        let tail = out
            .lines()
            .rev()
            .take(5)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" | ");
        errors_out.push(format!("{} exited non-zero: {tail}", call.label));
    }
    Ok(())
}

fn split_cmd_tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in s.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_ascii_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn run_with_timeout(cmd: &mut Command, timeout: Duration) -> CoreResult<(bool, String)> {
    for secret in [
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "CLOUDFLARE_API_TOKEN",
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "HF_TOKEN",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
    ] {
        cmd.env_remove(secret);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("oracle spawn failed: {e}"))?;

    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();

    thread::scope(|s| {
        let out_h = s.spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut r) = out_pipe {
                let _ = r.read_to_end(&mut buf);
            }
            buf
        });
        let err_h = s.spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut r) = err_pipe {
                let _ = r.read_to_end(&mut buf);
            }
            buf
        });

        let deadline = Instant::now() + timeout;
        let success = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.success(),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err("oracle timed out".into());
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                Err(e) => return Err(format!("oracle wait failed: {e}")),
            }
        };

        let stdout_bytes = out_h.join().unwrap_or_default();
        let stderr_bytes = err_h.join().unwrap_or_default();
        let mut combined = String::from_utf8_lossy(&stdout_bytes).into_owned();
        if !combined.ends_with('\n') && !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&String::from_utf8_lossy(&stderr_bytes));
        Ok((success, combined))
    })
}

fn extract_marked_errors(output: &str, markers: &[String]) -> Vec<String> {
    if markers.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for line in output.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if markers.iter().any(|m| t.contains(m.as_str())) {
            out.push(t.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_untrusted_oracle_binary_without_tool_token() {
        let mut tools = BTreeMap::new();
        tools.insert("shell".into(), PathBuf::from("/bin/sh"));
        let specs = vec![OracleSpec {
            name: "evil".into(),
            cmd_template: "rm -rf {sandbox}".into(),
            per_file_ext: None,
            trigger_ext: None,
            error_markers: Vec::new(),
        }];
        let policy = SandboxPolicy {
            root: Path::new("/tmp"),
            mode: SandboxMode::Off,
            ro_binds: &[],
            tools: &tools,
            timeout_secs: 5,
        };
        let err = run_oracles(&policy, &specs, Path::new("/tmp"), &[]).unwrap_err();
        assert!(err.contains("must use {tool:<name>}"));
    }

    #[test]
    fn builds_isolated_bwrap_command_without_network_or_home() {
        let extra = vec![PathBuf::from("/usr")];
        let b_args = build_bwrap_args(
            Path::new("/opt/godot/godot"),
            &["--headless".into()],
            Path::new("/tmp/sbx"),
            &extra,
        );
        assert!(b_args.contains(&"--unshare-net".to_string()));
        assert!(b_args.contains(&"--die-with-parent".to_string()));
        assert!(b_args.contains(&"/opt/godot".to_string()));
        assert!(b_args.contains(&"/tmp/sbx".to_string()));
        assert_eq!(b_args.last().map(String::as_str), Some("--headless"));
    }

    #[test]
    fn extracts_configured_error_markers() {
        let sample = "Engine 4.7\nSCRIPT ERROR: Parse Error: bad type\nERROR: failed\n";
        let errs = extract_marked_errors(sample, &["SCRIPT ERROR:".into(), "ERROR:".into()]);
        assert_eq!(errs.len(), 2);
    }
}
