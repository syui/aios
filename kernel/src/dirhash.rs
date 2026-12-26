// Copyright 2026 syui

// ai/lang の kernel/dirhash (f21011924) から tool/rust.py が書き出したもの。ここは直さず、あちらを直す

//! ext4 の dir_index の、名前のハッシュ (Linux の fs/ext4/hash.c)。aikernel の kernel/src/htree.rs が使う。
//!
//! 契約の言う意味は specs/Lib.antt で、その意味は proofs/Vectors.antt が、e2fsprogs の debugfs (dx_hash) の出した数で確かめる。
//! [lockless] は、aikernel の大きなロックなしで動く道の印 (ai/os の test/lockless.py が見る)。

/// 1 バイトを 32 ビットに。signed なら、128 からは負の数 (C の signed char)
// [lockless]
#[inline]
fn wide(signed: bool, c: u8) -> u32 {
    if signed && c >= 128 { c as u32 + 0xffff_ff00 } else { c as u32 }
}

/// 足りないところに入れるもの: のこりの長さを 4 つならべたもの
// [lockless]
fn padding(long: usize) -> u32 {
    let one = (long % 0x1_0000_0000) as u32;
    let two = one | (one << 8);
    two | (two << 16)
}

/// 名前の at バイトめからの 4 バイトを、詰めものから始めて、上から順に入れた語
// [lockless]
fn word(signed: bool, name: &[u8], pad: u32, at: usize) -> u32 {
    if at >= name.len() {
        return pad;
    }
    let to = if name.len() - at < 4 { name.len() } else { at + 4 };
    let mut value = pad;
    for &c in &name[at..to] {
        value = (value << 8).wrapping_add(wide(signed, c));
    }
    value
}

/// half MD4 の 1 回。まぜたもの (mixed) と語を a に足して回し、4 つを 1 つずらす
// [lockless]
#[inline]
fn step(v: &mut [u32; 4], mixed: u32, x: u32, by: u32) {
    let turned = v[0].wrapping_add(mixed).wrapping_add(x).rotate_left(by);
    *v = [v[3], turned, v[1], v[2]];
}

// [lockless]
#[inline]
fn choose(v: &mut [u32; 4], x: u32, by: u32) {
    step(v, v[3] ^ (v[1] & (v[2] ^ v[3])), x, by);
}

// [lockless]
#[inline]
fn major(v: &mut [u32; 4], x: u32, by: u32) {
    step(v, (v[1] & v[2]).wrapping_add((v[1] ^ v[2]) & v[3]), x.wrapping_add(0x5a82_7999), by);
}

// [lockless]
#[inline]
fn parity(v: &mut [u32; 4], x: u32, by: u32) {
    step(v, v[1] ^ v[2] ^ v[3], x.wrapping_add(0x6ed9_eba1), by);
}

// [lockless]
#[inline]
fn first(v: &mut [u32; 4], x: &[u32; 8]) {
    choose(v, x[0], 3);
    choose(v, x[1], 7);
    choose(v, x[2], 11);
    choose(v, x[3], 19);
    choose(v, x[4], 3);
    choose(v, x[5], 7);
    choose(v, x[6], 11);
    choose(v, x[7], 19);
}

// [lockless]
#[inline]
fn second(v: &mut [u32; 4], x: &[u32; 8]) {
    major(v, x[1], 3);
    major(v, x[3], 5);
    major(v, x[5], 9);
    major(v, x[7], 13);
    major(v, x[0], 3);
    major(v, x[2], 5);
    major(v, x[4], 9);
    major(v, x[6], 13);
}

// [lockless]
#[inline]
fn third(v: &mut [u32; 4], x: &[u32; 8]) {
    parity(v, x[3], 3);
    parity(v, x[7], 9);
    parity(v, x[2], 11);
    parity(v, x[6], 15);
    parity(v, x[1], 3);
    parity(v, x[5], 9);
    parity(v, x[0], 11);
    parity(v, x[4], 15);
}

/// 8 語を、いまの 4 語にまぜる
// [lockless]
fn half_md4(h: &mut [u32; 4], x: &[u32; 8]) {
    let mut v = *h;
    first(&mut v, x);
    second(&mut v, x);
    third(&mut v, x);
    *h = [h[0].wrapping_add(v[0]), h[1].wrapping_add(v[1]), h[2].wrapping_add(v[2]), h[3].wrapping_add(v[3])];
}

// [lockless]
#[inline]
fn stir(v: u32, sum: u32, key1: u32, key2: u32) -> u32 {
    (v << 4).wrapping_add(key1) ^ v.wrapping_add(sum) ^ (v >> 5).wrapping_add(key2)
}

/// 4 語を、いまの 4 語の前の 2 つにまぜる
// [lockless]
fn tea(h: &mut [u32; 4], x: &[u32; 4]) {
    let mut v = [0, h[0], h[1]];
    for _round in 0..16usize {
        let sum = v[0].wrapping_add(0x9e37_79b9);
        let b0 = v[1].wrapping_add(stir(v[2], sum, x[0], x[1]));
        let b1 = v[2].wrapping_add(stir(b0, sum, x[2], x[3]));
        v = [sum, b0, b1];
    }
    *h = [h[0].wrapping_add(v[1]), h[1].wrapping_add(v[2]), h[2], h[3]];
}

/// 前からある形
// [lockless]
fn legacy(signed: bool, name: &[u8]) -> u32 {
    let (mut now, mut before) = (0x12a3_fe2d_u32, 0x37ab_e8f9_u32);
    for &c in name {
        let hash = before.wrapping_add(now ^ wide(signed, c).wrapping_mul(7_152_373));
        before = now;
        now = if hash >= 0x8000_0000 { hash - 0x7fff_ffff } else { hash };
    }
    now << 1
}

/// 下の 1 ビットは 0。いちばん大きいものは、索引の終わりの印なので、1 つ前に
// [lockless]
fn trim(hash: u32) -> u32 {
    let even = hash - hash % 2;
    if even == 0xffff_fffe { 0xffff_fffc } else { even }
}

/// (ハッシュ, 小さいハッシュ)。Linux の ext4fs_dirhash の hash と minor_hash。version は 0 が前からある形、1 が half MD4、ほかは TEA
// [lockless]
pub fn dirhash2(name: &[u8], version: u8, unsigned: bool, seed: &[u32; 4]) -> (u32, u32) {
    let signed = !unsigned;
    if version == 0 {
        return (trim(legacy(signed, name)), 0);
    }
    let plain = seed[0] == 0 && seed[1] == 0 && seed[2] == 0 && seed[3] == 0;
    let mut h = if plain { [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476] } else { *seed };
    if version == 1 {
        for i in 0..name.len().div_ceil(32) {
            let rest = &name[32 * i..];
            let pad = padding(rest.len());
            half_md4(&mut h, &[
                word(signed, rest, pad, 0), word(signed, rest, pad, 4), word(signed, rest, pad, 8), word(signed, rest, pad, 12),
                word(signed, rest, pad, 16), word(signed, rest, pad, 20), word(signed, rest, pad, 24), word(signed, rest, pad, 28),
            ]);
        }
        (trim(h[1]), h[2])
    } else {
        for j in 0..name.len().div_ceil(16) {
            let rest = &name[16 * j..];
            let pad = padding(rest.len());
            tea(&mut h, &[word(signed, rest, pad, 0), word(signed, rest, pad, 4), word(signed, rest, pad, 8), word(signed, rest, pad, 12)]);
        }
        (trim(h[0]), h[1])
    }
}
