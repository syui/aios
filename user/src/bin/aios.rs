// aios: aios を把握・設定・操作するコマンド (doc/tools.md)
//   aios                       様子をロゴといっしょに出す (neofetch のようなもの)。/etc/motd があれば、あとにそれも。
//                              起動のときは motd.service が動かす
//   aios health [--json]       いまの見たて (aios get health の短い形): 1 つ 1 行の status と何が、warn か crit には
//                              次に使う道具。終わりの番号は ok と info は 0、warn は 1、crit は 2
//   aios get [PATH] [--json]   状態の木 (health host kernel mem disk proc service pkg net user boot log)。
//                              PATH は点でつなぐ (kernel.cpus、service.sshd.active)。ふだんは PATH = 値 の行
//   aios crash [N|NAME] [-p PID] [--json]
//                              落ちた (フォールトや abort で終わった) プログラム: なぜ、どの関数のどの行で (crashcmd.rs)
//   aios log [WORD] [--since T] [-k KIND] [--bad] [--json]
//                              いつ、何が起きたか: 起動、サービスのはじまりとしくじり、パッケージ、/etc の変わったもの、
//                              落ちたプログラムなどを、時刻の順の 1 本に (events.rs、logcmd.rs)
//   aios why [SERVICE] [--json]
//                              サービスがなぜしくじっているか: いつまで動いていて、そのあと何が変わったか
//   aios do OP ...  [--json]   aiosd (root で動く) に頼んで変える。root と wheel の人だけ:
//                                service start|stop|restart|enable|disable NAME
//                                pkg install|remove NAME... / pkg upgrade / pkg refresh / pkg undo [RUN] [NAME...]
//                                reboot / poweroff / ping
//   aios diff                  /etc/aios.json (望む状態) といまのちがいと、そろえる手順 (読むだけ)
//   aios apply                 /etc/aios.json のとおりにそろえる (aiosd に頼む)
//   aios apply --confirm N     ファイアウォールを変えるなら、N 秒のうちに aios confirm がなければ前の決まりにもどす
//   aios confirm               いまのファイアウォールでよい (もどすのをやめる)
//   aios rollback              ひとつ前の apply の設定に戻す (aiosd に頼む)
//   aios history [N]           apply の記録
//   aios config                いまの状態を aios.json の形で (はじめて作るとき: aios config | sudo tee /etc/aios.json)
//   aios src                   aios のソースを /usr/src/aios に (なければ git clone、あれば git pull。wheel の人)
//   aios build kernel          /usr/src/aios のカーネルをビルドして target/Image に (起動できる形)
//   aios install kernel [IMAGE|aikernel-*.pkg.tar.zst] | --revert
//                              新しいカーネルを試す (aiosd に頼む。systemd-boot と同じ boot counting)。起動できたら
//                              /boot/Image になり、前のものは起動の一覧の「previous kernel」。--revert は試すのを
//                              やめる (試していなければ /boot/Image と /boot/Image.prev を入れかえる)
//   aios build pkg NAME|DIR [-o DIR]
//                              PKGBUILD からパッケージを作る (NAME は /usr/src/aios/pkg/*/NAME)。できたものは
//                              いまのディレクトリ (-o で変える) に。作業は ~/.cache/ai.syui.os/build/NAME
//   aios install pkg FILE...   作ったパッケージを入れる (aiosd が aipkg -U で)
//   aios tune NAME=V1,V2,... [-n N] [--apply] [--json] -- CMD...
//                              カーネルの値 (sysctl) を順に変えて CMD を N 回 (既定 3) ずつ動かし、かかった時間の
//                              まんなかでくらべる。終わったら元の値に戻す。--apply でいちばん速かった値を
//                              /etc/aios.json の sysctl に書いて aios apply する (root)
//   aios net [HOST[:PORT] | URL | :PORT] [--json] [-t SEC]
//                              つながるか。だめなら、口、番地、道、ゲートウェイ、DNS、つなぐ、TLS、HTTP のどこで止まっているか
//                              (netcheck.rs)。:PORT は、この機械のそのポートをだれが聞いているか
//   aios mcp [-q] [DIR] | mcp -r [DIR] | mcp -u [DIR]
//                              MCP サーバー (Claude の /etc/claude-code/managed-mcp.json と、自分で足す
//                              ~/.config/ai.syui.os/mcp.json) を mcpfs で DIR (既定 ~/mcp) にマウントする / しなおす / 外す
//                              (mcp.rs。ログインのとき /etc/profile.d/aios-mcp.sh が)
#[path = "../lib/config.rs"]
mod config;
#[path = "../lib/crashcmd.rs"]
mod crashcmd;
#[path = "../lib/http.rs"]
#[allow(dead_code)]
mod http;
#[path = "../lib/image.rs"]
mod image;
#[path = "../lib/mcp.rs"]
mod mcp;
#[path = "../lib/mkpkg.rs"]
mod mkpkg;
#[path = "../lib/netcheck.rs"]
mod netcheck;
#[path = "../lib/netif.rs"]
#[allow(dead_code)]
mod netif;
#[path = "../lib/sysctl.rs"]
mod sysctl;
#[path = "../lib/place.rs"]
mod place;
#[path = "../lib/state.rs"]
mod state;
#[path = "../lib/tls.rs"]
#[allow(dead_code)]
mod tls;
#[path = "../lib/trial.rs"]
mod trial;
#[path = "../lib/unit.rs"]
mod unit;
#[path = "../lib/logcmd.rs"]
mod logcmd;
#[path = "../lib/when.rs"]
mod when;
#[path = "../lib/unwind.rs"]
mod unwind;
use state::crash;

