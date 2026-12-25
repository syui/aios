// aish-edit: ファイルを確かに読み書きする (aish の基本のプラグイン。端末なしの tools だけ)
//   read   行の番号つきで読む
//   edit   old をぴったり new に置きかえる (見つからない、いくつもある、ならしくじる)
//   write  まるごと書く (なければ作る)
//   grep   ファイルかディレクトリの下から、行の番号つきで探す (文字か正規表現)
//   sed    文字か正規表現で置きかえる (行の範囲をしぼれる。正規表現なら $1 で取りだしたもの)
//   lines  行の番号で置きかえる / 入れる / 消す (old でいまの中身を確かめられる)
//   hit    grep で見つけた n 番のまわりを読む (パスも行もいらない)
//   each   grep で見つけた行 (only で番号をしぼる) だけを置きかえる。grep のあと変わった行は飛ばす
//   undo   edit / write / sed / lines / each と、aish --mcp の run のまえに戻す (each と run は何ファイルでも 1 回で)
// aish --mcp の run が変えたファイルを見て、答えに添える (ran.rs)
// grep の答えは、よく使うファイル (aish-pick の paths) のものが先で、見つけた行に番号 n がつく
// aish --mcp で Claude が使う。取り消すための写しはこのプログラムのメモリーにだけ持つ
// (ディスクに書かないので、リポジトリやイメージに入ることはない。aish が終わると消える)
mod ran;

use aish_plugin::Ty::*;
use aish_plugin::{Arg, Spec, Tool, Value, arg, error, fit::fit, json, s};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

