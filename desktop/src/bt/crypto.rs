// Bluetooth LE のペアリング (Core Specification Vol 3 Part H 2.2) の計算。AES-128 と、その上の CMAC、c1、s1、f4、f5、f6。
// 楕円曲線 (P-256) はコントローラーが計算する。引数と答えはどれも空を飛ぶときのならび (小さい桁から)
#![allow(dead_code)]

pub type Key = [u8; 16];

fn xtime(a: u8) -> u8 {
    a << 1 ^ if a & 0x80 != 0 { 0x1b } else { 0 }
}

fn sbox() -> [u8; 256] {
    let mut s = [0u8; 256];
    let (mut p, mut q) = (1u8, 1u8);
    loop {
        // p は 3 をかけ、q は 3 でわる
        p ^= xtime(p);
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        s[p as usize] = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4) ^ 0x63;
        if p == 1 {
            break;
        }
    }
    s[0] = 0x63;
    s
}

/// AES-128 (大きい桁から)
fn aes(key: &Key, m: &Key) -> Key {
    let s = sbox();
    let mut k = *key;
    let mut b: Key = std::array::from_fn(|i| m[i] ^ k[i]);
    let mut rcon = 1u8;
    for round in 1..=10 {
        let t = [s[k[13] as usize] ^ rcon, s[k[14] as usize], s[k[15] as usize], s[k[12] as usize]];
        rcon = xtime(rcon);
        for i in 0..16 {
            k[i] ^= if i < 4 { t[i] } else { k[i - 4] };
        }
        // SubBytes と ShiftRows
        let c: Key = std::array::from_fn(|i| s[b[(i + 4 * (i % 4)) % 16] as usize]);
        for i in 0..16 {
            let (col, r) = (i / 4 * 4, i % 4);
            let at = |n: usize| c[col + (r + n) % 4];
            b[i] = k[i] ^ if round == 10 { c[i] } else { xtime(at(0)) ^ xtime(at(1)) ^ at(1) ^ at(2) ^ at(3) };
        }
    }
    b
}

fn rev<const N: usize>(mut a: [u8; N]) -> [u8; N] {
    a.reverse();
    a
}

fn cmac(key: &Key, m: &[u8]) -> Key {
    let dbl = |a: Key| -> Key {
        let v = u128::from_be_bytes(a);
        (v << 1 ^ if v >> 127 != 0 { 0x87 } else { 0 }).to_be_bytes()
    };
    let k1 = dbl(aes(key, &[0; 16]));
    let whole = !m.is_empty() && m.len() % 16 == 0;
    let mut m = m.to_vec();
    if !whole {
        m.push(0x80);
        m.resize(m.len().next_multiple_of(16), 0);
    }
    let last = if whole { k1 } else { dbl(k1) };
    let n = m.len();
    m[n - 16..].iter_mut().zip(last).for_each(|(a, b)| *a ^= b);
    m.chunks(16).fold([0; 16], |x, c| aes(key, &std::array::from_fn(|i| x[i] ^ c[i])))
}

fn cat(parts: &[&[u8]]) -> Vec<u8> {
    // 小さい桁からのものを、それぞれ逆にしてつなぐ
    parts.iter().flat_map(|p| p.iter().rev().copied()).collect()
}

/// 番地 (種類と 6 バイト)
pub type Who = (u8, [u8; 6]);

fn who(a: Who) -> [u8; 7] {
    let mut b = [0; 7];
    b[..6].copy_from_slice(&a.1);
    b[6] = a.0;
    b
}

pub fn c1(k: &Key, r: &Key, preq: &[u8; 7], pres: &[u8; 7], ia: Who, ra: Who) -> Key {
    let k = rev(*k);
    let p1 = cat(&[pres, preq, &[ra.0], &[ia.0]]);
    let p2 = cat(&[&[0; 4], &ia.1, &ra.1]);
    let r = rev(*r);
    let x = aes(&k, &std::array::from_fn(|i| r[i] ^ p1[i]));
    rev(aes(&k, &std::array::from_fn(|i| x[i] ^ p2[i])))
}

