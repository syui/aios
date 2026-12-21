// 文字を描く (aifont を glyph.rs (ab_glyph) で点にする。aifont にない絵文字は emoji.rs の色のある絵で)
#![allow(dead_code)]
use crate::{emoji, glyph};

/// aifont (英字・日本語・Nerd Fonts のアイコンが 1 つに入っている)
pub const FONT: &str = "/usr/share/fonts/aifont/aifont.ttf";

/// 字を描けるところ (aiwm の画面か、パネルの窓)
pub trait Canvas {
    fn width(&self) -> i32;
    /// 点に、色を濃さ a (0..=255) で重ねる
    fn blend(&mut self, x: i32, y: i32, rgb: u32, a: u32);
}

/// 角の丸い四角 (左、上、幅、高さ)。a は濃さ (0..=255)
pub fn round(fb: &mut impl Canvas, (left, top, w, h): (i32, i32, i32, i32), radius: i32, rgb: u32, a: u32) {
    let rad = radius.min(w / 2).min(h / 2) as f32;
    // 角の円の中心からの遠さで、ふちをなめらかに
    let edge = |v: i32, n: i32| (rad - (v as f32 + 0.5)).max(v as f32 + 0.5 - (n as f32 - rad)).max(0.0);
    for y in 0..h {
        for x in 0..w {
            let cover = (rad + 0.5 - edge(x, w).hypot(edge(y, h))).clamp(0.0, 1.0);
            fb.blend(left + x, top + y, rgb, if rad > 0.0 { (cover * a as f32).round() as u32 } else { a });
        }
    }
}

fn blit(fb: &mut impl Canvas, m: &glyph::Metrics, bitmap: &[u8], x: i32, y: i32, rgb: u32) {
    for row in 0..m.height {
        for col in 0..m.width {
            fb.blend(x + col as i32, y + row as i32, rgb, bitmap[row * m.width + col] as u32);
        }
    }
}

/// 色のある絵 (絵文字) を描く。字の色は使わない
fn blit_color(fb: &mut impl Canvas, img: &emoji::Image, x: i32, y: i32) {
    for row in 0..img.m.height {
        for col in 0..img.m.width {
            let [r, g, b, a] = img.px[row * img.m.width + col];
            if a > 0 {
                fb.blend(x + col as i32, y + row as i32, (r as u32) << 16 | (g as u32) << 8 | b as u32, a as u32);
            }
        }
    }
}

/// 描く 1 つ: aifont の字か、絵文字 (何字かで 1 つのこともある)
#[derive(Clone, Copy)]
enum Piece {
    Char(char),
    Emoji(owned_ttf_parser::GlyphId),
}

pub struct Text {
    font: glyph::Font,
    /// 絵文字のフォント (なければ aifont にない字は □ のまま)
    emoji: Option<emoji::Emoji>,
    /// 点にした字 ((字, 大きさ) → 形と濃さ)。バーやタブは同じ字を何度も描く
    cache: std::cell::RefCell<std::collections::HashMap<(char, u32), (glyph::Metrics, Vec<u8>)>>,
    /// 縮めた絵文字 ((絵, 大きさ) → 絵)
    colors: std::cell::RefCell<std::collections::HashMap<(u16, u32), Option<emoji::Image>>>,
}

impl Text {
    pub fn load(path: &str) -> Result<Text, String> {
        let data = std::fs::read(path).map_err(|e| format!("{}: {}", path, e))?;
        let font = glyph::Font::from_bytes(data).map_err(|e| format!("{}: {}", path, e))?;
        Ok(Text { font, emoji: emoji::Emoji::load(emoji::FONT).ok(), cache: Default::default(), colors: Default::default() })
    }

    /// 絵文字のフォントを入れかえる (試しに)
    pub fn with_emoji(mut self, e: Option<emoji::Emoji>) -> Text {
        self.emoji = e;
        self
    }

    /// 文字列を描く順の Piece に。aifont にない字と、うしろに VS16 (U+FE0F) のある字は絵文字で。見えない印は飛ばす
    fn pieces(&self, s: &str) -> Vec<Piece> {
        let cs: Vec<char> = s.chars().collect();
        let mut out = Vec::with_capacity(cs.len());
        let mut i = 0;
        while i < cs.len() {
            let c = cs[i];
            let mine = self.font.has(c);
            if let Some(e) = &self.emoji
                && (!mine || cs.get(i + 1) == Some(&'\u{FE0F}'))
                && let Some((n, g)) = e.cluster(&cs[i..])
            {
                out.push(Piece::Emoji(g));
                i += n;
                continue;
            }
            if mine || !emoji::invisible(c) {
                out.push(Piece::Char(c));
            }
            i += 1;
        }
        out
    }

    fn advance(&self, p: Piece, size: f32) -> f32 {
        match (p, &self.emoji) {
            (Piece::Emoji(g), Some(e)) => e.advance(g, size),
            (Piece::Char(c), _) => self.font.metrics(c, size).advance_width,
            _ => 0.0,
        }
    }

