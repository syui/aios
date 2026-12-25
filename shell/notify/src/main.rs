// aish-notify: 画面の右上に知らせのカードを出す (端末なしの tools だけ。aish --mcp で AI が使う)
//   notify  出す、消す、さいごの知らせ。カードを出すのは ainotify (desktop/src/bin/ainotify.rs)
//   部屋 (aibox) を選んでいても、aish は外のこのプラグインで動かす (カードは外の画面に出る)
use aish_plugin::Ty::*;
use aish_plugin::{Arg, Spec, Tool, Value, arg, error, json, s};
use std::process::{Command, Stdio};

const NOTIFY: &[Arg] = &[
    arg("text", Str, "カードに出す字 (4 行まで。長いものは … で切れる)"),
    arg("by", Str, "だれからか。atproto の handle (ai.syui.ai など) なら @ai.syui.ai と出し、その人のアバターを丸く (handle から見るのはアバターだけ)"),
    arg("id", Str, "同じ id の知らせは、カードの同じ場所に上書き (進みぐあいなど)"),
    arg("keep", Bool, "時間では消さない (clear で消すまで。カードは 3 枚までで、こえたら古いものから押し出される)"),
    arg("live", Bool, "録画中・配信中にも出してよいもの (なければ、そのあいだは一覧にだけ入る)"),
    arg("clear", Str, "カードから消す: その id のもの。all なら、みな (一覧には残る)"),
    arg("list", Int, "さいごの知らせを、この数だけ (古いものから)"),
];

fn main() {
    let spec = Spec {
        name: "notify",
        hooks: &[],
        keys: &[],
        tools: &[Tool {
            name: "notify",
            desc: "この機械の画面の右上 (aiwm のバーの下) に、知らせのカードを出す。配信のコメントや、仕事の区切りを見せるのに。ふつうは 8 秒で消え、録画中と配信中は live のものだけが出て、時間では消えない。何も渡さなければ、いまのようす ({card (出ているもの), on_air, quiet, unread, me})",
            args: NOTIFY,
            ro: false,
        }],
    };
    aish_plugin::run(spec, |ev, v| match ev {
        "tool" if s(v, "name") == "notify" => notify(&v["args"]).unwrap_or_else(error),
        "tool" => error(format!("{}: no such tool", s(v, "name"))),
        _ => json!({}),
    });
}

/// ainotify を 1 度動かして、出したもの
fn ainotify(args: &[&str]) -> Result<String, String> {
    let o = Command::new("ainotify").args(args).stdin(Stdio::null()).output().map_err(|e| format!("ainotify: {} (ap -S ainotify)", e))?;
    if o.status.success() { Ok(String::from_utf8_lossy(&o.stdout).into_owned()) } else { Err(String::from_utf8_lossy(&o.stderr).trim().into()) }
}

/// send の引数 (text が空なら None)
fn send_args(a: &Value) -> Option<Vec<&str>> {
    let text = s(a, "text").trim();
    if text.is_empty() {
        return None;
    }
    let mut v = vec!["send"];
    for (k, flag) in [("by", "--by"), ("id", "--id")] {
        if !s(a, k).trim().is_empty() {
            v.extend([flag, s(a, k).trim()]);
        }
    }
    if a["keep"] == true {
        v.push("--keep");
    }
    if a["live"] == true {
        v.push("--live");
    }
    v.extend(["--", text]);
    Some(v)
}

fn notify(a: &Value) -> Result<Value, String> {
    let clear = s(a, "clear").trim();
    match clear {
        "" => {}
        "all" => drop(ainotify(&["clear"])?),
        id => drop(ainotify(&["clear", id])?),
    }
    let sent = send_args(a);
    if let Some(v) = &sent {
        ainotify(v)?;
    }
    if let Some(n) = a["list"].as_u64() {
        let notes: Vec<Value> = ainotify(&["list", &n.to_string()])?.lines().filter_map(|l| l.parse().ok()).collect();
        return Ok(json!({ "notes": notes }));
    }
    if sent.is_none() && clear.is_empty() {
        let l = ainotify(&[])?;
        return l.trim().parse().map_err(|_| format!("not an answer of ainotify: {}", l));
    }
    Ok(json!({ "ok": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_arguments_of_send() {
        assert_eq!(send_args(&json!({})), None);
        assert_eq!(send_args(&json!({ "text": "  ", "by": "x" })), None);
        assert_eq!(send_args(&json!({ "text": "やあ" })), Some(vec!["send", "--", "やあ"]));
        let all = json!({ "text": "-n は字", "by": "ai.syui.ai", "id": "build", "keep": true, "live": true });
        assert_eq!(send_args(&all), Some(vec!["send", "--by", "ai.syui.ai", "--id", "build", "--keep", "--live", "--", "-n は字"]));
    }
}
