// キーボードやマウス (virtio-input と、usb.rs の USB の HID) を Linux の evdev と同じ形で見せる
//   /dev/input/eventN (char 13, 64 + N)。読むと struct input_event (24 バイト) が並ぶ
//   ioctl: EVIOCGVERSION, EVIOCGID, EVIOCGNAME, EVIOCGPHYS, EVIOCGUNIQ, EVIOCGPROP, EVIOCGBIT, EVIOCGKEY, EVIOCGLED,
//   EVIOCGSND, EVIOCGSW, EVIOCGABS, EVIOCSABS, EVIOCGREP, EVIOCSREP, EVIOCGEFFECTS, EVIOCGMTSLOTS, EVIOCGRAB,
//   EVIOCREVOKE, EVIOCGMASK, EVIOCSMASK, EVIOCSCLOCKID, EVIOCSFF, EVIOCRMFF
// virtio の装置は 8 バイトのイベント (type, code, value) を eventq に書いてくる。割り込みで受けて、Linux の
// input_event と同じく、変わらないキーや 0 の REL を捨て (input_get_disposition)、SYN_REPORT までをまとめて開いた
// fd ごとの輪に入れ (evdev_events: 輪は Linux の evdev_client。どの fd も同じものを読み、EVIOCGRAB した fd が
// あればそれだけが読む)、読む人と poll している人を起こす。fd に書いたイベントも同じ道を通る (evdev_write と
// input_inject_event)。USB の HID は usb.rs が report を usbhid.rs でイベントにして report で渡す (usbhid.rs が
// 変わったものだけにするので、ここでは捨てない)。USB の装置と、virtio_input の unbind ではなした装置は外す (remove:
// Linux の evdev_disconnect。開いている fd は ENODEV、poll は POLLHUP | POLLERR)。inputN の N は足した順の通し番号
// (Linux の input_no)、eventN の N は空いているいちばん小さい番号 (Linux の input_get_new_minor)。EV_REP のある
// 装置は、押したキーを REP_DELAY のあと REP_PERIOD ごとに value 2 でくり返す (Linux の input_enable_softrepeat と
// input_repeat_key)。EV_FF のある装置 (ゲームのコントローラー) の震え (ff.rs はなく、ここの Ff) は Linux の
// ff-core.c と ff-memless.c: EVIOCSFF で 16 こまで置き、EV_FF を書くと鳴らし (長さと遅れとくり返しはタイマーで)、重なった
// ものは足して、強さが変わったら装置の hook へ
use crate::cell::Bkl;
use crate::memlayout::{v2p, PGSIZE};
use crate::proc;
use crate::virtio::{self, Mmio, Queue, DESC_WRITE};
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

const DEVICE_INPUT: u32 = 18;
/// eventq の大きさ (イベント 1 つが 8 バイト)
const QSIZE: usize = 64;
// virtio-input の config の select
const CFG_ID_NAME: u8 = 0x01;
const CFG_ID_SERIAL: u8 = 0x02;
const CFG_ID_DEVIDS: u8 = 0x03;
const CFG_PROP_BITS: u8 = 0x10;
const CFG_EV_BITS: u8 = 0x11;
const CFG_ABS_INFO: u8 = 0x12;

/// /dev/input/eventN の数の上限 (Linux の EVDEV_MINORS)
const MAX: usize = 32;
/// 足せる装置の数 (外したものも数える。inputN の N: sysfs.rs は u8 で持つ)
const SLOTS: usize = 255;

/// どこから来るか
enum Src {
    Virtio { mmio: Mmio, q: Queue, bufs: *mut u8 },
    Usb(Caps),
}

/// 装置の持ち主に知らせること
pub enum Ask {
    /// はじめて開いた、みな閉じた (Linux の input_dev の open と close)
    Open(bool),
    /// 震えの強いほうと弱いほう (Linux の ff_rumble_effect の 2 つ)
    Rumble(u16, u16),
    /// LED (evdev の番号のビット) をこのように (Linux の input_dev の event の EV_LED)
    Leds(u16),
}

/// 種類ごとのビット (EVIOCGBIT): 0 はどの種類があるか。装置は値で渡すので、ヒープに (カーネルのスタックは 16 KiB)
pub type Bits = alloc::boxed::Box<[Vec<u8>; 0x20]>;

/// virtio でない装置の能力 (Linux の input_dev の id と evbit、keybit などと absinfo)
#[derive(Default)]
pub struct Caps {
    /// bustype, vendor, product, version
    pub id: [u16; 4],
    pub bits: Bits,
    /// 絶対の軸 (番号と、min、max、fuzz、flat)
    pub abs: Vec<(u16, [i32; 4])>,
    /// phys と uniq (バスの装置のないもの: uhid。ほかは sysfs.rs がバスの装置から)
    pub strs: Option<(String, String)>,
    /// 軸のはじめの値 (スティックの真ん中)
    pub rest: Vec<(u16, i32)>,
    /// 持ち主に知らせる (印と、知らせること)
    pub hook: Option<(fn(usize, Ask), usize)>,
}

/// 置いてある震え (Linux の ff_effect と ml_effect_state)
#[derive(Clone, Copy)]
struct Fx {
    /// 置いた fd (Client の id)
    owner: usize,
    typ: u16,
    strong: u32,
    weak: u32,
    /// 長さ (0 は止めるまで) と遅れ (ms)
    length: u64,
    delay: u64,
    /// のこりの回数 (0 は鳴らしていない) と、鳴らす時刻と止める時刻 (起動からの ns)
    count: i32,
    play_at: u64,
    stop_at: u64,
}

impl Fx {
    fn start(&mut self, at: u64) {
        self.play_at = at + self.delay * 1_000_000;
        self.stop_at = self.play_at + self.length * 1_000_000;
    }
}

const FF_EFFECTS: usize = 16;
const FF_RUMBLE: u16 = 0x50;
const FF_PERIODIC: u16 = 0x51;
const FF_GAIN: u16 = 0x60;

/// 装置の震え (Linux の ff_device と ml_device)
struct Ff {
    /// FF_EFFECTS こ
    fx: Vec<Option<Fx>>,
    gain: u32,
    last: (u16, u16),
}

pub struct Input {
    src: Src,
    pub name: String,
    /// 種類ごとのビット (EVIOCGBIT。virtio の config は足すときに読んでおく: 割り込みのたびに読まない)
    cbits: Vec<Vec<u8>>,
    /// 絶対の軸 (番号、min、max、fuzz、flat、resolution: Linux の absinfo)
    abs: Vec<(u16, [i32; 5])>,
    /// 1 つの SYN_REPORT までのイベントの数の見こみ (Linux の hint_events_per_packet)。輪の大きさと、SYN_REPORT が
    /// 来なくてもまとめて渡す数 (max_vals - 2) に
    hint: usize,
    /// 開いた fd ごとの輪 (Linux の evdev の client_list)
    clients: Vec<Client>,
    /// EVIOCGRAB した fd (Client の id)
    grab: Option<usize>,
    /// SYN_REPORT を待っているイベント (Linux の input_dev の vals)
    vals: Vec<(u16, u16, i32)>,
    /// いま押されているキー (Linux の input_dev の key。USB の HID が変わったものだけを出すのにも使う)
    pub keys: Vec<u8>,
    /// LED、SND、SW のいまの様子 (Linux の input_dev の led、snd、sw)
    led: u32,
    snd: u32,
    sw: u32,
    /// EV_REP の REP_DELAY と REP_PERIOD (Linux の input_dev の rep)
    rep: [i32; 2],
    /// くり返しているキーとつぎの時刻 (起動からの ns。Linux の repeat_key と timer)
    repeat: Option<(u16, u64)>,
    /// 絶対の軸のいまの値 (absinfo の value)
    pub absv: [i32; 64],
    /// /sys の inhibited: 1 ならイベントを捨てる (Linux の input_inhibit_device)
    inhibited: bool,
    /// /dev/input/eventN の N
    ev: usize,
    /// 外した (USB の装置を抜いた)
    gone: bool,
    ff: Option<Ff>,
    /// SysRq のとちゅうのようす (キーボードだけ使う)
    sysrq: crate::sysrq::Keys,
}

