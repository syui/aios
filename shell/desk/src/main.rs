// aish-desk: 画面 (aiwm の机の上) を、AI が見て使う (端末なしの tools だけ。aish --mcp で)
//   desk  窓の一覧、sway の書き方の操作、マウス、キーと字、画面の下のことば (声でも)、画面の絵
// aiwm の口 ($XDG_RUNTIME_DIR/aiwm。desktop/src/lib/hand.rs) に頼み、絵は `aiwm shot` で撮る。見ている人 (配信でも) が目で
// 追えるように、ポインタは人の手のようにすべらせ、字は 1 字ずつ打つ。人がマウスかキーボードを使っているあいだは待ち、
// とちゅうで使ったら、すぐ手を止める (人が先)
// 端末の中の場所は、字で言える (find)。aiterm の口 (desktop/src/lib/ask.rs) が、その字の升目を答える
// 場所はみな「さいごに見せた絵」の画素で受けとり、窓の場所もそれで答える (画面がいくつあっても、縮めて見せても、AI の見た
// とおりの数でよいように)。はじめは、作業中のモニターをまるごと撮ったとしたら、の絵
use aish_plugin::Ty::*;
use aish_plugin::{Arg, Spec, Tool, Value, aiterm, arg, error, json, s};
use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// 絵の長いほうの辺 (これより大きいと、AI に見せるときに縮められて、場所がずれる) と、ファイルの大きさ
const LONG: i32 = 1568;
const BIG: u64 = 3_500_000;
/// ポインタをすべらせる時間 (ミリ秒): 近いとき、遠いとき。1 こまの長さ
const GLIDE: (f64, f64) = (180.0, 650.0);
const FRAME: Duration = Duration::from_millis(16);
/// 押してから離すまで、続けて押すあいだ
const PRESS: Duration = Duration::from_millis(60);
/// 1 字を打つあいだと、長い字を打つのにかける時間
const TYPE: Duration = Duration::from_millis(28);
const TYPE_ALL: Duration = Duration::from_millis(2500);
/// 人の手がこれだけ止まってからはじめる。待つのは、これまで
const QUIET_MS: u64 = 1200;
const POLITE: Duration = Duration::from_secs(6);
/// 操作のあと、窓が描きなおすのを待つ時間と、exec の窓を待つ時間、wait の上限 (秒)
const SETTLE: f64 = 0.35;
const OPENS: f64 = 6.0;
const WAIT_MAX: f64 = 30.0;
/// find の字が出るのを待つ時間と、かこむときの左右のすきま (丸い角が、はじの字にかからないように。升目の幅よりせまく)
const APPEARS: Duration = Duration::from_millis(1500);
const ROOM: i32 = 6;

const DESK: &[Arg] = &[
    arg("say", Str, "画面の下に、アイのことばとして出す (見ている人に、いま何をするのか。短く。空の字で消す)"),
    arg("voice", Bool, "say を声にも出す (aivoice)。字は、言ったところから色がつく。声は、つづく操作とならんで鳴る"),
    arg("mark", Ints, "画面のここだと見せる: 絵の [x, y, 幅, 高さ] を、光るわくでかこむ (話しているあいだ、なければ 4 秒)。[] なら win の窓を (win がなければ消す)"),
    arg("find", Str, "端末 (aiterm) に見えている字で、場所を言う: そこを光るわくでかこむ (vim の行やコマンドの出力を指して話すとき)。click: [] といっしょなら、そこを押す。何行でもよい (字下げや行番号のちがいは気にしない)。1 か所に決まるように。win で窓を選べる"),
    arg("do", Strs, "窓の操作 (sway の書き方。上から順に): exec firefox、kill、focus left、workspace number 2、move container to workspace number 2、move left、move absolute position X Y (ここだけは画面の画素)、resize set 幅 高さ (同じ)、layout tabbed / splith / splitv、fullscreen toggle、floating toggle。どの窓かは win で (なければ作業中の窓)"),
    arg("win", Str, "どの窓か: 一覧の id か、app か題の一部。click text keys の前に作業中にし、shot ならその窓だけを撮る (見えていなければ、見えるようにしてから)"),
    arg("move", Ints, "ポインタをそこへ [x, y]"),
    arg("click", Ints, "そこを押す [x, y] ([] なら、いまの場所)"),
    arg("button", OneOf(&["left", "right", "middle"]), "click と drag のボタン (既定 left)"),
    arg("times", Int, "click を続けて何回 (2 でダブルクリック)"),
    arg("drag", Ints, "押したまま引く [x0, y0, x1, y1]"),
    arg("scroll", Int, "ポインタの下で、ホイールを何段 (正で下。move や click と使えば、そこで)"),
    arg("text", Str, "作業中の窓に打つ字 (日本語も。改行は Enter)。aiterm には term、vim には vim のほうが確か"),
    arg("keys", Str, "押すキー。空白で区切って順に: Ctrl+s Return Escape Alt+Left Page_Down F5"),
    arg("wait", Num, "さいごに待つ秒 (exec なら、窓が出るのを待つ時間)"),
    arg("shot", Bool, "さいごに画面の絵を見る (作業中のモニター)。場所は、この絵の画素で言う"),
    arg("area", Ints, "撮るのを、いまの絵のこの四角だけに [x, y, 幅, 高さ] (小さな字を読むとき。大きく見える)"),
    arg("screen", Str, "撮るモニターの名前"),
    arg("pic", Int, "場所を、この番号の絵の画素で言う (なければ、さいごに見せた絵)"),
];