const READ: &[Arg] = &[
    arg("path", Str, "ファイル (ディレクトリなら中の名前の一覧)"),
    arg("paths", Strs, r#"いくつものファイルをまとめて (path のかわりに)。"a.rs" "b.rs:10-40" "c.rs:100-" のように行の範囲も。{files: [...]}"#),
    arg("offset", Int, "何行目から (1 から。既定 1)"),
    arg("limit", Int, "何行 (既定 2000)"),
];
/// edits の 1 つ
const EDIT_ONE: &[Arg] = &[
    arg("old", Str, "置きかえるもの (ファイルにぴったり 1 つあること。長ければ、頭と終わりの行だけ書いて、あいだは ... だけの行に)").req(),
    arg("new", Str, "かわりに入れるもの (空なら消す)").req(),
    arg("all", Bool, "いくつもあれば全部 (既定 false)"),
    arg("path", Str, "このファイルに (既定: 外の path)"),
];
/// subs の 1 組 (sed と each)
const SUB: &[Arg] = &[
    arg("pattern", Str, "置きかえるもの (regex でなければそのままの文字)").req(),
    arg("replace", Str, "かわりに入れるもの (正規表現なら $1 ${name} が使える)").req(),
    arg("regex", Bool, "pattern を正規表現として (既定 false)"),
    arg("i", Bool, "大文字と小文字を分けない"),
];
const EDIT: &[Arg] = &[
    arg("path", Str, "書きかえるファイル (edits の中の path で、いくつものファイルを 1 回で)"),
    arg("old", Str, "置きかえるもの (ファイルにぴったり 1 つあること。長ければ、頭と終わりの行だけ書いて、あいだは ... だけの行に)"),
    arg("new", Str, "かわりに入れるもの (空なら消す)"),
    arg("all", Bool, "いくつもあれば全部 (既定 false)"),
    arg("edits", Objs(EDIT_ONE), "いくつも置きかえるとき (old new のかわりに)。順にあて、どれかがしくじれば何も書かない。path でいくつものファイルをいっしょに (これもぜんぶか、なにもしないか)"),
];
const WRITE: &[Arg] = &[
    arg("path", Str, "書くファイル (なければ作る。上のディレクトリも。あれば中身をみな入れかえる)").req(),
    arg("content", Str, "中身 (みな)").req(),
];
const GREP: &[Arg] = &[
    arg("pattern", Str, "探す文字 (そのまま。何もなく、正規表現の形なら正規表現として探しなおし、as_regex に書く)").req(),
    arg("path", Str, "ファイルかディレクトリ (既定 .。ディレクトリなら下をぜんぶ。rg があれば .gitignore と隠しファイルとバイナリをのぞく。なければ . で始まるもの、target、node_modules、バイナリをのぞく)"),
    arg("glob", Strs, r#"rg の -g (例: ["*.rs", "!target"])。rg が要る"#),
    arg("hidden", Bool, "隠しファイルも (rg の --hidden)"),
    arg("regex", Bool, "pattern を正規表現として (既定 false: そのままの文字)"),
    arg("i", Bool, "大文字小文字を区別しない"),
    arg("word", Bool, "単語ぴったり (tool で tools や tool_once を拾わない)"),
    arg("context", Int, "前後の行もいくつ (ctx: true で入る)"),
    arg("limit", Int, "見つけるのはいくつまで (既定 200)"),
];
const SED: &[Arg] = &[
    arg("path", Str, "書きかえるファイル (いくつも書くなら subs で組を)").req(),
    arg("pattern", Str, "置きかえるもの (regex でなければそのままの文字)"),
    arg("replace", Str, "正規表現なら $1 ${name} が使える"),
    arg("regex", Bool, "既定 false: そのままの文字"),
    arg("i", Bool, "大文字と小文字を分けない"),
    arg("word", Bool, "単語ぴったり (tool で tools や tool_once を拾わない)"),
    arg("lines", Str, r#"行の範囲: "12" "10-20" "10-" (なければ全部)"#),
    arg("count", Int, "置きかえる数がこれでなければ、何もせずにしくじる (思ったところだけ変えるために)"),
    arg("subs", Objs(SUB), "いくつも置きかえるとき (pattern replace のかわりに)。行ごとに順にあてる"),
];
const LINES: &[Arg] = &[
    arg("path", Str, "書きかえるファイル").req(),
    arg("from", Int, "何行目から (1 から)").req(),
    arg("to", Int, "何行目まで (既定 from)"),
    arg("text", Str, "かわりに入れる行 (なければ消す)"),
    arg("insert", Bool, "消さずに from の前に入れる (from が 行の数 + 1 なら終わりに足す)"),
    arg("old", Str, "from から to までのいまの中身 (改行でつなぐ)。違えば何もせずにしくじる"),
];
const UNDO: &[Arg] = &[
    arg("path", Str, "このファイルの最後の変更を戻す (なければ、いちばん新しい変更)"),
];

const HIT: &[Arg] = &[
    arg("n", Int, "grep の答えの n").req(),
    arg("context", Int, "前後の行 (既定 5)"),
];
const EACH: &[Arg] = &[
    arg("pattern", Str, "置きかえるもの (前の grep で見つけた行の中で。regex でなければそのままの文字)"),
    arg("replace", Str, "正規表現なら $1 が使える"),
    arg("regex", Bool, "pattern を正規表現として (既定 false)"),
    arg("i", Bool, "大文字と小文字を分けない"),
    arg("word", Bool, "単語ぴったり (tool で tools や tool_once を拾わない)"),
    arg("only", Ints, "この番号 (grep の n) だけ (なければ全部)"),
    arg("subs", Objs(SUB), "いくつも置きかえるとき (pattern replace のかわりに)。行ごとに順にあてる"),
];

/// 取り消すための写し: 何回ぶんと、何バイト (古いものから捨てる。いちばん新しい 1 回は、大きくても残す)
const KEEP: usize = 100;
const KEEP_BYTES: usize = 32 << 20;

/// いまの呼び出しの組 (tool が来るたびに 1 つ進める)
static GROUP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// grep で見つけた行 (hit と each が使う)
struct Hit {
    path: PathBuf,
    /// grep の答えに出したパス (each の答えも同じ形で)
    shown: String,
    line: usize,
    /// 見つけたときの行 (each はこれと同じときだけ変える)
    text: String,
}

/// 変える前のもの
enum Was {
    /// なかった
    None,
    /// 中身だけ (edit など。リンクなら、その先のもの)
    Bytes(Vec<u8>),
    /// 中身と mode (run)
    File(Vec<u8>, u32),
    Link(PathBuf),
    /// コミットにあるものと同じ (リポジトリ, コミット)
    Git(Rc<PathBuf>, Rc<str>),
}

/// 変える前のファイル
struct Snap {
    /// 1 回の呼び出しで変えたもの (each と run は何ファイルでも同じ組。undo は組ごと戻す)
    group: u64,
    path: PathBuf,
    before: Was,
    /// 作ったディレクトリ (深いものが先。undo で空なら消す)
    dirs: Vec<PathBuf>,
    /// run のもの: 動かした行
    run: Option<Rc<str>>,
    /// 終わったときのファイルの印 (そのあとで変わっていないかを見る)
    after: Option<u64>,
    /// run のもの: 消してはいけないか
    keep: bool,
    /// あとで変わっていたので、undo が残したもの (パスを言われたら戻す)
    passed: bool,
}

fn main() {
    let spec = Spec {
        name: "edit",
        hooks: &["run", "ran"],
        keys: &[],
        tools: &[
            Tool { name: "read", desc: "ファイルを行の番号つきで読む。{path, lines (全部の行数), text}。paths でいくつもまとめて ({files: [...]}、\"a.rs:10-40\" で行の範囲)。ディレクトリなら {dir: true, entries}", args: READ, ro: true },
            Tool { name: "edit", desc: "ファイルの old をぴったり new に置きかえる (字下げだけのちがいは、ファイルに合わせる: note)。old が見つからないか、いくつもある (all でない) ならしくじる。edits に path をつけるといくつものファイルを 1 回で ({files: [...]})。undo で戻せる (1 回でみな)", args: EDIT, ro: false },
            Tool { name: "write", desc: "ファイルをまるごと書く (なければディレクトリごと作る)。undo で戻せる", args: WRITE, ro: false },
            Tool { name: "grep", desc: "ファイルかディレクトリの下から行の番号つきで探す (ripgrep があればそれで)。{matches: [{path, line, text, ctx?}], count, truncated, engine}。見つけた行には番号 n (行の前の 1 2 3。- は ctx の前後の行) がつき、hit でそのまわりを読める", args: GREP, ro: true },
            Tool { name: "sed", desc: "文字か正規表現で置きかえる (lines で行の範囲、count で数を確かめる)。{path, replaced, lines}。undo で戻せる", args: SED, ro: false },
            Tool { name: "lines", desc: "行の番号で置きかえる / 入れる (insert) / 消す (text なし)。old でいまの中身を確かめる。undo で戻せる", args: LINES, ro: false },
            Tool { name: "hit", desc: "grep の n 番のまわりを行の番号つきで読む。{n, path, line, text}", args: HIT, ro: true },
            Tool { name: "each", desc: "grep で見つけた行だけを置きかえる (only で番号をしぼる)。grep のあとで変わった行は飛ばす。undo 1 回で全部戻る。{changed: [{n, path, line, text}], skipped: [{n, why}]}", args: EACH, ro: false },
            Tool { name: "undo", desc: "いちばん新しい変更を戻す: edit / write / sed / lines / each と、run が変えたファイル (run の答えの changed。作ったものは消し、消したもの・変えたものはもとに。run のあとでまた変わったものは残して left に)。1 回の呼び出しで変えたものは 1 度に。くり返すと、もっと前へ (aish が動いているあいだの 100 回まで)", args: UNDO, ro: false },
        ],
    };
    let mut snaps: Vec<Snap> = Vec::new();
    let mut hits: Vec<Hit> = Vec::new();
    let mut watch = ran::Ran::default();
    let group = || GROUP.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    aish_plugin::run(spec, |ev, v| match ev {
        "run" => watch.before(v),
        "ran" => {
            let r = watch.after(v, group(), &mut snaps);
            trim(&mut snaps);
            r
        }
        "tool" => {
            group();
            let a = &v["args"];
            let path = resolve(s(v, "pwd"), s(a, "path"));
            let r = match s(v, "name") {
                "read" => read(s(v, "pwd"), &path, a),
                "edit" => edit(s(v, "pwd"), &path, a, &mut snaps),
                "write" => write(&path, s(a, "content").as_bytes(), &mut snaps),
                "grep" => grep(s(v, "pwd"), a, &mut hits),
                "hit" => hit(a, &hits),
                "each" => each(a, &mut hits, &mut snaps),
                "sed" => sed(&path, a, &mut snaps),
                "lines" => lines(&path, a, &mut snaps),
                "undo" => undo(&path, s(a, "path").is_empty(), s(v, "pwd"), &mut snaps),
                n => error(format!("{}: no such tool", n)),
            };
            trim(&mut snaps);
            r
        }
        _ => json!({}),
    });
}

/// 古い写しを、組ごとに捨てる (組の途中で切ると、undo が一部だけ戻してしまう)
fn trim(snaps: &mut Vec<Snap>) {
    let size = |x: &Snap| match &x.before {
        Was::Bytes(b) | Was::File(b, _) => b.len(),
        _ => 0,
    };
    let (mut n, mut bytes, mut last, mut from) = (0, 0, None, 0);
    for (i, x) in snaps.iter().enumerate().rev() {
        bytes += size(x);
        if last != Some(x.group) {
            last = Some(x.group);
            n += 1;
        }
        if n > KEEP || n > 1 && bytes > KEEP_BYTES {
            // この組から前は、みな
            from = snaps.iter().rposition(|y| y.group == x.group).map_or(i, |k| k) + 1;
            break;
        }
    }
    snaps.drain(..from);
}

/// 相対パスはシェルのいまのディレクトリから
fn resolve(pwd: &str, p: &str) -> PathBuf {
    let p = Path::new(p);
    if p.is_absolute() { p.to_path_buf() } else { Path::new(pwd).join(p) }
}

/// pattern を正規表現にする (regex でなければそのままの文字として)
fn matcher(a: &Value) -> Result<regex::Regex, Value> {
    let pat = s(a, "pattern");
    if pat.is_empty() {
        return Err(error("pattern is empty"));
    }
    let pat = if a["regex"].as_bool().unwrap_or(false) { pat.to_string() } else { regex::escape(pat) };
    // word: 単語ぴったり (rg の -w。tool で tools や tool_once を拾わない)
    let pat = if a["word"].as_bool().unwrap_or(false) { format!(r"\b(?:{})\b", pat) } else { pat };
    regex::RegexBuilder::new(&pat).case_insensitive(a["i"].as_bool().unwrap_or(false)).build().map_err(error)
}

/// 置きかえ (sed と each): pattern → replace か、subs: [{pattern, replace, regex?, i?}, ...] を順に。
/// regex と i は、subs の中になければ外のものを使う
struct Subs(Vec<(regex::Regex, String, bool)>);

impl Subs {
    /// 順にあてた行と、置きかえた数
    fn apply(&self, l: &str) -> (String, usize) {
        let mut cur = l.to_string();
        let mut n = 0;
        for (re, rep, lit) in &self.0 {
            let k = re.find_iter(&cur).count();
            if k > 0 {
                n += k;
                cur = if *lit { re.replace_all(&cur, regex::NoExpand(rep)).into_owned() } else { re.replace_all(&cur, rep.as_str()).into_owned() };
            }
        }
        (cur, n)
    }
}

fn subs(a: &Value) -> Result<Subs, Value> {
    let list: Vec<Value> = match a["subs"].as_array() {
        Some(v) if !v.is_empty() => v.clone(),
        Some(_) => return Err(error("subs is empty")),
        None => vec![a.clone()],
    };
    let mut out = Vec::new();
    for (k, x) in list.iter().enumerate() {
        let mut x = x.clone();
        for f in ["regex", "i", "word"] {
            if x.get(f).is_none() {
                x[f] = a[f].clone();
            }
        }
        let re = matcher(&x).map_err(|e| if list.len() > 1 { error(format!("{} (subs[{}])", s(&e, "error"), k)) } else { e })?;
        out.push((re, s(&x, "replace").to_string(), !x["regex"].as_bool().unwrap_or(false)));
    }
    Ok(Subs(out))
}

/// 長い行は切る (minify した JS など。答えが読めなくならないように)
const LINE_MAX: usize = 300;

fn clip_line(l: &str) -> String {
    let l = l.trim_end_matches(['\n', '\r']);
    if l.chars().count() <= LINE_MAX {
        return l.to_string();
    }
    let head: String = l.chars().take(LINE_MAX).collect();
    format!("{}…(+{} chars)", head, l.chars().count() - LINE_MAX)
}

fn grep(pwd: &str, a: &Value, hits: &mut Vec<Hit>) -> Value {
    let mut r = grep_raw(pwd, a);
    // 文字として何もなく、pattern が正規表現の形なら、正規表現として探しなおす (regex: true を忘れたとき。
    // a|b や with_json\( を文字として探すと、何もないとしか答えなかった)
    if r["count"] == 0 && !a["regex"].as_bool().unwrap_or(false) && looks_like_regex(s(a, "pattern")) {
        let mut b = a.clone();
        b["regex"] = json!(true);
        let again = grep_raw(pwd, &b);
        if again["count"].as_u64().unwrap_or(0) > 0 {
            r = again;
            r["as_regex"] = json!("no plain-text match, so the pattern was read as a regex");
        }
    }
    if r.get("error").is_none() {
        let ms = r["matches"].as_array().cloned().unwrap_or_default();
        r["matches"] = json!(number(ms, pwd, hits));
    }
    r
}

/// 正規表現でよく使う形があるか: a|b、\. \( \b などの \、.* .+、^ で始まる、$ で終わる
/// ([...] は a["name"] のようなコードにもあるので見ない)
fn looks_like_regex(p: &str) -> bool {
    p.contains('|') || p.contains('\\') || p.contains(".*") || p.contains(".+") || p.starts_with('^') || (p.ends_with('$') && p.len() > 1)
}

/// 見つけたものを、よく使うファイルが先になるように並べ (ファイルの中の順はそのまま)、
/// 見つけた行に番号 n をつけて hits に覚える。長い行はここで切る
fn number(ms: Vec<Value>, pwd: &str, hits: &mut Vec<Hit>) -> Vec<Value> {
    let scores = aish_plugin::path_scores();
    // ファイルごとのかたまり (出てきた順)
    let mut blocks: Vec<(String, Vec<Value>)> = Vec::new();
    for m in ms {
        let p = s(&m, "path").to_string();
        match blocks.last_mut() {
            Some((q, v)) if *q == p => v.push(m),
            _ => blocks.push((p, vec![m])),
        }
    }
    let score = |p: &str| scores.get(&resolve(pwd, p).display().to_string()).copied().unwrap_or(0.0);
    blocks.sort_by(|a, b| score(&b.0).total_cmp(&score(&a.0)));
    hits.clear();
    let mut out = Vec::new();
    for (_, v) in blocks {
        for mut m in v {
            let full = s(&m, "text").trim_end_matches(['\n', '\r']).to_string();
            m["text"] = json!(clip_line(&full));
            if m.get("ctx").is_none() {
                hits.push(Hit { path: resolve(pwd, s(&m, "path")), shown: s(&m, "path").to_string(), line: m["line"].as_u64().unwrap_or(0) as usize, text: full });
                m["n"] = json!(hits.len());
            }
            out.push(m);
        }
    }
    out
}

fn grep_raw(pwd: &str, a: &Value) -> Value {
    let re = match matcher(a) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let limit = a["limit"].as_u64().unwrap_or(200) as usize;
    if let Some(r) = grep_rg(pwd, a, limit) {
        return r;
    }
    if a.get("glob").is_some() {
        return error("glob needs rg (ripgrep: aipkg -S ripgrep)");
    }
    let root = resolve(pwd, if s(a, "path").is_empty() { "." } else { s(a, "path") });
    let ctx = a["context"].as_u64().unwrap_or(0) as usize;
    let mut files = Vec::new();
    walk(&root, &mut files);
    files.sort();
    let mut out = Vec::new();
    let mut count = 0;
    let mut truncated = false;
    'files: for f in &files {
        let Ok(b) = std::fs::read(f) else { continue };
        if b.len() > 8 << 20 || b[..b.len().min(8192)].contains(&0) {
            continue;
        }
        let text = String::from_utf8_lossy(&b);
        let ls: Vec<&str> = text.lines().collect();
        // 見せるのは pwd からの相対のパス (下にあれば)
        let shown = f.strip_prefix(pwd).ok().filter(|_| !pwd.is_empty()).map_or(f.display().to_string(), |r| r.display().to_string());
        let mut last = 0usize; // 出した最後の行 (前後の行を重ねて出さない)
        for (i, l) in ls.iter().enumerate() {
            if !re.is_match(l) {
                continue;
            }
            if count >= limit {
                truncated = true;
                break 'files;
            }
            count += 1;
            let from = i.saturating_sub(ctx).max(last);
            for (j, t) in ls.iter().enumerate().take(i).skip(from) {
                out.push(json!({ "path": shown, "line": j + 1, "text": t, "ctx": true }));
            }
            out.push(json!({ "path": shown, "line": i + 1, "text": l }));
            let end = (i + 1 + ctx).min(ls.len());
            for (j, t) in ls.iter().enumerate().take(end).skip(i + 1) {
                if re.is_match(t) {
                    break;
                }
                out.push(json!({ "path": shown, "line": j + 1, "text": t, "ctx": true }));
            }
            last = end.max(i + 1);
        }
    }
    json!({ "matches": out, "count": count, "truncated": truncated, "engine": "aish" })
}

/// rg (ripgrep) で探す。rg がなければ None (aish の中のもので探す)
fn grep_rg(pwd: &str, a: &Value, limit: usize) -> Option<Value> {
    // 番号が呼ぶたびに変わらないように、パスの順で (rg は 1 つのスレッドで探す)
    let mut args: Vec<String> = vec!["--sort".into(), "path".into()];
    if !a["regex"].as_bool().unwrap_or(false) {
        args.push("-F".into());
    }
    if a["i"].as_bool().unwrap_or(false) {
        args.push("-i".into());
    }
    if a["word"].as_bool().unwrap_or(false) {
        args.push("-w".into());
    }
    if a["hidden"].as_bool().unwrap_or(false) {
        args.push("--hidden".into());
    }
    if let Some(c) = a["context"].as_u64().filter(|c| *c > 0) {
        args.push(format!("-C{}", c));
    }
    let globs: Vec<String> = match &a["glob"] {
        Value::String(g) => vec![g.clone()],
        Value::Array(v) => v.iter().filter_map(|g| g.as_str().map(String::from)).collect(),
        _ => vec![],
    };
    for g in globs {
        args.push("-g".into());
        args.push(g);
    }
    args.extend(["-e".into(), s(a, "pattern").to_string(), "--".into(), if s(a, "path").is_empty() { ".".into() } else { s(a, "path").to_string() }]);
    let r = aish_plugin::rg_json(pwd, &args, limit)?;
    if r.status == 2 && r.items.is_empty() {
        return Some(error(format!("rg: {}", r.err.trim())));
    }
    let mut out = Vec::new();
    let mut count = 0;
    for it in &r.items {
        let d = &it["data"];
        let path = aish_plugin::rg_text(&d["path"]);
        let path = path.strip_prefix("./").unwrap_or(&path).to_string();
        let mut m = json!({ "path": path, "line": d["line_number"], "text": aish_plugin::rg_text(&d["lines"]) });
        if it["type"] == "context" {
            m["ctx"] = json!(true);
        } else {
            count += 1;
        }
        out.push(m);
    }
    Some(json!({ "matches": out, "count": count, "truncated": r.truncated, "engine": "rg" }))
}

/// ディレクトリの下のファイル (. で始まるもの、target、node_modules はのぞく)
fn walk(p: &Path, out: &mut Vec<PathBuf>) {
    let Ok(m) = std::fs::symlink_metadata(p) else { return };
    if m.is_file() {
        out.push(p.to_path_buf());
        return;
    }
    if !m.is_dir() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(p) else { return };
    for e in rd.flatten() {
        let n = e.file_name();
        let n = n.to_string_lossy();
        if n.starts_with('.') || n == "target" || n == "node_modules" {
            continue;
        }
        walk(&e.path(), out);
    }
}

/// "12" "10-20" "10-" → (はじめ, おわり) (1 から。おわりは含む)
fn range(r: &str) -> Option<(usize, usize)> {
    if r.is_empty() {
        return Some((1, usize::MAX));
    }
    let (a, b) = r.split_once('-').unwrap_or((r, r));
    let a: usize = a.trim().parse().ok()?;
    let b: usize = if b.trim().is_empty() { usize::MAX } else { b.trim().parse().ok()? };
    (a >= 1 && b >= a).then_some((a, b))
}

fn sed(path: &Path, a: &Value, snaps: &mut Vec<Snap>) -> Value {
    let re = match subs(a) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let Some((from, to)) = range(s(a, "lines")) else { return error(format!("{}: bad lines (give 12, 10-20 or 10-)", s(a, "lines"))) };
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => return error(format!("{}: {}", path.display(), e)),
    };
    let mut out = String::new();
    let mut n = 0;
    let mut changed = Vec::new();
    for (i, l) in text.split_inclusive('\n').enumerate() {
        let (new, k) = if (from..=to).contains(&(i + 1)) { re.apply(l) } else { (l.to_string(), 0) };
        if k > 0 {
            n += k;
            changed.push(i + 1);
        }
        out.push_str(&new);
    }
    if n == 0 {
        return error(format!("{}: pattern not found", path.display()));
    }
    if let Some(c) = a["count"].as_u64()
        && c as usize != n
    {
        return error(format!("{}: would replace {} (count says {}). lines: {:?}", path.display(), n, c, changed));
    }
    match write(path, out.as_bytes(), snaps) {
        r if r.get("error").is_some() => r,
        _ => {
            // 変えた行とまわり (edit と同じ形)
            let starts: Vec<usize> = std::iter::once(0).chain(out.match_indices('\n').map(|(i, _)| i + 1)).collect();
            let spans: Vec<(usize, usize)> = changed.iter().filter_map(|&l| starts.get(l - 1).map(|&a| (a, out[a..].find('\n').unwrap_or(out.len() - a)))).collect();
            let (_, shown) = around(&out, &spans);
            json!({ "path": path.display().to_string(), "replaced": n, "lines": changed, "text": shown })
        }
    }
}

fn lines(path: &Path, a: &Value, snaps: &mut Vec<Snap>) -> Value {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => return error(format!("{}: {}", path.display(), e)),
    };
    let mut ls: Vec<String> = text.split_inclusive('\n').map(String::from).collect();
    let from = a["from"].as_u64().unwrap_or(0) as usize;
    if from < 1 {
        return error("from starts at 1");
    }
    let insert = a["insert"].as_bool().unwrap_or(false);
    let to = if insert { from - 1 } else { a["to"].as_u64().map_or(from, |t| t as usize) };
    let max = if insert { ls.len() + 1 } else { ls.len() };
    if from < 1 || from > max || (!insert && to < from) || to > ls.len() {
        return error(format!("{}: lines {}-{} out of 1-{}", path.display(), from, to, ls.len()));
    }
    if let Some(old) = a["old"].as_str() {
        let now: String = ls[from - 1..to].concat();
        if now.trim_end_matches('\n') != old.trim_end_matches('\n') {
            return error(format!("{}: lines {}-{} are now:\n{}", path.display(), from, to, now));
        }
    }
    // 終わりの行に改行がなければ、足す行の前に入れる
    if insert && from == ls.len() + 1 && ls.last().is_some_and(|l| !l.ends_with('\n')) {
        ls.last_mut().unwrap().push('\n');
    }
    let mut new: Vec<String> = Vec::new();
    if let Some(t) = a["text"].as_str().filter(|t| !t.is_empty()) {
        new = t.split_inclusive('\n').map(String::from).collect();
        if let Some(l) = new.last_mut()
            && !l.ends_with('\n')
        {
            l.push('\n');
        }
    }
    let (removed, inserted) = (to + 1 - from, new.len());
    ls.splice(from - 1..to, new);
    let out = ls.concat();
    match write(path, out.as_bytes(), snaps) {
        r if r.get("error").is_some() => r,
        _ => json!({ "path": path.display().to_string(), "removed": removed, "inserted": inserted, "lines": ls.len() }),
    }
}

