// 実演: 見ている人に、vim で直していくところを、声とわくで 1 つずつ話しながら見せる (ツール demo)
//   1 つ分は: 指す (find か、これから直すところを光るわくで) → 言う (aivoice。画面の下に字幕も) → 言いおえたら、打って直す、動かす
// はじめる前に、直すところと指すところがみな合うかを、中身の写しの上でためす (おけいこ)。だめなら、何も見せないうちに言う。
// 見ている人やユーザーの書いたこと (asked) は、カード (ainotify) に出して、きりのいいところ (ステップのあいだ) でこたえ、つづきへ。
// 見せるのは、うしろの糸で: AI の客が答えを待つのは 1 分までなので、それより長ければ running で返し、つづきは demo だけで待つ
use crate::{Me, ask, place, vim, whereabouts};
use aish_plugin::Ty::*;
use aish_plugin::{Arg, Tool, Value, aiterm, aiwm, arg, fit::fit, json, s};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const STEP: &[Arg] = &[
    arg("say", Str, "声と字幕で言うこと (話しことばで、短く 1 文か 2 文)。言いおえてから、直す"),
    arg("file", Str, "ここからは、このファイル (なければ、前のと同じ)"),
    arg("find", Str, "指すところ: そこの字 (何行でもよい。字下げは気にしない。1 か所に決まるように)。なければ old のところ"),
    arg("output", Bool, "find は、動かしたものの出力 (下の窓) の中"),
    arg("old", Str, "置きかえるもの (vim と同じ)"),
    arg("new", Str, "かわりに入れるもの。1 字ずつ打って見せる"),
    arg("ex", Str, "ex コマンド (w など)"),
    arg("run", Str, "保存して、下の窓で動かす。しくじったら、実演はそこで止まる"),
    arg("live", Bool, "この run は、ソースの右の、本物の端末の窓で (動く絵や、色のあるもの。vim と同じ)"),
    arg("talk", Str, "この run が動いているあいだに言うこと (動く絵の説明など)。すぐにしくじったら、言わない"),
    arg("fails", Bool, "この run は、しくじるところを見せる (うまくいったら、そこで止まる)"),
    arg("keys", Str, "打つキー (vim と同じ)"),
    arg("wait", Num, "さいごに、そのまま見せておく秒"),
    arg("chapter", Str, "録画か配信をしていれば、ここから、この題の章 (短く。あとの編集と、動画の説明に使える)"),
];

const DEMO: &[Arg] = &[
    arg("script", Str, "台本。名前 (planet など。なければ、あるものを言う) か、ファイル (.json: ここの引数と、needs {コマンド: それの入ったパッケージ}。find と old と new は、行の並びでもよい)。作るファイルは ~/demo/名前 に (もうあれば 名前-2)。steps はいらない"),
    arg("steps", Objs(STEP), "見せるもの。上から順に。1 つの中は chapter → find と say → old を new に → ex → run と talk → keys → wait"),
    arg("asked", Str, "見ている人やユーザーの書いた質問やことば。その人の字のまま (作らない、直さない)。すぐカードに出し、say でこたえたら消す。実演の途中なら、いまのステップが終わったところでこたえて、つづきへ (待たずに返る)。steps や script といっしょなら、はじめに。どちらもなければ、いまこたえる (vim はいらない)"),
    arg("by", Str, "asked を書いた人 (atproto の handle なら、アバターも出る)"),
    arg("say", Str, "asked へのこたえ (声と字幕。話しことばで、短く)"),
    arg("find", Str, "こたえるあいだ、わくで指すところ (実演の途中だけ。いま開いているものの中の字)"),
    arg("font", Int, "見せているあいだの、端末の字の大きさ (画素。終わったら戻す)。なければ、窓に 96 桁と 26 行が入るところまで大きく。0 なら変えない"),
    arg("pace", Int, "1 文字に何 ms で打つか (既定 35)"),
    arg("voice", Bool, "false なら、声なしで字幕だけ"),
    arg("stop", Bool, "やめる (いましていることが終わったら)"),
    arg("wait_ms", Int, "終わるのを待つ長さ (既定で、いちばん長い 50000)。過ぎたら running: true"),
    arg("server", Str, "vim の名前 (vim と同じ)"),
    arg("room", Str, "aibox の部屋 (vim と同じ)"),
];

pub const TOOL: Tool = Tool {
    name: "demo",
    desc: "画面の vim で直していくところを、見ている人 (配信など) に、声と光るわくで話しながら 1 つずつ見せる。steps を順に、とぎれずに。はじめる前に、直すところがみな合うかをためし、だめなら何も見せずに言う。答えは {done, of, runs (動かしたものの status と out), file, line}。とちゅうでしくじれば、そこで止まって error。長ければ running: true で、つづきは何も渡さずに待つ。そのあいだに書かれた質問には asked と say で: きりのいいところでこたえて、つづきへ (話しながら見せるなら、wait_ms を短くして待つ)",
    args: DEMO,
    ro: false,
};

const PACE: u64 = 35;
/// 声がないとき、字幕を読む時間 (aivoice の、音のないときと同じ)
const READ: (u64, u64) = (800, 150);
/// ことばなしで指すとき、かこんでおく時間と、直したあとのひと息
const POINT: Duration = Duration::from_millis(1500);
const BREATH: Duration = Duration::from_millis(500);
/// 字が端末に出るのを待つ時間
const APPEARS: Duration = Duration::from_millis(1000);
/// 見せるときの字の大きさ: 窓にこれだけの桁と行が入るところまで。これより大きくはせず、変わりが少なければ、そのまま
const FITS: (u32, u32) = (96, 26);
const LARGE: u32 = 48;
const WORTH: u32 = 3;
const TICK: Duration = Duration::from_millis(20);
/// わくは、ことばが出るまでに (声ができるのを待つあいだに) 消えないように、このたびに出しなおす (aiwm は 4 秒で消す)
const AGAIN: Duration = Duration::from_secs(2);
/// 1 度に待つのと、動かしたものを待つのはここまで
const LONGEST: Duration = Duration::from_secs(50);
const RUN: Duration = Duration::from_secs(600);
/// 動かしたものの出力で、答えに入れる長さ (終わりのほう)
const OUT: usize = 1500;

