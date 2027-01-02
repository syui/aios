// 録画中か配信中か (ainotify と aiear が使う)
use std::path::Path;

/// aivideo のようすのファイルを見る。書いたものが生きているときだけ
pub fn on_air(run: &Path) -> bool {
    let s = std::fs::read_to_string(run.join("aivideo.state")).unwrap_or_default();
    let get = |k: &str| s.lines().find_map(|l| l.strip_prefix(k).and_then(|v| v.strip_prefix(' '))).unwrap_or("").trim();
    let pid: i32 = get("pid").parse().unwrap_or(0);
    matches!(get("mode"), "record" | "live") && pid > 0 && unsafe { libc::kill(pid, 0) } == 0
}