/// 開いた fd ごとのイベントの輪 (Linux の evdev_client)。大きさは 2 の冪で、head == tail になったら (あふれ) 読まれて
/// いないものを捨てて SYN_DROPPED と、いちばん新しいものだけを残す。読めるのは packet (SYN_REPORT で閉じたところ) まで
struct Client {
    id: usize,
    buf: Vec<[u8; 24]>,
    head: usize,
    tail: usize,
    packet: usize,
    /// 時刻の時計 (Linux の input_clock_type: 0 壁、1 起動から、2 BOOTTIME。EVIOCSCLOCKID で変える)
    clk: u8,
    /// EVIOCREVOKE した (そのあとは読む、書く、ioctl が ENODEV)
    revoked: bool,
    /// EVIOCSMASK の種類ごとの読む番号のビット (Linux の evmasks: 0 は種類。None はみな読む)
    masks: [Option<Vec<u8>>; 0x20],
}

/// 種類ごとの番号の数 (Linux の evdev_get_mask_cnt: 0 は種類の数 EV_CNT)。知らない種類は 0
fn mask_cnt(t: usize) -> usize {
    match t {
        0 => 0x20,
        1 => 0x300,
        2 => 0x10,
        3 => 0x40,
        4 => 8,
        5 => 0x11,
        0x11 => 0x10,
        0x12 => 8,
        0x15 => 0x80,
        _ => 0,
    }
}

const SYN_REPORT: (u16, u16) = (0, 0);
const SYN_DROPPED: u16 = 3;

/// Client の id
static NEXT: AtomicUsize = AtomicUsize::new(1);

/// 読む人が眠る channel の印 (装置の表が大きくなって動いても変わらないところ)
static CHANS: [u8; SLOTS] = [0; SLOTS];

static DEVS: Bkl<Vec<Input>> = Bkl::new(Vec::new());

#[track_caller]
fn devs() -> &'static mut Vec<Input> {
    DEVS.get()
}

/// 足した装置の数 (外したものも。番号は 0 から count() - 1)
pub fn count() -> usize {
    devs().len()
}

/// 装置 n の /dev/input/eventN の N (外したものは None)
pub fn ev(n: usize) -> Option<usize> {
    devs().get(n).filter(|d| !d.gone).map(|d| d.ev)
}

/// 開いている装置 n (外したものは ENODEV)
fn live(n: usize) -> Result<&'static mut Input, i64> {
    devs().get_mut(n).filter(|d| !d.gone).ok_or(-19)
}

/// 読む人が眠る channel (と poll の印)
pub fn chan(n: usize) -> usize {
    CHANS.as_ptr() as usize + n
}

/// virtio-input の config の select / subsel の答え (大きさと中身)
fn config(mmio: &Mmio, select: u8, subsel: u8) -> Vec<u8> {
    mmio.config_w8(0, select);
    mmio.config_w8(1, subsel);
    let n = mmio.config8(2) as usize;
    (0..n.min(128)).map(|i| mmio.config8(8 + i)).collect()
}

fn post(q: &mut Queue, bufs: *mut u8, i: usize) {
    *q.desc(i) = virtio::Desc { addr: v2p(bufs as usize + i * 8) as u64, len: 8, flags: DESC_WRITE, next: 0 };
    q.push(i as u16);
}

