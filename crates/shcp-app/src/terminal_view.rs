//! Terminal tab: owns a `TerminalHandle`, routes keyboard/mouse input to it and paints it
//! with `TerminalElement`. Shows a status overlay while the session is not usable.
mod ime;

use crate::actions::{CopySelection, FindInTerminal, PasteClipboard};
use crate::clipboard::{self, Clip};
use crate::session_overlay::{self, Overlay, Surface};
use crate::state::AppState;
use crate::terminal_element::{SharedMetrics, TerminalElement};
use crate::terminal_input;
use crate::theme::{ActiveTheme as _, Theme};
use crate::widgets::button::{Button, ButtonStyle};
use crate::widgets::icon::IconName;
use crate::widgets::scrollbar::{ScrollDrag, ScrollMetrics, scrollbar};
use crate::widgets::text_input::{TextInput, TextInputEvent};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, CursorStyle, Div, Entity, ExternalPaths,
    FocusHandle, Focusable, Font, FontFeatures, FontStyle, FontWeight, KeyDownEvent, Modifiers,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, ScrollWheelEvent, SharedString, Stateful, Subscription, Task, Window, div, px,
};
use shcp_core::term::{
    self, CellSide, GridPoint, MouseAction, MouseInput, SelectKind, TerminalLink,
};
use shcp_core::{
    Event, HostId, NoticeLevel, PasteFile, Persistence, RequestId, SessionId, SessionState,
    TerminalHandle, TerminalId,
};
use std::{cell::Cell, collections::HashSet, rc::Rc, time::Duration};

/// The most wheel turns one scroll event reports to an application that asked for the mouse. It
/// draws again for them, and a fast wheel sends many events anyway.
const MAX_WHEEL_EVENTS: usize = 5;

/// Inset above the first terminal row.
const CONTENT_TOP_PADDING: f32 = 14.;

struct Selecting {
    origin: GridPoint,
    side: CellSide,
    started: bool,
}

pub(crate) struct TerminalView {
    state: Entity<AppState>,
    host: HostId,
    /// Its name on the server, when its shell should outlive the app.
    key: Option<String>,
    /// Its shell should be there on the server already: it comes from the last run.
    known: bool,
    session: SessionId,
    terminal: TerminalHandle,
    focus: FocusHandle,
    metrics: SharedMetrics,
    selecting: Option<Selecting>,
    scroll_remainder: f32,
    composing: String,
    font_family: SharedString,
    /// The settings value `font_family` was resolved from.
    configured_font: String,
    /// Button pressed while the application owns the mouse (mouse tracking mode).
    reported_button: Option<term::MouseButton>,
    last_reported: Option<GridPoint>,
    was_focused: bool,
    scroll_drag: ScrollDrag,
    cursor_visible: bool,
    cursor_blink: Option<Task<()>>,
    /// Files on their way to the server; their path is pasted when they arrive.
    pending_files: HashSet<RequestId>,
    search_input: Entity<TextInput>,
    search_open: bool,
    /// The last search found nothing.
    search_missed: bool,
    /// The link under the pointer.
    hovered_link: Option<TerminalLink>,
    /// Ctrl is down, so a click on the link opens it.
    link_armed: bool,
    /// It has shown a shell, so it has output worth keeping in sight while disconnected.
    had_session: bool,
    pub(crate) shared_startup: bool,
    /// Its card is being moved about: it keeps its size until it lands.
    pub(crate) hold_size: bool,
    /// Where its shell is, as the server last said.
    folder: Option<String>,
    _subscriptions: Vec<Subscription>,
}

/// The configured family if installed, else Consolas (always present on Windows).
fn resolve_font(configured: &str, cx: &App) -> SharedString {
    let installed = cx
        .text_system()
        .all_font_names()
        .iter()
        .any(|name| name.eq_ignore_ascii_case(configured));
    if !installed {
        SharedString::from("Consolas")
    } else {
        SharedString::from(configured.to_string())
    }
}

