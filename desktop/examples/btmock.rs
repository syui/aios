// Bluetooth の部品と、まわりの装置のまね (test/aibt.py が使う): Unix の socket に H4 の形で
//   btmock serve PATH CTL    部品。CTL には頼みを 1 行ずつ
//   btmock tell CTL 頼み     sleep|wake|call|bye 装置、type 数字、legacy、mouse ボタン X Y ホイール、key 番号、pad ボタン、lost、forget 装置
// 部品は RTL8761BU のふり (ファームウェアを送らないと LE ができない)。装置は pad (DualSense)、keys (数字を打つキーボード)、
// mouse (LE のマウス)
#[allow(dead_code)]
#[path = "../src/bt/crypto.rs"]
mod crypto;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex};

type Addr = [u8; 6];
const ME: Addr = [0x66, 0x55, 0x44, 0x33, 0x22, 0x11];
const PAD: Addr = [1, 0, 0, 0, 0xc0, 0xa0];
const KEYS: Addr = [2, 0, 0, 0, 0xc0, 0xa0];
const MOUSE: Addr = [3, 0, 0, 0, 0xc0, 0xe0];
const DH: [u8; 32] = [0x5a; 32];

/// 1 バイトの相対の X、Y、ホイールと、ボタン 5 つ (ID 2)、大きい会社だけのもの (ID 0x11)
const MOUSE_RD: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x85, 0x02, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29, 0x05, 0x15, 0x00, 0x25, 0x01, 0x95, 0x05, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x03, 0x81, 0x01, 0x05, 0x01, 0x09,
    0x30, 0x09, 0x31, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7f, 0x75, 0x08, 0x95, 0x03, 0x81, 0x06, 0xc0, 0xc0, 0x06, 0x43, 0xff, 0x0a, 0x02, 0x02, 0xa1, 0x01, 0x85, 0x11, 0x75, 0x08, 0x95, 0x13, 0x15, 0x00, 0x26, 0xff, 0x00, 0x09,
    0x02, 0x81, 0x00, 0x09, 0x02, 0x91, 0x00, 0xc0,
];
const KEYS_RD: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x85, 0x01, 0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x95, 0x01, 0x75, 0x08, 0x81, 0x01, 0x95, 0x05, 0x75, 0x01, 0x05, 0x08, 0x19,
    0x01, 0x29, 0x05, 0x91, 0x02, 0x95, 0x01, 0x75, 0x03, 0x91, 0x01, 0x95, 0x06, 0x75, 0x08, 0x15, 0x00, 0x26, 0xff, 0x00, 0x05, 0x07, 0x19, 0x00, 0x2a, 0xff, 0x00, 0x81, 0x00, 0xc0,
];
const PAD_RD: &[u8] = &[
    0x05, 0x01, 0x09, 0x05, 0xa1, 0x01, 0x85, 0x01, 0x09, 0x30, 0x09, 0x31, 0x09, 0x32, 0x09, 0x35, 0x15, 0x00, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x04, 0x81, 0x02, 0x06, 0x00, 0xff, 0x85, 0x31, 0x09, 0x31, 0x95, 0x4d, 0x81,
    0x02, 0x09, 0x3b, 0x91, 0x02, 0xc0,
];

#[derive(Default)]
struct Classic {
    name: &'static str,
    class: [u8; 3],
    rd: &'static [u8],
    id: [u16; 3],
    awake: bool,
    handle: u16,
    up: bool,
    secure: bool,
    key: Option<[u8; 16]>,
    /// 装置の口、相手の口、PSM、開いた
    chans: Vec<(u16, u16, u16, bool)>,
    calling: bool,
    part: Vec<u8>,
}

#[derive(Default)]
struct Mouse {
    awake: bool,
    up: bool,
    legacy: bool,
    secure: bool,
    ltk: Option<([u8; 16], u16, [u8; 8])>,
    preq: [u8; 7],
    pres: [u8; 7],
    confirm: [u8; 16],
    na: [u8; 16],
    stk: Option<[u8; 16]>,
    pairing: bool,
    table: Vec<(u16, u16, Vec<u8>)>,
    part: Vec<u8>,
}

struct Mock {
    out: UnixStream,
    classic: HashMap<Addr, Classic>,
    mouse: Mouse,
    firmware: bool,
    pieces: Vec<u8>,
    want: usize,
    /// LE: さがしている、つなごうとしている (だれでもなら、一覧から)
    scanning: bool,
    creating: Option<Option<Addr>>,
    list: Vec<Addr>,
    inquiring: bool,
    passkey: Option<(Addr, u32)>,
    flying: u32,
}

