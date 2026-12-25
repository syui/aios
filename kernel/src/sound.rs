// 音: Linux の ALSA と同じ形 (alsa-lib がそのまま使える)。カード、再生の口 (PCM)、形の決めかた、リングバッファ
//   /dev/snd/controlC*  カードの情報と音量など (sndctl.rs)
//   /dev/snd/pcmC*D*p   再生の口。ioctl で形 (hw_params) を決めて、WRITEI_FRAMES で書く
//                       (mmap でリングバッファに直に書いて SYNC_PTR で知らせてもよい)
//   /dev/snd/pcmC0D31c  いま鳴っている音を録る口 (sndmon.rs)。READI_FRAMES で読む (mmap でもよい)
//   /dev/snd/timer      再生の口の周期ごとに知らせる時計 (sndtimer.rs。alsa-lib の dmix が待つ)
//   /proc/asound        カードと口の様子
// 鳴らす装置 (virtio_snd.rs、hda.rs) は add_card と add_pcm で置き、Output で答える: 形 (caps)、用意 (setup、prepare)、
// 動かす (start、stop)、どこまで鳴ったか (played)。装置の割り込みは elapsed で知らせる。
//
// リングバッファはカーネルのページの集まり。書いたところ (appl_ptr) と鳴ったところ (hw_ptr) を、どちらも 0 から数えつづける
// (外に見せるときだけ boundary で回す)。hw_ptr は、割り込みと、人が聞くたびに装置から進める (Linux の
// snd_pcm_update_hw_ptr)。形の決め方 (HW_REFINE / HW_PARAMS) は Linux のカーネルと同じく、範囲 (interval) を互いの関係で
// 狭めていく。S16 / S32 / FLOAT のリトルエンディアン、1 か 2 チャンネルだけ (ほかの形やレートは alsa-lib の plug がかえる)。
// 録音は sndmon.rs だけ (マイクや線からはまだ): 同じ口の形で、hw_ptr は録ったところ、appl_ptr は読んだところ
use crate::cell::Bkl;
use crate::kalloc;
use crate::memlayout::PGSIZE;
use crate::proc;
use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

const EFAULT: i64 = 14;
const EBUSY: i64 = 16;
const ENODEV: i64 = 19;
const ENOTTY: i64 = 25;
const EAGAIN: i64 = 11;
const ENOMEM: i64 = 12;
const EPIPE: i64 = 32;
const EBADFD: i64 = 77;
const ENXIO: i64 = 6;

/// ALSA の major
pub const MAJOR: u32 = 116;
/// /dev/snd/timer の minor
const MINOR_TIMER: u32 = 33;

// ALSA の PCM の状態
const ST_OPEN: i32 = 0;
const ST_SETUP: i32 = 1;
const ST_PREPARED: i32 = 2;
const ST_RUNNING: i32 = 3;
const ST_XRUN: i32 = 4;
const ST_DRAINING: i32 = 5;
const ST_PAUSED: i32 = 6;
const STATES: [&str; 7] = ["OPEN", "SETUP", "PREPARED", "RUNNING", "XRUN", "DRAINING", "PAUSED"];

// hw_params の番号
const P_ACCESS: usize = 0;
const P_FORMAT: usize = 1;
const P_SUBFORMAT: usize = 2;
const P_SAMPLE_BITS: usize = 8;
const P_FRAME_BITS: usize = 9;
const P_CHANNELS: usize = 10;
const P_RATE: usize = 11;
const P_PERIOD_TIME: usize = 12;
const P_PERIOD_SIZE: usize = 13;
const P_PERIOD_BYTES: usize = 14;
const P_PERIODS: usize = 15;
const P_BUFFER_TIME: usize = 16;
const P_BUFFER_SIZE: usize = 17;
const P_BUFFER_BYTES: usize = 18;
const P_TICK_TIME: usize = 19;

// アクセスの形
const ACCESS_MMAP_INTERLEAVED: u32 = 0;
const ACCESS_RW_INTERLEAVED: u32 = 3;
// 音の形 (ALSA の番号)
pub const S16_LE: u32 = 2;
pub const S32_LE: u32 = 10;
pub const FLOAT_LE: u32 = 14;
/// (ALSA の番号, ビット数, 名前)
const FORMATS: [(u32, u32, &str); 3] = [(S16_LE, 16, "S16_LE"), (S32_LE, 32, "S32_LE"), (FLOAT_LE, 32, "FLOAT_LE")];

// hw_params の info
const INFO_MMAP: u32 = 0x1;
const INFO_MMAP_VALID: u32 = 0x2;
const INFO_INTERLEAVED: u32 = 0x100;
const INFO_BLOCK_TRANSFER: u32 = 0x10000;
const INFO_PAUSE: u32 = 0x80000;

/// 鳴らす装置にできること (Linux の struct snd_pcm_hardware と、open で足す constraint)
#[derive(Clone)]
pub struct Caps {
    /// 音の形 (1 << ALSA の番号)
    pub formats: u32,
    /// レート (小さい順)
    pub rates: Vec<u32>,
    pub channels: (u32, u32),
    /// S32 のうち、ほんとうに鳴るビット数
    pub msbits: u32,
    /// バッファの最大と、周期の最小 (バイト)
    pub max_buffer: u32,
    pub min_period: u32,
    /// 周期の数
    pub periods: (u32, u32),
    /// 周期の最短 (µs)
    pub min_period_us: u64,
    /// 周期とバッファのバイト数は、これの倍数
    pub step: u32,
    /// バッファは周期の整数倍だけ
    pub whole: bool,
}

/// 決まった形
#[derive(Clone, Copy)]
pub struct Config {
    /// ALSA の番号
    pub format: u32,
    /// 1 サンプルのうち、鳴るビット数
    pub msbits: u32,
    pub channels: u32,
    pub rate: u32,
    /// フレーム数
    pub period: u64,
    pub buffer: u64,
    pub frame_bytes: usize,
}

/// 鳴らす装置 (Linux の struct snd_pcm_ops)
pub trait Output {
    fn caps(&mut self) -> Caps;
    /// 形が決まった: pages はリングバッファ (hw_params)
    fn setup(&mut self, c: &Config, pages: &[*mut u8]) -> Result<(), i64>;
    /// setup をもどす (hw_free)。動いていれば止まっている
    fn free(&mut self);
    /// はじめから鳴らせるようにする
    fn prepare(&mut self) -> Result<(), i64>;
    fn start(&mut self) -> Result<(), i64>;
    /// 止める (start でつづきから)
    fn stop(&mut self);
    /// 前に聞いてから鳴ったフレーム数。irq は周期の割り込みから
    fn played(&mut self, irq: bool) -> u64;
    /// リングバッファの end (はじめからのフレーム数) まで鳴らしてよい
    fn push(&mut self, _end: u64) {}
    /// 渡した音を取りかえせる (装置がリングバッファをじかに読む) か
    fn rewinds(&self) -> bool {
        false
    }
    /// 口の様子 (/proc/asound の status)
    fn debug(&mut self) -> String {
        String::new()
    }
}

/// 再生か録音の口 (Linux の snd_pcm とその substream 1 つ)
struct Sub {
    card: usize,
    dev: u32,
    minor: u32,
    id: String,
    name: String,
    out: Box<dyn Output>,
    pcm: Pcm,
    /// 開いている数 (O_APPEND で、同じ口を分ける)
    opens: u32,
}

pub struct Card {
    pub id: String,
    pub driver: &'static str,
    pub name: String,
    pub longname: String,
    pub mixer: String,
    pub components: String,
    subs: Vec<Box<Sub>>,
    pub ctl: crate::sndctl::Elems,
    /// /proc/asound/cardN/codec#M (番号, 書くもの)
    pub codecs: Vec<(u32, fn(usize, u32) -> String)>,
}

static CARDS: Bkl<Vec<Box<Card>>> = Bkl::new(Vec::new());

#[track_caller]
fn cards() -> &'static mut Vec<Box<Card>> {
    CARDS.get()
}

pub fn present() -> bool {
    !cards().is_empty()
}

pub fn card(i: usize) -> Option<&'static mut Card> {
    cards().get_mut(i).map(|c| &mut **c)
}

