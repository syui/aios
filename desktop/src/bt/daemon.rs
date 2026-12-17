// Bluetooth の係 (aibt daemon)。部品を起こし、さがし、つなぎ、鍵を覚える。つながった装置は、それぞれの thread (link.rs) に
// まかせる。窓とコマンドは /run/aibt.sock から頼む
use super::hci::{Addr, Ev, Hci, Msg, ev, parse, show};
use super::link::{Link, reason};
use super::port::{Port, Usb, find};
use super::store::{Dev, Kind, Now, Store};
use super::{le, rtl};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

pub const SOCKET: &str = "/run/aibt.sock";
const STATE: &str = "/var/lib/aibt";
/// 部品がないときに、もう一度さがすまで
const RETRY: Duration = Duration::from_secs(3);
/// つなごうとして、あきらめるまで
const CALL: Duration = Duration::from_secs(20);

/// LE で、いま部品にしてもらっていること (1 度に 1 つ)
#[derive(PartialEq, Clone, Debug)]
enum Le {
    Nothing,
    /// さがす
    Scan,
    /// この装置 (番地の種類) につなぐ
    Call(u8, Addr),
    /// 覚えている装置が現れたら、つなぐ
    Wait(Vec<(u8, Addr)>),
    /// つなぐのをやめたので、その知らせを待っている
    Stopping,
}

/// さがしているところ: LE とふつうの Bluetooth を、かわるがわる
enum Phase {
    Le(Instant),
    Inquiry,
    /// 名前を聞いている
    Name(Instant),
}

struct Search {
    until: Instant,
    phase: Phase,
    unnamed: VecDeque<Addr>,
}

struct Adapter {
    hci: Arc<Hci>,
    me: Addr,
    curve: bool,
    has_le: bool,
    le: Le,
    /// だめだったら、少し待ってから
    le_after: Instant,
    links: HashMap<Addr, u16>,
    /// つなごうとしている装置と、いつまで
    calling: Option<(Addr, Instant)>,
    search: Option<Search>,
    paging: Option<bool>,
}

struct Daemon {
    store: Arc<Store>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    path: Option<String>,
    adapter: Option<Adapter>,
    retry: Instant,
    /// 同じ理由を何度も書かない
    said: String,
    /// LE の知らせ (名前と、入力の道具か は、べつべつに届くことがある)
    heard: HashMap<Addr, Dev>,
}

pub fn run(path: Option<String>) -> Result<(), String> {
    let dir = std::env::var("AIBT_STATE").unwrap_or(STATE.into());
    let store = Arc::new(Store::open(PathBuf::from(dir)));
    let (tx, rx) = channel();
    serve(store.clone(), tx.clone())?;
    Daemon { store, tx, rx, path, adapter: None, retry: Instant::now(), said: String::new(), heard: HashMap::new() }.main()
}

pub fn socket() -> String {
    std::env::var("AIBT_SOCKET").unwrap_or(SOCKET.into())
}

/// 口。input のグループの人が使える (なければ wheel)
fn serve(store: Arc<Store>, tx: Sender<Msg>) -> Result<(), String> {
    let p = socket();
    let _ = std::fs::remove_file(&p);
    let l = UnixListener::bind(&p).map_err(|e| format!("{}: {}", p, e))?;
    let groups = std::fs::read_to_string("/etc/group").unwrap_or_default();
    let gid = ["input:", "wheel:"].iter().find_map(|g| groups.lines().find_map(|l| l.strip_prefix(g)?.split(':').nth(1)?.parse().ok()));
    let _ = std::os::unix::fs::chown(&p, None, gid);
    let mode = if gid.is_some() { 0o660 } else { 0o600 };
    std::fs::set_permissions(Path::new(&p), std::fs::Permissions::from_mode(mode)).map_err(|e| format!("{}: {}", p, e))?;
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let (store, tx) = (store.clone(), tx.clone());
            std::thread::spawn(move || client(c, &store, &tx));
        }
    });
    Ok(())
}