use std::fs;

const LOGO: &str = "\
⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⢠⡄⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀
⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⢠⣿⣿⡄⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀
⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⢠⣿⣿⣿⣿⡄⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀
⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⣀⣤⣿⣿⣿⣿⣿⣿⣤⣀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀
⠀⠀⠀⠀⠀⠀⠀⠀⣠⣾⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣷⣄⠀⠀⠀⠀⠀⠀⠀⠀
⠀⠀⠀⠀⠀⠀⠀⣼⣿⣿⣿⠟⠉⠀⠀⠀⠀⠉⠻⣿⣿⣿⣧⠀⠀⠀⠀⠀⠀⠀
⠀⠀⠀⠀⠀⠀⢸⣿⣿⣿⠃⠀⠀⠀⠀⠀⠀⠀⠀⠘⣿⣿⣿⡇⠀⠀⠀⠀⠀⠀
⠀⠀⠀⠀⠀⠀⢸⣿⣿⣿⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⣿⣿⣿⡇⠀⠀⠀⠀⠀⠀
⠀⠀⠀⠀⠀⢀⣾⣿⣿⣿⡄⠀⠀⠀⠀⠀⠀⠀⠀⢠⣿⣿⣿⣷⡀⠀⠀⠀⠀⠀
⠀⠀⠀⠀⣠⣿⣿⣿⣿⣿⣿⣦⣀⠀⠀⠀⠀⣀⣴⣿⣿⣿⣿⣿⣿⣄⠀⠀⠀⠀
⠀⠀⢀⣼⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣧⡀⠀⠀
⠀⠀⠈⠁⠀⠀⠀⠀⠀⠀⠉⠛⠿⠿⠿⠿⠿⠿⠛⠉⠀⠀⠀⠀⠀⠀⠈⠁⠀⠀";

const YELLOW: &str = "\x1b[33m";
const BOLD: &str = "\x1b[1;33m";
const RESET: &str = "\x1b[0m";

fn main() {
    // 読み手のいないパイプに書いたら (| head など)、ほかのコマンドと同じように静かに終わる
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => info(),
        Some("get") => get(&args[1..]),
        Some("health") => health(&args[1..]),
        Some("crash") => crashcmd::main(&args[1..]),
        Some("log") => logcmd::log(&args[1..]),
        Some("why") => logcmd::why(&args[1..]),
        Some("net") => netcheck::main(&args[1..]),
        Some("top") => top(args.get(1).and_then(|n| n.parse().ok()).unwrap_or(10)),
        Some("do") => do_(&args[1..]),
        Some("diff") => diff(),
        Some("apply") => {
            let mut req = serde_json::json!({ "op": "apply" });
            if let Some(i) = args.iter().position(|a| a == "--confirm") {
                match args.get(i + 1).and_then(|n| n.parse::<u64>().ok()) {
                    Some(n) => req["confirm"] = serde_json::json!(n),
                    None => usage(2),
                }
            }
            send(req, args.iter().any(|a| a == "--json"))
        }
        Some("confirm") => send(serde_json::json!({ "op": "confirm" }), args.iter().any(|a| a == "--json")),
        Some("rollback") => send(serde_json::json!({ "op": "rollback" }), args.iter().any(|a| a == "--json")),
        Some("history") => history(args.get(1)),
        Some("src") => src(),
        Some("build") if args.get(1).map(String::as_str) == Some("kernel") => build_kernel(),
        Some("install") if args.get(1).map(String::as_str) == Some("kernel") => install_kernel(args.get(2)),
        Some("build") if args.get(1).map(String::as_str) == Some("pkg") => build_pkg(&args[2..]),
        Some("install") if args.get(1).map(String::as_str) == Some("pkg") => install_pkg(&args[2..]),
        Some("tune") => tune(&args[1..]),
        Some("mcp") => mcp::main(&args[1..]),
        Some("config") => println!("{}", serde_json::to_string_pretty(&config::export()).unwrap_or_default()),
        Some("-h" | "--help" | "help") => usage(0),
        Some(c) => {
            eprintln!("aios: unknown command {}", c);
            usage(2)
        }
    }
}