fn sub(card: usize, dev: u32) -> Option<&'static mut Sub> {
    cards().get_mut(card)?.subs.iter_mut().find(|s| s.dev == dev).map(|s| &mut **s)
}

impl Sub {
    /// 書く人が眠る channel (と poll の印)
    fn chan(&self) -> usize {
        self as *const Sub as usize
    }

    fn wake(&self) {
        proc::wakeup(self.chan());
        proc::poll_wake(self.chan());
    }

    /// /dev の下の名前
    fn node(&self) -> String {
        format!("snd/pcmC{}D{}{}", self.card, self.dev, self.side())
    }

    /// 再生は p、録音は c
    fn side(&self) -> char {
        if self.pcm.capture { 'c' } else { 'p' }
    }

    fn word(&self) -> &'static str {
        if self.pcm.capture { "capture" } else { "playback" }
    }
}

/// カードを足す。番号を返す。id が同じものは _1、_2 をつける
pub fn add_card(id: &str, driver: &'static str, name: String, longname: String, mixer: String, components: String) -> usize {
    let n = cards().len();
    let mut uid = String::from(id);
    let mut k = 1;
    while cards().iter().any(|c| c.id == uid) {
        uid = format!("{}_{}", id, k);
        k += 1;
    }
    cards().push(Box::new(Card { id: uid, driver, name, longname, mixer, components, subs: Vec::new(), ctl: crate::sndctl::Elems::new(), codecs: Vec::new() }));
    if n == 0 {
        // 開くもの (Linux の register_chrdev: ALSA の major 116)
        crate::file::register_chrdev(MAJOR, open);
        crate::fs::add_dev_group("snd/timer", 0o660, crate::fs::AUDIO, false, MAJOR, MINOR_TIMER);
        crate::timer::every(1, crate::sndmon::tick);
    }
    crate::fs::add_dev_group(&format!("snd/controlC{}", n), 0o660, crate::fs::AUDIO, false, MAJOR, n as u32 * 32);
    if n == 0 {
        add(0, crate::sndmon::DEV, "Monitor", "What is playing", Box::new(crate::sndmon::Monitor), true);
    }
    n
}

/// カードに再生の口を足す
pub fn add_pcm(card: usize, dev: u32, id: &str, name: &str, out: Box<dyn Output>) {
    add(card, dev, id, name, out, false);
}

/// カードに口を足す (番号の順に)。dev は、再生と録音でも重ならないもの
fn add(card: usize, dev: u32, id: &str, name: &str, out: Box<dyn Output>, capture: bool) {
    let Some(c) = cards().get_mut(card) else { return };
    // 再生の 0〜7 は Linux の決まった番号 (16 + dev)、その上は録音の番号のあいているところ。録音の口は、いちばん上
    let base = card as u32 * 32;
    let minor = match (capture, dev) {
        (true, _) => base + 31,
        (_, 0..8) => base + 16 + dev,
        _ => (base + 24..base + 32).find(|m| c.subs.iter().all(|s| s.minor != *m)).unwrap_or(base + 31),
    };
    let at = c.subs.iter().position(|s| s.dev > dev).unwrap_or(c.subs.len());
    let s = Sub { card, dev, minor, id: id.into(), name: name.into(), out, pcm: idle(capture), opens: 0 };
    crate::fs::add_dev_group(&s.node(), 0o660, crate::fs::AUDIO, false, MAJOR, minor);
    c.subs.insert(at, Box::new(s));
}

fn open(minor: u32, flags: u32) -> Option<Result<crate::file::Kind, i64>> {
    use crate::file::Kind;
    if minor == MINOR_TIMER {
        return Some(Ok(Kind::Ops(crate::sndtimer::open())));
    }
    let card = minor as usize / 32;
    if minor.is_multiple_of(32) {
        return cards().get(card).map(|_| Ok(Kind::Ops(crate::sndctl::open(card)) as Kind));
    }
    let s = cards().get_mut(card)?.subs.iter_mut().find(|s| s.minor == minor)?;
    Some(open_pcm(s, flags & crate::file::O_APPEND != 0).map(|f| Kind::Ops(Rc::new(f)) as Kind))
}

/// 周期の割り込みを待たずに、いまの位置を見る (装置の tick から)
pub fn check(card: usize, dev: u32) {
    if let Some(s) = sub(card, dev) {
        update(s, false);
    }
}

/// 周期が終わった (装置の割り込みから): 鳴ったところを進めて、待つ人を起こす (Linux の snd_pcm_period_elapsed)
pub fn elapsed(card: usize, dev: u32) {
    if let Some(s) = sub(card, dev) {
        update(s, true);
    }
}

/// 範囲 [min, max] (端を含まない印つき)。Linux の struct snd_interval
#[derive(Clone, Copy, PartialEq)]
struct Iv {
    min: u32,
    max: u32,
    openmin: bool,
    openmax: bool,
    integer: bool,
    empty: bool,
}

impl Iv {
    fn read(b: &[u8]) -> Iv {
        let u = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let f = u(8);
        Iv { min: u(0), max: u(4), openmin: f & 1 != 0, openmax: f & 2 != 0, integer: f & 4 != 0, empty: f & 8 != 0 }
    }

    fn write(&self, b: &mut [u8]) {
        b[0..4].copy_from_slice(&self.min.to_le_bytes());
        b[4..8].copy_from_slice(&self.max.to_le_bytes());
        let f = self.openmin as u32 | (self.openmax as u32) << 1 | (self.integer as u32) << 2 | (self.empty as u32) << 3;
        b[8..12].copy_from_slice(&f.to_le_bytes());
    }

    fn of(min: u64, max: u64) -> Iv {
        Iv { min: min.min(u32::MAX as u64) as u32, max: max.min(u32::MAX as u64) as u32, openmin: false, openmax: false, integer: false, empty: min > max }
    }

    fn none() -> Iv {
        Iv { empty: true, ..Iv::of(0, 0) }
    }

    /// 端を含まない印も見て、中に何もないか
    fn nothing(&self) -> bool {
        self.empty || self.min > self.max || self.min == self.max && (self.openmin || self.openmax)
    }

    /// ひとつに決まっているか。端を含まない (3, 4) も決まっている (48 kHz の 1024 フレームは 21333.33… µs = (21333, 21334))
    fn single(&self) -> bool {
        !self.nothing() && (self.min == self.max || self.min + 1 == self.max && (self.openmin || self.openmax))
    }

    /// 決まった値 (single のとき)
    fn value(&self) -> u64 {
        if self.openmin && !self.openmax { self.max as u64 } else { self.min as u64 }
    }

    fn has(&self, x: u32) -> bool {
        !self.nothing() && !(x < self.min || x == self.min && self.openmin || x > self.max || x == self.max && self.openmax)
    }

    /// v と重なるところだけにする。変わったら true
    fn refine(&mut self, v: Iv) -> bool {
        if self.empty {
            return false;
        }
        let old = *self;
        if self.min < v.min || self.min == v.min && v.openmin {
            (self.min, self.openmin) = (v.min, v.openmin);
        }
        if self.max > v.max || self.max == v.max && v.openmax {
            (self.max, self.openmax) = (v.max, v.openmax);
        }
        self.integer |= v.integer;
        if self.integer {
            self.min = self.min.saturating_add(core::mem::take(&mut self.openmin) as u32);
            self.max = self.max.saturating_sub(core::mem::take(&mut self.openmax) as u32);
        }
        if v.empty || self.nothing() {
            *self = Iv::none();
        } else if self.min == self.max {
            self.integer = true;
        }
        *self != old
    }
}

/// a * b / k。割り切れなければ、その端は含まない印つきの外側の整数
fn mulk(a: Iv, b: Iv, k: u64) -> Iv {
    if a.empty || b.empty {
        return Iv::none();
    }
    let (lo, hi) = (a.min as u64 * b.min as u64, a.max as u64 * b.max as u64);
    Iv {
        openmin: !lo.is_multiple_of(k) || a.openmin || b.openmin,
        openmax: !hi.is_multiple_of(k) || a.openmax || b.openmax,
        integer: k == 1 && a.integer && b.integer,
        ..Iv::of(lo / k, hi.div_ceil(k))
    }
}

