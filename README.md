<p align="center">
  <img src="dist/icons/128.png" width="112" alt="Nibrift icon: a white pen nib on a rose gradient">
</p>

<h1 align="center">Nibrift</h1>

<p align="center">
  Private, on-device writing tools for the Linux desktop.<br>
  Select text in any app, then fix it or rewrite it without leaving the window.
</p>

<p align="center">
  Rust · GTK 4 · Wayland · Harper for grammar · llama.cpp for rewrites · no cloud, no account
</p>

<p align="center">
  <img src="docs/demo.gif" width="100%" alt="Demo: a paragraph is selected, Writing Tools opens from the popup, Rewrite produces a new version and Replace puts it in the document">
</p>

## What it does

Select text in any app and a small popup appears next to the pointer.

<table>
  <tr><td><b>Copy</b></td><td>Copies the selection.</td></tr>
  <tr><td><b>Fix <em>n</em></b></td><td>Shown only when there are problems. Applies spelling and grammar fixes instantly with <a href="https://github.com/Automattic/harper">Harper</a> (pure Rust, no model). Point at it to see each fix ("shiped → shipped") and click one to apply only that.</td></tr>
  <tr><td><b>The&nbsp;nib</b></td><td>Opens Writing Tools, with four actions: Proofread, Rewrite, Casual and Professional.</td></tr>
  <tr><td><b>Replace</b></td><td>Pastes the result over your selection, then restores your clipboard.</td></tr>
</table>

Inside Writing Tools:

- **Proofread** is instant (Harper) and lists every change with a tick, so you can keep your own
  wording for any of them.
- **Rewrite**, **Casual** and **Professional** run on a local LLM (llama.cpp, embedded). A short
   sentence gets up to two different options to pick from. A paragraph, or anything over 25 words,
  gets one rewrite, so it arrives quickly.
- A paragraph that was wrapped over several lines is put back together before it is rewritten.
  List items and short lines stay on their own lines.
- A rewrite that drops a name or a number, or that answers your text instead of rewriting it, is
  thrown away and tried again.

## Privacy

Nothing leaves your machine. There is no telemetry, no account, and no network access except the
one-time model download.

## Screenshots

<table>
  <tr><th>Popup</th><th>Proofread</th></tr>
  <tr><td align="center"><img src="docs/screenshots/popup.png" alt="Nibrift popup: a pill-shaped bar with Copy, Fix with a count of 3, and the nib button"></td><td align="center"><img src="docs/screenshots/writing-tools.png" alt="Writing Tools panel with Proofread, Rewrite, Casual and Professional tabs"></td></tr>
  <tr><th>Rewrite</th><th>Settings</th></tr>
  <tr><td align="center"><img src="docs/screenshots/rewrite.png" alt="Writing Tools on the Rewrite tab with three numbered rewrite options and the first one selected"></td><td align="center"><img src="docs/screenshots/settings.png" alt="Nibrift settings window with the popup switch, options per rewrite and the AI model"></td></tr>
</table>

## Footprint

<table>
  <tr><td><b>Binary</b></td><td>one executable, llama.cpp statically linked</td></tr>
  <tr><td><b>Model</b></td><td>Qwen3-0.6B Q4_K_M, 397 MB by default; select another compatible local GGUF chat model in Settings.</td></tr>
  <tr><td><b>Idle</b></td><td>no polling: blocks on the compositor's selection events; about 210 MB RAM with Harper loaded</td></tr>
  <tr><td><b>RAM</b></td><td>model (about 450 MB more) loads when Writing Tools opens and <b>unloads after 2 idle minutes</b></td></tr>
  <tr><td><b>CPU</b></td><td>inference uses about one thread per physical core (2 to 4), no OpenMP spin-waiting</td></tr>
</table>

## Install

Build dependencies: Rust ≥ 1.85, a C/C++ toolchain, CMake, clang (for bindgen), GTK 4 and
gtk4-layer-shell development files.
Runtime: GTK 4, gtk4-layer-shell, `wl-clipboard`, `wtype` (or `ydotool`), `curl`.