fn main() {
    let spec = Spec {
        name: "desk",
        hooks: &[],
        keys: &[],
        tools: &[Tool {
            name: "desk",
            desc: "この機械の画面 (aiwm) を見て、窓とマウスとキーボードを使う。上から順 (say do move click drag scroll text keys mark wait shot) に 1 度でできる。何も渡さなければ窓の一覧。答えの場所はみな、さいごに見せた絵 (pic の番号) の画素。人がマウスかキーボードを使ったら、そこで止まる (error)。見ている人がいるので、大きなことをする前は say で",
            args: DESK,
            ro: false,
        }],
    };
    let mut desk = Desk::default();
    aish_plugin::run(spec, move |ev, v| match ev {
        "tool" if s(v, "name") == "desk" => desk.tool(&v["args"]).unwrap_or_else(error),
        "tool" => error(format!("{}: no such tool", s(v, "name"))),
        _ => json!({}),
    });
}

type Res<T> = Result<T, String>;

/// 見せた絵: 画面のどこを (x, y, 幅, 高さ)、どの大きさに
#[derive(Clone, Copy, Debug, PartialEq)]
struct View {
    of: [i32; 4],
    size: [i32; 2],
}

impl View {
    /// 四角 of を、長い辺が LONG までの絵に
    fn new(of: [i32; 4]) -> View {
        let long = of[2].max(of[3]).max(1);
        let fit = |n: i32| if long <= LONG { n } else { ((n as i64 * LONG as i64 + long as i64 / 2) / long as i64).max(1) as i32 };
        View { of, size: [fit(of[2]), fit(of[3])] }
    }

    /// 絵の画素 → 画面の画素 (その画素のまんなか)
    fn point(&self, x: i32, y: i32) -> (i32, i32) {
        let to = |v: i32, i: usize| self.of[i] + ((v as f64 + 0.5) * self.of[i + 2] as f64 / self.size[i] as f64).floor() as i32;
        (to(x, 0), to(y, 1))
    }

    /// 画面の画素 → 絵の画素
    fn back(&self, x: i32, y: i32) -> [i32; 2] {
        let to = |v: i32, i: usize| ((v - self.of[i]) as f64 * self.size[i] as f64 / self.of[i + 2] as f64).floor() as i32;
        [to(x, 0), to(y, 1)]
    }

    fn rect(&self, r: [i32; 4]) -> [i32; 4] {
        let (a, b) = (self.back(r[0], r[1]), self.back(r[0] + r[2], r[1] + r[3]));
        [a[0], a[1], b[0] - a[0], b[1] - a[1]]
    }
}

