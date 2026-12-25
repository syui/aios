// aish --mcp: aish を MCP のサーバーにする (Claude が aish を使う入り口)
//   標準入力と標準出力で JSON-RPC 2.0 を 1 行ずつ話す (MCP の stdio)。
//   ツール: run (シェルの行を動かす) と、プラグインの tools (aish-edit の read / edit / write / undo など)
// シェルは 1 つで、呼ばれるたびに同じシェルで動かす: cd、変数、関数、alias は次の run にも残る。
// 設定は対話するシェルと同じ /etc/aishrc と ~/.config/ai.syui.os/sh/config と ~/.aishrc (AISH_MCP=1 なので、そこで分けられる)。
// run の出力は memfd (メモリーの上のファイル) に受けて、そのまま答えに入れる。
// ディスクには何も残さないので、リポジトリやイメージに入ることはない
use super::plugin::FileId;
use super::bytes::{cwd, dec_os, set_env};
use super::{Flow, Shell, cstr, flush, room};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::os::fd::FromRawFd;
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;

/// MCP のサーバーのプロセス (exit でサーバーを終わらせない。子やサブシェルの exit はふつうに)
pub static PID: AtomicI32 = AtomicI32::new(0);

/// aish --mcp の本体か (fork した子ではなく)。ここが終わると、つないでいるほうのツールがみななくなる
pub fn main_process() -> bool {
    PID.load(Ordering::Relaxed) == unsafe { libc::getpid() }
}

/// --json: 答えを structuredContent の JSON でも返す (ふだんは読む形の text だけ)
static JSON: AtomicBool = AtomicBool::new(false);

/// 時間切れになった run (シェルはそこで次のコマンドへ進まずに終える)
static STOP: AtomicBool = AtomicBool::new(false);

pub fn stopped() -> bool {
    STOP.load(Ordering::Relaxed)
}

/// 既定の時間切れ (ms)
/// (Claude Code は MCP のツールの答えを 60 秒しか待たない。それより前に止めて、bg を使うように言う)
const TIMEOUT_MS: u64 = 50_000;

/// この機械のスピーカーと画面を使うツール (aish-voice、aish-notify、aish-desk、aish-video)。部屋を選んでいても、外のプラグインで動かす
/// (部屋の中からは、声と知らせと aiwm の口が見えない。出る先は、いつも外の机)
const DESK: [&str; 4] = ["voice", "notify", "desk", "video"];

/// 答えにそえる絵の、ファイルの大きさの上限 (Claude の API は、base64 にして 5 MB まで)
const PICTURE: usize = 3_700_000;

/// 答えの image (絵のファイルの名前。aish-desk の shot): Claude が見られるように、中身も MCP の絵として
fn picture(r: &Value) -> Option<Value> {
    let path = r["image"].as_str()?;
    let kind = match path.rsplit('.').next()? {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        _ => return None,
    };
    let b = std::fs::read(path).ok().filter(|b| b.len() <= PICTURE)?;
    Some(json!({ "type": "image", "data": crate::base64::base64(&b), "mimeType": kind }))
}

/// timeout_ms はこれまで (AISH_MCP_MAX_MS で変えられる)。Claude Code が 60 秒であきらめたあとも run が続くと、
/// あとから来た要求もみな待たされて時間切れになる (120000 を渡した find / で、3 つ続けて答えられなかった)。
/// 止めてから答えるまでにも数秒かかることがある (ディスクを読んでいる find は SIGKILL ですぐには終わらない) ので、
/// 60 秒より 10 秒前に
const MAX_RUN_MS: u64 = 50_000;

/// プロトコルの fd (読む, 書く) と、もとの標準エラー。run のあいだは 2 が memfd なので、知らせ (パニックや
/// 終わるわけ) はこちらに書く。fork した bg の子は、プロトコルの fd を閉じる (子が持っていると、サーバーが
/// 終わってもつなぎ先は閉じたと気づかず、どのツールも 60 秒待って時間切れになった)
static PROTO: [AtomicI32; 2] = [AtomicI32::new(-1), AtomicI32::new(-1)];
static ERR_FD: AtomicI32 = AtomicI32::new(2);

/// サーバーの知らせ: もとの標準エラー (loud なら) と ~/.cache/ai.syui.os/sh/mcp.log に 1 行
fn note(msg: &str, loud: bool) {
    let line = format!("aish --mcp (pid {}): {}\n", unsafe { libc::getpid() }, msg);
    if loud {
        let fd = ERR_FD.load(Ordering::Relaxed);
        unsafe { libc::write(fd, line.as_ptr() as *const _, line.len()) };
    }
    if std::env::var_os("HOME").is_some() {
        let dir = crate::place::cache("sh");
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("mcp.log")) {
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let _ = write!(f, "{} {}", t, line);
        }
    }
}
/// 出力をそのまま返す長さ。これより長ければ頭と終わりだけ (行の切れ目で)。切ったものはメモリーに残して out で読む
const MAX_OUT: usize = 12_000;
/// 受ける出力の大きさ (MiB。標準出力と標準エラーのそれぞれ)。出力はメモリ (memfd) にあるので、これをこえたら書けなくして
/// (F_SEAL_GROW: 書くほうは EPERM)、止める。`yes` のようなもので、メモリがなくならないように
const MAX_KEEP: i64 = 256;

/// MAX_KEEP (MiB)。AISH_MCP_MAX_KEEP で変えられる (テストのため)
fn max_keep() -> i64 {
    static N: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("AISH_MCP_MAX_KEEP").ok().and_then(|v| v.parse().ok()).unwrap_or(MAX_KEEP))
}
/// 切った出力を残しておく数 (古いものから捨てる)
const KEEP_OUT: usize = 8;

/// 切った出力: (番号, 標準出力の memfd, 標準エラーの memfd)。ディスクには書かない
static SAVED: std::sync::Mutex<std::collections::VecDeque<(u64, i32, i32)>> = std::sync::Mutex::new(std::collections::VecDeque::new());
static NEXT_OUT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

const OUT_INPUT: &str = r#"{"type":"object","properties":{
"id":{"type":"integer","description":"run や job の答えの out_id (なければいちばん新しいもの)"},
"err":{"type":"boolean","description":"標準エラーのほうを (既定: 標準出力)"},
"grep":{"type":"string","description":"この文字をふくむ行だけ (行の番号つき)"},
"regex":{"type":"boolean","description":"grep を正規表現として"},
"from":{"type":"integer","description":"何行目から (1 から)"},
"to":{"type":"integer","description":"何行目まで"},
"limit":{"type":"integer","description":"返す行はいくつまで (既定 200)"}}}"#;

/// run の前と後を見るプラグイン (aish-edit。フック run) があるときだけ言うこと: run の説明と、instructions に足す
const CHANGED_DESC: &str = "。git のリポジトリの中で変えたファイルは changed に (A 作った M 変えた D 消した。.gitignore のものと bg はのぞく)、undo で run の前に戻せる";
const CHANGED_HELP: &str = "run がリポジトリの中で変えたファイルは答えの changed に出て、undo で run の前に戻せます (コミットしていない変更を消してしまったときも)。";

const PROTOCOL: &str = "2025-06-18";

const RUN_INPUT: &str = r#"{"type":"object","properties":{
"cmd":{"type":"string","description":"動かすシェルの行 (いくつもの行、パイプ、ヒアドキュメントもよい)"},
"timeout_ms":{"type":"integer","description":"これを過ぎたら子を止める (既定 50000。これより長くはできない: Claude Code はツールを 60 秒しか待たない。長くかかるものは bg で)"},
"stdin":{"type":"string","description":"標準入力に渡すもの (なければ /dev/null)"},
"bg":{"type":"boolean","description":"うしろで動かしてすぐ答える ({job, pid})。出力と終わりは job で見る (重いビルドなどのあいだも、ほかのツールを使える)"}},
"required":["cmd"]}"#;

const JOB_INPUT: &str = r#"{"type":"object","properties":{
"id":{"type":"integer","description":"run bg の job (なければ一覧)"},
"wait_ms":{"type":"integer","description":"終わるまでこれだけ待つ (既定 0: すぐ答える。最大 50000: Claude Code はツールを 60 秒しか待たないので、長いものは何度か呼ぶ)"},
"kill":{"type":"boolean","description":"止める (SIGTERM をそのグループに)"}}}"#;

/// run bg で動かしているもの
struct BgJob {
    id: u64,
    pid: i32,
    /// 標準出力と標準エラー (memfd)
    out: i32,
    err: i32,
    cmd: String,
    t0: std::time::Instant,
    /// 終わったら (ステータス, かかった ms)。ステータスが -1 なら、ほかで待たれて分からない
    done: Option<(i32, u64)>,
    /// もう見せた出力のバイト数 (job は新しい分だけ返す)
    seen: (usize, usize),
    /// 終わったことを、ほかのツールの答え (jobs_done) でもう知らせた
    told: bool,
}

static JOBS: std::sync::Mutex<Vec<BgJob>> = std::sync::Mutex::new(Vec::new());
static NEXT_JOB: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// サーバーが起きた時刻と、そのときの aish のファイル (check がビルドしなおしたかを見る)
/// パッケージがプラグインと、その設定を置くところ。変わったら (ap で入れた、外した)、設定を読みなおす
const DROPINS: [&str; 2] = ["/etc/aishrc.d", "/usr/lib/aish/plugins"];
static DROPINS_WERE: std::sync::OnceLock<[Option<FileId>; 2]> = std::sync::OnceLock::new();
static STARTED: std::sync::OnceLock<(std::time::Instant, String, Option<FileId>)> = std::sync::OnceLock::new();