fn u16at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn crc32(seed: u8, data: &[u8]) -> u32 {
    !std::iter::once(&seed).chain(data).fold(!0u32, |c, &b| (0..8).fold(c ^ b as u32, |c, _| c >> 1 ^ if c & 1 != 0 { 0xedb8_8320 } else { 0 }))
}

fn sealed(seed: u8, mut b: Vec<u8>) -> Vec<u8> {
    let n = b.len() - 4;
    let c = crc32(seed, &b[..n]);
    b[n..].copy_from_slice(&c.to_le_bytes());
    b
}

fn log(s: String) {
    println!("{}", s);
    let _ = std::io::stdout().flush();
}

impl Mock {
    fn event(&mut self, code: u8, b: &[u8]) {
        let _ = self.out.write_all(&[&[4, code, b.len() as u8], b].concat());
    }

    fn done(&mut self, op: u16, b: &[u8]) {
        self.event(0x0e, &[&[1, op as u8, (op >> 8) as u8], b].concat());
    }

    fn status(&mut self, op: u16, s: u8) {
        self.event(0x0f, &[s, 1, op as u8, (op >> 8) as u8]);
    }

    /// L2CAP の 1 つを、小さく分けて
    fn acl(&mut self, handle: u16, cid: u16, b: &[u8]) {
        let all = [&(b.len() as u16).to_le_bytes()[..], &cid.to_le_bytes(), b].concat();
        for (i, c) in all.chunks(40).enumerate() {
            let h = handle | if i == 0 { 2 << 12 } else { 1 << 12 };
            let _ = self.out.write_all(&[&[2], &h.to_le_bytes()[..], &(c.len() as u16).to_le_bytes(), c].concat());
        }
    }

