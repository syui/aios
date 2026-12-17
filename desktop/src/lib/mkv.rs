// Matroska を、流しながら書く (aivideo-enc から ffmpeg へ渡す入れもの): 動画 (H.264) が 1 番、音 (S16 の PCM) が 2 番
// 大きさは「わからない」のまま書いて、あとへはもどらない。時刻は 1 ms ごと (ffmpeg の側で、数から計算しなおす)
use std::io::{self, Write};

pub struct Mkv<W: Write> {
    out: W,
    /// いまのかたまり (Cluster) のはじめの時刻
    base: Option<u64>,
}

/// 長さ (8 バイトの形で)
fn size(n: usize) -> [u8; 8] {
    let mut b = (n as u64).to_be_bytes();
    b[0] = 1;
    b
}

fn el(id: u32, body: &[u8]) -> Vec<u8> {
    let b = id.to_be_bytes();
    let mut v = b[b.iter().position(|x| *x != 0).unwrap()..].to_vec();
    v.extend(size(body.len()));
    v.extend(body);
    v
}

fn num(id: u32, n: u64) -> Vec<u8> {
    el(id, &n.to_be_bytes())
}

fn group(id: u32, parts: &[Vec<u8>]) -> Vec<u8> {
    el(id, &parts.concat())
}

/// 大きさのわからない、開いたままの入れもの
fn open(id: u32) -> Vec<u8> {
    let mut v = id.to_be_bytes().to_vec();
    v.extend([1, 255, 255, 255, 255, 255, 255, 255]);
    v
}

/// SPS と PPS (NAL のまま) から avcC
pub fn avcc(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut v = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
    v.extend((sps.len() as u16).to_be_bytes());
    v.extend(sps);
    v.push(1);
    v.extend((pps.len() as u16).to_be_bytes());
    v.extend(pps);
    // High: 4:2:0、8 ビット
    v.extend([0xfd, 0xf8, 0xf8, 0]);
    v
}

impl<W: Write> Mkv<W> {
    pub fn new(mut out: W, (w, h): (u32, u32), fps: u32, avcc: &[u8], sound: bool) -> io::Result<Mkv<W>> {
        out.write_all(&group(0x1a45_dfa3, &[num(0x4286, 1), num(0x42f7, 1), num(0x42f2, 4), num(0x42f3, 8), el(0x4282, b"matroska"), num(0x4287, 4), num(0x4285, 2)]))?;
        out.write_all(&open(0x1853_8067))?;
        out.write_all(&group(0x1549_a966, &[num(0x2a_d7b1, 1_000_000), el(0x4d80, b"aivideo"), el(0x5741, b"aivideo")]))?;
        let video = group(0xe0, &[num(0xb0, w as u64), num(0xba, h as u64)]);
        let mut tracks = vec![group(0xae, &[num(0xd7, 1), num(0x73c5, 1), num(0x83, 1), num(0x9c, 0), el(0x86, b"V_MPEG4/ISO/AVC"), num(0x23e383, 1_000_000_000 / fps as u64), el(0x63a2, avcc), video])];
        if sound {
            let audio = group(0xe1, &[el(0xb5, &48000f64.to_be_bytes()), num(0x9f, 2), num(0x6264, 16)]);
            tracks.push(group(0xae, &[num(0xd7, 2), num(0x73c5, 2), num(0x83, 2), num(0x9c, 0), el(0x86, b"A_PCM/INT/LIT"), audio]));
        }
        out.write_all(&group(0x1654_ae6b, &tracks))?;
        Ok(Mkv { out, base: None })
    }

    /// 1 つ書く。key は、そこから見はじめられるもの (動画ならここで、次のかたまりにする)
    pub fn put(&mut self, track: u8, ms: u64, key: bool, body: &[u8]) -> io::Result<()> {
        let far = self.base.is_none_or(|b| ms + 1000 < b || ms.saturating_sub(b) > 5000);
        if far || track == 1 && key {
            self.out.write_all(&open(0x1f43_b675))?;
            self.out.write_all(&num(0xe7, ms))?;
            self.base = Some(ms);
        }
        let at = ms as i64 - self.base.unwrap() as i64;
        let mut b = vec![0xa3];
        b.extend(size(body.len() + 4));
        b.push(0x80 | track);
        b.extend((at as i16).to_be_bytes());
        b.push(if key { 0x80 } else { 0 });
        self.out.write_all(&b)?;
        self.out.write_all(body)?;
        self.out.flush()
    }
}
