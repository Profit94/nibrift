//! Instant, model-free spelling and grammar fixes via Harper (pure Rust).

use crate::config::Config;
use harper_core::linting::{Lint, LintGroup, LintKind, Linter, Suggestion};
use harper_core::spell::FstDictionary;
use harper_core::{Dialect, Document};
use std::collections::HashSet;

/// Common Linux words Harper's dictionary doesn't know. Users add their own with
/// `words = [...]` in the config.
const KNOWN_WORDS: &[&str] = &[
    "omarchy", "hyprland", "hyprctl", "hyprlock", "hypridle", "hyprpaper", "wayland", "wlroots",
    "waybar", "quickshell", "ghostty", "alacritty", "kitty", "neovim", "nvim", "tmux", "zsh",
    "pacman", "paru", "systemd", "systemctl", "flatpak", "nixos", "github", "gitlab", "nibrift",
];

pub struct Grammar {
    linter: LintGroup,
    known: HashSet<String>,
}

pub struct Checked {
    pub fixed: String,
    pub issues: usize,
}

impl Grammar {
    pub fn new(cfg: &Config) -> Self {
        let dialect = match cfg.dialect.to_ascii_lowercase().as_str() {
            "british" | "uk" => Dialect::British,
            "canadian" => Dialect::Canadian,
            "australian" => Dialect::Australian,
            "indian" => Dialect::Indian,
            _ => Dialect::American,
        };
        let known = KNOWN_WORDS
            .iter()
            .map(|w| w.to_string())
            .chain(cfg.words.iter().map(|w| w.to_lowercase()))
            .collect();
        Self { linter: LintGroup::new_curated(FstDictionary::curated(), dialect), known }
    }

    /// Fixes `text`. Two passes, because overlapping fixes (spelling and
    /// capitalization of a sentence-initial "teh") can only apply one at a time.
    pub fn check(&mut self, text: &str) -> Checked {
        let first = self.pass(text);
        if first.issues == 0 {
            return first;
        }
        let second = self.pass(&first.fixed);
        Checked { fixed: second.fixed, issues: first.issues + second.issues }
    }

    /// Applies the top suggestion of every lint that is safe to apply unattended.
    fn pass(&mut self, text: &str) -> Checked {
        let doc = Document::new_plain_english_curated(text);
        let mut chars: Vec<char> = text.chars().collect();
        let mut lints: Vec<Lint> = self.linter.lint(&doc);
        lints.retain(|l| self.safe_to_apply(l, &chars));

        // Apply right-to-left so earlier spans stay valid; skip overlaps.
        lints.sort_by_key(|l| std::cmp::Reverse(l.span.start));
        let mut boundary = usize::MAX;
        let mut issues = 0;
        for lint in &lints {
            if lint.span.end > boundary {
                continue;
            }
            lint.suggestions[0].apply(lint.span, &mut chars);
            boundary = lint.span.start;
            issues += 1;
        }
        Checked { fixed: chars.into_iter().collect(), issues }
    }

    /// An unknown word is often a name, not a typo ("omarchy" must not become
    /// "anarchy"), so spelling fixes need a suggestion one edit away.
    fn safe_to_apply(&self, lint: &Lint, chars: &[char]) -> bool {
        let Some(first) = lint.suggestions.first() else { return false };
        let word: String = chars[lint.span.start..lint.span.end].iter().collect();
        let word = word.to_lowercase();
        if self.known.contains(&word) {
            return false;
        }
        if lint.lint_kind != LintKind::Spelling {
            return true;
        }
        match first {
            Suggestion::ReplaceWith(r) => {
                let r: String = r.iter().collect();
                edit_distance(&word, &r.to_lowercase()) <= 1
            }
            _ => false,
        }
    }
}

/// Damerau-Levenshtein distance (a swapped pair of letters counts as one edit).
fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut d = vec![vec![0; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=b.len() {
        d[0][j] = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}
