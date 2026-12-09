//! The floating popup: a compact pill (Copy · Fix · AI) that expands into a
//! Writing Tools panel. It is a layer-shell overlay that never takes keyboard
//! focus, so the app holding the selection stays focused and can be pasted into.

use crate::config::{self, Config, MAX_OPTIONS};
use crate::desktop;
use crate::download;
use crate::engine::{Action, Engine, Event, Job};
use crate::grammar::{self, Fix};
use crate::models;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Largest popup size, used to keep it on screen.
const PANEL_W: i32 = 412;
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
    hide_after_busy: bool,
    hide_timer: Option<glib::SourceId>,
    copy_close_timer: Option<glib::SourceId>,
    debounce: Option<glib::SourceId>,
}

/// One rewrite in the list of options.
struct OptRow {
    number: gtk::DrawingArea,
    btn: gtk::Button,
    text: gtk::Label,
}

pub struct Ui {
    cfg: Config,
    /// Live value of `trigger = "auto"`; the app window can change it.
    trigger_auto: Cell<bool>,
    /// Live value of `options`; the app window can change it.
    n_options: Cell<usize>,
    /// Live path to the local GGUF model; the app window can change it.
    model_path: RefCell<PathBuf>,
    /// Extra local GGUF paths added during this session.
    extra_models: RefCell<Vec<PathBuf>>,
    home: RefCell<Option<gtk::ApplicationWindow>>,
    home_scroll: RefCell<Option<gtk::ScrolledWindow>>,
    home_model_scroll: RefCell<Option<gtk::ScrolledWindow>>,
    home_model_rows: RefCell<Option<gtk::Box>>,
    home_dl_label: RefCell<Option<gtk::Label>>,
    home_dl_error: RefCell<Option<String>>,
    engine: Engine,
    win: gtk::ApplicationWindow,
    scroller: gtk::ScrolledWindow,
    fix_scroll: gtk::ScrolledWindow,
    panel: gtk::Box,
    layer: bool,
    stack: gtk::Stack,
    copy_label: gtk::Label,
    fix_btn: gtk::Button,
    fix_card: gtk::Box,
    fix_rows: gtk::Box,
    fix_all: gtk::Button,
    chips: Vec<(Action, gtk::Button)>,
    result: gtk::Label,
    result_box: gtk::Box,
    opt_box: gtk::Box,
    opts: Vec<OptRow>,
    status: gtk::Label,
    header_mark: gtk::Stack,
    replace_btn: gtk::Button,
    retry_btn: gtk::Button,
    copy2_btn: gtk::Button,
    download_btn: gtk::Button,
    st: RefCell<State>,
}

