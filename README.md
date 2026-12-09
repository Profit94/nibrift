<p align="center">
  <img src="dist/icons/256.png" width="88" alt="">
</p>

<h1 align="center">Nibrift</h1>

<p align="center">
  Private, on-device writing tools for Linux desktops running Wayland.<br>
  Highlight text to fix spelling and grammar or rewrite it without switching apps.
</p>

<p align="center">
  <a href="#how-it-works">How it works</a> · <a href="#install">Install</a> · <a href="#desktop-support">Desktop support</a>
</p>

<p align="center">
  <img src="docs/demo.gif" width="562" alt="Writing Tools generates two rewrites: ‘Thanks for helping!’ and ‘Thank you for helping!’">
  <br>
  <sub>Local rewrite in Writing Tools · <a href="docs/screenshots/rewrite.png">View the still screenshot</a></sub>
</p>

## How it works

### 1. Select text

On a [supported Wayland desktop](#desktop-support), highlighting text brings up a compact popup. **Copy** copies the original text. If you'd rather open it on demand, turn off the selection popup in Settings and bind `nibrift trigger` to a shortcut.

<img src="docs/screenshots/popup.png" width="249" alt="Selection popup with Copy, Fix 2, and the Nibrift icon">

### 2. Fix spelling and grammar

**Fix** appears when [Harper](https://github.com/Automattic/harper) finds an issue. Click it to apply all fixes, or hover to review them and click just the one you want. Spelling and grammar checks don't need an AI model.

<img src="docs/screenshots/fixes.png" width="460" alt="Fix list showing ‘Ths’ → ‘This’ and ‘tset’ → ‘test’, with a Fix all 2 button">

### 3. Rewrite with a local model

Click the Nibrift icon to open Writing Tools and start a **Rewrite**. You can also choose **Rephrase**, **Casual**, or **Professional**. Short selections can get up to two alternatives; selections over 25 words or with multiple separate text blocks get one. Review the result, then **Copy** it or use **Replace** to put it back into the original app where supported.

## Privacy and models

Selected text is processed on your device: Harper checks spelling and grammar, and an embedded llama.cpp engine runs rewrites. There's no account or telemetry. Network access is only needed if you choose to download the default model, **Qwen3-0.6B Q4_K_M** (about 400 MB). You can also select a compatible local GGUF chat model. Nibrift can read installed Ollama models directly from disk; it doesn't need an Ollama server.

By default, inference runs on the CPU with 2–4 automatically chosen threads. The model loads on the first rewrite and unloads after two minutes without work (`unload_after_secs = 0` keeps it loaded). RAM use depends on the model and input size. The optional `vulkan` build feature enables GPU support and requires Vulkan headers and shaderc.

## Install

Nibrift is not tied to Arch or Omarchy. You can build it from source on Linux distributions that provide the dependencies below. The desktop integration requires a **Wayland session** (not X11), and [feature support](#desktop-support) varies by compositor.

### 1. Install dependencies

You'll need Git, **Rust 1.92+**, a C/C++ toolchain, CMake, clang (for bindgen), `pkg-config`, and the development packages for GTK **4.12+**, Pango **1.56+**, Fontconfig, and `gtk4-layer-shell`. On distributions with older Rust packages, use an up-to-date Rust toolchain; the system libraries still need to meet the minimum versions.

At runtime, install `wl-clipboard` for selection and clipboard access, `curl` for the optional model download, and `wtype` or `ydotool` for in-place replacement (see [desktop support](#desktop-support)).

For example, on Arch / Omarchy:

```sh
sudo pacman -S --needed git base-devel rust cmake clang gtk4 pango fontconfig gtk4-layer-shell wl-clipboard curl wtype
```

On other distributions, install the equivalent packages with your package manager, then follow the same build steps.

### 2. Clone, build, and install

```sh
git clone https://github.com/Profit94/nibrift.git
cd nibrift
cargo build --release --locked
install -Dm755 target/release/nibrift ~/.local/bin/nibrift
install -Dm644 dist/nibrift.desktop ~/.local/share/applications/nibrift.desktop
install -Dm644 dist/nibrift.svg ~/.local/share/icons/hicolor/scalable/apps/nibrift.svg
```

### 3. Launch Nibrift

Open **Nibrift** from your app launcher, or run `~/.local/bin/nibrift open`. Make sure `~/.local/bin` is on your `PATH` to use the `nibrift` command and the launcher entry.

Spelling and grammar work immediately. To enable rewrites, download the default model in Settings or run `nibrift download-model`. You can also select a compatible model you already have.

### Optional: start Nibrift at login

On desktops that use `graphical-session.target`, install the systemd user unit from the repository root:

```sh
install -Dm644 dist/nibrift.service ~/.config/systemd/user/nibrift.service
systemctl --user daemon-reload
systemctl --user enable --now nibrift.service
```

> **Older x86-64 CPUs:** The default llama.cpp build enables AVX2 and related CPU features. Don't assume it will run on CPUs without AVX2.

## Settings and shortcuts

Open **Nibrift** from your app launcher or run `nibrift open` to toggle automatic popups, set the number of rewrite options, or choose a local model. Use the **+** button to add a GGUF file.

<img src="docs/screenshots/settings.png" width="562" alt="Settings showing the selection popup toggle, one or two rewrite options, and the local model picker">

Hyprland shortcut example (`~/.config/hypr/bindings.conf`):

```ini
bindd = SUPER ALT, W, Writing Tools, exec, nibrift write
```

| Command | Action |
| --- | --- |
| `nibrift` | Start the background service. |
| `nibrift open` | Open Settings. |
| `nibrift trigger` | Show the popup for the current selection. |
| `nibrift write` | Open Writing Tools and start rewriting the current selection. |
| `nibrift fix` | Apply Harper fixes directly to the current selection where replacement is supported. |
| `nibrift check "Ths is a tset"` | Print spelling and grammar fixes without needing a model. |
| `nibrift ai rewrite "some text"` | Run a local rewrite in the terminal. Other actions: `rephrase`, `casual`, `professional`, or `proofread` (Harper, no model). |
| `nibrift download-model` | Download the default GGUF model. |
| `nibrift quit` | Stop the running app. |

Both `check` and `ai ACTION` read from stdin if you omit the text argument. For advanced settings such as spelling dialect, custom dictionary words, and popup timing, see [`dist/config.example.toml`](dist/config.example.toml). The user config lives at `~/.config/nibrift/config.toml` by default.

## Desktop support

Nibrift works with the Wayland **primary selection** (highlighted text). Features depend on which protocols your compositor exposes and whether the source app provides a primary selection.

| Feature | Requirement |
| --- | --- |
| Automatic selection popup | Data-control support usable by `wl-paste --watch`. If unavailable, try a shortcut with `nibrift trigger` or `nibrift write`. |
| Popup placement | Near the pointer on Hyprland / Omarchy. Other compositors get a top-centre popup with layer-shell, or a normal GTK window without it. |
| In-place replacement | `wtype` on compositors that support the virtual-keyboard protocol, or `ydotool` with `ydotoold` running. If paste can't be sent, Nibrift leaves the result on the clipboard. |

On **Hyprland**, Nibrift uses window information to skip configured apps for automatic popups and return focus to the source window before replacement. For ordinary text fields, it restores the previous **text** clipboard after sending a paste when one was available. On **GNOME**, try shortcut mode instead of automatic popups; your desktop and app still need to expose the current selection to Nibrift.

> **Terminal caution:** On Hyprland, detected terminals use End, Backspace, and typing rather than normal paste. Use Replace only on text at the end of the current editable prompt. If you select scrollback or output, Replace can erase text from your current prompt. Use Copy if you're unsure.

## Architecture

Nibrift is written in Rust with GTK 4. `wl-paste --watch` feeds selection changes to the UI. A worker thread runs Harper checks and streams rewrites from llama.cpp. Hyprland IPC provides pointer placement and source-window focus; `wl-copy` and `wtype` or `ydotool` handle replacement.
