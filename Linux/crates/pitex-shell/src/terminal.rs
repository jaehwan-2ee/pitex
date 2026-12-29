//! Embedded terminal for builds without VTE (Ubuntu 22.04, Windows).
//!
//! A `gtk4::DrawingArea` rendering `terminal_core::Session`'s grid with
//! Pango. PTY output reaches the GTK thread through a coalesced
//! `idle_add_once` hop — at most one queued redraw per output burst.
//! Input goes through an `IMMulticontext` (IME/CJK work) and then
//! `terminal_core::encode_key` for the keys a terminal owns.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use gtk4::gdk;
use gtk4::glib;
use gtk4::pango;
use gtk4::prelude::*;
use libadwaita as adw;

use terminal_core::alacritty_terminal::event::WindowSize;
use terminal_core::alacritty_terminal::grid::{Dimensions, Scroll};
use terminal_core::alacritty_terminal::index::{Column, Line, Point, Side};
use terminal_core::alacritty_terminal::selection::{Selection, SelectionType};
use terminal_core::alacritty_terminal::term::cell::Flags;
use terminal_core::alacritty_terminal::term::{self, TermMode};
use terminal_core::alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use terminal_core::{encode_key, encode_mouse, encode_paste, Key, KeyModes, Modifiers, Session, SessionEvent};

const SCROLLBACK: usize = 10_000;
const BLINK_MS: u64 = 530;
/// Fallback cell metrics until the widget is realized and Pango can
/// measure the real font.
const DEFAULT_CELL: (f64, f64) = (9.0, 17.0);

/// Where wheel turns go: mouse reports to the application, arrow keys to a
/// full-screen program, or the scrollback.
#[derive(Clone, Copy, PartialEq)]
enum WheelTarget {
    Reports,
    Arrows,
    Scrollback,
}

/// Theme-dependent 16-color palette plus defaults.
#[derive(Clone, Copy)]
struct Palette {
    fg: (f64, f64, f64),
    bg: (f64, f64, f64),
    cursor: (f64, f64, f64),
    selection: (f64, f64, f64, f64),
    ansi: [(f64, f64, f64); 16],
}

fn palette(dark: bool) -> Palette {
    if dark {
        Palette {
            fg: (0.92, 0.93, 0.94),
            bg: (0.13, 0.13, 0.15),
            cursor: (0.92, 0.93, 0.94),
            selection: (0.38, 0.50, 0.71, 0.45),
            ansi: [
                (0.13, 0.13, 0.15), // black
                (0.90, 0.29, 0.32), // red
                (0.44, 0.72, 0.42), // green
                (0.85, 0.66, 0.27), // yellow
                (0.36, 0.60, 0.84), // blue
                (0.74, 0.48, 0.79), // magenta
                (0.35, 0.72, 0.75), // cyan
                (0.85, 0.87, 0.88), // white
                (0.42, 0.44, 0.47), // bright black
                (0.95, 0.45, 0.45), // bright red
                (0.57, 0.80, 0.53), // bright green
                (0.93, 0.78, 0.42), // bright yellow
                (0.51, 0.71, 0.90), // bright blue
                (0.81, 0.60, 0.85), // bright magenta
                (0.49, 0.80, 0.82), // bright cyan
                (0.97, 0.97, 0.97), // bright white
            ],
        }
    } else {
        Palette {
            fg: (0.15, 0.16, 0.18),
            bg: (0.99, 0.99, 0.99),
            cursor: (0.15, 0.16, 0.18),
            selection: (0.22, 0.50, 0.95, 0.30),
            ansi: [
                (0.15, 0.16, 0.18),
                (0.75, 0.16, 0.19),
                (0.21, 0.55, 0.24),
                (0.63, 0.46, 0.08),
                (0.11, 0.40, 0.72),
                (0.56, 0.27, 0.62),
                (0.12, 0.52, 0.56),
                (0.71, 0.72, 0.74),
                (0.45, 0.47, 0.50),
                (0.88, 0.30, 0.32),
                (0.32, 0.66, 0.35),
                (0.77, 0.58, 0.16),
                (0.24, 0.52, 0.82),
                (0.68, 0.40, 0.73),
                (0.22, 0.64, 0.68),
                (0.95, 0.95, 0.95),
            ],
        }
    }
}

fn dim(c: (f64, f64, f64), bg: (f64, f64, f64)) -> (f64, f64, f64) {
    (c.0 * 0.5 + bg.0 * 0.5, c.1 * 0.5 + bg.1 * 0.5, c.2 * 0.5 + bg.2 * 0.5)
}

/// 256-color indexed entries: palette for 0-15, 6×6×6 cube, then gray ramp.
fn indexed_rgb(i: u8, pal: &Palette) -> (f64, f64, f64) {
    match i {
        0..=15 => pal.ansi[i as usize],
        16..=231 => {
            let i = i as usize - 16;
            let level = |v: usize| [0.0, 95.0, 135.0, 175.0, 215.0, 255.0][v] / 255.0;
            (level(i / 36), level((i / 6) % 6), level(i % 6))
        }
        _ => {
            let v = (8.0 + (i as f64 - 232.0) * 10.0) / 255.0;
            (v, v, v)
        }
    }
}

struct Inner {
    session: RefCell<Session>,
    /// Self-reference so `Exited` handlers can receive `&EmbeddedTerminal`.
    me: RefCell<Weak<Inner>>,
    area: gtk4::DrawingArea,
    overlay: gtk4::Overlay,
    scrollbar: gtk4::Scrollbar,
    adjustment: gtk4::Adjustment,
    im: gtk4::IMMulticontext,
    font: RefCell<pango::FontDescription>,
    /// (cell width, cell height) in pixels.
    cell: Cell<(f64, f64)>,
    /// Shell process running — `send` falls back to an external terminal
    /// when false.
    alive: Cell<bool>,
    #[cfg(windows)]
    dialect: Cell<crate::compat::WindowsShell>,
    preedit: RefCell<String>,
    /// Cursor blink phase and active timer (armed only while focused).
    cursor_on: Cell<bool>,
    blink_source: RefCell<Option<glib::SourceId>>,
    /// This terminal's key in `WAKE_TARGETS`.
    wake_id: Cell<Option<u64>>,
    /// Anchor of the in-progress drag selection: grid point and cell half.
    sel_anchor: Cell<(Point, Side)>,
    /// Widget-relative pointer position for scroll reports, and the last
    /// reported cell so motion within one cell does not flood the PTY.
    pointer: Cell<(f64, f64)>,
    last_mouse_cell: Cell<Option<(usize, usize)>>,
    /// The last wheel target and the (x, y) lines it has not moved yet.
    wheel_remainder: Cell<(WheelTarget, f64, f64)>,
    /// Scrollbar writes re-enter via value-changed — guard the feedback.
    syncing_scroll: Cell<bool>,
    /// R15W-13: normalized working directory of a freshly spawned local shell
    /// before any command or interactive input has run, so the first `send` in
    /// that exact directory can omit a redundant `cd`.
    initial_dir: RefCell<Option<PathBuf>>,
    exited: RefCell<Vec<Box<dyn Fn(&EmbeddedTerminal) + Send>>>,
}

/// The non-VTE embedded terminal behind `compat::ShellTerminal`. Cheap to
/// clone — `connect_exited` hands clones to its listeners.
#[derive(Clone)]
pub struct EmbeddedTerminal {
    inner: Rc<Inner>,
}

impl EmbeddedTerminal {
    pub fn new() -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_focusable(true);
        area.set_hexpand(true);
        area.set_vexpand(true);
        area.set_content_width((80.0 * DEFAULT_CELL.0) as i32);
        area.set_content_height((24.0 * DEFAULT_CELL.1) as i32);

        let overlay = gtk4::Overlay::new();
        overlay.set_child(Some(&area));

        // An empty range still has to hold its page: GTK 4.24 refuses others.
        let adjustment = gtk4::Adjustment::new(0.0, 0.0, 1.0, 1.0, 4.0, 1.0);
        let scrollbar = gtk4::Scrollbar::new(gtk4::Orientation::Vertical, Some(&adjustment));
        scrollbar.set_halign(gtk4::Align::End);

        let im = gtk4::IMMulticontext::new();
        im.set_client_widget(Some(&area));
        // We render the preedit ourselves — the IME must not pop its own.
        im.set_use_preedit(true);

        let inner = Rc::new(Inner {
            session: RefCell::new(Session::new(80, 24, SCROLLBACK)),
            me: RefCell::new(Weak::new()),
            area: area.clone(),
            overlay,
            scrollbar,
            adjustment,
            im,
            font: RefCell::new(pango::FontDescription::from_string("Monospace 11")),
            cell: Cell::new(DEFAULT_CELL),
            alive: Cell::new(false),
            #[cfg(windows)]
            dialect: Cell::new(crate::compat::WindowsShell::Cmd),
            preedit: RefCell::new(String::new()),
            cursor_on: Cell::new(true),
            blink_source: RefCell::new(None),
            wake_id: Cell::new(None),
            sel_anchor: Cell::new((Point::new(Line(0), Column(0)), Side::Left)),
            pointer: Cell::new((0.0, 0.0)),
            last_mouse_cell: Cell::new(None),
            wheel_remainder: Cell::new((WheelTarget::Scrollback, 0.0, 0.0)),
            syncing_scroll: Cell::new(false),
            initial_dir: RefCell::new(None),
            exited: RefCell::new(Vec::new()),
        });
        *inner.me.borrow_mut() = Rc::downgrade(&inner);

        Self::wire_input(&inner);
        Self::wire_redraw(&inner);
        Self::wire_draw(&inner);

        Self { inner }
    }

    /// The widget embedded in the console pane: the grid plus an overlay
    /// scrollbar (attached on first scrollback so GTK doesn't snapshot an
    /// unallocated child).
    pub fn widget(&self) -> gtk4::Widget {
        self.inner.overlay.clone().upcast()
    }

    /// App status text — rendered into the grid, never sent to the shell.
    pub fn feed(&self, text: &str) {
        self.inner.session.borrow().feed(text.as_bytes());
        self.inner.area.queue_draw();
    }

    /// Ensures the embedded shell is spawned (starting it in `dir` if needed)
    /// and returns whether it is alive.
    #[allow(dead_code)]
    pub(crate) fn ensure_spawned(&self, dir: Option<&Path>) -> bool {
        if !self.inner.alive.get() {
            self.spawn_shell(dir, |_| {});
        }
        self.inner.alive.get()
    }

    /// A command line to the shell's stdin. If the shell exited or never
    /// spawned, tries respawning in `dir` first and falls back to an external
    /// terminal only if spawning fails (R6-41, R6-45).
    pub fn send(&self, command: &str, dir: Option<&Path>) {
        if !self.ensure_spawned(dir) {
            if crate::compat::run_in_external_terminal(command, dir) {
                self.feed(&format!("\r\n\u{1b}[90m→ ran in external terminal: {command}\u{1b}[0m\r\n"));
            } else {
                self.feed(&format!("\r\nNo terminal emulator found to run: {command}\r\n"));
            }
            return;
        }
        match resolve_command_in_dir(&self.inner.initial_dir, command, dir, |cmd, d| {
            self.try_command_in_dir(cmd, d)
        }) {
            Ok(line) => {
                self.inner.session.borrow().write(format!("{line}\r").into_bytes());
                self.inner.scroll_to_bottom();
            }
            Err(message) => {
                self.feed(&format!("\r\n\u{1b}[31m{message}\u{1b}[0m\r\n"));
            }
        }
    }

    #[cfg(windows)]
    pub(crate) fn running_shell(&self) -> Option<crate::compat::WindowsShell> {
        self.inner.alive.get().then(|| self.inner.dialect.get())
    }

    fn try_command_in_dir(&self, command: &str, dir: Option<&Path>) -> Result<String, &'static str> {
        #[cfg(unix)]
        {
            Ok(crate::compat::unix_command_in_dir(command, dir))
        }
        #[cfg(windows)]
        {
            crate::compat::try_windows_command_in_dir(command, dir, self.inner.dialect.get())
        }
    }
}