fn usage(code: i32) -> ! {
    eprintln!("usage: aios                       様子 (ロゴつき)");
    eprintln!("       aios get [PATH] [--json]   状態の木 ({})", state::ROOTS.join(" "));
    eprintln!("       aios top [N]               CPU をいちばん使っているプロセス N 個 (aios get proc を CPU の順に)");
    eprintln!("       aios crash [N|NAME] [--json]   落ちたプログラム: なぜ、どの関数のどの行で");
    eprintln!("       aios log [WORD] [--since T] [-k KIND] [--bad]   いつ、何が起きたか (時刻の順の 1 本)");
    eprintln!("       aios why [SERVICE]         サービスがなぜしくじっているか: いつまで動いていて、何が変わったか");
    eprintln!("       aios net [HOST[:PORT] | URL | :PORT]   つながるか。だめなら、どこで止まっているか");
    eprintln!("       aios do service start|stop|restart|enable|disable NAME");
    eprintln!("       aios do pkg install|remove NAME... | pkg upgrade | pkg refresh | pkg undo [RUN] [NAME...]");
    eprintln!("       aios do reboot | poweroff | ping   (aiosd に頼む。root と wheel の人だけ)");
    eprintln!("       aios diff | apply [--confirm N] | confirm | rollback | history [N] | config   (/etc/aios.json)");
    eprintln!("       aios src | build kernel | install kernel [IMAGE|PACKAGE] | install kernel --revert   (改造)");
    eprintln!("       aios build pkg NAME|DIR [-o DIR] | install pkg FILE...   (パッケージ)");
    eprintln!("       aios tune NAME=V1,V2,... [-n N] [--apply] [--json] -- CMD...   (sysctl の値をくらべる。root)");
    eprintln!("       aios mcp [-q|-r|-u] [DIR]   MCP サーバー (Claude のものと ~/.config/ai.syui.os/mcp.json) を mcpfs で DIR (既定 ~/mcp) に");
    std::process::exit(code)
}

/// aios top [N]: CPU の時間 (起動からの秒) の多い順
fn top(n: usize) {
    let Some(serde_json::Value::Array(mut ps)) = state::collect("proc") else { return };
    ps.sort_by(|a, b| b["cpu_s"].as_f64().partial_cmp(&a["cpu_s"].as_f64()).unwrap_or(std::cmp::Ordering::Equal));
    println!("   pid  cpu s      rss  cmd");
    for p in ps.iter().take(n) {
        let cmd = p["cmd"].as_str().filter(|c| !c.is_empty()).map(str::to_string).unwrap_or_else(|| format!("[{}]", p["name"].as_str().unwrap_or("?")));
        println!("{:>6} {:>6.1} {:>7}K  {}", p["pid"].as_u64().unwrap_or(0), p["cpu_s"].as_f64().unwrap_or(0.0), p["rss_kib"].as_u64().unwrap_or(0), cmd.chars().take(60).collect::<String>());
    }
}

/// aios get [PATH] [--json]
/// aios health: 見たて (state.rs の health) を 1 つ 1 行で。終わりの番号でも知らせる (ok / info 0、warn 1、crit 2)
fn health(args: &[String]) {
    let h = state::collect("health").unwrap_or_default();
    if args.iter().any(|a| a == "--json") {
        println!("{}", serde_json::to_string_pretty(&h).unwrap_or_default());
    } else {
        for c in h["checks"].as_array().into_iter().flatten() {
            println!("{:<5} {:<9} {}", c["status"].as_str().unwrap_or("?"), c["name"].as_str().unwrap_or("?"), c["what"].as_str().unwrap_or(""));
            if let Some(hint) = c["hint"].as_str() {
                println!("{:<15} → {}", "", hint);
            }
        }
        println!("{}: {}", h["status"].as_str().unwrap_or("?"), h["summary"].as_str().unwrap_or(""));
    }
    std::process::exit(match h["status"].as_str() {
        Some("crit") => 2,
        Some("warn") => 1,
        _ => 0,
    });
}

fn get(args: &[String]) {
    let as_json = args.iter().any(|a| a == "--json");
    let path = args.iter().find(|a| !a.starts_with('-')).map(String::as_str).unwrap_or("");
    let keys: Vec<&str> = path.split('.').filter(|k| !k.is_empty()).collect();
    // 一番上だけ集める (proc や service を見ないときは、それを集めない)
    let tree = match keys.first() {
        None => state::collect_all(),
        Some(r) => match state::collect(r) {
            Some(v) => serde_json::json!({ *r: v }),
            None => {
                eprintln!("aios get: {}: not found (one of: {})", r, state::ROOTS.join(" "));
                std::process::exit(1);
            }
        },
    };
    let Some(v) = state::select(&tree, &keys) else {
        eprintln!("aios get: {}: not found", path);
        std::process::exit(1);
    };
    if as_json {
        println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    } else if v.is_object() || v.is_array() {
        let mut lines = Vec::new();
        state::flatten(path, v, &mut lines);
        for l in lines {
            println!("{}", l);
        }
    } else {
        println!("{}", v.as_str().map(String::from).unwrap_or_else(|| v.to_string()));
    }
}

