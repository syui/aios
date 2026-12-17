// aivol: 音量と、音の出口 (aiwm のバーのアイコンと、押すと出る小さな窓。キーとコマンドでも)
//   aivol                       いまの出口と音量
//   aivol up|down [N]           N (既定 5) だけ上げる / 下げる
//   aivol set N                 N (0 から 100) に
//   aivol mute [on|off]         消音 (なければ切りかえ)
//   aivol output [auto|NAME]    音の出口を選ぶ (なければ一覧)。auto は、ささっているヘッドホン、音の出るモニタの順
//   aivol bar / aivol panel     aiwm が動かす (/etc/aiwm/config の item aivol)
// 音量は ALSA の control: カードに Master Playback Volume があればそれ、なければ (virtio-sound など) alsa-lib の softvol と同じ
//   PCM Playback Volume を作る。出口は ~/.config/alsa/asoundrc に書く (つぎに音を出しはじめたものから)。
//   覚えておくもの (音量、消音、出口) は ~/.config/aivol/state に。aivol bar がはじめに戻す
#[path = "../lib/ctl.rs"]
mod ctl;
#[path = "../lib/glyph.rs"]
mod glyph;
#[path = "../lib/keys.rs"]
mod keys;
#[path = "../lib/panel.rs"]
mod panel;
#[path = "../lib/text.rs"]
mod text;
#[path = "../lib/wl.rs"]
mod wl;

use ctl::{Ctl, IFACE_CARD, IFACE_MIXER, IFACE_PCM, Id, Range};
use panel::{Event, Panel, Rect};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::fd::RawFd;
use std::path::PathBuf;
use std::process::exit;

const MASTER: &str = "Master Playback Volume";
const SWITCH: &str = "Master Playback Switch";
const SOFT: &str = "PCM Playback Volume";
/// asoundrc のはじめの行。これのあるものだけを書きかえる (人が書いたものにはさわらない)
const MARK: &str = "# aivol が書いたもの (aivol output)";

const MUTED: &str = "\u{f0581}";
const LOW: &str = "\u{f057f}";
const MIDDLE: &str = "\u{f0580}";
const HIGH: &str = "\u{f057e}";
const MONITOR: &str = "\u{f0379}";
const JACK: &str = "\u{f02cb}";
const SPEAKER: &str = "\u{f04c3}";
const CHECK: &str = "\u{f012c}";

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Monitor,
    Jack,
    Other,
}

/// 音の出口
#[derive(Clone)]
struct Output {
    card: usize,
    card_id: String,
    dev: u32,
    kind: Kind,
    label: String,
    /// モニタが音を出せるか、何かささっているか
    ready: bool,
}

impl Output {
    fn key(&self) -> String {
        format!("{},{}", self.card_id, self.dev)
    }

    fn icon(&self) -> &'static str {
        match self.kind {
            Kind::Monitor => MONITOR,
            Kind::Jack => JACK,
            Kind::Other => SPEAKER,
        }
    }
}

fn say(en: &'static str, ja: &'static str) -> &'static str {
    if panel::japanese() { ja } else { en }
}

/// ELD (モニタが言ってくる、出せる音) の中のモニタの名前
fn eld_name(b: &[u8]) -> Option<String> {
    let n = (*b.get(4)? & 0x1f) as usize;
    let s = String::from_utf8_lossy(b.get(20..20 + n)?).trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string();
    (!s.is_empty()).then_some(s)
}

/// 音の出口をみな
fn outputs(cards: &[Ctl]) -> Vec<Output> {
    let mut out = vec![];
    for c in cards {
        let jacks: Vec<(String, bool)> =
            c.elems().iter().filter(|id| id[4] as u32 == IFACE_CARD).map(|id| (ctl::name_of(id), c.read(id) == Some(1))).filter(|(n, _)| n.ends_with(" Jack")).collect();
        for p in c.pcms() {
            let hdmi = p.name.starts_with("HDMI") || jacks.iter().any(|(n, _)| *n == format!("HDMI/DP,pcm={} Jack", p.dev));
            let o = if hdmi {
                let eld = c.find(IFACE_PCM, p.dev, "ELD").and_then(|id| c.bytes(&id, 96)).filter(|b| b[0] != 0);
                let label = eld.as_deref().and_then(eld_name).unwrap_or_else(|| p.name.clone());
                Output { card: c.card, card_id: c.id.clone(), dev: p.dev, kind: Kind::Monitor, label, ready: eld.is_some() }
            } else {
                let mine: Vec<bool> = jacks.iter().filter(|(n, _)| !n.starts_with("HDMI")).map(|j| j.1).collect();
                let kind = if mine.is_empty() { Kind::Other } else { Kind::Jack };
                let label = if kind == Kind::Jack { say("Headphones / line out", "ヘッドホン・ライン出力").into() } else { p.name.clone() };
                Output { card: c.card, card_id: c.id.clone(), dev: p.dev, kind, label, ready: mine.is_empty() || mine.contains(&true) }
            };
            out.push(o);
        }
    }
    out
}