/// aiwm の口に頼む (何行でも)。答えは JSON
fn ask(lines: &str) -> Res<Value> {
    let path = aiterm::dir().join("aiwm");
    let talk = || {
        let mut c = UnixStream::connect(&path)?;
        c.set_read_timeout(Some(Duration::from_secs(5)))?;
        c.write_all(lines.as_bytes())?;
        c.shutdown(Shutdown::Write)?;
        let mut t = String::new();
        c.read_to_string(&mut t)?;
        Ok::<_, std::io::Error>(t)
    };
    let t = talk().map_err(|e| match e.kind() {
        ErrorKind::NotFound | ErrorKind::ConnectionRefused => format!("no aiwm desktop here ({}: a sandbox, a machine without a screen, or an older aiwm)", path.display()),
        _ => format!("aiwm: {}", e),
    })?;
    if t.starts_with("refused") {
        return Err("aiwm does not let a program in a sandbox (aibox) use the desktop".into());
    }
    let v = aish_plugin::parse(&t).ok_or("aiwm: no answer")?;
    match v["error"].as_str() {
        Some(e) => Err(e.into()),
        None => Ok(v),
    }
}

fn ints<const N: usize>(v: &Value) -> Option<[i32; N]> {
    let v: Vec<i32> = v.as_array()?.iter().map(|n| n.as_f64().map(|n| n.round() as i32)).collect::<Option<_>>()?;
    v.try_into().ok()
}

/// 引数の、数の並び (なければ None)
fn wanted<const N: usize>(a: &Value, k: &str) -> Res<Option<[i32; N]>> {
    match &a[k] {
        Value::Null => Ok(None),
        v => ints(v).map(Some).ok_or(format!("{}: {} numbers", k, N)),
    }
}

/// from から to まで: こまごとの場所 (はじめと終わりはゆっくり。遠いほど長くかけるが、長すぎない)
fn glide(from: (i32, i32), to: (i32, i32)) -> Vec<(i32, i32)> {
    let (dx, dy) = ((to.0 - from.0) as f64, (to.1 - from.1) as f64);
    let far = dx.hypot(dy);
    if far < 1.0 {
        return vec![to];
    }
    let ms = (GLIDE.0 + far.sqrt() * 11.0).min(GLIDE.1);
    let n = (ms / FRAME.as_millis() as f64).ceil() as i32;
    (1..=n)
        .map(|i| {
            let t = i as f64 / n as f64;
            let k = t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
            (from.0 + (dx * k).round() as i32, from.1 + (dy * k).round() as i32)
        })
        .collect()
}

/// 打つ頼みの行に分ける: 1 行に n 字ずつ (改行と Tab はキーで)。ほかの制御文字は打てない
fn typing(text: &str, n: usize) -> Res<Vec<String>> {
    let mut out: Vec<String> = vec![];
    let mut some = 0;
    for c in text.chars() {
        match c {
            '\r' => continue,
            '\n' => out.push("key Return".into()),
            '\t' => out.push("key Tab".into()),
            c if c.is_control() => return Err(format!("text: cannot type {:?} (use keys)", c)),
            c => {
                if some > 0 && some < n {
                    out.last_mut().unwrap().push(c);
                    some += 1;
                } else {
                    out.push(format!("text {}", c));
                    some = 1;
                }
                continue;
            }
        }
        some = 0;
    }
    Ok(out)
}

/// 言われた窓の id: id そのものか、app か題の一部 (大文字と小文字は同じ)。いくつもあれば、作業中のものか、同じ名前の app
fn which(windows: &Value, name: &str) -> Res<String> {
    let all: Vec<&Value> = windows.as_array().into_iter().flatten().filter(|w| w["panel"] != true).collect();
    let id = |w: &Value| s(w, "id").to_string();
    if let Some(w) = all.iter().find(|w| s(w, "id") == name) {
        return Ok(id(w));
    }
    let want = name.to_lowercase();
    let app = |w: &Value| s(w, "app").to_lowercase();
    let mut hit: Vec<&&Value> = all.iter().filter(|w| app(w) == want || app(w).rsplit('.').next() == Some(&want)).collect();
    if hit.is_empty() {
        hit = all.iter().filter(|w| app(w).contains(&want) || s(w, "title").to_lowercase().contains(&want)).collect();
    }
    let names = |v: &[&&Value]| v.iter().map(|w| format!("{} {} {:?}", s(w, "id"), s(w, "app"), s(w, "title"))).collect::<Vec<_>>().join(", ");
    match (hit.as_slice(), hit.iter().find(|w| w["focused"] == true)) {
        ([], _) => Err(format!("no window {:?} (there is: {})", name, names(&all.iter().collect::<Vec<_>>()))),
        ([w], _) | (_, Some(w)) => Ok(id(w)),
        _ => Err(format!("{:?} is more than one window: say the id ({})", name, names(&hit))),
    }
}