/// aios do: aiosd に 1 つ頼んで、答えを出す
fn do_(args: &[String]) {
    let as_json = args.iter().any(|a| a == "--json");
    let w: Vec<&str> = args.iter().filter(|a| !a.starts_with("--")).map(String::as_str).collect();
    let req = match w.as_slice() {
        ["service", action, name] => serde_json::json!({ "op": "service", "action": action, "name": name }),
        ["pkg", action, names @ ..] => serde_json::json!({ "op": "pkg", "action": action, "names": names }),
        [p @ ("reboot" | "poweroff")] => serde_json::json!({ "op": "power", "action": p }),
        ["ping"] => serde_json::json!({ "op": "ping" }),
        _ => usage(2),
    };
    let (line, r) = ask(&req);
    if as_json {
        println!("{}", line.trim_end());
    } else {
        if let Some(o) = r["out"].as_str() {
            print!("{}", o);
        }
        if let Some(e) = r["err"].as_str() {
            eprint!("{}{}", e, if e.ends_with('\n') || e.is_empty() { "" } else { "\n" });
        }
        if req["op"] == "ping" {
            println!("aiosd {} (uid {}, {})", r["version"].as_str().unwrap_or("?"), r["uid"], if r["allowed"] == true { "can change" } else { "read only" });
        }
    }
    std::process::exit(if r["ok"] == true { 0 } else { r["status"].as_i64().filter(|s| *s > 0).unwrap_or(1) as i32 });
}

/// aiosd に 1 つ頼む (1 行の JSON を送り、1 行の答え)
fn ask(req: &serde_json::Value) -> (String, serde_json::Value) {
    use std::io::{BufRead, BufReader, Write};
    let mut c = match std::os::unix::net::UnixStream::connect("/run/aiosd.sock") {
        Ok(c) => c,
        Err(e) => {
            eprintln!("aios: /run/aiosd.sock: {} (sudo systemctl enable --now aiosd)", e);
            std::process::exit(1);
        }
    };
    let mut line = String::new();
    if writeln!(c, "{}", req).is_err() || BufReader::new(&c).read_line(&mut line).is_err() || line.is_empty() {
        eprintln!("aios: aiosd did not answer");
        std::process::exit(1);
    }
    let r = serde_json::from_str(&line).unwrap_or_default();
    (line, r)
}

/// 手順を 1 行ずつ
fn show_steps(steps: &[serde_json::Value]) {
    for s in steps {
        let mark = match s["ok"].as_bool() {
            Some(true) => "ok   ",
            Some(false) => "FAIL ",
            None => "",
        };
        println!("{}{}: {} -> {}   ({})", mark, s["what"].as_str().unwrap_or(""), s["from"].as_str().unwrap_or(""), s["to"].as_str().unwrap_or(""), s["do"].as_str().unwrap_or(""));
        if s["ok"] == false
            && let Some(o) = s["out"].as_str()
        {
            for l in o.lines().rev().take(5).collect::<Vec<_>>().into_iter().rev() {
                println!("       {}", l);
            }
        }
    }
}

/// apply / rollback を aiosd に頼む
fn send(req: serde_json::Value, as_json: bool) {
    let (line, r) = ask(&req);
    if as_json {
        println!("{}", line.trim_end());
    } else if let Some(e) = r["err"].as_str() {
        eprintln!("aios: {}", e);
    } else if let Some(n) = r.get("confirmed") {
        println!("aios: firewall of record {} confirmed (it stays)", n);
    } else {
        let steps = r["steps"].as_array().cloned().unwrap_or_default();
        if steps.is_empty() {
            println!("aios: nothing to do (already as /etc/aios.json says)");
        }
        show_steps(&steps);
        println!("(record {}: aios history {})", r["n"], r["n"]);
        if let Some(s) = r["revert_in_s"].as_u64() {
            println!("aios: the new firewall is reverted in {} s unless you run: aios confirm", s);
        }
    }
    std::process::exit(if r["ok"] == true { 0 } else { 1 });
}