/// read: path をひとつ。paths なら ["a.rs", "b.rs:10-40"] をまとめて (行の範囲は :N / :N-M / :N-)。
/// ディレクトリなら中の名前の一覧 (ディレクトリは / をつける)
fn read(pwd: &str, path: &Path, a: &Value) -> Value {
    let Some(list) = a["paths"].as_array() else { return read_one(path, a) };
    let files: Vec<Value> = list
        .iter()
        .map(|p| {
            let p = p.as_str().unwrap_or("");
            let (file, range) = match p.rsplit_once(':') {
                Some((f, r)) if !r.is_empty() && r.chars().all(|c| c.is_ascii_digit() || c == '-') => (f, Some(r)),
                _ => (p, None),
            };
            let mut a = a.clone();
            if let Some(r) = range {
                let (from, to) = r.split_once('-').unwrap_or((r, r));
                let from: u64 = from.parse().unwrap_or(1).max(1);
                a["offset"] = json!(from);
                if let Ok(to) = to.parse::<u64>() {
                    a["limit"] = json!(to.saturating_sub(from) + 1);
                }
            }
            let v = read_one(&resolve(pwd, file), &a);
            if v["error"].is_null() { v } else { json!({ "path": p, "error": v["error"] }) }
        })
        .collect();
    json!({ "files": files })
}