#[derive(Default)]
struct Desk {
    /// 見せた絵 (番号は 1 から) と、いまの場所のもと (まだ何も見せていなければ、作業中のモニター)
    pics: Vec<View>,
    /// この頼みのはじめの、人が使った数
    person: Option<u64>,
}

impl Desk {
    fn tool(&mut self, a: &Value) -> Res<Value> {
        self.person = None;
        let mut see = ask("see\n")?;
        let hands = ["move", "click", "drag", "scroll", "text", "keys"].iter().any(|k| !a[*k].is_null());
        // 読めない頼みなら、何もしないうちに言う
        let (to, drag) = (wanted::<2>(a, "move")?, wanted::<4>(a, "drag")?);
        let click = match &a["click"] {
            Value::Array(v) if v.is_empty() => Some(None),
            _ => wanted::<2>(a, "click")?.map(Some),
        };
        let area = wanted::<4>(a, "area")?;
        let mark = match &a["mark"] {
            Value::Array(v) if v.is_empty() => Some(None),
            _ => wanted::<4>(a, "mark")?.map(Some),
        };
        let find = Some(s(a, "find")).filter(|t| !t.trim().is_empty());
        let button = if s(a, "button").is_empty() { "left" } else { s(a, "button") };
        let n = a["text"].as_str().map_or(1, |t| (t.chars().count() as u32 * TYPE.as_millis() as u32).div_ceil(TYPE_ALL.as_millis() as u32).max(1));
        let typed = typing(s(a, "text"), n as usize)?;
        let view = self.view(a, &see)?;
        let wait = a["wait"].as_f64().map(|w| w.clamp(0.0, WAIT_MAX));
        let cmds: Vec<&str> = a["do"].as_array().into_iter().flatten().filter_map(|c| c.as_str()).chain(a["do"].as_str()).map(str::trim).filter(|c| !c.is_empty()).collect();
        if let Some(bad) = cmds.iter().find(|c| c.contains('\n')) {
            return Err(format!("do: one command at a time: {:?}", bad));
        }
        let mut win = match s(a, "win") {
            "" => None,
            name => Some(which(&see["windows"], name)?),
        };
        // 見るだけなら、見えている窓は作業中にしない (人が打っている字が、そっちに行かないように)
        let hidden = |w: &String| !see["windows"].as_array().into_iter().flatten().any(|v| s(v, "id") == w && v["rect"].is_array());
        let bring = hands || a["shot"] == true && cmds.is_empty() && win.as_ref().is_some_and(hidden);
        if bring || !cmds.is_empty() {
            see = polite(see)?;
            // 待っているあいだに、窓が変わったかもしれない
            if win.is_some() {
                win = Some(which(&see["windows"], s(a, "win"))?);
            }
        }
        if hands {
            self.person = see["person"].as_u64();
        }
        if let Some(t) = a["say"].as_str() {
            let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
            if a["voice"] == true && !t.is_empty() { speak(&t)? } else { ask(&format!("say {}\n", t)).map(drop)? }
        }
        let mut opened = None;
        if !cmds.is_empty() {
            let prefix = win.as_ref().map_or(String::new(), |w| format!("{} ", w));
            let lines: String = cmds.iter().map(|c| format!("do {}{}\n", if c.starts_with("exec ") { "" } else { &prefix }, c)).collect();
            self.ask(&lines)?;
            if cmds.iter().any(|c| c.starts_with("exec ")) {
                opened = Some(new_window(&see, wait.unwrap_or(OPENS))?);
            }
        }
        if let Some(w) = win.as_ref().filter(|_| bring) {
            self.ask(&format!("do {} focus\n", w))?;
        }
        if let Some([x, y]) = to {
            self.slide(view.point(x, y))?;
        }
        if let Some(at) = click {
            match (at, find) {
                (Some([x, y]), _) => self.slide(view.point(x, y))?,
                (None, Some(t)) => {
                    let [x, y, w, h] = written(t, win.as_deref())?;
                    self.slide((x + w / 2, y + h / 2))?
                }
                (None, None) => {}
            }
            for i in 0..a["times"].as_i64().unwrap_or(1).clamp(1, 5) {
                if i > 0 {
                    std::thread::sleep(PRESS);
                }
                self.ask(&format!("button {} 1\n", button))?;
                std::thread::sleep(PRESS);
                self.ask(&format!("button {} 0\n", button))?;
            }
        }
        if let Some([x0, y0, x1, y1]) = drag {
            self.slide(view.point(x0, y0))?;
            self.ask(&format!("button {} 1\n", button))?;
            std::thread::sleep(PRESS);
            self.slide(view.point(x1, y1))?;
            std::thread::sleep(PRESS);
            self.ask(&format!("button {} 0\n", button))?;
        }
        if let Some(n) = a["scroll"].as_i64() {
            for _ in 0..n.unsigned_abs().min(50) {
                self.ask(&format!("wheel {}\n", n.signum()))?;
                std::thread::sleep(PRESS / 2);
            }
        }
        for (i, line) in typed.iter().enumerate() {
            self.ask(&format!("{}\n", line)).map_err(|e| format!("{} (typed {} of {} parts)", e, i, typed.len()))?;
            std::thread::sleep(TYPE);
        }
        for k in s(a, "keys").split_whitespace() {
            self.ask(&format!("key {}\n", k))?;
            std::thread::sleep(PRESS);
        }
        if let Some(t) = find.filter(|_| click != Some(None) || mark.is_some()) {
            let [x, y, w, h] = written(t, win.as_deref())?;
            ask(&format!("mark {} {} {} {}\n", x - ROOM, y, w + 2 * ROOM, h))?;
        } else if let Some(at) = mark {
            // 窓は、動かしたあとの場所で
            let now = ask("see\n")?;
            let of = |w: &String| now["windows"].as_array().into_iter().flatten().find(|v| s(v, "id") == w).and_then(|v| ints::<4>(&v["rect"]));
            let r = match (at, &win) {
                (Some([x, y, w, h]), _) => {
                    let ((x0, y0), (x1, y1)) = (view.point(x, y), view.point(x + w.max(1), y + h.max(1)));
                    Some([x0, y0, x1 - x0, y1 - y0])
                }
                (None, Some(w)) => Some(of(w).ok_or("mark: that window is not on the screen")?),
                (None, None) => None,
            };
            ask(&r.map_or("mark\n".into(), |r| format!("mark {} {} {} {}\n", r[0], r[1], r[2], r[3])))?;
        }
        let rest = if opened.is_some() { None } else { wait };
        let settle = if hands || !cmds.is_empty() { SETTLE } else { 0.0 };
        std::thread::sleep(Duration::from_secs_f64(rest.unwrap_or(0.0).max(settle)));
        self.answer(a, win, area.map(|r| (view, r)), opened, hands && cmds.is_empty())
    }

