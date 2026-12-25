// aiwm shot: いまの画面を PNG に (AI の目。人が撮るのにも)
//   aiwm shot [--output モニター] [--area X,Y,幅,高さ] [--max 画素] ファイル.png
//   --area は、モニターをみな並べた絵の中の四角 (aiwm への頼みの see の rect と同じ)。--max は、長いほうの辺をそれまでに縮める。
//   ファイルが - なら標準出力へ。ファイルに書いたら、撮ったところ (rect) と絵の大きさ (size) を JSON で言う
// 画面を録る口 (capture.rs) から 1 枚もらい、ここで重ねる: GPU の窓を CPU で読むのは大きな画面だと時間がかかるので、aiwm を
// 待たせないように別のプログラムで
use crate::{capture, dma, wl};
use std::collections::HashMap;
use std::os::fd::{FromRawFd, OwnedFd};
use wl::{Arg, Conn, Msg};
use zune_core::bit_depth::BitDepth;
use zune_core::colorspace::ColorSpace;
use zune_core::options::EncoderOptions;

/// aiwm の答えを待つ時間
const WAIT_MS: i32 = 5000;

/// 四角 (x, y, 幅, 高さ)
type Area = (i32, i32, i32, i32);

struct Args {
    output: Option<String>,
    area: Option<Area>,
    max: Option<usize>,
    file: String,
}

fn args(mut it: impl Iterator<Item = String>) -> Option<Args> {
    let mut a = Args { output: None, area: None, max: None, file: String::new() };
    while let Some(s) = it.next() {
        match s.as_str() {
            "--output" => a.output = Some(it.next()?),
            "--area" => {
                let v: Vec<i32> = it.next()?.split(',').map(|n| n.trim().parse().ok()).collect::<Option<_>>()?;
                a.area = Some(<[i32; 4]>::try_from(v).ok().filter(|v| v[2] > 0 && v[3] > 0)?.into());
            }
            "--max" => a.max = Some(it.next()?.parse().ok().filter(|n| *n > 0)?),
            s if a.file.is_empty() && (s == "-" || !s.starts_with('-')) => a.file = s.into(),
            _ => return None,
        }
    }
    (!a.file.is_empty()).then_some(a)
}

pub fn run(it: impl Iterator<Item = String>) -> i32 {
    let Some(a) = args(it) else {
        eprintln!("usage: aiwm shot [--output NAME] [--area X,Y,W,H] [--max PIXELS] FILE.png");
        return 2;
    };
    match shoot(&a) {
        Ok(said) => {
            if a.file != "-" {
                println!("{}", said);
            }
            0
        }
        Err(e) => {
            eprintln!("aiwm: shot: {}", e);
            1
        }
    }
}

fn shoot(a: &Args) -> Result<String, String> {
    let (at, mut pic) = take(a)?;
    // 撮るところ (モニターの中の四角)
    let all = (0, 0, pic.w as i32, pic.h as i32);
    let area = a.area.map_or(all, |r| (r.0 - at.0, r.1 - at.1, r.2, r.3));
    let r = clip(area, all).ok_or("nothing of that area is on the screen")?;
    pic = pic.cut(r);
    if let Some(m) = a.max {
        pic = pic.shrink(m);
    }
    let png = pic.png()?;
    if a.file == "-" {
        std::io::Write::write_all(&mut std::io::stdout(), &png).map_err(|e| e.to_string())?;
    } else {
        std::fs::write(&a.file, &png).map_err(|e| format!("{}: {}", a.file, e))?;
    }
    Ok(serde_json::json!({ "rect": [r.0 + at.0, r.1 + at.1, r.2, r.3], "size": [pic.w, pic.h] }).to_string())
}

/// 2 つの四角の重なり
fn clip(a: Area, b: Area) -> Option<Area> {
    let (x0, y0) = (a.0.max(b.0), a.1.max(b.1));
    let (x1, y1) = ((a.0 + a.2).min(b.0 + b.2), (a.1 + a.3).min(b.1 + b.3));
    (x0 < x1 && y0 < y1).then_some((x0, y0, x1 - x0, y1 - y0))
}

/// 絵 (0xAARRGGBB。アルファは掛けてある)
struct Pic {
    w: usize,
    h: usize,
    px: Vec<u32>,
}