/// a * k / b (端は mulk と同じ)
fn kdiv(a: Iv, k: u64, b: Iv) -> Iv {
    if a.empty || b.empty || b.max == 0 {
        return Iv::none();
    }
    let (lo, hi) = (a.min as u64 * k, a.max as u64 * k);
    let mut v = Iv::of(lo / b.max as u64, u32::MAX as u64);
    v.openmin = !lo.is_multiple_of(b.max as u64) || a.openmin || b.openmax;
    if b.min > 0 && hi.div_ceil(b.min as u64) < u32::MAX as u64 {
        v.max = hi.div_ceil(b.min as u64) as u32;
        v.openmax = !hi.is_multiple_of(b.min as u64) || a.openmax || b.openmin;
    }
    v
}

/// hw_params (608 バイト) の読み書き
struct Hw {
    b: [u8; 608],
}

impl Hw {
    fn mask(&self, p: usize) -> u32 {
        // 使う形はどれも 32 番より下なので、最初の u32 だけ見る
        let o = 4 + p * 32;
        u32::from_le_bytes(self.b[o..o + 4].try_into().unwrap())
    }

    fn set_mask(&mut self, p: usize, m: u32) {
        let o = 4 + p * 32;
        self.b[o..o + 4].copy_from_slice(&m.to_le_bytes());
        self.b[o + 4..o + 32].fill(0);
    }

    /// マスク p を m と重ねる。変わったら true
    fn keep(&mut self, p: usize, m: u32) -> bool {
        let old = self.mask(p);
        self.set_mask(p, old & m);
        self.changed(p, old & m != old)
    }

    /// 変わったものの印 (cmask) をつける
    fn changed(&mut self, p: usize, ch: bool) -> bool {
        if ch {
            self.put_u32(516, self.u32_at(516) | 1 << p);
        }
        ch
    }

    fn iv(&self, p: usize) -> Iv {
        let o = 260 + (p - P_SAMPLE_BITS) * 12;
        Iv::read(&self.b[o..o + 12])
    }

    fn set_iv(&mut self, p: usize, v: Iv) {
        let o = 260 + (p - P_SAMPLE_BITS) * 12;
        v.write(&mut self.b[o..o + 12]);
    }

    /// p を v と重ねる。変わったら true
    fn narrow(&mut self, p: usize, v: Iv) -> bool {
        let mut cur = self.iv(p);
        let ch = cur.refine(v);
        self.set_iv(p, cur);
        self.changed(p, ch)
    }

    fn u32_at(&self, o: usize) -> u32 {
        u32::from_le_bytes(self.b[o..o + 4].try_into().unwrap())
    }

    fn put_u32(&mut self, o: usize, v: u32) {
        self.b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn empty(&self) -> bool {
        [P_ACCESS, P_FORMAT, P_SUBFORMAT].iter().any(|&p| self.mask(p) == 0) || (P_SAMPLE_BITS..=P_TICK_TIME).any(|p| self.iv(p).empty)
    }
}

/// 口の様子 (Linux の snd_pcm_runtime)
struct Pcm {
    /// 録音の口
    capture: bool,
    state: i32,
    cfg: Config,
    /// リングバッファ (mmap でも見せる: 写しも持つので、数が 1 より多ければ写しがある)
    pages: Rc<Vec<*mut u8>>,
    /// リングバッファと入れ物のあいだで写している人の数 (写すあいだは、入れ物のフォルトで眠ることがある)
    copying: u32,
    hw_ptr: u64,
    appl_ptr: u64,
    boundary: u64,
    avail_min: u64,
    start_threshold: u64,
    stop_threshold: u64,
    silence_threshold: u64,
    silence_size: u64,
    trigger_ns: u64,
    /// hw_ptr を見た時刻と、外に見せる時計 (true は CLOCK_REALTIME)
    tstamp_ns: u64,
    real: bool,
    /// 足りなくなった回数 (/proc/asound の status)
    xruns: u32,
}

impl Pcm {
    fn ring_bytes(&self) -> usize {
        self.cfg.buffer as usize * self.cfg.frame_bytes
    }

    /// 書ける量 (録音では読める量)。足りなくなったまま回っていれば、バッファより大きい
    fn avail(&self) -> u64 {
        (self.hw_ptr + if self.capture { 0 } else { self.cfg.buffer }).saturating_sub(self.appl_ptr)
    }

    /// 鳴るまで (録音では、録ってから読むまで) のフレーム数
    fn delay(&self) -> u64 {
        if self.capture { self.avail() } else { self.appl_ptr.wrapping_sub(self.hw_ptr) }
    }

    /// 止まらずに回りつづける (Linux の free-running mode: dmix。appl_ptr は動かない)
    fn free_run(&self) -> bool {
        self.stop_threshold >= self.boundary
    }

    /// 周期の長さ (ns)
    fn resolution(&self) -> u64 {
        (self.cfg.period * 1_000_000_000).checked_div(self.cfg.rate as u64).unwrap_or(0)
    }

    /// はじめからのフレームの位置から n フレームを、リングバッファの切れ目なしのところずつ f に (写すもの、そのはじめからのバイト数)
    fn each(&self, at: u64, n: u64, mut f: impl FnMut(&mut [u8], usize) -> Result<(), i64>) -> Result<(), i64> {
        let (total, left) = (self.ring_bytes(), n as usize * self.cfg.frame_bytes);
        let mut k = 0;
        while k < left {
            let pos = ((at % self.cfg.buffer) as usize * self.cfg.frame_bytes + k) % total;
            let c = (left - k).min(PGSIZE - pos % PGSIZE).min(total - pos);
            f(unsafe { core::slice::from_raw_parts_mut(self.pages[pos / PGSIZE].add(pos % PGSIZE), c) }, k)?;
            k += c;
        }
        Ok(())
    }

    fn silence(&self, at: u64, n: u64) {
        let _ = self.each(at, n.min(self.cfg.buffer), |b, _| {
            b.fill(0);
            Ok(())
        });
    }