    /// 場所のもとになる絵: pic の番号のもの、さいごに見せたもの、まだなければ作業中のモニター
    fn view(&self, a: &Value, see: &Value) -> Res<View> {
        match a["pic"].as_u64() {
            Some(n) => n.checked_sub(1).and_then(|i| self.pics.get(i as usize)).copied().ok_or(format!("pic {}: not shown yet (take a shot)", n)),
            None => self.pics.last().copied().map_or_else(|| Ok(View::new(screen(see, "")?.1)), Ok),
        }
    }

    /// 頼む。人が使っていたら、そこで止まる
    fn ask(&self, lines: &str) -> Res<Value> {
        let v = ask(lines)?;
        if self.person.is_some_and(|p| v["person"].as_u64() != Some(p)) {
            return Err("stopped: a person used the mouse or the keyboard".into());
        }
        Ok(v)
    }

    /// ポインタを、人の手のように to まで
    fn slide(&self, to: (i32, i32)) -> Res<()> {
        let from = ints::<2>(&self.ask("\n")?["pointer"]).ok_or("aiwm: no pointer")?;
        let t0 = Instant::now();
        for (i, (x, y)) in glide((from[0], from[1]), to).into_iter().enumerate() {
            self.ask(&format!("point {} {}\n", x, y))?;
            // 頼むのにかかった分は引く
            std::thread::sleep((FRAME * (i as u32 + 1)).saturating_sub(t0.elapsed()));
        }
        Ok(())
    }

