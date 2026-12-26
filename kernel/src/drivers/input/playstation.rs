// PS5 のコントローラー (DualSense と DualSense Edge。Linux の drivers/hid/hid-playstation.c)。uhid.rs が作った Bluetooth の
// 装置につく
// - はじめに feature の report を 3 つ聞く (0x09 は本体の番地、0x20 はファームウェアの版、0x05 は動きのセンサーの
//   ならし)。聞くと、コントローラーは小さな report (0x01) をやめて、ぜんぶ入った report (0x31。終わりに CRC32) を送る
// - 入力は /dev/input/eventN 1 つ: スティック (ABS_X、Y、RX、RY: 0〜255)、L2 と R2 (ABS_Z、RZ)、十字 (ABS_HAT0X、HAT0Y)、
//   ボタン (BTN_SOUTH は ×、BTN_EAST は ○、BTN_NORTH は △、BTN_WEST は □ ...)。id の version は 0x8000 をたす (ゲームの
//   ライブラリが、hid-generic のならびと見分ける)
// - 出力 (0x31) は、震え、ライトバー (青)、プレイヤーの LED (1 人目は真ん中)、マイクを消す LED (ボタンを押すたび)
// まだ: USB のケーブルでつないだとき、動きのセンサー、タッチパッド、ヘッドホンのジャック、/sys の LED と電池
use crate::input::Caps;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

const BUS_BLUETOOTH: u16 = 5;
const SONY: u16 = 0x054c;
const DUALSENSE: u16 = 0x0ce6;
const DUALSENSE_EDGE: u16 = 0x0df2;

/// 聞く feature の report (番号と大きさ)
const FEATURES: [(u8, usize); 3] = [(0x09, 20), (0x20, 64), (0x05, 41)];

// report の CRC32 のはじめに入れる 1 バイト (Linux の PS_INPUT_CRC32_SEED など)
const SEED_INPUT: u8 = 0xa1;
const SEED_OUTPUT: u8 = 0xa2;
const SEED_FEATURE: u8 = 0xa3;

const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const EV_FF: u16 = 0x15;
const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_NORTH: u16 = 0x133;
const BTN_WEST: u16 = 0x134;
const BTN_MODE: u16 = 0x13c;
const BTN_TRIGGER_HAPPY1: u16 = 0x2c0;
/// buttons[0] の上の 4 ビット、buttons[1] の 8 ビット (L1、R1、L2、R2、Create、Options、L3、R3)
const FACE: [u16; 4] = [BTN_WEST, BTN_SOUTH, BTN_EAST, BTN_NORTH];
const SIDE: [u16; 8] = [0x136, 0x137, 0x138, 0x139, 0x13a, 0x13b, 0x13d, 0x13e];
const HAT0X: u16 = 0x10;
/// FF_PERIODIC、FF_RUMBLE と波 (SQUARE、TRIANGLE、SINE)、FF_GAIN (Linux の input_ff_create_memless)
const FF: [u16; 6] = [0x50, 0x51, 0x58, 0x59, 0x5a, 0x60];
const HAT: [(i32, i32); 8] = [(0, -1), (1, -1), (1, 0), (1, 1), (0, 1), (-1, 1), (-1, 0), (-1, -1)];

/// プレイヤーの番号 (つないだ順)
static PLAYERS: AtomicU32 = AtomicU32::new(0);

pub struct Ps {
    id: [u16; 4],
    /// FEATURES のどこまで聞いたか
    step: usize,
    mac: [u8; 6],
    /// 新しい震えかた (版 2.21 から)
    vibration2: bool,
    player: Option<u32>,
    /// 出力の report の番号
    seq: u8,
    mic_button: bool,
    mic_muted: bool,
}

fn crc32(seed: u8, data: &[u8]) -> u32 {
    !core::iter::once(&seed).chain(data).fold(!0u32, |c, &b| (0..8).fold(c ^ b as u32, |c, _| c >> 1 ^ if c & 1 != 0 { 0xedb8_8320 } else { 0 }))
}

/// 終わりの 4 バイトが CRC32
fn sealed(seed: u8, b: &[u8]) -> bool {
    b.split_last_chunk::<4>().is_some_and(|(d, c)| crc32(seed, d) == u32::from_le_bytes(*c))
}

impl Ps {
    pub fn matches(id: [u16; 4]) -> bool {
        id[0] == BUS_BLUETOOTH && id[1] == SONY && matches!(id[2], DUALSENSE | DUALSENSE_EDGE)
    }

    pub fn new(id: [u16; 4]) -> Ps {
        let id = [id[0], id[1], id[2], id[3] | 0x8000];
        Ps { id, step: 0, mac: [0; 6], vibration2: id[2] == DUALSENSE_EDGE, player: None, seq: 0, mic_button: false, mic_muted: false }
    }

    /// つぎに聞く feature の report
    pub fn want(&self) -> Option<u8> {
        FEATURES.get(self.step).map(|f| f.0)
    }

    /// feature の答え。大きさ、番号、CRC32 があっていれば true
    pub fn reply(&mut self, b: &[u8]) -> bool {
        let Some(&(num, size)) = FEATURES.get(self.step) else { return true };
        if b.len() != size || b[0] != num || !sealed(SEED_FEATURE, b) {
            return false;
        }
        match num {
            0x09 => self.mac.copy_from_slice(&b[1..7]),
            0x20 => {
                let at = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
                self.vibration2 |= at(44) as u16 >= 2 << 8 | 21;
                println!("playstation: DualSense hw_version={:#010x} fw_version={:#010x}", at(24), at(28));
            }
            _ => {}
        }
        self.step += 1;
        true
    }

