//! User configuration, read once at startup from `~/.config/nibrift/config.toml`.
//! Every field has a sensible default, so the file is optional.

use serde::Deserialize;
use std::path::PathBuf;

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
    /// GGUF model file. Relative paths resolve against the data dir.
    pub model: String,
    /// Installed file chosen in Settings, independent of the download target.
    pub local_model: Option<PathBuf>,
    /// Where `nibrift download-model` fetches the default model from.
    pub model_url: String,
    /// Unload the model from RAM after this many idle seconds (0 = never).
    pub unload_after_secs: u64,
    /// CPU threads for inference (0 = auto: about one per physical core, 2 to 4).
    pub threads: i32,
    /// How many different rewrites Writing Tools offers per tone (1 or 2).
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
            ignore_apps: ["org.keepassxc.KeePassXC", "1Password", "Bitwarden", "nibrift"]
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

    pub fn model_path(&self) -> PathBuf {
        self.local_model.clone().unwrap_or_else(|| self.download_path())
    }

    pub fn download_path(&self) -> PathBuf {
        let p = PathBuf::from(shellexpand(&self.model));
        if p.is_absolute() { p } else { data_dir().join(p) }
    }

    pub fn n_threads(&self) -> i32 {
        if self.threads > 0 {
            return self.threads;
        }
        // Hyper-threads add nothing for inference, so use about one per physical
        // core: measured just as fast as 4 threads on a 2-core/4-thread CPU, at half the load.
        std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(2, 4) as i32)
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

/// Remembers the popup on/off switch, keeping any other settings in the file.
pub fn save_trigger(auto: bool) {
    if let Err(e) = save("trigger", toml::Value::String(if auto { "auto" } else { "hotkey" }.into())) {
        eprintln!("nibrift: could not save trigger: {e}");
    }
}

/// Remembers how many rewrites to offer.
pub fn save_options(n: usize) {
    if let Err(e) = save("options", toml::Value::Integer(n as i64)) {
        eprintln!("nibrift: could not save options: {e}");
    }
}

pub fn save_model(path: &std::path::Path) -> Result<(), String> {
    let path = path.to_str().ok_or("The model path must be UTF-8.")?;
    save("local_model", toml::Value::String(path.into()))
}

fn save(key: &str, value: toml::Value) -> Result<(), String> {
    let dir = config_dir();
    let path = dir.join("config.toml");
    let mut table: toml::Table = match std::fs::read_to_string(&path) {
        Ok(s) => toml::from_str(&s).map_err(|e| format!("Invalid config: {e}"))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => toml::Table::new(),
        Err(e) => return Err(e.to_string()),
    };
    table.insert(key.into(), value);
    let data = toml::to_string(&table).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    gtk::glib::file_set_contents(&path, data.as_bytes()).map_err(|e| e.to_string())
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