    /// 答え: 頼まれていれば絵を撮り、窓の一覧 (手だけ使ったときは、ポインタの下の窓だけ) を、絵の画素で
    fn answer(&mut self, a: &Value, win: Option<String>, area: Option<(View, [i32; 4])>, opened: Option<Value>, short: bool) -> Res<Value> {
        let see = ask("see\n")?;
        let mut r = json!({});
        if a["shot"] == true || area.is_some() {
            let find = |id: &str| see["windows"].as_array().into_iter().flatten().find(|w| s(w, "id") == id).cloned();
            let mut args = vec![];
            if let Some((v, [x, y, w, h])) = area {
                let ((x0, y0), (x1, y1)) = (v.point(x, y), v.point(x + w.max(1), y + h.max(1)));
                args = vec!["--area".into(), format!("{},{},{},{}", x0, y0, x1 - x0, y1 - y0)];
            } else if let Some(w) = win.as_deref().and_then(find) {
                let r = ints::<4>(&w["rect"]).ok_or("that window is not on the screen")?;
                args = vec!["--area".into(), r.map(|n| n.to_string()).join(",")];
            }
            if args.is_empty() || !s(a, "screen").is_empty() {
                args.extend(["--output".to_string(), screen(&see, s(a, "screen"))?.0]);
            }
            let (file, view) = shot(&args)?;
            self.pics.push(view);
            r["image"] = json!(file);
            r["size"] = json!(view.size);
        }
        let view = self.view(&json!({}), &see)?;
        r["pic"] = json!(self.pics.len());
        let p = ints::<2>(&see["pointer"]).unwrap_or([0, 0]);
        r["pointer"] = json!(view.back(p[0], p[1]));
        let show = |w: &Value| {
            let mut w = w.clone();
            if let Some(r) = ints::<4>(&w["rect"]) {
                w["rect"] = json!(view.rect(r));
            }
            if let Some(o) = w.as_object_mut() {
                o.remove("pid");
            }
            w
        };
        if short {
            r["over"] = see["windows"].as_array().into_iter().flatten().find(|w| w["id"] == see["over"]).map_or(Value::Null, show);
            r["focused"] = see["windows"].as_array().into_iter().flatten().find(|w| w["focused"] == true).map_or(Value::Null, |w| w["id"].clone());
        } else if r["image"].is_null() || !a["do"].is_null() {
            r["windows"] = see["windows"].as_array().into_iter().flatten().map(show).collect();
            for k in ["workspaces", "inside_wallpaper"] {
                if !see[k].is_null() {
                    r[k] = see[k].clone();
                }
            }
            r["screens"] = see["screens"].clone();
            for v in r["screens"].as_array_mut().into_iter().flatten() {
                *v = show(v);
            }
        }
        if let Some(o) = opened {
            r["opened"] = o;
        }
        Ok(r)
    }
}

/// 字 text が、見えている端末 (win なら、その窓) のどこにあるか。画面の画素で。打ったばかりの字も待つ
fn written(text: &str, win: Option<&str>) -> Res<[i32; 4]> {
    let t0 = Instant::now();
    loop {
        let see = ask("see\n")?;
        let mut hit = vec![];
        let mut terms = 0;
        for name in std::fs::read_dir(aiterm::dir()).into_iter().flatten().flatten().filter_map(|e| Some(e.file_name().to_str()?.strip_prefix("aiterm.")?.to_string())) {
            let Ok(said) = aiterm::ask(&name, "find", text.as_bytes()) else { continue };
            let mut said = said.lines();
            let Some(pid) = said.next().and_then(|p| p.parse::<i64>().ok()) else { continue };
            let of = |w: &&Value| w["pid"].as_i64() == Some(pid) && win.is_none_or(|id| s(w, "id") == id);
            let Some(r) = see["windows"].as_array().into_iter().flatten().find(of).and_then(|w| ints::<4>(&w["rect"])) else { continue };
            terms += 1;
            hit.extend(said.filter_map(|l| in_window(r, l)));
        }
        match hit[..] {
            [at] => return Ok(at),
            [] if t0.elapsed() < APPEARS => std::thread::sleep(Duration::from_millis(100)),
            [] if terms == 0 => return Err("find: no aiterm on the screen that can be asked (another app, a window on another workspace, or an aiterm opened before it was updated: open a new one)".into()),
            [] => return Err(format!("find: {:?} is not on the screen (not shown now, or spelled another way)", text)),
            _ => return Err(format!("find: {:?} is in {} places: say more of the line, the next line too, or win", text, hit.len())),
        }
    }
}

