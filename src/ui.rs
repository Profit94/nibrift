//! The floating popup: a compact pill (Copy · Fix · AI) that expands into a
//! Writing Tools panel. It is a layer-shell overlay that never takes keyboard
//! focus, so the app holding the selection stays focused and can be pasted into.

use crate::config::{self, Config, MAX_OPTIONS};
use crate::desktop;
use crate::download;
use crate::engine::{Action, Engine, Event, Job};
use crate::grammar::{self, Fix};
use gtk::prelude::*;
use gtk::{gdk, glib};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Largest popup size, used to keep it on screen.
const PANEL_W: i32 = 372;
const PANEL_H: i32 = 460;
/// Gap between the pointer and the popup, so it never appears under the pointer.
const GAP: i32 = 14;
/// Width of the list of fixes under the compact bar.
const FIX_LIST_W: i32 = 330;

#[derive(Default)]
struct State {
    text: String,
    /// The compact bar's Fix button: the fully fixed text and each fix in it.
    fixed: Option<String>,
    bar_fixes: Vec<Fix>,
    /// Proofread: every fix found, and whether it is still ticked.
    fixes: Vec<Fix>,
    keep: Vec<bool>,
    /// Rewrites: the finished options by slot, and the one picked.
    options: Vec<Option<String>>,
    selected: usize,
    action: Option<Action>,
    ai_req: u64,
    check_req: u64,
    busy: bool,
    hovered: bool,
    terminal: bool,
    /// Hyprland address of the window the selection belongs to.
    target: Option<String>,
    downloading: bool,
    /// `nibrift fix`: apply Harper's fixes in place as soon as the check returns.
    fix_in_place: bool,
    suppress_until: Option<Instant>,
    hide_timer: Option<glib::SourceId>,
    debounce: Option<glib::SourceId>,
}

/// One rewrite in the list of options.
struct OptRow {
    btn: gtk::Button,
    text: gtk::Label,
}

pub struct Ui {
    cfg: Config,
    model_path: RefCell<std::path::PathBuf>,
    /// Live value of `trigger = "auto"`; the app window can change it.
    trigger_auto: Cell<bool>,
    /// Live value of `options`; the app window can change it.
    n_options: Cell<usize>,
    home: RefCell<Option<gtk::ApplicationWindow>>,
    engine: Engine,
    win: gtk::ApplicationWindow,
    viewport: gtk::ScrolledWindow,
    layer: bool,
    stack: gtk::Stack,
    copy_label: gtk::Label,
    bar_mark: NibMark,
    fix_btn: gtk::Button,
    fix_count: Badge,
    fix_card: gtk::Box,
    fix_rows: gtk::Box,
    fix_all: gtk::Button,
    chips: Vec<(Action, gtk::Button)>,
    result: gtk::Label,
    result_box: gtk::Box,
    proof_rows: gtk::Box,
    opt_box: gtk::Box,
    opts: Vec<OptRow>,
    status: gtk::Label,
    replace_btn: gtk::Button,
    retry_btn: gtk::Button,
    copy2_btn: gtk::Button,
    download_btn: gtk::Button,
    st: RefCell<State>,
}

