//! old がファイルにぴったりないときに、それでも 1 つに決まるところ (aish-edit の edit と、aish-vim の vim)
//! - `...` だけの行は、あいだの何行でも: 長い関数を消したり書きなおしたりするのに、頭と終わりの行だけ書けばよい。
//!   終わりは、頭のあとではじめに出てくるもの。new にも同じ行があれば、そのあいだは、もとのまま
//! - 字下げのちがい (タブと空白も): どの行も同じだけずれているなら、new も同じだけずらす
//!
//! どちらでもなければ、わけのうしろに、いちばん似たところの中身を番号つきで (もう 1 度読まなくてよいように)

use std::ops::Range;

/// text の at を new にすればよい。note は、ぴったりでなかったところ
#[derive(Debug, PartialEq)]
pub struct Fit {
    pub at: Range<usize>,
    pub new: String,
    pub note: String,
}

const GAP: &str = "...";

pub fn fit(text: &str, old: &str, new: &str) -> Result<Fit, String> {
    for (turn, how) in TURNS {
        let (o, n) = (turned(old, turn), turned(new, turn));
        if turn != Turn::No && o == old {
            continue;
        }
        let found = places(text, &o);
        if found.len() > 1 {
            let at: Vec<String> = found.iter().map(|p| (p.first + 1).to_string()).collect();
            return Err(format!("not exactly, and it fits more than once: lines {}", at.join(", ")));
        }
        if let Some(p) = found.first() {
            return p.fill(text, &o, &n, how);
        }
    }
    Err(near(text, old))
}

// ---- 字下げ ----

#[derive(Clone, Copy, PartialEq)]
enum Turn {
    No,
    /// 空白 n 個をタブ 1 つに
    Tabs(usize),
    /// タブ 1 つを空白 n 個に
    Spaces(usize),
}

const TURNS: [(Turn, &str); 7] = [
    (Turn::No, ""),
    (Turn::Tabs(4), "tabs, as in the file"),
    (Turn::Tabs(8), "tabs, as in the file"),
    (Turn::Tabs(2), "tabs, as in the file"),
    (Turn::Spaces(4), "spaces, as in the file"),
    (Turn::Spaces(2), "spaces, as in the file"),
    (Turn::Spaces(8), "spaces, as in the file"),
];

/// 行を (字下げ, のこり) に
fn cut(l: &str) -> (&str, &str) {
    l.split_at(l.len() - l.trim_start_matches([' ', '\t']).len())
}

fn turned(t: &str, turn: Turn) -> String {
    let one = |l: &str| {
        let (ws, rest) = cut(l);
        match turn {
            Turn::No => l.to_string(),
            Turn::Tabs(n) => {
                let k = ws.chars().take_while(|c| *c == ' ').count();
                format!("{}{}{}", "\t".repeat(k / n), &ws[k / n * n..], rest)
            }
            Turn::Spaces(n) => ws.replace('\t', &" ".repeat(n)) + rest,
        }
    };
    t.split('\n').map(one).collect::<Vec<_>>().join("\n")
}

/// どの行も、頭に add を足すか、cut バイトけずる
#[derive(Clone, Debug, Default, PartialEq)]
struct Shift {
    add: String,
    cut: usize,
}

impl Shift {
    fn between(old: &str, file: &str) -> Option<Shift> {
        let (o, f) = (cut(old).0, cut(file).0);
        if let Some(add) = f.strip_suffix(o) {
            return Some(Shift { add: add.into(), cut: 0 });
        }
        o.strip_suffix(f).map(|x| Shift { add: String::new(), cut: x.len() })
    }

    fn line(&self, l: &str) -> Option<String> {
        if l.trim().is_empty() {
            return Some(l.trim_end_matches([' ', '\t']).into());
        }
        (self.cut <= cut(l).0.len()).then(|| format!("{}{}", self.add, &l[self.cut..]))
    }
}

// ---- 探す ----

/// 見つかったところ
struct Place {
    /// はじめの行 (0 から)
    first: usize,
    at: Range<usize>,
    shift: Shift,
    /// old の 1 行目は、行の途中から (字下げをずらさない)
    inner: bool,
    /// `...` のあいだの行
    gaps: Vec<Range<usize>>,
}

fn gap(l: &str) -> bool {
    l.trim() == GAP
}

/// 行の並び。おしまいの改行のあとの "" は入れない
fn rows(t: &str) -> Vec<&str> {
    t.strip_suffix('\n').unwrap_or(t).split('\n').collect()
}