fn client(c: UnixStream, store: &Store, tx: &Sender<Msg>) {
    let Ok(r) = c.try_clone() else { return };
    let mut c = c;
    for line in BufReader::new(r).lines() {
        let Ok(line) = line else { return };
        if line == "watch" {
            // 変わるたびに。たまっていたら、いちばん新しいものだけ
            let (w, states) = channel::<String>();
            store.watch(w);
            while let Ok(mut s) = states.recv_timeout(Duration::from_secs(30)).or_else(|e| if e == RecvTimeoutError::Timeout { Ok(String::new()) } else { Err(e) }) {
                while let Ok(n) = states.try_recv() {
                    s = n;
                }
                // 空のものは、相手がまだいるかを見るため
                if c.write_all(if s.is_empty() { b"\n" } else { s.as_bytes() }).is_err() {
                    return;
                }
            }
            return;
        }
        let answer = if line == "state" {
            store.look(|s| s.text())
        } else {
            let (w, r) = channel();
            let _ = tx.send(Msg::Ask(line, w));
            r.recv().unwrap_or("error busy\n".into())
        };
        if c.write_all(answer.as_bytes()).is_err() {
            return;
        }
    }
}

fn u16at(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}

/// 名乗り (EIR、LE の知らせの中身) の 1 つずつ: 種類と値
fn fields(mut b: &[u8]) -> Vec<(u8, &[u8])> {
    let mut v = vec![];
    while let [n, rest @ ..] = b && *n != 0 {
        let Some((x, r)) = rest.split_at_checked(*n as usize) else { break };
        v.push((x[0], &x[1..]));
        b = r;
    }
    v
}

fn clean(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).chars().filter(|c| !c.is_control()).collect::<String>().trim().into()
}

impl Daemon {
    fn main(&mut self) -> Result<(), String> {
        loop {
            self.settle();
            let wait = self.deadline().map_or(Duration::from_secs(3600), |t| t.saturating_duration_since(Instant::now()));
            match self.rx.recv_timeout(wait) {
                Ok(m) => self.take(m),
                Err(RecvTimeoutError::Timeout) => self.tick(),
                Err(RecvTimeoutError::Disconnected) => return Err("closed".into()),
            }
        }
    }

    /// つぎに何かする時間
    fn deadline(&self) -> Option<Instant> {
        let Some(a) = &self.adapter else { return Some(self.retry).filter(|_| !self.store.look(|s| s.off)) };
        let phase = a.search.as_ref().and_then(|s| match s.phase {
            Phase::Le(t) | Phase::Name(t) => Some(t),
            Phase::Inquiry => None,
        });
        [phase, a.calling.map(|c| c.1), (a.le == Le::Nothing && a.has_le).then_some(a.le_after).filter(|t| *t > Instant::now())].into_iter().flatten().min()
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let Some(a) = &mut self.adapter else {
            if !self.store.look(|s| s.off) && now >= self.retry {
                self.retry = now + RETRY;
                self.start();
            }
            return;
        };
        if let Some((addr, t)) = a.calling
            && now >= t
        {
            a.calling = None;
            // ふつうの Bluetooth のほうは、部品があきらめる (LE は settle がやめさせる)
            let _ = a.hci.cmd(0x0408, &addr);
            self.missed(&addr, 0x04);
        }
        self.search(None);
    }

    // ---- 部品 ----

    fn start(&mut self) {
        match self.open() {
            Ok(None) => {}
            Ok(Some((a, what))) => {
                self.said.clear();
                println!("aibt: ready{}", what);
                self.store.change(|s| (s.ready, s.me, s.error) = (true, a.me, None));
                self.adapter = Some(a);
            }
            Err(e) if e != self.said => {
                self.said = e.clone();
                self.store.fail(e);
            }
            Err(_) => {}
        }
    }