// ---- 覚えておくもの ----

fn config_dir() -> PathBuf {
    let home = || PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into())).join(".config");
    std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty()).map_or_else(home, PathBuf::from)
}

/// 途中で止まっても半分のものが残らないように、書いてから置きかえる
fn write_file(p: &PathBuf, text: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(p.parent().unwrap())?;
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, p)
}

/// 名前と値の組 (output と、カードごとの volume.ID、mute.ID)
#[derive(Default, PartialEq, Clone)]
struct State(BTreeMap<String, String>);

impl State {
    fn path() -> PathBuf {
        config_dir().join("aivol/state")
    }

    fn load() -> State {
        let t = std::fs::read_to_string(State::path()).unwrap_or_default();
        State(t.lines().filter_map(|l| l.split_once(' ')).map(|(k, v)| (k.to_string(), v.trim().to_string())).collect())
    }

    fn save(&self) {
        let t: String = self.0.iter().map(|(k, v)| format!("{} {}\n", k, v)).collect();
        if let Err(e) = write_file(&State::path(), &t) {
            eprintln!("aivol: {}: {}", State::path().display(), e);
        }
    }

    fn set(&mut self, k: &str, v: String) {
        if self.0.get(k) != Some(&v) {
            self.0.insert(k.to_string(), v);
            self.save();
        }
    }
}

// ---- 音量 ----

/// 音量を動かす control: 音量と、消音のスイッチ (なければ音量を 0 に)
struct Mixer {
    card: Ctl,
    vol: Id,
    range: Range,
    switch: Option<Id>,
}

impl Mixer {
    /// 出口の control。softvol のものがなければ作る (true: いま作った)
    fn open(o: &Output) -> Result<Mixer, String> {
        let why = |e: std::io::Error| format!("{}: {}", o.card_id, e);
        let card = Ctl::open(o.card).map_err(why)?;
        let vol = match card.find(IFACE_MIXER, 0, MASTER).or_else(|| card.find(IFACE_MIXER, 0, SOFT)) {
            Some(id) => id,
            None => card.add_soft(SOFT).map_err(why)?,
        };
        let range = card.range(&vol).ok_or("the volume control is not a number")?;
        let switch = card.find(IFACE_MIXER, 0, SWITCH);
        Ok(Mixer { card, vol, range, switch })
    }

    fn raw(&self) -> i64 {
        self.card.read(&self.vol).unwrap_or(self.range.min)
    }

    /// 耳に聞こえる大きさに近い 0.0 から 1.0 (alsamixer や amixer -M と同じ: 24 dB より広いものは dB から)
    fn level_of(&self, raw: i64) -> f64 {
        let r = &self.range;
        let span = (r.max - r.min).max(1) as f64;
        if raw <= r.min {
            return 0.0;
        }
        match r.db {
            Some((_, step)) if step as f64 * span > 2400.0 => {
                let low = 10f64.powf(-step as f64 * span / 6000.0);
                let v = 10f64.powf(step as f64 * (raw - r.max) as f64 / 6000.0);
                ((v - low) / (1.0 - low)).clamp(0.0, 1.0)
            }
            _ => (raw - r.min) as f64 / span,
        }
    }

    fn raw_of(&self, level: f64) -> i64 {
        let r = &self.range;
        let span = (r.max - r.min).max(1) as f64;
        if level <= 0.0 {
            return r.min;
        }
        let raw = match r.db {
            Some((_, step)) if step as f64 * span > 2400.0 => {
                let low = 10f64.powf(-step as f64 * span / 6000.0);
                r.max as f64 + 6000.0 * (level * (1.0 - low) + low).log10() / step as f64
            }
            _ => r.min as f64 + level * span,
        };
        // 0 でなければ、聞こえなくはしない
        (raw.round() as i64).clamp(r.min + 1, r.max)
    }

