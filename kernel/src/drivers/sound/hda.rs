// HD Audio: PC の音 (Linux の sound/hda の snd_hda_intel と、codecs の generic.c、hdmi.c、cs420x.c)。PCI の class 04:03:00 の装置。
//   コントローラ   リセットし、CORB (頼み) と RIRB (答え) の輪で codec に聞く (verb)。再生は、出力のストリームに BDL (リング
//                 バッファのページの表) を渡して回しっぱなしにし、周期の終わりごとに割り込む。どこまで鳴ったかは LPIB
//   codec         部品 (widget) をみな数え、出口 (pin) から DAC までの道を探す (Linux の generic parser と同じ考え)。
//                 ふつうの出口 (ライン、ヘッドホン、スピーカー) はどれも同じ音を鳴らす装置 0 番に。音量とミュートは
//                 Master Playback Volume と Switch (はじめは 0 dB より 20 dB 小さく)。HDMI と DisplayPort は、出口ごとに
//                 装置 3、7、8、9 ... (Linux と同じ番号)。鳴らすたびに ELD (モニタが鳴らせる形) を読み、infoframe を送る
//   カーネルの音量 音量の部品のないカード (HDMI だけのものなど) にも Master を置く (Linux には無いもの)。装置にはリングバッファ
//                 でなく、音量をかけた写しを読ませる。リングバッファはもとの大きさのままなので、いま鳴っている音を録る口
//                 (sndmon.rs) には、音量も消音も入らない (alsa-lib の softvol だと、カーネルに来るまえに小さくなっている)
// 形は sound.rs のとおり 2 チャンネルまで。カードは、ふつうの出口のあるコントローラを先に置く (Linux は PCI の順。
// いつもの音 (default) がマザーボードのジャックから出るように)。録音、SPDIF、3 チャンネルより多いもの、ジャックの抜きさしの
// 知らせはまだ
use crate::cell::Bkl;
use crate::kalloc;
use crate::memlayout::{v2p, PGSIZE};
use crate::mmio::{r16, r32, r8, w16, w32, w8};
use crate::sound::{self, Caps, Config};
use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const EBUSY: i64 = 16;
const EIO: i64 = 5;
const ENOMEM: i64 = 12;

// コントローラのレジスタ
const GCAP: usize = 0x00;
const GCTL: usize = 0x08;
const STATESTS: usize = 0x0e;
const INTCTL: usize = 0x20;
const INTSTS: usize = 0x24;
const CORBLBASE: usize = 0x40;
const CORBUBASE: usize = 0x44;
const CORBWP: usize = 0x48;
const CORBRP: usize = 0x4a;
const CORBCTL: usize = 0x4c;
const CORBSIZE: usize = 0x4e;
const RIRBLBASE: usize = 0x50;
const RIRBUBASE: usize = 0x54;
const RIRBWP: usize = 0x58;
const RINTCNT: usize = 0x5a;
const RIRBCTL: usize = 0x5c;
const RIRBSTS: usize = 0x5d;
const RIRBSIZE: usize = 0x5e;
const DPLBASE: usize = 0x70;
const DPUBASE: usize = 0x74;
// ストリームのレジスタ (0x80 + 0x20 * 番号 から)
const SD_CTL: usize = 0x00;
const SD_STS: usize = 0x03;
const SD_LPIB: usize = 0x04;
const SD_CBL: usize = 0x08;
const SD_LVI: usize = 0x0c;
const SD_FIFOSIZE: usize = 0x10;
const SD_FORMAT: usize = 0x12;
const SD_BDLPL: usize = 0x18;
const SD_BDLPU: usize = 0x1c;

const GCTL_RESET: u32 = 1;
const INT_GLOBAL: u32 = 1 << 31;
const SD_RESET: u32 = 1;
const SD_RUN: u32 = 2;
/// 周期の終わり、FIFO のあやまり、BDL のあやまり
const SD_INTS: u32 = 0x1c;
const STS_DONE: u8 = 4;
const BDL_MAX: usize = PGSIZE / 16;

// codec への頼み (verb)
const GET_PARAM: u32 = 0xf0000;
const GET_CONNECT: u32 = 0xf0200;
const GET_CONNECT_SEL: u32 = 0xf0100;
const SET_CONNECT_SEL: u32 = 0x70100;
const SET_POWER: u32 = 0x70500;
const GET_POWER: u32 = 0xf0500;
const SET_STREAM: u32 = 0x70600;
const GET_STREAM: u32 = 0xf0600;
const SET_PIN_CTL: u32 = 0x70700;
const GET_PIN_CTL: u32 = 0xf0700;
const GET_PIN_SENSE: u32 = 0xf0900;
const SET_PIN_SENSE: u32 = 0x70900;
const SET_EAPD: u32 = 0x70c00;
const GET_EAPD: u32 = 0xf0c00;
const SET_DIGI_1: u32 = 0x70d00;
const SET_PROC_STATE: u32 = 0x70300;
const SET_GPIO_DATA: u32 = 0x71500;
const SET_GPIO_MASK: u32 = 0x71600;
const SET_GPIO_DIRECTION: u32 = 0x71700;
const GET_CONFIG: u32 = 0xf1c00;
const GET_SUBSYSTEM: u32 = 0xf2000;
const SET_FORMAT: u32 = 0x20000;
const GET_FORMAT: u32 = 0xa0000;
const SET_AMP: u32 = 0x30000;
const GET_AMP: u32 = 0xb0000;
const SET_COEF: u32 = 0x40000;
const SET_COEF_INDEX: u32 = 0x50000;
const GET_COEF: u32 = 0xc0000;
// HDMI
const SET_CHAN_COUNT: u32 = 0x72d00;
const GET_DIP_SIZE: u32 = 0xf2e00;
const GET_ELD: u32 = 0xf2f00;
const SET_DIP_INDEX: u32 = 0x73000;
const SET_DIP_DATA: u32 = 0x73100;
const SET_DIP_XMIT: u32 = 0x73200;
const SET_CHAN_SLOT: u32 = 0x73400;
const SET_DEVICE_SEL: u32 = 0x73500;

// codec の性質 (GET_PARAM)
const P_VENDOR: u32 = 0x00;
const P_REV: u32 = 0x02;
const P_NODES: u32 = 0x04;
const P_FUNCTION: u32 = 0x05;
const P_WIDGET: u32 = 0x09;
const P_PCM: u32 = 0x0a;
const P_STREAM: u32 = 0x0b;
const P_PINCAP: u32 = 0x0c;
const P_AMP_IN: u32 = 0x0d;
const P_CONNS: u32 = 0x0e;
const P_AMP_OUT: u32 = 0x12;
const P_DEVICES: u32 = 0x15;

// 部品の性質 (P_WIDGET)
const W_STEREO: u32 = 1;
const W_AMP_IN: u32 = 1 << 1;
const W_AMP_OUT: u32 = 1 << 2;
const W_AMP_OVRD: u32 = 1 << 3;
const W_FORMAT_OVRD: u32 = 1 << 4;
const W_UNSOL: u32 = 1 << 7;
const W_CONNS: u32 = 1 << 8;
const W_DIGITAL: u32 = 1 << 9;
const W_POWER: u32 = 1 << 10;
const T_DAC: u32 = 0;
const T_MIXER: u32 = 2;
const T_SELECTOR: u32 = 3;
const T_PIN: u32 = 4;
const TYPES: [&str; 8] = ["Audio Output", "Audio Input", "Audio Mixer", "Audio Selector", "Pin Complex", "Power Widget", "Volume Knob Widget", "Beep Generator Widget"];

// 出口の性質 (P_PINCAP)
const PIN_TRIG: u32 = 1 << 1;
const PIN_SENSE: u32 = 1 << 2;
const PIN_HP: u32 = 1 << 3;
const PIN_OUT: u32 = 1 << 4;
const PIN_HDMI: u32 = 1 << 7;
const PIN_EAPD: u32 = 1 << 16;
const PIN_DP: u32 = 1 << 24;

/// レート (P_PCM のビットの順) と、ストリームの形の値
const RATES: [(u32, u16); 11] = [
    (8000, 0x0500),
    (11025, 0x4300),
    (16000, 0x0200),
    (22050, 0x4100),
    (32000, 0x0a00),
    (44100, 0x4000),
    (48000, 0x0000),
    (88200, 0x4800),
    (96000, 0x0800),
    (176400, 0x5800),
    (192000, 0x1800),
];

/// リングバッファの最大 (バイト)。BDL の数 (256) は、ページの数 (128) + 周期の数 (32) で足りる
const MAX_BUFFER: u32 = 512 << 10;
const MAX_PERIODS: u32 = 32;

struct Widget {
    nid: u8,
    caps: u32,
    conns: Vec<u8>,
    amp_in: u32,
    amp_out: u32,
    pincap: u32,
    config: u32,
    /// 鳴らせるレートとビット数 (P_PCM)
    pcm: u32,
}

