// 自分の設定の場所: ~/.config/ai.syui.os/NAME (公開しているリポジトリの名前の下に、その中のものの名前。wm、video、vol)。
//   はじめは ~/.config/OLD (aiwm、aivideo、aivol) にあったので、残っていればディレクトリごと移す (許可もそのまま)
use std::path::{Path, PathBuf};

pub fn config_home() -> PathBuf {
    let home = || PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into())).join(".config");
    std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty()).map_or_else(home, PathBuf::from)
}

pub fn dir(name: &str, old: &str) -> PathBuf {
    moved(&config_home(), name, old)
}

/// 移せなければ (書けないところなど) 前の場所を使う
fn moved(top: &Path, name: &str, old: &str) -> PathBuf {
    let (new, old) = (top.join("ai.syui.os").join(name), top.join(old));
    if new.exists() || !old.is_dir() {
        return new;
    }
    match std::fs::create_dir_all(new.parent().unwrap()).and_then(|_| std::fs::rename(&old, &new)) {
        Ok(()) => new,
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
        // 移せなければ、前の場所のまま
        fs::create_dir(top.join("aivol")).unwrap();
        fs::set_permissions(top.join("ai.syui.os"), fs::Permissions::from_mode(0o500)).unwrap();
        assert_eq!(moved(&top, "vol", "aivol"), top.join("aivol"));
        fs::set_permissions(top.join("ai.syui.os"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_dir_all(&top).unwrap();
    }
}
