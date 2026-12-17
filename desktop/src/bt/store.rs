// 覚えている装置 (/var/lib/aibt/NAME、root だけが読める: 鍵が入っている) と、いまの様子。窓とコマンドへは、変わるたびに
// 様子をまるごと送る
use super::crypto::Key;
use super::hci::{Addr, parse, show};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::mpsc::Sender;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Mouse,
    Keyboard,
    Gamepad,
    Other,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Mouse => "mouse",
            Kind::Keyboard => "keyboard",
            Kind::Gamepad => "gamepad",
            Kind::Other => "other",
        }
    }

    pub fn of(s: &str) -> Kind {
        [Kind::Mouse, Kind::Keyboard, Kind::Gamepad].into_iter().find(|k| k.name() == s).unwrap_or(Kind::Other)
    }

    /// ふつうの Bluetooth の Class of Device: 大きな種類が 5 (まわりの道具) のものだけ
    pub fn of_class(c: u32) -> Option<Kind> {
        if c >> 8 & 0x1f != 5 {
            return None;
        }
        Some(match (c >> 2 & 0xf, c >> 6 & 3) {
            (1 | 2, _) => Kind::Gamepad,
            (_, 1 | 3) => Kind::Keyboard,
            (_, 2) => Kind::Mouse,
            _ => Kind::Other,
        })
    }

    /// LE の Appearance
    pub fn of_look(a: u16) -> Option<Kind> {
        match a {
            0x03c1 => Some(Kind::Keyboard),
            0x03c2 => Some(Kind::Mouse),
            0x03c3 | 0x03c4 => Some(Kind::Gamepad),
            0x03c0..=0x03ff => Some(Kind::Other),
            _ => None,
        }
    }
}

/// いまの様子
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Now {
    #[default]
    Off,
    /// つなごうとしている
    Trying,
    On,
}

/// LE の装置の report: 番号、種類 (1 INPUT、2 OUTPUT、3 FEATURE)、値の handle、知らせを頼む handle (0 はなし)
#[derive(Clone, PartialEq, Debug)]
pub struct Report {
    pub id: u8,
    pub typ: u8,
    pub value: u16,
    pub ccc: u16,
}

/// LE の鍵: LTK と、それを選ぶ EDIV と Rand
#[derive(Clone, PartialEq, Default)]
pub struct Ltk {
    pub key: Key,
    pub ediv: u16,
    pub rand: [u8; 8],
}

#[derive(Clone, Default)]
pub struct Dev {
    pub addr: Addr,
    pub le: bool,
    /// LE の番地の種類 (0 公開、1 ランダム)
    pub random: u8,
    pub name: String,
    pub kind: Option<Kind>,
    /// ふつうの Bluetooth の鍵 (link key)
    pub key: Option<Key>,
    pub ltk: Option<Ltk>,
    /// vendor、product、version
    pub id: (u16, u16, u16),
    /// report descriptor
    pub rd: Vec<u8>,
    pub reports: Vec<Report>,
    /// 電池の値の handle と、知らせを頼む handle
    pub power: (u16, u16),

    // ---- ここからは覚えない ----
    pub now: Now,
    pub battery: Option<u8>,
    /// いまさがして見つけた
    pub seen: bool,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|v| format!("{:02x}", v)).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()).collect()
}

impl Dev {
    pub fn paired(&self) -> bool {
        self.key.is_some() || self.ltk.is_some()
    }

    pub fn kind(&self) -> Kind {
        self.kind.unwrap_or(Kind::Other)
    }

    /// 画面に出す名前
    pub fn label(&self) -> String {
        if self.name.is_empty() { show(&self.addr) } else { self.name.clone() }
    }

    fn text(&self) -> String {
        let mut s = format!("name={}\ntype={}\nkind={}\nid={:04x}:{:04x}:{:04x}\n", self.name.replace('\n', " "), if self.le { ["le", "le-random"][self.random as usize & 1] } else { "classic" }, self.kind().name(), self.id.0, self.id.1, self.id.2);
        if let Some(k) = &self.key {
            s += &format!("key={}\n", hex(k));
        }
        if let Some(l) = &self.ltk {
            s += &format!("ltk={} {:04x} {}\n", hex(&l.key), l.ediv, hex(&l.rand));
        }
        if !self.rd.is_empty() {
            s += &format!("descriptor={}\n", hex(&self.rd));
        }
        for r in &self.reports {
            s += &format!("report={:x} {:x} {:x} {:x}\n", r.id, r.typ, r.value, r.ccc);
        }
        if self.power.0 != 0 {
            s += &format!("battery={:x} {:x}\n", self.power.0, self.power.1);
        }
        s
    }

    fn parse(addr: Addr, s: &str) -> Dev {
        let mut d = Dev { addr, ..Dev::default() };
        let nums = |v: &str| v.split([' ', ':']).map(|x| u16::from_str_radix(x, 16).unwrap_or(0)).collect::<Vec<_>>();
        for (k, v) in s.lines().filter_map(|l| l.split_once('=')) {
            match k {
                "name" => d.name = v.into(),
                "type" => (d.le, d.random) = (v != "classic", (v == "le-random") as u8),
                "kind" => d.kind = Some(Kind::of(v)),
                "id" => {
                    if let [a, b, c] = nums(v)[..] {
                        d.id = (a, b, c);
                    }
                }
                "key" => d.key = unhex(v).and_then(|b| b.try_into().ok()),
                "ltk" => {
                    let mut p = v.split(' ');
                    let mut next = || p.next().unwrap_or("");
                    let (key, ediv, rand) = (unhex(next()), u16::from_str_radix(next(), 16), unhex(next()));
                    if let (Some(Ok(key)), Ok(ediv), Some(Ok(rand))) = (key.map(|b| b.try_into()), ediv, rand.map(|b| b.try_into())) {
                        d.ltk = Some(Ltk { key, ediv, rand });
                    }
                }
                "descriptor" => d.rd = unhex(v).unwrap_or_default(),
                "report" => {
                    if let [id, typ, value, ccc] = nums(v)[..] {
                        d.reports.push(Report { id: id as u8, typ: typ as u8, value, ccc });
                    }
                }
                "battery" => {
                    if let [a, b] = nums(v)[..] {
                        d.power = (a, b);
                    }
                }
                _ => {}
            }
        }
        d
    }
}

