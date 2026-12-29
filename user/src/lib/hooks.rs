// パッケージの hook (pacman の alpm-hooks(5))。Arch のパッケージは、画像の種類、設定、字、アイコンの一覧を、入れおわったあとに
// 作りなおす手順をここに置く。動かさないと、GTK のプログラムがファイルを選ぶ窓を出したところで落ちる
// (gschemas.compiled と mime.cache がない)。aios のパッケージは持たない
//
// ap は 1 回の変化 (入れた・上げた・外したパッケージとファイル) を note でためて、終わりに after で 1 度だけ動かす。
// 外すときの PreTransaction (一覧を消すもの) は、hook ごと消える前に before_remove で。
//   読むところ: DIRS。名前の順。同じ名前はあとのものが勝つ (/dev/null へのリンクで止められる)
//   Exec のプログラムがなければ、だまってとばす (systemd の hook。aios の init はユニットを ap が読みなおさせる)

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Mutex;

const DIRS: [&str; 2] = ["/usr/share/libalpm/hooks", "/etc/pacman.d/hooks"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Op {
    Install,
    Upgrade,
    Remove,
}

#[derive(Clone, Debug, Default)]
struct Trigger {
    ops: Vec<Op>,
    package: bool,
    targets: Vec<String>,
}

#[derive(Clone, Debug, Default)]
struct Hook {
    triggers: Vec<Trigger>,
    pre: bool,
    exec: Vec<String>,
    depends: Vec<String>,
    description: String,
    needs_targets: bool,
}

/// この回に変わったもの。同じファイルが、あるパッケージから消えて、ほかのものに入れば、上げたもの (libalpm と同じ)
#[derive(Default)]
struct Changes {
    packages: BTreeSet<(Op, String)>,
    added: BTreeSet<String>,
    gone: BTreeSet<String>,
}

static CHANGES: Mutex<Option<Changes>> = Mutex::new(None);

/// name を new のファイルのものにした (old は前の版のファイル。はじめてなら None、外したなら new が None)
pub fn note(name: &str, old: Option<&[String]>, new: Option<&[String]>) {
    let mut c = CHANGES.lock().unwrap();
    c.get_or_insert_default().note(name, old, new);
}

impl Changes {
    fn note(&mut self, name: &str, old: Option<&[String]>, new: Option<&[String]>) {
        let op = match (old, new) {
            (_, None) => Op::Remove,
            (None, _) => Op::Install,
            _ => Op::Upgrade,
        };
        self.packages.insert((op, name.into()));
        self.gone.extend(old.unwrap_or_default().iter().cloned());
        self.added.extend(new.unwrap_or_default().iter().cloned());
    }

    /// t に合うもの (パッケージの名前か、/ のないファイルの道)
    fn matching<'a>(&'a self, t: &'a Trigger) -> impl Iterator<Item = &'a String> {
        let files = self.added.union(&self.gone).filter(|_| !t.package).map(|f| {
            let op = match (self.added.contains(f), self.gone.contains(f)) {
                (true, true) => Op::Upgrade,
                (true, false) => Op::Install,
                _ => Op::Remove,
            };
            (op, f)
        });
        let packages = self.packages.iter().filter(|_| t.package).map(|(op, n)| (*op, n));
        files.chain(packages).filter(|(op, n)| t.ops.contains(op) && chosen(&t.targets, n)).map(|(_, n)| n)
    }
}

/// fnmatch (* と ?。/ も入る)。pat のあとが / なら、その下のものも合う (FNM_LEADING_DIR)
fn fnmatch(pat: &[u8], s: &[u8]) -> bool {
    match pat {
        [] => s.is_empty() || s[0] == b'/',
        [b'*', rest @ ..] => (0..=s.len()).any(|i| fnmatch(rest, &s[i..])),
        [p, rest @ ..] => s.split_first().is_some_and(|(c, s)| (*p == b'?' || p == c) && fnmatch(rest, s)),
    }
}

/// Target の並びに合うか (あとに書いたものが勝つ。! は外す)
fn chosen(targets: &[String], name: &str) -> bool {
    let hit = |p: &str| fnmatch(p.as_bytes(), name.as_bytes());
    targets.iter().rev().find_map(|t| t.strip_prefix('!').map_or_else(|| hit(t).then_some(true), |t| hit(t).then_some(false))) == Some(true)
}

/// Exec を語に分ける (空白、'…'、"…"、\)
fn words(s: &str) -> Vec<String> {
    let (mut v, mut cur, mut quote) = (Vec::new(), None::<String>, None);
    let mut it = s.chars();
    while let Some(c) = it.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '\'' | '"') => (quote, cur) = (Some(c), Some(cur.unwrap_or_default())),
            (None, c) if c.is_whitespace() => v.extend(cur.take()),
            (None | Some('"'), '\\') => cur.get_or_insert_default().extend(it.next()),
            (_, c) => cur.get_or_insert_default().push(c),
        }
    }
    v.extend(cur);
    v
}