impl Widget {
    fn kind(&self) -> u32 {
        self.caps >> 20 & 15
    }

    /// 出口の種類 (Configuration Default の device)
    fn device(&self) -> u32 {
        self.config >> 20 & 15
    }
}

/// 出口から DAC まで: (部品, 次への番号)
type Path = Vec<(u8, u8)>;

/// 音量かミュートのきくところ (部品、出る側か、入る側ならその番号、性質)
#[derive(Clone, Copy, PartialEq)]
struct Amp {
    nid: u8,
    out: bool,
    idx: u8,
    caps: u32,
}

impl Amp {
    fn steps(&self) -> u32 {
        self.caps >> 8 & 0x7f
    }

    /// 0 dB の値と、1 つの大きさ (1/4 dB)
    fn zero(&self) -> i32 {
        (self.caps & 0x7f) as i32
    }

    fn size(&self) -> i32 {
        (self.caps >> 16 & 0x7f) as i32 + 1
    }

    fn can_mute(&self) -> bool {
        self.caps >> 31 != 0
    }
}

struct Codec {
    cad: u8,
    vendor: u32,
    subsystem: u32,
    rev: u32,
    afg: u8,
    widgets: Vec<Widget>,
    /// ふつうの出口の道 (DAC は、みな同じストリームを鳴らす)
    paths: Vec<Path>,
    /// 音量のところ (道ごと) と、ミュートのところ
    volume: Vec<Amp>,
    mutes: Vec<Amp>,
    level: [i64; 2],
    on: [bool; 2],
    /// HDMI と DP の (出口, つなぐ変換器)
    hdmi: Vec<(u8, u8)>,
}

struct Ctl {
    pci: usize,
    base: usize,
    irq: Option<u32>,
    /// 入力のストリームの数 (出力はそのあと) と、出力のストリームを使っている口 (カード, 装置)
    iss: usize,
    streams: Vec<Option<(usize, u32)>>,
    /// CORB と RIRB の 1 ページ
    ring: *mut u8,
    size: u16,
    rp: u16,
    /// つづけて答えなかった頼みの数と、そのあと次に頼んでよい時刻
    bad: u32,
    again: u64,
    /// 64 ビットの番地を出せる (GCAP の 64OK)
    wide: bool,
    codecs: Vec<Codec>,
    card: usize,
    /// 音量はカーネルでかける (音量の部品がひとつもない)。大きさは、はじめの codec の level と on
    soft: bool,
}

static HDA: Bkl<Vec<Box<Ctl>>> = Bkl::new(Vec::new());

#[track_caller]
fn ctls() -> &'static mut Vec<Box<Ctl>> {
    HDA.get()
}

fn delay_us(us: u64) {
    let end = crate::timer::uptime_ns() + us * 1000;
    while crate::timer::uptime_ns() < end {
        core::hint::spin_loop();
    }
}

/// f が true になるまで (ms まで)
fn wait(ms: u64, f: impl Fn() -> bool) -> bool {
    let end = crate::timer::uptime_ns() + ms * 1_000_000;
    loop {
        if f() {
            return true;
        }
        if crate::timer::uptime_ns() > end {
            return f();
        }
        core::hint::spin_loop();
    }
}

impl Ctl {
    /// コントローラをリセットして (Linux の snd_hdac_bus_reset_link)、CORB と RIRB を回す。いる codec の印を返す
    fn reset(&mut self) -> Option<u16> {
        let b = self.base;
        w32(b + INTCTL, 0);
        w32(b + GCTL, r32(b + GCTL) & !GCTL_RESET);
        if !wait(100, || r32(b + GCTL) & GCTL_RESET == 0) {
            return None;
        }
        delay_us(500);
        w32(b + GCTL, r32(b + GCTL) | GCTL_RESET);
        if !wait(100, || r32(b + GCTL) & GCTL_RESET != 0) {
            return None;
        }
        // codec が名のるまで (仕様では 521 µs)
        delay_us(1000);
        let found = r16(b + STATESTS) & 0x7fff;
        w16(b + STATESTS, 0x7fff);
        for s in 0..self.iss + self.streams.len() {
            let sd = b + 0x80 + 0x20 * s;
            w8(sd + SD_CTL, 0);
            w8(sd + SD_STS, SD_INTS as u8);
        }
        self.rings();
        // 位置の表 (DPLBASE) は使わない (LPIB を読む)
        w32(b + DPLBASE, 0);
        w32(b + DPUBASE, 0);
        w32(b + INTCTL, INT_GLOBAL);
        Some(found)
    }

    /// CORB と RIRB (codec への頼みと答えの輪) を止めて、はじめから回す
    fn rings(&mut self) {
        let b = self.base;
        // 輪: はじめの 2 KB が CORB (4 バイト × 256)、うしろの 2 KB が RIRB (8 バイト × 256)
        let entries = |reg: usize| match r8(b + reg) >> 4 {
            c if c & 4 != 0 => (256u16, 2u8),
            c if c & 2 != 0 => (16, 1),
            _ => (2, 0),
        };
        let (n, code) = entries(CORBSIZE).min(entries(RIRBSIZE));
        self.size = n;
        let pa = v2p(self.ring as usize) as u64;
        w8(b + CORBCTL, 0);
        w8(b + RIRBCTL, 0);
        wait(10, || r8(b + CORBCTL) & 2 == 0 && r8(b + RIRBCTL) & 2 == 0);
        w8(b + CORBSIZE, code);
        w8(b + RIRBSIZE, code);
        w32(b + CORBLBASE, pa as u32);
        w32(b + CORBUBASE, (pa >> 32) as u32);
        w32(b + RIRBLBASE, (pa + 2048) as u32);
        w32(b + RIRBUBASE, (pa >> 32) as u32);
        w16(b + CORBWP, 0);
        // 読む側の位置を 0 に。1 が見えてから 0 を書く決まりだが、1 が見えないもの (NVIDIA) もある (Linux の CORBRP_SELF_CLEAR)
        w16(b + CORBRP, 1 << 15);
        wait(1, || r16(b + CORBRP) & 1 << 15 != 0);
        w16(b + CORBRP, 0);
        wait(1, || r16(b + CORBRP) == 0);
        w16(b + RIRBWP, 1 << 15);
        w16(b + RINTCNT, 1);
        w8(b + RIRBSTS, 5);
        self.rp = 0;
        w8(b + CORBCTL, 2);
        // 割り込みの印 (1) も立てておく: QEMU は印を消されるまで次を答えず、印はこれがないと立たない。INTCTL の CIE は
        // 入れないので、割り込みは来ない
        w8(b + RIRBCTL, 3);
    }

    /// codec cad の部品 nid に頼んで、答えを待つ (Linux の snd_hdac_exec_verb)。答えがなければ 0 (bad に数える)
    fn verb(&mut self, cad: u8, nid: u8, v: u32) -> u32 {
        // 3 回つづけて答えなければ、しばらく頼まない (1 回 50 ms、大きなロックを持ったまま待つので)。1 秒たったら、輪を置きなおして
        // もう 1 度 (Linux は codec をリセットする)
        if self.bad >= 3 {
            if crate::timer::uptime_ns() < self.again {
                return 0;
            }
            self.rings();
        }
        let b = self.base;
        // 前の頼みのおくれた答えは捨てる (次の頼みの答えと取りちがえると、そのあとがみな 1 つずつずれる)
        self.rp = r16(b + RIRBWP) % self.size;
        let wp = (r16(b + CORBWP) + 1) % self.size;
        unsafe { (self.ring as *mut u32).add(wp as usize).write_volatile((cad as u32) << 28 | (nid as u32) << 20 | v) };
        crate::arch::cpu::wmb();
        w16(b + CORBWP, wp);
        let end = crate::timer::uptime_ns() + 50_000_000;
        loop {
            while r16(b + RIRBWP) % self.size != self.rp {
                crate::arch::cpu::dma_rmb();
                self.rp = (self.rp + 1) % self.size;
                let e = unsafe { (self.ring.add(2048) as *const u64).add(self.rp as usize).read_volatile() };
                w8(b + RIRBSTS, 5);
                // 上の半分: 答えた codec と、頼んでいない知らせ (unsolicited) の印
                let ex = (e >> 32) as u32;
                if ex & 0x10 == 0 && ex & 15 == cad as u32 {
                    self.bad = 0;
                    return e as u32;
                }
            }
            if crate::timer::uptime_ns() > end {
                self.bad += 1;
                self.again = crate::timer::uptime_ns() + 1_000_000_000;
                println!("hda {}: codec {} node {:#x}: no answer to {:#x}", crate::pci::devs()[self.pci].name(), cad, nid, v);
                return 0;
            }
            core::hint::spin_loop();
        }
    }

    fn param(&mut self, cad: u8, nid: u8, p: u32) -> u32 {
        self.verb(cad, nid, GET_PARAM | p)
    }