```sh
# Arch / Omarchy
sudo pacman -S --needed rust cmake clang gtk4 gtk4-layer-shell wl-clipboard wtype
# Fedora
sudo dnf install rust cargo cmake clang gtk4-devel gtk4-layer-shell-devel wl-clipboard wtype
# Ubuntu 24.04+ / Debian 13+
sudo apt install cargo cmake clang libgtk-4-dev libgtk4-layer-shell-dev wl-clipboard wtype

cargo build --release
install -Dm755 target/release/nibrift ~/.local/bin/nibrift
nibrift download-model
install -Dm644 dist/nibrift.service ~/.config/systemd/user/nibrift.service
install -Dm644 dist/nibrift.desktop ~/.local/share/applications/nibrift.desktop
install -Dm644 dist/nibrift.svg ~/.local/share/icons/hicolor/scalable/apps/nibrift.svg
for s in 16 24 32 48 64 128 256 512 1024; do install -Dm644 dist/icons/$s.png ~/.local/share/icons/hicolor/${s}x${s}/apps/nibrift.png; done
systemctl --user enable --now nibrift
```

## Usage

```
nibrift                     background service
nibrift trigger             show the popup for the current selection (bind to a key)
nibrift write               open Writing Tools for the current selection (bind to a key)
nibrift quit
nibrift check "Ths is a tset"          instant Harper fix, prints the result
nibrift ai rewrite "some text"         run an AI action from the terminal
nibrift download-model
```

Hyprland hotkey example (`~/.config/hypr/bindings.conf`):

```
bindd = SUPER ALT, W, Writing tools, exec, nibrift write
```

Configuration: see `dist/config.example.toml` and copy it to `~/.config/nibrift/config.toml`.
In **Settings → Writing → AI model**, select a GGUF chat model from Nibrift's data directory or
a detected local Ollama model store, or choose **Browse for GGUF…** for a file elsewhere. Nibrift
reads the weights directly with llama.cpp; a supported architecture and chat template are required.
Cloud-only tags aren't listed. The choice takes effect on the next rewrite and survives restart.
`options` (1 or 2, also in the app window) sets how many rewrites a short sentence gets; fewer is faster.
Set `trigger = "hotkey"` if you'd rather the popup never appear on its own.

## Desktop support

Wayland intentionally keeps clients from watching selections and from typing into other windows.
Nibrift uses the standard protocols that grant those powers where compositors offer them:

| Compositor | Selection popup | Positioned at pointer | Replace |
|---|---|---|---|
| Hyprland / Omarchy | ✅ | ✅ | ✅ (`wtype`) |
| Sway, river, niri, Wayfire | ✅ | top-centre | ✅ (`wtype`) |
| KDE Plasma 6 | ✅ | top-centre | ✅ with `ydotool` |
| GNOME | hotkey only* | normal window | ✅ with `ydotool` |

\* GNOME doesn't implement the layer-shell or data-control protocols.

**Two windows side by side:** with focus-follows-mouse, reaching for the popup can move focus to the
other window. On Hyprland, Replace first returns focus to the window holding the selection, and only
pastes once it has focus.

**Terminals:** automatic popups need the app to publish highlighted text to the Wayland primary
selection. In a terminal app that captures the mouse (for example, a full-screen editor), try
Shift-drag to use the terminal's own selection. Just copying to the regular clipboard doesn't trigger a popup.
A terminal can't overwrite highlighted text, so Replace presses End, backspaces over
the selected characters and types the new text. This assumes the selection is the end of the line you're typing.
If you highlight scrollback output instead, it will erase that many characters from whatever is on
your prompt. Multi-line selections are copied, not replaced.

**Names:** a misspelling is only auto-fixed when the suggestion is one edit away, and common Linux
names are protected. Add your own with `words = [...]` in the config.

## Architecture

```
wl-paste --watch ──► selection.rs ──debounce──► ui.rs (GTK 4 layer-shell, no focus)
                                                 │  Job::Check / Job::Ai      ▲ Event::Partial/Done
                                                 ▼                            │
                                    engine.rs worker thread ── grammar.rs (Harper)
                                                            └─ llm.rs (llama.cpp, lazy load / idle unload)
desktop.rs: Hyprland IPC (pointer, monitor, focused app) · wl-copy · wtype/ydotool
```

## Performance note

llama.cpp's CPU flags follow Rust's `target-cpu`. A plain `cargo build` targets baseline x86-64
(SSE2 only), which is portable but slow at inference. For your own machine:

```sh
RUSTFLAGS="-C target-cpu=native" cargo build --release
```

For distro packages, `-C target-cpu=x86-64-v3` (AVX2/FMA, most CPUs since ~2015) is a good balance.