#[derive(Clone, Debug, Default, PartialEq)]
struct Step {
    say: String,
    file: String,
    find: String,
    output: bool,
    edit: Option<(String, String)>,
    ex: String,
    run: String,
    live: bool,
    talk: String,
    fails: bool,
    keys: String,
    wait: f64,
    chapter: String,
}

/// 書かれたことと、そのこたえ
struct Ask {
    asked: String,
    by: String,
    say: String,
    find: String,
    /// カードの id
    id: String,
}

impl Ask {
    /// 引数にあれば
    fn of(a: &Value) -> Result<Option<Ask>, String> {
        static NTH: AtomicUsize = AtomicUsize::new(1);
        let words = |k: &str| s(a, k).split_whitespace().collect::<Vec<_>>().join(" ");
        let (asked, say) = (s(a, "asked").trim().to_string(), words("say"));
        match (asked.is_empty(), say.is_empty()) {
            (true, true) => Ok(None),
            (false, false) => Ok(Some(Ask { asked, by: words("by"), say, find: s(a, "find").trim().into(), id: format!("asked-{}-{}", std::process::id(), NTH.fetch_add(1, Relaxed)) })),
            _ => Err("asked and say go together: what they wrote, and what you answer (what a step says goes in steps)".into()),
        }
    }

    /// カードに。だめなら、そのわけ
    fn card(&self) -> Option<String> {
        ainotify(&["send", "--live", "--keep", "--id", &self.id, "--by", &self.by, "--", &self.asked])
    }

    fn off(&self) {
        ainotify(&["clear", &self.id]);
    }
}

fn ainotify(args: &[&str]) -> Option<String> {
    match Command::new("ainotify").args(args).env("XDG_RUNTIME_DIR", aiterm::dir()).stdin(Stdio::null()).output() {
        Ok(o) if o.status.success() => None,
        Ok(o) => Some(format!("no card: {}", String::from_utf8_lossy(&o.stderr).trim())),
        Err(e) => Some(format!("no card: ainotify: {} (ap -S ainotify)", e)),
    }
}

/// パッケージの台本のあるところ
const SCRIPTS: &str = "/usr/share/aish/demo";

/// 台本を読んで、引数に: (引数, 作るファイルを置くところ)。じかに渡された引数のほうが先。何も見せないうちに、いるものがあるかも見る
fn script(a: &Value, pwd: &str, home: &str, scripts: &str) -> Result<(Value, String), String> {
    let name = s(a, "script");
    let file = if name.contains(['/', '.']) { Path::new(pwd).join(name) } else { Path::new(scripts).join(format!("{}.json", name)) };
    let text = std::fs::read_to_string(&file).map_err(|e| {
        let mut all: Vec<String> = std::fs::read_dir(scripts).into_iter().flatten().flatten().filter_map(|f| Some(f.file_name().to_str()?.strip_suffix(".json")?.to_string())).collect();
        all.sort();
        format!("script {}: {}. here: {}", file.display(), e, if all.is_empty() { "none".into() } else { all.join(", ") })
    })?;
    let mut all: Value = text.parse().map_err(|e| format!("script {}: {}", file.display(), e))?;
    let o = all.as_object_mut().ok_or("script: not {steps, ...}")?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let lost: Vec<String> = o.remove("needs").as_ref().and_then(|n| n.as_object()).into_iter().flatten().filter(|(c, _)| !std::env::split_paths(&path).any(|d| d.join(c).is_file())).map(|(c, p)| format!("{} (ap -S {})", c, p.as_str().unwrap_or(c))).collect();
    if !lost.is_empty() {
        return Err(format!("nothing was shown yet: this script needs {}", lost.join(", ")));
    }
    for (k, v) in a.as_object().into_iter().flatten().filter(|(k, v)| *k != "script" && !v.is_null()) {
        o.insert(k.clone(), v.clone());
    }
    let stem = file.file_stem().and_then(|n| n.to_str()).unwrap_or("demo");
    // 前に作ったものには、さわらない
    let dir = (1..).map(|n| if n == 1 { format!("{}/demo/{}", home, stem) } else { format!("{}/demo/{}-{}", home, stem, n) }).find(|d| std::fs::read_dir(d).map_or(true, |mut l| l.next().is_none())).unwrap();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {}", dir, e))?;
    Ok((all, dir))
}

/// 引数の steps を読む。読めなければ、どれが
fn steps(a: &Value, pwd: &str) -> Result<Vec<Step>, String> {
    let all = a["steps"].as_array().ok_or("steps: a list of {say, find, old, new, run, ...}")?;
    let one = |(n, v): (usize, &Value)| {
        let t = |k: &str| s(v, k).to_string();
        // 台本では、何行もあるものを、行の並びでも書ける
        let text = |k: &str| match &v[k] {
            Value::Array(l) => Some(l.iter().map(|l| l.as_str().unwrap_or("")).collect::<Vec<_>>().join("\n")),
            x => x.as_str().map(String::from),
        };
        let edit = match (text("old"), text("new")) {
            (Some(o), Some(n)) => Some((o, n)),
            (None, None) => None,
            _ => return Err(format!("step {}: give both old and new", n + 1)),
        };
        let file = if s(v, "file").is_empty() { String::new() } else { place(pwd, s(v, "file")).0 };
        let words = |k: &str| s(v, k).split_whitespace().collect::<Vec<_>>().join(" ");
        let x = Step { say: words("say"), file, find: text("find").unwrap_or_default().trim().into(), output: v["output"] == true, edit, ex: t("ex"), run: t("run"), live: v["live"] == true, talk: words("talk"), fails: v["fails"] == true, keys: t("keys"), wait: v["wait"].as_f64().unwrap_or(0.0).clamp(0.0, 30.0), chapter: t("chapter").trim().into() };
        if x == Step::default() {
            return Err(format!("step {}: nothing in it", n + 1));
        }
        // しくじると言ってあるのに (fails)、run がないのは、書きまちがい
        match x.run.is_empty() && (x.live || x.fails || !x.talk.is_empty()) {
            true => Err(format!("step {}: live, talk and fails go with run", n + 1)),
            false => Ok(x),
        }
    };
    all.iter().enumerate().map(one).collect()
}

