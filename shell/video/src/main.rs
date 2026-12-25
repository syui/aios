// aish-video: 画面の録画を、AI が編集しやすく残す (端末なしの tools だけ。aish --mcp で)
//   video  いまのようす、録る、とめる、章をはさむ、切りぬく、1 コマを見る。するのは aivideo (desktop/src/bin/aivideo.rs)
// 配信をはじめる、とめるのは、いつも人 (バーのボタン)。録画も、人がはじめたものは、とめない: とめるのは、ここではじめたものだけ
// (録っているものの名前で見分ける。aish が起きなおしたら忘れるが、録画は seconds で終わる)
// 部屋 (aibox) を選んでいても、aish は外のこのプラグインで動かす (録るのは外の画面)
use aish_plugin::Ty::*;
use aish_plugin::{Arg, Spec, Tool, Value, aiterm, arg, error, json, s};
use std::process::{Command, Stdio};
use std::sync::Mutex;

/// 録る長さ (秒): 言わなければと、いちばん長く (録っているあいだはメモリに置くので)
const SECONDS: u64 = 600;
const LONGEST: u64 = 3600;
/// 絵の長いほうの辺と、ファイルの大きさ (これより大きいと、AI に見せられない)
const LONG: u32 = 1568;
const BIG: u64 = 3_500_000;

const VIDEO: &[Arg] = &[
    arg("record", Bool, "録画をはじめる (画面と音)。もう録っていれば、ことわる"),
    arg("seconds", Int, "record は、この長さで自分で終わる (既定 600、3600 まで)"),
    arg("stop", Bool, "record ではじめたものをとめて、保存する (答えの file)。人がはじめた録画と配信は、とめない"),
    arg("chapter", Str, "いまのところから、この題の章 (短く)。録画なら、できた動画に章が入る。録画でも配信でも、説明に貼れる一覧 (0:00 題) が .txt で残る"),
    arg("last", Num, "切りぬき: さいごの、この秒 (録画中なら、いまから前)。新しい動画になり、もとは変わらない"),
    arg("from", Str, "切りぬき: ここから (1:02.5 か秒)。はじめは、2 秒まで早くなる"),
    arg("to", Str, "切りぬき: ここまで"),
    arg("look", Bool, "1 コマを絵で見る (at がなければ、いちばん新しいところ)。どこを切るか、何が映っているかを見るのに"),
    arg("at", Str, "look の時刻 (1:02.5 か秒)"),
    arg("file", Str, "切りぬきと look の動画 (なければ、録画中のものか、さいごに録ったもの)"),
];

/// ここではじめた録画 (録っているあいだのファイルの名前)
static MINE: Mutex<String> = Mutex::new(String::new());

fn main() {
    let spec = Spec {
        name: "video",
        hooks: &[],
        keys: &[],
        tools: &[Tool {
            name: "video",
            desc: "この機械の画面の録画を、あとで編集しやすく残す: 録る、章をはさむ、切りぬく、1 コマを見る。何も渡さなければ、いまのようす ({mode: idle / record / live, time (秒), file, chapters})。配信をはじめる・とめるのは人だけ (配信中は chapter だけできる)。1 度にいくつも頼めば、chapter → 切りぬき → look → stop の順",
            args: VIDEO,
            ro: false,
        }],
    };
    aish_plugin::run(spec, |ev, v| match ev {
        "tool" if s(v, "name") == "video" => video(&v["args"]).unwrap_or_else(error),
        "tool" => error(format!("{}: no such tool", s(v, "name"))),
        _ => json!({}),
    });
}

/// aivideo を 1 度動かして、出したもの
fn aivideo(args: &[&str]) -> Result<String, String> {
    let mut c = Command::new("aivideo");
    // ssh から来たときは、画面の場所がない
    c.args(args).env("XDG_RUNTIME_DIR", aiterm::dir()).env("LANG", "C").stdin(Stdio::null());
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        c.env("WAYLAND_DISPLAY", "wayland-0");
    }
    let o = c.output().map_err(|e| format!("aivideo: {} (sudo ap -S aivideo)", e))?;
    if o.status.success() { Ok(String::from_utf8_lossy(&o.stdout).trim().into()) } else { Err(String::from_utf8_lossy(&o.stderr).trim().into()) }
}

fn state() -> Result<Value, String> {
    let l = aivideo(&["status", "--json"])?;
    l.parse().map_err(|_| "this aivideo is too old for the tool (sudo ap -Syu aivideo)".into())
}

/// 切りぬきの引数 (頼まれていなければ None)
fn clip_args(a: &Value) -> Result<Option<Vec<String>>, String> {
    let (from, to, last) = (s(a, "from").trim(), s(a, "to").trim(), a["last"].as_f64());
    let mut v = vec!["clip".to_string()];
    match last {
        Some(_) if !from.is_empty() || !to.is_empty() => return Err("give last, or from and to".into()),
        Some(n) if n > 0.0 => v.extend(["--last".into(), n.to_string()]),
        Some(_) => return Err("last: more than 0".into()),
        None if from.is_empty() && to.is_empty() => return Ok(None),
        None => {
            for (k, t) in [("--from", from), ("--to", to)] {
                if !t.is_empty() {
                    v.extend([k.to_string(), t.into()]);
                }
            }
        }
    }
    v.extend(file(a)?);
    Ok(Some(v))
}

