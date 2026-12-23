use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use crate::abi::CoreResult;

pub fn detect_root(explicit: Option<&Path>) -> CoreResult<PathBuf> {
    if let Some(p) = explicit {
        return Ok(p.to_path_buf());
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            if let Some(found) = find_root_upwards(parent) {
                return Ok(found);
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(found) = find_root_upwards(&cwd) {
            return Ok(found);
        }
    }
    Err("project root not found (missing config.conf); pass --root <path>".into())
}

fn find_root_upwards(start: &Path) -> Option<PathBuf> {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        if dir.join("config.conf").is_file() || (dir.join("plugins").is_dir() && dir.join("weights").is_dir()) {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

#[derive(Debug, Clone)]
pub enum LocalEndpoint {
    #[cfg(unix)]
    Unix(PathBuf),
    Tcp { host: String, port: u16 },
}

impl LocalEndpoint {
    pub fn resolve(root: &Path, raw: &str) -> CoreResult<Self> {
        let trimmed = raw.trim();
        if let Some(rest) = trimmed.strip_prefix("tcp://") {
            let (host, port_str) = rest
                .rsplit_once(':')
                .ok_or_else(|| format!("invalid tcp endpoint '{trimmed}'"))?;
            let port: u16 = port_str
                .parse()
                .map_err(|_| format!("invalid port in endpoint '{trimmed}'"))?;
            let resolved_port = if port == 0 {
                reserve_loopback_port(host)?
            } else {
                port
            };
            return Ok(Self::Tcp {
                host: host.to_string(),
                port: resolved_port,
            });
        }

        let path_part = trimmed.strip_prefix("unix://").unwrap_or(trimmed);
        #[cfg(unix)]
        {
            let p = Path::new(path_part);
            let full = if p.is_absolute() {
                p.to_path_buf()
            } else {
                root.join(p)
            };
            Ok(Self::Unix(full))
        }
        #[cfg(not(unix))]
        {
            let _ = (root, path_part);
            Ok(Self::Tcp {
                host: "127.0.0.1".to_string(),
                port: 18472,
            })
        }
    }

    pub fn display_label(&self) -> String {
        match self {
            #[cfg(unix)]
            Self::Unix(p) => p.display().to_string(),
            Self::Tcp { host, port } => format!("tcp://{host}:{port}"),
        }
    }

    pub fn host_header(&self) -> String {
        match self {
            #[cfg(unix)]
            Self::Unix(_) => "localhost".to_string(),
            Self::Tcp { host, port } => format!("{host}:{port}"),
        }
    }

    pub fn server_args(&self) -> Vec<String> {
        match self {
            #[cfg(unix)]
            Self::Unix(p) => vec!["--host".into(), p.display().to_string()],
            Self::Tcp { host, port } => vec![
                "--host".into(),
                host.clone(),
                "--port".into(),
                port.to_string(),
            ],
        }
    }

    pub fn prepare_parent(&self) {
        #[cfg(unix)]
        if let Self::Unix(p) = self {
            if let Some(parent) = p.parent() {
                let _ = fs::create_dir_all(parent);
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
        #[cfg(not(unix))]
        let _ = self;
    }
}

fn reserve_loopback_port(host: &str) -> CoreResult<u16> {
    let listener = TcpListener::bind((host, 0))
        .map_err(|e| format!("failed to bind ephemeral loopback port on {host}: {e}"))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("failed to inspect local port: {e}"))?;
    Ok(addr.port())
}

pub enum LocalStream {
    #[cfg(unix)]
    Unix(std::os::unix::net::UnixStream),
    Tcp(TcpStream),
}

impl Read for LocalStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            #[cfg(unix)]
            Self::Unix(s) => s.read(buf),
            Self::Tcp(s) => s.read(buf),
        }
    }
}

impl Write for LocalStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            #[cfg(unix)]
            Self::Unix(s) => s.write(buf),
            Self::Tcp(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            #[cfg(unix)]
            Self::Unix(s) => s.flush(),
            Self::Tcp(s) => s.flush(),
        }
    }
}

pub fn connect_local(endpoint: &LocalEndpoint, read_timeout_ms: u64) -> CoreResult<LocalStream> {
    let timeout = Some(Duration::from_millis(read_timeout_ms));
    let write_timeout = Some(Duration::from_secs(10));
    match endpoint {
        #[cfg(unix)]
        LocalEndpoint::Unix(p) => {
            let s = std::os::unix::net::UnixStream::connect(p)
                .map_err(|e| format!("socket connect error {}: {e}", p.display()))?;
            let _ = s.set_read_timeout(timeout);
            let _ = s.set_write_timeout(write_timeout);
            Ok(LocalStream::Unix(s))
        }
        LocalEndpoint::Tcp { host, port } => {
            use std::net::ToSocketAddrs;
            let addr = (host.as_str(), *port)
                .to_socket_addrs()
                .map_err(|e| format!("failed to resolve {host}:{port}: {e}"))?
                .next()
                .ok_or_else(|| format!("no address resolved for {host}:{port}"))?;
            let s = TcpStream::connect_timeout(&addr, Duration::from_millis(1500))
                .map_err(|e| format!("tcp connect error {host}:{port}: {e}"))?;
            let _ = s.set_read_timeout(timeout);
            let _ = s.set_write_timeout(write_timeout);
            Ok(LocalStream::Tcp(s))
        }
    }
}

pub fn remove_stale_endpoint(endpoint: &LocalEndpoint) {
    #[cfg(unix)]
    if let LocalEndpoint::Unix(p) = endpoint {
        if p.exists() && std::os::unix::net::UnixStream::connect(p).is_err() {
            let _ = fs::remove_file(p);
        }
    }
    #[cfg(not(unix))]
    let _ = endpoint;
}

pub struct WorkerGuard {
    child: Option<Child>,
    #[cfg_attr(not(unix), allow(dead_code))]
    endpoint: Option<LocalEndpoint>,
}

impl WorkerGuard {
    pub fn spawn(
        bin: &Path,
        args: &[String],
        log_path: &Path,
        endpoint: LocalEndpoint,
    ) -> CoreResult<Self> {
        if let Some(parent) = log_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        endpoint.prepare_parent();

        let log_out = File::create(log_path)
            .map_err(|e| format!("failed to create worker log {}: {e}", log_path.display()))?;
        let log_err = log_out
            .try_clone()
            .map_err(|e| format!("failed to clone log handle: {e}"))?;

        let child = Command::new(bin)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_out))
            .stderr(Stdio::from(log_err))
            .spawn()
            .map_err(|e| format!("failed to spawn {}: {e}", bin.display()))?;

        Ok(Self {
            child: Some(child),
            endpoint: Some(endpoint),
        })
    }

    pub fn try_exited(&mut self) -> Option<i32> {
        if let Some(child) = self.child.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                return Some(status.code().unwrap_or(-1));
            }
        }
        None
    }
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        #[cfg(unix)]
        if let Some(LocalEndpoint::Unix(p)) = self.endpoint.take() {
            let _ = fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_tcp_ephemeral_endpoint() {
        let ep = LocalEndpoint::resolve(Path::new("/tmp"), "tcp://127.0.0.1:0").unwrap();
        match ep {
            LocalEndpoint::Tcp { host, port } => {
                assert_eq!(host, "127.0.0.1");
                assert!(port > 0);
            }
            #[cfg(unix)]
            LocalEndpoint::Unix(_) => panic!("expected tcp endpoint"),
        }
    }
}
