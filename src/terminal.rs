use anyhow::Result;
use ghostty_vt::{
    Event, RenderState, Terminal, TerminalOptions,
    render::{CellIterator, Dirty, RowId, RowIterator},
    screen::CellWide,
    style::{Palette, RgbColor},
    terminal::{ColorScheme, Mode, ScrollViewport},
};
use std::sync::Arc;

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
}
pub struct Line {
    id: RowId,
    pub spans: Vec<Span>,
    text: String,
}

pub struct Span {
    pub text: String,
    pub width: u16,
    pub fg: u32,
    pub bg: Option<u32>,
    pub bold: bool,
}
fn color(c: RgbColor) -> u32 {
    u32::from_be_bytes([0, c.r, c.g, c.b])
}

fn ghostty_rgb(hex: u32) -> RgbColor {
    let [_, r, g, b] = hex.to_be_bytes();
    RgbColor { r, g, b }
}

pub struct Emulator {
    terminal: Terminal,
    render: RenderState,
    rows: RowIterator,
    cells: CellIterator,
    lines: Vec<Arc<Line>>,
    cursor_row: Option<u16>,
}
impl Emulator {
    pub fn new(cols: u16, rows: u16, theme: TerminalTheme) -> Result<Self> {
        let mut emulator = Self {
            terminal: Terminal::new(TerminalOptions {
                cols,
                rows,
                ..Default::default()
            })?,
            render: RenderState::new()?,
            rows: RowIterator::new()?,
            cells: CellIterator::new()?,
            lines: Vec::new(),
            cursor_row: None,
        };
        emulator.set_theme(theme)?;
        Ok(emulator)
    }

    pub fn set_theme(&mut self, theme: TerminalTheme) -> Result<()> {
        self.lines.clear();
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

    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        self.terminal
            .resize(cols, rows, CELL_W as u32, CELL_H as u32)?;
        self.lines.clear();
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
        let snapshot = self.render.update(&self.terminal)?;
        let cursor = snapshot.cursor()?;
        let colors = snapshot.colors()?;
        let foreground = color(colors.foreground);
        let background = color(colors.background);
        let mut screen = Screen {
            background,
            cursor: cursor.viewport.map(|p| (p.x, p.y)),
            scroll,
            ..Default::default()
        };
        let redraw_all = snapshot.dirty()? == Dirty::Full;
        let cursor_row = screen.cursor.filter(|_| cursor.visible).map(|(_, y)| y);
        let mut glyph = String::new();
        let mut rows = self.rows.update(&snapshot)?;
        while let Some(row) = rows.next() {
            let y = screen.lines.len() as u16;
            let id = row.id()?;
            // Cursor colors are baked into spans. Invalidate both positions even
            // when only the cursor moved and Ghostty kept the cells clean.
            if !redraw_all
                && self.cursor_row != Some(y)
                && cursor_row != Some(y)
                && !row.dirty()?
                && let Some(line) = self.lines.get(usize::from(y))
                && line.id == id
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
                let width = match cell.raw_cell()?.wide()? {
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
                let (fg, bg) =
                    if cursor.visible && cursor.viewport.is_some_and(|p| p.x == col && p.y == y) {
                        (
                            bg.unwrap_or(background),
                            Some(colors.cursor.map_or(fg, color)),
                        )
                    } else {
                        (fg, bg)
                    };
                if glyph.is_empty() || style.invisible {
                    glyph.clear();
                    glyph.push(' ');
                }
                text.push_str(&glyph);
                if let Some(prev) = line.last_mut()
                    && prev.fg == fg
                    && prev.bg == bg
                    && prev.bold == style.bold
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
                    });
                }
            }
            text.truncate(text.trim_end().len());
            text.push('\n');
            screen.text.push_str(&text);
            screen.lines.push(Arc::new(Line {
                id,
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
}