/// 窓 r の中の "x y 幅 高さ" を、画面の画素に
fn in_window(r: [i32; 4], line: &str) -> Option<[i32; 4]> {
    let n: Vec<i32> = line.split(' ').map(|n| n.parse().ok()).collect::<Option<_>>()?;
    let [x, y, w, h] = n.try_into().ok()?;
    Some([r[0] + x, r[1] + y, w, h])
}

/// 名前のモニター (空なら作業中のもの) の、名前と場所
fn screen(see: &Value, name: &str) -> Res<(String, [i32; 4])> {
    let all = || see["screens"].as_array().into_iter().flatten();
    let o = all().find(|o| if name.is_empty() { o["active"] == true } else { s(o, "name") == name });
    let o = o.ok_or_else(|| format!("no monitor {} (there is {})", name, all().map(|o| s(o, "name")).collect::<Vec<_>>().join(", ")))?;
    Ok((s(o, "name").into(), ints(&o["rect"]).ok_or("aiwm: a monitor without a size")?))
}

/// 人の手が止まるまで待つ (打っているとちゅうの字が、ほかの窓に入らないように)
fn polite(mut see: Value) -> Res<Value> {
    let t0 = Instant::now();
    while let Some(ms) = see["person_idle_ms"].as_u64().filter(|ms| *ms < QUIET_MS) {
        if t0.elapsed() > POLITE {
            return Err("a person is using the mouse or the keyboard: try again when they stop".into());
        }
        std::thread::sleep(Duration::from_millis((QUIET_MS - ms).clamp(20, QUIET_MS)));
        see = ask("see\n")?;
    }
    Ok(see)
}