/// 時刻 (ns) とイベントを struct input_event の 24 バイトに
fn event_bytes(ns: u64, t: u16, c: u16, v: i32) -> [u8; 24] {
    let mut ev = [0u8; 24];
    ev[0..8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
    ev[8..16].copy_from_slice(&((ns % 1_000_000_000) / 1000).to_le_bytes());
    ev[16..18].copy_from_slice(&t.to_le_bytes());
    ev[18..20].copy_from_slice(&c.to_le_bytes());
    ev[20..24].copy_from_slice(&v.to_le_bytes());
    ev
}

/// 時計 clk (Client の clk) のいまの時刻。aios は眠らないので BOOTTIME は起動からの時計と同じ
fn now(clk: u8) -> u64 {
    if clk == 0 { crate::timer::epoch_ns() } else { crate::timer::uptime_ns() }
}

impl Client {
    /// 輪に 1 つ入れる (Linux の __pass_event: あふれたら SYN_DROPPED といちばん新しいものだけに)
    fn pass(&mut self, ev: [u8; 24]) {
        let mask = self.buf.len() - 1;
        self.buf[self.head] = ev;
        self.head = (self.head + 1) & mask;
        if self.head == self.tail {
            self.tail = self.head.wrapping_sub(2) & mask;
            let mut d = ev;
            d[16..24].copy_from_slice(&event_bytes(0, 0, SYN_DROPPED, 0)[16..24]);
            self.buf[self.tail] = d;
            self.packet = self.tail;
        }
        if ev[16..20] == [0, 0, 0, 0] {
            self.packet = self.head;
        }
    }

    /// 読まれていないものを捨てたしるしの SYN_DROPPED (Linux の __evdev_queue_syn_dropped: つぎの SYN_REPORT まで
    /// 読めない)
    fn syn_dropped(&mut self) {
        let mask = self.buf.len() - 1;
        self.buf[self.head] = event_bytes(now(self.clk), 0, SYN_DROPPED, 0);
        self.head = (self.head + 1) & mask;
        if self.head == self.tail {
            self.tail = self.head.wrapping_sub(1) & mask;
            self.packet = self.tail;
        }
    }

    fn readable(&self) -> bool {
        self.packet != self.tail
    }

    /// EVIOCSMASK で読まないもの (Linux の __evdev_is_filtered: SYN と知らない種類や番号は読む)
    fn filtered(&self, t: u16, c: u16) -> bool {
        let t = t as usize;
        if t == 0 || t >= 0x20 {
            return false;
        }
        if self.masks[0].as_ref().is_some_and(|m| !bit(m, t)) {
            return true;
        }
        let cnt = mask_cnt(t);
        cnt != 0 && (c as usize) < cnt && self.masks[t].as_ref().is_some_and(|m| !bit(m, c as usize))
    }

    /// 溜まっている種類 t のイベントを捨てる (Linux の __evdev_flush_queue: EVIOCGKEY などで様子を読んだとき。中身の
    /// なくなった SYN_REPORT も捨てる。はじめの SYN_REPORT は残す)
    fn flush(&mut self, t: u16) {
        let mask = self.buf.len() - 1;
        let (mut head, mut num, mut i) = (self.tail, 1, self.tail);
        self.packet = self.tail;
        while i != self.head {
            let ev = self.buf[i];
            i = (i + 1) & mask;
            let report = ev[16..20] == [0, 0, 0, 0];
            if u16::from_le_bytes([ev[16], ev[17]]) == t || (report && num == 0) {
                continue;
            }
            self.buf[head] = ev;
            num += 1;
            head = (head + 1) & mask;
            if report {
                num = 0;
                self.packet = head;
            }
        }
        self.head = head;
    }
}

/// まとまったイベントを、キーボードのものなら SysRq に先に見せて (自分のものを抜く)、読む人へ (Linux の input_handle_events_filter)
/// aios がえらんだちがい (sysrq-grab): Linux は EVIOCGRAB した人がいると、SysRq に見せない。デスクトップではキーを入れかえる
/// プログラム (aikey) がいつもつかんでいるので、それでは固まったときに効かない
fn deliver(d: &mut Input, vals: &[(u16, u16, i32)]) {
    if !bit(&d.cbits[0], 1) || !bit(&d.cbits[1], crate::sysrq::LEFT_ALT) {
        return pass(d, vals);
    }
    let (rest, again) = d.sysrq.filter(vals);
    pass(d, rest.as_deref().unwrap_or(vals));
    if let Some(alt) = again {
        // Alt + SysRq だけを押して放した: それを待っている人 (画面を写す) に (Linux の sysrq_reinject_alt_sysrq)
        for v in [1, 0] {
            let keys = if v == 1 { [alt, 99] } else { [99, alt] };
            pass(d, &[(1, keys[0], v), (1, keys[1], v), (0, 0, 1)]);
        }
    }
}

/// まとまったイベントを開いた fd の輪へ (Linux の evdev_events と evdev_pass_values: EVIOCGRAB した fd があれば
/// それだけ、なければみなへ。EVIOCREVOKE したものは飛ばす。その fd に何も入っていない SYN_REPORT は入れない)
fn pass(d: &mut Input, vals: &[(u16, u16, i32)]) {
    let (real, mono) = (crate::timer::epoch_ns(), crate::timer::uptime_ns());
    // キーのくり返し (Linux の input_pass_values: 押したら REP_DELAY のあとから、どれかを放したら止める)
    if bit(&d.cbits[0], 0x14) && bit(&d.cbits[0], 1) {
        for &(_, code, v) in vals.iter().filter(|e| e.0 == 1 && e.2 != 2) {
            d.repeat = None;
            if v != 0 && d.rep[0] > 0 && d.rep[1] > 0 {
                let at = mono + d.rep[0] as u64 * 1_000_000;
                d.repeat = Some((code, at));
                REPEAT.get().sooner(at, repeat_tick, 0);
            }
        }
    }
    let grab = d.grab;
    for c in d.clients.iter_mut().filter(|c| !c.revoked && grab.is_none_or(|g| g == c.id)) {
        let ns = if c.clk == 0 { real } else { mono };
        for &(t, code, v) in vals {
            if c.filtered(t, code) || ((t, code) == SYN_REPORT && c.packet == c.head) {
                continue;
            }
            c.pass(event_bytes(ns, t, code, v));
        }
    }
    // 画面のコンソールにも (Linux の input の handler の kbd)
    if grab.is_none() {
        for &(_, code, v) in vals.iter().filter(|e| e.0 == 1) {
            crate::kbd::key(code, v);
        }
    }
}

/// 装置 n のイベントを 1 つ、SYN_REPORT を待つ列に足す (Linux の input_event_dispose: SYN_REPORT で、ほかのものが
/// あれば読む人へ。SYN_REPORT が来なくても hint の数になったら SYN_REPORT をつけて渡す)。起こしたら true
fn dispose(d: &mut Input, t: u16, c: u16, v: i32) -> bool {
    d.vals.push((t, c, v));
    if (t, c) == SYN_REPORT {
        let vals = core::mem::take(&mut d.vals);
        if vals.len() < 2 {
            return false;
        }
        deliver(d, &vals);
    } else if d.vals.len() >= d.hint {
        let mut vals = core::mem::take(&mut d.vals);
        vals.push((0, 0, 0));
        deliver(d, &vals);
    } else {
        return false;
    }
    true
}

/// 鳴っている震えを足しあわせて、変わったら装置へ (Linux の ml_play_effects)。つぎに見る時刻 (なければ u64::MAX)
fn ff_play(d: &mut Input, now: u64) -> u64 {
    let (Some(f), Src::Usb(c)) = (&mut d.ff, &d.src) else { return u64::MAX };
    let (mut next, mut strong, mut weak) = (u64::MAX, 0, 0);
    for x in f.fx.iter_mut().flatten().filter(|x| x.count > 0) {
        if x.length != 0 && x.stop_at <= now {
            x.count -= 1;
            x.start(now);
            if x.count <= 0 {
                continue;
            }
        }
        if x.play_at > now {
            next = next.min(x.play_at);
            continue;
        }
        if x.length != 0 {
            next = next.min(x.stop_at);
        }
        strong += x.strong * f.gain / 0xffff;
        weak += x.weak * f.gain / 0xffff;
    }
    let v = (strong.min(0xffff) as u16, weak.min(0xffff) as u16);
    if v != f.last {
        f.last = v;
        if let Some((h, k)) = c.hook {
            h(k, Ask::Rumble(v.0, v.1));
        }
    }
    next
}

/// 震えを見なおして、つぎの時刻をタイマーに
fn ff_update(d: &mut Input) {
    let next = ff_play(d, crate::timer::uptime_ns());
    if next != u64::MAX {
        REPEAT.get().sooner(next, repeat_tick, 0);
    }
}

/// EV_FF のイベント (Linux の input_ff_event: FF_GAIN は強さ、ほかは置いたものを value 回鳴らすか、0 で止める)
fn ff_event(d: &mut Input, code: u16, v: i32) {
    let Some(f) = &mut d.ff else { return };
    if code == FF_GAIN {
        if !(0..=0xffff).contains(&v) {
            return;
        }
        f.gain = v as u32;
    } else {
        let Some(Some(x)) = f.fx.get_mut(code as usize) else { return };
        x.count = v.max(0);
        x.start(crate::timer::uptime_ns());
    }
    ff_update(d);
}

/// EVIOCSFF (Linux の input_ff_upload): struct ff_effect を置き、番号を返す
fn ff_upload(d: &mut Input, id: usize, b: &[u8; 48]) -> Result<i16, i64> {
    let has = |t: u16| bit(&d.cbits[0x15], t as usize);
    let u = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let (typ, n) = (u(0), u(2) as i16);
    if !(FF_RUMBLE..=0x57).contains(&typ) || !has(typ) || (typ == FF_PERIODIC && (!(0x58..=0x5d).contains(&u(16)) || !has(u(16)))) {
        return Err(-22);
    }
    let (strong, weak) = match typ {
        FF_RUMBLE => (u(16) as u32, u(18) as u32),
        // 波は 2 つとも同じ強さで (Linux の ml_combine_effects: 0x7fff を 0xffff に。envelope はまだ)
        _ => [(u(20) as i16).unsigned_abs() as u32 * 2; 2].into(),
    };
    let Some(f) = &mut d.ff else { return Err(-38) };
    let n = match n {
        -1 => f.fx.iter().position(|x| x.is_none()).ok_or(-ENOSPC)?,
        n => {
            let old = f.fx.get(n as usize).ok_or(-22i64)?.ok_or(-13i64)?;
            if old.owner != id {
                return Err(-13);
            }
            if old.typ != typ {
                return Err(-22);
            }
            n as usize
        }
    };
    let mut x = Fx { owner: id, typ, strong, weak, length: u(10) as u64, delay: u(12) as u64, count: f.fx[n].map_or(0, |o| o.count), play_at: 0, stop_at: 0 };
    x.start(crate::timer::uptime_ns());
    f.fx[n] = Some(x);
    ff_update(d);
    Ok(n as i16)
}

/// つぎに repeat_tick を呼ぶ時刻
static REPEAT: Bkl<crate::timer::Hr> = Bkl::new(crate::timer::Hr::new());

/// キーのくり返しか震えの時刻が来た (Linux の input_repeat_key。まだ押していれば value 2 と、value 1 の SYN_REPORT)
fn repeat_tick(_: usize) {
    let now = crate::timer::uptime_ns();
    let mut next = u64::MAX;
    for n in 0..devs().len() {
        let d = &mut devs()[n];
        if !d.gone {
            next = next.min(ff_play(d, now));
        }
        let Some((code, at)) = d.repeat else { continue };
        if at > now {
            next = next.min(at);
            continue;
        }
        d.repeat = None;
        let down = bit(&d.keys, code as usize) && bit(&d.cbits[1], code as usize);
        if d.gone || d.inhibited || !down {
            continue;
        }
        if d.rep[1] > 0 {
            let at = now + d.rep[1] as u64 * 1_000_000;
            d.repeat = Some((code, at));
            next = next.min(at);
        }
        let woke = event(n, 1, code, 2) | event(n, 0, 0, 1);
        if woke {
            wake(n);
        }
    }
    if next != u64::MAX {
        REPEAT.get().sooner(next, repeat_tick, 0);
    }
}

fn wake(n: usize) {
    proc::wakeup(chan(n));
    proc::poll_wake(chan(n));
    // 画面のコンソールの CapsLock が変わっていたら、どのキーボードの明かりも
    if crate::kbd::caps_changed() {
        (0..devs().len()).for_each(caps_led);
    }
}

fn bit(b: &[u8], i: usize) -> bool {
    b.get(i / 8).is_some_and(|v| v & (1 << (i % 8)) != 0)
}

/// 1 つのイベントを渡すか (Linux の input_get_disposition と input_handle_abs_event: 変わらないキー、LED、SW、
/// 軸と、0 の REL は捨てる。キーなどのいまの様子もここで変える。種類がない装置のものは捨てる: input_event の
/// is_event_supported)
fn disposition(d: &mut Input, t: u16, c: u16, v: i32) -> bool {
    let (ci, has) = (c as usize, |t: usize| bit(d.cbits.get(t).map_or(&[][..], |b| b), c as usize));
    if t != 0 && !bit(&d.cbits[0], t as usize) {
        return false;
    }
    let flip = |st: &mut u32| {
        let on = *st & (1 << ci) != 0;
        if on != (v != 0) {
            *st ^= 1 << ci;
        }
        on != (v != 0)
    };
    match t {
        // SYN_REPORT、SYN_CONFIG、SYN_MT_REPORT
        0 => c <= 2,
        1 if has(1) => {
            if v == 2 {
                return true;
            }
            if d.keys.len() <= ci / 8 {
                d.keys.resize(ci / 8 + 1, 0);
            }
            let on = d.keys[ci / 8] & (1 << (ci % 8)) != 0;
            if on != (v != 0) {
                d.keys[ci / 8] ^= 1 << (ci % 8);
            }
            on != (v != 0)
        }
        2 => has(2) && v != 0,
        // MT の軸 (ABS_MT_SLOT から ABS_MT_TOOL_Y) はスロットごとの値を持たないので、そのまま渡す
        3 if has(3) && (0x2f..=0x3d).contains(&c) => true,
        3 if has(3) => {
            let fuzz = d.abs.iter().find(|a| a.0 == c).map_or(0, |a| a.1[2]);
            let old = d.absv[ci & 63];
            let v = defuzz(v, old, fuzz);
            d.absv[ci & 63] = v;
            v != old
        }
        4 => has(4),
        5 if has(5) => flip(&mut d.sw),
        0x11 if has(0x11) => flip(&mut d.led),
        0x12 if has(0x12) => {
            flip(&mut d.snd);
            true
        }
        0x14 => {
            let ok = ci < 2 && v >= 0 && d.rep[ci] != v;
            if ok {
                d.rep[ci] = v;
            }
            ok
        }
        0x15 => v >= 0,
        0x16 => true,
        _ => false,
    }
}

/// Linux の input_defuzz_abs_event: fuzz より小さな揺れは前の値に寄せる
pub fn defuzz(v: i32, old: i32, fuzz: i32) -> i32 {
    if fuzz != 0 {
        if v > old - fuzz / 2 && v < old + fuzz / 2 {
            return old;
        }
        if v > old - fuzz && v < old + fuzz {
            return (old * 3 + v) / 4;
        }
        if v > old - fuzz * 2 && v < old + fuzz * 2 {
            return (old + v) / 2;
        }
    }
    v
}

/// 装置 n のイベントを 1 つ (Linux の input_handle_event: 渡すものなら列へ)。起こしたら true
fn event(n: usize, t: u16, c: u16, v: i32) -> bool {
    let d = &mut devs()[n];
    if t == 0x15 && d.ff.is_some() {
        ff_event(d, c, v);
        return false;
    }
    if !disposition(d, t, c, v) {
        return false;
    }
    if t == 0x11 {
        ask_leds(d);
    }
    dispose(d, t, c, v)
}

/// LED のいまの様子を、持ち主に (止めてある装置は、みな消す: Linux の input_dev_toggle)
fn ask_leds(d: &Input) {
    if let Src::Usb(Caps { hook: Some((h, k)), .. }) = &d.src {
        h(*k, Ask::Leds(shown(d)));
    }
}

fn shown(d: &Input) -> u16 {
    if d.inhibited { 0 } else { d.led as u16 }
}

/// 装置 n の LED のようす (usb.rs がつないだときと、リセットのあとに)
pub fn leds(n: usize) -> u16 {
    live(n).map_or(0, |d| shown(d))
}

/// 画面のコンソールの CapsLock の明かり (kbd.rs) を、装置 n に (Linux の kbd_update_leds_helper)
fn caps_led(n: usize) {
    if live(n).is_ok_and(|d| bit(&d.cbits[0], 0x11) && bit(&d.cbits[0x11], 1)) {
        inject(n, &[(0x11, 1, crate::kbd::caps() as i32)]);
    }
}

/// 装置 n のイベントを、変わらないものは捨てて入れ、SYN_REPORT で閉じる (Linux の input_event と input_sync)
pub fn inject(n: usize, evs: &[(u16, u16, i32)]) {
    if !live(n).is_ok_and(|d| !d.inhibited) {
        return;
    }
    let mut woke = false;
    for &(t, c, v) in evs.iter().chain([(0, 0, 0)].iter()) {
        woke |= event(n, t, c, v);
    }
    if woke {
        wake(n);
    }
}

/// 持ち主に、開いたか閉じたかを知らせる。画面のコンソール (kbd) も、キーのある装置をいつも開いている
/// (Linux の kbd_match と input_open_device)
fn ask_open(d: &Input, on: bool) {
    let kbd = d.cbits[1].iter().take(0x100 / 8).any(|&b| b != 0);
    if let Src::Usb(Caps { hook: Some((h, k)), .. }) = &d.src
        && !kbd
    {
        h(*k, Ask::Open(on));
    }
}

/// /dev/input/eventN を置く (Linux の evdev_connect: devtmpfs のノードと、それを開くもの)
fn register(mut d: Input) -> Option<usize> {
    // 番号がみな出ていたら、外してだれも開いていないものの番号を使いまわす
    let n = devs().len();
    let n = if n < SLOTS { n } else { devs().iter().position(|o| o.gone && o.clients.is_empty())? };
    let ev = (0..MAX).find(|&m| !devs().iter().any(|o| !o.gone && o.ev == m))?;
    d.ev = ev;
    println!("input: /dev/input/event{} {}", ev, d.name);
    // 読めれば人の打った字がみな見え、書ければかわりに打てるので、root と input のグループの人だけ
    crate::fs::add_dev_group(&alloc::format!("input/event{}", ev), 0o660, crate::fs::INPUT, false, 13, 64 + ev as u32);
    // Linux の register_chrdev: evdev の major 13、minor 64 から
    crate::file::register_chrdev(13, |mi, _| {
        let m = mi.checked_sub(64)? as usize;
        let n = devs().iter().position(|d| !d.gone && d.ev == m)?;
        Some(Ok(crate::file::Kind::Ops(alloc::rc::Rc::new(InputFile { n, id: open(n) }))))
    });
    if n < devs().len() {
        devs()[n] = d;
    } else {
        devs().push(d);
    }
    // あとからつないだキーボードの明かりも (Linux の kbd_start)
    if crate::kbd::caps() {
        caps_led(n);
    }
    Some(n)
}

/// 押されているキーをみな放す (Linux の input_dev_release_keys: 抜いた装置と、止めた装置。画面のコンソールの Ctrl などがのこらない
/// ように)
pub fn release_keys(n: usize) {
    let down: Vec<u16> = devs()[n].keys.iter().enumerate().flat_map(|(i, &b)| (0..8).filter(move |k| b >> k & 1 != 0).map(move |k| (i * 8 + k) as u16)).collect();
    if down.is_empty() {
        return;
    }
    for c in down {
        event(n, 1, c, 0);
    }
    // Linux はこの SYN_REPORT の値を 1 にする
    if event(n, 0, 0, 1) {
        wake(n);
    }
}

/// 装置 n を外す (Linux の evdev_disconnect と input_unregister_device: ノードを消し、読んで待っている人を起こす。
/// 開いている fd はこのあと ENODEV)
pub fn remove(n: usize) {
    let Ok(d) = live(n) else { return };
    if !d.clients.is_empty() {
        ask_open(d, false);
    }
    release_keys(n);
    let d = &mut devs()[n];
    d.gone = true;
    let ev = d.ev;
    crate::fs::remove_dev(&alloc::format!("input/event{}", ev), false, 13, 64 + ev as u32);
    wake(n);
}

/// 新しい装置 (種類ごとのビットと軸を読んでおき、hint を見つもる)
fn new(src: Src, name: String) -> Input {
    let mut d = Input {
        src,
        name,
        cbits: Vec::new(),
        abs: Vec::new(),
        hint: 0,
        clients: Vec::new(),
        grab: None,
        vals: Vec::new(),
        keys: Vec::new(),
        led: 0,
        snd: 0,
        sw: 0,
        rep: [0; 2],
        repeat: None,
        absv: [0; 64],
        inhibited: false,
        ev: 0,
        gone: false,
        ff: None,
        sysrq: Default::default(),
    };
    d.cbits = (0..0x20).map(|t| probe_bits(&d, t)).collect();
    d.abs = match &d.src {
        Src::Virtio { mmio, .. } => (0..64u16)
            .filter(|&a| bit(&d.cbits[3], a as usize))
            .map(|a| {
                let b = config(mmio, CFG_ABS_INFO, a as u8);
                (a, core::array::from_fn(|i| b.get(i * 4..i * 4 + 4).map_or(0, |b| i32::from_le_bytes(b.try_into().unwrap()))))
            })
            .collect(),
        Src::Usb(c) => c.abs.iter().map(|&(a, [min, max, fuzz, flat])| (a, [min, max, fuzz, flat, 0])).collect(),
    };
    if let Src::Usb(c) = &d.src {
        for &(a, v) in &c.rest {
            d.absv[a as usize & 63] = v;
        }
    }
    if bit(&d.cbits[0], 0x15) {
        d.ff = Some(Ff { fx: alloc::vec![None; FF_EFFECTS], gain: 0xffff, last: (0, 0) });
    }
    d.hint = estimate(&d);
    // Linux の input_register_device: EV_REP があって REP_DELAY と REP_PERIOD がなければ、ソフトのくり返し
    // (250 ms、33 ms)
    if bit(&d.cbits[0], 0x14) {
        d.rep = [250, 33];
    }
    d
}

/// 1 つの SYN_REPORT までのイベントの数の見こみ (Linux の input_estimate_events_per_packet: MT のスロットの数と、軸、
/// REL の数に、SYN_REPORT と、キーと MSC の 7)
fn estimate(d: &Input) -> usize {
    let abs = &d.cbits[3];
    let range = |a: u16| d.abs.iter().find(|x| x.0 == a).map_or(0, |x| x.1[1] as i64 - x.1[0] as i64 + 1);
    let slots = if bit(abs, 0x2f) {
        range(0x2f).max(0) as usize
    } else if bit(abs, 0x39) {
        range(0x39).clamp(2, 32) as usize
    } else if bit(abs, 0x35) {
        2
    } else {
        0
    };
    let mut events = slots + 1;
    if bit(&d.cbits[0], 3) {
        events += (0..64).filter(|&i| bit(abs, i)).map(|i| if (0x2f..=0x3d).contains(&i) { slots } else { 1 }).sum::<usize>();
    }
    if bit(&d.cbits[0], 2) {
        events += d.cbits[2].iter().map(|b| b.count_ones() as usize).sum::<usize>();
    }
    events + 7
}

/// fd を 1 つ開く (Linux の evdev_open: 輪の大きさは hint の 8 つぶんで、64 より小さくない 2 の冪)。Client の id
fn open(n: usize) -> usize {
    let d = &mut devs()[n];
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let size = (d.hint * 8).max(64).next_power_of_two();
    d.clients.push(Client { id, buf: alloc::vec![[0; 24]; size], head: 0, tail: 0, packet: 0, clk: 0, revoked: false, masks: Default::default() });
    if d.clients.len() == 1 {
        ask_open(d, true);
    }
    id
}

/// virtio でない装置を足す (usb.rs の HID の口と、ged.rs の ACPI の電源ボタン)。番号 (/dev/input/eventN の N)
pub fn add(name: String, caps: Caps) -> Option<usize> {
    register(new(Src::Usb(caps), name))
}

/// 装置 n のいまのキーと軸 (usbhid.rs が変わったものを見るのに)。止めてある (inhibited) あいだは None: 届いたものは覚えもしない
pub fn state(n: usize) -> Option<(&'static mut Vec<u8>, &'static mut [i32; 64])> {
    live(n).ok().filter(|d| !d.inhibited).map(|d| (&mut d.keys, &mut d.absv))
}

/// 1 つの report のイベント (種類、番号、値) を溜めて SYN_REPORT で閉じ、読む人を起こす (Linux の input_event と
/// input_sync: なにもなければ SYN_REPORT も出さない。usbhid.rs と ged.rs が変わったものだけを渡すので、捨てはしない)
pub fn report(n: usize, evs: &[(u16, u16, i32)]) {
    let Ok(d) = live(n) else { return };
    if d.inhibited {
        return;
    }
    let mut woke = false;
    for &(t, c, v) in evs.iter().chain([(0, 0, 0)].iter()) {
        woke |= dispose(d, t, c, v);
    }
    if woke {
        wake(n);
    }
}

/// 種類ごとのビットの番号の上限 (Linux の EV_MAX、KEY_MAX ...: EVIOCGBIT が写すのも /sys に出すのも、これを long に
/// そろえたもの)
pub fn max(ev: u8) -> Option<usize> {
    Some(match ev {
        0 => 0x1f,
        1 => 0x2ff,
        2 => 0x0f,
        3 => 0x3f,
        4 => 0x07,
        0x11 => 0x0f,
        0x12 => 0x07,
        0x15 => 0x7f,
        5 => 0x10,
        _ => return None,
    })
}

/// bustype, vendor, product, version
fn id_of(d: &Input) -> [u16; 4] {
    match &d.src {
        Src::Virtio { mmio, .. } => {
            let b = config(mmio, CFG_ID_DEVIDS, 0);
            core::array::from_fn(|i| b.get(i * 2..i * 2 + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]])))
        }
        Src::Usb(c) => c.id,
    }
}

