//! Discovers local GGUF models from Nibrift's data directory, local Ollama
//! stores (reading manifests and blobs directly), and user-added paths.

use crate::config::{self, Config};
use crate::llm::is_gguf;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalModel {
    pub name: String,
    pub path: PathBuf,
    pub source: &'static str,
    pub bytes: u64,
}

/// Lists all valid local GGUF models currently available on disk, deduplicated
/// by canonical path.
pub fn discover(cfg: &Config, extra: &[PathBuf]) -> Vec<LocalModel> {
    let mut out = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    if let Ok(entries) = fs::read_dir(config::data_dir()) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gguf")) {
                let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                push_if_valid(&mut out, &mut seen, name, path, "Local");
            }
        }
    }

    let ollama_stores = [
        std::env::var_os("OLLAMA_MODELS").map(PathBuf::from),
        dirs::home_dir().map(|h| h.join(".ollama/models")),
        Some(PathBuf::from("/var/lib/ollama")),
        Some(PathBuf::from("/usr/share/ollama/.ollama/models")),
    ];
    for store in ollama_stores.into_iter().flatten() {
        let manifests = store.join("manifests");
        collect_ollama(&store, &manifests, &manifests, 0, &mut out, &mut seen);
    }

    let extras = [cfg.download_path(), cfg.model_path()]
        .into_iter()
        .chain(cfg.local_models.iter().map(|s| config::resolve_model_path(s)))
        .chain(extra.iter().cloned());
    for path in extras {
        let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        if !name.is_empty() {
            push_if_valid(&mut out, &mut seen, name, path, "Local");
        }
    }

    out.sort_by(|a, b| {
        (a.source != "Local")
            .cmp(&(b.source != "Local"))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.path.cmp(&b.path))
    });
    out
}

pub fn format_size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1_000_000_000.0)
    } else {
        format!("{} MB", (bytes + 500_000) / 1_000_000)
    }
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn push_if_valid(
    out: &mut Vec<LocalModel>,
    seen: &mut HashSet<PathBuf>,
    name: String,
    path: PathBuf,
    source: &'static str,
) {
    if !is_gguf(&path) {
        return;
    }
    let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    if !seen.insert(key) {
        return;
    }
    let bytes = fs::metadata(&path).map_or(0, |m| m.len());
    out.push(LocalModel { name, path, source, bytes });
}

fn collect_ollama(
    store: &Path,
    root: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<LocalModel>,
    seen: &mut HashSet<PathBuf>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() && depth < 4 {
            collect_ollama(store, root, &path, depth + 1, out, seen);
            continue;
        }
        if !kind.is_file() || depth < 3 {
            continue;
        }
        let Some(blob) = ollama_blob(store, &path) else {
            continue;
        };
        let Ok(rel) = dir.strip_prefix(root) else {
            continue;
        };
        let model = rel
            .strip_prefix("registry.ollama.ai/library")
            .or_else(|_| rel.strip_prefix("registry.ollama.ai"))
            .unwrap_or(rel);
        let tag = entry.file_name();
        let name = format!("{}:{}", model.display(), tag.to_string_lossy());
        push_if_valid(out, seen, name, blob, "Ollama");
    }
}

fn ollama_blob(store: &Path, manifest: &Path) -> Option<PathBuf> {
    let data: serde_json::Value = serde_json::from_slice(&fs::read(manifest).ok()?).ok()?;
    let layer = data["layers"]
        .as_array()?
        .iter()
        .find(|l| l["mediaType"] == "application/vnd.ollama.image.model")?;
    let hash = layer["digest"].as_str()?.strip_prefix("sha256:")?;
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let blob = store.join("blobs").join(format!("sha256-{hash}"));
    is_gguf(&blob).then_some(blob)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_local_ollama_gguf_blobs_only() {
        let root = std::env::temp_dir().join(format!("nibrift-models-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let manifests = root.join("manifests");
        let tags = manifests.join("registry.ollama.ai/library/qwen3");
        fs::create_dir_all(&tags).unwrap();
        fs::create_dir(root.join("blobs")).unwrap();

        let hash = "a".repeat(64);
        let blob = root.join("blobs").join(format!("sha256-{hash}"));
        fs::write(&blob, b"GGUF\x03\x00\x00\x00").unwrap();

        let manifest = serde_json::json!({
            "layers": [{
                "mediaType": "application/vnd.ollama.image.model",
                "digest": format!("sha256:{hash}")
            }]
        });
        fs::write(tags.join("0.6b"), manifest.to_string()).unwrap();
        fs::write(tags.join("cloud"), r#"{"layers":[]}"#).unwrap();
        fs::write(tags.join("corrupt"), b"{").unwrap();

        let mut out = Vec::new();
        let mut seen = HashSet::new();
        collect_ollama(&root, &manifests, &manifests, 0, &mut out, &mut seen);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name, "qwen3:0.6b");
        assert_eq!(out[0].source, "Ollama");
        assert_eq!(out[0].path, blob);
        assert_eq!(out[0].bytes, 8);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn formats_model_sizes() {
        assert_eq!(format_size(397_000_000), "397 MB");
        assert_eq!(format_size(1_250_000_000), "1.2 GB");
    }
}