/// Always prefixes `cd` so a shell start-up file (`$PROFILE`, AutoRun,
/// `.bashrc`) that moved directories cannot misdirect the first command,
/// falling back to omitting `cd` ONLY when `format_dir` rejects an unquotable
/// directory on a freshly spawned shell that already started there (R15W-13).
fn resolve_command_in_dir<'a>(
    initial_dir: &RefCell<Option<PathBuf>>,
    command: &str,
    dir: Option<&'a Path>,
    format_dir: impl Fn(&str, Option<&Path>) -> Result<String, &'static str>,
) -> Result<String, &'static str> {
    let fresh = dir.is_some() && take_effective_send_dir(initial_dir, dir).is_none();
    match format_dir(command, dir) {
        Err(_) if fresh => format_dir(command, None),
        line => line,
    }
}

/// R15W-13: consumes the freshly-spawned shell's starting directory and omits
/// the redundant `cd` only when `dir` matches it. Any subsequent `send` (or a
/// different/UNC directory) keeps `dir` so reused shells still change folder
/// or refuse unsafe paths.
fn take_effective_send_dir<'a>(
    initial_dir: &RefCell<Option<PathBuf>>,
    dir: Option<&'a Path>,
) -> Option<&'a Path> {
    let fresh = initial_dir.borrow_mut().take();
    match (dir, fresh.as_deref()) {
        (Some(d), Some(initial))
            if crate::workspace_ops::strip_verbatim_prefix(d) == initial =>
        {
            None
        }
        _ => dir,
    }
}

impl EmbeddedTerminal {

    /// Spawn the shell on the PTY. Setup doesn't block, so `on_result`
    /// fires synchronously — same outcome as the VTE path's callback.
    pub fn spawn_shell(&self, dir: Option<&Path>, on_result: impl Fn(bool) + 'static) {
        let shell = self.shell();
        let dir = dir.or_else(|| crate::app_ui::LAUNCH_FOLDER.get().map(|folder| folder.as_path()));
        #[cfg(windows)]
        let unc = crate::compat::cmd_unc_directory(dir, self.inner.dialect.get());
        #[cfg(unix)]
        let unc = None::<String>;
        let (cell_w, cell_h) = self.inner.cell.get();
        // Before the first allocation there is no measured size — spawn at
        // the classic 80×24; the draw callback resizes (SIGWINCH) on show.
        let (cols, rows) = if self.inner.area.width() > 0 {
            self.inner.grid_size()
        } else {
            (80, 24)
        };
        let result = shell.and_then(|shell| self.inner.session.borrow_mut().spawn(terminal_core::SpawnOptions {
            shell: Some(shell),
            working_directory: dir.filter(|_| unc.is_none()).map(|d| d.to_path_buf()),
            env: vec![
                ("TERM".into(), "xterm-256color".into()),
                ("COLORTERM".into(), "truecolor".into()),
                ("TERM_PROGRAM".into(), "Pitex".into()),
            ],
            cols,
            rows,
            cell_width: cell_w as u16,
            cell_height: cell_h as u16,
        }));
        match result {
            Ok(()) => {
                self.inner.alive.set(true);
                #[cfg(windows)]
                let track_initial = unc.is_none()
                    && self.inner.dialect.get() != crate::compat::WindowsShell::Wsl;
                #[cfg(unix)]
                let track_initial = unc.is_none();
                *self.inner.initial_dir.borrow_mut() = if track_initial {
                    dir.map(crate::workspace_ops::strip_verbatim_prefix)
                } else {
                    None
                };
                #[cfg(windows)]
                if let Some(unc) = unc {
                    match crate::compat::try_cmd_change_directory(&unc) {
                        Ok(line) => self.inner.session.borrow().write(format!("{line}\r").into_bytes()),
                        Err(message) => self.feed(&format!("\r\n\u{1b}[31m{message}\u{1b}[0m\r\n")),
                    }
                }
                on_result(true);
            }
            Err(err) => {
                self.feed(&format!(
                    "\u{1b}[31mCouldn't spawn a shell ({err}) — interactive commands run in an external terminal.\u{1b}[0m\r\n"
                ));
                on_result(false);
            }
        }
    }

    /// `$SHELL -l` on Unix (24.04 parity); on Windows the configured shell
    /// (`customShellExecutable`, cmd.exe by default — powershell.exe if the
    /// user picks it) or `%COMSPEC%`.
    fn shell(&self) -> std::io::Result<terminal_core::Shell> {
        #[cfg(unix)]
        {
            Ok(terminal_core::default_shell())
        }
        #[cfg(windows)]
        {
            match crate::settings::Preferences::standard().string("customShellExecutable") {
                Some(prog) if !prog.trim().is_empty() => {
                    let system = std::env::var_os("SystemRoot").map(|root| Path::new(&root).join("System32"));
                    let path = std::env::var_os("PATH").unwrap_or_default();
                    let folders: Vec<_> = system.into_iter().chain(std::env::split_paths(&path)).collect();
                    let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
                    let (program, dialect) = shell_program(prog.trim(), &folders, &extensions)?;
                    self.inner.dialect.set(dialect);
                    Ok(terminal_core::Shell::new(program, Vec::new()))
                }
                _ => {
                    self.inner.dialect.set(crate::compat::windows_shell(std::env::var("COMSPEC").ok().as_deref()));
                    Ok(terminal_core::default_shell())
                }
            }
        }
    }

    /// Follows the terminal-font setting; `None` resets to the default.
    pub fn set_font(&self, font: Option<&pango::FontDescription>) {
        *self.inner.font.borrow_mut() =
            font.cloned().unwrap_or_else(|| pango::FontDescription::from_string("Monospace 11"));
        if self.inner.measure() {
            self.inner.resize_to_fit();
        }
        self.inner.area.queue_draw();
    }

    /// Shell exit → UI listeners (same shape as VTE's `child-exited`).
    pub fn connect_exited(&self, f: impl Fn(&Self) + Send + 'static) {
        self.inner.exited.borrow_mut().push(Box::new(move |t| f(t)));
    }

    // ── wiring ─────────────────────────────────────────────────────────
    // All widget-held callbacks capture `Weak<Inner>` — strong captures
    // would cycle (Inner → area → closure → Inner) and `Session::drop`,
    // which shuts the PTY down, would never run.

    fn wire_input(inner: &Rc<Inner>) {
        let keys = gtk4::EventControllerKey::new();
        keys.connect_key_pressed({
            let weak = Rc::downgrade(inner);
            move |ctl, keyval, keycode, state| {
                let Some(inner) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                inner.key_pressed(ctl, keyval, keycode, state)
            }
        });
        keys.connect_key_released({
            let weak = Rc::downgrade(inner);
            move |ctl, _keyval, _keycode, _state| {
                // IMEs consume releases too (jamo flush, compose state).
                let (Some(inner), Some(ev)) = (weak.upgrade(), ctl.current_event()) else {
                    return;
                };
                inner.im.filter_keypress(&ev);
            }
        });
        inner.area.add_controller(keys);

        inner.im.connect_commit({
            let weak = Rc::downgrade(inner);
            move |_, text| {
                let Some(inner) = weak.upgrade() else { return };
                *inner.initial_dir.borrow_mut() = None;
                inner.session.borrow().write(text.as_bytes().to_vec());
                inner.scroll_to_bottom();
                inner.area.queue_draw();
            }
        });
        inner.im.connect_preedit_changed({
            let weak = Rc::downgrade(inner);
            move |im| {
                let Some(inner) = weak.upgrade() else { return };
                *inner.preedit.borrow_mut() = im.preedit_string().0.to_string();
                inner.area.queue_draw();
            }
        });
        inner.im.connect_preedit_end({
            let weak = Rc::downgrade(inner);
            move |_| {
                let Some(inner) = weak.upgrade() else { return };
                inner.preedit.borrow_mut().clear();
                inner.area.queue_draw();
            }
        });

        let focus = gtk4::EventControllerFocus::new();
        focus.connect_enter({
            let weak = Rc::downgrade(inner);
            move |_| {
                let Some(inner) = weak.upgrade() else { return };
                inner.im.focus_in();
                inner.report_focus(true);
                inner.cursor_on.set(true);
                inner.start_blink();
                inner.area.queue_draw();
            }
        });
        focus.connect_leave({
            let weak = Rc::downgrade(inner);
            move |_| {
                let Some(inner) = weak.upgrade() else { return };
                inner.im.focus_out();
                inner.report_focus(false);
                inner.stop_blink();
                inner.area.queue_draw();
            }
        });
        inner.area.add_controller(focus);

        let click = gtk4::GestureClick::new();
        click.set_button(0);
        click.connect_pressed({
            let weak = Rc::downgrade(inner);
            move |gesture, n_press, x, y| {
                let Some(inner) = weak.upgrade() else { return };
                inner.area.grab_focus();
                inner.pointer.set((x, y));
                let button = gesture.current_button();
                if (1..=3).contains(&button)
                    && inner.report_mouse((button - 1) as u8, x, y, gesture.current_event_state(), false)
                {
                    return;
                }
                match button {
                    1 => inner.selection_pressed(n_press, x, y),
                    #[cfg(unix)]
                    2 => inner.paste_primary(),
                    #[cfg(windows)]
                    2 => inner.paste_clipboard(),
                    _ => {}
                }
            }
        });
        click.connect_released({
            let weak = Rc::downgrade(inner);
            move |gesture, _, x, y| {
                let Some(inner) = weak.upgrade() else { return };
                let button = gesture.current_button();
                if (1..=3).contains(&button) {
                    inner.report_mouse((button - 1) as u8, x, y, gesture.current_event_state(), true);
                }
            }
        });
        let drag = gtk4::GestureDrag::new();
        // Without grouping only one gesture could claim the button-1
        // sequence — click and drag must both see it.
        drag.group_with(&click);
        inner.area.add_controller(click);
        drag.connect_drag_update({
            let weak = Rc::downgrade(inner);
            move |gesture, dx, dy| {
                let (Some(inner), Some((sx, sy))) =
                    (weak.upgrade(), gesture.start_point())
                else {
                    return;
                };
                if !inner.mouse_tracking(gesture.current_event_state()) {
                    inner.selection_dragged(sx + dx, sy + dy);
                }
            }
        });
        drag.connect_drag_end({
            let weak = Rc::downgrade(inner);
            move |gesture, _, _| {
                if let Some(inner) = weak.upgrade() {
                    if !inner.mouse_tracking(gesture.current_event_state()) {
                        inner.selection_finished()
                    }
                }
            }
        });
        inner.area.add_controller(drag);

        let motion = gtk4::EventControllerMotion::new();
        motion.connect_enter({
            let weak = Rc::downgrade(inner);
            move |_, x, y| {
                if let Some(inner) = weak.upgrade() {
                    inner.pointer.set((x, y));
                    inner.last_mouse_cell.set(None);
                }
            }
        });
        motion.connect_motion({
            let weak = Rc::downgrade(inner);
            move |controller, x, y| {
                if let Some(inner) = weak.upgrade() {
                    inner.pointer.set((x, y));
                    inner.report_motion(x, y, controller.current_event_state());
                }
            }
        });
        inner.area.add_controller(motion);

        let scroll =
            gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::BOTH_AXES);
        scroll.connect_scroll({
            let weak = Rc::downgrade(inner);
            move |controller, dx, dy| {
                if let Some(inner) = weak.upgrade() {
                    inner.wheel(dx, dy, controller.current_event_state());
                }
                glib::Propagation::Stop
            }
        });
        inner.area.add_controller(scroll);