    fn level(&self) -> i32 {
        (self.level_of(self.raw()) * 100.0).round() as i32
    }

    fn write(&self, level: i32, mute: bool) -> Result<(), String> {
        let e = |e: std::io::Error| format!("{}: {}", self.card.id, e);
        if let Some(s) = &self.switch {
            self.card.write(s, 2, !mute as i64).map_err(e)?;
        }
        let raw = if mute && self.switch.is_none() { self.range.min } else { self.raw_of(level as f64 / 100.0) };
        self.card.write(&self.vol, self.range.count, raw).map_err(e)
    }
}

/// いまの出口と音量
struct Sound {
    outputs: Vec<Output>,
    at: usize,
    auto: bool,
    mixer: Mixer,
    state: State,
    level: i32,
    mute: bool,
}

impl Sound {
    fn open() -> Result<Sound, String> {
        let outputs = outputs(&Ctl::all());
        let state = State::load();
        let saved = state.0.get("output").filter(|k| *k != "auto").and_then(|k| outputs.iter().position(|o| o.key() == *k));
        let at = saved.or_else(|| best(&outputs)).ok_or("no sound card (/dev/snd)")?;
        let mixer = Mixer::open(&outputs[at])?;
        let mut s = Sound { at, auto: saved.is_none(), outputs, mixer, state, level: 0, mute: false };
        s.read();
        Ok(s)
    }

    fn output(&self) -> &Output {
        &self.outputs[self.at]
    }

    fn key(&self, what: &str) -> String {
        format!("{}.{}", what, self.output().card_id)
    }

    fn saved(&self) -> Option<(i32, bool)> {
        let v = self.state.0.get(&self.key("volume"))?.parse().ok()?;
        Some((v, self.state.0.get(&self.key("mute")).is_some_and(|m| m == "1")))
    }

    /// control から、いまの音量と消音を。消音で 0 にしているときの音量は、覚えているもの
    fn read(&mut self) {
        let m = &self.mixer;
        let level = m.level();
        let saved = self.saved();
        (self.level, self.mute) = match &m.switch {
            Some(s) => (level, m.card.read(s) == Some(0)),
            None => match saved {
                Some((v, true)) if m.raw() == m.range.min => (v, true),
                _ => (level, false),
            },
        };
        // 書いた数と、目盛りで丸めて読んだ数の違いは、違いとしない
        if let Some((v, _)) = saved
            && (v - self.level).abs() <= 1
        {
            self.level = v;
        }
    }

    fn set(&mut self, level: i32, mute: bool) -> Result<(), String> {
        self.level = level.clamp(0, 100);
        self.mute = mute;
        // 先に覚える (aivol bar は control の知らせで、これを読む)
        self.remember();
        self.mixer.write(self.level, self.mute)
    }

    fn remember(&mut self) {
        let (v, m) = (self.key("volume"), self.key("mute"));
        self.state.set(&v, self.level.to_string());
        self.state.set(&m, (self.mute as u8).to_string());
    }

    /// 上げ下げ (音を出す向きなら、消音もやめる)
    fn step(&mut self, by: i32) -> Result<(), String> {
        self.set(self.level + by, self.mute && by < 0)
    }

    /// 出口を変える (None で auto)
    fn choose(&mut self, at: Option<usize>) -> Result<(), String> {
        let to = at.or_else(|| best(&self.outputs)).ok_or("no output")?;
        self.mixer = Mixer::open(&self.outputs[to])?;
        (self.at, self.auto) = (to, at.is_none());
        let k = at.map_or("auto".into(), |_| self.output().key());
        self.state.set("output", k);
        self.restore()?;
        self.write_conf()
    }

    /// 覚えている音量にもどす (なければ、いまのまま)
    fn restore(&mut self) -> Result<(), String> {
        if let Some((v, m)) = self.saved() {
            self.level = v;
            self.mute = m;
            return self.mixer.write(v, m);
        }
        self.read();
        Ok(())
    }