#[derive(Default)]
pub struct State {
    /// 部品があって、起きている
    pub ready: bool,
    pub me: Addr,
    /// 人が切った
    pub off: bool,
    pub searching: bool,
    pub devs: Vec<Dev>,
    /// 装置で打ってもらう数字
    pub passkey: Option<(Addr, u32)>,
    /// うまくいかなかったこと
    pub error: Option<String>,
}

pub struct Store {
    dir: PathBuf,
    state: Mutex<State>,
    watchers: Mutex<Vec<Sender<String>>>,
    /// マウスとキーボードは、切れても (眠っても) カーネルの装置を残しておく
    pub kept: Mutex<HashMap<Addr, super::uhid::Uhid>>,
}

impl Store {
    pub fn open(dir: PathBuf) -> Store {
        let _ = fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir);
        let mut devs: Vec<Dev> = fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let addr = parse(e.file_name().to_str()?)?;
                Some(Dev::parse(addr, &fs::read_to_string(e.path()).ok()?))
            })
            .filter(Dev::paired)
            .collect();
        devs.sort_by_key(|d| d.label());
        let state = State { off: dir.join("off").exists(), devs, ..State::default() };
        Store { dir, state: Mutex::new(state), watchers: Mutex::default(), kept: Mutex::default() }
    }

    /// 様子を見る。変えない
    pub fn look<T>(&self, f: impl FnOnce(&State) -> T) -> T {
        f(&self.state.lock().unwrap())
    }

    /// 様子を変えて、見ている人に知らせる
    pub fn change<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        let (r, text) = {
            let mut s = self.state.lock().unwrap();
            (f(&mut s), s.text())
        };
        self.watchers.lock().unwrap().retain(|w| w.send(text.clone()).is_ok());
        r
    }

    pub fn watch(&self, w: Sender<String>) {
        let _ = w.send(self.look(State::text));
        self.watchers.lock().unwrap().push(w);
    }

    pub fn dev(&self, a: &Addr) -> Option<Dev> {
        self.look(|s| s.devs.iter().find(|d| d.addr == *a).cloned())
    }

    /// 装置を変える。鍵があれば書いておく
    pub fn edit(&self, a: &Addr, f: impl FnOnce(&mut Dev)) {
        let text = self.change(|s| {
            let d = s.devs.iter_mut().find(|d| d.addr == *a)?;
            let was = d.text();
            f(d);
            Some(d.text()).filter(|t| d.paired() && *t != was)
        });
        if let Some(t) = text {
            self.write(a, &t);
        }
    }

    fn write(&self, a: &Addr, text: &str) {
        let (p, tmp) = (self.dir.join(show(a)), self.dir.join(format!("{}.new", show(a))));
        let r = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).and_then(|mut f| {
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            fs::rename(&tmp, &p)
        });
        if let Err(e) = r {
            eprintln!("aibt: {}: {}", p.display(), e);
        }
    }

    /// 鍵を忘れる。さがして見つけたものなら、一覧にはのこる
    pub fn forget(&self, a: &Addr) {
        let _ = fs::remove_file(self.dir.join(show(a)));
        self.kept.lock().unwrap().remove(a);
        self.change(|s| {
            s.devs.retain(|d| d.addr != *a || d.seen);
            for d in s.devs.iter_mut().filter(|d| d.addr == *a) {
                *d = Dev { addr: d.addr, le: d.le, random: d.random, name: d.name.clone(), kind: d.kind, seen: true, ..Dev::default() };
            }
        });
    }

    pub fn set_off(&self, off: bool) {
        let p = self.dir.join("off");
        let _ = if off { fs::write(&p, "") } else { fs::remove_file(&p) };
        self.change(|s| s.off = off);
    }

    pub fn fail(&self, e: String) {
        eprintln!("aibt: {}", e);
        self.change(|s| s.error = Some(e));
    }
}

impl State {
    /// 窓とコマンドへ送る様子: 1 行に 1 つ、おしまいは "."。装置の行は 番地、種類、様子、ペアリング、電池、名前
    pub fn text(&self) -> String {
        let mut s = format!("power {}\nadapter {}\nsearch {}\n", !self.off as u8, self.ready as u8, self.searching as u8);
        if let Some((a, n)) = self.passkey {
            s += &format!("passkey {} {:06}\n", show(&a), n);
        }
        if let Some(e) = &self.error {
            s += &format!("error {}\n", e.replace('\n', " "));
        }
        for d in &self.devs {
            let now = match d.now {
                Now::Off => "off",
                Now::Trying => "trying",
                Now::On => "on",
            };
            s += &format!("dev {} {} {} {} {} {}\n", show(&d.addr), d.kind().name(), now, if d.paired() { "paired" } else { "new" }, d.battery.map_or("-".into(), |b| b.to_string()), d.label());
        }
        s + ".\n"
    }
}
