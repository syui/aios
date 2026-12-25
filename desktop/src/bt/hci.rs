// HCI (ホストと、Bluetooth の部品のあいだの決まり)。読む thread が 1 つあって、コマンドの答え、データを出していい数、
// 装置ごとのデータとできごとをふり分ける。コマンドはどの thread からでも出せる (1 つずつ、答えを待つ)
use super::port::{Packet, Port};
use std::collections::HashMap;
use std::os::fd::RawFd;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// 番地 (小さい桁から)
pub type Addr = [u8; 6];

pub fn show(a: &Addr) -> String {
    a.iter().rev().map(|b| format!("{:02X}", b)).collect::<Vec<_>>().join(":")
}

pub fn parse(s: &str) -> Option<Addr> {
    let v: Vec<u8> = s.split(':').map(|x| u8::from_str_radix(x, 16)).collect::<Result<_, _>>().ok()?;
    let mut a: Addr = v.try_into().ok()?;
    a.reverse();
    Some(a)
}

/// つながっている装置 1 つあてのもの
pub enum Ev {
    /// HCI のデータ: 続きか (PB)、中身
    Data(bool, Vec<u8>),
    /// この装置 (handle) のできごと: 番号と中身
    Event(u8, Vec<u8>),
    /// /dev/uhid から来たもの
    Uhid(Vec<u8>),
    /// 切れた (理由)
    Down(u8),
    /// 切って
    Close,
}

/// manager へ
pub enum Msg {
    Event(u8, Vec<u8>),
    /// つながった: 番地、LE か、handle、届くもの
    Up(Addr, bool, u16, Receiver<Ev>),
    /// 部品がなくなった
    Gone(String),
    /// 窓やコマンドから
    Ask(String, Sender<String>),
    /// 装置 (handle) の thread が終わった。ふつうでないときは理由
    Done(Addr, u16, Option<String>),
}

struct Route {
    addr: Addr,
    tx: Sender<Ev>,
    le: bool,
    /// 部品に渡して、まだ出ていないデータの数
    flying: usize,
}

#[derive(Default)]
struct Slot {
    op: u16,
    answer: Option<Result<Vec<u8>, u8>>,
}

/// 部品の中のデータの置き場: 1 つの大きさと、空いている数
#[derive(Default, Clone, Copy)]
struct Room {
    size: usize,
    free: usize,
}

#[derive(Default)]
struct Rooms {
    classic: Room,
    /// LE 用 (大きさが 0 なら classic といっしょ)
    le: Room,
    gone: bool,
}

pub struct Hci {
    port: Port,
    one: Mutex<()>,
    slot: Mutex<Slot>,
    answered: Condvar,
    rooms: Mutex<Rooms>,
    freed: Condvar,
    routes: Mutex<HashMap<u16, Route>>,
    /// /dev/uhid の口と、その装置の thread
    uhids: Mutex<Vec<(RawFd, Sender<Ev>)>>,
    // 鍵の順: rooms を持ったまま routes を取る。逆はしない
    /// uhids が変わったら、読む thread を起こす
    poke: RawFd,
}

/// できごとの番号
pub mod ev {
    pub const INQUIRY_DONE: u8 = 0x01;
    pub const INQUIRY_RESULT: u8 = 0x02;
    pub const CONNECTED: u8 = 0x03;
    pub const CONNECT_REQUEST: u8 = 0x04;
    pub const DISCONNECTED: u8 = 0x05;
    pub const AUTH_DONE: u8 = 0x06;
    pub const NAME: u8 = 0x07;
    pub const ENCRYPTED: u8 = 0x08;
    pub const COMMAND_DONE: u8 = 0x0e;
    pub const COMMAND_STATUS: u8 = 0x0f;
    pub const SENT: u8 = 0x13;
    pub const PIN: u8 = 0x16;
    pub const KEY_REQUEST: u8 = 0x17;
    pub const KEY: u8 = 0x18;
    pub const INQUIRY_RSSI: u8 = 0x22;
    pub const INQUIRY_EXTENDED: u8 = 0x2f;
    pub const KEY_REFRESH: u8 = 0x30;
    pub const IO_REQUEST: u8 = 0x31;
    pub const CONFIRM: u8 = 0x33;
    pub const PASSKEY_REQUEST: u8 = 0x34;
    pub const PAIRED: u8 = 0x36;
    pub const PASSKEY: u8 = 0x3b;
    pub const LE: u8 = 0x3e;
    // LE の中の番号 (Vec の先頭)
    pub const LE_CONNECTED: u8 = 0x01;
    pub const LE_ADVERT: u8 = 0x02;
    pub const LE_PARAMS: u8 = 0x06;
    pub const LE_PUBLIC_KEY: u8 = 0x08;
    pub const LE_DHKEY: u8 = 0x09;
}

