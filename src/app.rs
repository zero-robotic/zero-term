use crate::{
    input,
    palette::{self, ACCENT, BG},
    terminal::Session,
    text::TextPainter,
};
use alacritty_terminal::{
    event::WindowSize,
    grid::Scroll,
    index::{Column, Line, Point as TermPoint, Side},
    selection::{Selection, SelectionType},
    term::{cell::Flags, TermMode},
    vte::ansi::CursorShape,
};
use std::time::Duration;
use zui_api::{
    action::ActionId,
    clipboard::Clipboard,
    layout::{Dimension, Edges},
};
use zui_app::{clipboard::NativeClipboard, Application, ApplicationError};
use zui_core::Tree;
use zui_input::{InputEvent, Key, KeyInput, Modifiers, PointerButton, ScrollDelta};
use zui_layout::TaffyLayout;
use zui_paint::{Painter, Path, Scene};
use zui_platform::{ImeRequest, ImeSessionId, WindowAction, WindowEvent, WindowMetrics};
use zui_types::{Color, Point, Rect, Size};
use zui_widgets::{TabChanged, TabCloseRequested, TabId, TabOption, TabsView};

const BAR: f64 = 38.0;
const PAD: f64 = 12.0;
const POLL: Duration = Duration::from_millis(16);

// Shared geometry keeps the browser-style chrome and pointer targets aligned.
fn rounded_rect(x: f64, y: f64, w: f64, h: f64, radius: f64) -> Path {
    let r = radius.min(w / 2.0).min(h / 2.0);
    let mut p = Path::new();
    p.move_to(Point::new(x + r, y));
    p.line_to(Point::new(x + w - r, y));
    p.quad_to(Point::new(x + w, y), Point::new(x + w, y + r));
    p.line_to(Point::new(x + w, y + h - r));
    p.quad_to(Point::new(x + w, y + h), Point::new(x + w - r, y + h));
    p.line_to(Point::new(x + r, y + h));
    p.quad_to(Point::new(x, y + h), Point::new(x, y + h - r));
    p.line_to(Point::new(x, y + r));
    p.quad_to(Point::new(x, y), Point::new(x + r, y));
    p.close();
    p
}