/// before になかった窓が出るまで (secs 秒まで)。出なければ false
fn new_window(before: &Value, secs: f64) -> Res<Value> {
    let had: Vec<&str> = before["windows"].as_array().into_iter().flatten().map(|w| s(w, "id")).collect();
    let t0 = Instant::now();
    loop {
        let now = ask("see\n")?;
        // 場所が決まってから (絵が来るまでは、まだ出ていない)
        if let Some(w) = now["windows"].as_array().into_iter().flatten().find(|w| !had.contains(&s(w, "id")) && w["rect"].is_array()) {
            return Ok(w["id"].clone());
        }
        if t0.elapsed().as_secs_f64() >= secs {
            return Ok(json!(false));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 声にする。画面のことばは、aivoice が声にあわせて出す
fn speak(text: &str) -> Res<()> {
    let o = Command::new("aivoice").args(["say", "--with", r#"{"caption":true}"#, "--", text]).env("XDG_RUNTIME_DIR", aiterm::dir()).stdin(Stdio::null()).output();
    let o = o.map_err(|e| format!("voice: aivoice: {} (sudo ap -S aivoice; without voice, say only shows the words)", e))?;
    if o.status.success() { Ok(()) } else { Err(format!("voice: {}", String::from_utf8_lossy(&o.stderr).trim())) }
}

/// aiwm shot で撮る: ファイルと、撮ったところ
fn shot(args: &[String]) -> Res<(String, View)> {
    let file: PathBuf = aiterm::dir().join("aish-desk.png");
    let take = |long: i32| {
        let mut c = Command::new("aiwm");
        c.arg("shot").args(args).args(["--max", &long.to_string()]).arg(&file).env("XDG_RUNTIME_DIR", aiterm::dir()).stdin(Stdio::null());
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            c.env("WAYLAND_DISPLAY", "wayland-0");
        }
        let o = c.output().map_err(|e| format!("aiwm shot: {}", e))?;
        if !o.status.success() {
            return Err(String::from_utf8_lossy(&o.stderr).trim().to_string());
        }
        let v = aish_plugin::parse(&String::from_utf8_lossy(&o.stdout)).unwrap_or_default();
        Ok(View { of: ints(&v["rect"]).ok_or("aiwm shot: no answer")?, size: ints(&v["size"]).ok_or("aiwm shot: no answer")? })
    };
    let mut view = take(LONG)?;
    // 写真のような画面は大きくなる: 送れる大きさに
    if std::fs::metadata(&file).is_ok_and(|m| m.len() > BIG) {
        view = take(LONG * 2 / 3)?;
    }
    Ok((file.to_string_lossy().into_owned(), view))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_in_the_picture() {
        // 4K を 1568x882 に
        let v = View::new([100, 0, 3840, 2160]);
        assert_eq!(v.size, [1568, 882]);
        assert_eq!((v.point(0, 0), v.point(1567, 881)), ((101, 1), (100 + 3838, 2158)));
        // 行って戻ると、同じ画素
        assert!((0..1568).step_by(7).all(|x| v.back(v.point(x, x / 2).0, v.point(x, x / 2).1) == [x, x / 2]));
        assert_eq!(v.rect([100, 0, 1920, 1080]), [0, 0, 784, 441]);
        // 小さいものは、そのまま
        let v = View::new([-1280, 40, 1280, 800]);
        assert_eq!((v.size, v.point(5, 6), v.back(-1280, 40)), ([1280, 800], (-1275, 46), [0, 0]));
    }

    #[test]
    fn gliding() {
        let p = glide((0, 0), (1000, -500));
        assert_eq!(p.last(), Some(&(1000, -500)));
        assert!(p.windows(2).all(|w| w[0].0 <= w[1].0 && w[0].1 >= w[1].1));
        // はじめと終わりは小さく、まんなかは大きく
        let step = |i: usize| p[i + 1].0 - p[i].0;
        assert!(step(0) < step(p.len() / 2) / 4 && step(p.len() - 2) < step(p.len() / 2) / 4);
        assert!(p.len() as u128 * FRAME.as_millis() <= GLIDE.1 as u128 + 16);
        assert_eq!(glide((3, 4), (3, 4)), [(3, 4)]);
    }

    #[test]
    fn typing_in_parts() {
        assert_eq!(typing("あ b\nc\t", 1).unwrap(), ["text あ", "text  ", "text b", "key Return", "text c", "key Tab"]);
        assert_eq!(typing("abcde\r\nf", 2).unwrap(), ["text ab", "text cd", "text e", "key Return", "text f"]);
        assert!(typing("\x1b[A", 1).is_err() && typing("", 1).unwrap().is_empty());
    }

    #[test]
    fn windows_by_name() {
        let w = json!([
            { "id": "1.5", "app": "aiterm", "title": "~/aios", "rect": [0, 0, 500, 500] },
            { "id": "2.5", "app": "aiterm", "title": "vim", "focused": true, "rect": [500, 0, 500, 500] },
            { "id": "3.9", "app": "org.mozilla.firefox", "title": "aios", "rect": [400, 100, 200, 200], "floating": true },
            { "id": "4.1", "app": "aivol", "title": "", "panel": true },
        ]);
        let id = |n: &str| which(&w, n);
        assert_eq!((id("1.5"), id("firefox"), id("Firefox"), id("VIM")), (Ok("1.5".into()), Ok("3.9".into()), Ok("3.9".into()), Ok("2.5".into())));
        // いくつもあれば、作業中のもの。それもなければ、聞きなおす
        assert_eq!(id("aiterm"), Ok("2.5".into()));
        assert!(id("aios").unwrap_err().contains("more than one") && id("gimp").unwrap_err().contains("no window") && id("aivol").is_err());
    }

    #[test]
    fn places_in_a_window() {
        assert_eq!(in_window([9, 67, 500, 300], "84 4 160 19"), Some([93, 71, 160, 19]));
        assert!(["", "1 2 3", "1 2 3 x", "1 2 3 4 5"].iter().all(|l| in_window([0; 4], l).is_none()));
    }

    #[test]
    fn numbers() {
        assert_eq!((wanted::<2>(&json!({ "click": [1, 2.6] }), "click"), wanted::<2>(&json!({}), "click")), (Ok(Some([1, 3])), Ok(None)));
        assert!(wanted::<2>(&json!({ "click": [1] }), "click").is_err() && wanted::<2>(&json!({ "click": "1,2" }), "click").is_err());
    }
}