const INSTRUCTIONS: &str = "aish (aios のシェル) です。run はいつも同じシェルで動くので、cd や変数は次の run に残ります。\
答えは JSON: run は {status, out, err, ms, pwd} (時間切れなら timeout: true。pwd は変わったとき、ms は 1 秒からだけ)。\
重いもの (ビルドなど) は run の bg: true でうしろで動かし、job で様子と出力を見ると、そのあいだもほかのツールが使えます \
(終わると、job で読むまで、どのツールの答えにも jobs_done が 1 度つきます)。\
ファイルの読み書きは read / edit / write / undo (aish-edit) を使うと確かです。\
出力が長いと頭と終わりだけになり、まん中は答えの out_id を out に渡して探したり読んだりできます。\
aish やプラグインをビルドしなおすと、次のツールで aish が自分で新しいものに入れかわります (変数は空に戻ります)。\
入れかわったあと、ツールの新しい引数がまだ見えないときは run で tool NAME KEY=VALUE... (または JSON) と呼べます。\
つながりやビルドが古くないかは check で見られます。\
aibox の部屋で仕事をするなら、はじめに room で部屋の名前を 1 度言うと、これらのツールがみな、その部屋の中で動きます。";

impl Shell {
    pub fn mcp(&mut self, args: &[String]) -> ! {
        PID.store(unsafe { libc::getpid() }, Ordering::Relaxed);
        let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
        let _ = STARTED.set((std::time::Instant::now(), exe.clone(), FileId::of(&exe)));
        let _ = DROPINS_WERE.set(DROPINS.map(FileId::of));
        // aish --mcp [--json] [RC...]
        JSON.store(args.iter().any(|a| a == "--json"), Ordering::Relaxed);
        // RC は起きたときのディレクトリから見た絶対パスに (run で cd したあとに入れかわっても読めるように)
        let cwd = std::env::current_dir().unwrap_or_default();
        let rcs: Vec<String> = args.iter().filter(|a| *a != "--json").map(|a| if a.starts_with('/') { a.clone() } else { cwd.join(a).display().to_string() }).collect();
        let mut again: Vec<String> = vec![std::env::args_os().next().map_or("aish".into(), |a| dec_os(&a)), "--mcp".into()];
        if JSON.load(Ordering::Relaxed) {
            again.push("--json".into());
        }
        again.extend(rcs.iter().cloned());
        let _ = ARGS.set(again);
        unsafe { std::env::set_var("AISH_MCP", "1") };
        // プロトコルは自分だけが使う fd で話す。0 は /dev/null、1 は 2 (標準エラー) にして、
        // 設定や子が標準入力を食べたり、標準出力に書いてプロトコルをこわしたりしないように
        let (inp, out) = unsafe {
            let inp = libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 10);
            let out = libc::fcntl(1, libc::F_DUPFD_CLOEXEC, 10);
            let err = libc::fcntl(2, libc::F_DUPFD_CLOEXEC, 10);
            let null = libc::open(cstr("/dev/null").as_ptr(), libc::O_RDWR);
            libc::dup2(null, 0);
            libc::close(null);
            libc::dup2(2, 1);
            PROTO[0].store(inp, Ordering::Relaxed);
            PROTO[1].store(out, Ordering::Relaxed);
            if err >= 0 {
                ERR_FD.store(err, Ordering::Relaxed);
            }
            (std::fs::File::from_raw_fd(inp), std::fs::File::from_raw_fd(out))
        };
        // release は panic = "abort" なので、どのスレッドのパニックでもサーバーは終わる。run のあいだは標準エラーが
        // memfd なので、ふつうの知らせは誰にも見えない。もとの標準エラーとログに書いてから終わる
        let me = unsafe { libc::getpid() };
        std::panic::set_hook(Box::new(move |info| {
            if unsafe { libc::getpid() } == me {
                note(&format!("panic: {}", info), true);
            }
        }));
        let home = self.get_var("HOME").unwrap_or_default();
        let file = self.get_var("HISTFILE").unwrap_or_else(|| format!("{}/.aish_history", home));
        self.histfile = (!home.is_empty() || file.starts_with('/')).then_some(file);
        // 対話するときと同じ設定 (rcs)、それから aish --mcp RC... で渡したもの (ホームに設定を置けないところで)
        for rc in crate::rcs(&home).into_iter().chain(rcs.iter().cloned()).filter(|rc| std::path::Path::new(rc).is_file()) {
            crate::read_rc(self, rc);
        }
        flush();
        let mut out = out;
        // 新しいビルドに入れかわったあと (reload): 読みかけの要求を先に、ツールが変わったことを知らせる
        let pending = std::env::var("AISH_MCP_PENDING").unwrap_or_default();
        let resumed = std::env::var_os("AISH_MCP_RESUMED").is_some();
        unsafe {
            std::env::remove_var("AISH_MCP_PENDING");
            std::env::remove_var("AISH_MCP_RESUMED");
        }
        if resumed {
            RELOADED.store(true, Ordering::Relaxed);
            room::restore(&std::env::var("AISH_MCP_ROOM").unwrap_or_default());
            unsafe { std::env::remove_var("AISH_MCP_ROOM") };
            // 設定になく、run の中の plugin NAME で読んだものも起こしなおす (入れかわってもツールが消えないように)
            let was: Vec<Vec<String>> = std::env::var("AISH_MCP_PLUGS").ok().and_then(|p| serde_json::from_str(&p).ok()).unwrap_or_default();
            unsafe { std::env::remove_var("AISH_MCP_PLUGS") };
            let have: Vec<String> = self.plugins.loaded().into_iter().filter_map(|p| p.into_iter().next()).collect();
            let name = |prog: &str| prog.rsplit('/').next().unwrap_or("").to_string();
            let mut gone: Vec<String> = Vec::new();
            for p in was.into_iter().filter(|p| p.first().is_some_and(|prog| !have.contains(prog))) {
                // プログラムがもうない (パッケージを外した、ほかのパッケージに移った): 止まったのではなく、なくなった
                if p[0].starts_with('/') && !std::path::Path::new(&p[0]).exists() {
                    gone.push(name(&p[0]));
                    continue;
                }
                self.builtin(&std::iter::once("plugin".to_string()).chain(p).collect::<Vec<_>>());
            }
            // 前より少ないプラグインしか起きなければ、答えに書く (設定が読めなかったなど)
            let before: usize = std::env::var("AISH_MCP_NPLUG").ok().and_then(|n| n.parse().ok()).unwrap_or(0);
            let now = self.plugins.check().len();
            let mut warn = String::new();
            if now + gone.len() < before {
                warn = format!("; only {} of {} plugins started again (check)", now, before - gone.len());
            }
            gone.retain(|g| !have.iter().any(|h| name(h) == *g));
            if !gone.is_empty() {
                warn.push_str(&format!("; no longer installed: {}", gone.join(" ")));
            }
            RELOAD_WARN.lock().map(|mut w| *w = warn).ok();
            unsafe { std::env::remove_var("AISH_MCP_NPLUG") };
            // 前のプラグイン (標準入力が閉じて終わるところ) を待つ。その pid だけなので、ほかの子の終わりはとらない
            let old: Vec<i32> = std::env::var("AISH_MCP_REAP").unwrap_or_default().split_whitespace().filter_map(|p| p.parse().ok()).collect();
            unsafe { std::env::remove_var("AISH_MCP_REAP") };
            if !old.is_empty() {
                std::thread::spawn(move || {
                    for pid in old {
                        unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
                    }
                });
            }
            send(&mut out, &json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" }));
        }
        let mut reader = std::io::BufReader::new(inp);
        let mut queue: std::collections::VecDeque<String> = pending.lines().map(String::from).collect();
        loop {
            let line = match queue.pop_front() {
                Some(l) => l,
                None => {
                    // バイトで読む (UTF-8 でない行も parse error で答えて続ける。read_line は Err にして、終わっていた)
                    let mut b = Vec::new();
                    match reader.read_until(b'\n', &mut b) {
                        Ok(0) => {
                            note("the client closed the connection; exiting", false);
                            break;
                        }
                        Err(e) => {
                            note(&format!("reading the connection failed ({}); exiting", e), true);
                            break;
                        }
                        Ok(_) => String::from_utf8_lossy(&b).into_owned(),
                    }
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            let Ok(req) = serde_json::from_str::<Value>(&line) else {
                send(&mut out, &json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "parse error" } }));
                continue;
            };
            // id のないものは知らせ (notifications/initialized など)。答えない
            let Some(id) = req.get("id").cloned() else { continue };
            // ツールを使う前に: aish かプラグインがビルドしなおされていたら、同じつながりのまま新しいものに入れかわる
            // (/mcp でつなぎなおさなくていいように)。この要求と、まだ読んでいないものは新しいほうにわたす
            if matches!(req["method"].as_str(), Some("tools/call" | "tools/list")) && self.should_reload() {
                let mut rest = line.trim_end().to_string();
                rest.push('\n');
                for q in &queue {
                    rest.push_str(q.trim_end());
                    rest.push('\n');
                }
                rest.push_str(&String::from_utf8_lossy(reader.buffer()));
                set_env("AISH_MCP_NPLUG", &self.plugins.check().len().to_string());
                set_env("AISH_MCP_PLUGS", &json!(self.plugins.loaded()).to_string());
                // 古いプラグインは閉じた標準入力で終わる。親 (exec したあとの自分) が待たないとゾンビで残るので、
                // pid をわたして新しいほうが待つ
                let pids: Vec<String> = self.plugins.pids().iter().chain(&room::pid()).map(|p| p.to_string()).collect();
                set_env("AISH_MCP_REAP", &pids.join(" "));
                set_env("AISH_MCP_ROOM", &room::save());
                reload(&rest, &mut reader, &out);
                unsafe {
                    std::env::remove_var("AISH_MCP_NPLUG");
                    std::env::remove_var("AISH_MCP_PLUGS");
                    std::env::remove_var("AISH_MCP_REAP");
                    std::env::remove_var("AISH_MCP_ROOM");
                }
            }
            // run の中の plugin NAME (や、止まったプラグイン) でツールが変わったら、答えのあとで知らせる
            // (Claude Code は知らせを受けて tools/list を読みなおし、新しいツールがすぐ使える)
            let names = |sh: &Shell| -> Vec<String> { sh.plugins.tools().into_iter().map(|(_, t)| t["name"].as_str().unwrap_or("").to_string()).collect() };
            let before = (req["method"] == "tools/call").then(|| names(self));
            let reply = match req["method"].as_str().unwrap_or("") {
                "initialize" => Ok(json!({
                    "protocolVersion": req["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL),
                    "capabilities": { "tools": { "listChanged": true } },
                    "serverInfo": { "name": "aish", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": format!("{}{}{}", INSTRUCTIONS, if self.plugins.wants("run") { CHANGED_HELP } else { "" }, briefing()),
                })),
                "ping" => Ok(json!({})),
                "tools/list" => Ok(json!({ "tools": self.mcp_tools() })),
                "tools/call" => Ok(self.mcp_call(&req["params"])),
                m => Err(json!({ "code": -32601, "message": format!("{}: no such method", m) })),
            };
            let msg = match reply {
                Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
                Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e }),
            };
            send(&mut out, &msg);
            if before.is_some_and(|b| b != names(self)) {
                send(&mut out, &json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" }));
            }
        }
        super::exit_shell(self.status)
    }