    /// 縮めた絵文字を f に渡す (絵がなければ何もしない)
    fn color(&self, g: owned_ttf_parser::GlyphId, size: f32, f: impl FnOnce(&emoji::Image)) {
        let Some(e) = &self.emoji else { return };
        let mut colors = self.colors.borrow_mut();
        if let Some(img) = colors.entry((g.0, size.to_bits())).or_insert_with(|| e.image(g, size)) {
            f(img);
        }
    }

    /// 幅 (画素)
    pub fn width(&self, s: &str, size: f32) -> i32 {
        self.pieces(s).into_iter().map(|p| self.advance(p, size)).sum::<f32>().round() as i32
    }

    /// 幅 w に入るだけ (入らなければ終わりを … に)
    pub fn fit(&self, s: &str, w: i32, size: f32) -> String {
        let mut t = s.to_string();
        while self.width(&t, size) > w && t.chars().count() > 1 {
            let keep = t.trim_end_matches('…').chars().count() - 1;
            t = t.chars().take(keep).collect::<String>() + "…";
        }
        t
    }

    /// 点にした字を f に渡す
    fn glyph(&self, c: char, size: f32, f: impl FnOnce(&glyph::Metrics, &[u8])) {
        let key = (c, size.to_bits());
        let mut cache = self.cache.borrow_mut();
        let (m, bitmap) = cache.entry(key).or_insert_with(|| self.font.rasterize(c, size));
        f(m, bitmap);
    }

    /// (x, y) を左、ベースラインにして描く
    pub fn draw(&self, fb: &mut impl Canvas, s: &str, x: i32, y: i32, size: f32, rgb: u32) {
        let mut pen = x as f32;
        for p in self.pieces(s) {
            match p {
                Piece::Char(c) => self.glyph(c, size, |m, bitmap| {
                    blit(fb, m, bitmap, pen.round() as i32 + m.xmin, y - m.height as i32 - m.ymin, rgb);
                }),
                Piece::Emoji(g) => self.color(g, size, |img| {
                    blit_color(fb, img, pen.round() as i32 + img.m.xmin, y - img.m.height as i32 - img.m.ymin);
                }),
            }
            pen += self.advance(p, size);
        }
    }

    /// アイコン (はじめの 1 つ) を、絵の真ん中が (cx, cy) に来るように描く
    pub fn icon(&self, fb: &mut impl Canvas, s: &str, cx: i32, cy: i32, size: f32, rgb: u32) {
        match self.pieces(s).first() {
            Some(&Piece::Char(c)) => self.glyph(c, size, |m, bitmap| blit(fb, m, bitmap, cx - m.width as i32 / 2, cy - m.height as i32 / 2, rgb)),
            Some(&Piece::Emoji(g)) => self.color(g, size, |img| blit_color(fb, img, cx - img.m.width as i32 / 2, cy - img.m.height as i32 / 2)),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// aifont と絵文字のフォントがある機械で (AIOS_EMOJI_FONT か emoji::FONT。なければ見ない)
    fn text() -> Option<Text> {
        let e = emoji::Emoji::load(&std::env::var("AIOS_EMOJI_FONT").unwrap_or_else(|_| emoji::FONT.into())).ok()?;
        Some(Text::load(FONT).ok()?.with_emoji(Some(e)))
    }

    struct Buf(Vec<(u32, u32)>, i32);

    impl Canvas for Buf {
        fn width(&self) -> i32 {
            self.1
        }
        fn blend(&mut self, x: i32, y: i32, rgb: u32, a: u32) {
            if (0..self.1).contains(&x) && (0..self.1).contains(&y) {
                self.0[(y * self.1 + x) as usize] = (rgb, a);
            }
        }
    }

    #[test]
    fn emoji_come_in_colour_where_aifont_has_none() {
        let Some(t) = text() else { return };
        let kinds = |s: &str| t.pieces(s).iter().map(|p| if matches!(p, Piece::Char(_)) { 'c' } else { 'e' }).collect::<String>();
        assert_eq!(kinds("あa🎉"), "cce");
        assert_eq!(kinds("👨‍👩‍👧 🇯🇵"), "ece", "つながった絵文字と旗は 1 つ");
        assert_eq!(kinds("❤️"), "e", "VS16 は絵を選ぶ");
        assert_eq!(kinds("x\u{FE0F}\u{200D}"), "c", "絵のない字のあとの見えない印は描かない");
        let w = t.width("🎉", 20.0);
        assert!((20..=30).contains(&w), "{w}");
        assert_eq!(t.width("ab", 20.0), t.width("a\u{FE0F}b", 20.0) - t.width("a\u{FE0F}", 20.0) + t.width("a", 20.0));
        let mut b = Buf(vec![(0, 0); 64 * 64], 64);
        t.draw(&mut b, "🎉", 4, 40, 20.0, 0xffffff);
        assert!(b.0.iter().any(|&(rgb, a)| a == 255 && rgb != 0xffffff && (rgb >> 16 & 255) != (rgb & 255)), "字の色でなく、絵の色");
    }
}
