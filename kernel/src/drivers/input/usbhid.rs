// USB の HID (Linux の drivers/hid/hid-core.c の report descriptor を読むところと、hid-input.c の evdev へのつなぎかた):
// usb.rs が見つけた HID の口 (interface) の report descriptor を読んで、入力の report の中の欄 (field) とその使いかた
// (usage) を知り、Linux の hidinput_configure_usage と同じ決まりで evdev のできごと (キー、ボタン、相対と絶対の軸) に
// あてる。report が来るたびに欄を切り出し、変わったものだけを input.rs へ (Linux の hidinput_hid_event と input の芯の
// 決まり: キーは変わったときだけ、その前に MSC_SCAN、相対の軸は 0 でないときだけ、絶対の軸は変わったときだけ、ホイールは
// 120 の細かさのものも)。あてるのは Keyboard (0x07)、Button (0x09)、Consumer (0x0c: 音の大きさなどのキーと、AC Pan の
// 横のホイール)、Generic Desktop の X、Y、Z、Rx、Ry、Rz、Slider、Dial、Wheel、Hat switch (十字キー)、Start、Select と
// System Control (電源、スリープなどのキー)、Simulation (0x02: ハンドルやペダル)、出力の LED (0x08)。uhid.rs (Bluetooth の装置) もこれで読む。LED をつける出力の report も作る (Linux の hidinput_led_worker)
//
// まだ: デジタイザ (ペンとタッチ)、D-pad の usage (Linux 7.4 も、はじめの 1 つのほかは捨てる)、軸の resolution
use alloc::vec::Vec;

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const EV_ABS: u16 = 0x03;
pub const EV_MSC: u16 = 0x04;
pub const EV_LED: u16 = 0x11;
pub const EV_REP: u16 = 0x14;
const MSC_SCAN: u16 = 0x04;
const REL_HWHEEL: u16 = 0x06;
const REL_WHEEL: u16 = 0x08;
const REL_WHEEL_HI_RES: u16 = 0x0b;
const REL_HWHEEL_HI_RES: u16 = 0x0c;
const KEY_UNKNOWN: u16 = 240;
const KEY_SWITCHVIDEOMODE: u16 = 227;
const KEY_MICMUTE: u16 = 248;
const BTN_MISC: u16 = 0x100;
const BTN_MOUSE: u16 = 0x110;
const BTN_JOYSTICK: u16 = 0x120;
const BTN_GAMEPAD: u16 = 0x130;
const BTN_SELECT: u16 = 0x13a;
const BTN_START: u16 = 0x13b;
const BTN_TRIGGER_HAPPY: u16 = 0x2c0;
const ABS_HAT0X: u16 = 0x10;
/// それぞれの種類のビットの数の上限 (Linux の KEY_MAX、REL_MAX、ABS_MAX)
const KEY_MAX: u16 = 0x2ff;
const REL_MAX: u16 = 0x0f;
const ABS_MAX: u16 = 0x3f;

const PAGE_GD: u32 = 0x01;
const PAGE_SIMULATION: u32 = 0x02;
const PAGE_KEYBOARD: u32 = 0x07;
const PAGE_LED: u32 = 0x08;
const PAGE_BUTTON: u32 = 0x09;
const PAGE_CONSUMER: u32 = 0x0c;
const GD_POINTER: u32 = 0x0001_0001;
const GD_MOUSE: u32 = 0x0001_0002;
const GD_JOYSTICK: u32 = 0x0001_0004;
const GD_GAMEPAD: u32 = 0x0001_0005;
const GD_HAT: u32 = 0x0001_0039;
const GD_SYSTEM: u32 = 0x0001_0080;

/// main item の flags
const MAIN_CONSTANT: u32 = 1 << 0;
const MAIN_VARIABLE: u32 = 1 << 1;
/// 値なしのあるもの (範囲の外の値)
const MAIN_NULL_STATE: u32 = 1 << 6;
const MAIN_RELATIVE: u32 = 1 << 2;