    /// run とプラグインの tools (名前が重なれば先のもの)
    fn mcp_tools(&self) -> Vec<Value> {
        let mut tools = vec![json!({
            "name": "run",
            "description": format!("aish でシェルの行を動かす。答えは {{status, out, err, ms, pwd}}。cd や変数は次の run に残る{}", if self.plugins.wants("run") { CHANGED_DESC } else { "" }),
            "inputSchema": serde_json::from_str::<Value>(RUN_INPUT).unwrap(),
        }), json!({
            "name": "job",
            "description": "run bg で動かしたものの様子と出力。{id, pid, done, status, out, err, ms}。出力は前に見せたところから先だけ (shown_before はもう見せたバイト数)。id がなければ一覧。終わったものは、見たら消える",
            "inputSchema": serde_json::from_str::<Value>(JOB_INPUT).unwrap(),
        }), json!({
            "name": "out",
            "description": "run や job で長すぎて切った出力 (答えに out_id がある) を、もう一度動かさずに読む。grep で行を探すか、from / to で行の番号のところを。{id, lines, text}",
            "inputSchema": serde_json::from_str::<Value>(OUT_INPUT).unwrap(),
            "annotations": { "readOnlyHint": true },
        }), json!({
            "name": "check",
            "description": "aish のつながりの様子: 版、起きてからの時間、プラグインが生きているか、ツールの引数の形がこわれていないか、ソースがバイナリより新しいもの (ビルドが要る)。ビルドしなおしたものには次のツールで自分で入れかわる。problems が空なら ok",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true },
        })];
        if have_aibox() {
            tools.push(json!({
                "name": "room",
                "description": "これからのツール (run read edit grep build vim term など) を、みなこの aibox の部屋の中で動かす。1 度言えばよく、cd も部屋の中に残る。vim と term の room に書いても同じ。{room, pwd, not_there (この部屋にないツール)}",
                "inputSchema": { "type": "object", "properties": { "name": { "type": "string", "description": "部屋の名前。outside なら、外に戻る。なければ、いまの部屋と、ある部屋の一覧" } } },
            }));
        }
        for (plugin, t) in self.plugins.tools() {
            if tools.iter().any(|x| x["name"] == t["name"]) {
                continue;
            }
            let mut tool = json!({
                "name": t["name"],
                "description": format!("{} (aish-{})", t["description"].as_str().unwrap_or(""), plugin),
                "inputSchema": if t["input"].is_object() { t["input"].clone() } else { json!({ "type": "object" }) },
            });
            if t["ro"] == true {
                tool["annotations"] = json!({ "readOnlyHint": true });
            }
            tools.push(tool);
        }
        tools
    }

    /// ツールの知らない引数。黙って捨てると、頼んだことがされていないのに気づけない (timeout と書いて、timeout_ms の
    /// 既定の 10 秒だけ待った)
    fn unknown_argument(&self, name: &str, args: &Value) -> Option<String> {
        let tool = self.mcp_tools().into_iter().find(|t| t["name"] == name)?;
        let known = tool["inputSchema"]["properties"].as_object()?;
        let bad: Vec<&str> = args.as_object()?.keys().filter(|k| !known.contains_key(*k)).map(|k| k.as_str()).collect();
        if bad.is_empty() {
            return None;
        }
        let takes: Vec<&str> = known.keys().map(|k| k.as_str()).collect();
        Some(format!("{}: unknown argument {} (it takes: {})", name, bad.join(", "), takes.join(", ")))
    }

    fn mcp_call(&mut self, params: &Value) -> Value {
        let name = params["name"].as_str().unwrap_or("");
        let args = if params["arguments"].is_object() { params["arguments"].clone() } else { json!({}) };
        // room という引数を持つツールは、自分で部屋のことをする (窓は、部屋の外にしかない)。声と知らせも、外で
        let goes = DESK.contains(&name) || self.mcp_tools().iter().any(|t| t["name"] == name && !t["inputSchema"]["properties"]["room"].is_null());
        let mut r = if room::inside() && !goes && name != "room" {
            quiet(room::call(name, &args))
        } else if let Some(e) = self.unknown_argument(name, &args) {
            json!({ "error": e })
        } else if name == "room" {
            let here = self.mcp_tools().into_iter().filter(|t| t["inputSchema"]["properties"]["room"].is_null()).filter_map(|t| t["name"].as_str().map(String::from)).filter(|n| n != "room" && !DESK.contains(&n.as_str()));
            room::tool(args["name"].as_str().unwrap_or(""), &here.collect::<Vec<_>>())
        } else if name == "run" {
            if args["bg"].as_bool().unwrap_or(false) { self.mcp_bg(&args) } else { quiet(self.mcp_run(&args)) }
        } else if name == "job" {
            mcp_job(&args)
        } else if name == "out" {
            mcp_out(&args)
        } else if name == "check" {
            self.mcp_check()
        } else {
            let pwd = cwd();
            let (place, there) = room::now();
            let ev = json!({ "args": args, "room": place, "pwd": if room::inside() { &there } else { &pwd }, "home": self.get_var("HOME").unwrap_or_default(), "histfile": self.histfile.clone().unwrap_or_default() });
            let mut r = match self.plugins.tool(name, ev) {
                Some(r) => r,
                None => json!({ "error": format!("{}: no such tool (or the plugin stopped)", name) }),
            };
            // ツールで使ったファイルも、コマンドで使ったのと同じに知らせる (aish-pick の paths に入る)
            if r.get("error").is_none()
                && let Some(p) = args["path"].as_str()
            {
                self.plugins.tell("preexec", json!({ "line": format!(": {}", super::quote(p)), "pwd": pwd }));
                self.plugins.tell("precmd", json!({ "status": 0 }));
            }
            // vim や term で言った部屋にも、ほかのツールがついていく
            if goes
                && r.get("error").is_none()
                && let Some(to) = args["room"].as_str().filter(|t| !t.is_empty() && *t != place)
                && let Some(e) = room::tool(to, &[]).get("error")
            {
                r["room_error"] = e.clone();
            }
            r
        };
        if room::inside()
            && let Some(o) = r.as_object_mut()
        {
            o.insert("room".into(), json!(room::now().0));
        }
        if RELOADED.swap(false, Ordering::Relaxed)
            && let Some(o) = r.as_object_mut()
        {
            let warn = RELOAD_WARN.lock().map(|w| w.clone()).unwrap_or_default();
            o.insert("reloaded".into(), json!(format!("aish restarted with the new build (shell variables were reset; the directory is kept){}", warn)));
        }
        // aiwatch (カーネルの見張り) が新しく見つけたもの: どのツールの答えにも 1 度だけ添える
        // (AI が aios を触っているあいだに、カーネルで起きていることに気づけるように)
        if let Some(news) = aiwatch_news()
            && let Some(o) = r.as_object_mut()
        {
            o.insert("aiwatch".into(), json!(news));
        }
        // 終わったうしろのジョブも、job で見るまではどのツールの答えにも 1 度だけ添える (MCP の客は知らせでは
        // 起きないので、job を何度も呼んで待たなくても、ほかのことをしているあいだに終わったと気づけるように)
        if let Some(done) = jobs_done()
            && let Some(o) = r.as_object_mut()
        {
            o.insert("jobs_done".into(), json!(done));
        }
        let is_err = r.get("error").is_some() || r.get("timeout").is_some();
        // ふだんは読む形の text だけ (Claude Code は structuredContent があるとそちらを Claude に見せるので)。
        // aish --mcp --json なら、いままでどおり JSON (ほかのプログラムがつなぐとき)
        let json = JSON.load(Ordering::Relaxed);
        let mut content = vec![json!({ "type": "text", "text": if json { r.to_string() } else { render(&r) } })];
        // 部屋の中のツールが言うファイルは、部屋の中のもの
        content.extend(picture(&r).filter(|_| !room::inside() || goes));
        if json {
            json!({ "content": content, "structuredContent": r, "isError": is_err })
        } else {
            json!({ "content": content, "isError": is_err })
        }
    }

    /// 入れかわるか: aish かプラグインのバイナリが起きたときと変わっていること。書いてから 2 秒たっていなければ、
    /// たつまで待ってから入れかわる。ビルドの途中 (cargo が動いている) と、うしろのジョブが動いているかまだ job で
    /// 読んでいないときは入れかわらない
    fn should_reload(&mut self) -> bool {
        // 終わったうしろのジョブを先に集める (job で見るまで「動いている」ままだと、入れかわれず、ゾンビも残る)
        if let Ok(mut j) = JOBS.lock() {
            reap(&mut j);
        }
        let Some((_, exe, file)) = STARTED.get().cloned() else { return false };
        // 変わったバイナリ (aish と、ビルドしなおしたプラグイン)
        let mut changed: Vec<FileId> = FileId::of(&exe).filter(|d| Some(*d) != file).into_iter().collect();
        changed.extend(self.plugins.check().iter().filter(|p| p["rebuilt"] == true).filter_map(|p| p["prog"].as_str().and_then(FileId::of)));
        changed.extend(DROPINS.iter().zip(DROPINS_WERE.get().into_iter().flatten()).filter_map(|(d, was)| FileId::of(d).filter(|now| Some(*now) != *was)));
        if changed.is_empty() {
            return false;
        }
        // うしろのジョブが動いているか、終わってもまだ job で読んでいない (入れかわるとその出力がなくなる)
        if JOBS.lock().is_ok_and(|j| !j.is_empty()) || room::busy() {
            return false;
        }
        let src = self.get_var("AISH_SRC").filter(|s| !s.is_empty());
        if !src.as_deref().map(building).unwrap_or_default().is_empty() {
            return false;
        }
        // 書いてから 2 秒たつまで待つ (ビルドのすぐあとに呼ばれても、古いもので動かさないように)
        let young = changed.iter().filter_map(|f| f.mtime.elapsed().ok()).filter(|d| *d < std::time::Duration::from_secs(2)).min();
        if let Some(age) = young {
            std::thread::sleep(std::time::Duration::from_secs(2) - age + std::time::Duration::from_millis(100));
        }
        true
    }

    /// check: aish とプラグインの様子と、直すこと (problems)。
    /// AISH_SRC (bin/aish-mcp.sh がリポジトリを入れる) があれば、ソースがバイナリより新しいかも見る
    fn mcp_check(&mut self) -> Value {
        let (t0, exe, file) = STARTED.get().cloned().unwrap_or((std::time::Instant::now(), String::new(), None));
        let src = self.get_var("AISH_SRC").filter(|s| !s.is_empty());
        let mut problems: Vec<String> = Vec::new();
        let mut text = format!("aish {}  pid {}  up {}\n  {}\n", env!("CARGO_PKG_VERSION"), PID.load(Ordering::Relaxed), dur(t0.elapsed().as_secs()), exe);
        let disk = FileId::of(&exe);
        let rebuilt = disk.is_some() && disk != file;
        // うしろのジョブが動いているか、終わっても job で読んでいないあいだは入れかわらない (should_reload。
        // 入れかわるとジョブが止まり、出力もなくなる)。ビルドしなおしたプラグインも、aish ごと入れかわるので同じ
        let held: Vec<String> = JOBS.lock().map(|j| j.iter().map(|x| x.id.to_string()).collect()).unwrap_or_default();
        let when = if held.is_empty() {
            "at the next tool call".to_string()
        } else {
            format!("once job {} has ended and been read with job (or job kill, then job)", held.join(", "))
        };
        if rebuilt {
            problems.push(format!("aish: rebuilt after the server started; it restarts itself with the new build {}", when));
        }
        // ソースのほうが新しい: まだビルドしていない (ディスクのバイナリとくらべる)
        let stale = |dirs: &[String], bin: Option<u64>| -> Option<String> {
            let (t, p) = dirs.iter().filter_map(|d| newest(std::path::Path::new(d))).max()?;
            (bin.is_some_and(|b| t > b)).then(|| p.strip_prefix(src.as_deref().unwrap_or("")).unwrap_or(&p).trim_start_matches('/').to_string())
        };
        if let Some(src) = &src
            && let Some(p) = stale(&aish_sources(src), disk.map(|f| f.secs()))
        {
            problems.push(format!("aish: {} changed after the build; build it (bin/aish-mcp.sh --build) and aish restarts itself", p));
        }
        let plugins = self.plugins.check();
        let alive = plugins.iter().filter(|p| p["alive"] == true).count();
        text.push_str(&format!("plugins {}/{} alive\n", alive, plugins.len()));
        for p in &plugins {
            let name = p["name"].as_str().unwrap_or("?");
            let tools: Vec<&str> = p["tools"].as_array().map(|a| a.iter().filter_map(|t| t.as_str()).collect()).unwrap_or_default();
            let mut note = String::new();
            if p["alive"] != true {
                let why = p["why"].as_str().unwrap_or("stopped");
                note = format!("  [stopped: {}]", why);
                problems.push(format!("plugin {}: stopped ({}); rebuild it, or reconnect (/mcp), to start it again", name, why));
            } else if p["rebuilt"] == true {
                note = "  [rebuilt]".into();
                problems.push(format!("plugin {}: rebuilt after it started; aish restarts with it {}", name, when));
            }
            if let (Some(src), Some(prog)) = (&src, p["prog"].as_str()) {
                // aish-edit は shell/edit (と SDK の shell/plugin)
                let dir = prog.rsplit('/').next().unwrap_or("").trim_start_matches("aish-");
                let dirs = [format!("{}/shell/{}/src", src, dir), format!("{}/shell/plugin/src", src)];
                if std::path::Path::new(&dirs[0]).is_dir()
                    && let Some(f) = stale(&dirs, FileId::of(prog).map(|f| f.secs()))
                {
                    problems.push(format!("plugin {}: {} changed after the build; build it (bin/aish-mcp.sh --build) and aish restarts itself", name, f));
                }
            }
            text.push_str(&format!("  {:<8} {}{}\n", name, tools.join(" "), note));
        }
        // プラグインのツールの引数の形 (JSON Schema): 一番上は type properties required だけ。ほかのものがあると
        // Claude Code は形を読めず、引数なしのツールに見える (aish-edit の sed で subs が properties の外にあった)
        for (plugin, t) in self.plugins.tools() {
            let input = &t["input"];
            let bad: Vec<String> = input.as_object().map(|o| o.keys().filter(|k| !["type", "properties", "required", "description", "additionalProperties", "$schema"].contains(&k.as_str())).cloned().collect()).unwrap_or_default();
            if let Some(why) = input["invalid"].as_str() {
                problems.push(format!("plugin {}: tool {}: {}", plugin, t["name"].as_str().unwrap_or("?"), why));
            } else if !input.is_object() || input["properties"].is_null() && input["type"] != "object" {
                problems.push(format!("plugin {}: tool {}: input is not an object schema", plugin, t["name"].as_str().unwrap_or("?")));
            } else if !bad.is_empty() {
                problems.push(format!("plugin {}: tool {}: input has {} at the top (it belongs in properties)", plugin, t["name"].as_str().unwrap_or("?"), bad.join(", ")));
            } else if let Some(req) = input["required"].as_array()
                && let Some(missing) = req.iter().filter_map(|r| r.as_str()).find(|r| input["properties"].get(r).is_none())
            {
                problems.push(format!("plugin {}: tool {}: required {} is not in properties", plugin, t["name"].as_str().unwrap_or("?"), missing));
            }
        }
        let building = src.as_deref().map(building).unwrap_or_default();
        if let Some(src) = &src {
            text.push_str(&format!("source {}{}\n", src, if building.is_empty() { String::new() } else { format!("  (building: cargo pid {})", building.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(" ")) }));
        }
        if problems.is_empty() {
            text.push_str("ok\n");
        } else {
            text.push_str("problems\n");
            for p in &problems {
                text.push_str(&format!("  - {}\n", p));
            }
        }
        json!({ "text": text, "ok": problems.is_empty(), "problems": problems, "building": !building.is_empty() })
    }

    /// run: 同じシェルで動かし、標準出力と標準エラーを分けて受ける
    fn mcp_run(&mut self, args: &Value) -> Value {
        let cmd = args["cmd"].as_str().unwrap_or("");
        let max = std::env::var("AISH_MCP_MAX_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(MAX_RUN_MS);
        let asked = args["timeout_ms"].as_u64().unwrap_or(TIMEOUT_MS);
        let timeout = asked.min(max);
        flush();
        let (o, e) = (memfd("aish-out"), memfd("aish-err"));
        let input = args["stdin"].as_str().map(|s| {
            let f = memfd("aish-in");
            unsafe {
                libc::write(f, s.as_ptr() as *const _, s.len());
                libc::lseek(f, 0, libc::SEEK_SET);
            }
            f
        });
        let saved = unsafe { [libc::dup(0), libc::dup(1), libc::dup(2)] };
        unsafe {
            if let Some(f) = input {
                libc::dup2(f, 0);
            }
            libc::dup2(o, 1);
            libc::dup2(e, 2);
        }
        // 時間切れの見張り: 過ぎたら子と孫を止める (プラグインは残す)
        STOP.store(false, Ordering::Relaxed);
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let fired = Arc::new(AtomicBool::new(false));
        // うしろのジョブも残す (止めるのは job の kill で)
        let mut keep = self.plugins.pids();
        keep.extend(room::pid());
        keep.extend(JOBS.lock().map(|j| j.iter().filter(|x| x.done.is_none()).map(|x| x.pid).collect::<Vec<_>>()).unwrap_or_default());
        let watch = {
            let fired = fired.clone();
            std::thread::spawn(move || {
                use std::sync::mpsc::RecvTimeoutError::Timeout;
                let ms = std::time::Duration::from_millis;
                let end = std::time::Instant::now() + ms(timeout);
                loop {
                    let left = end.saturating_duration_since(std::time::Instant::now());
                    if wait.recv_timeout(left.min(ms(100))) != Err(Timeout) {
                        return;
                    }
                    if left.is_zero() || too_big(o, e) {
                        break;
                    }
                }
                fired.store(true, Ordering::Relaxed);
                STOP.store(true, Ordering::Relaxed);
                kill_children(&keep);
                // 止まらないもの (止めたあとに生まれたもの) のために、まだ終わらなければもういちど
                if wait.recv_timeout(ms(500)) == Err(Timeout) {
                    kill_children(&keep);
                }
            })
        };
        // プラグインには人が打ったときと同じように知らせる (aish-pick が使ったパスを覚える)
        let pwd = cwd();
        self.plugins.tell("preexec", json!({ "line": cmd.trim_end_matches('\n'), "pwd": pwd }));
        // 前の様子を見てもらう (aish-edit: 変えたファイルを答えに添え、undo で戻せるように)。まにあわなければ、後も聞かない
        let seen = self.plugins.ask("run", json!({ "cmd": cmd, "pwd": pwd })).unwrap_or_default();
        let t0 = std::time::Instant::now();
        profile_new(true);
        let mut status = self.run_source(cmd, "run");
        // set -n は、その run だけ (つぎからも動かなくなってしまう)
        self.noexec = false;
        if self.flow != Flow::None {
            self.flow = Flow::None;
        }
        // この run で入ったパッケージの /etc/profile.d/*.sh (cargo のリンカなど) を読む。このシェルはログイン
        // しなおさないので、人がログインしなおしたときと同じになるように
        let sourced = profile_new(false);
        for f in &sourced {
            let st = status;
            // append_path は /etc/profile が profile.d を読むあいだだけ用意する関数 (perl の perlbin.sh などが呼ぶ)
            self.run_source(
                &format!(
                    "append_path() {{ case \":$PATH:\" in *:\"$1\":*) ;; *) PATH=\"${{PATH:+$PATH:}}$1\" ;; esac; }}\n. {}\nunset -f append_path",
                    f
                ),
                "profile",
            );
            status = st;
        }
        flush();
        let _ = done.send(());
        let _ = watch.join();
        let ms = t0.elapsed().as_millis() as u64;
        unsafe {
            for (fd, s) in saved.iter().enumerate() {
                libc::dup2(*s, fd as i32);
                libc::close(*s);
            }
            if let Some(f) = input {
                libc::close(f);
            }
        }
        let pwd = cwd();
        // うしろで動かしたまま (cmd &) のものが、まだここへ書いているかもしれない
        let left: Vec<i32> = super::jobs().iter().flat_map(|j| j.pids.iter().filter(|(_, s)| s.is_none()).map(|(p, _)| *p)).collect();
        if !left.is_empty() {
            watch_output(o, e, move || left.iter().any(|&p| alive(p)), || {});
        }
        let big = too_big(o, e);
        let (out, err, id) = finish(o, e);
        let mut r = json!({ "status": status, "out": out, "err": err, "ms": ms, "pwd": pwd });
        if let Some(id) = id {
            r["out_id"] = json!(id);
        }
        if !sourced.is_empty() {
            r["profile"] = json!(format!("read the new {} (as a new login would)", sourced.join(" ")));
        }
        if fired.load(Ordering::Relaxed) {
            // timeout(1) と同じ 124
            STOP.store(false, Ordering::Relaxed);
            status = 124;
            r["status"] = json!(status);
            if !big {
                r["timeout"] = json!(true);
            }
            r["hint"] = if big { big_hint() } else { json!(if asked > max {
                format!("took too long (timeout_ms is at most {}: Claude Code waits 60 s for a tool): run it again with bg: true, and see it with job", max)
            } else {
                "took too long: run it again with bg: true, and see it with job".into()
            }) };
        }
        // 砂場 (aibox) の中で書けなかった: どこなら書けるかを教える (ファイルの持ち主のせいと分けられるように)
        if status != 0
            && r["err"].as_str().is_some_and(|e| e.contains("Permission denied") || e.contains("Operation not permitted") || e.contains("no new privileges"))
            && let Some(w) = sandboxed()
        {
            r["hint"] = json!(format!("aish runs in a sandbox (aibox, landlock): writable only under {}. sudo does not work inside; root actions go through `aios do`", w));
        }
        self.plugins.tell("precmd", json!({ "status": status }));
        let after = if seen["watch"] == true { self.plugins.ask("ran", json!({ "status": status, "pwd": r["pwd"] })) } else { None };
        for k in ["changed", "head", "note"] {
            if let Some(x) = after.as_ref().unwrap_or(&seen).get(k) {
                r[k] = x.clone();
            }
        }
        // うしろのジョブが変えたものも、まざって見える
        if r.get("changed").is_some() {
            let jobs: Vec<u64> = JOBS.lock().map(|j| j.iter().filter(|x| x.done.is_none()).map(|x| x.id).collect()).unwrap_or_default();
            if !jobs.is_empty() {
                r["note"] = json!(format!("job {:?} was running too: some of changed may be its work (undo takes them all back)", jobs));
            }
        }
        r
    }

    /// run bg: シェルを fork した子で動かし (cd や変数はその子の中だけ)、すぐ答える。
    /// 出力は memfd に受けて、job で見る (ディスクには残さない)
    fn mcp_bg(&mut self, args: &Value) -> Value {
        let cmd = args["cmd"].as_str().unwrap_or("");
        flush();
        let (o, e) = (memfd("aish-bg-out"), memfd("aish-bg-err"));
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return json!({ "error": format!("fork: {}", super::last_err()) });
        }
        if pid == 0 {
            // 子: 自分のグループで (job の kill でまとめて止める)。標準入力は /dev/null のまま
            unsafe {
                libc::setpgid(0, 0);
                libc::dup2(o, 1);
                libc::dup2(e, 2);
                // プロトコルの口ともとの標準エラーは親のもの (子が持ったままだと、サーバーが終わってもつなぎ先が気づかない)
                for f in PROTO.iter().chain([&ERR_FD]) {
                    let fd = f.swap(-1, Ordering::Relaxed);
                    if fd > 2 {
                        libc::close(fd);
                    }
                }
            }
            // プラグインとの口も (子が持っていると、サーバーが終わってもプラグインが終わらずに残った)
            self.plugins.forget();
            room::forget();
            crate::trap::in_child(self.errtrace);
            super::jobs().clear();
            let st = self.run_source(cmd, "run");
            super::exit_shell(st);
        }
        unsafe { libc::setpgid(pid, pid) };
        watch_output(o, e, move || unsafe { libc::kill(-pid, 0) } == 0, move || {
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        });
        let id = NEXT_JOB.fetch_add(1, Ordering::Relaxed);
        let short: String = cmd.trim().chars().take(200).collect();
        if let Ok(mut js) = JOBS.lock() {
            js.push(BgJob { id, pid, out: o, err: e, cmd: short, t0: std::time::Instant::now(), done: None, seen: (0, 0), told: false });
        }
        json!({ "job": id, "pid": pid })
    }
}