        inner.adjustment.connect_value_changed({
            let weak = Rc::downgrade(inner);
            move |adj| {
                if let Some(inner) = weak.upgrade() {
                    inner.scrollbar_moved(adj);
                }
            }
        });
    }

    /// Coalesced PTY→GTK hop: the session fires this from its reader
    /// thread; we post one `idle_add_once` (Send captures only) that
    /// handles the queued events (exit notices, clipboard and size queries)
    /// and asks for a redraw. A hidden pane is not drawn, so the events
    /// cannot wait for the draw callback.
    fn wire_redraw(inner: &Rc<Inner>) {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        inner.wake_id.set(Some(id));
        WAKE_TARGETS.with_borrow_mut(|targets| targets.insert(id, Rc::downgrade(inner)));
        let pending = Arc::new(AtomicBool::new(false));
        inner.session.borrow().set_wakeup(move || {
            if pending.swap(true, Ordering::SeqCst) {
                return;
            }
            let pending = pending.clone();
            glib::idle_add_once(move || {
                pending.store(false, Ordering::SeqCst);
                let inner = WAKE_TARGETS.with_borrow(|targets| targets.get(&id).and_then(Weak::upgrade));
                if let Some(inner) = inner {
                    inner.handle_events();
                    inner.area.queue_draw();
                }
            });
        });
    }

    /// The draw callback paints the grid.
    fn wire_draw(inner: &Rc<Inner>) {
        let weak = Rc::downgrade(inner);
        inner.area.set_draw_func(move |_area, cr, width, height| {
            let Some(inner) = weak.upgrade() else { return };
            inner.update_size(width, height);
            inner.sync_scrollbar();
            inner.paint(cr);
        });
    }
}

thread_local! {
    /// The terminals a reader thread's wake-up reaches, by id: the
    /// wake-up itself must be `Send`, so it names its terminal.
    static WAKE_TARGETS: RefCell<HashMap<u64, Weak<Inner>>> = RefCell::new(HashMap::new());
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(id) = self.blink_source.borrow_mut().take() {
            id.remove();
        }
        if let Some(id) = self.wake_id.get() {
            let _ = WAKE_TARGETS.try_with(|targets| targets.borrow_mut().remove(&id));
        }
    }
}

impl Inner {
    fn upgrade(&self) -> EmbeddedTerminal {
        EmbeddedTerminal {
            inner: self.me.borrow().upgrade().expect("Inner outlives its cells"),
        }
    }

    fn start_blink(&self) {
        if self.blink_source.borrow().is_some() {
            return;
        }
        let weak = self.me.borrow().clone();
        let id = glib::timeout_add_local(std::time::Duration::from_millis(BLINK_MS), move || {
            let Some(inner) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !inner.area.has_focus() {
                inner.blink_source.borrow_mut().take();
                if !inner.cursor_on.replace(true) {
                    inner.area.queue_draw();
                }
                return glib::ControlFlow::Break;
            }
            if inner.session.borrow().term.lock().cursor_style().blinking {
                inner.cursor_on.set(!inner.cursor_on.get());
            } else if !inner.cursor_on.get() {
                inner.cursor_on.set(true);
            } else {
                return glib::ControlFlow::Continue;
            }
            inner.area.queue_draw();
            glib::ControlFlow::Continue
        });
        *self.blink_source.borrow_mut() = Some(id);
    }

    fn stop_blink(&self) {
        if let Some(id) = self.blink_source.borrow_mut().take() {
            id.remove();
        }
        self.cursor_on.set(true);
    }

    // ── events from the emulator ───────────────────────────────────────

    fn handle_events(&self) {
        let events: Vec<SessionEvent> = self.session.borrow().drain_events().collect();
        for event in events {
            match event {
                SessionEvent::Title(_) => {}
                SessionEvent::Bell => self.area.error_bell(),
                SessionEvent::Exited(_) => {
                    self.alive.set(false);
                    *self.initial_dir.borrow_mut() = None;
                    let terminal = self.upgrade();
                    for handler in self.exited.borrow().iter() {
                        handler(&terminal);
                    }
                }
                SessionEvent::SetClipboard(ty, text) => {
                    self.clipboard(ty).set_text(&text);
                }
                SessionEvent::ClipboardQuery(ty, format) => {
                    let me = self.me.borrow().clone();
                    self.clipboard(ty).read_text_async(
                        gtk4::gio::Cancellable::NONE,
                        move |result| {
                            if let Some(inner) = me.upgrade() {
                                // Empty or unavailable clipboards still
                                // need an OSC 52 reply; waiting applications
                                // must not hang indefinitely on a query.
                                let text = result.ok().flatten().unwrap_or_default();
                                inner.session.borrow().write(format(&text).into_bytes());
                            }
                        },
                    );
                }
                SessionEvent::ColorQuery(index, format) => {
                    let rgb = self.query_rgb(index);
                    self.session.borrow().write(format(rgb).into_bytes());
                }
                SessionEvent::SizeQuery(format) => {
                    let (cols, rows) = self.grid_size();
                    let (cw, ch) = self.cell.get();
                    self.session.borrow().write(
                        format(WindowSize {
                            num_lines: rows as u16,
                            num_cols: cols as u16,
                            cell_width: cw as u16,
                            cell_height: ch as u16,
                        })
                        .into_bytes(),
                    );
                }
            }
        }
    }

    fn clipboard(&self, ty: terminal_core::ClipboardType) -> gdk::Clipboard {
        let display = self.area.display();
        match ty {
            terminal_core::ClipboardType::Clipboard => display.clipboard(),
            terminal_core::ClipboardType::Selection => {
                #[cfg(unix)]
                { display.primary_clipboard() }
                // Windows has one system clipboard and no primary
                // selection. OSC 52's selection target uses that clipboard.
                #[cfg(windows)]
                { display.clipboard() }
            }
        }
    }

    /// Current value of a palette slot for OSC 4/10/11/12 queries: the
    /// emulator's override table first, then our theme palette.
    fn query_rgb(&self, index: usize) -> Rgb {
        let session = self.session.borrow();
        let term = session.term.lock();
        let set = term.colors()[index];
        drop(term);
        drop(session);
        if let Some(rgb) = set {
            return rgb;
        }
        let pal = palette(adw::StyleManager::default().is_dark());
        let (r, g, b) = match index {
            0..=15 => pal.ansi[index],
            16..=255 => indexed_rgb(index as u8, &pal),
            256 => pal.fg,
            257 => pal.bg,
            _ => pal.cursor,
        };
        Rgb { r: (r * 255.0) as u8, g: (g * 255.0) as u8, b: (b * 255.0) as u8 }
    }

    // ── keys ───────────────────────────────────────────────────────────

    fn key_pressed(
        &self,
        ctl: &gtk4::EventControllerKey,
        keyval: gdk::Key,
        keycode: u32,
        state: gdk::ModifierType,
    ) -> glib::Propagation {
        let consumed = crate::app_ui::consumed_modifiers(ctl);
        let command = cfg!(windows) && crate::app_ui::is_command_key(state, consumed);
        if let Some(ev) = ctl.current_event().filter(|_| !command) {
            if self.im.filter_keypress(&ev) {
                return glib::Propagation::Stop;
            }
        }
        // R14W-33: strip Windows AltGr (Ctrl+Alt consumed by the layout) before
        // building terminal modifiers, and ignore unbound Super/Win chords.
        let state = crate::app_ui::without_altgr(state, consumed);
        if state.contains(gdk::ModifierType::SUPER_MASK) {
            return glib::Propagation::Proceed;
        }
        let entries = self.area.display().map_keycode(keycode).unwrap_or_default();
        let entries: Vec<_> = entries.iter().map(|(at, key)| (at.group(), at.level(), *key)).collect();
        let keyval = latin_ctrl_key(keyval, state, &entries);
        let mods = Modifiers {
            shift: state.contains(gdk::ModifierType::SHIFT_MASK),
            ctrl: state.contains(gdk::ModifierType::CONTROL_MASK),
            alt: state.contains(gdk::ModifierType::ALT_MASK),
        };
        // Terminal-local chords before encoding.
        if mods.ctrl && !mods.shift && !mods.alt
            && matches!(keyval, gdk::Key::Insert | gdk::Key::KP_Insert)
        {
            self.copy_selection();
            return glib::Propagation::Stop;
        }
        if mods.ctrl && mods.shift {
            match keyval {
                gdk::Key::C | gdk::Key::c => {
                    self.copy_selection();
                    return glib::Propagation::Stop;
                }
                gdk::Key::V | gdk::Key::v => {
                    self.paste_clipboard();
                    return glib::Propagation::Stop;
                }
                _ => {}
            }
        }
        if mods.shift && !mods.ctrl && !mods.alt {
            match keyval {
                gdk::Key::Page_Up | gdk::Key::KP_Page_Up => {
                    self.session.borrow().scroll(Scroll::PageUp);
                    self.area.queue_draw();
                    return glib::Propagation::Stop;
                }
                gdk::Key::Page_Down | gdk::Key::KP_Page_Down => {
                    self.session.borrow().scroll(Scroll::PageDown);
                    self.area.queue_draw();
                    return glib::Propagation::Stop;
                }
                gdk::Key::Insert | gdk::Key::KP_Insert => {
                    self.paste_clipboard();
                    return glib::Propagation::Stop;
                }
                gdk::Key::Home | gdk::Key::KP_Home => {
                    self.session.borrow().scroll(Scroll::Top);
                    self.area.queue_draw();
                    return glib::Propagation::Stop;
                }
                gdk::Key::End | gdk::Key::KP_End => {
                    self.scroll_to_bottom();
                    return glib::Propagation::Stop;
                }
                _ => {}
            }
        }
        if let Some(bytes) = encode_terminal_key(keyval, state, gdk::ModifierType::empty(), self.key_modes()) {
            *self.initial_dir.borrow_mut() = None;
            self.session.borrow().write(bytes);
            self.scroll_to_bottom();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    }

    fn key_modes(&self) -> KeyModes {
        let session = self.session.borrow();
        let mode = *session.term.lock().mode();
        KeyModes {
            app_cursor_keys: mode.contains(TermMode::APP_CURSOR),
            app_keypad: mode.contains(TermMode::APP_KEYPAD),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
        }
    }

    // ── application mouse / focus reports ──────────────────────────────

    fn mouse_tracking(&self, state: gdk::ModifierType) -> bool {
        !state.contains(gdk::ModifierType::SHIFT_MASK)
            && self.session.borrow().term.lock().mode().intersects(TermMode::MOUSE_MODE)
    }

    fn mouse_cell(&self, x: f64, y: f64) -> (usize, usize) {
        let (cw, ch) = self.cell.get();
        let session = self.session.borrow();
        let term = session.term.lock();
        (
            (x / cw).clamp(0.0, term.columns().saturating_sub(1) as f64) as usize,
            (y / ch).clamp(0.0, term.screen_lines().saturating_sub(1) as f64) as usize,
        )
    }

    /// Shift keeps local selection/paste/scrolling available, just as in VTE.
    /// An active protocol consumes even an unencodable legacy coordinate.
    fn report_mouse(&self, button: u8, x: f64, y: f64, state: gdk::ModifierType, released: bool) -> bool {
        if !self.mouse_tracking(state) {
            return false;
        }
        let mode = *self.session.borrow().term.lock().mode();
        let code = button
            | if state.contains(gdk::ModifierType::ALT_MASK) { 8 } else { 0 }
            | if state.contains(gdk::ModifierType::CONTROL_MASK) { 16 } else { 0 };
        let (column, row) = self.mouse_cell(x, y);
        self.last_mouse_cell.set(Some((column, row)));
        if let Some(bytes) = encode_mouse(code, column, row, released,
            mode.contains(TermMode::SGR_MOUSE), mode.contains(TermMode::UTF8_MOUSE))
        {
            self.session.borrow().write(bytes);
        }
        true
    }

    fn report_motion(&self, x: f64, y: f64, state: gdk::ModifierType) {
        let mode = *self.session.borrow().term.lock().mode();
        let button = if state.contains(gdk::ModifierType::BUTTON1_MASK) { 0 }
            else if state.contains(gdk::ModifierType::BUTTON2_MASK) { 1 }
            else if state.contains(gdk::ModifierType::BUTTON3_MASK) { 2 }
            else { 3 };
        if (mode.contains(TermMode::MOUSE_MOTION)
            || (mode.contains(TermMode::MOUSE_DRAG) && button != 3))
            && self.last_mouse_cell.get() != Some(self.mouse_cell(x, y))
        {
            self.report_mouse(button | 32, x, y, state, false);
        }
    }

    fn report_focus(&self, focused: bool) {
        if self.session.borrow().term.lock().mode().contains(TermMode::FOCUS_IN_OUT) {
            self.session.borrow().write(if focused { b"\x1b[I".to_vec() } else { b"\x1b[O".to_vec() });
        }
    }

    // ── clipboard / selection ──────────────────────────────────────────

    fn copy_selection(&self) {
        let text = self.session.borrow().term.lock().selection_to_string();
        if let Some(text) = text {
            self.area.clipboard().set_text(&text);
        }
    }

    fn paste_clipboard(&self) {
        let modes = self.key_modes();
        let me = self.me.borrow().clone();
        self.area.clipboard().read_text_async(
            gtk4::gio::Cancellable::NONE,
            move |result| {
                if let (Ok(Some(text)), Some(inner)) = (result, me.upgrade()) {
                    *inner.initial_dir.borrow_mut() = None;
                    inner.session.borrow().write(encode_paste(&text, modes));
                    inner.scroll_to_bottom();
                }
            },
        );
    }

    /// Middle-click paste (X11/Wayland primary selection).
    #[cfg(unix)]
    fn paste_primary(&self) {
        let modes = self.key_modes();
        let me = self.me.borrow().clone();
        self.area.display().primary_clipboard().read_text_async(
            gtk4::gio::Cancellable::NONE,
            move |result| {
                if let (Ok(Some(text)), Some(inner)) = (result, me.upgrade()) {
                    *inner.initial_dir.borrow_mut() = None;
                    inner.session.borrow().write(encode_paste(&text, modes));
                }
            },
        );
    }

    fn selection_pressed(&self, n_press: i32, x: f64, y: f64) {
        let (point, side) = self.cell_point(x, y);
        let session = self.session.borrow();
        let mut term = session.term.lock();
        match n_press {
            // Double/triple click: word/line selection.
            2 => term.selection = Some(Selection::new(SelectionType::Semantic, point, side)),
            3 => term.selection = Some(Selection::new(SelectionType::Lines, point, side)),
            _ => {
                // Plain click clears the selection; the drag creates it.
                term.selection = None;
                self.sel_anchor.set((point, side));
            }
        }
        drop(term);
        drop(session);
        self.area.queue_draw();
    }

    fn selection_dragged(&self, x: f64, y: f64) {
        let (point, side) = self.cell_point(x, y);
        let session = self.session.borrow();
        let mut term = session.term.lock();
        if term.selection.is_none() {
            let (anchor, anchor_side) = self.sel_anchor.get();
            term.selection = Some(Selection::new(SelectionType::Simple, anchor, anchor_side));
        }
        if let Some(selection) = term.selection.as_mut() {
            selection.update(point, side);
        }
        drop(term);
        drop(session);
        self.area.queue_draw();
    }

    /// On release the selection goes to the primary clipboard (Unix), like
    /// other terminal emulators.
    fn selection_finished(&self) {
        #[cfg(unix)]
        {
            let text = self.session.borrow().term.lock().selection_to_string();
            if let Some(text) = text {
                self.area.display().primary_clipboard().set_text(&text);
            }
        }
    }

    /// Pixel → grid point (scrollback-aware via `display_offset`) and the
    /// half of the cell the pixel is in, as a selection side. A wide
    /// character's two cells are its two halves.
    fn cell_point(&self, x: f64, y: f64) -> (Point, Side) {
        let (cw, ch) = self.cell.get();
        let session = self.session.borrow();
        let term = session.term.lock();
        let cols = term.grid().columns().max(1) as f64;
        let rows = term.grid().screen_lines().max(1) as f64;
        let offset = term.grid().display_offset();
        let col = (x / cw).clamp(0.0, cols - 1.0) as usize;
        let row = (y / ch).clamp(0.0, rows - 1.0) as usize;
        let point = term::viewport_to_point(offset, Point::new(row, Column(col)));
        let flags = term.grid()[point].flags;
        let right = if flags.contains(Flags::WIDE_CHAR) {
            false
        } else {
            flags.contains(Flags::WIDE_CHAR_SPACER) || x - col as f64 * cw > cw / 2.0
        };
        (point, if right { Side::Right } else { Side::Left })
    }

    // ── scrolling ──────────────────────────────────────────────────────

    /// A wheel click is three lines. A touchpad's fraction of a line waits
    /// until the turns add up to a whole one; turning the other way, or the
    /// wheel going elsewhere, starts the count afresh.
    fn wheel(&self, dx: f64, dy: f64, state: gdk::ModifierType) {
        let mode = *self.session.borrow().term.lock().mode();
        let target = if self.mouse_tracking(state) {
            WheelTarget::Reports
        } else if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL)
            && !state.contains(gdk::ModifierType::SHIFT_MASK)
        {
            WheelTarget::Arrows
        } else {
            WheelTarget::Scrollback
        };
        let (last, rx, ry) = self.wheel_remainder.get();
        let kept = |rest: f64, delta: f64| if last == target && rest * delta >= 0.0 { rest } else { 0.0 };
        let (lines_x, lines_y) = (kept(rx, dx) + dx * 3.0, kept(ry, dy) + dy * 3.0);
        let (whole_x, whole_y) = (lines_x.trunc(), lines_y.trunc());
        self.wheel_remainder.set((target, lines_x - whole_x, lines_y - whole_y));
        match target {
            WheelTarget::Reports => {
                let (x, y) = self.pointer.get();
                for (whole, negative, positive) in [(whole_x, 66, 67), (whole_y, 64, 65)] {
                    for _ in 0..whole.abs() as usize {
                        self.report_mouse(if whole < 0.0 { negative } else { positive }, x, y, state, false);
                    }
                }
            }
            // VTE sends arrow keys to full-screen apps instead of scrolling.
            WheelTarget::Arrows => {
                let key: &[u8] = if whole_y < 0.0 { b"\x1bOA" } else { b"\x1bOB" };
                for _ in 0..whole_y.abs() as usize {
                    self.session.borrow().write(key.to_vec());
                }
            }
            WheelTarget::Scrollback if whole_y != 0.0 => {
                self.session.borrow().term.lock().scroll_display(Scroll::Delta(-whole_y as i32));
                self.area.queue_draw();
            }
            WheelTarget::Scrollback => {}
        }
    }

