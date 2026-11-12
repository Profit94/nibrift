//! Compositor and clipboard glue. Wayland deliberately hides global pointer
//! position and focus from clients, so these use compositor IPC where it exists
//! (Hyprland today) and degrade gracefully everywhere else.

use serde::Deserialize;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Duration;

fn hypr_request(cmd: &str) -> Option<String> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let rt = std::env::var("XDG_RUNTIME_DIR").ok()?;
    let mut s = UnixStream::connect(format!("{rt}/hypr/{sig}/.socket.sock")).ok()?;
    s.set_read_timeout(Some(Duration::from_millis(300))).ok()?;
    s.write_all(cmd.as_bytes()).ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    Some(out)
}

#[derive(Deserialize)]
struct Pos {
    x: f64,
    y: f64,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Monitor {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub scale: f64,
    #[serde(default)]
    pub transform: i32,
}

impl Monitor {
    /// Size in logical (layout) pixels, which is what layer-shell margins use.
    pub fn logical_size(&self) -> (i32, i32) {
        let (w, h) = if self.transform % 2 == 1 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        };
        ((w as f64 / self.scale).round() as i32, (h as f64 / self.scale).round() as i32)
    }
}

/// Where to put the popup: the monitor under the pointer and the pointer
/// position relative to that monitor, in logical pixels.
pub struct Anchor {
    pub monitor: Option<Monitor>,
    pub x: i32,
    pub y: i32,
}

/// Where the pointer is in the compositor's global layout, if it will say.
pub fn pointer_pos() -> Option<(i32, i32)> {
    let pos: Pos = serde_json::from_str(&hypr_request("j/cursorpos")?).ok()?;
    Some((pos.x.round() as i32, pos.y.round() as i32))
}

pub fn pointer_anchor() -> Option<Anchor> {
    let pos: Pos = serde_json::from_str(&hypr_request("j/cursorpos")?).ok()?;
    let mons: Vec<Monitor> = serde_json::from_str(&hypr_request("j/monitors")?).ok()?;
    let (px, py) = (pos.x.round() as i32, pos.y.round() as i32);
    let mon = mons.into_iter().find(|m| {
        let (w, h) = m.logical_size();
        px >= m.x && px < m.x + w && py >= m.y && py < m.y + h
    })?;
    Some(Anchor { x: px - mon.x, y: py - mon.y, monitor: Some(mon) })
}

#[derive(Deserialize)]
pub struct ActiveWindow {
    #[serde(default)]
    pub class: String,
    #[serde(default)]
    pub address: String,
}

pub fn active_window() -> Option<ActiveWindow> {
    serde_json::from_str(&hypr_request("j/activewindow")?).ok()
}

fn focus_window(address: &str) {
    let lua = format!("dispatch hl.dsp.focus({{ window = \"address:{address}\" }})");
    if hypr_request(&lua).is_some_and(|reply| reply.trim() == "ok") {
        return;
    }
    // Hyprland versions before the Lua config.
    hypr_request(&format!("dispatch focuswindow address:{address}"));
}

/// Gives keyboard focus back to `address` and waits until it has held for two
/// checks in a row. Focus-follows-mouse can hand focus to whichever window the
/// pointer crossed, and unmapping the popup can move it again a moment later.
/// Returns false if the window can't be focused, e.g. it was closed.
pub fn ensure_focus(address: &str) -> bool {
    let mut held = 0;
    for _ in 0..15 {
        if active_window().is_some_and(|w| w.address == address) {
            held += 1;
            if held == 2 {
                return true;
            }
        } else {
            held = 0;
            focus_window(address);
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    false
}

// ---------------------------------------------------------------- clipboard

pub fn read_clipboard_text() -> Option<String> {
    let types = Command::new("wl-paste").arg("--list-types").output().ok()?;
    let types = String::from_utf8_lossy(&types.stdout);
    if !types.lines().any(|t| t.starts_with("text/plain") || t == "UTF8_STRING") {
        return None; // images and files are left alone
    }
    let out = Command::new("wl-paste").args(["--no-newline", "--type", "text/plain"]).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn read_primary_text() -> Option<String> {
    let out = Command::new("wl-paste")
        .args(["--primary", "--no-newline", "--type", "text/plain"])
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn write_clipboard(text: &str) -> bool {
    let child = Command::new("wl-copy")
        .args(["--type", "text/plain;charset=utf-8"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return false };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    // wl-copy forks a server and its foreground process exits right away.
    child.wait().map(|s| s.success()).unwrap_or(false)
}

// ------------------------------------------------------------------ typing

/// Sends Ctrl+V to the focused window. Returns false when no input-injection
/// tool is available, in which case the text is only copied.
pub fn send_paste() -> bool {
    if run_ok("wtype", &["-M", "ctrl", "-k", "v", "-m", "ctrl"]) {
        return true;
    }
    // ydotool works on compositors without the virtual-keyboard protocol
    // (GNOME, KDE) but needs ydotoold running. Keycodes: 29 ctrl, 47 v.
    run_ok("ydotool", &["key", "29:1", "47:1", "47:0", "29:0"])
}

/// Removes the last `chars` characters of a terminal's input line. A terminal
/// can't overwrite highlighted text, so go to the end of the line and backspace.
pub fn erase_at_end_of_line(chars: usize) -> bool {
    let mut wtype = vec!["-k", "End"];
    let mut ydo = vec!["key", "107:1", "107:0"]; // 107 End, 14 BackSpace
    for _ in 0..chars {
        wtype.extend(["-k", "BackSpace"]);
        ydo.extend(["14:1", "14:0"]);
    }
    run_ok("wtype", &wtype) || run_ok("ydotool", &ydo)
}

/// Types `text` into the focused window, without using the clipboard.
pub fn type_text(text: &str) -> bool {
    run_ok("wtype", &["--", text]) || run_ok("ydotool", &["type", "--", text])
}

pub fn notify(body: &str) {
    let _ = Command::new("notify-send").args(["-a", "Nibrift", "-i", "nibrift", "Nibrift", body]).status();
}

fn run_ok(cmd: &str, args: &[&str]) -> bool {
    Command::new(cmd)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}