fn big_hint() -> Value {
    json!(format!("wrote more than {} MiB of output: stopped. Send it to a file, or through grep / tail", max_keep()))
}

/// どちらかが max_keep をこえたか。こえたら、もう大きくならないように
fn too_big(o: i32, e: i32) -> bool {
    let big = [o, e].iter().any(|&f| {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        unsafe { libc::fstat(f, &mut st) == 0 && st.st_size > max_keep() << 20 }
    });
    if big {
        for f in [o, e] {
            unsafe { libc::fcntl(f, libc::F_ADD_SEALS, libc::F_SEAL_GROW) };
        }
    }
    big
}

/// うしろで動くものの出力の見張り: writing のあいだ見て、大きくなりすぎたら書けなくして stop
fn watch_output(o: i32, e: i32, writing: impl Fn() -> bool + Send + 'static, stop: impl FnOnce() + Send + 'static) {
    let own = |f| unsafe { libc::fcntl(f, libc::F_DUPFD_CLOEXEC, 10) };
    let (o, e) = (own(o), own(e));
    std::thread::spawn(move || {
        while writing() {
            if too_big(o, e) {
                stop();
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        for f in [o, e] {
            unsafe { libc::close(f) };
        }
    });
}

/// 動いているか (終わって、待たれるのを待つゾンビは、ちがう)
fn alive(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{}/stat", pid)).is_ok_and(|s| s.rsplit(')').next().is_some_and(|r| !matches!(r.trim_start().chars().next(), Some('Z' | 'X') | None)))
}

/// 終わったのにまだ知らせていないうしろのジョブ: "job 1 ended (status 0, 6m 45s): bin/publish.sh; job ID reads its output"
fn jobs_done() -> Option<String> {
    let mut js = JOBS.lock().ok()?;
    reap(&mut js);
    let done: Vec<String> = js
        .iter_mut()
        .filter(|j| !j.told)
        .filter_map(|j| {
            let (st, ms) = j.done?;
            j.told = true;
            let st = if st < 0 { "status unknown".to_string() } else { format!("status {}", st) };
            let cmd: String = j.cmd.lines().next().unwrap_or("").chars().take(60).collect();
            Some(format!("job {} ended ({}, {}): {}", j.id, st, dur(ms / 1000), cmd))
        })
        .collect();
    (!done.is_empty()).then(|| format!("{}; job ID reads its output", done.join("; ")))
}

/// 終わったうしろのジョブを集める
fn reap(js: &mut [BgJob]) {
    for j in js.iter_mut().filter(|j| j.done.is_none()) {
        let mut st = 0;
        let r = unsafe { libc::waitpid(j.pid, &mut st, libc::WNOHANG) };
        let ms = j.t0.elapsed().as_millis() as u64;
        if r == j.pid {
            j.done = Some((super::exit_code(st), ms));
        } else if r < 0 {
            // ほかで待たれた (aish の wait など)。終わったが、ステータスは分からない
            j.done = Some((-1, ms));
        }
    }
}

/// job: うしろのジョブの様子と出力
fn mcp_job(a: &Value) -> Value {
    let Ok(mut js) = JOBS.lock() else { return json!({ "error": "jobs are busy" }) };
    reap(&mut js);
    let Some(id) = a["id"].as_u64() else {
        let list: Vec<Value> = js
            .iter()
            .map(|j| json!({ "id": j.id, "pid": j.pid, "cmd": j.cmd, "done": j.done.is_some(), "status": j.done.map(|d| d.0), "ms": j.done.map_or(j.t0.elapsed().as_millis() as u64, |d| d.1) }))
            .collect();
        return json!({ "jobs": list });
    };
    let Some(i) = js.iter().position(|j| j.id == id) else { return json!({ "error": format!("no job {}", id) }) };
    if a["kill"].as_bool().unwrap_or(false) && js[i].done.is_none() {
        unsafe { libc::kill(-js[i].pid, libc::SIGTERM) };
    }
    // wait_ms まで、終わるのを待つ
    let end = std::time::Instant::now() + std::time::Duration::from_millis(a["wait_ms"].as_u64().unwrap_or(0).min(50_000));
    while js[i].done.is_none() && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(50));
        reap(&mut js[i..=i]);
    }
    let j = &mut js[i];
    let mut r = json!({ "id": j.id, "pid": j.pid, "done": j.done.is_some() });
    // 前に見せたところから先だけ (何度も見ても同じ出力をくりかえさない)
    let fresh = |all: String, seen: usize| -> String { all.get(seen..).map(String::from).unwrap_or(all) };
    if j.seen != (0, 0) {
        r["shown_before"] = json!(j.seen.0 + j.seen.1);
    }
    match j.done {
        Some((st, ms)) => {
            // 終わったものは見たら消す (長くて切ったものは out で読めるように残す)
            let seen = j.seen;
            if too_big(j.out, j.err) {
                r["hint"] = big_hint();
            }
            let (out, err, oid) = if seen == (0, 0) {
                finish(j.out, j.err)
            } else {
                let (o, e) = (fresh(read_all(j.out), seen.0), fresh(read_all(j.err), seen.1));
                let (o, e, id) = (cut(o, None), cut(e, None), None);
                unsafe {
                    libc::close(j.out);
                    libc::close(j.err);
                }
                (o, e, id)
            };
            r["out"] = json!(out);
            r["err"] = json!(err);
            if let Some(oid) = oid {
                r["out_id"] = json!(oid);
            }
            r["status"] = json!(st);
            r["ms"] = json!(ms);
            js.remove(i);
        }
        None => {
            let (o, e) = (read_all(j.out), read_all(j.err));
            let (no, ne) = (o.len(), e.len());
            r["out"] = json!(cut(fresh(o, j.seen.0), None));
            r["err"] = json!(cut(fresh(e, j.seen.1), None));
            j.seen = (no, ne);
            r["ms"] = json!(j.t0.elapsed().as_millis() as u64);
        }
    }
    r
}