    fn scrollbar_moved(&self, adj: &gtk4::Adjustment) {
        if self.syncing_scroll.get() {
            return;
        }
        let session = self.session.borrow();
        let mut term = session.term.lock();
        let history = term.grid().history_size() as f64;
        let target = (history - adj.value()) as i32;
        // A positive delta scrolls up, into the history.
        let delta = target - term.grid().display_offset() as i32;
        term.scroll_display(Scroll::Delta(delta));
        drop(term);
        drop(session);
        self.area.queue_draw();
    }

    fn scroll_to_bottom(&self) {
        self.session.borrow().term.lock().scroll_display(Scroll::Bottom);
        self.area.queue_draw();
    }

    /// Map `value = history - display_offset` (bottom = live view).
    fn sync_scrollbar(&self) {
        let session = self.session.borrow();
        let (history, rows, offset) = {
            let term = session.term.lock();
            (
                term.grid().history_size() as f64,
                term.grid().screen_lines() as f64,
                term.grid().display_offset() as f64,
            )
        };
        drop(session);
        self.syncing_scroll.set(true);
        self.adjustment.set_upper(history + rows);
        self.adjustment.set_page_size(rows);
        self.adjustment.set_value(history - offset);
        self.syncing_scroll.set(false);
        if history > 0.0 && self.scrollbar.parent().is_none() {
            self.overlay.add_overlay(&self.scrollbar);
        }
        self.scrollbar.set_visible(history > 0.0);
    }

    // ── metrics / resize ───────────────────────────────────────────────

    /// Measure the real cell: monospace advance via "M" run, height via
    /// font metrics. Returns whether the metrics changed.
    fn measure(&self) -> bool {
        if self.area.width() <= 0 {
            return false;
        }
        let font = self.font.borrow().clone();
        let layout = self.area.create_pango_layout(Some("MMMMMMMMMM"));
        layout.set_font_description(Some(&font));
        let (w, _) = layout.pixel_size();
        let metrics = self.area.create_pango_context().metrics(Some(&font), None);
        let height = (metrics.ascent() + metrics.descent()) as f64 / pango::SCALE as f64;
        let cell = ((w as f64 / 10.0).max(1.0), height.max(1.0));
        let changed = cell != self.cell.get();
        self.cell.set(cell);
        changed
    }

    /// Re-measure + resize when the allocation or font changes. Called from
    /// the draw callback so it runs on every size change.
    fn update_size(&self, width: i32, height: i32) {
        let metrics_changed = self.measure();
        let (cw, ch) = self.cell.get();
        let (cols, rows) = self.grid_size_for(width as f64, height as f64, cw, ch);
        let session = self.session.borrow();
        let (cur_cols, cur_rows) = {
            let term = session.term.lock();
            (term.grid().columns(), term.grid().screen_lines())
        };
        if metrics_changed || cols != cur_cols || rows != cur_rows {
            session.resize(cols, rows, cw as u16, ch as u16);
        }
    }

    fn resize_to_fit(&self) {
        self.update_size(self.area.width(), self.area.height());
    }

    fn grid_size(&self) -> (usize, usize) {
        let (cw, ch) = self.cell.get();
        self.grid_size_for(self.area.width() as f64, self.area.height() as f64, cw, ch)
    }

    fn grid_size_for(&self, w: f64, h: f64, cw: f64, ch: f64) -> (usize, usize) {
        ((w / cw).floor().max(2.0) as usize, (h / ch).floor().max(1.0) as usize)
    }

    // ── rendering ──────────────────────────────────────────────────────

    fn paint(&self, cr: &gtk4::cairo::Context) {
        let pal = palette(adw::StyleManager::default().is_dark());
        let session = self.session.borrow();
        let term = session.term.lock();
        let content = term.renderable_content();
        let (cw, ch) = self.cell.get();
        let offset = content.display_offset as i32;
        let cols = term.grid().columns();
        let rows = term.grid().screen_lines();

        cr.set_source_rgb(pal.bg.0, pal.bg.1, pal.bg.2);
        cr.paint().ok();

        // Group each row's cells into runs of equal style.
        struct Run {
            col_start: usize,
            span: usize,
            text: String,
            fg: (f64, f64, f64),
            bg: (f64, f64, f64),
            flags: Flags,
        }
        let mut line_runs: Vec<Vec<Run>> = (0..rows).map(|_| Vec::new()).collect();
        for indexed in content.display_iter {
            let cell = indexed.cell;
            let row = indexed.point.line.0 + offset;
            if !(0..rows as i32).contains(&row) {
                continue;
            }
            let row = row as usize;
            // Wide-char spacers are covered by the wide char's run; extend
            // the span so backgrounds/selection stay contiguous.
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                if let Some(run) = line_runs[row].last_mut() {
                    run.span += 1;
                }
                continue;
            }
            let (mut fg, mut bg) = cell_colors(cell.fg, cell.bg, cell.flags, &pal, content.colors);
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if cell.flags.contains(Flags::DIM) {
                fg = dim(fg, bg);
            }
            if cell.flags.contains(Flags::HIDDEN) {
                fg = bg;
            }
            let mut text = String::new();
            text.push(cell.c);
            if let Some(extra) = cell.zerowidth() {
                text.extend(extra.iter());
            }
            let col = indexed.point.column.0;
            // A wide character is drawn on its own, at its own cells: its
            // glyph is seldom exactly two cells wide.
            match line_runs[row].last_mut() {
                Some(run)
                    if run.fg == fg
                        && run.bg == bg
                        && run.flags == cell.flags
                        && run.col_start + run.span == col
                        && !cell.flags.contains(Flags::WIDE_CHAR) =>
                {
                    run.text.push_str(&text);
                    run.span += 1;
                }
                _ => line_runs[row].push(Run { col_start: col, span: 1, text, fg, bg, flags: cell.flags }),
            }
        }

        // Cell backgrounds.
        for (row, runs) in line_runs.iter().enumerate() {
            for run in runs {
                if run.bg != pal.bg {
                    cr.set_source_rgb(run.bg.0, run.bg.1, run.bg.2);
                    cr.rectangle(run.col_start as f64 * cw, row as f64 * ch, run.span as f64 * cw, ch);
                    cr.fill().ok();
                }
            }
        }

