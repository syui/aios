// リポジトリの db (aios.db) の署名を確かめる。署名は GnuPG の detached signature (aios.db.sig: bin/dbsig.sh が作る)で、
// ここで読むのは OpenPGP (RFC 4880、RFC 9580) のうち、その形だけ: v4、バイナリの文書 (0x00)、EdDSA (ed25519)、SHA-512 か SHA-256。
//   notation aios-db@syui.ai=ARCH/REPO が署名の中に入っていて、ほかのリポジトリや CPU の db (それも正しく署名されている) を
//   置きかえて出しても通らない。古い db を出しなおすのは、署名の時刻で断る (aipkg の refresh)
use sha2::{Digest, Sha256, Sha512};

/// 信じる鍵 (ed25519 の公開鍵)。bin/aios-db.gpg と同じもの (test/dbsig.py が照らす)
pub const KEYS: [[u8; 32]; 2] = [
    // ai <ai@syui.ai> 466554110F5881784365F04A924183B3813D5C25
    hex(b"e618e730492c26c6273d9f89720876a3e337e7b27a26bef4f2cf4a06466f56c0"),
    // その副鍵 096241A4A4D3D4ECE5E80956227C231D38916CED (クラウドで作ったもの)
    hex(b"fce6d5407dab3e2f856a2a7d0e8b815e8b87b6fc10ea1cc0904b5fbedfaf6c30"),
];

const NOTATION: &[u8] = b"aios-db@syui.ai";

const fn hex(s: &[u8; 64]) -> [u8; 32] {
    const fn d(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => panic!("not a hex digit"),
        }
    }
    let mut r = [0; 32];
    let mut i = 0;
    while i < 32 {
        r[i] = d(s[2 * i]) << 4 | d(s[2 * i + 1]);
        i += 1;
    }
    r
}

/// 設定の SigKey (16 進の 64 文字)
pub fn key(s: &str) -> Option<[u8; 32]> {
    let s: [u8; 64] = s.trim().to_ascii_lowercase().into_bytes().try_into().ok()?;
    s.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')).then(|| hex(&s))
}

/// 署名 1 つ
struct Sig<'a> {
    /// ハッシュに入る署名の頭 (版から、ハッシュされる subpacket の終わりまで)
    head: &'a [u8],
    sha512: bool,
    rs: [u8; 64],
    created: u32,
    expires: u32,
    what: Vec<&'a [u8]>,
}

/// 頭から n バイト
fn take<'a>(b: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (a, r) = b.split_at_checked(n)?;
    *b = r;
    Some(a)
}

fn be(b: &[u8]) -> usize {
    b.iter().fold(0, |n, &x| n << 8 | x as usize)
}

/// packet を 1 つ: (種類, 中身)
fn packet<'a>(b: &mut &'a [u8]) -> Option<(u8, &'a [u8])> {
    let t = take(b, 1)?[0];
    if t & 0x80 == 0 {
        return None;
    }
    if t & 0x40 == 0 {
        // 前の形: 長さのバイト数が 1、2、4 (3 は「終わりまで」)
        let n = match t & 3 {
            3 => b.len(),
            k => be(take(b, 1 << k)?),
        };
        return Some((t >> 2 & 15, take(b, n)?));
    }
    let n = length(b)?;
    Some((t & 63, take(b, n)?))
}

/// 新しい形の長さ (packet と subpacket。とちゅうまでの長さは使わない)
fn length(b: &mut &[u8]) -> Option<usize> {
    match take(b, 1)?[0] as usize {
        n @ 0..=191 => Some(n),
        n @ 192..=223 => Some((n - 192 << 8) + take(b, 1)?[0] as usize + 192),
        255 => Some(be(take(b, 4)?)),
        _ => None,
    }
}