    fn command(&mut self, op: u16, p: &[u8]) {
        let addr = || -> Addr { p[..6].try_into().unwrap() };
        let ok = |m: &mut Mock| m.done(op, &[0]);
        match op {
            0x0c03 => {
                assert!(self.firmware, "reset before the firmware");
                (self.scanning, self.creating) = (false, None);
                self.list.clear();
                ok(self);
            }
            0x1001 => {
                let v: [u8; 9] = if self.firmware { [0, 10, 0x34, 0x12, 10, 0x5d, 0, 0x78, 0x56] } else { [0, 10, 11, 0, 10, 0x5d, 0, 0x61, 0x87] };
                self.done(op, &v);
            }
            0xfc61 => self.done(op, &[0, 0x61, 0x87]),
            0xfc66 => {
                log("firmware dropped".into());
                self.firmware = false;
            }
            0xfc6d => self.done(op, &[0, 1]),
            0xfc20 => {
                let want = if self.want == 0 { 0 } else { (self.want - 1) % 0x7f + 1 };
                assert_eq!(p[0] as usize & 0x7f, want, "firmware piece");
                self.want += 1;
                self.pieces.extend(&p[1..]);
                if p[0] & 0x80 != 0 {
                    log(format!("firmware {} {:08x}", self.pieces.len(), crc32(0, &self.pieces)));
                    (self.firmware, self.want) = (true, 0);
                    self.pieces.clear();
                }
                self.done(op, &[0, p[0]]);
            }
            0x1003 => self.done(op, &[0, 0xff, 0xff, 0xff, 0xfe, 0xdb, 0xff, 0x5b, 0x87]),
            0x1002 => self.done(op, &[&[0], &[0xff; 64][..]].concat()),
            0x1005 => self.done(op, &[0, 48, 0, 0, 4, 0, 0, 0]),
            0x2002 => self.done(op, &[0, 27, 0, 3]),
            0x1009 => self.done(op, &[&[0], &ME[..]].concat()),
            // さがす
            0x0401 => {
                self.status(op, 0);
                self.inquiring = true;
                let found: Vec<(Addr, [u8; 3])> = self.classic.iter().filter(|c| c.1.awake).map(|c| (*c.0, c.1.class)).collect();
                for (a, c) in found {
                    // キーボードは、名前もいっしょに
                    let mut b = [&[1], &a[..], &[1, 0], &c, &[0, 0, 0xc0]].concat();
                    b.resize(255, 0);
                    if a == KEYS {
                        b[15..15 + 10].copy_from_slice(b"\x09\x09Keyboard");
                    }
                    self.event(0x2f, &b);
                }
                // 電話 (出てはいけない)
                let mut b = [&[1][..], &[9; 6], &[1, 0, 0x0c, 0x02, 0x5a, 0, 0, 0xc0]].concat();
                b.resize(255, 0);
                self.event(0x2f, &b);
                self.inquiring = false;
                self.event(0x01, &[0]);
            }
            0x0402 => ok(self),
            0x0419 => {
                self.status(op, 0);
                let mut b = [&[0], &p[..6], self.classic[&addr()].name.as_bytes()].concat();
                b.resize(255, 0);
                self.event(0x07, &b);
            }
            // つなぐ
            0x0405 => {
                self.status(op, 0);
                let a = addr();
                if self.classic[&a].awake { self.up(a) } else { self.event(0x03, &[&[4, 0, 0], &a[..], &[1, 0]].concat()) }
            }
            0x0408 => self.done(op, &[&[2], &p[..6]].concat()),
            0x0409 => {
                self.status(op, 0);
                self.up(addr());
                let a = addr();
                self.classic.get_mut(&a).unwrap().calling = true;
                self.sign(a, 2, &[0x11, 0, 0x71, 0]);
            }
            0x040a => {
                self.status(op, 0);
                log(format!("refused {:02x}", p[6]));
            }
            0x0406 => {
                self.status(op, 0);
                self.down(u16at(p, 0), 0x16);
            }
            0x0411 => {
                self.status(op, 0);
                let a = self.who(u16at(p, 0));
                self.event(0x17, &a);
            }
            0x040b => {
                self.done(op, &[&[0], &p[..6]].concat());
                let a = addr();
                let same = self.classic[&a].key.is_some_and(|k| k == p[6..22]);
                self.authenticated(a, if same { 0 } else { 6 });
            }
            0x040c => {
                self.done(op, &[&[0], &p[..6]].concat());
                self.event(0x31, &p[..6]);
            }
            0x042b => {
                self.done(op, &[&[0], &p[..6]].concat());
                let a = addr();
                log(format!("io {} {}", self.classic[&a].name, p[8]));
                self.event(0x32, &[&a[..], &[if a == KEYS { 2 } else { 3 }, 0, 4]].concat());
                if a == KEYS && p[8] & 1 != 0 {
                    let n = 123456 + std::process::id() % 1000;
                    self.passkey = Some((a, n));
                    self.event(0x3b, &[&a[..], &n.to_le_bytes()].concat());
                } else {
                    self.event(0x33, &[&a[..], &7u32.to_le_bytes()].concat());
                }
            }
            0x0434 => {
                self.done(op, &[&[0], &p[..6]].concat());
                self.event(0x36, &[&[0x18], &p[..6]].concat());
                self.authenticated(addr(), 5);
            }
            0x042c => {
                self.done(op, &[&[0], &p[..6]].concat());
                self.paired(addr());
            }
            0x0413 => {
                self.status(op, 0);
                let a = self.who(u16at(p, 0));
                self.classic.get_mut(&a).unwrap().secure = true;
                self.event(0x08, &[0, p[0], p[1], 1]);
            }
            0x1408 => self.done(op, &[0, p[0], p[1], 16]),
            // LE
            0x200c => {
                assert!(p[0] == 0 || self.creating.is_none(), "scan while connecting");
                self.scanning = p[0] == 1;
                ok(self);
                self.advertise();
            }
            0x2010 => {
                self.list.clear();
                ok(self);
            }
            0x2011 => {
                assert_eq!(p[0], 1);
                self.list.push(p[1..7].try_into().unwrap());
                ok(self);
            }
            0x200d => {
                assert!(!self.scanning && self.creating.is_none(), "two things at once");
                assert_eq!(p.len(), 25);
                self.creating = Some((p[4] == 0).then(|| p[6..12].try_into().unwrap()));
                self.status(op, 0);
                self.advertise();
            }
            0x200e => {
                let was = self.creating.take().is_some();
                self.done(op, &[if was { 0 } else { 0x0c }]);
                if was {
                    self.event(0x3e, &[&[1, 2], &[0; 17][..]].concat());
                }
            }
            0x2013 => {
                self.status(op, 0);
                log(format!("params {:?}", (1..5).map(|i| u16at(p, i * 2)).collect::<Vec<_>>()));
            }
            0x2025 => {
                self.status(op, 0);
                self.event(0x3e, &[&[8, 0], &[0xaa; 64][..]].concat());
            }
            0x2026 => {
                assert_eq!(p, [0xbb; 64]);
                self.status(op, 0);
                self.event(0x3e, &[&[9, 0], &DH[..]].concat());
            }
            0x2019 => {
                self.status(op, 0);
                let (rand, ediv, key) = (&p[2..10], u16at(p, 10), &p[12..28]);
                let m = &mut self.mouse;
                let good = match m.stk.take() {
                    Some(k) => k == key && ediv == 0 && rand == [0; 8],
                    None => m.ltk.is_some_and(|l| l.0 == key && l.1 == ediv && l.2 == rand),
                };
                m.secure = good;
                self.event(0x08, &[if good { 0 } else { 6 }, p[0], p[1], good as u8]);
                if good && std::mem::take(&mut self.mouse.pairing) {
                    self.distribute();
                }
            }
            _ => ok(self),
        }
    }