/// できごとの中身 b が、番号 code のものとして足りるか (足りないものを読むと、読む thread が終わってしまう)
fn whole(code: u8, b: &[u8]) -> bool {
    let least = match code {
        ev::LE => match b {
            [ev::LE_CONNECTED, 0, ..] => 12,
            [ev::LE_PARAMS, ..] => 11,
            _ => 2,
        },
        ev::KEY => 22,
        ev::CONNECTED | ev::CONNECT_REQUEST | ev::PASSKEY => 10,
        ev::NAME if b.first() == Some(&0) => 7,
        ev::DISCONNECTED | ev::ENCRYPTED => 4,
        ev::AUTH_DONE | ev::KEY_REFRESH => 3,
        _ => 1,
    };
    b.len() >= least
}

impl Hci {
    /// 読む thread を起こす
    pub fn start(port: Port, msgs: Sender<Msg>) -> Arc<Hci> {
        let poke = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        let h = Arc::new(Hci { port, one: Mutex::default(), slot: Mutex::default(), answered: Condvar::new(), rooms: Mutex::default(), freed: Condvar::new(), routes: Mutex::default(), uhids: Mutex::default(), poke });
        let me = h.clone();
        std::thread::spawn(move || {
            let why = me.read(&msgs);
            me.rooms.lock().unwrap().gone = true;
            me.freed.notify_all();
            for (_, r) in me.routes.lock().unwrap().drain() {
                let _ = r.tx.send(Ev::Down(0));
            }
            let _ = msgs.send(Msg::Gone(why));
        });
        h
    }

    fn read(&self, msgs: &Sender<Msg>) -> String {
        loop {
            let uhids = self.uhids.lock().unwrap().clone();
            let (fd, want) = self.port.fd();
            let mut p = vec![libc::pollfd { fd, events: want, revents: 0 }, libc::pollfd { fd: self.poke, events: libc::POLLIN, revents: 0 }];
            p.extend(uhids.iter().map(|u| libc::pollfd { fd: u.0, events: libc::POLLIN, revents: 0 }));
            if unsafe { libc::poll(p.as_mut_ptr(), p.len() as _, -1) } < 0 {
                continue;
            }
            if p[1].revents != 0 {
                let mut n = 0u64;
                unsafe { libc::read(self.poke, &mut n as *mut _ as _, 8) };
                if self.rooms.lock().unwrap().gone {
                    return "closed".into();
                }
            }
            if p[0].revents != 0 {
                match self.port.recv() {
                    Ok(v) => v.into_iter().for_each(|x| self.sort(x, msgs)),
                    Err(e) => return e.to_string(),
                }
            }
            for (u, q) in uhids.iter().zip(&p[2..]).filter(|(_, q)| q.revents != 0) {
                let mut b = vec![0u8; 4380];
                let n = unsafe { libc::read(q.fd, b.as_mut_ptr() as _, b.len()) };
                if n > 0 {
                    b.truncate(n as usize);
                    let _ = u.1.send(Ev::Uhid(b));
                }
            }
        }
    }

