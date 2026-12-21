// 絵文字を色のある点にする: Noto Color Emoji (CBDT。字ごとに PNG の絵) を、字の大きさに縮める
//   aifont にない字だけ使う (text.rs と aiterm)。何字かで 1 つの絵になるもの (👨‍👩‍👧 🇯🇵 👍🏽 1️⃣) は、フォントの GSUB の
//   合字 (lookup 4) を引いて 1 つにする。フォントは noto-fonts-emoji パッケージ (なければ絵文字は □ のまま)
#![allow(dead_code)]
use crate::glyph::Metrics;
use owned_ttf_parser::{AsFaceRef, Face, GlyphId, OwnedFace, RasterImageFormat};
use owned_ttf_parser::gsub::SubstitutionSubtable;
use zune_core::bytestream::ZCursor;
use zune_core::options::DecoderOptions;

pub const FONT: &str = "/usr/share/fonts/noto/NotoColorEmoji.ttf";

/// 見えない字: 絵文字の形を選ぶ印 (VS15、VS16) と、つなぐ印 (ZWJ)。aifont になければ描かず、幅もない
pub fn invisible(c: char) -> bool {
    matches!(c, '\u{FE0E}' | '\u{FE0F}' | '\u{200D}')
}

/// 前の絵文字につく字: 形を選ぶ印、つなぐ印、囲みのキーキャップ、肌の色、旗のタグ
fn joins(c: char) -> bool {
    invisible(c) || matches!(c, '\u{20E3}' | '\u{1F3FB}'..='\u{1F3FF}' | '\u{E0020}'..='\u{E007F}')
}

fn regional(c: char) -> bool {
    matches!(c, '\u{1F1E6}'..='\u{1F1FF}')
}

/// 色のある絵: 形は fontdue の Metrics と同じ意味 (ymin はベースラインから上へ、絵の下)。色は 1 画素 [R, G, B, 濃さ]
pub struct Image {
    pub m: Metrics,
    pub px: Vec<[u8; 4]>,
}

pub struct Emoji {
    face: OwnedFace,
}

impl Emoji {
    pub fn load(path: &str) -> Result<Emoji, String> {
        let data = std::fs::read(path).map_err(|e| format!("{}: {}", path, e))?;
        Emoji::from_bytes(data).map_err(|e| format!("{}: {}", path, e))
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Emoji, String> {
        let face = OwnedFace::from_vec(data, 0).map_err(|e| e.to_string())?;
        if face.as_face_ref().tables().cbdt.is_none() {
            return Err("no color bitmaps (CBDT)".into());
        }
        Ok(Emoji { face })
    }

    fn face(&self) -> &Face<'_> {
        self.face.as_face_ref()
    }

    /// その字の絵があるか
    pub fn has(&self, c: char) -> bool {
        self.face().glyph_index(c).is_some_and(|g| g.0 != 0)
    }

    /// 字の並びの頭から、1 つの絵になるところ: (使った字の数, 絵)。頭の字の絵がなければ None
    pub fn cluster(&self, s: &[char]) -> Option<(usize, GlyphId)> {
        // つく字 (VS16 や ZWJ) からは始めない: フォントには形のない字として入っている
        if joins(*s.first()?) {
            return None;
        }
        let first = self.face().glyph_index(s[0]).filter(|g| g.0 != 0)?;
        // 1 つになるかもしれない字のまとまり: ZWJ のあとの字、つく字、旗の 2 字目
        let mut end = 1;
        while let Some(&c) = s.get(end) {
            let after_zwj = s[end - 1] == '\u{200D}';
            if !(joins(c) || after_zwj || (end == 1 && regional(s[0]) && regional(c))) {
                break;
            }
            end += 1;
        }
        // 絵のある字だけを並べ (where = 字の番号)、合字を引く。VS16 は、ある並びとない並びの両方で
        let mut best = (1, first);
        for keep_vs in [true, false] {
            let (mut glyphs, mut at) = (Vec::new(), Vec::new());
            for (i, &c) in s[..end].iter().enumerate() {
                if !keep_vs && matches!(c, '\u{FE0E}' | '\u{FE0F}') {
                    continue;
                }
                if let Some(g) = self.face().glyph_index(c).filter(|g| g.0 != 0) {
                    glyphs.push(g);
                    at.push(i);
                }
            }
            if let Some((n, g)) = self.ligature(&glyphs)
                && at[n - 1] + 1 > best.0
            {
                best = (at[n - 1] + 1, g);
            }
        }
        // 合字にならなかった残りのうち、つく字 (VS16、肌の色) は、この絵のもの。ZWJ のあとの絵は、次の絵として描く
        let mut used = best.0;
        while let Some(&c) = s.get(used) {
            if c == '\u{200D}' || !joins(c) {
                break;
            }
            used += 1;
        }
        Some((used, best.1))
    }