fn read_one(path: &Path, a: &Value) -> Value {
    if path.is_dir() {
        let mut names: Vec<String> = match std::fs::read_dir(path) {
            Ok(d) => d
                .flatten()
                .map(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    if e.path().is_dir() { n + "/" } else { n }
                })
                .collect(),
            Err(e) => return error(format!("{}: {}", path.display(), e)),
        };
        names.sort();
        return json!({ "path": path.display().to_string(), "dir": true, "entries": names });
    }
    let text = match std::fs::read(path) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) => return error(format!("{}: {}", path.display(), e)),
    };
    let from = a["offset"].as_u64().unwrap_or(1).max(1) as usize;
    let limit = a["limit"].as_u64().unwrap_or(2000) as usize;
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::new();
    for (i, l) in lines.iter().enumerate().skip(from - 1).take(limit) {
        out.push_str(&format!("{:6}\t{}\n", i + 1, l));
    }
    json!({ "path": path.display().to_string(), "lines": lines.len(), "text": out })
}

/// edit: old → new。edits: [{old, new, all?, path?}, ...] なら順に (前のものを変えたあとの中身に) あてて、
/// どれかがしくじれば何も書かない (ぜんぶか、なにもしないか)。path のある edits は、そのファイルに
/// (いくつものファイルでも、ぜんぶか、なにもしないか。undo 1 回でみな戻る)
fn edit(pwd: &str, path: &Path, a: &Value, snaps: &mut Vec<Snap>) -> Value {
    let list: Vec<Value> = match a["edits"].as_array() {
        Some(v) => v.clone(),
        None => vec![a.clone()],
    };
    if list.is_empty() {
        return error("edits is empty");
    }
    // ファイルごとに (出てきた順)。edits の番号も覚えておく
    let mut files: Vec<(PathBuf, Vec<(usize, &Value)>)> = Vec::new();
    // 同じファイルを 2 つの名前 (リンクや a/../b) で言われても、1 つに (べつべつに書くと、前の変更が消える)
    let same = |a: &Path, b: &Path| a == b || std::fs::metadata(a).ok().zip(std::fs::metadata(b).ok()).is_some_and(|(a, b)| (a.dev(), a.ino()) == (b.dev(), b.ino()));
    for (i, e) in list.iter().enumerate() {
        let p = if s(e, "path").is_empty() { path.to_path_buf() } else { resolve(pwd, s(e, "path")) };
        match files.iter_mut().find(|(q, _)| same(q, &p)) {
            Some((_, v)) => v.push((i, e)),
            None => files.push((p, vec![(i, e)])),
        }
    }
    // 先にぜんぶ確かめてから書く
    let mut done = Vec::new();
    for (p, es) in &files {
        match edit_text(p, es, list.len() > 1) {
            Ok(r) => done.push((p, r)),
            Err(e) => return e,
        }
    }
    let mut out = Vec::new();
    for (p, (text, replaced, spans, notes)) in done {
        if let r = write(p, text.as_bytes(), snaps)
            && r.get("error").is_some()
        {
            return r;
        }
        let (lines, shown) = around(&text, &spans);
        let mut r = json!({ "path": p.display().to_string(), "replaced": replaced, "lines": lines, "text": shown });
        if !notes.is_empty() {
            r["note"] = json!(notes.join("; "));
        }
        out.push(r);
    }
    if out.len() == 1 { out.remove(0) } else { json!({ "files": out }) }
}

