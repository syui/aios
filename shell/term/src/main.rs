// aish-term: 画面に開いている aiterm の窓を、外から使う (端末なしの tools だけ。aish --mcp で AI が使う)
//   term  窓を開く、コマンドを打って終わるまで待つ、キーを送る、出るのを待つ。答えは、コマンドの出力か、見えている画面の字
// aiterm の入口 ($XDG_RUNTIME_DIR/aiterm.NAME。desktop/src/lib/ask.rs) と話すので、前に出ていない窓にも届き、
// 画面を撮らなくてよい。中が aish でも vim でも同じ。部屋 (aibox) の中からは、外の窓は見えない
use aish_plugin::Ty::*;
use aish_plugin::{Arg, Spec, Tool, Value, aiterm, arg, error, json, s};
use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const TERM: &[Arg] = &[
    arg("window", Str, "窓の名前 (開いたときのもの。なければ番号) か、窓の題。1 つだけか、前に使った窓でよければ、いらない (cmd は、なければ run という窓を開いて、そこで)"),
    arg("open", Str, "この名前で新しい窓を開いてから (a-z 0-9 - _)。ツール room で言った部屋 (なければ、aibox use で選んである部屋) の、いまのディレクトリで"),
    arg("room", Str, "open の窓を、この aibox の部屋の中に (outside なら外)。つぎからのツールも、その部屋に"),
    arg("size", Str, "open の窓の桁と行 (既定 120x36)"),
    arg("place", Str, "open の窓を浮かせて、画面のどこに: left right top bottom center か、2 つをつないで top-right など。なければ、ほかの窓とならべる"),
    arg("font", Int, "字の大きさ (画素。既定 16、8〜96)。0 なら、もとに戻す。配信などで小さく見えるときは 24〜32 に。窓はそのままで、桁と行がへる (open といっしょなら、窓が size に合う)"),
    arg("cmd", Str, "プロンプトで、このコマンドを打って動かし、終わるまで待つ。答えはその出力 (out) と status だけ。何行でもよい。vim など画面をまるごと使うものは、起きたところで画面を返す。窓が vim などでふさがっていたら、run という窓で"),
    arg("keys", Str, "打つもの。そのままの字と、<CR> <Esc> <Tab> <BS> <C-c> <M-x> <Up> <PageDown> など (ls -la<CR>)。< そのものは <lt>"),
    arg("pace", Int, "1 文字に何 ms かけて打つか (30 くらい。人が画面を見ているとき)。なければ一度に"),
    arg("wait", Str, "この字が新しく出るまで待つ (打った行そのものには当たらない)。出なければ ok: false (打ったコマンドがしくじって終われば、待たずに。status も)"),
    arg("back", Int, "画面の前の行も、いくつ"),
    arg("timeout_ms", Int, "cmd と wait の長さ (既定 cmd は 30000、wait は 10000。50000 まで)。過ぎた cmd は running: true。これだけ渡すと、つづきを待つ"),
];

/// 打って見せるのに使うのはここまで (1 文字の ms を短くする)
const SHOW: u64 = 8000;
/// wait がないとき: 画面がこれだけ変わらなければ、落ちついた。見るのは SETTLE まで
const STILL: Duration = Duration::from_millis(250);
const SETTLE: Duration = Duration::from_secs(2);
/// wait で、新しく出たかをくらべるときにさかのぼる行
const BACK: usize = 500;
/// さいごに打つか開くかした窓。窓がいくつもあって window がないときに使う
static LAST: Mutex<String> = Mutex::new(String::new());
/// 開いた窓の部屋
static ROOMS: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Mutex::default);
/// 答えに入れる出力は、この長さまで (頭と終わり)
const OUT: usize = 6000;