    /// 本体の番地 (Linux の %pMR)
    pub fn uniq(&self) -> String {
        let m = self.mac;
        format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[5], m[4], m[3], m[2], m[1], m[0])
    }

    pub fn caps(&self) -> Caps {
        let mut c = Caps { id: self.id, ..Default::default() };
        let mut set = |t: u16, codes: &[u16]| {
            for (t, n) in core::iter::once((0, t)).chain(codes.iter().map(|&n| (t, n))) {
                let b = &mut c.bits[t as usize];
                let i = n as usize / 8;
                b.resize(b.len().max(i + 1), 0);
                b[i] |= 1 << (n % 8);
            }
        };
        set(0, &[0]);
        set(EV_KEY, &FACE);
        set(EV_KEY, &SIDE);
        set(EV_KEY, &[BTN_MODE]);
        if self.id[2] == DUALSENSE_EDGE {
            set(EV_KEY, &core::array::from_fn::<u16, 4, _>(|i| BTN_TRIGGER_HAPPY1 + i as u16));
        }
        set(EV_ABS, &[0, 1, 2, 3, 4, 5, HAT0X, HAT0X + 1]);
        set(EV_FF, &FF);
        c.abs = (0..6).map(|a| (a, [0, 255, 0, 0])).chain([(HAT0X, [-1, 1, 0, 0]), (HAT0X + 1, [-1, 1, 0, 0])]).collect();
        c.rest = [0, 1, 3, 4].map(|a| (a, 128)).into();
        c
    }

    /// 出力の report (common は 47 バイト: Linux の dualsense_output_report_common)
    fn output(&mut self, common: [u8; 47]) -> Vec<u8> {
        let mut b = alloc::vec![0u8; 78];
        // 番号、seq (上の 4 ビット)、tag
        b[..3].copy_from_slice(&[0x31, self.seq << 4, 0x10]);
        self.seq = (self.seq + 1) & 15;
        b[3..50].copy_from_slice(&common);
        let c = crc32(SEED_OUTPUT, &b[..74]);
        b[74..].copy_from_slice(&c.to_le_bytes());
        b
    }

    /// はじめに送るもの: ライトバーをいちど消して、青に。プレイヤーの LED
    pub fn start(&mut self) -> [Vec<u8>; 2] {
        let mut off = [0u8; 47];
        // valid_flag2 の LIGHTBAR_SETUP_CONTROL_ENABLE、lightbar_setup の LIGHT_OUT
        (off[38], off[41]) = (1 << 1, 1 << 1);
        let used = PLAYERS.load(Ordering::Relaxed);
        let n = (!used).trailing_zeros().min(31);
        PLAYERS.fetch_or(1 << n, Ordering::Relaxed);
        self.player = Some(n);
        let mut on = [0u8; 47];
        // valid_flag1 の LIGHTBAR と PLAYER_INDICATOR、player_leds、lightbar の赤、緑、青
        on[1] = 1 << 2 | 1 << 4;
        on[43] = [0b00100, 0b01010, 0b10101, 0b11011, 0b11111][n as usize % 5];
        on[46] = 128;
        [self.output(off), self.output(on)]
    }

    pub fn rumble(&mut self, strong: u16, weak: u16) -> Vec<u8> {
        let mut c = [0u8; 47];
        // HAPTICS_SELECT と COMPATIBLE_VIBRATION (新しい版は valid_flag2 のほう)
        c[0] = 1 << 1 | if self.vibration2 { 0 } else { 1 };
        c[38] = if self.vibration2 { 1 << 2 } else { 0 };
        (c[2], c[3]) = ((weak / 256) as u8, (strong / 256) as u8);
        self.output(c)
    }

    /// 届いた report から、入力のイベントと、送るもの (マイクを消す LED)
    pub fn input(&mut self, b: &[u8]) -> (Vec<(u16, u16, i32)>, Option<Vec<u8>>) {
        if b.len() != 78 || b[0] != 0x31 || !sealed(SEED_INPUT, b) {
            return (Vec::new(), None);
        }
        let d = &b[2..];
        let btn = &d[7..11];
        let mut v: Vec<(u16, u16, i32)> = [(0, 0), (1, 1), (3, 2), (4, 3), (2, 4), (5, 5)].map(|(a, i)| (EV_ABS, a, d[i] as i32)).into();
        let hat = HAT.get(btn[0] as usize & 15).copied().unwrap_or((0, 0));
        v.extend([(EV_ABS, HAT0X, hat.0), (EV_ABS, HAT0X + 1, hat.1)]);
        let on = |b: u8, i: usize| (b >> i & 1) as i32;
        v.extend((0..4).map(|i| (EV_KEY, FACE[i], on(btn[0], 4 + i))));
        v.extend((0..8).map(|i| (EV_KEY, SIDE[i], on(btn[1], i))));
        v.push((EV_KEY, BTN_MODE, on(btn[2], 0)));
        if self.id[2] == DUALSENSE_EDGE {
            v.extend((0..4).map(|i| (EV_KEY, BTN_TRIGGER_HAPPY1 + i as u16, on(btn[2], 4 + i))));
        }
        let was = core::mem::replace(&mut self.mic_button, on(btn[2], 2) != 0);
        let out = (self.mic_button && !was).then(|| {
            self.mic_muted = !self.mic_muted;
            let mut c = [0u8; 47];
            // valid_flag1 の MIC_MUTE_LED と POWER_SAVE、mute_button_led、power_save_control の MIC_MUTE
            c[1] = 1 << 0 | 1 << 1;
            (c[8], c[9]) = (self.mic_muted as u8, (self.mic_muted as u8) << 4);
            self.output(c)
        });
        (v, out)
    }
}

impl Drop for Ps {
    fn drop(&mut self) {
        if let Some(n) = self.player {
            PLAYERS.fetch_and(!(1 << n), Ordering::Relaxed);
        }
    }
}