fn places(text: &str, old: &str) -> Vec<Place> {
    let file: Vec<&str> = text.split('\n').collect();
    let parts: Vec<Vec<&str>> = rows(old).split(|l| gap(l)).map(|p| p.to_vec()).collect();
    // ... ではじまる、おわる、つづくものは、どこまでのことか決まらない
    if parts.iter().any(|p| p.iter().all(|l| l.trim().is_empty())) {
        return vec![];
    }
    let mut starts = vec![0];
    file.iter().for_each(|l| starts.push(starts[starts.len() - 1] + l.len() + 1));
    (0..file.len()).filter_map(|i| place(&file, &starts, &parts, old.ends_with('\n'), i)).collect()
}

fn same(a: Option<String>, b: &str) -> bool {
    a.is_some_and(|a| a.trim_end() == b.trim_end())
}

/// i 行目からはじまるか。whole: old は改行で終わる (おしまいの行もまるごと)
fn place(file: &[&str], starts: &[usize], parts: &[Vec<&str>], whole: bool, i: usize) -> Option<Place> {
    let head = &parts[0];
    let (first, line) = (head[0], file[i]);
    let one = parts.len() == 1 && head.len() == 1;
    let tries = if first.trim().is_empty() {
        // 空の行ではじまるなら、字下げは、つぎの行から
        line.trim().is_empty().then_some(false).into_iter().collect()
    } else {
        // 1 行目が行のまるごとなら字下げもくらべる。行の途中からなら、字下げは 2 行目から
        let a = (cut(line).1.trim_end() == cut(first).1.trim_end() || (one && !whole && cut(line).1.starts_with(cut(first).1))).then_some(false);
        let b = (!one && cut(first).0.is_empty() && line.trim_end().strip_suffix(first.trim_end()).is_some_and(|l| !l.is_empty())).then_some(true);
        a.into_iter().chain(b).collect::<Vec<bool>>()
    };
    tries.into_iter().find_map(|inner| {
        // はじめの、字下げのわかる行から、ずれを決める
        let skip = inner as usize;
        let shift = match head.iter().enumerate().skip(skip).find(|(_, l)| !l.trim().is_empty()) {
            Some((k, l)) => Shift::between(l, file.get(i + k)?)?,
            None => Shift::default(),
        };
        let mut gaps = vec![];
        let mut from = i;
        for (n, p) in parts.iter().enumerate() {
            let last = n + 1 == parts.len();
            let fits = |at: usize| {
                at + p.len() <= file.len()
                    && p.iter().enumerate().skip(if n == 0 { skip } else { 0 }).all(|(k, l)| {
                        let (want, have) = (shift.line(l), file[at + k]);
                        // おしまいの行は、とちゅうまででもよい (} と } else {)。語の途中では切らない
                        let start = last && !whole && k + 1 == p.len();
                        same(want.clone(), have) || (start && want.is_some_and(|w| !w.is_empty() && have.strip_prefix(&*w).is_some_and(|r| parts.len() == 1 || !r.starts_with(|c: char| c.is_alphanumeric() || c == '_'))))
                    })
            };
            let at = if n == 0 { Some(i).filter(|i| fits(*i)) } else { (from..file.len()).find(|at| fits(*at)) }?;
            if n > 0 {
                gaps.push(from..at);
            }
            from = at + p.len();
        }
        let end = match parts.last()?.last()? {
            _ if whole => starts[from].min(starts[file.len()] - 1),
            l => {
                let want = if inner && one { l.to_string() } else { shift.line(l)? };
                starts[from - 1] + want.len().min(file[from - 1].len())
            }
        };
        let at = if inner { starts[i] + line.trim_end().len() - first.trim_end().len() } else { starts[i] };
        Some(Place { first: i, at: at..end, shift, inner, gaps })
    })
}

impl Place {
    fn fill(&self, text: &str, old: &str, new: &str, how: &str) -> Result<Fit, String> {
        let file: Vec<&str> = text.split('\n').collect();
        let gaps: Vec<&str> = rows(old).into_iter().filter(|l| gap(l)).collect();
        let kept = new.split('\n').filter(|l| gaps.contains(l)).count();
        if kept > 0 && kept != gaps.len() {
            return Err(format!("old has {} lines of ..., new has {}: write the same ones (those lines stay), or none (they go)", gaps.len(), kept));
        }
        let mut gap = self.gaps.iter();
        let mut out = vec![];
        for (k, l) in new.split('\n').enumerate() {
            if kept > 0 && gaps.contains(&l) {
                out.extend(file[gap.next().unwrap().clone()].iter().map(|l| l.to_string()));
            } else if k == 0 && self.inner {
                out.push(l.into());
            } else {
                out.push(self.shift.line(l).ok_or_else(|| format!("not exactly. It fits line {} with {} columns less, but new has a line with less than that", self.first + 1, self.shift.cut))?);
            }
        }
        let mut notes = vec![];
        for g in &self.gaps {
            notes.push(match g.len() {
                0 => "... was nothing".into(),
                1 => format!("... was line {}", g.start + 1),
                n => format!("... was lines {}-{} ({})", g.start + 1, g.end, n),
            });
        }
        if !how.is_empty() {
            notes.push(format!("indented with {}", how));
        }
        if self.shift != Shift::default() {
            let by = if self.shift.cut > 0 { format!("-{}", self.shift.cut) } else { format!("+{}", self.shift.add.len()) };
            notes.push(format!("indented by {}, as in the file", by));
        }
        if notes.is_empty() {
            notes.push("spaces at the end of a line differ".into());
        }
        Ok(Fit { at: self.at.clone(), new: out.join("\n"), note: notes.join(", ") })
    }
}

