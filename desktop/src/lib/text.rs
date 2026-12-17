// 文字を描く (aifont を glyph.rs (ab_glyph) で点にする)
#![allow(dead_code)]
use crate::glyph;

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

pub struct Text {
    font: glyph::Font,
    /// 点にした字 ((字, 大きさ) → 形と濃さ)。バーやタブは同じ字を何度も描く
    cache: std::cell::RefCell<std::collections::HashMap<(char, u32), (glyph::Metrics, Vec<u8>)>>,
}

impl Text {
    pub fn load(path: &str) -> Result<Text, String> {
        let data = std::fs::read(path).map_err(|e| format!("{}: {}", path, e))?;
        let font = glyph::Font::from_bytes(data).map_err(|e| format!("{}: {}", path, e))?;
        Ok(Text { font, cache: Default::default() })
    }

    /// 幅 (画素)
    pub fn width(&self, s: &str, size: f32) -> i32 {
        s.chars().map(|c| self.font.metrics(c, size).advance_width).sum::<f32>().round() as i32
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
        for c in s.chars() {
            self.glyph(c, size, |m, bitmap| {
                blit(fb, m, bitmap, pen.round() as i32 + m.xmin, y - m.height as i32 - m.ymin, rgb);
                pen += m.advance_width;
            });
        }
    }

    /// アイコン (1 字目) を、絵の真ん中が (cx, cy) に来るように描く
    pub fn icon(&self, fb: &mut impl Canvas, s: &str, cx: i32, cy: i32, size: f32, rgb: u32) {
        let Some(c) = s.chars().next() else { return };
        self.glyph(c, size, |m, bitmap| blit(fb, m, bitmap, cx - m.width as i32 / 2, cy - m.height as i32 / 2, rgb));
    }

    /// 真ん中にそろえて描く
    pub fn center(&self, fb: &mut impl Canvas, s: &str, y: i32, size: f32, rgb: u32) {
        let x = (fb.width() - self.width(s, size)) / 2;
        self.draw(fb, s, x, y, size, rgb);
    }
}