/// HID の usage (Consumer の page: 音の大きさ、再生 ...) から evdev のキーの番号 (Linux の hidinput_configure_usage の
/// HID_UP_CONSUMER。番号の小さい順。ないものは KEY_UNKNOWN)
#[rustfmt::skip]
static HID_CONSUMER: [(u16, u16); 167] = [
    (0x030, 116), (0x031, 408), (0x032, 142), (0x034, 142), (0x035, 228), (0x036, 256), (0x040, 139), (0x041, 353), (0x042, 103),
    (0x043, 108), (0x044, 105), (0x045, 106), (0x046, 1), (0x047, 78), (0x048, 74), (0x060, 358), (0x061, 370), (0x063, 379),
    (0x065, 212), (0x069, 398), (0x06a, 399), (0x06b, 401), (0x06c, 400), (0x06d, 375), (0x06f, 225), (0x070, 224), (0x072, 431),
    (0x073, 592), (0x074, 593), (0x075, 244), (0x076, 587), (0x077, 588), (0x078, 589), (0x079, 230), (0x07a, 229), (0x07c, 228),
    (0x082, 241), (0x083, 405), (0x084, 28), (0x088, 376), (0x089, 377), (0x08a, 150), (0x08b, 389), (0x08c, 169), (0x08d, 362),
    (0x08e, 416), (0x08f, 417), (0x090, 396), (0x091, 383), (0x092, 379), (0x093, 386), (0x094, 174), (0x095, 138), (0x096, 384),
    (0x097, 378), (0x098, 381), (0x09a, 366), (0x09c, 402), (0x09d, 403), (0x0a0, 380), (0x0b0, 207), (0x0b1, 119), (0x0b2, 167),
    (0x0b3, 208), (0x0b4, 168), (0x0b5, 163), (0x0b6, 165), (0x0b7, 166), (0x0b8, 161), (0x0b9, 410), (0x0bc, 439), (0x0bf, 409),
    (0x0cd, 164), (0x0cf, 582), (0x0d8, 586), (0x0d9, 585), (0x0e2, 113), (0x0e5, 209), (0x0e9, 115), (0x0ea, 114), (0x0f5, 409),
    (0x181, 576), (0x182, 156), (0x183, 171), (0x184, 421), (0x185, 422), (0x186, 423), (0x187, 424), (0x188, 425), (0x189, 426),
    (0x18a, 155), (0x18b, 427), (0x18c, 428), (0x18d, 429), (0x18e, 397), (0x18f, 577), (0x190, 578), (0x191, 219), (0x192, 140),
    (0x193, 387), (0x194, 144), (0x196, 150), (0x199, 216), (0x19c, 433), (0x19e, 152), (0x19f, 579), (0x1a2, 580), (0x1a3, 407),
    (0x1a4, 412), (0x1a6, 138), (0x1a7, 235), (0x1ab, 432), (0x1ae, 374), (0x1b1, 581), (0x1b4, 144), (0x1b6, 442), (0x1b7, 392),
    (0x1b8, 393), (0x1bc, 430), (0x1bd, 358), (0x1cb, 583), (0x1cc, 596), (0x1cd, 597), (0x1ce, 598), (0x201, 181), (0x202, 134),
    (0x203, 206), (0x204, 174), (0x207, 234), (0x208, 210), (0x209, 130), (0x21a, 131), (0x21b, 133), (0x21c, 137), (0x21d, 135),
    (0x21f, 136), (0x221, 217), (0x222, 354), (0x223, 172), (0x224, 158), (0x225, 159), (0x226, 128), (0x227, 173), (0x22a, 156),
    (0x22d, 418), (0x22e, 419), (0x22f, 420), (0x232, 372), (0x233, 177), (0x234, 178), (0x23d, 176), (0x25f, 223), (0x269, 110),
    (0x26a, 111), (0x279, 182), (0x289, 232), (0x28b, 233), (0x28c, 231), (0x29d, 584), (0x29f, 120), (0x2a2, 204), (0x2c7, 608),
    (0x2c8, 609), (0x2c9, 610), (0x2ca, 611), (0x2cb, 612), (0x2cc, 613),
];

