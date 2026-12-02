//! User configuration, read once at startup from `~/.config/nibrift/config.toml`.
//! Every field has a sensible default, so the file is optional.

use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const MAX_OPTIONS: usize = 2;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    /// "auto": show the popup whenever text is selected.
    /// "hotkey": only show it when `nibrift trigger` is run (bind it to a key).
    pub trigger: String,
    /// Ignore selections shorter than this many characters.
    pub min_chars: usize,
    /// Ignore selections longer than this (the model's context is small).
    pub max_chars: usize,
    /// Milliseconds the selection must stay stable before the popup appears.
    pub debounce_ms: u64,
    /// Milliseconds the compact popup stays up if the pointer never enters it.
    pub hide_after_ms: u64,
    /// Default GGUF model file. Relative paths resolve against the data dir.
    pub model: String,
    /// Active local model selected in Settings; overrides `model` without changing download target.
    pub local_model: Option<String>,
    /// Extra local GGUF model paths added in Settings so they stay in the list.
    pub local_models: Vec<String>,
    /// Where `nibrift download-model` fetches the default model from.
    pub model_url: String,
    /// Unload the model from RAM after this many idle seconds (0 = never).
    pub unload_after_secs: u64,
    /// CPU threads for inference (0 = auto: about one per physical core, 2 to 4).
    pub threads: i32,
    /// How many different rewrites Writing Tools offers per tone (1 to 2).
    pub options: usize,
    /// Spelling dialect for Harper: american, british, canadian, australian, indian.
    pub dialect: String,
    /// Extra words the spell checker must never change (names, jargon).
    pub words: Vec<String>,
    /// Window classes that are terminals (paste with Ctrl+Shift+V).
    pub terminals: Vec<String>,
    /// Window classes where the popup never appears (password managers, etc.).
    pub ignore_apps: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            trigger: "auto".into(),
            min_chars: 3,
            max_chars: 4000,
            debounce_ms: 200,
            hide_after_ms: 4000,
            model: "Qwen3-0.6B-Q4_K_M.gguf".into(),
            local_model: None,
            local_models: Vec::new(),
            model_url:
                "https://huggingface.co/unsloth/Qwen3-0.6B-GGUF/resolve/main/Qwen3-0.6B-Q4_K_M.gguf"
                    .into(),
            unload_after_secs: 120,
            threads: 0,
            options: MAX_OPTIONS,
            dialect: "american".into(),
            words: Vec::new(),
            terminals: [
                "Alacritty", "kitty", "foot", "footclient", "com.mitchellh.ghostty", "herdr-app",
                "org.wezfurlong.wezterm", "org.gnome.Ptyxis", "org.gnome.Console",
                "org.kde.konsole", "xterm", "st", "Warp", "dev.warp.Warp",
            ]
            .map(String::from)
            .to_vec(),
            ignore_apps: ["org.keepassxc.KeePassXC", "1Password", "Bitwarden", "nibrift", "io.github.nibrift.Nibrift"]
                .map(String::from)
                .to_vec(),
        }
    }
}

impl Config {
    pub fn load() -> Self {
        let path = config_dir().join("config.toml");
        match std::fs::read_to_string(&path) {
            Ok(s) => toml::from_str(&s).unwrap_or_else(|e| {
                eprintln!("nibrift: ignoring invalid {}: {e}", path.display());
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn download_path(&self) -> PathBuf {
        resolve_model_path(&self.model)
    }

    pub fn model_path(&self) -> PathBuf {
        match self.local_model.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(s) => resolve_model_path(s),
            None => self.download_path(),
        }
    }

    pub fn n_threads(&self) -> i32 {
        if self.threads > 0 {
            return self.threads;
        }
        // Leave one thread free on 4-thread (2-core/4-thread) CPUs so the desktop stays
        // smooth while reaching higher throughput; cap larger CPUs at 4 physical cores.
        std::thread::available_parallelism().map_or(2, |n| match n.get() {
            0..=2 => 2,
            3..=4 => 3,
            total => (total / 2).clamp(3, 4) as i32,
        })
    }

    pub fn n_options(&self) -> usize {
        self.options.clamp(1, MAX_OPTIONS)
    }

    pub fn is_terminal(&self, class: &str) -> bool {
        self.terminals.iter().any(|t| t.eq_ignore_ascii_case(class))
    }

    pub fn is_ignored(&self, class: &str) -> bool {
        self.ignore_apps.iter().any(|t| t.eq_ignore_ascii_case(class))
    }
}

pub fn resolve_model_path(raw: &str) -> PathBuf {
    let p = PathBuf::from(shellexpand(raw));
    if p.is_absolute() { p } else { data_dir().join(p) }
}

/// Remembers the popup on/off switch, keeping any other settings in the file.
pub fn save_trigger(auto: bool) {
    save("trigger", toml::Value::String(if auto { "auto" } else { "hotkey" }.into()));
}

/// Remembers how many rewrites to offer.
pub fn save_options(n: usize) {
    save("options", toml::Value::Integer(n as i64));
}

/// Remembers the active local AI model selected in Settings.
pub fn save_local_model(path: &Path) {
    save("local_model", toml::Value::String(path.to_string_lossy().into_owned()));
}

/// Remembers a custom local GGUF file in `local_models` and activates it.
pub fn add_local_model(path: &Path) {
    let s = path.to_string_lossy().into_owned();
    update_table(|table| {
        table.insert("local_model".into(), toml::Value::String(s.clone()));
        let mut list = match table.get("local_models").and_then(|v| v.as_array()) {
            Some(arr) => arr
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect::<Vec<_>>(),
            None => Vec::new(),
        };
        if !list.iter().any(|existing| existing == &s) {
            list.push(s);
        }
        table.insert(
            "local_models".into(),
            toml::Value::Array(list.into_iter().map(toml::Value::String).collect()),
        );
    });
}

fn save(key: &str, value: toml::Value) {
    update_table(|table| {
        table.insert(key.into(), value);
    });
}

fn update_table(edit: impl FnOnce(&mut toml::Table)) {
    let dir = config_dir();
    let path = dir.join("config.toml");
    let mut table: toml::Table = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or_default();
    edit(&mut table);
    let saved = std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(&path, table.to_string()));
    if let Err(e) = saved {
        eprintln!("nibrift: could not save {}: {e}", path.display());
    }
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("nibrift")
}

pub fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("nibrift")
}

fn shellexpand(s: &str) -> String {
    match (s.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest).to_string_lossy().into_owned(),
        _ => s.to_string(),
    }
}