impl Ui {
    pub fn new(app: &gtk::Application, cfg: Config) -> Rc<Self> {
        load_css();
        let (ev_tx, ev_rx) = async_channel::unbounded::<Event>();
        let engine = Engine::spawn(&cfg, ev_tx);

        let win = gtk::ApplicationWindow::builder()
            .application(app)
            .title("Nibrift")
            .resizable(false)
            .decorated(false)
            .css_classes(["nibrift"])
            .build();
        let layer = gtk4_layer_shell::is_supported();
        if layer {
            win.init_layer_shell();
            win.set_namespace(Some("nibrift"));
            win.set_layer(Layer::Overlay);
            win.set_keyboard_mode(KeyboardMode::None);
            win.set_exclusive_zone(-1);
        }

        // ---------- compact bar
        let (copy_btn, copy_label) = button_with_icon(Glyph::Copy, "Copy");
        copy_btn.set_tooltip_text(Some("Copy selection"));
        let fix_count = Badge::new("", &["badge", "count"], gtk::Align::Center);
        let fix_inner = hbox(6);
        fix_inner.append(&gtk::Label::new(Some("Fix")));
        fix_inner.append(&fix_count.area);
        let fix_btn = gtk::Button::builder().child(&fix_inner).css_classes(["q", "fix"]).visible(false).build();
        let bar_mark = NibMark::new(16);
        let ai_btn = gtk::Button::builder().child(&bar_mark.area).css_classes(["q", "icon", "soft"]).build();
        ai_btn.set_tooltip_text(Some("Writing Tools"));
        let bar = hbox(2);
        bar.add_css_class("card");
        bar.add_css_class("bar");
        bar.append(&copy_btn);
        bar.append(&fix_btn);
        bar.append(&ai_btn);

        // ---------- the fixes, listed under the bar while the pointer is on Fix
        let fix_rows = rows_box();
        let fix_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(216)
            .child(&fix_rows)
            .build();
        let fix_hint = gtk::Label::builder()
            .label("Click one to fix only that")
            .css_classes(["status"])
            .hexpand(true)
            .xalign(0.0)
            .build();
        let fix_all = gtk::Button::builder().label("Fix all").css_classes(["q", "primary"]).build();
        let fix_foot = hbox(8);
        fix_foot.add_css_class("fix-foot");
        fix_foot.append(&fix_hint);
        fix_foot.append(&fix_all);
        let fix_card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .css_classes(["card", "fix-card"])
            .width_request(FIX_LIST_W)
            .halign(gtk::Align::Start)
            .visible(false)
            .build();
        fix_card.append(&fix_scroll);
        fix_card.append(&fix_foot);

        // ---------- expanded panel
        let title = gtk::Label::builder().label("Writing Tools").css_classes(["title"]).build();
        let close_btn = gtk::Button::builder()
            .child(&doodle(Glyph::Close))
            .css_classes(["q", "icon", "soft", "round"])
            .valign(gtk::Align::Center)
            .tooltip_text("Close")
            .build();
        let header = gtk::CenterBox::builder().css_classes(["head"]).build();
        header.set_start_widget(Some(&NibMark::new(16).area));
        header.set_center_widget(Some(&title));
        header.set_end_widget(Some(&close_btn));
        // The header's grab cursor is for dragging; the button is just clicked.
        close_btn.set_cursor_from_name(Some("default"));
        // Drag the header to move the panel.
        if layer {
            header.set_cursor_from_name(Some("grab"));
            let drag = gtk::GestureDrag::new();
            // Pointer position and panel margins (left, top or bottom) when the drag began.
            let origin: Rc<Cell<Option<((i32, i32), (i32, i32))>>> = Rc::new(Cell::new(None));
            let vertical = |win: &gtk::ApplicationWindow| {
                if win.is_anchor(Edge::Bottom) { Edge::Bottom } else { Edge::Top }
            };
            let (moved, from) = (win.clone(), origin.clone());
            drag.connect_drag_begin(move |_, _, _| {
                let at = (moved.margin(Edge::Left), moved.margin(vertical(&moved)));
                from.set(desktop::pointer_pos().map(|p| (p, at)));
            });
            let (moved, from) = (win.clone(), origin);
            drag.connect_drag_update(move |_, dx, dy| {
                let win = &moved;
                let edge = vertical(win);
                let down = if edge == Edge::Bottom { -1 } else { 1 };
                let (left, v) = match (from.get(), desktop::pointer_pos()) {
                    // The compositor reports where the pointer really is, so the
                    // panel is put exactly as far from its start as the pointer is.
                    (Some(((px, py), (left, v))), Some((x, y))) => (left + x - px, v + down * (y - py)),
                    // Otherwise only the offset inside the panel is known. The panel
                    // follows the pointer, so that offset is how far it still lags.
                    _ => {
                        let (dx, dy) = (dx.round() as i32, dy.round() as i32);
                        (win.margin(Edge::Left) + dx, win.margin(edge) + down * dy)
                    }
                };
                // Keep it on the screen it is on.
                let (mw, mh) = win
                    .surface()
                    .and_then(|s| Some(gdk::Display::default()?.monitor_at_surface(&s)?.geometry()))
                    .map_or((i32::MAX, i32::MAX), |g| (g.width(), g.height()));
                let left = left.clamp(0, (mw - win.width()).max(0));
                let v = v.clamp(0, (mh - win.height()).max(0));
                if left != win.margin(Edge::Left) {
                    win.set_margin(Edge::Left, left);
                }
                if v != win.margin(edge) {
                    win.set_margin(edge, v);
                }
            });
            header.add_controller(drag);
        }

        // Let longer tab names claim their share on narrow outputs.
        let chip_row = hbox(2);
        chip_row.add_css_class("seg");
        chip_row.set_hexpand(true);
        let chips: Vec<_> = Action::ALL
            .iter()
            .map(|&a| {
                let label = gtk::Label::builder().label(a.label())
                    .ellipsize(gtk::pango::EllipsizeMode::End).build();
                let b = gtk::Button::builder().child(&label).hexpand(true)
                    .tooltip_text(a.label()).css_classes(["chip"]).build();
                chip_row.append(&b);
                (a, b)
            })
            .collect();
        let tabs = gtk::Box::builder().css_classes(["tabs"]).build();
        tabs.append(&chip_row);

        // Messages and the proofread text.
        let result = gtk::Label::builder()
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .xalign(0.0)
            .yalign(0.0)
            .hexpand(true)
            .selectable(false) // a selectable label would hijack the primary selection
            .css_classes(["result"])
            .build();
        let result_box = gtk::Box::builder().css_classes(["result-box"]).build();
        result_box.append(&result);
        let proof_rows = rows_box();
        proof_rows.set_visible(false);

        // The rewrites, one row each.
        let opt_box = rows_box();
        opt_box.set_visible(false);
        let opts: Vec<OptRow> = (0..MAX_OPTIONS)
            .map(|i| {
                let badge = Badge::new(&(i + 1).to_string(), &["badge"], gtk::Align::Start);
                // Lines the number up with the first line of the text beside it.
                badge.area.set_margin_top(3);
                let text = gtk::Label::builder()
                    .wrap(true)
                    .wrap_mode(gtk::pango::WrapMode::WordChar)
                    .xalign(0.0)
                    .hexpand(true)
                    // Top-aligned like the number, so one line and several line up alike.
                    .valign(gtk::Align::Start)
                    .css_classes(["result"])
                    .build();
                let row = hbox(10);
                row.append(&badge.area);
                row.append(&text);
                let btn = gtk::Button::builder().child(&row).css_classes(["row", "opt"]).visible(false).build();
                if i > 0 {
                    btn.add_css_class("divided");
                }
                opt_box.append(&btn);
                OptRow { btn, text }
            })
            .collect();

        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .css_classes(["content"])
            .build();
        content.append(&result_box);
        content.append(&proof_rows);
        content.append(&opt_box);
        // The scroller also keeps long text from widening the panel.
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(300)
            .child(&content)
            .build();

        // Status sits at the left of the footer, next to the actions it describes.
        let status = gtk::Label::builder()
            .css_classes(["status"])
            .hexpand(true)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let download_btn = gtk::Button::builder()
            .label("Download model")
            .css_classes(["q", "primary"])
            .visible(false)
            .build();
        let retry_btn = gtk::Button::builder()
            .child(&doodle(Glyph::Retry))
            .css_classes(["q", "icon", "soft"])
            .tooltip_text("Write new options")
            .build();
        let copy2_btn = gtk::Button::builder().label("Copy").css_classes(["q", "soft"]).build();
        let replace_btn = gtk::Button::builder().label("Replace").css_classes(["q", "primary"]).build();
        let footer = hbox(6);
        footer.add_css_class("foot");
        footer.append(&download_btn);
        footer.append(&status);
        footer.append(&retry_btn);
        footer.append(&copy2_btn);
        footer.append(&replace_btn);

        let panel = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .css_classes(["card", "panel"])
            .width_request(PANEL_W)
            .build();
        panel.append(&header);
        panel.append(&tabs);
        panel.append(&scroller);
        panel.append(&footer);

        let stack = gtk::Stack::builder()
            .hhomogeneous(false)
            .vhomogeneous(false)
            .halign(gtk::Align::Start)
            .transition_type(gtk::StackTransitionType::None)
            .build();
        stack.add_named(&bar, Some("bar"));
        stack.add_named(&panel, Some("panel"));

        // The bar and its list of fixes are two cards, one under the other.
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.append(&stack);
        root.append(&fix_card);
        let viewport = gtk::ScrolledWindow::builder()
            .propagate_natural_width(true)
            .propagate_natural_height(true)
            .child(&root)
            .build();
        win.set_child(Some(&viewport));
        if desktop::pointer_pos().is_none() {
            let viewport = viewport.clone();
            let panel = panel.clone();
            let card = fix_card.clone();
            win.connect_realize(move |win| {
                let Some(surface) = win.surface() else { return };
                let (view, panel, card) = (viewport.clone(), panel.clone(), card.clone());
                let weak = win.downgrade();
                surface.connect_enter_monitor(move |_, monitor| {
                    let Some(win) = weak.upgrade() else { return };
                    let g = monitor.geometry();
                    let top = if layer { 48.min((g.height() - PANEL_H).max(0)) } else { 0 };
                    if layer { win.set_margin(Edge::Top, top); }
                    panel.set_width_request(PANEL_W.min(g.width()));
                    card.set_width_request(FIX_LIST_W.min(g.width()));
                    view.set_max_content_width(g.width());
                    view.set_max_content_height(g.height() - top);
                });
            });
        }

        let trigger_auto = Cell::new(cfg.trigger == "auto");
        let n_options = Cell::new(cfg.n_options());
        let ui = Rc::new(Self {
            trigger_auto,
            n_options,
            home: RefCell::new(None),
            model_path: RefCell::new(cfg.model_path()),
            cfg,
            engine,
            win,
            viewport,
            layer,
            stack,
            copy_label,
            bar_mark,
            fix_btn,
            fix_count,
            fix_card,
            fix_rows,
            fix_all,
            chips,
            result,
            result_box,
            proof_rows,
            opt_box,
            opts,
            status,
            replace_btn,
            retry_btn,
            copy2_btn,
            download_btn,
            st: RefCell::new(State::default()),
        });

        // ---------- signals
        let w = Rc::downgrade(&ui);
        let on = move |f: fn(&Rc<Ui>)| {
            let w = w.clone();
            move |_: &gtk::Button| {
                if let Some(ui) = w.upgrade() {
                    f(&ui)
                }
            }
        };
        copy_btn.connect_clicked(on(|ui| {
            let text = ui.st.borrow().text.clone();
            ui.copy_and_close(text);
        }));
        // Clone out first: a RefCell borrow in an `if let` scrutinee lives
        // through the block, and replace() needs to borrow mutably.
        let fix_everything = |ui: &Rc<Ui>| {
            let fixed = ui.st.borrow().fixed.clone();
            if let Some(f) = fixed {
                ui.replace(f);
            }
        };
        ui.fix_btn.connect_clicked(on(fix_everything));
        ui.fix_all.connect_clicked(on(fix_everything));
        ai_btn.connect_clicked(on(|ui| ui.open_panel()));
        close_btn.connect_clicked(on(|ui| ui.hide()));
        ui.retry_btn.connect_clicked(on(|ui| {
            let action = ui.st.borrow().action;
            if let Some(a) = action {
                glib::idle_add_local_once({
                    let ui = ui.clone();
                    move || ui.run(a)
                });
            }
        }));
        ui.copy2_btn.connect_clicked(on(|ui| {
            if let Some(r) = ui.current_result() {
                ui.copy_and_close(r);
            }
        }));
        ui.replace_btn.connect_clicked(on(|ui| {
            if let Some(r) = ui.current_result() {
                ui.replace(r);
            }
        }));
        ui.download_btn.connect_clicked(on(|ui| ui.start_download()));
        for (a, b) in &ui.chips {
            let a = *a;
            let w = Rc::downgrade(&ui);
            b.connect_clicked(move |_| {
                if let Some(ui) = w.upgrade() {
                    ui.run(a)
                }
            });
        }
        for (slot, o) in ui.opts.iter().enumerate() {
            let w = Rc::downgrade(&ui);
            o.btn.connect_clicked(move |_| {
                if let Some(ui) = w.upgrade() {
                    ui.select(slot)
                }
            });
        }

        // Pointing at Fix lists what it would change.
        let over_fix = gtk::EventControllerMotion::new();
        let w = Rc::downgrade(&ui);
        over_fix.connect_enter(move |_, _, _| {
            if let Some(ui) = w.upgrade() {
                let any = !ui.st.borrow().bar_fixes.is_empty();
                ui.fix_card.set_visible(any && !ui.on_panel());
            }
        });
        ui.fix_btn.add_controller(over_fix);

        let motion = gtk::EventControllerMotion::new();
        let w = Rc::downgrade(&ui);
        motion.connect_enter(move |_, _, _| {
            if let Some(ui) = w.upgrade() {
                ui.st.borrow_mut().hovered = true;
                ui.cancel_hide();
            }
        });
        let w = Rc::downgrade(&ui);
        motion.connect_leave(move |_| {
            if let Some(ui) = w.upgrade() {
                ui.st.borrow_mut().hovered = false;
                let ms = if ui.on_panel() { 8000 } else { 1500 };
                ui.arm_hide(ms);
            }
        });
        root.add_controller(motion);

        // Engine events → UI
        ui.engine.submit(Job::WarmGrammar); // so the first Fix / Proofread is instant
        let w = Rc::downgrade(&ui);
        glib::spawn_future_local(async move {
            while let Ok(ev) = ev_rx.recv().await {
                match w.upgrade() {
                    Some(ui) => ui.on_event(ev),
                    None => break,
                }
            }
        });

        ui
    }