/// HID の usage (Keyboard の page) から evdev のキーの番号 (Linux の hid-input.c の hid_keyboard。0 はなし)
const UNK: u8 = KEY_UNKNOWN as u8;
#[rustfmt::skip]
static HID_KEYBOARD: [u8; 256] = [
      0,  0,  0,  0, 30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38,
     50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44,  2,  3,
      4,  5,  6,  7,  8,  9, 10, 11, 28,  1, 14, 15, 57, 12, 13, 26,
     27, 43, 43, 39, 40, 41, 51, 52, 53, 58, 59, 60, 61, 62, 63, 64,
     65, 66, 67, 68, 87, 88, 99, 70,119,110,102,104,111,107,109,106,
    105,108,103, 69, 98, 55, 74, 78, 96, 79, 80, 81, 75, 76, 77, 71,
     72, 73, 82, 83, 86,127,116,117,183,184,185,186,187,188,189,190,
    191,192,193,194,134,138,130,132,128,129,131,137,133,135,136,113,
    115,114,UNK,UNK,UNK,121,UNK, 89, 93,124, 92, 94, 95,UNK,UNK,UNK,
    122,123, 90, 91, 85,UNK,UNK,UNK,UNK,UNK,UNK,UNK,111,UNK,UNK,UNK,
    UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,
    UNK,UNK,UNK,UNK,UNK,UNK,179,180,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,
    UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,
    UNK,UNK,UNK,UNK,UNK,UNK,UNK,UNK,111,UNK,UNK,UNK,UNK,UNK,UNK,UNK,
     29, 42, 56,125, 97, 54,100,126,164,166,165,163,161,115,114,113,
    150,158,159,128,136,177,178,176,142,152,173,140,UNK,UNK,UNK,UNK,
];

/// report descriptor の上限 (Linux の HID_MAX_USAGES、report_size の 256、HID_MAX_BUFFER_SIZE の 16384 バイト)。こえたら
/// 読むのをやめる: 数も大きさも装置の言うままなので、そのまま場所をとると、さしただけで止まる
const MAX_USAGES: u32 = 12288;
const MAX_FIELD_BITS: u32 = 256;
const MAX_REPORT_BITS: u32 = (16384 - 1) * 8;
/// 1 つの装置の、値と usage の数をみな足したもの (aios がえらんだ上限: Linux は report ごとだけ)
const MAX_TOTAL: usize = 1 << 17;

/// report の中の 1 つの欄 (Input の main item ひとつ)
struct Field {
    id: u8,
    /// report のはじめ (ID のバイトのあと) からのビットの位置
    offset: u32,
    size: u32,
    count: u32,
    flags: u32,
    lmin: i32,
    lmax: i32,
    /// usage (page << 16 | id)。Variable なら値ごと、Array なら lmin からの番号ごと
    usages: Vec<u32>,
    /// evdev のあて先 (usages と同じ並び。種類 0 はあてない)
    map: Vec<(u16, u16)>,
    /// 前の値 (Variable は値ごと、Array は届いた番号)
    old: Vec<i32>,
}

/// 1 つの HID の口: 欄と、evdev に見せる能力
pub struct Report {
    fields: Vec<Field>,
    /// report の ID を使うか (使うなら report のはじめの 1 バイト)
    ids: bool,
    /// いちばん長い Input の report のバイト数 (ID もふくむ: Linux の usbhid の insize)
    pub len: usize,
    /// 種類ごとのビット (evdev の EVIOCGBIT): 種類 0 はどの種類があるか
    pub bits: crate::input::Bits,
    /// 絶対の軸 (番号と、min、max、fuzz、flat)
    pub abs: Vec<(u16, [i32; 4])>,
    /// 縦と横のホイールの 120 にたりないぶん (Linux の wheel_accumulated)
    wheel: [i32; 2],
    /// LED: evdev の番号と、出力の report の中のビットの位置。LED のあるはじめの report のものだけ (Linux の hidinput_get_led_field)
    leds: Vec<(u16, u32)>,
    /// その report の番号と、長さ (ID もふくむ)
    led_id: u8,
    led_len: usize,
}

/// HID の short item の中身 (符号なし)
fn udata(d: &[u8]) -> u32 {
    d.iter().rev().fold(0u32, |a, &b| a << 8 | b as u32)
}

/// 符号つき (Linux の item_sdata)
fn sdata(d: &[u8]) -> i32 {
    match d.len() {
        1 => d[0] as i8 as i32,
        2 => i16::from_le_bytes([d[0], d[1]]) as i32,
        4 => i32::from_le_bytes([d[0], d[1], d[2], d[3]]),
        _ => 0,
    }
}

fn set(bits: &mut Vec<u8>, n: u16) -> bool {
    let (i, b) = (n as usize / 8, 1u8 << (n % 8));
    if bits.len() <= i {
        bits.resize(i + 1, 0);
    }
    let was = bits[i] & b != 0;
    bits[i] |= b;
    was
}