    fn ts(&self, ns: u64) -> [u8; 16] {
        let ns = if self.real && ns != 0 { ns + crate::timer::real_off() } else { ns };
        let mut b = [0u8; 16];
        b[0..8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
        b[8..16].copy_from_slice(&(ns % 1_000_000_000).to_le_bytes());
        b
    }
}

/// 形を決める前 (OPEN) の口
fn idle(capture: bool) -> Pcm {
    Pcm {
        capture,
        state: ST_OPEN,
        cfg: Config { format: 0, msbits: 0, channels: 0, rate: 0, period: 1, buffer: 1, frame_bytes: 0 },
        pages: Rc::new(Vec::new()),
        copying: 0,
        hw_ptr: 0,
        appl_ptr: 0,
        boundary: 1,
        avail_min: 1,
        start_threshold: 1,
        stop_threshold: 0,
        silence_threshold: 0,
        silence_size: 0,
        trigger_ns: 0,
        tstamp_ns: 0,
        real: true,
        xruns: 0,
    }
}

// ---- 鳴ったところ ----

/// 装置に、鳴らしてよいところを知らせる
fn feed(s: &mut Sub) {
    if matches!(s.pcm.state, ST_PREPARED | ST_RUNNING | ST_DRAINING) {
        let end = if s.pcm.free_run() { s.pcm.hw_ptr + s.pcm.cfg.buffer } else { s.pcm.appl_ptr };
        s.out.push(end);
    }
}

/// 鳴ったところまで hw_ptr を進める。空になったら止める: XRUN か、DRAIN の終わり (Linux の snd_pcm_update_hw_ptr と
/// snd_pcm_update_state)
fn update(s: &mut Sub, irq: bool) {
    if matches!(s.pcm.state, ST_OPEN | ST_SETUP) {
        return;
    }
    // 装置の位置は、動いているときだけのもの (止めたストリームは、前の位置を残していることがある)
    let n = if matches!(s.pcm.state, ST_RUNNING | ST_DRAINING) { s.out.played(irq) } else { 0 };
    let p = &mut s.pcm;
    p.tstamp_ns = crate::timer::uptime_ns();
    let from = p.hw_ptr;
    p.hw_ptr += n;
    let ticks = p.hw_ptr / p.cfg.period - from / p.cfg.period;
    if n > 0 && !p.capture && crate::sndmon::on() {
        // いま鳴っている音を録る人に (下で無音にもどすまえに)
        let last = n.min(p.cfg.buffer);
        let _ = p.each(from + n - last, last, |b, _| {
            crate::sndmon::tap(s.card, s.dev, &p.cfg, b);
            Ok(())
        });
    }
    if n > 0 && !p.capture && p.silence_size > 0 {
        if p.silence_size >= p.boundary {
            // 鳴ったところは、すぐ無音にもどす (dmix: そこに次の音を足していく)
            p.silence(from, n);
        } else {
            let ahead = p.appl_ptr.saturating_sub(p.hw_ptr);
            let fill = p.silence_threshold.saturating_sub(ahead).min(p.silence_size).min(p.cfg.buffer.saturating_sub(ahead));
            p.silence(p.appl_ptr, fill);
        }
    }
    let av = p.avail();
    let stop = match p.state {
        ST_RUNNING if av >= p.stop_threshold => Some(ST_XRUN),
        ST_DRAINING if av >= p.cfg.buffer => Some(ST_SETUP),
        _ => None,
    };
    if let Some(st) = stop {
        p.state = st;
        p.trigger_ns = p.tstamp_ns;
        p.xruns += (st == ST_XRUN) as u32;
        s.out.stop();
    } else if n > 0 {
        feed(s);
    }
    if ticks > 0 {
        crate::sndtimer::tick(s.card, s.dev, ticks as u32, s.pcm.resolution());
    }
    if stop.is_some() {
        crate::sndtimer::notify(s.card, s.dev, crate::sndtimer::MSTOP, s.pcm.resolution());
    }
    if irq || ticks > 0 || stop.is_some() {
        s.wake();
    }
}

/// 動いていれば止めて、状態を st に
fn halt(s: &mut Sub, st: i32) {
    if matches!(s.pcm.state, ST_RUNNING | ST_DRAINING | ST_PAUSED) {
        if s.pcm.state != ST_PAUSED {
            s.out.stop();
        }
        s.pcm.trigger_ns = crate::timer::uptime_ns();
        crate::sndtimer::notify(s.card, s.dev, crate::sndtimer::MSTOP, s.pcm.resolution());
    }
    s.pcm.state = st;
    s.wake();
}

fn start(s: &mut Sub) -> Result<(), i64> {
    let p = &mut s.pcm;
    if p.state != ST_PREPARED {
        return Err(-EBADFD);
    }
    if p.capture {
        // 録音は、書いたものがなくても始まる
    } else if p.free_run() {
        let ahead = p.appl_ptr.saturating_sub(p.hw_ptr).min(p.cfg.buffer);
        if p.silence_size >= p.boundary {
            p.silence(p.hw_ptr + ahead, p.cfg.buffer - ahead);
        }
    } else if p.appl_ptr <= p.hw_ptr {
        return Err(-EPIPE);
    }
    feed(s);
    s.out.start()?;
    s.pcm.state = ST_RUNNING;
    s.pcm.trigger_ns = crate::timer::uptime_ns();
    crate::sndtimer::notify(s.card, s.dev, crate::sndtimer::MSTART, s.pcm.resolution());
    Ok(())
}

/// PREPARE: 位置を 0 にして、装置を用意する
fn prepare(s: &mut Sub) -> Result<(), i64> {
    match s.pcm.state {
        ST_OPEN => return Err(-EBADFD),
        ST_RUNNING | ST_DRAINING => return Err(-EBUSY),
        _ => halt(s, ST_SETUP),
    }
    s.out.prepare()?;
    let p = &mut s.pcm;
    (p.hw_ptr, p.appl_ptr) = (0, 0);
    p.tstamp_ns = crate::timer::uptime_ns();
    p.state = ST_PREPARED;
    s.wake();
    Ok(())
}

/// 形を忘れて、リングバッファを返す (HW_FREE、閉じたとき)
fn release(s: &mut Sub) {
    if s.pcm.state == ST_OPEN {
        return;
    }
    halt(s, ST_SETUP);
    s.out.free();
    let (real, xruns) = (s.pcm.real, s.pcm.xruns);
    let fresh = idle(s.pcm.capture);
    let old = core::mem::replace(&mut s.pcm, fresh);
    (s.pcm.real, s.pcm.xruns) = (real, xruns);
    for &pg in old.pages.iter() {
        kalloc::put(pg);
    }
}

/// 形を変えたり、リングバッファを返したりしてよいか (Linux の snd_pcm_hw_params、snd_pcm_hw_free): 鳴っていれば EBADFD、
/// 写している途中なら EBUSY、mmap したままなら EBADFD (返したページが、写しから見えてしまう)
fn idle_ring(s: &Sub) -> Result<(), i64> {
    if !matches!(s.pcm.state, ST_OPEN | ST_SETUP | ST_PREPARED) {
        return Err(-EBADFD);
    }
    if s.pcm.copying != 0 {
        return Err(-EBUSY);
    }
    if Rc::strong_count(&s.pcm.pages) > 1 {
        return Err(-EBADFD);
    }
    Ok(())
}

// ---- hw_params ----

/// 装置にできることと、互いの関係で範囲を狭める (Linux の snd_pcm_hw_refine)
fn refine(c: &Caps, h: &mut Hw) -> Result<(), i64> {
    let int = |v: Iv| Iv { integer: true, ..v };
    let all = int(Iv::of(0, u32::MAX as u64));
    h.keep(P_ACCESS, 1 << ACCESS_MMAP_INTERLEAVED | 1 << ACCESS_RW_INTERLEAVED);
    h.keep(P_FORMAT, c.formats);
    h.keep(P_SUBFORMAT, 1);
    for p in [P_SAMPLE_BITS, P_FRAME_BITS, P_PERIOD_SIZE, P_BUFFER_SIZE] {
        h.narrow(p, all);
    }
    h.narrow(P_CHANNELS, int(Iv::of(c.channels.0.max(1) as u64, c.channels.1.min(2) as u64)));
    h.narrow(P_PERIOD_BYTES, Iv::of(c.min_period as u64, c.max_buffer as u64 / c.periods.0 as u64));
    h.narrow(P_BUFFER_BYTES, int(Iv::of(c.min_period as u64 * c.periods.0 as u64, c.max_buffer as u64)));
    // 周期の数は、装置が whole と言わなければ整数でなくてよい
    h.narrow(P_PERIODS, Iv { integer: c.whole, ..Iv::of(c.periods.0 as u64, c.periods.1 as u64) });
    if c.min_period_us > 0 {
        h.narrow(P_PERIOD_TIME, Iv::of(c.min_period_us, u32::MAX as u64));
    }
    // 互いの関係 (変わらなくなるまで)。式も、その順も Linux の snd_pcm_hw_constraints_init と同じ
    for _ in 0..64 {
        let mut ch = false;
        let g = |h: &Hw, p| h.iv(p);
        // 形 ↔ サンプルのビット数
        let sb = g(h, P_SAMPLE_BITS);
        ch |= h.keep(P_FORMAT, FORMATS.iter().filter(|f| sb.has(f.1)).fold(0, |m, f| m | 1 << f.0));
        let bits = || FORMATS.iter().filter(|f| h.mask(P_FORMAT) & 1 << f.0 != 0).map(|f| f.1 as u64);
        let sb = bits().min().zip(bits().max()).map_or(Iv::none(), |(a, b)| int(Iv::of(a, b)));
        ch |= h.narrow(P_SAMPLE_BITS, sb);
        // frame_bits = sample_bits * channels = bytes * 8 / size
        ch |= h.narrow(P_SAMPLE_BITS, kdiv(g(h, P_FRAME_BITS), 1, g(h, P_CHANNELS)));
        ch |= h.narrow(P_FRAME_BITS, mulk(g(h, P_SAMPLE_BITS), g(h, P_CHANNELS), 1));
        ch |= h.narrow(P_FRAME_BITS, kdiv(g(h, P_PERIOD_BYTES), 8, g(h, P_PERIOD_SIZE)));
        ch |= h.narrow(P_FRAME_BITS, kdiv(g(h, P_BUFFER_BYTES), 8, g(h, P_BUFFER_SIZE)));
        ch |= h.narrow(P_CHANNELS, kdiv(g(h, P_FRAME_BITS), 1, g(h, P_SAMPLE_BITS)));
        // rate = size * 1000000 / time
        ch |= h.narrow(P_RATE, kdiv(g(h, P_PERIOD_SIZE), 1_000_000, g(h, P_PERIOD_TIME)));
        ch |= h.narrow(P_RATE, kdiv(g(h, P_BUFFER_SIZE), 1_000_000, g(h, P_BUFFER_TIME)));
        // buffer_size = period_size * periods
        ch |= h.narrow(P_PERIODS, kdiv(g(h, P_BUFFER_SIZE), 1, g(h, P_PERIOD_SIZE)));
        ch |= h.narrow(P_PERIOD_SIZE, kdiv(g(h, P_BUFFER_SIZE), 1, g(h, P_PERIODS)));
        ch |= h.narrow(P_PERIOD_SIZE, kdiv(g(h, P_PERIOD_BYTES), 8, g(h, P_FRAME_BITS)));
        ch |= h.narrow(P_PERIOD_SIZE, mulk(g(h, P_PERIOD_TIME), g(h, P_RATE), 1_000_000));
        ch |= h.narrow(P_BUFFER_SIZE, mulk(g(h, P_PERIOD_SIZE), g(h, P_PERIODS), 1));
        ch |= h.narrow(P_BUFFER_SIZE, kdiv(g(h, P_BUFFER_BYTES), 8, g(h, P_FRAME_BITS)));
        ch |= h.narrow(P_BUFFER_SIZE, mulk(g(h, P_BUFFER_TIME), g(h, P_RATE), 1_000_000));
        // bytes = size * frame_bits / 8
        ch |= h.narrow(P_PERIOD_BYTES, mulk(g(h, P_PERIOD_SIZE), g(h, P_FRAME_BITS), 8));
        ch |= h.narrow(P_BUFFER_BYTES, mulk(g(h, P_BUFFER_SIZE), g(h, P_FRAME_BITS), 8));
        // time = size * 1000000 / rate
        ch |= h.narrow(P_PERIOD_TIME, kdiv(g(h, P_PERIOD_SIZE), 1_000_000, g(h, P_RATE)));
        ch |= h.narrow(P_BUFFER_TIME, kdiv(g(h, P_BUFFER_SIZE), 1_000_000, g(h, P_RATE)));
        // ここからは装置のもの: レートは言う値のどれか、バイト数は step の倍数
        let r = g(h, P_RATE);
        let rates = || c.rates.iter().filter(|&&x| r.has(x)).map(|&x| x as u64);
        ch |= h.narrow(P_RATE, rates().min().zip(rates().max()).map_or(Iv::none(), |(a, b)| Iv::of(a, b)));
        for p in [P_PERIOD_BYTES, P_BUFFER_BYTES] {
            let (v, k) = (g(h, p), c.step as u64);
            if k > 1 && !v.empty {
                ch |= h.narrow(p, Iv::of((v.min as u64).div_ceil(k) * k, v.max as u64 / k * k));
            }
        }
        if !ch || h.empty() {
            break;
        }
    }
    if h.empty() {
        return Err(crate::why::inval());
    }
    h.put_u32(512, 0); // rmask: 見た
    h.put_u32(520, INFO_MMAP | INFO_MMAP_VALID | INFO_INTERLEAVED | INFO_BLOCK_TRANSFER | INFO_PAUSE);
    let sb = h.iv(P_SAMPLE_BITS);
    h.put_u32(524, if sb.single() { (sb.value() as u32).min(c.msbits) } else { 0 }); // msbits
    let r = h.iv(P_RATE);
    h.put_u32(528, if r.single() { r.value() as u32 } else { 0 }); // rate_num
    h.put_u32(532, r.single() as u32); // rate_den
    Ok(())
}

/// ひとつに決める: 小さいほうを選ぶ (バッファの大きさだけは大きいほう)。順も Linux の snd_pcm_hw_params_choose と同じ
fn choose(c: &Caps, h: &mut Hw) -> Result<(), i64> {
    refine(c, h)?;
    for p in [P_ACCESS, P_FORMAT, P_SUBFORMAT] {
        let m = h.mask(p);
        h.keep(p, m & m.wrapping_neg());
        refine(c, h)?;
    }
    for p in [P_CHANNELS, P_RATE, P_PERIOD_TIME, P_BUFFER_SIZE, P_TICK_TIME] {
        let mut v = h.iv(p);
        if v.single() {
            continue;
        }
        if p == P_BUFFER_SIZE {
            (v.min, v.openmin) = (v.max - v.openmax as u32, v.openmax);
        } else {
            (v.max, v.openmax) = (v.min + v.openmin as u32, v.openmin);
        }
        h.narrow(p, v);
        refine(c, h)?;
    }
    Ok(())
}

/// 決まった形でリングバッファを用意し、装置に伝える
fn hw_params(s: &mut Sub, c: &Caps, h: &Hw) -> Result<(), i64> {
    release(s);
    let fm = h.mask(P_FORMAT);
    let &(format, bits, _) = FORMATS.iter().find(|f| fm & 1 << f.0 != 0).ok_or_else(|| crate::why::inval())?;
    let channels = h.iv(P_CHANNELS).value() as u32;
    let cfg = Config {
        format,
        msbits: bits.min(c.msbits),
        channels,
        rate: h.iv(P_RATE).value() as u32,
        period: h.iv(P_PERIOD_SIZE).value(),
        buffer: h.iv(P_BUFFER_SIZE).value(),
        frame_bytes: (bits / 8 * channels) as usize,
    };
    if cfg.period == 0 || cfg.buffer < cfg.period || cfg.frame_bytes == 0 || cfg.rate == 0 {
        return Err(crate::why::inval());
    }
    let mut pages = Vec::new();
    let give = |pages: Vec<*mut u8>| pages.into_iter().for_each(kalloc::put);
    for _ in 0..(cfg.buffer as usize * cfg.frame_bytes).div_ceil(PGSIZE) {
        let Some(pg) = kalloc::alloc() else {
            give(pages);
            return Err(-ENOMEM);
        };
        unsafe { core::ptr::write_bytes(pg, 0, PGSIZE) };
        pages.push(pg);
    }
    if let Err(e) = s.out.setup(&cfg, &pages) {
        give(pages);
        return Err(e);
    }
    // boundary: バッファの大きさの 2 の累乗倍で、long に収まるいちばん大きなもの (alsa-lib も同じ数にする)
    let mut boundary = cfg.buffer;
    while boundary * 2 <= i64::MAX as u64 - cfg.buffer {
        boundary *= 2;
    }
    s.pcm = Pcm { state: ST_SETUP, cfg, pages: Rc::new(pages), boundary, avail_min: cfg.period, stop_threshold: cfg.buffer, real: s.pcm.real, xruns: 0, ..idle(s.pcm.capture) };
    Ok(())
}

// ---- 再生の口 (/dev/snd/pcmC*D*p) ----

/// 開いた再生の口 (file::Kind::Ops)
struct SndPcmFile {
    card: usize,
    dev: u32,
    minor: u32,
}

/// 開く: ひとりだけ。O_APPEND なら、もう開いているものを分ける (Linux の snd_pcm_attach_substream: dmix のふたりめから。
/// だれも開いていなければ EBADFD)
fn open_pcm(s: &mut Sub, append: bool) -> Result<SndPcmFile, i64> {
    match (append, s.opens) {
        (true, 0) => return Err(-EBADFD),
        (false, 1..) => return Err(-EBUSY),
        (false, 0) => s.pcm = idle(s.pcm.capture),
        _ => {}
    }
    s.opens += 1;
    Ok(SndPcmFile { card: s.card, dev: s.dev, minor: s.minor })
}

/// snd_pcm_info (288 バイト)
pub fn pcm_info(card: usize, dev: u32) -> Option<[u8; 288]> {
    let s = sub(card, dev)?;
    let mut b = [0u8; 288];
    let mut put = |o: usize, v: &[u8], max: usize| b[o..o + v.len().min(max)].copy_from_slice(&v[..v.len().min(max)]);
    // device, subdevice, stream (再生は 0、録音は 1), card
    put(0, &dev.to_le_bytes(), 4);
    put(8, &(s.pcm.capture as u32).to_le_bytes(), 4);
    put(12, &(card as u32).to_le_bytes(), 4);
    put(16, s.id.as_bytes(), 63);
    put(80, s.name.as_bytes(), 79);
    put(160, b"subdevice #0", 31);
    put(200, &1u32.to_le_bytes(), 4); // subdevices_count
    put(204, &((s.opens == 0) as u32).to_le_bytes(), 4); // subdevices_avail
    Some(b)
}

/// PCM_NEXT_DEVICE: dev の次の口 (なければ -1)
pub fn next_pcm(card: usize, dev: i32) -> i32 {
    cards().get(card).and_then(|c| c.subs.iter().map(|s| s.dev as i32).filter(|&d| d > dev).min()).unwrap_or(-1)
}

/// 口が鳴っているか
pub fn playing(card: usize, dev: u32) -> bool {
    sub(card, dev).is_some_and(|s| matches!(s.pcm.state, ST_RUNNING | ST_DRAINING))
}

/// 再生の口が (card, dev) の次のもの (時計の一覧: sndtimer.rs。録音の口の時計はない)
pub fn next_sub(after: Option<(usize, u32)>) -> Option<(usize, u32)> {
    cards().iter().flat_map(|c| c.subs.iter().filter(|s| !s.pcm.capture).map(|s| (s.card, s.dev))).filter(|&x| after.is_none_or(|a| x > a)).min()
}

/// 再生の口の名前と周期の長さ (ns)。形が決まっていなければ 0
pub fn sub_info(card: usize, dev: u32) -> Option<(String, u64)> {
    sub(card, dev).filter(|s| !s.pcm.capture).map(|s| (s.name.clone(), if s.pcm.state == ST_OPEN { 0 } else { s.pcm.resolution() }))
}

/// 状態がいまの位置を聞けるものか (Linux の do_pcm_hwsync)。聞いて進める
fn hwsync(s: &mut Sub) -> Result<(), i64> {
    update(s, false);
    match s.pcm.state {
        ST_RUNNING | ST_DRAINING | ST_PREPARED | ST_PAUSED => Ok(()),
        ST_XRUN => Err(-EPIPE),
        _ => Err(-EBADFD),
    }
}

impl SndPcmFile {
    fn sub(&self) -> Result<&'static mut Sub, i64> {
        sub(self.card, self.dev).ok_or(-ENODEV)
    }