/// What the mouse did, for the program in the terminal. Shift never reaches it: it selects.
fn mouse_input(
    action: MouseAction,
    button: Option<term::MouseButton>,
    point: GridPoint,
    modifiers: Modifiers,
) -> MouseInput {
    MouseInput {
        action,
        button,
        point,
        ctrl: modifiers.control,
        alt: modifiers.alt,
        shift: false,
    }
}

fn term_button(button: MouseButton) -> Option<term::MouseButton> {
    match button {
        MouseButton::Left => Some(term::MouseButton::Left),
        MouseButton::Middle => Some(term::MouseButton::Middle),
        MouseButton::Right => Some(term::MouseButton::Right),
        _ => None,
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TerminalView {
    /// `key` names a shell on the server. If `known`, it is from the last run, and a terminal
    /// whose shell is not there any more was closed in the meantime.
    pub(crate) fn new(
        state: Entity<AppState>,
        host: HostId,
        key: Option<String>,
        known: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let configured_font = state.read(cx).settings.terminal_font_family.clone();
        let font_family = resolve_font(&configured_font, cx);
        let session = state.update(cx, |s, cx| s.connect_host(&host, cx));
        let known = known && key.is_some();
        // Tabs that do not come back have no use for a shell left running.
        let key = state
            .read(cx)
            .keeps_terminals(&host)
            .then(|| key.unwrap_or_else(shcp_core::new_terminal_key));
        let folder = key
            .as_ref()
            .and_then(|key| state.read(cx).terminal_folder(key));
        let persist = key.clone().map(|key| Persistence {
            key,
            known,
            folder: folder.clone(),
        });
        let terminal = state
            .read(cx)
            .engine
            .open_terminal(session, 80, 24, persist);
        let search_input = cx.new(|cx| TextInput::new("Find", cx));
        let search_focus = search_input.focus_handle(cx);
        let focus = cx.focus_handle();
        let mut viewport_size = window.viewport_size();
        let mut scale_factor = window.scale_factor();
        let subscriptions = vec![
            cx.on_focus(&search_focus, window, |_, _, cx| cx.notify()),
            cx.on_blur(&search_focus, window, |_, _, cx| cx.notify()),
            cx.observe_window_bounds(window, move |this, window, cx| {
                let size = window.viewport_size();
                let scale = window.scale_factor();
                if size != viewport_size || scale != scale_factor {
                    viewport_size = size;
                    scale_factor = scale;
                    // Moving between monitors must not reuse the previous display's grid.
                    this.metrics.set(None);
                    cx.notify();
                }
            }),
            cx.on_focus(&focus, window, |_, _, cx| cx.notify()),
            cx.on_blur(&focus, window, |this, _, cx| {
                this.cursor_blink = None;
                this.cursor_visible = true;
                cx.notify();
            }),
            cx.subscribe(&state, |this, _, event: &Event, cx| {
                if let Event::PastedFile { req, result } = event {
                    if this.pending_files.remove(req) {
                        this.on_file_pasted(result, cx);
                    }
                    return;
                }
                // Another tab or the sidebar brought the host back: this tab follows.
                if let Event::Session {
                    id,
                    host,
                    state: SessionState::Connected,
                } = event
                    && *host == this.host
                    && *id != this.session
                    && this.state.read(cx).session_gone(this.session)
                {
                    let known = this.expects_shell();
                    this.attach(*id, known, cx);
                    return;
                }
                let relevant = match event {
                    Event::TerminalChanged(id) | Event::TerminalExited { id, .. } => {
                        *id == this.terminal.id()
                    }
                    Event::Session { id, .. } => *id == this.session,
                    Event::TerminalTitle { id, .. } => *id == this.terminal.id(),
                    Event::TerminalFolder { id, folder } if *id == this.terminal.id() => {
                        this.folder = Some(folder.clone());
                        true
                    }
                    _ => false,
                };
                if relevant {
                    cx.notify();
                }
            }),
            cx.subscribe_in(
                &search_input,
                window,
                |this, input, event: &TextInputEvent, window, cx| match event {
                    TextInputEvent::Changed => {
                        let query = input.read(cx).text().to_string();
                        this.search_missed = !this.terminal.search(&query);
                        cx.notify();
                    }
                    TextInputEvent::Submit => this.search_step(true, cx),
                    TextInputEvent::Cancel => this.close_search(window, cx),
                },
            ),
        ];
        Self {
            state,
            host,
            key,
            known,
            session,
            terminal,
            focus,
            metrics: Rc::new(Cell::new(None)),
            selecting: None,
            scroll_remainder: 0.,
            composing: String::new(),
            font_family,
            configured_font,
            reported_button: None,
            last_reported: None,
            was_focused: false,
            scroll_drag: ScrollDrag::default(),
            cursor_visible: true,
            cursor_blink: None,
            pending_files: HashSet::new(),
            search_input,
            search_open: false,
            search_missed: false,
            hovered_link: None,
            link_armed: false,
            had_session: false,
            shared_startup: true,
            hold_size: false,
            folder,
            _subscriptions: subscriptions,
        }
    }

    /// Its name on the server, to find its shell again at the next start.
    pub(crate) fn key(&self) -> Option<String> {
        self.key.clone()
    }

    pub(crate) fn terminal_id(&self) -> TerminalId {
        self.terminal.id()
    }

    /// Where its shell is, as the server last said: a new one starts there after a restart.
    pub(crate) fn folder(&self) -> Option<&str> {
        self.folder.as_deref()
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.terminal.is_alive()
    }

    /// Its shell should be on the server, so if it is not, it was closed in the meantime.
    pub(crate) fn expects_shell(&self) -> bool {
        self.known || self.terminal.shell_started()
    }

    pub(crate) fn area(&self) -> Option<Bounds<Pixels>> {
        self.metrics.get().map(|m| m.bounds)
    }

    /// The terminal or its search bar has the keyboard.
    pub(crate) fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
            || self
                .search_input
                .focus_handle(cx)
                .contains_focused(window, cx)
    }

    pub(crate) fn selected_text(&self) -> Option<String> {
        self.terminal.selection_text().filter(|t| !t.is_empty())
    }

    /// Types a command and presses Enter.
    pub(crate) fn run_command(&mut self, command: &str, cx: &mut Context<Self>) {
        self.reset_cursor_blink(cx);
        self.terminal.text(&format!("{command}\r"));
        cx.notify();
    }

    /// The connection is up and this terminal has no shell: it ended, or the server refused one.
    pub(crate) fn shell_gone(&self, cx: &App) -> bool {
        !self.terminal.is_alive() && !self.state.read(cx).session_gone(self.session)
    }

    /// A new shell on `session`, in the same terminal: what it showed stays in the scrollback.
    fn attach(&mut self, session: SessionId, known: bool, cx: &mut Context<Self>) {
        self.session = session;
        let engine = self.state.read(cx).engine.clone();
        let persist = self.key.clone().map(|key| Persistence {
            key,
            known,
            folder: self.folder.clone(),
        });
        engine.reopen_terminal(session, &self.terminal, "reconnected", persist);
        self.composing.clear();
        self.reported_button = None;
        cx.notify();
    }

    pub(crate) fn title(&self) -> Option<String> {
        self.terminal.title().filter(|t| !t.is_empty())
    }

    /// The folder the shell is in, as far as it says. `~` stands for its home.
    pub(crate) fn cwd(&self) -> Option<String> {
        self.terminal.cwd()
    }

    /// Releases the backend terminal; call when the tab is closed.
    pub(crate) fn close(&self, cx: &App) {
        self.state
            .read(cx)
            .engine
            .close_terminal(self.terminal.id());
    }

    /// Lets go of the terminal, leaving its shell to whoever else has it.
    pub(crate) fn detach(&self, cx: &App) {
        self.state
            .read(cx)
            .engine
            .detach_terminal(self.terminal.id());
    }

    pub(crate) fn retry(&mut self, cx: &mut Context<Self>) {
        // The user asks for a shell after the last one ended: a new one, not a closed one.
        let known = !self.shell_gone(cx) && self.expects_shell();
        // Still connecting from an automatic attempt: this terminal is already queued on it.
        let session = self
            .state
            .update(cx, |s, cx| s.connect_host(&self.host, cx));
        if session != self.session || !self.terminal.is_alive() {
            self.attach(session, known, cx);
        }
    }

    pub(crate) fn shell_started(&self) -> bool {
        self.terminal.shell_started()
    }

    pub(crate) fn starting_shell(&self) -> bool {
        !self.terminal.shell_started() && !self.had_session && self.terminal.is_alive()
    }

    fn open_search(&mut self, _: &FindInTerminal, window: &mut Window, cx: &mut Context<Self>) {
        // What is selected is usually what to look for.
        if let Some(text) = self.selected_text().filter(|t| !t.contains('\n')) {
            self.search_input
                .update(cx, |input, cx| input.set_text(&text, cx));
        }
        self.search_open = true;
        let query = self.search_input.read(cx).text().to_string();
        self.search_missed = !self.terminal.search(&query);
        self.search_input.read(cx).focus(window);
        cx.notify();
    }

    fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = false;
        self.search_missed = false;
        self.terminal.search_clear();
        self.terminal.scroll_to_bottom();
        window.focus(&self.focus);
        cx.notify();
    }

    fn search_step(&mut self, older: bool, cx: &mut Context<Self>) {
        self.search_missed = !self.terminal.search_step(older);
        cx.notify();
    }

    /// Follows the pointer: the link under it stands out and says where it goes. Ctrl makes it
    /// clickable. A selection being dragged has nothing to do with links.
    fn update_hovered_link(&mut self, position: Point<Pixels>, ctrl: bool, cx: &mut Context<Self>) {
        let inside = self
            .metrics
            .get()
            .is_some_and(|m| m.bounds.contains(&position));
        let link = (inside && self.selecting.is_none())
            .then(|| self.grid_point(position))
            .flatten()
            .and_then(|point| self.terminal.link_at(point));
        if link != self.hovered_link || ctrl != self.link_armed {
            self.hovered_link = link;
            self.link_armed = ctrl;
            cx.notify();
        }
    }

    /// Keep the caret visible while typing, then resume blinking after a full interval.
    fn reset_cursor_blink(&mut self, cx: &mut Context<Self>) {
        self.cursor_visible = true;
        if self.cursor_blink.is_some() {
            self.start_cursor_blink(cx);
        }
        cx.notify();
    }

    fn start_cursor_blink(&mut self, cx: &mut Context<Self>) {
        self.cursor_visible = true;
        self.cursor_blink = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                if this
                    .update(cx, |this, cx| {
                        this.cursor_visible = !this.cursor_visible;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        self.reset_cursor_blink(cx);
        // With text selected Ctrl+C copies it, as in Windows Terminal; otherwise it interrupts.
        let keys = &event.keystroke;
        if keys.key == "c"
            && keys.modifiers.control
            && !keys.modifiers.shift
            && !keys.modifiers.alt
            && self.copy_selection(cx)
        {
            self.terminal.select_clear();
            cx.notify();
            cx.stop_propagation();
            return;
        }
        // Platform text input handles layout, dead keys, AltGr and IME commits.
        let Some(key) = terminal_input::from_keystroke(&event.keystroke) else {
            return;
        };
        self.terminal.key(key);
        cx.notify();
        cx.stop_propagation();
    }

    fn copy(&mut self, _: &CopySelection, _window: &mut Window, cx: &mut Context<Self>) {
        self.copy_selection(cx);
    }

    /// Copies what is selected. `false`: nothing is.
    fn copy_selection(&self, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.selected_text() else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        true
    }

    /// `false`: the clipboard has nothing to paste.
    pub(crate) fn paste_clipboard(&mut self, cx: &mut Context<Self>) -> bool {
        self.reset_cursor_blink(cx);
        match clipboard::read(cx) {
            Some(Clip::Text(text)) => self.terminal.paste(&text),
            Some(Clip::Image { name, data }) => {
                self.send_file(
                    name,
                    PasteFile::Bytes {
                        name: name.to_string(),
                        data,
                    },
                    cx,
                );
            }
            None => return false,
        }
        cx.notify();
        true
    }

    fn paste(&mut self, _: &PasteClipboard, _window: &mut Window, cx: &mut Context<Self>) {
        // With nothing to paste Ctrl+V keeps its meaning for the program in the terminal.
        if !self.paste_clipboard(cx) {
            self.terminal.text("\x16");
        }
    }

    fn send_file(&mut self, label: &str, file: PasteFile, cx: &mut Context<Self>) {
        let message = format!("Sending {label} to the server…");
        let session = self.session;
        let req = self.state.update(cx, |state, cx| {
            state.push_notice(NoticeLevel::Info, message, cx);
            state.engine.paste_file(session, file)
        });
        self.pending_files.insert(req);
    }

    fn on_file_pasted(&mut self, result: &Result<String, String>, cx: &mut Context<Self>) {
        match result {
            // The space keeps several dropped files apart.
            Ok(path) => self.terminal.paste(&format!("{path} ")),
            Err(error) => {
                let message = format!("Could not send the file to the server: {error}");
                self.state.update(cx, |state, cx| {
                    state.push_notice(NoticeLevel::Error, message, cx)
                });
            }
        }
        cx.notify();
    }

    fn grid_point(&self, position: Point<Pixels>) -> Option<GridPoint> {
        let m = self.metrics.get()?;
        let col = ((position.x - m.bounds.left()) / m.cell_width).floor();
        let row = ((position.y - m.bounds.top()) / m.line_height).floor();
        Some(GridPoint {
            col: col.clamp(0., (m.cols - 1) as f32) as u16,
            row: row.clamp(0., (m.rows - 1) as f32) as u16,
        })
    }

    /// Which half of its cell the pointer is on. Left of the grid counts as the left half of the
    /// first column and right of it as the right half of the last, so a drag from the margins
    /// takes in whole lines.
    fn cell_side(&self, position: Point<Pixels>) -> CellSide {
        let Some(m) = self.metrics.get() else {
            return CellSide::Left;
        };
        let x = (position.x - m.bounds.left()) / m.cell_width;
        if x < 0. {
            CellSide::Left
        } else if x >= m.cols as f32 || x.fract() >= 0.5 {
            CellSide::Right
        } else {
            CellSide::Left
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus);
        self.reset_cursor_blink(cx);
        if event.button == MouseButton::Left
            && event.modifiers.control
            && let Some(link) = self
                .grid_point(event.position)
                .and_then(|point| self.terminal.link_at(point))
        {
            cx.open_url(&link.url);
            cx.stop_propagation();
            return;
        }
        // Applications with mouse tracking (herdr, tmux, htop…) get the click; Shift keeps
        // local selection and paste available, as in other terminals.
        if self.terminal.mouse_mode()
            && !event.modifiers.shift
            && let (Some(button), Some(point)) =
                (term_button(event.button), self.grid_point(event.position))
        {
            let input = mouse_input(MouseAction::Press, Some(button), point, event.modifiers);
            if self.terminal.mouse(input) {
                self.terminal.select_clear();
                self.reported_button = Some(button);
                self.last_reported = Some(point);
                cx.stop_propagation();
                return;
            }
        }
        if event.button == MouseButton::Middle {
            return;
        }
        if event.button == MouseButton::Right {
            self.paste_clipboard(cx);
            return;
        }
        let Some(point) = self.grid_point(event.position) else {
            return;
        };
        let side = self.cell_side(event.position);
        match event.click_count {
            1 => {
                self.terminal.select_clear();
                self.selecting = Some(Selecting {
                    origin: point,
                    side,
                    started: false,
                });
            }
            count => {
                let kind = if count == 2 {
                    SelectKind::Word
                } else {
                    SelectKind::Line
                };
                self.terminal.select_begin(point, side, kind);
                self.selecting = Some(Selecting {
                    origin: point,
                    side,
                    started: true,
                });
            }
        }
        cx.notify();
    }

    pub(crate) fn mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        self.update_hovered_link(event.position, event.modifiers.control, cx);
        if self.reported_button.is_some()
            || (self.selecting.is_none() && self.terminal.mouse_mode() && !event.modifiers.shift)
        {
            let inside = self
                .metrics
                .get()
                .is_some_and(|m| m.bounds.contains(&event.position));
            let Some(point) = self.grid_point(event.position) else {
                return;
            };
            if (self.reported_button.is_none() && !inside) || self.last_reported == Some(point) {
                return;
            }
            self.last_reported = Some(point);
            self.terminal.mouse(mouse_input(
                MouseAction::Move,
                self.reported_button,
                point,
                event.modifiers,
            ));
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.selecting = None;
            return;
        }
        let Some(point) = self.grid_point(event.position) else {
            return;
        };
        let Some(selecting) = &mut self.selecting else {
            return;
        };
        if !selecting.started {
            if point == selecting.origin {
                return;
            }
            self.terminal
                .select_begin(selecting.origin, selecting.side, SelectKind::Simple);
            selecting.started = true;
        }
        self.terminal
            .select_update(point, self.cell_side(event.position));
        cx.notify();
    }

    pub(crate) fn mouse_up(&mut self, event: &MouseUpEvent) {
        self.selecting = None;
        if let Some(button) = self.reported_button.take()
            && term_button(event.button) == Some(button)
            && let Some(point) = self.grid_point(event.position)
        {
            self.terminal.mouse(mouse_input(
                MouseAction::Release,
                Some(button),
                point,
                event.modifiers,
            ));
        }
    }

    fn on_scroll(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(m) = self.metrics.get() else { return };
        self.hovered_link = None;
        self.scroll_remainder += event.delta.pixel_delta(m.line_height).y / m.line_height;
        let lines = self.scroll_remainder.trunc();
        self.scroll_remainder -= lines;
        if lines != 0.
            && self.terminal.mouse_mode()
            && !event.modifiers.shift
            && let Some(point) = self.grid_point(event.position)
        {
            let button = if lines > 0. {
                term::MouseButton::WheelUp
            } else {
                term::MouseButton::WheelDown
            };
            self.terminal.mouse_repeated(
                mouse_input(MouseAction::Press, Some(button), point, event.modifiers),
                (lines.abs() as usize).min(MAX_WHEEL_EVENTS),
            );
            return;
        }
        if lines != 0. {
            self.terminal.scroll(lines as i32);
            cx.notify();
        }
    }
}

impl TerminalView {
    fn terminal_font(&self, theme: &Theme) -> Font {
        Font {
            family: self.font_family.clone(),
            features: FontFeatures::default(),
            fallbacks: None,
            // Geist Mono has no hinting, and light on dark its strokes come out soft at regular
            // weight. Dark on light gpui thickens them itself, and more would blur them.
            weight: if self.font_family.as_ref() == crate::theme::MONO_FAMILY && !theme.is_light {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            },
            style: FontStyle::Normal,
        }
    }

    /// The search bar stays out of the "Terminal" key context: Ctrl+V there goes to its field.
    fn terminal_area(
        &self,
        element: TerminalElement,
        link_hovered: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id("terminal")
            .key_context("Terminal")
            .when(link_hovered && self.link_armed, |this| {
                this.cursor(CursorStyle::PointingHand)
            })
            .on_modifiers_changed(
                cx.listener(|this, event: &ModifiersChangedEvent, window, cx| {
                    let position = window.mouse_position();
                    this.update_hovered_link(position, event.modifiers.control, cx);
                }),
            )
            .on_action(cx.listener(Self::open_search))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                window.focus(&this.focus);
                for path in paths.paths() {
                    let label = path.file_name().map_or_else(
                        || path.display().to_string(),
                        |n| n.to_string_lossy().into_owned(),
                    );
                    this.send_file(&label, PasteFile::Local(path.clone()), cx);
                }
            }))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.opacity(0.7))
            .track_focus(&self.focus)
            .size_full()
            .relative()
            // No fill: the panel around it shows through, as it does for a cell without a color.
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
            .on_scroll_wheel(cx.listener(Self::on_scroll))
            // Clear of the edges of its card.
            .child(
                div()
                    .size_full()
                    .px(px(18.))
                    .pt(px(CONTENT_TOP_PADDING))
                    .pb(px(18.))
                    .child(element),
            )
    }

    fn overlay_card(
        &self,
        overlay: Overlay,
        heading: Option<(String, String)>,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        session_overlay::render(
            overlay,
            Surface {
                heading,
                reconnecting: false,
                docked: self.had_session,
                background: theme.terminal_bg,
                focus: self.focus.clone(),
                shell_step: true,
                owner: cx.entity_id(),
            },
            theme,
            window,
            cx,
            cx.listener(|this, _, window, cx| {
                this.retry(cx);
                window.focus(&this.focus);
            }),
        )
    }

    fn scroll_bar(&self, theme: &Theme) -> impl IntoElement + use<> {
        let (read, moved) = (self.terminal.clone(), self.terminal.clone());
        scrollbar(
            self.scroll_drag.clone(),
            theme.text_muted,
            move |_| {
                let (offset, history, rows) = read.scroll_position();
                (history > 0).then(|| ScrollMetrics {
                    position: 1. - offset as f32 / history as f32,
                    visible: rows as f32 / (rows + history) as f32,
                })
            },
            move |position, _, _| {
                let (_, history, _) = moved.scroll_position();
                moved.scroll_to_offset(((1. - position) * history as f32).round() as usize);
            },
        )
    }

    /// Find in the scrollback, over the top right corner.
    fn search_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let missed = self.search_missed;
        div()
            .id("terminal-search")
            .occlude()
            .absolute()
            .top(px(8.))
            .right(px(16.))
            .w(px(340.))
            .p(px(4.))
            .flex()
            .items_center()
            .gap(px(2.))
            .map(|this| {
                crate::panel::floating_card(
                    this,
                    theme,
                    if missed { theme.error } else { theme.border },
                )
            })
            .text_size(crate::theme::ui_px(12.))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "enter" && event.keystroke.modifiers.shift {
                    this.search_step(false, cx);
                    cx.stop_propagation();
                }
            }))
            .child(div().flex_1().min_w_0().child(self.search_input.clone()))
            .when(missed, |this| {
                this.child(
                    div()
                        .flex_none()
                        .px(px(4.))
                        .text_color(theme.error)
                        .child("No results"),
                )
            })
            .child(
                Button::new("search-older")
                    .icon(IconName::ChevronUp)
                    .tooltip("Previous match (Enter)")
                    .style(ButtonStyle::Ghost)
                    .on_click(cx.listener(|this, _, _, cx| this.search_step(true, cx))),
            )
            .child(
                Button::new("search-newer")
                    .icon(IconName::ChevronDown)
                    .tooltip("Next match (Shift+Enter)")
                    .style(ButtonStyle::Ghost)
                    .on_click(cx.listener(|this, _, _, cx| this.search_step(false, cx))),
            )
            .child(
                Button::new("search-close")
                    .icon(IconName::Close)
                    .tooltip("Close (Esc)")
                    .style(ButtonStyle::Ghost)
                    .on_click(cx.listener(|this, _, window, cx| this.close_search(window, cx))),
            )
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let configured = self.state.read(cx).settings.terminal_font_family.clone();
        if configured != self.configured_font {
            self.font_family = resolve_font(&configured, cx);
            self.configured_font = configured;
            self.metrics.set(None);
        }
        let state = self.state.read(cx);
        let font = self.terminal_font(&theme);
        let font_size = px(state.settings.terminal_font_size);
        // SSH progress and sign-in cover the whole tab, above every split.
        let connection_busy = !matches!(
            state.host_session(&self.host).map(|session| &session.state),
            Some(SessionState::Connected)
        ) || state.login_prompt(&self.host, cx).is_some();
        let shell_started = self.terminal.shell_started();
        self.had_session |= shell_started
            && matches!(
                state.session(self.session).map(|s| &s.state),
                Some(SessionState::Connected)
            );
        let heading = state.host(&self.host).map(session_overlay::heading);
        let shell_steps = session_overlay::shell_steps(state.host_session(&self.host));
        let overlay = if connection_busy {
            None
        } else if !self.terminal.is_alive() {
            Some(Overlay::Closed("Shell exited".into()))
        } else {
            // A new split can wait for its own shell after the shared connection is ready.
            (!self.shared_startup && self.starting_shell())
                .then_some(Overlay::StartingShell { steps: shell_steps })
        };
        let focused = self.focus.is_focused(window);
        if focused != self.was_focused {
            self.was_focused = focused;
            self.terminal.focus_changed(focused);
        }
        let settings = &state.settings;
        let (blinks, cursor_shape) = (
            settings.cursor_blink,
            match settings.cursor_style {
                shcp_core::CursorStyle::Program => None,
                shcp_core::CursorStyle::Block => Some(term::CursorShape::Block),
                shcp_core::CursorStyle::Bar => Some(term::CursorShape::Beam),
                shcp_core::CursorStyle::Underline => Some(term::CursorShape::Underline),
            },
        );
        if blinks && focused && window.is_window_active() && overlay.is_none() && !connection_busy {
            if self.cursor_blink.is_none() {
                self.start_cursor_blink(cx);
            }
        } else {
            self.cursor_blink = None;
            self.cursor_visible = true;
        }
        let element = TerminalElement {
            view: cx.entity(),
            terminal: self.terminal.clone(),
            font,
            font_size,
            focused,
            // The card waiting for the shell lets the terminal through, which has nothing yet.
            cursor_visible: self.cursor_visible
                && !matches!(overlay, Some(Overlay::StartingShell { .. })),
            cursor_shape,
            metrics: self.metrics.clone(),
            theme: theme.clone(),
            hovered_link: self.hovered_link.as_ref().map(|l| (l.start, l.end)),
            hold_size: self.hold_size,
        };
        let link_url = self.hovered_link.as_ref().map(|link| link.url.clone());
        let terminal = self.terminal_area(element, link_url.is_some(), cx);
        // Outside the terminal: a key pressed in the prompt must never reach the shell.
        let overlay =
            overlay.map(|overlay| self.overlay_card(overlay, heading, &theme, window, cx));
        let bar = self.scroll_bar(&theme);
        // The search bar is part of this terminal, and a drag ends only where the bar can see it.
        let show_bar = focused
            || self
                .search_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self.scroll_drag.get().is_some();
        div()
            .size_full()
            .relative()
            .child(terminal)
            .when(show_bar, |this| this.child(bar))
            .children(overlay)
            .when(self.terminal.history_pending(), |this| {
                this.child(history_hint(&theme))
            })
            .when_some(link_url, |this, url| this.child(link_hint(&theme, &url)))
            .when(self.search_open, |this| {
                this.child(self.search_bar(&theme, cx))
            })
    }
}

