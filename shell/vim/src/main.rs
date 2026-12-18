// aish-vim: 画面で動いている vim を、キーを 1 つずつ打たずに使う (端末なしの tools だけ。aish --mcp で AI が使う)
//   vim  開く、ぴったり置きかえる、ex コマンド、キー。答えはいつも、いまのファイル、モード、カーソル、見えている行
// 人が見ている vim の中で直すので、u で戻せる。aish-edit はファイルを、これは vim が持っている中身を変える。
// vim は `vim --servername 名前 FILE` で起こしておく (+socketserver。X はいらない)。話すのは vim の --remote-expr と
// --remote-send で、中でする仕事は aish.vim の関数 (呼ぶたびに送るので、vim の設定はいらない)
use aish_plugin::Ty::*;
use aish_plugin::{Arg, Spec, Tool, Value, arg, error, json, s};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const VIM: &[Arg] = &[
    arg("file", Str, "このファイルを開く (もう開いていれば、その窓に移る)"),
    arg("old", Str, "置きかえるもの (vim の中身にぴったり 1 つあること。空なら、空のファイルに new を書く)"),
    arg("new", Str, "かわりに入れるもの (空なら消す)"),
    arg("pace", Int, "new を打って見せる: 1 文字に何 ms か (10 くらい。人が画面を見ているとき)。なければ一度に"),
    arg("ex", Str, "ex コマンド (w、%s/a/b/g、echo &ft など)。出たものは out に"),
    arg("keys", Str, "打つキー (gg=G、ihello<Esc>、:!awk -f %<CR> など。< そのものは <lt>)。old や ex のあとに打つ"),
    arg("lines", Str, "答えに入れる行 (10-40、100-、7)。なければ、窓に見えている行"),
    arg("server", Str, "vim の名前 (--servername のもの)。なければ、動いている 1 つ"),
];

/// vim が答えないとき (:! のコマンドが動いているなど) に待つのはここまで
const WAIT: Duration = Duration::from_secs(20);
/// 打って見せるのに使うのはここまで (1 文字の ms を短くする)
const SHOW: Duration = Duration::from_secs(8);
/// 打ったキーが効きおわる (2 回つづけて同じ様子になる) まで見るのはここまで
const SETTLE: Duration = Duration::from_secs(2);

fn main() {
    let spec = Spec {
        name: "vim",
        hooks: &[],
        keys: &[],
        tools: &[Tool {
            name: "vim",
            desc: "画面で動いている vim を使う (vim --servername 名前 FILE で起こしておく)。file を開く → old を new に置きかえる → ex → keys の順に、あるものだけ。何もなければ見るだけ。{server, file, mode, modified, line, col, lines, text (番号つきの行), changed?, out?}。書くのは ex: \"w\"。長い文は keys で打たずに old と new で",
            args: VIM,
        }],
    };
    aish_plugin::run(spec, |ev, v| match ev {
        "tool" if s(v, "name") == "vim" => vim(v).unwrap_or_else(error),
        "tool" => error(format!("{}: no such tool", s(v, "name"))),
        _ => json!({}),
    });
}

fn vim(v: &Value) -> Result<Value, String> {
    let a = &v["args"];
    let mut q = json!({});
    if !s(a, "file").is_empty() {
        q["file"] = json!(Path::new(s(v, "pwd")).join(s(a, "file")));
    }
    if a["old"].is_string() || a["new"].is_string() {
        let (Some(old), Some(new)) = (a["old"].as_str(), a["new"].as_str()) else { return Err("give both old and new".into()) };
        q["old"] = json!(old);
        q["new"] = json!(new);
        // 打って見せるのは、長くても SHOW まで (そのあいだ vim は答えない)
        let n = new.chars().count().max(1) as u64;
        q["pace"] = json!(a["pace"].as_u64().unwrap_or(0).min(SHOW.as_millis() as u64 / n));
    }
    if !s(a, "ex").is_empty() {
        q["ex"] = json!(s(a, "ex"));
    }
    let mut see = json!({});
    if !s(a, "lines").is_empty() {
        let (from, to) = range(s(a, "lines")).ok_or("lines: 10-40, 100- or 7")?;
        see["from"] = json!(from);
        see["to"] = to.map_or(json!("$"), |t| json!(t));
    }
    for (k, x) in see.as_object().unwrap() {
        q[k] = x.clone();
    }
    let server = server(s(a, "server"))?;
    let mut r = ask(&server, &q)?;
    // しくじったら、つづきのキーは打たない
    if r["error"].is_null() && !s(a, "keys").is_empty() {
        call(&["--servername", &server, "--remote-send", s(a, "keys")])?;
        let t0 = Instant::now();
        let mut was = Value::Null;
        loop {
            let now = ask(&server, &see)?;
            if now == was || t0.elapsed() > SETTLE {
                break;
            }
            was = now;
            std::thread::sleep(Duration::from_millis(50));
        }
        for (k, x) in was.as_object().unwrap() {
            r[k] = x.clone();
        }
    }
    r["server"] = json!(server);
    r["text"] = json!(numbered(&r));
    r.as_object_mut().unwrap().remove("from");
    Ok(r)
}