/// 種類 ev のビット (Linux の input_dev の evbit、keybit ...)。virtio の装置は Linux の virtio_input_probe と同じく、
/// config に KEY、REL、ABS、MSC、SW、LED、SND のビットがあればその種類があり、EV_REP は config があるか。EV_SYN は
/// いつもあり、KEY_RESERVED は落とす (input_register_device)。上限より先は落とす
fn probe_bits(d: &Input, ev: u8) -> Vec<u8> {
    let Some(max) = max(ev) else { return Vec::new() };
    let mut b = match &d.src {
        Src::Virtio { mmio, .. } if ev == 0 => {
            let mut b = alloc::vec![1u8, 0, 0, 0];
            for t in [1u8, 2, 3, 4, 5, 0x11, 0x12, 0x14] {
                if !config(mmio, CFG_EV_BITS, t).is_empty() {
                    b[t as usize / 8] |= 1 << (t % 8);
                }
            }
            b
        }
        Src::Virtio { .. } if ev == 0x15 => Vec::new(),
        Src::Virtio { mmio, .. } => config(mmio, CFG_EV_BITS, ev),
        Src::Usb(c) => c.bits[ev as usize].clone(),
    };
    b.truncate((max + 1).div_ceil(8));
    if let Some(l) = b.get_mut(max / 8) {
        *l &= ((2u16 << (max % 8)) - 1) as u8;
    }
    if ev == 1 && !b.is_empty() {
        b[0] &= !1;
    }
    b
}