/// text の中で want のあるところ: (行, その行の何バイト目から, 何行)。行は 0 から。空白のちがいは気にしない
/// (端末の中を探す aiterm と同じ: desktop/src/lib/term.rs の find)
fn spots(text: &str, want: &str) -> Vec<(usize, usize, usize)> {
    let want: Vec<Vec<&str>> = want.trim().lines().map(|l| l.split_whitespace().collect()).collect();
    let Some((first, more)) = want.split_first() else { return vec![] };
    let spelled = |line: &str, words: &[&str]| {
        let mut rest = line;
        for (n, w) in words.iter().enumerate() {
            if n > 0 {
                let t = rest.trim_start();
                if t.len() == rest.len() {
                    return None;
                }
                rest = t;
            }
            rest = rest.strip_prefix(w)?;
        }
        Some(line.len() - rest.len())
    };
    let within = |line: &str, words: &[&str]| line.char_indices().map(|(i, _)| i).chain([line.len()]).any(|i| spelled(&line[i..], words).is_some());
    let lines: Vec<&str> = text.lines().collect();
    let mut out = vec![];
    for (n, line) in lines.iter().enumerate() {
        if !more.iter().enumerate().all(|(i, w)| lines.get(n + 1 + i).is_some_and(|l| within(l, w))) {
            continue;
        }
        let mut at = 0;
        while let Some(c) = line[at..].chars().next() {
            match spelled(&line[at..], first) {
                Some(len) if len > 0 => {
                    out.push((n, at, want.len()));
                    at += len;
                }
                _ => at += c.len_utf8(),
            }
        }
    }
    out
}

/// 何行目か (1 から) を並べて
fn at_lines(all: &[(usize, usize, usize)]) -> String {
    all.iter().take(8).map(|x| (x.0 + 1).to_string()).collect::<Vec<_>>().join(", ")
}

/// ただの保存か、ほかの窓を閉じるだけか (中身は変わらない)
fn saves(ex: &str) -> bool {
    matches!(ex.trim(), "" | "w" | "wa" | "up" | "update" | "wall" | "write" | "only")
}

/// おけいこ: 中身の写しの上で、ぜんぶやってみる。old がぴったりでなければ、合うところに直しておく (fit)。
/// open は、その名前 (空なら、いま開いているもの) のファイルの、vim の言う名前と中身、out は、さいごに動かしたものの出力。
/// これから動かすものの出力と、ex や keys で変えたあとは、合わなくても、そのときに見る
fn rehearse(all: &mut [Step], out: &str, mut open: impl FnMut(&str) -> Result<(String, String), String>) -> Result<Vec<String>, String> {
    let (mut file, text) = open("")?;
    let mut texts = HashMap::from([(file.clone(), text)]);
    let (mut ran, mut free, mut notes) = (false, false, vec![]);
    for (n, x) in all.iter_mut().enumerate() {
        let fail = |why: String| Err(format!("nothing was shown yet. step {}: {}", n + 1, why));
        if !x.file.is_empty() {
            let (name, text) = open(&x.file)?;
            texts.entry(name.clone()).or_insert(text);
            file = name;
        }
        let t = texts.get_mut(&file).unwrap();
        let name = if file.is_empty() { "the buffer" } else { &file };
        if !x.find.is_empty() {
            match &spots(t, &x.find)[..] {
                _ if x.output && (ran || !spots(out, &x.find).is_empty()) => {}
                _ if x.output => return fail(format!("find {:?} is not in the output of the last run", x.find)),
                [_] => {}
                [] if free => {}
                [] if ran || !spots(out, &x.find).is_empty() => return fail(format!("find {:?} is not in {} (output: true looks in the output of run)", x.find, name)),
                [] => return fail(format!("find {:?} is not in {}", x.find, name)),
                all => return fail(format!("find {:?} is in {} more than once (lines {}): say more of the line, or the next line too", x.find, name, at_lines(all))),
            }
        }
        if let Some((old, new)) = &mut x.edit {
            let found: Vec<usize> = if old.is_empty() { vec![0] } else { t.match_indices(&*old).map(|m| m.0).collect() };
            match found[..] {
                _ if old.is_empty() && !t.trim().is_empty() && !free => return fail(format!("old is empty, but {} is not", name)),
                [i] => t.replace_range(i..i + old.len(), new),
                [] => match fit(t, old, new) {
                    Ok(f) => {
                        notes.push(format!("step {}: {}", n + 1, f.note));
                        (*old, *new) = (t[f.at.clone()].to_string(), f.new);
                        t.replace_range(f.at, new);
                    }
                    Err(_) if free => {}
                    Err(why) => return fail(format!("old is not in {} (as it will be then){}{}", name, if why.is_empty() { "" } else { ": " }, why)),
                },
                _ if free => {}
                _ => {
                    let at: Vec<String> = found.iter().take(8).map(|i| (t[..*i].matches('\n').count() + 1).to_string()).collect();
                    return fail(format!("old is in {} more than once: lines {}", name, at.join(", ")));
                }
            }
        }
        ran |= !x.run.is_empty();
        free |= !saves(&x.ex) || !x.keys.is_empty();
    }
    Ok(notes)
}

/// vim の画面の中の、指すところ: 端末の升目の行と桁 (1 から。0 なら、わからない)、端末の行と桁の数、その端末の pid かもしれないもの
struct Spot {
    row: i64,
    col: i64,
    lines: i64,
    columns: i64,
    pids: Vec<i64>,
}

/// 見つかったもの (want は n 行) のうち、それ: vim のいる端末の、vim の言う行にあるもの。行がわからなければ (動かしたものの出力)、
/// いちばん下。どの端末かわからなければ (tmux の中など)、1 つだけのもの
fn pick(all: &[aiwm::Place], n: usize, spot: &Spot) -> Option<[i32; 4]> {
    let mine: Vec<_> = all.iter().filter(|p| spot.pids.contains(&p.pid)).collect();
    if mine.is_empty() {
        return if let [one] = all { Some(one.at) } else { None };
    }
    if spot.row == 0 {
        return mine.iter().max_by_key(|p| (p.at[1], p.at[0])).map(|p| p.at);
    }
    // 升目の高さは、見つかったものの高さから (折りかえしていれば高すぎるので、窓の高さから)
    let row = |p: &aiwm::Place| {
        let cell = i64::from(p.at[3]) / n as i64;
        i64::from(p.at[1] - p.of[1]) / cell.min(i64::from(p.of[3]) / spot.lines.max(1)).max(1) + 1
    };
    let off = |p: &aiwm::Place| (i64::from(p.at[0] - p.of[0]) * spot.columns / i64::from(p.of[2].max(1)) + 1 - spot.col).abs();
    mine.into_iter().filter(|p| row(p) == spot.row).min_by_key(|p| off(p)).map(|p| p.at)
}

