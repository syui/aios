// aish-pkg deps / pkg_deps: 自分のツール (aios のとなりのディレクトリのリポジトリ) の crate と npm のもの
//   deps [REPO...]           見るだけ: 上げられるもの、あぶないもの、系列のちがう新しい版、ai/kit の遅れ
//   deps --update [REPO...]  同じ系列 (semver) の中で上げて、確かめる。通らなければ、もとにもどす
//     コミットと push は呼んだ人が (files に)。書きかけのもの (コミットしていない Cargo.toml や lock) があれば、さわらない
// 決まりは ai/kit の .aikit.json の update:
//   - 出てから 3 日たっていないものは待つ (cargo の global-min-publish-age、pnpm の minimumReleaseAge)
//   - 直していないあぶないもの (RustSec) は、待たずに直った版へ
//   - 系列のちがうものは major に出すだけ。決めるのは人
// 見るのは origin が git.syui.ai のリポジトリの、git に入っている Cargo.lock と pnpm-lock.yaml。元のあるもの (upstream の
// remote があるもの。ai/lang) と、git worktree の作業コピーは、名前を書いたときだけ
use crate::vuln;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// ai/kit の中の、crate のあるところ (決まりだけが変わったコミットでは、rev は上げない)
const KIT: [&str; 4] = ["common", "linux", "mac", "win"];
const AGE: &str = "registry.global-min-publish-age=\"3 days\"";
const NO_AGE: &str = "registry.global-min-publish-age=\"0 days\"";
/// Mac などで、Linux だけのものを確かめるとき
const LINUX: &str = "aarch64-unknown-linux-musl";
/// 1 行に並べる名前の数
const SHOW: usize = 12;

#[derive(Default)]
pub struct Opts {
    pub names: Vec<String>,
    pub update: bool,
    /// リポジトリの並んでいるところ (なければ aios のとなり)
    pub base: Option<PathBuf>,
}

/// 1 つの lock
struct Lock {
    repo: String,
    /// リポジトリ
    top: PathBuf,
    /// lock のあるディレクトリ (リポジトリの中の道。いちばん上なら "")
    dir: String,
    /// この lock のもの (下のディレクトリの、ほかの lock のものでない Cargo.toml や package.json と、lock)
    files: Vec<String>,
    npm: bool,
}

impl Lock {
    fn path(&self) -> PathBuf {
        self.top.join(&self.dir)
    }

    fn name(&self) -> String {
        if self.dir.is_empty() { self.repo.clone() } else { format!("{}/{}", self.repo, self.dir) }
    }
}

/// lock のようす
#[derive(Debug, Default, PartialEq)]
struct State {
    /// 上げられるもの: (名前, いま, 新しい版)
    minor: Vec<(String, String, String)>,
    /// 出たばかりで待つもの
    young: Vec<(String, String, String)>,
    /// 系列のちがうもの (じかに使っているものだけ)
    major: Vec<(String, String, String)>,
    /// あぶないもの: (名前 版, 番号, 直った版)
    vulns: Vec<(String, String, String)>,
    /// 手入れの止まったものなど (RustSec の informational): (名前 版, 番号, unmaintained か unsound)
    notes: Vec<(String, String, String)>,
    /// ai/kit の古い rev
    kit: Option<String>,
    /// じかに使っている crate の名前
    direct: BTreeSet<String>,
}

/// git には、パスワードをたずねさせない (Mac の keychain の窓も出さない。GIT_TERMINAL_PROMPT だけでは出る)
fn run(dir: &Path, cmd: &str, args: &[&str]) -> Result<(bool, String, String), String> {
    let quiet = [("GIT_TERMINAL_PROMPT", "0"), ("GIT_CONFIG_COUNT", "1"), ("GIT_CONFIG_KEY_0", "credential.helper"), ("GIT_CONFIG_VALUE_0", ""), ("CI", "true")];
    let o = Command::new(cmd).args(args).current_dir(dir).envs(quiet).output().map_err(|e| format!("{}: {}", cmd, e))?;
    Ok((o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned()))
}

