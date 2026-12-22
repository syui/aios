// パッケージを作って (build)、ai/repo に送る (push)
//   repo/aarch64/{rust,c,desktop}/ が ai/repo の aarch64/ の写し + ここで作ったもの。
//   build: なければ ai/repo からそろえ、bin/mkpkg.sh で作って、同じパッケージの古い版を外し、aios.db を作りなおす
//   fetch: 重いもの (pkg/ci.json) は GitHub の CI が作ってリリースに置くので、それを取ってきて build と同じく置く
//   push:  ai/repo の最新とくらべて、変わるもの (足す・上げる) を見せてから bin/gitea.sh repo (署名つきの 1 コミット)。
//          先に、ほかで送ったもの (ai/repo にあって手元にないものと、ai/repo のほうが新しいもの。publish.sh の
//          aikernel や base、CI の firefox など) を repo/aarch64 に取りこむ (adopted)。force なら取りこまず、
//          repo/aarch64 のまま送る (消す・下げるとき)
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const AIREPO: &str = "https://git.syui.ai/ai/repo.git";
const KINDS: [&str; 4] = ["rust", "c", "desktop", "lang"];

fn sh(cmd: &mut Command) -> Result<(), String> {
    let st = cmd.status().map_err(|e| e.to_string())?;
    if st.success() { Ok(()) } else { Err(format!("{:?}: {}", cmd, st)) }
}

/// build/airepo を ai/repo の main の最新に (浅い clone)
fn sync_cache(root: &Path) -> Result<PathBuf, String> {
    let dir = root.join("build/airepo");
    if dir.join(".git").is_dir() {
        sh(Command::new("git").arg("-C").arg(&dir).args(["fetch", "-q", "--depth", "1", "origin", "main"]))?;
        sh(Command::new("git").arg("-C").arg(&dir).args(["reset", "-q", "--hard", "FETCH_HEAD"]))?;
    } else {
        let _ = fs::create_dir_all(root.join("build"));
        sh(Command::new("git").args(["clone", "-q", "--depth", "1", "-b", "main", AIREPO]).arg(&dir))?;
    }
    // ここから取りこんだものは、送るときにこちらの鍵で署名しなおすので、いま正しく署名されているものだけにする
    sh(Command::new("bin/dbsig.sh").arg("tree").arg(&dir).arg("aarch64").current_dir(root))?;
    Ok(dir)
}

/// NAME-VER-REL-ARCH.pkg.tar.zst → (NAME, VER-REL)
pub fn parse(file: &str) -> Option<(String, String)> {
    let base = file.strip_suffix(".pkg.tar.zst")?;
    let mut p: Vec<&str> = base.rsplitn(4, '-').collect();
    if p.len() != 4 {
        return None;
    }
    p.reverse();
    Some((p[0].to_string(), format!("{}-{}", p[1], p[2])))
}

/// ai/repo に送ってあるもの: 名前 → VER-REL。写し (build/airepo。pkg_push のたびに新しくなる) を読むだけで、
/// 取ってはこない。写しがなければ空
pub fn published(root: &Path) -> BTreeMap<String, String> {
    packages(&root.join("build/airepo/aarch64")).into_iter().map(|((_, n), (v, _))| (n, v)).collect()
}

/// 種類ごとのパッケージ: (種類, 名前) → (版, ファイル名)
type Pkgs = BTreeMap<(String, String), (String, String)>;

/// (種類, 名前)、手元のもの (版, ファイル)、ai/repo のもの (版, ファイル)
type Adopt<'a> = (&'a (String, String), Option<&'a (String, String)>, &'a (String, String));