/// 署名の packet の中身を読む。知らない形なら None (信じない)
fn parse(p: &[u8]) -> Option<Sig<'_>> {
    let mut b = p;
    let h = take(&mut b, 6)?;
    // v4、バイナリの文書、EdDSA (22: MPI 2 つ)
    if h[0] != 4 || h[1] != 0 || h[2] != 22 {
        return None;
    }
    let sha512 = match h[3] {
        10 => true,
        8 => false,
        _ => return None,
    };
    let mut subs = take(&mut b, be(&h[4..6]))?;
    let head = &p[..p.len() - b.len()];
    let mut s = Sig { head, sha512, rs: [0; 64], created: 0, expires: 0, what: vec![] };
    while !subs.is_empty() {
        let n = length(&mut subs)?;
        let mut d = take(&mut subs, n)?;
        let t = take(&mut d, 1)?[0];
        match t & 127 {
            2 => s.created = be(d.get(..4)?) as u32,
            3 => s.expires = be(d.get(..4)?) as u32,
            // 旗 4、名前の長さ 2、中身の長さ 2、名前、中身
            20 => {
                let f = take(&mut d, 8)?;
                let (name, value) = (take(&mut d, be(&f[4..6]))?, take(&mut d, be(&f[6..8]))?);
                if name == NOTATION {
                    s.what.push(value);
                }
            }
            // 署名した鍵の番号と指紋 (鍵は KEYS をみなためすので、見ない)
            16 | 33 => {}
            // 大事と書いてある知らないもの
            _ if t & 128 != 0 => return None,
            _ => {}
        }
    }
    // ハッシュされない subpacket は、だれでも書きかえられるので読まない
    let n = be(take(&mut b, 2)?);
    take(&mut b, n)?;
    take(&mut b, 2)?;
    for i in 0..2 {
        let bits = be(take(&mut b, 2)?);
        let m = take(&mut b, bits.div_ceil(8))?;
        s.rs[i * 32..][32usize.checked_sub(m.len())?..32].copy_from_slice(m);
    }
    (b.is_empty() && s.created != 0).then_some(s)
}

