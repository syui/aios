// Bluetooth LE の HID の装置 (マウスなど。HID over GATT): ペアリング (SMP: LE Secure Connections と、前からのやりかた)、
// GATT で report map と report をさがす、知らせを受けとる。番地が変わる装置 (RPA) は、まだ
use super::crypto::{self, Key};
use super::hci::ev;
use super::link::{In, Link, Res, after, bad, reason};
use super::store::{Dev, Kind, Ltk, Report};
use super::uhid::Ask;
use std::collections::VecDeque;
use std::convert::Infallible;
use std::time::Instant;

const ATT: u16 = 4;
const SIGNAL: u16 = 5;
const SMP: u16 = 6;
/// 受けとれる 1 つの大きさ (決まりの上)
const MTU: u16 = 517;

// UUID
const PRIMARY: u16 = 0x2800;
const CHARACTERISTIC: u16 = 0x2803;
const CCC: u16 = 0x2902;
const REPORT_REF: u16 = 0x2908;
const GAP: u16 = 0x1800;
const DEVICE: u16 = 0x180a;
const BATTERY: u16 = 0x180f;
const HID: u16 = 0x1812;
const NAME: u16 = 0x2a00;
const LEVEL: u16 = 0x2a19;
const REPORT_MAP: u16 = 0x2a4b;
const REPORT: u16 = 0x2a4d;
const PNP: u16 = 0x2a50;

fn u16at(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    let n = unsafe { libc::getrandom(b.as_mut_ptr() as _, N, 0) };
    assert_eq!(n, N as isize, "getrandom");
    b
}

struct Le<'a> {
    l: &'a mut Link,
    reports: Vec<Report>,
    power: (u16, u16),
    /// 返事を待っているあいだに届いた、カーネルからの頼み
    asks: VecDeque<Ask>,
    /// ペアリングの箱と、暗号のできごと (status)
    smp: VecDeque<Vec<u8>>,
    encrypted: Option<u8>,
    /// 部品の計算の答え
    curve: VecDeque<Vec<u8>>,
    reply: Option<Vec<u8>>,
}

pub fn run(l: &mut Link) -> Res<Infallible> {
    let Some(d) = l.dev() else { return bad("forgotten") };
    let mut g = Le { l, reports: d.reports.clone(), power: d.power, asks: VecDeque::new(), smp: VecDeque::new(), encrypted: None, curve: VecDeque::new(), reply: None };
    match &d.ltk {
        Some(k) => g.encrypt(k)?,
        None => g.pair(&d)?,
    }
    // 大きな箱が使えなければ、小さいまま
    let _ = g.request(&[&[2], &MTU.to_le_bytes()[..]].concat())?;
    if d.rd.is_empty() || d.reports.is_empty() {
        g.discover()?;
    }
    if !g.subscribe()? {
        // 覚えている場所とちがう (装置のソフトが新しくなった、など): もう一度さがす
        g.discover()?;
        if !g.subscribe()? {
            return bad("the device refused its reports");
        }
    }
    g.l.attach()?;
    g.hid()
}