    fn sort(&self, p: Packet, msgs: &Sender<Msg>) {
        let u16at = |b: &[u8], o: usize| b.get(o..o + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
        let (code, b) = match p {
            Packet::Acl(b) => {
                let h = u16at(&b, 0);
                if let Some(r) = self.routes.lock().unwrap().get(&(h & 0xfff)) {
                    let _ = r.tx.send(Ev::Data(h >> 12 & 3 == 1, b[4..].to_vec()));
                }
                return;
            }
            Packet::Event(b) => (b[0], b[2..].to_vec()),
        };
        if !whole(code, &b) {
            return;
        }
        match code {
            ev::COMMAND_DONE => self.answer(u16at(&b, 1), b.get(3).map_or(Ok(vec![]), |&s| if s == 0 { Ok(b[4..].to_vec()) } else { Err(s) })),
            ev::COMMAND_STATUS => self.answer(u16at(&b, 2), if b[0] == 0 { Ok(vec![]) } else { Err(b[0]) }),
            ev::SENT => {
                // handle と数の組
                for i in 0..b[0] as usize {
                    let (h, k) = (u16at(&b, 1 + i * 4) & 0xfff, u16at(&b, 3 + i * 4) as usize);
                    let got = self.routes.lock().unwrap().get_mut(&h).map(|r| {
                        let k = k.min(r.flying);
                        r.flying -= k;
                        (r.le, k)
                    });
                    if let Some((le, k)) = got {
                        self.free(le, k);
                    }
                }
            }
            ev::CONNECTED if b[0] == 0 && b[9] == 1 => self.up(u16at(&b, 1), b[3..9].try_into().unwrap(), false, msgs),
            ev::LE if b[0] == ev::LE_CONNECTED && b[1] == 0 => {
                self.up(u16at(&b, 2), b[6..12].try_into().unwrap(), true, msgs);
            }
            ev::DISCONNECTED => {
                let gone = self.routes.lock().unwrap().remove(&(u16at(&b, 1) & 0xfff));
                if let Some(r) = gone {
                    self.free(r.le, r.flying);
                    let _ = r.tx.send(Ev::Down(b[3]));
                }
            }
            // handle のあるもの
            ev::AUTH_DONE | ev::ENCRYPTED | ev::KEY_REFRESH => {
                if let Some(r) = self.routes.lock().unwrap().get(&(u16at(&b, 1) & 0xfff)) {
                    let _ = r.tx.send(Ev::Event(code, b));
                }
            }
            _ => {
                let _ = msgs.send(Msg::Event(code, b));
            }
        }
    }

    fn up(&self, handle: u16, addr: Addr, le: bool, msgs: &Sender<Msg>) {
        let (tx, rx) = channel();
        self.routes.lock().unwrap().insert(handle & 0xfff, Route { addr, tx, le, flying: 0 });
        let _ = msgs.send(Msg::Up(addr, le, handle & 0xfff, rx));
    }

    fn free(&self, le: bool, n: usize) {
        let mut r = self.rooms.lock().unwrap();
        if le && r.le.size != 0 { r.le.free += n } else { r.classic.free += n }
        self.freed.notify_all();
    }

    fn answer(&self, op: u16, a: Result<Vec<u8>, u8>) {
        let mut s = self.slot.lock().unwrap();
        if s.op == op && op != 0 {
            s.answer = Some(a);
            self.answered.notify_all();
        }
    }

    /// コマンドを出して、答え (status のあと) を待つ。だめなら status か、答えがなければ 0xff
    pub fn cmd(&self, op: u16, p: &[u8]) -> Result<Vec<u8>, u8> {
        let _one = self.one.lock().unwrap();
        *self.slot.lock().unwrap() = Slot { op, answer: None };
        self.raw(op, p)?;
        let until = Instant::now() + Duration::from_secs(5);
        let mut s = self.slot.lock().unwrap();
        loop {
            if let Some(a) = s.answer.take() {
                s.op = 0;
                return a;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || self.rooms.lock().unwrap().gone {
                s.op = 0;
                return Err(0xff);
            }
            s = self.answered.wait_timeout(s, left.min(Duration::from_millis(200))).unwrap().0;
        }
    }

    /// 答えを待たない
    pub fn send_only(&self, op: u16) {
        let _one = self.one.lock().unwrap();
        let _ = self.raw(op, &[]);
    }

    fn raw(&self, op: u16, p: &[u8]) -> Result<(), u8> {
        let mut b = op.to_le_bytes().to_vec();
        b.push(p.len() as u8);
        b.extend(p);
        self.port.command(&b).map_err(|_| 0xff)
    }

    pub fn set_rooms(&self, classic: (usize, usize), le: (usize, usize)) {
        let mut r = self.rooms.lock().unwrap();
        r.classic = Room { size: classic.0, free: classic.1 };
        r.le = Room { size: le.0, free: le.1 };
    }

    /// L2CAP の 1 つを、部品の置き場の大きさに分けて送る。切れていれば Err
    pub fn data(&self, handle: u16, b: &[u8]) -> Result<(), ()> {
        let le = self.routes.lock().unwrap().get(&handle).ok_or(())?.le;
        let mut rest = b;
        let mut first = true;
        while !rest.is_empty() {
            let mut r = self.rooms.lock().unwrap();
            let size = loop {
                if r.gone || !self.routes.lock().unwrap().contains_key(&handle) {
                    return Err(());
                }
                let room = if le && r.le.size != 0 { &mut r.le } else { &mut r.classic };
                if room.free > 0 && room.size > 0 {
                    room.free -= 1;
                    break room.size;
                }
                r = self.freed.wait_timeout(r, Duration::from_millis(500)).unwrap().0;
            };
            drop(r);
            let (a, z) = rest.split_at(rest.len().min(size));
            rest = z;
            // PB: 続きは 1、はじめは 2 (LE は 0)
            let pb = if !first { 1 } else if le { 0 } else { 2 };
            first = false;
            let mut p = (handle | pb << 12).to_le_bytes().to_vec();
            p.extend((a.len() as u16).to_le_bytes());
            p.extend(a);
            let there = self.routes.lock().unwrap().get_mut(&handle).map(|r| r.flying += 1).is_some();
            if !there {
                self.free(le, 1);
                return Err(());
            }
            self.port.acl(p).map_err(|_| ())?;
        }
        Ok(())
    }

    /// 装置の thread へ
    pub fn tell(&self, addr: &Addr, e: Ev) -> bool {
        self.routes.lock().unwrap().values().find(|r| r.addr == *addr).is_some_and(|r| r.tx.send(e).is_ok())
    }

    /// LE の装置みなへ (楕円曲線の計算の答えには、handle がない)
    pub fn tell_le(&self, b: &[u8]) {
        self.routes.lock().unwrap().values().filter(|r| r.le).for_each(|r| drop(r.tx.send(Ev::Event(ev::LE, b.to_vec()))));
    }

    /// この装置の口あてに届くものを、もう 1 つの送り口で (uhid のため)
    pub fn watch(&self, fd: RawFd, handle: u16) {
        if let Some(r) = self.routes.lock().unwrap().get(&handle) {
            let mut u = self.uhids.lock().unwrap();
            u.retain(|x| x.0 != fd);
            u.push((fd, r.tx.clone()));
        }
        self.wake();
    }

    pub fn unwatch(&self, fd: RawFd) {
        self.uhids.lock().unwrap().retain(|x| x.0 != fd);
        self.wake();
    }

    fn wake(&self) {
        unsafe { libc::write(self.poke, &1u64 as *const _ as _, 8) };
    }

    /// 読む thread を終わらせる
    pub fn close(&self) {
        self.rooms.lock().unwrap().gone = true;
        self.freed.notify_all();
        self.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_events() {
        assert!(!whole(ev::ENCRYPTED, &[0, 1, 0]) && whole(ev::ENCRYPTED, &[0, 1, 0, 1]));
        assert!(!whole(ev::LE, &[ev::LE_CONNECTED, 0, 1]) && whole(ev::LE, &[ev::LE_CONNECTED, 0x3c]));
        assert!(!whole(ev::NAME, &[0]) && whole(ev::NAME, &[4]) && !whole(ev::INQUIRY_DONE, &[]));
    }
}
