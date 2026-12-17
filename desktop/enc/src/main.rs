// aivideo-enc: 画面 1 枚といま鳴っている音を録って、Matroska (H.264 と PCM) を標準出力に流す。aivideo が起こして、ffmpeg へつなぐ
//   aivideo-enc [--output NAME] [--fps N] [--rate MBPS] [--max MBPS] [--quality N] [--seconds N] [--mute] [--stat] [--pattern WxH]
//     --output  モニターの名前 (なければ 1 枚目)    --rate  ふつうの Mbps    --max  いちばん多いとき (--rate と同じなら一定: 配信)
//     --pattern 画面のかわりに、動く四角を録る (GPU だけをためす)
// 終わるのは SIGINT か SIGTERM、--seconds、読む側がいなくなったとき。標準エラー出力に、はじまり (recording ...) と、終わりのまとめを書く
// 絵: aiwm の ai_capture_manager_v1 (../../src/lib/capture.rs) からもらい、gpu.rs で重ねて H.264 に
// 時計: 1 秒に fps 枚きっちり。k 枚目には、その時刻までに画面に出ていたもののうちいちばん新しいものを使う (だから DELAY だけ待つ)
//   速さは音に合わせる (音のカードの時計は、CPU の時計と少し違う)。音の口がなければ、無音を入れる
mod gpu;
#[path = "../../src/lib/mkv.rs"]
mod mkv;
#[path = "../../src/lib/pcm.rs"]
mod pcm;
#[path = "../../src/lib/wl.rs"]
mod wl;

use gpu::{Foreign, Gpu, Layers, PICS, Want};
use std::collections::HashMap;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use wl::{Arg, Conn};

static STOP: AtomicBool = AtomicBool::new(false);
/// 絵を決めるのを待つ時間 (μs)
const DELAY: i64 = 24_000;
const CURSOR: (i32, i32) = (10, 17);
/// 読む側がおそくて、たまったらやめる量
const QUEUE: usize = 256 << 20;

fn fail(s: &str) -> ! {
    eprintln!("aivideo-enc: {s}");
    std::process::exit(1)
}

fn now_us() -> i64 {
    let mut t: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec * 1_000_000 + t.tv_nsec / 1000
}

/// 書くのは別のスレッド: 読む側が少し止まっても、録るのは止まらない
struct Pipe {
    tx: mpsc::Sender<Vec<u8>>,
    waiting: Arc<AtomicUsize>,
}

impl Write for Pipe {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.waiting.fetch_add(b.len(), Ordering::Relaxed) > QUEUE {
            return Err(io::Error::other("the reader is too slow"));
        }
        self.tx.send(b.to_vec()).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 画面に出たもの 1 つ
struct Frame {
    serial: u32,
    at: i64,
    slot: usize,
    layers: Layers,
}

/// aiwm とのやりとり
struct Screen {
    conn: Conn,
    cap: u32,
    size: (u32, u32),
    hz: u32,
    mem: *const u32,
    /// 絵が、写してあるものと違う
    new: bool,
    next: Option<Frame>,
}

impl Screen {
    fn open(want: &str) -> Result<Screen, String> {
        let mut conn = Conn::connect().map_err(|e| format!("no Wayland session: {e}"))?;
        let (reg, sync) = (2, 3);
        conn.send(1, 1, &[Arg::O(reg)]);
        conn.send(1, 0, &[Arg::O(sync)]);
        let (mut id, mut manager, mut names) = (4, 0, vec![]);
        let (mut phase, mut cap) = (sync, 0);
        while cap == 0 {
            pump(&mut conn, 5000)?;
            while let Some(mut m) = conn.next() {
                match (m.id, m.op) {
                    (i, 0) if i == reg => {
                        let (name, iface, _) = (m.uint(), m.string(), m.uint());
                        let ver = match iface.as_str() {
                            "wl_output" => 4,
                            "ai_capture_manager_v1" => 1,
                            _ => continue,
                        };
                        conn.send(reg, 0, &[Arg::U(name), Arg::S(&iface), Arg::U(ver), Arg::O(id)]);
                        if ver == 4 { names.push((id, String::new())) } else { manager = id }
                        id += 1;
                    }
                    (i, 0) if i == phase && phase == sync => {
                        phase = id;
                        conn.send(1, 0, &[Arg::O(phase)]);
                        id += 1;
                    }
                    (i, 0) if i == phase => {
                        if manager == 0 {
                            return Err("this compositor cannot be recorded (no ai_capture_manager_v1: update aiwm)".into());
                        }
                        let all = || names.iter().map(|n| n.1.as_str()).collect::<Vec<_>>().join(", ");
                        let out = names.iter().find(|n| want.is_empty() || n.1 == want).ok_or_else(|| format!("no output {want} (there are: {})", all()))?.0;
                        cap = id;
                        conn.send(manager, 1, &[Arg::O(cap), Arg::O(out)]);
                        break;
                    }
                    (i, 4) if names.iter().any(|n| n.0 == i) => {
                        let s = m.string();
                        names.iter_mut().filter(|n| n.0 == i).for_each(|n| n.1 = s.clone());
                    }
                    (1, 0) => return Err(wrong(&mut m)),
                    _ => {}
                }
            }
        }
        let mut s = Screen { conn, cap, size: (0, 0), hz: 0, mem: std::ptr::null(), new: true, next: None };
        let until = now_us() + 5_000_000;
        s.events(None)?;
        while s.mem.is_null() {
            if now_us() > until {
                return Err("aiwm did not start".into());
            }
            pump(&mut s.conn, 1000)?;
            s.events(None)?;
        }
        Ok(s)
    }