/// 窓 w で見せるときの字の大きさ (変えないなら None)
fn larger(w: &aiterm::Window) -> Option<u32> {
    let px = (w.font * w.cols / FITS.0).min(w.font * w.rows / FITS.1).min(LARGE);
    (px >= w.font + WORTH).then_some(px)
}

/// pid と、その親をさかのぼったもの (vim のいる端末を見つける)
fn parents(mut pid: i64) -> Vec<i64> {
    let mut out = vec![];
    while pid > 1 && out.len() < 32 {
        out.push(pid);
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", pid)).unwrap_or_default();
        pid = stat.rsplit(')').next().and_then(|t| t.split_whitespace().nth(1)?.parse().ok()).unwrap_or(0);
    }
    out
}

/// 動いている実演
pub struct Demo {
    stop: Arc<AtomicBool>,
    at: Arc<AtomicUsize>,
    /// いくつ見せるか (0 なら、こたえるだけ)
    of: usize,
    /// これからこたえるもの。終わりを書く (end) のも、これを持ったまま: 終わったあとに、入れたままにならないように
    asks: Arc<Mutex<VecDeque<Ask>>>,
    end: Arc<(Mutex<Option<Value>>, Condvar)>,
}

impl Demo {
    /// ツール demo
    pub fn tool(now: &mut Option<Demo>, v: &Value, me: &Arc<Mutex<Me>>) -> Result<Value, String> {
        let a = &v["args"];
        let mut until = Instant::now() + Duration::from_millis(a["wait_ms"].as_u64().unwrap_or(u64::MAX)).min(LONGEST);
        let asked = Ask::of(a)?;
        let mut note = None;
        if a["stop"] == true {
            now.as_ref().ok_or("no demo is on")?.stop.store(true, Relaxed);
        } else if !a["steps"].is_null() || !s(a, "script").is_empty() {
            if let Some(d) = now.as_ref().filter(|d| d.busy()) {
                return Err(d.what());
            }
            *now = Some(Demo::start(v, asked, me)?);
        } else if let Some(x) = asked {
            let left = match now.as_ref() {
                Some(d) => d.take(x),
                None => Err(x),
            };
            match left {
                Ok(why) => {
                    if a["wait_ms"].is_null() {
                        until = Instant::now();
                    }
                    note = why;
                }
                Err(x) => *now = Some(Demo::go(vec![], Some(x), Show::new(v, "", None, vec![], None), me)),
            }
        }
        let d = now.as_ref().ok_or("give steps, or a script")?;
        let (end, bell) = &*d.end;
        let left = until.saturating_duration_since(Instant::now());
        let r = bell.wait_timeout_while(end.lock().unwrap(), left, |e| e.is_none()).unwrap().0.take();
        match r {
            Some(r) => {
                *now = None;
                Ok(r)
            }
            None => {
                let mut r = json!({ "running": true, "step": d.at.load(Relaxed), "of": d.of });
                match d.asks.lock().unwrap().len() {
                    0 => {}
                    n => r["asks"] = json!(n),
                }
                if let Some(why) = note {
                    r["note"] = json!(why);
                }
                Ok(r)
            }
        }
    }

    /// つぎのきりのいいところでこたえるものに (カードがだめなら、そのわけ)。もう終わっていれば、返す
    fn take(&self, x: Ask) -> Result<Option<String>, Ask> {
        let mut asks = self.asks.lock().unwrap();
        if !self.busy() {
            return Err(x);
        }
        let why = x.card();
        asks.push_back(x);
        Ok(why)
    }

    pub fn busy(&self) -> bool {
        self.end.0.lock().unwrap().is_none()
    }

    /// vim を使っているあいだか
    pub fn holds(&self) -> bool {
        self.of > 0 && self.busy()
    }

    pub fn what(&self) -> String {
        if self.of == 0 {
            return "still answering: demo with nothing waits for its end, stop: true ends it".into();
        }
        format!("a demo is on in vim (step {} of {}): demo with nothing waits for its end, stop: true ends it", self.at.load(Relaxed), self.of)
    }

    fn start(v: &Value, asked: Option<Ask>, me: &Arc<Mutex<Me>>) -> Result<Demo, String> {
        let mut v = v.clone();
        let mut dir = None;
        if !s(&v["args"], "script").is_empty() {
            let (room, pwd) = whereabouts(&v)?;
            if !room.is_empty() {
                return Err("script: not in a room: give steps".into());
            }
            let (args, d) = script(&v["args"], pwd, &std::env::var("HOME").unwrap_or_default(), SCRIPTS)?;
            (v["args"], v["pwd"]) = (args, json!(d));
            dir = Some(d);
        }
        let (v, a) = (&v, &v["args"]);
        let mut all = steps(a, whereabouts(v)?.1)?;
        let font = match &a["font"] {
            Value::Null => None,
            px => Some(px.as_u64().and_then(|px| u32::try_from(px).ok()).filter(|px| *px == 0 || (8..=96).contains(px)).ok_or("font: 8 to 96, or 0 (as it is)")?),
        };
        let (server, notes) = {
            let me = &mut *me.lock().unwrap();
            // vim がなければ、はじめのファイルで起こす (まだ何も変えない)
            let mut look = json!({ "server": s(a, "server"), "room": s(a, "room") });
            if let Some(x) = all.first().filter(|x| !x.file.is_empty()) {
                look["file"] = json!(x.file);
            }
            tell(v, look, me)?;
            let server = me.server.clone();
            let read = |f: &str| ask(&server, &format!("AishVimText('{}')", f.replace('\'', "''")));
            let ran = read("")?;
            let open = |f: &str| read(f).map(|r| (s(&r, "file").to_string(), s(&r, "text").to_string()));
            let notes = rehearse(&mut all, s(&ran, "ran"), open)?;
            // 動いていた vim なら、前に動かしたものの窓を片づけて (つづけて見せるとき)、run がそこで動くように
            if let Some(d) = &dir {
                tell(v, json!({ "server": server, "ex": format!("call AishVimLiveClose() | call AishVimRunClose() | execute 'cd' fnameescape('{}')", d.replace('\'', "''")) }), me)?;
            }
            (server, notes)
        };
        Ok(Demo::go(all, asked, Show::new(v, &server, font, notes, dir), me))
    }