    /// nid の入り口につながる部品 (短い形は 4 つずつ、長い形は 2 つずつ。上のビットは「前のから、ここまで」)
    fn conns(&mut self, cad: u8, nid: u8) -> Vec<u8> {
        let l = self.param(cad, nid, P_CONNS);
        let (n, per, bits) = if l & 0x80 != 0 { (l & 0x7f, 2, 16) } else { (l & 0x7f, 4, 8) };
        let mut v: Vec<u8> = Vec::new();
        let mut word = 0;
        for i in 0..n {
            if i % per == 0 {
                word = self.verb(cad, nid, GET_CONNECT | i);
            }
            let e = word >> (bits * (i % per)) & ((1 << bits) - 1);
            let (range, to) = (e >> (bits - 1) != 0, (e & 0xff & ((1 << (bits - 1)) - 1)) as u8);
            match v.last() {
                Some(&from) if range && from < to => v.extend(from + 1..=to),
                _ => v.push(to),
            }
        }
        v
    }

    /// codec をみな読む (Linux の snd_hdac_device_init と read_widget_caps)。音の機能 (AFG) がなければ None
    fn read_codec(&mut self, cad: u8) -> Option<Codec> {
        let vendor = self.param(cad, 0, P_VENDOR);
        if vendor == 0 || vendor == !0 {
            return None;
        }
        let rev = self.param(cad, 0, P_REV);
        let nodes = |v: u32| (v >> 16 & 0xff)..(v >> 16 & 0xff) + (v & 0xff);
        let groups = nodes(self.param(cad, 0, P_NODES));
        let afg = groups.map(|g| g as u8).find(|&g| self.param(cad, g, P_FUNCTION) & 0xff == 1)?;
        let subsystem = self.verb(cad, afg, GET_SUBSYSTEM);
        self.verb(cad, afg, SET_POWER);
        delay_us(10_000);
        let (pcm, amp_in, amp_out) = (self.param(cad, afg, P_PCM), self.param(cad, afg, P_AMP_IN), self.param(cad, afg, P_AMP_OUT));
        let mut widgets = Vec::new();
        for nid in nodes(self.param(cad, afg, P_NODES)).map(|n| n as u8) {
            let caps = self.param(cad, nid, P_WIDGET);
            let mut w = Widget { nid, caps, conns: Vec::new(), amp_in, amp_out, pincap: 0, config: 0, pcm };
            if caps & W_POWER != 0 {
                self.verb(cad, nid, SET_POWER);
            }
            if caps & W_CONNS != 0 {
                w.conns = self.conns(cad, nid);
            }
            if caps & W_AMP_OVRD != 0 {
                (w.amp_in, w.amp_out) = (self.param(cad, nid, P_AMP_IN), self.param(cad, nid, P_AMP_OUT));
            }
            if w.kind() == T_PIN {
                (w.pincap, w.config) = (self.param(cad, nid, P_PINCAP), self.verb(cad, nid, GET_CONFIG));
            }
            if w.kind() == T_DAC && caps & W_FORMAT_OVRD != 0 {
                w.pcm = self.param(cad, nid, P_PCM);
            }
            widgets.push(w);
        }
        let mut c = Codec { cad, vendor, subsystem, rev, afg, widgets, paths: Vec::new(), volume: Vec::new(), mutes: Vec::new(), level: [0; 2], on: [true; 2], hdmi: Vec::new() };
        c.parse();
        Some(c)
    }

    /// ふつうの出口をみな使えるように (Linux の snd_hda_activate_path と set_pin_target)
    fn open_paths(&mut self, i: usize) {
        let c = &self.codecs[i];
        let cad = c.cad;
        let mut todo: Vec<(u8, u32)> = Vec::new();
        for path in &c.paths {
            for &(nid, idx) in path {
                let w = c.widget(nid);
                if w.conns.len() > 1 && w.kind() != T_MIXER {
                    todo.push((nid, SET_CONNECT_SEL | idx as u32));
                }
                // 入る側は、道の口だけあける (ほかの口、マイクの回りこみは閉じる)
                if w.caps & W_AMP_IN != 0 && matches!(w.kind(), T_MIXER | T_SELECTOR) {
                    for k in 0..w.conns.len() as u32 {
                        let v = w.amp_in & 0x7f | if k == idx as u32 { 0 } else { 0x80 };
                        todo.push((nid, SET_AMP | 0x7000 | k << 8 | v));
                    }
                }
                if w.caps & W_AMP_OUT != 0 {
                    todo.push((nid, SET_AMP | 0xb000 | w.amp_out & 0x7f));
                }
            }
            let pin = c.widget(path[0].0);
            let hp = pin.device() == DEV_HP && pin.pincap & PIN_HP != 0;
            todo.push((pin.nid, SET_PIN_CTL | 0x40 | if hp { 0x80 } else { 0 }));
            if pin.pincap & PIN_EAPD != 0 {
                todo.push((pin.nid, SET_EAPD | 2));
            }
        }
        for (nid, v) in todo {
            self.verb(cad, nid, v);
        }
        self.apply_volume(i);
    }

    /// ピンに何かささっているか (最上位のビット) を読む。調べてと言わないと、答えが古いままの codec がある (Linux の read_pin_sense)
    fn sense(&mut self, cad: u8, pin: u8) -> u32 {
        if self.param(cad, pin, P_PINCAP) & PIN_TRIG != 0 {
            self.verb(cad, pin, SET_PIN_SENSE);
        }
        self.verb(cad, pin, GET_PIN_SENSE)
    }

    /// HDMI/DP の出口 pin に変換器 cvt をつなぐ
    fn select(&mut self, cad: u8, i: usize, pin: u8, cvt: u8) {
        if let Some(k) = self.codecs[i].widget(pin).conns.iter().position(|&n| n == cvt) {
            self.verb(cad, pin, SET_CONNECT_SEL | k as u32);
        }
    }

    /// HDMI/DP の出口の支度: 1 つの出口を分けて使う DP (MST) でも、はじめの画面 (0 番) を使う
    fn open_hdmi(&mut self, i: usize) {
        let (cad, nvidia) = (self.codecs[i].cad, self.codecs[i].vendor >> 16 == 0x10de);
        for (pin, cvt) in self.codecs[i].hdmi.clone() {
            if self.param(cad, pin, P_DEVICES) & 0x3f != 0 {
                self.verb(cad, pin, SET_DEVICE_SEL);
            }
            self.select(cad, i, pin, cvt);
            self.verb(cad, pin, SET_PIN_CTL | if nvidia { 0 } else { 0x40 });
        }
    }

    /// Realtek: 出口のアンプ (EAPD) を、ピンの命令で動かすようにする (Linux の alc_fill_eapd_coef の、机の上の PC のもの)
    fn open_realtek(&mut self, i: usize) {
        let (cad, vendor) = (self.codecs[i].cad, self.codecs[i].vendor);
        let bit = match vendor {
            0x10ec0892 | 0x10ec0897 => 1 << 5,
            0x10ec0899 | 0x10ec0900 | 0x10ec0b00 | 0x10ec1168 | 0x10ec1220 => 1 << 1,
            _ => return,
        };
        self.verb(cad, 0x20, SET_COEF_INDEX | 7);
        let v = self.verb(cad, 0x20, GET_COEF);
        self.verb(cad, 0x20, SET_COEF_INDEX | 7);
        self.verb(cad, 0x20, SET_COEF | v & 0xffff & !bit);
    }

    /// Cirrus CS4206 / CS4207 (2009 年から 2012 年ごろの Mac。Linux の cs420x.c の cs_init): 部品 0x11 の設定と、SPDIF の石の
    /// まちがいの手当て (ER880)。Mac はヘッドホンとスピーカーのアンプの電源が codec の GPIO につないであって、入れないと鳴らない。
    /// ジャックの抜きさしの知らせはまだないので、両方入れておく (Linux の Auto-Mute Mode を切ったときと同じ)。まだ: Linux が機種ごとに
    /// 直すピンの設定 (mbp53_pincfgs など)、録音のための設定
    fn open_cirrus(&mut self, i: usize) {
        let c = &self.codecs[i];
        let (cad, afg, subsystem) = (c.cad, c.afg, c.subsystem);
        if !matches!(c.vendor, 0x10134206 | 0x10134207) {
            return;
        }
        // つないでいないと書いてあるピンでなければ true (Linux の is_active_pin)
        let active = |nid: u8| c.widgets.iter().find(|w| w.nid == nid).is_none_or(|w| w.config >> 30 != 1);
        let (dmic1, dmic2, spdif2) = (active(0x0e), active(0x12), active(0x15));
        // cs_errata_init_verbs: SPDIF の変換器を 1 度だけ動かして、止める (部品 7 と 8 の電源は read_codec が入れている)
        let errata = [(0x08, 0x9999), (0x17, 0xa412), (0x01, 0x0009), (0x17, 0x2412), (0x08, 0x0000), (0x01, 0x0008)];
        // cs_coef_init_verbs: DAC (音量をなめらかに、FIFO のあやまりで黙る、直流を切る)、ADC、ビープ。そのあと init_digital_coef
        let coefs = [(3, 0x146a), (2, 0x000a), (4, 0x0007 | (dmic2 as u32) << 4 | (dmic1 as u32) << 3), (1, 0x000a | (spdif2 as u32) << 14)];
        for (list, end) in [(&errata[..], 0), (&coefs[..], 1)] {
            self.verb(cad, 0x11, SET_PROC_STATE | 1);
            for &(idx, v) in list {
                self.verb(cad, 0x11, SET_COEF_INDEX | idx);
                self.verb(cad, 0x11, SET_COEF | v);
            }
            self.verb(cad, 0x11, SET_PROC_STATE | end);
        }
        if subsystem >> 16 == 0x106b {
            // GPIO 3 がスピーカー、1 がヘッドホン (iMac 12,1、12,2、14,1 は 2)
            let gpio = if matches!(subsystem & 0xffff, 0x0600 | 0x0900 | 0x2000) { 0x0c } else { 0x0a };
            [SET_GPIO_MASK, SET_GPIO_DIRECTION, SET_GPIO_DATA].iter().for_each(|v| _ = self.verb(cad, afg, v | gpio));
        }
    }

