// ap (aipkg) がしたことの記録 (/var/log/aipkg.log) と、そこから「戻す」ものをえらぶところ (doc/tools.md の「パッケージを戻す」)
//
// 1 行に 1 つのパッケージの変化 (JSON): t (時刻)、run (ap の 1 回ごとの番号)、by (だれが)、cmd、pkg、from と to (前とあとの版。
// ないのは null)。戻せるように、前の版のパッケージのファイル (/var/cache/aipkg の中の名前) と sha256、外したものは reason
// (0 自分で入れた、1 依存で)。undo は、その回を戻した回のもの (ap undo)。1 つ入れおわるごとに書くので、途中で止まっても
// そこまでが残る。書くのは aipkg だけ。aios get log.pkg も読む

use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const LOG: &str = "/var/log/aipkg.log";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Change {
    pub pkg: String,
    pub from: Option<String>,
    pub to: Option<String>,
    /// from のパッケージのファイル (置き場の中の名前) と、その sha256
    pub file: Option<(String, String)>,
    /// from が依存で入ったもの (1) か、自分で入れたもの (0) か
    pub reason: String,
}

#[derive(Clone, Debug, Default)]
pub struct Run {
    pub n: u64,
    pub t: u64,
    pub by: String,
    pub cmd: String,
    pub undo: Option<u64>,
    pub changes: Vec<Change>,
}

impl Run {
    /// 1 つの変化の 1 行
    pub fn line(&self, c: &Change) -> String {
        let mut v = json!({ "t": self.t, "run": self.n, "by": self.by, "cmd": self.cmd, "pkg": c.pkg, "from": c.from, "to": c.to });
        if let Some(u) = self.undo {
            v["undo"] = json!(u);
        }
        if let Some((file, sha)) = &c.file {
            v["file"] = json!(file);
            v["sha256"] = json!(sha);
        }
        if c.from.is_some() {
            v["reason"] = json!(c.reason);
        }
        v.to_string()
    }

    /// パッケージごとに、この回の前とあと (1 回のうちに 2 度変わったものは 1 つに)。順ははじめに変わった順
    pub fn net(&self) -> Vec<Change> {
        let mut out: Vec<Change> = vec![];
        for c in &self.changes {
            match out.iter_mut().find(|o| o.pkg == c.pkg) {
                Some(o) => o.to = c.to.clone(),
                None => out.push(c.clone()),
            }
        }
        out.retain(|c| c.from.is_some() || c.to.is_some());
        out
    }

    #[allow(dead_code)] // aipkg では使わない
    pub fn json(&self) -> Value {
        let changes: Vec<Value> = self.net().iter().map(|c| json!({ "pkg": c.pkg, "from": c.from, "to": c.to })).collect();
        json!({ "run": self.n, "t": self.t, "by": self.by, "cmd": self.cmd, "undo": self.undo, "changes": changes })
    }
}

/// 記録を回ごとに (古い順)。読めない行 (書きかけで電源が切れた終わりの行) はとばす
pub fn parse(text: &str) -> Vec<Run> {
    let mut runs: Vec<Run> = vec![];
    for v in text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
        let s = |k: &str| v[k].as_str().map(String::from);
        let (Some(n), Some(pkg)) = (v["run"].as_u64(), s("pkg")) else { continue };
        if runs.last().is_none_or(|r| r.n != n) {
            runs.push(Run { n, t: v["t"].as_u64().unwrap_or(0), by: s("by").unwrap_or_default(), cmd: s("cmd").unwrap_or_default(), undo: v["undo"].as_u64(), changes: vec![] });
        }
        let c = Change { pkg, from: s("from"), to: s("to"), file: s("file").zip(s("sha256")), reason: s("reason").unwrap_or_else(|| "0".into()) };
        runs.last_mut().unwrap().changes.push(c);
    }
    runs
}

pub fn read() -> Vec<Run> {
    parse(&std::fs::read(LOG).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default())
}

/// 回ごとの、いま戻してあるパッケージ。戻したのをまた戻した (やりなおした) ら、もとの回のものは戻していないことになる
pub fn undone(runs: &[Run]) -> BTreeMap<u64, BTreeSet<String>> {
    let mut out: BTreeMap<u64, BTreeSet<String>> = BTreeMap::new();
    for r in runs {
        let Some(n) = r.undo else { continue };
        let pkgs: Vec<String> = r.changes.iter().map(|c| c.pkg.clone()).collect();
        out.entry(n).or_default().extend(pkgs.iter().cloned());
        // n も「戻した回」なら、n が戻した先のものが、またもとどおりに
        let mut at = n;
        let mut back = false;
        while let Some(m) = runs.iter().find(|r| r.n == at).and_then(|r| r.undo).filter(|m| *m < at) {
            let e = out.entry(m).or_default();
            for p in &pkgs {
                if back { e.insert(p.clone()) } else { e.remove(p) };
            }
            (at, back) = (m, !back);
        }
    }
    out
}

/// 番号なしの ap undo が戻す回: まだ戻していない (戻した回でもない) もののうち、いちばん新しく、いまもその結果のままのもの。
/// have は入っているものの版。くり返すと 1 回ずつ前へ行く
pub fn latest<'a>(runs: &'a [Run], have: &dyn Fn(&str) -> Option<String>) -> Option<&'a Run> {
    let done = undone(runs);
    runs.iter().rev().filter(|r| r.undo.is_none()).find(|r| {
        r.net().iter().any(|c| c.from != c.to && have(&c.pkg) == c.to && !done.get(&r.n).is_some_and(|d| d.contains(&c.pkg)))
    })
}