    /// 来たものを読む。新しい絵が来たら、前のものは使わずに返す
    fn events(&mut self, mut gpu: Option<&mut Gpu>) -> Result<(), String> {
        while let Some(mut m) = self.conn.next() {
            if (m.id, m.op) == (1, 0) {
                return Err(wrong(&mut m));
            }
            if m.id != self.cap {
                continue;
            }
            match m.op {
                0 => {
                    self.size = (m.uint(), m.uint());
                    self.hz = m.uint();
                    let len = (self.size.0 as usize * self.size.1 as usize * m.uint() as usize + (CURSOR.0 * CURSOR.1) as usize) * 4;
                    let fd = unsafe { OwnedFd::from_raw_fd(self.conn.take_fd().ok_or("no memory from aiwm")?) };
                    let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, fd.as_raw_fd(), 0) };
                    if p == libc::MAP_FAILED {
                        return Err(format!("mmap: {}", io::Error::last_os_error()));
                    }
                    self.mem = p as *const u32;
                    // start のあとのものは、GPU の用意ができてから読む
                    return Ok(());
                }
                1 => {
                    let n = m.uint();
                    let size = (m.uint(), m.uint());
                    let fourcc = m.uint();
                    let modifier = (m.uint() as u64) << 32 | m.uint() as u64;
                    let (offset, stride) = (m.uint(), m.uint());
                    let fd = unsafe { OwnedFd::from_raw_fd(self.conn.take_fd().ok_or("no buffer from aiwm")?) };
                    if let Some(g) = gpu.as_deref_mut() {
                        g.import(n, fd, &Foreign { size, fourcc, modifier, offset, stride })?;
                    }
                }
                2 => {
                    let serial = m.uint();
                    let at = ((m.uint() as u64) << 32 | m.uint() as u64) as i64;
                    let slot = m.uint() as usize;
                    self.new |= m.uint() != 0;
                    let below = m.uint();
                    let src = (m.uint() as i32, m.uint() as i32);
                    let dst = (m.int(), m.int(), m.int(), m.int());
                    let cursor = (m.int(), m.int());
                    if let Some(old) = self.next.replace(Frame { serial, at, slot, layers: Layers { below, src, dst, cursor, cursor_size: CURSOR } }) {
                        self.done(old.serial);
                    }
                }
                3 => {
                    let n = m.uint();
                    if let Some(g) = gpu.as_deref_mut() {
                        g.forget(n);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn done(&mut self, serial: u32) {
        self.conn.send(self.cap, 1, &[Arg::U(serial)]);
    }

    fn pixels(&self, slot: usize) -> &[u32] {
        let n = (self.size.0 * self.size.1) as usize;
        unsafe { std::slice::from_raw_parts(self.mem.add(n * slot), n) }
    }

    /// カーソルの絵は、みんなのうしろ (slots はいつも 3)
    fn cursor(&self) -> &[u32] {
        let n = (self.size.0 * self.size.1) as usize;
        unsafe { std::slice::from_raw_parts(self.mem.add(n * 3), (CURSOR.0 * CURSOR.1) as usize) }
    }
}

fn wrong(m: &mut wl::Msg) -> String {
    let (id, code) = (m.uint(), m.uint());
    format!("aiwm said: object {id}, code {code}: {}", m.string())
}

/// 送って、来るまで (長くて ms) 待って、読む
fn pump(conn: &mut Conn, ms: i32) -> Result<bool, String> {
    let gone = |e: io::Error| format!("aiwm is gone: {e}");
    conn.flush().map_err(gone)?;
    let mut p = libc::pollfd { fd: conn.fd, events: libc::POLLIN, revents: 0 };
    if unsafe { libc::poll(&mut p, 1, ms) } <= 0 {
        return Ok(false);
    }
    match conn.recv() {
        Ok(true) => Ok(true),
        Ok(false) => Err("aiwm is gone".into()),
        Err(e) => Err(gone(e)),
    }
}

/// 音。口がなければ、または止まったら、無音でうめる
struct Sound {
    dev: Option<pcm::Pcm>,
    buf: Vec<[i16; 2]>,
    /// 出した数
    n: u64,
    peak: i16,
    lost: u64,
}

impl Sound {
    fn read(&mut self, t0: i64) -> &[[i16; 2]] {
        self.buf.clear();
        let want = ((now_us() - t0).max(0) as u64 * pcm::RATE / 1_000_000).saturating_sub(self.n);
        match self.dev.as_ref().map(|d| d.read(&mut self.buf)) {
            Some(Ok(())) => {}
            Some(Err(_)) => {
                // あふれた。そのあいだは無音にして、はじめから
                self.lost += want;
                self.buf.resize(want as usize, [0; 2]);
                if self.dev.as_ref().is_some_and(|d| d.start().is_err()) {
                    self.dev = None;
                }
            }
            None => self.buf.resize(want as usize / 480 * 480, [0; 2]),
        }
        self.n += self.buf.len() as u64;
        self.peak = self.buf.iter().flatten().map(|s| s.saturating_abs()).max().unwrap_or(0).max(self.peak);
        &self.buf
    }
}

#[derive(Default)]
struct Spent {
    n: u64,
    sum: i64,
    max: i64,
}

impl Spent {
    fn add(&mut self, us: i64) {
        self.n += 1;
        self.sum += us;
        self.max = self.max.max(us);
    }
}

impl std::fmt::Display for Spent {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{:.1} ms (max {:.1})", self.sum as f64 / 1000.0 / self.n.max(1) as f64, self.max as f64 / 1000.0)
    }
}

/// --pattern: 1 秒で画面を横切る四角と、ななめの色
fn pattern(desk: &mut [u32], (w, h): (u32, u32), k: u64) {
    let x0 = (k * 16 % w as u64) as u32;
    for y in 0..h {
        for x in 0..w {
            let boxed = x.wrapping_sub(x0) < 128 && y.wrapping_sub(h / 2 - 64) < 128;
            desk[(y * w + x) as usize] = if boxed { 0xffff_ffff } else { 0xff00_0000 | (x * 255 / w) << 16 | (y * 255 / h) << 8 | 0x40 };
        }
    }
}

extern "C" fn stop(_: i32) {
    STOP.store(true, Ordering::Relaxed);
}

fn main() {
    let mut opt: HashMap<String, String> = HashMap::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--mute" | "--stat" => drop(opt.insert(a, String::new())),
            "--output" | "--fps" | "--rate" | "--max" | "--quality" | "--seconds" | "--pattern" => {
                let v = args.next().unwrap_or_else(|| fail(&format!("{a} needs a value")));
                opt.insert(a, v);
            }
            _ => fail(&format!("unknown option {a}")),
        }
    }
    let num = |k: &str, d: f64| opt.get(k).map_or(d, |v| v.parse().ok().filter(|n| *n >= 0.0).unwrap_or_else(|| fail(&format!("{k}: not a number: {v}"))));
    for s in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        unsafe { libc::signal(s, stop as extern "C" fn(i32) as libc::sighandler_t) };
    }
    if let Err(e) = record(&opt, &num) {
        fail(&e);
    }
}