    // ------------------------------------------------------------ entry points

    /// Called for every primary-selection change.
    pub fn on_selection(self: &Rc<Self>, text: String) {
        if !self.trigger_auto.get() {
            return;
        }
        {
            let mut st = self.st.borrow_mut();
            if st.suppress_until.is_some_and(|t| Instant::now() < t) {
                return;
            }
            if let Some(id) = st.debounce.take() {
                id.remove();
            }
        }
        let n = text.trim().chars().count();
        if n < self.cfg.min_chars || n > self.cfg.max_chars {
            if self.win.is_visible() && !self.on_panel() {
                self.hide();
            }
            return;
        }
        let w = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(self.cfg.debounce_ms), move || {
            if let Some(ui) = w.upgrade() {
                ui.st.borrow_mut().debounce = None;
                ui.present(text, false);
            }
        });
        self.st.borrow_mut().debounce = Some(id);
    }

    /// Hotkey entry points for whatever is selected right now:
    /// `trigger` shows the popup, `write` opens Writing Tools, `fix` silently
    /// applies spelling/grammar fixes in place.
    pub fn trigger(self: &Rc<Self>, cmd: &str) {
        let Some(text) = desktop::read_primary_text().filter(|t| !t.trim().is_empty()) else {
            return;
        };
        if cmd == "fix" {
            let id = self.engine.next_id();
            let window = desktop::active_window();
            {
                let mut st = self.st.borrow_mut();
                st.text = text.clone();
                st.check_req = id;
                st.fix_in_place = true;
                st.terminal = window.as_ref().is_some_and(|w| self.cfg.is_terminal(&w.class));
                st.target = window.map(|w| w.address).filter(|a| !a.is_empty());
            }
            self.engine.submit(Job::Check { id, text });
            return;
        }
        self.present(text, true);
        if cmd == "write" {
            self.open_panel();
        }
    }

    fn present(self: &Rc<Self>, text: String, forced: bool) {
        let window = desktop::active_window();
        if !forced && window.as_ref().is_some_and(|w| self.cfg.is_ignored(&w.class)) {
            return;
        }
        // A fresh request id abandons any generation still in flight.
        let id = self.engine.next_id();
        {
            let mut st = self.st.borrow_mut();
            st.text = text.clone();
            st.fixed = None;
            st.bar_fixes.clear();
            st.fixes.clear();
            st.keep.clear();
            st.options.clear();
            st.action = None;
            st.busy = false;
            st.hovered = false;
            st.check_req = id;
            st.fix_in_place = false;
            st.terminal = window.as_ref().is_some_and(|w| self.cfg.is_terminal(&w.class));
            st.target = window.map(|w| w.address).filter(|a| !a.is_empty());
        }
        self.fix_btn.set_visible(false);
        self.fix_card.set_visible(false);
        self.copy_label.set_text("Copy");
        self.bar_mark.reveal();
        self.stack.set_visible_child_name("bar");
        self.place();
        self.win.set_visible(true);
        self.engine.submit(Job::Check { id, text });
        self.arm_hide(self.cfg.hide_after_ms);
    }

    fn open_panel(self: &Rc<Self>) {
        self.fix_card.set_visible(false);
        self.stack.set_visible_child_name("panel");
        self.cancel_hide();
        self.run(Action::Proofread);
        // Proofread needs no model; get it ready for the rewrite chips.
        self.engine.submit(Job::Warm);
    }

    fn run(self: &Rc<Self>, action: Action) {
        let id = self.engine.next_id();
        let (n, text) = {
            let mut st = self.st.borrow_mut();
            // Proofread has no options; a long text gets one whatever the setting.
            let n = crate::engine::option_count(&st.text, self.n_options.get());
            st.action = Some(action);
            st.ai_req = id;
            st.fixes.clear();
            st.keep.clear();
            st.options = vec![None; n];
            st.selected = 0;
            st.busy = true;
            (n, st.text.clone())
        };
        for (a, b) in &self.chips {
            set_class(b, "active", *a == action);
        }
        self.download_btn.set_visible(false);
        self.set_actions_sensitive(false);
        for (slot, o) in self.opts.iter().enumerate() {
            o.btn.set_visible(false);
            o.btn.set_sensitive(true);
            set_class(&o.btn, "selected", slot == 0);
        }
        if action == Action::Proofread {
            // Spelling and grammar never need the model, so this is instant.
            self.show_message("Checking…", "placeholder");
            self.status.set_text("");
            self.engine.submit(Job::Check { id, text });
            return;
        }
        self.result_box.set_visible(false);
        self.proof_rows.set_visible(false);
        self.opt_box.set_visible(true);
        let first = &self.opts[0];
        first.text.set_text("Thinking…");
        first.text.add_css_class("placeholder");
        first.btn.set_visible(true);
        self.status.set_text(&writing(0, n));
        self.engine.submit(Job::Ai { id, action, text, options: n });
    }

    /// Picks which rewrite Copy and Replace use.
    fn select(&self, slot: usize) {
        let ready = {
            let mut st = self.st.borrow_mut();
            st.selected = slot;
            st.options.get(slot).is_some_and(Option::is_some)
        };
        for (i, o) in self.opts.iter().enumerate() {
            set_class(&o.btn, "selected", i == slot);
        }
        self.replace_btn.set_sensitive(ready);
        self.copy2_btn.set_sensitive(ready);
    }

    /// The text Copy and Replace act on: the proofread text with the ticked
    /// fixes, or the picked rewrite.
    fn current_result(&self) -> Option<String> {
        let st = self.st.borrow();
        match st.action? {
            Action::Proofread if st.busy => None,
            Action::Proofread => Some(grammar::apply(&st.text, &st.fixes, &st.keep)),
            _ => st.options.get(st.selected).cloned().flatten(),
        }
    }

    /// The window shown when Nibrift is opened from the app launcher.
    pub fn open_home(self: &Rc<Self>) {
        if self.home.borrow().is_none() {
            let window = self.build_home();
            *self.home.borrow_mut() = Some(window);
        }
        if let Some(window) = self.home.borrow().as_ref() {
            window.present();
            GtkWindowExt::set_focus(window, None::<&gtk::Widget>); // no focus ring on open
        }
    }

    fn show_model_name(&self, label: &gtk::Label, installed: &[(String, std::path::PathBuf)]) {
        let path = self.model_path.borrow();
        let name = installed.iter().find(|(_, p)| p == &*path).map(|(n, _)| n.as_str())
            .or_else(|| path.file_stem().and_then(|s| s.to_str())).unwrap_or("Local model");
        label.set_text(if path.is_file() { name } else { "Not installed" });
        label.set_tooltip_text(path.to_str());
    }

    fn select_model(self: &Rc<Self>, path: std::path::PathBuf) -> Result<(), String> {
        if !crate::models::is_gguf(&path) {
            return Err("Choose a readable GGUF model file.".into());
        }
        config::save_model(&path)?;
        self.hide();
        self.engine.submit(Job::SetModel(path.clone()));
        self.model_path.replace(path);
        Ok(())
    }

    async fn choose_model(self: &Rc<Self>, parent: &gtk::ApplicationWindow, label: &gtk::Label) {
        use gtk::gio;
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("GGUF chat models"));
        filter.add_suffix("gguf");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder().title("Choose a local GGUF chat model")
            .filters(&filters).modal(true).build();
        if let Some(dir) = self.model_path.borrow().parent().filter(|dir| dir.is_dir()) {
            dialog.set_initial_folder(Some(&gio::File::for_path(dir)));
        }
        let error = match dialog.open_future(Some(parent)).await {
            Ok(file) => {
                let result = file.path().ok_or_else(|| "Choose a file on this computer.".to_string())
                    .and_then(|path| self.select_model(path));
                self.show_model_name(label, &crate::models::installed(&[]));
                result.err()
            }
            Err(e) if e.matches(gtk::DialogError::Dismissed) => None,
            Err(e) => Some(e.to_string()),
        };
        if let Some(message) = error {
            gtk::AlertDialog::builder().message(message).build().show(Some(parent));
        }
    }

    fn build_home(self: &Rc<Self>) -> gtk::ApplicationWindow {
        let app = self.win.application().expect("popup belongs to the application");
        let window = gtk::ApplicationWindow::builder()
            .application(&app)
            .title("Nibrift")
            .default_width(372)
            .resizable(false)
            .hide_on_close(true) // closing the window must not stop the service
            .css_classes(["nibrift-app"])
            .build();

        let close = gtk::Button::builder()
            .child(&doodle(Glyph::Close))
            .css_classes(["q", "icon", "soft", "round"])
            .valign(gtk::Align::Center)
            .tooltip_text("Close")
            .build();
        let name = gtk::Label::builder().label("Nibrift").css_classes(["home-title"]).build();
        let heading = hbox(8);
        heading.append(&NibMark::new(16).area);
        heading.append(&name);
        // A real header bar, so the window can be dragged on any desktop. The close
        // button is ours because tiling setups often configure no window buttons.
        let header = gtk::HeaderBar::builder().show_title_buttons(false).title_widget(&heading).build();
        header.pack_end(&close);
        window.set_titlebar(Some(&header));

        let toggle = gtk::Switch::builder()
            .active(self.trigger_auto.get())
            .valign(gtk::Align::Center)
            .halign(gtk::Align::End)
            .build();
        let w = Rc::downgrade(self);
        toggle.connect_active_notify(move |s| {
            if let Some(ui) = w.upgrade() {
                ui.trigger_auto.set(s.is_active());
                config::save_trigger(s.is_active());
            }
        });

        // How many rewrites to offer.
        let counts = hbox(2);
        counts.add_css_class("seg");
        counts.add_css_class("small");
        counts.set_valign(gtk::Align::Center);
        let count_btns: Vec<gtk::Button> = (1..=MAX_OPTIONS)
            .map(|n| {
                let b = gtk::Button::builder().label(n.to_string()).css_classes(["chip"]).build();
                set_class(&b, "active", n == self.n_options.get());
                counts.append(&b);
                b
            })
            .collect();
        for (i, b) in count_btns.iter().enumerate() {
            let w = Rc::downgrade(self);
            let all: Vec<_> = count_btns.iter().map(|b| b.downgrade()).collect();
            b.connect_clicked(move |_| {
                let Some(ui) = w.upgrade() else { return };
                ui.n_options.set(i + 1);
                config::save_options(i + 1);
                for (k, other) in all.iter().enumerate() {
                    if let Some(other) = other.upgrade() {
                        set_class(&other, "active", k == i);
                    }
                }
            });
        }

        let model_value = gtk::Label::builder()
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(22)
            .css_classes(["status"])
            .build();
        let choose = gtk::MenuButton::builder().child(&model_value).valign(gtk::Align::Center)
            .css_classes(["model-choice"])
            .tooltip_text("Choose a local GGUF chat model").build();
        let w = Rc::downgrade(self);
        let parent = window.downgrade();
        choose.connect_map(move |button| {
            let (Some(ui), Some(parent)) = (w.upgrade(), parent.upgrade()) else { return };
            let installed = crate::models::installed(&[ui.cfg.download_path(), ui.model_path.borrow().clone()]);
            ui.show_model_name(&model_value, &installed);
            let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let scroll = gtk::ScrolledWindow::builder().child(&list).max_content_height(240)
                .propagate_natural_width(true).propagate_natural_height(true).build();
            let pop = gtk::Popover::builder().child(&scroll).css_classes(["model-menu"]).build();
            for (name, path) in installed {
                let caption = gtk::Label::builder().label(&name).max_width_chars(28)
                    .ellipsize(gtk::pango::EllipsizeMode::End).build();
                let item = gtk::Button::builder().child(&caption).tooltip_text(&name).build();
                list.append(&item);
                let (weak, parent, label, pop) = (Rc::downgrade(&ui), parent.downgrade(), model_value.clone(), pop.downgrade());
                item.connect_clicked(move |_| {
                    let Some(ui) = weak.upgrade() else { return };
                    if let Some(p) = pop.upgrade() { p.popdown(); }
                    match ui.select_model(path.clone()) {
                        Ok(()) => {
                            label.set_text(&name);
                            label.set_tooltip_text(path.to_str());
                        }
                        Err(e) => gtk::AlertDialog::builder().message(e).build().show(parent.upgrade().as_ref()),
                    }
                });
            }
            let browse = gtk::Button::with_label("Browse for GGUF…");
            list.append(&browse);
            let label = model_value.clone();
            let parent = parent.downgrade();
            let menu = pop.downgrade();
            let weak = Rc::downgrade(&ui);
            browse.connect_clicked(move |_| {
                if let Some(pop) = menu.upgrade() { pop.popdown(); }
                let (Some(ui), Some(parent)) = (weak.upgrade(), parent.upgrade()) else { return };
                let label = label.clone();
                glib::spawn_future_local(async move { ui.choose_model(&parent, &label).await });
            });
            button.set_popover(Some(&pop));
        });
        let quit = gtk::Button::builder()
            .label("Quit Nibrift")
            .css_classes(["q", "soft"])
            .halign(gtk::Align::End)
            .build();
        let a = app.clone();
        quit.connect_clicked(move |_| a.quit());
        let hint = gtk::Label::builder()
            .label("Select text in any app to use it.")
            .wrap(true)
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["status"])
            .build();
        let footer = hbox(8);
        footer.add_css_class("home-foot");
        footer.append(&hint);
        footer.append(&quit);

        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(16)
            .css_classes(["home"])
            .build();
        body.append(&home_group("Popup", &[home_row("Show popup on selection", &toggle)]));
        body.append(&home_group(
            "Writing",
            &[home_row("Options per rewrite", &counts), home_row("AI model", &choose)],
        ));
        body.append(&footer);
        let scroll = gtk::ScrolledWindow::builder().child(&body)
            .propagate_natural_height(true).propagate_natural_width(true).build();
        window.set_child(Some(&scroll));
        window.connect_realize(move |win| {
            let Some(surface) = win.surface() else { return };
            let weak = win.downgrade();
            let scroll = scroll.clone();
            let header = header.clone();
            surface.connect_enter_monitor(move |_, monitor| {
                if let Some(win) = weak.upgrade() {
                    let g = monitor.geometry();
                    scroll.set_max_content_width(g.width());
                    scroll.set_max_content_height((g.height() - header.height().max(48)).max(1));
                    win.set_default_size(PANEL_W.min(g.width()), -1);
                }
            });
        });

        let target = window.downgrade();
        close.connect_clicked(move |_| {
            if let Some(w) = target.upgrade() {
                w.close();
            }
        });
        let keys = gtk::EventControllerKey::new();
        let target = window.downgrade();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key != gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            if let Some(w) = target.upgrade() {
                w.close();
            }
            glib::Propagation::Stop
        });
        window.add_controller(keys);
        window
    }

    // ---------------------------------------------------------------- events

    fn on_event(self: &Rc<Self>, ev: Event) {
        let (ai_req, check_req) = {
            let st = self.st.borrow();
            (st.ai_req, st.check_req)
        };
        match ev {
            Event::Checked { id, fixed, fixes } if id == check_req => {
                if std::mem::take(&mut self.st.borrow_mut().fix_in_place) {
                    if !fixes.is_empty() {
                        self.replace(fixed);
                    }
                    return;
                }
                let n = fixes.len();
                if n > 0 && fixed != self.st.borrow().text {
                    self.fix_count.set_text(&n.to_string());
                    self.fix_btn.set_tooltip_text(Some(&format!(
                        "Apply {n} spelling/grammar fix{}",
                        if n == 1 { "" } else { "es" }
                    )));
                    self.fix_all.set_label(&if n == 1 { "Fix it".to_string() } else { format!("Fix all {n}") });
                    {
                        let mut st = self.st.borrow_mut();
                        st.fixed = Some(fixed);
                        st.bar_fixes = fixes;
                    }
                    self.fill_fix_list();
                    self.fix_btn.set_visible(true);
                }
            }
            // Proofread in Writing Tools.
            Event::Checked { id, fixes, .. } if id == ai_req => {
                let none = fixes.is_empty();
                {
                    let mut st = self.st.borrow_mut();
                    st.busy = false;
                    st.keep = vec![true; fixes.len()];
                    st.fixes = fixes;
                }
                self.fill_proof_rows();
                self.render_proof();
                self.status.set_text(if none { "Looks good ✓" } else { "Untick any to keep yours" });
                self.set_actions_sensitive(true);
            }
            Event::Partial { id, slot, text } if id == ai_req => {
                if let Some(o) = self.opts.get(slot).filter(|_| !text.trim().is_empty()) {
                    if slot == 0 {
                        o.text.set_text(&text);
                        o.text.remove_css_class("placeholder");
                    } else if !o.btn.is_visible() {
                        // Later options are often rewritten several times before one
                        // is kept, so the row waits quietly instead of flickering.
                        o.text.set_text("Writing…");
                        o.text.add_css_class("placeholder");
                        o.btn.set_sensitive(false);
                    }
                    o.btn.set_visible(true);
                    self.status.set_text(&writing(slot, self.st.borrow().options.len()));
                }
            }
            Event::Ready { id, slot, text } if id == ai_req => {
                let Some(o) = self.opts.get(slot) else { return };
                o.text.set_text(&text);
                o.text.remove_css_class("placeholder");
                o.btn.set_sensitive(true);
                o.btn.set_visible(true);
                let selected = {
                    let mut st = self.st.borrow_mut();
                    if let Some(place) = st.options.get_mut(slot) {
                        *place = Some(text);
                    }
                    // Move off an option that never arrived.
                    if st.options.get(st.selected).is_none_or(Option::is_none) && slot > st.selected {
                        st.selected = slot;
                    }
                    st.selected
                };
                self.select(selected);
            }
            Event::Dropped { id, slot } if id == ai_req => {
                // The row stays put while another try is made; `Done` removes it
                // if nothing came of it.
                if let Some(o) = self.opts.get(slot).filter(|_| slot == 0) {
                    o.text.set_text("Thinking…");
                    o.text.add_css_class("placeholder");
                }
            }
            Event::Done { id } if id == ai_req => {
                let (first_ready, selected_ready, unchanged) = {
                    let mut st = self.st.borrow_mut();
                    st.busy = false;
                    let first = st.options.iter().position(Option::is_some);
                    let picked = st.options.get(st.selected).cloned().flatten();
                    let same = picked.as_ref().is_some_and(|p| p.trim() == st.text.trim());
                    (first, picked.is_some(), same)
                };
                {
                    let st = self.st.borrow();
                    for (o, text) in self.opts.iter().zip(&st.options) {
                        o.btn.set_visible(text.is_some());
                    }
                }
                self.status.set_text(if unchanged { "Looks good ✓" } else { "" });
                self.retry_btn.set_sensitive(true);
                match first_ready {
                    None => self.show_message("The model returned nothing. Try again.", "error"),
                    Some(slot) if !selected_ready => self.select(slot),
                    Some(_) => {}
                }
            }
            Event::Error { id, msg } if id == ai_req => {
                let any = {
                    let mut st = self.st.borrow_mut();
                    st.busy = false;
                    st.options.iter().any(Option::is_some)
                };
                // Keep the options that did arrive; say what stopped the rest.
                if any {
                    self.status.set_text(&msg);
                } else {
                    self.status.set_text("");
                    self.show_message(&msg, "error");
                }
                self.retry_btn.set_sensitive(true);
            }
            Event::ModelMissing { id } if id == ai_req => {
                self.st.borrow_mut().busy = false;
                self.status.set_text("");
                if *self.model_path.borrow() != self.cfg.download_path() {
                    self.show_message("Model file missing. Choose a local GGUF file in Settings.", "error");
                    self.download_btn.set_visible(false);
                    return;
                }
                self.show_message(
                    "The on-device model isn't installed yet. It's a one-time ~400 MB \
                     download; after that everything runs locally and offline.",
                    "placeholder",
                );
                self.download_btn.set_visible(!self.st.borrow().downloading);
            }
            _ => {} // stale event from an abandoned request
        }
    }

    // ------------------------------------------------------------- fix lists

    /// Rebuilds the list under the bar. Clicking a row applies only that fix.
    fn fill_fix_list(self: &Rc<Self>) {
        clear(&self.fix_rows);
        let fixes = self.st.borrow().bar_fixes.clone();
        for (i, fix) in fixes.iter().enumerate() {
            let row = fix_row(fix, false);
            if i > 0 {
                row.add_css_class("divided");
            }
            let w = Rc::downgrade(self);
            row.connect_clicked(move |_| {
                let Some(ui) = w.upgrade() else { return };
                let text = {
                    let st = ui.st.borrow();
                    let only: Vec<bool> = (0..st.bar_fixes.len()).map(|k| k == i).collect();
                    grammar::apply(&st.text, &st.bar_fixes, &only)
                };
                ui.replace(text);
            });
            self.fix_rows.append(&row);
        }
    }

    /// Rebuilds Proofread's list. Clicking a row ticks or unticks that fix.
    fn fill_proof_rows(self: &Rc<Self>) {
        clear(&self.proof_rows);
        let fixes = self.st.borrow().fixes.clone();
        for (i, fix) in fixes.iter().enumerate() {
            let row = fix_row(fix, true);
            if i > 0 {
                row.add_css_class("divided");
            }
            let w = Rc::downgrade(self);
            row.connect_clicked(move |row| {
                let Some(ui) = w.upgrade() else { return };
                let kept = {
                    let mut st = ui.st.borrow_mut();
                    let Some(k) = st.keep.get_mut(i) else { return };
                    *k = !*k;
                    *k
                };
                set_class(row, "off", !kept);
                ui.render_proof();
            });
            self.proof_rows.append(&row);
        }
    }

    /// Shows the proofread text with every ticked fix applied and underlined.
    fn render_proof(&self) {
        let st = self.st.borrow();
        let chars: Vec<char> = st.text.chars().collect();
        let esc = |s: &str| glib::markup_escape_text(s).to_string();
        let plain = |from: usize, to: usize| esc(&chars[from..to].iter().collect::<String>());
        let mut markup = String::new();
        let mut at = 0;
        for (fix, keep) in st.fixes.iter().zip(&st.keep) {
            if !keep || fix.start < at || fix.end > chars.len() {
                continue;
            }
            markup.push_str(&plain(at, fix.start));
            markup.push_str(&format!("<u>{}</u>", esc(&fix.new)));
            at = fix.end;
        }
        markup.push_str(&plain(at, chars.len()));
        self.result.set_markup(&markup);
        for c in ["placeholder", "error"] {
            self.result.remove_css_class(c);
        }
        self.result_box.set_visible(true);
        self.opt_box.set_visible(false);
        self.proof_rows.set_visible(!st.fixes.is_empty());
    }

    // --------------------------------------------------------------- actions

    fn copy_and_close(self: &Rc<Self>, text: String) {
        std::thread::spawn(move || desktop::write_clipboard(&text));
        self.copy_label.set_text("Copied");
        self.bar_mark.reveal();
        let w = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(450), move || {
            if let Some(ui) = w.upgrade() {
                ui.hide();
            }
        });
    }

    /// Puts `text` on the clipboard and pastes it over the selection in the
    /// focused app, then restores whatever was on the clipboard before.
    fn replace(self: &Rc<Self>, text: String) {
        let (terminal, original, target) = {
            let mut st = self.st.borrow_mut();
            st.suppress_until = Some(Instant::now() + Duration::from_millis(1500));
            (st.terminal, st.text.clone(), st.target.clone())
        };
        self.hide();
        // Terminals may append a newline to a selection; pasting one would run the command.
        let original = original.trim_end_matches(['\r', '\n']).to_string();
        let text = if terminal { text.trim_end_matches(['\r', '\n']).to_string() } else { text };
        std::thread::spawn(move || {
            // Long enough for the popup to unmap, which can move focus by itself.
            // Never type into a different window from the one holding the selection.
            let focused = || {
                std::thread::sleep(Duration::from_millis(120));
                target.is_none_or(|t| desktop::ensure_focus(&t))
            };
            if terminal {
                // Terminals disagree on paste shortcuts, so type the text instead.
                // A newline would run the command or send the message, so the
                // lines are joined with spaces.
                let line = join_lines(&text);
                let done = focused()
                    && desktop::erase_at_end_of_line(terminal_input_len(&original))
                    && desktop::type_text(&line);
                if !done && desktop::write_clipboard(&line) {
                    desktop::notify("Couldn't type into the terminal. Improved text copied.");
                }
                return;
            }
            let previous = desktop::read_clipboard_text();
            if !desktop::write_clipboard(&text) {
                return;
            }
            if !focused() {
                desktop::notify("The original window is gone. Improved text copied.");
                return;
            }
            if desktop::send_paste() {
                // Give the target app time to read the clipboard before restoring.
                std::thread::sleep(Duration::from_millis(800));
                if let Some(prev) = previous.filter(|p| *p != text) {
                    desktop::write_clipboard(&prev);
                }
            } else {
                desktop::notify("Improved text copied. Press Ctrl+V to paste.");
            }
        });
    }

    fn start_download(self: &Rc<Self>) {
        self.st.borrow_mut().downloading = true;
        self.download_btn.set_visible(false);
        self.show_message("Downloading the on-device model…", "placeholder");
        let (tx, rx) = async_channel::bounded::<Result<(), String>>(1);
        let (url, path) = (self.cfg.model_url.clone(), self.cfg.download_path());
        let part = download::part_path(&path);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(download::fetch(&url, &path, false));
        });

        let w = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(400), move || {
            let Some(ui) = w.upgrade() else { return glib::ControlFlow::Break };
            match rx.try_recv() {
                Ok(res) => {
                    ui.st.borrow_mut().downloading = false;
                    if *ui.model_path.borrow() != ui.cfg.download_path() {
                        return glib::ControlFlow::Break;
                    }
                    match res {
                        Ok(()) => {
                            ui.status.set_text("Model ready");
                            if ui.win.is_visible() {
                                let a = ui.st.borrow().action.unwrap_or(Action::Proofread);
                                ui.run(a);
                            }
                        }
                        Err(e) => {
                            ui.show_message(&format!("Download failed: {e}"), "error");
                            ui.download_btn.set_visible(true);
                        }
                    }
                    glib::ControlFlow::Break
                }
                Err(_) => {
                    let mb = std::fs::metadata(&part).map_or(0, |m| m.len()) / 1_000_000;
                    if *ui.model_path.borrow() == ui.cfg.download_path() {
                        ui.status.set_text(&format!("{mb} MB"));
                    }
                    glib::ControlFlow::Continue
                }
            }
        });
    }

    pub fn hide(self: &Rc<Self>) {
        self.cancel_hide();
        self.engine.next_id(); // stop any running generation
        {
            let mut st = self.st.borrow_mut();
            st.busy = false;
            st.ai_req = 0;
        }
        self.fix_card.set_visible(false);
        self.win.set_visible(false);
    }

    // --------------------------------------------------------------- helpers

    fn on_panel(&self) -> bool {
        self.stack.visible_child_name().as_deref() == Some("panel")
    }

    /// Shows a message (progress, an error) in place of any results.
    fn show_message(&self, text: &str, class: &str) {
        self.result.set_text(text);
        for c in ["placeholder", "error"] {
            set_class(&self.result, c, c == class);
        }
        self.result_box.set_visible(true);
        self.proof_rows.set_visible(false);
        self.opt_box.set_visible(false);
    }

    fn set_actions_sensitive(&self, on: bool) {
        self.replace_btn.set_sensitive(on);
        self.copy2_btn.set_sensitive(on);
        self.retry_btn.set_sensitive(on);
    }

    fn cancel_hide(&self) {
        if let Some(id) = self.st.borrow_mut().hide_timer.take() {
            id.remove();
        }
    }

    fn arm_hide(self: &Rc<Self>, ms: u64) {
        self.cancel_hide();
        let w = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(ms), move || {
            let Some(ui) = w.upgrade() else { return };
            let keep = {
                let mut st = ui.st.borrow_mut();
                st.hide_timer = None;
                st.hovered || st.busy || st.downloading
            };
            if !keep {
                ui.hide();
            }
        });
        self.st.borrow_mut().hide_timer = Some(id);
    }

    /// Positions the popup just below the pointer (or above it near the
    /// bottom edge) on whichever monitor the pointer is on.
    fn place(&self) {
        let anchor = desktop::pointer_anchor();
        let monitor = anchor.as_ref().and_then(|a| a.monitor.as_ref()).and_then(|m| gdk_monitor(&m.name))
            .or_else(|| {
                let display = gdk::Display::default()?;
                self.win.surface().and_then(|s| display.monitor_at_surface(&s))
                    .or_else(|| display.monitors().item(0)?.downcast().ok())
            });
        let (mw, mh) = monitor.as_ref().map_or((PANEL_W, PANEL_H), |m| {
            let g = m.geometry();
            (g.width(), g.height())
        });
        let panel = self.stack.child_by_name("panel").unwrap();
        panel.set_width_request(PANEL_W.min(mw));
        self.fix_card.set_width_request(FIX_LIST_W.min(mw));
        self.viewport.set_max_content_width(mw);
        self.viewport.set_max_content_height(mh);
        if !self.layer {
            return;
        }
        let win = &self.win;
        for e in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
            win.set_anchor(e, false);
            win.set_margin(e, 0);
        }
        let Some(a) = anchor else {
            // No pointer position on this compositor: top-centre of the output.
            win.set_anchor(Edge::Top, true);
            let margin = 48.min((mh - PANEL_H).max(0));
            win.set_margin(Edge::Top, margin);
            self.viewport.set_max_content_height(mh - margin);
            return;
        };
        if let Some(m) = a.monitor.as_ref().and_then(|m| gdk_monitor(&m.name)) {
            win.set_monitor(Some(&m));
        }
        win.set_anchor(Edge::Left, true);
        let left = (a.x - 10).clamp(0, (mw - PANEL_W).max(0));
        win.set_margin(Edge::Left, left);
        self.viewport.set_max_content_width(mw - left);
        let above = a.y + GAP + PANEL_H > mh && a.y > mh / 2;
        // The fix list opens away from the pointer, so the bar stays where it
        // is: growing the other way would slide the list under the pointer and
        // a click meant for Fix would apply a single fix instead.
        if let Some(root) = self.fix_card.parent().and_downcast::<gtk::Box>() {
            if above {
                root.reorder_child_after(&self.fix_card, gtk::Widget::NONE);
            } else if root.last_child().as_ref() != Some(self.fix_card.upcast_ref()) {
                root.reorder_child_after(&self.fix_card, root.last_child().as_ref());
            }
        }
        let (edge, offset) = if above { (Edge::Bottom, mh - a.y) } else { (Edge::Top, a.y) };
        let margin = (offset + GAP).clamp(0, (mh - PANEL_H).max(0));
        win.set_anchor(edge, true);
        win.set_margin(edge, margin);
        self.viewport.set_max_content_height(mh - margin);
    }
}