fn test(bits: &[u8], n: u16) -> bool {
    bits.get(n as usize / 8).is_some_and(|b| b & (1 << (n % 8)) != 0)
}

#[derive(Clone, Copy, Default)]
struct Globals {
    page: u32,
    lmin: i32,
    lmax: i32,
    size: u32,
    count: u32,
    id: u8,
}

/// report descriptor を読む (Linux の hid_open_report と hid_parser_*)。evdev にあてられるものがないか、上限 (MAX_USAGES
/// など) をこえるなら None
pub fn parse(desc: &[u8]) -> Option<Report> {
    let mut g = Globals::default();
    let mut stack: Vec<Globals> = Vec::new();
    // local の usage (値と、4 バイトで page もふくむか)
    let (mut usages, mut umin, mut umax): (Vec<(u32, bool)>, Option<(u32, bool)>, Option<(u32, bool)>) = (Vec::new(), None, None);
    // 開いている collection (種類と usage。欄の application と physical は、いちばん内の Application と Physical のもの)
    let mut colls: Vec<(u8, u32)> = Vec::new();
    // report の種類 (Input、Output) と ID ごとの次のビットの位置 (Linux の hid_report の size: 種類ごとに別)
    let mut next: Vec<(u8, u8, u32)> = Vec::new();
    let mut r = Report { fields: Vec::new(), ids: false, len: 0, bits: Default::default(), abs: Vec::new(), wheel: [0; 2], leds: Vec::new(), led_id: 0, led_len: 0 };
    let (mut i, mut total) = (0, 0);
    while i < desc.len() {
        let b = desc[i];
        if b == 0xfe {
            // long item: とばす
            let n = *desc.get(i + 1)? as usize;
            i += 3 + n;
            continue;
        }
        let n = [0, 1, 2, 4][(b & 3) as usize];
        let d = desc.get(i + 1..i + 1 + n)?;
        i += 1 + n;
        let (tag, typ) = (b >> 4, (b >> 2) & 3);
        // 2 バイトまでの usage は、main item のときの usage page をつける
        let full = |(u, ext): (u32, bool), page: u32| if ext { u } else { page << 16 | (u & 0xffff) };
        match (typ, tag) {
            // Main: Input、Output、Collection、End Collection (Feature は数えない)
            (0, 8) | (0, 9) => {
                let flags = udata(d);
                let list: Vec<u32> = if !usages.is_empty() {
                    usages.iter().map(|&u| full(u, g.page)).collect()
                } else if let (Some(a), Some(z)) = (umin, umax) {
                    let (a, z) = (full(a, g.page), full(z, g.page));
                    (a..=z.min(a.saturating_add(MAX_USAGES - 1))).collect()
                } else {
                    Vec::new()
                };
                let slot = match next.iter_mut().find(|e| e.0 == tag && e.1 == g.id) {
                    Some(e) => e,
                    None => {
                        next.push((tag, g.id, 0));
                        next.last_mut().unwrap()
                    }
                };
                let offset = slot.2;
                // どちらも上限のうちなので、かけても足してもあふれない
                slot.2 += g.size * g.count;
                if slot.2 > MAX_REPORT_BITS {
                    return None;
                }
                if tag == 9 {
                    if flags & MAIN_CONSTANT == 0 && g.size > 0 {
                        for (k, &u) in list.iter().enumerate().take(g.count as usize) {
                            led(&mut r, u, g.id, offset + k as u32 * g.size);
                        }
                    }
                } else if flags & MAIN_CONSTANT == 0 && !list.is_empty() && g.size > 0 && g.size <= 32 && g.count > 0 {
                    total += list.len().max(g.count as usize);
                    if total > MAX_TOTAL {
                        return None;
                    }
                    let app = colls.iter().rev().find(|c| c.0 == 1).map_or(0, |c| c.1);
                    let phys = colls.iter().rev().find(|c| c.0 == 0).map_or(0, |c| c.1);
                    let mut f = Field {
                        id: g.id,
                        offset,
                        size: g.size,
                        count: g.count,
                        flags,
                        lmin: g.lmin,
                        lmax: g.lmax,
                        usages: list,
                        map: Vec::new(),
                        old: Vec::new(),
                    };
                    if flags & MAIN_VARIABLE != 0 {
                        // 値ごとの usage (足りなければ最後のものをくりかえす: Linux の hid_add_field)
                        let last = *f.usages.last().unwrap();
                        f.usages.resize(f.count as usize, last);
                    }
                    f.old = alloc::vec![0; f.count as usize];
                    f.map = f.usages.iter().map(|&u| configure(&mut r, u, flags, app, phys, g.lmin, g.lmax)).collect();
                    r.fields.push(f);
                }
                usages.clear();
                umin = None;
                umax = None;
            }
            (0, 10) => {
                let u = usages.first().or(umin.as_ref()).map_or(0, |&u| full(u, g.page));
                colls.push((udata(d) as u8, u));
                usages.clear();
                umin = None;
                umax = None;
            }
            (0, 12) => {
                colls.pop();
            }
            (0, _) => {
                usages.clear();
                umin = None;
                umax = None;
            }
            // Global
            (1, 0) => g.page = udata(d),
            (1, 1) => g.lmin = sdata(d),
            (1, 2) => g.lmax = if g.lmin < 0 { sdata(d) } else { udata(d) as i32 },
            (1, 7) => {
                g.size = udata(d);
                if g.size > MAX_FIELD_BITS {
                    return None;
                }
            }
            (1, 8) => {
                g.id = udata(d) as u8;
                r.ids = true;
            }
            (1, 9) => {
                g.count = udata(d);
                if g.count > MAX_USAGES {
                    return None;
                }
            }
            (1, 10) => stack.push(g),
            (1, 11) => g = stack.pop().unwrap_or(g),
            // Local
            (2, 0) => usages.push((udata(d), n == 4)),
            (2, 1) => umin = Some((udata(d), n == 4)),
            (2, 2) => umax = Some((udata(d), n == 4)),
            _ => {}
        }
    }
    if r.bits[0].is_empty() {
        return None;
    }
    r.len = next.iter().filter(|e| e.0 == 8).map(|e| e.2.div_ceil(8)).max().unwrap_or(0) as usize + r.ids as usize;
    r.led_len = next.iter().find(|e| (e.0, e.1) == (9, r.led_id)).map_or(0, |e| e.2.div_ceil(8) as usize + (r.led_id != 0) as usize);
    // input の芯がいつもつけるもの (Linux の input_register_device: EV_SYN、KEY_RESERVED は消す)
    set(&mut r.bits[0], EV_SYN);
    if let Some(b) = r.bits[EV_KEY as usize].first_mut() {
        *b &= !1;
    }
    Some(r)
}

