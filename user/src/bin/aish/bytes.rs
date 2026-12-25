// シェルの文字列 (String) と、カーネルとやりとりするバイトのあいだ
//   ファイルの名前、引数、環境変数、コマンドの出力は、ただのバイト (UTF-8 とは限らない)。UTF-8 でないバイトは、私用領域の字
//   U+10FE00 + バイト で持っておき (dec)、外へ出すときにもとのバイトへ戻す (enc)。もとから U+10FD00 〜 U+10FEFF の字が来たら、
//   それも 1 バイトずつその形で持つ (ワイルドカードの印 (glob.rs) や配列の印 (parse.rs) とまちがえない)
//   NUL は引数にも環境変数にも入れられないので、読むときに捨てる (bash と同じ)
use std::borrow::Cow;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

const RAW: u32 = 0x10fe00;

/// UTF-8 でなかった 1 バイトを表す字か
pub fn is_raw(c: char) -> bool {
    (RAW..RAW + 0x100).contains(&(c as u32))
}

pub fn dec(b: &[u8]) -> String {
    // ほとんどは、これ (0xf4 は U+100000 からの字の、はじめのバイト)
    if !b.iter().any(|x| matches!(x, 0 | 0xf4))
        && let Ok(s) = std::str::from_utf8(b)
    {
        return s.to_string();
    }
    let raw = |x: u8| char::from_u32(RAW + x as u32).unwrap_or('?');
    let mut s = String::with_capacity(b.len());
    for part in b.utf8_chunks() {
        for c in part.valid().chars() {
            match c as u32 {
                0 => {}
                0x10fd00..=0x10feff => s.extend(c.encode_utf8(&mut [0; 4]).bytes().map(raw)),
                _ => s.push(c),
            }
        }
        s.extend(part.invalid().iter().map(|&x| raw(x)));
    }
    s
}

pub fn enc(s: &str) -> Cow<'_, [u8]> {
    if !s.as_bytes().contains(&0xf4) || !s.contains(is_raw) {
        return Cow::Borrowed(s.as_bytes());
    }
    let mut b = Vec::with_capacity(s.len());
    for c in s.chars() {
        if is_raw(c) { b.push((c as u32 - RAW) as u8) } else { b.extend(c.encode_utf8(&mut [0; 4]).bytes()) }
    }
    Cow::Owned(b)
}

pub fn dec_os(s: &OsStr) -> String {
    dec(s.as_bytes())
}

/// ファイルの名前
pub fn path(s: &str) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(&enc(s)))
}

/// いまのディレクトリ (分からなければ空)
pub fn cwd() -> String {
    std::env::current_dir().map(|d| dec_os(d.as_os_str())).unwrap_or_default()
}

// ---- 環境変数 (std::env の vars と var は UTF-8 でないものがあると、set_var と remove_var は名前がおかしいと panic する) ----

pub fn env(k: &str) -> Option<String> {
    std::env::var_os(OsStr::from_bytes(&enc(k))).map(|v| dec_os(&v))
}

pub fn envs() -> Vec<(String, String)> {
    std::env::vars_os().map(|(k, v)| (dec_os(&k), dec_os(&v))).collect()
}

fn usable(k: &str) -> bool {
    !k.is_empty() && !k.contains(['=', '\0'])
}

pub fn set_env(k: &str, v: &str) {
    if usable(k) {
        let v = v.replace('\0', "");
        unsafe { std::env::set_var(OsStr::from_bytes(&enc(k)), OsStr::from_bytes(&enc(&v))) };
    }
}

pub fn unset_env(k: &str) {
    if usable(k) {
        unsafe { std::env::remove_var(OsStr::from_bytes(&enc(k))) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        // UTF-8 でないもの、私用領域の字 (印に使うものと、使わないもの)、ふつうの字
        let b = [&b"a\xe9\xff b"[..], "あ\u{f0001}\u{10fd00}\u{10fee9}".as_bytes(), b"\xe3\x81"].concat();
        assert_eq!(&*enc(&dec(&b)), &b[..]);
        assert_eq!(dec(b"a\0b"), "ab");
        assert!(!dec("\u{10fd00}".as_bytes()).contains('\u{10fd00}'));
    }
}
