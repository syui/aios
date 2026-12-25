// aish-vim: 画面で動いている vim を、キーを 1 つずつ打たずに使う (端末なしの tools だけ。aish --mcp で AI が使う)
//   vim   開く、ぴったり置きかえる、ex コマンド、動かして結果とエラーを見る、キー。保存すれば、うしろで確かめたまちがいも
//   demo  見ている人に、直していくところを、声とわくで話しながら見せる (demo.rs)
// 人が見ている vim の中で直すので、u で戻せる。aish-edit はファイルを、これは vim が持っている中身を変える。
// 話すのは vim の --remote-expr と --remote-send (+socketserver。X はいらない) で、中でする仕事は aish.vim の関数
// (はじめての vim に送るので、vim には何も入れなくてよい)。名前のない vim にも届くようにするのは、パッケージの
// 入れる vim/plugin/aish.vim
use aish_plugin::Ty::*;
use aish_plugin::{Arg, Spec, Tool, Value, aiterm, arg, error, fit::fit, json, s};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod demo;

const EDIT: &[Arg] = &[
    arg("file", Str, "このファイルの (なければ、前のと同じファイル)"),
    arg("old", Str, "置きかえるもの (... の行も使える)").req(),
    arg("new", Str, "かわりに入れるもの").req(),
];

const VIM: &[Arg] = &[
    arg("file", Str, "このファイルを開く (もう開いていれば、その窓に移る)。life.go:20 なら 20 行目へ。vim が動いていなければ、画面に新しい窓で起こす"),
    arg("old", Str, "置きかえるもの (vim の中身にぴったり 1 つあること。長ければ、頭と終わりの行だけ書いて、あいだは ... だけの行に。字下げだけのちがいは、ファイルに合わせる。空なら、空のファイルに new を書く)"),
    arg("new", Str, "かわりに入れるもの (空なら消す)"),
    arg("edits", Objs(EDIT), "いくつも置きかえる (上から順に。ぜんぶか、なにもしないか)"),
    arg("pace", Int, "new と keys を打って見せる: 1 文字に何 ms か (new は 10、keys は 60 くらい。人が画面を見ているとき)。なければ一度に"),
    arg("ex", Str, "ex コマンド (w、wa、%s/a/b/g、u、cd DIR など)。出たものは out に"),
    arg("run", Str, "変えたものをみな保存して、このコマンドを vim のいまのディレクトリで動かし、終わるのを待つ (go test、make など。下の窓にも出る)。{status, ms, out, errors (path:行:桁: わけ)}。しくじれば、はじめのエラーの行に移って、まわりのソースも。!! なら前と同じコマンド"),
    arg("live", Bool, "run を、ソースの右の、本物の端末の窓で (動く絵、色のあるもの、top のようなもの)。out は、終わったとき (running なら、いま) 見えているもの"),
    arg("wait_ms", Int, "run が終わるのを待つ長さ (既定 20000、50000 まで)。過ぎたら running: true。保存したあとの check なら既定 5000)。run なしでこれだけなら、つづきを待つ"),
    arg("stop", Bool, "動いている run を止める"),
    arg("keys", Str, "打つキー (gg=G、ihello<Esc> など。< そのものは <lt>)。さいごに打つ"),
    arg("lines", Str, "答えに入れる行 (10-40、100-、7)。なければ、窓に見えている行か、変えたところ"),
    arg("server", Str, "vim の名前 (いくつも動いているとき)。1 度言えば、つぎからはその vim"),
    arg("room", Str, "この aibox の部屋の vim (outside なら外)。つぎからのツールも、その部屋に。なければ、ツール room で言った部屋か、aibox use で選んである部屋"),
];

/// vim が答えないとき (:! のコマンドが動いているなど) に待つのはここまで
const WAIT: Duration = Duration::from_secs(10);
/// 打って見せるのに使うのはここまで (1 文字の ms を短くする)
const SHOW: Duration = Duration::from_secs(8);
/// vim に 1 度頼むのにかかるとみる時間 (ミリ秒)
const ASK_MS: u64 = 25;
/// 打ったキーが効きおわる (2 回つづけて同じ様子になる) まで見るのはここまで
const SETTLE: Duration = Duration::from_secs(2);
/// run の出力で答えに入れるのは、この長さまで (頭と終わり)
const OUT: usize = 6000;
/// vim がもういない (:q したなど)
const GONE: &str = "gone";

/// 呼ばれるあいだ覚えておくもの
#[derive(Default)]
struct Me {
    /// 話している vim のいる部屋
    room: String,
    /// いま使っている vim と、そのとき動いていたほかの vim
    server: String,
    others: Vec<String>,
    /// vim ごとの、さいごに答えた「見えている行」
    seen: HashMap<String, String>,
    /// vim ごとの、もう答えた確かめの番号
    checked: HashMap<String, u64>,
}

