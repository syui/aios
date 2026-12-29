// wlprobe: aiwm (や、ほかの Wayland のコンポジタ) から来たものを、そのまま 1 行ずつ書くだけの窓 (test/aiwm-wall.py が使う)
//   wlprobe APP_ID [COLOR] [WxH] [lock] [oneshot] [nocursor] [still] [late]
//   COLOR (16 進の RRGGBB) の絵を、frame コールバックのたびに出しなおす (still なら configure のたびに 1 回)。大きさは
//   configure のものか、それが 0 なら WxH (既定 320x200)。
//   lock は、ポインタが入ったら zwp_pointer_constraints_v1 で留める。nocursor は、ポインタが入ったらカーソルを消す。
//   late は、app_id を最初の configure のあとで言う (SDL と同じ)。clip なら、c で「APP_ID のコピー」、x で「APP_ID の秘密」
//   (パスワードの印つき) をクリップボードに入れ、v でクリップボードの字を読む (wl_data_device)
//   text は入力欄 (zwp_text_input_v3) を持ち、来た下書きと確定した字を書く。カーソルの場所は言わない (Unreal Engine の
//   Linux 版と同じ)。caret なら、場所 (40 30 から 2x20) を言う
//   words は、描いた字を伝える窓 (ai_words_manager_v1): 「おす」(20 40 から 60x20。押すと色と字がかわる) と、2 つの「なまえ」
//   wlprobe im は窓のかわりに入力メソッドになり、キーをつかんで、そのまま仮想キーボードで戻す (aime が使わないキーと同じ)。
//   wlprobe im draft なら、n で下書き、m で長い下書き、space で変換 (候補の窓は 120x60 の ff00ff)、enter で確定
//   wlprobe shot OUTPUT FILE [COUNT] は、画面を録る口 (ai_capture_manager_v1) から COUNT (既定 1) 枚受けとり、さいごのものを
//   FILE に ARGB のまま書く (GPU のバッファは写さず、番号だけ言う)。hold なら、done を 1 秒送らない
//   wlprobe ask は、標準入力の頼みを aiwm の口 ($XDG_RUNTIME_DIR/aiwm: src/lib/hand.rs) に渡し、答えを書く

use aikit_window::wl;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use wl::{Arg, Conn};

struct Probe {
    conn: Conn,
    next: u32,
    /// インターフェースの名前 → 番号 (bind したもの)
    g: HashMap<String, u32>,
}

impl Probe {
    fn id(&mut self) -> u32 {
        self.next += 1;
        self.next - 1
    }

    /// 来るまで待って、読む
    fn wait(&mut self) {
        let _ = self.conn.flush();
        let mut p = libc::pollfd { fd: self.conn.fd, events: libc::POLLIN, revents: 0 };
        unsafe { libc::poll(&mut p, 1, -1) };
        if !self.conn.recv().unwrap_or(false) {
            say("closed");
            std::process::exit(0);
        }
    }
}