/// 終わったものの出力を答えにする。どちらかが長ければ頭と終わりだけにして、memfd は out のために残す (番号を返す)。
/// 短ければ閉じる
fn finish(o: i32, e: i32) -> (String, String, Option<u64>) {
    let (out, err) = (read_all(o), read_all(e));
    if out.len() <= MAX_OUT && err.len() <= MAX_OUT {
        unsafe {
            libc::close(o);
            libc::close(e);
        }
        return (out, err, None);
    }
    let id = NEXT_OUT.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut sv) = SAVED.lock() {
        sv.push_back((id, o, e));
        while sv.len() > KEEP_OUT {
            if let Some((_, a, b)) = sv.pop_front() {
                unsafe {
                    libc::close(a);
                    libc::close(b);
                }
            }
        }
    }
    (cut(out, Some(id)), cut(err, Some(id)), Some(id))
}

/// out: 切った出力を、grep か行の番号で読む
fn mcp_out(a: &Value) -> Value {
    let Ok(sv) = SAVED.lock() else { return json!({ "error": "busy" }) };
    let ent = match a["id"].as_u64() {
        Some(id) => sv.iter().find(|x| x.0 == id),
        None => sv.back(),
    };
    let Some(&(id, o, e)) = ent else {
        let have: Vec<u64> = sv.iter().map(|x| x.0).collect();
        return json!({ "error": format!("no saved output {} (have: {:?}; only the last {} long outputs are kept)", a["id"], have, KEEP_OUT) });
    };
    let text = read_all(if a["err"].as_bool().unwrap_or(false) { e } else { o });
    let lines: Vec<&str> = text.lines().collect();
    let limit = a["limit"].as_u64().unwrap_or(200) as usize;
    let from = a["from"].as_u64().unwrap_or(1).max(1) as usize;
    let to = a["to"].as_u64().map_or(lines.len(), |t| (t as usize).min(lines.len()));
    let re = match (a["grep"].as_str(), a["regex"].as_bool().unwrap_or(false)) {
        (Some(g), true) => match regex::Regex::new(g) {
            Ok(r) => Some(r),
            Err(err) => return json!({ "error": format!("regex: {}", err) }),
        },
        _ => None,
    };
    let mut out = String::new();
    let mut n = 0;
    let mut more = 0;
    for (k, l) in lines.iter().enumerate().take(to).skip(from - 1) {
        let hit = match (a["grep"].as_str(), &re) {
            (_, Some(r)) => r.is_match(l),
            (Some(g), None) => l.contains(g),
            (None, _) => true,
        };
        if !hit {
            continue;
        }
        if n == limit {
            more += 1;
            continue;
        }
        out.push_str(&format!("{}: {}\n", k + 1, l));
        n += 1;
    }
    let mut r = json!({ "id": id, "lines": lines.len(), "text": out });
    if more > 0 {
        r["more"] = json!(more);
    }
    r
}