/// push の前に ai/repo から取りこむもの: ai/repo にあって手元にないものと、ai/repo のほうが新しいもの。手元の古いものは
/// ここで作って確かめたものでも送れない (下がる) ので、ai/repo のものにする (送りたければ pkgrel を上げて作りなおす)
fn adopt_plan<'a>(theirs: &'a Pkgs, ours: &'a Pkgs) -> Vec<Adopt<'a>> {
    theirs
        .iter()
        .filter_map(|(key, t)| match ours.get(key) {
            None => Some((key, None, t)),
            Some(o) if crate::up::vercmp(&t.0, &o.0).is_gt() => Some((key, Some(o), t)),
            _ => None,
        })
        .collect()
}

/// DIR の下の種類ごとのパッケージ
fn packages(dir: &Path) -> Pkgs {
    let mut m = BTreeMap::new();
    for k in KINDS {
        for e in fs::read_dir(dir.join(k)).into_iter().flatten().flatten() {
            let f = e.file_name().to_string_lossy().into_owned();
            if let Some((n, v)) = parse(&f) {
                m.insert((k.to_string(), n), (v, f));
            }
        }
    }
    m
}

/// build NAME: repo/aarch64/KIND/ に作り、古い版を外して aios.db を作りなおす
pub fn build(root: &Path, name: &str) -> Result<Value, String> {
    let (_, path) = crate::up::pkgbuilds(&root.join("pkg")).into_iter().find(|(n, _)| n == name).ok_or_else(|| format!("{}: no PKGBUILD", name))?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let kind = dir.parent().and_then(|d| d.file_name()).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    // pkgver() は git rev-list --count を使う。浅いクローン (クラウドのセッション) だと小さな数になって、
    // ai/repo のものより古い版に見えてしまうので、先に履歴を全部取ってくる
    let shallow = Command::new("git").arg("-C").arg(root).args(["rev-parse", "--is-shallow-repository"]).output().map(|o| String::from_utf8_lossy(&o.stdout).trim() == "true").unwrap_or(false);
    if shallow {
        sh(Command::new("git").arg("-C").arg(root).args(["fetch", "-q", "--unshallow", "origin"]))?;
    }
    let local = local_repo(root)?;
    // 前のもの (mkpkg.sh が外す) のライブラリの名前。新しいものでなくなったものを使うパッケージを settle で出す
    let before = crate::test::find(root, name).map(|f| crate::embed::provides(root, &f));
    sh(Command::new("bin/mkpkg.sh").arg(dir.strip_prefix(root).unwrap_or(dir)).current_dir(root))?;
    // できたもの: いちばん新しい NAME-*.pkg.tar.zst
    let kdir = local.join(&kind);
    let mut mine: Vec<(std::time::SystemTime, String)> = fs::read_dir(&kdir)
        .map_err(|e| format!("{}: {}", kdir.display(), e))?
        .flatten()
        .filter_map(|e| {
            let f = e.file_name().to_string_lossy().into_owned();
            if parse(&f)?.0 != name {
                return None;
            }
            Some((e.metadata().ok()?.modified().ok()?, f))
        })
        .collect();
    mine.sort();
    let (_, file) = mine.pop().ok_or("no package was made")?;
    settle(root, &kind, name, &file, before)
}

/// repo/aarch64 (なければ ai/repo の aarch64/ をそろえる。送るときに、ほかのパッケージが消えないように)
fn local_repo(root: &Path) -> Result<PathBuf, String> {
    let local = root.join("repo/aarch64");
    if !local.is_dir() {
        let cache = sync_cache(root)?;
        let _ = fs::create_dir_all(root.join("repo"));
        sh(Command::new("cp").arg("-a").arg(cache.join("aarch64")).arg(&local))?;
    }
    Ok(local)
}

/// repo/aarch64 を書きかえるあいだの錠 (pkg_build をいくつもいっしょに動かしても、aios.db と .aios.json がこわれないように)。
/// 閉じれば (drop) 外れる。repo/aarch64 は ai/repo にそのまま送るので、錠のファイルは build/aish-pkg/ に置く
fn lock(root: &Path) -> Result<fs::File, String> {
    use std::os::unix::io::AsRawFd;
    let p = root.join("build/aish-pkg/repo.lock");
    let _ = fs::create_dir_all(p.parent().unwrap_or(root));
    let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(&p).map_err(|e| format!("{}: {}", p.display(), e))?;
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(format!("{}: {}", p.display(), std::io::Error::last_os_error()));
    }
    Ok(f)
}

