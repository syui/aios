#![allow(dead_code)] // 書くのは init、読むのは journalctl
// サービスのログ (/var/log/UNIT.log) の、どこまでがいつ書かれたか。
//   サービスの出力は init がファイルにじかにつなぐので (速く、init が止まってもなくならない)、行に時刻はない。かわりに init が 1 秒に 1 度
//   大きさを見て、のびていれば「この時刻 (ファイルの mtime) に、ここまで」を /var/log/init.at/UNIT に 1 行足す: "UNIX秒 大きさ"。
//   いつ書かれたかわからないところ (しるしをつける前からあったもの) は 0 秒
use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;

pub const DIR: &str = "/var/log/init.at";
/// これより大きくなったら、古い半分を 1 つおきに (そこの時刻は、すこし粗くなる)
const MAX: u64 = 256 << 10;

pub fn log_path(unit: &str) -> String {
    format!("/var/log/{}.log", unit)
}

fn parse(text: &str) -> Vec<(u64, u64)> {
    text.lines().filter_map(|l| l.split_once(' ')).filter_map(|(t, n)| Some((t.parse().ok()?, n.parse().ok()?))).collect()
}

/// (時刻、そこまでの大きさ)。大きさの順
pub fn read(unit: &str) -> Vec<(u64, u64)> {
    parse(&fs::read_to_string(format!("{}/{}", DIR, unit)).unwrap_or_default())
}

/// 古い半分を 1 つおきに (いちばん先のものは、時刻のわからないところのしるしかもしれないので残す)
fn thin(v: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let half = v.len() / 2;
    v.iter().enumerate().filter(|(i, _)| *i == 0 || *i >= half || i % 2 == 0).map(|(_, m)| *m).collect()
}

/// 1 つのログを見ているところ (init のなか)。書けなくても、先へ進む
#[derive(Default)]
pub struct Marker {
    /// 前に見たときの大きさ
    size: Option<u64>,
}

impl Marker {
    pub fn look(&mut self, unit: &str) {
        if self.size.is_none() {
            // (この置き場があれば、しるしをつける init が動いている: journalctl)
            let _ = fs::create_dir_all(DIR);
        }
        let (now, at) = fs::metadata(log_path(unit)).map_or((0, 0), |m| (m.len(), m.mtime().max(0) as u64));
        if self.size == Some(now) {
            return;
        }
        let mut last = self.size;
        if last.is_none() {
            // はじめて見る (起動した、ユニットが増えた)
            let old = read(unit);
            let mut kept = old.clone();
            // 書きかけで電源が切れて、しるしより短くなった
            kept.retain(|m| m.1 <= now);
            if kept.len() != old.len() {
                write(unit, &kept);
            }
            last = Some(kept.last().map_or(0, |m| m.1));
            if kept.is_empty() && now > 0 {
                append(unit, (0, now));
                last = Some(now);
            }
        }
        if last.is_some_and(|l| now > l) {
            append(unit, (at, now));
        } else if last.is_some_and(|l| now < l) {
            // だれかが空にした (か、消した)
            write(unit, &[(at, now)][..(now > 0) as usize]);
        }
        self.size = Some(now);
    }
}

fn append(unit: &str, m: (u64, u64)) {
    let _ = fs::create_dir_all(DIR);
    let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(format!("{}/{}", DIR, unit)) else { return };
    let _ = f.write_all(format!("{} {}\n", m.0, m.1).as_bytes());
    if f.metadata().is_ok_and(|m| m.len() > MAX) {
        write(unit, &thin(&read(unit)));
    }
}

fn write(unit: &str, v: &[(u64, u64)]) {
    let (path, tmp) = (format!("{}/{}", DIR, unit), format!("{}/.{}", DIR, unit));
    let text: String = v.iter().map(|m| format!("{} {}\n", m.0, m.1)).collect();
    if v.is_empty() {
        let _ = fs::remove_file(&path);
    } else if fs::write(&tmp, text).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}

/// しるしのまだないところ (この 1 秒に書かれた) の時刻。ずっとしるしがないなら (しるしをつけない init)、わからない
pub fn fresh(mtime: u64, now: u64) -> Option<u64> {
    (fs::metadata(DIR).is_ok() && now.saturating_sub(mtime) <= 3).then_some(mtime)
}

/// end で終わる行の書かれた時刻。i は marks のどこまで見たか (行の順に呼ぶ)。しるしのまだないところは fresh
pub fn time_of(marks: &[(u64, u64)], i: &mut usize, end: u64, fresh: Option<u64>) -> Option<u64> {
    while marks.get(*i).is_some_and(|m| m.1 < end) {
        *i += 1;
    }
    marks.get(*i).map_or(fresh, |m| Some(m.0)).filter(|&t| t > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn when_a_line_was_written() {
        // はじめの 100 バイトはわからない。1000 秒に 150 まで、1010 秒に 200 まで
        let m = parse("0 100\n1000 150\nこわれた行\n1010 200\n");
        assert_eq!(m, [(0, 100), (1000, 150), (1010, 200)]);
        let mut i = 0;
        let t: Vec<_> = [50, 100, 101, 150, 151, 200, 230].iter().map(|&e| time_of(&m, &mut i, e, Some(2000))).collect();
        assert_eq!(t, [None, None, Some(1000), Some(1000), Some(1010), Some(1010), Some(2000)]);
        assert_eq!((time_of(&[], &mut 0, 5, Some(7)), time_of(&[], &mut 0, 5, None), time_of(&m, &mut 0, 230, None)), (Some(7), None, None));
    }

    #[test]
    fn thinner() {
        let v: Vec<(u64, u64)> = (0..100).map(|i| (i, i * 10)).collect();
        let w = thin(&v);
        assert_eq!((w.len(), w[0], w[1], *w.last().unwrap()), (75, (0, 0), (2, 20), (99, 990)));
        assert!(w.windows(2).all(|p| p[0].1 < p[1].1));
    }
}