    fn open(&self) -> Result<Option<(Adapter, String)>, String> {
        let port = match &self.path {
            Some(p) => Port::Socket(UnixStream::connect(p).map_err(|e| format!("{}: {}", p, e))?, Default::default()),
            None => match find() {
                Some(p) => Port::Usb(Usb::open(&p).map_err(|e| format!("{}: {}", p, e))?),
                None => return Ok(None),
            },
        };
        let hci = Hci::start(port, self.tx.clone());
        let r = setup(&hci);
        if r.is_err() {
            self.stop(&hci);
        }
        r.map(|(me, curve, has_le, what)| {
            let a = Adapter { hci, me, curve, has_le, le: Le::Nothing, le_after: Instant::now(), links: HashMap::new(), calling: None, search: None, paging: None };
            Some((a, what))
        })
    }

    /// 読む thread を終わらせて、そこまでの知らせを捨てる
    fn stop(&self, hci: &Hci) {
        hci.close();
        while let Ok(m) = self.rx.recv_timeout(Duration::from_secs(3)) {
            if let Msg::Gone(_) = m {
                break;
            }
        }
    }

    fn lost(&mut self) {
        self.adapter = None;
        self.retry = Instant::now();
        self.heard.clear();
        self.store.change(|s| {
            (s.ready, s.searching, s.passkey) = (false, false, None);
            s.devs.retain(|d| d.paired());
            s.devs.iter_mut().for_each(|d| (d.now, d.battery) = (Now::Off, None));
        });
    }