/// The screen is there, the lines above it are still on their way.
fn history_hint(theme: &Theme) -> impl IntoElement + use<> {
    div()
        .absolute()
        .top(px(8.))
        .right(px(16.))
        .flex()
        .items_center()
        .gap(px(6.))
        .px(px(8.))
        .py(px(3.))
        .rounded(px(crate::theme::RADIUS_SMALL))
        .map(|this| crate::panel::floating(this, theme, theme.border))
        .text_size(crate::theme::ui_px(12.))
        .text_color(theme.text_muted)
        .child(
            crate::widgets::icon::Icon::new(IconName::Spinner)
                .size(px(11.))
                .color(theme.text_disabled)
                .spin(),
        )
        .child("Loading history")
}

/// Shows where a link really goes: its text can say anything. The outer box gives the text a
/// width to shorten to; alone it would shrink to nothing.
fn link_hint(theme: &Theme, url: &str) -> impl IntoElement + use<> {
    div()
        .absolute()
        .left(px(8.))
        .right(px(8.))
        .bottom(px(8.))
        .flex()
        .child(
            div()
                .min_w_0()
                .px(px(8.))
                .py(px(3.))
                .truncate()
                .rounded(px(crate::theme::RADIUS_SMALL))
                .map(|this| crate::panel::floating(this, theme, theme.border))
                .text_size(crate::theme::ui_px(12.))
                .text_color(theme.text_muted)
                .child(format!("Ctrl+click to open {url}")),
        )
}