/// aios tune NAME=V1,V2,... [-n N] [--apply] [--json] -- CMD...
/// sysctl の値ごとに CMD を N 回動かして、かかった時間のまんなか (ms) でくらべる
fn tune(args: &[String]) {
    let die = |m: String| -> ! {
        eprintln!("aios tune: {}", m);
        std::process::exit(1)
    };
    let sep = args.iter().position(|a| a == "--").unwrap_or_else(|| die("give the command after -- (aios tune NAME=V1,V2 -- CMD)".into()));
    let (opts, cmd) = (&args[..sep], args[sep + 1..].join(" "));
    if cmd.trim().is_empty() {
        die("no command after --".into());
    }
    let mut spec = None;
    let (mut n, mut apply, mut as_json) = (3usize, false, false);
    let mut it = opts.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-n" => n = it.next().and_then(|x| x.parse().ok()).filter(|&x| x > 0).unwrap_or_else(|| die("-n: give a number".into())),
            "--apply" => apply = true,
            "--json" => as_json = true,
            s if s.contains('=') => spec = Some(s.to_string()),
            s => die(format!("{}: unknown", s)),
        }
    }
    let spec = spec.unwrap_or_else(|| die("give NAME=V1,V2,...".into()));
    let (name, vals) = spec.split_once('=').unwrap_or_else(|| die("give NAME=V1,V2,...".into()));
    let vals: Vec<&str> = vals.split(',').filter(|v| !v.is_empty()).collect();
    if vals.is_empty() {
        die("no values".into());
    }
    let orig = sysctl::get(name).unwrap_or_else(|e| die(e));
    // とちゅうで止められても (Ctrl-C など)、元の値に戻してから終わる (動かしている CMD では、exec でふつうにもどる)
    static STOPPED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    extern "C" fn stop(_: libc::c_int) {
        STOPPED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: stop は印を立てるだけ
        unsafe {
            if libc::signal(sig, stop as *const () as libc::sighandler_t) == libc::SIG_IGN {
                libc::signal(sig, libc::SIG_IGN);
            }
        }
    }
    let mut rows = Vec::new();
    for v in &vals {
        if let Err(e) = sysctl::set(name, v) {
            let _ = sysctl::set(name, &orig);
            die(format!("{} (root で: sudo aios tune ...)", e));
        }
        let now = sysctl::get(name).unwrap_or_default();
        let mut ms: Vec<u64> = Vec::new();
        for _ in 0..n {
            let t0 = std::time::Instant::now();
            let st = std::process::Command::new("sh").arg("-c").arg(&cmd).stdout(std::process::Stdio::null()).status();
            let stopped = STOPPED.load(std::sync::atomic::Ordering::Relaxed);
            if stopped || !st.is_ok_and(|s| s.success()) {
                let _ = sysctl::set(name, &orig);
                if stopped {
                    die(format!("stopped; back to {} = {}", name, orig));
                }
                die(format!("the command failed with {}={}", name, v));
            }
            ms.push(t0.elapsed().as_millis() as u64);
        }
        let mut sorted = ms.clone();
        sorted.sort();
        rows.push(serde_json::json!({ "value": v, "set": now, "median_ms": sorted[sorted.len() / 2], "runs_ms": ms }));
    }
    let _ = sysctl::set(name, &orig);
    let best = rows.iter().min_by_key(|r| r["median_ms"].as_u64().unwrap_or(u64::MAX)).cloned().unwrap_or_default();
    let best_v = best["value"].as_str().unwrap_or("").to_string();
    if as_json {
        println!("{}", serde_json::json!({ "name": name, "orig": orig, "runs": n, "rows": rows, "best": best_v }));
    } else {
        println!("{} ({} runs each, median)", name, n);
        for r in &rows {
            let v = r["value"].as_str().unwrap_or("");
            let runs: Vec<String> = r["runs_ms"].as_array().into_iter().flatten().map(|x| x.to_string()).collect();
            let set = r["set"].as_str().unwrap_or("");
            let note = if set != v { format!(" (kernel: {})", set) } else { String::new() };
            println!("  {:>8}  {:>7} ms  [{}]{}{}", v, r["median_ms"].as_u64().unwrap_or(0), runs.join(" "), note, if *v == best_v { "  ← best" } else { "" });
        }
        println!("  back to {} = {}", name, orig);
    }
    if apply {
        // /etc/aios.json の sysctl に書いて、aios apply (aiosd がそろえる)
        let mut cfg = config::load_to_change(config::PATH).unwrap_or_else(|e| die(e));
        let val = best_v.parse::<i64>().map_or(serde_json::json!(best_v), |x| serde_json::json!(x));
        if !cfg["sysctl"].is_object() {
            cfg["sysctl"] = serde_json::json!({});
        }
        cfg["sysctl"][name] = val;
        if let Err(e) = config::save(&cfg) {
            die(format!("{} (root で)", e));
        }
        println!("{}: sysctl.{} = {}", config::PATH, name, best_v);
        send(serde_json::json!({ "op": "apply" }), false);
    }
}

/// aios diff: そろえる手順 (動かさない)
fn diff() {
    let cfg = match config::load(config::PATH) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("aios diff: {} (aios config | sudo tee /etc/aios.json で今の状態から作れる)", e);
            std::process::exit(1);
        }
    };
    match config::plan(&cfg) {
        Ok(steps) if steps.is_empty() => println!("aios: no difference"),
        Ok(steps) => show_steps(&steps.iter().map(|s| s.json()).collect::<Vec<_>>()),
        Err(e) => {
            eprintln!("aios diff: {}", e);
            std::process::exit(1);
        }
    }
}

