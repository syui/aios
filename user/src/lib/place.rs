// 自分のファイルの場所: 設定は ~/.config、残るものは ~/.local/share、捨ててもよいものは ~/.cache の、どれも ai.syui.os/NAME
//   (公開しているリポジトリの名前の下に、その中のものの名前: wm、video、vol、box、pkg、sh など)。それと、このプログラム (me)
#![allow(dead_code)]
use std::path::PathBuf;

/// XDG の変数 (/ から始まるものだけ) か、HOME の下の DEFAULT
fn top(var: &str, default: &str) -> PathBuf {
    let set = |k: &str| std::env::var_os(k).map(PathBuf::from).filter(|p| p.is_absolute());
    set(var).unwrap_or_else(|| set("HOME").unwrap_or_else(|| "/".into()).join(default))
}

pub fn config_home() -> PathBuf {
    top("XDG_CONFIG_HOME", ".config")
}

pub fn config(name: &str) -> PathBuf {
    config_home().join("ai.syui.os").join(name)
}

pub fn data(name: &str) -> PathBuf {
    top("XDG_DATA_HOME", ".local/share").join("ai.syui.os").join(name)
}

pub fn cache(name: &str) -> PathBuf {
    top("XDG_CACHE_HOME", ".cache").join("ai.syui.os").join(name)
}

/// このプログラム (もう 1 つ起こすとき)。動いているあいだにパッケージが新しくなると /proc/self/exe は "... (deleted)" なので、
/// 同じところの新しいものを
pub fn me() -> std::io::Result<PathBuf> {
    let p = std::env::current_exe()?;
    Ok(match p.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(new) => PathBuf::from(new),
        None => p,
    })
}