/// 出力の欄の usage u が LED なら、evdev の EV_LED に (Linux の hidinput_configure_usage の HID_UP_LED。同じものの 2 つめは使わない)
fn led(r: &mut Report, u: u32, id: u8, bit: u32) {
    if u >> 16 != PAGE_LED {
        return;
    }
    let code = match u & 0xffff {
        n @ 0x01..=0x05 => n as u16 - 1,
        0x27 => 5,
        0x4c => 6,
        0x09 => 7,
        0x4b => 8,
        0x19 => 9,
        0x4d => 10,
        _ => return,
    };
    if set(&mut r.bits[EV_LED as usize], code) {
        return;
    }
    set(&mut r.bits[0], EV_LED);
    if r.leds.is_empty() {
        r.led_id = id;
    }
    if r.led_id == id {
        r.leds.push((code, bit));
    }
}

/// 番号 (Report ID) のある report の種類 (Linux の UHID_DEV_NUMBERED_*: FEATURE 1、OUTPUT 2、INPUT 4)
pub fn numbered(desc: &[u8]) -> u8 {
    let (mut i, mut id, mut flags) = (0, 0, 0);
    let mut stack = Vec::new();
    while i < desc.len() {
        let b = desc[i];
        let n = if b == 0xfe { 2 + *desc.get(i + 1).unwrap_or(&0) as usize } else { [0, 1, 2, 4][(b & 3) as usize] };
        let d = desc.get(i + 1..i + 1 + n).unwrap_or(&[]);
        match b & 0xfc {
            0x84 => id = udata(d),
            0xa4 => stack.push(id),
            0xb4 => id = stack.pop().unwrap_or(id),
            0xb0 if id != 0 => flags |= 1,
            0x90 if id != 0 => flags |= 2,
            0x80 if id != 0 => flags |= 4,
            _ => {}
        }
        i += 1 + n;
    }
    flags
}