    /// alsa-lib の default を、この出口に
    fn write_conf(&self) -> Result<(), String> {
        let p = config_dir().join("alsa/asoundrc");
        let old = std::fs::read_to_string(&p).ok();
        if old.as_ref().is_some_and(|t| !t.starts_with(MARK)) {
            return Err(format!("{} は aivol の書いたものではないので、出口は変えない", p.display()));
        }
        let o = self.output();
        let dmix = format!("\"dmix:CARD={},DEV={}\"", o.card_id, o.dev);
        let slave = if self.mixer.card.find(IFACE_MIXER, 0, MASTER).is_some() {
            format!("slave.pcm {}", dmix)
        } else {
            format!("slave.pcm {{\n      type softvol\n      slave.pcm {}\n      control {{ name \"{}\" card \"{}\" }}\n    }}", dmix, SOFT, o.card_id)
        };
        let text = format!(
            "{MARK}\npcm.!default {{\n  type asym\n  playback.pcm {{\n    type plug\n    {slave}\n  }}\n  capture.pcm {{\n    type plug\n    slave.pcm \"dsnoop\"\n  }}\n}}\nctl.!default {{\n  type hw\n  card \"{}\"\n}}\n",
            o.card_id
        );
        if old.as_ref() == Some(&text) {
            return Ok(());
        }
        write_file(&p, &text).map_err(|e| format!("{}: {}", p.display(), e))
    }

    fn icon(&self) -> &'static str {
        match (self.mute, self.level) {
            (true, _) | (_, 0) => MUTED,
            (_, 1..=33) => LOW,
            (_, 34..=66) => MIDDLE,
            _ => HIGH,
        }
    }
}

/// 選んでいないときの出口: 何かささっているところ、音の出るモニタ、ほかのもの、の順
fn best(outs: &[Output]) -> Option<usize> {
    let rank = |o: &Output| match (o.ready, o.kind) {
        (true, Kind::Jack) => 0,
        (true, Kind::Monitor) => 1,
        (true, Kind::Other) => 2,
        (false, Kind::Jack) => 3,
        _ => 4,
    };
    (0..outs.len()).min_by_key(|&i| rank(&outs[i]))
}

// ---- コマンド ----