    /// Master の音量とミュートを、道ごとのところに書く
    fn apply_volume(&mut self, i: usize) {
        let c = &self.codecs[i];
        let cad = c.cad;
        let mut todo = Vec::new();
        for a in c.volume.iter().chain(c.mutes.iter().filter(|m| !c.volume.contains(m))) {
            for (ch, side) in [(0, 0x2000), (1, 0x1000)] {
                let gain = match c.volume.first() {
                    Some(first) if c.volume.contains(a) => {
                        // はじめのところの目盛りを dB にして、それぞれの目盛りに
                        let db = (c.level[ch] as i32 - first.zero()) * first.size();
                        (a.zero() + db / a.size()).clamp(0, a.steps() as i32) as u32
                    }
                    _ => a.caps & 0x7f,
                };
                let mute = if c.on[ch] || !a.can_mute() { 0 } else { 0x80 };
                todo.push((a.nid, SET_AMP | if a.out { 0x8000 } else { 0x4000 } | side | (a.idx as u32) << 8 | mute | gain));
            }
        }
        for (nid, v) in todo {
            self.verb(cad, nid, v);
        }
    }

    fn sd(&self, k: usize) -> usize {
        self.base + 0x80 + 0x20 * (self.iss + k)
    }

    /// カーネルでかける音量 (左右。UNITY で 1 倍)
    fn gains(&self) -> [i64; 2] {
        let c = &self.codecs[0];
        [0, 1].map(|ch| if c.on[ch] { gain(c.level[ch]) } else { 0 })
    }
}

// 出口の種類
const DEV_LINE: u32 = 0;
const DEV_SPEAKER: u32 = 1;
const DEV_HP: u32 = 2;

impl Codec {
    fn widget(&self, nid: u8) -> &Widget {
        self.widgets.iter().find(|w| w.nid == nid).expect("a widget of this codec")
    }

    /// at から DAC までの道をみな (深さ 8 まで)
    fn search(&self, at: u8, path: &mut Path, found: &mut Vec<Path>) {
        let Some(w) = self.widgets.iter().find(|w| w.nid == at) else { return };
        for (i, &next) in w.conns.iter().enumerate() {
            let Some(n) = self.widgets.iter().find(|w| w.nid == next) else { continue };
            if path.iter().any(|p| p.0 == next) || path.len() >= 8 {
                continue;
            }
            path.last_mut().unwrap().1 = i as u8;
            path.push((next, 0));
            match n.kind() {
                T_DAC if n.caps & W_DIGITAL == 0 => found.push(path.clone()),
                T_MIXER | T_SELECTOR => self.search(next, path, found),
                _ => {}
            }
            path.pop();
        }
    }

    /// 使う出口と、その道を決める (Linux の snd_hda_parse_pin_defcfg と parse_output_paths)
    fn parse(&mut self) {
        let pins: Vec<&Widget> = self.widgets.iter().filter(|w| w.kind() == T_PIN && w.pincap & PIN_OUT != 0).collect();
        // つないでいない出口 (Configuration Default の上の 2 ビットが 01) は使わない
        let real = |w: &&&Widget| w.config >> 30 != 1;
        let mut cvts = self.widgets.iter().filter(|w| w.kind() == T_DAC && w.caps & W_DIGITAL != 0).map(|w| w.nid);
        let mut hdmi = Vec::new();
        for p in pins.iter().filter(|w| w.caps & W_DIGITAL != 0 && w.pincap & (PIN_HDMI | PIN_DP) != 0).filter(real) {
            if let Some(cvt) = cvts.next() {
                hdmi.push((p.nid, cvt));
            }
        }
        // ライン (組のなかで sequence のいちばん小さいもの: 前の左右)、ヘッドホン、スピーカー
        let analog = |d: u32| {
            let mut v: Vec<&Widget> = pins.iter().filter(real).filter(|w| w.caps & W_DIGITAL == 0 && w.device() == d).copied().collect();
            v.sort_by_key(|w| w.config & 0xff);
            v
        };
        let mut want: Vec<u8> = analog(DEV_LINE).iter().take(1).map(|w| w.nid).collect();
        want.extend(analog(DEV_HP).iter().map(|w| w.nid));
        want.extend(analog(DEV_SPEAKER).iter().take(1).map(|w| w.nid));
        let mut paths: Vec<Path> = Vec::new();
        for pin in want {
            let mut found = Vec::new();
            self.search(pin, &mut alloc::vec![(pin, 0)], &mut found);
            found.sort_by_key(|p| p.len());
            // まだ使っていない DAC を先に
            let used = |p: &Path| paths.iter().any(|q| q.last() == p.last());
            let best = found.iter().position(|p| !used(p)).unwrap_or(0);
            if !found.is_empty() {
                paths.push(found.swap_remove(best));
            }
        }
        // 音量は DAC に近いほうから、ミュートは出口に近いほうから
        let (mut volume, mut mutes): (Vec<Amp>, Vec<Amp>) = (Vec::new(), Vec::new());
        for path in &paths {
            let amps: Vec<Amp> = path
                .iter()
                .flat_map(|&(nid, idx)| {
                    let w = self.widget(nid);
                    let o = (w.caps & W_AMP_OUT != 0).then_some(Amp { nid, out: true, idx: 0, caps: w.amp_out });
                    let i = (w.caps & W_AMP_IN != 0 && matches!(w.kind(), T_MIXER | T_SELECTOR)).then_some(Amp { nid, out: false, idx, caps: w.amp_in });
                    o.into_iter().chain(i)
                })
                .collect();
            if let Some(a) = amps.iter().rev().find(|a| a.steps() > 0).filter(|a| !volume.contains(a)) {
                volume.push(*a);
            }
            if let Some(a) = amps.iter().find(|a| a.can_mute()).filter(|a| !mutes.contains(a)) {
                mutes.push(*a);
            }
        }
        // はじめは 0 dB より 20 dB 小さく (ヘッドホンでいきなり大きく鳴らないように)
        if let Some(a) = volume.first() {
            self.level = [(a.zero() - 80 / a.size()).max(0) as i64; 2];
        }
        (self.paths, self.volume, self.mutes, self.hdmi) = (paths, volume, mutes, hdmi);
    }

    fn dacs(&self) -> Vec<u8> {
        let mut v: Vec<u8> = self.paths.iter().map(|p| p.last().unwrap().0).collect();
        v.dedup();
        v
    }

    /// codec の名前 (Linux の codecs の表の、よくあるもの)
    fn name(&self) -> String {
        let (v, d) = (self.vendor >> 16, self.vendor & 0xffff);
        match v {
            0x10ec => match d {
                0x1168 => "Realtek ALC1220".into(),
                0x0b00 => "Realtek ALCS1200A".into(),
                0x0899 | 0x0900 => "Realtek ALC898".into(),
                _ => format!("Realtek ALC{:x}", d),
            },
            0x10de => format!("Nvidia GPU {:02x} HDMI/DP", d & 0xff),
            0x1002 => "ATI R6xx HDMI".into(),
            0x8086 => "Intel HDMI".into(),
            0x1af4 => format!("QEMU HDA {:#06x}", d),
            _ => format!("Generic {:08x}", self.vendor),
        }
    }

    /// 装置 0 の名前 (Linux の "ALC897 Analog")
    fn analog_name(&self) -> String {
        format!("{} Analog", self.name().rsplit(' ').next().unwrap_or("HDA"))
    }
}

/// モニタが鳴らせる形 (ELD: Linux の hda_eld.c)
struct Eld {
    name: String,
    dp: bool,
    /// LPCM のレート (RATES のビット) と、20 か 24 ビットが鳴るか
    rates: u32,
    wide: bool,
}

