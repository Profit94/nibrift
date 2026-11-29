//! Discover local weights without starting Ollama or contacting a registry.
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub fn is_gguf(path: &Path) -> bool {
    let mut magic = [0; 4];
    path.is_file()
        && fs::File::open(path)
            .and_then(|mut f| f.read_exact(&mut magic))
            .is_ok()
        && &magic == b"GGUF"
}

pub fn installed(extra: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut models = Vec::new();
    if let Ok(entries) = fs::read_dir(crate::config::data_dir()) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
                && is_gguf(&path)
            {
                models.push((
                    path.file_stem().unwrap().to_string_lossy().into_owned(),
                    path,
                ));
            }
        }
    }
    let stores = [
        std::env::var_os("OLLAMA_MODELS").map(PathBuf::from),
        dirs::home_dir().map(|p| p.join(".ollama/models")),
        Some("/var/lib/ollama".into()),
        Some("/usr/share/ollama/.ollama/models".into()),
    ];
    for store in stores.iter().flatten() {
        let root = store.join("manifests");
        collect_tags(store, &root, &root, 0, &mut models);
    }
    for path in extra {
        if !models.iter().any(|(_, p)| p == path) && is_gguf(path) {
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            models.push((name.into_owned(), path.clone()));
        }
    }
    models.sort();
    models.dedup();
    models
}

fn collect_tags(
    store: &Path,
    root: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<(String, PathBuf)>,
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
            collect_tags(store, root, &path, depth + 1, out);
            continue;
        }
        if !kind.is_file() || depth < 3 {
            continue;
        }
        let Some(blob) = model_blob(store, &path) else {
            continue;
        };
        let relative = dir.strip_prefix(root).unwrap();
        let name = relative
            .strip_prefix("registry.ollama.ai/library")
            .or_else(|_| relative.strip_prefix("registry.ollama.ai"))
            .unwrap_or(relative);
        out.push((
            format!("{}:{}", name.display(), entry.file_name().to_string_lossy()),
            blob,
        ));
    }
}

fn model_blob(store: &Path, manifest: &Path) -> Option<PathBuf> {
    let data: serde_json::Value = serde_json::from_slice(&fs::read(manifest).ok()?).ok()?;
    let layer = data["layers"]
        .as_array()?
        .iter()
        .find(|l| l["mediaType"] == "application/vnd.ollama.image.model")?;
    let hash = layer["digest"].as_str()?.strip_prefix("sha256:")?;
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let path = store.join("blobs").join(format!("sha256-{hash}"));
    is_gguf(&path).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_local_weight_layers_only() {
        let store = gtk::glib::mkdtemp(std::env::temp_dir().join("nibrift-models-XXXXXX")).unwrap();
        let manifests = store.join("manifests");
        let tags = manifests.join("registry.ollama.ai/library/test");
        fs::create_dir_all(&tags).unwrap();
        fs::create_dir(store.join("blobs")).unwrap();
        let hash = "a".repeat(64);
        let blob = store.join("blobs").join(format!("sha256-{hash}"));
        fs::write(&blob, b"GGUF").unwrap();
        let manifest = serde_json::json!({"layers":[{
            "mediaType":"application/vnd.ollama.image.model", "digest":format!("sha256:{hash}")
        }]});
        fs::write(tags.join("local"), manifest.to_string()).unwrap();
        fs::write(tags.join("cloud"), r#"{"layers":[]}"#).unwrap();
        fs::write(tags.join("broken"), b"{").unwrap();
        let mut models = Vec::new();
        collect_tags(&store, &manifests, &manifests, 0, &mut models);
        assert_eq!(models, vec![("test:local".to_string(), blob)]);
        fs::remove_dir_all(store).unwrap();
    }
}