/// data に、keys のどれかの、what (ARCH/REPO) への署名があるか。その時刻を
pub fn check(data: &[u8], sig: &[u8], keys: &[[u8; 32]], what: &str) -> Result<u32, String> {
    let (mut b, mut why) = (sig, "no signature that aipkg can read");
    while !b.is_empty() {
        let Some((tag, p)) = packet(&mut b) else { break };
        let Some(s) = (tag == 2).then(|| parse(p)).flatten() else { continue };
        let tail = [&[4, 0xff][..], &(s.head.len() as u32).to_be_bytes()].concat();
        let digest = if s.sha512 {
            Sha512::new().chain_update(data).chain_update(s.head).chain_update(&tail).finalize().to_vec()
        } else {
            Sha256::new().chain_update(data).chain_update(s.head).chain_update(&tail).finalize().to_vec()
        };
        let good = |k: &[u8; 32]| ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, k).verify(&digest, &s.rs).is_ok();
        if !keys.iter().any(good) {
            why = "the signature is bad, or not by a trusted key";
        } else if s.what != [what.as_bytes()] {
            why = "the signature is for another repository";
        } else if s.expires != 0 {
            // 使わないもの (時計の合わない機械でも同じ答えになるように、期限は見ないで断る)
            why = "the signature has an expiry date";
        } else {
            return Ok(s.created);
        }
    }
    Err(why.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// bin/dbsig.sh sign が "aios\n" に作ったもの (test/dbsig への署名) と、同じものを SHA-256 と期限つきで
    const ONE: &str = "88b40400160a005c162104466554110f5881784365f04a924183b3813d5c2505026b2af7471b14800000000004000e6d616e75322c322e352b312e31322c302c33221480000000000f000a61696f732d646240737975692e6169746573742f6462736967000a0910924183b3813d5c2599710100b5d18111ecfa167433af41f5fdb5d7a3b274fe8d308cad5f15596c78ec70d10c0100eb7dd4ecd7975d9d9ed782912eb5b374b90293ef4dadc7d5d82b23b28a2b4002";
    const EXPIRES: &str = "88ba040016080062162104466554110f5881784365f04a924183b3813d5c2505026b2af747058301e133801b14800000000004000e6d616e75322c322e352b312e31322c302c33221480000000000f000a61696f732d646240737975692e6169746573742f6462736967000a0910924183b3813d5c25773e0100e4668e46c79479907c401cf80647e595353ebe8bc30c38be11745599f235c57600ff5e38a361ac78fdaeba6a41ab131379e6d022d1899b18ddee1865e1f44be15b0b";

    fn bytes(s: &str) -> Vec<u8> {
        s.as_bytes().chunks(2).map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap()).collect()
    }

    #[test]
    fn a_signature_of_gnupg() {
        let sig = bytes(ONE);
        assert!(check(b"aios\n", &sig, &KEYS, "test/dbsig").unwrap() > 1_700_000_000);
        assert!(check(b"aios", &sig, &KEYS, "test/dbsig").unwrap_err().contains("bad"));
        assert!(check(b"aios\n", &sig, &KEYS[1..], "test/dbsig").unwrap_err().contains("trusted"));
        assert!(check(b"aios\n", &sig, &KEYS, "test/other").unwrap_err().contains("another"));
        assert!(check(b"aios\n", &bytes(EXPIRES), &KEYS, "test/dbsig").unwrap_err().contains("expiry"));
        assert!(check(b"aios\n", b"", &KEYS, "test/dbsig").is_err());
        // 2 つ並んでいれば、どちらかがよければよい (鍵をかえるとき)
        assert!(check(b"aios\n", &[bytes(EXPIRES), sig.clone()].concat(), &KEYS, "test/dbsig").is_ok());
    }

    /// こわれたものは、落ちずに断る。ハッシュされないところ (署名した鍵の番号) だけは、変わってもよい
    #[test]
    fn a_broken_signature() {
        let sig = bytes(ONE);
        for n in 0..sig.len() {
            assert!(check(b"aios\n", &sig[..n], &KEYS, "test/dbsig").is_err(), "cut at {}", n);
        }
        let mut good = vec![];
        for i in 0..sig.len() {
            for x in 1..=255u8 {
                let mut s = sig.clone();
                s[i] ^= x;
                if check(b"aios\n", &s, &KEYS, "test/dbsig").is_ok() {
                    good.push(i);
                }
            }
        }
        good.dedup();
        let hashed = 2 + 6 + be(&sig[6..8]);
        // packet の頭 (長さを「終わりまで」にしたもの) と、ハッシュされない subpacket と、そのあとのハッシュの頭の 2 バイトと、
        // MPI の長さの下のビットだけ
        assert!(good.iter().all(|&i| i == 0 || i >= hashed + 2 && i < sig.len() - 64), "{:?} of {} (hashed up to {})", good, sig.len(), hashed);
    }

    /// 信じる鍵は bin/aios-db.gpg (CI と、送る前の確かめに使う) と同じ
    #[test]
    fn the_same_keys_as_the_keyring() {
        let ring = include_bytes!("../../../bin/aios-db.gpg");
        // ed25519 の OID のあとの MPI (263 ビット、頭は 0x40)
        let oid = [9, 0x2b, 6, 1, 4, 1, 0xda, 0x47, 0x0f, 1, 1, 7, 0x40];
        let keys: Vec<&[u8]> = ring.windows(45).filter(|w| w[..13] == oid).map(|w| &w[13..]).collect();
        assert_eq!(keys, KEYS);
        assert_eq!(key("E618E730492C26C6273D9F89720876A3E337E7B27A26BEF4F2CF4A06466F56C0"), Some(KEYS[0]));
        assert_eq!(key("e618"), None);
        assert_eq!(key("g618e730492c26c6273d9f89720876a3e337e7b27a26bef4f2cf4a06466f56c0"), None);
    }
}
