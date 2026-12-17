// いま鳴っている音を録る口 (カード 0 の録音の口 31: alsa-lib の名前では hw:0,31)。画面を録るもの (aivideo や ffmpeg -f alsa) が使う
// Linux には無いもの (PipeWire や PulseAudio の monitor と同じはたらき)。マイクではない
//   鳴らす口 (sound.rs の update) が、鳴ったところを tap で渡す。Master の音量や消音の前なので、小さく聞いていても、消していても、
//   もとの大きさで録れる (hda.rs は HDMI にも Master を置く。alsa-lib の softvol でかけた音量は入る)
//   鳴らしているものがあれば、その装置の時計で進む。なければ無音が 48 kHz で進む (録るほうは、途切れずに読める)
//   2 つの口が同時に鳴っていれば、先に鳴りはじめたほう。形は S16 / 48 kHz / 2 チャンネルだけ (ほかのレートからは直線でつなぐ)
// だれも録っていなければ、何もしない
use crate::cell::Bkl;
use crate::memlayout::PGSIZE;
use crate::sound::{self, Caps, Config, Output, S16_LE, S32_LE};
use alloc::vec::Vec;

/// 口の番号 (ALSA の最後のもの)
pub const DEV: u32 = 31;
const RATE: u64 = 48000;
const FRAME: usize = 4;

struct Mon {
    on: bool,
    /// 録る口のリングバッファと、その長さ (フレーム)
    pages: Vec<*mut u8>,
    buffer: u64,
    /// 書いたところと、sound.rs に知らせたところ (はじめからのフレーム)
    wr: u64,
    seen: u64,
    /// 録りはじめた時刻と、そのときの wr
    since: (u64, u64),
    /// 音をもらっている口 (カード, 番号)
    src: Option<(usize, u32)>,
    /// レートを変えるとき: 前のフレームと、そこから次までのどこか (0〜RATE)
    prev: [i32; 2],
    frac: u64,
}

static MON: Bkl<Mon> = Bkl::new(Mon { on: false, pages: Vec::new(), buffer: 1, wr: 0, seen: 0, since: (0, 0), src: None, prev: [0; 2], frac: 0 });

impl Mon {
    fn put(&mut self, v: [i32; 2]) {
        let pos = (self.wr % self.buffer) as usize * FRAME;
        let b = (v[0] as u16 as u32 | (v[1] as u16 as u32) << 16).to_le_bytes();
        unsafe { core::ptr::copy_nonoverlapping(b.as_ptr(), self.pages[pos / PGSIZE].add(pos % PGSIZE), FRAME) };
        self.wr += 1;
    }

    /// 時計の言うところまで無音を足す
    fn quiet(&mut self) {
        let due = self.since.1 + (crate::timer::uptime_ns() - self.since.0) / 1000 * RATE / 1_000_000;
        let n = due.saturating_sub(self.wr);
        // バッファより長くあいたら、はじめのほうはどうせ読めない
        self.wr += n.saturating_sub(self.buffer);
        for _ in 0..n.min(self.buffer) {
            self.put([0; 2]);
        }
    }

    /// 鳴っていた口が止まっていれば離す
    fn settle(&mut self) {
        if self.src.is_some_and(|(c, d)| !sound::playing(c, d)) {
            self.src = None;
        }
        if self.src.is_none() {
            self.quiet();
        }
    }
}

/// 1 サンプルを 16 ビットに。FLOAT は ±1 が端 (カーネルは小数の計算をしないので、ビットから)
fn sample(format: u32, b: &[u8]) -> i32 {
    match format {
        S16_LE => i16::from_le_bytes([b[0], b[1]]) as i32,
        S32_LE => i16::from_le_bytes([b[2], b[3]]) as i32,
        _ => {
            let v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            let (e, m) = (v >> 23 & 0xff, (v & 0x7f_ffff | 0x80_0000) as i32);
            let x = match e {
                0..=111 | 255 => 0,
                112..=126 => ((m >> (134 - e)) + 1) >> 1,
                _ => 32768,
            };
            if v >> 31 != 0 { -x } else { x.min(32767) }
        }
    }
}

/// 口 (card, dev) が鳴らしたもの (リングバッファの切れ目なしのところ。フレームの途中では切れない)
pub fn tap(card: usize, dev: u32, c: &Config, b: &[u8]) {
    let m = MON.get();
    if !m.on {
        return;
    }
    if m.src != Some((card, dev)) {
        m.settle();
        if m.src.is_some() {
            return;
        }
        (m.src, m.prev, m.frac) = (Some((card, dev)), [0; 2], 0);
    }
    let size = if c.format == S16_LE { 2 } else { 4 };
    for f in b.chunks_exact(c.frame_bytes) {
        let l = sample(c.format, f);
        let v = [l, if c.channels > 1 { sample(c.format, &f[size..]) } else { l }];
        if c.rate as u64 == RATE {
            m.put(v);
            continue;
        }
        while m.frac < RATE {
            let k = m.frac as i64;
            let at = |i: usize| m.prev[i] + ((v[i] - m.prev[i]) as i64 * k / RATE as i64) as i32;
            m.put([at(0), at(1)]);
            m.frac += c.rate as u64;
        }
        m.frac -= RATE;
        m.prev = v;
    }
}

/// だれかが録っているか (鳴らす口が、tap を呼ぶまえに見る)
pub fn on() -> bool {
    MON.get().on
}

/// tick ごと (10 ms): 鳴っているものがなくても進めて、待つ人を起こす
pub fn tick() {
    if on() {
        MON.get().settle();
        sound::check(0, DEV);
    }
}

pub struct Monitor;

impl Output for Monitor {
    fn caps(&mut self) -> Caps {
        Caps { formats: 1 << S16_LE, rates: alloc::vec![RATE as u32], channels: (2, 2), msbits: 16, max_buffer: 512 << 10, min_period: 256, periods: (2, 1024), min_period_us: 0, step: FRAME as u32, whole: false }
    }
    fn setup(&mut self, c: &Config, pages: &[*mut u8]) -> Result<(), i64> {
        let m = MON.get();
        (m.pages, m.buffer) = (pages.to_vec(), c.buffer);
        Ok(())
    }
    fn free(&mut self) {
        let m = MON.get();
        (m.on, m.pages) = (false, Vec::new());
    }
    fn prepare(&mut self) -> Result<(), i64> {
        let m = MON.get();
        (m.wr, m.seen, m.src) = (0, 0, None);
        Ok(())
    }
    fn start(&mut self) -> Result<(), i64> {
        let m = MON.get();
        (m.on, m.src, m.since) = (true, None, (crate::timer::uptime_ns(), m.wr));
        Ok(())
    }
    fn stop(&mut self) {
        MON.get().on = false;
    }
    fn played(&mut self, _irq: bool) -> u64 {
        let m = MON.get();
        let n = m.wr - m.seen;
        m.seen = m.wr;
        n
    }
    fn rewinds(&self) -> bool {
        true
    }
}