// --------------------------------------------------------------- terminals

/// How many characters a terminal selection takes up in the app's input.
/// Shells and chat prompt boxes (Claude Code, herdr, Codex) draw a long input
/// over several rows; the copied selection then has a line break, plus the
/// row's padding or indent, wherever the text wrapped. Each such break stands
/// for one character of input (the space it wrapped at, or a real newline),
/// so it is counted once and the padding around it not at all.
fn terminal_input_len(selection: &str) -> usize {
    let lines: Vec<&str> = selection.split('\n').collect();
    let last = lines.len() - 1;
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let mut l = l.trim_end_matches('\r');
            if i > 0 {
                l = l.trim_start_matches([' ', '\t']);
            }
            if i < last {
                l = l.trim_end_matches([' ', '\t']);
            }
            l.chars().count()
        })
        .sum::<usize>()
        + last
}

/// One line for typing into a terminal: each line break and the padding
/// around it become a single space.
fn join_lines(text: &str) -> String {
    text.split('\n')
        .map(|l| l.trim_matches([' ', '\t', '\r']))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_line_counts_every_char() {
        assert_eq!(terminal_input_len("git commit -m fix"), 17);
    }

    #[test]
    fn wrapped_rows_count_the_break_once() {
        // "hello world again" wrapped by a prompt box with a 2-space indent.
        assert_eq!(terminal_input_len("hello world\n  again"), "hello world again".len());
        assert_eq!(terminal_input_len("hello world   \n  again"), "hello world again".len());
    }

    #[test]
    fn joins_lines_with_single_spaces() {
        assert_eq!(join_lines("one two\n  three\n\nfour "), "one two three four");
    }
}