impl Pic {
    /// top を (x, y) に重ねる
    fn over(&mut self, top: &Pic, x: i32, y: i32) {
        let Some(r) = clip((x, y, top.w as i32, top.h as i32), (0, 0, self.w as i32, self.h as i32)) else { return };
        for j in r.1..r.1 + r.3 {
            let src = &top.px[(j - y) as usize * top.w + (r.0 - x) as usize..][..r.2 as usize];
            let dst = &mut self.px[j as usize * self.w + r.0 as usize..][..r.2 as usize];
            for (d, &p) in dst.iter_mut().zip(src) {
                let inv = 255 - (p >> 24);
                *d = match inv {
                    0 => p,
                    255 if p == 0 => *d,
                    _ => [24, 16, 8, 0].into_iter().fold(0, |v, sh| v | ((p >> sh & 255) + (*d >> sh & 255) * inv / 255).min(255) << sh),
                };
            }
        }
    }

    fn cut(self, r: Area) -> Pic {
        let (x, y, w, h) = (r.0 as usize, r.1 as usize, r.2 as usize, r.3 as usize);
        if (w, h) == (self.w, self.h) {
            return self;
        }
        Pic { w, h, px: (y..y + h).flat_map(|j| &self.px[j * self.w + x..][..w]).copied().collect() }
    }

    /// 長いほうの辺が max になるように縮める (もとの画素の、かかる分だけの平均。字が読めるように)
    fn shrink(self, max: usize) -> Pic {
        let long = self.w.max(self.h);
        if long <= max {
            return self;
        }
        let fit = |n: usize| ((n * max + long / 2) / long).max(1);
        let (w, h) = (fit(self.w), fit(self.h));
        // 縮めたあとの画素ごとの、もとの画素と、その重さ
        let spans = |from: usize, to: usize| -> Vec<Vec<(usize, f32)>> {
            let k = from as f32 / to as f32;
            (0..to)
                .map(|i| {
                    let (a, b) = (i as f32 * k, ((i + 1) as f32 * k).min(from as f32));
                    (a as usize..(b.ceil() as usize).min(from)).map(|s| (s, ((s + 1) as f32).min(b) - (s as f32).max(a))).filter(|s| s.1 > 0.0).collect()
                })
                .collect()
        };
        let (cols, rows) = (spans(self.w, w), spans(self.h, h));
        let mut px = Vec::with_capacity(w * h);
        let mut sum = vec![[0f32; 3]; self.w];
        for row in &rows {
            sum.fill([0.0; 3]);
            for &(y, k) in row {
                for (s, p) in sum.iter_mut().zip(&self.px[y * self.w..][..self.w]) {
                    *s = [s[0] + (p >> 16 & 255) as f32 * k, s[1] + (p >> 8 & 255) as f32 * k, s[2] + (p & 255) as f32 * k];
                }
            }
            let tall: f32 = row.iter().map(|r| r.1).sum();
            for col in &cols {
                let area = tall * col.iter().map(|c| c.1).sum::<f32>();
                let v = [0, 1, 2].map(|i| (col.iter().map(|&(x, k)| sum[x][i] * k).sum::<f32>() / area).round().min(255.0) as u32);
                px.push(0xff << 24 | v[0] << 16 | v[1] << 8 | v[2]);
            }
        }
        Pic { w, h, px }
    }

    fn png(&self) -> Result<Vec<u8>, String> {
        let rgb: Vec<u8> = self.px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
        let options = EncoderOptions::new(self.w, self.h, ColorSpace::RGB, BitDepth::Eight);
        let mut out = vec![];
        zune_png::PngEncoder::new(&rgb, options).encode(&mut out).map_err(|e| format!("png: {:?}", e))?;
        Ok(out)
    }
}

/// aiwm とのつながり
struct Peer {
    conn: Conn,
    next: u32,
    said: Vec<Msg>,
}

impl Peer {
    fn id(&mut self) -> u32 {
        self.next += 1;
        self.next - 1
    }