    // ---- ふつうの Bluetooth の装置 ----

    fn who(&self, h: u16) -> Addr {
        self.classic.iter().find(|c| c.1.up && c.1.handle == h).map_or(MOUSE, |c| *c.0)
    }

    fn up(&mut self, a: Addr) {
        let d = self.classic.get_mut(&a).unwrap();
        (d.up, d.secure, d.calling) = (true, false, false);
        d.chans.clear();
        let h = d.handle;
        self.event(0x03, &[&[0], &h.to_le_bytes()[..], &a, &[1, 0]].concat());
    }

    fn down(&mut self, h: u16, why: u8) {
        let a = self.who(h);
        if a == MOUSE {
            (self.mouse.up, self.mouse.secure) = (false, false);
        } else {
            self.classic.get_mut(&a).unwrap().up = false;
        }
        log(format!("down {:x} {:02x}", a[0], why));
        self.event(0x05, &[&[0], &h.to_le_bytes()[..], &[why]].concat());
    }

    fn authenticated(&mut self, a: Addr, s: u8) {
        let h = self.classic[&a].handle.to_le_bytes();
        self.event(0x06, &[s, h[0], h[1]]);
    }

    fn paired(&mut self, a: Addr) {
        let k = [a[0] ^ 0x77; 16];
        self.classic.get_mut(&a).unwrap().key = Some(k);
        self.event(0x36, &[&[0], &a[..]].concat());
        self.event(0x18, &[&a[..], &k, &[4]].concat());
        self.authenticated(a, 0);
    }

    fn sign(&mut self, a: Addr, code: u8, b: &[u8]) {
        let h = self.classic[&a].handle;
        self.acl(h, 1, &[&[code, code + 0x40], &(b.len() as u16).to_le_bytes()[..], b].concat());
    }

    fn chan(&mut self, a: Addr, psm: u16, b: &[u8]) {
        let d = &self.classic[&a];
        let Some((to, h)) = d.chans.iter().find(|c| c.2 == psm).map(|c| (c.1, d.handle)) else { return log("no channel".into()) };
        self.acl(h, to, b);
    }

    fn classic_frame(&mut self, a: Addr, cid: u16, b: &[u8]) {
        if cid != 1 {
            let Some(psm) = self.classic[&a].chans.iter().find(|c| c.0 == cid).map(|c| c.2) else { return log(format!("bad cid {:x}", cid)) };
            return self.service(a, psm, b);
        }
        let (code, id, p) = (b[0], b[1], &b[4..]);
        let h = self.classic[&a].handle;
        let d = self.classic.get_mut(&a).unwrap();
        match code {
            2 => {
                let (psm, remote) = (u16at(p, 0), u16at(p, 2));
                assert!(d.secure, "channel without encryption");
                let local = 0x70 + psm;
                d.chans.retain(|c| c.2 != psm);
                d.chans.push((local, remote, psm, false));
                let l = local.to_le_bytes();
                // はじめは待って、つぎにいいよ
                self.acl(h, 1, &[&[3, id, 8, 0, 0, 0], &p[2..4], &[1, 0, 2, 0]].concat());
                self.acl(h, 1, &[&[3, id, 8, 0], &l[..], &p[2..4], &[0, 0, 0, 0]].concat());
                // MTU と、知らなくていいもの
                self.sign(a, 4, &[&p[2..4], &[0, 0, 1, 2, 0x80, 0, 0x8f, 1, 0]].concat());
            }
            3 => {
                let (remote, local, result) = (u16at(p, 0), u16at(p, 2), u16at(p, 4));
                log(format!("answer {:x} {}", local, result));
                if result == 0 {
                    assert!(d.secure);
                    d.chans.push((local, remote, local - 0x60, false));
                    self.sign(a, 4, &[&p[..2], &[0, 0]].concat());
                }
            }
            4 => {
                let local = u16at(p, 0);
                let d = self.classic.get_mut(&a).unwrap();
                let c = d.chans.iter_mut().find(|c| c.0 == local).unwrap();
                c.3 = true;
                let (to, psm, calling) = (c.1.to_le_bytes(), c.2, d.calling);
                self.acl(h, 1, &[&[5, id, 6, 0], &to[..], &[0, 0, 0, 0]].concat());
                if calling && psm == 0x11 {
                    self.sign(a, 2, &[0x13, 0, 0x73, 0]);
                }
            }
            6 => {
                self.acl(h, 1, &[&[7, id, 4, 0], &p[..4]].concat());
                let local = u16at(p, 0);
                self.classic.get_mut(&a).unwrap().chans.retain(|c| c.0 != local);
            }
            _ => {}
        }
    }

