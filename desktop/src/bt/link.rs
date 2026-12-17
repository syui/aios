// つながっている装置 1 つ (thread 1 つ)。L2CAP の箱を組みたてて、ふつうの Bluetooth (classic.rs) か LE (le.rs) の順番に
// 渡す。どちらも、カーネルの装置 (uhid.rs) ができたら、あとは行き来させるだけ
use super::hci::{Addr, Ev, Hci, Msg};
use super::store::{Dev, Kind, Now, Store};
use super::uhid::{Ask, Uhid};
use super::{classic, le};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// 届いたもの
pub enum In {
    /// L2CAP の口と中身
    Frame(u16, Vec<u8>),
    Event(u8, Vec<u8>),
    Uhid(Ask),
    /// 待つ時間が終わった
    Time,
}

/// 終わりかた
pub enum End {
    Down(u8),
    Close,
    Bad(String),
}

pub type Res<T> = Result<T, End>;

pub fn bad<T>(s: impl Into<String>) -> Res<T> {
    Err(End::Bad(s.into()))
}

/// 待つ時間のおしまい
pub fn after(secs: u64) -> Option<Instant> {
    Some(Instant::now() + Duration::from_secs(secs))
}

pub struct Link {
    pub hci: Arc<Hci>,
    pub store: Arc<Store>,
    /// この機械の番地
    pub me: Addr,
    pub addr: Addr,
    pub handle: u16,
    pub le: bool,
    /// こちらからつないだ
    pub outgoing: bool,
    /// LE Secure Connections の計算が、部品でできる
    pub curve: bool,
    pub rx: Receiver<Ev>,
    /// 組みたてているところ
    pub part: Vec<u8>,
    pub uhid: Option<Uhid>,
}

/// Bluetooth の理由の番号 (Core Specification Vol 1 Part F) のうち、人に言うもの
pub fn reason(n: u8) -> String {
    match n {
        0x04 | 0x3c | 0x3e => "no answer from the device (is it on and near?)".into(),
        0x05 | 0x06 | 0x3d => "the device has forgotten this computer: forget it here too, then pair again".into(),
        0x08 => "the connection was lost".into(),
        0x16 | 0x18 | 0x0d..=0x0f => "the device refused".into(),
        _ => format!("Bluetooth error 0x{:02x}", n),
    }
}

impl Link {
    /// thread の中身
    pub fn run(mut self, msgs: Sender<Msg>) {
        let end = if self.le { le::run(&mut self) } else { classic::run(&mut self) };
        let Err(end) = end;
        if !matches!(end, End::Down(_)) {
            // 0x13: 使う人が切った
            let _ = self.hci.cmd(0x0406, &[self.handle as u8, (self.handle >> 8) as u8, 0x13]);
            let until = Instant::now() + Duration::from_secs(5);
            while let Ok(e) = self.rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                if let Ev::Down(_) = e {
                    break;
                }
            }
        }
        let ran = self.uhid.is_some();
        if let Some(mut u) = self.uhid.take() {
            self.hci.unwatch(u.fd());
            if self.dev().is_some_and(|d| d.paired() && matches!(d.kind(), Kind::Mouse | Kind::Keyboard)) {
                u.release();
                self.store.kept.lock().unwrap().insert(self.addr, u);
            }
        }
        let why = match end {
            End::Bad(e) => Some(e),
            // 使いはじめる前に切れた
            End::Down(n) if !ran => Some(reason(n)),
            _ => None,
        };
        let _ = msgs.send(Msg::Done(self.addr, self.handle, why));
    }

    pub fn dev(&self) -> Option<Dev> {
        self.store.dev(&self.addr)
    }

    pub fn edit(&self, f: impl FnOnce(&mut Dev)) {
        self.store.edit(&self.addr, f);
    }

    pub fn next(&mut self, until: Option<Instant>) -> Res<In> {
        loop {
            let e = match until {
                None => self.rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(t) => self.rx.recv_timeout(t.saturating_duration_since(Instant::now())),
            };
            match e {
                Ok(Ev::Data(more, b)) => {
                    if !more {
                        self.part.clear();
                    } else if self.part.is_empty() {
                        continue;
                    }
                    self.part.extend(b);
                    let Some(h) = self.part.first_chunk::<4>() else { continue };
                    let (n, cid) = (4 + u16::from_le_bytes([h[0], h[1]]) as usize, u16::from_le_bytes([h[2], h[3]]));
                    if self.part.len() >= n {
                        let mut b = std::mem::take(&mut self.part);
                        b.truncate(n);
                        b.drain(..4);
                        return Ok(In::Frame(cid, b));
                    }
                }
                Ok(Ev::Event(c, b)) => return Ok(In::Event(c, b)),
                Ok(Ev::Uhid(b)) => return Ok(In::Uhid(Uhid::parse(&b))),
                Ok(Ev::Down(n)) => return Err(End::Down(n)),
                Ok(Ev::Close) => return Err(End::Close),
                Err(RecvTimeoutError::Timeout) => return Ok(In::Time),
                Err(RecvTimeoutError::Disconnected) => return Err(End::Down(0)),
            }
        }
    }

    pub fn send(&self, cid: u16, b: &[u8]) -> Res<()> {
        let mut p = (b.len() as u16).to_le_bytes().to_vec();
        p.extend(cid.to_le_bytes());
        p.extend(b);
        self.hci.data(self.handle, &p).map_err(|_| End::Down(0))
    }

    pub fn cmd(&self, op: u16, p: &[u8]) -> Res<Vec<u8>> {
        self.hci.cmd(op, p).or_else(|e| bad(reason(e)))
    }

    /// カーネルの装置を作る (残してあれば、それを使う)。ここから先は「つながっている」
    pub fn attach(&mut self) -> Res<()> {
        let Some(d) = self.dev() else { return bad("forgotten") };
        let kept = self.store.kept.lock().unwrap().remove(&self.addr);
        let u = match kept {
            Some(u) => u,
            None => Uhid::new(&d.label(), &self.me, &self.addr, d.id, &d.rd).map_err(End::Bad)?,
        };
        self.hci.watch(u.fd(), self.handle);
        self.uhid = Some(u);
        self.store.change(|s| {
            s.passkey = None;
            s.error = None;
            if let Some(d) = s.devs.iter_mut().find(|d| d.addr == self.addr) {
                d.now = Now::On;
            }
        });
        Ok(())
    }

    pub fn uhid(&mut self) -> &mut Uhid {
        self.uhid.as_mut().unwrap()
    }

    pub fn battery(&self, n: u8) {
        if self.dev().is_some_and(|d| d.battery != Some(n)) {
            self.store.change(|s| s.devs.iter_mut().filter(|d| d.addr == self.addr).for_each(|d| d.battery = Some(n)));
        }
    }
}