    /// 次のメッセージ (来るまで待つ)
    fn next(&mut self) -> Result<Msg, String> {
        loop {
            if let Some(mut m) = self.conn.next() {
                if (m.id, m.op) == (1, 0) {
                    m.uint();
                    m.uint();
                    return Err(m.string());
                }
                return Ok(m);
            }
            self.conn.flush().map_err(|e| e.to_string())?;
            let mut p = libc::pollfd { fd: self.conn.fd, events: libc::POLLIN, revents: 0 };
            match unsafe { libc::poll(&mut p, 1, WAIT_MS) } {
                0 => return Err("aiwm does not answer".into()),
                n if n < 0 => return Err(std::io::Error::last_os_error().to_string()),
                _ => {}
            }
            if !self.conn.recv().map_err(|e| e.to_string())? {
                return Err("aiwm closed the connection".into());
            }
        }
    }

    /// wl_display.sync の答えまでのメッセージを said に
    fn sync(&mut self) -> Result<Vec<Msg>, String> {
        let id = self.id();
        self.conn.send(1, 0, &[Arg::O(id)]);
        loop {
            let m = self.next()?;
            if m.id == id {
                return Ok(std::mem::take(&mut self.said));
            }
            self.said.push(m);
        }
    }
}

/// モニター 1 枚を撮る: その場所と、重ねおわった絵
fn take(a: &Args) -> Result<((i32, i32), Pic), String> {
    let conn = Conn::connect().map_err(|e| format!("cannot connect to aiwm: {}", e))?;
    let mut p = Peer { conn, next: 2, said: vec![] };
    let reg = p.id();
    p.conn.send(1, 1, &[Arg::O(reg)]);
    // モニター (番号 → 名前と場所) と、録る口
    let (mut outs, mut manager) = (vec![], None);
    for mut m in p.sync()? {
        let (name, iface) = (m.uint(), m.string());
        if iface == "wl_output" || iface == capture::MANAGER {
            let id = p.id();
            let version = if iface == "wl_output" { 4 } else { 1 };
            p.conn.send(reg, 0, &[Arg::U(name), Arg::S(&iface), Arg::U(version), Arg::O(id)]);
            if version == 1 { manager = Some(id) } else { outs.push((id, String::new(), (0, 0))) }
        }
    }
    let manager = manager.ok_or("this compositor cannot hand out its screen (aiwm can, outside a sandbox)")?;
    for mut m in p.sync()? {
        let Some(o) = outs.iter_mut().find(|o| o.0 == m.id) else { continue };
        match m.op {
            0 => o.2 = (m.int(), m.int()),
            4 => o.1 = m.string(),
            _ => {}
        }
    }
    let names = outs.iter().map(|o| o.1.clone()).collect::<Vec<_>>().join(", ");
    // 名前がなければ、撮るところの左上に近いもの (どこも言わなければ、主のモニター)
    let want = a.area.map_or((0, 0), |r| (r.0, r.1));
    let out = match &a.output {
        Some(n) => outs.iter().find(|o| o.1 == *n).ok_or(format!("no monitor {} (there is {})", n, names))?,
        None => outs.iter().filter(|o| o.2.0 <= want.0 && o.2.1 <= want.1).max_by_key(|o| (o.2.0 + o.2.1, std::cmp::Reverse(o.0))).or(outs.first()).ok_or("no monitor")?,
    };
    let (out, at) = (out.0, out.2);
    let cap = p.id();
    p.conn.send(manager, 1, &[Arg::O(cap), Arg::O(out)]);
    let (mut size, mut mem) = ((0usize, 0usize, 0usize), None);
    let mut buffers = HashMap::new();
    loop {
        let mut m = p.next()?;
        if m.id != cap {
            continue;
        }
        match m.op {
            0 => {
                size = (m.uint() as usize, m.uint() as usize, 0);
                m.uint();
                size.2 = m.uint() as usize;
                mem = p.conn.take_fd().map(|fd| std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) }));
            }
            1 => {
                let v: Vec<u32> = (0..8).map(|_| m.uint()).collect();
                if let Some(fd) = p.conn.take_fd() {
                    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
                    buffers.insert(v[0], dma::Desc { fd, w: v[1], h: v[2], format: v[3], modifier: (v[4] as u64) << 32 | v[5] as u64, offset: v[6], stride: v[7] });
                }
            }
            2 => {
                let v: Vec<i32> = (0..14).map(|_| m.int()).collect();
                let mem = mem.ok_or("no picture came")?;
                let (w, h, slots) = size;
                let read = |at: usize, w: usize, h: usize| {
                    let mut b = vec![0u8; w * h * 4];
                    std::os::unix::fs::FileExt::read_exact_at(&mem, &mut b, at as u64 * 4).map_err(|e| e.to_string())?;
                    Ok::<_, String>(Pic { w, h, px: b.chunks_exact(4).map(|c| u32::from_ne_bytes(c.try_into().unwrap())).collect() })
                };
                let mut pic = Pic { w, h, px: vec![0xff << 24; w * h] };
                // 下に、GPU の窓 (あれば)
                if let Some(b) = buffers.get(&(v[5] as u32)) {
                    let mut px = vec![];
                    if !b.map().is_some_and(|m| b.read(&m, &mut px)) {
                        return Err("cannot read the window's picture from the GPU".into());
                    }
                    let win = Pic { w: b.w as usize, h: b.h as usize, px };
                    let part = clip((v[6], v[7], v[10], v[11]), (0, 0, b.w as i32, b.h as i32)).ok_or("the window has no picture")?;
                    pic.over(&win.cut(part), v[8], v[9]);
                }
                pic.over(&read(v[3] as usize * w * h, w, h)?, 0, 0);
                if v[12] >= 0 && v[13] >= 0 {
                    let (cw, ch) = capture::CURSOR;
                    pic.over(&read(slots * w * h, cw, ch)?, v[12], v[13]);
                }
                // もういらない、と言ってから終わる (次の絵を渡そうとした aiwm が、切れたつながりに書かないように)
                p.conn.send(cap, 0, &[]);
                let _ = p.sync();
                return Ok((at, pic));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(s: &str) -> Option<Args> {
        args(s.split_whitespace().map(String::from))
    }

    #[test]
    fn asking() {
        let a = read("--output DP-1 --area -10,20,300,200 --max 1568 a.png").unwrap();
        assert_eq!((a.output.as_deref(), a.area, a.max, a.file.as_str()), (Some("DP-1"), Some((-10, 20, 300, 200)), Some(1568), "a.png"));
        assert!(read("-").is_some_and(|a| a.file == "-"));
        for bad in ["", "a b", "--area 1,2,3 a", "--area 1,2,0,4 a", "--max 0 a", "--max", "--no a"] {
            assert!(read(bad).is_none(), "{}", bad);
        }
    }

    #[test]
    fn layers() {
        let mut p = Pic { w: 3, h: 2, px: vec![0xff10_2030; 6] };
        // 透明、半分 (掛けてある)、透けない。右と下は、はみ出す
        let top = Pic { w: 3, h: 1, px: vec![0, 0x8040_4040, 0xffff_0000] };
        p.over(&top, 0, 0);
        assert_eq!(p.px[..3], [0xff10_2030, 0xff47_4f57, 0xffff_0000]);
        p.over(&top, 1, 1);
        assert_eq!(p.px[3..], [0xff10_2030, 0xff10_2030, 0xff47_4f57]);
        p.over(&top, 9, -4);
        let c = p.cut((2, 0, 1, 2));
        assert_eq!((c.w, c.h, c.px), (1, 2, vec![0xffff_0000, 0xff47_4f57]));
    }

    #[test]
    fn smaller() {
        // 左半分が黒、右半分が白。まんなかの 1 画素は、かかる分だけ
        let px = (0..4 * 6).map(|i| if i % 6 < 3 { 0xff00_0000 } else { 0xffff_ffff }).collect();
        let p = Pic { w: 6, h: 4, px }.shrink(3);
        assert_eq!((p.w, p.h), (3, 2));
        assert_eq!(p.px[..3], [0xff00_0000, 0xff80_8080, 0xffff_ffff]);
        let q = Pic { w: 2, h: 1, px: vec![1, 2] }.shrink(5);
        assert_eq!((q.w, q.px), (2, vec![1, 2]));
    }

    #[test]
    fn a_png_that_reads_back() {
        let p = Pic { w: 2, h: 1, px: vec![0xff01_0203, 0xfff0_e0d0] };
        let png = p.png().unwrap();
        let mut d = zune_png::PngDecoder::new(zune_core::bytestream::ZCursor::new(&png));
        assert_eq!((d.decode_raw().unwrap(), d.dimensions()), (vec![1, 2, 3, 0xf0, 0xe0, 0xd0], Some((2, 1))));
    }
}