/// edits をあてた中身と、置きかえた数と、変えたところ (バイトの場所と長さ) と、old がぴったりでなかったところ
type Edited = (String, usize, Vec<(usize, usize)>, Vec<String>);

/// 1 つのファイルに edits ([(edits の番号, edit)]) をあてる
fn edit_text(path: &Path, list: &[(usize, &Value)], many: bool) -> Result<Edited, Value> {
    let mut text = std::fs::read_to_string(path).map_err(|e| error(format!("{}: {}", path.display(), e)))?;
    let mut replaced = 0;
    let mut spans: Vec<(usize, usize)> = vec![];
    let mut notes = vec![];
    for &(i, e) in list {
        // いくつもあるときは、どれでしくじったか (edits の何番目か) を言う
        let at = if many { format!(" (edits[{}])", i) } else { String::new() };
        let (old, new) = (s(e, "old"), s(e, "new"));
        if old.is_empty() {
            return Err(error(format!("old is empty{}", at)));
        }
        let n = text.matches(old).count();
        let all = e["all"].as_bool().unwrap_or(false);
        // 置きかえるところ (バイト) と、入れるもの
        let (at, new) = if n == 0 {
            let f = fit(&text, old, new).map_err(|e| error(format!("{}: old not found{}{}{}", path.display(), at, if e.is_empty() { "" } else { ": " }, e)))?;
            notes.push(f.note);
            (vec![f.at], f.new)
        } else if n > 1 && !all {
            let lines: Vec<String> = text.match_indices(old).take(10).map(|(i, _)| (text[..i].matches('\n').count() + 1).to_string()).collect();
            return Err(error(format!("{}: old found {} times, lines {} (make it longer, or all: true){}", path.display(), n, lines.join(", "), at)));
        } else {
            (text.match_indices(old).map(|(i, _)| i..i + old.len()).collect(), new.to_string())
        };
        // うしろから置きかえ、変えたところ (バイトの場所と長さ) を覚えておく。前のものの場所はずらす
        replaced += at.len();
        for p in at.into_iter().rev() {
            let d = new.len() as isize - p.len() as isize;
            for sp in spans.iter_mut() {
                if sp.0 > p.start {
                    sp.0 = (sp.0 as isize + d) as usize;
                }
            }
            spans.push((p.start, new.len()));
            text.replace_range(p, &new);
        }
    }
    Ok((text, replaced, spans, notes))
}