/// 出口 pin の ELD (何もつながっていないか、音を鳴らせないモニタなら None)
fn read_eld(c: &mut Ctl, cad: u8, pin: u8) -> Option<(Eld, Vec<u8>)> {
    let sense = c.sense(cad, pin);
    if sense >> 30 != 3 {
        return None;
    }
    let n = c.verb(cad, pin, GET_DIP_SIZE | 8) & 0xff;
    let mut b = Vec::new();
    for i in 0..n {
        let v = c.verb(cad, pin, GET_ELD | i);
        if v >> 31 == 0 {
            return None;
        }
        b.push(v as u8);
    }
    if b.len() < 20 {
        return None;
    }
    let (mnl, sads) = ((b[4] & 0x1f) as usize, (b[5] >> 4) as usize);
    let name = String::from_utf8_lossy(b.get(20..20 + mnl)?).trim_end_matches(['\0', ' ', '\n']).into();
    // どのモニタも 32、44.1、48 kHz の 16 ビットは鳴る (CEA-861 の basic audio)
    let mut e = Eld { name, dp: b[5] >> 2 & 3 == 1, rates: 1 << 4 | 1 << 5 | 1 << 6, wide: false };
    for s in b.get(20 + mnl..20 + mnl + sads * 3)?.chunks(3).filter(|s| s[0] >> 3 & 15 == 1) {
        e.rates |= ((s[1] & 0x7f) as u32) << 4;
        e.wide |= s[2] & 6 != 0;
    }
    Some((e, b))
}

// ---- カーネルでかける音量 ----

/// 目盛り: 0 から SOFT_MAX、1 つで 0.2 dB、SOFT_MAX が 0 dB (alsa-lib の softvol のはじめの形と同じ)。0 は無音
const SOFT_MAX: i64 = 255;
const SOFT_STEP: u32 = 20;
const UNITY: i64 = 1 << 31;
/// 装置の読むところより、これだけ先まで写しておく (ms)。tick (10 ms) ごとに写しなおすので、あとから足された音 (dmix) も入る。
/// cpu0 がカーネルの中で長く働くと tick は遅れる (VM では 130 ms あいた) ので、それより長く
const SOFT_AHEAD: u32 = 400;

fn gain(level: i64) -> i64 {
    if level <= 0 {
        return 0;
    }
    // 10^(-0.2/20) の 2^32 倍を、1 つ下げるごとに
    (level..SOFT_MAX).fold(UNITY, |g, _| (g * 4_197_201_904) >> 32)
}

/// from を、音量をかけて to に (S16 か S32。左のサンプルから。1 チャンネルなら左の音量)
fn scale(from: *const u8, to: *mut u8, bytes: usize, wide: bool, channels: usize, g: [i64; 2]) {
    let g = if channels == 1 { [g[0]; 2] } else { g };
    let put = |x: i64, i: usize| (x * g[i & 1] + (1 << 30)) >> 31;
    unsafe {
        if g == [UNITY; 2] {
            core::ptr::copy_nonoverlapping(from, to, bytes);
        } else if wide {
            let (from, to) = (from as *const i32, to as *mut i32);
            (0..bytes / 4).for_each(|i| to.add(i).write(put(from.add(i).read() as i64, i) as i32));
        } else {
            let (from, to) = (from as *const i16, to as *mut i16);
            (0..bytes / 2).for_each(|i| to.add(i).write(put(from.add(i).read() as i64, i) as i16));
        }
    }
}

// ---- 再生の口 (sound.rs の Output) ----

struct Out {
    ctl: usize,
    codec: usize,
    /// HDMI なら hdmi の番号。None はふつうの出口
    hdmi: Option<usize>,
    dev: u32,
    bdl: *mut u8,
    stream: Option<usize>,
    cfg: Option<Config>,
    entries: usize,
    bytes: u32,
    period: u32,
    /// 前に見た位置と、装置が先に読んでいる分 (バイト)
    last: u32,
    ahead: u32,
    /// カーネルで音量をかけるとき: リングバッファと、装置が読む写し
    ring: Vec<*mut u8>,
    copy: Vec<*mut u8>,
    /// 前に写した時刻と、鳴っているあいだにいちばん長くあいた間 (ns)
    copied: u64,
    gap: u64,
}

impl Out {
    /// 装置が読むところから先を、音量をかけて写す
    fn refresh(&mut self) {
        let (Some(cfg), false) = (self.cfg, self.copy.is_empty()) else { return };
        let (g, frame) = (self.ctl().gains(), cfg.frame_bytes as u32);
        let mut left = (cfg.rate * SOFT_AHEAD / 1000 * frame + self.ahead).min(self.bytes);
        let mut at = self.last;
        while left > 0 {
            let (page, off) = (at as usize / PGSIZE, at as usize % PGSIZE);
            let n = left.min((PGSIZE - off) as u32).min(self.bytes - at);
            unsafe { scale(self.ring[page].add(off), self.copy[page].add(off), n as usize, cfg.format == sound::S32_LE, cfg.channels as usize, g) };
            (at, left) = ((at + n) % self.bytes, left - n);
        }
        crate::arch::cpu::wmb();
        let now = crate::timer::uptime_ns();
        if self.copied != 0 {
            self.gap = self.gap.max(now - self.copied);
            self.copied = now;
        }
    }

    fn drop_copy(&mut self) {
        self.ring = Vec::new();
        core::mem::take(&mut self.copy).into_iter().for_each(kalloc::put);
    }

    fn ctl(&self) -> &'static mut Ctl {
        &mut ctls()[self.ctl]
    }

    fn sd(&self) -> Option<usize> {
        self.stream.map(|k| self.ctl().sd(k))
    }

    fn format(c: &Config) -> Option<u16> {
        let rate = RATES.iter().find(|r| r.0 == c.rate)?.1;
        let bits = match c.msbits {
            16 => 0x10,
            20 => 0x20,
            24 => 0x30,
            32 => 0x40,
            _ => return None,
        };
        Some(rate | bits | (c.channels as u16 - 1))
    }

    /// 変換器にストリームの番号と形を教える (Linux の snd_hda_codec_setup_stream)
    fn connect(&self, tag: u32, format: u16) {
        let c = self.ctl();
        let cad = c.codecs[self.codec].cad;
        match self.hdmi {
            None => {
                for d in c.codecs[self.codec].dacs() {
                    c.verb(cad, d, SET_STREAM | tag << 4);
                    c.verb(cad, d, SET_FORMAT | format as u32);
                }
                // QEMU の codec は、形が変わると音量を忘れる
                c.apply_volume(self.codec);
            }
            Some(k) => {
                let hdmi = c.codecs[self.codec].hdmi.clone();
                // どの出口にも、自分の変換器を選びなおす: 画面の設定が変わると忘れることがあり、使っていない出口が同じ変換器を
                // 選んだままだと、鳴らす出口の音を取ってしまう (Linux の nvhdmi_not_share_assigned_cvt)
                for &(pin, cvt) in &hdmi {
                    c.select(cad, self.codec, pin, cvt);
                }
                let (pin, cvt) = hdmi[k];
                if c.codecs[self.codec].widget(pin).caps & W_AMP_OUT != 0 {
                    c.verb(cad, pin, SET_AMP | 0xb000);
                }
                c.verb(cad, cvt, SET_CHAN_COUNT | 1);
                for slot in 0..8 {
                    let ch = if slot < 2 { slot } else { 15 };
                    c.verb(cad, pin, SET_CHAN_SLOT | ch << 4 | slot);
                }
                self.infoframe(pin);
                c.verb(cad, pin, SET_PIN_CTL | 0x40);
                // SPDIF の印: 送る (DigEn)、コピーしてよい音 (著作権のビット)
                c.verb(cad, cvt, SET_DIGI_1 | 0x11);
                c.verb(cad, cvt, SET_STREAM | tag << 4);
                c.verb(cad, cvt, SET_FORMAT | format as u32);
            }
        }
    }

    /// 音の infoframe: 2 チャンネル、左右 (Linux の hdmi_pin_setup_infoframe)
    fn infoframe(&self, pin: u8) {
        let c = self.ctl();
        let cad = c.codecs[self.codec].cad;
        let dp = read_eld(c, cad, pin).is_some_and(|e| e.0.dp);
        // 型、版、長さ、合計、チャンネルの数 - 1、... (9 バイト)。NVIDIA の DP は、中身は DP で、並びは HDMI
        let nvidia = c.codecs[self.codec].vendor >> 16 == 0x10de;
        let mut f: [u8; 9] = match dp {
            false => [0x84, 0x01, 0x0a, 0, 1, 0, 0, 0, 0],
            true if nvidia => [0x84, 0x1b, 0x11 << 2, 0, 1, 0, 0, 0, 0],
            true => [0x84, 0x1b, 0x11 << 2, 1, 0, 0, 0, 0, 0],
        };
        if !dp || nvidia {
            f[3] = 0u8.wrapping_sub(f.iter().fold(0u8, |a, b| a.wrapping_add(*b)));
        }
        c.verb(cad, pin, SET_DIP_INDEX);
        c.verb(cad, pin, SET_DIP_XMIT);
        c.verb(cad, pin, SET_DIP_INDEX);
        for b in f {
            c.verb(cad, pin, SET_DIP_DATA | b as u32);
        }
        c.verb(cad, pin, SET_DIP_INDEX);
        c.verb(cad, pin, SET_DIP_XMIT | 0xc0);
    }
}

