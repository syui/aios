// パッケージの身の上 (aish-pkg info [NAME...]、pkg_info): どこから取ってきて、どう作り、いまどこにあるか
//   材料: PKGBUILD (bash で CPU ごとに読む。x86_64 では名前の変わるもの (curl-static など) があるので)、pkg/upstream.json、
//   pkg/ci.json、repo/ARCH の作ったパッケージの .PKGINFO (版、作った日、makedepend、作った記録の xdata: bin/mkpkg.sh の
//   made_by)、build/airepo/ARCH (ai/repo に送ったものの写し。pkg_push のたびに新しくなる)、build/aish-pkg/pkg.json
//   (pkg_check が見た最新)、git の PKGBUILD の履歴 (記録の pkgbuild の blob を入れた commit)、中に古いライブラリが
//   入ったままのもの (embed.rs)。ネットは見ない (すぐ答える。新しい版と CVE は pkg_check)
//   みなを見たら build/aish-pkg/info.json に書く (1 行に 1 つ。リポジトリには入れない。いつ作りなおしても同じものになる)
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// 見る CPU (repo/ARCH と build/airepo/ARCH)
pub const ARCHES: [&str; 2] = ["aarch64", "x86_64"];
/// みなを見たときの書き出し
pub const FILE: &str = "build/aish-pkg/info.json";

/// 知らせの種類 (この順に出す)。norecord は数だけ (記録を書く前に作ったものは、作りなおせば記録がつく)
const NOTES: [(&str, &str); 8] = [
    ("old", "built from an older PKGBUILD"),
    ("changed", "a local source (patch) changed since built"),
    ("dirty", "built from uncommitted changes"),
    ("missing", "not built"),
    ("unpushed", "not in ai/repo as built"),
    ("behind", "ai/repo has a newer one (built elsewhere)"),
    ("rebuild", "an embedded library is newer"),
    ("norecord", "built before mkpkg.sh wrote the record"),
];

/// CPU ごとに PKGBUILD を読む。1 つの bash で、ディレクトリ × CPU を subshell で (1 行は DIR \t ARCH \t KEY \t VALUE)
const READ: &str = r#"for d in "$@"; do for a in aarch64 x86_64; do (
  cd "$d" || exit 0
  CARCH=$a startdir=$PWD
  export CARCH startdir
  . ./PKGBUILD > /dev/null 2>&1 < /dev/null
  p() { local k=$1 v; shift; for v in "$@"; do printf '%s\t%s\t%s\t%s\n' "$d" "$a" "$k" "${v//[$'\t\n']/ }"; done; }
  p name "$pkgname"; p ver "${epoch:+$epoch:}$pkgver-$pkgrel"; p desc "$pkgdesc"; p url "$url"
  p arch "${arch[@]}"; p depends "${depends[@]}"; p source "${source[@]}"; p sha256 "${sha256sums[@]}"
  if declare -F pkgver > /dev/null; then p vcs 1; fi
); done; done"#;

/// PKGBUILD を 1 つの CPU (CARCH) で読んだもの
#[derive(Default, Clone, Debug, PartialEq)]
struct Pb {
    name: String,
    ver: String,
    desc: String,
    url: String,
    arch: Vec<String>,
    depends: Vec<String>,
    source: Vec<String>,
    sha256: Vec<String>,
    /// pkgver() で版を決めるもの (git の版。PKGBUILD の pkgver は作るまでわからない)
    vcs: bool,
}