fn main() {
    let spec = Spec {
        name: "vim",
        hooks: &[],
        keys: &[],
        tools: &[
            Tool {
                name: "vim",
                desc: "画面で動いている vim を使う (なければ、file を言うと窓を開いて起こす: opened はその窓の名前)。file を開く → old を new に (か edits) → ex → run → keys の順に、あるものだけ。何もなければ見るだけ。{file, line, col, lines, modified?, mode? (ノーマルでなければ), changed?, text (番号つきの行。前の答えと同じなら same: true だけ), selected? (人が選んだところ: lines と text)}。run は保存して動かし、結果とエラーの場所まで 1 回で。保存すると (ex: w か wa。人の :w でも)、うしろで確かめて check: ok か 2 errors、errors に場所とわけ (Rust は cargo check、C は cc -fsyntax-only で -I などは compile_flags.txt に、ほかに go sh py。ex: let g:aish_vim_check = 'make check' なら、それで。0 ならしない)。長い文は keys で打たずに old と new で",
                args: VIM,
                ro: false,
            },
            demo::TOOL,
        ],
    };
    let (me, mut demo) = (Arc::new(Mutex::new(Me::default())), None);
    aish_plugin::run(spec, move |ev, v| match (ev, demo.as_ref().filter(|d: &&demo::Demo| d.holds())) {
        // 見せているとちゅうの vim は、さわらせない
        ("tool", Some(d)) if s(v, "name") == "vim" => error(d.what()),
        ("tool", _) if s(v, "name") == "vim" => vim(v, &mut me.lock().unwrap()).unwrap_or_else(error),
        ("tool", _) if s(v, "name") == "demo" => demo::Demo::tool(&mut demo, v, &me).unwrap_or_else(error),
        ("tool", _) => error(format!("{}: no such tool", s(v, "name"))),
        _ => json!({}),
    });
}

/// PATH か PATH:行 (その名前のファイルがあれば、行とは見ない)。pwd がなければ (部屋の vim)、vim のいまのディレクトリから
fn place(pwd: &str, file: &str) -> (String, u64) {
    let full = |f: &str| Path::new(pwd).join(f);
    if let Some((f, n)) = file.rsplit_once(':')
        && let Ok(n) = n.parse()
        && !full(file).exists()
    {
        return (full(f).display().to_string(), n);
    }
    (full(file).display().to_string(), 0)
}

/// 置きかえるもの: old と new か、edits
fn edits(a: &Value, pwd: &str) -> Result<Vec<Value>, String> {
    let one = |e: &Value| match (e["old"].as_str(), e["new"].as_str()) {
        (Some(old), Some(new)) => Ok(json!({ "old": old, "new": new })),
        _ => Err("give both old and new".to_string()),
    };
    let mut all = vec![];
    if a["old"].is_string() || a["new"].is_string() {
        all.push(one(a)?);
    }
    if !a["edits"].is_null() && !a["edits"].is_array() {
        return Err("edits: a list of {file?, old, new}".into());
    }
    for e in a["edits"].as_array().into_iter().flatten() {
        let mut x = one(e)?;
        if !s(e, "file").is_empty() {
            x["file"] = json!(place(pwd, s(e, "file")).0);
        }
        all.push(x);
    }
    Ok(all)
}

/// 頼みの (vim のいる部屋, 相対のパスのもと)
fn whereabouts(v: &Value) -> Result<(String, &str), String> {
    // aibox の中からは、選んであるもの (aibox.use) は見えないので、いつも同じ部屋の中の vim
    let room = aiterm::room(s(&v["args"], "room"), s(v, "room"))?;
    // ツールのいまの場所が、ほかの部屋のものなら、パスは vim のいまのディレクトリから
    let here = Some(s(v, "room")).filter(|r| *r != "outside").unwrap_or("");
    let pwd = if here == room { s(v, "pwd") } else { "" };
    Ok((room, pwd))
}