/// 変えたところ (spans) の行と、前後 2 行を read と同じ形で (40 行まで)。答えの lines は変えた行の番号
fn around(text: &str, spans: &[(usize, usize)]) -> (Vec<usize>, String) {
    let all: Vec<&str> = text.lines().collect();
    let mut changed: Vec<(usize, usize)> = spans
        .iter()
        .map(|&(p, len)| {
            let a = text[..p.min(text.len())].matches('\n').count() + 1;
            let b = a + text[p.min(text.len())..(p + len).min(text.len())].matches('\n').count();
            (a, b)
        })
        .collect();
    changed.sort();
    let mut show: Vec<(usize, usize)> = vec![];
    for &(a, b) in &changed {
        let (x, y) = (a.saturating_sub(2).max(1), (b + 2).min(all.len().max(1)));
        match show.last_mut() {
            Some(l) if x <= l.1 + 1 => l.1 = l.1.max(y),
            _ => show.push((x, y)),
        }
    }
    let mut out = String::new();
    let mut n = 0;
    for (k, &(x, y)) in show.iter().enumerate() {
        if k > 0 {
            out.push_str("   ...\n");
        }
        for i in x..=y {
            if n == 40 {
                out.push_str("   ... (more changes)\n");
                return (changed.iter().map(|c| c.0).collect(), out);
            }
            if let Some(l) = all.get(i - 1) {
                out.push_str(&format!("{:6}\t{}\n", i, l));
                n += 1;
            }
        }
    }
    (changed.iter().map(|c| c.0).collect(), out)
}