/// 動画の名前 (aivideo の指定に見えるものは、ことわる)
fn file(a: &Value) -> Result<Option<String>, String> {
    match s(a, "file").trim() {
        "" => Ok(None),
        f if f.starts_with('-') => Err(format!("{}: not a file", f)),
        f => Ok(Some(f.into())),
    }
}

/// 「名前 (0:05)」を、名前と時刻に
fn named(l: &str) -> (&str, &str) {
    l.lines().last().and_then(|l| l.strip_suffix(')')).and_then(|l| l.rsplit_once(" (")).unwrap_or((l, ""))
}

/// 1 コマを絵に: ファイルと、その時刻
fn look(a: &Value) -> Result<(String, String), String> {
    let out = aiterm::dir().join("aish-video.png").to_string_lossy().into_owned();
    let take = |max: u32| {
        let mut v = vec!["frame".to_string(), "--max".into(), max.to_string()];
        if !s(a, "at").trim().is_empty() {
            v.extend(["--at".to_string(), s(a, "at").trim().into()]);
        }
        v.extend(file(a)?);
        v.push(out.clone());
        aivideo(&v.iter().map(String::as_str).collect::<Vec<_>>()).map(|l| named(&l).1.to_string())
    };
    let mut at = take(LONG)?;
    // 写真のような画面は大きくなる: 送れる大きさに
    if std::fs::metadata(&out).is_ok_and(|m| m.len() > BIG) {
        at = take(LONG * 2 / 3)?;
    }
    Ok((out, at))
}

fn video(a: &Value) -> Result<Value, String> {
    let (record, stop) = (a["record"] == true, a["stop"] == true);
    if record && stop {
        return Err("record or stop, not both".into());
    }
    if !a["at"].is_null() && a["look"] != true {
        return Err("at is for look".into());
    }
    let clip = clip_args(a)?;
    let st = state()?;
    let mut r = json!({});
    let mut mine = MINE.lock().unwrap_or_else(|e| e.into_inner());
    if stop && !(st["mode"] == "record" && !mine.is_empty() && st["file"] == **mine) {
        return Err(match s(&st, "mode") {
            "record" => "a person started this recording: only they stop it (the button on the bar)",
            "live" => "it is live: only a person stops it (the button on the bar)",
            _ => "not recording",
        }
        .into());
    }
    if record {
        if st["mode"] != "idle" {
            return Err(format!("already on: {}", s(&st, "mode")));
        }
        let n = a["seconds"].as_u64().unwrap_or(SECONDS).clamp(1, LONGEST);
        aivideo(&["start", "--seconds", &n.to_string()])?;
        *mine = s(&state()?, "file").into();
        r["stops_after"] = json!(n);
    }
    if !s(a, "chapter").trim().is_empty() {
        r["chapter"] = json!(aivideo(&["chapter", s(a, "chapter")])?);
    }
    if let Some(v) = clip {
        let l = aivideo(&v.iter().map(String::as_str).collect::<Vec<_>>())?;
        let (file, long) = named(&l);
        r["clip"] = json!({ "file": file, "length": long });
    }
    if a["look"] == true {
        let (file, at) = look(a)?;
        (r["image"], r["at"]) = (json!(file), json!(at));
    }
    if stop {
        aivideo(&["stop"])?;
        mine.clear();
    }
    let now = state()?;
    for k in ["mode", "time", "file", "note"] {
        if !now[k].is_null() {
            r[k] = now[k].clone();
        }
    }
    // 章の一覧は、ようすを聞いたときと、できあがったとき
    if !now["chapters"].is_null() && (stop || a.as_object().is_none_or(|a| a.is_empty())) {
        r["chapters"] = now["chapters"].clone();
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_arguments_of_clip() {
        let args = |a: Value| clip_args(&a).map(|v| v.map(|v| v.join(" ")));
        assert_eq!(args(json!({ "look": true })), Ok(None));
        assert_eq!(args(json!({ "last": 30 })), Ok(Some("clip --last 30".into())));
        assert_eq!(args(json!({ "last": 2.5, "file": "a b.mp4" })), Ok(Some("clip --last 2.5 a b.mp4".into())));
        assert_eq!(args(json!({ "from": "1:02.5", "to": "2:00" })), Ok(Some("clip --from 1:02.5 --to 2:00".into())));
        assert_eq!(args(json!({ "to": "9" })), Ok(Some("clip --to 9".into())));
        for bad in [json!({ "last": 3, "to": "9" }), json!({ "last": 0 }), json!({ "last": 3, "file": "--from" })] {
            assert!(args(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_file_and_its_length() {
        assert_eq!(named("/home/ai/Videos/a (1).mp4 (0:05)"), ("/home/ai/Videos/a (1).mp4", "0:05"));
        assert_eq!(named("warning\nx.png (1:02:03)"), ("x.png", "1:02:03"));
        assert_eq!(named("x"), ("x", ""));
    }
}