pub struct TerminalApp {
    tabs: Vec<Session>,
    tab_ids: Vec<TabId>,
    tab_tree: Option<Tree>,
    tab_layout: TaffyLayout,
    active: usize,
    next_id: usize,
    ime_generation: u64,
    shell: Option<alacritty_terminal::tty::Shell>,
    mouse_button: Option<u8>,
    scroll_remainder: f64,
    text: TextPainter,
    ui_text: TextPainter,
    font_families: Vec<String>,
    viewport: Size,
    scale: f64,
    pointer: Point,
    selecting: bool,
    modifiers: Modifiers,
    focused: bool,
    preedit: String,
    notice: String,
    blink: bool,
    settings_open: bool,
    cursor_blink: bool,
    clipboard: NativeClipboard,
    smoke: Option<Duration>,
}
impl TerminalApp {
    pub fn new(smoke: Option<Duration>) -> Result<Self, ApplicationError> {
        Self::with_shell(smoke, None)
    }
    fn with_shell(
        smoke: Option<Duration>,
        shell: Option<alacritty_terminal::tty::Shell>,
    ) -> Result<Self, ApplicationError> {
        let mut text = TextPainter::new()?;
        text.configure_weight_from_env()?;
        let font_families = text.font_families();
        let mut app = Self {
            tabs: Vec::new(),
            tab_ids: Vec::new(),
            tab_tree: None,
            tab_layout: TaffyLayout::default(),
            active: 0,
            next_id: 1,
            ime_generation: 0,
            shell,
            mouse_button: None,
            scroll_remainder: 0.0,
            text,
            ui_text: TextPainter::new()?,
            font_families,
            viewport: Size::new(1000.0, 680.0),
            scale: 1.0,
            pointer: Point::ZERO,
            selecting: false,
            modifiers: Modifiers::default(),
            focused: true,
            preedit: String::new(),
            notice: String::new(),
            blink: true,
            settings_open: false,
            cursor_blink: false,
            clipboard: NativeClipboard::default(),
            smoke,
        };
        app.add_tab()?;
        Ok(app)
    }
    fn dimensions(&self) -> WindowSize {
        WindowSize {
            num_cols: ((self.viewport.width - PAD * 2.0) / self.text.cell_width)
                .floor()
                .clamp(2.0, 1000.0) as u16,
            num_lines: ((self.viewport.height - BAR - PAD * 2.0) / self.text.cell_height)
                .floor()
                .clamp(1.0, 500.0) as u16,
            cell_width: (self.text.cell_width * self.scale).round().max(1.0) as u16,
            cell_height: (self.text.cell_height * self.scale).round().max(1.0) as u16,
        }
    }
    fn add_tab(&mut self) -> Result<(), ApplicationError> {
        let session = Session::new(
            format!("Shell {}", self.next_id),
            self.dimensions(),
            self.shell.clone(),
        )?;
        self.tab_ids.push(TabId(self.next_id as u64));
        self.next_id += 1;
        self.tabs.push(session);
        self.switch(self.tabs.len() - 1);
        Ok(())
    }
    fn switch(&mut self, index: usize) {
        self.active = index;
        self.ime_generation += 1;
        self.mouse_button = None;
        self.scroll_remainder = 0.0;
        self.preedit.clear();
        self.selecting = false;
        self.notice.clear();
    }
    fn close(&mut self, index: usize) {
        self.tabs.remove(index);
        self.tab_ids.remove(index);
        let next = if index < self.active {
            self.active - 1
        } else {
            self.active.min(self.tabs.len().saturating_sub(1))
        };
        self.switch(next);
    }
    fn tab_strip_width(&self) -> f64 {
        (self.viewport.width - 104.0)
            .max(1.0)
            .min(240.0 * self.tabs.len().max(1) as f64)
    }
    fn sync_tab_tree(&mut self) -> Result<(), ApplicationError> {
        let options = self
            .tabs
            .iter()
            .zip(&self.tab_ids)
            .map(|(session, id)| {
                let title: String = session.title.chars().filter(|c| !c.is_control()).collect();
                TabOption::new(
                    *id,
                    if session.exited {
                        format!("{title} · done")
                    } else {
                        title
                    },
                )
            })
            .collect();
        let mut tabs = TabsView::themed(
            &zui_theme::Theme::desktop_dark(),
            options,
            vec![self.ui_text.font_family().to_owned()],
            self.tab_ids.get(self.active).copied(),
            ActionId(1),
        );
        tabs.compact = false;
        tabs.closable = self.tab_ids.iter().copied().collect();
        tabs.text_style.font_size = 14.0;
        tabs.header_style.min_height = 28.0;
        tabs.header_style.padding_y = 2.0;
        tabs.header_style.radius = 10.0;
        for colors in [
            &mut tabs.header_style.normal,
            &mut tabs.header_style.hovered,
            &mut tabs.header_style.pressed,
        ] {
            colors.background = Color::rgb(28, 33, 45);
            colors.text = Color::rgb(166, 175, 191);
            colors.selected_background = Color::rgb(42, 49, 64);
            colors.selected_text = Color::rgb(210, 216, 228);
            colors.border = Color::rgb(32, 38, 51);
        }
        tabs.header_style.hovered.background = Color::rgb(35, 41, 55);
        tabs.layout.width = Dimension::Length(self.tab_strip_width() as f32);
        tabs.layout.height = Dimension::Length(28.0);
        tabs.layout.margin = Edges {
            left: 8.0,
            top: 4.0,
            ..Default::default()
        };
        tabs.header_layout.height = Dimension::Length(28.0);
        tabs.header_layout.min_width = Dimension::Length(0.0);
        tabs.panel_layout.height = Dimension::Length(0.0);
        let view = tabs.build(|_| zui_widgets::column(Vec::new()).build())?;
        if let Some(tree) = &mut self.tab_tree {
            tree.reconcile(view)?;
        } else {
            self.tab_tree = Some(Tree::from_view(view, Default::default())?);
        }
        self.tab_tree.as_mut().unwrap().layout_with_text(
            &mut self.tab_layout,
            &mut self.ui_text.service,
            Size::new(self.viewport.width, BAR),
        )?;
        Ok(())
    }
    fn dispatch_tabs(&mut self, event: InputEvent) -> Result<(), ApplicationError> {
        self.sync_tab_tree()?;
        let result = self.tab_tree.as_mut().unwrap().dispatch_input(event)?;
        for action in result.actions {
            if let Some(change) = action.action.payload::<TabChanged>() {
                if let Some(index) = self.tab_ids.iter().position(|id| *id == change.selected) {
                    self.switch(index);
                }
            } else if let Some(close) = action.action.payload::<TabCloseRequested>() {
                if let Some(index) = self.tab_ids.iter().position(|id| *id == close.id) {
                    self.close(index);
                }
            }
        }
        Ok(())
    }
    fn add_rect(&self) -> Rect {
        Rect::new(12.0 + self.tab_strip_width(), 4.0, 32.0, 28.0)
    }
    fn settings_rect(&self) -> Rect {
        Rect::new((self.viewport.width - 30.0).max(0.0), 6.0, 24.0, 24.0)
    }
    fn dialog_geometry(&self) -> (f64, f64, f64, f64) {
        let w = (self.viewport.width - 24.0).clamp(0.0, 520.0);
        let h = (self.viewport.height - 24.0).clamp(0.0, 360.0);
        (
            (self.viewport.width - w) / 2.0,
            (self.viewport.height - h) / 2.0,
            w,
            h,
        )
    }
    fn dialog_done_rect(&self) -> Rect {
        let (x, y, w, h) = self.dialog_geometry();
        Rect::new(
            x + (w - 100.0).max(0.0),
            y + (h - 52.0).max(0.0),
            80.0_f64.min(w),
            32.0,
        )
    }
    fn dialog_toggle_rect(&self) -> Rect {
        let (x, y, w, h) = self.dialog_geometry();
        Rect::new(
            x + 16.0,
            y + 66.0,
            (w - 32.0).max(0.0),
            (h - 130.0).clamp(0.0, 40.0),
        )
    }
    fn font_control_rect(&self, index: usize) -> Rect {
        let (x, y, w, _) = self.dialog_geometry();
        Rect::new(
            x + if index.is_multiple_of(2) {
                20.0
            } else {
                (w - 52.0).max(20.0)
            },
            y + if index < 2 { 122.0 } else { 174.0 },
            32.0,
            32.0,
        )
    }
    fn change_font(&mut self, direction: isize, size_delta: f32) {
        let current = self
            .font_families
            .iter()
            .position(|f| f == self.text.font_family())
            .unwrap_or(0);
        if self.font_families.is_empty() {
            return;
        }
        let next =
            (current as isize + direction).rem_euclid(self.font_families.len() as isize) as usize;
        let family = if direction == 0 {
            self.text.font_family().to_owned()
        } else {
            self.font_families[next].clone()
        };
        match self
            .text
            .configure(&family, self.text.font_size() + size_delta)
        {
            Ok(()) => {
                self.notice.clear();
                self.preedit.clear();
                self.ime_generation += 1;
                let size = self.dimensions();
                for tab in &mut self.tabs {
                    tab.resize(size);
                }
            }
            Err(e) => self.notice = format!("Font: {e}"),
        }
    }
    fn set_settings_open(&mut self, open: bool) {
        if let Some(tree) = &mut self.tab_tree {
            tree.cancel_input();
        }
        self.settings_open = open;
        self.ime_generation += 1;
        self.preedit.clear();
        self.selecting = false;
        self.mouse_button = None;
    }
    fn paint_settings(&mut self, painter: &mut Painter<'_>) -> Result<(), ApplicationError> {
        let (x, y, w, h) = self.dialog_geometry();
        // An opaque backdrop prevents terminal text competing with the dialog.
        painter.fill_rect(
            Rect::new(
                0.0,
                BAR,
                self.viewport.width,
                (self.viewport.height - BAR).max(0.0),
            ),
            Color::rgb(34, 32, 46),
        );
        painter.fill(rounded_rect(x, y, w, h, 16.0), Color::rgb(250, 248, 255));
        let ink = Color::rgb(89, 83, 108);
        let mut result = Ok(());
        painter.with_clip(Path::rectangle(Rect::new(x, y, w, h)), |p| {
            result = (|| {
                self.ui_text.paint(p, "Settings", x + 20.0, y + 20.0, ink)?;
                let toggle = self.dialog_toggle_rect();
                p.fill(Path::rectangle(toggle), Color::rgb(233, 228, 245));
                self.ui_text.paint(
                    p,
                    if self.cursor_blink {
                        "[x] Blink cursor"
                    } else {
                        "[ ] Blink cursor"
                    },
                    x + 24.0,
                    y + 76.0,
                    ink,
                )?;
                for (i, label) in ["<", ">", "-", "+"].iter().enumerate() {
                    let rect = self.font_control_rect(i);
                    p.fill(Path::rectangle(rect), Color::rgb(233, 228, 245));
                    let bx = x + if i.is_multiple_of(2) {
                        30.0
                    } else {
                        (w - 42.0).max(30.0)
                    };
                    self.ui_text
                        .paint(p, label, bx, y + if i < 2 { 128.0 } else { 180.0 }, ink)?;
                }
                let limit = ((w - 136.0) / self.ui_text.cell_width).max(0.0) as usize;
                let family: String = self.text.font_family().chars().take(limit).collect();
                self.ui_text.paint(p, &family, x + 68.0, y + 128.0, ink)?;
                self.ui_text.paint(
                    p,
                    &format!("Font size: {}", self.text.font_size()),
                    x + 68.0,
                    y + 180.0,
                    ink,
                )?;
                self.ui_text.paint(
                    p,
                    "Use a monospace font for terminal text.",
                    x + 20.0,
                    y + 222.0,
                    ink,
                )?;
                let message: String = if self.notice.is_empty() {
                    if self.font_families.len() <= 1 {
                        "Discovering monospace fonts..."
                    } else {
                        "Session only. Arrows: font / size"
                    }
                } else {
                    &self.notice
                }
                .chars()
                .take(((w - 40.0) / self.ui_text.cell_width).max(0.0) as usize)
                .collect();
                self.ui_text.paint(p, &message, x + 20.0, y + 250.0, ink)?;
                p.fill(
                    Path::rectangle(self.dialog_done_rect()),
                    Color::rgb(133, 111, 190),
                );
                self.ui_text.paint(
                    p,
                    "Done",
                    x + (w - 100.0).max(0.0) + 22.0,
                    y + (h - 52.0).max(0.0) + 6.0,
                    Color::WHITE,
                )
            })();
        });
        result
    }
    fn term_rect(&self) -> Rect {
        Rect::new(
            PAD,
            BAR + PAD,
            (self.viewport.width - PAD * 2.0).max(0.0),
            (self.viewport.height - BAR - PAD * 2.0).max(0.0),
        )
    }
    fn point_in_grid(&self, p: Point) -> (TermPoint, Side) {
        let size = self.dimensions();
        let x = ((p.x - PAD) / self.text.cell_width).max(0.0);
        let row = ((p.y - BAR - PAD) / self.text.cell_height)
            .floor()
            .clamp(0.0, f64::from(size.num_lines - 1)) as i32;
        let offset = self.tabs[self.active].term.lock().grid().display_offset() as i32;
        (
            TermPoint::new(
                Line(row - offset),
                Column((x as usize).min(usize::from(size.num_cols - 1))),
            ),
            if x.fract() < 0.5 {
                Side::Left
            } else {
                Side::Right
            },
        )
    }
    fn copy(&mut self) {
        let text = self.tabs[self.active].term.lock().selection_to_string();
        if let Some(text) = text {
            self.notice = match self.clipboard.write_text(&text) {
                Ok(()) => "Selection copied".into(),
                Err(e) => e.to_string(),
            };
        }
    }
    fn paste(&mut self) {
        // Preserve the existing unrestricted paste size; zui requires an explicit limit.
        match self.clipboard.read_text(usize::MAX) {
            Ok(text) => {
                let bracketed = self.tabs[self.active]
                    .term
                    .lock()
                    .mode()
                    .contains(TermMode::BRACKETED_PASTE);
                self.tabs[self.active].input(input::paste(&text, bracketed));
            }
            Err(e) => self.notice = e.to_string(),
        }
    }
    fn keyboard(&mut self, key: KeyInput) {
        self.modifiers = key.modifiers;
        if !key.pressed {
            return;
        }
        let m = key.modifiers;
        let shortcut = m.super_key || (m.control && m.shift);
        if shortcut {
            if let Key::Character(s) = &key.key {
                match s.to_ascii_lowercase().as_str() {
                    "t" => {
                        if !key.repeat {
                            if let Err(e) = self.add_tab() {
                                self.notice = e.to_string();
                            }
                        }
                        return;
                    }
                    "w" => {
                        if !key.repeat {
                            self.close(self.active);
                        }
                        return;
                    }
                    "c" => {
                        self.copy();
                        return;
                    }
                    "v" => {
                        self.paste();
                        return;
                    }
                    n if n.len() == 1 && ("1"..="9").contains(&n) => {
                        let index = n.parse::<usize>().unwrap() - 1;
                        if index < self.tabs.len() {
                            self.switch(index);
                        }
                        return;
                    }
                    _ => {}
                }
            }
        }
        if m.control && key.key == Key::Tab {
            let count = self.tabs.len();
            self.switch((self.active + if m.shift { count - 1 } else { 1 }) % count);
            return;
        }
        if m.shift && matches!(key.key, Key::PageUp | Key::PageDown) {
            let scroll = if key.key == Key::PageUp {
                Scroll::PageUp
            } else {
                Scroll::PageDown
            };
            self.tabs[self.active].term.lock().scroll_display(scroll);
            return;
        }
        if !self.preedit.is_empty() {
            return;
        }
        let mode = *self.tabs[self.active].term.lock().mode();
        if let Some(bytes) = input::encode(&key, mode) {
            self.tabs[self.active].input(bytes);
        }
    }
    fn mouse_report(&self, button: u8, pressed: bool) -> bool {
        let term = self.tabs[self.active].term.lock();
        let mode = *term.mode();
        if self.modifiers.shift
            || !mode.intersects(TermMode::MOUSE_MODE)
            || !self.term_rect().contains(self.pointer)
        {
            return false;
        }
        let col = ((self.pointer.x - PAD) / self.text.cell_width) as usize + 1;
        let row = ((self.pointer.y - BAR - PAD) / self.text.cell_height) as usize + 1;
        let modifiers = u8::from(self.modifiers.shift) * 4
            + u8::from(self.modifiers.alt) * 8
            + u8::from(self.modifiers.control) * 16;
        let bytes = if mode.contains(TermMode::SGR_MOUSE) {
            format!(
                "\x1b[<{};{col};{row}{}",
                button + modifiers,
                if pressed { 'M' } else { 'm' }
            )
            .into_bytes()
        } else if col < 224 && row < 224 {
            vec![
                27,
                b'[',
                b'M',
                32 + if pressed {
                    button + modifiers
                } else {
                    3 + modifiers
                },
                32 + col as u8,
                32 + row as u8,
            ]
        } else {
            return true;
        };
        drop(term);
        self.tabs[self.active].write(bytes);
        true
    }
    fn input(&mut self, event: InputEvent) {
        if self.settings_open {
            match event {
                InputEvent::ModifiersChanged(m) => self.modifiers = m,
                InputEvent::PointerMoved(p) => self.pointer = p,
                InputEvent::PointerLeft => self.pointer = Point::new(-1.0, -1.0),
                InputEvent::Key(key) if key.pressed && !key.repeat => match key.key {
                    Key::Escape | Key::Enter => self.set_settings_open(false),
                    Key::ArrowLeft => self.change_font(-1, 0.0),
                    Key::ArrowRight => self.change_font(1, 0.0),
                    Key::ArrowUp => self.change_font(0, 1.0),
                    Key::ArrowDown => self.change_font(0, -1.0),
                    Key::Space => {
                        self.cursor_blink = !self.cursor_blink;
                        self.blink = true;
                    }
                    _ => {}
                },
                InputEvent::PointerButton {
                    button: PointerButton::Primary,
                    pressed: true,
                    position,
                } => {
                    if let Some(p) = position {
                        self.pointer = p;
                    }
                    if self.dialog_done_rect().contains(self.pointer)
                        || self.settings_rect().contains(self.pointer)
                    {
                        self.set_settings_open(false);
                    } else if let Some(i) =
                        (0..4).find(|&i| self.font_control_rect(i).contains(self.pointer))
                    {
                        match i {
                            0 => self.change_font(-1, 0.0),
                            1 => self.change_font(1, 0.0),
                            2 => self.change_font(0, -1.0),
                            _ => self.change_font(0, 1.0),
                        }
                    } else if self.dialog_toggle_rect().contains(self.pointer) {
                        self.cursor_blink = !self.cursor_blink;
                        self.blink = true;
                    }
                }
                _ => {}
            }
            return;
        }
        if matches!(
            &event,
            InputEvent::PointerMoved(_)
                | InputEvent::PointerButton { .. }
                | InputEvent::PointerLeft
        ) {
            if let Err(error) = self.dispatch_tabs(event.clone()) {
                self.notice = error.to_string();
            }
            if self.tabs.is_empty() {
                return;
            }
        }
        match event {
            InputEvent::Key(key) => self.keyboard(key),
            InputEvent::ModifiersChanged(m) => self.modifiers = m,
            InputEvent::ImePreedit { text, .. } => self.preedit = text,
            InputEvent::ImeDisabled => self.preedit.clear(),
            InputEvent::ImeCommit(text) => {
                self.preedit.clear();
                self.tabs[self.active].input(text.into_bytes());
            }
            InputEvent::PointerLeft => {
                self.pointer = Point::new(-1.0, -1.0);
            }
            InputEvent::PointerMoved(p) => {
                self.pointer = p;
                let mode = *self.tabs[self.active].term.lock().mode();
                if mode.contains(TermMode::MOUSE_MOTION)
                    || (mode.contains(TermMode::MOUSE_DRAG) && self.mouse_button.is_some())
                {
                    self.mouse_report(32 + self.mouse_button.unwrap_or(3), true);
                }
                if self.selecting {
                    let (point, side) = self.point_in_grid(p);
                    if let Some(selection) = self.tabs[self.active].term.lock().selection.as_mut() {
                        selection.update(point, side);
                    }
                }
            }
            InputEvent::PointerButton {
                button,
                pressed,
                position,
            } => {
                if let Some(p) = position {
                    self.pointer = p;
                }
                let code = match button {
                    PointerButton::Primary => 0,
                    PointerButton::Middle => 1,
                    _ => 2,
                };
                self.mouse_button = if pressed { Some(code) } else { None };
                if self.pointer.y < BAR {
                    if pressed && button == PointerButton::Primary {
                        if self.settings_rect().contains(self.pointer) {
                            self.set_settings_open(true);
                        } else if self.add_rect().contains(self.pointer) {
                            if let Err(e) = self.add_tab() {
                                self.notice = e.to_string();
                            }
                        }
                    }
                } else if self.mouse_report(
                    match button {
                        PointerButton::Primary => 0,
                        PointerButton::Middle => 1,
                        _ => 2,
                    },
                    pressed,
                ) {
                    self.selecting = false;
                } else if button == PointerButton::Primary {
                    self.selecting = pressed && self.term_rect().contains(self.pointer);
                    if self.selecting {
                        let (point, side) = self.point_in_grid(self.pointer);
                        self.tabs[self.active].term.lock().selection =
                            Some(Selection::new(SelectionType::Simple, point, side));
                    }
                }
                if !pressed {
                    self.selecting = false;
                }
            }
            InputEvent::Scroll(delta) => {
                let lines = match delta {
                    ScrollDelta::Lines { y, .. } => y * 3.0,
                    ScrollDelta::Pixels { y, .. } => y / self.text.cell_height,
                };
                self.scroll_remainder += lines;
                let lines = self.scroll_remainder.trunc();
                self.scroll_remainder -= lines;
                if lines != 0.0 {
                    if self.mouse_report(if lines > 0.0 { 64 } else { 65 }, true) {
                        return;
                    }
                    let mut term = self.tabs[self.active].term.lock();
                    if term.mode().contains(TermMode::ALT_SCREEN) {
                        drop(term);
                        let key = if lines > 0.0 { b"\x1bOA" } else { b"\x1bOB" };
                        self.tabs[self.active]
                            .write(key.repeat(lines.abs().ceil().min(20.0) as usize));
                    } else {
                        term.scroll_display(Scroll::Delta(lines.round() as i32));
                    }
                }
            }
            _ => {}
        }
    }
    fn paint_terminal(&mut self, painter: &mut Painter<'_>) -> Result<(), ApplicationError> {
        let session = &self.tabs[self.active];
        // Copy visible cells, then release the lock before shaping text or submitting graphics.
        let (cells, cursor, offset, selection, colors, images) = {
            let term = session.term.lock();
            let content = term.renderable_content();
            (
                content
                    .display_iter
                    .map(|c| (c.point, c.cell.clone()))
                    .collect::<Vec<_>>(),
                content.cursor,
                content.display_offset,
                content.selection,
                *content.colors,
                session.graphics.snapshot(
                    content.display_offset,
                    term.mode().contains(TermMode::ALT_SCREEN),
                    (self.text.cell_width, self.text.cell_height),
                    self.term_rect(),
                ),
            )
        };
        let cw = self.text.cell_width;
        let ch = self.text.cell_height;
        let image_origin = Point::new(PAD, BAR + PAD);
        for image in images.iter().filter(|i| i.z < -1_073_741_824) {
            image.paint(painter, image_origin);
        }
        for (point, cell) in &cells {
            let row = point.line.0 + offset as i32;
            if row < 0 {
                continue;
            }
            let mut bg = palette::resolve(
                if cell.flags.contains(Flags::INVERSE) {
                    cell.fg
                } else {
                    cell.bg
                },
                &colors,
            );
            if selection.as_ref().is_some_and(|s| s.contains(*point)) {
                bg = Color::rgb(57, 77, 112);
            }
            if bg != BG {
                painter.fill_rect(
                    Rect::new(
                        PAD + point.column.0 as f64 * cw,
                        BAR + PAD + f64::from(row) * ch,
                        cw,
                        ch,
                    ),
                    bg,
                );
            }
        }
        for image in images.iter().filter(|i| i.z >= -1_073_741_824 && i.z < 0) {
            image.paint(painter, image_origin);
        }
        let cursor_cell = cells
            .iter()
            .find(|(point, _)| *point == cursor.point)
            .map(|(_, cell)| cell.clone());
        for (point, cell) in cells {
            let row = point.line.0 + offset as i32;
            if row < 0 {
                continue;
            }
            let x = PAD + point.column.0 as f64 * cw;
            let y = BAR + PAD + f64::from(row) * ch;
            let width = if cell.flags.contains(Flags::WIDE_CHAR) {
                2.0 * cw
            } else {
                cw
            };
            let mut fg = palette::resolve(cell.fg, &colors);
            let mut bg = palette::resolve(cell.bg, &colors);
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if cell.flags.contains(Flags::DIM) {
                fg = Color::rgb(fg.r / 2, fg.g / 2, fg.b / 2);
            }
            if !cell.flags.intersects(
                Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER | Flags::HIDDEN,
            ) && cell.c != ' '
                && !cell.c.is_control()
            {
                let mut value = cell.c.to_string();
                if let Some(extra) = cell.zerowidth() {
                    value.extend(extra);
                }
                self.text.paint_styled_cell(
                    painter,
                    &value,
                    Point::new(x, y),
                    fg,
                    cell.flags.into(),
                )?;
            }
            if cell.flags.intersects(Flags::ALL_UNDERLINES) {
                painter.fill_rect(Rect::new(x, y + ch - 2.0, width, 1.0), fg);
            }
            if cell.flags.contains(Flags::STRIKEOUT) {
                painter.fill_rect(Rect::new(x, y + ch * 0.55, width, 1.0), fg);
            }
        }
        for image in images.iter().filter(|i| i.z >= 0) {
            image.paint(painter, image_origin);
        }
        let row = cursor.point.line.0 + offset as i32;
        if row >= 0
            && row < i32::from(session.size.num_lines)
            && cursor.shape != CursorShape::Hidden
            && (self.blink || !self.focused || !self.preedit.is_empty())
        {
            let x = PAD + cursor.point.column.0 as f64 * cw;
            let y = BAR + PAD + f64::from(row) * ch;
            let wide = cursor_cell
                .as_ref()
                .is_some_and(|cell| cell.flags.contains(Flags::WIDE_CHAR));
            painter.fill_rect(
                Rect::new(x, y, if wide { 2.0 * cw } else { cw }, ch),
                ACCENT,
            );
            // Redraw the cell over the solid cursor so text remains readable.
            if let Some(cell) = cursor_cell.as_ref().filter(|cell| {
                cell.c != ' ' && !cell.c.is_control() && !cell.flags.contains(Flags::HIDDEN)
            }) {
                let mut value = cell.c.to_string();
                if let Some(extra) = cell.zerowidth() {
                    value.extend(extra);
                }
                // Only recolor ink inside the cursor; normal text may overhang
                // its cell and must not be repainted outside this rectangle.
                let mut result = Ok(());
                painter.with_clip(
                    Path::rectangle(Rect::new(x, y, if wide { 2.0 * cw } else { cw }, ch)),
                    |p| {
                        result = self.text.paint_styled_cell(
                            p,
                            &value,
                            Point::new(x, y),
                            BG,
                            cell.flags.into(),
                        );
                    },
                );
                result?;
            }
            if !self.preedit.is_empty() {
                painter.fill_rect(
                    Rect::new(
                        x,
                        y,
                        (self.preedit.chars().count() as f64 * cw * 2.0)
                            .min(self.viewport.width - x),
                        ch,
                    ),
                    BG,
                );
                self.text
                    .paint_cell(painter, &self.preedit, Point::new(x, y), ACCENT)?;
            }
        }
        Ok(())
    }
}
impl Application for TerminalApp {
    fn background(&self) -> Color {
        BG
    }
    fn ime_request(&self) -> Option<ImeRequest> {
        if self.settings_open || !self.focused || self.tabs.is_empty() {
            return None;
        }
        let term = self.tabs[self.active].term.lock();
        let point = term.grid().cursor.point;
        Some(ImeRequest {
            session: ImeSessionId {
                owner: self.active as u64 + 1,
                generation: self.ime_generation,
            },
            cursor_area: Rect::new(
                PAD + point.column.0 as f64 * self.text.cell_width,
                BAR + PAD + f64::from(point.line.0) * self.text.cell_height,
                self.text.cell_width,
                self.text.cell_height,
            ),
        })
    }
    fn update(
        &mut self,
        event: WindowEvent,
        metrics: WindowMetrics,
        elapsed: Duration,
    ) -> Result<WindowAction, ApplicationError> {
        if self.tabs.is_empty()
            || self.smoke.is_some_and(|deadline| elapsed >= deadline)
            || event == WindowEvent::CloseRequested
        {
            return Ok(WindowAction::exit());
        }
        let mut redraw = false;
        let size = metrics.logical_size();
        if (size != self.viewport || metrics.scale != self.scale)
            && size.width > 0.0
            && size.height > 0.0
        {
            self.scale = metrics.scale;
            self.viewport = size;
            let dimensions = self.dimensions();
            for tab in &mut self.tabs {
                tab.resize(dimensions);
            }
            redraw = true;
        }
        match event {
            WindowEvent::Input(input) => {
                self.input(input);
                redraw = true;
            }
            WindowEvent::Focused(focused) => {
                self.focused = focused;
                if !focused {
                    if let Some(tree) = &mut self.tab_tree {
                        tree.cancel_input();
                    }
                }
                self.selecting = false;
                self.mouse_button = None;
                if !focused {
                    self.preedit.clear();
                }
                if self.tabs[self.active]
                    .term
                    .lock()
                    .mode()
                    .contains(TermMode::FOCUS_IN_OUT)
                {
                    self.tabs[self.active]
                        .write(if focused { b"\x1b[I" } else { b"\x1b[O" }.to_vec());
                }
                redraw = true;
            }
            _ => {}
        }
        if self.tabs.is_empty() {
            return Ok(WindowAction::exit());
        }
        for tab in &mut self.tabs {
            redraw |= tab.poll();
        }
        if self.settings_open {
            let fonts = self.text.font_families();
            if fonts != self.font_families {
                self.font_families = fonts;
                redraw = true;
            }
        }
        let blink = !self.cursor_blink || elapsed.as_millis() % 1000 < 500;
        redraw |= blink != self.blink;
        self.blink = blink;
        Ok(WindowAction {
            redraw,
            exit: false,
            wake_at: Some(elapsed + POLL),
        })
    }
    fn draw(
        &mut self,
        scene: &mut Scene,
        _metrics: WindowMetrics,
        _elapsed: Duration,
    ) -> Result<(), ApplicationError> {
        scene.clear();
        if self.tabs.is_empty() {
            return Ok(());
        }
        self.sync_tab_tree()?;
        let mut painter = scene.painter();
        let chrome = Color::rgb(28, 33, 45);
        let muted = Color::rgb(137, 148, 168);
        painter.fill_rect(Rect::new(0.0, 0.0, self.viewport.width, BAR), chrome);
        painter.fill_rect(
            Rect::new(0.0, BAR - 1.0, self.viewport.width, 1.0),
            Color::rgb(32, 38, 51),
        );
        painter.append(&self.tab_tree.as_mut().unwrap().scene()?);
        let ax = 28.0 + self.tab_strip_width();
        if self.add_rect().contains(self.pointer) {
            painter.fill(
                rounded_rect(ax - 16.0, 4.0, 32.0, 28.0, 14.0),
                Color::rgb(45, 54, 71),
            );
        }
        let mut plus = Path::new();
        plus.move_to(Point::new(ax - 5.0, 18.0));
        plus.line_to(Point::new(ax + 5.0, 18.0));
        plus.move_to(Point::new(ax, 13.0));
        plus.line_to(Point::new(ax, 23.0));
        painter.stroke(plus, muted, 1.7);
        let sx = (self.viewport.width - 30.0).max(0.0);
        if self.settings_open || self.settings_rect().contains(self.pointer) {
            painter.fill(
                rounded_rect(sx, 6.0, 24.0, 24.0, 7.0),
                Color::rgb(45, 54, 71),
            );
        }
        // Sliders icon remains legible without depending on symbol font coverage.
        for (dy, knob) in [(13.0, 8.0), (18.0, 16.0), (23.0, 10.0)] {
            painter.fill_rect(Rect::new(sx + 5.0, dy, 14.0, 1.2), muted);
            painter.fill(
                rounded_rect(sx + knob - 1.5, dy - 1.5, 3.0, 4.2, 1.5),
                muted,
            );
        }
        let mut error = None;
        painter.with_clip(Path::rectangle(self.term_rect()), |p| {
            if let Err(e) = self.paint_terminal(p) {
                error = Some(e);
            }
        });
        if let Some(e) = error {
            return Err(e);
        }
        if self.settings_open {
            self.paint_settings(&mut painter)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::{grid::Dimensions, tty::Shell, vte::ansi::Processor};
    use zui_paint::{Command, RenderLimits};
    use zui_types::Extent;

    #[test]
    fn tabs_keep_independent_state_resize_and_close_safely() {
        let mut app =
            TerminalApp::with_shell(None, Some(Shell::new("/bin/sh".into(), vec![]))).unwrap();
        app.add_tab().unwrap();
        app.add_tab().unwrap();
        assert_eq!(app.active, 2);
        assert_eq!(app.tabs.len(), 3);
        app.tabs[0].term.lock().grid_mut()[TermPoint::new(Line(0), Column(0))].c = 'A';
        app.tabs[1].term.lock().grid_mut()[TermPoint::new(Line(0), Column(0))].c = 'B';
        app.switch(1);
        assert_eq!(
            app.tabs[app.active].term.lock().grid()[TermPoint::new(Line(0), Column(0))].c,
            'B'
        );
        // Closing a background tab preserves the current shell identity.
        let current = app.tabs[1].term.clone();
        app.close(0);
        assert!(std::sync::Arc::ptr_eq(&app.tabs[app.active].term, &current));
        let metrics = WindowMetrics {
            extent: Extent::new(720, 440),
            scale: 1.0,
            occluded: false,
        };
        app.update(WindowEvent::Resized, metrics, Duration::ZERO)
            .unwrap();
        for tab in &app.tabs {
            assert_eq!(
                tab.term.lock().columns(),
                usize::from(app.dimensions().num_cols)
            );
            assert_eq!(
                tab.term.lock().screen_lines(),
                usize::from(app.dimensions().num_lines)
            );
        }
        app.close(1);
        app.close(0);
        assert!(
            app.update(WindowEvent::Wake, metrics, Duration::ZERO)
                .unwrap()
                .exit
        );
    }

    #[test]
    fn font_settings_resize_all_tabs_without_changing_ui_text() {
        let mut app =
            TerminalApp::with_shell(None, Some(Shell::new("/bin/sh".into(), vec![]))).unwrap();
        app.add_tab().unwrap();
        let old_cols = app.tabs[0].size.num_cols;
        let ui_size = app.ui_text.font_size();
        let family = app.text.font_family().to_owned();
        app.change_font(0, 6.0);
        assert_eq!(app.text.font_size(), 20.0);
        assert_eq!(app.text.font_family(), family);
        assert_eq!(app.ui_text.font_size(), ui_size);
        assert!(app.tabs[0].size.num_cols < old_cols);
        for tab in &app.tabs {
            assert_eq!(tab.size.num_cols, app.dimensions().num_cols);
            assert_eq!(tab.size.num_lines, app.dimensions().num_lines);
        }
        app.change_font(0, 100.0);
        assert_eq!(app.text.font_size(), 32.0);
        app.change_font(0, -100.0);
        assert_eq!(app.text.font_size(), 8.0);
        app.change_font(1, 0.0);
        assert!(app.notice.is_empty());
    }

    #[test]
    fn settings_dialog_is_modal_and_restores_terminal_ime() {
        let mut app =
            TerminalApp::with_shell(None, Some(Shell::new("/bin/sh".into(), vec![]))).unwrap();
        app.input(InputEvent::PointerButton {
            button: PointerButton::Primary,
            pressed: true,
            position: Some(Point::new(982.0, 18.0)),
        });
        assert!(app.settings_open);
        assert!(!app.cursor_blink);
        assert!(app.ime_request().is_none());
        app.input(InputEvent::ImePreedit {
            text: "ignored".into(),
            cursor: None,
        });
        assert!(app.preedit.is_empty());
        app.input(InputEvent::Key(KeyInput {
            key: Key::Character("t".into()),
            pressed: true,
            repeat: false,
            text: None,
            modifiers: Modifiers {
                super_key: true,
                ..Default::default()
            },
        }));
        assert_eq!(app.tabs.len(), 1);
        app.input(InputEvent::Key(KeyInput {
            key: Key::Space,
            pressed: true,
            repeat: false,
            text: Some(" ".into()),
            modifiers: Modifiers::default(),
        }));
        assert!(app.cursor_blink);
        app.input(InputEvent::Key(KeyInput {
            key: Key::Space,
            pressed: true,
            repeat: false,
            text: Some(" ".into()),
            modifiers: Modifiers::default(),
        }));
        assert!(!app.cursor_blink);
        let mut scene = Scene::new();
        let metrics = WindowMetrics {
            extent: Extent::new(1000, 680),
            scale: 1.0,
            occluded: false,
        };
        app.draw(&mut scene, metrics, Duration::ZERO).unwrap();
        scene.validate(RenderLimits::default()).unwrap();
        app.input(InputEvent::Key(KeyInput {
            key: Key::Escape,
            pressed: true,
            repeat: false,
            text: None,
            modifiers: Modifiers::default(),
        }));
        assert!(!app.settings_open);
        assert!(app.ime_request().is_some());
        app.update(WindowEvent::Wake, metrics, Duration::from_millis(750))
            .unwrap();
        assert!(app.blink);
    }

    #[test]
    fn tab_chrome_clicks_match_visible_controls() {
        let mut app =
            TerminalApp::with_shell(None, Some(Shell::new("/bin/sh".into(), vec![]))).unwrap();
        let click = |app: &mut TerminalApp, x, y| {
            app.input(InputEvent::PointerButton {
                button: PointerButton::Primary,
                pressed: true,
                position: Some(Point::new(x, y)),
            });
            app.input(InputEvent::PointerButton {
                button: PointerButton::Primary,
                pressed: false,
                position: Some(Point::new(x, y)),
            });
        };
        // Empty top padding must not create or switch a tab.
        click(&mut app, 270.0, 2.0);
        assert_eq!(app.tabs.len(), 1);
        click(&mut app, 268.0, 24.0);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active, 1);
        click(&mut app, 60.0, 24.0);
        assert_eq!(app.active, 0);
        click(&mut app, 228.0, 24.0);
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.active, 0);
        // Shrinking the window moves the add target with its drawing.
        app.viewport = Size::new(180.0, 400.0);
        click(&mut app, 104.0, 24.0);
        assert_eq!(app.tabs.len(), 2);
    }

