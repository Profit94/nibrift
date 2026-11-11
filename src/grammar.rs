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
    /// Each change on its own, so the UI can list them and apply only some.
    pub fixes: Vec<Fix>,
}

/// One change to the original text: characters `start..end` become `new`.
#[derive(Clone, Debug, PartialEq)]
pub struct Fix {
    pub start: usize,
    pub end: usize,
    pub old: String,
    pub new: String,
    pub kind: &'static str,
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
        let (first, spelling) = self.pass(text);
        if first.issues == 0 {
            return first;
        }
        let (second, _) = self.pass(&first.fixed);
        let fixes = diff(text, &second.fixed, &spelling);
        Checked { fixed: second.fixed, issues: fixes.len(), fixes }
    }

    /// Applies the top suggestion of every lint that is safe to apply unattended.
    /// Also returns the spans of the spelling fixes, in `text`'s characters.
    fn pass(&mut self, text: &str) -> (Checked, Vec<(usize, usize)>) {
        let doc = Document::new_plain_english_curated(text);
        let mut chars: Vec<char> = text.chars().collect();
        let mut lints: Vec<Lint> = self.linter.lint(&doc);
        lints.retain(|l| self.safe_to_apply(l, &chars));

        // Apply right-to-left so earlier spans stay valid; skip overlaps.
        lints.sort_by_key(|l| std::cmp::Reverse(l.span.start));
        let mut boundary = usize::MAX;
        let mut issues = 0;
        let mut spelling = Vec::new();
        for lint in &lints {
            if lint.span.end > boundary {
                continue;
            }
            lint.suggestions[0].apply(lint.span, &mut chars);
            boundary = lint.span.start;
            issues += 1;
            if lint.lint_kind == LintKind::Spelling {
                spelling.push((lint.span.start, lint.span.end));
            }
        }
        (Checked { fixed: chars.into_iter().collect(), issues, fixes: Vec::new() }, spelling)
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

/// Rebuilds `text` with only the fixes whose `keep` flag is set.
pub fn apply(text: &str, fixes: &[Fix], keep: &[bool]) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 16);
    let mut at = 0;
    for (i, f) in fixes.iter().enumerate() {
        if !keep.get(i).copied().unwrap_or(true) || f.start < at || f.end > chars.len() {
            continue;
        }
        out.extend(&chars[at..f.start]);
        out.push_str(&f.new);
        at = f.end;
    }
    out.extend(&chars[at..]);
    out
}

/// Words (letters, digits, apostrophes) are one token; every other character is its own.
fn tokens(chars: &[char]) -> Vec<(usize, usize)> {
    let word = |c: char| c.is_alphanumeric() || c == '\'' || c == '’';
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let start = i;
        i += 1;
        if word(chars[start]) {
            while i < chars.len() && word(chars[i]) {
                i += 1;
            }
        }
        out.push((start, i));
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Same,
    Del,
    Ins,
}

