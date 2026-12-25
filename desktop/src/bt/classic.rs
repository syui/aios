// ふつうの Bluetooth (BR/EDR) の HID の装置 (DualSense、キーボードなど): 鍵の確かめと暗号、L2CAP の口、SDP、HIDP
// (Linux の net/bluetooth/{l2cap_core,hidp/core}.c と、BlueZ の input のすること)
use super::hci::ev;
use super::link::{End, In, Link, Res, after, bad, reason};
use super::sdp;
use super::uhid::Ask;
use std::convert::Infallible;
use std::time::Instant;

const SDP: u16 = 1;
const CONTROL: u16 = 0x11;
const INTERRUPT: u16 = 0x13;
/// こちらが受けとれる 1 つの大きさ (決まりの既定)
const MTU: u16 = 672;

struct Chan {
    psm: u16,
    local: u16,
    remote: u16,
    /// 相手が受けとれる大きさ
    mtu: usize,
    /// 決めあい: こちらの頼みに返事がきた、相手の頼みに返事をした
    ours: bool,
    theirs: bool,
}

struct Classic<'a> {
    l: &'a mut Link,
    chans: Vec<Chan>,
    /// つぎの口の番号と、合図の番号
    cid: u16,
    id: u8,
    /// 暗号になっている、確かめている
    secure: bool,
    asking: bool,
    /// 暗号になるのを待っている、相手からの頼み (合図の番号、こちらの口)
    waiting: Vec<(u8, u16)>,
}

enum Got {
    Data(u16, Vec<u8>),
    Uhid(Ask),
    Time,
    Other,
}

fn u16at(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}

pub fn run(l: &mut Link) -> Res<Infallible> {
    let mut c = Classic { l, chans: vec![], cid: 0x40, id: 0, secure: false, asking: false, waiting: vec![] };
    if c.l.outgoing {
        c.secure()?;
    } else {
        // つないできた装置は、自分で口を開く
        let until = after(20);
        while !(c.open(CONTROL) && c.open(INTERRUPT)) {
            if let Got::Time = c.step(until)? {
                return bad("the device connected, but did not open its HID channels");
            }
        }
    }
    if c.l.dev().is_some_and(|d| d.rd.is_empty()) {
        c.discover()?;
    }
    for psm in [CONTROL, INTERRUPT] {
        if !c.open(psm) {
            c.connect(psm)?;
        }
    }
    c.l.attach()?;
    c.hid()
}