    /// ioctl (Linux の SNDRV_PCM_IOCTL_*)
    fn pcm_ioctl(&self, req: u64, arg: usize, nonblock: bool) -> Result<i64, i64> {
        let s = self.sub()?;
        let pt = || proc::current().pt();
        let out = |b: &[u8]| pt().copy_out(arg, b).ok_or(-EFAULT).map(|_| 0);
        let inb = |n: usize| -> Result<Vec<u8>, i64> {
            let mut b = alloc::vec![0u8; n];
            pt().copy_in(&mut b, arg).ok_or(-EFAULT)?;
            Ok(b)
        };
        let nr = req & 0xff;
        if (req >> 8) & 0xff != b'A' as u64 {
            return Err(-ENOTTY);
        }
        if s.pcm.state == ST_OPEN && matches!(nr, 0x13 | 0x21 | 0x22 | 0x32 | 0x40..=0x50) {
            return Err(-EBADFD);
        }
        match nr {
            // PVERSION: 2.0.15
            0x00 => out(&0x2000fu32.to_le_bytes()),
            // INFO
            0x01 => out(&pcm_info(self.card, self.dev).ok_or(-ENODEV)?),
            // TTSTAMP: 時計 (0 は REALTIME、ほかは MONOTONIC)
            0x03 => {
                s.pcm.real = inb(4)?[0] == 0;
                Ok(0)
            }
            // TSTAMP (古いもの)、USER_PVERSION
            0x02 | 0x04 => Ok(0),
            // HW_REFINE / HW_PARAMS
            0x10 | 0x11 => {
                let mut h = Hw { b: inb(608)?.try_into().unwrap() };
                let c = s.out.caps();
                if nr == 0x10 {
                    refine(&c, &mut h)?;
                    return out(&h.b);
                }
                idle_ring(s)?;
                choose(&c, &mut h)?;
                hw_params(s, &c, &h)?;
                out(&h.b)
            }
            // HW_FREE
            0x12 => {
                idle_ring(s)?;
                release(s);
                Ok(0)
            }
            // SW_PARAMS (136 バイト)
            0x13 => {
                let mut b = inb(136)?;
                let p = &mut s.pcm;
                let q = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
                let (avail_min, start, stop, threshold, size) = (q(16), q(32), q(40), q(48), q(56));
                let bad = if size >= p.boundary { threshold != 0 } else { size > threshold || threshold > p.cfg.buffer };
                if avail_min == 0 || bad {
                    return Err(crate::why::inval());
                }
                (p.avail_min, p.start_threshold, p.stop_threshold) = (avail_min, start, stop);
                (p.silence_threshold, p.silence_size) = (threshold, size);
                b[64..72].copy_from_slice(&p.boundary.to_le_bytes());
                update(s, false);
                feed(s);
                out(&b)
            }
            // STATUS / STATUS_EXT (152 バイト)
            0x20 | 0x24 => {
                update(s, false);
                let p = &s.pcm;
                let mut b = [0u8; 152];
                b[0..4].copy_from_slice(&p.state.to_le_bytes());
                b[8..24].copy_from_slice(&p.ts(p.trigger_ns));
                b[24..40].copy_from_slice(&p.ts(p.tstamp_ns));
                b[40..48].copy_from_slice(&(p.appl_ptr % p.boundary).to_le_bytes());
                b[48..56].copy_from_slice(&(p.hw_ptr % p.boundary).to_le_bytes());
                b[56..64].copy_from_slice(&p.delay().to_le_bytes());
                b[64..72].copy_from_slice(&p.avail().to_le_bytes());
                b[72..80].copy_from_slice(&p.avail().to_le_bytes()); // avail_max
                let played = p.hw_ptr as u128 * 1_000_000_000 / p.cfg.rate.max(1) as u128;
                b[96..104].copy_from_slice(&((played / 1_000_000_000) as u64).to_le_bytes());
                b[104..112].copy_from_slice(&((played % 1_000_000_000) as u64).to_le_bytes());
                b[112..128].copy_from_slice(&p.ts(p.tstamp_ns));
                out(&b)
            }
            // DELAY
            0x21 => {
                hwsync(s)?;
                out(&s.pcm.delay().to_le_bytes())
            }
            // HWSYNC
            0x22 => hwsync(s).map(|_| 0),
            // SYNC_PTR (136 バイト): flags, status (8..72), control (72..136)
            0x23 => {
                let mut b = inb(136)?;
                let flags = u32::from_le_bytes(b[0..4].try_into().unwrap());
                const HWSYNC: u32 = 1;
                const APPL: u32 = 2;
                const AVAIL_MIN: u32 = 4;
                if flags & HWSYNC != 0 {
                    hwsync(s)?;
                }
                let rewind = s.out.rewinds();
                let p = &mut s.pcm;
                if flags & APPL == 0 {
                    // mmap で書いた分: appl_ptr を進める (boundary で回る値)。もどすのは、渡したものを取りかえせる装置だけ
                    let a = u64::from_le_bytes(b[72..80].try_into().unwrap());
                    if a >= p.boundary {
                        return Err(crate::why::inval());
                    }
                    let cur = p.appl_ptr % p.boundary;
                    let d = (a + p.boundary - cur) % p.boundary;
                    if d <= p.boundary / 2 {
                        p.appl_ptr += d;
                    } else if rewind {
                        p.appl_ptr = p.appl_ptr.saturating_sub(p.boundary - d);
                    }
                }
                if flags & AVAIL_MIN == 0 {
                    p.avail_min = u64::from_le_bytes(b[80..88].try_into().unwrap()).max(1);
                }
                b[8..12].copy_from_slice(&p.state.to_le_bytes());
                b[16..24].copy_from_slice(&(p.hw_ptr % p.boundary).to_le_bytes());
                b[24..40].copy_from_slice(&p.ts(p.tstamp_ns));
                b[48..64].copy_from_slice(&p.ts(p.tstamp_ns));
                b[72..80].copy_from_slice(&(p.appl_ptr % p.boundary).to_le_bytes());
                b[80..88].copy_from_slice(&p.avail_min.to_le_bytes());
                feed(s);
                out(&b)
            }
            // CHANNEL_INFO: channel, offset (バイト), first (ビット), step (ビット)
            0x32 => {
                let mut b = inb(24)?;
                let c = &s.pcm.cfg;
                let ch = u32::from_le_bytes(b[0..4].try_into().unwrap());
                if ch >= c.channels {
                    return Err(crate::why::inval());
                }
                let bits = (c.frame_bytes * 8) as u32;
                b[8..16].fill(0);
                b[16..20].copy_from_slice(&(ch * bits / c.channels).to_le_bytes());
                b[20..24].copy_from_slice(&bits.to_le_bytes());
                out(&b)
            }
            // PREPARE
            0x40 => prepare(s).map(|_| 0),
            // RESET: 書いたものを捨てる
            0x41 => {
                hwsync(s)?;
                s.pcm.appl_ptr = s.pcm.hw_ptr;
                Ok(0)
            }
            // START
            0x42 => start(s).map(|_| 0),
            // DROP: すぐ止める
            0x43 => {
                halt(s, ST_SETUP);
                Ok(0)
            }
            // DRAIN: 書いたものを鳴らし終わるまで待つ
            0x44 => {
                if s.pcm.capture {
                    // 録音では、止めるだけ
                    halt(s, ST_SETUP);
                    return Ok(0);
                }
                update(s, false);
                match s.pcm.state {
                    ST_PREPARED if s.pcm.appl_ptr > s.pcm.hw_ptr => start(s)?,
                    ST_PREPARED | ST_XRUN | ST_SETUP => {
                        halt(s, ST_SETUP);
                        return Ok(0);
                    }
                    ST_PAUSED => {
                        s.out.start()?;
                        s.pcm.state = ST_RUNNING;
                    }
                    _ => {}
                }
                if s.pcm.state == ST_RUNNING {
                    // 終わりに気づくのは次の周期の割り込みなので、そこまでに前の音が鳴らないように、あいているところは無音に
                    let p = &mut s.pcm;
                    p.state = ST_DRAINING;
                    p.silence(p.appl_ptr, p.avail());
                    update(s, false);
                }
                if nonblock {
                    return Err(-EAGAIN);
                }
                loop {
                    let s = self.sub()?;
                    if s.pcm.state != ST_DRAINING {
                        return Ok(0);
                    }
                    proc::sleep(s.chan())?;
                }
            }
            // PAUSE
            0x45 => {
                match (arg != 0, s.pcm.state) {
                    (true, ST_RUNNING) => {
                        update(s, false);
                        if s.pcm.state != ST_RUNNING {
                            return Err(-EPIPE);
                        }
                        s.out.stop();
                        s.pcm.state = ST_PAUSED;
                    }
                    (false, ST_PAUSED) => {
                        s.pcm.state = ST_RUNNING;
                        feed(s);
                        s.out.start()?;
                    }
                    _ => return Err(-EBADFD),
                }
                s.pcm.trigger_ns = crate::timer::uptime_ns();
                Ok(0)
            }
            // REWIND / FORWARD: できたフレーム数
            0x46 | 0x49 => {
                let want = u64::from_le_bytes(inb(8)?.try_into().unwrap());
                hwsync(s)?;
                let p = &mut s.pcm;
                let n = match nr {
                    0x46 if p.capture => want.min(p.cfg.buffer.saturating_sub(p.avail())).min(p.appl_ptr),
                    0x46 if !s.out.rewinds() => 0,
                    0x46 => want.min(p.appl_ptr.saturating_sub(p.hw_ptr)),
                    _ => want.min(p.avail()),
                };
                p.appl_ptr = if nr == 0x46 { p.appl_ptr - n } else { p.appl_ptr + n };
                feed(s);
                out(&n.to_le_bytes())
            }
            // RESUME: 眠らないので、できない
            0x47 => Err(-38),
            // XRUN
            0x48 => {
                if matches!(s.pcm.state, ST_RUNNING | ST_PREPARED | ST_PAUSED) {
                    halt(s, ST_XRUN);
                }
                Ok(0)
            }
            // WRITEI_FRAMES と READI_FRAMES: { result (sframes), buf, frames }
            0x50 | 0x51 => {
                if (nr == 0x51) != s.pcm.capture {
                    return Err(crate::why::inval());
                }
                let mut b = inb(24)?;
                let buf = usize::from_le_bytes(b[8..16].try_into().unwrap());
                let frames = u64::from_le_bytes(b[16..24].try_into().unwrap());
                let n = self.writei(buf, frames, nonblock)?;
                b[0..8].copy_from_slice(&(n as i64).to_le_bytes());
                out(&b)
            }
            _ => Err(-ENOTTY),
        }
    }