    /// glyphs の頭から、いちばん長い合字: (使った絵の数, 合字の絵)
    fn ligature(&self, glyphs: &[GlyphId]) -> Option<(usize, GlyphId)> {
        let gsub = self.face().tables().gsub?;
        let mut best: Option<(usize, GlyphId)> = None;
        for lookup in gsub.lookups {
            for sub in lookup.subtables.into_iter::<SubstitutionSubtable>() {
                let SubstitutionSubtable::Ligature(l) = sub else { continue };
                let Some(set) = l.coverage.get(glyphs[0]).and_then(|i| l.ligature_sets.get(i)) else { continue };
                for lig in set {
                    let n = lig.components.len() as usize + 1;
                    if n > glyphs.len() || best.is_some_and(|(b, _)| b >= n) {
                        continue;
                    }
                    if lig.components.into_iter().zip(&glyphs[1..]).all(|(a, b)| a == *b) {
                        best = Some((n, lig.glyph));
                    }
                }
            }
        }
        best.filter(|(n, _)| *n > 1)
    }

    /// 送り幅 (size は em の画素)
    pub fn advance(&self, g: GlyphId, size: f32) -> f32 {
        let f = self.face();
        f.glyph_hor_advance(g).unwrap_or(0) as f32 * size / f.units_per_em() as f32
    }

    /// 絵を size (em の画素) に縮めたもの
    pub fn image(&self, g: GlyphId, size: f32) -> Option<Image> {
        let img = self.face().glyph_raster_image(g, u16::MAX)?;
        if img.format != RasterImageFormat::PNG || img.pixels_per_em == 0 {
            return None;
        }
        let (src, sw, sh) = png(img.data)?;
        let s = size / img.pixels_per_em as f32;
        let (w, h) = (((sw as f32 * s).round() as usize).max(1), ((sh as f32 * s).round() as usize).max(1));
        let px = shrink(&src, sw, sh, w, h);
        let m = Metrics { xmin: (img.x as f32 * s).round() as i32, ymin: (img.y as f32 * s).round() as i32, width: w, height: h, advance_width: self.advance(g, size) };
        Some(Image { m, px })
    }
}

/// PNG を RGBA に
fn png(b: &[u8]) -> Option<(Vec<[u8; 4]>, usize, usize)> {
    let o = DecoderOptions::default().set_max_width(1024).set_max_height(1024).png_set_strip_to_8bit(true);
    let mut d = zune_png::PngDecoder::new_with_options(ZCursor::new(b), o);
    let raw = d.decode_raw().ok()?;
    let (w, h) = d.dimensions()?;
    let n = d.colorspace()?.num_components();
    if w == 0 || h == 0 || !(1..=4).contains(&n) || raw.len() != w * h * n {
        return None;
    }
    let px = raw
        .chunks_exact(n)
        .map(|p| match n {
            1 => [p[0], p[0], p[0], 255],
            2 => [p[0], p[0], p[0], p[1]],
            3 => [p[0], p[1], p[2], 255],
            _ => [p[0], p[1], p[2], p[3]],
        })
        .collect();
    Some((px, w, h))
}

