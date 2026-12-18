// 自分のファイルの場所: 設定は ~/.config、残るものは ~/.local/share、捨ててもよいものは ~/.cache の、どれも ai.syui.os/NAME
//   (公開しているリポジトリの名前の下に、その中のものの名前: wm、video、vol、box、pkg、sh など)。
//   はじめは ~/.config/aiwm や ~/.cache/aish のようにばらばらだったので、前の場所 OLD に残っていれば、そのまま移す (許可も)
#![allow(dead_code)]
use std::path::{Path, PathBuf};

/// XDG の変数 (/ から始まるものだけ) か、HOME の下の DEFAULT
fn top(var: &str, default: &str) -> PathBuf {
    let set = |k: &str| std::env::var_os(k).map(PathBuf::from).filter(|p| p.is_absolute());
    set(var).unwrap_or_else(|| set("HOME").unwrap_or_else(|| "/".into()).join(default))
}

pub fn config_home() -> PathBuf {
    top("XDG_CONFIG_HOME", ".config")
}

pub fn config(name: &str, old: &str) -> PathBuf {
    moved(&config_home(), name, old)
}

pub fn data(name: &str, old: &str) -> PathBuf {
    moved(&top("XDG_DATA_HOME", ".local/share"), name, old)
}

pub fn cache(name: &str, old: &str) -> PathBuf {
    moved(&top("XDG_CACHE_HOME", ".cache"), name, old)
}

/// 移せなければ (書けない砂場の中など) 前の場所を使う
fn moved(top: &Path, name: &str, old: &str) -> PathBuf {
    let (new, old) = (top.join("ai.syui.os").join(name), top.join(old));
    if new.exists() || !old.exists() {
        return new;
    }
    match std::fs::create_dir_all(new.parent().unwrap()).and_then(|_| std::fs::rename(&old, &new)) {
        Ok(()) => {
            // aios/images のように 1 つ下にあったものは、残りがなければ aios も
            if let Some(d) = old.parent().filter(|d| *d != top) {
                let _ = std::fs::remove_dir(d);
            }
            new
        }
        // ほかのものが、いま移したところ
        Err(_) if new.exists() => new,
        Err(_) => old,
    }
}

#[cfg(test)]
mod tests {
    use super::moved;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn moves_once() {
        let top = std::env::temp_dir().join(format!("aios-place-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        fs::create_dir_all(top.join("aivideo")).unwrap();
        let new = top.join("ai.syui.os/video");
        // なければ新しい場所 (作りはしない)
        assert_eq!(moved(&top, "wm", "aiwm"), top.join("ai.syui.os/wm"));
        assert!(!top.join("ai.syui.os").exists());
        // 中身も許可もそのまま移る
        fs::write(top.join("aivideo/live"), "x").unwrap();
        fs::set_permissions(top.join("aivideo/live"), fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(moved(&top, "video", "aivideo"), new);
        assert!(!top.join("aivideo").exists());
        assert_eq!(fs::read_to_string(new.join("live")).unwrap(), "x");
        assert_eq!(fs::metadata(new.join("live")).unwrap().permissions().mode() & 0o777, 0o600);
        // 新しいほうがあれば、前の場所には触らない
        fs::create_dir(top.join("aivideo")).unwrap();
        assert_eq!(moved(&top, "video", "aivideo"), new);
        assert!(top.join("aivideo").exists());
        // 1 つ下にあったもの: 残りがなくなれば、入れていたディレクトリも消える
        fs::create_dir_all(top.join("aios/build")).unwrap();
        fs::write(top.join("aios/mcp.json"), "y").unwrap();
        assert_eq!(moved(&top, "mcp.json", "aios/mcp.json"), top.join("ai.syui.os/mcp.json"));
        assert!(top.join("aios/build").exists());
        assert_eq!(moved(&top, "build", "aios/build"), top.join("ai.syui.os/build"));
        assert!(!top.join("aios").exists());
        // 移せなければ、前の場所のまま
        fs::create_dir(top.join("aivol")).unwrap();
        fs::set_permissions(top.join("ai.syui.os"), fs::Permissions::from_mode(0o500)).unwrap();
        assert_eq!(moved(&top, "vol", "aivol"), top.join("aivol"));
        fs::set_permissions(top.join("ai.syui.os"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_dir_all(&top).unwrap();
    }
}