/// 種類 ev のビット (足すときに読んでおいたもの)
fn bits(d: &Input, ev: u8) -> Vec<u8> {
    d.cbits.get(ev as usize).cloned().unwrap_or_default()
}

/// /sys に見せる装置 (Linux の input_dev。USB の HID の uniq は sysfs.rs が HID の装置から)
pub struct Sys {
    pub name: String,
    /// CFG_ID_SERIAL (Linux の uniq。ないもの (ACPI の電源ボタン) は None: uevent に UNIQ を書かない)
    pub uniq: Option<String>,
    pub id: [u16; 4],
    /// INPUT_PROP_* (CFG_PROP_BITS)
    pub prop: Vec<u8>,
    /// 種類ごとのビット (0x20 こ: bits)
    pub bits: Vec<Vec<u8>>,
    pub inhibited: bool,
}

/// INPUT_PROP_* (virtio は CFG_PROP_BITS。USB の HID: Linux の hid-input は、ふつうのキーボードやマウスには立てない)
fn props(d: &Input) -> Vec<u8> {
    match &d.src {
        Src::Virtio { mmio, .. } => {
            let mut prop = config(mmio, CFG_PROP_BITS, 0);
            prop.truncate(4);
            prop
        }
        Src::Usb(_) => Vec::new(),
    }
}