    /// うしろの糸で、見せて、こたえる
    fn go(all: Vec<Step>, asked: Option<Ask>, mut show: Show, me: &Arc<Mutex<Me>>) -> Demo {
        // カードが先: こたえたら消すので
        show.notes.extend(asked.as_ref().and_then(Ask::card));
        show.asks.lock().unwrap().extend(asked);
        let d = Demo { stop: show.stop.clone(), at: show.at.clone(), of: all.len(), asks: show.asks.clone(), end: Arc::default() };
        let (me, end) = (me.clone(), d.end.clone());
        std::thread::spawn(move || {
            let mut r = if all.is_empty() { json!({}) } else { show.all(&all, &mut me.lock().unwrap()) };
            let asks = show.asks.clone();
            loop {
                let mut left = asks.lock().unwrap();
                let Some(x) = left.pop_front() else {
                    show.sum(&mut r);
                    *end.0.lock().unwrap() = Some(r);
                    end.1.notify_all();
                    return;
                };
                drop(left);
                show.answer(&x);
            }
        });
        d
    }
}

/// vim のツールを 1 度 (q は、その引数)
fn tell(v: &Value, q: Value, me: &mut Me) -> Result<Value, String> {
    let r = vim(&json!({ "args": q, "pwd": v["pwd"], "room": v["room"] }), me)?;
    if r["closed"] == true {
        return Err("vim was closed".into());
    }
    match r["error"].as_str() {
        Some(e) => Err(e.into()),
        None => Ok(r),
    }
}

/// 見せているもの
struct Show {
    v: Value,
    server: String,
    voice: bool,
    pace: u64,
    font: Option<u32>,
    stop: Arc<AtomicBool>,
    at: Arc<AtomicUsize>,
    asks: Arc<Mutex<VecDeque<Ask>>>,
    /// こたえた数
    answered: usize,
    notes: Vec<String>,
    /// 画面がある (わくと字幕を出せる)
    screen: bool,
    /// いま出しているわくと、さいごに出したとき
    frame: Option<([i32; 4], Instant)>,
    /// 指せなかったもの (何番目)
    dark: Vec<String>,
    runs: Vec<Value>,
    /// 章をはさめる (録っていないとわかったら false)
    chapters: bool,
    /// 台本なら、作ったファイルのあるところ
    dir: Option<String>,
}

impl Show {
    /// server が空なら、vim は使わない
    fn new(v: &Value, server: &str, font: Option<u32>, mut notes: Vec<String>, dir: Option<String>) -> Show {
        let a = &v["args"];
        // 画面がなければ (ssh の先の vim など)、わくなしで
        let screen = aiwm::ask("see\n").map_err(|e| notes.push(format!("no frames and no words on the screen: {}", e))).is_ok();
        Show { v: v.clone(), server: server.into(), voice: a["voice"] != false, pace: a["pace"].as_u64().unwrap_or(PACE), font, stop: Arc::default(), at: Arc::new(AtomicUsize::new(1)), asks: Arc::default(), answered: 0, notes, screen, frame: None, dark: vec![], runs: vec![], chapters: true, dir }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }

    /// わくを出す (None なら消す)
    fn frame(&mut self, at: Option<[i32; 4]>) {
        let _ = at.map_or_else(|| aiwm::ask("mark\n").map(drop), aiwm::mark);
        self.frame = at.map(|at| (at, Instant::now()));
    }

    /// ひと休み。わくは出したままに
    fn tick(&mut self) {
        std::thread::sleep(TICK);
        if let Some((at, _)) = self.frame.filter(|f| f.1.elapsed() > AGAIN) {
            self.frame(Some(at));
        }
    }

    /// d のあいだ、そのまま (やめると言われたら、すぐ)
    fn hold(&mut self, d: Duration) {
        let t0 = Instant::now();
        while t0.elapsed() < d && !self.stopped() {
            self.tick();
        }
    }

    fn all(&mut self, all: &[Step], me: &mut Me) -> Value {
        let mut r = json!({ "done": all.len(), "of": all.len() });
        let was = self.enlarge();
        for (n, x) in all.iter().enumerate() {
            self.answers();
            self.at.store(n + 1, Relaxed);
            let done = if self.stopped() { Err("stopped, as asked".into()) } else { self.one(n + 1, x, me) };
            if let Err(e) = done {
                r["done"] = json!(n);
                r["error"] = json!(format!("step {}: {}", n + 1, e));
                break;
            }
        }
        self.answers();
        if self.screen {
            self.frame(None);
        }
        if let Some(w) = was {
            self.hold(BREATH);
            if let Err(e) = self.resize(&w.name, w.font) {
                self.notes.push(e);
            }
        }
        let _ = tell(&self.v, json!({ "server": self.server }), me).map(|now| {
            for k in ["file", "line", "mode", "modified", "check", "errors"] {
                if !now[k].is_null() {
                    r[k] = now[k].clone();
                }
            }
        });
        if let Some(d) = &self.dir {
            r["dir"] = json!(d);
        }
        if !self.runs.is_empty() {
            r["runs"] = json!(self.runs);
        }
        if !self.dark.is_empty() {
            self.notes.push(format!("not framed (the vim is not in an aiterm that is on the screen, or the words are hidden): step {}", self.dark.join(", ")));
        }
        r
    }

    /// 答えの、おしまいに入れるもの
    fn sum(&self, r: &mut Value) {
        if self.answered > 0 {
            r["answered"] = json!(self.answered);
        }
        if !self.notes.is_empty() {
            r["note"] = json!(self.notes.join("; "));
        }
    }

    /// 書かれたことに、来た順に、みなこたえる
    fn answers(&mut self) {
        loop {
            let Some(x) = self.asks.lock().unwrap().pop_front() else { return };
            self.answer(&x);
        }
    }