        // Selection overlay.
        if let Some(selection) = content.selection {
            cr.set_source_rgba(pal.selection.0, pal.selection.1, pal.selection.2, pal.selection.3);
            for row in 0..rows {
                for col in 0..cols {
                    let point = Point::new(Line(row as i32 - offset), Column(col));
                    if selection.contains(point) {
                        cr.rectangle(col as f64 * cw, row as f64 * ch, cw, ch);
                    }
                }
            }
            cr.fill().ok();
        }

        // Text runs.
        let layout = self.area.create_pango_layout(None);
        layout.set_font_description(Some(&self.font.borrow()));
        for (row, runs) in line_runs.iter().enumerate() {
            for run in runs {
                if run.text.trim().is_empty() {
                    continue;
                }
                layout.set_text(&run.text);
                let attrs = pango::AttrList::new();
                attrs.insert(pango::AttrColor::new_foreground(
                    (run.fg.0 * 65535.0) as u16,
                    (run.fg.1 * 65535.0) as u16,
                    (run.fg.2 * 65535.0) as u16,
                ));
                if run.flags.contains(Flags::BOLD) {
                    attrs.insert(pango::AttrInt::new_weight(pango::Weight::Bold));
                }
                if run.flags.contains(Flags::ITALIC) {
                    attrs.insert(pango::AttrInt::new_style(pango::Style::Italic));
                }
                if run.flags.contains(Flags::DOUBLE_UNDERLINE) {
                    attrs.insert(pango::AttrInt::new_underline(pango::Underline::Double));
                } else if run.flags.intersects(Flags::ALL_UNDERLINES) {
                    attrs.insert(pango::AttrInt::new_underline(pango::Underline::Single));
                }
                if run.flags.contains(Flags::STRIKEOUT) {
                    attrs.insert(pango::AttrInt::new_strikethrough(true));
                }
                layout.set_attributes(Some(&attrs));
                cr.move_to(run.col_start as f64 * cw, row as f64 * ch);
                pangocairo::functions::show_layout(cr, &layout);
            }
        }

        let cursor = content.cursor;
        let crow = cursor.point.line.0 + offset;

        // IME preedit at the cursor.
        let preedit = self.preedit.borrow().clone();
        if !preedit.is_empty() && (0..rows as i32).contains(&crow) {
            let x = cursor.point.column.0 as f64 * cw;
            let y = crow as f64 * ch;
            cr.set_source_rgba(pal.fg.0, pal.fg.1, pal.fg.2, 0.25);
            cr.rectangle(x, y, preedit.chars().count() as f64 * cw, ch);
            cr.fill().ok();
            layout.set_text(&preedit);
            let attrs = pango::AttrList::new();
            attrs.insert(pango::AttrInt::new_underline(pango::Underline::Single));
            attrs.insert(pango::AttrColor::new_foreground(
                (pal.fg.0 * 65535.0) as u16,
                (pal.fg.1 * 65535.0) as u16,
                (pal.fg.2 * 65535.0) as u16,
            ));
            layout.set_attributes(Some(&attrs));
            cr.move_to(x, y);
            pangocairo::functions::show_layout(cr, &layout);
            self.im.set_cursor_location(&gdk::Rectangle::new(
                x as i32,
                (y + ch) as i32,
                cw as i32,
                ch as i32,
            ));
        }

        // Cursor.
        if cursor.shape != CursorShape::Hidden
            && self.cursor_on.get()
            && (0..rows as i32).contains(&crow)
        {
            let x = cursor.point.column.0 as f64 * cw;
            let y = crow as f64 * ch;
            cr.set_source_rgb(pal.cursor.0, pal.cursor.1, pal.cursor.2);
            let shape = if self.area.has_focus() { cursor.shape } else { CursorShape::HollowBlock };
            match shape {
                CursorShape::Block => {
                    cr.set_source_rgba(pal.cursor.0, pal.cursor.1, pal.cursor.2, 0.55);
                    cr.rectangle(x, y, cw, ch);
                    cr.fill().ok();
                }
                CursorShape::Underline => {
                    cr.rectangle(x, y + ch - 2.0, cw, 2.0);
                    cr.fill().ok();
                }
                CursorShape::Beam => {
                    cr.rectangle(x, y, 2.0, ch);
                    cr.fill().ok();
                }
                CursorShape::HollowBlock | CursorShape::Hidden => {
                    cr.rectangle(x, y, cw, ch);
                    cr.set_line_width(1.0);
                    cr.stroke().ok();
                }
            }
        }
    }
}

/// Resolve a cell's fg/bg: OSC palette overrides first, then the theme
/// palette; bold selects the bright slot like VTE.
fn cell_colors(
    fg: Color,
    bg: Color,
    flags: Flags,
    pal: &Palette,
    overrides: &term::color::Colors,
) -> ((f64, f64, f64), (f64, f64, f64)) {
    (
        resolve_color(fg, pal, overrides, flags.contains(Flags::BOLD), pal.fg),
        resolve_color(bg, pal, overrides, false, pal.bg),
    )
}

fn resolve_color(
    color: Color,
    pal: &Palette,
    overrides: &term::color::Colors,
    bold: bool,
    default: (f64, f64, f64),
) -> (f64, f64, f64) {
    let rgb = |r: Rgb| (r.r as f64 / 255.0, r.g as f64 / 255.0, r.b as f64 / 255.0);
    match color {
        Color::Spec(rgb) => (rgb.r as f64 / 255.0, rgb.g as f64 / 255.0, rgb.b as f64 / 255.0),
        Color::Named(named) => {
            if let Some(c) = overrides[named] {
                return rgb(c);
            }
            let named = if bold { named.to_bright() } else { named };
            match named {
                NamedColor::Foreground | NamedColor::BrightForeground => pal.fg,
                NamedColor::Background => pal.bg,
                NamedColor::Cursor => pal.cursor,
                NamedColor::DimForeground => dim(pal.fg, pal.bg),
                // Black..BrightWhite are indices 0-15; Dim* follow the
                // named slots (259+).
                n if (n as usize) < 16 => pal.ansi[n as usize],
                n => dim(pal.ansi[n as usize - NamedColor::DimBlack as usize], pal.bg),
            }
        }
        Color::Indexed(i) => {
            if let Some(c) = overrides[i as usize] {
                return rgb(c);
            }
            let i = if bold && i < 8 { i + 8 } else { i };
            let _ = default;
            indexed_rgb(i, pal)
        }
    }
}

/// The key a Ctrl chord means. A layout such as Russian or Greek has no Latin
/// letters, so the letter on the same key in another installed layout is used;
/// without one the key stays as it is. `entries` are the key's (group, level,
/// key). A layout that does have a letter there made its character with AltGr,
/// which is no chord.
fn latin_ctrl_key(keyval: gdk::Key, state: gdk::ModifierType, entries: &[(i32, i32, gdk::Key)]) -> gdk::Key {
    if !state.contains(gdk::ModifierType::CONTROL_MASK) || !keyval.to_unicode().is_some_and(|c| !c.is_ascii()) {
        return keyval;
    }
    let mut letters = entries
        .iter()
        .filter(|(_, level, key)| *level == 0 && key.to_unicode().is_some_and(|c| c.is_ascii_alphabetic()));
    let own = entries.iter().find(|(.., key)| *key == keyval).map(|(group, ..)| *group);
    if letters.clone().any(|(group, ..)| Some(*group) == own) {
        return keyval;
    }
    letters.next().map_or(keyval, |(.., key)| *key)
}

/// Encodes a GTK key event for the PTY after stripping Windows AltGr
/// modifiers and rejecting unbound `Super`/`Win` chords (R14W-33).
fn encode_terminal_key(
    keyval: gdk::Key,
    state: gdk::ModifierType,
    consumed: gdk::ModifierType,
    modes: KeyModes,
) -> Option<Vec<u8>> {
    let state = crate::app_ui::without_altgr(state, consumed);
    if state.contains(gdk::ModifierType::SUPER_MASK) {
        return None;
    }
    let mods = Modifiers {
        shift: state.contains(gdk::ModifierType::SHIFT_MASK),
        ctrl: state.contains(gdk::ModifierType::CONTROL_MASK),
        alt: state.contains(gdk::ModifierType::ALT_MASK),
    };
    let encoded = match gdk_key(keyval) {
        Some(key) => encode_key(key, mods, modes),
        None => keyval
            .to_unicode()
            .and_then(|c| encode_key(Key::Char(c), mods, modes)),
    };
    if encoded.is_some() {
        return encoded;
    }
    // Printable text without Ctrl/Alt/Super — the IM filter already passed;
    // feed it to the shell like a text widget would.
    if !mods.ctrl && !mods.alt && !state.contains(gdk::ModifierType::SUPER_MASK) {
        if let Some(c) = keyval.to_unicode().filter(|c| !c.is_control()) {
            let mut buf = [0u8; 4];
            return Some(c.encode_utf8(&mut buf).as_bytes().to_vec());
        }
    }
    None
}

/// `gdk::Key` → portable key; `None` means "let the text path handle it".
fn gdk_key(key: gdk::Key) -> Option<Key> {
    Some(match key {
        gdk::Key::Up | gdk::Key::KP_Up => Key::Up,
        gdk::Key::Down | gdk::Key::KP_Down => Key::Down,
        gdk::Key::Left | gdk::Key::KP_Left => Key::Left,
        gdk::Key::Right | gdk::Key::KP_Right => Key::Right,
        gdk::Key::Home | gdk::Key::KP_Home => Key::Home,
        gdk::Key::End | gdk::Key::KP_End => Key::End,
        gdk::Key::KP_Begin => Key::Begin,
        gdk::Key::Page_Up | gdk::Key::KP_Page_Up => Key::PageUp,
        gdk::Key::Page_Down | gdk::Key::KP_Page_Down => Key::PageDown,
        gdk::Key::Insert | gdk::Key::KP_Insert => Key::Insert,
        gdk::Key::Delete | gdk::Key::KP_Delete => Key::Delete,
        gdk::Key::BackSpace => Key::Backspace,
        gdk::Key::Tab | gdk::Key::ISO_Left_Tab => Key::Tab,
        gdk::Key::KP_Space => Key::Keypad(' '),
        gdk::Key::KP_Tab => Key::Keypad('\t'),
        gdk::Key::KP_Separator => Key::Keypad(','),
        gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter => Key::Enter,
        gdk::Key::Escape => Key::Escape,
        gdk::Key::KP_F1 => Key::KeypadF(1),
        gdk::Key::KP_F2 => Key::KeypadF(2),
        gdk::Key::KP_F3 => Key::KeypadF(3),
        gdk::Key::KP_F4 => Key::KeypadF(4),
        gdk::Key::F1 => Key::F(1),
        gdk::Key::F2 => Key::F(2),
        gdk::Key::F3 => Key::F(3),
        gdk::Key::F4 => Key::F(4),
        gdk::Key::F5 => Key::F(5),
        gdk::Key::F6 => Key::F(6),
        gdk::Key::F7 => Key::F(7),
        gdk::Key::F8 => Key::F(8),
        gdk::Key::F9 => Key::F(9),
        gdk::Key::F10 => Key::F(10),
        gdk::Key::F11 => Key::F(11),
        gdk::Key::F12 => Key::F(12),
        _ => return None,
    })
}

#[cfg(test)]
mod scroll_range_tests {
    use super::*;

    /// One test: GTK may be initialized from one thread only per process.
    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn a_new_terminal_opens_and_ends_with_its_window() {
        gtk4::init().unwrap();
        a_new_terminal_starts_with_a_valid_scroll_range();
        a_quit_ends_the_shell_while_its_thread_runs();
    }

    /// R11W-03: the exit that follows has no thread left to wait for.
    fn a_quit_ends_the_shell_while_its_thread_runs() {
        let terminal = crate::compat::ShellTerminal::new();
        terminal.spawn_shell(None, |started| assert!(started));
        let crate::compat::ShellTerminal::Embedded(embedded) = &terminal;
        assert!(embedded.inner.session.borrow().is_spawned());
        let inner = Rc::downgrade(&embedded.inner);
        crate::app_ui::UI.with(|ui| ui.terminal.replace(Some(terminal)));
        crate::app_ui::end_terminal();
        assert!(inner.upgrade().is_none(), "something else still owns the session");
    }