pub fn sys(n: usize) -> Option<Sys> {
    let d = live(n).ok()?;
    let uniq = match &d.src {
        Src::Virtio { mmio, .. } => Some(String::from_utf8_lossy(&config(mmio, CFG_ID_SERIAL, 0)).trim_end_matches('\0').into()),
        Src::Usb(c) => c.strs.as_ref().map(|s| s.1.clone()),
    };
    Some(Sys { name: d.name.clone(), uniq, id: id_of(d), prop: props(d), bits: (0..0x20).map(|t| bits(d, t)).collect(), inhibited: d.inhibited })
}

/// バスの装置のないもの (uhid) の phys
pub fn phys(n: usize) -> Option<&'static str> {
    match &live(n).ok()?.src {
        Src::Usb(Caps { strs: Some(s), .. }) => Some(&s.0),
        _ => None,
    }
}

/// 装置 n が virtio の装置なら、その virtioN の N
pub fn virtio_index(n: usize) -> Option<usize> {
    match &devs().get(n)?.src {
        Src::Virtio { mmio, .. } => virtio::index_of(mmio.base),
        Src::Usb(_) => None,
    }
}

/// /sys の inhibited に書く (Linux の inhibited_store。止めるときは、押されているキーを放してから)
pub fn inhibit(n: usize, on: bool) {
    let Ok(d) = live(n) else { return };
    if on && !d.inhibited {
        release_keys(n);
    }
    let d = &mut devs()[n];
    d.inhibited = on;
    if d.led != 0 {
        ask_leds(d);
    }
}

pub fn init() {
    let mut n = 0;
    while let Some(r) = start(n) {
        n += 1;
        if r == Err(-ENOSPC) {
            break;
        }
    }
}

const ENOMEM: i64 = 12;
const EBUSY: i64 = 16;
const ENODEV: i64 = 19;
const ENOSPC: i64 = 28;

/// virtio の入力の装置の nth 番目 (0 から) をつかんで /dev/input/eventN を置く (Linux の virtinput_probe)。その装置が
/// なければ None。つかめなければ装置をはなしてエラー
fn start(nth: usize) -> Option<Result<(), i64>> {
    let (mmio, _) = virtio::probe_nth(DEVICE_INPUT, 0, nth)?;
    let k = virtio::index_of(mmio.base).unwrap_or(0);
    // inputN と eventN の空き (register と同じ)
    let full = devs().len() >= SLOTS || (0..MAX).all(|m| devs().iter().any(|o| !o.gone && o.ev == m));
    let q = if full { None } else { Queue::new(&mmio, 0, QSIZE) };
    let Some((mut q, bufs)) = q.and_then(|q| match crate::kalloc::alloc() {
        Some(b) => Some((q, b)),
        None => {
            q.free();
            None
        }
    }) else {
        virtio::release(k);
        return Some(Err(if full { -ENOSPC } else { -ENOMEM }));
    };
    debug_assert!(QSIZE * 8 <= PGSIZE);
    virtio::ready(&mmio);
    let name = String::from_utf8_lossy(&config(&mmio, CFG_ID_NAME, 0)).trim_end_matches(['\0', ' ']).into();
    for i in 0..QSIZE {
        post(&mut q, bufs, i);
    }
    q.notify(&mmio);
    let irq = mmio.irq;
    if register(new(Src::Virtio { mmio, q, bufs }, name)).is_none() {
        return Some(Err(-ENOSPC));
    }
    crate::irqact::request(irq, |id| {
        intr(id);
    });
    Some(Ok(()))
}

/// /sys/bus/virtio/drivers/virtio_input/unbind (Linux の virtinput_remove: input_unregister_device で inputN と
/// /dev/input/eventN を消し (開いている fd はこのあと ENODEV)、装置をリセットしてからキューを放す)。virtioN を
/// つかんでいなければ ENODEV
pub fn unbind(k: usize) -> Result<(), i64> {
    let n = (0..devs().len()).find(|&n| ev(n).is_some() && virtio_index(n) == Some(k)).ok_or(-ENODEV)?;
    remove(n);
    virtio::release(k);
    let none = Src::Usb(Caps::default());
    if let Src::Virtio { q, bufs, .. } = core::mem::replace(&mut devs()[n].src, none) {
        q.free();
        crate::kalloc::free(bufs);
    }
    Ok(())
}

/// /sys/bus/virtio/drivers/virtio_input/bind (Linux の bind_store と virtinput_probe: 入力の装置でなければ ENODEV、
/// もうドライバがつかんでいれば EBUSY。inputN の N は新しい番号、eventN の N は空いているいちばん小さい番号)
pub fn bind(k: usize) -> Result<(), i64> {
    let vs = virtio::devices();
    let d = vs.get(k).filter(|d| d.id == DEVICE_INPUT).ok_or(-ENODEV)?;
    if d.driver.is_some() {
        return Err(-EBUSY);
    }
    start(vs[..k].iter().filter(|d| d.id == DEVICE_INPUT).count()).unwrap_or(Err(-ENODEV))
}

/// 割り込みの番号が input のものなら受けて true
pub fn intr(irq: u32) -> bool {
    let Some(n) = devs().iter().position(|d| matches!(&d.src, Src::Virtio { mmio, .. } if mmio.irq == irq)) else { return false };
    let d = &mut devs()[n];
    let mut evs = Vec::new();
    let Src::Virtio { mmio, q, bufs } = &mut d.src else { return false };
    mmio.ack();
    while let Some((id, _)) = q.pop_used() {
        let e = unsafe { core::slice::from_raw_parts(bufs.add(id as usize * 8), 8) };
        let (t, c) = (u16::from_le_bytes([e[0], e[1]]), u16::from_le_bytes([e[2], e[3]]));
        evs.push((t, c, i32::from_le_bytes([e[4], e[5], e[6], e[7]])));
        post(q, *bufs, id as usize);
    }
    q.notify(mmio);
    let mut woke = false;
    if !d.inhibited {
        for (t, c, v) in evs {
            woke |= event(n, t, c, v);
        }
    }
    if woke {
        wake(n);
    }
    true
}

/// 装置 n の開いた fd id の輪 (外した装置と EVIOCREVOKE したものは ENODEV)
fn client(n: usize, id: usize) -> Result<&'static mut Client, i64> {
    live(n)?.clients.iter_mut().find(|c| c.id == id && !c.revoked).ok_or(-19)
}

/// 溜まっているイベントを dst へ (24 バイトずつ、SYN_REPORT で閉じたところまで)。なければ待つ (nonblock なら EAGAIN)。
/// Linux の evdev_read: 0 バイトは何もせず 0 (nonblock で何もなければ EAGAIN)、24 バイトより小さいと EINVAL
pub fn read(n: usize, id: usize, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
    const EAGAIN: i64 = 11;
    if !dst.is_empty() && dst.len() < 24 {
        return Err(crate::why::inval());
    }
    loop {
        let c = client(n, id)?;
        if !c.readable() && nonblock {
            return Err(-EAGAIN);
        }
        if dst.is_empty() {
            return Ok(0);
        }
        let mut k = 0;
        while k + 24 <= dst.len() && c.readable() {
            dst[k..k + 24].copy_from_slice(&c.buf[c.tail]);
            c.tail = (c.tail + 1) & (c.buf.len() - 1);
            k += 24;
        }
        if k > 0 {
            return Ok(k);
        }
        proc::sleep(chan(n))?;
    }
}

