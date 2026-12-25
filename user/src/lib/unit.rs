#![allow(dead_code)] // init / systemctl / journalctl で使うものがそれぞれ違う
// systemd のユニットファイル (.service) を読む
use std::collections::BTreeMap;
use std::fs;

pub const UNIT_DIRS: [&str; 2] = ["/usr/lib/systemd/system", "/etc/systemd/system"];
pub const WANTS_DIR: &str = "/etc/systemd/system/multi-user.target.wants";
/// systemctl と init の口 (AF_UNIX のストリーム)。頼みは "命令 ユニット" の 1 行、返事は終了コードの 1 行と本文。頼んだ人は
/// SO_PEERCRED で見る
pub const CTL: &str = "/run/aiinit.sock";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Restart {
    No,
    Always,
    OnFailure,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Type {
    Simple,
    Oneshot,
}

#[derive(Clone, Debug)]
pub struct Unit {
    pub name: String,
    pub path: String,
    pub description: String,
    pub after: Vec<String>,
    /// Before=: 相手の After= に足す (load_all)。sysinit.target なら、起動でほかのものより先に起こして終わるのを待つ
    /// (systemd では、ふつうのサービスはみな sysinit.target のあと: AppArmor のプロファイルを読むものなど)
    pub before: Vec<String>,
    pub wants: Vec<String>,
    pub typ: Type,
    pub exec_start: Vec<String>,
    /// ExecStart の先頭の '-': 失敗しても failed にしない
    pub ignore_failure: bool,
    pub restart: Restart,
    pub restart_sec: f64,
    /// TimeoutStopSec= (か TimeoutSec=): SIGTERM のあと、これだけ待って終わらなければ SIGKILL (既定は systemd と同じ 90 秒)
    pub stop_sec: f64,
    /// TimeoutStartSec= (か TimeoutSec=): oneshot がこれだけたっても終わらなければ止める (書いてなければ、止めはしない)
    pub start_sec: Option<f64>,
    /// RestartPreventExitStatus: この終わりの番号では起きなおさない
    pub restart_prevent: Vec<i32>,
    pub env: Vec<(String, String)>,
    pub workdir: Option<String>,
    pub tty: bool,
    pub wanted_by: Vec<String>,
    /// User= / Group=: このユーザー (とグループ) で動かす
    pub user: Option<String>,
    pub group: Option<String>,
    /// ConditionPathExists=: なければ起動しないで飛ばす ("!" で始まれば、あれば飛ばす。"|" で始まるものは、どれか 1 つで
    /// よい)。ConditionPathExistsGlob= (glob) は true。見るのは unmet
    pub conds: Vec<(String, bool)>,
    /// ExecReload= (systemctl reload が動かす)
    pub reload: Vec<Vec<String>>,
    /// systemctl mask: /dev/null へのリンク。起動できない
    pub masked: bool,
}

/// systemd と同じように空白で区切る (クォートは外す)
pub fn split_words(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut quote = None;
    let mut has = false;
    for c in s.chars() {
        match (quote, c) {
            (None, '"' | '\'') => {
                quote = Some(c);
                has = true;
            }
            (Some(q), _) if q == c => quote = None,
            (None, ' ' | '\t') => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            _ => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

/// systemd の時間の書きかた (5、500ms、1min 30s、infinity)。読めなければ None
fn parse_secs(v: &str) -> Option<f64> {
    let mut v = v.trim();
    if v == "infinity" {
        return Some(f64::INFINITY);
    }
    let mut sum = 0.0;
    loop {
        let n = v.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(v.len());
        let x: f64 = v[..n].parse().ok()?;
        v = v[n..].trim_start();
        let n = v.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(v.len());
        sum += x * match &v[..n] {
            "us" | "usec" => 1e-6,
            "ms" | "msec" => 1e-3,
            "" | "s" | "sec" | "second" | "seconds" => 1.0,
            "m" | "min" | "minute" | "minutes" => 60.0,
            "h" | "hr" | "hour" | "hours" => 3600.0,
            "d" | "day" | "days" => 86400.0,
            _ => return None,
        };
        v = v[n..].trim_start();
        if v.is_empty() {
            return Some(sum);
        }
    }
}

pub fn parse(name: &str, path: &str, text: &str) -> Unit {
    let mut kv: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut section = String::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            section = line.trim_matches(['[', ']']).to_string();
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            kv.entry(format!("{}.{}", section, k.trim())).or_default().push(v.trim().to_string());
        }
    }
    let one = |k: &str| kv.get(k).and_then(|v| v.last()).cloned().unwrap_or_default();
    let many = |k: &str| kv.get(k).map(|v| v.iter().flat_map(|s| s.split_whitespace().map(String::from)).collect()).unwrap_or_default();
    let mut exec = one("Service.ExecStart");
    let ignore_failure = exec.starts_with('-');
    if ignore_failure {
        exec.remove(0);
    }
    let env = kv
        .get("Service.Environment")
        .map(|v| {
            v.iter()
                .flat_map(|s| split_words(s))
                .filter_map(|w| w.split_once('=').map(|(a, b)| (a.to_string(), b.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let secs = |k: &str| kv.get(&format!("Service.{}", k)).and_then(|v| parse_secs(v.last()?));
    let mut wants: Vec<String> = many("Unit.Wants");
    wants.extend(many("Unit.Requires"));
    Unit {
        name: name.to_string(),
        path: path.to_string(),
        description: one("Unit.Description"),
        after: many("Unit.After"),
        before: many("Unit.Before"),
        wants,
        typ: if one("Service.Type") == "oneshot" { Type::Oneshot } else { Type::Simple },
        exec_start: split_words(&exec),
        ignore_failure,
        restart: match one("Service.Restart").as_str() {
            "always" => Restart::Always,
            "on-failure" => Restart::OnFailure,
            _ => Restart::No,
        },
        restart_sec: secs("RestartSec").unwrap_or(0.1),
        stop_sec: secs("TimeoutStopSec").or(secs("TimeoutSec")).unwrap_or(90.0),
        start_sec: secs("TimeoutStartSec").or(secs("TimeoutSec")),
        restart_prevent: many("Service.RestartPreventExitStatus").iter().filter_map(|c| c.parse().ok()).collect(),
        env,
        workdir: kv.get("Service.WorkingDirectory").and_then(|v| v.last().cloned()),
        tty: matches!(one("Service.StandardInput").as_str(), "tty" | "tty-force"),
        wanted_by: many("Install.WantedBy"),
        user: Some(one("Service.User")).filter(|v| !v.is_empty()),
        group: Some(one("Service.Group")).filter(|v| !v.is_empty()),
        conds: [("Unit.ConditionPathExists", false), ("Unit.ConditionPathExistsGlob", true)]
            .into_iter()
            .flat_map(|(k, glob)| kv.get(k).cloned().unwrap_or_default().into_iter().map(move |v| (v, glob)))
            .filter(|(v, _)| !v.is_empty())
            .collect(),
        reload: kv.get("Service.ExecReload").into_iter().flatten().map(|v| split_words(v.trim_start_matches(['-', '+', '!', '@']))).filter(|v| !v.is_empty()).collect(),
        masked: fs::read_link(path).is_ok_and(|p| p == std::path::Path::new("/dev/null")),
    }
}

/// 名前 (.service は省略可) から
pub fn full_name(name: &str) -> String {
    if name.contains('.') { name.to_string() } else { format!("{}.service", name) }
}

/// NAME.service.d/*.conf の道 (名前の順。同じ名前なら /etc のもの)
pub fn drop_ins(name: &str) -> Vec<String> {
    let mut drops: BTreeMap<String, String> = BTreeMap::new();
    for dir in UNIT_DIRS {
        for e in fs::read_dir(format!("{}/{}.d", dir, name)).into_iter().flatten().flatten() {
            let f = e.file_name().to_string_lossy().to_string();
            if f.ends_with(".conf") {
                drops.insert(f, e.path().to_string_lossy().to_string());
            }
        }
    }
    drops.into_values().collect()
}

/// ユニットをすべて読む (/etc が /usr/lib より優先)。
/// NAME.service.d/*.conf (drop-in) があれば、うしろに足して読む (同じ項目はあとのものが勝つ。
/// ExecStart= のように、空にしてから書きなおすのも systemd と同じ)
pub fn load_all() -> BTreeMap<String, Unit> {
    let mut texts: BTreeMap<String, (String, String)> = BTreeMap::new();
    for dir in UNIT_DIRS {
        let Ok(rd) = fs::read_dir(dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !name.ends_with(".service") {
                continue;
            }
            let path = format!("{}/{}", dir, name);
            if let Ok(text) = fs::read_to_string(&path) {
                texts.insert(name, (path, text));
            }
        }
    }
    let mut out = BTreeMap::new();
    for (name, (path, mut text)) in texts {
        for p in drop_ins(&name) {
            if let Ok(t) = fs::read_to_string(&p) {
                text.push('\n');
                text.push_str(&t);
            }
        }
        out.insert(name.clone(), parse(&name, &path, &text));
    }
    // A の Before=B は B の After=A
    let pairs: Vec<(String, String)> = out.values().flat_map(|u| u.before.iter().map(move |b| (b.clone(), u.name.clone()))).collect();
    for (b, a) in pairs {
        if let Some(u) = out.get_mut(&b).filter(|u| !u.after.contains(&a)) {
            u.after.push(a);
        }
    }
    out
}

/// 起動でほかのものより先に起こすか (Before=sysinit.target)
pub fn early(u: &Unit) -> bool {
    u.before.iter().any(|b| b == "sysinit.target")
}

/// multi-user.target.wants にあるもの
pub fn enabled() -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(WANTS_DIR)
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// 条件 (ConditionPathExists= と、true なら ConditionPathExistsGlob=) のうち、合わないもの (なければ None)。systemd と
/// 同じく、"|" で始まるものは、その中のどれか 1 つが合えばよく (合わなければ、はじめのものを返す)、ほかはみな
/// 合わなければならない。"!" は「なければ」("|!PATH" も)
pub fn unmet(conds: &[(String, bool)], exists: impl Fn(&str, bool) -> bool) -> Option<&str> {
    let met = |p: &str, glob: bool| match p.strip_prefix('!') {
        Some(q) => !exists(q, glob),
        None => exists(p, glob),
    };
    let (any, all): (Vec<_>, Vec<_>) = conds.iter().partition(|(p, _)| p.starts_with('|'));
    if let Some((p, _)) = all.into_iter().find(|(p, g)| !met(p, *g)) {
        return Some(p);
    }
    if any.iter().any(|(p, g)| met(&p[1..], *g)) { None } else { any.first().map(|(p, _)| p.as_str()) }
}

/// path があるか。glob なら、合うものが 1 つでもあるか
pub fn exists(path: &str, glob: bool) -> bool {
    if !glob {
        return fs::metadata(path).is_ok();
    }
    let Ok(pat) = std::ffi::CString::new(path) else { return false };
    let mut g: libc::glob_t = unsafe { std::mem::zeroed() };
    let found = unsafe { libc::glob(pat.as_ptr(), 0, None, &mut g) } == 0 && g.gl_pathc > 0;
    unsafe { libc::globfree(&mut g) };
    found
}

/// UNIX 秒を "2026-09-30 10:00:00 UTC" に
pub fn fmt_time(secs: u64) -> String {
    aikit_date::rfc3339(secs).replace('T', " ").replace('Z', " UTC")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions() {
        let at = |ps: &[&str]| {
            let v: Vec<_> = ps.iter().map(|p| (p.to_string(), p.ends_with('*'))).collect();
            unmet(&v, |p, glob| if glob { p == "/g*" } else { p == "/a" || p == "/b" }).map(String::from)
        };
        assert_eq!(at(&[]), None);
        assert_eq!(at(&["/a", "/b", "!/x"]), None);
        assert_eq!(at(&["/a", "/x"]).as_deref(), Some("/x"));
        assert_eq!(at(&["!/a"]).as_deref(), Some("!/a"));
        assert_eq!(at(&["|/x", "|/b"]), None);
        assert_eq!(at(&["|/x", "|!/y"]), None);
        assert_eq!(at(&["|/x", "|/y"]).as_deref(), Some("|/x"));
        assert_eq!(at(&["|/a", "/x"]).as_deref(), Some("/x"));
        assert_eq!(at(&["|/x", "|/g*"]), None);
        assert_eq!(at(&["|/x", "|/h*"]).as_deref(), Some("|/x"));
        assert_eq!(at(&["!/g*"]).as_deref(), Some("!/g*"));
    }

    #[test]
    fn times() {
        for (t, want) in [("5", Some(5.0)), ("500ms", Some(0.5)), ("1min 30s", Some(90.0)), ("2h", Some(7200.0)), ("infinity", Some(f64::INFINITY)), ("-1", None), ("nan", None), ("", None), ("3 x", None), ("1.5s", Some(1.5))] {
            assert_eq!(parse_secs(t), want, "{}", t);
        }
        let u = parse("a.service", "", "[Service]\nTimeoutSec=3\nTimeoutStartSec=1min\nRestartSec=oops\n");
        assert_eq!((u.stop_sec, u.start_sec, u.restart_sec), (3.0, Some(60.0), 0.1));
    }

    #[test]
    fn glob_conditions() {
        let u = parse("a.service", "", "[Unit]\nConditionPathExists=|/nothing\nConditionPathExistsGlob=|/de[v]/nul*\n");
        assert_eq!(u.conds.len(), 2);
        assert_eq!(unmet(&u.conds, exists), None);
        assert!(!exists("/dev/nothing*", true) && !exists("/de[v]/null", false));
    }
}