fn vim(v: &Value, me: &mut Me) -> Result<Value, String> {
    let a = &v["args"];
    let (room, pwd) = whereabouts(v)?;
    if room != me.room {
        *me = Me { room: room.clone(), ..Me::default() };
    }
    room.clone_into(&mut ROOM.lock().unwrap());
    let mut q = json!({});
    if !s(a, "file").is_empty() {
        let (file, at) = place(pwd, s(a, "file"));
        (q["file"], q["at"]) = (json!(file), json!(at));
    }
    let edits = edits(a, pwd)?;
    if !edits.is_empty() {
        // 打って見せるのは、長くても SHOW まで (そのあいだ vim は答えない)
        let n = edits.iter().map(|e| s(e, "new").chars().count()).sum::<usize>().max(1) as u64;
        // aish.vim は、直す所ごとに 200 ms、どこを直すかを見せる
        let most = (SHOW.as_millis() as u64).saturating_sub(200 * edits.len() as u64) / n;
        q["pace"] = json!(a["pace"].as_u64().unwrap_or(0).min(most));
        q["edits"] = json!(edits);
    }
    if !s(a, "keys").is_empty() {
        q["keys"] = json!(true);
    }
    if !s(a, "ex").is_empty() {
        q["ex"] = json!(s(a, "ex"));
    }
    let (mut run, wait) = (s(a, "run").to_string(), a["wait_ms"].as_u64());
    let mut see = json!({});
    if !s(a, "lines").is_empty() {
        let (from, to) = range(s(a, "lines")).ok_or("lines: 10-40, 100- or 7")?;
        see["from"] = json!(from);
        see["to"] = to.map_or(json!("$"), |t| json!(t));
    }
    let look = q.as_object().unwrap().is_empty() && run.is_empty();
    for (k, x) in see.as_object().unwrap() {
        q[k] = x.clone();
    }
    let (server, opened) = me.server(s(a, "server"), (!s(a, "file").is_empty()).then_some(pwd))?;
    let gone = || json!({ "closed": true, "server": server });
    if a["stop"] == true {
        ask(&server, "AishVimStop()")?;
    }
    if run == "!!" {
        run = ask(&server, "{'cmd': get(get(g:, 'aish_vim_run', {}), 'cmd', '')}")?["cmd"].as_str().unwrap_or("").into();
        if run.is_empty() {
            return Err("run !!: nothing was run yet".into());
        }
    }
    if !run.is_empty() {
        q["run"] = json!(run);
        q["live"] = json!(a["live"] == true);
    }
    let mut notes = vec![];
    let mut r = match edited(&server, &mut q, &mut notes) {
        Err(e) if e == GONE => return Ok(gone()),
        r => r?,
    };
    // 見てと頼まれていない行は、送らない: 待つだけのとき、ex の出したものを見るとき
    if edits.is_empty() && s(a, "file").is_empty() && s(a, "keys").is_empty() && see == json!({}) && ((look && wait.is_some()) || !matches!(s(&r, "out"), "")) {
        r.as_object_mut().unwrap().remove("parts");
    }
    let failed = !r["error"].is_null();
    // しくじったら、つづきのキーは打たない
    if !failed && !s(a, "keys").is_empty() {
        match keys(&server, s(a, "keys"), a["pace"].as_u64().unwrap_or(0), &see) {
            Err(e) if e == GONE => return Ok(gone()),
            now => r.as_object_mut().unwrap().extend(now?.as_object().unwrap().clone()),
        }
    }
    let checking = r["check"][1] == true;
    // wait_ms だけなら、動いている run の、なければ確かめの、つづき。どちらもなければ、さいごの run
    let had = r["check"][2].as_u64().unwrap_or(0);
    let ran = !failed && (!run.is_empty() || a["stop"] == true || (wait.is_some() && (had == 2 || (had == 1 && !checking))));
    if ran {
        let limit = Duration::from_millis(wait.unwrap_or(20_000).min(50_000));
        match ran_answer(&server, limit) {
            Err(e) if e == GONE => return Ok(gone()),
            x => {
                let o = r.as_object_mut().unwrap();
                // run のほかに変えたところがなければ、ソースは、しくじった場所だけ
                if edits.is_empty() && see.as_object().unwrap().is_empty() {
                    o.remove("parts");
                }
                // ex の出したものは、動かしたものの出力と分けて
                if let Some(x1) = o.remove("out").filter(|x| *x != json!("")) {
                    o.insert("ex_out".into(), x1);
                }
                o.extend(x?.as_object().unwrap().clone());
                // いま頼まれたものは、送りかえさない (!! なら、何だったかを)
                if !matches!(s(a, "run"), "" | "!!") {
                    o.remove("cmd");
                }
            }
        }
    }
    // 保存したものの確かめ: ここで保存したか、待てと言われたら待つ。終わっていて、まだ言っていないものは、いつでも
    let n = r.as_object_mut().unwrap().remove("check").map_or(0, |c| c[0].as_u64().unwrap_or(0));
    let told = me.checked.get(&server).copied().filter(|t| *t <= n).unwrap_or(0);
    if checking || n > told {
        let limit = wait.unwrap_or(if look || ran { 0 } else { 5_000 }).min(50_000);
        match checked(&server, told, Duration::from_millis(limit), &mut r) {
            Err(e) if e == GONE => return Ok(gone()),
            x => me.checked.insert(server.clone(), x?.unwrap_or(told)),
        };
    }
    // いくつも変えたら、書いたものを送りかえさずに、場所だけ
    let text = if edits.len() > 1 && r["parts"].as_array().is_some_and(|p| p.iter().all(|x| x["at"].is_u64())) { spots(&r) } else { parts(&r) };
    let bad = r.as_object_mut().unwrap().remove("bad").and_then(|n| n.as_u64());
    if let Some(n) = bad.filter(|_| edits.len() > 1) {
        r["error"] = json!(format!("nothing was changed. edit {} of {}: {}", n + 1, edits.len(), s(&r, "error")));
    } else if failed && bad.is_none() && !edits.is_empty() {
        // 変えたあと (ex など) でしくじった。保存はまだ
        r["changed"] = json!(r["parts"].as_array().map_or(0, |p| p.iter().filter(|x| x["at"].is_u64()).count()));
    }
    let o = r.as_object_mut().unwrap();
    o.remove("parts");
    if !notes.is_empty() && bad.is_none() {
        o.insert("note".into(), json!(notes.join("; ")));
    }
    if !edits.is_empty() && !failed {
        o.insert("changed".into(), json!(edits.len()));
    }
    // 言わなくてもわかるものは、はぶく
    if o.get("mode").is_some_and(|m| m == "n") {
        o.remove("mode");
    }
    if o.get("modified") == Some(&json!(false)) {
        o.remove("modified");
    }
    if !me.others.is_empty() {
        o.insert("server".into(), json!(server));
    }
    if let Some(w) = opened {
        o.insert("opened".into(), json!(w));
    }
    // 見えている行が前の答えと同じなら、送りなおさない (見るだけのときと、行を決めたときは、いつも)
    if !text.is_empty() {
        let same = me.seen.insert(server, text.clone()).is_some_and(|t| t == text);
        if same && !look && s(a, "lines").is_empty() {
            o.insert("same".into(), json!(true));
        } else {
            if let Some(Value::String(out)) = o.get_mut("out")
                && !out.is_empty()
            {
                out.push('\n');
            }
            o.insert("text".into(), json!(text));
        }
    }
    Ok(r)
}