    fn service(&mut self, a: Addr, psm: u16, b: &[u8]) {
        let d = &self.classic[&a];
        match psm {
            1 => {
                let uuid = u16::from_be_bytes([b[8], b[9]]);
                let num = |id: u16, v: u16| [&[9][..], &id.to_be_bytes(), &[9], &v.to_be_bytes()].concat();
                let body = if uuid == 0x1124 {
                    let rd = [&[0x35, d.rd.len() as u8 + 4, 8, 0x22, 0x25, d.rd.len() as u8], d.rd].concat();
                    let list = [&[9, 2, 6, 0x36, 0, rd.len() as u8][..], &rd].concat();
                    [num(0x0201, 0x0111), list].concat()
                } else {
                    [num(0x0201, d.id[0]), num(0x0202, d.id[1]), num(0x0203, d.id[2]), num(0x0205, 2)].concat()
                };
                let all = [&[0x36, 0, body.len() as u8 + 3, 0x36, 0, body.len() as u8][..], &body].concat();
                // 48 バイトずつ
                let cont = &b[b.len() - b[19] as usize..];
                let at = if b[19] == 0 { 0 } else { cont[0] as usize };
                let part = &all[at..all.len().min(at + 48)];
                let more = at + part.len() < all.len();
                let mut r = vec![7, b[1], b[2], 0, (part.len() + 3 + more as usize) as u8, 0, part.len() as u8];
                r.extend(part);
                r.extend(if more { vec![1, (at + part.len()) as u8] } else { vec![0] });
                self.chan(a, 1, &r);
            }
            0x11 if b[0] == 0x43 => {
                let n = match b[1] {
                    0x09 => 20,
                    0x20 => 64,
                    0x05 => 41,
                    _ => return self.chan(a, 0x11, &[2]),
                };
                log(format!("get {:02x}", b[1]));
                let mut r = vec![b[1]];
                r.resize(n, 0);
                let r = sealed(0xa3, r);
                self.chan(a, 0x11, &[&[0xa3], &r[..]].concat());
            }
            0x11 => {
                log(format!("control {:02x?}", &b[..b.len().min(8)]));
                self.chan(a, 0x11, &[0]);
            }
            _ => log(format!("output {} {:02x?}", self.classic[&a].name, &b[..b.len().min(12)])),
        }
    }

    // ---- LE のマウス ----

    fn advertise(&mut self) {
        if !self.mouse.awake || self.mouse.up {
            return;
        }
        if self.scanning {
            let report = |typ: u8, d: &[u8]| [&[2, 1, typ, 1], &MOUSE[..], &[d.len() as u8], d, &[0xc0]].concat();
            let (a, b) = (report(0, &[2, 1, 5, 3, 3, 0x12, 0x18, 3, 0x19, 0xc2, 3]), report(4, b"\x0a\x09LOGI M240"));
            self.event(0x3e, &a);
            self.event(0x3e, &b);
            // ただのビーコン (出てはいけない)
            self.event(0x3e, &[&[2, 1, 3, 1], &[8; 6][..], &[5, 4, 9, b'T', b'a', b'g', 0xc0]].concat());
        }
        if self.creating.is_some_and(|c| c.map_or(self.list.contains(&MOUSE), |a| a == MOUSE)) {
            self.creating = None;
            self.mouse.up = true;
            self.event(0x3e, &[&[1, 0, 0x40, 0, 0, 1], &MOUSE[..], &[12, 0, 0, 0, 200, 0, 0]].concat());
        }
    }

    fn le(&mut self, cid: u16, b: &[u8]) {
        self.acl(0x40, cid, b);
    }

