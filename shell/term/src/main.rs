// aish-term: 画面に開いている aiterm の窓を、外から使う (端末なしの tools だけ。aish --mcp で AI が使う)
//   term  窓を開く、キーを送る、出るのを待つ。答えはいつも、いま見えている画面の字
// aiterm の入口 ($XDG_RUNTIME_DIR/aiterm.NAME。desktop/src/lib/door.rs) と話すので、前に出ていない窓にも届き、
// 画面を撮らなくてよい。中が aish でも vim でも同じ。部屋 (aibox) の中からは、外の窓は見えない
use aish_plugin::Ty::*;
use aish_plugin::{Arg, Spec, Tool, Value, arg, error, json, s};
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TERM: &[Arg] = &[
    arg("window", Str, "窓の名前 (開いたときのもの。なければ番号) か、窓の題。1 つだけならいらない"),
    arg("open", Str, "この名前で新しい窓を開いてから (a-z 0-9 - _)。aibox の部屋が選んであれば、その部屋の中"),
    arg("keys", Str, "打つもの。そのままの字と、<CR> <Esc> <Tab> <BS> <C-c> <M-x> <Up> <PageDown> など (ls -la<CR>)。< そのものは <lt>"),
    arg("pace", Int, "1 文字に何 ms かけて打つか (30 くらい。人が画面を見ているとき)。なければ一度に"),
    arg("wait", Str, "この字が新しく出るまで待つ (打った行そのものには当たらない)。出なければ ok: false"),
    arg("back", Int, "画面の前の行も、いくつ"),
    arg("timeout_ms", Int, "wait の長さ (既定 10000、50000 まで)"),
];

/// 打って見せるのに使うのはここまで (1 文字の ms を短くする)
const SHOW: u64 = 8000;
/// wait がないとき: 画面がこれだけ変わらなければ、落ちついた。見るのは SETTLE まで
const STILL: Duration = Duration::from_millis(250);
const SETTLE: Duration = Duration::from_secs(2);
/// wait で、新しく出たかをくらべるときにさかのぼる行
const BACK: usize = 500;

fn main() {
    let spec = Spec {
        name: "term",
        hooks: &[],
        keys: &[],
        tools: &[Tool {
            name: "term",
            desc: "画面に開いている aiterm の窓を使う: open で開く、keys を打つ、wait の字が出るまで待つ。何もなければ見るだけ。{window, title, cols, rows, line, col (カーソル), fullscreen? (vim など), text (見えている画面)}。窓がいくつもあって window がなければ、その一覧。長い文を vim に書くなら、ツール vim で",
            args: TERM,
        }],
    };
    aish_plugin::run(spec, |ev, v| match ev {
        "tool" if s(v, "name") == "term" => term(&v["args"]).unwrap_or_else(error),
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
    /// focused appcursor fullscreen ended
    flags: Vec<String>,
    title: String,
    text: String,
}

impl Screen {
    fn is(&self, flag: &str) -> bool {
        self.flags.iter().any(|f| f == flag)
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
        let mut r = json!({ "window": name, "title": self.title, "cols": self.cols, "rows": self.rows });
        for f in ["focused", "fullscreen", "ended"] {
            if self.is(f) {
                r[f] = json!(true);
            }
        }
        r
    }
}

fn dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        Some(d) => d.into(),
        // ssh から来たときは、変数がない
        None => format!("/run/user/{}", std::fs::metadata("/proc/self").map_or(0, |m| m.uid())).into(),
    }
}