/// fd に書いたイベントを装置のイベントとして入れる (Linux の evdev_write と input_inject_event: 24 バイトずつ、余りは
/// 捨てる。0 バイトは 0、24 バイトより小さいと EINVAL)。ほかのイベントと同じく変わらないものは捨て、SYN_REPORT で
/// みなの fd へ
pub fn write(n: usize, id: usize, src: &[u8]) -> Result<usize, i64> {
    if !src.is_empty() && src.len() < 24 {
        return Err(crate::why::inval());
    }
    client(n, id)?;
    // 止めた装置 (inhibited) には入れない。ほかの fd がつかんでいても (EVIOCGRAB)、入れたものはつかんでいる fd へ
    if live(n)?.inhibited {
        return Ok(src.len() / 24 * 24);
    }
    let mut woke = false;
    for e in src.chunks_exact(24) {
        let (t, c) = (u16::from_le_bytes([e[16], e[17]]), u16::from_le_bytes([e[18], e[19]]));
        woke |= event(n, t, c, i32::from_le_bytes([e[20], e[21], e[22], e[23]]));
    }
    if woke {
        wake(n);
    }
    Ok(src.len() / 24 * 24)
}

/// fd を閉じた (Linux の evdev_release: つかんでいれば放す)
fn release(n: usize, id: usize) {
    if let Some(d) = devs().get_mut(n) {
        d.clients.retain(|c| c.id != id);
        if d.grab == Some(id) {
            d.grab = None;
        }
        if d.gone {
            return;
        }
        // 置いた震えを消す (Linux の input_ff_flush)
        if let Some(f) = &mut d.ff {
            for x in f.fx.iter_mut().filter(|x| x.is_some_and(|x| x.owner == id)) {
                *x = None;
            }
            ff_update(d);
        }
        if d.clients.is_empty() {
            ask_open(d, false);
        }
    }
}