impl Classic<'_> {
    fn sign(&mut self, code: u8, id: u8, p: &[u8]) -> Res<()> {
        let mut b = vec![code, id];
        b.extend((p.len() as u16).to_le_bytes());
        b.extend(p);
        self.l.send(1, &b)
    }

    fn fresh(&mut self) -> u8 {
        self.id = self.id % 255 + 1;
        self.id
    }

    fn chan(&mut self, psm: u16) -> Option<&mut Chan> {
        self.chans.iter_mut().find(|c| c.psm == psm)
    }

    fn open(&self, psm: u16) -> bool {
        self.chans.iter().any(|c| c.psm == psm && c.ours && c.theirs)
    }

    fn send(&mut self, psm: u16, b: &[u8]) -> Res<()> {
        match self.chan(psm) {
            // 大きすぎるものは、送っても捨てられる
            Some(c) if b.len() <= c.mtu => {
                let to = c.remote;
                self.l.send(to, b)
            }
            _ => Ok(()),
        }
    }

    /// 鍵を確かめはじめる (鍵がなければ、ここでペアリングになる)
    fn authenticate(&mut self) -> Res<()> {
        if !self.asking && !self.secure {
            self.asking = true;
            self.l.cmd(0x0411, &self.l.handle.to_le_bytes())?;
        }
        Ok(())
    }

    fn secure(&mut self) -> Res<()> {
        self.authenticate()?;
        // 数字を打ってもらうかもしれない
        let until = after(60);
        while !self.secure {
            if let Got::Time = self.step(until)? {
                return bad("pairing took too long");
            }
        }
        Ok(())
    }

    fn step(&mut self, until: Option<Instant>) -> Res<Got> {
        match self.l.next(until)? {
            In::Time => return Ok(Got::Time),
            In::Uhid(a) => return Ok(Got::Uhid(a)),
            In::Frame(1, b) => {
                let mut b = &b[..];
                while b.len() >= 4 {
                    let n = 4 + u16at(b, 2) as usize;
                    if n > b.len() {
                        break;
                    }
                    self.signal(b[0], b[1], &b[4..n])?;
                    b = &b[n..];
                }
            }
            In::Frame(cid, b) => {
                let Some(psm) = self.chans.iter().find(|c| c.local == cid).map(|c| c.psm) else { return Ok(Got::Other) };
                if psm == SDP && !self.l.outgoing {
                    if let Some(r) = sdp::nothing(&b) {
                        self.send(SDP, &r)?;
                    }
                    // こちらからの SDP の答えなら、nothing は番号 1 (まちがい) になるが、相手は捨てる
                }
                return Ok(Got::Data(psm, b));
            }
            In::Event(ev::AUTH_DONE, b) => {
                self.asking = false;
                match b[0] {
                    0 if !self.secure => {
                        self.l.cmd(0x0413, &[b[1], b[2], 1])?;
                    }
                    // 相手も同じときに始めた: 相手のほうが終わるのを待つ
                    0 | 0x23 | 0x2a => {}
                    n => return bad(reason(n)),
                }
            }
            In::Event(ev::ENCRYPTED, b) => {
                if b[0] != 0 {
                    return bad(reason(b[0]));
                }
                if b[3] == 0 {
                    return bad("the device turned encryption off");
                }
                // 鍵が短すぎれば、やめる (Linux と同じ 7 バイトから)
                if let Ok(v) = self.l.hci.cmd(0x1408, &self.l.handle.to_le_bytes())
                    && v.get(2).is_some_and(|&n| n < 7)
                {
                    return bad("the encryption key is too short");
                }
                self.secure = true;
                for (id, local) in std::mem::take(&mut self.waiting) {
                    self.accept(id, local)?;
                }
            }
            _ => {}
        }
        Ok(Got::Other)
    }

    /// 相手の開いた口に、いいよと返して、決めあいを始める
    fn accept(&mut self, id: u8, local: u16) -> Res<()> {
        let Some(remote) = self.chans.iter().find(|c| c.local == local).map(|c| c.remote) else { return Ok(()) };
        self.answer(id, local, remote, 0, 0)?;
        self.configure(remote)
    }

    fn answer(&mut self, id: u8, local: u16, remote: u16, result: u16, status: u16) -> Res<()> {
        let b: Vec<u8> = [local, remote, result, status].iter().flat_map(|v| v.to_le_bytes()).collect();
        self.sign(3, id, &b)
    }

    fn configure(&mut self, remote: u16) -> Res<()> {
        let id = self.fresh();
        let mut b = [remote, 0].map(u16::to_le_bytes).concat();
        b.extend([1, 2]);
        b.extend(MTU.to_le_bytes());
        self.sign(4, id, &b)
    }

    fn signal(&mut self, code: u8, id: u8, b: &[u8]) -> Res<()> {
        match code {
            // 口を開きたい
            2 => {
                let (psm, remote) = (u16at(b, 0), u16at(b, 2));
                if !matches!(psm, SDP | CONTROL | INTERRUPT) {
                    return self.answer(id, 0, remote, 2, 0);
                }
                // 覚えている装置だけがここまで来る。同じ口をもう一度なら、作りなおす
                self.chans.retain(|c| c.psm != psm);
                let local = self.new_chan(psm, remote);
                if psm == SDP || self.secure {
                    return self.accept(id, local);
                }
                self.answer(id, local, remote, 1, 1)?;
                self.waiting.push((id, local));
                self.authenticate()?;
            }
            // 開いた (返事)
            3 => {
                let (remote, local, result) = (u16at(b, 0), u16at(b, 2), u16at(b, 4));
                let Some(c) = self.chans.iter_mut().find(|c| c.local == local) else { return Ok(()) };
                match result {
                    0 => {
                        c.remote = remote;
                        self.configure(remote)?;
                    }
                    1 => {}
                    n => {
                        let psm = c.psm;
                        self.chans.retain(|c| c.local != local);
                        return bad(format!("the device refused channel 0x{:02x} ({})", psm, n));
                    }
                }
            }
            // 決めあい: 頼み。ふつうの送りかただけを使う
            4 => {
                let (local, flags) = (u16at(b, 0), u16at(b, 2));
                let Some(i) = self.chans.iter().position(|c| c.local == local) else {
                    // 口がない
                    let [lo, hi] = local.to_le_bytes();
                    return self.sign(1, id, &[2, 0, lo, hi, 0, 0]);
                };
                let (mut no, mut odd) = (vec![], vec![]);
                let mut o = b.get(4..).unwrap_or(&[]);
                while o.len() >= 2 && o.len() >= 2 + o[1] as usize {
                    let (x, rest) = o.split_at(2 + o[1] as usize);
                    match (x[0] & 0x7f, x.len()) {
                        (1, 4) => self.chans[i].mtu = u16at(x, 2).max(48) as usize,
                        (4, 3..) if x[2] != 0 => no.extend([4, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
                        (2..=5, _) => {}
                        // 上のビットは「知らなければ無視していい」
                        _ if x[0] & 0x80 == 0 => odd.extend(x),
                        _ => {}
                    }
                    o = rest;
                }
                let (result, back) = if !odd.is_empty() { (3, odd) } else if !no.is_empty() { (1, no) } else { (0, vec![]) };
                let mut r = [self.chans[i].remote, flags & 1, result].map(u16::to_le_bytes).concat();
                r.extend(back);
                self.sign(5, id, &r)?;
                if result == 0 && flags & 1 == 0 {
                    self.chans[i].theirs = true;
                }
            }
            // 決めあい: 返事
            5 => {
                let (local, result) = (u16at(b, 0), u16at(b, 4));
                if let Some(c) = self.chans.iter_mut().find(|c| c.local == local) {
                    match result {
                        0 => c.ours = true,
                        4 => {}
                        // 大きさを言わずに、もう一度 (既定のまま)
                        _ => {
                            let to = c.remote;
                            let id = self.fresh();
                            self.sign(4, id, &[to, 0].map(u16::to_le_bytes).concat())?;
                        }
                    }
                }
            }
            // 閉じたい
            6 => {
                let (local, remote) = (u16at(b, 0), u16at(b, 2));
                let was = self.chans.iter().find(|c| c.local == local).map(|c| c.psm);
                self.chans.retain(|c| c.local != local);
                self.sign(7, id, &[local, remote].map(u16::to_le_bytes).concat())?;
                if matches!(was, Some(CONTROL | INTERRUPT)) {
                    return Err(End::Close);
                }
            }
            7 => {
                let local = u16at(b, 2);
                self.chans.retain(|c| c.local != local);
            }
            8 => self.sign(9, id, b)?,
            // できることを聞かれた: ふつうのことだけ
            10 => {
                let t = u16at(b, 0);
                let mut r = t.to_le_bytes().to_vec();
                match t {
                    2 => r.extend([0; 6]),
                    3 => r.extend([0, 0, 2, 0, 0, 0, 0, 0, 0, 0]),
                    _ => r.extend([1, 0]),
                }
                self.sign(11, id, &r)?;
            }
            // 断られた、つながりかたの返事など
            1 | 9 | 11 => {}
            _ => self.sign(1, id, &[0, 0])?,
        }
        Ok(())
    }

    fn new_chan(&mut self, psm: u16, remote: u16) -> u16 {
        let local = self.cid;
        self.cid = if local == 0xffff { 0x40 } else { local + 1 };
        self.chans.push(Chan { psm, local, remote, mtu: 672, ours: false, theirs: false });
        local
    }

    fn connect(&mut self, psm: u16) -> Res<()> {
        self.secure()?;
        let local = self.new_chan(psm, 0);
        let id = self.fresh();
        self.sign(2, id, &[psm, local].map(u16::to_le_bytes).concat())?;
        let until = after(10);
        while !self.open(psm) {
            if let Got::Time = self.step(until)? {
                return bad(format!("channel 0x{:02x} did not open", psm));
            }
        }
        Ok(())
    }

    /// report descriptor と、会社と製品の番号を聞く
    fn discover(&mut self) -> Res<()> {
        self.chans.retain(|c| c.psm != SDP);
        self.connect(SDP)?;
        let hid = self.records(1, sdp::HID)?;
        let Some(rd) = hid.as_ref().and_then(|r| r.descriptor()).map(<[u8]>::to_vec) else {
            return bad("this device is not a mouse, keyboard or controller (no HID descriptor)");
        };
        let pnp = self.records(2, sdp::PNP)?;
        let num = |id| pnp.as_ref().and_then(|r| r.get(id)?.num()).unwrap_or(0) as u16;
        let id = (num(0x0201), num(0x0202), num(0x0203));
        self.l.edit(|d| (d.rd, d.id) = (rd, id));
        if let Some((remote, local)) = self.chan(SDP).map(|c| (c.remote, c.local)) {
            let n = self.fresh();
            self.sign(6, n, &[remote, local].map(u16::to_le_bytes).concat())?;
        }
        Ok(())
    }

    fn records(&mut self, tid: u16, uuid: u16) -> Res<Option<sdp::Records>> {
        let (mut all, mut cont) = (vec![], vec![]);
        loop {
            self.send(SDP, &sdp::request(tid, uuid, &cont))?;
            let until = after(10);
            loop {
                match self.step(until)? {
                    Got::Time => return bad("no answer to the service search"),
                    Got::Data(SDP, b) => {
                        // 断られたら (種類 1)、ないのと同じ
                        let Some((part, c)) = sdp::response(tid, &b) else { return Ok(None) };
                        all.extend(part);
                        cont = c.to_vec();
                        break;
                    }
                    _ => {}
                }
            }
            if cont.is_empty() || all.len() > 65536 {
                return Ok(sdp::Records::parse(&all));
            }
        }
    }

    /// 使っているあいだ: 装置からの report をカーネルへ、カーネルからの頼みを装置へ
    fn hid(&mut self) -> Res<Infallible> {
        // カーネルに答えを待たせている頼み: 番号、聞くほうか、いつまで
        let mut ask: Option<(u32, bool, Option<Instant>)> = None;
        loop {
            match self.step(ask.as_ref().and_then(|a| a.2))? {
                Got::Time => {
                    if let Some((id, get, _)) = ask.take() {
                        self.reply(id, get, None);
                    }
                }
                Got::Data(CONTROL | INTERRUPT, b) if b.first() == Some(&0xa1) => {
                    self.l.uhid().input(&b[1..]);
                    self.charge(&b[1..]);
                }
                Got::Data(CONTROL, b) => match b.first() {
                    // 聞いたことの答え
                    Some(0xa2 | 0xa3) if ask.is_some_and(|a| a.1) => {
                        let (id, ..) = ask.take().unwrap();
                        self.reply(id, true, Some(&b[1..]));
                    }
                    // 返事だけ (0 はできた)
                    Some(&h) if h >> 4 == 0 => {
                        if let Some((id, get, _)) = ask.take() {
                            self.reply(id, get, Some(&[][..]).filter(|_| h == 0 && !get));
                        }
                    }
                    // 装置が、この組をやめた
                    Some(0x15) => return Err(End::Close),
                    _ => {}
                },
                Got::Uhid(Ask::Output(1, b)) => self.send(INTERRUPT, &[&[0xa2], &b[..]].concat())?,
                Got::Uhid(Ask::Output(_, b)) => self.send(CONTROL, &[&[0x53], &b[..]].concat())?,
                Got::Uhid(Ask::Get(id, n, t)) => {
                    if ask.is_some() {
                        self.reply(id, true, None);
                    } else {
                        ask = Some((id, true, after(5)));
                        self.send(CONTROL, &[0x43 - t.min(2), n])?;
                    }
                }
                Got::Uhid(Ask::Set(id, t, b)) => {
                    if ask.is_some() {
                        self.reply(id, false, None);
                    } else {
                        ask = Some((id, false, after(5)));
                        self.send(CONTROL, &[&[0x53 - t.min(2)], &b[..]].concat())?;
                    }
                }
                _ => {}
            }
        }
    }

    fn reply(&mut self, id: u32, get: bool, r: Option<&[u8]>) {
        let u = self.l.uhid();
        if get { u.got(id, r) } else { u.set_done(id, r.is_some()) }
    }

    /// DualSense の電池 (10 ずつ): report 0x31 の中の 1 バイト
    fn charge(&self, b: &[u8]) {
        if b.len() == 78 && b[0] == 0x31 {
            self.l.battery(if b[54] >> 4 == 2 { 100 } else { ((b[54] & 0xf) * 10 + 5).min(100) });
        }
    }
}