pub fn s1(k: &Key, r1: &Key, r2: &Key) -> Key {
    let m = cat(&[&r1[..8], &r2[..8]]);
    rev(aes(&rev(*k), &std::array::from_fn(|i| m[i])))
}

pub fn f4(u: &[u8; 32], v: &[u8; 32], x: &Key, z: u8) -> Key {
    rev(cmac(&rev(*x), &cat(&[u, v, &[z]])))
}

/// (MacKey, LTK)
pub fn f5(w: &[u8; 32], n1: &Key, n2: &Key, a1: Who, a2: Who) -> (Key, Key) {
    const SALT: Key = [0x6c, 0x88, 0x83, 0x91, 0xaa, 0xf5, 0xa5, 0x38, 0x60, 0x37, 0x0b, 0xdb, 0x5a, 0x60, 0x83, 0xbe];
    let t = cmac(&SALT, &cat(&[w]));
    let make = |n: u8| {
        let mut m = vec![n];
        m.extend(b"btle");
        m.extend(cat(&[n1, n2, &who(a1), &who(a2)]));
        m.extend([1, 0]);
        rev(cmac(&t, &m))
    };
    (make(0), make(1))
}

/// iocap は IO capability、OOB、AuthReq のならび (Pairing Request の 2 バイト目から)
pub fn f6(w: &Key, n1: &Key, n2: &Key, r: &Key, iocap: &[u8], a1: Who, a2: Who) -> Key {
    rev(cmac(&rev(*w), &cat(&[n1, n2, r, iocap, &who(a1), &who(a2)])))
}

#[cfg(test)]
mod tests {
    // Core Specification Vol 3 Part H の 2.2.3、2.2.4 と付録 D の例。rustc --edition 2024 --test -o /tmp/t src/bt/crypto.rs && /tmp/t
    use super::*;

    fn h<const N: usize>(s: &str) -> [u8; N] {
        let b: Vec<u8> = (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap()).collect();
        rev(b.try_into().unwrap())
    }

    #[test]
    fn legacy() {
        let c = c1(&[0; 16], &h("5783d52156ad6f0e6388274ec6702ee0"), &h("07071000000101"), &h("05000800000302"), (1, h("a1a2a3a4a5a6")), (0, h("b1b2b3b4b5b6")));
        assert_eq!(c, h("1e1e3fef878988ead2a74dc5bef13b86"));
        assert_eq!(s1(&[0; 16], &h("000f0e0d0c0b0a091122334455667788"), &h("010203040506070899aabbccddeeff00")), h("9a1fe1f0e8b0f49b5b4216ae796da062"));
    }

    #[test]
    fn secure() {
        let (n1, n2) = (h("d5cb8454d177733effffb2ec712baeab"), h("a6e8e7cc25a75f6e216583f7ff3dc4cf"));
        let (a1, a2) = ((0, h("56123737bfce")), (0, h("a713702dcfc1")));
        let u = h("20b003d2f297be2c5e2c83a7e9f9a5b9eff49111acf4fddbcc0301480e359de6");
        let v = h("55188b3d32f6bb9a900afcfbeed4e72a59cb9ac2f19d7cfb6b4fdd49f47fc5fd");
        assert_eq!(f4(&u, &v, &n1, 0), h("f2c916f107a9bd1cf1eda1bea974872d"));
        let (mac, ltk) = f5(&h("ec0234a357c8ad05341010a60a397d9b99796b13b4f866f1868d34f373bfa698"), &n1, &n2, a1, a2);
        assert_eq!(ltk, h("6986791169d7cd23980522b594750a38"));
        assert_eq!(mac, h("2965f176a1084a02fd3f6a20ce636e20"));
        assert_eq!(f6(&mac, &n1, &n2, &h("12a3343bb453bb5408da42d20c2d0fc8"), &h::<3>("010102"), a1, a2), h("e3c473989cd0e8c5d26c0b09da958f61"));
    }
}