// ------------------------------------------------------------------ widgets

const DARK: &str = "
@define-color nb_bg #1a1a1b;
@define-color nb_fg #ededee;
@define-color nb_border #38383a;
@define-color nb_line #252527;
@define-color nb_hover #2a2a2c;
@define-color nb_pressed #343436;
@define-color nb_surface #242426;
@define-color nb_muted #929295;
@define-color nb_disabled #6c6c70;
@define-color nb_primary #ededee;
@define-color nb_primary_hover #ffffff;
@define-color nb_primary_pressed #c9c9cc;
@define-color nb_on_primary #17171a;
@define-color nb_fix #ededee;
@define-color nb_error #ff8a80;
@define-color nb_switch_off #3a3a3c;
@define-color nb_knob_off #a8a8ab;
@define-color nb_row #303033;
@define-color nb_badge #3a3a3d;
";

fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(&format!("{DARK}{}", include_str!("style.css")));
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            // Above USER so a global ~/.config/gtk-4.0/gtk.css can't restyle the HUD.
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
    }
}

fn gdk_monitor(connector: &str) -> Option<gdk::Monitor> {
    let monitors = gdk::Display::default()?.monitors();
    (0..monitors.n_items())
        .filter_map(|i| monitors.item(i)?.downcast::<gdk::Monitor>().ok())
        .find(|m| m.connector().as_deref() == Some(connector))
}