/// AishVim(q)。old がぴったりなければ、合うところを探して (fit)、もう 1 度 (どれかがだめなら、vim はまだ何も変えていない)
fn edited(server: &str, q: &mut Value, notes: &mut Vec<String>) -> Result<Value, String> {
    let mut fitted = vec![];
    loop {
        let mut r = call(server, q)?;
        let (n, lost) = (r["bad"].as_u64().unwrap_or(0) as usize, r.as_object_mut().unwrap().remove("lost"));
        let Some(Value::String(text)) = lost.filter(|_| !fitted.contains(&n)) else { return Ok(r) };
        let e = &mut q["edits"][n];
        match fit(&text, s(e, "old"), s(e, "new")) {
            Ok(f) => {
                (e["old"], e["new"]) = (json!(&text[f.at]), json!(f.new));
                notes.push(f.note);
                fitted.push(n);
            }
            Err(why) => {
                // わけに中身が入っていれば、見えている行はいらない
                if !why.is_empty() {
                    r["error"] = json!(format!("{}: {}", s(&r, "error"), why));
                    r.as_object_mut().unwrap().remove("parts");
                }
                return Ok(r);
            }
        }
    }
}

/// 打つキーを 1 つずつ (<Esc> のようなものは、それで 1 つ) に。most より多ければ、いくつかずつまとめる
fn strokes(keys: &str, most: usize) -> Vec<&str> {
    let mut ends = vec![];
    let mut at = 0;
    while let Some(c) = keys[at..].chars().next() {
        let named = keys[at..].find('>').filter(|&n| c == '<' && (2..16).contains(&n) && !keys[at + 1..at + n].contains([' ', '<']));
        at += named.map_or(c.len_utf8(), |n| n + 1);
        ends.push(at);
    }
    let each = ends.len().div_ceil(most.max(1)).max(1);
    let mut from = 0;
    ends.chunks(each).map(|c| &keys[std::mem::replace(&mut from, c[c.len() - 1])..c[c.len() - 1]]).collect()
}