fn say(s: &str) {
    println!("{} {}", wl::now_ms(), s);
    let _ = std::io::stdout().flush();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let app = args.first().cloned().unwrap_or("wlprobe".into());
    if app == "ask" {
        let mut c = std::os::unix::net::UnixStream::connect(format!("{}/aiwm", std::env::var("XDG_RUNTIME_DIR").unwrap())).unwrap();
        std::io::copy(&mut std::io::stdin(), &mut c).unwrap();
        c.shutdown(std::net::Shutdown::Write).unwrap();
        std::io::copy(&mut c, &mut std::io::stdout()).unwrap();
        return;
    }
    let color = args.get(1).and_then(|c| u32::from_str_radix(c, 16).ok()).unwrap_or(0x4060a0);
    let has = |s: &str| args.iter().any(|a| a == s);
    // configure が 0x0 のときの大きさ
    let free = args.iter().find_map(|a| a.split_once('x').and_then(|(w, h)| Some((w.parse::<i32>().ok()?, h.parse::<i32>().ok()?)))).unwrap_or((320, 200));
    let conn = Conn::connect().unwrap_or_else(|e| {
        eprintln!("wlprobe: {}", e);
        std::process::exit(1)
    });
    let mut p = Probe { conn, next: 2, g: HashMap::new() };
    if app == "shot" {
        shot(&mut p, &args);
    }
    let (reg, sync) = (p.id(), p.id());
    // モニター (wl_output) → 名前と場所
    let mut outputs = HashMap::<u32, String>::new();
    p.conn.send(1, 1, &[Arg::O(reg)]);
    p.conn.send(1, 0, &[Arg::O(sync)]);
    'globals: loop {
        p.wait();
        while let Some(mut m) = p.conn.next() {
            if m.id == sync {
                break 'globals;
            }
            if m.id == reg && m.op == 0 {
                let (name, iface, ver) = (m.uint(), m.string(), m.uint());
                if iface == "wl_output" {
                    let id = p.id();
                    p.conn.send(reg, 0, &[Arg::U(name), Arg::S(&iface), Arg::U(ver.min(4)), Arg::O(id)]);
                    outputs.insert(id, String::new());
                    continue;
                }
                let want = match iface.as_str() {
                    "wl_compositor" => 4,
                    "wl_seat" => 5,
                    "wl_data_device_manager" => 3,
                    "wl_shm" | "xdg_wm_base" | "zwp_text_input_manager_v3" | "zwp_input_method_manager_v2" | "zwp_virtual_keyboard_manager_v1" | "zwp_relative_pointer_manager_v1" | "zwp_pointer_constraints_v1" | "ai_words_manager_v1" => 1,
                    _ => continue,
                };
                let id = p.id();
                p.conn.send(reg, 0, &[Arg::U(name), Arg::S(&iface), Arg::U(ver.min(want)), Arg::O(id)]);
                p.g.insert(iface, id);
            }
        }
    }
    let of = |p: &Probe, n: &str| p.g.get(n).copied().unwrap_or(0);
    let (comp, shm, seat, wm) = (of(&p, "wl_compositor"), of(&p, "wl_shm"), of(&p, "wl_seat"), of(&p, "xdg_wm_base"));
    if app == "im" {
        input_method(&mut p, seat, has("draft").then_some((comp, shm)));
    }
    let (surface, xdg, top, kbd, ptr) = (p.id(), p.id(), p.id(), p.id(), p.id());
    p.conn.send(comp, 0, &[Arg::O(surface)]);
    p.conn.send(wm, 2, &[Arg::O(xdg), Arg::O(surface)]);
    p.conn.send(xdg, 1, &[Arg::O(top)]);
    p.conn.send(top, 2, &[Arg::S(&app)]);
    if !has("late") {
        p.conn.send(top, 3, &[Arg::S(&app)]);
    }
    p.conn.send(seat, 1, &[Arg::O(kbd)]);
    p.conn.send(seat, 0, &[Arg::O(ptr)]);
    let (rm, pc) = (of(&p, "zwp_relative_pointer_manager_v1"), of(&p, "zwp_pointer_constraints_v1"));
    let rel = p.id();
    p.conn.send(rm, 1, &[Arg::O(rel), Arg::O(ptr)]);
    let (dm, dd) = (of(&p, "wl_data_device_manager"), p.id());
    if has("clip") {
        p.conn.send(dm, 1, &[Arg::O(dd), Arg::O(seat)]);
    }
    let ti = p.id();
    if has("text") || has("caret") {
        p.conn.send(of(&p, "zwp_text_input_manager_v3"), 1, &[Arg::O(ti), Arg::O(seat)]);
    }
    // いまのクリップボードの offer と、その形。自分が入れたもの
    let (mut offers, mut current, mut source, mut text) = (HashMap::<u32, Vec<String>>::new(), 0, 0, "");
    p.conn.send(surface, 6, &[]);

    let mut size = (0, 0);
    let mut buf = None;
    let (mut lock, mut frame, mut frames, mut last) = (0, 0, 0u32, wl::now_ms());
    let mut keymaps = 0;
    let (teller, mut pushed, mut at) = (if has("words") { of(&p, "ai_words_manager_v1") } else { 0 }, false, (0, 0));
    loop {
        p.wait();
        while let Some(mut m) = p.conn.next() {
            match (m.id, m.op) {
                (1, 0) => say(&format!("error {} {} {}", m.uint(), m.uint(), m.string())),
                (id, 0) if id == wm => {
                    let s = m.uint();
                    p.conn.send(wm, 3, &[Arg::U(s)]);
                }
                (id, 0) if id == top => {
                    let (w, h) = (m.int(), m.int());
                    let st: Vec<u32> = m.array().chunks(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect();
                    say(&format!("configure {}x{} {:?}", w, h, st));
                    size = if w > 0 { (w, h) } else { free };
                }
                (id, 1) if id == top => {
                    say("close");
                    return;
                }
                (id, 0) if id == xdg => {
                    let s = m.uint();
                    p.conn.send(xdg, 4, &[Arg::U(s)]);
                    if has("late") {
                        p.conn.send(top, 3, &[Arg::S(&app)]);
                    }
                    if buf.is_none_or(|b: (u32, i32, i32, *mut u8)| (b.1, b.2) != size) {
                        let n = (size.0 * size.1 * 4) as usize;
                        let (fd, mem) = wl::shm(n).expect("shm");
                        let (pool, b) = (p.id(), p.id());
                        p.conn.send(shm, 0, &[Arg::O(pool), Arg::Fd(fd), Arg::I(n as i32)]);
                        p.conn.send(pool, 0, &[Arg::O(b), Arg::I(0), Arg::I(size.0), Arg::I(size.1), Arg::I(size.0 * 4), Arg::U(1)]);
                        unsafe { std::slice::from_raw_parts_mut(mem as *mut u32, n / 4) }.fill(color);
                        buf = Some((b, size.0, size.1, mem));
                    }
                    if teller != 0 {
                        tell(&mut p, teller, surface, pushed);
                    }
                    draw(&mut p, surface, buf, &mut frame, !has("still"));
                }
                (id, 0) if id == frame => {
                    frames += 1;
                    if wl::now_ms().wrapping_sub(last) >= 1000 {
                        say(&format!("frames {}", frames));
                        last = wl::now_ms();
                    }
                    if teller != 0 {
                        tell(&mut p, teller, surface, pushed);
                    }
                    draw(&mut p, surface, buf, &mut frame, true);
                }
                // wl_keyboard: keymap (0)、enter (1)、leave (2)、key (3)、modifiers (4)
                (id, 0) if id == kbd => {
                    p.conn.take_fd().map(|fd| unsafe { libc::close(fd) });
                    // はじめのもののあとに、また来たら
                    if keymaps > 0 {
                        say("keymap");
                    }
                    keymaps += 1;
                }
                (id, 1) if id == kbd => say("kbd enter"),
                (id, 2) if id == kbd => say("kbd leave"),
                (id, 3) if id == kbd => {
                    let (serial, _, k, s) = (m.uint(), m.uint(), m.uint(), m.uint());
                    say(&format!("key {} {}", k, s));
                    // evdev の番号: c 46、x 45、v 47
                    if has("clip") && s == 1 && (k == 46 || k == 45) {
                        source = p.id();
                        text = if k == 45 { "の秘密" } else { "のコピー" };
                        p.conn.send(dm, 0, &[Arg::O(source)]);
                        let hint = ["x-kde-passwordManagerHint"];
                        for t in ["text/plain;charset=utf-8"].iter().chain(hint.iter().filter(|_| k == 45)) {
                            p.conn.send(source, 0, &[Arg::S(t)]);
                        }
                        p.conn.send(dd, 1, &[Arg::O(source), Arg::U(serial)]);
                    }
                    if has("clip") && s == 1 && k == 47 && current != 0 {
                        let mut f = [0; 2];
                        unsafe { libc::pipe2(f.as_mut_ptr(), libc::O_CLOEXEC) };
                        let (r, w) = unsafe { (std::fs::File::from_raw_fd(f[0]), OwnedFd::from_raw_fd(f[1])) };
                        p.conn.send_fd(current, 1, &[Arg::S("text/plain;charset=utf-8")], w);
                        // 自分のものを読むこともあるので、べつのスレッドで
                        std::thread::spawn(move || {
                            let mut t = String::new();
                            let _ = (&r).read_to_string(&mut t);
                            say(&format!("paste {:?}", t));
                        });
                    }
                }
                (id, 4) if id == kbd => {
                    let (_, d) = (m.uint(), m.uint());
                    say(&format!("mods {}", d));
                }
                // wl_pointer: enter (0)、leave (1)、motion (2)、button (3)、axis (4)
                (id, 0) if id == ptr => {
                    let (s, _, x, y) = (m.uint(), m.uint(), m.fixed(), m.fixed());
                    say(&format!("ptr enter {} {}", x, y));
                    at = (x as i32, y as i32);
                    if has("nocursor") {
                        p.conn.send(ptr, 0, &[Arg::U(s), Arg::O(0), Arg::I(0), Arg::I(0)]);
                    }
                    if has("lock") && lock == 0 {
                        lock = p.id();
                        let life = if has("oneshot") { 1 } else { 2 };
                        p.conn.send(pc, 1, &[Arg::O(lock), Arg::O(surface), Arg::O(ptr), Arg::O(0), Arg::U(life)]);
                    }
                }
                (id, 1) if id == ptr => say("ptr leave"),
                (id, 2) if id == ptr => {
                    let (_, x, y) = (m.uint(), m.fixed(), m.fixed());
                    say(&format!("motion {} {}", x, y));
                    at = (x as i32, y as i32);
                }
                (id, 3) if id == ptr => {
                    let (_, _, b, s) = (m.uint(), m.uint(), m.uint(), m.uint());
                    say(&format!("button {:#x} {}", b, s));
                    if let Some((_, w, _, mem)) = buf.filter(|_| teller != 0 && s == 1 && (20..80).contains(&at.0) && (40..60).contains(&at.1)) {
                        pushed = !pushed;
                        for y in 40..60 {
                            unsafe { std::slice::from_raw_parts_mut((mem as *mut u32).add((y * w + 20) as usize), 60) }.fill(if pushed { !color } else { color });
                        }
                    }
                }
                (id, 4) if id == ptr => say("axis"),
                // zwp_text_input_v3: enter (0)、leave (1)、preedit_string (2)、commit_string (3)、done (5)
                (id, 0) if id == ti => {
                    p.conn.send(ti, 1, &[]);
                    if has("caret") {
                        p.conn.send(ti, 6, &[Arg::I(40), Arg::I(30), Arg::I(2), Arg::I(20)]);
                    }
                    p.conn.send(ti, 7, &[]);
                }
                (id, 2) if id == ti => say(&format!("preedit {:?}", m.string())),
                (id, 3) if id == ti => say(&format!("commit {:?}", m.string())),
                (id, 0) if id == rel => {
                    let (_, _, x, y) = (m.uint(), m.uint(), m.fixed(), m.fixed());
                    say(&format!("rel {} {}", x, y));
                }
                // wl_data_device: data_offer (0)、selection (5)。wl_data_source: send (1)、cancelled (2)。wl_data_offer: offer (0)
                (id, 0) if id == dd => {
                    offers.insert(m.uint(), vec![]);
                }
                (id, 5) if id == dd => {
                    let new = m.uint();
                    if offers.remove(&current).is_some() {
                        p.conn.send(current, 2, &[]);
                    }
                    current = new;
                    say(&format!("selection {}", offers.get(&new).map_or("none".into(), |l| l.join(" "))));
                }
                (id, 1) if id == source && source != 0 => {
                    m.string();
                    if let Some(fd) = p.conn.take_fd() {
                        let _ = unsafe { std::fs::File::from_raw_fd(fd) }.write_all(format!("{} {}", app, text).as_bytes());
                    }
                }
                (id, 2) if id == source && source != 0 => say("cancelled"),
                (id, 0) if offers.contains_key(&id) => offers.get_mut(&id).unwrap().push(m.string()),
                // wl_output: geometry (0)、mode (1)、done (2)、scale (3)、name (4)。wl_surface: enter (0)、leave (1)
                (id, 0) if outputs.contains_key(&id) => {
                    let at = (m.int(), m.int());
                    outputs.insert(id, format!("at {} {}", at.0, at.1));
                }
                (id, 1) if outputs.contains_key(&id) => {
                    let (_, w, h) = (m.uint(), m.int(), m.int());
                    outputs.get_mut(&id).unwrap().push_str(&format!(" {}x{}", w, h));
                }
                (id, 4) if outputs.contains_key(&id) => say(&format!("output {} {}", m.string(), outputs[&id])),
                (id, op) if id == surface && op < 2 => {
                    let o = outputs.get(&m.uint()).cloned().unwrap_or_default();
                    say(&format!("{} {}", if op == 0 { "on" } else { "off" }, o));
                }
                (id, op) if id == lock && lock != 0 => say(if op == 0 { "locked" } else { "unlocked" }),
                _ => {}
            }
        }
    }
}