impl sound::Output for Out {
    fn caps(&mut self) -> Caps {
        let c = self.ctl();
        let codec = &c.codecs[self.codec];
        let pcm = |nids: &[u8]| nids.iter().fold(!0u32, |m, &n| m & codec.widget(n).pcm);
        let mut v = match self.hdmi {
            None => pcm(&codec.dacs()),
            Some(k) => {
                let (cad, (pin, cvt)) = (codec.cad, codec.hdmi[k]);
                let mut v = pcm(&[cvt]);
                if let Some((e, _)) = read_eld(c, cad, pin) {
                    v &= !0x7ff | e.rates;
                    if !e.wide {
                        v &= !(7 << 18);
                    }
                }
                v
            }
        };
        // 何も言わない codec は、いちばんふつうの形
        if v & 0x7ff == 0 || v >> 17 & 15 == 0 {
            v = 1 << 6 | 1 << 17;
        }
        let msbits = [(20, 32), (19, 24), (18, 20)].iter().find(|b| v & 1 << b.0 != 0).map_or(16, |b| b.1);
        Caps {
            formats: (v >> 17 & 1) << sound::S16_LE | ((msbits > 16) as u32) << sound::S32_LE,
            rates: RATES.iter().enumerate().filter(|(i, _)| v & 1 << i != 0).map(|(_, r)| r.0).collect(),
            channels: (if self.hdmi.is_some() { 2 } else { 1 }, 2),
            msbits,
            max_buffer: MAX_BUFFER,
            min_period: 128,
            periods: (2, MAX_PERIODS),
            min_period_us: 0,
            // BDL の 1 つは 128 バイトの倍数から始まる
            step: 128,
            whole: true,
        }
    }

    fn setup(&mut self, cfg: &Config, pages: &[*mut u8]) -> Result<(), i64> {
        Self::format(cfg).ok_or_else(|| crate::why::inval())?;
        let c = self.ctl();
        let k = c.streams.iter().position(|s| s.is_none()).ok_or(-EBUSY)?;
        if self.bdl.is_null() {
            self.bdl = if c.wide { kalloc::alloc() } else { kalloc::alloc_low() }.ok_or(-ENOMEM)?;
        }
        (self.bytes, self.period) = (cfg.buffer as u32 * cfg.frame_bytes as u32, cfg.period as u32 * cfg.frame_bytes as u32);
        if c.soft {
            for _ in pages {
                let Some(pg) = (if c.wide { kalloc::alloc() } else { kalloc::alloc_low() }) else {
                    self.drop_copy();
                    return Err(-ENOMEM);
                };
                self.copy.push(pg);
            }
            self.ring = pages.to_vec();
        }
        let pages = if c.soft { self.copy.clone() } else { pages.to_vec() };
        // BDL: ページごと、周期ごとに切って、周期の終わりに割り込みの印 (IOC)
        let mut n = 0;
        let mut at = 0u32;
        while at < self.bytes {
            let (page, off) = (at as usize / PGSIZE, at as usize % PGSIZE);
            let len = (PGSIZE - off).min((self.period - at % self.period) as usize);
            if n == BDL_MAX {
                self.drop_copy();
                return Err(crate::why::inval());
            }
            let e = unsafe { (self.bdl as *mut [u32; 4]).add(n) };
            let pa = v2p(pages[page] as usize) as u64 + off as u64;
            at += len as u32;
            let last = at.is_multiple_of(self.period) as u32;
            unsafe { e.write_volatile([pa as u32, (pa >> 32) as u32, len as u32, last]) };
            n += 1;
        }
        self.entries = n;
        c.streams[k] = Some((c.card, self.dev));
        (self.stream, self.cfg) = (Some(k), Some(*cfg));
        Ok(())
    }

    fn free(&mut self) {
        let c = self.ctl();
        let codec = &c.codecs[self.codec];
        let (cad, nids) = (codec.cad, self.hdmi.map_or_else(|| codec.dacs(), |k| alloc::vec![codec.hdmi[k].1]));
        for n in nids {
            c.verb(cad, n, SET_STREAM);
        }
        // NVIDIA は、鳴らしていない出口を閉じておく (Linux の dyn_pin_out)
        if let Some(k) = self.hdmi.filter(|_| c.codecs[self.codec].vendor >> 16 == 0x10de) {
            let pin = c.codecs[self.codec].hdmi[k].0;
            c.verb(cad, pin, SET_PIN_CTL);
        }
        if let (Some(sd), Some(k)) = (self.sd(), self.stream) {
            w32(sd + SD_BDLPL, 0);
            w32(sd + SD_BDLPU, 0);
            w8(sd + SD_CTL, 0);
            c.streams[k] = None;
        }
        (self.stream, self.cfg) = (None, None);
        self.drop_copy();
    }

    /// ストリームをはじめから (Linux の snd_hdac_stream_reset と snd_hdac_stream_setup)
    fn prepare(&mut self) -> Result<(), i64> {
        let (Some(sd), Some(k), Some(cfg)) = (self.sd(), self.stream, self.cfg) else { return Err(-EIO) };
        let format = Self::format(&cfg).ok_or(-EIO)?;
        w8(sd + SD_CTL, SD_RESET as u8);
        wait(3, || r8(sd + SD_CTL) & SD_RESET as u8 != 0);
        w8(sd + SD_CTL, 0);
        wait(3, || r8(sd + SD_CTL) & SD_RESET as u8 == 0);
        let tag = (self.ctl().iss + k + 1) as u32;
        let pa = v2p(self.bdl as usize) as u64;
        w8(sd + SD_CTL + 2, (tag << 4) as u8);
        w32(sd + SD_CBL, self.bytes);
        w16(sd + SD_FORMAT, format);
        w16(sd + SD_LVI, self.entries as u16 - 1);
        w32(sd + SD_BDLPL, pa as u32);
        w32(sd + SD_BDLPU, (pa >> 32) as u32);
        w8(sd + SD_STS, SD_INTS as u8);
        wait(1, || r16(sd + SD_FIFOSIZE) != 0);
        // LPIB は線に出したところで、装置はその先 (FIFO) まで読んでいる。周期の割り込みは読み終わったときなので、そのぶん遅れて見える
        self.ahead = (r16(sd + SD_FIFOSIZE) as u32 + 64 * cfg.frame_bytes as u32).min(self.period / 2);
        (self.last, self.copied, self.gap) = (0, 0, 0);
        self.connect(tag, format);
        if self.ctl().bad > 0 { Err(-EIO) } else { Ok(()) }
    }

    fn start(&mut self) -> Result<(), i64> {
        let (Some(sd), Some(k)) = (self.sd(), self.stream) else { return Err(-EIO) };
        let c = self.ctl();
        crate::arch::cpu::wmb();
        w32(c.base + INTCTL, r32(c.base + INTCTL) | INT_GLOBAL | 1 << (c.iss + k));
        w8(sd + SD_CTL, (SD_RUN | SD_INTS) as u8);
        self.copied = crate::timer::uptime_ns();
        Ok(())
    }

    fn stop(&mut self) {
        let (Some(sd), Some(k)) = (self.sd(), self.stream) else { return };
        self.copied = 0;
        let c = self.ctl();
        w8(sd + SD_CTL, 0);
        wait(3, || r8(sd + SD_CTL) & SD_RUN as u8 == 0);
        w8(sd + SD_STS, SD_INTS as u8);
        w32(c.base + INTCTL, r32(c.base + INTCTL) & !(1 << (c.iss + k)));
    }

    fn played(&mut self, irq: bool) -> u64 {
        let (Some(sd), Some(cfg)) = (self.sd(), self.cfg) else { return 0 };
        let frame = cfg.frame_bytes as u32;
        let mut pos = r32(sd + SD_LPIB) % self.bytes / frame * frame;
        let left = self.period - pos % self.period;
        if irq && left <= self.ahead {
            pos = (pos + left) % self.bytes;
        }
        let n = (pos + self.bytes - self.last) % self.bytes;
        // 割り込みで先に進めた分だけ、LPIB がまだうしろにいる
        if n >= self.bytes - self.ahead {
            return 0;
        }
        self.last = pos;
        (n / frame) as u64
    }

    /// 書かれたか、鳴ったところが進んだ
    fn push(&mut self, _end: u64) {
        self.refresh();
    }

    fn rewinds(&self) -> bool {
        true
    }