/// memfd の中身を、閉じずに (読む場所も動かさずに) ぜんぶ読む
fn read_all(fd: i32) -> String {
    let mut b = Vec::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = unsafe { libc::pread(fd, buf.as_mut_ptr() as *mut _, buf.len(), b.len() as i64) };
        if n <= 0 {
            break;
        }
        b.extend_from_slice(&buf[..n as usize]);
    }
    String::from_utf8(b).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// 見たことのある /etc/profile.d/*.sh (はじめて呼ばれたときにあるものは、もう読んだものとする: Claude Code を
/// 起こしたログインシェルの環境に入っている)
static PROFILE_SEEN: std::sync::Mutex<Option<std::collections::BTreeSet<String>>> = std::sync::Mutex::new(None);

/// 前に見たときから新しくできた /etc/profile.d/*.sh。first ならはじめてのときだけいまあるものを覚える (空を返す)
fn profile_new(first: bool) -> Vec<String> {
    let now: std::collections::BTreeSet<String> = std::fs::read_dir("/etc/profile.d")
        .map(|d| d.flatten().map(|e| e.path().display().to_string()).filter(|p| p.ends_with(".sh")).collect())
        .unwrap_or_default();
    let Ok(mut seen) = PROFILE_SEEN.lock() else { return vec![] };
    if first && seen.is_some() {
        return vec![];
    }
    let new = match seen.as_ref() {
        Some(s) => now.difference(s).cloned().collect(),
        None => vec![],
    };
    *seen = Some(now);
    new
}

