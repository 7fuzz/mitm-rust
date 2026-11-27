use alacritty_terminal::vte::ansi::Color;
use egui::Color32;

#[derive(Clone)]
pub struct Theme {
    pub fg: Color32,
    pub bg: Color32,
    pub cursor: Color32,
    pub selection: Color32,
    pub palette: [Color32; 16],
    pub copy_on_select: bool,
}

impl Default for Theme {
    fn default() -> Self {
        let hex = |v: u32| Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8);
        Self {
            fg: hex(0xc0caf5),
            bg: hex(0x1a1b26),
            cursor: hex(0xc0caf5),
            selection: hex(0x33467c),
            palette: [
                0x15161e, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xa9b1d6, 0x414868, 0xf7768e,
                0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xc0caf5,
            ]
            .map(hex),
            copy_on_select: true,
        }
    }
}

impl Theme {
    pub fn light() -> Self {
        let hex = |v: u32| Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8);
        Self {
            fg: hex(0x343b58),
            bg: hex(0xd5d6db),
            cursor: hex(0x343b58),
            selection: hex(0xb7c1e3),
            palette: [
                0x0f0f14, 0x8c4351, 0x485e30, 0x8f5e15, 0x34548a, 0x5a4a78, 0x0f4b6e, 0x6172b0, 0x9699a3, 0x8c4351,
                0x33635c, 0x8f5e15, 0x34548a, 0x5a4a78, 0x0f4b6e, 0x343b58,
            ]
            .map(hex),
            copy_on_select: true,
        }
    }

    fn indexed(&self, index: u8) -> Color32 {
        match index {
            0..=15 => self.palette[index as usize],
            16..=231 => {
                let i = index - 16;
                let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                Color32::from_rgb(level(i / 36), level(i / 6 % 6), level(i % 6))
            }
            _ => {
                let v = 8 + (index - 232) * 10;
                Color32::from_rgb(v, v, v)
            }
        }
    }

    pub(crate) fn resolve(&self, color: Color) -> Color32 {
        match color {
            Color::Spec(c) => Color32::from_rgb(c.r, c.g, c.b),
            Color::Indexed(i) => self.indexed(i),
            Color::Named(named) => match named as usize {
                n @ 0..=15 => self.palette[n],
                256 | 267 => self.fg,
                257 => self.bg,
                258 => self.cursor,
                n @ 259..=266 => self.indexed((n - 259) as u8).gamma_multiply(0.6),
                _ => self.fg,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::vte::ansi::NamedColor;

    #[test]
    fn indexed_covers_palette_cube_and_grayscale() {
        let theme = Theme::default();
        assert_eq!(theme.indexed(1), theme.palette[1]);
        assert_eq!(theme.indexed(16), Color32::from_rgb(0, 0, 0));
        assert_eq!(theme.indexed(231), Color32::from_rgb(255, 255, 255));
        assert_eq!(theme.indexed(232), Color32::from_rgb(8, 8, 8));
        assert_eq!(theme.indexed(255), Color32::from_rgb(238, 238, 238));
    }

    #[test]
    fn named_colors_map_to_theme_slots() {
        let theme = Theme::default();
        assert_eq!(theme.resolve(Color::Named(NamedColor::Red)), theme.palette[1]);
        assert_eq!(theme.resolve(Color::Named(NamedColor::Foreground)), theme.fg);
        assert_eq!(theme.resolve(Color::Named(NamedColor::Background)), theme.bg);
        assert_eq!(theme.resolve(Color::Named(NamedColor::Cursor)), theme.cursor);
    }
}