/// うまくいったときの標準出力 (しくじれば、エラーの終わりの行)
fn out(dir: &Path, cmd: &str, args: &[&str]) -> Result<String, String> {
    match run(dir, cmd, args)? {
        (true, o, _) => Ok(o),
        (_, _, e) => Err(format!("{} {}: {}", cmd, args.first().unwrap_or(&""), why(&e))),
    }
}

/// エラーの出力から、わけの行
fn why(e: &str) -> String {
    let l = e.lines().find(|l| l.starts_with("error")).or(e.lines().rfind(|l| !l.trim().is_empty())).unwrap_or("");
    aish_plugin::clip(l.trim(), 200).to_string()
}

fn locks(base: &Path, names: &[String]) -> Vec<Lock> {
    let mut v = Vec::new();
    let mut dirs: Vec<PathBuf> = fs::read_dir(base).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.join(".git").exists()).collect();
    dirs.sort();
    for top in dirs {
        let repo = top.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let named = names.contains(&repo);
        if !names.is_empty() && !named {
            continue;
        }
        let has = |remote: &str| out(&top, "git", &["config", "--get", &format!("remote.{}.url", remote)]).unwrap_or_default();
        if !named && (top.join(".git").is_file() || !has("origin").contains("git.syui.ai") || !has("upstream").is_empty()) {
            continue;
        }
        let ls = |names: [&str; 2]| -> Vec<String> {
            let globs = names.map(|n| [n.to_string(), format!("*/{}", n)]).concat();
            let args: Vec<&str> = ["ls-files", "--"].into_iter().chain(globs.iter().map(String::as_str)).collect();
            out(&top, "git", &args).unwrap_or_default().lines().map(String::from).collect()
        };
        for (npm, names) in [(false, ["Cargo.lock", "Cargo.toml"]), (true, ["pnpm-lock.yaml", "package.json"])] {
            let all = ls(names);
            let dirs: Vec<&str> = all.iter().filter(|f| f.ends_with(names[0])).map(|f| f.strip_suffix(names[0]).unwrap_or("")).collect();
            for d in &dirs {
                // いちばん近い lock がこれのもの
                let near = |f: &&String| dirs.iter().filter(|x| f.starts_with(**x)).max_by_key(|x| x.len()) == Some(d);
                v.push(Lock { repo: repo.clone(), top: top.clone(), dir: d.trim_end_matches('/').into(), files: all.iter().filter(near).cloned().collect(), npm });
            }
        }
    }
    v
}

/// cargo update --dry-run --verbose の出力を読む:
///   Updating tokio v1.54.1 -> v1.54.2 (available: v1.55.0, published 45 hours ago)
///   Unchanged libc v0.2.191 (available: v0.2.192, published 3 days ago)
fn read_cargo(text: &str, direct: &BTreeSet<String>) -> State {
    let mut s = State::default();
    for l in text.lines() {
        let mut w = l.split_whitespace();
        let (Some(verb @ ("Updating" | "Unchanged")), Some(name), Some(now)) = (w.next(), w.next(), w.next()) else { continue };
        let Some(now) = now.strip_prefix('v') else { continue };
        let ver = |s: &str| semver::Version::parse(s).ok();
        let mut now = now.to_string();
        if verb == "Updating" {
            let Some(to) = l.split(" -> v").nth(1).and_then(|r| r.split_whitespace().next()) else { continue };
            s.minor.push((name.into(), now, to.into()));
            now = to.into();
        }
        let Some(new) = l.split("(available: v").nth(1).and_then(|r| r.split([',', ')']).next()) else { continue };
        let (Some(a), Some(b)) = (ver(&now), ver(new)) else { continue };
        let x = (name.to_string(), now, new.to_string());
        if vuln::same_series(&a, &b) {
            s.young.push(x);
        } else if direct.contains(name) {
            s.major.push(x);
        }
    }
    s
}

/// pnpm outdated --format json: {名前: {wanted (lock の版), latest (待つ日数のすぎた、いちばん新しい版)}}
fn read_pnpm(v: &Value) -> State {
    let mut s = State::default();
    for (name, x) in v.as_object().into_iter().flatten() {
        let g = |k: &str| x[k].as_str().unwrap_or("").to_string();
        let (now, latest) = (g("wanted"), g("latest"));
        let ver = |s: &str| semver::Version::parse(s).ok();
        match (ver(&now), ver(&latest)) {
            (Some(a), Some(b)) if a == b => {}
            (Some(a), Some(b)) if vuln::same_series(&a, &b) => s.minor.push((name.clone(), now, latest)),
            _ => s.major.push((name.clone(), now, latest)),
        }
    }
    s
}