/// 長ければ頭 (1/3) と終わり (2/3) だけ。行の切れ目で切り、切った行の数と、out で読むための番号を書く
fn cut(s: String, id: Option<u64>) -> String {
    if s.len() <= MAX_OUT {
        return s;
    }
    let mut head = floor(&s, MAX_OUT / 3);
    if let Some(k) = s[..head].rfind('\n') {
        head = k + 1;
    }
    let mut tail = ceil(&s, s.len() - MAX_OUT * 2 / 3);
    if let Some(k) = s[tail..].find('\n') {
        tail += k + 1;
    }
    let lines = s[head..tail].matches('\n').count();
    let how = id.map_or(String::new(), |i| format!(". read it with the out tool: {{\"id\": {}, \"grep\": \"...\"}} or from/to", i));
    format!("{}... ({} lines, {} bytes cut{}) ...\n{}", &s[..head], lines, tail - head, how, &s[tail..])
}

/// 答えを読む形にする (Claude が読む content の text)。プロトコルとしての答えは structuredContent の JSON のまま。
/// 出力や文書 (out err text) は JSON の中にエスケープせずにそのまま出し、ほかのものは終わりに 1 行の JSON で。
/// grep の matches はファイルごとにまとめる: パスの行のあとに 1 行に 1 つ (n line: text、前後の行は n のかわりに -)。
/// where と outline の items も 1 行に 1 つ
pub fn render(r: &Value) -> String {
    let Some(o) = r.as_object() else { return r.to_string() };
    // aiwatch のお知らせ (mcp_call が添える) は、答えのあとに [aiwatch] の行で
    let Some(notes) = o.get("aiwatch").and_then(|v| v.as_array()) else { return render_body(r, o) };
    let mut rest = o.clone();
    rest.remove("aiwatch");
    let mut s = render_body(&Value::Object(rest.clone()), &rest);
    if !s.is_empty() && !s.ends_with('\n') {
        s.push('\n');
    }
    for n in notes {
        s.push_str(&format!("[aiwatch] {}\n", n.as_str().unwrap_or("")));
    }
    s
}

fn render_body(r: &Value, o: &serde_json::Map<String, Value>) -> String {
    let mut s = String::new();
    let mut meta = serde_json::Map::new();
    let mut files = false;
    for (k, v) in o {
        match (k.as_str(), v) {
            ("out" | "text", Value::String(t)) => s.push_str(t),
            ("err", Value::String(_)) => {}
            // where と outline (aish-map) の items: 1 行に 1 つ。where は path:line kind name: text、
            // outline は字下げして line kind name (JSON のままより短く、grep の答えと同じように読める)
            ("items", Value::Array(items)) if items.iter().all(|i| i["line"].is_u64() && i["name"].is_string()) => {
                for i in items {
                    let (line, kind, name) = (i["line"].as_u64().unwrap_or(0), i["kind"].as_str().unwrap_or(""), i["name"].as_str().unwrap_or(""));
                    match i["path"].as_str() {
                        Some(p) => {
                            s.push_str(&format!("{}:{} {} {}: {}\n", p, line, kind, name, i["text"].as_str().unwrap_or("").trim()));
                            // where の body: 定義の中身 (read と同じ形)
                            if let Some(b) = i["body"].as_str() {
                                s.push_str(b);
                            }
                        }
                        None => s.push_str(&format!("{}{} {} {}\n", "  ".repeat(i["indent"].as_u64().unwrap_or(0) as usize), line, kind, name)),
                    }
                }
            }
            // each の changed も grep の matches と同じ形で (skipped はそのまま JSON に)
            ("matches" | "changed", Value::Array(ms)) if ms.iter().all(|m| m["path"].is_string() && m["line"].is_u64()) => {
                let mut last = "";
                for m in ms {
                    let path = m["path"].as_str().unwrap_or("");
                    if path != last {
                        s.push_str(path);
                        s.push('\n');
                        last = path;
                    }
                    let n = m["n"].as_u64().map_or("-".to_string(), |n| n.to_string());
                    s.push_str(&format!("{} {}: {}\n", n, m["line"], m["text"].as_str().unwrap_or("")));
                }
            }
            // read の paths と edit の edits (いくつものファイル) の files: ファイルごとに path と残り (lines、error など) の
            // 1 行、そのあと中身 (1 つのときと同じ形)。JSON の文字列のままだと改行もタブも \n \t になって読めない
            // (aish-fix と aish-pkg の files はファイルの名前の一覧なので、そのまま JSON に)
            ("files", Value::Array(fs)) if !fs.is_empty() && fs.iter().all(|f| f["path"].is_string()) => {
                files = true;
                for f in fs {
                    let mut rest = f.as_object().cloned().unwrap_or_default();
                    let text = rest.remove("text");
                    s.push_str(rest.remove("path").as_ref().and_then(|p| p.as_str()).unwrap_or(""));
                    if !rest.is_empty() {
                        s.push(' ');
                        s.push_str(&Value::Object(rest).to_string());
                    }
                    s.push('\n');
                    if let Some(Value::String(t)) = &text {
                        s.push_str(t);
                        if !t.ends_with('\n') {
                            s.push('\n');
                        }
                    }
                }
            }
            // 空の一覧 (skipped: [] など) は何も伝えないので出さない
            (_, Value::Array(a)) if a.is_empty() => {}
            // grep の engine (rg か aish か) と、切れていない truncated: false も
            ("engine", _) | ("truncated", Value::Bool(false)) => {}
            _ => {
                meta.insert(k.clone(), v.clone());
            }
        }
    }
    // out と text のないもの (edit の答えなど) は、いままでどおり JSON だけ
    if s.is_empty() && !files && !o.contains_key("out") && !o.contains_key("text") && !o.contains_key("matches") && !o.contains_key("items") && !o.contains_key("changed") {
        return r.to_string();
    }
    if !s.is_empty() && !s.ends_with('\n') {
        s.push('\n');
    }
    if let Some(e) = o.get("err").and_then(|e| e.as_str()).filter(|e| !e.is_empty()) {
        s.push_str("[err]\n");
        s.push_str(e);
        if !e.ends_with('\n') {
            s.push('\n');
        }
    }
    // 残りがなければ {} は出さない
    if !meta.is_empty() {
        s.push_str(&Value::Object(meta).to_string());
    }
    s
}

/// run の答えを短く (読む形のときだけ。--json はそのまま): pwd は前の答えから変わったときだけ、ms は 1 秒からだけ
fn quiet(mut r: Value) -> Value {
    static LAST_PWD: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    if JSON.load(Ordering::Relaxed) {
        return r;
    }
    let Some(o) = r.as_object_mut() else { return r };
    if let (Some(p), Ok(mut last)) = (o.get("pwd").and_then(|p| p.as_str()).map(String::from), LAST_PWD.lock()) {
        if *last == p {
            o.remove("pwd");
        } else {
            *last = p;
        }
    }
    if o.get("ms").and_then(|m| m.as_u64()).is_some_and(|m| m < 1000) {
        o.remove("ms");
    }
    r
}

/// シェルの tool のため: 読む形の本文と、残り (JSON の 1 行。標準エラーへ) を分けて
pub fn render_split(r: &Value) -> (String, String) {
    // 本文のない答え (edit など) は JSON のまま本文に
    let s = render(r);
    match s.rsplit_once('\n') {
        Some((text, meta)) if meta.starts_with('{') => (format!("{}\n", text), meta.to_string()),
        _ => (s, String::new()),
    }
}

/// つながったときに知らせる、この aios のこと: 気になるところ (aios health の warn と crit) と、砂場の中なら書けるところ。
/// AI が、何も呼ばないうちから知っているように。aios のコマンドのないところ (開発のマシン) では空。
/// 長くしない: Claude Code は instructions を 2048 文字で切る
fn briefing() -> String {
    let clip = |t: &str, n: usize| -> String { if t.chars().count() > n { t.chars().take(n).chain(['…']).collect() } else { t.to_string() } };
    let mut s = String::new();
    if let Some(h) = health() {
        let bad: Vec<String> = h["checks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| matches!(c["status"].as_str(), Some("warn" | "crit")))
            .map(|c| {
                let f = |k: &str| c[k].as_str().unwrap_or("");
                let hint = if f("hint").is_empty() { String::new() } else { format!(" → {}", f("hint")) };
                format!("\n- {} {}: {}", f("status"), f("name"), clip(&format!("{}{}", f("what"), hint), 160))
            })
            .collect();
        s.push_str("\n\nつながったときの aios (aios health): ");
        if bad.is_empty() {
            s.push_str("気になるところはありません。");
        } else {
            s.push_str(&format!("気になるところが {} つあります。{}", bad.len(), bad.iter().take(4).cloned().collect::<String>()));
        }
        if let Some(w) = sandboxed() {
            s.push_str(&format!("\naish は砂場 (aibox) の中です: 書けるのは {} の下だけで、sudo は効きません。root のする操作 (サービス、パッケージ、設定) は aios do で。", clip(&w, 200)));
        }
    }
    s
}

/// aios health --json。aios がないか、2 秒で答えなければ None (つながるのを待たせない)
fn health() -> Option<Value> {
    let mut c = std::process::Command::new("aios").args(["health", "--json"]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().ok()?;
    let mut o = c.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = std::io::Read::read_to_end(&mut o, &mut b);
        let _ = tx.send(b);
    });
    let b = rx.recv_timeout(std::time::Duration::from_secs(2));
    if b.is_err() {
        let _ = c.kill();
    }
    // 終わりの番号は見たて (warn 1、crit 2) なので見ない
    let _ = c.wait();
    serde_json::from_slice(&b.ok()?).ok()
}