    #[test]
    fn zui_tabs_cancel_close_and_keep_stable_session_ids() {
        let mut app =
            TerminalApp::with_shell(None, Some(Shell::new("/bin/sh".into(), vec![]))).unwrap();
        app.add_tab().unwrap();
        app.add_tab().unwrap();
        let selected_id = app.tab_ids[2];
        let selected_term = app.tabs[2].term.clone();
        let pointer = |app: &mut TerminalApp, x, y, pressed| {
            app.input(InputEvent::PointerButton {
                button: PointerButton::Primary,
                pressed,
                position: Some(Point::new(x, y)),
            });
        };
        // Releasing outside a close button cancels the request.
        pointer(&mut app, 238.0, 18.0, true);
        pointer(&mut app, 238.0, 50.0, false);
        assert_eq!(app.tabs.len(), 3);
        pointer(&mut app, 238.0, 18.0, true);
        pointer(&mut app, 238.0, 18.0, false);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.tab_ids[app.active], selected_id);
        assert!(std::sync::Arc::ptr_eq(
            &app.tabs[app.active].term,
            &selected_term
        ));
        app.add_tab().unwrap();
        assert!(app.tab_ids[2].0 > selected_id.0);
        // Modal transitions cancel any outstanding widget capture.
        pointer(&mut app, 238.0, 18.0, true);
        app.set_settings_open(true);
        app.set_settings_open(false);
        pointer(&mut app, 238.0, 18.0, false);
        assert_eq!(app.tabs.len(), 3);
    }

    #[test]
    fn tabs_preserve_alignment_without_painting_control_glyphs() {
        let mut app = TerminalApp::with_shell(
            None,
            Some(Shell::new(
                "/bin/sh".into(),
                vec!["-c".into(), "exit".into()],
            )),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !app.tabs[0].exited && std::time::Instant::now() < deadline {
            app.tabs[0].poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.tabs[0].exited);
        let mut parser: Processor = Processor::new();
        {
            let mut term = app.tabs[0].term.lock();
            parser.advance(&mut *term, b"\x1b[2J\x1b[Hreal\t0m0.000s\x1b[1;5H");
            assert_eq!(term.grid()[TermPoint::new(Line(0), Column(4))].c, '\t');
            assert_eq!(term.grid()[TermPoint::new(Line(0), Column(8))].c, '0');
        }
        app.blink = true;
        let mut scene = Scene::new();
        app.paint_terminal(&mut scene.painter()).unwrap();
        let glyphs: Vec<_> = scene
            .commands()
            .iter()
            .filter_map(|command| match command {
                Command::Glyphs {
                    color, transform, ..
                } => Some((color, transform)),
                _ => None,
            })
            .collect();
        // Only printable characters produce ink, including when the cursor sits on the tab.
        assert_eq!(glyphs.len(), 12);
        assert!(glyphs.iter().all(|(color, _)| **color == palette::FG));
        for ((_, transform), col) in glyphs.iter().zip((0..4).chain(8..16)) {
            assert!((transform.0[4] - PAD - f64::from(col) * app.text.cell_width).abs() < 0.001);
        }
    }

    #[test]
    fn mixed_grid_wraps_and_cursor_reuses_the_original_glyphs() {
        let mut app = TerminalApp::with_shell(
            None,
            Some(Shell::new(
                "/bin/sh".into(),
                vec!["-c".into(), "exit".into()],
            )),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !app.tabs[0].exited && std::time::Instant::now() < deadline {
            app.tabs[0].poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.tabs[0].exited);
        let family = app.text.font_family().to_owned();
        for size in [14.0, 24.0] {
            app.text.configure(&family, size).unwrap();
            let mut dimensions = app.dimensions();
            dimensions.num_cols = 8;
            dimensions.num_lines = 4;
            app.tabs[0].resize(dimensions);
            let mut parser: Processor = Processor::new();
            {
                let mut term = app.tabs[0].term.lock();
                parser.advance(
                    &mut *term,
                    "\x1b[2J\x1b[HA中e\u{301}，ZQ文\x1b[2D".as_bytes(),
                );
                assert_eq!(term.grid().cursor.point, TermPoint::new(Line(1), Column(0)));
                for (row, col, c) in [
                    (0, 0, 'A'),
                    (0, 1, '中'),
                    (0, 3, 'e'),
                    (0, 4, '，'),
                    (0, 6, 'Z'),
                    (0, 7, 'Q'),
                    (1, 0, '文'),
                ] {
                    assert_eq!(term.grid()[TermPoint::new(Line(row), Column(col))].c, c);
                }
                assert!(term.grid()[TermPoint::new(Line(0), Column(2))]
                    .flags
                    .contains(Flags::WIDE_CHAR_SPACER));
                assert_eq!(
                    term.grid()[TermPoint::new(Line(0), Column(3))].zerowidth(),
                    Some(&['\u{301}'][..])
                );
            }
            let mut scene = Scene::new();
            app.paint_terminal(&mut scene.painter()).unwrap();
            let normal: Vec<_> = scene
                .commands()
                .iter()
                .filter_map(|c| match c {
                    Command::Glyphs {
                        run,
                        color,
                        transform,
                    } if *color == palette::FG => Some((run, transform)),
                    _ => None,
                })
                .collect();
            // Wide spacer cells do not paint an extra glyph or consume an extra advance.
            assert_eq!(normal.len(), 7);
            for ((run, transform), (row, col)) in
                normal
                    .iter()
                    .zip([(0, 0), (0, 1), (0, 3), (0, 4), (0, 6), (0, 7), (1, 0)])
            {
                assert_eq!(run.font_size, size);
                assert!(
                    (transform.0[4] - PAD - f64::from(col) * app.text.cell_width).abs() < 0.001
                );
                if row == 1 {
                    assert!(
                        (transform.0[5] - normal[0].1 .0[5] - app.text.cell_height).abs() < 0.001
                    );
                }
            }
            let cursor = scene
                .commands()
                .iter()
                .find_map(|c| match c {
                    Command::Glyphs {
                        run,
                        color,
                        transform,
                    } if *color == BG => Some((run, transform)),
                    _ => None,
                })
                .unwrap();
            assert_eq!(cursor.0, normal[6].0);
            assert_eq!(cursor.1, normal[6].1);
            // Body glyphs are not clipped; only the cursor's recoloring is.
            let clips: Vec<_> = scene
                .commands()
                .iter()
                .filter_map(|c| match c {
                    Command::PushClip { path, .. } => Some(path),
                    _ => None,
                })
                .collect();
            assert_eq!(
                clips,
                vec![&Path::rectangle(Rect::new(
                    PAD,
                    BAR + PAD + app.text.cell_height,
                    2.0 * app.text.cell_width,
                    app.text.cell_height
                ))]
            );
        }
    }

    // Exercise the production Alacritty -> grid -> Scene -> renderer path.
    // Run explicitly: cargo test render_typography_matrix -- --ignored --nocapture
    #[test]
    #[ignore = "requires a GPU; writes typography review images to target/typography"]
    fn render_typography_matrix() {
        use zui_paint::{Frame, OffscreenRenderer};
        let mut app = TerminalApp::with_shell(
            None,
            Some(Shell::new(
                "/bin/sh".into(),
                vec!["-c".into(), "exit".into()],
            )),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !app.tabs[0].exited && std::time::Instant::now() < deadline {
            app.tabs[0].poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.tabs[0].exited);
        let mut cpu = zui_render_cpu::CpuRenderer::default();
        let mut gpu =
            pollster::block_on(zui_render_gpu::GpuRenderer::new(RenderLimits::default())).unwrap();
        let output = std::path::Path::new("target/typography");
        std::fs::create_dir_all(output).unwrap();
        let primary = app.text.font_family().to_owned();
        let mut families = vec![primary.clone()];
        let available = app.text.service.font_family_names();
        if let Some(alternate) = ["Monaco", "Consolas", "DejaVu Sans Mono"]
            .iter()
            .find(|name| **name != primary && available.iter().any(|f| f == **name))
        {
            families.push(alternate.to_string());
        }
        let sample = concat!(
            "ASCII: MiWl0 0123456789 Alacritty main\r\n",
            "中文渲染与终端网格：字体尺寸保持一致。\r\n",
            "Mixed: 中文 ABC 中文 123 zui 接口更新\r\n",
            "标点：，。；：！？（）《》  abc,.;:!?()\r\n",
            "Marks: e\u{301} é x\u{302}\u{301} A\u{30a} Å  日本語 한글\r\n",
            "┌──────────────┐\r\n│ 中文 ABC 123 │\r\n└──────────────┘\r\n",
            "\x1b[31;44m中文彩色 ABC\x1b[0m  selection: 中文 ABC\r\n",
            "Style: regular \x1b[1mbold 中文\x1b[3m bold italic\x1b[22m italic\x1b[0m regular\r\n",
            "Cursor: 中文 e\u{301}\x1b[3D"
        );
        let mut metadata = format!("GPU: {}\n", gpu.adapter_name());
        for (font_index, family) in families.iter().enumerate() {
            for size in [14.0, 24.0] {
                app.text.configure(family, size).unwrap();
                app.viewport = Size::new(1000.0, 540.0);
                let dimensions = app.dimensions();
                app.tabs[0].resize(dimensions);
                let mut parser: Processor = Processor::new();
                {
                    let mut term = app.tabs[0].term.lock();
                    parser.advance(&mut *term, "\x1b[0m\x1b[2J\x1b[H".as_bytes());
                    parser.advance(&mut *term, sample.as_bytes());
                    let mut selection = Selection::new(
                        SelectionType::Simple,
                        TermPoint::new(Line(8), Column(23)),
                        Side::Left,
                    );
                    selection.update(TermPoint::new(Line(8), Column(29)), Side::Right);
                    term.selection = Some(selection);
                }
                metadata.push_str(&format!(
                    "font={family} size={size} cell={}x{}\n",
                    app.text.cell_width, app.text.cell_height
                ));
                for scale in [1.0, 1.5, 2.0] {
                    let extent = Extent::new((1000.0 * scale) as u32, (540.0 * scale) as u32);
                    let metrics = WindowMetrics {
                        extent,
                        scale,
                        occluded: false,
                    };
                    let mut scene = Scene::new();
                    app.draw(&mut scene, metrics, Duration::ZERO).unwrap();
                    // Same font chain and requested size, ordinary ZUI shaping.
                    let reference_y = BAR + PAD + app.text.cell_height * 12.0;
                    app.text
                        .paint(
                            &mut scene.painter(),
                            "ZUI reference: 中文 ABC，。 e\u{301} 日本語 한글",
                            PAD,
                            reference_y,
                            palette::FG,
                        )
                        .unwrap();
                    let frame = Frame {
                        extent,
                        scale,
                        background: BG,
                    };
                    for (name, renderer) in [
                        ("cpu", &mut cpu as &mut dyn OffscreenRenderer),
                        ("gpu", &mut gpu as &mut dyn OffscreenRenderer),
                    ] {
                        let pixels = renderer.render(&scene, frame).unwrap();
                        let mut ppm =
                            format!("P6\n{} {}\n255\n", extent.width, extent.height).into_bytes();
                        for rgba in pixels.pixels().as_chunks::<4>().0 {
                            ppm.extend_from_slice(&rgba[..3]);
                        }
                        let path =
                            output.join(format!("font{font_index}-{size}-{scale}-{name}.ppm"));
                        std::fs::write(path, ppm).unwrap();
                    }
                }
            }
        }
        // Reproduce the reported long mixed-language Markdown paragraph, not
        // just isolated glyph samples. Let Alacritty perform the wrapping.
        app.text.configure(&primary, 14.0).unwrap();
        app.viewport = Size::new(1000.0, 680.0);
        let dimensions = app.dimensions();
        app.tabs[0].resize(dimensions);
        let document = include_str!("../README.md");
        let paragraph = document.split("## zui").nth(1).unwrap_or(document);
        {
            let mut term = app.tabs[0].term.lock();
            term.selection = None;
            let mut parser: Processor = Processor::new();
            parser.advance(&mut *term, "\x1b[0m\x1b[2J\x1b[H\x1b[?25l".as_bytes());
            parser.advance(&mut *term, paragraph.replace('\n', "\r\n").as_bytes());
        }
        let extent = Extent::new(2000, 1360);
        let mut scene = Scene::new();
        app.draw(
            &mut scene,
            WindowMetrics {
                extent,
                scale: 2.0,
                occluded: false,
            },
            Duration::ZERO,
        )
        .unwrap();
        let pixels = gpu
            .render(
                &scene,
                Frame {
                    extent,
                    scale: 2.0,
                    background: BG,
                },
            )
            .unwrap();
        let mut ppm = b"P6\n2000 1360\n255\n".to_vec();
        for rgba in pixels.pixels().as_chunks::<4>().0 {
            ppm.extend_from_slice(&rgba[..3]);
        }
        std::fs::write(output.join("readme-gpu.ppm"), ppm).unwrap();
        println!("{metadata}Images: {}", output.display());
        std::fs::write(output.join("metrics.txt"), metadata).unwrap();
    }

    #[test]
    #[ignore = "requires /usr/bin/vim; exercises real Vim through the application keyboard path"]
    fn vim_colon_q_exits_through_keyboard_input() {
        let mut app = TerminalApp::with_shell(
            None,
            Some(Shell::new(
                "/usr/bin/vim".into(),
                vec![
                    "-Nu".into(),
                    "NONE".into(),
                    "-i".into(),
                    "NONE".into(),
                    "-n".into(),
                    "--noplugin".into(),
                    "README.md".into(),
                ],
            )),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            app.tabs[0].poll();
            if app.tabs[0]
                .term
                .lock()
                .mode()
                .contains(TermMode::ALT_SCREEN)
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "Vim did not enter alternate screen"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        for (key, text, shift) in [
            (Key::Escape, None, false),
            (Key::Character(":".into()), Some(":".into()), true),
        ] {
            app.input(InputEvent::Key(KeyInput {
                key,
                text,
                modifiers: Modifiers {
                    shift,
                    ..Default::default()
                },
                pressed: true,
                repeat: false,
            }));
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            app.tabs[0].poll();
            let term = app.tabs[0].term.lock();
            let row = i32::from(app.tabs[0].size.num_lines) - 1;
            if term.grid()[TermPoint::new(Line(row), Column(0))].c == ':' {
                break;
            }
            drop(term);
            assert!(
                std::time::Instant::now() < deadline,
                "Vim did not display the ASCII colon"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        for key in [Key::Character("q".into()), Key::Enter] {
            app.input(InputEvent::Key(KeyInput {
                key,
                text: None,
                modifiers: Modifiers::default(),
                pressed: true,
                repeat: false,
            }));
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !app.tabs[0].exited && std::time::Instant::now() < deadline {
            app.tabs[0].poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.tabs[0].exited, "Vim did not exit after :q and Enter");
    }

    #[test]
    fn ansi_styles_reset_and_cursor_preserves_bold_italic_face() {
        let mut app = TerminalApp::with_shell(
            None,
            Some(Shell::new(
                "/bin/sh".into(),
                vec!["-c".into(), "exit".into()],
            )),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !app.tabs[0].exited && std::time::Instant::now() < deadline {
            app.tabs[0].poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.tabs[0].exited);
        let mut parser: Processor = Processor::new();
        parser.advance(
            &mut *app.tabs[0].term.lock(),
            b"\x1b[2J\x1b[HM\x1b[1mM\x1b[3mM\x1b[22mM\x1b[23mM\x1b[1;3H",
        );
        app.blink = true;
        let mut scene = Scene::new();
        app.paint_terminal(&mut scene.painter()).unwrap();
        scene.validate(RenderLimits::default()).unwrap();
        let runs: Vec<_> = scene
            .commands()
            .iter()
            .filter_map(|command| {
                if let Command::Glyphs { run, transform, .. } = command {
                    Some((run, transform))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(runs.len(), 6); // Five cells and the cursor recoloring.
        assert_ne!(runs[0].0.font, runs[1].0.font);
        assert_eq!(runs[0].0.font, runs[4].0.font); // SGR 22/23 reset.
        assert_eq!(runs[2].0.font, runs[5].0.font);
        assert_eq!(runs[2].0.glyphs, runs[5].0.glyphs);
        assert_eq!(runs[2].1, runs[5].1);
    }

    #[test]
    fn ansi_wide_text_and_selection_produce_valid_scene() {
        let mut app = TerminalApp::with_shell(
            None,
            Some(Shell::new(
                "/bin/sh".into(),
                vec!["-c".into(), "exit".into()],
            )),
        )
        .unwrap();
        // Wait for EOF before replacing the grid with deterministic test output.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !app.tabs[0].exited && std::time::Instant::now() < deadline {
            app.tabs[0].poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.tabs[0].exited);
        let mut parser: Processor = Processor::new();
        {
            let mut term = app.tabs[0].term.lock();
            parser.advance(
                &mut *term,
                "\x1b[2J\x1b[H\x1b[31;44m中文\x1b[0m e\u{301}".as_bytes(),
            );
            let mut selection = Selection::new(
                SelectionType::Simple,
                TermPoint::new(Line(0), Column(0)),
                Side::Left,
            );
            selection.update(TermPoint::new(Line(0), Column(3)), Side::Right);
            term.selection = Some(selection);
            assert_eq!(term.selection_to_string().as_deref(), Some("中文"));
        }
        let mut scene = Scene::new();
        app.draw(
            &mut scene,
            WindowMetrics {
                extent: Extent::new(1000, 680),
                scale: 1.0,
                occluded: false,
            },
            Duration::ZERO,
        )
        .unwrap();
        scene.validate(RenderLimits::default()).unwrap();
        assert!(scene.commands().iter().any(
            |c| matches!(c, Command::Glyphs { color, .. } if *color == Color::rgb(240, 113, 120))
        ));
    }
}

#[cfg(test)]
#[path = "benchmarks.rs"]
mod benchmarks;

#[cfg(test)]
#[path = "graphics_benchmarks.rs"]
mod graphics_benchmarks;