/// 回 r を戻すのに、することのあるもの。only があれば、その名前だけ
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub todo: Vec<Change>,
    /// もう前の版になっているもの
    pub back: Vec<String>,
    /// 同じ版を入れなおしただけのもの (前のファイルはもうない)
    pub same: Vec<String>,
    /// この回のあとで、また変わったもの (名前、いまの版、変えた回)
    pub moved: Vec<(String, Option<String>, Option<u64>)>,
}

pub fn plan(runs: &[Run], r: &Run, only: &[String], have: &dyn Fn(&str) -> Option<String>) -> Plan {
    let mut p = Plan::default();
    for c in r.net().into_iter().filter(|c| only.is_empty() || only.contains(&c.pkg)) {
        let now = have(&c.pkg);
        if c.from == c.to {
            p.same.push(c.pkg);
        } else if now == c.from {
            p.back.push(c.pkg);
        } else if now == c.to {
            p.todo.push(c);
        } else {
            let by = runs.iter().rev().find(|x| x.n > r.n && x.changes.iter().any(|y| y.pkg == c.pkg)).map(|x| x.n);
            p.moved.push((c.pkg, now, by));
        }
    }
    p
}

/// 時刻を、その土地の時計で (分まで)
pub fn time(t: u64) -> String {
    let mut s = time_s(t);
    s.truncate(s.len() - 3);
    s
}

/// 秒まで
#[allow(dead_code)] // aipkg では使わない
pub fn time_s(t: u64) -> String {
    let (t, mut tm) = (t as _, unsafe { std::mem::zeroed::<libc::tm>() });
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(n: u64, undo: Option<u64>, changes: &[(&str, &str, &str)]) -> Run {
        let v = |s: &str| (!s.is_empty()).then(|| s.to_string());
        let changes = changes.iter().map(|(p, a, b)| Change { pkg: p.to_string(), from: v(a), to: v(b), file: v(a).map(|a| (format!("{}-{}", p, a), "00".into())), reason: "0".into() }).collect();
        Run { n, t: 5, by: "ai".into(), cmd: "ap -Syu".into(), undo, changes }
    }

    /// 記録のとおりに変えたあとの版
    fn state(runs: &[Run]) -> impl Fn(&str) -> Option<String> {
        let mut m = BTreeMap::new();
        for c in runs.iter().flat_map(|r| &r.changes) {
            m.insert(c.pkg.clone(), c.to.clone());
        }
        move |p| m.get(p).cloned().flatten()
    }

    #[test]
    fn lines_and_back() {
        let r = run(3, Some(2), &[("a", "1", "2"), ("b", "", "1"), ("c", "4", "")]);
        let text: String = r.changes.iter().map(|c| r.line(c) + "\n").collect();
        // 終わりの、書きかけの行はとばす
        let back = parse(&(text + "{\"t\":5,\"run\":3,\"pk"));
        assert_eq!(back.len(), 1);
        assert_eq!((back[0].n, back[0].undo, back[0].by.as_str(), back[0].cmd.as_str()), (3, Some(2), "ai", "ap -Syu"));
        assert_eq!(back[0].changes, r.changes);
    }

    #[test]
    fn one_change_for_each_package() {
        let r = run(1, None, &[("a", "1", "2"), ("x", "", "1"), ("a", "2", "3"), ("x", "1", "")]);
        let n = r.net();
        assert_eq!(n.len(), 1);
        assert_eq!((n[0].from.as_deref(), n[0].to.as_deref()), (Some("1"), Some("3")));
        assert_eq!(n[0].file.as_ref().unwrap().0, "a-1");
    }

    #[test]
    fn goes_back_one_run_at_a_time() {
        let mut runs = vec![run(1, None, &[("a", "1", "2")]), run(2, None, &[("a", "2", "")]), run(3, None, &[("a", "", "2"), ("b", "", "1")])];
        let next = |runs: &[Run]| latest(runs, &state(runs)).map(|r| r.n);
        assert_eq!(next(&runs), Some(3));
        runs.push(run(4, Some(3), &[("a", "2", ""), ("b", "1", "")]));
        assert_eq!(next(&runs), Some(2));
        runs.push(run(5, Some(2), &[("a", "", "2")]));
        assert_eq!(next(&runs), Some(1));
        runs.push(run(6, Some(1), &[("a", "2", "1")]));
        assert_eq!(next(&runs), None);
        // やりなおし (戻した回を戻す) のあとは、もとの回がまた戻せる
        runs.push(run(7, Some(6), &[("a", "1", "2")]));
        assert_eq!(next(&runs), Some(1));
        // それをもう 1 度 (戻したのをやりなおしたのを戻す)
        runs.push(run(8, Some(7), &[("a", "2", "1")]));
        assert_eq!(next(&runs), None);
    }

    #[test]
    fn part_of_a_run() {
        let mut runs = vec![run(1, None, &[("a", "1", "2"), ("b", "1", "2")])];
        runs.push(run(2, Some(1), &[("a", "2", "1")]));
        // のこりの b
        assert_eq!(latest(&runs, &state(&runs)).map(|r| r.n), Some(1));
        let p = plan(&runs, &runs[0], &[], &state(&runs));
        assert_eq!((p.todo.len(), p.todo[0].pkg.as_str(), p.back), (1, "b", vec!["a".to_string()]));
        assert!(plan(&runs, &runs[0], &["a".into()], &state(&runs)).todo.is_empty());
    }

    #[test]
    fn changed_again_later() {
        let runs = vec![run(1, None, &[("a", "1", "2"), ("c", "1", "1")]), run(2, None, &[("a", "2", "3")])];
        let p = plan(&runs, &runs[0], &[], &state(&runs));
        assert_eq!(p.moved, [("a".to_string(), Some("3".to_string()), Some(2))]);
        assert_eq!((p.todo.len(), p.same), (0, vec!["c".to_string()]));
    }
}