/// aios history [N]
fn history(n: Option<&String>) {
    if let Some(n) = n.and_then(|n| n.parse().ok()) {
        match config::read_history(n) {
            Some(r) => println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default()),
            None => {
                eprintln!("aios history: no record {}", n);
                std::process::exit(1);
            }
        }
        return;
    }
    for n in config::history() {
        let Some(r) = config::read_history(n) else { continue };
        let steps = r["steps"].as_array().map_or(0, |a| a.len());
        let bad = r["steps"].as_array().map_or(0, |a| a.iter().filter(|s| s["ok"] == false).count());
        let what = match (r["rollback_of"].as_u64(), r["revert_of"].as_u64()) {
            (Some(l), _) => format!("rollback of {}", l),
            (_, Some(l)) => format!("firewall of {} reverted (not confirmed)", l),
            _ => "apply".into(),
        };
        println!("{:>4}  t={}  uid={}  {}  {} steps{}", n, r["t"], r["uid"], what, steps, if bad > 0 { format!(", {} failed", bad) } else { String::new() });
    }
}

// ---- 改造 ----

const SRC: &str = "/usr/src/aios";
const REPO: &str = "https://git.syui.ai/ai/os";

fn src_dir() -> String {
    std::env::var("AIOS_SRC").unwrap_or_else(|_| SRC.to_string())
}

fn sh(cmd: &mut std::process::Command) -> bool {
    cmd.status().is_ok_and(|s| s.success())
}

/// aios src: なければ git clone (場所は aiosd に作ってもらう)、あれば git pull
fn src() {
    let dir = src_dir();
    if !sh(std::process::Command::new("git").arg("--version").stdout(std::process::Stdio::null())) {
        eprintln!("aios src: git がない (sudo ap -S git)");
        std::process::exit(1);
    }
    // /usr/src/aios は aiosd に用意してもらう (root:wheel 2775 と、git の safe.directory。前からあるものも)
    if dir == SRC {
        let (_, r) = ask(&serde_json::json!({ "op": "src" }));
        if r["ok"] != true {
            eprintln!("aios src: {}", r["err"].as_str().unwrap_or("aiosd failed"));
            std::process::exit(1);
        }
    }
    if std::path::Path::new(&dir).join(".git").exists() {
        if !sh(std::process::Command::new("git").args(["-C", &dir, "pull", "--ff-only"])) {
            std::process::exit(1);
        }
    } else {
        if !sh(std::process::Command::new("git").args(["clone", "-b", "unix", REPO, &dir])) {
            std::process::exit(1);
        }
    }
    let _ = sh(std::process::Command::new("git").args(["-C", &dir, "log", "--oneline", "-1"]));
}

/// aios build kernel: AIOS_INITRD=none でビルドして、ELF から Image を作る
fn build_kernel() {
    // x86_64 のカーネルは、NVIDIA の部品とあわせて clang で建てる (kernel/nvidia/build.sh)。clang はまだ aios のパッケージにない
    if cfg!(target_arch = "x86_64") {
        eprintln!("aios build kernel: only on aarch64. The x86_64 kernel has the NVIDIA part, which needs clang (not in aios yet): on a Linux or a Mac, CARCH=x86_64 bin/mkpkg.sh pkg/rust/aikernel. Then here: aios install kernel FILE.pkg.tar.zst");
        std::process::exit(1);
    }
    let dir = src_dir();
    let rev = std::process::Command::new("git").args(["-C", &dir, "rev-parse", "--short", "HEAD"]).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let mut cargo = std::process::Command::new("cargo");
    // ビルドスクリプト (build.rs) は aarch64-unknown-linux-musl のプログラムで、リンカが要る。cargo を入れたあと
    // ログインしなおしていないシェルでは /etc/profile.d/cargo.sh が読まれていないので、同じ決め方で
    // (base-devel の cc があれば cc、なければ rust-lld)
    const LINKER: &str = "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER";
    if std::env::var_os(LINKER).is_none() {
        cargo.env(LINKER, if std::path::Path::new("/opt/c/bin/cc").exists() { "/opt/c/bin/cc" } else { "rust-lld" });
    }
    let ok = sh(cargo
        .args(["build", "--release", "-p", "aios"])
        .current_dir(format!("{}/kernel", dir))
        .env("AIOS_INITRD", "none")
        .env("AIOS_RELEASE", format!("src-{}", if rev.is_empty() { "dirty" } else { &rev })));
    if !ok {
        eprintln!("aios build kernel: cargo build failed");
        std::process::exit(1);
    }
    let elf = format!("{}/target/aarch64-unknown-none-softfloat/release/aios", dir);
    let out = format!("{}/target/Image", dir);
    let img = std::fs::read(&elf).map_err(|e| format!("{}: {}", elf, e)).and_then(|e| image::elf_to_image(&e));
    match img.and_then(|i| std::fs::write(&out, &i).map(|_| i.len()).map_err(|e| format!("{}: {}", out, e))) {
        Ok(n) => println!("{} ({} bytes, src-{}). next: aios install kernel", out, n, rev),
        Err(e) => {
            eprintln!("aios build kernel: {}", e);
            std::process::exit(1);
        }
    }
}

