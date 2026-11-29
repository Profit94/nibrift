mod config;
mod desktop;
mod download;
mod engine;
mod grammar;
mod llm;
mod models;
mod selection;
mod ui;

use config::Config;
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::rc::Rc;

const APP_ID: &str = "io.github.nibrift.Nibrift";

const USAGE: &str = "\
Nibrift: private, on-device writing tools for the Linux desktop

USAGE:
    nibrift                     Run the background service (select text to use it)
    nibrift trigger             Show the popup for the current selection (bind to a key)
    nibrift write               Open Writing Tools for the current selection (bind to a key)
    nibrift fix                 Fix spelling/grammar of the current selection in place
    nibrift quit                Stop the running service
    nibrift download-model      Fetch the default on-device model (~400 MB, once)
    nibrift check [TEXT]        Fix spelling/grammar instantly (reads stdin if no TEXT)
    nibrift ai ACTION [TEXT]    Run an AI action: proofread, rewrite, casual, professional

Config: ~/.config/nibrift/config.toml    Model: ~/.local/share/nibrift/
";

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("-h" | "--help" | "help") => {
            print!("{USAGE}");
            return glib::ExitCode::SUCCESS;
        }
        Some("download-model") => return cli_download(),
        Some("check") => return cli_check(&args[1..]),
        Some("ai") => return cli_ai(&args[1..]),
        Some("trigger" | "write" | "fix" | "open" | "quit") | None => {}
        Some(other) => {
            eprintln!("nibrift: unknown command '{other}'\n\n{USAGE}");
            return glib::ExitCode::FAILURE;
        }
    }
    run_service()
}

thread_local! {
    static UI: RefCell<Option<Rc<ui::Ui>>> = const { RefCell::new(None) };
}

fn run_service() -> glib::ExitCode {
    // The popup is tiny; the cairo renderer skips GPU context setup, which
    // saves tens of MB of RAM and avoids waking the GPU. Override with GSK_RENDERER.
    if std::env::var_os("GSK_RENDERER").is_none() {
        unsafe { std::env::set_var("GSK_RENDERER", "cairo") };
    }

    let app = gtk::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();

    // startup only runs in the primary instance.
    app.connect_startup(|app| {
        let cfg = Config::load();
        let ui = ui::Ui::new(app, cfg);
        let (tx, rx) = async_channel::unbounded::<String>();
        selection::watch(tx);
        let w = Rc::downgrade(&ui);
        glib::spawn_future_local(async move {
            while let Ok(text) = rx.recv().await {
                if let Some(ui) = w.upgrade() {
                    ui.on_selection(text);
                }
            }
        });
        UI.with(|u| *u.borrow_mut() = Some(ui));
        // Keep running with no windows open.
        std::mem::forget(app.hold());
    });

    // Runs in the primary for its own args and for args forwarded by later invocations.
    app.connect_command_line(|app, cmd| {
        let args: Vec<String> =
            cmd.arguments().iter().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
        match args.first().map(String::as_str) {
            Some(cmd @ ("trigger" | "write" | "fix")) => UI.with(|u| {
                if let Some(ui) = u.borrow().as_ref() {
                    ui.trigger(cmd);
                }
            }),
            Some("open") => UI.with(|u| {
                if let Some(ui) = u.borrow().as_ref() {
                    ui.open_home();
                }
            }),
            Some("quit") => app.quit(),
            _ => {}
        }
        glib::ExitCode::SUCCESS
    });

    app.run()
}

fn input_text(args: &[String]) -> String {
    if args.is_empty() {
        let mut s = String::new();
        let _ = std::io::stdin().read_to_string(&mut s);
        s
    } else {
        args.join(" ")
    }
}

fn cli_check(args: &[String]) -> glib::ExitCode {
    let cfg = Config::load();
    let text = input_text(args);
    let r = grammar::Grammar::new(&cfg).check(&text);
    print!("{}", r.fixed);
    if !r.fixed.ends_with('\n') {
        println!();
    }
    eprintln!("({} fix{})", r.issues, if r.issues == 1 { "" } else { "es" });
    glib::ExitCode::SUCCESS
}

fn cli_ai(args: &[String]) -> glib::ExitCode {
    use engine::{Action, Event, Job};
    let Some(name) = args.first() else {
        eprintln!("usage: nibrift ai ACTION [TEXT]");
        return glib::ExitCode::FAILURE;
    };
    let Some(action) = Action::ALL.into_iter().find(|a| a.label().eq_ignore_ascii_case(name))
    else {
        eprintln!("nibrift: unknown action '{name}'");
        return glib::ExitCode::FAILURE;
    };
    let cfg = Config::load();
    let text = input_text(&args[1..]);
    let (tx, rx) = async_channel::unbounded();
    let engine = engine::Engine::spawn(&cfg, tx);
    // NIBRIFT_OPTIONS=2 prints numbered rewrites instead of streaming one.
    let options = std::env::var("NIBRIFT_OPTIONS").ok().and_then(|v| v.parse().ok())
        .unwrap_or(1usize).clamp(1, config::MAX_OPTIONS);
    let id = engine.next_id();
    let started = std::time::Instant::now();
    engine.submit(Job::Ai { id, action, text, options });
    let mut shown = 0;
    while let Ok(ev) = rx.recv_blocking() {
        match ev {
            Event::Partial { text, .. } if options == 1 => {
                // Stream the new suffix as it arrives.
                if text.len() > shown && text.is_char_boundary(shown) {
                    print!("{}", &text[shown..]);
                    let _ = std::io::stdout().flush();
                    shown = text.len();
                }
            }
            Event::Ready { text, .. } if options == 1 => {
                if text.len() > shown && text.is_char_boundary(shown) {
                    print!("{}", &text[shown..]);
                }
                println!();
            }
            Event::Ready { slot, text, .. } => {
                println!("{}. {text} ({:.1}s)", slot + 1, started.elapsed().as_secs_f64());
            }
            Event::Done { .. } => {
                eprintln!("({:.1}s)", started.elapsed().as_secs_f64());
                return glib::ExitCode::SUCCESS;
            }
            Event::ModelMissing { .. } => {
                eprintln!("nibrift: {} is missing. Choose an installed model in Settings.", cfg.model_path().display());
                return glib::ExitCode::FAILURE;
            }
            Event::Error { msg, .. } => {
                eprintln!("nibrift: {msg}");
                return glib::ExitCode::FAILURE;
            }
            Event::Checked { .. } | Event::Partial { .. } | Event::Dropped { .. } => {}
        }
    }
    glib::ExitCode::FAILURE
}

fn cli_download() -> glib::ExitCode {
    let cfg = Config::load();
    let path = cfg.download_path();
    if path.is_file() {
        println!("Model already installed: {}", path.display());
        return glib::ExitCode::SUCCESS;
    }
    println!("Downloading {}\n  -> {}", cfg.model_url, path.display());
    match download::fetch(&cfg.model_url, &path, true) {
        Ok(()) => {
            println!("Done.");
            glib::ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("nibrift: download failed: {e}");
            glib::ExitCode::FAILURE
        }
    }
}