impl Report {
    /// LED を on (evdev の番号のビット) のようにする出力の report (番号と中身。番号があれば、中身のはじめにも)。LED がなければ None
    pub fn led_report(&self, on: u16) -> Option<(u8, Vec<u8>)> {
        if self.leds.is_empty() {
            return None;
        }
        let mut b = alloc::vec![0u8; self.led_len];
        let head = (self.led_id != 0) as usize;
        if head != 0 {
            b[0] = self.led_id;
        }
        for &(_, bit) in self.leds.iter().filter(|l| on >> l.0 & 1 != 0) {
            b[head + bit as usize / 8] |= 1 << (bit % 8);
        }
        Some((self.led_id, b))
    }

    /// いちばん長い report のバイト数 (番号もふくむ)
    pub fn max_bytes(&self) -> usize {
        self.fields.iter().map(|f| (f.offset + f.size * f.count).div_ceil(8) as usize + 1).max().unwrap_or(0)
    }
}

/// 十字キーの向き (0 は真ん中、1 は上、そこから右まわり) の X と Y (Linux の hid_hat_to_axis)
const HAT: [(i32, i32); 9] = [(0, 0), (0, -1), (1, -1), (1, 0), (1, 1), (0, 1), (-1, 1), (-1, 0), (-1, -1)];

/// 1 つの usage を evdev のものにあてる (Linux の hidinput_configure_usage のうちのいくつか)。あてなければ (0, 0)
fn configure(r: &mut Report, u: u32, flags: u32, app: u32, phys: u32, lmin: i32, lmax: i32) -> (u16, u16) {
    let id = u & 0xffff;
    let (typ, code, max) = match u >> 16 {
        PAGE_KEYBOARD => {
            set(&mut r.bits[0], EV_REP);
            if id < 256 {
                if HID_KEYBOARD[id as usize] == 0 {
                    return (0, 0);
                }
                (EV_KEY, HID_KEYBOARD[id as usize] as u16, KEY_MAX)
            } else {
                (EV_KEY, KEY_UNKNOWN, KEY_MAX)
            }
        }
        PAGE_BUTTON => {
            let c = (id.wrapping_sub(1) & 0xffff) as u16;
            let base = match (app, phys) {
                (GD_MOUSE | GD_POINTER, _) => BTN_MOUSE,
                (GD_JOYSTICK | GD_GAMEPAD, _) if c > 0xf => BTN_TRIGGER_HAPPY - 0x10,
                (GD_JOYSTICK, _) => BTN_JOYSTICK,
                (GD_GAMEPAD, _) => BTN_GAMEPAD,
                (_, GD_MOUSE | GD_POINTER) => BTN_MOUSE,
                (_, GD_JOYSTICK) => BTN_JOYSTICK,
                (_, GD_GAMEPAD) => BTN_GAMEPAD,
                _ => BTN_MISC,
            };
            (EV_KEY, c.wrapping_add(base), KEY_MAX)
        }
        PAGE_SIMULATION => match id {
            0xba => (EV_ABS, 7, ABS_MAX),
            0xbb => (EV_ABS, 6, ABS_MAX),
            0xc4 => (EV_ABS, 9, ABS_MAX),
            0xc5 => (EV_ABS, 10, ABS_MAX),
            0xc8 => (EV_ABS, 8, ABS_MAX),
            _ => return (0, 0),
        },
        PAGE_GD => match id {
            0x81..=0x8f => (EV_KEY, system(id), KEY_MAX),
            0xa9 => (EV_KEY, KEY_MICMUTE, KEY_MAX),
            0xb5 => (EV_KEY, KEY_SWITCHVIDEOMODE, KEY_MAX),
            // System Control に、255 までの usage をみな並べる装置がある: 軸にしない
            _ if app == GD_SYSTEM => return (0, 0),
            0x30..=0x37 => {
                if flags & MAIN_RELATIVE != 0 {
                    (EV_REL, (id & 0xf) as u16, REL_MAX)
                } else {
                    (EV_ABS, (id & 0xf) as u16, ABS_MAX)
                }
            }
            0x38 if flags & MAIN_RELATIVE != 0 => {
                set(&mut r.bits[EV_REL as usize], REL_WHEEL);
                (EV_REL, REL_WHEEL_HI_RES, REL_MAX)
            }
            0x38 => (EV_ABS, 8, ABS_MAX),
            0x39 => (EV_ABS, ABS_HAT0X, ABS_MAX),
            0x3d => (EV_KEY, BTN_START, KEY_MAX),
            0x3e => (EV_KEY, BTN_SELECT, KEY_MAX),
            _ => return (0, 0),
        },
        PAGE_CONSUMER => match id {
            0 | 0xe0 => return (0, 0),
            // AC Pan: 横のホイール
            0x238 => {
                set(&mut r.bits[EV_REL as usize], REL_HWHEEL);
                (EV_REL, REL_HWHEEL_HI_RES, REL_MAX)
            }
            _ => (EV_KEY, HID_CONSUMER.binary_search_by_key(&id, |e| e.0 as u32).map_or(KEY_UNKNOWN, |i| HID_CONSUMER[i].1), KEY_MAX),
        },
        _ => return (0, 0),
    };
    // 同じものが前にあった (Linux の HID_STAT_DUP_DETECTED)。キーボードと Consumer のキーは、いくつあってもいい
    // (map_key_clear)
    let many = matches!(u >> 16, PAGE_KEYBOARD | PAGE_CONSUMER) || u >> 16 == PAGE_GD && typ == EV_KEY;
    if code > max || (set(&mut r.bits[typ as usize], code) && !many) {
        return (0, 0);
    }
    set(&mut r.bits[0], typ);
    if u == GD_HAT && lmin < lmax {
        // 向きを X と Y に (process)
        set(&mut r.bits[EV_ABS as usize], ABS_HAT0X + 1);
        r.abs.extend([(ABS_HAT0X, [-1, 1, 0, 0]), (ABS_HAT0X + 1, [-1, 1, 0, 0])]);
    } else if typ == EV_ABS {
        // スティックのゆれと、真ん中のあそび (Linux の input_set_abs_params)
        let n = if matches!(app, GD_JOYSTICK | GD_GAMEPAD) { lmax.wrapping_sub(lmin) } else { 0 };
        r.abs.push((code, [lmin, lmax, n >> 8, n >> 4]));
    }
    if typ == EV_KEY {
        set(&mut r.bits[0], EV_MSC);
        set(&mut r.bits[EV_MSC as usize], MSC_SCAN);
    }
    (typ, code)
}