fn check(l: &Lock, db: Result<&vuln::Rustsec, &String>, kit: Option<&Kit>) -> Result<State, String> {
    let dir = l.path();
    if l.npm {
        // 古いものがあれば、終わりの番号は 1
        let (_, o, e) = run(&dir, "pnpm", &["outdated", "--format", "json"])?;
        let mut s = read_pnpm(&serde_json::from_str(&o).map_err(|_| format!("pnpm outdated: {}", why(&e)))?);
        let (_, o, e) = run(&dir, "pnpm", &["audit", "--json"])?;
        let v: Value = serde_json::from_str(&o).map_err(|_| format!("pnpm audit: {}", why(&e)))?;
        for a in v["advisories"].as_object().into_iter().flatten().map(|x| x.1) {
            let g = |k: &str| a[k].as_str().unwrap_or("");
            s.vulns.push((format!("{} {}", g("module_name"), a["findings"][0]["version"].as_str().unwrap_or("")), format!("{} {}", g("severity"), g("github_advisory_id")), g("patched_versions").into()));
        }
        s.vulns.sort();
        return Ok(s);
    }
    let meta: Value = serde_json::from_str(&out(&dir, "cargo", &["metadata", "--no-deps", "--format-version", "1"])?).map_err(|e| format!("cargo metadata: {}", e))?;
    let direct: BTreeSet<String> = meta["packages"].as_array().into_iter().flatten().flat_map(|p| p["dependencies"].as_array().cloned().unwrap_or_default()).filter_map(|d| d["name"].as_str().map(String::from)).collect();
    let (ok, _, e) = run(&dir, "cargo", &["update", "--dry-run", "--verbose", "--color", "never", "--config", AGE])?;
    if !ok {
        return Err(format!("cargo update: {}", why(&e)));
    }
    let mut s = read_cargo(&e, &direct);
    let text = fs::read_to_string(dir.join("Cargo.lock")).map_err(|e| e.to_string())?;
    let (vulns, notes) = vuln::own_crates(&text, db.map_err(Clone::clone)?);
    (s.vulns, s.notes, s.direct) = (vulns, notes, direct);
    if let Some(k) = kit {
        s.kit = revs(&text).into_iter().find(|r| k.old(r));
    }
    Ok(s)
}

/// となりの ai/kit
struct Kit {
    dir: PathBuf,
    /// crate の変わった、いちばん新しい (push した) コミット
    head: String,
}

impl Kit {
    fn open(base: &Path) -> Option<Kit> {
        let dir = base.join("kit");
        let head = out(&dir, "git", &["log", "-1", "--format=%H", "origin/HEAD", "--"].into_iter().chain(KIT).collect::<Vec<_>>())
            .or_else(|_| out(&dir, "git", &["log", "-1", "--format=%H", "origin/main", "--"].into_iter().chain(KIT).collect::<Vec<_>>()));
        head.ok().map(|h| h.trim().to_string()).filter(|h| h.len() == 40).map(|head| Kit { dir, head })
    }

    /// rev の crate は、いちばん新しいものとちがうか (知らない rev も)
    fn old(&self, rev: &str) -> bool {
        !run(&self.dir, "git", &["diff", "--quiet", rev, &self.head, "--"].into_iter().chain(KIT).collect::<Vec<_>>()).is_ok_and(|r| r.0)
    }
}

/// Cargo.lock にある ai/kit の rev
fn revs(lock: &str) -> BTreeSet<String> {
    lock.lines().filter_map(|l| l.split_once("ai/kit?rev=")?.1.split('#').next()).map(String::from).collect()
}