/// 入力メソッドになる: つかんだキーと修飾キーを、そのまま戻す。draft (wl_compositor と wl_shm) なら、いくつかのキーで下書きを出す
fn input_method(p: &mut Probe, seat: u32, draft: Option<(u32, u32)>) -> ! {
    let (im, grab, vk) = (p.id(), p.id(), p.id());
    p.conn.send(p.g["zwp_input_method_manager_v2"], 0, &[Arg::O(seat), Arg::O(im)]);
    p.conn.send(im, 5, &[Arg::O(grab)]);
    p.conn.send(p.g["zwp_virtual_keyboard_manager_v1"], 0, &[Arg::O(seat), Arg::O(vk)]);
    let popup = draft.map(|(comp, shm)| {
        let (w, h) = (120, 60);
        let (surface, role, pool, b) = (p.id(), p.id(), p.id(), p.id());
        let (fd, mem) = wl::shm((w * h * 4) as usize).expect("shm");
        unsafe { std::slice::from_raw_parts_mut(mem as *mut u32, (w * h) as usize) }.fill(0xff00ff);
        p.conn.send(comp, 0, &[Arg::O(surface)]);
        p.conn.send(im, 4, &[Arg::O(role), Arg::O(surface)]);
        p.conn.send(shm, 0, &[Arg::O(pool), Arg::Fd(fd), Arg::I(w * h * 4)]);
        p.conn.send(pool, 0, &[Arg::O(b), Arg::I(0), Arg::I(w), Arg::I(h), Arg::I(w * 4), Arg::U(1)]);
        (surface, b)
    });
    let long = "ながいしたがき".repeat(40);
    loop {
        p.wait();
        while let Some(mut m) = p.conn.next() {
            // zwp_input_method_keyboard_grab_v2: keymap (0)、key (1)、modifiers (2)
            match (m.id == grab, m.op) {
                (true, 1) => {
                    let (_, time, key, state) = (m.uint(), m.uint(), m.uint(), m.uint());
                    say(&format!("key {} {}", key, state));
                    // evdev の番号: n 49、m 50、space 57、enter 28。(下書き, 注目のところ, 候補の窓)
                    let step = match key {
                        49 => Some(("にほんごを", 15, 15, false)),
                        50 => Some((long.as_str(), long.len() as i32, long.len() as i32, false)),
                        57 => Some(("日本語を", 0, 9, true)),
                        28 => Some(("", 0, 0, false)),
                        _ => None,
                    };
                    let (Some((text, b, e, list)), Some((surface, buf))) = (step, popup) else {
                        p.conn.send(vk, 1, &[Arg::U(time), Arg::U(key), Arg::U(state)]);
                        continue;
                    };
                    if state == 0 {
                        continue;
                    }
                    if key == 28 {
                        p.conn.send(im, 0, &[Arg::S("日本語を")]);
                    }
                    p.conn.send(im, 1, &[Arg::S(text), Arg::I(b), Arg::I(e)]);
                    p.conn.send(im, 3, &[Arg::U(0)]);
                    p.conn.send(surface, 1, &[Arg::O(if list { buf } else { 0 }), Arg::I(0), Arg::I(0)]);
                    p.conn.send(surface, 9, &[Arg::I(0), Arg::I(0), Arg::I(120), Arg::I(60)]);
                    p.conn.send(surface, 6, &[]);
                }
                (true, 2) => {
                    m.uint();
                    let v = [m.uint(), m.uint(), m.uint(), m.uint()].map(Arg::U);
                    p.conn.send(vk, 2, &v);
                }
                _ => {}
            }
        }
    }
}

