//! One-time model download. Uses the system `curl` rather than bundling an
//! HTTP + TLS stack, which keeps the binary small.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn part_path(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(".part");
    PathBuf::from(p)
}

/// Downloads `url` to `path` atomically (via a `.part` file, resumable).
pub fn fetch(url: &str, path: &Path, show_progress: bool) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let part = part_path(path);
    let mut cmd = Command::new("curl");
    cmd.args(["--location", "--fail", "--continue-at", "-", "--output"])
        .arg(&part)
        .arg(url)
        .stdout(Stdio::null());
    if show_progress {
        cmd.arg("--progress-bar");
    } else {
        cmd.arg("--silent").arg("--show-error").stderr(Stdio::piped());
    }
    let out = cmd.output().map_err(|e| format!("cannot run curl: {e}"))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if msg.is_empty() { format!("curl exited with {}", out.status) } else { msg });
    }
    // Sanity check: GGUF files start with the magic "GGUF".
    let mut magic = [0u8; 4];
    use std::io::Read;
    std::fs::File::open(&part)
        .and_then(|mut f| f.read_exact(&mut magic))
        .map_err(|e| e.to_string())?;
    if &magic != b"GGUF" {
        let _ = std::fs::remove_file(&part);
        return Err("downloaded file is not a GGUF model".into());
    }
    std::fs::rename(&part, path).map_err(|e| e.to_string())
}