/// repo/aarch64/KIND/FILE を NAME のものとして残し、ほかの版を外して aios.db と .aios.json を作りなおす。
/// before は前のもののライブラリの名前 (embed::provides): 新しいものでなくなったもの (SONAME が変わったもの) を
/// NEEDED に書いたパッケージは、作りなおすまで動かないので soname に出す
fn settle(root: &Path, kind: &str, name: &str, file: &str, before: Option<Vec<String>>) -> Result<Value, String> {
    let _lock = lock(root)?;
    let kdir = root.join("repo/aarch64").join(kind);
    let removed: Vec<String> = fs::read_dir(&kdir)
        .map_err(|e| format!("{}: {}", kdir.display(), e))?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|f| f != file && parse(f).is_some_and(|(n, _)| n == name))
        .collect();
    for f in &removed {
        let _ = fs::remove_file(kdir.join(f));
    }
    // 同じ名前で作りなおしたもの (同じ版) の pkg_test の印は前のもの。もう一度確かめるまで pkg_push は送らない
    let _ = fs::remove_file(crate::test::stamp(root, file));
    sh(Command::new("bin/mkrepo.sh").arg(kdir.strip_prefix(root).unwrap_or(&kdir)).current_dir(root))?;
    // .aios.json に新しいパッケージを足す (版がちがえば直す)
    let aios_json = crate::up::aios_sync(root).unwrap_or_default();
    let mut r = json!({ "name": name, "kind": kind, "file": file, "removed": removed, "aios_json": aios_json });
    // これを中に入れている (静的リンク) パッケージは、作りなおすまで前のものが入ったまま
    let rebuild: Vec<String> = crate::embed::stale(root).into_iter().filter(|(_, libs)| libs.iter().any(|(l, _, _)| l == name)).map(|(n, _)| n).collect();
    if !rebuild.is_empty() {
        r["rebuild"] = json!(rebuild);
    }
    if let Some(b) = before
        && let Some(g) = crate::embed::gone(root, name, &b, &kdir.join(file))
    {
        r["text"] = json!(format!(
            "{}: {} no longer in {} (SONAME now {}); rebuild what uses it: {}\n",
            name,
            g["gone"].as_object().map_or(String::new(), |m| m.keys().cloned().collect::<Vec<_>>().join(" ")),
            file,
            g["sonames"].as_array().map_or(String::new(), |s| s.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" ")),
            g["rebuild"].as_array().map_or(String::new(), |s| s.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" "))
        ));
        r["soname"] = g;
    }
    Ok(r)
}

/// GitHub の aios (CI が重いパッケージを作って置くところ。.github/workflows/pkg.yml)
const RELEASES: &str = "https://api.github.com/repos/syui/aios/releases?per_page=100";

/// 取ってくる (止まったまま何も来なければ 60 秒で切り、続きから 10 回まで取りなおす。out は毎回あたらしいところ)
fn curl(url: &str, out: &Path) -> Result<(), String> {
    sh(Command::new("curl")
        .args(["-fsSL", "--connect-timeout", "30", "--speed-limit", "1000", "--speed-time", "60", "--retry", "10", "--retry-delay", "5", "--retry-all-errors", "-C", "-", "-o"])
        .arg(out)
        .arg(url))
}

