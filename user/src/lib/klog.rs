#![allow(dead_code)] // aios、journalctl、dmesg で使うものがそれぞれちがう
// カーネルのことば (/proc/kmsg。読めるのは root と wheel の人): "[    12.345678] ..." の行。読んでも消えない (古いものから 256 KiB で消える)
use std::fs;

pub const PATH: &str = "/proc/kmsg";

/// 大きなことの行にあることば。カーネルは行に重さ (Linux の <3> など) をつけないので、これで見わける
pub const BIG: [&str; 6] = ["oom: killed", "oom: no free page", "watchdog: BUG", "extfs: error", "NVRM: Xid", "GPU is probably locked"];

#[derive(Debug, PartialEq, Clone)]
pub struct Line {
    /// 起動してからの秒
    pub at: f64,
    pub text: String,
}

impl Line {
    /// syslog の重さ (3 err、6 info) の見当
    pub fn level(&self) -> u8 {
        if BIG.iter().any(|b| self.text.contains(b)) { 3 } else { 6 }
    }

    /// 起動してからの時間の [ ] つき
    pub fn stamp(&self) -> String {
        format!("[{:12.6}]", self.at)
    }
}

/// 頭が消えかけた 1 行めは、とばす
pub fn parse(text: &str) -> Vec<Line> {
    text.lines()
        .filter_map(|l| {
            let (at, text) = l.strip_prefix('[')?.split_once(']')?;
            Some(Line { at: at.trim().parse().ok()?, text: text.strip_prefix(' ').unwrap_or(text).to_string() })
        })
        .collect()
}

pub fn read() -> std::io::Result<Vec<Line>> {
    fs::read(PATH).map(|b| parse(&String::from_utf8_lossy(&b)))
}

/// 前に読んだときのあとの行だけ (last は前のいちばん終わりの行)
pub fn since<'a>(now: &'a [Line], last: Option<&Line>) -> &'a [Line] {
    let from = last.map_or(0, |l| now.iter().rposition(|x| x == l).map_or_else(|| now.iter().position(|x| x.at > l.at).unwrap_or(now.len()), |i| i + 1));
    &now[from..]
}

/// 起動した時刻 (カーネルの btime)
pub fn born() -> u64 {
    fs::read_to_string("/proc/stat").unwrap_or_default().lines().find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok()).unwrap_or(0)
}

/// syslog の重さの名前か番号
pub fn level(name: &str) -> Option<u8> {
    const NAMES: [&str; 8] = ["emerg", "alert", "crit", "err", "warn", "notice", "info", "debug"];
    let n = match name {
        "error" => "err",
        "warning" => "warn",
        "panic" => "emerg",
        n => n,
    };
    NAMES.iter().position(|x| *x == n).map(|i| i as u8).or(n.parse().ok().filter(|n| *n < 8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines() {
        let v = parse("tail of an old line\n[    0.000000] a\n[   12.345678] oom: killed x\n[   12.345678]\nraw\n");
        assert_eq!(v.iter().map(|l| (l.at, l.text.as_str(), l.level())).collect::<Vec<_>>(), [(0.0, "a", 6), (12.345678, "oom: killed x", 3), (12.345678, "", 6)]);
        assert_eq!(v[1].stamp(), "[   12.345678]");
        assert_eq!(since(&v, Some(&v[1])).len(), 1);
        assert_eq!(since(&v, None).len(), 3);
        // 前のおわりの行が、もう消えていた
        assert_eq!(since(&v, Some(&Line { at: 5.0, text: "gone".into() })).len(), 2);
        assert_eq!((level("err"), level("warning"), level("7"), level("8"), level("x")), (Some(3), Some(4), Some(7), None, None));
    }
}