    fn distribute(&mut self) {
        if self.mouse.legacy {
            self.mouse.ltk = Some(([0x3c; 16], 0x1234, [9; 8]));
            self.le(6, &[&[6], &[0x3c; 16][..]].concat());
            self.le(6, &[&[7, 0x34, 0x12], &[9; 8][..]].concat());
        }
        self.le(6, &[&[8], &[1; 16][..]].concat());
        self.le(6, &[&[9, 1], &MOUSE[..]].concat());
    }

    fn pairing(&mut self, b: &[u8]) {
        let (a, me) = ((0, ME), (1, MOUSE));
        let nb = [0x42; 16];
        let x = |v: u8| [v; 32];
        match b[0] {
            1 => {
                self.mouse.preq = b.try_into().unwrap();
                self.mouse.pres = [2, 3, 0, if self.mouse.legacy { 1 } else { 9 }, 16, 0, if self.mouse.legacy { 3 } else { 2 }];
                let r = self.mouse.pres;
                self.le(6, &r);
                log(format!("pairing {:02x?}", b));
            }
            0x0c => {
                assert_eq!(b[1..], [0xaa; 64]);
                self.le(6, &[&[0x0c], &[0xbb; 64][..]].concat());
                let c = crypto::f4(&x(0xbb), &x(0xaa), &nb, 0);
                self.le(6, &[&[3], &c[..]].concat());
            }
            3 => {
                self.mouse.confirm = b[1..].try_into().unwrap();
                let c = crypto::c1(&[0; 16], &nb, &self.mouse.preq, &self.mouse.pres, a, me);
                self.le(6, &[&[3], &c[..]].concat());
            }
            4 => {
                let m = &mut self.mouse;
                m.na = b[1..].try_into().unwrap();
                if m.legacy {
                    assert_eq!(m.confirm, crypto::c1(&[0; 16], &m.na, &m.preq, &m.pres, a, me));
                    (m.stk, m.pairing) = (Some(crypto::s1(&[0; 16], &nb, &m.na)), true);
                }
                self.le(6, &[&[4], &nb[..]].concat());
            }
            0x0d => {
                let m = &mut self.mouse;
                let (mac, ltk) = crypto::f5(&DH, &m.na, &nb, a, me);
                assert_eq!(b[1..], crypto::f6(&mac, &m.na, &nb, &[0; 16], &m.preq[1..4], a, me));
                let e = crypto::f6(&mac, &nb, &m.na, &[0; 16], &m.pres[1..4], me, a);
                (m.ltk, m.pairing) = (Some((ltk, 0, [0; 8])), true);
                self.le(6, &[&[0x0d], &e[..]].concat());
            }
            _ => log(format!("smp {:02x?}", b)),
        }
    }

    /// GATT の表。MTU は 23 のまま (長いものは分けて読ませる)
    fn att(&mut self, b: &[u8]) {
        let t = &mut self.mouse.table;
        let no = |h: u16, why: u8| vec![1, b[0], h as u8, (h >> 8) as u8, why];
        let range = || (u16at(b, 1), u16at(b, 3));
        let r = match b[0] {
            2 => {
                self.le(5, &[0x12, 7, 8, 0, 6, 0, 9, 0, 44, 0, 216, 0]);
                vec![3, 23, 0]
            }
            0x10 => {
                let (from, to) = range();
                // 1 つずつ
                let i = t.iter().position(|a| a.0 >= from && a.0 <= to && a.1 == 0x2800);
                i.map_or_else(
                    || no(from, 10),
                    |i| {
                        let end = t[i + 1..].iter().find(|a| a.1 == 0x2800).map_or(0xffff, |a| a.0 - 1);
                        [&[0x11, 6], &t[i].0.to_le_bytes()[..], &end.to_le_bytes(), &t[i].2].concat()
                    },
                )
            }
            8 => {
                let (from, to) = range();
                let v: Vec<u8> = t.iter().filter(|a| a.0 >= from && a.0 <= to && a.1 == u16at(b, 5)).take(3).flat_map(|a| [&a.0.to_le_bytes()[..], &a.2].concat()).collect();
                if v.is_empty() { no(from, 10) } else { [&[9, 7], &v[..]].concat() }
            }
            4 => {
                let (from, to) = range();
                let v: Vec<u8> = t.iter().filter(|a| a.0 >= from && a.0 <= to).take(5).flat_map(|a| [a.0, a.1].map(u16::to_le_bytes).concat()).collect();
                if v.is_empty() { no(from, 10) } else { [&[5, 1], &v[..]].concat() }
            }
            0x0a | 0x0c => {
                let h = u16at(b, 1);
                let o = if b[0] == 0x0c { u16at(b, 3) as usize } else { 0 };
                let v = &t.iter().find(|a| a.0 == h).unwrap().2;
                [&[b[0] + 1], &v[o..v.len().min(o + 22)]].concat()
            }
            0x12 | 0x52 => {
                let h = u16at(b, 1);
                let secure = self.mouse.secure;
                let Some(a) = t.iter_mut().find(|a| a.0 == h) else { return self.le(4, &no(h, 1)) };
                assert!(secure);
                a.2 = b[3..].to_vec();
                log(format!("write {:x} {:02x?}", h, &b[3..]));
                if b[0] == 0x52 {
                    return;
                }
                vec![0x13]
            }
            _ => return log(format!("att {:02x?}", b)),
        };
        self.le(4, &r);
    }