/// evdev の ioctl (Linux の evdev_do_ioctl: 知らないものは EINVAL)。EVIOCGKEY、LED、SND、SW はいまの様子を読み、
/// その fd に溜まったその種類のイベントを捨てる (evdev_handle_get_val)。EVIOCSREP は EV_REP のイベントとして入れる
/// (つぎの SYN_REPORT といっしょに読める)。EVIOCGREP / SREP は EV_REP のない装置で ENOSYS。fd id のもの: EVIOCGRAB
/// (arg が 0 でなければつかむ: ほかの fd がつかんでいたら、自分がつかんでいても EBUSY。0 は放す: つかんでいなければ
/// EINVAL)、EVIOCREVOKE (arg は 0 だけ。つかんでいれば放す)、EVIOCSCLOCKID (CLOCK_REALTIME、MONOTONIC、BOOTTIME。
/// 変えたとき溜まっていれば捨てて SYN_DROPPED: evdev_set_clk_type)、EVIOCGMASK / SMASK
pub fn ioctl(n: usize, id: usize, req: u64, arg: usize) -> Result<i64, i64> {
    const ENOENT: i64 = 2;
    const EFAULT: i64 = 14;
    const EINVAL: i64 = 22;
    const EBUSY: i64 = 16;
    const ENOSYS: i64 = 38;
    // _IOW('E', nr, int)
    const GRAB: u64 = 0x4004_4590;
    const REVOKE: u64 = 0x4004_4591;
    const CLOCKID: u64 = 0x4004_45a0;
    // _IOR / _IOW('E', 0x03, unsigned int[2])、_IOR('E', 0x84, int)、_IOR / _IOW('E', 0x92 / 0x93, struct input_mask)
    const GREP: u64 = 0x8008_4503;
    const SREP: u64 = 0x4008_4503;
    const GEFFECTS: u64 = 0x8004_4584;
    const SFF: u64 = 0x4030_4580;
    const RMFF: u64 = 0x4004_4581;
    const GMASK: u64 = 0x8010_4592;
    const SMASK: u64 = 0x4010_4593;
    let copy_in = |b: &mut [u8], at: usize| proc::current().pt().copy_in(b, at).ok_or(-EFAULT);
    // ユーザーのメモリを写したあとは、装置も口も引きなおす (そのあいだに閉じたり外したりされる)
    let mine = || {
        client(n, id)?;
        let d = live(n)?;
        let me = d.clients.iter().position(|c| c.id == id).ok_or(-EINVAL)?;
        Ok::<_, i64>((d, me))
    };
    let (d, me) = mine()?;
    match req {
        GRAB if arg != 0 => {
            if d.grab.is_some() {
                return Err(-EBUSY);
            }
            d.grab = Some(id);
            return Ok(0);
        }
        GRAB => {
            if d.grab != Some(id) {
                return Err(-EINVAL);
            }
            d.grab = None;
            return Ok(0);
        }
        REVOKE if arg != 0 => return Err(-EINVAL),
        REVOKE => {
            if d.grab == Some(id) {
                d.grab = None;
            }
            d.clients[me].revoked = true;
            wake(n);
            return Ok(0);
        }
        CLOCKID => {
            let mut b = [0u8; 4];
            proc::current().pt().copy_in(&mut b, arg).ok_or(-EFAULT)?;
            let clk = match i32::from_le_bytes(b) {
                0 => 0,
                1 => 1,
                7 => 2,
                _ => return Err(-EINVAL),
            };
            let (d, me) = mine()?;
            let c = &mut d.clients[me];
            if c.clk != clk {
                c.clk = clk;
                if c.head != c.tail {
                    c.head = c.tail;
                    c.packet = c.tail;
                    c.syn_dropped();
                }
            }
            return Ok(0);
        }
        GREP | SREP if !bit(&d.cbits[0], 0x14) => return Err(-ENOSYS),
        GREP => {
            let b: Vec<u8> = d.rep.iter().flat_map(|v| v.to_le_bytes()).collect();
            return proc::current().pt().copy_out(arg, &b).ok_or(-EFAULT).map(|_| 0);
        }
        SREP => {
            let mut b = [0u8; 8];
            copy_in(&mut b, arg)?;
            let v = |i: usize| i32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
            if event(n, 0x14, 0, v(0)) | event(n, 0x14, 1, v(1)) {
                wake(n);
            }
            return Ok(0);
        }
        // EVIOCSFF (struct ff_effect: 置いた番号を id に返す) と EVIOCRMFF (arg が番号。ひとの置いたものは EACCES)
        SFF => {
            if d.ff.is_none() {
                return Err(-ENOSYS);
            }
            let mut b = [0u8; 48];
            copy_in(&mut b, arg)?;
            let k = ff_upload(mine()?.0, id, &b)?;
            return proc::current().pt().copy_out(arg + 2, &k.to_le_bytes()).ok_or(-EFAULT).map(|_| 0);
        }
        RMFF => {
            let f = d.ff.as_mut().ok_or(-ENOSYS)?;
            let x = f.fx.get_mut(arg as i32 as usize).ok_or(-EINVAL)?;
            if x.is_none_or(|x| x.owner != id) {
                return Err(-13);
            }
            *x = None;
            ff_update(d);
            return Ok(0);
        }
        GEFFECTS => return proc::current().pt().copy_out(arg, &if d.ff.is_some() { FF_EFFECTS as i32 } else { 0 }.to_le_bytes()).ok_or(-EFAULT).map(|_| 0),
        // struct input_mask: type, codes_size, codes_ptr。知らない種類は何もしない (codes_size が大きければ 0 で埋める)
        GMASK | SMASK => {
            let mut m = [0u8; 16];
            copy_in(&mut m, arg)?;
            let t = u32::from_le_bytes(m[0..4].try_into().unwrap()) as usize;
            let codes = u32::from_le_bytes(m[4..8].try_into().unwrap()) as usize;
            let ptr = u64::from_le_bytes(m[8..16].try_into().unwrap()) as usize;
            let cnt = mask_cnt(t);
            let size = cnt.div_ceil(64) * 8;
            if req == SMASK {
                if cnt == 0 {
                    return Ok(0);
                }
                let mut mask = alloc::vec![0u8; size];
                copy_in(&mut mask[..codes.min(size)], ptr)?;
                let (d, me) = mine()?;
                d.clients[me].masks[t] = Some(mask);
                return Ok(0);
            }
            if cnt > 0 {
                let (d, me) = mine()?;
                let mem = d.clients[me].masks[t].clone().unwrap_or_else(|| alloc::vec![0xff; size]);
                proc::current().pt().copy_out(ptr, &mem[..codes.min(size)]).ok_or(-EFAULT)?;
            }
            let zero = [0u8; 256];
            let mut k = size;
            while k < codes {
                let l = (codes - k).min(zero.len());
                proc::current().pt().copy_out(ptr + k, &zero[..l]).ok_or(-EFAULT)?;
                k += l;
            }
            return Ok(0);
        }
        _ => {}
    }
    let out = |b: &[u8]| proc::current().pt().copy_out(arg, b).ok_or(-EFAULT);
    let (dir, typ, nr, size) = ((req >> 30) & 3, (req >> 8) & 0xff, req & 0xff, ((req >> 16) & 0x3fff) as usize);
    // EVIOCSABS(axis): 軸の決まりをかえる (ABS_MT_SLOT は EINVAL。24 バイトより短ければ resolution は 0)
    if typ == b'E' as u64 && dir == 1 && nr & !0x3f == 0xc0 {
        if d.abs.is_empty() {
            return Err(-EINVAL);
        }
        let mut b = [0u8; 24];
        copy_in(&mut b[..size.min(24)], arg)?;
        let axis = (nr & 0x3f) as u16;
        if axis == 0x2f {
            return Err(-EINVAL);
        }
        let v: [i32; 6] = core::array::from_fn(|i| i32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap()));
        let d = mine()?.0;
        d.absv[axis as usize] = v[0];
        let a = [v[1], v[2], v[3], v[4], v[5]];
        match d.abs.iter_mut().find(|x| x.0 == axis) {
            Some(x) => x.1 = a,
            None => d.abs.push((axis, a)),
        }
        return Ok(0);
    }
    if typ != b'E' as u64 || dir != 2 {
        return Err(-EINVAL);
    }
    // ビットを long にそろえた長さ (Linux の bits_to_user: BITS_TO_LONGS(maxbit)) と len の小さいほう
    let bits_out = |mut b: Vec<u8>, maxbit: usize| {
        b.resize(maxbit.div_ceil(64) * 8, 0);
        b.truncate(size);
        out(&b).map(|_| b.len() as i64)
    };
    match nr {
        // EVIOCGVERSION
        0x01 => out(&0x010001u32.to_le_bytes()).map(|_| 0),
        // EVIOCGID: bustype, vendor, product, version (u16 4 つ)
        0x02 => out(&id_of(d).iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>()).map(|_| 0),
        // EVIOCGNAME(len)、EVIOCGPHYS(len)、EVIOCGUNIQ(len): NUL までを len まで (ないものは ENOENT: str_to_user)
        0x06..=0x08 => {
            let s = match nr {
                6 => Some(d.name.clone()),
                7 => Some(crate::sysfs::input_strs(n).0),
                _ => crate::sysfs::input_strs(n).1,
            };
            let mut b = s.ok_or(-ENOENT)?.into_bytes();
            b.push(0);
            b.truncate(size);
            out(&b).map(|_| b.len() as i64)
        }
        // EVIOCGPROP(len)
        0x09 => bits_out(props(d), 0x1f),
        // EVIOCGMTSLOTS(len): MT のスロットを持たないので、番号を読んだら EINVAL
        0x0a => {
            copy_in(&mut [0u8; 4], arg)?;
            Err(-EINVAL)
        }
        // EVIOCGKEY、EVIOCGLED、EVIOCGSND、EVIOCGSW (Linux の evdev_handle_get_val)
        0x18..=0x1b => {
            let (t, st, maxbit) = match nr {
                0x18 => (1, d.keys.clone(), 0x2ff),
                0x19 => (0x11, d.led.to_le_bytes().to_vec(), 0x0f),
                0x1a => (0x12, d.snd.to_le_bytes().to_vec(), 0x07),
                _ => (5, d.sw.to_le_bytes().to_vec(), 0x10),
            };
            d.clients[me].flush(t);
            let r = bits_out(st, maxbit);
            if r.is_err() {
                client(n, id)?.syn_dropped();
            }
            r
        }
        // EVIOCGBIT(ev, len): ev 0 はどの種類のイベントがあるか。種類ごとのビットの数 (Linux の EV_MAX、KEY_MAX ...) の
        // long の数のバイトと len の小さいほうを写す (Linux の handle_eviocgbit と bits_to_user)
        0x20..=0x3f => {
            let ev = (nr - 0x20) as u8;
            let max = max(ev).ok_or(-EINVAL)?;
            let mut bits = bits(d, ev);
            let len = max.div_ceil(64) * 8;
            bits.resize(len.min(size), 0);
            out(&bits).map(|_| bits.len() as i64)
        }
        // EVIOCGABS(axis): value, min, max, fuzz, flat, resolution (len と 24 の小さいほう)。軸のない装置は EINVAL
        // (Linux: absinfo がない)
        0x40..=0x7f => {
            if d.abs.is_empty() {
                return Err(-EINVAL);
            }
            let axis = (nr - 0x40) as u16;
            let a = d.abs.iter().find(|a| a.0 == axis).map_or([0; 5], |a| a.1);
            let mut b = [0u8; 24];
            for (k, v) in core::iter::once(d.absv[axis as usize]).chain(a).enumerate() {
                b[k * 4..k * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
            out(&b[..size.min(24)]).map(|_| 0)
        }
        _ => Err(-EINVAL),
    }
}

/// 開いたキーボードやマウス (/dev/input/eventN: file::Kind::Ops。Linux の evdev_fops)。n は装置、id は輪 (Client)
pub struct InputFile {
    n: usize,
    id: usize,
}

impl crate::file::FileOps for InputFile {
    fn describe(&self) -> String {
        alloc::format!("/dev/input/event{}", devs().get(self.n).map_or(0, |d| d.ev))
    }
    fn class(&self) -> usize {
        7
    }
    fn opened(&self) -> bool {
        true
    }
    fn stream(&self) -> bool {
        true
    }
    fn lockable(&self) -> bool {
        true
    }
    fn read(&self, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
        read(self.n, self.id, dst, nonblock)
    }
    fn write(&self, src: &[u8], _nonblock: bool) -> Result<usize, i64> {
        write(self.n, self.id, src)
    }
    fn stat(&self) -> crate::file::Stat {
        let rdev = 13 << 8 | (64 + devs().get(self.n).map_or(0, |d| d.ev) as u64);
        crate::file::Stat::dev(crate::vfs::S_IFCHR | 0o660, rdev).group(crate::fs::INPUT)
    }
    fn mount(&self) -> (u64, bool) {
        crate::file::dev_mount(&self.describe())
    }
    fn readiness(&self) -> (bool, bool, bool) {
        let m = self.poll_mask().unwrap_or(0);
        (m & (crate::file::POLLIN | crate::file::POLLHUP) != 0, false, false)
    }
    fn mask_readiness(&self) -> bool {
        true
    }
    /// Linux の evdev_poll: あれば OUT (書いてイベントを入れられる)、外したり EVIOCREVOKE したりしたら HUP と ERR。
    /// SYN_REPORT で閉じたものが溜まっていれば IN
    fn poll_mask(&self) -> Option<u32> {
        use crate::file::{POLLERR, POLLHUP, POLLIN, POLLOUT, POLLRDNORM, POLLWRNORM};
        let d = devs().get(self.n)?;
        let c = d.clients.iter().find(|c| c.id == self.id)?;
        let m = if d.gone || c.revoked { POLLHUP | POLLERR } else { POLLOUT | POLLWRNORM };
        Some(if c.readable() { m | POLLIN | POLLRDNORM } else { m })
    }
    fn poll_keys(&self) -> Option<Vec<usize>> {
        Some(alloc::vec![chan(self.n)])
    }
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        Some(ioctl(self.n, self.id, req, arg))
    }
    fn release(&self) {
        release(self.n, self.id);
    }
}