fn usage() -> ! {
    eprintln!("usage: aivol [up|down [N] | set N | mute [on|off] | output [auto|NAME] | bar | panel]");
    exit(2)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    if matches!(a.as_slice(), ["--version" | "-V"]) {
        println!("aivol {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let num = |s: &str| s.trim_end_matches('%').parse::<i32>().unwrap_or_else(|_| usage());
    let r = match a.as_slice() {
        [] => Sound::open().map(|s| show(&s)),
        ["up", n @ ..] if n.len() < 2 => Sound::open().and_then(|mut s| s.step(n.first().map_or(5, |n| num(n)))),
        ["down", n @ ..] if n.len() < 2 => Sound::open().and_then(|mut s| s.step(-n.first().map_or(5, |n| num(n)))),
        ["set", n] => Sound::open().and_then(|mut s| s.set(num(n), false)),
        ["mute"] => Sound::open().and_then(|mut s| s.set(s.level, !s.mute)),
        ["mute", on @ ("on" | "off")] => Sound::open().and_then(|mut s| s.set(s.level, *on == "on")),
        ["output"] => Sound::open().map(|s| list(&s)),
        ["output", name] => Sound::open().and_then(|mut s| pick(&mut s, name)),
        ["bar"] => bar(),
        ["panel"] => Sound::open().and_then(run_panel),
        _ => usage(),
    };
    if let Err(e) = r {
        eprintln!("aivol: {}", e);
        exit(1);
    }
}

fn show(s: &Sound) {
    println!("{}  {}%{}", s.output().label, s.level, if s.mute { say(" (muted)", " (消音)") } else { "" });
}

fn list(s: &Sound) {
    for (i, o) in s.outputs.iter().enumerate() {
        let mark = if i == s.at { "*" } else { " " };
        println!("{} {}  {}{}", mark, o.key(), o.label, if o.ready { "" } else { say("  (not connected)", "  (つながっていない)") });
    }
    println!("{}", if s.auto { say("auto", "出口は自動で選んでいる (auto)") } else { say("chosen", "出口は選んだもの") });
}

fn pick(s: &mut Sound, name: &str) -> Result<(), String> {
    if name == "auto" {
        return s.choose(None);
    }
    let low = name.to_lowercase();
    let at = s.outputs.iter().position(|o| o.key() == name).or_else(|| s.outputs.iter().position(|o| o.label.to_lowercase().contains(&low)));
    s.choose(Some(at.ok_or_else(|| format!("no output '{}' (aivol output)", name))?))
}

// ---- バーのアイコン ----

/// 変わったら知らせてもらうカード
fn watch() -> Vec<Ctl> {
    Ctl::all().into_iter().filter(|c| c.subscribe().is_ok()).collect()
}

/// アイコンを標準出力に。音量が (ほかのプログラムで) 変わっても、ジャックやモニタが変わっても、書きなおす
fn bar() -> Result<(), String> {
    let cards = watch();
    let fds: Vec<RawFd> = cards.iter().map(|c| c.fd).collect();
    let mut s = Sound::open()?;
    s.restore()?;
    if let Err(e) = s.write_conf() {
        eprintln!("aivol: {}", e);
    }
    let mut last = "";
    let mut unsaved = false;
    loop {
        if s.icon() != last {
            last = s.icon();
            let mut o = std::io::stdout();
            if writeln!(o, "{}", last).and_then(|_| o.flush()).is_err() {
                return Ok(());
            }
        }
        // aiwm が終わったら (標準出力の読み手がいなくなったら) 終わる
        let mut p: Vec<libc::pollfd> = fds.iter().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
        p.push(libc::pollfd { fd: 1, events: 0, revents: 0 });
        // 選んだ出口に何もつながっていなければ、ときどき見なおす (モニタが眠っていた、など)
        let idle = if s.output().ready { -1 } else { 5000 };
        let n = unsafe { libc::poll(p.as_mut_ptr(), p.len() as _, if unsaved { 1000 } else { idle }) };
        if p.last().unwrap().revents != 0 {
            return Ok(());
        }
        if n == 0 && unsaved {
            // 動かしおわってから覚える
            s.state = State::load();
            s.read();
            s.remember();
            unsaved = false;
            continue;
        }
        cards.iter().for_each(|c| c.drain());
        let was = s.output().key();
        match Sound::open() {
            Ok(new) => s = new,
            Err(e) => {
                eprintln!("aivol: {}", e);
                continue;
            }
        }
        if s.output().key() != was {
            // 自動で選ぶ出口が変わった (ヘッドホンをさした、など)
            s.restore()?;
            let _ = s.write_conf();
        }
        unsaved = s.saved() != Some((s.level, s.mute));
    }
}

// ---- 押すと出る窓 ----

const W: i32 = 300;
const PAD: i32 = 16;
const ROW: i32 = 34;
const HEAD: i32 = 38;
const SLIDER: i32 = 40;

struct Layout {
    icon: Rect,
    track: Rect,
    rows: Vec<(usize, Rect)>,
    label: i32,
    note: i32,
    h: i32,
}

/// 出す出口: つながっているものと、いま使っているもの、ジャック
fn layout(s: &Sound, note: bool) -> Layout {
    let shown = s.outputs.iter().enumerate().filter(|(i, o)| o.ready || *i == s.at || o.kind == Kind::Jack).map(|(i, _)| i);
    let label = HEAD + SLIDER + 10;
    let mut y = label + 24;
    let rows: Vec<(usize, Rect)> = shown
        .map(|i| {
            let r = Rect { x: 8, y, w: W - 16, h: ROW };
            y += ROW;
            (i, r)
        })
        .collect();
    Layout {
        icon: Rect { x: PAD - 6, y: HEAD, w: 32, h: SLIDER },
        track: Rect { x: PAD + 36, y: HEAD, w: W - 2 * PAD - 36, h: SLIDER },
        rows,
        label,
        note: y + 16,
        h: y + if note { 28 } else { 8 },
    }
}

fn paint(p: &mut Panel, s: &Sound, l: &Layout, over: Option<usize>, note: Option<&str>) {
    p.clear();
    p.draw(say("Sound", "サウンド"), PAD, 26, panel::FONT_SIZE, panel::FG);
    let n = if s.mute { say("muted", "消音").to_string() } else { format!("{}%", s.level) };
    let w = p.text.width(&n, panel::SMALL);
    p.draw(&n, W - PAD - w, 26, panel::SMALL, panel::DIM);
    let cy = l.track.y + l.track.h / 2;
    p.icon(s.icon(), l.icon.x + l.icon.w / 2, cy, 20.0, if s.mute { panel::DIM } else { panel::FG });
    // つまみの中心が動くのは、溝の両端の内側
    let t = Rect { x: l.track.x, y: cy - 3, w: l.track.w, h: 6 };
    p.image.round(t, 3, 0x3a4152, 255);
    let k = knob(l, s.level);
    p.image.round(Rect { w: k - t.x, ..t }, 3, if s.mute { panel::DIM } else { panel::ACCENT }, 255);
    p.image.round(Rect { x: k - 9, y: cy - 9, w: 18, h: 18 }, 9, if s.mute { 0xa0a8b8 } else { 0xffffff }, 255);
    p.image.fill(Rect { x: PAD, y: l.label - 6, w: W - 2 * PAD, h: 1 }, panel::LINE);
    p.draw(say("Output", "出力"), PAD, l.label + 14, panel::SMALL, panel::DIM);
    for &(i, r) in &l.rows {
        let (o, on) = (&s.outputs[i], i == s.at);
        if over == Some(i) {
            p.image.round(r, 8, panel::FILL, 255);
        }
        let mid = r.y + r.h / 2;
        p.image.round(Rect { x: r.x + 8, y: mid - 12, w: 24, h: 24 }, 12, if on { panel::ACCENT } else { 0x3a4152 }, 255);
        p.icon(o.icon(), r.x + 20, mid, 14.0, if on { panel::ON_ACCENT } else { panel::FG });
        p.draw_in(&o.label, r.x + 42, mid + 5, r.w - 72, panel::FONT_SIZE, if o.ready { panel::FG } else { panel::DIM });
        if on {
            p.icon(CHECK, r.x + r.w - 16, mid, 16.0, panel::ACCENT);
        }
    }
    if let Some(n) = note {
        p.draw_in(n, PAD, l.note, W - 2 * PAD, panel::SMALL, panel::DIM);
    }
    p.show();
}

fn knob(l: &Layout, level: i32) -> i32 {
    l.track.x + 9 + (l.track.w - 18) * level / 100
}

fn level_at(l: &Layout, x: i32) -> i32 {
    let w = l.track.w - 18;
    ((x - l.track.x - 9) * 100 + w / 2).div_euclid(w).clamp(0, 100)
}

fn run_panel(mut s: Sound) -> Result<(), String> {
    let cards = watch();
    let fds: Vec<RawFd> = cards.iter().map(|c| c.fd).collect();
    let mut note: Option<String> = None;
    let mut l = layout(&s, false);
    let mut p = Panel::open("aivol", "aivol", W, l.h)?;
    let (mut drag, mut over) = (false, None);
    loop {
        p.resize(W, l.h)?;
        paint(&mut p, &s, &l, over, note.as_deref());
        let (events, ready) = p.wait(&fds, -1);
        if p.closed {
            return Ok(());
        }
        if ready.contains(&true) {
            cards.iter().for_each(|c| c.drain());
            // つまみを動かしているあいだは、自分の書いたものの知らせ
            if !drag && let Ok(new) = Sound::open() {
                s = new;
            }
        }
        let mut r = Ok(());
        // たまった動きは、最後の場所だけ
        let mut to = None;
        for e in events {
            match e {
                Event::Down(x, y) if l.icon.has(x, y) => r = s.set(s.level, !s.mute),
                Event::Down(x, y) if l.track.has(x, y) => {
                    drag = true;
                    to = Some(level_at(&l, x));
                }
                Event::Down(x, y) => {
                    if let Some(&(i, _)) = l.rows.iter().find(|(_, r)| r.has(x, y))
                        && (i != s.at || s.auto)
                    {
                        let moved = i != s.at;
                        r = s.choose(Some(i));
                        if moved && r.is_ok() {
                            note = Some(say("for sound started from now on", "つぎに鳴りはじめる音から").into());
                        }
                    }
                }
                Event::Move(x, y) => {
                    if drag {
                        to = Some(level_at(&l, x));
                    }
                    over = l.rows.iter().find(|(_, r)| r.has(x, y)).map(|(i, _)| *i);
                }
                Event::Up(..) => drag = false,
                Event::Leave => over = None,
                Event::Wheel(n) => r = s.step(-3 * n),
                Event::Key(keys::KEY_ESC | keys::KEY_ENTER) => return Ok(()),
                Event::Key(keys::KEY_LEFT | keys::KEY_DOWN) => r = s.step(-5),
                Event::Key(keys::KEY_RIGHT | keys::KEY_UP) => r = s.step(5),
                Event::Key(50) => r = s.set(s.level, !s.mute),
                _ => {}
            }
        }
        if let Some(v) = to.filter(|v| *v != s.level || s.mute) {
            r = s.set(v, false);
        }
        if let Err(e) = r {
            eprintln!("aivol: {}", e);
            note = Some(e);
        }
        l = layout(&s, note.is_some());
    }
}