    /// WRITEI_FRAMES: ユーザーの buf から frames フレームをリングバッファへ。空くまで待つ (Linux の __snd_pcm_lib_xfer)。
    /// 録音の口では READI_FRAMES: リングバッファから buf へ、録れるまで待つ
    fn writei(&self, buf: usize, frames: u64, nonblock: bool) -> Result<u64, i64> {
        let mut done = 0u64;
        // 待っているあいだは、これだけ空くまで (avail_min) 起きても書かない
        let mut need = 1u64;
        let partial = |done: u64, e: i64| if done > 0 { Ok(done) } else { Err(e) };
        loop {
            let s = self.sub()?;
            if s.pcm.capture && s.pcm.state == ST_PREPARED && frames >= s.pcm.start_threshold {
                start(s)?;
            }
            update(s, false);
            match s.pcm.state {
                ST_XRUN => return partial(done, -EPIPE),
                ST_PREPARED | ST_RUNNING | ST_PAUSED => {}
                _ => return partial(done, -EBADFD),
            }
            if done == frames {
                return Ok(done);
            }
            let p = &mut s.pcm;
            let room = p.avail().min(p.cfg.buffer);
            if room < need {
                if nonblock {
                    return partial(done, -EAGAIN);
                }
                need = p.avail_min.min(frames - done).clamp(1, p.cfg.buffer);
                if let Err(e) = proc::sleep(s.chan()) {
                    return partial(done, e);
                }
                continue;
            }
            need = 1;
            let n = room.min(frames - done);
            let from = buf + done as usize * p.cfg.frame_bytes;
            p.copying += 1;
            let copied = p.each(p.appl_ptr, n, |b, k| {
                let pt = proc::current().pt();
                if p.capture { pt.copy_out(from + k, b) } else { pt.copy_in(b, from + k) }.ok_or(-EFAULT)
            });
            s.pcm.copying -= 1;
            if let Err(e) = copied {
                return partial(done, e);
            }
            let p = &mut s.pcm;
            p.appl_ptr += n;
            done += n;
            if p.state == ST_PREPARED && !p.capture && p.appl_ptr - p.hw_ptr >= p.start_threshold.max(1) {
                start(s)?;
            } else {
                feed(s);
            }
        }
    }
}

impl crate::file::FileOps for SndPcmFile {
    fn describe(&self) -> String {
        format!("/dev/{}", self.sub().map_or(String::new(), |s| s.node()))
    }
    fn class(&self) -> usize {
        7
    }
    fn opened(&self) -> bool {
        true
    }
    fn lockable(&self) -> bool {
        true
    }
    fn stat(&self) -> crate::file::Stat {
        crate::file::Stat::dev(crate::vfs::S_IFCHR | 0o660, (MAJOR as u64) << 8 | self.minor as u64).group(crate::fs::AUDIO)
    }
    fn mount(&self) -> (u64, bool) {
        crate::file::dev_mount(&self.describe())
    }
    fn readiness(&self) -> (bool, bool, bool) {
        let Ok(s) = self.sub() else { return (false, false, true) };
        update(s, false);
        let p = &s.pcm;
        match p.state {
            ST_PREPARED | ST_RUNNING | ST_PAUSED if p.capture => (p.avail() >= p.avail_min.max(1), false, false),
            _ if p.capture => (true, false, true),
            ST_PREPARED | ST_RUNNING | ST_PAUSED => (false, p.avail() >= p.avail_min.max(1), false),
            ST_DRAINING => (false, false, false),
            // アンダーラン: 書けるとだけ答える。書くと EPIPE が返り、アプリが snd_pcm_recover (prepare) で立てなおす。
            // POLLERR を返すと、cpal は書かずにエラーを出しつづけて止まったままになる
            ST_XRUN => (false, true, false),
            _ => (false, true, true),
        }
    }
    fn poll_keys(&self) -> Option<Vec<usize>> {
        Some(self.sub().map_or(Vec::new(), |s| alloc::vec![s.chan()]))
    }
    /// DRAIN と WRITEI は待つことがある
    fn ioctl(&self, req: u64, arg: usize, nonblock: bool) -> Option<Result<i64, i64>> {
        Some(self.pcm_ioctl(req, arg, nonblock))
    }
    /// リングバッファのページ (off 0 から)。写しは口も持つので、fd を閉じても、写しがあるうちは鳴らしている途中のまま (Linux の
    /// vm_file)。状態と制御のページ (0x80000000、0x81000000) は無い (alsa-lib は SYNC_PTR の
    /// ioctl を使う)
    fn mmap(&self, fr: &crate::file::FileRef, off: usize, len: usize, _prot: u64) -> Option<Result<crate::vm::Backing, i64>> {
        let pages = match self.sub() {
            Ok(s) if s.pcm.pages.is_empty() || off + len > s.pcm.pages.len() * PGSIZE => Err(-ENXIO),
            Ok(s) => Ok(s.pcm.pages.clone()),
            Err(e) => Err(e),
        };
        Some(pages.map(|pages| crate::vm::Backing::Pages { pages, off, ro: false, dev: 0, hold: Some(fr.clone()) }))
    }
    fn release(&self) {
        let Ok(s) = self.sub() else { return };
        s.opens -= 1;
        if s.opens == 0 {
            release(s);
            s.pcm = idle(s.pcm.capture);
        }
    }
}

// ---- /proc/asound ----

// 中の番号: 種類 | カード << 8 | 口か codec の番号 << 16
const A_DIR: u32 = 0;
const A_CARDS: u32 = 1;
const A_DEVICES: u32 = 2;
const A_PCM: u32 = 3;
const A_VERSION: u32 = 4;
const A_CARD: u32 = 5;
const A_ID: u32 = 6;
const A_CODEC: u32 = 7;
const A_PCMDIR: u32 = 8;
const A_INFO: u32 = 9;
const A_SUBDIR: u32 = 10;
const A_HW: u32 = 11;
const A_SW: u32 = 12;
const A_STATUS: u32 = 13;

/// /proc/asound の中の k はディレクトリか (k は 0 が /proc/asound)
pub fn proc_is_dir(k: u32) -> bool {
    matches!(k & 0xff, A_DIR | A_CARD | A_PCMDIR | A_SUBDIR)
}

/// ディレクトリ k の中 (名前, 番号)
pub fn proc_list(k: u32) -> Vec<(String, u32)> {
    let (c, d) = (k >> 8 & 0xff, k >> 16);
    let mut v: Vec<(String, u32)> = Vec::new();
    match k & 0xff {
        A_DIR => {
            for (n, t) in [("cards", A_CARDS), ("devices", A_DEVICES), ("pcm", A_PCM), ("version", A_VERSION)] {
                v.push((n.into(), t));
            }
            v.extend((0..cards().len()).map(|i| (format!("card{}", i), A_CARD | (i as u32) << 8)));
        }
        A_CARD => {
            let Some(card) = cards().get(c as usize) else { return v };
            v.push(("id".into(), A_ID | c << 8));
            v.extend(card.codecs.iter().map(|(n, _)| (format!("codec#{}", n), A_CODEC | c << 8 | n << 16)));
            v.extend(card.subs.iter().map(|s| (format!("pcm{}{}", s.dev, s.side()), A_PCMDIR | c << 8 | s.dev << 16)));
        }
        A_PCMDIR => v.extend([("info".into(), A_INFO | c << 8 | d << 16), ("sub0".into(), A_SUBDIR | c << 8 | d << 16)]),
        A_SUBDIR => {
            for (n, t) in [("info", A_INFO), ("hw_params", A_HW), ("sw_params", A_SW), ("status", A_STATUS)] {
                v.push((n.into(), t | c << 8 | d << 16));
            }
        }
        _ => {}
    }
    v
}

/// ファイル k の中身 (Linux の sound/core の info.c、pcm.c と同じ形)
pub fn proc_text(k: u32) -> String {
    use core::fmt::Write;
    let (c, d) = ((k >> 8 & 0xff) as usize, k >> 16);
    let mut o = String::new();
    match k & 0xff {
        A_CARDS => {
            for (i, c) in cards().iter().enumerate() {
                let _ = write!(o, "{:2} [{:<15}]: {} - {}\n                      {}\n", i, c.id, c.driver, c.name, c.longname);
            }
            if o.is_empty() {
                o.push_str("--- no soundcards ---\n");
            }
        }
        A_DEVICES => {
            for (i, c) in cards().iter().enumerate() {
                let _ = writeln!(o, "{:3}: [{:2}]   : control", i * 32, i);
                for s in &c.subs {
                    let _ = writeln!(o, "{:3}: [{:2}-{:2}]: digital audio {}", s.minor, i, s.dev, s.word());
                }
            }
            let _ = writeln!(o, "{:3}:        : timer", MINOR_TIMER);
        }
        A_PCM => {
            for s in cards().iter().flat_map(|c| c.subs.iter()) {
                let _ = writeln!(o, "{:02}-{:02}: {} : {} : {} 1", s.card, s.dev, s.id, s.name, s.word());
            }
        }
        A_VERSION => o.push_str("Advanced Linux Sound Architecture Driver Version k2.0.15 (aios).\n"),
        A_ID => {
            let _ = writeln!(o, "{}", cards().get(c).map_or("", |c| c.id.as_str()));
        }
        A_CODEC => {
            if let Some(f) = cards().get(c).and_then(|x| x.codecs.iter().find(|(n, _)| *n == d)).map(|x| x.1) {
                o = f(c, d);
            }
        }
        A_INFO => {
            if let Some(s) = sub(c, d) {
                let _ = write!(o, "card: {}\ndevice: {}\nsubdevice: 0\nstream: {}\nid: {}\nname: {}\nsubname: subdevice #0\nclass: 0\nsubclass: 0\nsubdevices_count: 1\nsubdevices_avail: {}\n", c, d, s.word().to_uppercase(), s.id, s.name, (s.opens == 0) as u32);
            }
        }
        A_HW | A_SW | A_STATUS => {
            let Some(s) = sub(c, d) else { return o };
            if s.opens == 0 {
                return "closed\n".into();
            }
            update(s, false);
            let p = &s.pcm;
            if p.state == ST_OPEN && k & 0xff != A_STATUS {
                return "no setup\n".into();
            }
            let f = &p.cfg;
            match k & 0xff {
                A_HW => {
                    let name = FORMATS.iter().find(|x| x.0 == f.format).map_or("?", |x| x.2);
                    let _ = write!(o, "format: {}\nsubformat: STD\nchannels: {}\nrate: {} ({}/1)\nperiod_size: {}\nbuffer_size: {}\n", name, f.channels, f.rate, f.rate, f.period, f.buffer);
                }
                A_SW => {
                    let _ = write!(o, "period_step: 1\navail_min: {}\nstart_threshold: {}\nstop_threshold: {}\nsilence_threshold: {}\nsilence_size: {}\nboundary: {}\n", p.avail_min, p.start_threshold, p.stop_threshold, p.silence_threshold, p.silence_size, p.boundary);
                }
                _ => {
                    let t = |ns: u64| format!("{}.{:09}", ns / 1_000_000_000, ns % 1_000_000_000);
                    let _ = write!(o, "state: {}\nopens: {}\ntrigger_time: {}\ntstamp      : {}\ndelay       : {}\navail       : {}\n-----\nhw_ptr      : {}\nappl_ptr    : {}\nxruns       : {}\n", STATES[p.state as usize], s.opens, t(p.trigger_ns), t(p.tstamp_ns), p.delay() as i64, p.avail(), p.hw_ptr, p.appl_ptr, p.xruns);
                    o.push_str(&s.out.debug());
                }
            }
        }
        _ => {}
    }
    o
}