    /// GTK 4.24 returns NULL from `gtk_adjustment_new` when the page is
    /// larger than the range. A debug build panics on it while the window is
    /// built; a release build keeps a NULL adjustment and a dead scrollbar.
    fn a_new_terminal_starts_with_a_valid_scroll_range() {
        let adjustment = EmbeddedTerminal::new().inner.adjustment.clone();
        assert!(
            adjustment.lower() + adjustment.page_size() <= adjustment.upper(),
            "page {} does not fit {}..{}", adjustment.page_size(), adjustment.lower(), adjustment.upper()
        );
    }
}

#[cfg(all(test, unix))]
mod hidden_terminal_tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A pane that is never drawn still learns that its shell exited, so
    /// the next command goes to an external terminal, not a dead session.
    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn a_hidden_terminal_notices_its_shell_exit() {
        gtk4::init().unwrap();
        let terminal = EmbeddedTerminal::new();
        terminal.inner.session.borrow_mut().spawn(terminal_core::SpawnOptions {
            shell: Some(terminal_core::Shell::new("/bin/sh".into(), vec!["-c".into(), "exit 0".into()])),
            working_directory: None, env: Vec::new(),
            cols: 80, rows: 24, cell_width: 9, cell_height: 17,
        }).unwrap();
        terminal.inner.alive.set(true);
        let deadline = Instant::now() + Duration::from_secs(5);
        while terminal.inner.alive.get() {
            while glib::MainContext::default().pending() { glib::MainContext::default().iteration(false); }
            assert!(Instant::now() < deadline, "the exit of a hidden terminal's shell was never handled");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(all(test, unix))]
mod application_input_tests {
    use super::*;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    fn ctrl_letters_reach_the_pty_from_a_cyrillic_layout() {
        // The C and V keys of every layout. setxkbmap comes with Xvfb.
        const C: u32 = 54;
        const V: u32 = 55;
        let layout = |name: &str, c: gdk::Key| {
            assert!(std::process::Command::new("setxkbmap").args(["-layout", name]).status().unwrap().success());
            let display = gdk::Display::default().unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !display.map_keycode(C).is_some_and(|keys| keys.iter().any(|(at, key)| at.group() == 0 && *key == c)) {
                assert!(Instant::now() < deadline, "the layout {name} never arrived");
                while glib::MainContext::default().pending() { glib::MainContext::default().iteration(false); }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        layout("ru,us", gdk::Key::Cyrillic_es);
        let capture = std::env::temp_dir().join(format!("pitex-terminal-layout-{}", crate::model::uuid_v4()));
        let terminal = EmbeddedTerminal::new();
        let inner = &terminal.inner;
        inner.session.borrow_mut().spawn(terminal_core::SpawnOptions {
            shell: Some(terminal_core::Shell::new("/bin/bash".into(), vec!["-c".into(),
                format!("stty raw -echo; printf ready; cat > '{}'", capture.display())])),
            working_directory: None, env: Vec::new(),
            cols: 80, rows: 24, cell_width: 9, cell_height: 17,
        }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !capture.exists() {
            assert!(Instant::now() < deadline, "the program did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
        let controller = gtk4::EventControllerKey::new();
        let (ctrl, shift) = (gdk::ModifierType::CONTROL_MASK, gdk::ModifierType::SHIFT_MASK);
        assert_eq!(inner.key_pressed(&controller, gdk::Key::Cyrillic_es, C, ctrl), glib::Propagation::Stop);
        inner.key_pressed(&controller, gdk::Key::Cyrillic_es, C, gdk::ModifierType::empty());
        // Copy and paste are the terminal's own chords.
        inner.session.borrow().feed(b"\x1b[2J\x1b[Hword");
        inner.selection_pressed(2, 0.0, 0.0);
        assert_eq!(inner.key_pressed(&controller, gdk::Key::Cyrillic_ES, C, ctrl | shift), glib::Propagation::Stop);
        assert_eq!(inner.key_pressed(&controller, gdk::Key::Cyrillic_EM, V, ctrl | shift), glib::Propagation::Stop);
        let expected = "\x03сword".as_bytes();
        while std::fs::read(&capture).unwrap() != expected {
            while glib::MainContext::default().pending() { glib::MainContext::default().iteration(false); }
            assert!(Instant::now() < deadline, "the program read {:?}", String::from_utf8_lossy(&std::fs::read(&capture).unwrap()));
            std::thread::sleep(Duration::from_millis(5));
        }
        // No Latin layout: nothing to send, and the key is left alone.
        layout("ru", gdk::Key::Cyrillic_es);
        assert_eq!(inner.key_pressed(&controller, gdk::Key::Cyrillic_es, C, ctrl), glib::Propagation::Proceed);
        layout("us", gdk::Key::c);
        let _ = std::fs::remove_file(&capture);
    }

    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn application_mouse_focus_and_shift_selection_reach_the_pty() {
        gtk4::init().unwrap();
        ctrl_letters_reach_the_pty_from_a_cyrillic_layout();
        let root = std::env::temp_dir().join(format!("pitex-terminal-input-{}-{}",
            std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&root).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
        }
        let _cleanup = Cleanup(root.clone());
        let capture = root.join("input");
        let terminal = EmbeddedTerminal::new();
        assert!(terminal.inner.blink_source.borrow().is_none(), "unfocused terminal must not arm a blink timer");
        terminal.inner.start_blink();
        assert!(terminal.inner.blink_source.borrow().is_some());
        terminal.inner.stop_blink();
        assert!(terminal.inner.blink_source.borrow().is_none());
        assert!(terminal.inner.cursor_on.get());
        terminal.inner.session.borrow_mut().spawn(terminal_core::SpawnOptions {
            shell: Some(terminal_core::Shell::new("/bin/bash".into(), vec!["-c".into(),
                format!("stty raw -echo; printf '\\033[?1000h\\033[?1006h\\033[?1004h'; cat > '{}'", capture.display())])),
            working_directory: Some(root.clone()), env: Vec::new(),
            cols: 80, rows: 24, cell_width: 9, cell_height: 17,
        }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !capture.exists() || !terminal.inner.mouse_tracking(gdk::ModifierType::empty()) {
            assert!(Instant::now() < deadline, "PTY child did not enable mouse reporting");
            std::thread::sleep(Duration::from_millis(5));
        }
        let inner = &terminal.inner;
        let none = gdk::ModifierType::empty();
        let shift = gdk::ModifierType::SHIFT_MASK;
        inner.report_focus(false);
        inner.report_focus(true);
        assert!(inner.report_mouse(0, 36.0, 34.0, none, false));
        assert!(inner.report_mouse(0, 36.0, 34.0, none, true));
        inner.report_motion(54.0, 51.0, gdk::ModifierType::BUTTON1_MASK);
        assert!(!inner.report_mouse(0, 36.0, 34.0, shift, false));
        inner.selection_pressed(1, 0.0, 0.0);
        inner.selection_dragged(36.0, 0.0);
        assert!(inner.session.borrow().term.lock().selection.is_some());
        inner.pointer.set((36.0, 34.0));
        inner.wheel(0.0, -1.0, none);
        inner.report_mouse(2, 36.0, 34.0,
            gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK, false);
        inner.session.borrow().feed(b"\x1b[?1000l\x1b[?1002h");
        inner.report_motion(54.0, 51.0, none); // Drag mode requires a held button.
        inner.report_motion(54.0, 51.0, gdk::ModifierType::BUTTON1_MASK);
        inner.report_motion(55.0, 52.0, gdk::ModifierType::BUTTON1_MASK); // Same cell.
        inner.session.borrow().feed(b"\x1b[?1002l\x1b[?1003h");
        inner.report_motion(63.0, 51.0, none);
        inner.session.borrow().feed(b"\x1b[?1004l\x1b[?1003l");
        inner.report_focus(false);
        assert!(!inner.report_mouse(0, 36.0, 34.0, none, false));
        let controller = gtk4::EventControllerKey::new();
        inner.session.borrow().feed(b"\x1b=\x1b[?1l");
        for key in [gdk::Key::KP_Begin, gdk::Key::KP_F1, gdk::Key::KP_F2,
            gdk::Key::KP_F3, gdk::Key::KP_F4, gdk::Key::KP_Space,
            gdk::Key::KP_Tab, gdk::Key::KP_Separator, gdk::Key::KP_Enter]
        {
            assert_eq!(inner.key_pressed(&controller, key, 0, none), glib::Propagation::Stop);
        }
        inner.session.borrow().feed(b"\x1b>\x1b[?1h");
        for key in [gdk::Key::KP_Begin, gdk::Key::KP_Space, gdk::Key::KP_Tab,
            gdk::Key::KP_Separator, gdk::Key::KP_Enter]
        {
            assert_eq!(inner.key_pressed(&controller, key, 0, none), glib::Propagation::Stop);
        }
        let expected = b"\x1b[O\x1b[I\x1b[<0;5;3M\x1b[<0;5;3m\x1b[<64;5;3M\x1b[<64;5;3M\x1b[<64;5;3M\x1b[<26;5;3M\x1b[<32;7;4M\x1b[<35;8;4M\x1b[E\x1bOP\x1bOQ\x1bOR\x1bOS\x1bO \x1bOI\x1bOl\r\x1bOE \t,\r";
        while std::fs::read(&capture).unwrap() != expected {
            assert!(Instant::now() < deadline, "Unexpected PTY input: {:?}", std::fs::read(&capture).unwrap());
            std::thread::sleep(Duration::from_millis(5));
        }
        // Local navigation/copy must not send application key sequences.
        for _ in 0..40 { inner.session.borrow().feed(b"history\r\n"); }
        assert_eq!(inner.key_pressed(&controller, gdk::Key::Home, 0, shift), glib::Propagation::Stop);
        {
            let session = inner.session.borrow();
            let term = session.term.lock();
            assert!(term.grid().history_size() > 0);
            assert_eq!(term.grid().display_offset(), term.grid().history_size());
        }
        assert_eq!(inner.key_pressed(&controller, gdk::Key::End, 0, shift), glib::Propagation::Stop);
        assert_eq!(inner.session.borrow().term.lock().grid().display_offset(), 0);
        inner.session.borrow().feed(b"\x1b[2J\x1b[Hcopy-me");
        inner.selection_pressed(2, 0.0, 0.0);
        let selection = inner.session.borrow().term.lock().selection_to_string().unwrap();
        assert_eq!(selection, "copy-me");
        assert_eq!(inner.key_pressed(&controller, gdk::Key::Insert, 0, gdk::ModifierType::CONTROL_MASK),
            glib::Propagation::Stop);
        assert_eq!(inner.key_pressed(&controller, gdk::Key::Insert, 0, shift), glib::Propagation::Stop);
        let deadline = Instant::now() + Duration::from_secs(5);
        let expected = [expected.as_slice(), b"copy-me"].concat();
        while std::fs::read(&capture).unwrap() != expected {
            while glib::MainContext::default().pending() { glib::MainContext::default().iteration(false); }
            assert!(Instant::now() < deadline, "Clipboard copy/paste did not reach PTY: {:?}", std::fs::read(&capture).unwrap());
            std::thread::sleep(Duration::from_millis(5));
        }
        inner.area.clipboard().set_text("한글\r\nsecond\nthird");
        inner.session.borrow().feed(b"\x1b[?2004h");
        assert_eq!(inner.key_pressed(&controller, gdk::Key::Insert, 0, shift), glib::Propagation::Stop);
        let expected = [expected, "\x1b[200~한글\rsecond\rthird\x1b[201~".as_bytes().to_vec()].concat();
        while std::fs::read(&capture).unwrap() != expected {
            while glib::MainContext::default().pending() { glib::MainContext::default().iteration(false); }
            assert!(Instant::now() < deadline, "Bracketed CRLF paste did not reach PTY: {:?}", std::fs::read(&capture).unwrap());
            std::thread::sleep(Duration::from_millis(5));
        }
        // TUI applications query the same extended palette we draw. Cube
        // and grayscale entries must not fall back to the cursor color.
        inner.session.borrow().feed(b"\x1b]4;16;?\x07\x1b]4;231;?\x07\x1b]4;232;?\x07\x1b]4;255;?\x07");
        inner.handle_events();
        let expected = [expected, b"\x1b]4;16;rgb:0000/0000/0000\x07\x1b]4;231;rgb:ffff/ffff/ffff\x07\x1b]4;232;rgb:0808/0808/0808\x07\x1b]4;255;rgb:eeee/eeee/eeee\x07".to_vec()].concat();
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::fs::read(&capture).unwrap() != expected {
            assert!(Instant::now() < deadline, "Extended palette replies did not reach PTY: {:?}", std::fs::read(&capture).unwrap());
            std::thread::sleep(Duration::from_millis(5));
        }
        inner.session.borrow().feed(b"\x1b]4;16;rgb:12/34/56\x07\x1b]4;16;?\x07");
        inner.handle_events();
        let expected = [expected, b"\x1b]4;16;rgb:1212/3434/5656\x07".to_vec()].concat();
        while std::fs::read(&capture).unwrap() != expected {
            assert!(Instant::now() < deadline, "Palette override reply did not reach PTY: {:?}", std::fs::read(&capture).unwrap());
            std::thread::sleep(Duration::from_millis(5));
        }
        eprintln!("PASS terminal mouse/focus/keypad, scroll/copy, UTF-8 CRLF paste and extended palette queries through GTK/PTY");
    }
}

#[cfg(all(test, unix))]
mod pointer_and_wide_text_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn screen(inner: &Inner, text: &str) {
        inner.session.borrow().feed(format!("\x1b[2J\x1b[H{text}").as_bytes());
    }

    fn offset(inner: &Inner) -> usize {
        inner.session.borrow().term.lock().grid().display_offset()
    }

    /// Presses at `from` and drags to `to`, both (column, row) in cells.
    fn drag(inner: &Inner, from: (f64, f64), to: (f64, f64)) -> Option<String> {
        let (cw, ch) = inner.cell.get();
        inner.selection_pressed(1, from.0 * cw, from.1 * ch);
        inner.selection_dragged(to.0 * cw, to.1 * ch);
        inner.session.borrow().term.lock().selection_to_string()
    }

    /// One test: GTK may be initialized from one thread only per process.
    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn selection_scrolling_and_wide_text_follow_the_pointer_and_the_cells() {
        adw::init().unwrap();
        a_drag_selects_the_cell_halves_it_crosses();
        the_scrollbar_and_the_wheel_move_the_view_their_way();
        a_smooth_scroll_keeps_its_fraction_until_it_makes_a_line();
        text_after_wide_characters_is_drawn_in_its_own_cells();
        dim_text_is_fainter_and_only_bold_text_is_bold();
    }

    fn a_drag_selects_the_cell_halves_it_crosses() {
        let terminal = EmbeddedTerminal::new();
        let inner = &terminal.inner;
        screen(inner, "hello world\r\nsecond line");
        assert_eq!(drag(inner, (0.25, 0.5), (4.75, 0.5)).as_deref(), Some("hello"));
        assert_eq!(drag(inner, (0.75, 0.5), (4.75, 0.5)).as_deref(), Some("ello"));
        assert_eq!(drag(inner, (4.75, 0.5), (0.25, 0.5)).as_deref(), Some("hello"));
        assert_eq!(drag(inner, (4.25, 0.5), (0.25, 0.5)).as_deref(), Some("hell"));
        assert_eq!(drag(inner, (6.25, 0.5), (10.75, 0.5)).as_deref(), Some("world"));
        assert_eq!(drag(inner, (0.25, 0.5), (0.75, 0.5)).as_deref(), Some("h"));
        assert_eq!(drag(inner, (0.25, 0.5), (0.4, 0.5)), None);
        assert_eq!(drag(inner, (6.25, 0.5), (5.75, 1.5)).as_deref(), Some("world\nsecond"));
        let (cw, ch) = inner.cell.get();
        inner.selection_pressed(2, 7.5 * cw, 0.5 * ch);
        assert_eq!(inner.session.borrow().term.lock().selection_to_string().as_deref(), Some("world"));
        inner.selection_pressed(3, 7.5 * cw, 0.5 * ch);
        let line = inner.session.borrow().term.lock().selection_to_string().unwrap();
        assert_eq!(line.trim_end(), "hello world");
        // A wide character's two cells are its two halves.
        screen(inner, "한글X");
        assert_eq!(drag(inner, (0.25, 0.5), (4.75, 0.5)).as_deref(), Some("한글X"));
        assert_eq!(drag(inner, (0.75, 0.5), (4.75, 0.5)).as_deref(), Some("한글X"));
        assert_eq!(drag(inner, (1.25, 0.5), (4.75, 0.5)).as_deref(), Some("글X"));
        assert_eq!(drag(inner, (0.25, 0.5), (2.75, 0.5)).as_deref(), Some("한"));
        assert_eq!(drag(inner, (0.25, 0.5), (3.25, 0.5)).as_deref(), Some("한글"));
    }

    fn the_scrollbar_and_the_wheel_move_the_view_their_way() {
        let terminal = EmbeddedTerminal::new();
        let inner = &terminal.inner;
        for i in 0..124 {
            inner.session.borrow().feed(format!("line {i}\r\n").as_bytes());
        }
        inner.sync_scrollbar();
        let history = inner.adjustment.upper() - inner.adjustment.page_size();
        assert!(history > 60.0, "{history}");
        inner.adjustment.set_value(history - 40.0);
        assert_eq!(offset(inner), 40, "dragged up 40 lines");
        inner.adjustment.set_value(history - 10.0);
        assert_eq!(offset(inner), 10, "dragged back down to 10 lines up");
        inner.wheel(0.0, -1.0, gdk::ModifierType::empty());
        assert_eq!(offset(inner), 13, "a wheel click is three lines");
        inner.sync_scrollbar();
        assert_eq!(inner.adjustment.value(), history - 13.0);
        inner.adjustment.set_value(history);
        assert_eq!(offset(inner), 0, "dragged to the bottom");
        for i in 0..5 {
            inner.session.borrow().feed(format!("more {i}\r\n").as_bytes());
        }
        inner.sync_scrollbar();
        assert_eq!(offset(inner), 0);
        assert_eq!(inner.adjustment.value(), inner.adjustment.upper() - inner.adjustment.page_size(), "stays at the bottom");
    }

    fn a_smooth_scroll_keeps_its_fraction_until_it_makes_a_line() {
        let terminal = EmbeddedTerminal::new();
        let inner = &terminal.inner;
        let none = gdk::ModifierType::empty();
        for i in 0..124 {
            inner.session.borrow().feed(format!("line {i}\r\n").as_bytes());
        }
        // A quarter of a click is three quarters of a line.
        for _ in 0..12 {
            inner.wheel(0.0, -0.25, none);
        }
        assert_eq!(offset(inner), 9);
        // Turning the other way drops what was left over.
        inner.wheel(0.0, -0.25, none);
        inner.wheel(0.0, 0.25, none);
        assert_eq!(offset(inner), 9);
        inner.wheel(0.0, 0.25, none);
        assert_eq!(offset(inner), 8);
        // A full-screen program gets one arrow key per line.
        let root = std::env::temp_dir().join(format!("pitex-terminal-wheel-{}", crate::model::uuid_v4()));
        std::fs::create_dir(&root).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
        }
        let _cleanup = Cleanup(root.clone());
        let capture = root.join("input");
        let pager = EmbeddedTerminal::new();
        pager.inner.session.borrow_mut().spawn(terminal_core::SpawnOptions {
            shell: Some(terminal_core::Shell::new("/bin/bash".into(), vec!["-c".into(),
                format!("stty raw -echo; printf '\\033[?1049h'; cat > '{}'", capture.display())])),
            working_directory: Some(root.clone()), env: Vec::new(),
            cols: 80, rows: 24, cell_width: 9, cell_height: 17,
        }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !capture.exists() || !pager.inner.session.borrow().term.lock().mode().contains(TermMode::ALT_SCREEN) {
            assert!(Instant::now() < deadline, "the program did not switch to the alternate screen");
            std::thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..4 {
            pager.inner.wheel(0.0, 0.25, none);
        }
        pager.inner.wheel(0.0, -1.0, none);
        let expected = b"\x1bOB\x1bOB\x1bOB\x1bOA\x1bOA\x1bOA";
        while std::fs::read(&capture).unwrap() != expected {
            assert!(Instant::now() < deadline, "arrow keys: {:?}", String::from_utf8_lossy(&std::fs::read(&capture).unwrap()));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Paints `text` and returns, per cell column of row 0, whether any of
    /// its pixels differs from the background. Two columns more are painted:
    /// the cursor's, and an empty one the background is read from.
    fn inked_columns(inner: &Inner, text: &str, columns: usize) -> Vec<bool> {
        screen(inner, text);
        let (cw, ch) = inner.cell.get();
        let width = ((columns + 2) as f64 * cw).ceil() as i32;
        let mut surface = gtk4::cairo::ImageSurface::create(gtk4::cairo::Format::ARgb32, width, ch.ceil() as i32).unwrap();
        let cr = gtk4::cairo::Context::new(&surface).unwrap();
        inner.paint(&cr);
        drop(cr);
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        let pixel = |x: usize, y: usize| &data[y * stride + x * 4..y * stride + x * 4 + 4];
        let background = pixel(width as usize - 1, 0).to_vec();
        (0..columns)
            .map(|column| {
                let xs = (column as f64 * cw).ceil() as usize..((column + 1) as f64 * cw).floor() as usize;
                xs.into_iter().any(|x| (0..ch as usize).any(|y| pixel(x, y) != background.as_slice()))
            })
            .collect()
    }

    fn text_after_wide_characters_is_drawn_in_its_own_cells() {
        let window = gtk4::Window::new();
        let terminal = EmbeddedTerminal::new();
        window.set_child(Some(&terminal.widget()));
        window.set_default_size(900, 400);
        window.present();
        let inner = &terminal.inner;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !inner.measure() && inner.area.width() <= 0 {
            assert!(Instant::now() < deadline, "the terminal was never laid out");
            glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(3));
        }
        // Six wide characters fill columns 0-11, X column 12.
        let inked = inked_columns(inner, "한글폴더이름X", 13);
        let empty: Vec<usize> = (0..13).filter(|&column| !inked[column]).collect();
        let wide_cells_without_ink: Vec<usize> = (0..6).filter(|k| !inked[2 * k] && !inked[2 * k + 1]).collect();
        assert!(wide_cells_without_ink.is_empty() && inked[12], "columns left blank: {empty:?}");
        // Plain text still lands in its cells.
        let inked = inked_columns(inner, "abcdefghijkl", 12);
        assert!(inked.iter().all(|&ink| ink), "{inked:?}");
        window.close();
    }

    fn dim_text_is_fainter_and_only_bold_text_is_bold() {
        let terminal = EmbeddedTerminal::new();
        let inner = &terminal.inner;
        let (cw, ch) = inner.cell.get();
        // How far the pixels of ten letters are from their own background.
        let ink = |style: &str| -> u64 {
            screen(inner, &format!("\x1b[?25l\x1b[{style}mNNNNNNNNNN \x1b[0m"));
            let mut surface = gtk4::cairo::ImageSurface::create(gtk4::cairo::Format::ARgb32, (cw * 11.0) as i32, ch as i32).unwrap();
            let cr = gtk4::cairo::Context::new(&surface).unwrap();
            inner.paint(&cr);
            drop(cr);
            let stride = surface.stride() as usize;
            let data = surface.data().unwrap();
            let background = i64::from(data[(cw * 10.5) as usize * 4]);
            (0..ch as usize)
                .flat_map(|y| (0..(cw * 10.0) as usize).map(move |x| y * stride + x * 4))
                .map(|at| (i64::from(data[at]) - background).unsigned_abs())
                .sum()
        };
        for inverse in ["", ";7"] {
            let [plain, faint, bold, both] = ["0", "2", "1", "1;2"].map(|style| ink(&format!("{style}{inverse}")));
            assert!(faint * 3 < plain * 2 && faint * 3 > plain, "dim{inverse}: {faint} of {plain}");
            assert!(bold > plain, "bold{inverse}: {bold} of {plain}");
            assert!(faint < both && both < bold, "bold and dim{inverse}: {both}, dim {faint}, bold {bold}");
        }
        assert_eq!((ink("8"), ink("2;8")), (0, 0), "hidden text stays hidden");
    }
}

/// R9W-04: the terminal library joins the program into a command line
/// unquoted, so the child would read `C:\\Program` as its own name; a path
/// with a space is quoted unless the setting already is.
#[cfg(any(windows, test))]
fn quoted_shell_program(program: &str) -> String {
    if program.contains(' ') && !program.starts_with('"') {
        format!("\"{program}\"")
    } else {
        program.to_string()
    }
}

/// The `customShellExecutable` setting as the terminal library wants it.
/// R12W-02: Windows looks for a program named without a folder where Pitex
/// was started, a project someone else made, before it looks on `PATH`. So it
/// is found here, in the absolute ones of `folders` only.
#[cfg(any(windows, test))]
fn shell_program(
    setting: &str,
    folders: &[std::path::PathBuf],
    extensions: &str,
) -> std::io::Result<(String, crate::compat::WindowsShell)> {
    use crate::compat::{windows_executable_shell, windows_shell_parts};
    let (name, arguments) = windows_shell_parts(setting);
    let join_args = |program: String| {
        if arguments.is_empty() {
            program
        } else {
            format!("{program} {arguments}")
        }
    };
    if name.contains(['\\', '/', ':']) {
        let command = if setting.starts_with('"') {
            setting.to_owned()
        } else {
            join_args(quoted_shell_program(name))
        };
        return Ok((command, windows_executable_shell(name)));
    }
    // CreateProcess starts these; the rest of PATHEXT are scripts.
    let runs = |extension: &&str| [".com", ".exe", ".bat", ".cmd"].contains(&extension.to_ascii_lowercase().as_str());
    let names: Vec<String> = match Path::new(name).extension() {
        Some(_) => vec![name.to_string()],
        None => extensions.split(';').filter(runs).map(|extension| format!("{name}{extension}")).collect(),
    };
    folders
        .iter()
        .filter(|folder| folder.is_absolute())
        .flat_map(|folder| names.iter().map(|name| folder.join(name)))
        // `metadata` cannot read the aliases of Store apps (`pwsh.exe`).
        .find(|file| std::fs::symlink_metadata(file).is_ok_and(|meta| !meta.is_dir()))
        .map(|file| (join_args(format!("\"{}\"", file.display())), windows_executable_shell(&file.to_string_lossy())))
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, format!("{name} is not on PATH")))
}

#[cfg(test)]
mod shell_program_tests {
    use super::{encode_terminal_key, gdk, latin_ctrl_key, quoted_shell_program, shell_program, KeyModes};

    /// R12W-02: a `powershell.exe` that came with a project was run.
    #[test]
    fn a_shell_named_without_a_folder_is_found_on_path_only() {
        let root = std::env::temp_dir().join(format!("pitex-shell-{}", crate::model::uuid_v4()));
        let (system, tools) = (root.join("System32"), root.join("tools"));
        for (folder, name) in [(&system, "wsl.exe"), (&tools, "wsl.exe"), (&tools, "pwsh.EXE"), (&tools, "zsh.js"), (&tools, "nu.cmd")] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join(name), "").unwrap();
        }
        let folders = [system.clone(), "".into(), ".".into(), tools.clone()];
        let find = |setting: &str| shell_program(setting, &folders, ".COM;.EXE;.CMD;.JS").ok().map(|(cmd, _)| cmd);
        let at = |folder: &std::path::Path, name: &str| Some(format!("\"{}\"", folder.join(name).display()));
        // The last one is in the folder the tests run in.
        let found = ["wsl.exe", "pwsh", "nu", "zsh", "Cargo.toml"].map(find);
        let with_arguments = find("\"wsl\" -d Ubuntu");
        assert_eq!(find("wsl.exe -d Ubuntu"), at(&system, "wsl.exe").map(|program| program + " -d Ubuntu"));
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(found, [at(&system, "wsl.exe"), at(&tools, "pwsh.EXE"), at(&tools, "nu.CMD").filter(|_| cfg!(windows)), None, None]);
        assert_eq!(with_arguments, at(&system, "wsl.EXE").map(|program| program + " -d Ubuntu").filter(|_| cfg!(windows)));
        // A path stays as it is, wherever it leads.
        assert_eq!(find(r"C:\Program Files\Git\bin\bash.exe").as_deref(), Some(r#""C:\Program Files\Git\bin\bash.exe""#));
        assert_eq!(find(r#""C:\Git\bin\bash.exe" --login"#).as_deref(), Some(r#""C:\Git\bin\bash.exe" --login"#));
        assert_eq!(
            find(r"C:\msys64\msys2_shell.cmd -ucrt64").as_deref(),
            Some(r"C:\msys64\msys2_shell.cmd -ucrt64")
        );
    }

    #[test]
    fn a_shell_path_with_a_space_is_quoted_once() {
        let pwsh = r#""C:\Program Files\PowerShell\7\pwsh.exe" -NoLogo"#;
        assert_eq!(shell_program(pwsh, &[], "").unwrap(), (pwsh.into(), crate::compat::WindowsShell::PowerShell));
        assert_eq!(
            quoted_shell_program(r"C:\Program Files\PowerShell\7\pwsh.exe"),
            r#""C:\Program Files\PowerShell\7\pwsh.exe""#
        );
        assert_eq!(quoted_shell_program(r#""C:\Program Files\Git\bin\bash.exe""#), r#""C:\Program Files\Git\bin\bash.exe""#);
        assert_eq!(quoted_shell_program("cmd.exe"), "cmd.exe");
    }

    #[test]
    fn r14_win_terminal_keys_preserve_altgr_and_block_super_chords() {
        let modes = KeyModes {
            app_cursor_keys: false,
            app_keypad: false,
            bracketed_paste: false,
        };
        let altgr = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK;
        for (key, expected) in [
            (gdk::Key::backslash, "\\"),
            (gdk::Key::bracketleft, "["),
            (gdk::Key::bracketright, "]"),
            (gdk::Key::at, "@"),
            (gdk::Key::braceleft, "{"),
            (gdk::Key::braceright, "}"),
            (gdk::Key::bar, "|"),
            (gdk::Key::asciitilde, "~"),
            (gdk::Key::dollar, "$"),
        ] {
            assert_eq!(
                encode_terminal_key(key, altgr, altgr, modes),
                Some(expected.as_bytes().to_vec()),
                "AltGr character {expected:?} must not be corrupted or dropped"
            );
        }
        // Real Ctrl+Alt+[ (not consumed by layout) still encodes ESC+Ctrl+[.
        assert_eq!(
            encode_terminal_key(gdk::Key::bracketleft, altgr, gdk::ModifierType::empty(), modes),
            Some(b"\x1b\x1b".to_vec())
        );
        // Unbound Super/Win chords must never type letters or control keys into the shell.
        let super_mask = gdk::ModifierType::SUPER_MASK;
        for (key, state) in [
            (gdk::Key::a, super_mask),
            (gdk::Key::A, super_mask | gdk::ModifierType::SHIFT_MASK),
            (gdk::Key::Return, super_mask),
            (gdk::Key::Left, super_mask),
        ] {
            assert_eq!(
                encode_terminal_key(key, state, gdk::ModifierType::empty(), modes),
                None,
                "Super chord {key:?} should not emit PTY bytes"
            );
        }
        // Plain text and Ctrl+C continue working.
        assert_eq!(
            encode_terminal_key(gdk::Key::a, gdk::ModifierType::empty(), gdk::ModifierType::empty(), modes),
            Some(b"a".to_vec())
        );
        assert_eq!(
            encode_terminal_key(gdk::Key::c, gdk::ModifierType::CONTROL_MASK, gdk::ModifierType::empty(), modes),
            Some(b"\x03".to_vec())
        );
    }

    #[test]
    fn a_ctrl_chord_uses_the_latin_letter_of_another_layout() {
        use gdk::Key;
        let (none, ctrl) = (gdk::ModifierType::empty(), gdk::ModifierType::CONTROL_MASK);
        let shift = gdk::ModifierType::SHIFT_MASK;
        let ru_us = [(0, 0, Key::Cyrillic_es), (0, 1, Key::Cyrillic_ES), (1, 0, Key::c), (1, 1, Key::C)];
        assert_eq!(latin_ctrl_key(Key::Cyrillic_es, ctrl, &ru_us), Key::c);
        assert_eq!(latin_ctrl_key(Key::Cyrillic_ES, ctrl | shift, &ru_us), Key::c);
        assert_eq!(latin_ctrl_key(Key::Cyrillic_es, ctrl | gdk::ModifierType::ALT_MASK, &ru_us), Key::c);
        // Typed text, no Latin layout, or no letter on that key.
        assert_eq!(latin_ctrl_key(Key::Cyrillic_es, none, &ru_us), Key::Cyrillic_es);
        assert_eq!(latin_ctrl_key(Key::Cyrillic_es, ctrl, &ru_us[..2]), Key::Cyrillic_es);
        assert_eq!(latin_ctrl_key(Key::Cyrillic_es, ctrl, &[]), Key::Cyrillic_es);
        assert_eq!(latin_ctrl_key(Key::eacute, ctrl, &[(0, 0, Key::eacute), (1, 0, Key::_2)]), Key::eacute);
        // Keys that already mean something keep it, whatever else is installed.
        for key in [Key::c, Key::bracketleft, Key::Insert, Key::Left, Key::KP_Enter] {
            assert_eq!(latin_ctrl_key(key, ctrl, &[(0, 0, key), (1, 0, Key::x)]), key);
        }
        // Polish AltGr+L.
        assert_eq!(latin_ctrl_key(Key::lstroke, ctrl, &[(0, 0, Key::l), (0, 2, Key::lstroke), (1, 0, Key::l)]), Key::lstroke);
    }

    #[test]
    fn r15w_13_fresh_shell_omits_redundant_dir_once_and_reused_shell_keeps_dir() {
        let initial = std::cell::RefCell::new(Some(std::path::PathBuf::from(r"C:\Papers\100% final")));
        // First send matching the freshly spawned directory (even with verbatim prefix) omits redundant cd.
        assert_eq!(
            super::take_effective_send_dir(&initial, Some(std::path::Path::new(r"\\?\C:\Papers\100% final"))),
            None
        );
        // Second send on the now-reused shell keeps dir so safe cd or refusal runs.
        let target = std::path::Path::new(r"C:\Papers\100% final");
        assert_eq!(super::take_effective_send_dir(&initial, Some(target)), Some(target));

        // Mismatched directory on a fresh shell still keeps dir.
        let initial2 = std::cell::RefCell::new(Some(std::path::PathBuf::from(r"C:\Papers\a")));
        let other = std::path::Path::new(r"C:\Papers\b");
        assert_eq!(super::take_effective_send_dir(&initial2, Some(other)), Some(other));
    }

    #[test]
    fn r19w_07_always_sends_cd_unless_unquotable_on_fresh_shell() {
        let format_dir = |cmd: &str, dir: Option<&std::path::Path>| -> Result<String, &'static str> {
            match dir {
                Some(d) if d.to_string_lossy().contains('%') => Err("unquotable"),
                Some(d) => Ok(format!("cd '{}' && {cmd}", d.display())),
                None => Ok(cmd.to_string()),
            }
        };

        // Normal folder on a fresh shell STILL sends `cd` so profile scripts cannot misdirect it.
        let initial = std::cell::RefCell::new(Some(std::path::PathBuf::from("/tmp/paper")));
        assert_eq!(
            super::resolve_command_in_dir(&initial, "pwd", Some(std::path::Path::new("/tmp/paper")), format_dir),
            Ok("cd '/tmp/paper' && pwd".into())
        );

        // Unquotable folder on a fresh shell omits `cd` (preserving #315), while a reused shell refuses.
        let initial_pct = std::cell::RefCell::new(Some(std::path::PathBuf::from(r"C:\Papers\100% final")));
        let target = std::path::Path::new(r"C:\Papers\100% final");
        assert_eq!(
            super::resolve_command_in_dir(&initial_pct, "dir", Some(target), format_dir),
            Ok("dir".into())
        );
        assert_eq!(
            super::resolve_command_in_dir(&initial_pct, "dir", Some(target), format_dir),
            Err("unquotable")
        );
    }
}