/// 窓に 1 つ頼む
fn ask(name: &str, head: &str, body: &[u8]) -> std::io::Result<Screen> {
    let mut c = UnixStream::connect(dir().join(format!("aiterm.{}", name)))?;
    c.set_read_timeout(Some(Duration::from_secs(5)))?;
    c.write_all(&[head.as_bytes(), b"\n", body].concat())?;
    c.shutdown(Shutdown::Write)?;
    let mut t = String::new();
    c.read_to_string(&mut t)?;
    if t.starts_with("refused") {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    Screen::parse(&t).ok_or_else(|| std::io::Error::other("not an answer of aiterm"))
}

/// 開いている窓 (名前の順)。閉じた窓が残したファイルは、答えないので入らない
fn windows() -> Result<Vec<(String, Screen)>, String> {
    let mut all = vec![];
    for e in std::fs::read_dir(dir()).into_iter().flatten().flatten() {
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
    let uid = |p: PathBuf| std::fs::metadata(p).ok().map(|m| m.uid());
    uid(dir().join(format!("aiterm.{}", name))) == uid("/proc/self".into())
}

fn term(a: &Value) -> Result<Value, String> {
    let keys = keys(s(a, "keys"))?;
    let name = match s(a, "open") {
        "" => {
            let all = windows()?;
            let want = s(a, "window");
            let hit: Vec<&str> = match all.iter().find(|w| w.0 == want) {
                Some(w) => vec![&w.0],
                None => all.iter().filter(|w| want.is_empty() || w.1.title == want).map(|w| w.0.as_str()).collect(),
            };
            match hit[..] {
                [one] => one.to_string(),
                [] if all.is_empty() => return Err("no aiterm window here: open one with open: NAME (in a sandbox, aibox, the windows outside cannot be seen)".into()),
                // どれかを決めずに打ったら、しくじり。見るだけなら、一覧が答え
                _ if want.is_empty() && keys.is_empty() && s(a, "wait").is_empty() => return Ok(json!({ "windows": all.iter().map(|w| w.1.json(&w.0)).collect::<Vec<_>>() })),
                _ => return Err(format!("give window: {}", all.iter().map(|w| format!("{} ({})", w.0, w.1.title)).collect::<Vec<_>>().join(", "))),
            }
        }
        new => open(new)?,
    };
    let fail = |e: std::io::Error| format!("window {}: {}", name, e);
    let see = |back: usize| ask(&name, &format!("see {}", back), b"").map_err(fail);
    let want = s(a, "wait");
    let now = see(BACK)?;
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
    let mut ok = None;
    let mut work = || {
        if want.is_empty() {
            send(&keys)?;
            return settle(&see);
        }
        let enter = keys.len() - matches!(keys.last(), Some(Key::Text('\r'))) as usize;
        send(&keys[..enter])?;
        let was = if keys.is_empty() { None } else { Some(settle(&see)?) };
        send(&keys[enter..])?;
        let limit = Duration::from_millis(a["timeout_ms"].as_u64().unwrap_or(10_000).min(50_000));
        let t0 = Instant::now();
        loop {
            let now = see(BACK)?;
            let yes = appeared(was.as_ref(), &now.text, want);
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
    (r["line"], r["col"]) = (json!(last.cursor.1 + 1), json!(last.cursor.0 + 1));
    let rows: Vec<&str> = last.text.split('\n').collect();
    let first = rows.len().saturating_sub(last.rows + a["back"].as_u64().unwrap_or(0) as usize);
    r["text"] = json!(rows[first..].join("\n").trim_end_matches('\n'));
    Ok(r)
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

/// 新しい窓。aiterm は aiwm の画面に出て、この aish が終わっても残る
fn open(name: &str) -> Result<String, String> {
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
        return Err("open: a name of a-z, 0-9, - and _".into());
    }
    if ask(name, "see", b"").is_ok() {
        return Err(format!("window {} is already open: give window, not open", name));
    }
    let mut c = Command::new("sh");
    c.args(["-c", "exec aiterm --name \"$1\" < /dev/null > /dev/null 2>&1 &", "sh", name]).env("XDG_RUNTIME_DIR", dir()).stdin(Stdio::null()).stdout(Stdio::null());
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        c.env("WAYLAND_DISPLAY", "wayland-0");
    }
    // 端末のシェルに、aish --mcp のしるしを渡さない
    c.env_remove("AISH_MCP");
    std::os::unix::process::CommandExt::process_group(&mut c, 0);
    c.status().map_err(|e| format!("sh: {}", e))?;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(8) {
        // 窓の大きさが決まって、シェルが何か出すまで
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