/// aios install kernel [IMAGE|PACKAGE] | --revert
fn install_kernel(arg: Option<&String>) {
    let req = match arg.map(String::as_str) {
        Some("--revert") => serde_json::json!({ "op": "kernel", "action": "revert" }),
        p => {
            let path = p.map(String::from).unwrap_or_else(|| format!("{}/target/Image", src_dir()));
            let abs = std::fs::canonicalize(&path).map(|p| p.to_string_lossy().into_owned()).unwrap_or(path);
            serde_json::json!({ "op": "kernel", "action": "install", "path": abs })
        }
    };
    let (_, r) = ask(&req);
    match r["err"].as_str() {
        Some(e) => {
            eprintln!("aios install kernel: {}", e);
            std::process::exit(1);
        }
        None => print!("{}", r["out"].as_str().unwrap_or("")),
    }
}

/// aios build pkg NAME|DIR [-o DIR]: PKGBUILD からパッケージを作る
fn build_pkg(args: &[String]) {
    let mut dest = std::path::PathBuf::from(".");
    let mut what = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-o" => dest = it.next().map(Into::into).unwrap_or_else(|| usage(2)),
            _ => what = Some(a.clone()),
        }
    }
    let Some(what) = what else { usage(2) };
    // DIR (PKGBUILD がある) か、/usr/src/aios/pkg/*/NAME
    let dir = if std::path::Path::new(&what).join("PKGBUILD").exists() {
        std::path::PathBuf::from(&what)
    } else {
        let found = std::fs::read_dir(format!("{}/pkg", src_dir()))
            .into_iter()
            .flatten()
            .flatten()
            .map(|k| k.path().join(&what))
            .find(|d| d.join("PKGBUILD").exists());
        match found {
            Some(d) => d,
            None => {
                eprintln!("aios build pkg: {}: no PKGBUILD there or in {}/pkg/*/ (aios src)", what, src_dir());
                std::process::exit(1);
            }
        }
    };
    match mkpkg::build(&dir, &dest) {
        Ok(f) => {
            let f = std::fs::canonicalize(&f).unwrap_or(f);
            println!("{}. next: aios install pkg {}", f.display(), f.display());
        }
        Err(e) => {
            eprintln!("aios build pkg: {}", e);
            std::process::exit(1);
        }
    }
}

/// aios install pkg FILE...: aiosd が aipkg -U で入れる
fn install_pkg(files: &[String]) {
    if files.is_empty() {
        usage(2);
    }
    let paths: Vec<String> = files.iter().map(|f| std::fs::canonicalize(f).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| f.clone())).collect();
    let (_, r) = ask(&serde_json::json!({ "op": "pkg", "action": "file", "paths": paths }));
    print!("{}", r["out"].as_str().unwrap_or(""));
    if let Some(e) = r["err"].as_str().filter(|e| !e.is_empty()) {
        eprint!("{}", e);
    }
    if r["ok"] != true {
        std::process::exit(1);
    }
}

fn info() {
    let host = fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()).unwrap_or_else(|_| uname().1);
    let uid = unsafe { libc::getuid() };
    let user = passwd_field(uid, 0).unwrap_or_default();
    let title = if uid == 0 || user.is_empty() { host.clone() } else { format!("{}@{}", user, host) };
    let mut info: Vec<(String, String)> = Vec::new();
    let mut add = |k: &str, v: Option<String>| {
        if let Some(v) = v.filter(|v| !v.is_empty()) {
            info.push((k.to_string(), v));
        }
    };
    add("OS", Some(state::os_name(&pkg_version("base").unwrap_or_default())));
    add("Kernel", Some(uname().0));
    add("Uptime", uptime());
    add("Packages", packages());
    add("Shell", shell(uid));
    add("Init", Some("aios init".into()));
    add("CPU", cpu());
    add("Memory", memory());
    add("Swap", swap());
    add("Disk (/)", disk("/"));
    add("IP", ip());

    let logo: Vec<&str> = LOGO.lines().collect();
    let width = logo.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    let mut right = vec![format!("{}{}{}", BOLD, title, RESET), "-".repeat(title.chars().count())];
    for (k, v) in &info {
        right.push(format!("{}{}{}: {}", BOLD, k, RESET, v));
    }
    println!();
    for i in 0..logo.len().max(right.len()) {
        let l = logo.get(i).copied().unwrap_or("");
        let pad = width - l.chars().count();
        println!("{}{}{}{}   {}", YELLOW, l, RESET, " ".repeat(pad), right.get(i).map_or("", |s| s.as_str()));
    }
    println!();
    // ひとこと (/etc/motd。パッケージには入れない)
    if let Ok(m) = fs::read_to_string("/etc/motd") {
        print!("{}", m);
    }
}

