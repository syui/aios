// 画面のコンソールのキーボード (Linux の drivers/tty/vt/keyboard.c と defkeymap.map の、US の並び): コンソールが画面にあるあいだ
// (fbcon.rs。シリアルの口のない PC)、キーを字にしてコンソールの端末の入力に。GPU のドライバが画面を持つか、だれかが EVIOCGRAB
// したら渡さない。CapsLock の明かりは、どのキーボードにもつける (input.rs の caps_led)。まだ: ほかの並び
use crate::tty;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};

/// 押しているもの: 左右の Shift (1、2)、Ctrl (4、8)、Alt (16、32)。CapsLock (64) は入っているか
static MODS: AtomicU8 = AtomicU8::new(0);
const SHIFT: u8 = 3;
const CTRL: u8 = 12;
const ALT: u8 = 48;
const CAPS: u8 = 64;
/// CapsLock が変わって、まだ明かりをつけたり消したりしていない (key は、装置のできごとを配っている途中に呼ばれる)
static CHANGED: AtomicBool = AtomicBool::new(false);

/// KEY_ESC (1) から KEY_SPACE (57) まで。0 は字のないキー
const PLAIN: &[u8; 57] = b"\x1b1234567890-=\x7f\tqwertyuiop[]\r\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
const UPPER: &[u8; 57] = b"\x1b!@#$%^&*()_+\x7f\tQWERTYUIOP{}\r\0ASDFGHJKL:\"~\0|ZXCVBNM<>?\0*\0 ";

/// 字でないキーの並び
fn sequence(code: u16) -> &'static [u8] {
    match code {
        96 => b"\r",
        98 => b"/",
        102 => b"\x1b[1~",
        103 => b"\x1b[A",
        104 => b"\x1b[5~",
        105 => b"\x1b[D",
        106 => b"\x1b[C",
        107 => b"\x1b[4~",
        108 => b"\x1b[B",
        109 => b"\x1b[6~",
        110 => b"\x1b[2~",
        111 => b"\x1b[3~",
        // テンキー (いつも数)
        71..=83 => &b"789-456+1230."[code as usize - 71..][..1],
        _ => b"",
    }
}

/// CapsLock が入っているか
pub fn caps() -> bool {
    MODS.load(Relaxed) & CAPS != 0
}

/// まえに聞いてから、CapsLock が変わったか
pub fn caps_changed() -> bool {
    CHANGED.load(Relaxed) && CHANGED.swap(false, Relaxed)
}

/// evdev のキー (v は 1 が押した、2 がくり返し、0 が放した)
pub fn key(code: u16, v: i32) {
    let held = match code {
        42 => 1,
        54 => 2,
        29 => 4,
        97 => 8,
        56 => 16,
        100 => 32,
        _ => 0,
    };
    if held != 0 {
        if v != 0 { MODS.fetch_or(held, Relaxed) } else { MODS.fetch_and(!held, Relaxed) };
        return;
    }
    if v == 0 || !crate::fbcon::shown() {
        return;
    }
    if code == 58 {
        if v == 1 {
            MODS.fetch_xor(CAPS, Relaxed);
            CHANGED.store(true, Relaxed);
        }
        return;
    }
    let m = MODS.load(Relaxed);
    let at = (code as usize).wrapping_sub(1);
    let mut c = PLAIN.get(at).copied().unwrap_or(0);
    if c == 0 || matches!(code, 71..=83) {
        return put(m, sequence(code));
    }
    if (m & SHIFT != 0) != (m & CAPS != 0 && c.is_ascii_lowercase()) {
        c = UPPER[at];
    }
    if m & CTRL != 0 {
        c = match c {
            b' ' | b'2' => 0,
            b'@'..=b'~' => c & 0x1f,
            b'/' => 0x1f,
            _ => c,
        };
    }
    put(m, &[c]);
}

/// 端末へ。Alt は ESC を前に
fn put(m: u8, s: &[u8]) {
    let esc: &[u8] = if m & ALT != 0 && !s.is_empty() { b"\x1b" } else { b"" };
    for &c in esc.iter().chain(s) {
        if tty::console_room() {
            tty::console_input(c);
        }
    }
}
