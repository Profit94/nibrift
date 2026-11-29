//! Watches the Wayland primary selection (the "highlighted text" buffer) using
//! the data-control protocol via wl-paste. Supported by Hyprland, Sway, river,
//! niri, KDE Plasma 6, and other wlroots-style compositors.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

/// Streams every primary-selection change. An empty string means the
/// selection was cleared. Runs until the channel is closed.
pub fn watch(tx: async_channel::Sender<String>) {
    std::thread::Builder::new()
        .name("nibrift-selection".into())
        .spawn(move || {
            let mut initial = crate::desktop::read_primary_text();
            let child = Command::new("wl-paste")
                .args(["--primary", "--no-newline", "--type", "text", "--watch", "sh", "-c", "cat; printf '\\0'"])
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn();
            let mut child = match child {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("nibrift: cannot run wl-paste ({e}); install wl-clipboard");
                    return;
                }
            };
            let mut reader = BufReader::new(child.stdout.take().unwrap());
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(0, &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if buf.last() == Some(&0) {
                    buf.pop();
                }
                let text = String::from_utf8_lossy(&buf).into_owned();
                // With no primary owner, the first offer can be a real drag.
                if initial.take().as_ref() == Some(&text) {
                    continue;
                }
                if tx.send_blocking(text).is_err() {
                    break;
                }
            }
            let _ = child.kill();
            eprintln!(
                "nibrift: selection watcher stopped. Your compositor may lack the \
                 data-control protocol; use `nibrift trigger` on a hotkey instead."
            );
        })
        .expect("spawn selection thread");
}