fn main() {
    let spec = Spec {
        name: "term",
        hooks: &[],
        keys: &[],
        tools: &[Tool {
            name: "term",
            desc: "画面に開いている aiterm の窓を使う: open で開く、cmd でコマンドを動かして終わるまで待つ ({status, ms, out})、keys を打つ、wait の字が出るまで待つ。何もなければ見るだけ。cmd のほかの答えは {line, col (カーソル), fullscreen? (vim など), shell? (prompt more running), text (見えている画面。同じ行の続きは 1 行に (xN) と)}。窓がいくつもあって window がなければ、その一覧。長い文を vim に書くなら、ツール vim で",
            args: TERM,
            ro: false,
        }],
    };
    aish_plugin::run(spec, |ev, v| match ev {
        "tool" if s(v, "name") == "term" => term(v).unwrap_or_else(error),
        "tool" => error(format!("{}: no such tool", s(v, "name"))),
        _ => json!({}),
    });
}

/// aiterm の答え
#[derive(PartialEq, Clone)]
struct Screen {
    cols: usize,
    rows: usize,
    cursor: (usize, usize),
    /// focused appcursor fullscreen ended と、印を出すシェルなら prompt more running、ran=N status=N
    flags: Vec<String>,
    title: String,
    text: String,
}

impl Screen {
    fn is(&self, flag: &str) -> bool {
        self.flags.iter().any(|f| f == flag)
    }

    /// ran=N や status=N、font=N の N
    fn number(&self, key: &str) -> Option<i64> {
        self.flags.iter().find_map(|f| f.strip_prefix(key)?.strip_prefix('=')?.parse().ok())
    }

    fn parse(t: &str) -> Option<Screen> {
        let mut p = t.splitn(3, '\n');
        let mut head = p.next()?.split(' ');
        let mut n = || head.next()?.parse().ok();
        let (cols, rows, x, y) = (n()?, n()?, n()?, n()?);
        Some(Screen { cols, rows, cursor: (x, y), flags: head.map(String::from).collect(), title: p.next()?.into(), text: p.next()?.into() })
    }

    /// カーソルのある行 (text は、さかのぼった行から始まる)
    fn row(&self) -> &str {
        let n = self.text.split('\n').count();
        self.text.split('\n').nth((n + self.cursor.1).saturating_sub(self.rows)).unwrap_or("")
    }

    fn json(&self, name: &str) -> Value {
        let mut r = json!({ "window": name });
        for f in ["fullscreen", "ended"] {
            if self.is(f) {
                r[f] = json!(true);
            }
        }
        // vim などの中では、シェルは待っているだけ
        if let Some(f) = ["prompt", "more", "running"].into_iter().find(|f| self.is(f) && !self.is("fullscreen")) {
            r["shell"] = json!(f);
        }
        r
    }

    /// 窓がいくつもあるときの、一覧の 1 つ
    fn listed(&self, name: &str) -> Value {
        let mut r = self.json(name);
        (r["title"], r["cols"], r["rows"]) = (json!(self.title), json!(self.cols), json!(self.rows));
        if let Some(px) = self.number("font") {
            r["font"] = json!(px);
        }
        if self.is("focused") {
            r["focused"] = json!(true);
        }
        r
    }
}

/// 窓に 1 つ頼む
fn ask(name: &str, head: &str, body: &[u8]) -> std::io::Result<Screen> {
    Screen::parse(&aiterm::ask(name, head, body)?).ok_or_else(|| std::io::Error::other("not an answer of aiterm"))
}

/// 開いている窓 (名前の順)。閉じた窓が残したファイルは、答えないので入らない
fn windows() -> Result<Vec<(String, Screen)>, String> {
    let mut all = vec![];
    for e in std::fs::read_dir(aiterm::dir()).into_iter().flatten().flatten() {
        let Some(name) = e.file_name().to_str().and_then(|n| n.strip_prefix("aiterm.")).map(String::from) else { continue };
        match ask(&name, "see", b"") {
            Ok(w) => all.push((name, w)),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && is_mine(&name) => return Err("aiterm refuses programs in a sandbox: run aish --mcp outside aibox".into()),
            Err(_) => {}
        }
    }
    all.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(all)
}