    fn turn_off(&mut self) {
        self.store.set_off(true);
        if let Some(a) = self.adapter.take() {
            a.links.keys().for_each(|k| _ = a.hci.tell(k, Ev::Close));
            let until = Instant::now() + Duration::from_secs(3);
            let mut left = a.links.len();
            while left > 0 {
                match self.rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                    Ok(Msg::Done(..)) => left -= 1,
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            let _ = a.hci.cmd(0x0c03, &[]);
            self.stop(&a.hci);
        }
        self.lost();
        self.store.kept.lock().unwrap().clear();
    }

    // ---- 部品にしてもらうことを、いまの様子に合わせる ----

    fn settle(&mut self) {
        let known: Vec<(Addr, bool, u8)> = self.store.look(|s| s.devs.iter().filter(|d| d.paired()).map(|d| (d.addr, d.le, d.random)).collect());
        let Some(a) = &mut self.adapter else { return };
        // 覚えているふつうの Bluetooth の装置があれば、つないできてもらえるように
        let page = known.iter().any(|k| !k.1);
        if a.paging != Some(page) {
            a.paging = Some(page);
            let _ = a.hci.cmd(0x0c1a, &[if page { 2 } else { 0 }]);
        }
        if !a.has_le {
            return;
        }
        let call = a.calling.and_then(|(c, _)| self.store.dev(&c)).filter(|d| d.le);
        let mut want = match (call, &a.search) {
            (Some(d), _) => Le::Call(d.random, d.addr),
            (_, Some(Search { phase: Phase::Le(_), .. })) => Le::Scan,
            // ふつうの Bluetooth をさがしているあいだは、休む
            (_, Some(_)) => Le::Nothing,
            _ => {
                let v: Vec<_> = known.iter().filter(|k| k.1 && !a.links.contains_key(&k.0)).map(|k| (k.2, k.0)).collect();
                if v.is_empty() { Le::Nothing } else { Le::Wait(v) }
            }
        };
        if a.le == want || a.le == Le::Stopping {
            return;
        }
        match a.le {
            Le::Scan => {
                let _ = a.hci.cmd(0x200c, &[0, 0]);
                a.le = Le::Nothing;
            }
            Le::Call(..) | Le::Wait(_) => {
                // できたところだったら、その知らせが来る。どちらでも 1 つ来る
                let _ = a.hci.cmd(0x200e, &[]);
                a.le = Le::Stopping;
                return;
            }
            _ => {}
        }
        if want == Le::Nothing || Instant::now() < a.le_after {
            return;
        }
        // scan の間隔と幅 (0.625 ms)。待つだけのときは、少しだけ聞く (ほかの装置のじゃまをしない)
        let create = |wide: bool, filter: u8, typ: u8, addr: &Addr| {
            let (every, width): (u16, u16) = if wide { (0x60, 0x60) } else { (0x140, 0x24) };
            let mut p = [every, width].map(u16::to_le_bytes).concat();
            p.extend([filter, typ]);
            p.extend(addr);
            p.push(0);
            // 間隔 7.5〜15 ms、latency 0、timeout 2 秒
            p.extend([6u16, 12, 0, 200, 0, 0].iter().flat_map(|v| v.to_le_bytes()));
            a.hci.cmd(0x200d, &p)
        };
        let r = match &want {
            Le::Scan => a.hci.cmd(0x200b, &[1, 0x60, 0, 0x60, 0, 0, 0]).and_then(|_| a.hci.cmd(0x200c, &[1, 0])),
            Le::Call(t, d) => create(true, 0, *t, d),
            Le::Wait(v) => {
                let _ = a.hci.cmd(0x2010, &[]);
                for (t, d) in v {
                    let _ = a.hci.cmd(0x2011, &[&[*t], &d[..]].concat());
                }
                create(false, 1, 0, &[0; 6])
            }
            _ => Ok(vec![]),
        };
        if let Err(e) = r {
            eprintln!("aibt: LE {:?}: 0x{:02x}", want, e);
            a.le_after = Instant::now() + RETRY;
            want = Le::Nothing;
        }
        a.le = want;
    }

    // ---- さがす ----

    fn begin(&mut self, secs: u64) -> Result<(), String> {
        let Some(a) = &mut self.adapter else { return Err("Bluetooth is off, or there is no adapter".into()) };
        let now = Instant::now();
        a.calling = None;
        if let Some(s) = &mut a.search {
            s.until = now + Duration::from_secs(secs);
            return Ok(());
        }
        a.search = Some(Search { until: now + Duration::from_secs(secs), phase: Phase::Le(now + Duration::from_secs(if a.has_le { 4 } else { 0 })), unnamed: VecDeque::new() });
        self.heard.clear();
        self.store.change(|s| {
            (s.searching, s.error) = (true, None);
            s.devs.retain(|d| d.paired() || d.now != Now::Off);
        });
        Ok(())
    }

    /// さがすのを、つぎへ。done は、終わったできごと
    fn search(&mut self, done: Option<u8>) {
        let now = Instant::now();
        let Some(a) = &mut self.adapter else { return };
        let Some(s) = &mut a.search else { return };
        match s.phase {
            Phase::Le(t) if now >= t => {
                // settle より先に、LE をやめる
                if a.le == Le::Scan {
                    let _ = a.hci.cmd(0x200c, &[0, 0]);
                    a.le = Le::Nothing;
                }
                if now >= s.until {
                    return self.finish();
                }
                // GIAC で、4 × 1.28 秒
                match a.hci.cmd(0x0401, &[0x33, 0x8b, 0x9e, 4, 0]) {
                    Ok(_) => s.phase = Phase::Inquiry,
                    Err(e) => {
                        eprintln!("aibt: inquiry: 0x{:02x}", e);
                        s.phase = Phase::Le(now + Duration::from_secs(4));
                    }
                }
                return;
            }
            Phase::Le(_) => return,
            Phase::Inquiry if done != Some(ev::INQUIRY_DONE) => return,
            Phase::Name(t) if done != Some(ev::NAME) && now < t => return,
            _ => {}
        }
        // 名前の分からないものに、1 つずつ聞く
        while let Some(d) = s.unnamed.pop_front() {
            let mut p = d.to_vec();
            p.extend([2, 0, 0, 0]);
            if a.hci.cmd(0x0419, &p).is_ok() {
                s.phase = Phase::Name(now + Duration::from_secs(8));
                return;
            }
        }
        if now >= s.until {
            return self.finish();
        }
        s.phase = Phase::Le(now + Duration::from_secs(if a.has_le { 4 } else { 0 }));
    }

    fn finish(&mut self) {
        if let Some(a) = &mut self.adapter
            && let Some(s) = a.search.take()
            && let Phase::Inquiry = s.phase
        {
            let _ = a.hci.cmd(0x0402, &[]);
        }
        self.store.change(|s| s.searching = false);
    }

    /// 見つけた装置を、一覧に
    fn found(&mut self, addr: Addr, le: bool, random: u8, kind: Kind, name: String) {
        let new = self.store.look(|s| s.devs.iter().find(|d| d.addr == addr).is_none_or(|d| !d.seen || (d.name.is_empty() && !name.is_empty())));
        if new {
            self.store.change(|s| {
                let i = s.devs.iter().position(|d| d.addr == addr).unwrap_or_else(|| {
                    s.devs.push(Dev { addr, le, random, kind: Some(kind), ..Dev::default() });
                    s.devs.len() - 1
                });
                let d = &mut s.devs[i];
                d.seen = true;
                if d.name.is_empty() {
                    d.name = name;
                }
            });
        }
    }

    fn inquired(&mut self, code: u8, b: &[u8]) {
        for r in b[1..].chunks_exact(if code == ev::INQUIRY_EXTENDED { 254 } else { 14 }) {
            let addr: Addr = r[..6].try_into().unwrap();
            let at = if code == ev::INQUIRY_RESULT { 9 } else { 8 };
            let class = u32::from_le_bytes([r[at], r[at + 1], r[at + 2], 0]);
            let Some(kind) = Kind::of_class(class) else { continue };
            let name = fields(r.get(14..).unwrap_or(&[])).iter().find(|f| matches!(f.0, 8 | 9)).map(|f| clean(f.1)).unwrap_or_default();
            if name.is_empty()
                && self.store.dev(&addr).is_none_or(|d| d.name.is_empty())
                && let Some(s) = self.adapter.as_mut().and_then(|a| a.search.as_mut())
                && !s.unnamed.contains(&addr)
            {
                s.unnamed.push_back(addr);
            }
            self.found(addr, false, 0, kind, name);
        }
    }

    /// LE の知らせ
    fn advert(&mut self, b: &[u8]) {
        let mut b = &b[2..];
        while b.len() >= 10 {
            let (typ, random, n) = (b[0], b[1], b[8] as usize);
            let Some(data) = b.get(9..9 + n) else { return };
            let addr: Addr = b[2..8].try_into().unwrap();
            let d = self.heard.entry(addr).or_insert_with(|| Dev { addr, le: true, random: random & 1, ..Dev::default() });
            for (t, v) in fields(data) {
                match t {
                    // 16 ビットの UUID のならびに、HID がある
                    2 | 3 if v.chunks_exact(2).any(|u| u16at(u, 0) == 0x1812) => d.kind = d.kind.or(Some(Kind::Other)),
                    0x19 => d.kind = Kind::of_look(u16at(v, 0)).or(d.kind),
                    8 | 9 => d.name = clean(v),
                    _ => {}
                }
            }
            // つなげるもの (0 と 1) で、入力の道具
            d.seen |= matches!(typ, 0 | 1);
            if d.seen && let Some(k) = d.kind {
                let (random, name) = (d.random, d.name.clone());
                self.found(addr, true, random, k, name);
            }
            b = &b[(10 + n).min(b.len())..];
        }
    }

    // ---- つなぐ ----

    fn call(&mut self, addr: Addr) -> Result<(), String> {
        self.finish();
        let d = self.store.dev(&addr).ok_or("unknown device (search first)")?;
        let a = self.adapter.as_mut().ok_or("Bluetooth is off, or there is no adapter")?;
        if a.links.contains_key(&addr) {
            return Ok(());
        }
        if a.calling.is_some_and(|c| c.0 != addr) {
            return Err("already connecting to another device".into());
        }
        a.calling = Some((addr, Instant::now() + CALL));
        self.store.change(|s| {
            s.error = None;
            s.devs.iter_mut().filter(|d| d.addr == addr).for_each(|d| d.now = Now::Trying);
        });
        if d.le {
            a.le_after = Instant::now();
            return Ok(());
        }
        let mut p = addr.to_vec();
        // どの大きさの箱でも (0xcc18)、page scan は R2、役割を替えてもいい
        p.extend([0x18, 0xcc, 2, 0, 0, 0, 1]);
        if let Err(e) = a.hci.cmd(0x0405, &p) {
            a.calling = None;
            self.missed(&addr, e);
        }
        Ok(())
    }

    fn missed(&mut self, addr: &Addr, why: u8) {
        let name = self.store.dev(addr).map_or(String::new(), |d| d.label());
        self.store.change(|s| s.devs.iter_mut().filter(|d| d.addr == *addr).for_each(|d| d.now = Now::Off));
        self.store.fail(format!("{}: {}", name, reason(why)));
    }

    fn up(&mut self, addr: Addr, le: bool, handle: u16, rx: Receiver<Ev>) {
        let Some(a) = &mut self.adapter else { return };
        if le {
            a.le = Le::Nothing;
        }
        let outgoing = le || a.calling.is_some_and(|c| c.0 == addr);
        if a.calling.is_some_and(|c| c.0 == addr) {
            a.calling = None;
        }
        a.links.insert(addr, handle);
        self.store.change(|s| s.devs.iter_mut().filter(|d| d.addr == addr).for_each(|d| d.now = Now::Trying));
        let l = Link { hci: a.hci.clone(), store: self.store.clone(), me: a.me, addr, handle, le, outgoing, curve: a.curve, rx, part: vec![], uhid: None };
        let tx = self.tx.clone();
        std::thread::spawn(move || l.run(tx));
    }

    fn take(&mut self, m: Msg) {
        match m {
            Msg::Ask(line, w) => {
                let r = self.ask(&line);
                let _ = w.send(r.map_or_else(|e| format!("error {}\n", e), |_| "ok\n".into()));
            }
            Msg::Up(addr, le, handle, rx) => self.up(addr, le, handle, rx),
            Msg::Done(addr, handle, why) => {
                let Some(a) = &mut self.adapter else { return };
                if a.links.get(&addr) != Some(&handle) {
                    return;
                }
                a.links.remove(&addr);
                // すぐまた切れるものに、つなぎつづけない
                a.le_after = Instant::now() + Duration::from_secs(if why.is_some() { 5 } else { 0 });
                let name = self.store.dev(&addr).map_or(String::new(), |d| d.label());
                self.store.change(|s| {
                    s.passkey = s.passkey.filter(|p| p.0 != addr);
                    s.devs.iter_mut().filter(|d| d.addr == addr).for_each(|d| (d.now, d.battery) = (Now::Off, None));
                });
                if let Some(e) = why {
                    self.store.fail(format!("{}: {}", name, e));
                }
            }
            Msg::Gone(why) => {
                eprintln!("aibt: the adapter is gone: {}", why);
                self.lost();
            }
            Msg::Event(c, b) => self.event(c, &b),
        }
    }

    fn event(&mut self, code: u8, b: &[u8]) {
        let Some(hci) = self.adapter.as_ref().map(|a| a.hci.clone()) else { return };
        let addr = |o: usize| b.get(o..o + 6).and_then(|a| a.try_into().ok()).unwrap_or([0; 6]);
        // この番地への答え
        let reply = |op: u16, a: &Addr, more: &[u8]| drop(hci.cmd(op, &[&a[..], more].concat()));
        match code {
            ev::INQUIRY_RESULT | ev::INQUIRY_RSSI | ev::INQUIRY_EXTENDED => self.inquired(code, b),
            ev::INQUIRY_DONE => self.search(Some(code)),
            ev::NAME => {
                if b[0] == 0 {
                    let (a, n) = (addr(1), clean(&b[7..]));
                    self.store.edit(&a, |d| d.name = n);
                }
                self.search(Some(code));
            }
            // つながらなかった
            ev::CONNECTED => {
                let a = addr(3);
                if let Some(ad) = self.adapter.as_mut().filter(|x| x.calling.is_some_and(|c| c.0 == a)) {
                    ad.calling = None;
                    self.missed(&a, b[0]);
                }
            }
            // 覚えている装置だけを入れる
            ev::CONNECT_REQUEST => {
                let a = addr(0);
                if b[9] == 1 && self.store.dev(&a).is_some_and(|d| d.paired() && !d.le) {
                    reply(0x0409, &a, &[0]);
                } else {
                    reply(0x040a, &a, &[0x0f]);
                }
            }
            ev::KEY_REQUEST => {
                let a = addr(0);
                match self.store.dev(&a).and_then(|d| d.key) {
                    Some(k) => reply(0x040b, &a, &k),
                    None => reply(0x040c, &a, &[]),
                }
            }
            ev::KEY => {
                let k = b[6..22].try_into().unwrap();
                self.store.edit(&addr(0), |d| d.key = Some(k));
            }
            // ペアリングは、人が選んだ装置とだけ (鍵がなくなったと言ってつないできたものとは、しない)
            ev::IO_REQUEST => {
                let a = addr(0);
                match self.store.dev(&a).filter(|d| d.key.is_none()) {
                    // DisplayYesNo、OOB なし、覚えておく (キーボードは、数字を打ってもらう)
                    Some(d) => reply(0x042b, &a, &[1, 0, if d.kind() == Kind::Keyboard { 5 } else { 4 }]),
                    None => reply(0x0434, &a, &[0x18]),
                }
            }
            ev::CONFIRM => reply(0x042c, &addr(0), &[]),
            ev::PASSKEY_REQUEST => reply(0x042f, &addr(0), &[]),
            ev::PASSKEY => {
                let (a, n) = (addr(0), u32::from_le_bytes([b[6], b[7], b[8], b[9]]));
                self.store.change(|s| s.passkey = Some((a, n)));
            }
            ev::PAIRED => self.store.change(|s| s.passkey = None),
            // 古い装置: マウスは 0000、キーボードは画面の数字を打つ
            ev::PIN => {
                let a = addr(0);
                match self.store.dev(&a).filter(|d| d.key.is_none()) {
                    Some(d) => {
                        let n = if d.kind() == Kind::Keyboard { digits() } else { 0 };
                        if n != 0 {
                            self.store.change(|s| s.passkey = Some((a, n)));
                        }
                        let pin = if n == 0 { "0000".into() } else { format!("{:06}", n) };
                        let mut p = vec![pin.len() as u8];
                        p.extend(pin.as_bytes());
                        p.resize(17, 0);
                        reply(0x040d, &a, &p);
                    }
                    None => reply(0x040e, &a, &[]),
                }
            }
            ev::LE => match b[0] {
                // つながらなかった、つなぐのをやめた
                ev::LE_CONNECTED => {
                    let Some(a) = &mut self.adapter else { return };
                    if a.le != Le::Stopping {
                        a.le_after = Instant::now() + RETRY;
                    }
                    a.le = Le::Nothing;
                }
                ev::LE_ADVERT => self.advert(b),
                ev::LE_PARAMS => {
                    let v: Vec<u16> = (0..4).map(|i| u16at(b, 3 + i * 2)).collect();
                    if le::sane(&v) {
                        let mut p = b[1..11].to_vec();
                        p.extend([0; 4]);
                        let _ = hci.cmd(0x2020, &p);
                    } else {
                        let _ = hci.cmd(0x2021, &[b[1], b[2], 0x3b]);
                    }
                }
                ev::LE_PUBLIC_KEY | ev::LE_DHKEY => hci.tell_le(b),
                _ => {}
            },
            _ => {}
        }
    }

    // ---- 頼まれたこと ----

    fn ask(&mut self, line: &str) -> Result<(), String> {
        let (cmd, arg) = line.split_once(' ').unwrap_or((line, ""));
        let dev = || parse(arg).filter(|a| self.store.dev(a).is_some()).ok_or(format!("unknown device {}", arg));
        match cmd {
            "on" => {
                self.store.set_off(false);
                if self.adapter.is_none() {
                    self.retry = Instant::now();
                    self.tick();
                }
            }
            "off" => self.turn_off(),
            "scan" => self.begin(arg.parse::<u64>().unwrap_or(20).clamp(1, 300))?,
            "stop" => self.finish(),
            // 知らない装置なら、ペアリングもする
            "connect" => self.call(dev()?)?,
            "disconnect" => {
                let a = dev()?;
                self.adapter.as_ref().filter(|x| x.hci.tell(&a, Ev::Close)).ok_or("not connected")?;
            }
            "forget" => {
                let a = dev()?;
                self.store.forget(&a);
                self.store.change(|s| s.error = None);
                if let Some(x) = &self.adapter {
                    x.hci.tell(&a, Ev::Close);
                }
            }
            "clear" => self.store.change(|s| s.error = None),
            _ => return Err(format!("unknown request {}", cmd)),
        }
        Ok(())
    }
}

fn digits() -> u32 {
    let mut n = 0u32;
    unsafe { libc::getrandom(&mut n as *mut _ as _, 4, 0) };
    100_000 + n % 900_000
}

/// 部品を起こす: この機械の番地、LE Secure Connections ができるか、LE ができるか、ログに書くこと
fn setup(h: &Hci) -> Result<(Addr, bool, bool, String), String> {
    let need = |op: u16, p: &[u8]| h.cmd(op, p).map_err(|e| format!("the adapter does not answer (command 0x{:04x}: 0x{:02x})", op, e));
    let v = need(0x1001, &[])?;
    let mut what = String::new();
    if u16at(&v, 4) == rtl::REALTEK
        && let Some(f) = rtl::setup(h)?
    {
        what = format!(", Realtek firmware {}", f);
    }
    need(0x0c03, &[])?;
    // 受けとるできごと: ぜんぶ (Linux と同じもの。LE も)
    need(0x0c01, &[0xff, 0xff, 0xfb, 0xff, 0x07, 0xf8, 0xbf, 0x3d])?;
    let me: Addr = need(0x1009, &[])?.get(..6).and_then(|a| a.try_into().ok()).ok_or("no address")?;
    let has_le = need(0x1003, &[])?.get(4).is_some_and(|f| f & 0x40 != 0);
    let ops = need(0x1002, &[])?;
    let curve = has_le && ops.get(34).is_some_and(|b| b & 6 == 6);
    let b = need(0x1005, &[])?;
    let classic = (u16at(&b, 0) as usize, u16at(&b, 3) as usize);
    let mut le = (0, 0);
    if has_le {
        let b = need(0x2002, &[])?;
        le = (u16at(&b, 0) as usize, b.get(2).copied().unwrap_or(0) as usize);
        if h.cmd(0x2001, &[0xbf, 1, 0, 0, 0, 0, 0, 0]).is_err() {
            need(0x2001, &[0x1f, 0, 0, 0, 0, 0, 0, 0])?;
        }
        let _ = h.cmd(0x0c6d, &[1, 0]);
    }
    h.set_rooms(classic, le);
    // Simple Pairing と、Secure Connections (できない部品もある)
    need(0x0c56, &[1])?;
    let _ = h.cmd(0x0c7a, &[1]);
    let mut name = std::fs::read_to_string("/etc/hostname").unwrap_or_default().trim().as_bytes().to_vec();
    if name.is_empty() {
        name = b"aios".to_vec();
    }
    name.resize(248, 0);
    let _ = h.cmd(0x0c13, &name);
    // 机の上の計算機。さがすときは、名前もいっしょに。役割を替えることと、休むこと (sniff) を許す
    let _ = h.cmd(0x0c24, &[0x04, 0x01, 0]);
    let _ = h.cmd(0x0c45, &[2]);
    let _ = h.cmd(0x080f, &[5, 0]);
    println!("aibt: adapter {}", if std::env::var("AIBT_DEBUG").is_ok() { show(&me) } else { "found".into() });
    Ok((me, curve, has_le, what))
}