/// The word-level differences between `old` and `new`, as fixes to `old`.
/// A change with no letters on one side (an added comma, a removed space)
/// takes in the word before it, so every fix reads as "this -> that".
fn diff(old: &str, new: &str, spelling: &[(usize, usize)]) -> Vec<Fix> {
    let (a, b): (Vec<char>, Vec<char>) = (old.chars().collect(), new.chars().collect());
    let (ta, tb) = (tokens(&a), tokens(&b));
    let same = |i: usize, j: usize| a[ta[i].0..ta[i].1] == b[tb[j].0..tb[j].1];

    // Most of the text is untouched: trim what matches at both ends first.
    let mut head = 0;
    while head < ta.len() && head < tb.len() && same(head, head) {
        head += 1;
    }
    let mut tail = 0;
    while tail < ta.len() - head && tail < tb.len() - head && same(ta.len() - 1 - tail, tb.len() - 1 - tail) {
        tail += 1;
    }
    let (n, m) = (ta.len() - head - tail, tb.len() - head - tail);

    // Longest common subsequence of the middle.
    let mut lcs = vec![0u32; (n + 1) * (m + 1)];
    let at = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[at(i, j)] = if same(head + i, head + j) {
                lcs[at(i + 1, j + 1)] + 1
            } else {
                lcs[at(i + 1, j)].max(lcs[at(i, j + 1)])
            };
        }
    }
    let mut ops = vec![Op::Same; head];
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && same(head + i, head + j) {
            ops.push(Op::Same);
            i += 1;
            j += 1;
        } else if j < m && (i == n || lcs[at(i, j + 1)] >= lcs[at(i + 1, j)]) {
            ops.push(Op::Ins);
            j += 1;
        } else {
            ops.push(Op::Del);
            i += 1;
        }
    }
    ops.extend(std::iter::repeat_n(Op::Same, tail));

    // Token index in each text before every op.
    let mut pos = Vec::with_capacity(ops.len() + 1);
    let (mut i, mut j) = (0, 0);
    for op in &ops {
        pos.push((i, j));
        if *op != Op::Ins {
            i += 1;
        }
        if *op != Op::Del {
            j += 1;
        }
    }
    pos.push((i, j));

    let is_word = |k: usize| a[ta[pos[k].0].0].is_alphanumeric();
    let has_letters = |s: &str| s.chars().any(char::is_alphanumeric);
    let text_of = |from: usize, to: usize| -> (usize, usize, String, String) {
        let (a0, b0) = pos[from];
        let (a1, b1) = pos[to];
        let start = if a0 < ta.len() { ta[a0].0 } else { a.len() };
        let end = if a1 > a0 { ta[a1 - 1].1 } else { start };
        let new_start = if b0 < tb.len() { tb[b0].0 } else { b.len() };
        let new_end = if b1 > b0 { tb[b1 - 1].1 } else { new_start };
        (start, end, a[start..end].iter().collect(), b[new_start..new_end].iter().collect())
    };

    let mut fixes: Vec<Fix> = Vec::new();
    let mut floor = 0; // ops before this belong to an earlier fix
    let mut k = 0;
    while k < ops.len() {
        if ops[k] == Op::Same {
            k += 1;
            continue;
        }
        let mut from = k;
        let mut to = k;
        while to < ops.len() && ops[to] != Op::Same {
            to += 1;
        }
        let (_, _, o, w) = text_of(from, to);
        if !has_letters(&o) || !has_letters(&w) {
            // Reach back to the previous word, or forward to the next one.
            let mut back = from;
            while back > floor && !is_word(back - 1) {
                back -= 1;
            }
            if back > floor {
                from = back - 1;
            } else {
                let mut fwd = to;
                while fwd < ops.len() && ops[fwd] == Op::Same && !is_word(fwd) {
                    fwd += 1;
                }
                if fwd < ops.len() && ops[fwd] == Op::Same {
                    to = fwd + 1;
                }
            }
        }
        let (start, end, old, new) = text_of(from, to);
        let kind = if spelling.iter().any(|&(s, e)| s < end && e > start) { "Spelling" } else { "Grammar" };
        fixes.push(Fix { start, end, old, new, kind });
        floor = to;
        k = to;
    }
    fixes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixes(old: &str, new: &str) -> Vec<(String, String)> {
        diff(old, new, &[]).into_iter().map(|f| (f.old, f.new)).collect()
    }

    #[test]
    fn lists_each_changed_word() {
        let got = fixes("I should of shiped it, but their was a bug.", "I should have shipped it, but there was a bug.");
        let want = [("of", "have"), ("shiped", "shipped"), ("their", "there")];
        assert_eq!(got, want.map(|(a, b)| (a.to_string(), b.to_string())));
    }

    #[test]
    fn punctuation_takes_the_word_before_it() {
        assert_eq!(fixes("Well I agree", "Well, I agree"), [("Well".to_string(), "Well,".to_string())]);
    }

    #[test]
    fn applies_only_the_kept_fixes() {
        let old = "I should of shiped it.";
        let all = diff(old, "I should have shipped it.", &[]);
        assert_eq!(apply(old, &all, &[true, true]), "I should have shipped it.");
        assert_eq!(apply(old, &all, &[false, true]), "I should of shipped it.");
        assert_eq!(apply(old, &all, &[false, false]), old);
    }
}