    fn answer(&mut self, x: &Ask) {
        if self.stopped() {
            self.notes.push(format!("not answered: {}", x.asked));
            return x.off();
        }
        let vim = !self.server.is_empty() && !x.find.is_empty();
        // 指すと vim のカーソルが動くので、つづきのために、あとで戻す
        let was = if vim { ask(&self.server, "json_encode(winsaveview())").ok() } else { None };
        let at = if vim { self.point(&Step::default(), &x.find).ok().flatten() } else { None };
        if self.screen {
            self.frame(at);
        }
        if vim && at.is_none() {
            self.notes.push(format!("not framed: {:?}", x.find));
        }
        self.say(&x.say);
        self.answered += usize::from(!self.stopped());
        self.hold(BREATH);
        x.off();
        if at.is_some() {
            self.frame(None);
        }
        if let Some(was) = was {
            let _ = ask(&self.server, &format!("json_encode({{'to': winrestview({})}})", was));
        }
    }

    /// vim のいる端末の字を大きく。変えたら、もとの窓 (vim がどの端末にいるかわからなければ、そのまま)
    fn enlarge(&mut self) -> Option<aiterm::Window> {
        let of = |me: &Show| aiterm::window_of(&parents(ask(&me.server, "AishVimSpot('', 0, 0, 0)").ok()?["pid"].as_i64()?));
        let w = if self.font == Some(0) { return None } else { of(self) };
        if w.is_none() && self.font.is_some() {
            self.notes.push("font: the vim is not in an aiterm that can change it".into());
        }
        let w = w?;
        let px = self.font.or_else(|| larger(&w)).filter(|px| *px != w.font)?;
        match self.resize(&w.name, px) {
            Ok(()) => Some(w),
            Err(e) => {
                self.notes.push(e);
                None
            }
        }
    }

    /// 端末の字の大きさを変えて、vim がその大きさに描きなおすのを待つ
    fn resize(&self, name: &str, px: u32) -> Result<(), String> {
        let w = aiterm::font(name, px)?;
        let t0 = Instant::now();
        let size = (Some(w.cols.into()), Some(w.rows.into()));
        while t0.elapsed() < APPEARS && ask(&self.server, "AishVimSpot('', 0, 0, 0)").is_ok_and(|v| (v["columns"].as_u64(), v["lines"].as_u64()) != size) {
            std::thread::sleep(TICK);
        }
        Ok(())
    }

    /// 録画と配信に、ここからの章を (していなければ、そのわけを 1 度だけ)
    fn chapter(&mut self, title: &str) {
        let o = Command::new("aivideo").args(["chapter", title]).env("XDG_RUNTIME_DIR", aiterm::dir()).env("LANG", "C").stdin(Stdio::null()).output();
        let e = match o {
            Ok(o) if o.status.success() => return,
            Ok(o) => String::from_utf8_lossy(&o.stderr).trim().trim_start_matches("aivideo: ").to_string(),
            Err(e) => format!("aivideo: {}", e),
        };
        self.notes.push(format!("no chapters: {}", e));
        self.chapters = false;
    }

    fn one(&mut self, n: usize, x: &Step, me: &mut Me) -> Result<(), String> {
        if self.chapters && !x.chapter.is_empty() {
            self.chapter(&x.chapter);
        }
        let want = if x.find.is_empty() { x.edit.as_ref().map_or("", |e| &e.0) } else { &x.find };
        let at = self.point(x, want)?;
        if self.screen {
            // なければ、前のものを指したままにしない
            self.frame(at);
        }
        if self.screen && at.is_none() && !want.trim().is_empty() {
            self.dark.push(n.to_string());
        }
        let t0 = Instant::now();
        if !x.say.is_empty() {
            self.say(&x.say);
        }
        if at.is_some() {
            self.hold(POINT.saturating_sub(t0.elapsed()));
        }
        if self.stopped() {
            return Err("stopped, as asked".into());
        }
        let mut q = json!({ "server": self.server, "pace": self.pace, "wait_ms": 0 });
        if let Some((old, new)) = &x.edit {
            (q["old"], q["new"]) = (json!(old), json!(new));
        }
        for (k, t) in [("ex", &x.ex), ("run", &x.run), ("keys", &x.keys)] {
            if !t.is_empty() {
                q[k] = json!(t);
            }
        }
        if x.live {
            q["live"] = json!(true);
        }
        if ["old", "ex", "run", "keys"].iter().any(|k| !q[*k].is_null()) {
            if at.is_some() {
                self.frame(None);
            }
            let mut r = tell(&self.v, q, me)?;
            if !x.run.is_empty() {
                if !x.talk.is_empty() {
                    // 動きだすまで、ひと息
                    if r["running"] == true {
                        self.hold(BREATH);
                        r = tell(&self.v, json!({ "server": self.server, "wait_ms": 0 }), me)?;
                    }
                    if r["running"] == true || (r["status"] == 0) != x.fails {
                        self.say(&x.talk);
                    }
                }
                r = self.ran(r, me)?;
                let (status, out) = (r["status"].as_i64().unwrap_or(-1), s(&r, "out"));
                let from = (out.len().saturating_sub(OUT)..=out.len()).find(|i| out.is_char_boundary(*i)).unwrap_or(0);
                let mut said = json!({ "step": n, "status": status, "out": &out[from..] });
                if !r["errors"].is_null() && r["errors"] != json!([]) {
                    said["errors"] = r["errors"].clone();
                }
                self.runs.push(said);
                match (status == 0, x.fails) {
                    (false, false) => return Err(format!("{:?} failed (status {})", x.run, status)),
                    (true, true) => return Err(format!("{:?} did not fail", x.run)),
                    _ => {}
                }
            }
            self.hold(BREATH);
        }
        self.hold(Duration::from_secs_f64(x.wait));
        Ok(())
    }

    /// 動かしたものが終わるまで
    fn ran(&self, mut r: Value, me: &mut Me) -> Result<Value, String> {
        let t0 = Instant::now();
        while r["running"] == true {
            if self.stopped() || t0.elapsed() > RUN {
                let _ = tell(&self.v, json!({ "server": self.server, "stop": true, "wait_ms": 1000 }), me);
                return Err(if self.stopped() { "stopped, as asked".into() } else { format!("still running after {} s", RUN.as_secs()) });
            }
            r = tell(&self.v, json!({ "server": self.server, "wait_ms": 500 }), me)?;
        }
        Ok(r)
    }