// ---- 似たところ ----

fn pairs(l: &str) -> Vec<(char, char)> {
    let c: Vec<char> = l.chars().filter(|c| !c.is_whitespace()).take(400).collect();
    let mut p: Vec<_> = c.windows(2).map(|w| (w[0], w[1])).collect();
    p.sort_unstable();
    p
}

/// 0 (ちがう) から 1 (同じ): 2 文字ずつの組の、重なり
fn alike(a: &[(char, char)], b: &[(char, char)]) -> f64 {
    let (mut i, mut j, mut n) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            _ => (i, j, n) = (i + 1, j + 1, n + 1),
        }
    }
    if a.is_empty() && b.is_empty() { 0.0 } else { 2.0 * n as f64 / (a.len() + b.len()) as f64 }
}

/// old の長い行から順に、それに似た行のうち、まわりもいちばん似ているところ
fn near(text: &str, old: &str) -> String {
    const SHOW: usize = 12;
    let (file, want) = (rows(text), rows(old));
    let mut keys: Vec<usize> = (0..want.len()).filter(|k| !gap(want[*k]) && want[*k].trim().len() > 1).collect();
    keys.sort_by_key(|k| std::cmp::Reverse(want[*k].trim().len()));
    let pair: Vec<_> = want.iter().map(|l| pairs(l)).collect();
    let find = |key: usize| {
        let score = |i: usize| {
            let there = |k: &usize| i + k >= key && i + k - key < file.len();
            (key.saturating_sub(4)..want.len().min(key + 5)).filter(there).map(|k| alike(&pair[k], &pairs(file[i + k - key]))).sum::<f64>()
        };
        let mut all: Vec<(usize, f64)> = (0..file.len()).map(|i| (i, alike(&pair[key], &pairs(file[i])))).filter(|x| x.1 >= 0.6).collect();
        all.sort_by(|a, b| b.1.total_cmp(&a.1));
        all.truncate(50);
        all.into_iter().map(|(i, _)| (i, score(i))).reduce(|a, b| if b.1 > a.1 { b } else { a }).map(|(i, _)| (key, i))
    };
    let Some((key, i)) = keys.into_iter().take(5).find_map(find) else { return String::new() };
    let from = i.saturating_sub(key.min(SHOW - 1));
    let to = (from + want.len().min(SHOW)).max(i + 1).min(file.len());
    let show: Vec<String> = (from..to).map(|n| format!("{}\t{}", n + 1, file[n].chars().take(200).collect::<String>())).collect();
    format!("nearest, line {}:\n{}", i + 1, show.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "fn a() {\n    one();\n    if x {\n        two();\n    } else {\n        three();\n    }\n}\n\nfn b() {\n    one();\n    four();\n}\n";

    fn done(text: &str, old: &str, new: &str) -> Result<(String, String), String> {
        assert!(!text.contains(old), "exact: {:?}", old);
        fit(text, old, new).map(|f| (format!("{}{}{}", &text[..f.at.start], f.new, &text[f.at.end..]), f.note))
    }

    #[test]
    fn gaps() {
        let (t, note) = done(TEXT, "fn a() {\n...\n}\n\n", "").unwrap();
        assert_eq!((&*t, &*note), ("fn b() {\n    one();\n    four();\n}\n", "... was lines 2-7 (6)"));
        // あいだを残す
        let (t, _) = done(TEXT, "fn b() {\n...\n}", "fn c(n: u8) {\n...\n    five();\n}").unwrap();
        assert!(t.ends_with("fn c(n: u8) {\n    one();\n    four();\n    five();\n}\n"), "{}", t);
        // 字下げのちがう ... は、Python のもの
        let (t, _) = done("def f():\n    a\n    b\n", "def f():\n...\n    b", "def f():\n    ...").unwrap();
        assert_eq!(t, "def f():\n    ...\n");
        // 終わりは、はじめに出てくるもの。行のとちゅうでもよいが、語の途中では切らない
        let (t, _) = done(TEXT, "    if x {\n...\n    }", "    if y {\n    }").unwrap();
        assert!(t.contains("    if y {\n    } else {\n        three();"), "{}", t);
        let (t, _) = done("a\nb\ncc\nc\n", "a\n...\nc", "x").unwrap();
        assert_eq!(t, "x\n");
        assert!(done(TEXT, "    one();\n...\n}", "").unwrap_err().contains("more than once: lines 2, 11"));
        assert!(done(TEXT, "fn a() {\n...\n    one();\n...\n}", "fn a() {\n...\n}").is_err());
        assert!(done(TEXT, "...\nfn b() {", "").is_err());
        // あいだがない
        assert_eq!(done("a\nb\n", "a\n...\nb", "c").unwrap(), ("c\n".into(), "... was nothing".into()));
    }

    #[test]
    fn indents() {
        // どの行も 4 つ浅い
        let (t, note) = done(TEXT, "if x {\n    two();\n} else {", "if y {\n    if z {\n        two();\n    }\n\n} else {").unwrap();
        assert!(t.contains("    if y {\n        if z {\n            two();\n        }\n\n    } else {\n        three();"), "{}", t);
        assert_eq!(note, "indented by +4, as in the file");
        // 1 行目は行の途中から
        let (t, _) = done("    {\n        f(3);\n        g(1, 2);\n    }\n", "f(3);\n    g(1", "f(2);\n    h();\n    g(0").unwrap();
        assert_eq!(t, "    {\n        f(2);\n        h();\n        g(0, 2);\n    }\n");
        // 深すぎる
        let (t, _) = done("a:\n  b\n  c\n", "      b\n      c\n", "      d\n        e\n").unwrap();
        assert_eq!(t, "a:\n  d\n    e\n");
        assert!(done("a:\n  b\n  c\n", "      b\n      c\n", "  d\n").unwrap_err().contains("4 columns less"));
        // タブ
        let (t, note) = done("f() {\n\tif a {\n\t\tb\n\t}\n}\n", "    if a {\n        b\n    }", "    if c {\n        b\n        d\n    }").unwrap();
        assert_eq!((&*t, &*note), ("f() {\n\tif c {\n\t\tb\n\t\td\n\t}\n}\n", "indented with tabs, as in the file"));
        let (t, _) = done("  a\n    b\n", "\ta\n\t\tb\n", "\ta\n\t\tc\n").unwrap();
        assert_eq!(t, "  a\n    c\n");
        // ずれがそろっていなければ、別のもの
        assert!(done("a\n    b\n", "a\n  b\n", "c\n").is_err());
        assert!(done(TEXT, "      one();", "").unwrap_err().contains("more than once"));
        // 行の終わりの空白
        assert_eq!(done("a  \nb\n", "a\nb", "c\nd").unwrap(), ("c\nd\n".into(), "spaces at the end of a line differ".into()));
        // ... と、字下げのちがい
        let (t, _) = done("m {\n    f {\n        a\n        b\n    }\n    g\n}\n", "f {\n...\n}\n", "f {}\n").unwrap();
        assert_eq!(t, "m {\n    f {}\n    g\n}\n");
    }

    #[test]
    fn nearest() {
        let e = fit(TEXT, "    one();\n    fourr();\n", "").unwrap_err();
        assert_eq!(e, "nearest, line 12:\n11\t    one();\n12\t    four();");
        assert_eq!(fit(TEXT, "nothing like this at all", ""), Err(String::new()));
        assert_eq!(fit("", "a", ""), Err(String::new()));
        // いちばん長い行がなくても、つぎの行から
        assert!(fit(TEXT, "    four();\n...\nnothing_like_this();", "").unwrap_err().starts_with("nearest, line 12:\n12\t    four();"));
        assert!(fit("x\n日本語の行 3\n", "日本語の行 4", "").unwrap_err().contains("2\t日本語の行 3"));
    }

    /// 見つかったところは、old と空白のほかは同じ
    #[test]
    fn only_spaces_differ() {
        let squeeze = |t: &str| t.split_whitespace().collect::<String>();
        let mut n = 0;
        let lines: Vec<&str> = TEXT.split('\n').collect();
        for a in 0..lines.len() {
            for b in a + 1..lines.len() {
                for pad in ["  ", "\t"] {
                    let old: String = lines[a..b].iter().map(|l| format!("{}{}\n", pad, l)).collect();
                    if let Ok(f) = fit(TEXT, &old, &format!("{}new\n", pad)) {
                        assert_eq!(f.new, "new\n");
                        assert_eq!(squeeze(&TEXT[f.at.clone()]), squeeze(&old));
                        n += 1;
                    }
                    if let Ok(f) = fit(TEXT, &old, &old) {
                        assert_eq!(squeeze(&f.new), squeeze(&old));
                    }
                }
            }
        }
        assert!(n > 100, "{}", n);
    }
}