/// つぎの絵の字を伝える (はじめの字は、太字のように 2 度: aiwm は 1 つに数える)
fn tell(p: &mut Probe, teller: u32, surface: u32, pushed: bool) {
    p.conn.send(teller, 1, &[Arg::O(surface)]);
    let first = (40, 60, if pushed { "おした" } else { "おす" });
    for (y, w, t) in [first, first, (100, 80, "なまえ"), (140, 80, "なまえ")] {
        p.conn.send(teller, 2, &[Arg::O(surface), Arg::I(20), Arg::I(y), Arg::I(w), Arg::I(20), Arg::S(t)]);
    }
}

/// 同じ絵をもう一度 commit する (frame コールバックもたのむ)
fn draw(p: &mut Probe, surface: u32, buf: Option<(u32, i32, i32, *mut u8)>, frame: &mut u32, again: bool) {
    let Some((b, w, h, _)) = buf else { return };
    p.conn.send(surface, 1, &[Arg::O(b), Arg::I(0), Arg::I(0)]);
    p.conn.send(surface, 9, &[Arg::I(0), Arg::I(0), Arg::I(w), Arg::I(h)]);
    if again {
        *frame = p.id();
        p.conn.send(surface, 3, &[Arg::O(*frame)]);
    }
    p.conn.send(surface, 6, &[]);
}