/// 縮める (大きくもする): 行き先の 1 画素に入るもとの画素を、濃さをかけて平均する
fn shrink(src: &[[u8; 4]], sw: usize, sh: usize, w: usize, h: usize) -> Vec<[u8; 4]> {
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        let (y0, y1) = (y * sh / h, ((y + 1) * sh).div_ceil(h).max(y * sh / h + 1).min(sh));
        for x in 0..w {
            let (x0, x1) = (x * sw / w, ((x + 1) * sw).div_ceil(w).max(x * sw / w + 1).min(sw));
            let (mut sum, mut a, mut n) = ([0u32; 3], 0u32, 0u32);
            for row in src[y0 * sw..y1 * sw].chunks_exact(sw) {
                for p in &row[x0..x1] {
                    let pa = p[3] as u32;
                    (0..3).for_each(|c| sum[c] += p[c] as u32 * pa);
                    a += pa;
                    n += 1;
                }
            }
            let avg = |v: u32| v.checked_div(a).unwrap_or(0) as u8;
            out.push([avg(sum[0]), avg(sum[1]), avg(sum[2]), (a / n.max(1)) as u8]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 本物のフォントで (AIOS_EMOJI_FONT か、入っていれば FONT。どちらもなければ見ない)
    fn font() -> Option<Emoji> {
        let path = std::env::var("AIOS_EMOJI_FONT").unwrap_or_else(|_| FONT.into());
        Emoji::load(&path).ok()
    }

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    #[test]
    fn sequences_become_one_picture() {
        let Some(e) = font() else { return };
        for (s, n) in [("🎉x", 1), ("❤️x", 2), ("👍🏽x", 2), ("🇯🇵x", 2), ("1️⃣x", 3), ("👨‍👩‍👧x", 5), ("🏳️‍🌈x", 4), ("🏴󠁧󠁢󠁳󠁣󠁴󠁿x", 7)] {
            let (used, g) = e.cluster(&chars(s)).unwrap_or_else(|| panic!("{s}: no picture"));
            assert_eq!(used, n, "{s}");
            let img = e.image(g, 16.0).unwrap_or_else(|| panic!("{s}: no image"));
            assert!(img.m.width >= 16 && img.m.width <= 24 && img.m.height >= 14 && img.m.height <= 24, "{s}: {:?}", img.m);
            assert!(img.px.iter().filter(|p| p[3] == 255).count() > 16, "{s}: a picture");
            // 家族は灰色の影絵 (Noto 15.1 から)。ほかは色がある
            assert!(s.starts_with('👨') || img.px.iter().any(|p| p[3] == 255 && (p[0] != p[1] || p[1] != p[2])), "{s}: has colour");
        }
        // 2 つの旗、ZWJ でつながらないもの: 1 つずつ
        assert_eq!(e.cluster(&chars("🇯🇵🇺🇸")).map(|c| c.0), Some(2));
        assert_eq!(e.cluster(&chars("🎉\u{200D}🦄")).map(|c| c.0), Some(1), "絵のない ZWJ の並びは、頭の絵だけ");
        assert!(e.cluster(&chars("あ")).is_none());
        assert!(e.cluster(&chars("\u{FE0F}🎉")).is_none() && e.cluster(&chars("\u{200D}")).is_none(), "印からは始めない");
        assert!(e.has('🎉') && !e.has('あ'));
    }

    #[test]
    fn shrinking_keeps_colour_and_edges() {
        let red = [255, 0, 0, 255];
        let clear = [0, 0, 0, 0];
        let src: Vec<[u8; 4]> = (0..16).map(|i| if i % 4 < 2 { red } else { clear }).collect();
        let out = shrink(&src, 4, 4, 2, 2);
        assert_eq!(out, vec![red, clear, red, clear]);
        let half = shrink(&src, 4, 4, 1, 1);
        assert_eq!(half, vec![[255, 0, 0, 127]], "透けるところは色を変えずに、濃さだけ");
        assert_eq!(shrink(&[red], 1, 1, 3, 3).len(), 9);
    }
}