/// 読めないもの (Exec か Trigger がない) は None
fn parse(text: &str) -> Option<Hook> {
    let (mut h, mut action) = (Hook::default(), false);
    for l in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (k, v) = l.split_once('=').map_or((l, ""), |(k, v)| (k.trim(), v.trim()));
        match (k, action) {
            ("[Trigger]", _) => (action, _) = (false, h.triggers.push(Trigger::default())),
            ("[Action]", _) => action = true,
            ("Operation", false) => h.triggers.last_mut()?.ops.push(match v {
                "Install" => Op::Install,
                "Upgrade" => Op::Upgrade,
                "Remove" => Op::Remove,
                _ => return None,
            }),
            ("Type", false) => h.triggers.last_mut()?.package = v == "Package",
            ("Target", false) => h.triggers.last_mut()?.targets.push(v.into()),
            ("When", true) => h.pre = v == "PreTransaction",
            ("Exec", true) => h.exec = words(v),
            ("Depends", true) => h.depends.push(v.into()),
            ("Description", true) => h.description = v.into(),
            ("NeedsTargets", true) => h.needs_targets = true,
            _ => {}
        }
    }
    (!h.exec.is_empty() && !h.triggers.is_empty()).then_some(h)
}

fn all() -> BTreeMap<String, Hook> {
    let mut v = BTreeMap::new();
    for e in DIRS.iter().filter_map(|d| fs::read_dir(d).ok()).flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".hook") {
            continue;
        }
        match fs::read_to_string(e.path()).ok().and_then(|t| parse(&t)) {
            Some(h) => v.insert(name, h),
            None => v.remove(&name),
        };
    }
    v
}

fn run(c: &Changes, pre: bool, have: &dyn Fn(&str) -> bool) {
    for (name, h) in all().iter().filter(|(_, h)| h.pre == pre) {
        let hit: BTreeSet<&String> = h.triggers.iter().flat_map(|t| c.matching(t)).collect();
        if hit.is_empty() || fs::metadata(&h.exec[0]).is_err() || !h.depends.iter().all(|d| have(d)) {
            continue;
        }
        println!(":: {}", if h.description.is_empty() { name } else { &h.description });
        // 入力はいつも pipe で (なにも渡さないなら、すぐ閉じる): chroot には /dev/null がないことがある
        let done = Command::new(&h.exec[0]).args(&h.exec[1..]).current_dir("/").env("AIPKG_LOCKED", "1").stdin(Stdio::piped()).spawn().and_then(|mut p| {
            if let Some(mut i) = p.stdin.take().filter(|_| h.needs_targets) {
                // 読まずに終わるものもある
                let _ = i.write_all(hit.iter().flat_map(|t| [t.as_str(), "\n"]).collect::<String>().as_bytes());
            }
            p.wait()
        });
        if !done.is_ok_and(|s| s.success()) {
            println!("warning: the hook {} failed", name);
        }
    }
}

/// name (files) を外す前に
pub fn before_remove(name: &str, files: &[String], have: &dyn Fn(&str) -> bool) {
    let mut c = Changes::default();
    c.note(name, Some(files), None);
    run(&c, true, have);
}

/// この回の終わりに (何も変わっていなければ、何もしない)
pub fn after(have: impl FnOnce() -> Box<dyn Fn(&str) -> bool>) {
    let c = CHANGES.lock().unwrap().take();
    if let Some(c) = c {
        run(&c, false, &*have());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn targets() {
        let icons = v("usr/share/icons/*/ !usr/share/icons/*/?*");
        assert!(chosen(&icons, "usr/share/icons/Adwaita/"));
        assert!(!chosen(&icons, "usr/share/icons/Adwaita/symbolic/"));
        assert!(!chosen(&icons, "usr/share/icons/"));
        assert!(chosen(&v("usr/share/mime/packages/*.xml"), "usr/share/mime/packages/a.b.xml"));
        assert!(!chosen(&v("usr/share/mime/packages/*.xml"), "usr/share/mime/packages/a.xmlx"));
        assert!(chosen(&v("etc/ld.so.conf"), "etc/ld.so.conf") && !chosen(&v("etc/ld.so.conf"), "etc/ld.so.conf.d/"));
        assert!(chosen(&v("usr/lib/modules"), "usr/lib/modules/7/x.ko"));
        assert!(chosen(&v("!a* ab"), "ab") && !chosen(&v("ab !a*"), "ab"));
    }

    #[test]
    fn exec_words() {
        assert_eq!(words("/usr/bin/fc-cache  -s"), ["/usr/bin/fc-cache", "-s"]);
        assert_eq!(words(r#"/bin/sh -c 'rm "$1"; echo' '' "a \" b" c\ d"#), ["/bin/sh", "-c", r#"rm "$1"; echo"#, "", r#"a " b"#, "c d"]);
    }

    #[test]
    fn what_changed() {
        let h = parse("[Trigger]\nType = Path\nOperation = Install\nOperation = Remove\nTarget = lib/*.so\n[Trigger]\nType=Package\nOperation = Upgrade\nTarget = gtk3\n# x\n[Action]\nWhen = PostTransaction\nExec = /bin/true\nNeedsTargets\n").unwrap();
        assert!(h.needs_targets && !h.pre);
        let hit = |c: &Changes| h.triggers.iter().flat_map(|t| c.matching(t)).cloned().collect::<Vec<_>>().join(" ");
        let mut c = Changes::default();
        c.note("a", None, Some(&v("lib/ lib/a.so")));
        assert_eq!(hit(&c), "lib/a.so");
        // 2 つのパッケージのあいだで動いたファイルは、上げたもの
        c.note("b", Some(&v("lib/a.so lib/b.so")), Some(&v("lib/")));
        c.note("gtk3", Some(&[]), Some(&[]));
        assert_eq!(hit(&c), "lib/b.so gtk3");
        assert!(parse("[Action]\nExec = /bin/true\n").is_none() && parse("[Trigger]\nTarget = a\n").is_none() && parse("").is_none());
    }
}