    /// 指すところを vim の窓に出して、画面のどこかを (見つからなければ None)
    fn point(&self, x: &Step, want: &str) -> Result<Option<[i32; 4]>, String> {
        let q = |t: &str| t.replace('\'', "''");
        let text = ask(&self.server, &format!("AishVimText('{}')", q(&x.file)))?;
        let (line, col, n) = match &spots(s(&text, "text"), want)[..] {
            [at, ..] if !x.output => *at,
            _ => (0, 0, 0),
        };
        let see = |from: usize, to: usize| ask(&self.server, &format!("AishVimSpot('{}', {}, {}, {})", q(&x.file), from, col + 1, to));
        let at = if n > 0 { see(line + 1, line + n)? } else { see(0, 0)? };
        if !self.screen || want.trim().is_empty() {
            return Ok(None);
        }
        // 窓より長いものは、見えている分だけ
        let shown = if n > 0 { (at["last"].as_u64().unwrap_or(0) as usize).saturating_sub(line).clamp(1, n) } else { want.lines().count() };
        let want: String = want.trim().lines().take(shown).collect::<Vec<_>>().join("\n");
        let int = |k: &str| at[k].as_i64().unwrap_or(0);
        let spot = Spot { row: int("row"), col: int("col"), lines: int("lines"), columns: int("columns"), pids: parents(int("pid")) };
        let t0 = Instant::now();
        while !self.stopped() {
            let at = pick(&aiwm::places(&want)?.0, shown, &spot);
            if at.is_some() || t0.elapsed() > APPEARS {
                return Ok(at);
            }
            std::thread::sleep(TICK * 4);
        }
        Ok(None)
    }

    /// 言って、言いおえるまで待つ
    fn say(&mut self, text: &str) {
        if self.voice {
            match self.speak(text) {
                Ok(()) => return,
                // つづきは、字幕だけで
                Err(e) => {
                    self.notes.push(format!("no voice: {}", e));
                    self.voice = false;
                }
            }
        }
        if self.screen {
            let _ = aiwm::ask(&format!("say {}\n", text));
        }
        self.hold(Duration::from_millis(READ.0 + READ.1 * text.chars().count() as u64));
    }