/// 砂場の中なら、書けるところ (aibox の AIBOX_WRITE。なければ「決まったところ」)
fn sandboxed() -> Option<String> {
    let st = std::fs::read_to_string("/proc/self/status").ok()?;
    let n: u32 = st.lines().find_map(|l| l.strip_prefix("Landlock:"))?.trim().parse().ok()?;
    if n == 0 {
        return None;
    }
    Some(std::env::var("AIBOX_WRITE").ok().filter(|w| !w.is_empty()).map(|w| w.replace(':', ", ")).unwrap_or_else(|| "the directories it was given".into()))
}

static RELOAD_WARN: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// 入れかわるときの引数 (RC は絶対パスにしたもの)
static ARGS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// 入れかわったあとの最初の答えに、そう書く
static RELOADED: AtomicBool = AtomicBool::new(false);

/// aiwatch がいま見つけているもの (/run/aiwatch.json の active) のうち、まだ知らせていないもの。
/// 1 つに 1 行: "kind: msg (pid N, tid N) — aish-sys の watch ツールで"。同じプロセスの同じことは、1 度だけ
/// (ゲームのスレッドなど、出たり消えたりをくり返すものが、どの答えにも並ばないように)
fn aiwatch_news() -> Option<Vec<String>> {
    static TOLD: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let text = std::fs::read_to_string("/run/aiwatch.json").ok()?;
    let state: Value = serde_json::from_str(text.trim()).ok()?;
    let mut told = TOLD.lock().ok()?;
    let mut news = Vec::new();
    for v in state["active"].as_array()? {
        let id = match v["pid"].as_u64() {
            Some(p) => format!("{}:{}", v["kind"].as_str().unwrap_or(""), p),
            None => format!("{}:{}:{}", v["kind"].as_str().unwrap_or(""), v["tid"], v["t"]),
        };
        if told.contains(&id) {
            continue;
        }
        told.push(id);
        let who = match (v["pid"].as_u64(), v["tid"].as_u64()) {
            (Some(p), Some(t)) => format!(" (pid {}, tid {})", p, t),
            (Some(p), None) => format!(" (pid {})", p),
            _ => String::new(),
        };
        news.push(format!("{}: {}{} — see the watch tool", v["kind"].as_str().unwrap_or("?"), v["msg"].as_str().unwrap_or(""), who));
    }
    if told.len() > 256 {
        let n = told.len() - 256;
        told.drain(..n);
    }
    if news.is_empty() { None } else { Some(news) }
}

/// 同じ引数で自分を exec しなおす。プロトコルの fd を 0 と 1 に戻し、読みかけのもの (pending) は環境変数でわたす。
/// プラグインは閉じた標準入力で終わり、新しいほうがまた起こす。しくじったら、そのまま古いほうで続ける
fn reload(pending: &str, reader: &mut std::io::BufReader<std::fs::File>, out: &std::fs::File) {
    use std::os::fd::AsRawFd;
    let exe = STARTED.get().map(|s| s.1.clone()).unwrap_or_default();
    let args: Vec<CString> = ARGS.get().cloned().unwrap_or_default().iter().map(|a| cstr(a)).collect();
    let mut argv: Vec<*const libc::c_char> = args.iter().map(|a| a.as_ptr()).collect();
    argv.push(std::ptr::null());
    set_env("AISH_MCP_PENDING", pending);
    unsafe {
        std::env::set_var("AISH_MCP_RESUMED", "1");
        // AISH_MCP は mcp() がまたつける。ほかの子のための環境はそのまま
        std::env::remove_var("AISH_MCP");
        libc::dup2(reader.get_ref().as_raw_fd(), 0);
        libc::dup2(out.as_raw_fd(), 1);
        libc::execv(cstr(&exe).as_ptr(), argv.as_ptr());
        // しくじった: 戻す
        let null = libc::open(cstr("/dev/null").as_ptr(), libc::O_RDWR);
        libc::dup2(null, 0);
        libc::close(null);
        libc::dup2(2, 1);
        std::env::remove_var("AISH_MCP_PENDING");
        std::env::remove_var("AISH_MCP_RESUMED");
        std::env::set_var("AISH_MCP", "1");
    }
}

/// 秒を "1h 2m 3s" に
fn dur(s: u64) -> String {
    match s {
        0..60 => format!("{}s", s),
        60..3600 => format!("{}m {}s", s / 60, s % 60),
        _ => format!("{}h {}m", s / 3600, s / 60 % 60),
    }
}

/// aish のソース: user/src/bin/aish/ と、そこから #[path = "..."] で入れるもの。user/src のほかのプログラム
/// (aipkg.rs など) は aish に入らないので見ない (前は user/src を全部見て、aipkg を直すと aish が古いと言っていた)
fn aish_sources(src: &str) -> Vec<String> {
    let dir = format!("{}/user/src/bin/aish", src);
    let mut v = vec![dir.clone()];
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        for l in std::fs::read_to_string(e.path()).unwrap_or_default().lines() {
            if let Some(p) = l.trim().strip_prefix("#[path = \"").and_then(|r| r.split('"').next()) {
                v.push(format!("{}/{}", dir, p));
            }
        }
    }
    v
}

/// ディレクトリの下でいちばん新しく変えたファイル (1970 からの秒, パス)。ファイルならそれの
fn newest(dir: &std::path::Path) -> Option<(u64, String)> {
    let m = std::fs::metadata(dir).ok()?;
    if !m.is_dir() {
        return m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| (d.as_secs(), dir.display().to_string()));
    }
    let mut best: Option<(u64, String)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let Ok(m) = e.metadata() else { continue };
        let found = if m.is_dir() {
            newest(&e.path())
        } else {
            m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| (d.as_secs(), e.path().display().to_string()))
        };
        if found.as_ref().is_some_and(|f| best.as_ref().is_none_or(|b| f.0 > b.0)) {
            best = found;
        }
    }
    best
}

/// src の下で動いている cargo (bin/aish-mcp.sh がうしろでビルドしているもの)
fn building(src: &str) -> Vec<i32> {
    let Ok(rd) = std::fs::read_dir("/proc") else { return Vec::new() };
    rd.flatten()
        .filter_map(|e| e.file_name().to_string_lossy().parse::<i32>().ok())
        .filter(|pid| std::fs::read_to_string(format!("/proc/{}/comm", pid)).is_ok_and(|c| c.trim() == "cargo"))
        .filter(|pid| std::fs::read_link(format!("/proc/{}/cwd", pid)).is_ok_and(|d| d.starts_with(src)))
        .collect()
}

fn send(out: &mut std::fs::File, v: &Value) {
    let mut s = v.to_string();
    s.push('\n');
    let _ = out.write_all(s.as_bytes());
}

/// memfd を File で (部屋の aish の標準エラー)
pub fn memfile(name: &str) -> std::fs::File {
    unsafe { std::fs::File::from_raw_fd(memfd(name)) }
}

fn have_aibox() -> bool {
    std::env::var("PATH").unwrap_or_default().split(':').any(|d| std::path::Path::new(d).join("aibox").is_file())
}

fn memfd(name: &str) -> i32 {
    unsafe { libc::memfd_create(cstr(name).as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) }
}


fn floor(s: &str, mut i: usize) -> usize {
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil(s: &str, mut i: usize) -> usize {
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// 自分の子と孫を止める (/proc/N/stat の親をたどる)。keep とその下は残す
fn kill_children(keep: &[i32]) {
    let me = unsafe { libc::getpid() };
    let mut parent = std::collections::HashMap::new();
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for e in rd.flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>() else { continue };
            let Ok(st) = std::fs::read_to_string(format!("/proc/{}/stat", pid)) else { continue };
            // "pid (comm) state ppid ..." (comm に空白や ) があってもよいように、最後の ) から)
            let Some(rest) = st.rfind(')').map(|i| &st[i + 1..]) else { continue };
            if let Some(pp) = rest.split_whitespace().nth(1).and_then(|x| x.parse::<i32>().ok()) {
                parent.insert(pid, pp);
            }
        }
    }
    for (&pid, _) in parent.iter() {
        // pid から上へたどって、keep を通らずに自分に着けば、自分の下
        let mut p = pid;
        let mut mine = false;
        for _ in 0..64 {
            if keep.contains(&p) {
                break;
            }
            match parent.get(&p) {
                Some(&pp) if pp == me => {
                    mine = true;
                    break;
                }
                Some(&pp) if pp > 1 => p = pp,
                _ => break,
            }
        }
        if mine && pid != me {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}