impl Le<'_> {
    /// 1 つ受けとる。時間が終わったら false
    fn step(&mut self, until: Option<Instant>) -> Res<bool> {
        match self.l.next(until)? {
            In::Time => return Ok(false),
            In::Uhid(a) => self.asks.push_back(a),
            In::Frame(ATT, b) => self.att(b)?,
            In::Frame(SMP, b) if !b.is_empty() => self.smp.push_back(b),
            In::Frame(SIGNAL, b) if b.len() >= 4 => self.signal(&b)?,
            In::Event(ev::ENCRYPTED | ev::KEY_REFRESH, b) => {
                let on = b.len() < 4 || b[3] != 0;
                self.encrypted = Some(if b[0] == 0 && !on { 0x06 } else { b[0] });
            }
            In::Event(ev::LE, b) => self.curve.push_back(b),
            _ => {}
        }
        Ok(true)
    }

    fn signal(&mut self, b: &[u8]) -> Res<()> {
        match b[0] {
            // つながりの間隔を変えてほしい
            0x12 if b.len() >= 12 => {
                let v: Vec<u16> = (0..4).map(|i| u16at(b, 4 + i * 2)).collect();
                let ok = sane(&v);
                self.l.send(SIGNAL, &[0x13, b[1], 2, 0, !ok as u8, 0])?;
                if ok {
                    let p: Vec<u8> = [self.l.handle].iter().chain(&v).chain(&[0, 0]).flat_map(|v| v.to_le_bytes()).collect();
                    let _ = self.l.hci.cmd(0x2013, &p);
                }
                Ok(())
            }
            // 断られた、など
            0x01 | 0x13 => Ok(()),
            _ => self.l.send(SIGNAL, &[1, b[1], 2, 0, 0, 0]),
        }
    }

    // ---- 暗号とペアリング ----

    fn encrypt(&mut self, k: &Ltk) -> Res<()> {
        let mut p = self.l.handle.to_le_bytes().to_vec();
        p.extend(k.rand);
        p.extend(k.ediv.to_le_bytes());
        p.extend(k.key);
        self.encrypted = None;
        self.l.cmd(0x2019, &p)?;
        let until = after(10);
        loop {
            match self.encrypted.take() {
                Some(0) => return Ok(()),
                Some(n) => return bad(reason(n)),
                None if !self.step(until)? => return bad("no answer while starting encryption"),
                None => {}
            }
        }
    }

    /// ペアリングの箱を待つ
    fn wait(&mut self, code: u8, len: usize) -> Res<Vec<u8>> {
        let until = after(30);
        loop {
            while let Some(b) = self.smp.pop_front() {
                match b[0] {
                    5 => return bad(refused(b.get(1).copied().unwrap_or(0))),
                    c if c == code && b.len() > len => return Ok(b[1..=len].to_vec()),
                    // 装置からの「守って」: もうしている
                    0x0b => {}
                    // 数字を打っているところの知らせ
                    0x0e => {}
                    c => {
                        let _ = self.l.send(SMP, &[5, 8]);
                        return bad(format!("unexpected pairing message 0x{:02x}", c));
                    }
                }
            }
            if !self.step(until)? {
                return bad("pairing took too long");
            }
        }
    }

    fn key(&mut self, code: u8) -> Res<Key> {
        Ok(self.wait(code, 16)?.try_into().unwrap())
    }

    /// 部品に計算してもらった答え (LE のできごと what の、status のあと)
    fn computed(&mut self, what: u8) -> Res<Vec<u8>> {
        let until = after(10);
        loop {
            while let Some(b) = self.curve.pop_front() {
                if b[0] == what && b.len() >= 2 {
                    return if b[1] == 0 { Ok(b[2..].to_vec()) } else { bad("the public key of the device is wrong") };
                }
            }
            if !self.step(until)? {
                return bad("the Bluetooth adapter did not compute the key");
            }
        }
    }

    fn put(&self, code: u8, b: &[u8]) -> Res<()> {
        self.l.send(SMP, &[&[code], b].concat())
    }

    fn give_up<T>(&self, why: u8) -> Res<T> {
        let _ = self.put(5, &[why]);
        bad(refused(why))
    }

    fn pair(&mut self, d: &Dev) -> Res<()> {
        // キーボードには、画面の数字を打ってもらう (できないものなら、そのまま)
        let mitm = d.kind() == Kind::Keyboard;
        let req = [1, if mitm { 0 } else { 3 }, 0, 1 | if mitm { 4 } else { 0 } | if self.l.curve { 8 } else { 0 }, 16, 0, 3];
        self.l.send(SMP, &req)?;
        let res = self.wait(2, 6)?;
        let pres: [u8; 7] = [2, res[0], res[1], res[2], res[3], res[4], res[5]];
        if pres[4] < 16 {
            return self.give_up(6);
        }
        let secure = self.l.curve && pres[3] & 8 != 0;
        // 数字を打てるのは、KeyboardOnly (2) と KeyboardDisplay (4)
        let number = (mitm && matches!(pres[1], 2 | 4)).then(|| u32::from_le_bytes(random()) % 1_000_000);
        if let Some(n) = number {
            let a = self.l.addr;
            self.l.store.change(|s| s.passkey = Some((a, n)));
        }
        let mut tk: Key = [0; 16];
        tk[..4].copy_from_slice(&number.unwrap_or(0).to_le_bytes());
        let (a, b) = ((0, self.l.me), (d.random, self.l.addr));
        let ltk = if secure {
            let k = self.secure(&req, &pres, number.map(|_| tk), a, b)?;
            let k = Ltk { key: k, ..Ltk::default() };
            self.encrypt(&k)?;
            Some(k)
        } else {
            let mine: Key = random();
            self.put(3, &crypto::c1(&tk, &mine, &req, &pres, a, b))?;
            let confirm = self.key(3)?;
            self.put(4, &mine)?;
            let theirs = self.key(4)?;
            if crypto::c1(&tk, &theirs, &req, &pres, a, b) != confirm {
                return self.give_up(4);
            }
            self.encrypt(&Ltk { key: crypto::s1(&tk, &theirs, &mine), ..Ltk::default() })?;
            None
        };
        // 相手が配るもの: 鍵 (前からのやりかたのとき)、番地、署名の鍵
        let give = pres[6] & req[6];
        let ltk = if ltk.is_none() && give & 1 != 0 {
            let key = self.key(6)?;
            let b = self.wait(7, 10)?;
            Some(Ltk { key, ediv: u16at(&b, 0), rand: b[2..].try_into().unwrap() })
        } else {
            ltk
        };
        if give & 2 != 0 {
            self.wait(8, 16)?;
            self.wait(9, 7)?;
        }
        if ltk.is_none() {
            return bad("the device gave no key to remember");
        }
        self.l.edit(|d| d.ltk = ltk);
        self.l.store.change(|s| s.passkey = None);
        Ok(())
    }

    /// LE Secure Connections: LTK
    fn secure(&mut self, req: &[u8; 7], pres: &[u8; 7], number: Option<Key>, a: crypto::Who, b: crypto::Who) -> Res<Key> {
        self.curve.clear();
        self.l.cmd(0x2025, &[])?;
        let mine = self.computed(ev::LE_PUBLIC_KEY)?;
        if mine.len() < 64 {
            return bad("bad key from the adapter");
        }
        self.put(0x0c, &mine)?;
        let theirs = self.wait(0x0c, 64)?;
        if theirs == mine {
            return self.give_up(8);
        }
        self.l.cmd(0x2026, &theirs)?;
        let dh: [u8; 32] = self.computed(ev::LE_DHKEY)?.try_into().or_else(|_| bad("bad key from the adapter"))?;
        let (pa, pb): ([u8; 32], [u8; 32]) = (mine[..32].try_into().unwrap(), theirs[..32].try_into().unwrap());
        let (mut na, mut nb) = ([0; 16], [0; 16]);
        // 数字を打つなら、1 ビットずつ 20 回確かめる
        for i in 0..if number.is_some() { 20 } else { 1 } {
            na = random();
            let z = number.map_or(0, |n| 0x80 | n[i / 8] >> (i % 8) & 1);
            if number.is_some() {
                self.put(3, &crypto::f4(&pa, &pb, &na, z))?;
            }
            let confirm = self.key(3)?;
            self.put(4, &na)?;
            nb = self.key(4)?;
            if crypto::f4(&pb, &pa, &nb, z) != confirm {
                return self.give_up(4);
            }
        }
        let r = number.unwrap_or_default();
        let (mac, ltk) = crypto::f5(&dh, &na, &nb, a, b);
        self.put(0x0d, &crypto::f6(&mac, &na, &nb, &r, &req[1..4], a, b))?;
        if self.key(0x0d)? != crypto::f6(&mac, &nb, &na, &r, &pres[1..4], b, a) {
            return self.give_up(0x0b);
        }
        Ok(ltk)
    }

    // ---- GATT ----

    fn att(&mut self, b: Vec<u8>) -> Res<()> {
        match b.first() {
            // 知らせ
            Some(0x1b | 0x1d) if b.len() >= 3 => {
                self.notice(u16at(&b, 1), &b[3..]);
                if b[0] == 0x1d {
                    self.l.send(ATT, &[0x1e])?;
                }
            }
            // こちらの頼みへの返事 (奇数) と、断り
            Some(&c) if c & 1 == 1 => self.reply = Some(b),
            // 装置のほうから聞いてきた: 何も置いていない
            Some(2) => self.l.send(ATT, &[3, 23, 0])?,
            Some(&c) if c & 0x40 == 0 && c != 0x1e => {
                let h = u16at(&b, 1).to_le_bytes();
                self.l.send(ATT, &[1, c, h[0], h[1], if matches!(c, 4 | 6 | 8 | 0x10) { 0x0a } else { 1 }])?;
            }
            _ => {}
        }
        Ok(())
    }

    fn notice(&mut self, handle: u16, b: &[u8]) {
        if handle == self.power.0
            && let Some(&n) = b.first()
        {
            return self.l.battery(n.min(100));
        }
        if self.l.uhid.is_none() {
            return;
        }
        if let Some(r) = self.reports.iter().find(|r| r.value == handle && r.typ == 1) {
            let v = with_id(r.id, b);
            self.l.uhid().input(&v);
        }
    }

    /// 頼んで、返事を待つ。断られたら Err(理由)
    fn request(&mut self, b: &[u8]) -> Res<Result<Vec<u8>, u8>> {
        self.reply = None;
        self.l.send(ATT, b)?;
        let until = after(30);
        loop {
            if let Some(r) = self.reply.take() {
                if r[0] == 1 && r.get(1) == Some(&b[0]) {
                    return Ok(Err(r.get(4).copied().unwrap_or(0)));
                }
                if r[0] == b[0] + 1 {
                    return Ok(Ok(r[1..].to_vec()));
                }
            }
            if !self.step(until)? {
                return bad("the device stopped answering");
            }
        }
    }

    /// 値を読む (長いものは、続きも)
    fn read(&mut self, h: u16) -> Res<Option<Vec<u8>>> {
        let Ok(mut v) = self.request(&[&[0x0a], &h.to_le_bytes()[..]].concat())? else { return Ok(None) };
        let full = v.len();
        while full >= 22 && v.len() % full == 0 && v.len() < 4096 {
            let o = (v.len() as u16).to_le_bytes();
            match self.request(&[&[0x0c], &h.to_le_bytes()[..], &o].concat())? {
                Ok(m) if !m.is_empty() => v.extend(m),
                _ => break,
            }
        }
        Ok(Some(v))
    }

    /// 範囲の中を、op で順に聞く。返事の 1 つずつ (大きさは返事のはじめの 1 バイト)
    fn each(&mut self, op: u8, from: u16, to: u16, uuid: u16) -> Res<Vec<Vec<u8>>> {
        let (mut all, mut at): (Vec<Vec<u8>>, u16) = (vec![], from);
        while at <= to {
            let b = [&[op], &at.to_le_bytes()[..], &to.to_le_bytes(), &uuid.to_le_bytes()].concat();
            let Ok(r) = self.request(&b)? else { break };
            let n = r.first().map_or(0, |&n| n as usize);
            if n < 2 {
                break;
            }
            all.extend(r[1..].chunks_exact(n).map(<[u8]>::to_vec));
            // つぎは、サービスなら終わりの、ほかなら見つけた場所の、つぎから
            let last = all.last().map_or(0, |l| if op == 0x10 { u16at(l, 2) } else { u16at(l, 0) });
            if last < at || last == 0xffff {
                break;
            }
            at = last + 1;
        }
        Ok(all)
    }

    /// 範囲の中の説明 (descriptor): 場所と UUID
    fn details(&mut self, from: u16, to: u16) -> Res<Vec<(u16, u16)>> {
        let (mut all, mut at) = (vec![], from);
        while at <= to && at != 0 {
            let Ok(r) = self.request(&[&[4], &at.to_le_bytes()[..], &to.to_le_bytes()].concat())? else { break };
            let n = if r.first() == Some(&1) { 4 } else { 18 };
            let had = all.len();
            all.extend(r.get(1..).unwrap_or(&[]).chunks_exact(n).map(|c| (u16at(c, 0), if n == 4 { u16at(c, 2) } else { 0 })));
            match all.last() {
                Some(l) if all.len() > had && l.0 >= at => at = l.0.wrapping_add(1),
                _ => break,
            }
        }
        Ok(all)
    }

    fn discover(&mut self) -> Res<()> {
        let (mut rd, mut reports, mut power, mut id, mut name) = (vec![], vec![], (0, 0), None, None);
        for s in self.each(0x10, 1, 0xffff, PRIMARY)? {
            let (from, to) = (u16at(&s, 0), u16at(&s, 2));
            let what = if s.len() == 6 { u16at(&s, 4) } else { 0 };
            if !matches!(what, GAP | DEVICE | BATTERY | HID) {
                continue;
            }
            let chars = self.each(0x08, from, to, CHARACTERISTIC)?;
            for (i, c) in chars.iter().enumerate().filter(|(_, c)| c.len() == 7) {
                let (value, uuid) = (u16at(c, 3), u16at(c, 5));
                let end = chars.get(i + 1).map_or(to, |n| u16at(n, 0).saturating_sub(1));
                match uuid {
                    NAME => name = self.read(value)?,
                    PNP => id = self.read(value)?.filter(|v| v.len() >= 7),
                    REPORT_MAP if rd.is_empty() => rd = self.read(value)?.unwrap_or_default(),
                    LEVEL if power.0 == 0 => {
                        let ccc = self.details(value.saturating_add(1), end)?.iter().find(|d| d.1 == CCC).map_or(0, |d| d.0);
                        power = (value, ccc);
                    }
                    REPORT => {
                        let mut r = Report { id: 0, typ: 1, value, ccc: 0 };
                        for (h, u) in self.details(value.saturating_add(1), end)? {
                            match u {
                                CCC => r.ccc = h,
                                REPORT_REF => {
                                    if let Some(v) = self.read(h)?.filter(|v| v.len() >= 2) {
                                        (r.id, r.typ) = (v[0], v[1]);
                                    }
                                }
                                _ => {}
                            }
                        }
                        reports.push(r);
                    }
                    _ => {}
                }
            }
        }
        if rd.is_empty() || reports.is_empty() {
            return bad("this device is not a mouse, keyboard or controller (no HID service)");
        }
        (self.reports, self.power) = (reports.clone(), power);
        self.l.edit(|d| {
            (d.rd, d.reports, d.power) = (rd, reports, power);
            if let Some(v) = id {
                d.id = (u16at(&v, 1), u16at(&v, 3), u16at(&v, 5));
            }
            if let Some(n) = name.and_then(|n| String::from_utf8(n).ok()).filter(|n| d.name.is_empty() && !n.is_empty()) {
                d.name = n;
            }
        });
        Ok(())
    }

    /// 知らせを頼む。場所がちがうようなら false
    fn subscribe(&mut self) -> Res<bool> {
        for h in self.reports.iter().filter(|r| r.typ == 1).map(|r| r.ccc).collect::<Vec<_>>() {
            if h == 0 || self.request(&[&[0x12], &h.to_le_bytes()[..], &[1, 0]].concat())?.is_err() {
                return Ok(false);
            }
        }
        let (value, ccc) = self.power;
        if value != 0 {
            if ccc != 0 {
                let _ = self.request(&[&[0x12], &ccc.to_le_bytes()[..], &[1, 0]].concat())?;
            }
            if let Some(&n) = self.read(value)?.as_ref().and_then(|v| v.first()) {
                self.l.battery(n.min(100));
            }
        }
        Ok(true)
    }

    fn report(&self, id: u8, typ: u8) -> Option<u16> {
        self.reports.iter().find(|r| r.id == id && r.typ == typ).map(|r| r.value)
    }

    fn hid(&mut self) -> Res<Infallible> {
        let numbered = self.reports.iter().any(|r| r.id != 0);
        // 番号のあるものは、はじめの 1 バイトを外す
        let split = |b: &[u8]| if numbered { b.split_first().map_or((0, vec![]), |(i, r)| (*i, r.to_vec())) } else { (0, b.to_vec()) };
        loop {
            let Some(a) = self.asks.pop_front() else {
                self.step(None)?;
                continue;
            };
            match a {
                Ask::Output(t, b) => {
                    let (id, v) = split(&b);
                    if let Some(h) = self.report(id, if t == 1 { 2 } else { 3 }) {
                        self.l.send(ATT, &[&[0x52], &h.to_le_bytes()[..], &v].concat())?;
                    }
                }
                Ask::Get(n, id, t) => {
                    let v = match self.report(id, 3 - t.min(2)) {
                        Some(h) => self.read(h)?.map(|v| with_id(id, &v)),
                        None => None,
                    };
                    self.l.uhid().got(n, v.as_deref());
                }
                Ask::Set(n, t, b) => {
                    let (id, v) = split(&b);
                    let ok = match self.report(id, 3 - t.min(2)) {
                        Some(h) => self.request(&[&[0x12], &h.to_le_bytes()[..], &v].concat())?.is_ok(),
                        None => false,
                    };
                    self.l.uhid().set_done(n, ok);
                }
                Ask::Other => {}
            }
        }
    }
}

fn with_id(id: u8, b: &[u8]) -> Vec<u8> {
    let mut v = if id == 0 { vec![] } else { vec![id] };
    v.extend(b);
    v
}

/// つながりの間隔 (min、max、latency、timeout) が、決まりの中か (Linux の hci_check_conn_params)
pub fn sane(v: &[u16]) -> bool {
    let (min, max, latency, timeout) = (v[0] as u32, v[1] as u32, v[2] as u32, v[3] as u32);
    (6..=3200).contains(&min) && min <= max && max <= 3200 && (10..=3200).contains(&timeout) && latency <= 499 && (latency + 1) * max < timeout * 4
}

fn refused(why: u8) -> String {
    match why {
        1 => "the number was not typed".into(),
        4 | 0x0b => "pairing failed (wrong number, or someone in between)".into(),
        5 => "the device does not accept pairing now (put it into pairing mode)".into(),
        6 => "the encryption key is too short".into(),
        n => format!("the device refused pairing (0x{:02x})", n),
    }
}