fn home_row(title: &str, value: &impl IsA<gtk::Widget>) -> gtk::Box {
    let label = gtk::Label::builder().label(title).xalign(0.0).hexpand(true).wrap(true).build();
    let row = hbox(12);
    row.add_css_class("home-row");
    row.append(&label);
    row.append(value);
    row
}

/// A titled group of settings rows.
fn home_group(title: &str, rows: &[gtk::Box]) -> gtk::Box {
    let label = gtk::Label::builder().label(title).xalign(0.0).css_classes(["group-label"]).build();
    let list = rows_box();
    for (i, row) in rows.iter().enumerate() {
        if i > 0 {
            row.add_css_class("divided");
        }
        list.append(row);
    }
    let group = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).build();
    group.append(&label);
    group.append(&list);
    group
}

/// A rounded list of rows; the corners clip the rows' hover background.
fn rows_box() -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .css_classes(["rows"])
        .overflow(gtk::Overflow::Hidden)
        .build()
}

/// One fix as a row: "old -> new", its kind, and optionally a tick.
fn fix_row(fix: &Fix, tick: bool) -> gtk::Button {
    let shown = |s: &str| {
        let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if s.is_empty() { "(nothing)".to_string() } else { s }
    };
    let label = |text: &str, class: &str| {
        gtk::Label::builder()
            .label(text)
            .css_classes([class])
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(18)
            .build()
    };
    let old = label("", "old");
    old.set_markup(&format!("<s>{}</s>", glib::markup_escape_text(&shown(&fix.old))));
    let kind = gtk::Label::builder().label(fix.kind).css_classes(["status"]).hexpand(true).xalign(1.0).build();
    let row = hbox(8);
    if tick {
        let mark = gtk::Box::builder().css_classes(["tick"]).valign(gtk::Align::Center).build();
        mark.append(&doodle(Glyph::Check));
        row.append(&mark);
    }
    row.append(&old);
    row.append(&label("→", "arrow"));
    row.append(&label(&shown(&fix.new), "new"));
    row.append(&kind);
    gtk::Button::builder().child(&row).css_classes(["row"]).build()
}