fn hit(a: &Value, hits: &[Hit]) -> Value {
    let n = a["n"].as_u64().unwrap_or(0) as usize;
    let Some(h) = n.checked_sub(1).and_then(|i| hits.get(i)) else { return error(format!("no hit {} (grep found {})", n, hits.len())) };
    let c = a["context"].as_u64().unwrap_or(5) as usize;
    let from = h.line.saturating_sub(c).max(1);
    let mut r = read_one(&h.path, &json!({ "offset": from, "limit": c * 2 + 1 }));
    r["n"] = json!(n);
    r["line"] = json!(h.line);
    r
}

fn each(a: &Value, hits: &mut [Hit], snaps: &mut Vec<Snap>) -> Value {
    let re = match subs(a) {
        Ok(r) => r,
        Err(e) => return e,
    };
    if hits.is_empty() {
        return error("grep first");
    }
    let only: Vec<usize> = a["only"].as_array().map(|v| v.iter().filter_map(|x| x.as_u64().map(|x| x as usize)).collect()).unwrap_or_default();
    let mut changed = Vec::new();
    let mut skipped = Vec::new();
    // ファイルごとに読んで、まとめて書く
    let mut files: Vec<PathBuf> = Vec::new();
    for (i, h) in hits.iter().enumerate() {
        if (only.is_empty() || only.contains(&(i + 1))) && !files.contains(&h.path) {
            files.push(h.path.clone());
        }
    }
    for f in files {
        let text = match std::fs::read_to_string(&f) {
            Ok(t) => t,
            Err(e) => {
                skipped.push(json!({ "path": f.display().to_string(), "why": e.to_string() }));
                continue;
            }
        };
        let mut ls: Vec<String> = text.split_inclusive('\n').map(String::from).collect();
        let mut any = false;
        for (i, h) in hits.iter_mut().enumerate() {
            if h.path != f || !(only.is_empty() || only.contains(&(i + 1))) {
                continue;
            }
            let Some(l) = h.line.checked_sub(1).and_then(|k| ls.get_mut(k)) else {
                skipped.push(json!({ "n": i + 1, "why": "line is gone" }));
                continue;
            };
            let end = &l[l.trim_end_matches(['\n', '\r']).len()..];
            let body = l.trim_end_matches(['\n', '\r']);
            if body != h.text {
                skipped.push(json!({ "n": i + 1, "why": "changed since grep", "now": clip_line(body) }));
                continue;
            }
            let (new, k) = re.apply(body);
            if k == 0 {
                skipped.push(json!({ "n": i + 1, "why": "pattern not in this line" }));
                continue;
            }
            *l = format!("{}{}", new, end);
            changed.push(json!({ "n": i + 1, "path": h.shown, "line": h.line, "text": clip_line(&new) }));
            h.text = new;
            any = true;
        }
        if any && let r = write(&f, ls.concat().as_bytes(), snaps)
            && r.get("error").is_some()
        {
            return r;
        }
    }
    json!({ "changed": changed, "skipped": skipped })
}

/// 中身を書きかえる。はじめに空にはしない: ディスクがいっぱいなどで途中で止まったら、前の中身を、もうある場所に書きもどす
fn put(path: &Path, content: &[u8], before: Option<&[u8]>) -> std::io::Result<()> {
    use std::io::{Seek, Write};
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(path)?;
    let mut fill = |b: &[u8]| {
        f.rewind()?;
        f.write_all(b)?;
        if f.metadata()?.len() > b.len() as u64 { f.set_len(b.len() as u64) } else { Ok(()) }
    };
    let r = fill(content);
    if r.is_err() {
        let _ = match before {
            Some(b) => fill(b),
            None => std::fs::remove_file(path),
        };
    }
    r
}

/// 中身の印
fn sum(b: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    b.hash(&mut h);
    h.finish()
}