fn record(opt: &HashMap<String, String>, num: &dyn Fn(&str, f64) -> f64) -> Result<(), String> {
    let fps = num("--fps", 60.0).clamp(1.0, 240.0) as u32;
    let pat = match opt.get("--pattern") {
        Some(p) => Some(p.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).ok_or("--pattern WxH")?),
        None => None,
    };
    let mut screen = if pat.is_none() { Some(Screen::open(opt.get("--output").map_or("", |s| s))?) } else { None };
    let size = pat.unwrap_or_else(|| screen.as_ref().unwrap().size);
    // 4:2:0 なので、はんぱな 1 画素は落とす
    let size = (size.0 & !1, size.1 & !1);
    if screen.as_ref().is_some_and(|s| s.size != size) {
        return Err("a screen with an odd size".into());
    }
    let rate = num("--rate", 24.0);
    let max = num("--max", rate * 2.0).max(rate);
    let bps = |m: f64| (m * 1e6) as u64;
    let mut gpu = Gpu::new(Want { size, fps, gop: fps * 2, rate: (bps(rate), bps(max)), quality: num("--quality", 0.0) as u32 })?;
    if let Some(s) = &screen {
        let c = s.cursor().to_vec();
        gpu.desk().1[..c.len()].copy_from_slice(&c);
    }

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let waiting = Arc::new(AtomicUsize::new(0));
    let w2 = waiting.clone();
    let writer = std::thread::spawn(move || -> io::Result<()> {
        let mut out = io::stdout().lock();
        for b in rx {
            out.write_all(&b)?;
            w2.fetch_sub(b.len(), Ordering::Relaxed);
        }
        out.flush()
    });
    let avcc = mkv::avcc(&gpu.sps, &gpu.pps);
    let put = |r: io::Result<()>| r.map_err(|e| if e.kind() == io::ErrorKind::BrokenPipe { "the reader is gone".into() } else { e.to_string() });
    let mut out = mkv::Mkv::new(Pipe { tx, waiting }, size, fps, &avcc, true).map_err(|e| e.to_string())?;

    let dev = if opt.contains_key("--mute") { None } else { pcm::Pcm::open().map_err(|e| eprintln!("aivideo-enc: no sound ({}: {e})", pcm::DEV)).ok() };
    let mut sound = Sound { dev, buf: vec![], n: 0, peak: 0, lost: 0 };
    let (mut times, mut k, mut t0) = ([i64::MIN; PICS], 0u64, 0i64);
    // 使っている絵、まだ 1 枚もない
    let (mut cur, mut first) = (0, true);
    let (mut mixes, mut encs, mut late) = (Spent::default(), Spent::default(), Spent::default());
    let (mut fresh, mut total, mut pk) = (0u64, 0u64, 0u64);
    let (mut top, mut base, mut window) = (f64::MIN, None::<f64>, 0i64);
    let limit = num("--seconds", 0.0) * fps as f64;
    let stat = opt.contains_key("--stat");
    let mut said = 0;
    let mut end = Ok(());
    while !STOP.load(Ordering::Relaxed) && (limit == 0.0 || (k as f64) < limit) {
        let due = |t0: i64, k: u64| t0 + (k * 1_000_000 / fps as u64) as i64;
        let wait = if first { 100 } else { ((due(t0, k) + DELAY - now_us()) / 1000).clamp(0, 5) as i32 };
        // 1. 画面に出たものを重ねる
        let mut got = None;
        if let Some(s) = screen.as_mut() {
            if let Err(e) = pump(&mut s.conn, wait).and_then(|_| s.events(Some(&mut gpu))) {
                end = if first { Err(e) } else { Ok(eprintln!("aivideo-enc: {e}")) };
                break;
            }
            if let Some(f) = s.next.take() {
                if std::mem::take(&mut s.new) {
                    let px = s.pixels(f.slot);
                    gpu.desk().0.copy_from_slice(px);
                }
                got = Some((f.at, f.layers, Some(f.serial)));
            }
        } else if first || now_us() >= due(t0, pk) {
            pattern(gpu.desk().0, size, pk);
            got = Some((if first { now_us() } else { due(t0, pk) }, Layers { cursor: (-1, -1), ..Default::default() }, None));
            pk += 1;
        } else {
            std::thread::sleep(std::time::Duration::from_micros(500));
        }
        if let Some((at, layers, serial)) = got {
            // 同じ時刻の分にまにあう絵が、もう来ていれば、その上に。でなければ、いちばん古いところに
            let slot = |t: i64| (t - t0) * fps as i64 / 1_000_000;
            let newest = (0..PICS).max_by_key(|&i| times[i]).unwrap();
            let over = !first && newest != cur && slot(times[newest] - 1) == slot(at - 1);
            let i = if over { newest } else { (0..PICS).filter(|&i| first || i != cur).min_by_key(|&i| times[i]).unwrap() };
            let t = now_us();
            gpu.mix(i, &layers)?;
            mixes.add(now_us() - t);
            times[i] = at;
            if let (Some(s), Some(n)) = (screen.as_mut(), serial) {
                s.done(n);
            }
            if first {
                (cur, first, t0) = (i, false, now_us());
                times[i] = t0;
                window = t0;
                if sound.dev.as_ref().is_some_and(|d| d.start().is_err()) {
                    sound.dev = None;
                }
                let name = if pat.is_some() { "a test pattern".into() } else { format!("{:.3} Hz", screen.as_ref().unwrap().hz as f64 / 1000.0) };
                eprintln!("recording {}x{} {fps} fps {rate} Mbps on {} ({name}), sound: {}", size.0, size.1, gpu.name, if sound.dev.is_some() { "yes" } else { "no" });
            }
        }
        if first {
            continue;
        }
        // 2. 音
        let at = sound.n;
        let pcm = sound.read(t0);
        if !pcm.is_empty() {
            let b: Vec<u8> = pcm.iter().flatten().flat_map(|s| s.to_le_bytes()).collect();
            if let Err(e) = put(out.put(2, at * 1000 / pcm::RATE, true, &b)) {
                end = Err(e);
                break;
            }
        }
        // 音の進みと時計の差を 1 秒ごとに見て、少しずつ合わせる
        if sound.dev.is_some() {
            top = top.max(sound.n as f64 * 1e6 / pcm::RATE as f64 - (now_us() - t0) as f64);
            if now_us() - window > 1_000_000 {
                if window != t0 {
                    let b = *base.get_or_insert(top);
                    let fix = ((top - b) / 8.0).clamp(-500.0, 500.0);
                    t0 -= fix as i64;
                }
                (window, top) = (now_us().max(t0 + 1), f64::MIN);
            }
        }
        // 3. 時間になった分の絵
        while now_us() >= due(t0, k) + DELAY && (limit == 0.0 || (k as f64) < limit) {
            let t = due(t0, k);
            if let Some(i) = (0..PICS).filter(|&i| times[i] <= t && times[i] > times[cur]).max_by_key(|&i| times[i]) {
                cur = i;
                fresh += 1;
            }
            let s = now_us();
            late.add(s - t - DELAY);
            let (b, key) = gpu.encode(cur)?;
            encs.add(now_us() - s);
            total += b.len() as u64;
            if let Err(e) = put(out.put(1, k * 1000 / fps as u64, key, &b)) {
                end = Err(e);
                break;
            }
            k += 1;
        }
        if end.is_err() {
            break;
        }
        if stat && k / (fps as u64 * 5) > said {
            said = k / (fps as u64 * 5);
            eprintln!("{k} frames, {fresh} new, layering {mixes}, encoding {encs}, late {late}");
        }
    }
    drop(out);
    let wrote = writer.join().map_err(|_| "the writer failed")?;
    let secs = k as f64 / fps as f64;
    eprintln!(
        "recorded {secs:.2} s: {k} frames ({fresh} new), {:.1} Mbps, layering {mixes}, encoding {encs}, late {late}, sound {:.2} s (peak {:.3}, lost {})",
        total as f64 * 8.0 / secs.max(0.001) / 1e6,
        sound.n as f64 / pcm::RATE as f64,
        sound.peak as f64 / 32768.0,
        sound.lost
    );
    end.and(wrote.map_err(|e| e.to_string()))
}