/// System Control の usage id のキー (Linux の hidinput_configure_usage)
fn system(id: u32) -> u16 {
    match id & 0xf {
        1 => 116,
        2 => 142,
        3 => 143,
        4 => 0x1b6,
        5 => 139,
        6 => 148,
        7 => 138,
        8 => 174,
        9 => 0x161,
        10 => 106,
        11 => 105,
        12 => 103,
        13 => 108,
        14 => 0x164,
        _ => 0x198,
    }
}

/// report の bits ビット目から n ビット (小さい方から)
fn extract(data: &[u8], bit: u32, n: u32) -> u32 {
    let mut v: u64 = 0;
    let first = (bit / 8) as usize;
    for k in 0..((bit % 8 + n).div_ceil(8) as usize).min(5) {
        v |= (*data.get(first + k).unwrap_or(&0) as u64) << (8 * k);
    }
    ((v >> (bit % 8)) & ((1u64 << n) - 1)) as u32
}

fn value(f: &Field, raw: u32) -> i32 {
    if f.lmin < 0 && f.size < 32 {
        // 符号をのばす
        let s = 32 - f.size;
        ((raw << s) as i32) >> s
    } else {
        raw as i32
    }
}

/// 届いた report から evdev のできごと (種類、番号、値) を作る (Linux の hid_input_report と hidinput_hid_event)。
/// keys は evdev のいまのキーの様子 (変わったときだけ出す)、abs はいまの軸の値
pub fn process(r: &mut Report, data: &[u8], keys: &mut Vec<u8>, absv: &mut [i32; 64], out: &mut Vec<(u16, u16, i32)>) {
    let (id, body) = if r.ids {
        match data.split_first() {
            Some((&id, b)) => (id, b),
            None => return,
        }
    } else {
        (0, data)
    };
    let mut wheel = r.wheel;
    let abs = &r.abs;
    let mut emit = |typ: u16, code: u16, v: i32, scan: u32, out: &mut Vec<(u16, u16, i32)>| match typ {
        EV_KEY => {
            if code == 0 || test(keys, code) == (v != 0) {
                return;
            }
            out.push((EV_MSC, MSC_SCAN, scan as i32));
            out.push((EV_KEY, code, (v != 0) as i32));
            if v != 0 {
                set(keys, code);
            } else if let Some(b) = keys.get_mut(code as usize / 8) {
                *b &= !(1 << (code % 8));
            }
        }
        EV_REL if matches!(code, REL_WHEEL_HI_RES | REL_HWHEEL_HI_RES) => {
            if v == 0 {
                return;
            }
            let (w, whole) = if code == REL_WHEEL_HI_RES { (&mut wheel[0], REL_WHEEL) } else { (&mut wheel[1], REL_HWHEEL) };
            let hi = v * 120;
            *w += hi;
            let lo = *w / 120;
            *w -= lo * 120;
            if lo != 0 {
                out.push((EV_REL, whole, lo));
            }
            out.push((EV_REL, code, hi));
        }
        EV_REL => {
            if v != 0 {
                out.push((EV_REL, code, v));
            }
        }
        EV_ABS => {
            let a = &mut absv[code as usize & 63];
            let v = crate::input::defuzz(v, *a, abs.iter().find(|x| x.0 == code).map_or(0, |x| x.1[2]));
            if *a != v {
                *a = v;
                out.push((EV_ABS, code, v));
            }
        }
        _ => {}
    };
    for f in r.fields.iter_mut().filter(|f| f.id == id) {
        if f.offset + f.size * f.count > body.len() as u32 * 8 {
            continue;
        }
        let vals: Vec<i32> = (0..f.count).map(|k| value(f, extract(body, f.offset + k * f.size, f.size))).collect();
        if f.flags & MAIN_VARIABLE != 0 {
            for (k, &v) in vals.iter().enumerate() {
                let (typ, code) = f.map[k];
                // 十字キー: 上から右まわりの向き (範囲の外は真ん中) を X と Y に
                if typ == EV_ABS && f.usages[k] == GD_HAT && f.lmin < f.lmax {
                    let dir = (v as i64 - f.lmin as i64) * 8 / (f.lmax as i64 - f.lmin as i64 + 1) + 1;
                    let (x, y) = *HAT.get(dir as usize).unwrap_or(&HAT[0]);
                    emit(EV_ABS, code, x, 0, out);
                    emit(EV_ABS, code + 1, y, 0, out);
                    continue;
                }
                // 変わらない軸の値は捨てる (fuzz で寄せたあとの値を、くりかえし寄せない)
                if typ == EV_ABS && f.old[k] == v {
                    continue;
                }
                // 範囲の外の値: 「値なし」のあるもの (Null State) は捨て、ほかは端に (Linux の hidinput_hid_event)
                let v = if f.lmin >= f.lmax {
                    v
                } else if f.flags & MAIN_NULL_STATE != 0 && !(f.lmin..=f.lmax).contains(&v) {
                    continue;
                } else {
                    v.clamp(f.lmin, f.lmax)
                };
                emit(typ, code, v, f.usages[k], out);
            }
        } else {
            // Array: 消えたものを離し、新しいものを押す (Linux の hid_input_array_field)
            let ok = |v: i32| v >= f.lmin && v <= f.lmax && ((v - f.lmin) as usize) < f.usages.len();
            // ErrorRollOver (押されたキーが多すぎる) の report は捨てる
            if vals.iter().any(|&v| ok(v) && f.usages[(v - f.lmin) as usize] == PAGE_KEYBOARD << 16 | 1) {
                continue;
            }
            for k in 0..f.count as usize {
                let (o, n) = (f.old[k], vals[k]);
                if ok(o) && !vals.contains(&o) {
                    let (typ, code) = f.map[(o - f.lmin) as usize];
                    emit(typ, code, 0, f.usages[(o - f.lmin) as usize], out);
                }
                if ok(n) && !f.old.contains(&n) {
                    let (typ, code) = f.map[(n - f.lmin) as usize];
                    emit(typ, code, 1, f.usages[(n - f.lmin) as usize], out);
                }
            }
        }
        f.old = vals;
    }
    r.wheel = wheel;
}