fn write(path: &Path, content: &[u8], snaps: &mut Vec<Snap>) -> Value {
    let before = match std::fs::read(path) {
        Ok(b) => Was::Bytes(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Was::None,
        // 読めないものは、undo で戻せない
        Err(e) => return error(format!("{}: {}", path.display(), e)),
    };
    // なかったディレクトリ (深いものが先)
    let dirs: Vec<PathBuf> = path.ancestors().skip(1).take_while(|d| !d.as_os_str().is_empty() && !d.exists()).map(Path::to_path_buf).collect();
    if let Some(d) = path.parent()
        && let Err(e) = std::fs::create_dir_all(d)
    {
        return error(format!("{}: {}", d.display(), e));
    }
    if let Err(e) = put(path, content, if let Was::Bytes(b) = &before { Some(b) } else { None }) {
        return error(format!("{}: {}", path.display(), e));
    }
    let created = matches!(before, Was::None);
    snaps.push(Snap { group: GROUP.load(std::sync::atomic::Ordering::Relaxed), path: path.to_path_buf(), before, dirs, run: None, after: Some(sum(content)), keep: false, passed: false });
    json!({ "path": path.display().to_string(), "bytes": content.len(), "created": created })
}

fn undo(path: &Path, latest: bool, pwd: &str, snaps: &mut Vec<Snap>) -> Value {
    // path があればそのファイルの最後の変更、なければいちばん新しい組 (each なら何ファイルでも) をみな
    let take: Vec<Snap> = if latest {
        let Some(g) = snaps.iter().rfind(|x| !x.passed).map(|x| x.group) else { return error("nothing to undo") };
        snaps.extract_if(.., |x| x.group == g).collect()
    } else {
        let Some(i) = snaps.iter().rposition(|x| x.path == path) else { return error("nothing to undo") };
        vec![snaps.remove(i)]
    };
    if take.iter().any(|x| x.run.is_some()) {
        let (r, passed) = ran::undo(take, !latest, pwd);
        snaps.extend(passed);
        snaps.sort_by_key(|x| x.group);
        return r;
    }
    let (mut done, mut left) = (Vec::new(), Vec::new());
    for snap in take.into_iter().rev() {
        let now = std::fs::read(&snap.path).ok();
        // そのあとで人や道具が直していれば、戻すと、それが消える
        let why = if latest && now.as_deref().map(sum) != snap.after {
            Some("changed again after the edit (undo with path restores it anyway)".to_string())
        } else {
            let r = match &snap.before {
                Was::Bytes(b) | Was::File(b, _) => put(&snap.path, b, now.as_deref()),
                _ => std::fs::remove_file(&snap.path),
            };
            r.err().map(|e| e.to_string())
        };
        let name = snap.path.display().to_string();
        if let Some(why) = why {
            left.push(json!({ "path": name, "why": why }));
            snaps.push(Snap { passed: true, ..snap });
            continue;
        }
        for d in &snap.dirs {
            let _ = std::fs::remove_dir(d);
        }
        done.push(json!({ "path": name, "removed": matches!(snap.before, Was::None) }));
    }
    snaps.sort_by_key(|x| x.group);
    match (done.len(), left.len()) {
        (0, 1) => error(format!("{}: {}", s(&left[0], "path"), s(&left[0], "why"))),
        (1, 0) => done.remove(0),
        (_, 0) => json!({ "undone": done }),
        _ => json!({ "undone": done, "left": left }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(group: u64, n: usize) -> Snap {
        Snap { group, path: "x".into(), before: Was::Bytes(vec![0; n]), dirs: vec![], run: None, after: None, keep: false, passed: false }
    }

    // 捨てるのは組ごと。150 ファイルを変えた 1 回も、半分だけにはならない
    #[test]
    fn trims_whole_groups() {
        let groups = |v: &[Snap]| {
            let mut g: Vec<u64> = v.iter().map(|x| x.group).collect();
            g.dedup();
            g
        };
        let mut v: Vec<Snap> = (0..150).map(|_| snap(1, 1)).collect();
        trim(&mut v);
        assert_eq!(v.len(), 150);
        v.extend((2..=100).map(|g| snap(g, 1)));
        trim(&mut v);
        assert_eq!((v.len(), groups(&v).len()), (249, 100));
        v.push(snap(101, 1));
        trim(&mut v);
        assert_eq!((v.len(), v[0].group), (100, 2));
        v.push(snap(102, KEEP_BYTES + 1));
        trim(&mut v);
        assert_eq!(groups(&v), [102]);
    }

    #[test]
    fn edits_and_undo() {
        let d = std::env::temp_dir().join(format!("aish-edit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let (a, b, pwd) = (d.join("a"), d.join("b"), d.to_str().unwrap());
        let read = |p: &Path| std::fs::read_to_string(p).unwrap();
        std::fs::write(&a, "one two three\n").unwrap();
        std::os::unix::fs::symlink("a", &b).unwrap();
        let mut v = vec![];
        // 2 つの名前で同じファイル: どちらの変更ものこる
        let r = edit(pwd, &a, &json!({ "edits": [{ "path": "a", "old": "one", "new": "1" }, { "path": "b", "old": "two", "new": "2" }, { "path": "sub/../a", "old": "three", "new": "3" }] }), &mut v);
        assert_eq!((read(&a).as_str(), v.len()), ("1 2 3\n", 1), "{}", r);
        // 人が直したあとは、パスを言われるまで戻さない
        std::fs::write(&a, "mine\n").unwrap();
        assert!(undo(&a, true, pwd, &mut v).get("error").is_some() && read(&a) == "mine\n");
        assert_eq!(undo(&a, true, pwd, &mut v)["error"], "nothing to undo");
        assert!(undo(&a, false, pwd, &mut v).get("error").is_none());
        assert_eq!((read(&a).as_str(), v.len()), ("one two three\n", 0));
        // 短くするのと、なかったもの。続けて戻せる
        GROUP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        write(&a, b"x", &mut v);
        GROUP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        write(&d.join("n/e/w"), b"y", &mut v);
        assert_eq!((read(&a).as_str(), undo(&a, true, pwd, &mut v)["removed"].as_bool()), ("x", Some(true)));
        assert!(!d.join("n").exists());
        undo(&a, true, pwd, &mut v);
        assert_eq!(read(&a), "one two three\n");
        // 読めないもの (ディレクトリ) を「なかった」ことにしない
        assert!(write(&d.join("sub"), b"z", &mut v).get("error").is_some() && v.is_empty());
        std::fs::remove_dir_all(&d).unwrap();
    }

    // 文字として何もないとき、正規表現として探しなおす形
    #[test]
    fn regex_looking_patterns() {
        for p in ["upstream\\.json|pkg\\.json", "with_json\\(", "fn .*build", "^use ", "end$"] {
            assert!(looks_like_regex(p), "{}", p);
        }
        for p in ["with_json(", "a[\"name\"]", "fn main", "$", "price: 5$x"] {
            assert!(!looks_like_regex(p), "{}", p);
        }
    }
}