/// 自分の窓か (ほかのユーザーのものは、つなげないのがあたりまえ)
fn is_mine(name: &str) -> bool {
    let uid = |p: std::path::PathBuf| std::fs::metadata(p).ok().map(|m| m.uid());
    uid(aiterm::dir().join(format!("aiterm.{}", name))) == uid("/proc/self".into())
}

fn term(v: &Value) -> Result<Value, String> {
    let a = &v["args"];
    let keys = keys(s(a, "keys"))?;
    // 見るだけか (timeout_ms だけなら、つづきを待つ)
    let idle = keys.is_empty() && ["wait", "cmd"].iter().all(|k| s(a, k).is_empty()) && !a["timeout_ms"].is_u64() && a["font"].is_null();
    let font = match &a["font"] {
        Value::Null => None,
        px => Some(px.as_u64().and_then(|px| u32::try_from(px).ok()).filter(|px| *px == 0 || (8..=96).contains(px)).ok_or("font: 8 to 96, or 0 (as it was)")?),
    };
    let name = match s(a, "open") {
        "" if !s(a, "room").is_empty() => return Err("room goes with open".into()),
        "" => {
            let all = windows()?;
            let want = s(a, "window");
            let hit: Vec<&str> = match all.iter().find(|w| w.0 == want) {
                Some(w) => vec![&w.0],
                None => all.iter().filter(|w| want.is_empty() || w.1.title == want).map(|w| w.0.as_str()).collect(),
            };
            let last = LAST.lock().unwrap().clone();
            let room = aiterm::room("", s(v, "room"))?;
            // ツール room で部屋が言ってあれば、その部屋の窓だけ
            let fits = |n: &str| s(v, "room").is_empty() || ROOMS.lock().unwrap().get(n) == Some(&room);
            match hit[..] {
                // コマンドを、どこでとも言わずに: 前の窓か、ただ 1 つの窓か、なければ run
                _ if want.is_empty() && !s(a, "cmd").is_empty() => match hit.iter().find(|n| **n == last || hit.len() == 1).filter(|n| fits(n)) {
                    Some(n) => n.to_string(),
                    None => spare(&room, v)?,
                },
                [one] => one.to_string(),
                _ if want.is_empty() && !idle && hit.contains(&last.as_str()) => last,
                [] if all.is_empty() => return Err("no aiterm window here: open one with open: NAME (in a sandbox, aibox, the windows outside cannot be seen)".into()),
                // どれかを決めずに打ったら、しくじり。見るだけなら、一覧が答え
                _ if want.is_empty() && idle => return Ok(json!({ "windows": all.iter().map(|w| w.1.listed(&w.0)).collect::<Vec<_>>() })),
                _ => return Err(format!("give window: {}", all.iter().map(|w| format!("{} ({})", w.0, w.1.title)).collect::<Vec<_>>().join(", "))),
            }
        }
        new => {
            let room = aiterm::room(s(a, "room"), s(v, "room"))?;
            open(new, s(a, "size"), s(a, "place"), font.unwrap_or(0), &room, at(v, &room))?
        }
    };
    // 見ただけの窓は覚えない (一覧を見たあとに、知らない窓へ打たない)
    if !idle || !s(a, "open").is_empty() {
        name.clone_into(&mut LAST.lock().unwrap());
    }
    let sized = font.map(|px| if s(a, "open").is_empty() { aiterm::font(&name, px).map(drop) } else { Ok(()) }).transpose()?.is_some();
    let fail = |e: std::io::Error| format!("window {}: {}", name, e);
    let see = |back: usize| ask(&name, &format!("see {}", back), b"").map_err(fail);
    let want = s(a, "wait");
    if !s(a, "cmd").is_empty() {
        return run(&name, s(a, "cmd"), v);
    }
    let now = see(BACK)?;
    if now.is("running") && !now.is("fullscreen") && keys.is_empty() && want.is_empty() && a["timeout_ms"].is_u64() {
        return finish(&name, now.number("ran").unwrap_or(0), Instant::now(), limit(a, 30_000));
    }
    let before = now.number("ran").filter(|_| !keys.is_empty()).or(Some(i64::MAX));
    // 打つ。wait があるときは、おわりの Enter のまえの画面を覚える (打った行を、出たものとまちがえない)
    let pace = Duration::from_millis(a["pace"].as_u64().unwrap_or(0).min(SHOW / keys.len().max(1) as u64));
    let send = |k: &[Key]| -> Result<(), String> {
        let app = now.is("appcursor");
        if pace.is_zero() {
            return if k.is_empty() { Ok(()) } else { ask(&name, "send", &k.iter().flat_map(|k| k.bytes(app)).collect::<Vec<_>>()).map(drop).map_err(fail) };
        }
        for k in k {
            ask(&name, "send", &k.bytes(app)).map_err(fail)?;
            std::thread::sleep(pace);
        }
        Ok(())
    };
    let (mut ok, mut status) = (None, None);
    let mut work = || {
        if want.is_empty() {
            send(&keys)?;
            return settle(&see);
        }
        let enter = keys.len() - matches!(keys.last(), Some(Key::Text('\r'))) as usize;
        send(&keys[..enter])?;
        let was = if keys.is_empty() { None } else { Some(settle(&see)?) };
        send(&keys[enter..])?;
        let limit = limit(a, 10_000);
        let t0 = Instant::now();
        loop {
            let now = see(BACK)?;
            let yes = appeared(was.as_ref(), &now.text, want);
            // 打ったコマンドが、しくじって終わった
            let failed = |w: &Screen| w.is("prompt") && w.number("ran") > before && w.number("status").is_some_and(|n| n != 0);
            if !yes && failed(&now) {
                let now = settle(&see)?;
                let yes = appeared(was.as_ref(), &now.text, want);
                if yes || failed(&now) {
                    (ok, status) = (Some(yes), now.number("status").filter(|_| !yes));
                    return Ok(now);
                }
            }
            if yes || now.is("ended") || t0.elapsed() > limit {
                ok = Some(yes);
                return if yes { settle(&see) } else { Ok(now) };
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let last = match work() {
        Ok(w) => w,
        // 打ったもの (exit など) で、窓が閉じた
        Err(_) if !keys.is_empty() && ask(&name, "see", b"").is_err() => return Ok(json!({ "window": name, "closed": true })),
        Err(e) => return Err(e),
    };
    let mut r = last.json(&name);
    if let Some(ok) = ok {
        r["ok"] = json!(ok);
    }
    if let Some(n) = status {
        r["status"] = json!(n);
    }
    (r["line"], r["col"]) = (json!(last.cursor.1 + 1), json!(last.cursor.0 + 1));
    if sized {
        // 入らなければ、頼んだものより小さい
        (r["font"], r["cols"], r["rows"]) = (json!(last.number("font")), json!(last.cols), json!(last.rows));
    }
    let rows: Vec<&str> = last.text.split('\n').collect();
    let first = rows.len().saturating_sub(last.rows + a["back"].as_u64().unwrap_or(0) as usize);
    r["text"] = json!(squeeze(&rows[first..]));
    Ok(r)
}

/// room の窓を、どこで開くか: ツールのいまの場所 (ev の pwd) が、その部屋のものなら、そこ
fn at<'a>(v: &'a Value, room: &str) -> &'a str {
    let here = Some(s(v, "room")).filter(|r| *r != "outside").unwrap_or("");
    if here == room { s(v, "pwd") } else { "" }
}

/// コマンドを打てる、この部屋の窓: run、run-2、... の、空いているもの。なければ開く
fn spare(room: &str, v: &Value) -> Result<String, String> {
    let ours = |n: &str| ROOMS.lock().unwrap().get(n).is_some_and(|r| r == room);
    let free = windows()?.into_iter().find(|(n, w)| (n == "run" || n.starts_with("run-")) && w.is("prompt") && ours(n));
    let to = match free {
        Some((n, _)) => n,
        None => open(&aiterm::free("run"), "", "", 0, room, at(v, room))?,
    };
    to.clone_into(&mut LAST.lock().unwrap());
    Ok(to)
}

fn limit(a: &Value, default: u64) -> Duration {
    Duration::from_millis(a["timeout_ms"].as_u64().unwrap_or(default).min(50_000))
}

/// プロンプトでコマンドを打って、終わるまで待つ。終わりは、シェルの印 (OSC 133) で
fn run(name: &str, cmd: &str, v: &Value) -> Result<Value, String> {
    let a = &v["args"];
    let fail = |e: std::io::Error| format!("window {}: {}", name, e);
    let t0 = Instant::now();
    // 開いたばかりなら、プロンプトが出るまで少し待つ。前のものが終わるところ (:q のあとの vim など) なら、それも
    let now = loop {
        let now = ask(name, "see 0", b"").map_err(fail)?;
        let busy = now.is("fullscreen") || now.is("running");
        if !busy && (now.is("prompt") || now.is("more")) || t0.elapsed() > Duration::from_millis(if busy { 1000 } else { 3000 }) {
            break now;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if now.is("fullscreen") {
        // となりの窓で
        let room = ROOMS.lock().unwrap().get(name).cloned();
        let room = room.map_or_else(|| aiterm::room("", s(v, "room")), Ok)?;
        return run(&spare(&room, v)?, cmd, v);
    }
    if now.is("running") {
        return Err(format!("window {} is busy (a command is running): wait with timeout_ms alone, stop it with keys <C-c>, or open another window", name));
    }
    let Some(ran) = now.number("ran").filter(|_| now.is("prompt") || now.is("more")) else {
        return Err("the shell in this window does not tell when a command ends (only aish does): use keys and wait".into());
    };
    let cmd = cmd.trim_end_matches('\n');
    if cmd.contains(|c: char| c.is_control() && !matches!(c, '\n' | '\t')) {
        return Err("cmd: no control characters (use keys)".into());
    }
    // 打ちかけのものは捨てる。何行もあるものは、貼りつけとして送る (Enter まで動かない)
    ask(name, "send", if now.is("more") { b"\x03" } else { b"\x05\x15" }).map_err(fail)?;
    if cmd.contains('\n') {
        ask(name, "send", format!("\x1b[200~{}\x1b[201~", cmd).as_bytes()).map_err(fail)?;
    } else {
        let pace = Duration::from_millis(a["pace"].as_u64().unwrap_or(0).min(SHOW / cmd.len().max(1) as u64));
        if pace.is_zero() {
            ask(name, "send", cmd.as_bytes()).map_err(fail)?;
        } else {
            for c in cmd.chars() {
                ask(name, "send", c.to_string().as_bytes()).map_err(fail)?;
                std::thread::sleep(pace);
            }
        }
    }
    ask(name, "send", b"\r").map_err(fail)?;
    finish(name, ran, Instant::now(), limit(a, 30_000))
}

/// 終わったコマンドの数が ran をこえるまで待って、さいごのコマンドの答え
fn finish(name: &str, ran: i64, t0: Instant, limit: Duration) -> Result<Value, String> {
    let mut full = None;
    loop {
        // 打ったもの (exit など) で、窓が閉じた
        let Ok(now) = ask(name, "last", b"") else { return Ok(json!({ "window": name, "closed": true })) };
        let ms = t0.elapsed().as_millis() as u64;
        let out = || cut(now.text.trim_end_matches('\n'));
        if now.number("ran").is_some_and(|n| n > ran) && !now.is("fullscreen") {
            return Ok(json!({ "window": name, "status": now.number("status"), "ms": ms, "out": out() }));
        }
        if now.is("ended") {
            return Ok(json!({ "window": name, "ended": true, "ms": ms, "out": out() }));
        }
        if now.is("more") && ms > 200 {
            let _ = ask(name, "send", b"\x03");
            return Err("the command is not complete (an open quote, if without fi ...), and did not run".into());
        }
        // 画面をまるごと使うものが起きて、描きおわった
        if now.is("fullscreen") {
            let w = ask(name, "see 0", b"").map_err(|e| format!("window {}: {}", name, e))?;
            if full.replace(w.clone()).is_some_and(|f| f == w) {
                let mut r = w.json(name);
                r["text"] = json!(squeeze(&w.text.split('\n').collect::<Vec<_>>()));
                return Ok(r);
            }
            std::thread::sleep(Duration::from_millis(150));
            continue;
        }
        if t0.elapsed() > limit {
            return Ok(json!({ "window": name, "running": true, "ms": ms, "out": out() }));
        }
        std::thread::sleep(Duration::from_millis(if ms < 500 { 15 } else { 50 }));
    }
}

/// 長い出力は、頭と終わりだけ
fn cut(t: &str) -> String {
    if t.len() <= OUT {
        return t.into();
    }
    let head = t.char_indices().map(|(i, _)| i).take_while(|i| *i <= OUT / 3).last().unwrap_or(0);
    let head = t[..head].rfind('\n').unwrap_or(head);
    let tail = t.char_indices().map(|(i, _)| i).find(|i| *i >= t.len() - OUT * 2 / 3).unwrap_or(t.len());
    let tail = t[tail..].find('\n').map_or(tail, |i| tail + i + 1);
    format!("{}\n... ({} lines cut) ...\n{}", &t[..head], t[head..tail].matches('\n').count().saturating_sub(1), &t[tail..])
}

/// 画面の行を 1 つに。同じ行が 3 つ以上続けば (vim の ~ や空の行) 1 行に (xN) と。終わりの空の行は落とす
fn squeeze(rows: &[&str]) -> String {
    let end = rows.iter().rposition(|r| !r.is_empty()).map_or(0, |i| i + 1);
    let mut out: Vec<String> = vec![];
    let mut i = 0;
    while i < end {
        let n = rows[i..end].iter().take_while(|r| **r == rows[i]).count();
        if n > 2 {
            out.push(format!("{} (x{})", rows[i], n).trim_start().into());
        } else {
            out.extend(rows[i..i + n].iter().map(|r| r.to_string()));
        }
        i += n;
    }
    out.join("\n")
}

/// 画面が変わらなくなるまで見る (長くても SETTLE)
fn settle(see: &impl Fn(usize) -> Result<Screen, String>) -> Result<Screen, String> {
    let t0 = Instant::now();
    let (mut was, mut since) = (see(BACK)?, Instant::now());
    while since.elapsed() < STILL && t0.elapsed() < SETTLE {
        std::thread::sleep(Duration::from_millis(30));
        let now = see(BACK)?;
        if now != was {
            (was, since) = (now, Instant::now());
        }
    }
    Ok(was)
}

/// want のある行が、was (打って、Enter のまえの画面) になかったか、増えたか
fn appeared(was: Option<&Screen>, now: &str, want: &str) -> bool {
    let mut old: Vec<&str> = match was {
        // 打った行がもうなければ (clear など)、それより前のものもない
        Some(w) if w.is("fullscreen") || now.split('\n').any(|l| l == w.row()) => w.text.split('\n').filter(|l| l.contains(want)).collect(),
        _ => vec![],
    };
    now.split('\n').filter(|l| l.contains(want)).any(|l| match old.iter().position(|o| *o == l) {
        Some(i) => {
            old.remove(i);
            false
        }
        None => true,
    })
}

/// 新しい窓を開いて、シェルが何か出すまで待つ
fn open(name: &str, size: &str, place: &str, font: u32, room: &str, at: &str) -> Result<String, String> {
    let size = if size.is_empty() { "120x36" } else { size };
    let number = |n: &str| n.parse::<u16>().is_ok();
    if !size.split_once('x').is_some_and(|(w, h)| number(w) && number(h)) {
        return Err("size: 120x36".into());
    }
    if !place.split('-').all(|w| ["", "left", "right", "top", "bottom", "center"].contains(&w)) {
        return Err("place: left, right, top, bottom, center or two of them (top-right)".into());
    }
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
        return Err("open: a name of a-z, 0-9, - and _".into());
    }
    if ask(name, "see", b"").is_ok() {
        return Err(format!("window {} is already open: give window, not open", name));
    }
    // ない部屋なら、aibox がわけを言って終わり、aiterm がその窓を残す (ended: true と、その字が答えになる)
    aiterm::open(name, size, place, font, room, at, "").map_err(|e| e.to_string())?;
    ROOMS.lock().unwrap().insert(name.into(), room.into());
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(8) {
        if ask(name, "see", b"").is_ok_and(|w| !w.text.trim().is_empty()) {
            return Ok(name.to_string());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err("aiterm did not open: is aiwm running, and is aiterm new enough (sudo ap -Syu)?".into())
}

#[derive(Debug, PartialEq)]
enum Key {
    Text(char),
    Ctrl(char),
    /// Alt を押しながら
    Meta(char),
    /// 矢印など: ESC [ のあと
    Seq(&'static str),
}

impl Key {
    /// aiterm が送るものと同じ (app: カーソルのキーの、もう 1 つの形。vim などが頼む)
    fn bytes(&self, app: bool) -> Vec<u8> {
        match self {
            Key::Text(c) => c.to_string().into(),
            Key::Ctrl(c) => vec![*c as u8 & 0x1f],
            Key::Meta(c) => format!("\x1b{}", c).into(),
            Key::Seq(q) if app && matches!(*q, "A" | "B" | "C" | "D") => format!("\x1bO{}", q).into(),
            Key::Seq(q) => format!("\x1b[{}", q).into(),
        }
    }
}

/// "ls<CR>" をキーの並びに。知らない <...> は、そのままの字
fn keys(t: &str) -> Result<Vec<Key>, String> {
    let mut out = vec![];
    let mut rest = t;
    while let Some(c) = rest.chars().next() {
        if let Some((k, n)) = (c == '<').then(|| named(rest)).flatten() {
            out.push(k);
            rest = &rest[n..];
            continue;
        }
        out.push(match c {
            '\n' => Key::Text('\r'),
            '\t' => Key::Text('\t'),
            c if c.is_control() => return Err(format!("keys: write {:?} as <Esc>, <C-x> and so on", c)),
            c => Key::Text(c),
        });
        rest = &rest[c.len_utf8()..];
    }
    Ok(out)
}

/// 頭の <NAME> と、その長さ
fn named(t: &str) -> Option<(Key, usize)> {
    let name = &t[1..t.find('>')?];
    let one = |p: &str| name.get(..2).filter(|h| h.eq_ignore_ascii_case(p)).and_then(|_| name[2..].parse::<char>().ok());
    let key = match name.to_ascii_lowercase().as_str() {
        "cr" | "enter" | "return" => Key::Text('\r'),
        "esc" => Key::Text('\x1b'),
        "tab" => Key::Text('\t'),
        "s-tab" => Key::Seq("Z"),
        "bs" => Key::Text('\x7f'),
        "space" => Key::Text(' '),
        "lt" => Key::Text('<'),
        "up" => Key::Seq("A"),
        "down" => Key::Seq("B"),
        "right" => Key::Seq("C"),
        "left" => Key::Seq("D"),
        "home" => Key::Seq("H"),
        "end" => Key::Seq("F"),
        "insert" => Key::Seq("2~"),
        "del" => Key::Seq("3~"),
        "pageup" => Key::Seq("5~"),
        "pagedown" => Key::Seq("6~"),
        _ => match (one("c-"), one("m-").or(one("a-"))) {
            (Some(c), _) if matches!(c, 'a'..='z' | 'A'..='Z' | '@' | '['..='_') => Key::Ctrl(c),
            (_, Some(c)) => Key::Meta(c),
            _ => return None,
        },
    };
    Some((key, name.len() + 2))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(t: &str, app: bool) -> Vec<u8> {
        keys(t).unwrap().iter().flat_map(|k| k.bytes(app)).collect()
    }

    #[test]
    fn typing() {
        assert_eq!(bytes("ls -la<CR>", false), b"ls -la\r");
        assert_eq!(bytes("a\nb<Esc><C-c><c-D><M-f>", false), b"a\rb\x1b\x03\x04\x1bf");
        assert_eq!(bytes("<Up><s-tab><PageDown>", false), b"\x1b[A\x1b[Z\x1b[6~");
        assert_eq!(bytes("<Up><Home>", true), b"\x1bOA\x1b[H");
        // キーの名前でなければ、そのまま
        assert_eq!(bytes("cat <in >out; a < b; <lt>CR> <C-日> <日", false), "cat <in >out; a < b; <CR> <C-日> <日".as_bytes());
        assert!(keys("\x1b[A").is_err());
    }

    #[test]
    fn answers() {
        let w = Screen::parse("80 24 3 1 focused fullscreen\na b\n$ ls\n\nx").unwrap();
        assert_eq!((w.cols, w.rows, w.cursor, w.title.as_str(), w.text.as_str()), (80, 24, (3, 1), "a b", "$ ls\n\nx"));
        assert!(w.is("focused") && w.is("fullscreen") && !w.is("ended"));
        assert!(Screen::parse("hello\n\n").is_none());
    }

    #[test]
    fn marks() {
        let w = Screen::parse("80 24 3 1 focused running ran=12 status=-1\n\nx").unwrap();
        assert_eq!((w.number("ran"), w.number("status"), w.number("run")), (Some(12), Some(-1), None));
        assert_eq!(w.json("a"), json!({ "window": "a", "shell": "running" }));
        let vim = Screen::parse("80 24 3 1 fullscreen running ran=12 status=0\n\nx").unwrap();
        assert_eq!(vim.json("a"), json!({ "window": "a", "fullscreen": true }));
    }

    #[test]
    fn shorter() {
        assert_eq!(squeeze(&["a", "", "", "b", "~", "~", "~", "~", "~", "c", "", ""]), "a\n\n\nb\n~ (x5)\nc");
        assert_eq!(squeeze(&["a", "", "", "", "", "", "b"]), "a\n(x5)\nb");
        assert_eq!(squeeze(&["", ""]), "");
        let long = (1..=3000).map(|n| format!("行 {}", n)).collect::<Vec<_>>().join("\n");
        let c = cut(&long);
        assert!(c.len() < OUT + 100 && c.starts_with("行 1\n") && c.ends_with("行 3000") && c.contains("lines cut"), "{}", c);
        assert_eq!(cut("x"), "x");
    }

    #[test]
    fn waiting() {
        let screen = |t: &str| Screen::parse(&format!("80 3 0 {} \n\n{}", t.split('\n').count() - 1, t)).unwrap();
        let typed = screen("$ make; echo DONE\n\n");
        let typed = Screen { cursor: (0, 0), ..typed };
        assert_eq!(typed.row(), "$ make; echo DONE");
        let was = Some(&typed);
        assert!(!appeared(was, "$ make; echo DONE\ncc a.c", "DONE"));
        assert!(appeared(was, "$ make; echo DONE\ncc a.c\nDONE", "DONE"));
        // 前のときに出たものは数えない。同じものがもう 1 つ出れば、出た
        let again = screen("DONE\n$ old\n$ x; echo DONE");
        assert!(!appeared(Some(&again), "DONE\n$ old\n$ x; echo DONE", "DONE"));
        assert!(appeared(Some(&again), "DONE\n$ old\n$ x; echo DONE\nDONE", "DONE"));
        // clear で、打った行も前のものもなくなって、同じものが出た
        assert!(appeared(Some(&again), "DONE\n$", "DONE"));
        assert!(appeared(None, "DONE", "DONE") && !appeared(None, "", "DONE"));
    }
}