impl Ui {
    pub fn new(app: &gtk::Application, cfg: Config) -> Rc<Self> {
        load_css();
        gtk::Window::set_default_icon_name("nibrift");
        let (ev_tx, ev_rx) = async_channel::unbounded::<Event>();
        let engine = Engine::spawn(&cfg, ev_tx);

        let win = gtk::ApplicationWindow::builder()
            .application(app)
            .title("Nibrift")
            .resizable(false)
            .decorated(false)
            .css_classes(["nibrift"])
            .build();
        if let Some(font_map) = win.pango_context().font_map() {
            crate::fonts::register(&font_map);
        }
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
        copy_btn.update_property(&[gtk::accessible::Property::Label("Copy selection")]);
        let fix_btn = gtk::Button::builder().label("Fix").css_classes(["q", "fix"]).visible(false).build();
        let bar_mark = RobotEyesMark::new(16);
        let ai_btn = gtk::Button::builder().child(&bar_mark.area).css_classes(["q", "icon", "mark-button"]).build();
        ai_btn.update_property(&[gtk::accessible::Property::Label("Writing Tools")]);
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
            .label("Click a fix to apply it")
            .css_classes(["status"])
            .wrap(true)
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
        let close_btn = gtk::Button::builder()
            .child(&doodle(Glyph::Close, 13))
            .css_classes(["q", "icon", "soft", "round"])
            .valign(gtk::Align::Center)
            .build();
        close_btn.update_property(&[gtk::accessible::Property::Label("Close")]);
        let header = gtk::CenterBox::builder().css_classes(["head"]).build();
        let header_mark = generation_mark();
        let title = gtk::Label::builder().label("Writing Tools").css_classes(["title"]).build();
        header.set_start_widget(Some(&header_mark));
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

        // A full-width segmented control with four equal tabs.
        let chip_row = hbox(2);
        chip_row.add_css_class("seg");
        chip_row.set_homogeneous(true);
        chip_row.set_hexpand(true);
        let chips: Vec<_> = Action::PANEL
            .iter()
            .map(|&a| {
                let label = gtk::Label::builder().label(a.label()).ellipsize(gtk::pango::EllipsizeMode::End).build();
                let b = gtk::Button::builder().child(&label).css_classes(["chip"]).build();
                chip_row.append(&b);
                (a, b)
            })
            .collect();
        let tabs = gtk::Box::builder().css_classes(["tabs"]).build();
        tabs.append(&chip_row);

        // Messages (loading, download prompt, errors).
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

        // The rewrites, one row each.
        let opt_box = rows_box();
        opt_box.set_visible(false);
        let opts: Vec<OptRow> = (0..MAX_OPTIONS)
            .map(|i| {
                let badge = option_badge(i + 1);
                let text = gtk::Label::builder()
                    .wrap(true)
                    .wrap_mode(gtk::pango::WrapMode::WordChar)
                    .xalign(0.0)
                    .hexpand(true)
                    // Top-aligned like the number, so one line and several line up alike.
                    .valign(gtk::Align::Start)
                    .css_classes(["result"])
                    .build();
                let row = hbox(8);
                row.append(&badge);
                row.append(&text);
                let btn = gtk::Button::builder().child(&row).css_classes(["row", "opt"]).visible(false).build();
                if i > 0 {
                    btn.add_css_class("divided");
                }
                opt_box.append(&btn);
                OptRow { number: badge, btn, text }
            })
            .collect();

        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .build();
        content.append(&result_box);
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
            .icon_name("view-refresh-symbolic")
            .css_classes(["q", "icon", "soft"])
            .build();
        retry_btn.update_property(&[gtk::accessible::Property::Label("Write new options")]);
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
        // Clip the viewport, not just the long row inside it, at the footer edge.
        let viewport = gtk::Box::builder().overflow(gtk::Overflow::Hidden)
            .css_classes(["result-viewport"]).margin_start(12).margin_end(12)
            .margin_top(10).margin_bottom(10).build();
        scroller.set_hexpand(true);
        viewport.append(&scroller);
        panel.append(&viewport);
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
        win.set_child(Some(&root));

        let trigger_auto = Cell::new(cfg.trigger == "auto");
        let n_options = Cell::new(cfg.n_options());
        let model_path = RefCell::new(cfg.model_path());
        let extra_models = RefCell::new(
            cfg.local_models.iter().map(|s| config::resolve_model_path(s)).collect(),
        );
        let ui = Rc::new(Self {
            trigger_auto,
            n_options,
            model_path,
            extra_models,
            home: RefCell::new(None),
            home_scroll: RefCell::new(None),
            home_model_scroll: RefCell::new(None),
            home_model_rows: RefCell::new(None),
            home_dl_label: RefCell::new(None),
            home_dl_error: RefCell::new(None),
            cfg,
            engine,
            win,
            scroller,
            fix_scroll,
            panel,
            layer,
            stack,
            copy_label,
            fix_btn,
            fix_card,
            fix_rows,
            fix_all,
            chips,
            result,
            result_box,
            opt_box,
            opts,
            status,
            header_mark,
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
            ui.copy_and_close(text, false);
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
        let w = Rc::downgrade(&ui);
        ai_btn.connect_clicked(move |_| {
            let Some(ui) = w.upgrade() else { return };
            ui.cancel_hide();
            ui.cancel_copy_close();
            let selection = ui.st.borrow().check_req;
            let w = w.clone();
            bar_mark.shine(move || {
                if let Some(ui) = w.upgrade() {
                    let current = ui.st.borrow();
                    let open = current.check_req == selection && current.copy_close_timer.is_none();
                    drop(current);
                    if open && ui.win.is_visible() && !ui.on_panel() { ui.open_panel(); }
                }
            });
        });
        close_btn.connect_clicked(on(|ui| ui.hide()));
        ui.retry_btn.connect_clicked(on(|ui| {
            let action = ui.st.borrow().action;
            if let Some(a) = action {
                glib::idle_add_local_once({
                    let ui = ui.clone();
                    move || {
                        if ui.win.is_visible() && ui.on_panel() {
                            ui.run(a);
                        }
                    }
                });
            }
        }));
        ui.copy2_btn.connect_clicked(on(|ui| {
            if let Some(r) = ui.current_result() {
                ui.copy_and_close(r, true);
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

        // Pointing at Fix lists what it would change; moving onto Copy or AI hides it.
        let over_fix = gtk::EventControllerMotion::new();
        let w = Rc::downgrade(&ui);
        over_fix.connect_enter(move |_, _, _| {
            if let Some(ui) = w.upgrade() {
                let any = !ui.st.borrow().bar_fixes.is_empty();
                ui.fix_card.set_visible(any && ui.win.is_visible() && !ui.on_panel());
            }
        });
        ui.fix_btn.add_controller(over_fix);
        let over_copy = gtk::EventControllerMotion::new();
        let w = Rc::downgrade(&ui);
        over_copy.connect_enter(move |_, _, _| {
            if let Some(ui) = w.upgrade() {
                ui.fix_card.set_visible(false);
            }
        });
        copy_btn.add_controller(over_copy);
        let over_ai = gtk::EventControllerMotion::new();
        let w = Rc::downgrade(&ui);
        over_ai.connect_enter(move |_, _, _| {
            if let Some(ui) = w.upgrade() {
                ui.fix_card.set_visible(false);
            }
        });
        ai_btn.add_controller(over_ai);

        let motion = gtk::EventControllerMotion::new();
        let w = Rc::downgrade(&ui);
        motion.connect_enter(move |_, _, _| {
            if let Some(ui) = w.upgrade() {
                {
                    let mut st = ui.st.borrow_mut();
                    st.hovered = true;
                    st.hide_after_busy = false;
                }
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
        ui.engine.submit(Job::WarmGrammar); // so the first Fix is instant
        let w = Rc::downgrade(&ui);
        glib::spawn_future_local(async move {
            while let Ok(mut ev) = ev_rx.recv().await {
                let Some(ui) = w.upgrade() else { break };
                // Coalesce queued Partial frames so slow/busy UI threads never lag behind tokens.
                while let Ok(next) = ev_rx.try_recv() {
                    match (&ev, &next) {
                        (
                            Event::Partial { id: id1, slot: s1, .. },
                            Event::Partial { id: id2, slot: s2, .. },
                        ) if id1 == id2 && s1 == s2 => {
                            ev = next;
                        }
                        _ => {
                            ui.on_event(ev);
                            ev = next;
                        }
                    }
                }
                ui.on_event(ev);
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
        if self.win.is_visible() && self.on_panel() && self.st.borrow().text == text {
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
            if self.win.is_visible() {
                self.hide();
            }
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
        if cmd == "write" {
            self.present_for(text, true, true);
        } else {
            self.present_for(text, true, false);
        }
    }

    fn present(self: &Rc<Self>, text: String, forced: bool) {
        self.present_for(text, forced, false);
    }

    fn present_for(self: &Rc<Self>, text: String, forced: bool, panel_only: bool) {
        let window = desktop::active_window();
        if !forced && window.as_ref().is_some_and(|w| self.cfg.is_ignored(&w.class)) {
            return;
        }
        self.cancel_hide();
        self.cancel_copy_close();
        // A fresh request id abandons any generation still in flight.
        let id = self.engine.next_id();
        {
            let mut st = self.st.borrow_mut();
            st.text = text.clone();
            st.fixed = None;
            st.bar_fixes.clear();
            st.options.clear();
            st.action = None;
            st.busy = false;
            st.hovered = false;
            st.hide_after_busy = false;
            st.check_req = id;
            st.ai_req = 0;
            st.fix_in_place = false;
            st.terminal = window.as_ref().is_some_and(|w| self.cfg.is_terminal(&w.class));
            st.target = window.map(|w| w.address).filter(|a| !a.is_empty());
        }
        self.header_mark.set_visible_child_name("idle");
        self.fix_btn.set_visible(false);
        self.fix_card.set_visible(false);
        self.copy_label.set_text("Copy");
        self.copy2_btn.set_label("Copy");
        if panel_only {
            self.stack.set_visible_child_name("panel");
            self.run(Action::Rewrite);
            self.st.borrow_mut().hide_after_busy = true;
            self.place();
            self.win.set_visible(true);
        } else {
            self.stack.set_visible_child_name("bar");
            self.place();
            self.win.set_visible(true);
            self.engine.submit(Job::Check { id, text });
            self.arm_hide(self.cfg.hide_after_ms);
        }
    }

    fn open_panel(self: &Rc<Self>) {
        self.cancel_copy_close();
        self.st.borrow_mut().hide_after_busy = false;
        self.fix_card.set_visible(false);
        self.copy2_btn.set_label("Copy");
        if !self.layer {
            let (mw, mh) = self.monitor_size(Some(&self.win));
            self.apply_panel_bounds(mw, mh, mh - 48);
        }
        self.stack.set_visible_child_name("panel");
        self.cancel_hide();
        self.run(Action::Rewrite);
    }

    fn run(self: &Rc<Self>, action: Action) {
        let id = self.engine.next_id();
        let (n, text) = {
            let mut st = self.st.borrow_mut();
            let n = crate::engine::option_count(&st.text, self.n_options.get());
            st.action = Some(action);
            st.ai_req = id;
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
        self.scroller.vadjustment().set_value(0.0);
        for o in &self.opts {
            // A lone result needs no option number or hanging indent.
            o.number.set_visible(n > 1);
            o.btn.set_visible(false);
            o.btn.set_sensitive(true);
            o.btn.remove_css_class("selected");
        }
        self.result_box.set_visible(false);
        self.opt_box.set_visible(true);
        let first = &self.opts[0];
        first.text.set_text("");
        self.header_mark.set_visible_child_name("busy");
        first.btn.set_sensitive(false);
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

    /// The text Copy and Replace act on: the picked rewrite.
    fn current_result(&self) -> Option<String> {
        let st = self.st.borrow();
        st.options.get(st.selected).cloned().flatten()
    }

    /// The window shown when Nibrift is opened from the app launcher.
    pub fn open_home(self: &Rc<Self>) {
        if self.home.borrow().is_none() {
            let window = self.build_home();
            *self.home.borrow_mut() = Some(window);
        }
        self.apply_home_bounds(None);
        self.refresh_home_models();
        if let Some(window) = self.home.borrow().as_ref() {
            window.present();
            GtkWindowExt::set_focus(window, None::<&gtk::Widget>); // no focus ring on open
        }
    }

    fn monitor_size(&self, window: Option<&gtk::ApplicationWindow>) -> (i32, i32) {
        if let Some(m) = window
            .and_then(|w| w.surface())
            .and_then(|s| s.display().monitor_at_surface(&s))
        {
            let g = m.geometry();
            return (g.width(), g.height());
        }
        if self.layer {
            if let Some(a) = desktop::pointer_anchor() {
                if let Some(m) = a.monitor {
                    return m.logical_size();
                }
            }
        }
        let fallback = self.win.surface()
            .and_then(|s| s.display().monitor_at_surface(&s))
            .or_else(|| gdk::Display::default()?.monitors().item(0)?.downcast::<gdk::Monitor>().ok());
        fallback.map_or((PANEL_W, 600), |m| {
            let g = m.geometry();
            (g.width(), g.height())
        })
    }

    fn apply_home_bounds(&self, monitor: Option<&gdk::Monitor>) {
        let Some(window) = self.home.borrow().clone() else { return };
        let (mw, mh) = match monitor {
            Some(m) => {
                let g = m.geometry();
                (g.width(), g.height())
            }
            None => self.monitor_size(Some(&window)),
        };
        let (w, view_h, model_h) = home_bounds(mw, mh);
        if !window.is_visible() {
            window.set_default_size(w, -1);
        }
        if let Some(scroll) = self.home_scroll.borrow().as_ref() {
            scroll.set_max_content_height(view_h);
        }
        if let Some(model_scroll) = self.home_model_scroll.borrow().as_ref() {
            model_scroll.set_max_content_height(model_h);
        }
    }

    fn build_home(self: &Rc<Self>) -> gtk::ApplicationWindow {
        let app = self.win.application().expect("popup belongs to the application");
        let (mw, mh) = self.monitor_size(None);
        let (default_w, view_max_h, model_max_h) = home_bounds(mw, mh);
        let window = gtk::ApplicationWindow::builder()
            .application(&app)
            .title("Nibrift")
            .default_width(default_w)
            .resizable(true)
            .hide_on_close(true) // closing the window must not stop the service
            .css_classes(["nibrift-app"])
            .build();

        let heading = settings_header();
        // Keep a draggable title area; Escape hides Settings without quitting.
        let header = gtk::WindowHandle::builder()
            .child(&heading)
            .css_classes(["settings-title"])
            .build();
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

        // How many rewrites to offer: a small 1 / 2 toggle.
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

        let model_heading = gtk::Label::builder()
            .label("AI model")
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["group-label"])
            .build();
        let add_btn = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .css_classes(["q", "soft", "compact"])
            .valign(gtk::Align::Center)
            .build();
        add_btn.update_property(&[gtk::accessible::Property::Label("Add a local GGUF model file")]);
        let w = Rc::downgrade(self);
        let win_ref = window.downgrade();
        add_btn.connect_clicked(move |_| {
            let Some(parent) = win_ref.upgrade() else { return };
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("GGUF models (*.gguf)"));
            filter.add_pattern("*.gguf");
            filter.add_pattern("*.GGUF");
            let filters = gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            let mut builder = gtk::FileDialog::builder()
                .title("Select Local AI Model")
                .modal(true)
                .filters(&filters)
                .default_filter(&filter);
            if let Some(ui) = w.upgrade() {
                let current = ui.model_path.borrow().clone();
                let dir = current
                    .parent()
                    .filter(|p| p.is_dir())
                    .map(Path::to_path_buf)
                    .or_else(|| {
                        let d = config::data_dir();
                        d.is_dir().then_some(d)
                    });
                if let Some(dir) = dir {
                    builder = builder.initial_folder(&gio::File::for_path(dir));
                }
            }
            let dialog = builder.build();
            let w = w.clone();
            let parent_ref = parent.downgrade();
            dialog.open(Some(&parent), gio::Cancellable::NONE, move |res| {
                let Ok(file) = res else { return };
                let Some(path) = file.path() else { return };
                let Some(ui) = w.upgrade() else { return };
                if !crate::llm::is_gguf(&path) {
                    gtk::AlertDialog::builder()
                        .message("Invalid GGUF model")
                        .detail("Please choose a readable .gguf model file.")
                        .build()
                        .show(parent_ref.upgrade().as_ref());
                    return;
                }
                config::add_local_model(&path);
                {
                    let mut extra = ui.extra_models.borrow_mut();
                    if !extra.iter().any(|p| models::same_path(p, &path)) {
                        extra.push(path.clone());
                    }
                }
                *ui.model_path.borrow_mut() = path.clone();
                ui.engine.submit(Job::SetModel(path));
                ui.refresh_home_models();
            });
        });
        let model_head = hbox(8);
        model_head.add_css_class("group-head");
        model_head.append(&model_heading);
        model_head.append(&add_btn);

        let model_list = rows_box();
        *self.home_model_rows.borrow_mut() = Some(model_list.clone());
        let model_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(model_max_h)
            .child(&model_list)
            .build();
        *self.home_model_scroll.borrow_mut() = Some(model_scroll.clone());
        let model_group = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).build();
        model_group.append(&model_head);
        model_group.append(&model_scroll);

        let quit = gtk::Button::builder()
            .label("Quit Nibrift")
            .css_classes(["q", "soft"])
            .halign(gtk::Align::End)
            .build();
        let a = app.clone();
        quit.connect_clicked(move |_| a.quit());
        let hint = gtk::Label::builder()
            .label("Esc to hide settings.")
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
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
        body.append(&home_group("Popup", &[home_row("Show selection popup", "Open writing tools when you select text.", &toggle)]));
        body.append(&home_group("Writing", &[home_row("Rewrite options", "Choose how many alternatives to generate.", &counts)]));
        body.append(&model_group);
        body.append(&footer);
        let viewport = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(view_max_h)
            .propagate_natural_height(true).child(&body).build();
        *self.home_scroll.borrow_mut() = Some(viewport.clone());
        window.set_child(Some(&viewport));

        let ui_ref = Rc::downgrade(self);
        window.connect_realize(move |w| {
            let Some(surface) = w.surface() else { return };
            let ui_ref = ui_ref.clone();
            surface.connect_enter_monitor(move |_, monitor| {
                if let Some(ui) = ui_ref.upgrade() {
                    ui.apply_home_bounds(Some(monitor));
                }
            });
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

    /// Rebuilds the inline list of local AI models in Settings.
    fn refresh_home_models(self: &Rc<Self>) {
        let Some(list) = self.home_model_rows.borrow().clone() else { return };
        clear(&list);
        let extra = self.extra_models.borrow().clone();
        let found = models::discover(&self.cfg, &extra);
        let current = self.model_path.borrow().clone();

        if found.is_empty() {
            let downloading = self.st.borrow().downloading;
            let dl_err = self.home_dl_error.borrow().clone();
            let dl_btn = gtk::Button::builder()
                .label(if downloading { "Downloading…" } else { "Download" })
                .css_classes(["q", "soft"])
                .valign(gtk::Align::Center)
                .sensitive(!downloading)
                .build();
            dl_btn.update_property(&[gtk::accessible::Property::Description("Download default Qwen3-0.6B model (~400 MB)")]);
            let w = Rc::downgrade(self);
            dl_btn.connect_clicked(move |_| {
                if let Some(ui) = w.upgrade() {
                    ui.start_download();
                    ui.refresh_home_models();
                }
            });
            let empty_msg = if downloading {
                "Downloading model…".to_string()
            } else if let Some(err) = dl_err.as_deref() {
                err.to_string()
            } else {
                "No local model installed".to_string()
            };
            let empty_text = gtk::Label::builder()
                .label(&empty_msg)
                .xalign(0.0)
                .hexpand(true)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .css_classes(["status"])
                .build();
            *self.home_dl_label.borrow_mut() = Some(empty_text.clone());
            let row = hbox(12);
            row.add_css_class("home-row");
            row.append(&empty_text);
            row.append(&dl_btn);
            list.append(&row);
            return;
        }
        *self.home_dl_label.borrow_mut() = None;

        for (i, m) in found.iter().enumerate() {
            let active = models::same_path(&m.path, &current);
            let mark = gtk::Box::builder().css_classes(["tick"]).valign(gtk::Align::Center).build();
            mark.append(&doodle(Glyph::Check, 12));
            let name = gtk::Label::builder()
                .label(&m.name)
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .css_classes(["model-name"])
                .build();
            let meta_text = if m.source == "Ollama" {
                format!("Ollama · {}", models::format_size(m.bytes))
            } else {
                models::format_size(m.bytes)
            };
            let meta = gtk::Label::builder()
                .label(&meta_text)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .css_classes(["status"])
                .build();
            let details = gtk::Box::new(gtk::Orientation::Vertical, 2);
            details.set_valign(gtk::Align::Center);
            details.set_hexpand(true);
            details.append(&name);
            details.append(&meta);
            let inner = hbox(10);
            inner.append(&mark);
            inner.append(&details);
            let btn = gtk::Button::builder()
                .child(&inner)
                .css_classes(["row", "model-row"])
                .build();
            btn.update_property(&[gtk::accessible::Property::Description(&m.path.to_string_lossy())]);
            if i > 0 {
                btn.add_css_class("divided");
            }
            set_class(&btn, "off", !active);
            set_class(&btn, "active-model", active);
            let path = m.path.clone();
            let w = Rc::downgrade(self);
            btn.connect_clicked(move |_| {
                let Some(ui) = w.upgrade() else { return };
                if models::same_path(&path, &ui.model_path.borrow()) {
                    return;
                }
                *ui.model_path.borrow_mut() = path.clone();
                config::save_local_model(&path);
                ui.engine.submit(Job::SetModel(path.clone()));
                ui.refresh_home_models();
            });
            list.append(&btn);
        }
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
                    self.fix_btn.set_label(&format!("Fix {n}"));
                    self.fix_btn.update_property(&[gtk::accessible::Property::Label(&format!(
                        "Apply {n} spelling/grammar fix{}",
                        if n == 1 { "" } else { "es" }
                    ))]);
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
            Event::Partial { id, slot, text } if id == ai_req => {
                if let Some(o) = self.opts.get(slot).filter(|_| !text.trim().is_empty()) {
                    if slot == 0 {
                        if o.text.text() != text {
                            o.text.set_text(&text);
                        }
                    }
                    if !o.btn.is_visible() {
                        o.btn.set_visible(true);
                    }
                }
            }
            Event::Ready { id, slot, text } if id == ai_req => {
                let Some(o) = self.opts.get(slot) else { return };
                o.text.set_text(&text);
                o.btn.set_sensitive(true);
                o.btn.set_visible(true);
                let (selected, busy, total) = {
                    let mut st = self.st.borrow_mut();
                    if let Some(place) = st.options.get_mut(slot) {
                        *place = Some(text);
                    }
                    // Move off an option that never arrived.
                    if st.options.get(st.selected).is_none_or(Option::is_none) && slot > st.selected {
                        st.selected = slot;
                    }
                    (st.selected, st.busy, st.options.len())
                };
                if busy && slot + 1 < total {
                    if let Some(next) = self.opts.get(slot + 1) {
                        if !next.btn.is_visible() {
                            next.text.set_text("");
                            next.btn.set_sensitive(false);
                            next.btn.set_visible(true);
                        }
                    }
                    self.status.set_text(&writing(slot + 1, total));
                }
                self.select(selected);
            }
            Event::Dropped { id, slot } if id == ai_req => {
                // The row stays put while another try is made; `Done` removes it
                // if nothing came of it.
                if let Some(o) = self.opts.get(slot).filter(|_| slot == 0) {
                    o.text.set_text("");
                    o.btn.set_sensitive(false);
                }
            }
            Event::Done { id } if id == ai_req => {
                self.header_mark.set_visible_child_name("idle");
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
                self.maybe_arm_hide_after_busy();
            }
            Event::Error { id, msg } if id == ai_req => {
                self.header_mark.set_visible_child_name("idle");
                let any = {
                    let mut st = self.st.borrow_mut();
                    st.busy = false;
                    for (o, text) in self.opts.iter().zip(&st.options) {
                        o.btn.set_visible(text.is_some());
                    }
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
                self.maybe_arm_hide_after_busy();
            }
            Event::ModelMissing { id } if id == ai_req => {
                self.header_mark.set_visible_child_name("idle");
                let downloading = {
                    let mut st = self.st.borrow_mut();
                    st.busy = false;
                    st.downloading
                };
                self.status.set_text("");
                if downloading {
                    self.show_message("Downloading the on-device model…", "placeholder");
                    self.download_btn.set_visible(false);
                    self.retry_btn.set_sensitive(false);
                } else {
                    self.show_message(
                        "The on-device model isn't installed yet. It's a one-time ~400 MB \
                         download; after that everything runs locally and offline.",
                        "placeholder",
                    );
                    self.download_btn.set_visible(true);
                    self.retry_btn.set_sensitive(true);
                }
                self.maybe_arm_hide_after_busy();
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

    // --------------------------------------------------------------- actions

    fn copy_and_close(self: &Rc<Self>, text: String, from_panel: bool) {
        self.cancel_copy_close();
        std::thread::spawn(move || desktop::write_clipboard(&text));
        if from_panel {
            self.copy2_btn.set_label("Copied");
        } else {
            self.copy_label.set_text("Copied");
        }
        let w = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(450), move || {
            if let Some(ui) = w.upgrade() {
                ui.st.borrow_mut().copy_close_timer = None;
                ui.hide();
            }
        });
        self.st.borrow_mut().copy_close_timer = Some(id);
    }

    /// Puts `text` on the clipboard and pastes it over the selection in the
    /// focused app, then restores whatever was on the clipboard before.
    fn replace(self: &Rc<Self>, text: String) {
        self.cancel_copy_close();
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
        if self.st.borrow().downloading {
            return;
        }
        *self.home_dl_error.borrow_mut() = None;
        self.st.borrow_mut().downloading = true;
        self.download_btn.set_visible(false);
        self.retry_btn.set_sensitive(false);
        if self.win.is_visible() && self.on_panel() {
            self.show_message("Downloading the on-device model…", "placeholder");
        }
        let (tx, rx) = async_channel::bounded::<Result<(), String>>(1);
        let (url, path) = (self.cfg.model_url.clone(), self.cfg.download_path());
        let part = download::part_path(&path);
        let dl_path = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send_blocking(download::fetch(&url, &dl_path, false));
        });

        let w = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(400), move || {
            let Some(ui) = w.upgrade() else { return glib::ControlFlow::Break };
            match rx.try_recv() {
                Ok(res) => {
                    ui.st.borrow_mut().downloading = false;
                    let on_panel = ui.win.is_visible() && ui.on_panel();
                    match res {
                        Ok(()) => {
                            *ui.home_dl_error.borrow_mut() = None;
                            config::save_local_model(&path);
                            *ui.model_path.borrow_mut() = path.clone();
                            ui.engine.submit(Job::SetModel(path.clone()));
                            ui.refresh_home_models();
                            if on_panel {
                                ui.status.set_text("Model ready");
                                if let Some(a) = ui.st.borrow().action {
                                    ui.run(a);
                                }
                            }
                        }
                        Err(e) => {
                            *ui.home_dl_error.borrow_mut() = Some(format!("Download failed: {e}"));
                            ui.refresh_home_models();
                            if on_panel {
                                ui.show_message(&format!("Download failed: {e}"), "error");
                                ui.download_btn.set_visible(true);
                                ui.retry_btn.set_sensitive(true);
                            }
                        }
                    }
                    ui.maybe_arm_hide_after_busy();
                    glib::ControlFlow::Break
                }
                Err(_) => {
                    let mb = std::fs::metadata(&part).map_or(0, |m| m.len()) / 1_000_000;
                    if ui.win.is_visible() && ui.on_panel() {
                        ui.status.set_text(&format!("{mb} MB"));
                    }
                    if let Some(lbl) = ui.home_dl_label.borrow().as_ref() {
                        if mb > 0 {
                            lbl.set_text(&format!("Downloading… {mb} MB"));
                        }
                    }
                    glib::ControlFlow::Continue
                }
            }
        });
    }

    pub fn hide(self: &Rc<Self>) {
        self.cancel_hide();
        self.cancel_copy_close();
        self.engine.next_id(); // stop any running generation
        {
            let mut st = self.st.borrow_mut();
            st.busy = false;
            st.ai_req = 0;
            st.hide_after_busy = false;
        }
        self.fix_card.set_visible(false);
        self.header_mark.set_visible_child_name("idle");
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

    fn cancel_copy_close(&self) {
        if let Some(id) = self.st.borrow_mut().copy_close_timer.take() {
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
                let keep = st.hovered || st.busy || st.downloading;
                if keep && !st.hovered {
                    st.hide_after_busy = true;
                }
                keep
            };
            if !keep {
                ui.hide();
            }
        });
        self.st.borrow_mut().hide_timer = Some(id);
    }

    fn maybe_arm_hide_after_busy(self: &Rc<Self>) {
        let should_arm = {
            let mut st = self.st.borrow_mut();
            if st.hide_after_busy && !st.hovered && !st.busy && !st.downloading {
                st.hide_after_busy = false;
                true
            } else {
                false
            }
        };
        if should_arm && self.win.is_visible() {
            let ms = if self.on_panel() { 8000 } else { self.cfg.hide_after_ms };
            self.arm_hide(ms);
        }
    }

    fn apply_panel_bounds(&self, mw: i32, mh: i32, avail_h: i32) -> i32 {
        let width = PANEL_W.min((mw - 12).max(1));
        self.panel.set_width_request(width);
        self.fix_card.set_width_request(FIX_LIST_W.min(width));
        self.scroller.set_max_content_height(result_height(mh, avail_h));
        self.fix_scroll.set_max_content_height(fix_list_height(mh, avail_h));
        width
    }

    /// Positions the popup just below the pointer (or above it near the
    /// bottom edge) on whichever monitor the pointer is on.
    fn place(&self) {
        let anchor = self.layer.then(desktop::pointer_anchor).flatten();
        let geometry = self.win.surface().and_then(|s| s.display().monitor_at_surface(&s))
            .or_else(|| gdk::Display::default()?.monitors().item(0)?.downcast::<gdk::Monitor>().ok())
            .map(|m| m.geometry());
        let (mw, mh) = anchor.as_ref().and_then(|a| a.monitor.as_ref()).map(|m| m.logical_size())
            .or_else(|| geometry.map(|g| (g.width(), g.height()))).unwrap_or((PANEL_W, 600));
        let width = self.apply_panel_bounds(mw, mh, mh - 48);
        if !self.layer { return; }
        let win = &self.win;
        for e in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
            win.set_anchor(e, false);
            win.set_margin(e, 0);
        }
        let Some(a) = anchor else {
            // No pointer position on this compositor: top-centre of the output.
            win.set_anchor(Edge::Top, true);
            win.set_margin(Edge::Top, 48.min((mh - 120).max(0)));
            return;
        };
        if let Some(m) = a.monitor.as_ref().and_then(|m| gdk_monitor(&m.name)) {
            win.set_monitor(Some(&m));
        }
        win.set_anchor(Edge::Left, true);
        win.set_margin(Edge::Left, (a.x - 10).clamp(0, (mw - width).max(0)));
        // Flip above only when space below is insufficient and there is more room above.
        let above = a.y + GAP + PANEL_H > mh && a.y > mh - a.y;
        let avail_h = if above { (a.y - GAP).max(120) } else { (mh - a.y - GAP).max(120) };
        self.apply_panel_bounds(mw, mh, avail_h);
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
        if above {
            win.set_anchor(Edge::Bottom, true);
            win.set_margin(Edge::Bottom, (mh - a.y + GAP).clamp(0, (mh - 120).max(0)));
        } else {
            win.set_anchor(Edge::Top, true);
            win.set_margin(Edge::Top, (a.y + GAP).clamp(0, (mh - 120).max(0)));
        }
    }
}

// Keep the footer reachable near an output edge, but let long paragraphs use
// more of a tall screen. Both values are GTK logical pixels.
fn result_height(screen: i32, available: i32) -> i32 {
    (screen / 2).min(540).min(available - 154).max(1)
}

fn fix_list_height(screen: i32, available: i32) -> i32 {
    (available - 92).clamp(44, 216).min((screen / 2).max(44))
}

fn home_bounds(screen_w: i32, screen_h: i32) -> (i32, i32, i32) {
    let width = (screen_w - 24).clamp(1, 404);
    let view_max_h = (screen_h - 100).max(1);
    let model_max_h = 184.min((screen_h - 260).max(88));
    (width, view_max_h, model_max_h)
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
    fn robot_eyes_have_visible_ink_at_each_scale() {
        for side in [16, 20, 24, 32] {
            let scale = f64::from(side) / 16.;
            let mut ink = gtk::cairo::ImageSurface::create(
                gtk::cairo::Format::A8, side, side,
            ).unwrap();
            let cr = gtk::cairo::Context::new(&ink).unwrap();
            cr.set_source_rgb(1., 1., 1.);
            draw_robot_eyes(&cr, 0., 0., scale, 250.);
            drop(cr);
            let stride = ink.stride() as usize;
            let width = ink.width() as usize;
            let data = ink.data().unwrap();
            for x in [4., 11.] {
                let pupil = (10. * scale) as usize * stride + (x * scale) as usize;
                let lens = (8. * scale) as usize * stride + (x * scale) as usize;
                assert_eq!(data[pupil], 0);
                assert_eq!(data[lens], 255);
            }
            assert!(data.chunks_exact(stride).all(|row| row[0] == 0 && row[width - 1] == 0));
            assert!(data[..stride].iter().chain(&data[data.len() - stride..]).all(|&alpha| alpha == 0));
        }
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn robot_eyes_shine_completes_once_and_stops_on_unmap() {
        gtk::init().unwrap();
        let mark = RobotEyesMark::new(16);
        let win = gtk::Window::builder().child(&mark.area).build();
        win.present();
        let settings = mark.area.settings();
        settings.set_gtk_enable_animations(true);
        let done = Rc::new(Cell::new(false));
        let flag = done.clone();
        mark.shine(move || flag.set(true));
        mark.shine(|| panic!("duplicate activation"));
        let until = Instant::now() + Duration::from_secs(3);
        while !done.get() && Instant::now() < until {
            glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(done.get());
        assert!(mark.tick.borrow().is_none());
        mark.shine(|| panic!("hidden animation completed"));
        win.set_visible(false);
        assert!(mark.tick.borrow().is_none());
        settings.set_gtk_enable_animations(false);
        let flag = done.clone();
        mark.shine(move || flag.set(false));
        assert!(!done.get());
        win.close();
    }

    #[test]
    #[ignore = "requires a GTK display (Broadway is sufficient)"]
    fn eye_blinks_through_streaming_until_done() {
        gtk::init().unwrap();
        let app = gtk::Application::builder().application_id("io.github.nibrift.EyeTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = Ui::new(&app, Config::default());
        let eye = ui.header_mark.child_by_name("busy").unwrap();
        eye.settings().set_gtk_enable_animations(true);
        ui.stack.set_visible_child_name("panel");
        ui.win.present();
        {
            let mut st = ui.st.borrow_mut();
            st.ai_req = 42;
            st.busy = true;
            st.options = vec![None; 2];
        }
        ui.header_mark.set_visible_child_name("busy");
        let wait_lid = |closed| {
            let ctx = glib::MainContext::default();
            let until = Instant::now() + Duration::from_secs(4);
            while eye.has_css_class("blink") != closed && Instant::now() < until {
                ctx.iteration(false);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(eye.is_mapped());
            assert_eq!(eye.has_css_class("blink"), closed);
        };
        ui.on_event(Event::Partial { id: 42, slot: 0, text: "First".into() });
        wait_lid(true);
        wait_lid(false);
        ui.on_event(Event::Ready { id: 42, slot: 0, text: "First option".into() });
        ui.on_event(Event::Done { id: 41 }); // abandoned request
        wait_lid(true);
        wait_lid(false);
        ui.on_event(Event::Ready { id: 42, slot: 1, text: "Second option".into() });
        ui.on_event(Event::Done { id: 42 });
        assert!(!eye.is_mapped());
        assert_eq!(ui.header_mark.visible_child_name().as_deref(), Some("idle"));
        ui.win.close();
    }

    #[test]
    #[ignore = "requires a GTK display (Broadway is sufficient)"]
    fn settings_header_renders_kode_mono_at_each_scale() {
        gtk::init().unwrap();
        let app = gtk::Application::builder().application_id("io.github.nibrift.SettingsHeaderTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = Ui::new(&app, Config::default());
        ui.open_home();
        let home = ui.home.borrow().clone().unwrap();
        let titlebar = home.titlebar().unwrap().downcast::<gtk::WindowHandle>().unwrap();
        let heading = titlebar.child().unwrap().downcast::<gtk::DrawingArea>().unwrap();
        assert!(heading.has_css_class("settings-wordmark"));
        assert_eq!(heading.accessible_role(), gtk::AccessibleRole::Heading);
        for (text, weight, _) in WORDMARK_RUNS {
            let mut runs = wordmark_layout(&heading, text, weight).iter();
            let run = runs.run_readonly().expect("settings wordmark has visible glyphs");
            assert_eq!(run.item().analysis().font().describe().family().as_deref(), Some("Kode Mono"));
        }
        for scale in [1, 2] {
            let mut ink = wordmark_ink(&heading, WORDMARK_WIDTH, WORDMARK_HEIGHT, scale).unwrap();
            let stride = ink.stride() as usize;
            let w = ink.width() as usize;
            let h = ink.height() as usize;
            let pixels = ink.data().unwrap();
            let rows: Vec<_> = pixels.chunks_exact(stride).collect();
            assert!(rows[0].iter().all(|&pixel| pixel == 0));
            assert!(rows[h - 1].iter().all(|&pixel| pixel == 0));
            let columns: Vec<_> = (0..w)
                .filter(|&x| rows.iter().any(|row| row[x] > 0))
                .collect();
            let (&left, &right) = (columns.first().unwrap(), columns.last().unwrap());
            assert!(right - left > 70 * scale as usize);
            assert!((left + right).abs_diff(w) <= 4 * scale as usize);
        }
        let mut ui_runs = home.create_pango_layout(Some("Popup")).iter();
        let ui_run = ui_runs.run_readonly().expect("settings UI has visible glyphs");
        assert_eq!(ui_run.item().analysis().font().describe().family().as_deref(), Some("Inter"));
        home.close();
        ui.win.close();
    }

    #[test]
    fn settings_torch_follows_motion_then_settles_and_fades() {
        let mut torch = WordmarkTorch::default();
        torch.point_at(55., 16.);
        torch.settle(); // Immediate, steady hover with GTK animations off.
        assert_eq!(torch.center, (55., 16.));
        assert_eq!(torch.brightness, TORCH_LEVEL);

        torch.point_at(90., 16.);
        assert!(torch.advance(16_000));
        assert!(torch.center.0 > 55. && torch.center.0 < 90.);
        assert!(torch.brightness > TORCH_LEVEL);
        assert!(torch.brightness <= TORCH_LEVEL + TORCH_GLINT);
        let mut active = true;
        for frame in 2..40 {
            active = torch.advance(frame * 16_000);
            if !active {
                break;
            }
        }
        assert!(!active);
        assert_eq!(torch.center, (90., 16.));
        assert_eq!(torch.brightness, TORCH_LEVEL);
        torch.cursor = None;
        assert!(torch.advance(640_000));
        assert!(torch.brightness > 0. && torch.brightness < TORCH_LEVEL);
        for frame in 41..80 {
            if !torch.advance(frame * 16_000) {
                break;
            }
        }
        assert_eq!(torch.brightness, 0.);
    }

    #[test]
    fn results_fit_short_and_tall_outputs() {
        assert_eq!(result_height(480, 240), 86);
        assert_eq!(result_height(1080, 900), 540);
        assert_eq!(result_height(720, 150), 1);
    }

    #[test]
    fn fix_list_and_home_bounds_scale_across_resolutions() {
        assert_eq!(fix_list_height(1080, 600), 216);
        assert_eq!(fix_list_height(480, 226), 134);
        assert_eq!(fix_list_height(360, 140), 48);

        assert_eq!(home_bounds(1920, 1080), (404, 980, 184));
        assert_eq!(home_bounds(853, 480), (404, 380, 184));
        assert_eq!(home_bounds(360, 380), (336, 280, 120));
    }

    #[test]
    fn snap_aligns_to_device_pixel_grid() {
        assert_eq!(snap(24.34, 1.0), 24.0);
        assert_eq!(snap(24.34, 2.0), 24.5);
    }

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

const WORDMARK_WIDTH: i32 = 160;
const WORDMARK_HEIGHT: i32 = 34;
const TORCH_LEVEL: f64 = 0.83;
const TORCH_GLINT: f64 = 0.17;

const WORDMARK_RUNS: [(&str, gtk::pango::Weight, bool); 6] = [
    ("n", gtk::pango::Weight::Bold, false),
    ("i", gtk::pango::Weight::Semibold, false),
    ("B", gtk::pango::Weight::Bold, true),
    ("ri", gtk::pango::Weight::Semibold, true),
    ("f", gtk::pango::Weight::Semibold, false),
    ("T", gtk::pango::Weight::Bold, false),
];

fn wordmark_layout(area: &gtk::DrawingArea, text: &str, weight: gtk::pango::Weight) -> gtk::pango::Layout {
    let layout = area.create_pango_layout(Some(text));
    let mut font = layout.context().font_description().expect("GTK widget has a font");
    font.set_weight(weight);
    layout.set_font_description(Some(&font));
    layout
}

fn wordmark_ink(
    area: &gtk::DrawingArea,
    width: i32,
    height: i32,
    scale: i32,
) -> Result<gtk::cairo::ImageSurface, gtk::cairo::Error> {
    use gtk::cairo::{Context, Format, ImageSurface, Matrix};
    let ink = ImageSurface::create(Format::A8, width * scale, height * scale)?;
    let scale = f64::from(scale);
    ink.set_device_scale(scale, scale);
    let cr = Context::new(&ink)?;
    cr.set_source_rgb(1., 1., 1.);

    let unit = f64::from(gtk::pango::SCALE);
    let runs = WORDMARK_RUNS.map(|(text, weight, italic)| (wordmark_layout(area, text, weight), italic));
    let advance: i32 = runs.iter().map(|(layout, _)| layout.size().0).sum();
    let last = runs.len() - 1;
    let cap = &runs[last].0;
    let cap_height = f64::from(cap.baseline() - cap.extents().0.y()) / unit;
    let baseline = snap((f64::from(height) + cap_height) / 2., scale);
    let mut x = (f64::from(width) - f64::from(advance) / unit) / 2.;
    for (index, (layout, italic)) in runs.iter().enumerate() {
        cr.save()?;
        cr.translate(snap(x, scale), baseline);
        // Kode Mono ships upright only. Slant these runs about the shared baseline.
        if *italic {
            cr.transform(Matrix::new(1., 0., -0.2126, 1., 0., 0.));
        }
        cr.move_to(0., -f64::from(layout.baseline()) / unit);
        if index == last {
            crate::fonts::layout_path(&cr, layout);
            cr.set_line_width(0.5);
            cr.set_line_join(gtk::cairo::LineJoin::Round);
            cr.stroke_preserve()?;
            cr.fill()?;
        } else {
            crate::fonts::show_layout(&cr, layout);
        }
        cr.restore()?;
        x += f64::from(layout.size().0) / unit;
    }
    Ok(ink)
}

#[derive(Default)]
struct WordmarkTorch {
    cursor: Option<(f64, f64)>,
    center: (f64, f64),
    brightness: f64,
    glint: f64,
    last_frame: Option<i64>,
}

impl WordmarkTorch {
    fn point_at(&mut self, x: f64, y: f64) {
        if let Some((old_x, old_y)) = self.cursor {
            self.glint = (self.glint + (x - old_x).hypot(y - old_y) / 42.).min(TORCH_GLINT);
        } else if self.brightness < 0.02 {
            self.center = (x, y);
        }
        self.cursor = Some((x, y));
    }

    fn settle(&mut self) {
        if let Some(cursor) = self.cursor {
            self.center = cursor;
        }
        self.brightness = if self.cursor.is_some() { TORCH_LEVEL } else { 0. };
        self.glint = 0.;
        self.last_frame = None;
    }

    fn advance(&mut self, now: i64) -> bool {
        let ms = self.last_frame.replace(now).map_or(16., |last| ((now - last) as f64 / 1000.).clamp(0., 50.));
        let mut moving = false;
        if let Some((x, y)) = self.cursor {
            let follow = 1. - (-ms / 18.).exp();
            self.center.0 += (x - self.center.0) * follow;
            self.center.1 += (y - self.center.1) * follow;
            moving = (x - self.center.0).hypot(y - self.center.1) > 0.05;
        }
        self.glint *= (-ms / 75.).exp();
        let (target, fade) = if self.cursor.is_some() { (TORCH_LEVEL + self.glint, 35.) } else { (0., 95.) };
        self.brightness += (target - self.brightness) * (1. - (-ms / fade).exp());
        let active = moving || (target - self.brightness).abs() > 0.005 || self.glint > 0.005;
        if !active {
            self.settle();
        }
        active
    }
}

/// The cursor light is masked to the wordmark ink. Only this small drawing
/// area is redrawn, using the same cached glyph mask throughout a hover.
fn settings_header() -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder()
        .content_width(WORDMARK_WIDTH)
        .content_height(WORDMARK_HEIGHT)
        .accessible_role(gtk::AccessibleRole::Heading)
        .css_classes(["settings-wordmark"])
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    area.update_property(&[gtk::accessible::Property::Label("Nibrift")]);
    let torch = Rc::new(RefCell::new(WordmarkTorch::default()));
    let painted_torch = torch.clone();
    let cache = RefCell::new(None);
    area.set_draw_func(move |area, cr, width, height| {
        if width <= 0 || height <= 0 {
            return;
        }
        let scale = area.scale_factor().max(1);
        let key = (width, height, scale, area.pango_context().serial());
        let mut cache = cache.borrow_mut();
        if !cache.as_ref().is_some_and(|(cached, _)| *cached == key) {
            let Ok(ink) = wordmark_ink(area, width, height, scale) else { return };
            *cache = Some((key, ink));
        }
        let (_, ink) = cache.as_ref().unwrap();
        let c = area.color();
        cr.set_source_rgba(c.red().into(), c.green().into(), c.blue().into(), c.alpha().into());
        let _ = cr.mask_surface(ink, 0., 0.);

        let torch = painted_torch.borrow();
        if torch.brightness > 0. {
            let (x, y) = torch.center;
            let light = gtk::cairo::RadialGradient::new(x, y, 0., x, y, 25.);
            light.add_color_stop_rgba(0., 1., 1., 1., torch.brightness);
            light.add_color_stop_rgba(0.43, 1., 1., 1., 0.66 * torch.brightness);
            light.add_color_stop_rgba(1., 1., 1., 1., 0.);
            let _ = cr.set_source(light);
            let _ = cr.mask_surface(ink, 0., 0.);
        }
    });

    let tick = Rc::new(RefCell::new(None::<gtk::TickCallbackId>));
    let update = {
        let area = area.downgrade();
        let torch = torch.clone();
        let tick = tick.clone();
        move |point| {
            let Some(area) = area.upgrade() else { return };
            if let Some((x, y)) = point {
                torch.borrow_mut().point_at(x, y);
            } else {
                torch.borrow_mut().cursor = None;
            }
            if !area.settings().is_gtk_enable_animations() {
                torch.borrow_mut().settle();
                area.queue_draw();
                return;
            }
            if tick.borrow().is_none() {
                let torch = torch.clone();
                let pending = tick.clone();
                let id = area.add_tick_callback(move |area, clock| {
                    let mut torch = torch.borrow_mut();
                    let active = if area.settings().is_gtk_enable_animations() {
                        torch.advance(clock.frame_time())
                    } else {
                        torch.settle();
                        false
                    };
                    area.queue_draw();
                    if active {
                        glib::ControlFlow::Continue
                    } else {
                        pending.borrow_mut().take();
                        glib::ControlFlow::Break
                    }
                });
                tick.replace(Some(id));
            }
        }
    };
    let motion = gtk::EventControllerMotion::new();
    let enter = update.clone();
    motion.connect_enter(move |_, x, y| enter(Some((x, y))));
    let move_torch = update.clone();
    motion.connect_motion(move |_, x, y| move_torch(Some((x, y))));
    motion.connect_leave(move |_| update(None));
    area.add_controller(motion);
    area.connect_unmap(move |_| {
        if let Some(id) = tick.borrow_mut().take() {
            id.remove();
        }
        *torch.borrow_mut() = WordmarkTorch::default();
    });
    area
}

const DARK: &str = "
@define-color nb_bg #181818;
@define-color nb_canvas #232323;
@define-color nb_selected #161616;
@define-color nb_title #ededed;
@define-color nb_fg #dedede;
@define-color nb_label #cccccc;
@define-color nb_border #404040;
@define-color nb_hover #303030;
@define-color nb_pressed #383838;
@define-color nb_surface #252525;
@define-color nb_muted #aaaaaa;
@define-color nb_disabled #858585;
@define-color nb_primary #dedede;
@define-color nb_primary_hover #eeeeee;
@define-color nb_primary_pressed #cccccc;
@define-color nb_on_primary #181818;
@define-color nb_error #ffa399;
@define-color nb_switch_off #404040;
@define-color nb_knob_off #b5b5b5;
@define-color nb_row #353535;
@define-color nb_badge #383838;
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

fn home_row(title: &str, hint: &str, value: &impl IsA<gtk::Widget>) -> gtk::Box {
    let label = gtk::Label::builder()
        .label(title)
        .xalign(0.0)
        .hexpand(true)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build();
    let row = hbox(12);
    row.add_css_class("home-row");
    let copy = gtk::Box::new(gtk::Orientation::Vertical, 2);
    copy.set_valign(gtk::Align::Center);
    copy.set_hexpand(true);
    copy.append(&label);
    copy.append(&gtk::Label::builder().label(hint).xalign(0.0).wrap(true).css_classes(["status"]).build());
    row.append(&copy);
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
    let old = label(&shown(&fix.old), "old");
    let kind = gtk::Label::builder().label(fix.kind).css_classes(["status"]).hexpand(true).xalign(1.0).build();
    let row = hbox(8);
    if tick {
        let mark = gtk::Box::builder().css_classes(["tick"]).valign(gtk::Align::Center).build();
        mark.append(&doodle(Glyph::Check, 12));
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
    if n <= 1 { String::new() } else { format!("{} / {n}", slot + 1) }
}

/// Draws the asymmetric blinking block robot eyes with bottom-aligned
/// baseline and stationary 2x2 pupil cutouts.
fn draw_robot_eyes(
    cr: &gtk::cairo::Context,
    x0: f64,
    y0: f64,
    unit: f64,
    pose_ms: f64,
) {
    let _ = cr.save();
    cr.translate(x0, y0);
    cr.scale(unit, unit);
    // Keep the block edges solid when the drawing surface uses a fractional scale.
    cr.set_antialias(gtk::cairo::Antialias::None);
    cr.set_fill_rule(gtk::cairo::FillRule::EvenOdd);
    // A tall lens and a squat one share a gaze, but the small lid lags behind.
    for (x, width, height, lag) in [(1., 5., 9., 0.), (8., 7., 6., 18.)] {
        let t: f64 = pose_ms - lag;
        let open = if t < 70. { 1. - t / 70. } else { (t - 92.) / 140. }.clamp(0., 1.);
        let eased = open * open * (3. - 2. * open);
        let lid_top = 11. - (height - 1.) * eased;
        cr.rectangle(x, lid_top, width, 12. - lid_top);
        // The lid covers the stationary pupil as it descends.
        let pupil_top = lid_top.max(9.);
        if pupil_top < 11. {
            cr.rectangle(x + 2., pupil_top, 2., 11. - pupil_top);
        }
    }
    let _ = cr.fill();
    let _ = cr.restore();
}

fn paint_robot_eyes(
    area: &gtk::DrawingArea,
    cr: &gtk::cairo::Context,
    width: i32,
    height: i32,
    pose_ms: f64,
    shine: Option<f64>,
) {
    let side = width.min(height);
    if side <= 0 {
        return;
    }
    let x0 = f64::from((width - side) / 2);
    let y0 = f64::from((height - side) / 2);
    let side = f64::from(side);
    let color = area.color();
    cr.set_source_rgba(color.red().into(), color.green().into(), color.blue().into(), color.alpha().into());
    draw_robot_eyes(cr, x0, y0, side / 16., pose_ms);
    if let Some(t) = shine {
        let x = x0 + side * (1.7 * t - 0.45);
        let light = gtk::cairo::LinearGradient::new(x, y0, x + side * 0.35, y0 + side * 0.10);
        light.add_color_stop_rgba(0., 1., 1., 1., 0.);
        light.add_color_stop_rgba(0.5, 0.97, 0.98, 1., 0.85);
        light.add_color_stop_rgba(1., 1., 1., 1., 0.);
        let _ = cr.set_source(&light);
        draw_robot_eyes(cr, x0, y0, side / 16., pose_ms);
    }
}

/// Drives the calm periodic blink cadence while `area` is mapped and stops
/// cleanly on unmap or when system animations are disabled.
fn attach_blink_loop(area: &gtk::DrawingArea, blink_ms: &Rc<Cell<f64>>) {
    let task = Rc::new(RefCell::new(None));
    let running = task.clone();
    let pose = blink_ms.clone();
    area.connect_map(move |eye| {
        pose.set(250.);
        eye.remove_css_class("blink");
        if !eye.settings().is_gtk_enable_animations() { return; }
        let weak = eye.downgrade();
        let pose = pose.clone();
        *running.borrow_mut() = Some(glib::spawn_future_local(async move {
            loop {
                // Blink independently of token arrivals, even between options.
                for ms in [1450, 2300, 200, 1850] {
                    glib::timeout_future(Duration::from_millis(ms)).await;
                    let Some(eye) = weak.upgrade() else { return };
                    if !eye.settings().is_gtk_enable_animations() { continue; }
                    let start = Instant::now();
                    loop {
                        let t = if eye.settings().is_gtk_enable_animations() {
                            start.elapsed().as_secs_f64() * 1000.
                        } else { 250. };
                        pose.set(t);
                        set_class(&eye, "blink", (70.0..92.0).contains(&t));
                        eye.queue_draw();
                        if t >= 250. { break; }
                        glib::timeout_future(Duration::from_millis(16)).await;
                    }
                }
            }
        }));
    });
    area.connect_unmap(move |eye| {
        if let Some(task) = task.borrow_mut().take() { task.abort(); }
        eye.remove_css_class("blink");
    });
}

/// Block robot eyes. A busy mark blinks until unmapped or animations are disabled.
fn robot_eyes(size: i32, accessible_label: Option<&str>, animated: bool) -> gtk::DrawingArea {
    let role = if accessible_label.is_some() {
        gtk::AccessibleRole::Img
    } else {
        gtk::AccessibleRole::Presentation
    };
    let eyes = gtk::DrawingArea::builder()
        .content_width(size)
        .content_height(size)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .accessible_role(role)
        .build();
    if let Some(label) = accessible_label {
        eyes.update_property(&[gtk::accessible::Property::Label(label)]);
    }
    let blink_ms = Rc::new(Cell::new(250.0));
    let pose = blink_ms.clone();
    eyes.set_draw_func(move |eye, cr, width, height| {
        paint_robot_eyes(eye, cr, width, height, pose.get(), None);
    });
    if animated {
        attach_blink_loop(&eyes, &blink_ms);
    }
    eyes
}

/// Swap in place so the header title and close button never shift.
fn generation_mark() -> gtk::Stack {
    let mark = gtk::Stack::builder().halign(gtk::Align::Start).valign(gtk::Align::Center)
        .transition_type(gtk::StackTransitionType::None).build();
    mark.add_named(&robot_eyes(16, None, false), Some("idle"));
    mark.add_named(&robot_eyes(16, Some("Generating rewrite"), true), Some("busy"));
    mark
}

fn hbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

fn button_with_icon(glyph: Glyph, label: &str) -> (gtk::Button, gtk::Label) {
    let row = hbox(6);
    row.append(&doodle(glyph, 16));
    let l = gtk::Label::new(Some(label));
    row.append(&l);
    (gtk::Button::builder().child(&row).css_classes(["q"]).build(), l)
}

/// One pen stroke: a start point and cubic curves ([x1, y1, x2, y2, x, y]).
struct Stroke {
    start: (f64, f64),
    curves: &'static [[f64; 6]],
}

/// The clean button icons, in a 24-unit box centred on (12, 12).
#[derive(Clone, Copy)]
enum Glyph {
    Copy,
    Close,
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
fn doodle(glyph: Glyph, size: i32) -> gtk::DrawingArea {
    let da = drawing(size);
    da.set_draw_func(move |da, cr, w, h| {
        let c = da.color();
        cr.set_source_rgba(c.red() as f64, c.green() as f64, c.blue() as f64, c.alpha() as f64);
        ink(cr, glyph.strokes(), 2.0, w.min(h) as f64 / 24.0);
    });
    da
}

fn snap(value: f64, scale: f64) -> f64 {
    (value * scale).round() / scale
}

/// A number in a small disc. A label centres the font's line box, which leaves
/// digits off-centre with many fonts, so this centres the glyph ink bounds
/// using the active Pango font description.
fn option_badge(number: usize) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder()
        .content_width(18)
        .content_height(18)
        .valign(gtk::Align::Start)
        .halign(gtk::Align::Center)
        .css_classes(["badge"])
        .build();
    let text = number.to_string();
    area.set_draw_func(move |da, cr, w, h| {
        let layout = da.create_pango_layout(Some(&text));
        let (ink, _) = layout.extents();
        let scale = gtk::pango::SCALE as f64;
        let iw = ink.width() as f64 / scale;
        let ih = ink.height() as f64 / scale;
        let ix = ink.x() as f64 / scale;
        let iy = ink.y() as f64 / scale;
        let dev_scale = f64::from(da.scale_factor().max(1));
        let c = da.color();
        cr.set_source_rgba(c.red() as f64, c.green() as f64, c.blue() as f64, c.alpha() as f64);
        cr.move_to(snap((w as f64 - iw) / 2.0 - ix, dev_scale), snap((h as f64 - ih) / 2.0 - iy, dev_scale));
        crate::fonts::show_layout(cr, &layout);
    });
    area
}

struct RobotEyesMark {
    area: gtk::DrawingArea,
    progress: Rc<Cell<Option<f64>>>,
    tick: Rc<RefCell<Option<gtk::TickCallbackId>>>,
}

impl RobotEyesMark {
    fn new(size: i32) -> Self {
        let area = drawing(size);
        let progress = Rc::new(Cell::new(None::<f64>));
        let tick = Rc::new(RefCell::new(None::<gtk::TickCallbackId>));
        let phase = progress.clone();
        area.set_draw_func(move |eye, cr, width, height| {
            paint_robot_eyes(eye, cr, width, height, 250., phase.get());
        });
        let pending = tick.clone();
        let phase = progress.clone();
        area.connect_unmap(move |_| {
            if let Some(id) = pending.borrow_mut().take() { id.remove(); }
            phase.set(None);
        });
        Self { area, progress, tick }
    }

    fn shine(&self, finished: impl Fn() + 'static) {
        if self.tick.borrow().is_some() { return; }
        if !self.area.settings().is_gtk_enable_animations() {
            finished();
            return;
        }
        let start = Cell::new(None);
        let phase = self.progress.clone();
        let pending = self.tick.clone();
        let id = self.area.add_tick_callback(move |area, clock| {
            let now = clock.frame_time();
            let from = start.get().unwrap_or(now);
            start.set(Some(from));
            let elapsed = now - from;
            if elapsed >= 130_000 {
                pending.borrow_mut().take();
                phase.set(None);
                area.queue_draw();
                finished();
                return glib::ControlFlow::Break;
            }
            phase.set(Some(elapsed as f64 / 130_000.));
            area.queue_draw();
            glib::ControlFlow::Continue
        });
        self.tick.replace(Some(id));
    }
}
