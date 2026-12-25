// aiterm への頼み: 同じユーザーのプログラム (aish-term) が、窓を選んで字を送り、見えている画面を字で読む (口は door.rs)
//   $XDG_RUNTIME_DIR/aiterm.NAME。NAME は --name か、あいている番号
//     see [N]\n           いまの画面 (と、その前の N 行)
//     last\n             画面のかわりに、さいごのコマンドの出力 (動いているなら、いままでの)
//     find\n 字          見えている画面で、字のあるところ (答えの 1 行目は aiterm の pid、あとは 1 行に 1 つ、窓の中の画素で x y 幅 高さ)
//     send\n バイト...    シェルに送る。答えは see と同じ (送ったものが効くまえの画面)
//     font N\n           字の大きさを N 画素に (0 なら、はじめのもの)。答えは see と同じ (桁と行は、変わったあとの)
use super::door::Door;
use std::io::ErrorKind;
use std::path::Path;

/// 頼み: 送るバイト (なければ見るだけ) と、さかのぼる行の数。last は、画面のかわりにさいごのコマンドの出力。find は、この字のあるところ。
/// font は、字の大きさを変えてから
#[derive(Debug, Default, PartialEq)]
pub struct Ask {
    pub send: Vec<u8>,
    pub back: usize,
    pub last: bool,
    pub find: Option<String>,
    pub font: Option<u32>,
}

/// dir の aiterm.NAME で待つ。name がなければ、あいている番号
pub fn open(dir: &Path, name: Option<&str>) -> std::io::Result<Door> {
    let at = |n: &str| Door::open(dir.join(format!("aiterm.{}", n)));
    if let Some(n) = name {
        return at(n);
    }
    (1..).find_map(|n: u32| match at(&n.to_string()) {
        Err(e) if e.kind() == ErrorKind::AddrInUse => None,
        r => Some(r),
    }).unwrap()
}

pub fn is_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub fn ask(b: &[u8]) -> Option<Ask> {
    let end = b.iter().position(|&c| c == b'\n')?;
    let (head, body) = (std::str::from_utf8(&b[..end]).ok()?, &b[end + 1..]);
    match head.split_once(' ').unwrap_or((head, "0")) {
        ("see", n) if body.is_empty() => Some(Ask { back: n.parse().ok()?, ..Ask::default() }),
        ("last", "0") if body.is_empty() => Some(Ask { last: true, ..Ask::default() }),
        ("find", "0") => Some(Ask { find: Some(std::str::from_utf8(body).ok()?.into()), ..Ask::default() }),
        ("font", n) if body.is_empty() && head.contains(' ') => Some(Ask { font: Some(n.parse().ok()?), ..Ask::default() }),
        ("send", "0") => Some(Ask { send: body.to_vec(), ..Ask::default() }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks() {
        assert_eq!(ask(b"see\n"), Some(Ask::default()));
        assert_eq!(ask(b"see 20\n"), Some(Ask { back: 20, ..Ask::default() }));
        assert_eq!(ask(b"last\n"), Some(Ask { last: true, ..Ask::default() }));
        assert_eq!(ask(b"send\nls\n\x1b"), Some(Ask { send: b"ls\n\x1b".to_vec(), ..Ask::default() }));
        assert_eq!(ask("find\nあ\nb".as_bytes()), Some(Ask { find: Some("あ\nb".into()), ..Ask::default() }));
        assert_eq!((ask(b"font 28\n"), ask(b"font 0\n")), (Some(Ask { font: Some(28), ..Ask::default() }), Some(Ask { font: Some(0), ..Ask::default() })));
        for bad in [&b"font\n"[..], b"font -1\n", b"font 1\nx", b"", b"see", b"see x\n", b"see\nls", b"rm\n", b"\xff\n", b"find\n\xff"] {
            assert_eq!(ask(bad), None, "{:?}", bad);
        }
    }

    #[test]
    fn names() {
        assert!(is_name("ai") && is_name("a-1_B"));
        assert!(!is_name("") && !is_name("../x") && !is_name("a.b") && !is_name("a b"));
    }

    #[test]
    fn numbers() {
        let dir = std::env::temp_dir().join(format!("ask-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = open(&dir, None).unwrap();
        let b = open(&dir, None).unwrap();
        assert!(dir.join("aiterm.1").exists() && dir.join("aiterm.2").exists());
        assert_eq!(open(&dir, Some("1")).err().unwrap().kind(), ErrorKind::AddrInUse);
        drop((a, b));
        std::fs::remove_dir(&dir).unwrap();
    }
}