    // ---- 届いたもの ----

    fn data(&mut self, b: &[u8]) {
        let h = u16at(b, 0);
        let (handle, more) = (h & 0xfff, h >> 12 & 3 == 1);
        assert!(b.len() - 4 <= if handle == 0x40 { 27 } else { 48 }, "too big for the buffer");
        self.flying += 1;
        self.event(0x13, &[&[1], &handle.to_le_bytes()[..], &[1, 0]].concat());
        let a = self.who(handle);
        let part = if a == MOUSE { &mut self.mouse.part } else { &mut self.classic.get_mut(&a).unwrap().part };
        if !more {
            part.clear();
        }
        part.extend(&b[4..]);
        if part.len() < 4 || part.len() < 4 + u16at(part, 0) as usize {
            return;
        }
        let f = std::mem::take(part);
        let cid = u16at(&f, 2);
        match (a == MOUSE, cid) {
            (true, 4) => self.att(&f[4..]),
            (true, 6) => self.pairing(&f[4..]),
            (true, _) => log(format!("le signal {:02x?}", &f[4..])),
            _ => self.classic_frame(a, cid, &f[4..]),
        }
    }

    fn tell(&mut self, s: &str) {
        let p: Vec<&str> = s.split_whitespace().collect();
        let n = |i: usize| p.get(i).and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
        let a = match p.get(1) {
            Some(&"pad") => PAD,
            Some(&"keys") => KEYS,
            _ => MOUSE,
        };
        match p[0] {
            "sleep" | "wake" => {
                let on = p[0] == "wake";
                if a == MOUSE {
                    self.mouse.awake = on;
                    self.advertise();
                } else {
                    self.classic.get_mut(&a).unwrap().awake = on;
                }
            }
            "call" => {
                let c = self.classic[&a].class;
                self.event(0x04, &[&a[..], &c, &[1]].concat());
            }
            "bye" => {
                let h = if a == MOUSE { 0x40 } else { self.classic[&a].handle };
                self.down(h, 0x13);
            }
            "forget" if a == MOUSE => self.mouse.ltk = None,
            "forget" => self.classic.get_mut(&a).unwrap().key = None,
            "type" => {
                if let Some((a, k)) = self.passkey.take() {
                    if n(1) as u32 == k {
                        self.paired(a);
                    } else {
                        self.event(0x36, &[&[5], &a[..]].concat());
                        self.authenticated(a, 5);
                    }
                }
            }
            "legacy" => self.mouse.legacy = true,
            "mouse" => self.le(4, &[0x1b, 0x23, 0, n(1) as u8, n(2) as u8, n(3) as u8, n(4) as u8]),
            "key" => self.chan(KEYS, 0x13, &[0xa1, 1, 0, 0, n(1) as u8, 0, 0, 0, 0, 0]),
            "pad" => {
                let mut b = vec![0; 78];
                b[0] = 0x31;
                b[2..6].fill(0x80);
                b[9] = 8 | (n(1) as u8) << 4;
                b[54] = 7;
                let b = sealed(0xa1, b);
                self.chan(PAD, 0x13, &[&[0xa1], &b[..]].concat());
            }
            // 部品を抜いた
            "lost" => drop(self.out.shutdown(std::net::Shutdown::Both)),
            _ => log(format!("what? {}", s)),
        }
    }
}