    fn debug(&mut self) -> String {
        let Some(sd) = self.sd() else { return String::new() };
        let soft = if self.copy.is_empty() { String::new() } else { format!("volume      : {:?} / {} (the longest wait {} us)\n", self.ctl().gains(), UNITY, self.gap / 1000) };
        soft + &format!("stream      : {} (ctl {:#x} sts {:#x} lpib {} cbl {} fifo {} format {:#x})\n", self.stream.unwrap_or(0), r32(sd + SD_CTL) & 0xffffff, r8(sd + SD_STS), r32(sd + SD_LPIB), self.bytes, r16(sd + SD_FIFOSIZE), r16(sd + SD_FORMAT))
    }
}

// ---- 割り込み ----

/// 周期の終わったストリームを sound.rs に知らせる
fn service() {
    for i in 0..ctls().len() {
        let c = &ctls()[i];
        let sts = r32(c.base + INTSTS);
        if sts == !0 {
            continue;
        }
        for k in 0..c.streams.len() {
            let c = &ctls()[i];
            let Some((card, dev)) = c.streams[k] else { continue };
            let sd = c.sd(k);
            let s = r8(sd + SD_STS) & SD_INTS as u8;
            if s != 0 {
                w8(sd + SD_STS, s);
                if s & STS_DONE != 0 {
                    sound::elapsed(card, dev);
                }
            }
        }
    }
}

/// tick ごと (10 ms): 割り込みの来ない機械でも、周期の終わりより少し早く来る機械でも遅れないように、動いているものの位置を見る
fn poll() {
    for i in 0..ctls().len() {
        for k in 0..ctls()[i].streams.len() {
            if let Some((card, dev)) = ctls()[i].streams[k] {
                sound::check(card, dev);
            }
        }
    }
}

// ---- 起こす ----

/// 装置 i のコントローラを起こして、codec を読む
fn probe(i: usize) -> Option<Ctl> {
    let d = &crate::pci::devs()[i];
    let name = d.name();
    crate::pci::power_on(i);
    let Some(base) = crate::pci::bar_va(i, 0, 0, d.res[0].size().min(0x4000) as usize) else {
        println!("hda {}: BAR 0 not assigned", name);
        return None;
    };
    crate::pci::enable(i);
    // 装置の DMA に CPU のキャッシュを見せる (Linux の azx_init_pci)
    d.always_snoop();
    match d.vendor {
        0x1002 | 0x1022 => d.config_out(0x42, 1, d.config_in(0x42, 1) & !7 | 2),
        0x10de => {
            d.config_out(0x4e, 1, d.config_in(0x4e, 1) | 0x0f);
            d.config_out(0x4d, 1, d.config_in(0x4d, 1) | 1);
            d.config_out(0x4c, 1, d.config_in(0x4c, 1) | 1);
        }
        // TCSEL: 優先の番号を 0 に
        0x8086 => d.config_out(0x44, 1, d.config_in(0x44, 1) & !7),
        _ => {}
    }
    let gcap = r16(base + GCAP) as usize;
    let rings = if gcap & 1 != 0 { kalloc::alloc() } else { kalloc::alloc_low() }?;
    let (iss, oss) = (gcap >> 8 & 15, gcap >> 12 & 15);
    let mut c = Ctl { pci: i, base, irq: None, iss, streams: alloc::vec![None; oss], ring: rings, size: 256, rp: 0, bad: 0, again: 0, wide: gcap & 1 != 0, codecs: Vec::new(), card: 0, soft: false };
    let found = c.reset();
    for cad in (0..15).filter(|n| found.unwrap_or(0) >> n & 1 != 0) {
        c.bad = 0;
        if let Some(codec) = c.read_codec(cad) {
            println!("hda {}: codec {}: {} ({:08x}), {} outputs, {} HDMI/DP", name, cad, codec.name(), codec.vendor, codec.paths.len(), codec.hdmi.len());
            c.codecs.push(codec);
            let k = c.codecs.len() - 1;
            c.open_realtek(k);
            c.open_cirrus(k);
            c.open_paths(k);
            c.open_hdmi(k);
        }
    }
    c.bad = 0;
    if c.codecs.is_empty() {
        println!("hda {}: no codec (gcap {:#x}, state {:?})", name, gcap, found);
        w32(base + GCTL, 0);
        kalloc::put(rings);
        return None;
    }
    // Linux は NVIDIA の音に MSI を使わない (AZX_DCAPS_NO_MSI: チップセットの音の古い不具合から)。aios は NVIDIA も MSI を先に
    // (本物の GPU の音は、これで鳴る)。どちらもないと 10 ms ごとの poll だけになり、ためるものの短いゲームの音が間に合わない
    c.irq = crate::pci::msi(i).or_else(|| crate::pci::intx(i));
    crate::pci::bind(i, "snd_hda_intel");
    Some(c)
}

/// カードと口を置く
fn register(k: usize) {
    let c = &mut *ctls()[k];
    let d = &crate::pci::devs()[c.pci];
    let (id, short) = match d.vendor {
        0x10de => ("NVidia", "HDA NVidia"),
        0x8086 => ("Intel", "HDA Intel"),
        _ => ("Generic", "HD-Audio Generic"),
    };
    let long = format!("{} at {:#x} irq {}", short, d.res[0].start, c.irq.unwrap_or(0));
    let codec = &c.codecs[0];
    let parts = format!("HDA:{:08x},{:08x},{:08x}", codec.vendor, codec.subsystem, codec.rev);
    let card = sound::add_card(id, "HDA-Intel", short.into(), long, codec.name(), parts);
    c.card = card;
    // 32 ビットの番地しか出せないものも、下のページへ写す (そのときは音量もカーネルで)
    if !c.wide {
        for i in 0..c.codecs.len() {
            let x = &mut c.codecs[i];
            let v = core::mem::take(&mut x.volume);
            v.into_iter().for_each(|a| if !x.mutes.contains(&a) { x.mutes.push(a) });
            c.apply_volume(i);
        }
    }
    c.soft = c.codecs.iter().all(|x| x.volume.is_empty());
    if c.soft {
        c.codecs[0].level = [SOFT_MAX; 2];
        let arg = (k as u64) << 16;
        crate::sndctl::add_volume(card, "Master Playback Volume", 2, SOFT_MAX, -(SOFT_MAX as i32) * SOFT_STEP as i32, SOFT_STEP, level_get, level_put, arg);
        crate::sndctl::add_bool(card, crate::sndctl::IFACE_MIXER, 0, "Master Playback Switch", 2, switch_get, Some(switch_put), arg);
    }
    let (mut analog, mut hdmi) = (0, 0);
    for i in 0..c.codecs.len() {
        let x = &c.codecs[i];
        if let Some(card) = sound::card(card) {
            card.codecs.push((x.cad as u32, codec_text));
        }
        let out = |hdmi, dev| Box::new(Out { ctl: k, codec: i, hdmi, dev, bdl: core::ptr::null_mut(), stream: None, cfg: None, entries: 0, bytes: 1, period: 1, last: 0, ahead: 0, ring: Vec::new(), copy: Vec::new(), copied: 0, gap: 0 });
        let arg = (k as u64) << 16 | (i as u64) << 8;
        if !x.paths.is_empty() {
            // 2 つめの codec のふつうの出口は 2 から (1 は Linux の SPDIF)
            let dev = if analog == 0 { 0 } else { analog + 1 };
            analog += 1;
            sound::add_pcm(card, dev, &x.analog_name(), &x.analog_name(), out(None, dev));
            if let Some(a) = x.volume.first() {
                crate::sndctl::add_volume(card, "Master Playback Volume", 2, a.steps() as i64, -a.zero() * a.size() * 25, a.size() as u32 * 25, level_get, level_put, arg);
            }
            if !x.mutes.is_empty() && !c.soft {
                crate::sndctl::add_bool(card, crate::sndctl::IFACE_MIXER, 0, "Master Playback Switch", 2, switch_get, Some(switch_put), arg);
            }
            for p in &x.paths {
                let w = x.widget(p[0].0);
                if w.pincap & PIN_SENSE != 0 && w.config >> 8 & 1 == 0 {
                    crate::sndctl::add_bool(card, crate::sndctl::IFACE_CARD, 0, &jack_name(w), 1, jack_get, None, arg | w.nid as u64);
                }
            }
        }
        for (n, &(pin, _)) in x.hdmi.iter().enumerate() {
            // Linux の get_hdmi_pcm_dev: 3、7、8、9、10 ...
            let dev = if hdmi == 0 { 3 } else { 6 + hdmi };
            let name = format!("HDMI {}", hdmi);
            hdmi += 1;
            sound::add_pcm(card, dev, &name, &name, out(Some(n), dev));
            crate::sndctl::add_bool(card, crate::sndctl::IFACE_CARD, 0, &format!("HDMI/DP,pcm={} Jack", dev), 1, jack_get, None, arg | pin as u64);
            crate::sndctl::add_bytes(card, crate::sndctl::IFACE_PCM, dev, "ELD", eld_get, arg | pin as u64);
        }
    }
}