    fn speak(&mut self, text: &str) -> Result<(), String> {
        let voice = |args: &[&str]| {
            let mut c = Command::new("aivoice");
            c.args(args).env("XDG_RUNTIME_DIR", aiterm::dir()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
            c
        };
        let mut p: Child = voice(&["say", "-w", "--with", r#"{"caption":true}"#, "--", text]).spawn().map_err(|e| format!("aivoice: {} (ap -S aivoice)", e))?;
        loop {
            if let Some(st) = p.try_wait().map_err(|e| e.to_string())? {
                let why = p.stderr.take().and_then(|e| std::io::read_to_string(e).ok()).unwrap_or_default();
                return if st.success() { Ok(()) } else { Err(why.trim().into()) };
            }
            if self.stopped() {
                let _ = voice(&["stop"]).status();
                let _ = p.kill().and_then(|_| p.wait());
                return Ok(());
            }
            self.tick();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "fn main() {\n    let a = 1;\n    show(a);\n    show(b);\n}\n";

    fn step(v: Value) -> Step {
        steps(&json!({ "steps": [v] }), "/w").unwrap().remove(0)
    }

    #[test]
    fn reading() {
        let x = step(json!({ "say": " はい \n やるよ ", "file": "a.rs", "old": "", "new": "x" }));
        assert_eq!((x.say.as_str(), x.file.as_str(), x.edit), ("はい やるよ", "/w/a.rs", Some((String::new(), "x".into()))));
        let bad = |v: Value| steps(&v, "").unwrap_err();
        assert!(bad(json!({ "steps": [{ "say": "a" }, { "old": "a" }] })).starts_with("step 2: give both"));
        assert!(bad(json!({ "steps": [{}] })).starts_with("step 1: nothing") && bad(json!({ "steps": "x" })).starts_with("steps:"));
    }

    #[test]
    fn scripts() {
        let home = std::env::temp_dir().join(format!("aish-vim-{}", std::process::id()));
        let at = |f: &str| home.join(f).display().to_string();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(at("one.json"), r#"{"needs": {"sh": "base"}, "pace": 9, "font": 20, "steps": [{"old": "", "new": ["a", "  b", ""], "find": "x"}]}"#).unwrap();
        std::fs::write(at("two.json"), r#"{"needs": {"no-such-command": "nsc"}, "steps": []}"#).unwrap();
        let go = |v: Value| script(&v, &at(""), &at(""), &at(""));
        // じかに渡したもののほうが先。行の並びは、つないで
        let (a, dir) = go(json!({ "script": "one", "pace": 3, "voice": null })).unwrap();
        assert_eq!((&a["pace"], &a["font"], a.get("voice"), a.get("script"), a.get("needs"), dir.ends_with("/demo/one")), (&json!(3), &json!(20), None, None, None, true));
        assert_eq!(steps(&a, &dir).unwrap()[0].edit, Some((String::new(), "a\n  b\n".into())));
        // からなら同じところに。何かあれば、となりに
        assert_eq!(go(json!({ "script": "./one.json" })).unwrap().1, dir);
        std::fs::write(format!("{}/x", dir), "").unwrap();
        assert_eq!(go(json!({ "script": "one" })).unwrap().1, format!("{}-2", dir));
        assert!(go(json!({ "script": "two" })).unwrap_err().ends_with("needs no-such-command (ap -S nsc)"));
        assert!(go(json!({ "script": "three" })).unwrap_err().ends_with("here: one, two"));
        std::fs::remove_dir_all(&home).unwrap();
    }

    // 入れてある台本: 読めて、おけいこが通る (動かすのは test/aish-vim.py)
    #[test]
    fn ours() {
        for f in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/demo")).unwrap() {
            let f = f.unwrap().path();
            let a: Value = std::fs::read_to_string(&f).unwrap().parse().unwrap();
            let mut all = steps(&a, "/w").unwrap();
            assert_eq!(rehearse(&mut all, "", |n| Ok((n.into(), String::new()))), Ok(vec![]), "{}", f.display());
        }
    }

    #[test]
    fn where_it_is() {
        assert_eq!(spots(TEXT, "let  a = 1;"), [(1, 4, 1)]);
        assert_eq!(spots(TEXT, "show"), [(2, 4, 1), (3, 4, 1)]);
        // 何行も。字下げはちがってよく、空の行は何でもよい
        assert_eq!((spots(TEXT, "show(a);\nshow(b);"), spots(TEXT, "main() {\n\nshow(a)\n")), (vec![(2, 4, 2)], vec![(0, 3, 3)]));
        assert_eq!(spots("日本 日本\n", "本"), [(0, 3, 1), (0, 10, 1)]);
        assert!(["", " \n", "leta", "show(b);\nshow(a);", "}\n\nx"].iter().all(|w| spots(TEXT, w).is_empty()));
    }

    #[test]
    fn rehearsing() {
        let go = |v: Value, out| {
            let mut all = steps(&json!({ "steps": v }), "/w").unwrap();
            let open = |f: &str| Ok(if f == "/w/b.rs" { (f.into(), "\n".into()) } else { ("/w/a.rs".into(), TEXT.into()) });
            rehearse(&mut all, out, open).map(|n| (all, n))
        };
        // 前に直したものの上で、つぎを
        assert!(go(json!([{ "old": "= 1", "new": "= 2" }, { "find": "a = 2" }, { "old": "a = 2", "new": "b = 3" }]), "").is_ok());
        // 名前で言っても、言わなくても、同じファイル
        assert!(go(json!([{ "old": "= 1", "new": "= 2" }, { "file": "a.rs", "find": "a = 2" }]), "").is_ok());
        let bad = |v: Value| go(v, "").unwrap_err();
        assert!(bad(json!([{ "say": "x" }, { "find": "a = 2" }])).starts_with("nothing was shown yet. step 2: find"));
        assert!(bad(json!([{ "old": "= 1", "new": "= 2" }, { "old": "= 1", "new": "" }])).contains("step 2: old is not in /w/a.rs"));
        assert!(bad(json!([{ "find": "show" }])).contains("lines 3, 4") && bad(json!([{ "old": "show", "new": "" }])).contains("more than once: lines 3, 4"));
        assert!(bad(json!([{ "old": "", "new": "x" }])).contains("is not"));
        // 新しいファイルに書いて、もとのファイルに戻る
        assert!(go(json!([{ "file": "b.rs", "old": "", "new": "one\n" }, { "find": "one" }, { "file": "a.rs", "find": "show(a)" }]), "").is_ok());
        // 動かしたものの出力は、まだわからない。ex や keys で変えたあとも。保存だけなら、変わらない
        let out = json!([{ "find": "hello", "output": true }]);
        assert!(go(json!([{ "run": "x" }, { "find": "hello", "output": true }]), "").is_ok() && go(out.clone(), "a hello\n").is_ok() && go(out, "").is_err());
        assert!(go(json!([{ "run": "x" }, { "find": "hello" }]), "").unwrap_err().contains("output: true"));
        assert!(go(json!([{ "keys": "ggdd" }, { "old": "nothing", "new": "" }]), "").is_ok());
        assert!(go(json!([{ "ex": "w" }, { "find": "hello" }]), "").is_err());
        // 字下げのちがいは、ファイルに合わせておく
        let (all, notes) = go(json!([{ "old": "let a = 1;\nshow(a);", "new": "let a = 2;\nshow(a);" }]), "").unwrap();
        assert_eq!(all[0].edit.as_ref().unwrap().1, "    let a = 2;\n    show(a);");
        assert!(notes[0].starts_with("step 1: "), "{:?}", notes);
    }

    #[test]
    fn how_large() {
        let w = |font, cols, rows| larger(&aiterm::Window { name: "1".into(), pid: 1, font, cols, rows });
        // 96 桁か 26 行の、先に足りなくなるほうまで
        assert_eq!((w(16, 192, 60), w(16, 384, 50), w(16, 127, 39)), (Some(32), Some(30), Some(21)));
        assert_eq!((w(16, 900, 300), w(16, 100, 40), w(16, 80, 24), w(30, 100, 27)), (Some(LARGE), None, None, None));
    }

    #[test]
    fn which_place() {
        // 端末は 80x24、升目は 10x20、すきま 4
        let at = |pid, col: i32, row: i32, n: i32| aiwm::Place { win: String::new(), pid, of: [100, 50, 808, 488], at: [100 + 4 + (col - 1) * 10, 50 + 4 + (row - 1) * 20, 50, 20 * n] };
        let spot = |row, col| Spot { row, col, lines: 24, columns: 80, pids: vec![9, 5] };
        let all = [at(5, 11, 3, 1), at(5, 41, 3, 1), at(5, 11, 22, 1), at(6, 11, 4, 1)];
        let of = |all: &[aiwm::Place], n, row, col| pick(all, n, &spot(row, col));
        assert_eq!((of(&all, 1, 3, 11), of(&all, 1, 3, 41), of(&all, 1, 22, 11)), (Some(all[0].at), Some(all[1].at), Some(all[2].at)));
        // その行に見えていなければ、ほかの端末のものや、ちがう行のものは指さない
        assert_eq!((of(&all, 1, 4, 11), of(&all[..1], 1, 9, 11)), (None, None));
        // 行がわからなければ、いちばん下
        assert_eq!(of(&all, 1, 0, 0), Some(all[2].at));
        // 何行も。折りかえしていても
        assert_eq!((of(&[at(5, 5, 7, 3), at(5, 5, 12, 3)], 3, 7, 5), of(&[at(5, 1, 20, 2)], 1, 20, 1)), (Some(at(5, 5, 7, 3).at), Some(at(5, 1, 20, 2).at)));
        // どの端末かわからなければ、1 つだけのとき
        assert_eq!((of(&all[3..], 1, 1, 1), of(&[at(6, 1, 1, 1), at(7, 1, 1, 1)], 1, 1, 1), of(&[], 1, 1, 1)), (Some(all[3].at), None, None));
    }
}