/// 画面を録る口を使ってみる
fn shot(p: &mut Probe, args: &[String]) -> ! {
    let want = args.get(1).map_or("", |s| s.as_str());
    let count: u32 = args.get(3).and_then(|n| n.parse().ok()).unwrap_or(1);
    let hold = args.iter().any(|a| a == "hold");
    let (reg, sync) = (p.id(), p.id());
    p.conn.send(1, 1, &[Arg::O(reg)]);
    p.conn.send(1, 0, &[Arg::O(sync)]);
    let (mut outs, mut manager, mut cap) = (HashMap::new(), 0, 0);
    let (mut size, mut mem, mut seen) = ((0usize, 0usize), std::ptr::null::<u8>(), 0);
    loop {
        p.wait();
        while let Some(mut m) = p.conn.next() {
            match (m.id, m.op) {
                (i, 0) if i == reg => {
                    let (name, iface, _) = (m.uint(), m.string(), m.uint());
                    if iface == "wl_output" || iface == "ai_capture_manager_v1" {
                        let id = p.id();
                        let ver = if iface == "wl_output" { 4 } else { 1 };
                        p.conn.send(reg, 0, &[Arg::U(name), Arg::S(&iface), Arg::U(ver), Arg::O(id)]);
                        if ver == 1 {
                            manager = id;
                        } else {
                            outs.insert(id, String::new());
                        }
                    }
                }
                (i, 0) if i == sync => {
                    // bind したものの答えまで
                    let id = p.id();
                    p.conn.send(1, 0, &[Arg::O(id)]);
                    cap = id;
                }
                (i, 4) if outs.contains_key(&i) => drop(outs.insert(i, m.string())),
                (i, 0) if i == cap && mem.is_null() && size.0 == 0 => {
                    let Some(out) = outs.iter().find(|o| want == "-" || o.1 == want).map(|o| *o.0) else {
                        say(&format!("no output {} in {:?}", want, outs.values()));
                        std::process::exit(1)
                    };
                    cap = p.id();
                    p.conn.send(manager, 1, &[Arg::O(cap), Arg::O(out)]);
                    size = (1, 0);
                }
                (i, 0) if i == cap => {
                    size = (m.uint() as usize, m.uint() as usize);
                    let (hz, slots) = (m.uint(), m.uint() as usize);
                    let len = (size.0 * size.1 * slots + 170) * 4;
                    let fd = p.conn.take_fd().unwrap();
                    mem = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, fd, 0) } as *const u8;
                    say(&format!("start {}x{} {} mHz {} slots", size.0, size.1, hz, slots));
                }
                (i, 1) if i == cap => {
                    let v: Vec<u32> = (0..8).map(|_| m.uint()).collect();
                    say(&format!("buffer {} {}x{} {} modifier {:x}{:08x} fd {}", v[0], v[1], v[2], String::from_utf8_lossy(&v[3].to_le_bytes()), v[4], v[5], p.conn.take_fd().is_some()));
                }
                (i, 2) if i == cap => {
                    let v: Vec<i32> = (0..14).map(|_| m.int()).collect();
                    say(&format!("frame {} slot {} new {} buffer {} src {:?} dst {:?} cursor {:?}", v[0], v[3], v[4], v[5], &v[6..8], &v[8..12], &v[12..]));
                    seen += 1;
                    if seen == count {
                        let n = size.0 * size.1 * 4;
                        let px = unsafe { std::slice::from_raw_parts(mem.add(n * v[3] as usize), n) };
                        std::fs::write(&args[2], px).unwrap();
                        std::process::exit(0);
                    }
                    if hold {
                        let _ = p.conn.flush();
                        std::thread::sleep(std::time::Duration::from_secs(1));
                    }
                    p.conn.send(cap, 1, &[Arg::U(v[0] as u32)]);
                }
                (i, 3) if i == cap => say(&format!("gone {}", m.uint())),
                (1, 0) => say(&format!("error {} {} {}", m.uint(), m.uint(), m.string())),
                _ => {}
            }
        }
    }
}