/// どの vim と話すか: 名前があればそれ、なければ動いている 1 つ
fn server(name: &str) -> Result<String, String> {
    let list = call(&["--serverlist"])?;
    let all: Vec<&str> = list.lines().filter(|l| !l.is_empty()).collect();
    let one = if name.is_empty() { (all.len() == 1).then(|| all[0]) } else { all.iter().copied().find(|x| x.eq_ignore_ascii_case(name)) };
    match one {
        Some(x) => Ok(x.to_string()),
        None if all.is_empty() => Err("no vim to talk to: start one in a terminal with vim --servername NAME FILE".into()),
        None => Err(format!("give server: {}", all.join(", "))),
    }
}

/// vim の中で aish.vim の AishVim(q) を動かした答え。--remote-expr は 1 秒で待つのをやめるので (vim の socketserver.c)、
/// 空なら、vim の中に残した答えを取りにいく
fn ask(server: &str, q: &Value) -> Result<Value, String> {
    let script: Vec<&str> = include_str!("aish.vim").lines().collect();
    let id = format!("{}-{:?}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default());
    let mut q = q.clone();
    q["id"] = json!(id);
    let expr = |e: &str| call(&["--servername", server, "--remote-expr", e]);
    // ほかの頼みの途中 (打って見せている) なら、終わるまで待つ
    let run = format!("get(g:, 'aish_vim_busy') ? 'busy' : execute({}) . AishVim({})", literal(&json!(script)), literal(&q));
    let left = format!("get(get(filter(copy(get(g:, 'aish_vim_answers', [])), 'v:val[0] ==# \"{}\"'), 0, []), 1, '')", id);
    let t0 = Instant::now();
    let mut asked = false;
    loop {
        let out = expr(if asked { &left } else { &run })?;
        match out.trim() {
            "busy" => {}
            "" => asked = true,
            x => return aish_plugin::parse(x).ok_or_else(|| format!("vim answered: {}", x)),
        }
        if t0.elapsed() > WAIT {
            return Err("vim does not answer (is a :! command still running in it?). It may still do this later: look before asking again".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 値を vim の式に ('...' の中で特別なのは ' だけで、'' と書く)
fn literal(v: &Value) -> String {
    format!("json_decode('{}')", v.to_string().replace('\'', "''"))
}

/// vim を呼んで、出たもの
fn call(args: &[&str]) -> Result<String, String> {
    let o = Command::new("vim").args(args).stdin(Stdio::null()).output().map_err(|e| format!("vim: {}", e))?;
    if o.status.success() { Ok(String::from_utf8_lossy(&o.stdout).into_owned()) } else { Err(format!("vim: {}", String::from_utf8_lossy(&o.stderr).trim())) }
}

/// 10-40、100-、7 → (はじめ, おわり)
fn range(t: &str) -> Option<(u64, Option<u64>)> {
    let n = |x: &str| x.trim().parse::<u64>().ok().filter(|n| *n > 0);
    match t.split_once('-') {
        Some((a, b)) if b.trim().is_empty() => Some((n(a)?, None)),
        Some((a, b)) => Some((n(a)?, Some(n(b)?))),
        None => n(t).map(|x| (x, Some(x))),
    }
}

/// 行に番号をつけて 1 つの文字列に
fn numbered(r: &Value) -> String {
    let from = r["from"].as_u64().unwrap_or(1);
    let lines = r["text"].as_array().map(|t| t.as_slice()).unwrap_or_default();
    lines.iter().zip(from..).map(|(l, n)| format!("{}\t{}", n, l.as_str().unwrap_or(""))).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(range("10-40"), Some((10, Some(40))));
        assert_eq!(range("100-"), Some((100, None)));
        assert_eq!(range("7"), Some((7, Some(7))));
        assert_eq!(range("0"), None);
        assert_eq!(range("a-b"), None);
    }

    #[test]
    fn literals() {
        assert_eq!(literal(&json!({ "new": "it's\n\\" })), r#"json_decode('{"new":"it''s\n\\"}')"#);
    }

    #[test]
    fn numbers() {
        assert_eq!(numbered(&json!({ "from": 9, "text": ["a", "\tb"] })), "9\ta\n10\t\tb");
    }
}