/// (release, nodename)
fn uname() -> (String, String) {
    let mut u: libc::utsname = unsafe { std::mem::zeroed() };
    unsafe { libc::uname(&mut u) };
    let s = |f: &[libc::c_char]| unsafe { std::ffi::CStr::from_ptr(f.as_ptr()) }.to_string_lossy().into_owned();
    (s(&u.release), s(&u.nodename))
}

/// /etc/passwd の uid の行の n 番目 (0 は名前、6 はシェル)
fn passwd_field(uid: u32, n: usize) -> Option<String> {
    let p = fs::read_to_string("/etc/passwd").ok()?;
    p.lines().map(|l| l.split(':').collect::<Vec<_>>()).find(|f| f.len() > 6 && f[2].parse() == Ok(uid)).map(|f| f[n].to_string())
}

/// aipkg が入れたパッケージの版 (/var/lib/aipkg/local/NAME-VER)
fn pkg_version(name: &str) -> Option<String> {
    fs::read_dir("/var/lib/aipkg/local").ok()?.flatten().find_map(|e| {
        let n = e.file_name().to_string_lossy().into_owned();
        let v = n.strip_prefix(name)?.strip_prefix('-')?;
        v.starts_with(|c: char| c.is_ascii_digit()).then(|| v.to_string())
    })
}

fn packages() -> Option<String> {
    let n = fs::read_dir("/var/lib/aipkg/local").ok()?.flatten().filter(|e| e.path().is_dir()).count();
    Some(format!("{} (aipkg)", n))
}

fn uptime() -> Option<String> {
    let s: f64 = fs::read_to_string("/proc/uptime").ok()?.split_whitespace().next()?.parse().ok()?;
    let m = s as u64 / 60;
    Some(match (m / 1440, m / 60 % 24, m % 60) {
        (0, 0, m) => format!("{} min", m),
        (0, h, m) => format!("{} h {} min", h, m),
        (d, h, m) => format!("{} d {} h {} min", d, h, m),
    })
}

/// ログインシェル (リンクなら、その先も出す)
fn shell(uid: u32) -> Option<String> {
    let sh = std::env::var("SHELL").ok().or_else(|| passwd_field(uid, 6))?;
    let name = sh.rsplit('/').next()?.to_string();
    match fs::read_link(&sh).ok().and_then(|t| t.file_name().map(|f| f.to_string_lossy().into_owned())) {
        Some(t) if t != name => Some(format!("{} ({})", name, t)),
        _ => Some(name),
    }
}

fn cpu() -> Option<String> {
    let c = fs::read_to_string("/proc/cpuinfo").ok()?;
    let n = c.lines().filter(|l| l.starts_with("processor")).count();
    let part = c.lines().find_map(|l| l.strip_prefix("CPU part")?.split(':').nth(1).map(|s| s.trim().to_string()));
    let model = match part.as_deref() {
        Some("0xd03") => "Cortex-A53",
        Some("0xd07") => "Cortex-A57",
        Some("0xd08") => "Cortex-A72",
        Some("0xd0b") => "Cortex-A76",
        Some("0xd0c") => "Neoverse-N1",
        // x86_64 は名前がある
        _ => c.lines().find_map(|l| l.strip_prefix("model name")?.split(':').nth(1)).map_or(std::env::consts::ARCH, str::trim),
    };
    Some(format!("{} x {}", n, model))
}

/// /proc/meminfo の kB
fn meminfo(key: &str) -> Option<u64> {
    let m = fs::read_to_string("/proc/meminfo").ok()?;
    m.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':')?.split_whitespace().next()?.parse().ok())
}

fn mib(kb: u64) -> String {
    format!("{} MiB", kb / 1024)
}

fn memory() -> Option<String> {
    let (t, a) = (meminfo("MemTotal")?, meminfo("MemAvailable")?);
    Some(format!("{} / {}", mib(t - a), mib(t)))
}

fn swap() -> Option<String> {
    let (t, f) = (meminfo("SwapTotal")?, meminfo("SwapFree")?);
    Some(if t == 0 { "none".into() } else { format!("{} / {}", mib(t - f), mib(t)) })
}

fn disk(path: &str) -> Option<String> {
    let c = std::ffi::CString::new(path).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let total = s.f_blocks as u64 * s.f_frsize as u64 / 1024;
    let free = s.f_bfree as u64 * s.f_frsize as u64 / 1024;
    Some(format!("{} / {}", mib(total - free), mib(total)))
}

/// 最初のインターフェースのアドレス (DHCP か手で決めたか)
fn ip() -> Option<String> {
    let name = netif::names().ok()?.into_iter().next()?;
    let i = netif::get(&name).ok()?;
    let a = i.addr?;
    Some(format!("{}/{} ({}, {})", netif::fmt(a), i.prefix, name, if i.dhcp { "dhcp" } else { "static" }))
}