/// dirs の PKGBUILD を CPU ごとに: (DIR, ARCH) → Pb
fn read_pkgbuilds(dirs: &[String]) -> HashMap<(String, String), Pb> {
    let mut m: HashMap<(String, String), Pb> = HashMap::new();
    if dirs.is_empty() {
        return m;
    }
    let mut cmd = Command::new("bash");
    cmd.arg("-c").arg(READ).arg("bash").args(dirs).env_clear().stdin(Stdio::null()).stderr(Stdio::null());
    for k in ["PATH", "HOME"] {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    let Ok(o) = cmd.output() else { return m };
    for l in String::from_utf8_lossy(&o.stdout).lines() {
        let mut f = l.splitn(4, '\t');
        let (Some(d), Some(a), Some(k), Some(v)) = (f.next(), f.next(), f.next(), f.next()) else { continue };
        let p = m.entry((d.to_string(), a.to_string())).or_default();
        let v = v.to_string();
        match k {
            "name" => p.name = v,
            "ver" => p.ver = v,
            "desc" => p.desc = v,
            "url" => p.url = v,
            "arch" => p.arch.push(v),
            "depends" => p.depends.push(v),
            "source" => p.source.push(v),
            "sha256" => p.sha256.push(v),
            "vcs" => p.vcs = true,
            _ => {}
        }
    }
    m
}

/// 作ったパッケージ (.PKGINFO) から
#[derive(Default, Debug, PartialEq)]
struct Built {
    ver: String,
    date: u64,
    size: u64,
    packager: String,
    /// makedepend = NAME=VER (c_deps で中に入れたものと zig)
    made: BTreeMap<String, String>,
    /// 作った記録 (xdata) があるか (built= はいつも書く)
    record: bool,
    aios: String,
    dirty: bool,
    pkgbuild: String,
    built: String,
    /// (source, sha256 か commit, 値)
    sources: Vec<(String, String, String)>,
}

fn parse_pkginfo(text: &str) -> Built {
    let mut b = Built::default();
    for l in text.lines() {
        let Some((k, v)) = l.split_once(" = ") else { continue };
        let v = v.trim();
        match k.trim() {
            "pkgver" => b.ver = v.to_string(),
            "builddate" => b.date = v.parse().unwrap_or(0),
            "size" => b.size = v.parse().unwrap_or(0),
            "packager" => b.packager = v.to_string(),
            "makedepend" => {
                if let Some((n, x)) = v.split_once('=') {
                    b.made.insert(n.to_string(), x.to_string());
                }
            }
            "xdata" => {
                let Some((xk, xv)) = v.split_once('=') else { continue };
                match xk {
                    "aios" => match xv.strip_suffix("+dirty") {
                        Some(c) => (b.aios, b.dirty) = (c.to_string(), true),
                        None => b.aios = xv.to_string(),
                    },
                    "pkgbuild" => b.pkgbuild = xv.to_string(),
                    "built" => (b.built, b.record) = (xv.to_string(), true),
                    "source" => {
                        if let Some((src, h)) = xv.rsplit_once(' ')
                            && let Some((hk, hv)) = h.split_once('=')
                        {
                            b.sources.push((src.to_string(), hk.to_string(), hv.to_string()));
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    b
}

/// repo の 1 つの CPU のパッケージ: 名前 → (版, ファイル)
type Repo = HashMap<String, (String, PathBuf)>;

/// DIR/{rust,c,desktop}/ のパッケージ。同じ名前がいくつもあれば新しいもの (時刻)
fn scan(dir: &Path) -> Repo {
    let mut m: HashMap<String, (String, PathBuf, std::time::SystemTime)> = HashMap::new();
    for k in crate::test::KINDS {
        for e in fs::read_dir(dir.join(k)).into_iter().flatten().flatten() {
            let Some((n, v)) = crate::repo::parse(&e.file_name().to_string_lossy()) else { continue };
            let t = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            if m.get(&n).is_none_or(|x| t > x.2) {
                m.insert(n, (v, e.path(), t));
            }
        }
    }
    m.into_iter().map(|(n, (v, p, _))| (n, (v, p))).collect()
}

/// PKGBUILD の blob → (それを入れた commit, 日)。git の履歴を 1 回だけ読む (新しい順なので、上書きして古いものを残す)
fn blob_commits(root: &Path) -> HashMap<String, (String, String)> {
    let mut m = HashMap::new();
    let Ok(o) = Command::new("git").arg("-C").arg(root).args(["log", "--format=@%H %cs", "--raw", "--no-abbrev", "--no-renames", "--", ":(glob)pkg/*/*/PKGBUILD"]).stderr(Stdio::null()).output() else { return m };
    let mut cur = (String::new(), String::new());
    for l in String::from_utf8_lossy(&o.stdout).lines() {
        if let Some(c) = l.strip_prefix('@') {
            let (h, d) = c.split_once(' ').unwrap_or((c, ""));
            cur = (h.to_string(), d.to_string());
        } else if let Some(r) = l.strip_prefix(':') {
            // :100644 100644 OLD NEW M\tPATH
            if let Some(b) = r.split_whitespace().nth(3).filter(|b| b.chars().any(|c| c != '0')) {
                m.insert(b.to_string(), cur.clone());
            }
        }
    }
    m
}

/// いまのファイルの git の blob (files と同じ順。git がなければ空)
fn blobs(root: &Path, files: &[&Path]) -> Vec<String> {
    if files.is_empty() {
        return vec![];
    }
    Command::new("git").arg("-C").arg(root).arg("hash-object").arg("--").args(files).stderr(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).lines().map(String::from).collect()).unwrap_or_default()
}

fn sha256_file(p: &Path) -> Option<String> {
    Some(Sha256::digest(fs::read(p).ok()?).iter().map(|b| format!("{:02x}", b)).collect())
}

/// source=(...) の 1 つ: (名前 (NAME:: か URL の終わり), URL かファイル)
fn split_source(s: &str) -> (String, String) {
    let (name, src) = s.split_once("::").map_or((None, s), |(n, u)| (Some(n), u));
    let base = src.split('#').next().unwrap_or(src).trim_end_matches('/');
    let base = base.rsplit('/').next().unwrap_or(base);
    (name.map_or_else(|| base.trim_end_matches(".git").to_string(), String::from), src.to_string())
}

/// 取ってくるものか (git や URL。ほかは PKGBUILD の横のファイル)
fn remote(src: &str) -> bool {
    src.starts_with("git+") || src.contains("://")
}

/// PKGBUILD の source を JSON に: URL は sha256sums の値、横のファイル (patch など) はいまの中身の sha256
fn sources(dir: &Path, pb: &Pb) -> Vec<Value> {
    pb.source
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let (_, src) = split_source(s);
            if src.starts_with("git+") {
                json!({ "src": src, "git": true })
            } else if remote(&src) {
                json!({ "src": src, "sha256": pb.sha256.get(i).cloned().unwrap_or_else(|| "SKIP".into()) })
            } else {
                json!({ "src": src, "file": true, "sha256": sha256_file(&dir.join(&src)) })
            }
        })
        .collect()
}

/// みなに使うもの (1 回だけ読む)
struct Ctx {
    root: PathBuf,
    pbs: HashMap<(String, String), Pb>,
    local: HashMap<&'static str, Repo>,
    /// ai/repo の写し (build/airepo/ARCH がなければ None: 送ったかはわからない)
    published: HashMap<&'static str, Option<Repo>>,
    history: HashMap<String, (String, String)>,
    rules: Vec<Value>,
    ci: Vec<Value>,
    latest: Vec<Value>,
    stale: BTreeMap<String, Vec<(String, String, String)>>,
}

impl Ctx {
    fn load(root: &Path, dirs: &[String]) -> Ctx {
        let read = |f: &Path| fs::read_to_string(f).ok().and_then(|t| serde_json::from_str::<Vec<Value>>(&t).ok()).unwrap_or_default();
        Ctx {
            root: root.to_path_buf(),
            pbs: read_pkgbuilds(dirs),
            local: ARCHES.iter().map(|a| (*a, scan(&root.join("repo").join(a)))).collect(),
            published: ARCHES
                .iter()
                .map(|a| {
                    let d = root.join("build/airepo").join(a);
                    (*a, d.is_dir().then(|| scan(&d)))
                })
                .collect(),
            history: blob_commits(root),
            rules: read(&root.join("pkg").join(crate::up::FILE)),
            ci: read(&root.join("pkg/ci.json")),
            latest: read(&crate::up::overview_file(&root.join("pkg"))),
            stale: crate::embed::stale(root),
        }
    }

    fn rel(&self, p: &Path) -> String {
        p.strip_prefix(&self.root).unwrap_or(p).display().to_string()
    }

    fn short(&self, h: &str) -> String {
        h.get(..8).unwrap_or(h).to_string()
    }
}

/// 1 つのパッケージ (名前は pkg/*/NAME のディレクトリの名前)。知らせは notes に [{arch, kind, text}]
fn one(cx: &Ctx, name: &str, path: &Path, blob: &str) -> Value {
    let dir = path.parent().unwrap_or(Path::new("."));
    let key = dir.display().to_string();
    let pb = |a: &str| cx.pbs.get(&(key.clone(), a.to_string())).cloned().unwrap_or_default();
    let main = pb("aarch64");
    let text = fs::read_to_string(path).unwrap_or_default();
    let kind = dir.parent().and_then(|d| d.file_name()).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let mut notes: Vec<Value> = Vec::new();
    let mut note = |arch: &str, kind: &str, text: String| notes.push(json!({ "arch": arch, "kind": kind, "text": text }));

    let mut r = json!({
        "name": name,
        "kind": kind,
        "dir": cx.rel(dir),
        "ver": main.ver,
        "desc": main.desc,
        "url": main.url,
        "arch": main.arch,
        "depends": main.depends,
        "source": sources(dir, &main),
    });
    // x86_64 で source がちがうもの
    let x = pb("x86_64");
    if !x.source.is_empty() && (x.source != main.source || x.sha256 != main.sha256) {
        r["source_x86_64"] = json!(sources(dir, &x));
    }
    // どう作るか: 中に入れるもの (c_deps)、静的か動的か、Zig か
    let deps = crate::embed::deps(&text);
    let zig = crate::embed::uses_zig(&text);
    if !deps.is_empty() || zig {
        r["make"] = json!({ "zig": zig, "c_deps": deps, "link": if crate::embed::links_static(&text) { "static" } else { "dynamic" } });
    }
    // 配布元 (upstream.json) と、pkg_check が見た最新 (pkg.json)
    let mut up = serde_json::Map::new();
    if let Some(rule) = cx.rules.iter().find(|x| x["name"] == name) {
        for k in ["from", "skip"] {
            if let Some(v) = rule[k].as_str() {
                up.insert(k.into(), json!(v));
            }
        }
    }
    if let Some(l) = cx.latest.iter().find(|x| x["name"] == name).and_then(|x| x["latest"].as_str()).filter(|l| !l.is_empty()) {
        up.insert("latest".into(), json!(l));
    }
    if !up.is_empty() {
        r["upstream"] = Value::Object(up);
    }
    // CI で作るもの (pkg/ci.json)
    let ci = cx.ci.iter().find(|x| x["name"] == name);
    if let Some(c) = ci {
        r["ci"] = json!({ "arch": c.get("arch").cloned().unwrap_or_else(|| json!(["aarch64"])), "why": c["why"] });
    }
    // いまの PKGBUILD (blob と、それを入れた commit。まだ commit していなければ null)
    if !blob.is_empty() {
        let c = cx.history.get(blob);
        r["pkgbuild"] = json!({ "blob": blob, "commit": c.map(|c| &c.0), "date": c.map(|c| &c.1) });
    }

    // CPU ごとの作ったもの。作るはずの CPU は arch に書いたもの (any は aarch64 だけ。x86_64 では作らないものもある:
    // Arch Linux のパッケージで入るものなど)
    let any = main.arch.iter().any(|a| a == "any");
    let mut built = serde_json::Map::new();
    for a in ARCHES {
        let want = main.arch.iter().any(|x| x == a) || (any && a == "aarch64");
        let p = pb(a);
        let pname = if p.name.is_empty() { name.to_string() } else { p.name.clone() };
        let local = cx.local.get(a).and_then(|m| m.get(&pname));
        let published = cx.published.get(a).and_then(|m| m.as_ref());
        let sent = published.and_then(|m| m.get(&pname)).map(|(v, _)| v.clone());
        let Some((ver, file)) = local else {
            // 作るはずなのに repo/ARCH にない (repo/ARCH そのものがなければ、ここでは作らないマシン)
            if want && cx.root.join("repo").join(a).is_dir() {
                note(a, "missing", format!("{}: not built{}", a, sent.as_ref().map_or(String::new(), |v| format!(" here (ai/repo has {})", v))));
                if sent.is_some() {
                    built.insert(a.into(), json!({ "name": pname, "published": sent }));
                }
            }
            continue;
        };
        let b = parse_pkginfo(&crate::embed::pkginfo(file));
        let mut e = json!({
            "file": cx.rel(file),
            "ver": if b.ver.is_empty() { ver.clone() } else { b.ver.clone() },
            "date": aikit_date::date(b.date),
            "packager": b.packager,
            "size": b.size,
        });
        if pname != name {
            e["name"] = json!(pname);
        }
        if !b.made.is_empty() {
            e["made"] = json!(b.made);
        }
        if b.record {
            let c = cx.history.get(&b.pkgbuild);
            let current = !b.pkgbuild.is_empty() && b.pkgbuild == blob;
            e["record"] = json!({
                "aios": b.aios,
                "dirty": b.dirty,
                "built": b.built,
                "pkgbuild": b.pkgbuild,
                "pkgbuild_commit": c.map(|c| &c.0),
                "pkgbuild_date": c.map(|c| &c.1),
                "current": current,
                "source": b.sources.iter().map(|(s, k, v)| json!({ "src": s, k.as_str(): v })).collect::<Vec<_>>(),
            });
            if !current && !b.pkgbuild.is_empty() {
                let from = c.map_or("a PKGBUILD that was never committed".to_string(), |c| format!("the PKGBUILD of {} {}", cx.short(&c.0), c.1));
                note(a, "old", format!("{}: built from {}", a, from));
            }
            if b.dirty {
                note(a, "dirty", format!("{}: built from uncommitted changes on aios {}", a, cx.short(&b.aios)));
            }
            // 横のファイル (patch など) が、作ったあとで変わったもの
            for (s, k, v) in &b.sources {
                if k == "sha256" && !remote(s) && sha256_file(&dir.join(s)).is_some_and(|now| now != *v) {
                    note(a, "changed", format!("{}: {} changed since built", a, s));
                }
            }
        } else {
            note(a, "norecord", format!("{}: built before mkpkg.sh wrote the record", a));
            // 記録がなければ、版だけくらべる (pkgver() のものは PKGBUILD の pkgver では決まらないので、pkgrel だけ)
            let rel = |v: &str| v.rsplit_once('-').map_or(String::new(), |(_, r)| r.to_string());
            if !p.ver.is_empty() && if p.vcs { rel(ver) != rel(&p.ver) } else { *ver != p.ver } {
                note(a, "old", format!("{}: built {}, the PKGBUILD is {}", a, ver, p.ver));
            }
        }
        match (&sent, published) {
            (Some(v), _) => {
                e["published"] = json!(v);
                // ai/repo のほうが新しければ、ほかで作って送ったもの (手元のものが古い)
                match crate::up::vercmp(v, ver) {
                    std::cmp::Ordering::Greater => note(a, "behind", format!("{}: built {} here, ai/repo has {}", a, ver, v)),
                    std::cmp::Ordering::Less => note(a, "unpushed", format!("{}: built {}, ai/repo has {}", a, ver, v)),
                    std::cmp::Ordering::Equal => {}
                }
            }
            (None, Some(_)) => note(a, "unpushed", format!("{}: {} is not in ai/repo", a, ver)),
            // 写しがない: わからない
            (None, None) => {}
        }
        built.insert(a.into(), e);
    }
    r["built"] = Value::Object(built);
    // 中に古いライブラリが入ったまま (aarch64 の repo を見る。embed.rs)
    if let Some(libs) = cx.stale.get(name) {
        r["rebuild"] = json!(libs.iter().map(|(l, w, v)| json!({ "name": l, "was": w, "now": v })).collect::<Vec<_>>());
        note("aarch64", "rebuild", format!("rebuild: {}", crate::embed::describe(libs)));
    }
    r["notes"] = json!(notes);
    r
}

/// names (なければ pkg/ のみな) の身の上。名前はディレクトリの名前か、CPU ごとのパッケージの名前 (curl-static など)
pub fn info(root: &Path, names: &[String]) -> Result<Vec<Value>, String> {
    let all = crate::up::pkgbuilds(&root.join("pkg"));
    let pick: Vec<(String, PathBuf)> = if names.is_empty() {
        all.clone()
    } else {
        let mut v: Vec<(String, PathBuf)> = Vec::new();
        let mut unknown: Vec<&String> = Vec::new();
        for n in names {
            match all.iter().find(|(d, _)| d == n) {
                Some(x) => v.push(x.clone()),
                None => unknown.push(n),
            }
        }
        // ディレクトリの名前でないもの: CPU ごとの名前 (pkgname) から探す (みなの PKGBUILD を読む)
        if !unknown.is_empty() {
            let dirs: Vec<String> = all.iter().filter_map(|(_, p)| p.parent().map(|d| d.display().to_string())).collect();
            let pbs = read_pkgbuilds(&dirs);
            let mut missing = Vec::new();
            for n in unknown {
                match all.iter().find(|(_, p)| p.parent().is_some_and(|d| ARCHES.iter().any(|a| pbs.get(&(d.display().to_string(), a.to_string())).is_some_and(|pb| pb.name == *n)))) {
                    Some(x) => v.push(x.clone()),
                    None => missing.push(n.as_str()),
                }
            }
            if !missing.is_empty() {
                return Err(format!("no PKGBUILD for: {}", missing.join(" ")));
            }
        }
        v.dedup();
        v
    };
    let dirs: Vec<String> = pick.iter().filter_map(|(_, p)| p.parent().map(|d| d.display().to_string())).collect();
    let cx = Ctx::load(root, &dirs);
    let files: Vec<&Path> = pick.iter().map(|(_, p)| p.as_path()).collect();
    let now = blobs(root, &files);
    Ok(pick.iter().enumerate().map(|(i, (n, p))| one(&cx, n, p, now.get(i).map_or("", String::as_str))).collect())
}

/// みなを build/aish-pkg/info.json に (1 行に 1 つ)
pub fn write(root: &Path, pkgs: &[Value]) -> Result<PathBuf, String> {
    let file = root.join(FILE);
    if let Some(d) = file.parent() {
        fs::create_dir_all(d).map_err(|e| format!("{}: {}", d.display(), e))?;
    }
    let body: Vec<String> = pkgs.iter().map(|p| format!("  {}", p)).collect();
    let tmp = file.with_extension(format!("json.{}", std::process::id()));
    fs::write(&tmp, format!("[\n{}\n]\n", body.join(",\n"))).map_err(|e| format!("{}: {}", tmp.display(), e))?;
    fs::rename(&tmp, &file).map_err(|e| format!("{}: {}", file.display(), e))?;
    Ok(file)
}

/// 知らせの種類 → パッケージの名前 (同じ名前は 1 つ)
fn by_kind(pkgs: &[Value]) -> BTreeMap<&'static str, Vec<String>> {
    let mut m: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    for p in pkgs {
        for n in p["notes"].as_array().into_iter().flatten() {
            let Some((k, _)) = NOTES.iter().find(|(k, _)| n["kind"] == *k) else { continue };
            let name = p["name"].as_str().unwrap_or("").to_string();
            let v = m.entry(k).or_default();
            if !v.contains(&name) {
                v.push(name);
            }
        }
    }
    m
}

/// CPU ごとの、記録のないパッケージの数
fn norecord(pkgs: &[Value], arch: &str) -> usize {
    pkgs.iter().filter(|p| p["notes"].as_array().into_iter().flatten().any(|n| n["kind"] == "norecord" && n["arch"] == arch)).count()
}

/// 1 つのパッケージをくわしく (人と AI が読む文)
pub fn describe(p: &Value) -> String {
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let mut t = format!("{} {} ({})", s(&p["name"]), s(&p["ver"]), s(&p["dir"]));
    if !s(&p["url"]).is_empty() {
        t.push_str(&format!("  {}", s(&p["url"])));
    }
    t.push('\n');
    let row = |t: &mut String, k: &str, v: String| t.push_str(&format!("  {:9} {}\n", k, v));
    if let Some(u) = p["upstream"].as_object() {
        let from = u.get("from").or(u.get("skip")).map(s).unwrap_or_default();
        let latest = u.get("latest").map(|l| format!("  latest {}", s(l))).unwrap_or_default();
        row(&mut t, "upstream", format!("{}{}", from, latest));
    }
    for (k, key) in [("source", "source"), ("source x86", "source_x86_64")] {
        for (i, x) in p[key].as_array().into_iter().flatten().enumerate() {
            let sum = x["sha256"].as_str().map(|h| if h == "SKIP" { "  (no sha256)".to_string() } else { format!("  sha256 {}", h.get(..12).unwrap_or(h)) }).unwrap_or_default();
            let what = if x["file"] == true { "  (file)" } else { "" };
            row(&mut t, if i == 0 { k } else { "" }, format!("{}{}{}", s(&x["src"]), what, sum));
        }
    }
    if let Some(m) = p["make"].as_object() {
        let deps: Vec<String> = m.get("c_deps").and_then(Value::as_array).into_iter().flatten().map(s).collect();
        let mut v = Vec::new();
        if m.get("zig") == Some(&json!(true)) {
            v.push("zig".to_string());
        }
        if !deps.is_empty() {
            v.push(format!("{}: {}", m.get("link").map(s).unwrap_or_default(), deps.join(" ")));
        }
        row(&mut t, "make", v.join(", "));
    }
    if p["ci"].is_object() {
        row(&mut t, "ci", format!("{} ({})", p["ci"]["arch"].as_array().into_iter().flatten().map(s).collect::<Vec<_>>().join(" "), s(&p["ci"]["why"])));
    }
    if let Some(b) = p["pkgbuild"].as_object() {
        let c = match (b.get("commit").and_then(Value::as_str), b.get("date").and_then(Value::as_str)) {
            (Some(c), Some(d)) => format!("from {} {}", c.get(..8).unwrap_or(c), d),
            _ => "not committed".to_string(),
        };
        row(&mut t, "pkgbuild", format!("{} {}", b.get("blob").map(s).unwrap_or_default().get(..8).unwrap_or(""), c));
    }
    for a in ARCHES {
        let e = &p["built"][a];
        if !e.is_object() {
            continue;
        }
        let mut v = Vec::new();
        if let Some(n) = e["name"].as_str() {
            v.push(n.to_string());
        }
        if e["file"].is_string() {
            v.push(s(&e["ver"]));
            v.push(s(&e["date"]));
            match e["record"].as_object() {
                Some(r) => {
                    v.push(r.get("built").map(s).unwrap_or_default());
                    let aios = r.get("aios").map(s).unwrap_or_default();
                    v.push(format!("aios {}{}", aios.get(..8).unwrap_or(&aios), if r.get("dirty") == Some(&json!(true)) { "+dirty" } else { "" }));
                    v.push(if r.get("current") == Some(&json!(true)) { "pkgbuild current".into() } else { "pkgbuild old".into() });
                }
                None => v.push("no record".into()),
            }
            if let Some(m) = e["made"].as_object() {
                v.push(m.iter().map(|(k, x)| format!("{} {}", k, s(x))).collect::<Vec<_>>().join(" "));
            }
        } else {
            v.push("not built here".into());
        }
        v.push(e["published"].as_str().map_or("ai/repo -".to_string(), |x| format!("ai/repo {}", x)));
        row(&mut t, a, v.join("  "));
    }
    for n in p["notes"].as_array().into_iter().flatten() {
        if n["kind"] != "norecord" {
            t.push_str(&format!("  ! {}\n", s(&n["text"])));
        }
    }
    t
}

/// みなのまとめ: 種類ごとに名前 (norecord は数だけ)。all なら 1 つ 1 行も
pub fn summary(pkgs: &[Value], file: &Path, all: bool) -> String {
    let mut t = format!("{} packages → {}\n", pkgs.len(), file.display());
    if all {
        let w = pkgs.iter().filter_map(|p| p["name"].as_str()).map(str::len).max().unwrap_or(0);
        for p in pkgs {
            let built: Vec<String> = ARCHES
                .iter()
                .filter_map(|a| {
                    let e = p["built"][*a].as_object()?;
                    let where_ = e.get("record").and_then(|r| r["built"].as_str()).map_or("no record", |b| if b == "local" { "local" } else { "ci" });
                    Some(match e.get("ver") {
                        Some(v) => format!("{} {} {} {}", a, v.as_str().unwrap_or(""), e.get("date").and_then(Value::as_str).unwrap_or(""), where_),
                        None => format!("{} -", a),
                    })
                })
                .collect();
            t.push_str(&format!("{:w$}  {:16}  {}\n", p["name"].as_str().unwrap_or(""), p["ver"].as_str().unwrap_or(""), built.join("  ")));
        }
    }
    let m = by_kind(pkgs);
    for (k, what) in NOTES {
        let Some(v) = m.get(k) else { continue };
        if k == "norecord" {
            let per: Vec<String> = ARCHES.iter().map(|a| (a, norecord(pkgs, a))).filter(|(_, n)| *n > 0).map(|(a, n)| format!("{} {}", a, n)).collect();
            t.push_str(&format!("{}: {} (they get one when rebuilt)\n", what, per.join(", ")));
        } else {
            t.push_str(&format!("{} ({}): {}\n", what, k, v.join(" ")));
        }
    }
    t
}

/// pkg_info の答え。names があればくわしく (packages に JSON も)、なければみなを書き出してまとめ
pub fn answer(root: &Path, names: &[String], all: bool) -> Value {
    let pkgs = match info(root, names) {
        Ok(p) => p,
        Err(e) => return aish_plugin::error(e),
    };
    if !names.is_empty() {
        let text: String = pkgs.iter().map(describe).collect::<Vec<_>>().join("\n");
        return json!({ "text": text, "packages": pkgs });
    }
    let file = match write(root, &pkgs) {
        Ok(f) => f,
        Err(e) => return aish_plugin::error(e),
    };
    let rel = file.strip_prefix(root).unwrap_or(&file).to_path_buf();
    let m = by_kind(&pkgs);
    let notes: serde_json::Map<String, Value> = m.iter().map(|(k, v)| (k.to_string(), if *k == "norecord" { json!(ARCHES.iter().map(|a| (a.to_string(), json!(norecord(&pkgs, a)))).collect::<serde_json::Map<_, _>>()) } else { json!(v) })).collect();
    json!({ "text": summary(&pkgs, &rel, all), "file": rel.display().to_string(), "count": pkgs.len(), "notes": notes })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_from_pkginfo() {
        let t = "pkgname = curl\npkgver = 8.17.0-1\nbuilddate = 1797611139\nsize = 123\npackager = ai <ai@syui.ai>\n\
                 makedepend = zlib=1.3.1-2\nmakedepend = zig=0.17.1-4\n\
                 xdata = aios=7355bcbd0a70e88e7cb59bfd6938515b4dc148f3+dirty\nxdata = pkgbuild=4771a4946e35e23b21c48b2a83e33ae17c178ad6\n\
                 xdata = built=https://github.com/syui/aios/actions/runs/1\n\
                 xdata = source=https://curl.se/download/curl-8.17.0.tar.xz sha256=abc\n\
                 xdata = source=git+https://example.org/x.git#tag=v1 commit=def\nxdata = pkgtype=pkg\n";
        let b = parse_pkginfo(t);
        assert_eq!((b.ver.as_str(), b.date, b.size), ("8.17.0-1", 1797611139, 123));
        assert_eq!(b.made.get("zig").map(String::as_str), Some("0.17.1-4"));
        assert!(b.record && b.dirty);
        assert_eq!(b.aios, "7355bcbd0a70e88e7cb59bfd6938515b4dc148f3");
        assert_eq!(b.built, "https://github.com/syui/aios/actions/runs/1");
        assert_eq!(b.sources[0], ("https://curl.se/download/curl-8.17.0.tar.xz".into(), "sha256".into(), "abc".into()));
        assert_eq!(b.sources[1], ("git+https://example.org/x.git#tag=v1".into(), "commit".into(), "def".into()));
        // 記録を書く前のもの
        let old = parse_pkginfo("pkgver = 1.0-1\nmakedepend = zig=0.16.0-1\n");
        assert!(!old.record && old.aios.is_empty());
    }

    #[test]
    fn source_names() {
        assert_eq!(split_source("https://curl.se/download/curl-8.17.0.tar.xz"), ("curl-8.17.0.tar.xz".into(), "https://curl.se/download/curl-8.17.0.tar.xz".into()));
        assert_eq!(split_source("brotli::git+https://github.com/google/brotli.git#tag=v1.2"), ("brotli".into(), "git+https://github.com/google/brotli.git#tag=v1.2".into()));
        assert_eq!(split_source("git+https://github.com/KhronosGroup/EGL-Registry#commit=aa").0, "EGL-Registry");
        assert_eq!(split_source("optfile.patch"), ("optfile.patch".into(), "optfile.patch".into()));
        assert!(remote("git+https://x") && remote("https://x/y.tar.xz") && !remote("optfile.patch"));
    }
}
