use anyhow::Result;
use ghostty_vt::{
    Event, RenderState, Terminal, TerminalOptions,
    render::{CellIterator, Dirty, RowId, RowIterator},
    screen::{CellWide, TrackedGridRef},
    selection::{
        FormatOptions, Selection,
        gesture::{
            Autoscroll, AutoscrollTickEvent, DragEvent, Geometry, Gesture, PressEvent, ReleaseEvent,
        },
    },
    style::{Palette, RgbColor},
    terminal::{ColorScheme, Mode, Point, PointCoordinate, PointSpace, ScrollViewport},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub const CELL_W: f32 = 8.;
pub const CELL_H: f32 = 20.;
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TerminalTheme {
    pub dark: bool,
    pub foreground: u32,
    pub background: u32,
    pub cursor: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollState {
    pub total: u64,
    pub offset: u64,
    pub len: u64,
}

impl ScrollState {
    pub fn has_scrollback(self) -> bool {
        self.len > 0 && self.total > self.len
    }

    pub fn can_scroll(self, delta_lines: i32) -> bool {
        if !self.has_scrollback() || delta_lines == 0 {
            return false;
        }
        if delta_lines < 0 {
            self.offset > 0
        } else {
            self.offset.saturating_add(self.len) < self.total
        }
    }
}

#[derive(Clone, Default)]
pub struct Screen {
    pub background: u32,
    pub cursor: Option<(u16, u16)>,
    pub scroll: ScrollState,
    pub lines: Vec<Arc<Line>>,
    pub text: String,
    pub selection: Option<String>,
    pub has_selection: bool,
}
pub struct Line {
    id: RowId,
    selection: Option<(u16, u16)>,
    pub spans: Vec<Span>,
    text: String,
}

pub struct Span {
    pub text: String,
    pub width: u16,
    pub fg: u32,
    pub bg: Option<u32>,
    pub bold: bool,
    wide: bool,
}
fn color(c: RgbColor) -> u32 {
    u32::from_be_bytes([0, c.r, c.g, c.b])
}

fn blend_rgb(base: u32, overlay: u32, alpha: u8) -> u32 {
    let [_, br, bg, bb] = base.to_be_bytes();
    let [_, or, og, ob] = overlay.to_be_bytes();
    let a = u32::from(alpha);
    let inv = 255 - a;
    let mix = |b: u8, o: u8| -> u8 { ((u32::from(b) * inv + u32::from(o) * a + 127) / 255) as u8 };
    u32::from_be_bytes([0, mix(br, or), mix(bg, og), mix(bb, ob)])
}

fn ghostty_rgb(hex: u32) -> RgbColor {
    let [_, r, g, b] = hex.to_be_bytes();
    RgbColor { r, g, b }
}

const VIRTUAL_CELL_W: u32 = 100;
const VIRTUAL_CELL_H: u32 = 200;

pub struct Emulator {
    terminal: Terminal,
    render: RenderState,
    rows: RowIterator,
    cells: CellIterator,
    gesture: Gesture,
    press_event: PressEvent,
    drag_event: DragEvent,
    release_event: ReleaseEvent,
    autoscroll_event: AutoscrollTickEvent,
    gesture_clock: Instant,
    shift_anchor: Option<TrackedGridRef>,
    cols: u16,
    rows_len: u16,
    selection_bg: u32,
    lines: Vec<Arc<Line>>,
    cursor_row: Option<u16>,
}
impl Emulator {
    pub fn new(cols: u16, rows: u16, theme: TerminalTheme) -> Result<Self> {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let mut emulator = Self {
            terminal: Terminal::new(TerminalOptions {
                cols,
                rows,
                ..Default::default()
            })?,
            render: RenderState::new()?,
            rows: RowIterator::new()?,
            cells: CellIterator::new()?,
            gesture: Gesture::new()?,
            press_event: PressEvent::new()?,
            drag_event: DragEvent::new()?,
            release_event: ReleaseEvent::new()?,
            autoscroll_event: AutoscrollTickEvent::new()?,
            gesture_clock: Instant::now(),
            shift_anchor: None,
            cols,
            rows_len: rows,
            selection_bg: blend_rgb(
                theme.background,
                theme.cursor,
                if theme.dark { 77 } else { 56 },
            ),
            lines: Vec::new(),
            cursor_row: None,
        };
        emulator.set_theme(theme)?;
        Ok(emulator)
    }

    pub fn set_theme(&mut self, theme: TerminalTheme) -> Result<()> {
        self.lines.clear();
        self.selection_bg = blend_rgb(
            theme.background,
            theme.cursor,
            if theme.dark { 77 } else { 56 },
        );
        let mut palette = Palette::default();
        if !theme.dark {
            let ansi = [
                0x24242b,
                0xa32d38,
                0x236542,
                0x77521e,
                0x285894,
                0x794372,
                0x1c656d,
                0x515767,
                0x626777,
                0xb62c40,
                0x287047,
                0x806024,
                0x3564a5,
                0x884581,
                0x26717a,
                theme.foreground,
            ];
            palette.0[..ansi.len()].copy_from_slice(&ansi.map(ghostty_rgb));
        }
        self.terminal
            .set_default_fg_color(Some(ghostty_rgb(theme.foreground)))?
            .set_default_bg_color(Some(ghostty_rgb(theme.background)))?
            .set_default_cursor_color(Some(ghostty_rgb(theme.cursor)))?
            .set_default_color_palette(Some(palette))?
            .set_color_scheme(Some(if theme.dark {
                ColorScheme::Dark
            } else {
                ColorScheme::Light
            }));
        Ok(())
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.terminal.vt_write(bytes);
        let mut reply = Vec::new();
        for event in self.terminal.events() {
            if let Event::PtyWrite(bytes) = event {
                reply.extend_from_slice(&bytes);
            }
        }
        reply
    }

    pub fn terminal(&self) -> &Terminal {
        &self.terminal
    }

    #[cfg(test)]
    pub fn dimensions(&self) -> (u16, u16) {
        (self.cols, self.rows_len)
    }

    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        let cols = cols.max(1);
        let rows = rows.max(1);
        self.terminal
            .resize(cols, rows, CELL_W as u32, CELL_H as u32)?;
        self.cols = cols;
        self.rows_len = rows;
        self.lines.clear();
        Ok(())
    }

    fn gesture_geometry(&self) -> Geometry {
        Geometry {
            columns: u32::from(self.cols.max(1)),
            cell_width: VIRTUAL_CELL_W,
            padding_left: 0,
            screen_height: u32::from(self.rows_len.max(1)) * VIRTUAL_CELL_H,
        }
    }

    fn clamped_viewport_coord(&self, cell_x: f32, cell_y: f32) -> PointCoordinate {
        let max_col = f32::from(self.cols.saturating_sub(1));
        let max_row = f32::from(self.rows_len.saturating_sub(1));
        let x = if cell_x.is_finite() {
            cell_x.floor().clamp(0.0, max_col) as u16
        } else {
            0
        };
        let y = if cell_y.is_finite() {
            cell_y.floor().clamp(0.0, max_row) as u32
        } else {
            0
        };
        PointCoordinate { x, y }
    }

    fn virtual_surface_pos(cell_x: f32, cell_y: f32) -> (f64, f64) {
        let vx = if cell_x.is_finite() {
            f64::from(cell_x) * f64::from(VIRTUAL_CELL_W)
        } else {
            0.0
        };
        let vy = if cell_y.is_finite() {
            f64::from(cell_y) * f64::from(VIRTUAL_CELL_H)
        } else {
            0.0
        };
        (vx, vy)
    }

    pub fn select_press(
        &mut self,
        cell_x: f32,
        cell_y: f32,
        click_count: usize,
        shift: bool,
        alt: bool,
    ) -> Result<()> {
        let coord = self.clamped_viewport_coord(cell_x, cell_y);
        if shift
            && click_count <= 1
            && let Some((start_screen_pt, rect)) = self.terminal.selection()?.and_then(|sel| {
                self.terminal
                    .point_from_grid_ref(&sel.start(), PointSpace::Screen)
                    .ok()
                    .flatten()
                    .map(|pt| (pt, sel.is_rectangle()))
            })
        {
            self.gesture.reset(&self.terminal);
            if let Ok(start_ref) = self.terminal.grid_ref(Point::Screen(start_screen_pt))
                && let Ok(end_ref) = self.terminal.grid_ref(Point::Viewport(coord))
            {
                let extended = Selection::new(start_ref, end_ref, alt || rect);
                self.terminal.set_selection(Some(&extended))?;
            }
            self.shift_anchor = self
                .terminal
                .track_grid_ref(Point::Screen(start_screen_pt))
                .ok();
            return Ok(());
        }

        self.shift_anchor = None;
        let target_clicks = click_count.clamp(1, 3);
        if target_clicks == 1 {
            self.gesture.reset(&self.terminal);
        }
        let (vx, vy) = Self::virtual_surface_pos(cell_x, cell_y);
        let now = self.gesture_clock.elapsed();
        self.press_event
            .set_position(vx, vy)?
            .set_time(now)?
            .set_repeat_interval(Duration::from_millis(600))?
            .set_repeat_distance(f64::from(VIRTUAL_CELL_W) * 1.5)?;

        let Ok(grid_ref) = self.terminal.grid_ref(Point::Viewport(coord)) else {
            return Ok(());
        };
        let mut sel = self
            .press_event
            .apply(&mut self.gesture, &self.terminal, grid_ref)?;

        // Keep Ghostty's internal gesture click state aligned with OS click_count
        // (including synthetic double/triple-click events in tests).
        let mut guard = 0;
        while usize::from(self.gesture.click_count(&self.terminal)?) < target_clicks && guard < 3 {
            guard += 1;
            let Ok(grid_ref) = self.terminal.grid_ref(Point::Viewport(coord)) else {
                break;
            };
            sel = self
                .press_event
                .apply(&mut self.gesture, &self.terminal, grid_ref)?;
        }
        self.terminal.set_selection(sel.as_ref())?;
        Ok(())
    }

    pub fn select_drag(&mut self, cell_x: f32, cell_y: f32, alt: bool) -> Result<Autoscroll> {
        let coord = self.clamped_viewport_coord(cell_x, cell_y);
        if let Some(anchor) = &self.shift_anchor {
            if let Some(start_ref) = anchor.snapshot(&self.terminal)?
                && let Ok(end_ref) = self.terminal.grid_ref(Point::Viewport(coord))
            {
                let sel = Selection::new(start_ref, end_ref, alt);
                self.terminal.set_selection(Some(&sel))?;
            }
            return Ok(if cell_y < 0.0 {
                Autoscroll::Up
            } else if cell_y >= f32::from(self.rows_len) {
                Autoscroll::Down
            } else {
                Autoscroll::None
            });
        }

        let (vx, vy) = Self::virtual_surface_pos(cell_x, cell_y);
        let geometry = self.gesture_geometry();
        self.drag_event.set_position(vx, vy)?.set_rectangle(alt)?;
        let Ok(grid_ref) = self.terminal.grid_ref(Point::Viewport(coord)) else {
            return Ok(Autoscroll::None);
        };
        let sel = self
            .drag_event
            .apply(&mut self.gesture, &self.terminal, grid_ref, geometry)?;
        self.terminal.set_selection(sel.as_ref())?;
        Ok(self.gesture.autoscroll(&self.terminal)?)
    }

    pub fn select_autoscroll(&mut self, cell_x: f32, cell_y: f32, alt: bool) -> Result<Autoscroll> {
        let coord = self.clamped_viewport_coord(cell_x, cell_y);
        if self.shift_anchor.is_some() {
            let delta = if cell_y < 0.0 {
                -1
            } else if cell_y >= f32::from(self.rows_len) {
                1
            } else {
                return Ok(Autoscroll::None);
            };
            self.scroll(delta);
            if let Some(anchor) = &self.shift_anchor
                && let Some(start_ref) = anchor.snapshot(&self.terminal)?
                && let Ok(end_ref) = self.terminal.grid_ref(Point::Viewport(coord))
            {
                let sel = Selection::new(start_ref, end_ref, alt);
                self.terminal.set_selection(Some(&sel))?;
            }
            return Ok(if delta < 0 {
                Autoscroll::Up
            } else {
                Autoscroll::Down
            });
        }

        let (vx, vy) = Self::virtual_surface_pos(cell_x, cell_y);
        let geometry = self.gesture_geometry();
        self.autoscroll_event
            .set_position(vx, vy)?
            .set_rectangle(alt)?;
        if let Some(sel) =
            self.autoscroll_event
                .apply(&mut self.gesture, &self.terminal, coord, geometry)?
        {
            self.terminal.set_selection(Some(&sel))?;
        }
        Ok(self.gesture.autoscroll(&self.terminal)?)
    }

    pub fn select_release(&mut self, coords: Option<(f32, f32)>) -> Result<()> {
        self.shift_anchor = None;
        let cols = self.cols;
        let rows_len = self.rows_len;
        let coord = coords
            .filter(|&(x, y)| {
                x >= 0.0 && y >= 0.0 && x < f32::from(cols) && y < f32::from(rows_len)
            })
            .map(|(x, y)| self.clamped_viewport_coord(x, y));
        let grid_ref = coord.and_then(|c| self.terminal.grid_ref(Point::Viewport(c)).ok());
        self.release_event
            .apply(&mut self.gesture, &self.terminal, grid_ref)?;
        Ok(())
    }

    pub fn select_all(&mut self) -> Result<()> {
        self.shift_anchor = None;
        self.gesture.reset(&self.terminal);
        let sel = self.terminal.select_all()?;
        self.terminal.set_selection(sel.as_ref())?;
        Ok(())
    }

    pub fn clear_selection(&mut self) -> Result<()> {
        self.shift_anchor = None;
        self.gesture.reset(&self.terminal);
        self.terminal.set_selection(None)?;
        Ok(())
    }

    pub fn scroll(&mut self, lines: i32) {
        self.terminal
            .scroll_viewport(ScrollViewport::Delta(lines as isize));
    }

    pub fn scroll_to_offset(&mut self, offset: u64) {
        let Ok(sb) = self.terminal.scrollbar() else {
            return;
        };
        let max_offset = sb.total.saturating_sub(sb.len);
        if max_offset == 0 || offset >= max_offset {
            self.terminal.scroll_viewport(ScrollViewport::Bottom);
        } else if offset == 0 {
            self.terminal.scroll_viewport(ScrollViewport::Top);
        } else {
            self.terminal
                .scroll_viewport(ScrollViewport::Row(offset as usize));
        }
    }

    pub fn scroll_to_bottom(&mut self) {
        self.terminal.scroll_viewport(ScrollViewport::Bottom);
    }

    pub fn paste(&self, text: String) -> Result<Vec<u8>> {
        let bracketed = self.terminal.mode(Mode::BRACKETED_PASTE)?;
        let mut bytes = vec![0; text.len() + 12];
        let mut paste = text.into_bytes();
        let len = ghostty_vt::paste::encode(&mut paste, bracketed, &mut bytes)?;
        bytes.truncate(len);
        Ok(bytes)
    }

    pub fn screen(&mut self) -> Result<Screen> {
        let scroll = self
            .terminal
            .scrollbar()
            .map(|sb| ScrollState {
                total: sb.total,
                offset: sb.offset,
                len: sb.len,
            })
            .unwrap_or_default();
        let has_selection = self.terminal.selection()?.is_some();
        let selection = if has_selection {
            self.terminal
                .format_selection_alloc(FormatOptions::new().with_unwrap(true).with_trim(true))?
                .and_then(|bytes| {
                    (!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned())
                })
        } else {
            None
        };
        let snapshot = self.render.update(&self.terminal)?;
        let cursor = snapshot.cursor()?;
        let colors = snapshot.colors()?;
        let foreground = color(colors.foreground);
        let background = color(colors.background);
        let mut screen = Screen {
            background,
            cursor: cursor.viewport.map(|p| (p.x, p.y)),
            scroll,
            selection,
            has_selection,
            ..Default::default()
        };
        let redraw_all = snapshot.dirty()? == Dirty::Full;
        let cursor_row = screen.cursor.filter(|_| cursor.visible).map(|(_, y)| y);
        let mut glyph = String::new();
        let mut rows = self.rows.update(&snapshot)?;
        while let Some(row) = rows.next() {
            let y = screen.lines.len() as u16;
            let id = row.id()?;
            let row_selection = row.selection()?.map(|s| (s.start_x, s.end_x));
            // Cursor and selection colors are baked into spans. Invalidate rows
            // whose cursor or selection range changed even when cells stayed clean.
            if !redraw_all
                && self.cursor_row != Some(y)
                && cursor_row != Some(y)
                && !row.dirty()?
                && let Some(line) = self.lines.get(usize::from(y))
                && line.id == id
                && line.selection == row_selection
            {
                screen.text.push_str(&line.text);
                screen.lines.push(line.clone());
                continue;
            }
            let mut line: Vec<Span> = Vec::new();
            let mut text = String::new();
            let mut cells = self.cells.update(row)?;
            let mut x = 0;
            while let Some(cell) = cells.next() {
                let col = x;
                x += 1;
                let width: u16 = match cell.raw_cell()?.wide()? {
                    CellWide::SpacerTail => continue,
                    CellWide::Wide => 2,
                    _ => 1,
                };
                glyph.clear();
                cell.graphemes_utf8(&mut glyph)?;
                let style = cell.style()?;
                let fg = cell.fg_color()?.map_or(foreground, color);
                let bg = cell.bg_color()?.map(color);
                let (fg, bg) = if style.inverse {
                    (bg.unwrap_or(background), Some(fg))
                } else {
                    (fg, bg)
                };
                let is_cursor =
                    cursor.visible && cursor.viewport.is_some_and(|p| p.x == col && p.y == y);
                let is_selected = row_selection.is_some_and(|(sx, ex)| {
                    col <= ex && col.saturating_add(width.saturating_sub(1)) >= sx
                });
                let (fg, bg) = if is_cursor {
                    (
                        bg.unwrap_or(background),
                        Some(colors.cursor.map_or(fg, color)),
                    )
                } else if is_selected {
                    let sel_bg = bg.map_or(self.selection_bg, |cell_bg| {
                        blend_rgb(cell_bg, self.selection_bg, 160)
                    });
                    (fg, Some(sel_bg))
                } else {
                    (fg, bg)
                };
                if glyph.is_empty() || style.invisible {
                    glyph.clear();
                    glyph.push(' ');
                }
                text.push_str(&glyph);
                let wide = width == 2;
                if let Some(prev) = line.last_mut()
                    && prev.fg == fg
                    && prev.bg == bg
                    && prev.bold == style.bold
                    && prev.wide == wide
                {
                    prev.text.push_str(&glyph);
                    prev.width += width;
                } else {
                    line.push(Span {
                        text: glyph.clone(),
                        width,
                        fg,
                        bg,
                        bold: style.bold,
                        wide,
                    });
                }
            }
            text.truncate(text.trim_end().len());
            text.push('\n');
            screen.text.push_str(&text);
            screen.lines.push(Arc::new(Line {
                id,
                selection: row_selection,
                spans: line,
                text,
            }));
        }
        snapshot.clean()?;
        self.lines.clone_from(&screen.lines);
        self.cursor_row = cursor_row;
        Ok(screen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_theme() -> TerminalTheme {
        TerminalTheme {
            dark: true,
            foreground: 0xffffff,
            background: 0x101014,
            cursor: 0xffffff,
        }
    }

    #[test]
    fn incremental_screen_reuses_clean_rows_and_tracks_cursor() -> Result<()> {
        let mut emu = Emulator::new(40, 6, test_theme())?;
        emu.feed(b"header\r\nline 2");
        let before = emu.screen()?;
        emu.feed(b"!");
        let edited = emu.screen()?;
        assert!(Arc::ptr_eq(&before.lines[0], &edited.lines[0]));
        assert!(edited.text.contains("line 2!"));
        emu.feed(b"\x1b[3;1H");
        let moved = emu.screen()?;
        assert!(moved.lines[1].spans.iter().all(|span| span.bg.is_none()));
        assert_eq!(moved.lines[2].spans[0].bg, Some(test_theme().cursor));
        emu.feed(b"\x1b[?25l");
        let hidden = emu.screen()?;
        assert!(hidden.lines[2].spans.iter().all(|span| span.bg.is_none()));
        Ok(())
    }

    #[test]
    fn scroll_viewport_updates_screen_and_scroll_state() {
        let mut emu = Emulator::new(40, 6, test_theme()).unwrap();
        let mut data = String::new();
        for i in 1..=20 {
            data.push_str(&format!("line-{i:02}\r\n"));
        }
        let _ = emu.feed(data.as_bytes());

        let bottom = emu.screen().unwrap();
        assert!(bottom.scroll.has_scrollback());
        assert!(bottom.scroll.can_scroll(-1));
        assert!(!bottom.scroll.can_scroll(1));
        assert!(bottom.text.contains("line-20"));

        emu.scroll(-10);
        let up = emu.screen().unwrap();
        assert!(up.scroll.offset < bottom.scroll.offset);
        assert!(up.scroll.can_scroll(1));
        assert!(!up.text.contains("line-20"));

        emu.scroll_to_bottom();
        let restored = emu.screen().unwrap();
        assert_eq!(restored.scroll.offset, bottom.scroll.offset);
        assert!(restored.text.contains("line-20"));

        // Absolute row scrolling used by scrollbar dragging/clicking.
        emu.scroll_to_offset(0);
        let top = emu.screen().unwrap();
        assert_eq!(top.scroll.offset, 0);
        assert!(top.text.contains("line-01"));

        let mid = bottom.scroll.offset / 2;
        emu.scroll_to_offset(mid);
        let middle = emu.screen().unwrap();
        assert_eq!(middle.scroll.offset, mid);

        // Scrolling to or past max_offset snaps to the live bottom and resumes tailing.
        emu.scroll_to_offset(bottom.scroll.offset + 5);
        let snapped = emu.screen().unwrap();
        assert_eq!(snapped.scroll.offset, bottom.scroll.offset);
        assert!(snapped.text.contains("line-20"));

        let _ = emu.feed(b"line-21\r\n");
        let tailed = emu.screen().unwrap();
        assert!(tailed.text.contains("line-21"));
        assert_eq!(
            tailed.scroll.offset,
            tailed.scroll.total.saturating_sub(tailed.scroll.len)
        );
    }

    #[test]
    fn selection_gestures_highlight_spans_and_format_unwrapped_text() -> Result<()> {
        let mut emu = Emulator::new(32, 6, test_theme())?;
        // Hide cursor so span background assertions inspect only selection_bg.
        emu.feed(b"\x1b[?25lalpha beta_word gamma\r\nsecond line");
        let clean = emu.screen()?;
        assert!(!clean.has_selection);
        assert_eq!(clean.selection, None);

        // 1. Single-click + drag across "beta_word" (cols 6..15 on row 0).
        emu.select_press(6.1, 0.5, 1, false, false)?;
        let _ = emu.select_drag(14.9, 0.5, false)?;
        emu.select_release(Some((14.9, 0.5)))?;
        let dragged = emu.screen()?;
        assert!(dragged.has_selection);
        assert_eq!(dragged.selection.as_deref(), Some("beta_word"));
        // Row 1 was untouched so its Arc<Line> stays cached, while Row 0 rebuilt with selection_bg.
        assert!(!Arc::ptr_eq(&clean.lines[0], &dragged.lines[0]));
        assert!(dragged.lines[1].spans.iter().all(|s| s.bg.is_none()));
        assert!(
            dragged.lines[0]
                .spans
                .iter()
                .any(|s| s.text == "beta_word" && s.bg == Some(emu.selection_bg)),
            "selected word span should carry selection_bg"
        );

        // 2. Shift+click extends selection onto row 1 ("second").
        emu.select_press(5.8, 1.5, 1, true, false)?;
        emu.select_release(Some((5.8, 1.5)))?;
        let extended = emu.screen()?;
        assert_eq!(
            extended.selection.as_deref(),
            Some("beta_word gamma\nsecond")
        );

        // 3. Single click without drag clears active selection and restores clean spans.
        emu.select_press(0.5, 0.5, 1, false, false)?;
        emu.select_release(Some((0.5, 0.5)))?;
        let cleared = emu.screen()?;
        assert!(!cleared.has_selection);
        assert_eq!(cleared.selection, None);
        assert!(cleared.lines[0].spans.iter().all(|s| s.bg.is_none()));

        // 4. Double-click selects word ("beta_word") directly; triple-click selects whole line.
        emu.select_press(8.5, 0.5, 2, false, false)?;
        emu.select_release(Some((8.5, 0.5)))?;
        assert_eq!(emu.screen()?.selection.as_deref(), Some("beta_word"));

        emu.select_press(8.5, 0.5, 3, false, false)?;
        emu.select_release(Some((8.5, 0.5)))?;
        assert_eq!(
            emu.screen()?.selection.as_deref(),
            Some("alpha beta_word gamma")
        );

        // 5. Soft-wrapped long command unwraps cleanly on copy without mid-word newline.
        let mut wrap_emu = Emulator::new(20, 4, test_theme())?;
        wrap_emu.feed(b"Write-Host -ForegroundColor Cyan");
        wrap_emu.select_all()?;
        let wrapped_sel = wrap_emu.screen()?;
        assert_eq!(
            wrapped_sel.selection.as_deref(),
            Some("Write-Host -ForegroundColor Cyan")
        );
        wrap_emu.clear_selection()?;
        assert!(!wrap_emu.screen()?.has_selection);
        Ok(())
    }

    #[test]
    fn wide_cjk_spans_do_not_merge_with_narrow_ascii_spans() -> Result<()> {
        let mut emu = Emulator::new(40, 4, test_theme())?;
        emu.feed("\x1b[?25lPS D:\\福永球幕> cargo".as_bytes());
        let screen = emu.screen()?;
        let spans = &screen.lines[0].spans;
        assert_eq!(spans[0].text, "PS D:\\");
        assert_eq!(spans[0].width, 6);
        assert_eq!(spans[1].text, "福永球幕");
        assert_eq!(spans[1].width, 8);
        assert!(spans[2].text.starts_with("> cargo"));
        Ok(())
    }
}