/// キーを打って (pace があれば、1 つに pace ms かけて見せる)、効きおわったときの様子
fn keys(server: &str, keys: &str, pace: u64, see: &Value) -> Result<Value, String> {
    // 1 度頼むのにも時間がかかるので、それより速くは、まとめて
    let most = if pace == 0 { 1 } else { SHOW.as_millis() as u64 / pace.max(ASK_MS) };
    let parts = strokes(keys, most as usize);
    for (i, k) in parts.iter().enumerate() {
        let t0 = Instant::now();
        vim_cmd(&["--servername", server, "--remote-send", k])?;
        if i + 1 < parts.len() {
            std::thread::sleep(Duration::from_millis(pace).saturating_sub(t0.elapsed()));
        }
    }
    let mut see = see.clone();
    see["keys"] = json!(true);
    let t0 = Instant::now();
    let mut was = Value::Null;
    loop {
        let now = call(server, &see)?;
        if now == was || t0.elapsed() > SETTLE {
            return Ok(now);
        }
        was = now;
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 動かしたものが終わるのを limit まで待って、その答え
fn ran_answer(server: &str, limit: Duration) -> Result<Value, String> {
    let t0 = Instant::now();
    loop {
        let mut r = ask(server, "AishVimRan()")?;
        if r["cmd"].is_null() {
            return Err("nothing was run yet".into());
        }
        let running = r["running"] == true;
        if running && t0.elapsed() < limit {
            std::thread::sleep(Duration::from_millis(40));
            continue;
        }
        let out: Vec<&str> = r["out"].as_array().into_iter().flatten().filter_map(|l| l.as_str()).collect();
        r["out"] = json!(cut(&out));
        if !running {
            r.as_object_mut().unwrap().remove("running");
        }
        return Ok(r);
    }
}

/// 保存したものの確かめの、told 番よりあとのものを r に: check と errors。limit まで待つ。言いおえた番号 (動いていれば None)
fn checked(server: &str, told: u64, limit: Duration, r: &mut Value) -> Result<Option<u64>, String> {
    let t0 = Instant::now();
    let c = loop {
        let c = ask(server, &format!("AishVimChecked({})", told))?;
        if c["running"] != true {
            break c;
        }
        if t0.elapsed() >= limit {
            r["check"] = json!("running");
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(40));
    };
    if c["some"] != 0 {
        r["check"] = json!(summary(&c));
    }
    if let Some(e) = c["errors"].as_array().filter(|e| !e.is_empty()) {
        let mut all = r["errors"].as_array().cloned().unwrap_or_default();
        all.extend(e.iter().cloned());
        r["errors"] = json!(all);
    }
    Ok(c["n"].as_u64())
}

/// ok、2 errors、確かめられなかったわけ
fn summary(c: &Value) -> String {
    let notes: Vec<&str> = c["notes"].as_array().into_iter().flatten().filter_map(|n| n.as_str()).collect();
    match c["bad"].as_u64().unwrap_or(0) {
        0 if notes.is_empty() => "ok".into(),
        0 => notes.join("\n"),
        n => [vec![format!("{} error{}", n, if n == 1 { "" } else { "s" })], notes.iter().map(|n| n.to_string()).collect()].concat().join("\n"),
    }
}

/// 長い出力は頭と終わりだけ。まん中は vim の中に残っているので、その読み方を
fn cut(lines: &[&str]) -> String {
    let all: usize = lines.iter().map(|l| l.len() + 1).sum();
    if all <= OUT {
        return lines.join("\n");
    }
    let take = |it: &mut dyn Iterator<Item = &&str>, max: usize| {
        let mut n = 0;
        it.take_while(|l| {
            n += l.len() + 1;
            n <= max
        })
        .count()
    };
    let head = take(&mut lines.iter(), OUT / 3);
    let tail = lines.len() - take(&mut lines[head..].iter().rev(), OUT * 2 / 3);
    let gap = format!("... (lines {}-{} cut. ex: echo join(g:aish_vim_run.out[{}:{}], \"\\n\")) ...", head + 1, tail, head, tail.saturating_sub(1).min(head + 99));
    [&lines[..head], &[&gap], &lines[tail..]].concat().join("\n")
}

impl Me {
    fn place(&self) -> String {
        if self.room.is_empty() { String::new() } else { format!(" in the room {}", self.room) }
    }

    /// 画面に新しい窓を開いて、その中で vim を起こす: (vim の名前, 窓の名前)。ファイルは、あとから開く
    /// (スワップがあるときなどに、聞いて止まらないように)
    fn start(&self, all: &[&str], at: &str) -> Result<(String, String), String> {
        let name = |n: usize| if n == 1 { "AI".to_string() } else { format!("AI-{}", n) };
        let server = (1..).map(name).find(|n| !all.iter().any(|x| x.eq_ignore_ascii_case(n))).unwrap();
        let window = aiterm::free("vim");
        let fail = |e: String| format!("no vim to talk to{}, and no window for one: {}", self.place(), e);
        aiterm::open(&window, "120x36", "", 0, &self.room, at, &format!("vim --servername {}", server)).map_err(|e| fail(e.to_string()))?;
        let t0 = Instant::now();
        while t0.elapsed() < WAIT {
            // 名前は、vim がかえることがある (パッケージの plugin/aish.vim の、古いもの)
            if let Some(x) = vim_cmd(&["--serverlist"])?.lines().find(|l| !l.is_empty() && !all.contains(l)) {
                return Ok((x.into(), window));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // わけは、窓に出ている
        Err(fail(format!("vim did not start (see the window {} with term)", window)))
    }

    /// どの vim と話すか: 名前があればそれ、前に使ったもの、なければ 1 つだけのもの。使っていた vim が終わって、
    /// 前からいたほかの vim しかないときは、だまってそちらに書かないように聞きかえす。start (開くファイルがあるとき、
    /// いまのディレクトリ) なら、聞かずに新しい窓で起こす (その窓の名前も返す)
    fn server(&mut self, name: &str, start: Option<&str>) -> Result<(String, Option<String>), String> {
        let list = vim_cmd(&["--serverlist"])?;
        let all: Vec<&str> = list.lines().filter(|l| !l.is_empty()).collect();
        let mut one = choose(&all, name, &self.server, &self.others).map(String::from);
        if one.is_none() && self.server.is_empty() && name.is_empty() {
            let seen: Vec<_> = all.iter().filter_map(|x| seen(x)).collect();
            one = known(&seen, std::os::unix::process::parent_id(), age());
        }
        match one {
            Some(x) => {
                self.others = all.iter().filter(|o| **o != x).map(|o| o.to_string()).collect();
                self.server = x.clone();
                Ok((x, None))
            }
            None if name.is_empty() && start.is_some() => {
                let (x, window) = self.start(&all, start.unwrap_or(""))?;
                self.others = all.iter().map(|o| o.to_string()).collect();
                self.server = x.clone();
                Ok((x, Some(window)))
            }
            None if all.is_empty() => Err(format!("no vim to talk to{}: give file, and it opens in a new window", self.place())),
            None => {
                let file = |x: &&str| format!("{} ({})", x, Some(vim_cmd(&["--servername", x, "--remote-expr", "expand('%:~')"]).unwrap_or_default().trim()).filter(|f| !f.is_empty()).unwrap_or("no file"));
                Err(format!("give server: {}", all.iter().map(file).collect::<Vec<_>>().join(", ")))
            }
        }
    }
}

/// vim が覚えていること: さいごに使った aish の pid、それから何秒、起きてから何秒 (plugin/aish.vim があれば)
struct Seen {
    name: String,
    by: u64,
    used: u64,
    age: Option<u64>,
}

fn seen(x: &str) -> Option<Seen> {
    let t = vim_cmd(&["--servername", x, "--remote-expr", "json_encode([get(g:, 'aish_vim_used', 0), get(g:, 'aish_vim_born', 0), localtime()])"]).ok()?;
    let v: Value = t.trim().parse().ok()?;
    let ago = |t: &Value| Some(v[2].as_u64()?.saturating_sub(t.as_u64().filter(|t| *t > 0)?));
    Some(Seen { name: x.into(), by: v[0][0].as_u64().unwrap_or(0), used: ago(&v[0][1]).unwrap_or(0), age: ago(&v[1]) })
}

/// いくつもあって、まだどれも使っていないとき: この aish (pid は、自分を exec しなおしても同じ) がさいごに使ったもの。
/// なければ、この aish よりあとに起きた、ただ 1 つのもの (いま窓で開いたもの)。ほかの人の vim は、だまって選ばない
fn known(all: &[Seen], me: u32, age: Option<u64>) -> Option<String> {
    let mine = all.iter().filter(|x| x.by == u64::from(me)).min_by_key(|x| x.used);
    let mut young = all.iter().filter(|x| x.age.zip(age).is_some_and(|(x, a)| x <= a));
    mine.or_else(|| young.next().filter(|_| young.next().is_none())).map(|x| x.name.clone())
}

/// この aish が起きてから何秒
fn age() -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", std::os::unix::process::parent_id())).ok()?;
    let start: u64 = stat.rsplit(')').next()?.split_whitespace().nth(19)?.parse().ok()?;
    let up: f64 = std::fs::read_to_string("/proc/uptime").ok()?.split(' ').next()?.parse().ok()?;
    Some((up as u64).saturating_sub(start / 100))
}

fn choose<'a>(all: &[&'a str], name: &str, was: &str, others: &[String]) -> Option<&'a str> {
    if !name.is_empty() {
        return all.iter().copied().find(|x| x.eq_ignore_ascii_case(name));
    }
    if let Some(x) = all.iter().copied().find(|x| *x == was) {
        return Some(x);
    }
    let new: Vec<&str> = all.iter().copied().filter(|x| !others.iter().any(|o| o == x)).collect();
    if new.len() == 1 { Some(new[0]) } else { None }
}

