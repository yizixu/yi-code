use anyhow::Result;
use ghostty_vt::{
    Event, RenderState, Terminal, TerminalOptions,
    render::{CellIterator, RowIterator},
    screen::CellWide,
    style::{Palette, RgbColor},
    terminal::{ColorScheme, Mode, ScrollViewport},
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

#[derive(Clone, Default)]
pub struct Screen {
    pub background: u32,
    pub cursor: Option<(u16, u16)>,
    pub lines: Vec<Vec<Span>>,
    pub text: String,
}
#[derive(Clone)]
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
        };
        emulator.set_theme(theme)?;
        Ok(emulator)
    }

    pub fn set_theme(&mut self, theme: TerminalTheme) -> Result<()> {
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
        Ok(())
    }

    pub fn scroll(&mut self, lines: i32) {
        self.terminal
            .scroll_viewport(ScrollViewport::Delta(lines as isize));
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
        let snapshot = self.render.update(&self.terminal)?;
        let cursor = snapshot.cursor()?;
        let colors = snapshot.colors()?;
        let foreground = color(colors.foreground);
        let background = color(colors.background);
        let mut screen = Screen {
            background,
            cursor: cursor.viewport.map(|p| (p.x, p.y)),
            ..Default::default()
        };
        let mut rows = self.rows.update(&snapshot)?;
        while let Some(row) = rows.next() {
            let y = screen.lines.len() as u16;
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
                let mut glyph = String::new();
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
                    glyph = " ".into()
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
                        text: glyph,
                        width,
                        fg,
                        bg,
                        bold: style.bold,
                    });
                }
            }
            screen.text.push_str(text.trim_end());
            screen.text.push('\n');
            screen.lines.push(line);
        }
        snapshot.clean()?;
        Ok(screen)
    }
}