/// GitHub のリリースの一覧から、NAME のパッケージのいちばん新しい版のもの: リリース pkg-NAME (いまの形) か、前の形の
/// NAME-VER-REL (NAME-foo-1.0-1 のような別のパッケージは、続きが数字でないので外れる)。版は入っているパッケージの
/// ファイルの名前から
fn newest_release<'a>(list: &'a [Value], name: &str) -> Option<&'a Value> {
    let prefix = format!("{}-", name);
    list.iter()
        .filter(|r| {
            r["tag_name"].as_str().is_some_and(|t| t.strip_prefix("pkg-") == Some(name) || t.strip_prefix(&prefix).is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()) && !v[..v.rfind('-').unwrap_or(0)].contains('-')))
        })
        .filter_map(|r| {
            let ver = r["assets"].as_array()?.iter().filter_map(|a| parse(a["name"].as_str()?)).find(|(n, _)| n == name)?.1;
            Some((ver, r))
        })
        .max_by(|a, b| crate::up::vercmp(&a.0, &b.0))
        .map(|(_, r)| r)
}

/// fetch NAME: CI が作ったリリース pkg-NAME (新しい版で置きかえていく) を取ってきて (SHA256SUMS を
/// 確かめる)、build と同じく repo/aarch64/KIND/ に置く。CI が版を上げていれば PKGBUILD もリリースのものにする (take_pkgbuild)。
/// 前の形のリリース NAME-VER-REL (版ごと) がのこっていれば、それもくらべていちばん新しい版のもの
pub fn fetch(root: &Path, name: &str) -> Result<Value, String> {
    use sha2::{Digest, Sha256};
    let (_, path) = crate::up::pkgbuilds(&root.join("pkg")).into_iter().find(|(n, _)| n == name).ok_or_else(|| format!("{}: no PKGBUILD", name))?;
    let kind = path.parent().and_then(|d| d.parent()).and_then(|d| d.file_name()).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = root.join("build/aish-pkg/fetch").join(name);
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    curl(RELEASES, &tmp.join("releases.json"))?;
    let list: Value = serde_json::from_str(&fs::read_to_string(tmp.join("releases.json")).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let rel = newest_release(list.as_array().ok_or("releases: not a list")?, name)
        .ok_or_else(|| format!("{}: no release pkg-{} (or {}-VER-REL) with its package on github.com/syui/aios", name, name, name))?;
    let tag = rel["tag_name"].as_str().unwrap_or("");
    let assets: BTreeMap<String, String> = rel["assets"].as_array().into_iter().flatten().filter_map(|a| Some((a["name"].as_str()?.to_string(), a["browser_download_url"].as_str()?.to_string()))).collect();
    let file = assets.keys().find(|f| parse(f).is_some_and(|(n, _)| n == name)).cloned().ok_or_else(|| format!("{}: no package in the release", tag))?;
    for f in [file.as_str(), "PKGBUILD", "SHA256SUMS"] {
        let url = assets.get(f).ok_or_else(|| format!("{}: no {} in the release", tag, f))?;
        curl(url, &tmp.join(f))?;
    }
    // SHA256SUMS: "SUM  release/FILE"
    let sums = fs::read_to_string(tmp.join("SHA256SUMS")).map_err(|e| e.to_string())?;
    for f in [file.as_str(), "PKGBUILD"] {
        let want = sums.lines().find_map(|l| l.split_once("  ").filter(|(_, p)| p.rsplit('/').next() == Some(f)).map(|(s, _)| s.to_string())).ok_or_else(|| format!("{}: not in SHA256SUMS", f))?;
        let got: String = Sha256::digest(fs::read(tmp.join(f)).map_err(|e| e.to_string())?).iter().map(|b| format!("{:02x}", b)).collect();
        if got != want {
            return Err(format!("{}: sha256 {} (SHA256SUMS says {})", f, got, want));
        }
    }
    let local = local_repo(root)?;
    let kdir = local.join(&kind);
    let _ = fs::create_dir_all(&kdir);
    let before = crate::test::find(root, name).map(|f| crate::embed::provides(root, &f));
    fs::copy(tmp.join(&file), kdir.join(&file)).map_err(|e| e.to_string())?;
    let have = crate::up::version(&path);
    let ver = parse(&file).map(|(_, v)| v).unwrap_or_default();
    let changed = take_pkgbuild(&have, &ver, fs::read(&path).ok() == fs::read(tmp.join("PKGBUILD")).ok());
    if changed {
        fs::copy(tmp.join("PKGBUILD"), &path).map_err(|e| e.to_string())?;
    }
    let _ = fs::remove_dir_all(&tmp);
    let mut r = settle(root, &kind, name, &file, before)?;
    r["release"] = json!(tag);
    r["pkgbuild"] = json!(if changed { path.strip_prefix(root).unwrap_or(&path).display().to_string() } else { String::new() });
    // settle の text (SONAME が変わったとき) はうしろに
    let more = r["text"].as_str().unwrap_or("").to_string();
    let note = match (changed, have.is_empty()) {
        (false, _) => String::new(),
        (true, true) => " (PKGBUILD updated)".to_string(),
        (true, false) => format!(" (PKGBUILD updated: {} → {})", have, ver),
    };
    r["text"] = json!(format!("{} → repo/aarch64/{}/{}{}\n{}", tag, kind, file, note, more));
    Ok(r)
}

/// fetch で、リリースの PKGBUILD で手元のものを置きかえるか。CI が版を上げたとき (パッケージの版 ver が手元の
/// PKGBUILD の版 have とちがうとき) だけ。同じ版なら手元のものをのこす (リリースのあとで、aarch64 の中身を変えない
/// 直し (x86_64 のことなど) をしていることがある)。have が "" (pkgver() で決めるもの) なら、ちがえば置きかえる。bin/cipkg.sh も同じ
fn take_pkgbuild(have: &str, ver: &str, same: bool) -> bool {
    !same && (have.is_empty() || have != ver)
}

/// push: ai/repo とくらべて、bin/gitea.sh repo で送る
pub fn push(root: &Path, force: bool) -> Result<Value, String> {
    let local = root.join("repo/aarch64");
    if !local.is_dir() {
        return Err("repo/aarch64: nothing built yet (pkg_build)".into());
    }
    // bin/publish.sh も aish-pkg push で送るので、同じ錠で 1 つずつ (いっしょに ai/repo の写しを書きかえないように。
    // 送っているあいだは pkg_build の置くところも待たせる)
    let _lock = lock(root)?;
    let cache = sync_cache(root)?;
    let theirs = packages(&cache.join("aarch64"));
    // ほかで送ったものを先に取りこむ (前は、ai/repo が進むたびに not tested や would be removed で止まり、手で
    // fetchpkg.sh して古いものを消し、aios.db を作りなおしていた)。force なら repo/aarch64 のまま (消すときなど)
    let mut adopted = Vec::new();
    if !force {
        let ours = packages(&local);
        let mut kinds = BTreeSet::new();
        for (key, mine, (tv, tf)) in adopt_plan(&theirs, &ours) {
            let kdir = local.join(&key.0);
            fs::create_dir_all(&kdir).map_err(|e| format!("{}: {}", kdir.display(), e))?;
            fs::copy(cache.join("aarch64").join(&key.0).join(tf), kdir.join(tf)).map_err(|e| format!("{}: {}", tf, e))?;
            // ここで確かめたものを置きかえたときは、そう言う (作りなおしたものが、ほかで送った版に負けた)
            let mut note = "";
            if let Some((_, f)) = mine {
                if crate::test::stamp(root, f).exists() {
                    note = "; the one tested here is older: pkg_edit rebuild to send it";
                }
                let _ = fs::remove_file(kdir.join(f));
            }
            kinds.insert(key.0.clone());
            adopted.push(format!("{}/{} {} → {} (from ai/repo{})", key.0, key.1, mine.map_or("-", |m| m.0.as_str()), tv, note));
        }
        for k in &kinds {
            sh(Command::new("bin/mkrepo.sh").arg(format!("repo/aarch64/{}", k)).current_dir(root))?;
        }
    }
    let ours = packages(&local);
    let mut changes = Vec::new();
    // 下がる・消えるもの。取りこんだあとはないので、force で送るときだけ
    let mut conflicts = Vec::new();
    for (key, (v, _)) in &ours {
        match theirs.get(key) {
            None => changes.push(format!("{}/{} {} (new)", key.0, key.1, v)),
            Some((tv, _)) if tv == v => {}
            Some((tv, _)) if crate::up::vercmp(v, tv).is_gt() => changes.push(format!("{}/{} {} → {}", key.0, key.1, tv, v)),
            Some((tv, _)) => conflicts.push(format!("{}/{} ai/repo has {}, here {} (older)", key.0, key.1, tv, v)),
        }
    }
    for (key, (tv, _)) in &theirs {
        if !ours.contains_key(key) {
            conflicts.push(format!("{}/{} {} is in ai/repo but not here (would be removed)", key.0, key.1, tv));
        }
    }
    // 変わるもののうち、pkg_test で確かめていないもの
    let untested: Vec<String> = ours
        .iter()
        .filter(|(key, (v, _))| theirs.get(*key).is_none_or(|(tv, _)| tv != v))
        .filter(|(_, (_, f))| !crate::test::stamp(root, f).exists())
        .map(|(key, (v, _))| format!("{}/{} {}", key.0, key.1, v))
        .collect();
    let mut r = json!({ "changes": changes, "conflicts": conflicts, "untested": untested, "adopted": adopted });
    let took: String = adopted.iter().map(|a| format!("{}\n", a)).collect();
    if changes.is_empty() && conflicts.is_empty() {
        r["text"] = json!(format!("{}ai/repo is up to date\n", took));
        return Ok(r);
    }
    if !untested.is_empty() && !force {
        return Err(format!("not tested: {} (pkg_test first, or force)", untested.join("; ")));
    }
    // 一覧はいつも作りなおす (取りこんでいるとちゅうで止められたあと、もういちど送ると、パッケージはみなあるのに
    // aios.db が古いまま出て、ap から見えなくなった)
    for k in ["rust", "c", "desktop", "lang"] {
        if local.join(k).is_dir() {
            sh(Command::new("bin/mkrepo.sh").arg(format!("repo/aarch64/{}", k)).current_dir(root))?;
        }
    }
    sh(Command::new("bin/gitea.sh").arg("repo").current_dir(root))?;
    // 写し (build/airepo) も送ったものに。送る前に取ってきたままだと、pkg_rebuild が送ったばかりの版をまだ ai/repo に
    // ないと見て、pkgrel を上げずに同じ版を作ってしまう (pkg_push も ap -Syu も変わったと見ない)。取れなくても送れてはいる
    let _ = sync_cache(root);
    let head = String::from_utf8_lossy(&Command::new("git").args(["ls-remote", AIREPO, "refs/heads/main"]).output().map_err(|e| e.to_string())?.stdout).split_whitespace().next().unwrap_or("").to_string();
    r["head"] = json!(head);
    r["text"] = json!(format!("{}{}\nai/repo: {}\n", took, changes.iter().chain(conflicts.iter()).cloned().collect::<Vec<_>>().join("\n"), &head[..head.len().min(7)]));
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(tag: &str, files: &[&str]) -> Value {
        json!({ "tag_name": tag, "assets": files.iter().map(|f| json!({ "name": f })).collect::<Vec<_>>() })
    }

    #[test]
    fn adopt_what_others_pushed() {
        let pk = |v: &[(&str, &str, &str)]| -> Pkgs { v.iter().map(|(n, ver, f)| (("rust".to_string(), n.to_string()), (ver.to_string(), f.to_string()))).collect() };
        let theirs = pk(&[
            ("aikernel", "0.0.1.r1479.g0b7d49e-1", "aikernel-new"),
            ("aish-sys", "0.0.1.r97.gb86a2d7-1", "aish-sys-new"),
            ("zlib", "1.4-3", "zlib-theirs"),
            ("curl", "8.24.0-1", "curl-theirs"),
            ("same", "1.0-1", "same"),
        ]);
        let ours = pk(&[
            // ほかで送った新しいもの: 取りこむ
            ("aikernel", "0.0.1.r1471.g6f0e1aa-1", "aikernel-old"),
            // ここで作ったものより ai/repo が新しい: これも取りこむ (送れば下がる)
            ("zlib", "1.4-2", "zlib-here"),
            // ここで作った新しいもの: のこして送る
            ("curl", "8.24.0-2", "curl-here"),
            ("same", "1.0-1", "same"),
            ("mine", "1.0-1", "mine"),
        ]);
        let plan: Vec<(&str, Option<&str>, &str)> = adopt_plan(&theirs, &ours).into_iter().map(|(k, o, t)| (k.1.as_str(), o.map(|o| o.1.as_str()), t.1.as_str())).collect();
        // ai/repo にあって手元にないもの (aish-sys) も
        assert_eq!(plan, [("aikernel", Some("aikernel-old"), "aikernel-new"), ("aish-sys", None, "aish-sys-new"), ("zlib", Some("zlib-here"), "zlib-theirs")]);
    }

    #[test]
    fn take_pkgbuild_only_when_ci_moved_the_version() {
        // 同じ版: 手元の PKGBUILD (あとで x86_64 を足したものなど) をのこす
        assert!(!take_pkgbuild("0.14.0-1", "0.14.0-1", false));
        // CI が版を上げた (latest) か、手元が先に進んでいる: リリースのものに
        assert!(take_pkgbuild("0.13.14-1", "0.14.0-1", false));
        assert!(take_pkgbuild("0.14.0-2", "0.14.0-1", false));
        // epoch も版のうち
        assert!(!take_pkgbuild("1:0.0.1-2", "1:0.0.1-2", false));
        // pkgver() で決めるもの (版がわからない): ちがえば置きかえる。同じなら何もしない
        assert!(take_pkgbuild("", "0.0.1.r3.gabc-1", false));
        assert!(!take_pkgbuild("", "0.0.1.r3.gabc-1", true));
        assert!(!take_pkgbuild("0.13.14-1", "0.14.0-1", true));
    }

    #[test]
    fn newest_release_takes_both_forms() {
        let list = vec![
            rel("firefox-158.0-1", &["firefox-158.0-1-aarch64.pkg.tar.zst", "PKGBUILD"]),
            rel("pkg-firefox", &["firefox-158.0.1-1-aarch64.pkg.tar.zst", "PKGBUILD"]),
            rel("firefox-esr-140.0-1", &["firefox-esr-140.0-1-aarch64.pkg.tar.zst"]),
            rel("latest", &["aios-aarch64.img.zst"]),
        ];
        assert_eq!(newest_release(&list, "firefox").unwrap()["tag_name"], "pkg-firefox");
        // 前の形のほうが新しい版なら、そちら (まだまとめていないとき)
        let list = vec![rel("pkg-uv", &["uv-0.13.4-2-aarch64.pkg.tar.zst"]), rel("uv-0.13.5-1", &["uv-0.13.5-1-aarch64.pkg.tar.zst"])];
        assert_eq!(newest_release(&list, "uv").unwrap()["tag_name"], "uv-0.13.5-1");
        // 別のパッケージ (firefox-esr) とイメージは取らない
        assert!(newest_release(&[rel("firefox-esr-140.0-1", &["firefox-esr-140.0-1-aarch64.pkg.tar.zst"])], "firefox").is_none());
        assert!(newest_release(&[rel("pkg-llvm", &["PKGBUILD"])], "llvm").is_none());
        // タグが NAME だけのもの (pkg- のない) は取らない
        assert!(newest_release(&[rel("uv", &["uv-0.13.5-1-aarch64.pkg.tar.zst"])], "uv").is_none());
    }
}