/// aish.vim の AishVim(q) の答え
fn call(server: &str, q: &Value) -> Result<Value, String> {
    let id = format!("{}-{:?}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default());
    let mut q = q.clone();
    q["id"] = json!(id);
    q["by"] = json!(std::os::unix::process::parent_id());
    let left = format!("get(get(filter(copy(get(g:, 'aish_vim_answers', [])), 'v:val[0] ==# \"{}\"'), 0, []), 1, '')", id);
    talk(server, &format!("AishVim({})", literal(&q)), &left)
}

/// aish.vim の関数 (すぐ終わって、何度聞いてもよいもの) の答え
fn ask(server: &str, expr: &str) -> Result<Value, String> {
    talk(server, expr, expr)
}

/// vim の中で expr を動かした答え。関数を持っていない vim には、先に送る。--remote-expr は 1 秒で待つのをやめるので
/// (vim の socketserver.c)、空なら left で、vim の中に残した答えを取りにいく
fn talk(server: &str, expr: &str, left: &str) -> Result<Value, String> {
    let script = include_str!("aish.vim");
    let mut h = std::hash::DefaultHasher::new();
    script.hash(&mut h);
    let have = format!("{:x}", h.finish());
    let to = |e: &str| match vim_cmd(&["--servername", server, "--remote-expr", e]) {
        Ok(x) if !x.trim().is_empty() => Ok(x),
        // いなくなったのか、いそがしいだけか
        r => match vim_cmd(&["--serverlist"]) {
            Ok(l) if !l.lines().any(|l| l == server) => Err(GONE.to_string()),
            _ => r,
        },
    };
    // ほかの頼みの途中 (打って見せている) なら、終わるまで待つ
    let run = format!("get(g:, 'aish_vim_busy') ? 'busy' : get(g:, 'aish_vim_have', '') !=# '{}' ? 'new' : json_encode({})", have, expr);
    let t0 = Instant::now();
    let mut asked = false;
    loop {
        let out = to(if asked { left } else { &run })?;
        match out.trim() {
            "busy" => {}
            "new" => {
                to(&format!("execute({}) . execute(\"let g:aish_vim_have = '{}'\") . 'ok'", literal(&json!(joined(script))), have))?;
                continue;
            }
            "" => asked = true,
            x => {
                // left は答えそのもの、ほかは json_encode で包んだもの (関数の答えも JSON の文字列なので、2 重のことがある)
                let mut v = aish_plugin::parse(x);
                while let Some(Value::String(t)) = &v {
                    v = aish_plugin::parse(t);
                }
                return v.filter(|v| v.is_object()).ok_or_else(|| format!("vim answered: {}", x));
            }
        }
        if t0.elapsed() > WAIT {
            return Err("vim does not answer (is a :! command still running in it, or is it waiting for a key?). It may still do this later: look before asking again".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// execute() に渡す行の並び。execute() は \ ではじまる続きの行を知らないので、ここでつなぐ
fn joined(script: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for l in script.lines() {
        match (l.trim_start().strip_prefix('\\'), out.last_mut()) {
            (Some(more), Some(last)) => last.push_str(more),
            _ => out.push(l.into()),
        }
    }
    out
}

/// 値を vim の式に ('...' の中で特別なのは ' だけで、'' と書く)
fn literal(v: &Value) -> String {
    format!("json_decode('{}')", v.to_string().replace('\'', "''"))
}

/// vim を呼ぶ部屋 ("" なら、ここで)
static ROOM: Mutex<String> = Mutex::new(String::new());

/// vim を呼んで、出たもの
fn vim_cmd(args: &[&str]) -> Result<String, String> {
    let mut c = match ROOM.lock().unwrap().as_str() {
        "" => Command::new("vim"),
        r => {
            let mut c = Command::new("aibox");
            c.args(["shell", r, "--", "vim"]);
            c
        }
    };
    let o = c.args(args).stdin(Stdio::null()).output().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "vim is not installed (sudo ap -S vim)".to_string(),
        _ => format!("vim: {}", e),
    })?;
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

/// 変わったところの行だけ: ファイルごとに 1 行 "PATH: 12-14, 40"
fn spots(r: &Value) -> String {
    let mut out: Vec<(String, Vec<String>)> = vec![];
    for p in r["parts"].as_array().into_iter().flatten() {
        let (at, n) = (p["at"].as_u64().unwrap_or(1), p["changed"].as_u64().unwrap_or(0));
        let spot = if n > 1 { format!("{}-{}", at, at + n - 1) } else { at.to_string() };
        match out.last_mut() {
            Some((f, v)) if f == s(p, "file") => v.push(spot),
            _ => out.push((s(p, "file").into(), vec![spot])),
        }
    }
    out.iter().map(|(f, v)| format!("{}: {}", f, v.join(", "))).collect::<Vec<_>>().join("\n")
}

/// 行に番号をつけて 1 つの文字列に。とんでいるところは ...、ファイルがいくつもあれば、その名前を前に
fn parts(r: &Value) -> String {
    let all = r["parts"].as_array().map(|t| t.as_slice()).unwrap_or_default();
    let many = all.iter().any(|p| p["file"] != all[0]["file"]);
    let mut out: Vec<String> = vec![];
    for (i, p) in all.iter().enumerate() {
        if many && (i == 0 || p["file"] != all[i - 1]["file"]) {
            out.push(s(p, "file").into());
        } else if i > 0 {
            out.push("...".into());
        }
        let mut put = |from: &Value, lines: &Value| {
            if from.is_null() {
                out.push("...".into());
            }
            let lines = lines.as_array().map(|t| t.as_slice()).unwrap_or_default();
            out.extend(lines.iter().zip(from.as_u64().unwrap_or(1)..).map(|(l, n)| format!("{}\t{}", n, l.as_str().unwrap_or(""))));
        };
        put(&p["from"], &p["text"]);
        if p["more"].is_u64() {
            put(&Value::Null, &json!([]));
            put(&p["more"], &p["tail"]);
        }
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_key_at_a_time() {
        assert_eq!(strokes("gg=Gあ<Esc>:w<CR>", 99), ["g", "g", "=", "G", "あ", "<Esc>", ":", "w", "<CR>"]);
        assert_eq!(strokes("a < b <> <lt>c>", 99), ["a", " ", "<", " ", "b", " ", "<", ">", " ", "<lt>", "c", ">"]);
        assert_eq!(strokes("abcde<C-w>x", 3), ["abc", "de<C-w>", "x"]);
        assert_eq!((strokes("ihello<Esc>", 1), strokes("", 5)), (vec!["ihello<Esc>"], vec![]));
    }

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
    fn continued_lines() {
        assert_eq!(joined("let a = [1,\n      \\ 2]\necho a"), ["let a = [1, 2]", "echo a"]);
        assert!(joined(include_str!("aish.vim")).iter().all(|l| !l.trim_start().starts_with('\\')));
    }

    #[test]
    fn places() {
        assert_eq!(place("/w", "a.go:12"), ("/w/a.go".into(), 12));
        assert_eq!(place("/w", "/x/a.go"), ("/x/a.go".into(), 0));
        assert_eq!(place("/w", "a:b"), ("/w/a:b".into(), 0));
    }

    #[test]
    fn numbers() {
        let one = json!({ "parts": [{ "file": "/a", "from": 9, "text": ["a", "\tb"] }] });
        assert_eq!(parts(&one), "9\ta\n10\t\tb");
        let two = json!({ "parts": [{ "file": "/a", "from": 1, "text": ["x"], "more": 30, "tail": ["y"] }, { "file": "/b", "from": 2, "text": ["z"] }] });
        assert_eq!(parts(&two), "/a\n1\tx\n...\n30\ty\n/b\n2\tz");
    }

    #[test]
    fn many_changes() {
        let p = |f: &str, at: u64, n: u64| json!({ "file": f, "at": at, "changed": n, "from": 1, "text": ["x"] });
        assert_eq!(spots(&json!({ "parts": [p("/a", 3, 2), p("/a", 9, 0), p("/b", 1, 1)] })), "/a: 3-4, 9\n/b: 1");
    }

    #[test]
    fn which_vim() {
        let others = |o: &[&str]| o.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let seen = |name: &str, by, used, age| Seen { name: name.into(), by, used, age };
        // 前からある人の vim (ほかの aish が使ったものも) と、いま開いたもの
        let all = [seen("AI", 0, 0, Some(900)), seen("AI1", 7, 5, Some(800)), seen("VIM", 0, 0, Some(3))];
        assert_eq!(known(&all, 9, Some(60)).as_deref(), Some("VIM"));
        assert_eq!(known(&all, 7, Some(60)).as_deref(), Some("AI1"));
        assert_eq!(known(&all, 9, Some(2)), None);
        assert_eq!(known(&all, 9, Some(850)), None);
        assert_eq!(known(&[seen("AI", 0, 0, None)], 9, Some(60)), None);
        assert_eq!(choose(&["AI"], "", "", &[]), Some("AI"));
        assert_eq!(choose(&["AI", "AI1"], "", "", &[]), None);
        assert_eq!(choose(&["AI", "AI1"], "ai1", "", &[]), Some("AI1"));
        assert_eq!(choose(&["AI", "AI1"], "", "AI1", &others(&["AI"])), Some("AI1"));
        // 使っていた AI1 が終わって、前からいた AI だけ: だまって AI には書かない
        assert_eq!(choose(&["AI"], "", "AI1", &others(&["AI"])), None);
        // あとから起こした 1 つなら、それ
        assert_eq!(choose(&["AI", "AI2"], "", "AI1", &others(&["AI"])), Some("AI2"));
    }

    #[test]
    fn long_output() {
        let lines: Vec<String> = (1..=2000).map(|n| format!("line {}", n)).collect();
        let lines: Vec<&str> = lines.iter().map(|l| l.as_str()).collect();
        let c = cut(&lines);
        assert!(c.len() < OUT + 200 && c.starts_with("line 1\n") && c.ends_with("line 2000") && c.contains("cut"), "{}", c);
        assert_eq!(cut(&["a", "b"]), "a\nb");
    }
}