/// この lock の Cargo.toml の ai/kit の rev を上げる
fn bump_kit(l: &Lock, head: &str) -> Result<(), String> {
    let re = regex::Regex::new(r#"(ai/kit", rev = ")[0-9a-f]+""#).expect("regex");
    for f in l.files.iter().filter(|f| f.ends_with("Cargo.toml")) {
        let p = l.top.join(f);
        let t = fs::read_to_string(&p).map_err(|e| format!("{}: {}", f, e))?;
        let n = re.replace_all(&t, format!("${{1}}{}\"", &head[..12]));
        if n != t {
            fs::write(&p, n.as_bytes()).map_err(|e| format!("{}: {}", f, e))?;
        }
    }
    Ok(())
}

/// 上げたあとの確かめ: テスト。このマシンで作れないもの (Linux だけのものと、カーネル) は、その target で check だけ
fn verify(l: &Lock, host: &str) -> Result<String, String> {
    let dir = l.path();
    if l.npm {
        let pkg: Value = fs::read_to_string(dir.join("package.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let mut did = Vec::new();
        for (has, name, args) in [
            (dir.join("tsconfig.json").exists(), "types", ["exec", "tsc", "--noEmit"].as_slice()),
            (pkg["scripts"]["test"].is_string(), "test", ["run", "test"].as_slice()),
        ] {
            if has {
                match run(&dir, "pnpm", args)? {
                    (true, ..) => did.push(name),
                    (_, o, e) => return Err(format!("{}: {}", name, why(&format!("{}\n{}", o, e)))),
                }
            }
        }
        return Ok(if did.is_empty() { "installed, nothing to test".into() } else { did.join(", ") });
    }
    // default-members のあるもの (ai/me。Windows だけの部品がある) は、それだけ
    let some = fs::read_to_string(dir.join("Cargo.toml")).is_ok_and(|t| t.contains("default-members"));
    let base = ["--locked", "--quiet"].into_iter().chain((!some).then_some("--workspace"));
    let (ok, o, e) = run(&dir, "cargo", &["test"].into_iter().chain(base.clone()).chain(["--target", host]).collect::<Vec<_>>())?;
    if ok {
        return Ok("test".into());
    }
    let first = why(&format!("{}\n{}", e, o));
    if o.contains("test result: FAILED") {
        return Err(format!("test: {}", first));
    }
    // .cargo/config.toml に target のあるもの (カーネルと aish のプラグイン) は、その target で
    let own = fs::read_to_string(dir.join(".cargo/config.toml")).is_ok_and(|t| t.lines().any(|l| l.starts_with("target = ")));
    let args = ["check"].into_iter().chain(base).chain(if own { vec![] } else { vec!["--all-targets", "--target", LINUX] }).collect::<Vec<_>>();
    match run(&dir, "cargo", &args)? {
        (true, ..) => Ok(format!("check only (the tests do not build here: {})", first)),
        (_, _, e) => Err(format!("test: {}; check: {}", first, why(&e))),
    }
}

/// コミットしていない Cargo.toml や lock
fn unsaved(l: &Lock) -> Result<Vec<String>, String> {
    let args: Vec<&str> = ["diff", "--name-only", "HEAD", "--"].into_iter().chain(l.files.iter().map(String::as_str)).collect();
    Ok(out(&l.top, "git", &args)?.lines().map(String::from).collect())
}

/// 上げて確かめる。通らなければ、もどす。答えは (確かめたこと, 変わったファイル)
fn update(l: &Lock, s: &State, kit: Option<&Kit>, host: &str) -> Result<(String, Vec<String>), String> {
    let dir = l.path();
    let before = unsaved(l)?;
    if !before.is_empty() {
        return Err(format!("not touched: {} is not committed", before.join(" ")));
    }
    let r = (|| {
        if l.npm {
            out(&dir, "pnpm", &["update"])?;
        } else {
            if let (Some(_), Some(k)) = (&s.kit, kit) {
                bump_kit(l, &k.head)?;
            }
            out(&dir, "cargo", &["update", "--config", AGE])?;
            // 直していないあぶないものは、3 日を待たない
            let text = fs::read_to_string(dir.join("Cargo.lock")).map_err(|e| e.to_string())?;
            for (what, ..) in &s.vulns {
                let (name, ver) = what.split_once(' ').unwrap_or((what, ""));
                if vuln::lock_crates(&text).iter().any(|(n, v)| n == name && v == ver) {
                    out(&dir, "cargo", &["update", "--config", NO_AGE, "-p", &format!("{}@{}", name, ver)])?;
                }
            }
        }
        verify(l, host)
    })();
    let now = unsaved(l)?;
    match r {
        Ok(did) => Ok((did, now)),
        Err(e) => {
            // はじめに、書きかけのものがないのを見ているので、もどすのは自分の変えたものだけ
            if !now.is_empty() {
                out(&l.top, "git", &["checkout", "-q", "HEAD", "--"].into_iter().chain(now.iter().map(String::as_str)).collect::<Vec<_>>())?;
                if l.npm {
                    let _ = run(&dir, "pnpm", &["install", "--frozen-lockfile"]);
                }
            }
            Err(format!("{} (put back)", e))
        }
    }
}

fn three(v: &[(String, String, String)]) -> Value {
    v.iter().map(|(a, b, c)| json!([a, b, c])).collect()
}

/// 人が読む行
fn describe(s: &State) -> String {
    let mut t = String::new();
    // じかに使っているものを先に。多ければ数だけ
    let list = |v: &[(String, String, String)]| {
        let (a, b): (Vec<_>, Vec<_>) = v.iter().partition(|x| s.direct.contains(&x.0));
        let mut l: Vec<String> = a.into_iter().chain(b).take(SHOW).map(|(n, a, b)| format!("{} {} → {}", n, a, b)).collect();
        if v.len() > SHOW {
            l.push(format!("and {} more", v.len() - SHOW));
        }
        l.join(", ")
    };
    for (what, id, fixed) in &s.vulns {
        t.push_str(&format!("  VULN {}: {} ({})\n", what, id, if fixed.is_empty() { "no fixed version".into() } else { format!("fixed in {}", fixed) }));
    }
    for (what, id, kind) in &s.notes {
        t.push_str(&format!("  {} {}: {}\n", kind, what, id));
    }
    if let Some(r) = &s.kit {
        t.push_str(&format!("  ai/kit: {} is old\n", r));
    }
    for (k, v) in [("minor", &s.minor), ("major", &s.major)] {
        if !v.is_empty() {
            t.push_str(&format!("  {}: {}\n", k, list(v)));
        }
    }
    if !s.young.is_empty() {
        t.push_str(&format!("  wait (under 3 days): {}\n", list(&s.young)));
    }
    t
}

pub fn deps(root: &Path, o: &Opts) -> Value {
    let base = match &o.base {
        Some(b) => b.clone(),
        None => match fs::canonicalize(root).ok().and_then(|r| r.parent().map(Path::to_path_buf)) {
            Some(p) => p,
            None => return aish_plugin::error("no directory with the repos"),
        },
    };
    let ls = locks(&base, &o.names);
    if ls.is_empty() {
        return aish_plugin::error(format!("no repo with a Cargo.lock or pnpm-lock.yaml in {} (its origin is on git.syui.ai)", base.display()));
    }
    let db = vuln::rustsec(root);
    let host = out(&base, "rustc", &["-vV"]).ok().and_then(|t| t.lines().find_map(|l| l.strip_prefix("host: ").map(String::from))).unwrap_or_default();
    let kit = Kit::open(&base);
    // 見るのは、いちどに 4 つずつ
    let next = std::sync::atomic::AtomicUsize::new(0);
    let got = std::sync::Mutex::new(BTreeMap::new());
    std::thread::scope(|t| {
        for _ in 0..4 {
            t.spawn(|| {
                while let Some((i, l)) = Some(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)).and_then(|i| Some((i, ls.get(i)?))) {
                    let r = check(l, db.as_ref().map(|d| &d.0), kit.as_ref());
                    got.lock().expect("lock").insert(i, r);
                }
            });
        }
    });
    let states: Vec<Result<State, String>> = got.into_inner().expect("lock").into_values().collect();

    let (mut text, mut repos, mut files, mut failed) = (String::new(), Vec::new(), BTreeSet::new(), Vec::new());
    let mut clean = 0;
    for (l, s) in ls.iter().zip(&states) {
        let s = match s {
            Ok(s) => s,
            Err(e) => {
                text.push_str(&format!("{}: could not check: {}\n", l.name(), e));
                failed.push(json!({ "name": l.name(), "error": e }));
                continue;
            }
        };
        let mut j = json!({ "name": l.name(), "kind": if l.npm { "npm" } else { "cargo" }, "minor": three(&s.minor), "major": three(&s.major), "young": three(&s.young), "vulns": three(&s.vulns), "notes": three(&s.notes), "kit": s.kit });
        let d = describe(s);
        if d.is_empty() {
            clean += 1;
        } else {
            text.push_str(&format!("{}{}\n{}", l.name(), if l.npm { " (npm)" } else { "" }, d));
        }
        // 上げるもの: 同じ系列のもの、ai/kit、直った版のあるあぶないもの
        if o.update && (!s.minor.is_empty() || s.kit.is_some() || (!l.npm && s.vulns.iter().any(|v| !v.2.is_empty()))) {
            // 長いので、どこまで進んだか
            eprintln!("{}: updating and testing", l.name());
            match update(l, s, kit.as_ref(), &host) {
                Ok((did, fs)) if fs.is_empty() => text.push_str(&format!("  nothing changed ({})\n", did)),
                Ok((did, fs)) => {
                    text.push_str(&format!("  updated: {}\n", did));
                    files.extend(fs.into_iter().map(|f| format!("{}/{}", l.repo, f)));
                    j["updated"] = json!(did);
                }
                Err(e) => {
                    text.push_str(&format!("  NOT updated: {}\n", e));
                    failed.push(json!({ "name": l.name(), "error": e }));
                }
            }
        }
        repos.push(j);
    }
    text.push_str(&format!("{} locks, {} with nothing to do\n", ls.len(), clean));
    if !files.is_empty() {
        text.push_str(&format!("commit: {}\n", files.iter().cloned().collect::<Vec<_>>().join(" ")));
    }
    if let Some(n) = db.as_ref().ok().map(|d| &d.1).filter(|n| !n.is_empty()) {
        text.push_str(&format!("{}\n", n));
    }
    json!({ "text": text, "repos": repos, "files": files, "failed": failed })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(a: &str, b: &str, c: &str) -> (String, String, String) {
        (a.into(), b.into(), c.into())
    }

    #[test]
    fn what_cargo_says() {
        let text = "    Updating crates.io index
    Updating git repository `https://git.syui.ai/ai/kit`
   Unchanged libc v0.2.191 (available: v0.2.192, published 3 days ago)
    Updating mio v1.2.5 -> v1.2.6
   Unchanged sha2 v0.10.9 (available: v0.11.2)
   Unchanged digest v0.10.7 (available: v0.11.1)
    Updating tokio v1.54.1 -> v1.54.2 (available: v1.55.0, published 45 hours ago)
      Adding windows-link v0.100.0
note: to see how you depend on a package, run `cargo tree --invert <dep>@<ver>`
";
        let s = read_cargo(text, &["sha2", "tokio", "libc"].map(String::from).into());
        assert_eq!(s.minor, [t("mio", "1.2.5", "1.2.6"), t("tokio", "1.54.1", "1.54.2")]);
        assert_eq!(s.young, [t("libc", "0.2.191", "0.2.192"), t("tokio", "1.54.2", "1.55.0")]);
        // digest は、じかに使っていない
        assert_eq!(s.major, [t("sha2", "0.10.9", "0.11.2")]);
    }

    #[test]
    fn what_pnpm_says() {
        let s = read_pnpm(&json!({
            "vite": { "current": "8.4.4", "wanted": "8.4.4", "latest": "8.4.5" },
            "react": { "current": "19.3.0", "wanted": "19.3.0", "latest": "20.0.1" },
            "typescript": { "wanted": "7.1.2", "latest": "7.1.2" },
        }));
        assert_eq!(s.minor, [t("vite", "8.4.4", "8.4.5")]);
        assert_eq!(s.major, [t("react", "19.3.0", "20.0.1")]);
    }

    #[test]
    fn kit_in_a_lock() {
        let l = "source = \"git+https://git.syui.ai/ai/kit?rev=7007deea1f84#7007deea1f84e15f\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
        assert_eq!(revs(l).into_iter().collect::<Vec<_>>(), ["7007deea1f84"]);
    }

    #[test]
    fn reason() {
        assert_eq!(why("   Compiling a\nerror[E0425]: cannot find x\nerror: could not compile\n"), "error[E0425]: cannot find x");
        assert_eq!(why("a\nlast\n\n"), "last");
    }
}