fn jack_name(w: &Widget) -> String {
    // 場所 (Configuration Default の location): 1 はうしろ、2 は前
    let front = w.config >> 24 & 0x3f == 2;
    match w.device() {
        DEV_HP if front => "Front Headphone Jack".into(),
        DEV_HP => "Headphone Jack".into(),
        DEV_SPEAKER => "Speaker Jack".into(),
        _ => "Line Out Jack".into(),
    }
}

// 部品 (sndctl.rs) の読み書き: 印は コントローラ << 16 | codec << 8 | 出口
fn at(arg: u64) -> (&'static mut Ctl, usize) {
    (&mut ctls()[(arg >> 16) as usize], (arg >> 8 & 0xff) as usize)
}

fn level_get(arg: u64) -> [i64; 2] {
    let (c, i) = at(arg);
    c.codecs[i].level
}

fn level_put(arg: u64, v: [i64; 2]) -> bool {
    let (c, i) = at(arg);
    let changed = core::mem::replace(&mut c.codecs[i].level, v) != v;
    c.apply_volume(i);
    changed
}

fn switch_get(arg: u64) -> [i64; 2] {
    let (c, i) = at(arg);
    c.codecs[i].on.map(|b| b as i64)
}

fn switch_put(arg: u64, v: [i64; 2]) -> bool {
    let (c, i) = at(arg);
    let v = v.map(|x| x != 0);
    let changed = core::mem::replace(&mut c.codecs[i].on, v) != v;
    c.apply_volume(i);
    changed
}

/// ジャックに何かささっているか
fn jack_get(arg: u64) -> [i64; 2] {
    let (c, i) = at(arg);
    let cad = c.codecs[i].cad;
    [(c.sense(cad, arg as u8) >> 31) as i64, 0]
}

/// モニタの ELD (なければ空)
fn eld_get(arg: u64) -> Vec<u8> {
    let (c, i) = at(arg);
    let cad = c.codecs[i].cad;
    read_eld(c, cad, arg as u8).map_or(Vec::new(), |e| e.1)
}

/// モジュール snd_hda_intel: コントローラをみな起こす。鳴らせるものがひとつでもあれば true
pub fn init() -> bool {
    let found: Vec<usize> = crate::pci::devs().iter().enumerate().filter(|(_, d)| d.class >> 8 == 0x0403).map(|(i, _)| i).collect();
    let mut all: Vec<Ctl> = found.into_iter().filter_map(probe).collect();
    // ふつうの出口のあるものを先に
    all.sort_by_key(|c| c.codecs.iter().all(|x| x.paths.is_empty()));
    let mut irqs = BTreeSet::new();
    for c in all {
        let irq = c.irq;
        ctls().push(Box::new(c));
        register(ctls().len() - 1);
        if let Some(irq) = irq.filter(|&n| irqs.insert(n)) {
            crate::irqact::request(irq, |_| service());
        }
    }
    if !ctls().is_empty() {
        crate::timer::every(1, poll);
    }
    !ctls().is_empty()
}

// ---- /proc/asound/cardN/codec#M ----

/// codec の部品をみな書く (Linux の sound/hda/common/proc.c と同じ形で、音を出すのに要るところ)
fn codec_text(card: usize, cad: u32) -> String {
    use core::fmt::Write;
    let mut o = String::new();
    let Some(c) = ctls().iter_mut().find(|c| c.card == card).map(|c| &mut **c) else { return o };
    let Some(i) = c.codecs.iter().position(|x| x.cad as u32 == cad) else { return o };
    let x = &c.codecs[i];
    let cad = x.cad;
    let _ = write!(o, "Codec: {}\nAddress: {}\nAFG Function Id: 0x1 (unsol 0)\nVendor Id: 0x{:08x}\nSubsystem Id: 0x{:08x}\nRevision Id: 0x{:x}\n", x.name(), cad, x.vendor, x.subsystem, x.rev);
    for p in &x.paths {
        o.push_str("Output path:");
        o.extend(p.iter().map(|(n, _)| format!(" 0x{:02x}", n)));
        o.push('\n');
    }
    let afg = x.afg;
    let power = c.verb(cad, afg, GET_POWER);
    let _ = writeln!(o, "Power: setting=D{}, actual=D{}", power & 7, power >> 4 & 7);
    let amp = |v: u32| format!("ofs=0x{:02x}, nsteps=0x{:02x}, stepsize=0x{:02x}, mute={}", v & 0x7f, v >> 8 & 0x7f, v >> 16 & 0x7f, v >> 31);
    for k in 0..c.codecs[i].widgets.len() {
        let w = &c.codecs[i].widgets[k];
        let (nid, caps, kind, conns, pincap, config, amps, pcm) = (w.nid, w.caps, w.kind(), w.conns.clone(), w.pincap, w.config, (w.amp_in, w.amp_out), w.pcm);
        let _ = write!(o, "Node 0x{:02x} [{}] wcaps 0x{:x}:", nid, TYPES.get(kind as usize).unwrap_or(&"Vendor Defined Widget"), caps);
        for (bit, name) in [(W_STEREO, "Stereo"), (W_DIGITAL, "Digital"), (W_AMP_IN, "Amp-In"), (W_AMP_OUT, "Amp-Out")] {
            if caps & bit != 0 {
                let _ = write!(o, " {}", name);
            }
        }
        o.push('\n');
        if caps & W_AMP_IN != 0 {
            let _ = write!(o, "  Amp-In caps: {}\n  Amp-In vals: ", amp(amps.0));
            for j in 0..if kind == T_PIN { 1 } else { conns.len().max(1) as u32 } {
                let _ = write!(o, " [0x{:02x} 0x{:02x}]", c.verb(cad, nid, GET_AMP | 0x2000 | j), c.verb(cad, nid, GET_AMP | j));
            }
            o.push('\n');
        }
        if caps & W_AMP_OUT != 0 {
            let _ = writeln!(o, "  Amp-Out caps: {}\n  Amp-Out vals:  [0x{:02x} 0x{:02x}]", amp(amps.1), c.verb(cad, nid, GET_AMP | 0xa000), c.verb(cad, nid, GET_AMP | 0x8000));
        }
        if kind < 2 {
            let conv = c.verb(cad, nid, GET_STREAM);
            let _ = writeln!(o, "  Converter: stream={}, channel={}, format=0x{:04x}", conv >> 4, conv & 15, c.verb(cad, nid, GET_FORMAT));
            let _ = writeln!(o, "  PCM: rates/bits 0x{:08x}, formats 0x{:x}", pcm, c.param(cad, nid, P_STREAM));
        }
        if kind == T_PIN {
            let (conf, dev) = (["Jack", "N/A", "Fixed", "Both"], ["Line Out", "Speaker", "HP Out", "CD", "SPDIF Out", "Digital Out", "Modem Line", "Modem Handset", "Line In", "Aux", "Mic", "Telephony", "SPDIF In", "Digital In", "Reserved", "Other"]);
            let _ = writeln!(o, "  Pincap 0x{:08x}\n  Pin Default 0x{:08x}: [{}] {}\n    DefAssociation = 0x{:x}, Sequence = 0x{:x}", pincap, config, conf[(config >> 30) as usize], dev[(config >> 20 & 15) as usize], config >> 4 & 15, config & 15);
            let _ = write!(o, "  Pin-ctls: 0x{:02x}", c.verb(cad, nid, GET_PIN_CTL));
            if pincap & PIN_EAPD != 0 {
                let _ = write!(o, ", EAPD 0x{:x}", c.verb(cad, nid, GET_EAPD));
            }
            if pincap & PIN_SENSE != 0 {
                let _ = write!(o, ", Sense 0x{:08x}", c.sense(cad, nid));
            }
            let _ = writeln!(o, "{}", if caps & W_UNSOL != 0 { ", unsol" } else { "" });
            if pincap & (PIN_HDMI | PIN_DP) != 0 {
                match read_eld(c, cad, nid) {
                    Some((e, raw)) => {
                        let _ = write!(o, "  ELD: monitor \"{}\", {}, rates 0x{:x}, {}\n   ", e.name, if e.dp { "DisplayPort" } else { "HDMI" }, e.rates, if e.wide { "24 bit" } else { "16 bit" });
                        o.extend(raw.iter().map(|b| format!(" {:02x}", b)));
                        o.push('\n');
                    }
                    None => o.push_str("  ELD: none\n"),
                }
            }
        }
        if caps & W_POWER != 0 {
            let v = c.verb(cad, nid, GET_POWER);
            let _ = writeln!(o, "  Power: setting=D{}, actual=D{}", v & 7, v >> 4 & 7);
        }
        if !conns.is_empty() {
            let sel = if conns.len() > 1 && kind != T_MIXER { c.verb(cad, nid, GET_CONNECT_SEL) as usize } else { usize::MAX };
            let _ = write!(o, "  Connection: {}\n    ", conns.len());
            for (j, n) in conns.iter().enumerate() {
                let _ = write!(o, " 0x{:02x}{}", n, if j == sel { "*" } else { "" });
            }
            o.push('\n');
        }
    }
    o
}