fn clear(list: &gtk::Box) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

fn set_class(widget: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}

/// Footer text while option `slot` of `n` is being written.
fn writing(slot: usize, n: usize) -> String {
    if n <= 1 { "Generating…".to_string() } else { format!("Writing {} of {n}", slot + 1) }
}

fn hbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

fn button_with_icon(glyph: Glyph, label: &str) -> (gtk::Button, gtk::Label) {
    let row = hbox(6);
    row.append(&doodle(glyph));
    let l = gtk::Label::new(Some(label));
    row.append(&l);
    (gtk::Button::builder().child(&row).css_classes(["q"]).build(), l)
}

/// One pen stroke: a start point and cubic curves ([x1, y1, x2, y2, x, y]).
struct Stroke {
    start: (f64, f64),
    curves: &'static [[f64; 6]],
}

/// Traces the nib of dist/nibrift.svg in its 100-unit box, tip down, with the
/// breather hole as a second outline (fill with the even-odd rule).
fn nib_path(cr: &gtk::cairo::Context) {
    cr.move_to(38.0, 12.0);
    cr.line_to(62.0, 12.0);
    cr.curve_to(64.667, 12.0, 66.5, 13.333, 67.5, 16.0);
    cr.curve_to(74.0, 32.0, 78.0, 44.0, 74.0, 56.0);
    cr.curve_to(70.0, 68.0, 58.0, 82.0, 50.0, 92.0);
    cr.curve_to(42.0, 82.0, 30.0, 68.0, 26.0, 56.0);
    cr.curve_to(22.0, 44.0, 26.0, 32.0, 32.5, 16.0);
    cr.curve_to(33.5, 13.333, 35.333, 12.0, 38.0, 12.0);
    cr.close_path();
    cr.new_sub_path();
    cr.arc(50.0, 50.0, 8.0, 0.0, std::f64::consts::TAU);
    cr.close_path();
}

/// Fills the nib in `tone`, turned to writing angle, in a `side` square.
fn paint_nib(cr: &gtk::cairo::Context, side: f64, tone: Rgb) {
    let _ = cr.save();
    cr.scale(side / 100.0, side / 100.0);
    cr.translate(50.0, 50.0);
    cr.rotate(40.0_f64.to_radians());
    cr.translate(-50.0, -50.0);
    nib_path(cr);
    cr.set_fill_rule(gtk::cairo::FillRule::EvenOdd);
    cr.set_source_rgb(tone.0, tone.1, tone.2);
    let _ = cr.fill();
    let _ = cr.restore();
}

