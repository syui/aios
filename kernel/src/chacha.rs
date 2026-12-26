// Copyright 2026 syui

// ai/lang の kernel/chacha (be453d7cc) から tool/rust.py が書き出したもの。ここは直さず、あちらを直す

//! ChaCha20 (RFC 8439) のブロック関数。aikernel の kernel/src/crypto.rs が使う (乱数の鍵の流れ)。
//!
//! 契約の言う仕様は specs/Lib.antt で、その仕様は proofs/Vectors.antt が RFC の例 (2.1.1、2.3.2) で確かめる。
//! 使いおわった状態を消すこと (volatile の書きこみ) は、ailang にまだない。だから、まぜる場所は呼ぶ側が渡して、呼ぶ側が消す。
//! [lockless] は、aikernel の大きなロックなしで動く道の印 (ai/os の test/lockless.py が見る)。

/// 鍵や nonce の at バイト目からの 4 バイトを、小さい桁から読む
// [lockless]
fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// 状態 (16 語): 定数 4 語、鍵 8 語、数え (12 語め)、nonce 3 語
// [lockless]
pub fn chacha_state(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u32; 16] {
    let (k, n): (&[u8], &[u8]) = (key, nonce);
    [
        0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574,
        le32(k, 0), le32(k, 4), le32(k, 8), le32(k, 12),
        le32(k, 16), le32(k, 20), le32(k, 24), le32(k, 28),
        counter, le32(n, 0), le32(n, 4), le32(n, 8),
    ]
}

/// x[a] += x[b]; x[d] = (x[d] ^ x[a]) <<< by
// [lockless]
#[inline]
fn turn(x: &mut [u32; 16], a: usize, b: usize, d: usize, by: u32) {
    x[a] = x[a].wrapping_add(x[b]);
    x[d] = (x[d] ^ x[a]).rotate_left(by);
}

// [lockless]
#[inline]
fn quarter(x: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    turn(x, a, b, d, 16);
    turn(x, c, d, b, 12);
    turn(x, a, b, d, 8);
    turn(x, c, d, b, 7);
}

/// 縦の 4 つと、斜めの 4 つ (2 ラウンド)
// [lockless]
#[inline]
fn double_round(x: &mut [u32; 16]) {
    quarter(x, 0, 4, 8, 12);
    quarter(x, 1, 5, 9, 13);
    quarter(x, 2, 6, 10, 14);
    quarter(x, 3, 7, 11, 15);
    quarter(x, 0, 5, 10, 15);
    quarter(x, 1, 6, 11, 12);
    quarter(x, 2, 7, 8, 13);
    quarter(x, 3, 4, 9, 14);
}

/// 語 w を、out の i 語めのところに、小さい桁から書く
// [lockless]
#[inline]
fn put(out: &mut [u8; 64], i: usize, w: u32) {
    let [a, b, c, d] = w.to_le_bytes();
    let at = 4 * i;
    out[at] = a;
    out[at + 1] = b;
    out[at + 2] = c;
    out[at + 3] = d;
}

/// ChaCha20 の 1 ブロック (64 バイト) を out に。数え (12 語め) を 1 進める (13 語めへのくり上げは呼ぶ側)。
/// x は、まぜる場所。何が入っていてもよい。鍵からできたものがのこるので、呼ぶ側が消す
// [lockless]
#[inline]
pub fn chacha20_block(s: &mut [u32; 16], x: &mut [u32; 16], out: &mut [u8; 64]) {
    *x = *s;
    for _round in 0..10usize {
        double_round(x);
    }
    for i in 0..16 {
        put(out, i, x[i].wrapping_add(s[i]));
    }
    s[12] = s[12].wrapping_add(1);
}