fn table() -> Vec<(u16, u16, Vec<u8>)> {
    let ch = |h: u16, uuid: u16| vec![0x12, h as u8, (h >> 8) as u8, uuid as u8, (uuid >> 8) as u8];
    vec![
        (1, 0x2800, vec![0x00, 0x18]),
        (2, 0x2803, ch(3, 0x2a00)),
        (3, 0x2a00, b"LOGI M240".to_vec()),
        (0x10, 0x2800, vec![0x0a, 0x18]),
        (0x11, 0x2803, ch(0x12, 0x2a50)),
        (0x12, 0x2a50, vec![2, 0x6d, 0x04, 0x3a, 0xb0, 0x11, 0]),
        (0x18, 0x2800, vec![0x0f, 0x18]),
        (0x19, 0x2803, ch(0x1a, 0x2a19)),
        (0x1a, 0x2a19, vec![85]),
        (0x1b, 0x2902, vec![0, 0]),
        (0x20, 0x2800, vec![0x12, 0x18]),
        (0x21, 0x2803, ch(0x21, 0x2a4e)),
        (0x22, 0x2803, ch(0x23, 0x2a4d)),
        (0x23, 0x2a4d, vec![0; 4]),
        (0x24, 0x2902, vec![0, 0]),
        (0x25, 0x2908, vec![2, 1]),
        (0x26, 0x2803, ch(0x27, 0x2a4d)),
        (0x27, 0x2a4d, vec![0; 19]),
        (0x28, 0x2902, vec![0, 0]),
        (0x29, 0x2908, vec![0x11, 1]),
        (0x2a, 0x2803, ch(0x2b, 0x2a4d)),
        (0x2b, 0x2a4d, vec![0; 19]),
        (0x2c, 0x2908, vec![0x11, 2]),
        (0x2d, 0x2803, ch(0x2e, 0x2a4b)),
        (0x2e, 0x2a4b, MOUSE_RD.to_vec()),
    ]
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a[1] == "tell" {
        let mut c = UnixStream::connect(&a[2]).unwrap();
        c.write_all(format!("{}\n", a[3..].join(" ")).as_bytes()).unwrap();
        let _ = c.read(&mut [0; 8]);
        return;
    }
    for p in &a[2..4] {
        let _ = std::fs::remove_file(p);
    }
    let (l, ctl) = (UnixListener::bind(&a[2]).unwrap(), UnixListener::bind(&a[3]).unwrap());
    let now: Arc<Mutex<Option<Mock>>> = Arc::default();
    let m = now.clone();
    std::thread::spawn(move || {
        for c in ctl.incoming().flatten() {
            let mut s = String::new();
            let _ = BufReader::new(&c).read_line(&mut s);
            if let Some(m) = m.lock().unwrap().as_mut() {
                m.tell(s.trim());
            }
            let _ = (&c).write_all(b"ok");
        }
    });
    for c in l.incoming().flatten() {
        log("host".into());
        let mut r = c.try_clone().unwrap();
        let classic = [
            (PAD, Classic { name: "DualSense Wireless Controller", class: [0x08, 0x25, 0], rd: PAD_RD, id: [0x054c, 0x0ce6, 0x0100], awake: true, handle: 0x0b, ..Classic::default() }),
            (KEYS, Classic { name: "Keyboard", class: [0x40, 0x25, 0], rd: KEYS_RD, id: [0x046d, 0xb342, 0x4200], awake: true, handle: 0x0c, ..Classic::default() }),
        ];
        {
            let mut n = now.lock().unwrap();
            // 部品がさしなおされても、装置は覚えている
            let old = n.take();
            let (classic, mouse) = old.map_or_else(
                || (classic.into_iter().collect(), Mouse { awake: true, table: table(), ..Mouse::default() }),
                |o| (o.classic, o.mouse),
            );
            let mut m = Mock { out: c, classic, mouse, firmware: false, pieces: vec![], want: 0, scanning: false, creating: None, list: vec![], inquiring: false, passkey: None, flying: 0 };
            m.classic.values_mut().for_each(|c| c.up = false);
            m.mouse.up = false;
            *n = Some(m);
        }
        let mut q = vec![];
        let mut b = [0u8; 4096];
        while let Ok(n) = r.read(&mut b) {
            if n == 0 {
                break;
            }
            q.extend(&b[..n]);
            loop {
                let n = match q[..] {
                    [1, _, _, n, ..] => 4 + n as usize,
                    [2, _, _, lo, hi, ..] => 5 + u16::from_le_bytes([lo, hi]) as usize,
                    _ => break,
                };
                if q.len() < n {
                    break;
                }
                let p: Vec<u8> = q.drain(..n).collect();
                let mut g = now.lock().unwrap();
                let m = g.as_mut().unwrap();
                if p[0] == 1 { m.command(u16at(&p, 1), &p[4..]) } else { m.data(&p[1..]) }
            }
        }
        log("host gone".into());
    }
}
