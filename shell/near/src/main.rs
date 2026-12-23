// aish-near: コマンドが見つからないとき、打ちまちがいなら、いちばん近いコマンドの名前を 1 行で出す (aish の基本のプラグイン)
//   例: gti status
//       -- git?
// ヒントを出すだけで、何も動かさない。答えも空なので、そのあとはいつもどおり (aish-claude、aish-local、command not found)。
// 近さは、数の式でなく、あわせ語の文 (下の SENTENCE) で決める。文はコンパイルのときに読み、まちがっていればビルドが止まる。
// awase.rs は ai/lang の awase/rust.py が書き出したもの (ここでは直さない)。AISH_NEAR=0 で止める
#[allow(dead_code)] // 使うのは、この中の一部だけ
mod awase;

use aish_plugin::{Spec, Value, json};
use awase::bun::{Bun, bun};
use awase::{fits, ji, speak};
use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;

const SENTENCE: &Bun = &bun("
ひかり x                    … 打った名前
おぼえ ぜんぶ               … PATH にある名前

おぼえ m のそれぞれを、ならべる:
    x と m を かさね            → あかり口, やみ口
    あかり口を うけ              → たまり p
    やみ口を うけ                → たまり q
    p と q を ながして つりあわせ → のこり r
のこり r たちを あらそわせて きめ → ひとつだけ ともる
どれも しきいのたまりに とどかない → どれでもない
");

/// 名前のうち、word にいちばん近いもの。どれでもなければ None
fn near<'a>(word: &str, names: &'a BTreeSet<String>) -> Option<&'a str> {
    let memory: Vec<Vec<u64>> = names.iter().map(|n| ji::shine(n.as_bytes(), true).1.to_vec()).collect();
    let (colours, light) = ji::shine(word.as_bytes(), false);
    if !fits(&colours, &light, &memory) {
        return None;
    }
    let (bright, dim) = (&SENTENCE.bright, &SENTENCE.dim);
    let lit = speak(&bright.ports[..bright.len], &dim.ports[..dim.len], &colours, &light, &memory)?;
    names.iter().nth(lit).map(String::as_str)
}

/// PATH にある、動かせるものの名前
fn commands(path: &str) -> BTreeSet<String> {
    let dirs = path.split(':').filter(|d| !d.is_empty()).filter_map(|d| std::fs::read_dir(d).ok());
    let runs = |e: &std::fs::DirEntry| std::fs::metadata(e.path()).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    dirs.flatten().flatten().filter(runs).filter_map(|e| e.file_name().into_string().ok()).collect()
}

/// コマンドの名前らしいか (言葉やパスには、ヒントを出さない。2 字までは、どれにも近い)
fn is_name(word: &str) -> bool {
    word.len() > 2 && word.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
}

fn hint(v: &Value) -> Option<String> {
    let env = |k: &str| v["env"][k].as_str().map(String::from).or_else(|| std::env::var(k).ok());
    let word = v["args"][0].as_str().filter(|w| is_name(w))?;
    if env("AISH_NEAR").as_deref() == Some("0") {
        return None;
    }
    near(word, &commands(&env("PATH")?)).map(String::from)
}

fn main() {
    let spec = Spec { name: "near", hooks: &["not_found"], keys: &[], tools: &[] };
    aish_plugin::run(spec, |ev, v| {
        if ev == "not_found"
            && let Some(name) = hint(v)
        {
            eprintln!("\x1b[90m-- {name}?\x1b[0m");
        }
        json!({})
    });
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn typos() {
        let names: BTreeSet<String> = ["cat", "curl", "echo", "git", "grep", "ls", "make", "python3", "ssh", "tail", "which"].map(String::from).into();
        for (typed, want) in [("gti", "git"), ("crul", "curl"), ("mkae", "make"), ("sssh", "ssh"), ("ehco", "echo"), ("whcih", "which"), ("pyhton3", "python3")] {
            assert_eq!(near(typed, &names), Some(want), "{typed}");
        }
        assert_eq!(near("zzzzzz", &names), None);
        assert_eq!(near("gti", &BTreeSet::new()), None);
    }
}
