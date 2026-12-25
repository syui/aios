// aish-voice: 声を出す (端末なしの tools だけ。aish --mcp で AI が使う)
//   voice  文を声にする、とめる、音量。実際に鳴らすのは aivoice (desktop/src/bin/aivoice.rs)
use aish_plugin::Ty::*;
use aish_plugin::{Arg, Spec, Tool, Value, arg, error, json, s};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const VOICE: &[Arg] = &[
    arg("text", Str, "声にする文。話しことばで、短く (長いものは、文ごとに分けて頼むと、続けて鳴る)"),
    arg("wait", Bool, "鳴り終わるまで待つ (50 秒まで。過ぎたら speaking: true)。なければ、頼んですぐ戻る"),
    arg("stop", Bool, "鳴っているものも、待っているものも、とめる (text もあれば、とめてから話す)"),
    arg("volume", Int, "声の大きさ (0 から 100)"),
    arg("caption", Bool, "画面の下に、声にあわせた字幕も (言った字から色がつく。なければ aivoice caption の設定のとおり)"),
    arg("face", Str, "話すあいだの表情 (joy など。体を動かすものに伝わる。知らない名前なら、なにもおきない)"),
    arg("act", Str, "話しはじめの動き (wave など。同じく)"),
    arg("by", Str, "だれの声か (字幕や体を動かすものに伝わる名前)"),
];

const LONGEST: Duration = Duration::from_secs(50);

fn main() {
    let spec = Spec {
        name: "voice",
        hooks: &[],
        keys: &[],
        tools: &[Tool {
            name: "voice",
            desc: "この機械のスピーカーから、声で話す。頼んだ順に 1 つずつ鳴るので、仕事をつづけながら話せる。何も渡さなければ、いまのようす ({speaking, waiting, source (声の元。none なら音は出ず、字幕だけ), volume})",
            args: VOICE,
            ro: false,
        }],
    };
    aish_plugin::run(spec, |ev, v| match ev {
        "tool" if s(v, "name") == "voice" => voice(&v["args"]).unwrap_or_else(error),
        "tool" => error(format!("{}: no such tool", s(v, "name"))),
        _ => json!({}),
    });
}

/// aivoice を 1 度動かして、出したもの
fn aivoice(args: &[&str]) -> Result<String, String> {
    let o = Command::new("aivoice").args(args).stdin(Stdio::null()).output().map_err(|e| format!("aivoice: {} (ap -S aivoice)", e))?;
    if o.status.success() { Ok(String::from_utf8_lossy(&o.stdout).into_owned()) } else { Err(String::from_utf8_lossy(&o.stderr).trim().into()) }
}

fn voice(a: &Value) -> Result<Value, String> {
    if let Some(n) = a["volume"].as_u64() {
        aivoice(&["volume", &n.to_string()])?;
    }
    if a["stop"] == true {
        aivoice(&["stop"])?;
    }
    let text = s(a, "text").trim();
    if text.is_empty() {
        let l = aivoice(&[])?;
        return l.trim().parse().map_err(|_| format!("not an answer of aivoice: {}", l));
    }
    let mut with = json!({});
    for k in ["face", "act"].into_iter().filter(|k| !s(a, k).is_empty()) {
        with[k] = json!(s(a, k));
    }
    if let Some(c) = a["caption"].as_bool() {
        with["caption"] = json!(c);
    }
    let (with, by) = (with.to_string(), s(a, "by"));
    if a["wait"] != true {
        aivoice(&["say", "--by", by, "--with", &with, "--", text])?;
        return Ok(json!({ "ok": true }));
    }
    let t0 = Instant::now();
    let mut p = Command::new("aivoice").args(["say", "-w", "--by", by, "--with", &with, "--", text]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| format!("aivoice: {} (ap -S aivoice)", e))?;
    while t0.elapsed() < LONGEST {
        if let Some(st) = p.try_wait().map_err(|e| e.to_string())? {
            let ms = t0.elapsed().as_millis() as u64;
            let why = p.stderr.take().and_then(|e| std::io::read_to_string(e).ok()).unwrap_or_default();
            return if st.success() { Ok(json!({ "ok": true, "ms": ms })) } else { Err(why.trim().into()) };
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // 待つのをやめるだけ。声はつづく
    let _ = p.kill().and_then(|_| p.wait());
    Ok(json!({ "ok": true, "speaking": true }))
}