/// Limits drawing to the part of the mark a wipe has reached. Its edge leans at the
/// pen-cut angle, 3 units across per 8 down.
fn clip_wipe(cr: &gtk::cairo::Context, side: f64, edge: f64) {
    let s = side / 100.0;
    let at = |y: f64| (edge - (y - 50.0) * 0.375) * s;
    cr.move_to(-100.0 * s, -100.0 * s);
    cr.line_to(at(-100.0), -100.0 * s);
    cr.line_to(at(200.0), 200.0 * s);
    cr.line_to(-100.0 * s, 200.0 * s);
    cr.close_path();
    cr.clip();
}

/// The clean button icons, in a 24-unit box centred on (12, 12).
#[derive(Clone, Copy)]
enum Glyph {
    Copy,
    Close,
    Retry,
    Check,
}

impl Glyph {
    fn strokes(self) -> &'static [Stroke] {
        match self {
            Glyph::Copy => &[
                Stroke {
                    start: (10.0, 9.0),
                    curves: &[
                        [13.0, 9.0, 16.0, 9.0, 19.0, 9.0],
                        [19.0, 12.0, 19.0, 16.0, 19.0, 20.0],
                        [16.0, 20.0, 13.0, 20.0, 10.0, 20.0],
                        [10.0, 16.0, 10.0, 12.0, 10.0, 9.0],
                    ],
                },
                Stroke {
                    start: (6.0, 15.0),
                    curves: &[
                        [5.3, 15.0, 5.0, 14.7, 5.0, 14.0],
                        [5.0, 11.0, 5.0, 8.0, 5.0, 5.0],
                        [8.0, 5.0, 11.0, 5.0, 14.0, 5.0],
                        [14.7, 5.0, 15.0, 5.3, 15.0, 6.0],
                    ],
                },
            ],
            Glyph::Close => &[
                Stroke { start: (6.5, 6.5), curves: &[[10.0, 10.0, 14.0, 14.0, 17.5, 17.5]] },
                Stroke { start: (17.5, 6.5), curves: &[[14.0, 10.0, 10.0, 14.0, 6.5, 17.5]] },
            ],
            Glyph::Check => &[Stroke {
                start: (5.5, 12.5),
                curves: &[[7.5, 14.5, 8.5, 15.5, 10.0, 17.0], [13.0, 13.5, 16.0, 10.5, 18.5, 7.5]],
            }],
            Glyph::Retry => &[
                Stroke {
                    start: (19.0, 13.0),
                    curves: &[
                        [18.6, 16.6, 15.6, 19.5, 12.0, 19.5],
                        [7.9, 19.5, 4.5, 16.1, 4.5, 12.0],
                        [4.5, 7.9, 7.9, 4.5, 12.0, 4.5],
                        [14.6, 4.5, 16.9, 5.8, 18.2, 7.9],
                    ],
                },
                Stroke {
                    start: (18.7, 3.8),
                    curves: &[
                        [18.6, 5.3, 18.5, 6.8, 18.4, 8.3],
                        [16.9, 8.2, 15.4, 8.1, 13.9, 8.0],
                    ],
                },
            ],
        }
    }
}

/// Inks `strokes` with a round pen, scaled by `s`.
fn ink(cr: &gtk::cairo::Context, strokes: &[Stroke], width: f64, s: f64) {
    let p = |v: f64| v * s;
    cr.set_line_width(width * s);
    cr.set_line_cap(gtk::cairo::LineCap::Round);
    cr.set_line_join(gtk::cairo::LineJoin::Round);
    for stroke in strokes {
        cr.move_to(p(stroke.start.0), p(stroke.start.1));
        for c in stroke.curves {
            cr.curve_to(p(c[0]), p(c[1]), p(c[2]), p(c[3]), p(c[4]), p(c[5]));
        }
        let _ = cr.stroke();
    }
}

fn drawing(size: i32) -> gtk::DrawingArea {
    gtk::DrawingArea::builder()
        .content_width(size)
        .content_height(size)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build()
}

/// A small button icon in the theme's text color.
fn doodle(glyph: Glyph) -> gtk::DrawingArea {
    let size = match glyph {
        Glyph::Check => 12, // Inside the smaller proofread checkbox.
        _ => 16, // Same logical canvas as the nib in the bar and headers.
    };
    let da = drawing(size);
    da.set_draw_func(move |da, cr, w, h| {
        let c = da.color();
        cr.set_source_rgba(c.red() as f64, c.green() as f64, c.blue() as f64, c.alpha() as f64);
        ink(cr, glyph.strokes(), 2.0, w.min(h) as f64 / 24.0);
    });
    da
}

type Rgb = (f64, f64, f64);

const fn rgb(r: u8, g: u8, b: u8) -> Rgb {
    (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0)
}

/// How long the mark takes to wipe in.
const REVEAL_MS: f64 = 240.0;
/// The mark's colour inside the app.
const TONE_TOP: Rgb = rgb(0xff, 0x9a, 0xac);
/// Each layer of the wipe: tone and delay as a fraction of the animation. The two
/// copies lead in darker shades of the mark, fading toward the popup's background.
const WIPE: [(Rgb, f64); 3] = [(rgb(0x5a, 0x3e, 0x43), 0.0), (rgb(0x9f, 0x64, 0x6f), 0.1), (TONE_TOP, 0.22)];
/// Where the wipe's edge starts and ends, in the mark's 100 units.
const WIPE_FROM: f64 = 0.0;
const WIPE_TO: f64 = 125.0;

/// A number in a small disc, laid out with the desktop's font metrics.
#[derive(Clone)]
struct Badge {
    area: gtk::Label,
}

impl Badge {
    fn new(text: &str, classes: &[&str], valign: gtk::Align) -> Self {
        let area = gtk::Label::builder()
            .label(text)
            .valign(valign)
            .halign(gtk::Align::Center)
            .css_classes(classes.iter().map(|c| c.to_string()).collect::<Vec<_>>())
            .build();
        Self { area }
    }

    fn set_text(&self, text: &str) {
        self.area.set_text(text);
    }
}

#[derive(Clone)]
struct NibMark {
    area: gtk::DrawingArea,
    shown: Rc<Cell<f64>>,
    started: Rc<Cell<Option<i64>>>,
    ticking: Rc<Cell<bool>>,
}

impl NibMark {
    fn new(size: i32) -> Self {
        let area = drawing(size);
        let shown = Rc::new(Cell::new(1.0_f64));
        let progress = shown.clone();
        area.set_draw_func(move |_, cr, w, h| {
            let side = w.min(h) as f64;
            let t = progress.get();
            if t >= 1.0 {
                paint_nib(cr, side, TONE_TOP);
                return;
            }
            for (tone, delay) in WIPE {
                let local = ((t - delay) / (1.0 - delay)).clamp(0.0, 1.0);
                let eased = 1.0 - (1.0 - local).powi(3);
                let _ = cr.save();
                clip_wipe(cr, side, WIPE_FROM + (WIPE_TO - WIPE_FROM) * eased);
                paint_nib(cr, side, tone);
                let _ = cr.restore();
            }
        });
        Self { area, shown, started: Rc::default(), ticking: Rc::default() }
    }

    /// Wipes the mark in from nothing. Repaints only while it is moving.
    fn reveal(&self) {
        self.started.set(None);
        self.shown.set(0.0);
        self.area.queue_draw();
        if self.ticking.replace(true) {
            return; // the running tick picks up the restart
        }
        let (shown, started, ticking) = (self.shown.clone(), self.started.clone(), self.ticking.clone());
        self.area.add_tick_callback(move |area, clock| {
            let now = clock.frame_time();
            let from = *started.get().get_or_insert(now);
            started.set(Some(from));
            let t = ((now - from) as f64 / 1000.0 / REVEAL_MS).min(1.0);
            shown.set(t);
            area.queue_draw();
            if t < 1.0 {
                glib::ControlFlow::Continue
            } else {
                ticking.set(false);
                glib::ControlFlow::Break
            }
        });
    }
}
