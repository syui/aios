// パッケージの配布元の最新の版を見て (check)、PKGBUILD と .aios.json を書きかえる (edit)
//   どこを見るか (pkg/upstream.json) は check が作る。人は書かない。材料は 2 つ:
//     1. PKGBUILD の source が git (git+URL#tag=...) か GitHub / GitLab のリリースなら、そのリポジトリとタグの形
//     2. ほかは Arch の .nvchecker.toml (gitlab.archlinux.org の packaging/packages/NAME。Arch と名前が
//        ちがうものは PKGBUILD に _arch=NAME)
//     3. PKGBUILD に _latest_url と _latest_regex があれば、そのページから (手で確かめていたもの。ca-certificates)
//     4. source が #commit= (awk、tar、egl-headers) なら、そのリポジトリの最新のコミット (HEAD) とくらべる
//     5. download.gnome.org のもので Arch にないもの (atk) は、その cache.json から
//   npm で入れるもの (.aios.json の pkg.linux.npm に人が書いた pnpm など) は、npm の registry の dist-tags の latest と。
//   PKGBUILD に _npm=NAME があれば、そのパッケージの版が npm の NAME の版 (claude: post_install がその版を入れる)
//   最新はタグ (git ls-remote) か配布元のページ (nvchecker の regex) から。いまの pkgver とくらべる
//   見に行くものはみな GIVE_UP 秒で切る。しくじれば、source の tarball のディレクトリの一覧 (ftp.gnu.org/gnu/NAME/
//   など。ファイルの名前に $pkgver があるもの) からも見る (savannah の git は 500 を返したり、60 秒より長く何も
//   返さなかったりする)
// 自作のもの (0.0.1) は見ない。取ってくるのは git と fetch (なければ curl)
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// pkg の下に作るリスト
pub const FILE: &str = "upstream.json";
const ARCH: &str = "https://gitlab.archlinux.org/archlinux/packaging/packages";
/// いちどに見に行く数
const JOBS: usize = 8;
/// 1 つの配布元を待つ長さ (秒)
const GIVE_UP: u64 = 30;

/// cmd を動かして出力を取る。secs 秒で終わらなければ止めて Err (標準入力はつながない)
fn output_within(mut cmd: Command, secs: u64) -> Result<std::process::Output, String> {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    // 出力は別の糸で読む (タグの多いリポジトリはパイプがいっぱいになる)
    let read = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut b);
            }
            b
        })
    };
    let out = read(child.stdout.take().map(|x| Box::new(x) as Box<dyn Read + Send>));
    let err = read(child.stderr.take().map(|x| Box::new(x) as Box<dyn Read + Send>));
    let end = Instant::now() + Duration::from_secs(secs);
    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st;
        }
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("no answer in {} s", secs));
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    Ok(std::process::Output { status, stdout: out.join().unwrap_or_default(), stderr: err.join().unwrap_or_default() })
}

/// pkg/*/NAME/PKGBUILD (名前の順)
pub fn pkgbuilds(pkg: &Path) -> Vec<(String, PathBuf)> {
    let mut v = Vec::new();
    for repo in fs::read_dir(pkg).into_iter().flatten().flatten() {
        for d in fs::read_dir(repo.path()).into_iter().flatten().flatten() {
            let f = d.path().join("PKGBUILD");
            if f.is_file() {
                v.push((d.file_name().to_string_lossy().into_owned(), f));
            }
        }
    }
    v.sort();
    v
}

/// PKGBUILD の 1 つの変数 (NAME=値)。引用符はとる。展開はしない ($pkgver はタグの形として残したい)
pub fn scalar(text: &str, key: &str) -> Option<String> {
    let l = text.lines().find_map(|l| l.strip_prefix(&format!("{}=", key)))?;
    Some(l.trim().trim_matches(|c| c == '\'' || c == '"').to_string())
}

/// source=(...) の 1 つめ (name:: はとる)
fn first_source(text: &str) -> Option<String> {
    let start = text.find("\nsource=(")? + "\nsource=(".len();
    let body = &text[start..];
    let body = &body[..body.find(')')?];
    let s = body.split_whitespace().next()?.trim_matches(|c| c == '\'' || c == '"');
    Some(s.rsplit_once("::").map_or(s, |(_, u)| u).to_string())
}

/// / で分ける (${pkgver//./_} の中の / では分けない。expat のタグ R_${pkgver//./_} が R_${pkgver になっていた)
fn segs(s: &str) -> Vec<&str> {
    let (mut out, mut depth, mut start) = (Vec::new(), 0usize, 0);
    for (i, c) in s.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            '/' if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// source からリポジトリとタグの形。#commit= なら Err("commit")
fn from_source(src: &str) -> Result<Option<(String, String)>, String> {
    if let Some(rest) = src.strip_prefix("git+") {
        let (url, frag) = rest.split_once('#').unwrap_or((rest, ""));
        return match frag.split_once('=') {
            Some(("tag", t)) => Ok(Some((url.to_string(), t.to_string()))),
            Some(("commit", _)) => Err("commit".into()),
            _ => Ok(None),
        };
    }
    // https://github.com/O/R/releases/download/TAG/FILE
    if let Some(rest) = src.strip_prefix("https://github.com/") {
        let p = segs(rest);
        if p.len() > 5 && p[2] == "releases" && p[3] == "download" {
            return Ok(Some((format!("https://github.com/{}/{}.git", p[0], p[1]), p[4].to_string())));
        }
    }
    // https://gitlab.HOST/PROJECT/-/releases/TAG/downloads/FILE
    if src.starts_with("https://gitlab.")
        && let Some((proj, rest)) = src.split_once("/-/releases/")
    {
        return Ok(segs(rest).first().map(|t| (format!("{}.git", proj), t.to_string())));
    }
    Ok(None)
}

/// タグの形 (PKGBUILD の書き方: $pkgver ${pkgver} ${pkgver//./_}) を正規表現に。
/// 版の字は数と英字と . (//./_ なら _)。pkgver を使っていなければ None
fn template_regex(t: &str) -> Option<(String, bool)> {
    let forms = [("${pkgver//./_}", true), ("${pkgver}", false), ("$pkgver", false)];
    let (pat, under) = forms.iter().find(|(p, _)| t.contains(p))?;
    let (a, b) = t.split_once(pat)?;
    let ver = if *under { "([0-9][0-9A-Za-z_]*)" } else { "([0-9][0-9A-Za-z.]*)" };
    if b.contains('$') || a.contains('$') {
        return None;
    }
    Some((format!("^{}{}{}$", regex::escape(a), ver, regex::escape(b)), *under))
}

/// 2 つめの見かた: source の tarball のあるディレクトリの一覧 (https://ftp.gnu.org/gnu/diffutils/ の
/// diffutils-3.12.tar.xz など)。ディレクトリに $ がなく、ファイルの名前に $pkgver があるものだけ
fn listing(src: &str) -> Option<Map<String, Value>> {
    if !src.starts_with("https://") && !src.starts_with("http://") {
        return None;
    }
    let (dir, file) = src.rsplit_once('/')?;
    if dir.contains('$') || dir.matches('/').count() < 3 {
        return None;
    }
    let (re, under) = template_regex(file)?;
    if under {
        return None;
    }
    // ページの中の名前なので、はじめと終わりの印はとる (diffutils-3.12.tar.xz.sig も同じ版)
    let re = re.trim_start_matches('^').trim_end_matches('$');
    let mut m = Map::new();
    m.insert("source".into(), json!("regex"));
    m.insert("url".into(), json!(format!("{}/", dir)));
    m.insert("regex".into(), json!(re));
    Some(m)
}

/// .nvchecker.toml の最初の表を読む (使うのは文字と真偽だけ)
fn parse_toml(text: &str) -> Option<Map<String, Value>> {
    let mut m = Map::new();
    let mut seen = false;
    for l in text.lines() {
        let l = l.trim();
        if l.starts_with('[') {
            if seen {
                break;
            }
            seen = true;
            continue;
        }
        if !seen || l.is_empty() || l.starts_with('#') {
            continue;
        }
        let Some((k, v)) = l.split_once('=') else { continue };
        let v = v.trim();
        let val = if let Some(s) = v.strip_prefix('\'') {
            json!(s[..s.find('\'').unwrap_or(s.len())])
        } else if let Some(s) = v.strip_prefix('"') {
            // "..." は \\ と \" をもどす
            let mut out = String::new();
            let mut it = s.chars();
            while let Some(c) = it.next() {
                match c {
                    '"' => break,
                    '\\' => out.extend(it.next()),
                    c => out.push(c),
                }
            }
            json!(out)
        } else if v == "true" || v == "false" {
            json!(v == "true")
        } else {
            continue;
        };
        m.insert(k.trim().to_string(), val);
    }
    seen.then_some(m)
}

/// url の中身 (fetch か curl)
pub fn get(url: &str) -> Result<String, String> {
    let cmd = if Command::new("fetch").arg("--help").output().is_ok() {
        let mut c = Command::new("fetch");
        c.args([url, "-o", "-"]);
        c
    } else {
        let mut c = Command::new("curl");
        c.args(["-fsSL", "-m", &GIVE_UP.to_string(), url]);
        c
    };
    let out = output_within(cmd, GIVE_UP + 5).map_err(|e| format!("{}: {}", url, e))?;
    if !out.status.success() {
        return Err(format!("{}: {}", url, String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// リポジトリのタグ
fn tags(git: &str) -> Result<Vec<String>, String> {
    let mut cmd = Command::new("git");
    cmd.args(["ls-remote", "--tags", "--refs", git]).env("GIT_TERMINAL_PROMPT", "0");
    let out = output_within(cmd, GIVE_UP).map_err(|e| format!("git ls-remote {}: {}", git, e))?;
    if !out.status.success() {
        return Err(format!("git ls-remote {}: {}", git, String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.split_once("refs/tags/").map(|(_, t)| t.to_string())).collect())
}

/// 1 つのパッケージをどこで見るか ({name, ...})。見ないものは skip に理由。いまの版は入れない
/// (pkg_edit で上げると古くなる。くらべるときは PKGBUILD を読む)
fn rule(name: &str, path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap_or_default();
    let pkgver = scalar(&text, "pkgver").unwrap_or_default();
    let mut r = json!({ "name": name });
    // 自作のもの: 版がちょうど 0.0.1 (pkgver() でビルドのときに決めるものも)、ソースがない、git.syui.ai のもの。
    // egl-headers (_commit と 0.0.1.YYYYMMDD) のように、よそのものをコミットで決めているものは見る
    let src = first_source(&text).unwrap_or_default();
    if pkgver == "0.0.1" || (src.is_empty() && scalar(&text, "_arch").is_none() && scalar(&text, "_latest_url").is_none()) || src.contains("git.syui.ai") {
        r["skip"] = json!("aios");
        return r;
    }
    // 3. PKGBUILD に書いた見方 (_latest_url と _latest_regex。グループはつなげる: 2026-09-25 → 20260925)
    if let (Some(url), Some(re)) = (scalar(&text, "_latest_url"), scalar(&text, "_latest_regex")) {
        r["from"] = json!("pkgbuild");
        r["nvchecker"] = json!({ "source": "regex", "url": url, "regex": re, "join": true });
        return r;
    }
    match first_source(&text).map(|s| from_source(&s)) {
        // 4. コミットで決めているもの: リポジトリの HEAD とくらべる
        Some(Err(e)) if e == "commit" => {
            let src = first_source(&text).unwrap_or_default();
            let url = src.trim_start_matches("git+").split('#').next().unwrap_or("").to_string();
            r["from"] = json!("commit");
            r["git"] = json!(url);
            return r;
        }
        Some(Err(e)) => {
            r["skip"] = json!(e);
            return r;
        }
        Some(Ok(Some((git, tag)))) => {
            let Some((re, under)) = template_regex(&tag) else {
                // ほかの変数の版 (libunwind の $_llvm) で取ってくるもの。その変数のほうを見る
                r["skip"] = json!(format!("the source tag {} does not use pkgver", tag));
                return r;
            };
            r["from"] = json!("pkgbuild");
            r["git"] = json!(git);
            r["tag"] = json!(re);
            if under {
                r["under"] = json!(true);
            }
            return r;
        }
        _ => {}
    }
    let arch = scalar(&text, "_arch").unwrap_or_else(|| name.to_string());
    match get(&format!("{}/{}/-/raw/main/.nvchecker.toml", ARCH, arch)).ok().and_then(|t| parse_toml(&t)) {
        Some(m) if m.get("source").and_then(|v| v.as_str()) == Some("manual") => r["skip"] = json!(format!("arch {} checks it by hand", arch)),
        Some(m) => {
            r["from"] = json!(format!("arch:{}", arch));
            r["nvchecker"] = Value::Object(m);
        }
        None => {
            // 5. download.gnome.org/sources/NAME/ のものは、その cache.json (ファイルの一覧) から
            let gnome = first_source(&text).and_then(|s| s.strip_prefix("https://download.gnome.org/sources/").and_then(|x| x.split('/').next()).map(String::from));
            match gnome {
                Some(g) => {
                    r["from"] = json!("gnome");
                    r["nvchecker"] = json!({ "source": "regex", "url": format!("https://download.gnome.org/sources/{}/cache.json", g), "regex": format!("{}-([0-9]+\\.[0-9]+(?:\\.[0-9]+)?)\\.tar", regex::escape(&g)) });
                }
                None => r["skip"] = json!(format!("no git source in the PKGBUILD, and no .nvchecker.toml for arch {}", arch)),
            }
        }
    }
    r
}

/// 名前ごとに f を JOBS 本ずつ並べて動かす (順番はそのまま)
pub(crate) fn par<T: Send, R: Send>(items: Vec<T>, f: impl Fn(T) -> R + Sync) -> Vec<R> {
    let items: std::sync::Mutex<Vec<(usize, T)>> = std::sync::Mutex::new(items.into_iter().enumerate().collect());
    let out = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..JOBS {
            s.spawn(|| {
                while let Some((i, t)) = {
                    items.lock().unwrap().pop()
                } {
                    let r = f(t);
                    out.lock().unwrap().push((i, r));
                }
            });
        }
    });
    let mut out = out.into_inner().unwrap();
    out.sort_by_key(|x| x.0);
    out.into_iter().map(|x| x.1).collect()
}

/// pkg/upstream.json を作る (名前を渡せばそれだけ作りなおす)
pub fn upstream(pkg: &Path, only: &[String]) -> Result<Vec<Value>, String> {
    let file = pkg.join(FILE);
    let mut old: Vec<Value> = fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let todo: Vec<(String, PathBuf)> = pkgbuilds(pkg).into_iter().filter(|(n, _)| only.is_empty() || only.contains(n)).collect();
    if todo.is_empty() {
        return Err("no such package".into());
    }
    let new = par(todo, |(n, p)| rule(&n, &p));
    old.retain(|o| !new.iter().any(|n| n["name"] == o["name"]) && pkgbuilds(pkg).iter().any(|(n, _)| o["name"] == n.as_str()));
    old.extend(new.iter().cloned());
    write_rules(&file, old)?;
    Ok(new)
}

/// 前に入れていた、いまの PKGBUILD の値の写し (pkg_edit で上げると古くなる。くらべるときは PKGBUILD を読む)
const STALE_KEYS: [&str; 2] = ["pkgver", "commit"];

/// upstream.json を書く (名前の順に 1 行ずつ)。STALE_KEYS は落とす
fn write_rules(file: &Path, mut rules: Vec<Value>) -> Result<(), String> {
    for r in rules.iter_mut() {
        if let Some(m) = r.as_object_mut() {
            for k in STALE_KEYS {
                m.remove(k);
            }
        }
    }
    rules.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let mut text = String::from("[\n");
    for (i, r) in rules.iter().enumerate() {
        text.push_str(&format!("  {}{}\n", r, if i + 1 < rules.len() { "," } else { "" }));
    }
    text.push_str("]\n");
    fs::write(file, text).map_err(|e| format!("{}: {}", file.display(), e))
}

/// upstream.json を読む。まだないもの (と refresh なら only か全部) は作ってから
fn rules(pkg: &Path, only: &[String], refresh: bool) -> Result<Vec<Value>, String> {
    let read = || -> Vec<Value> { fs::read_to_string(pkg.join(FILE)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default() };
    let have = read();
    let missing: Vec<String> = pkgbuilds(pkg).into_iter().map(|(n, _)| n).filter(|n| !have.iter().any(|r| r["name"] == n.as_str())).collect();
    if refresh {
        upstream(pkg, only)?;
    } else if !missing.is_empty() {
        upstream(pkg, &missing)?;
    } else if have.iter().any(|r| STALE_KEYS.iter().any(|k| r.get(*k).is_some())) {
        // 前の形 (pkgver や commit つき) なら、それを落として書きなおす (ネットは見ない)
        write_rules(&pkg.join(FILE), have)?;
    }
    Ok(read())
}

/// 版をくらべる (pacman の vercmp と同じ考え: 数と英字のかたまりごと、数は数として)
/// pkgver-pkgrel のときは pkgver どうし、そのあと pkgrel (157.0.1-1 > 157.0-3)
pub fn vercmp(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.rsplit_once('-'), b.rsplit_once('-')) {
        (Some((av, ar)), Some((bv, br))) => vercmp_part(av, bv).then_with(|| vercmp_part(ar, br)),
        _ => vercmp_part(a, b),
    }
}

fn vercmp_part(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    let seg = |s: &str| -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        let mut cur = String::new();
        for c in s.chars() {
            let same = cur.chars().last().is_some_and(|l| l.is_ascii_digit() == c.is_ascii_digit());
            if !c.is_ascii_alphanumeric() {
                if !cur.is_empty() {
                    v.push(std::mem::take(&mut cur));
                }
            } else if cur.is_empty() || same {
                cur.push(c);
            } else {
                v.push(std::mem::replace(&mut cur, c.to_string()));
            }
        }
        if !cur.is_empty() {
            v.push(cur);
        }
        v
    };
    let (x, y) = (seg(a), seg(b));
    for (p, q) in x.iter().zip(y.iter()) {
        let o = match (p.parse::<u64>(), q.parse::<u64>()) {
            (Ok(m), Ok(n)) => m.cmp(&n),
            (Ok(_), Err(_)) => Greater,
            (Err(_), Ok(_)) => Less,
            _ => p.cmp(q),
        };
        if o != Equal {
            return o;
        }
    }
    // 長いほうが新しい: 1.2 < 1.2.1、3.7 < 3.7c、10.5 < 10.5p1 (rc や beta は先にとばしている)
    x.len().cmp(&y.len())
}

/// 出たばかりのもの (rc beta ...) はとばす
fn prerelease(v: &str) -> bool {
    let l = v.to_ascii_lowercase();
    ["rc", "alpha", "beta", "pre", "dev", "snapshot"].iter().any(|w| l.contains(w))
}

/// Python の置きかえ (\1) を Rust の regex の形 (${1}) に
fn py_repl(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\\' && it.peek().is_some_and(|d| d.is_ascii_digit()) {
            out.push_str(&format!("${{{}}}", it.next().unwrap_or('0')));
        } else if c == '$' {
            out.push_str("$$");
        } else {
            out.push(c);
        }
    }
    out
}

fn full(re: &str) -> Result<regex::Regex, String> {
    regex::Regex::new(&format!("^(?:{})$", re)).map_err(|e| format!("regex {:?}: {}", re, e))
}

/// nvchecker の書き方で、いちばん新しい版
fn nvchecker(m: &Map<String, Value>) -> Result<String, String> {
    let s = |k: &str| m.get(k).and_then(|v| v.as_str());
    let raw: Vec<String> = match s("source").unwrap_or("") {
        "git" => tags(s("git").ok_or("git: no url")?)?,
        "github" => tags(&format!("https://github.com/{}.git", s("github").ok_or("github: no repo")?))?,
        "gitlab" => tags(&format!("https://{}/{}.git", s("host").unwrap_or("gitlab.com"), s("gitlab").ok_or("gitlab: no repo")?))?,
        "regex" => {
            let page = get(s("url").ok_or("regex: no url")?)?;
            let re = regex::Regex::new(s("regex").ok_or("regex: no regex")?).map_err(|e| e.to_string())?;
            if m.get("join").and_then(|v| v.as_bool()) == Some(true) {
                // グループをみなつなげる (cacert-2026-09-25.pem → 20260925)
                re.captures_iter(&page).map(|c| if c.len() > 1 { c.iter().skip(1).flatten().map(|x| x.as_str()).collect::<String>() } else { c[0].to_string() }).collect()
            } else {
                re.captures_iter(&page).filter_map(|c| c.get(1).or(c.get(0)).map(|x| x.as_str().to_string())).collect()
            }
        }
        other => return Err(format!("nvchecker source {:?} is not supported", other)),
    };
    let inc = s("include_regex").map(full).transpose()?;
    let exc = s("exclude_regex").map(full).transpose()?;
    let ignored: Vec<&str> = s("ignored").unwrap_or("").split_whitespace().collect();
    let from = s("from_pattern").map(regex::Regex::new).transpose().map_err(|e| e.to_string())?;
    let mut vs = Vec::new();
    for t in raw {
        if inc.as_ref().is_some_and(|r| !r.is_match(&t)) || exc.as_ref().is_some_and(|r| r.is_match(&t)) || ignored.contains(&t.as_str()) {
            continue;
        }
        let mut v = t.clone();
        // nvchecker と同じく、prefix はついていればとる (なければそのまま)
        if let Some(x) = s("prefix").and_then(|p| v.strip_prefix(p)) {
            v = x.to_string();
        }
        // nvchecker と同じく、合わなければそのまま
        if let Some(f) = &from {
            v = f.replace_all(&v, py_repl(s("to_pattern").unwrap_or(""))).into_owned();
        }
        // 版らしいものだけ (数で始まり、- や空白がない。node-v26.10.0-linux-x64-musl の -linux... は落とす)
        if v.starts_with(|c: char| c.is_ascii_digit()) && v.chars().all(|c| c.is_ascii_alphanumeric() || "._+".contains(c)) && !prerelease(&v) {
            vs.push(v);
        }
    }
    vs.into_iter().max_by(|a, b| vercmp(a, b)).ok_or_else(|| "no version found".into())
}

/// リポジトリの HEAD (既定のブランチの最新のコミット)
fn head(git: &str) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.args(["ls-remote", git, "HEAD"]).env("GIT_TERMINAL_PROMPT", "0");
    let out = output_within(cmd, GIVE_UP).map_err(|e| format!("git ls-remote {}: {}", git, e))?;
    String::from_utf8_lossy(&out.stdout).split_whitespace().next().filter(|h| h.len() == 40).map(String::from).ok_or_else(|| format!("git ls-remote {} HEAD: no answer", git))
}

/// upstream.json の 1 つの行から、いちばん新しい版
pub fn latest(r: &Value) -> Result<String, String> {
    if r["from"] == "commit" {
        return head(r["git"].as_str().unwrap_or(""));
    }
    if let Some(m) = r["nvchecker"].as_object() {
        return nvchecker(m);
    }
    let git = r["git"].as_str().ok_or("no rule")?;
    let re = regex::Regex::new(r["tag"].as_str().unwrap_or("")).map_err(|e| e.to_string())?;
    let under = r["under"] == true;
    tags(git)?
        .iter()
        .filter_map(|t| re.captures(t).and_then(|c| c.get(1)).map(|v| if under { v.as_str().replace('_', ".") } else { v.as_str().to_string() }))
        .filter(|v| !prerelease(v))
        .max_by(|a, b| vercmp(a, b))
        .ok_or_else(|| "no matching tag".into())
}

/// check: upstream.json と、いまの PKGBUILD の pkgver をくらべる
pub fn check(pkg: &Path, only: &[String], refresh: bool) -> Result<Vec<Value>, String> {
    let rules = rules(pkg, if refresh { only } else { &[] }, refresh)?;
    // いまの PKGBUILD の pkgver と _commit (pkg_edit で上げたら、すぐにそれとくらべる)
    let mut srcs = std::collections::HashMap::new();
    let (now, pins): (std::collections::HashMap<String, String>, std::collections::HashMap<String, String>) =
        pkgbuilds(pkg)
            .into_iter()
            .map(|(n, p)| {
                let text = fs::read_to_string(&p).unwrap_or_default();
                let v = scalar(&text, "pkgver").unwrap_or_default();
                let v = if v.contains('$') { expand_var(p.parent().unwrap_or(Path::new(".")), &text, "pkgver") } else { v };
                if first_source(&text).is_some() {
                    srcs.insert(n.clone(), (p.parent().unwrap_or(Path::new(".")).to_path_buf(), text.clone()));
                }
                ((n.clone(), v), (n, scalar(&text, "_commit").unwrap_or_default()))
            })
            .unzip();
    let todo: Vec<Value> = rules.into_iter().filter(|r| r.get("skip").is_none() && (only.is_empty() || only.iter().any(|o| r["name"] == o.as_str()))).collect();
    let mut rs = par(todo, |r| {
        let name = r["name"].as_str().unwrap_or("").to_string();
        let cur = now.get(&name).cloned().unwrap_or_default();
        // しくじれば、source の tarball のディレクトリの一覧から (コミットで決めているものはしない)
        let mut via = None;
        let got = match latest(&r) {
            Err(e) if r["from"] != "commit" => match srcs.get(&name).and_then(|(_, t)| first_source(t)).and_then(|s| listing(&s)) {
                Some(m) => match nvchecker(&m) {
                    Ok(v) => {
                        via = Some(json!({ "listing": m["url"], "because": e }));
                        Ok(v)
                    }
                    Err(e2) => Err(format!("{}; the file list {}: {}", e, m["url"].as_str().unwrap_or(""), e2)),
                },
                None => Err(e),
            },
            x => x,
        };
        let mut out = match got {
            // コミットで決めているもの: HEAD が PKGBUILD の _commit とちがえば新しい
            Ok(h) if r["from"] == "commit" => {
                let pinned = pins.get(&name).map(String::as_str).unwrap_or("");
                json!({ "name": name, "pkgver": cur, "latest": format!("commit {}", &h[..7]), "commit": h, "new": !pinned.is_empty() && !h.starts_with(pinned) && !pinned.starts_with(&h) })
            }
            Ok(v) => {
                let new = vercmp(&v, &cur).is_gt();
                let mut o = json!({ "name": name, "pkgver": cur, "latest": v, "new": new });
                // タグだけ先に出て、配る tarball がまだないもの (xkeyboard-config 2.49): 新しい版の source を 1 バイト取ってみる
                if new
                    && let Some((dir, text)) = srcs.get(&name)
                    && first_sum(text).is_some_and(|s| s != "SKIP")
                    && let Ok(url) = expand_source(dir, &set(text, "pkgver", &v))
                    && let Some(code @ (404 | 410)) = http_status(&url)
                {
                    o["not_out"] = json!(format!("{} {}", code, url));
                }
                o
            }
            Err(e) => json!({ "name": name, "pkgver": cur, "error": e }),
        };
        if let Some(v) = via {
            out["via"] = v;
        }
        out
    });
    // しくじったもの (配布元が切れたなど) は、一覧の前の値を残す
    let seen: std::collections::HashMap<String, String> = rs.iter().filter_map(|r| Some((r["name"].as_str()?.to_string(), r["latest"].as_str()?.to_string()))).collect();
    overview(pkg, &seen);
    // npm で入れるもの (パッケージの版にしているもの (_npm) は、そのパッケージのほうで見る)
    let root = pkg.parent().unwrap_or(Path::new("."));
    let tracked = npm_tracked(pkg);
    let npm: Vec<(String, String, String)> = npm_list(root).into_iter().filter(|(n, _, _)| !tracked.contains(n) && (only.is_empty() || only.contains(n))).collect();
    rs.extend(par(npm, |(n, v, _)| match npm_latest(&n) {
        Ok(l) => json!({ "name": n, "pkgver": v, "latest": l, "new": vercmp(&l, &v).is_gt(), "kind": "npm" }),
        Err(e) => json!({ "name": n, "pkgver": v, "error": e, "kind": "npm" }),
    }));
    Ok(rs)
}

/// .aios.json の pkg.linux.npm (人が書く): (名前, 版, うしろの書きそえ (" (ap -S claude)" など))
pub fn npm_list(root: &Path) -> Vec<(String, String, String)> {
    let v: Value = fs::read_to_string(root.join(".aios.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    v["pkg"]["linux"]["npm"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(n, x)| {
            let s = x.as_str()?;
            let (ver, rest) = s.split_once(' ').unwrap_or((s, ""));
            Some((n.clone(), ver.to_string(), if rest.is_empty() { String::new() } else { format!(" {}", rest) }))
        })
        .collect()
}

/// npm で入れるもののみな (名前, 版): .aios.json の pkg.linux.npm (人が書く、PKGBUILD のないもの) と、PKGBUILD に
/// _npm=NAME と書いたもの (版はパッケージの版)。npm の advisories とくらべる (vuln.rs)
pub fn npm_installed(root: &Path) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = npm_list(root).into_iter().map(|(n, ver, _)| (n, ver)).collect();
    for (_, p) in pkgbuilds(&root.join("pkg")) {
        let t = fs::read_to_string(&p).unwrap_or_default();
        let Some(n) = scalar(&t, "_npm") else { continue };
        let ver = scalar(&t, "pkgver").unwrap_or_default();
        let ver = if ver.contains('$') { expand_var(p.parent().unwrap_or(Path::new(".")), &t, "pkgver") } else { ver };
        v.retain(|(x, _)| *x != n);
        v.push((n, ver));
    }
    v
}

/// PKGBUILD に _npm=NAME と書いたもの (パッケージの版が npm の NAME の版) の NAME
fn npm_tracked(pkg: &Path) -> Vec<String> {
    pkgbuilds(pkg).iter().filter_map(|(_, p)| scalar(&fs::read_to_string(p).unwrap_or_default(), "_npm")).collect()
}

/// npm の registry の latest (dist-tags。npm install -g NAME が入れるもの)
fn npm_latest(name: &str) -> Result<String, String> {
    let url = format!("https://registry.npmjs.org/-/package/{}/dist-tags", name.replace('/', "%2f"));
    let v: Value = serde_json::from_str(&get(&url)?).map_err(|e| format!("{}: {}", url, e))?;
    v["latest"].as_str().map(String::from).ok_or_else(|| format!("{}: no latest", url))
}

/// .aios.json の pkg.linux.npm の NAME の版を ver に (書きそえはそのまま)。NAME がなければ false
fn npm_set(root: &Path, name: &str, ver: &str) -> Result<bool, String> {
    let Some((_, _, rest)) = npm_list(root).into_iter().find(|(n, _, _)| n == name) else { return Ok(false) };
    aios_json(&root.join(".aios.json"), name, &format!("{}{}", ver, rest))
}

/// npm で入れるもの (PKGBUILD がない): .aios.json の版を npm の latest (か ver) に
fn edit_npm(root: &Path, name: &str, old: &str, ver: Option<&str>) -> Result<Value, String> {
    let ver = match ver {
        Some(v) => v.to_string(),
        None => npm_latest(name)?,
    };
    if !ver.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c)) {
        return Err(format!("{}: bad version", ver));
    }
    let mut r = json!({ "name": name, "from": old, "to": ver, "kind": "npm", "files": [] });
    if ver == old {
        r["same"] = json!(true);
    } else if npm_set(root, name, &ver)? {
        r["files"] = json!([".aios.json"]);
    }
    Ok(r)
}

/// 一覧に作るファイル: 1 つのパッケージに 1 行で name type src now latest (リポジトリには入れない: name と type と
/// src と now は PKGBUILD から、latest は check の見たもので、CI の毎日の報告にもある)
pub const OVERVIEW: &str = "pkg.json";

/// 一覧のファイル (ROOT/build/aish-pkg/pkg.json)。pkg は ROOT/pkg
pub fn overview_file(pkg: &Path) -> PathBuf {
    pkg.parent().unwrap_or(pkg).join("build").join("aish-pkg").join(OVERVIEW)
}

/// 一覧 (build/aish-pkg/pkg.json) を作りなおす。latest は seen (いま見たもの) か、前のファイルのもの (known_latest)
pub fn overview(pkg: &Path, seen: &std::collections::HashMap<String, String>) {
    let file = overview_file(pkg);
    if let Some(d) = file.parent() {
        let _ = fs::create_dir_all(d);
    }
    let old: Vec<Value> = fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let rules: Vec<Value> = fs::read_to_string(pkg.join(FILE)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let items = pkgbuilds(pkg);
    let rows: Vec<Vec<(&str, String)>> = par(items, |(name, path)| {
        let text = fs::read_to_string(&path).unwrap_or_default();
        let dir = path.parent().unwrap_or(Path::new("."));
        let ty = dir.parent().and_then(|d| d.file_name()).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
        let src = if first_source(&text).is_some() { expand_source(dir, &text).unwrap_or_default() } else { String::new() };
        let prev = seen.get(&name).cloned().or_else(|| old.iter().find(|o| o["name"] == name.as_str()).and_then(|o| o["latest"].as_str().map(String::from))).unwrap_or_default();
        let now = scalar(&text, "pkgver").unwrap_or_default();
        let now = if now.contains('$') { expand_var(dir, &text, "pkgver") } else { now };
        let latest = known_latest(rules.iter().find(|r| r["name"] == name.as_str()), prev, &now);
        vec![("name", name), ("type", ty), ("src", src), ("now", now), ("latest", latest)]
    });
    // 列をそろえる: "key": "value", のかたまりを、列ごとにいちばん長いものの幅に
    let cells: Vec<Vec<String>> = rows.iter().map(|r| r.iter().map(|(k, v)| format!("{}: {}", json!(k), json!(v))).collect()).collect();
    let n = cells.first().map_or(0, |c| c.len());
    let w: Vec<usize> = (0..n).map(|i| cells.iter().map(|c| c[i].chars().count()).max().unwrap_or(0)).collect();
    let mut text = String::from("[\n");
    for (j, c) in cells.iter().enumerate() {
        let mut line = String::from("  {");
        for (i, cell) in c.iter().enumerate() {
            if i + 1 < n {
                line.push_str(&format!("{},{}", cell, " ".repeat(w[i] - cell.chars().count() + 1)));
            } else {
                line.push_str(cell);
            }
        }
        line.push('}');
        if j + 1 < cells.len() {
            line.push(',');
        }
        text.push_str(&line);
        text.push('\n');
    }
    text.push_str("]\n");
    let _ = fs::write(&file, text);
    if let Some(root) = pkg.parent() {
        let _ = aios_sync(root);
    }
}

/// 一覧の latest: 見ないもの (upstream.json の skip) は (aios) などの印。コミットで決めているものは見たときのまま。
/// ほかは見たときの最新か、PKGBUILD の版のほうが新しければその版 (配布元のいちばん新しいものは、少なくとも
/// パッケージにした版。手や pkg_edit で上げたあとも、足したばかりでまだ見ていないものも、latest < now や空にならない)
fn known_latest(rule: Option<&Value>, prev: String, now: &str) -> String {
    if let Some(why) = rule.and_then(|r| r["skip"].as_str()) {
        let short = if why == "aios" { "aios" } else if why.contains("pkgver") { "follows another version" } else if why.contains("by hand") { "manual" } else { "no upstream" };
        return format!("({})", short);
    }
    if rule.is_some_and(|r| r["from"] == "commit") || now.is_empty() {
        return prev;
    }
    // 前の印 ((aios) など) は、いまは見るものなら捨てる
    let prev = if prev.starts_with('(') { String::new() } else { prev };
    if prev.is_empty() || vercmp(now, &prev).is_gt() { now.to_string() } else { prev }
}

/// .aios.json の kernel と pkg を本物から作りなおす (ほかのキーは人が書くので、文字のまま残す):
///   pkg     pkg/KIND/NAME/PKGBUILD の版を、組 (自作のもの = upstream.json の skip が aios なら "aios"、ほかは "linux") と
///           種類ごとに、名前の順で 1 行に 1 つ。npm と uv は人が書いたものを残す。"only" は、片方の CPU だけのもの
///   kernel  kernel/kernel.json の driver を種類 (class) ごとに、どこで確かめたか (tested) と。quirk は名前
/// 変えた名前を返す (そろっているかは test/aios-json.py と test/kernel-json.py が CI で見る)
pub fn aios_sync(root: &Path) -> Result<Vec<String>, String> {
    let path = root.join(".aios.json");
    let Ok(old) = fs::read_to_string(&path) else { return Ok(vec![]) };
    let json: Value = serde_json::from_str(&old).map_err(|e| format!(".aios.json: {}", e))?;
    let mut text = old.clone();
    let mut changed = std::collections::BTreeSet::new();
    let mut put = |key: &str, new: Value| -> Result<(), String> {
        text = json_put(&text, key, &new).ok_or_else(|| format!(".aios.json: no {} to rewrite", key))?;
        changed.extend(differ(&json[key], &new));
        Ok(())
    };
    if json["pkg"].is_object() {
        put("pkg", pkg_map(root, &json))?;
    }
    if json["kernel"].is_object()
        && let Ok(t) = fs::read_to_string(root.join(KERNEL))
    {
        let parts: Vec<Value> = serde_json::from_str(&t).map_err(|e| format!("{}: {}", KERNEL, e))?;
        put("kernel", kernel_map(&parts))?;
    }
    if text == old {
        return Ok(vec![]);
    }
    serde_json::from_str::<Value>(&text).map_err(|e| format!(".aios.json: would break: {}", e))?;
    fs::write(&path, touch(&text)?).map_err(|e| e.to_string())?;
    // 並びや形だけがちがった
    if changed.is_empty() {
        changed.insert("layout".into());
    }
    Ok(changed.into_iter().collect())
}

/// カーネルの部品の地図
const KERNEL: &str = "kernel/kernel.json";

/// .aios.json の pkg (いまの json の npm と uv は残す)
fn pkg_map(root: &Path, json: &Value) -> Value {
    let pkg = root.join("pkg");
    let own: Vec<String> = fs::read_to_string(pkg.join(FILE)).ok().and_then(|t| serde_json::from_str::<Vec<Value>>(&t).ok()).unwrap_or_default().iter().filter(|r| r["skip"] == "aios").filter_map(|r| r["name"].as_str().map(String::from)).collect();
    let mut out = json!({ "aios": {}, "linux": {} });
    for g in ["aios", "linux"] {
        for k in ["npm", "uv"] {
            if json["pkg"][g][k].is_object() {
                out[g][k] = json["pkg"][g][k].clone();
            }
        }
    }
    let builds = pkgbuilds(&pkg);
    for (name, p) in &builds {
        let dir = p.parent().unwrap_or(Path::new("."));
        let kind = dir.parent().and_then(|d| d.file_name()).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
        if !["rust", "c", "desktop", "lang"].contains(&kind.as_str()) {
            continue;
        }
        let t = fs::read_to_string(p).unwrap_or_default();
        let ver = scalar(&t, "pkgver").unwrap_or_default();
        let ver = if ver.contains('$') { expand_var(dir, &t, "pkgver") } else { ver };
        out[if own.contains(name) { "aios" } else { "linux" }][kind][name] = json!(ver);
    }
    let all = strings(&json["arch"]);
    if !all.is_empty() {
        out["only"] = json!(only(&all, &builds));
    }
    out
}

/// .aios.json の kernel
fn kernel_map(parts: &[Value]) -> Value {
    let mut out = json!({ "parts": KERNEL, "driver": {}, "quirk": [] });
    for e in parts {
        let name = e["name"].as_str().unwrap_or("");
        match e["type"].as_str() {
            Some("driver") => out["driver"][e["class"].as_str().unwrap_or("")][name] = e["tested"].clone(),
            Some("quirk") => out["quirk"].as_array_mut().unwrap().push(json!(name)),
            _ => {}
        }
    }
    out
}

/// a と b でちがう名前: いちばん下のもの (値や配列の中のもの) の名前を
fn differ(a: &Value, b: &Value) -> Vec<String> {
    fn leaves(v: &Value, at: &str, out: &mut std::collections::BTreeSet<(String, String, String)>) {
        match v {
            Value::Object(m) => {
                for (k, v) in m {
                    if v.is_object() || v.is_array() {
                        leaves(v, &format!("{}/{}", at, k), out);
                    } else {
                        out.insert((at.into(), k.clone(), v.to_string()));
                    }
                }
            }
            Value::Array(l) => out.extend(l.iter().map(|x| (at.into(), x.as_str().unwrap_or("").into(), String::new()))),
            _ => {}
        }
    }
    let (mut x, mut y) = Default::default();
    leaves(a, "", &mut x);
    leaves(b, "", &mut y);
    x.symmetric_difference(&y).map(|d| d.1.clone()).collect()
}

/// いちばん上の段の "KEY": { ... } (2 つ下げて書いてあるもの) を v に
fn json_put(text: &str, key: &str, v: &Value) -> Option<String> {
    let m = regex::Regex::new(&format!(r#"(?ms)^  "{}": \{{$.*?^  \}}"#, regex::escape(key))).ok()?.find(text)?;
    Some(format!("{}  \"{}\": {}{}", &text[..m.start()], key, layout(v, 2, &[key]), &text[m.end()..]))
}

/// v を .aios.json の形に: パッケージの版は 1 行に 1 つ (上げたときの差分が 1 行になる)、ドライバの種類は 1 行に 1 つ、
/// 名前の並びは 120 字くらいで折る
fn layout(v: &Value, indent: usize, path: &[&str]) -> String {
    let pad = " ".repeat(indent);
    match v {
        Value::Object(m) if m.is_empty() => "{}".into(),
        Value::Object(m) if path.starts_with(&["kernel", "driver"]) && path.len() == 3 => {
            format!("{{ {} }}", m.iter().map(|(k, v)| format!("{}: {}", json!(k), v)).collect::<Vec<_>>().join(", "))
        }
        Value::Object(m) => {
            // 決まった順 (ないものは名前の順であとに)
            const ORDER: [&str; 13] = ["parts", "driver", "quirk", "aios", "linux", "only", "rust", "c", "desktop", "lang", "npm", "uv", ""];
            let mut keys: Vec<&String> = m.keys().collect();
            if path.len() < 3 {
                keys.sort_by_key(|k| ORDER.iter().position(|o| o == k).unwrap_or(ORDER.len()));
            }
            let items: Vec<String> = keys.into_iter().map(|k| format!("{}  {}: {}", pad, json!(k), layout(&m[k], indent + 2, &[path, &[k]].concat()))).collect();
            format!("{{\n{}\n{}}}", items.join(",\n"), pad)
        }
        Value::Array(l) => {
            let items: Vec<String> = l.iter().map(Value::to_string).collect();
            let one = items.join(", ");
            if one.len() + indent < 110 {
                return format!("[{}]", one);
            }
            let mut s = String::from("[");
            let mut width = usize::MAX;
            for (i, item) in items.iter().enumerate() {
                let item = format!("{}{}", item, if i + 1 < items.len() { "," } else { "" });
                if width == usize::MAX || width + 1 + item.len() > 110 {
                    s += &format!("\n{}  ", pad);
                    width = 0;
                } else {
                    s.push(' ');
                    width += 1;
                }
                width += item.len();
                s += &item;
            }
            format!("{}\n{}]", s, pad)
        }
        _ => v.to_string(),
    }
}

/// CPU の種類 → それだけのパッケージ (名前の順)
type Only = std::collections::BTreeMap<String, Vec<String>>;

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect()
}

/// PKGBUILD の arch=('aarch64' 'x86_64') の中身
fn arches(text: &str) -> Vec<String> {
    let Some(m) = regex::Regex::new(r"(?m)^arch=\(([^)]*)\)").ok().and_then(|re| re.captures(text).map(|c| c[1].to_string())) else { return vec![] };
    m.split_whitespace().map(|w| w.trim_matches(['\'', '"']).to_string()).collect()
}

/// all の CPU のうち、みなでは作れないもの (PKGBUILD の arch が any でも all でもない) を、作れる CPU ごとに
fn only(all: &[String], builds: &[(String, PathBuf)]) -> Only {
    let mut out: Only = all.iter().map(|a| (a.clone(), vec![])).collect();
    for (name, p) in builds {
        let has = arches(&fs::read_to_string(p).unwrap_or_default());
        if has.iter().any(|a| a == "any") || all.iter().all(|a| has.contains(a)) {
            continue;
        }
        for a in &has {
            if let Some(l) = out.get_mut(a) {
                l.push(name.clone());
            }
        }
    }
    out.values_mut().for_each(|l| l.sort());
    out
}

/// PKGBUILD の版 ([epoch:]pkgver-pkgrel)。pkgver() でビルドのときに決めるものは "" (くらべない)
pub fn version(path: &Path) -> String {
    let text = fs::read_to_string(path).unwrap_or_default();
    if text.lines().any(|l| l.trim_start().starts_with("pkgver()")) {
        return String::new();
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    let (ver, rel, epoch) = (expand_var(dir, &text, "pkgver"), expand_var(dir, &text, "pkgrel"), expand_var(dir, &text, "epoch"));
    format!("{}{}-{}", if epoch.is_empty() { String::new() } else { format!("{}:", epoch) }, ver, rel)
}

/// PKGBUILD の変数を bash で展開する (pkgver=${_ver}.${_date} など)
fn expand_var(dir: &Path, text: &str, key: &str) -> String {
    Command::new("bash")
        .args(["-c", &format!("eval \"$1\"; printf %s \"${{{}}}\"", key), "-", text])
        .current_dir(dir)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

// ---- edit ----

/// edit: NAME の pkgver を ver (なければ配布元の最新) にする。pkgrel は 1 に。source が tarball なら
/// 取ってきて sha256sums の 1 つめを書きかえる。.aios.json の pkg の版と updated も
pub fn edit(root: &Path, name: &str, ver: Option<&str>) -> Result<Value, String> {
    let pkg = root.join("pkg");
    let Some((_, path)) = pkgbuilds(&pkg).into_iter().find(|(n, _)| n == name) else {
        // npm で入れるもの (.aios.json の pkg.linux.npm) は、そこの版を
        return match npm_list(root).into_iter().find(|(n, _, _)| n == name) {
            Some((_, old, _)) => edit_npm(root, name, &old, ver),
            None => Err(format!("{}: no PKGBUILD", name)),
        };
    };
    let old_text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let old = scalar(&old_text, "pkgver").unwrap_or_default();
    let rule = rules(&pkg, &[], false)?.into_iter().find(|r| r["name"] == name).ok_or("no rule")?;
    if rule["from"] == "commit" {
        return edit_commit(root, name, &path, &old_text, &rule, ver);
    }
    // 配布元を見てきたときは、それを一覧の latest にも
    let looked = ver.is_none();
    let ver = match ver {
        Some(v) => v.to_string(),
        None => {
            if let Some(s) = rule["skip"].as_str() {
                return Err(format!("{}: not checked ({})", name, s));
            }
            latest(&rule)?
        }
    };
    if !ver.chars().all(|c| c.is_ascii_alphanumeric() || "._+".contains(c)) {
        return Err(format!("{}: bad version", ver));
    }
    let mut r = json!({ "name": name, "from": old, "to": ver, "files": [] });
    if ver == old {
        r["same"] = json!(true);
        return Ok(r);
    }
    let mut text = set(&set(&old_text, "pkgver", &ver), "pkgrel", "1");
    // sha256sums の 1 つめが SKIP でなければ、新しい source を取ってきて計りなおす
    if let Some(sum) = first_sum(&text).filter(|s| s != "SKIP") {
        let dir = path.parent().unwrap_or(Path::new("."));
        let url = expand_source(dir, &text)?;
        let old_url = expand_source(dir, &old_text)?;
        if url == old_url {
            return Err(format!("{}: the source does not use $pkgver ({})", name, url));
        }
        let new = sha256_url(&url)?;
        text = text.replacen(&sum, &new, 1);
        r["sha256"] = json!(new);
    }
    fs::write(&path, &text).map_err(|e| e.to_string())?;
    let mut files = vec![json!(path.strip_prefix(root).unwrap_or(&path).display().to_string())];
    // npm の NAME の版をパッケージの版にしているもの (_npm): .aios.json の pkg.linux.npm のほうも
    let npm = scalar(&text, "_npm").map(|n| npm_set(root, &n, &ver)).transpose()?.unwrap_or(false);
    if aios_json(&root.join(".aios.json"), name, &ver)? || npm {
        files.push(json!(".aios.json"));
    }
    let seen: std::collections::HashMap<String, String> = if looked { [(name.to_string(), ver.clone())].into() } else { Default::default() };
    overview(&pkg, &seen);
    r["files"] = json!(files);
    Ok(r)
}

/// コミットで決めているもの: _commit を新しいコミット (なければ HEAD) にし、pkgver の終わりの日付
/// (0.0.1.20261106 の 20261106) をそのコミットの日付にする (コミットの名前は大きさの順にならないので、版には使わない)
fn edit_commit(root: &Path, name: &str, path: &Path, old_text: &str, rule: &Value, ver: Option<&str>) -> Result<Value, String> {
    let git = rule["git"].as_str().unwrap_or("");
    let pinned = scalar(old_text, "_commit").unwrap_or_default();
    let new = match ver {
        Some(v) if v.len() == 40 && v.chars().all(|c| c.is_ascii_hexdigit()) => v.to_string(),
        Some(v) => return Err(format!("{}: give the full commit hash (40 hex)", v)),
        None => head(git)?,
    };
    let dir = path.parent().unwrap_or(Path::new("."));
    let old_ver = expand_var(dir, old_text, "pkgver");
    let mut r = json!({ "name": name, "from": old_ver, "commit": new, "files": [] });
    if new == pinned {
        r["to"] = json!(old_ver);
        r["same"] = json!(true);
        return Ok(r);
    }
    // コミットの日付 (そのコミットだけ浅く取ってくる)
    let tmp = std::env::temp_dir().join(format!("aish-pkg-commit-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let git_in = |args: &[&str]| Command::new("git").arg("-C").arg(&tmp).args(args).env("GIT_TERMINAL_PROMPT", "0").output();
    let _ = fs::create_dir_all(&tmp);
    let _ = git_in(&["init", "-q"]);
    let _ = git_in(&["fetch", "-q", "--depth", "1", git, &new]);
    let date = git_in(&["log", "-1", "--format=%cd", "--date=format:%Y%m%d", "FETCH_HEAD"]).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let _ = fs::remove_dir_all(&tmp);
    if date.len() != 8 {
        return Err(format!("{}: could not fetch commit {} from {}", name, new, git));
    }
    let mut text = set(&set(old_text, "_commit", &new), "pkgrel", "1");
    let raw = scalar(old_text, "pkgver").unwrap_or_default();
    if let Some(m) = regex::Regex::new(r"^(.*\.)([0-9]{8})$").ok().and_then(|re| re.captures(&raw).map(|c| c[1].to_string())) {
        text = set(&text, "pkgver", &format!("{}{}", m, date));
    }
    fs::write(path, &text).map_err(|e| e.to_string())?;
    let to = expand_var(dir, &text, "pkgver");
    let mut files = vec![json!(path.strip_prefix(root).unwrap_or(path).display().to_string())];
    if aios_json(&root.join(".aios.json"), name, &to)? {
        files.push(json!(".aios.json"));
    }
    // HEAD にしたときは、それが一覧の latest
    let seen: std::collections::HashMap<String, String> = if ver.is_none() { [(name.to_string(), format!("commit {}", &new[..7]))].into() } else { Default::default() };
    overview(&root.join("pkg"), &seen);
    r["to"] = json!(to);
    r["date"] = json!(date);
    r["files"] = json!(files);
    Ok(r)
}

/// PKGBUILD の KEY= の行を KEY=val に
fn set(text: &str, key: &str, val: &str) -> String {
    text.lines().map(|l| if l.starts_with(&format!("{}=", key)) { format!("{}={}", key, val) } else { l.to_string() }).collect::<Vec<_>>().join("\n") + "\n"
}

/// rebuild: pkgrel を 1 つ上げる (版はそのまま)。中に入れたライブラリが新しくなって作りなおすとき (pkg_check の rebuild)。
/// 同じ版のまま作りなおしても、pkg_push も入っている aios の ap -Syu も、変わったとは見ない
pub fn bump_rel(root: &Path, name: &str) -> Result<Value, String> {
    let (_, path) = pkgbuilds(&root.join("pkg")).into_iter().find(|(n, _)| n == name).ok_or_else(|| format!("{}: no PKGBUILD", name))?;
    let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let rel = scalar(&text, "pkgrel").unwrap_or_default();
    let next = rel.parse::<u32>().map_err(|_| format!("{}: pkgrel {:?} is not a number", name, rel))? + 1;
    fs::write(&path, set(&text, "pkgrel", &next.to_string())).map_err(|e| e.to_string())?;
    let ver = expand_var(path.parent().unwrap_or(Path::new(".")), &text, "pkgver");
    Ok(json!({ "name": name, "from": format!("{}-{}", ver, rel), "to": format!("{}-{}", ver, next), "files": [path.strip_prefix(root).unwrap_or(&path).display().to_string()] }))
}

/// sha256sums=( の 1 つめ
fn first_sum(text: &str) -> Option<String> {
    let start = text.find("sha256sums=(")? + "sha256sums=(".len();
    let s = text[start..].split_whitespace().next()?.trim_end_matches(')');
    Some(s.trim_matches(|c| c == '\'' || c == '"').to_string())
}

/// source の 1 つめを bash で展開する (${pkgver%.*} なども)。name:: はとる
pub(crate) fn expand_source(dir: &Path, text: &str) -> Result<String, String> {
    let out = Command::new("bash")
        .args(["-c", "eval \"$1\"; printf %s \"${source[0]}\"", "-", text])
        .current_dir(dir)
        .output()
        .map_err(|e| format!("bash: {}", e))?;
    let s = String::from_utf8_lossy(&out.stdout).into_owned();
    Ok(s.rsplit_once("::").map_or(s.clone(), |(_, u)| u.to_string()))
}

/// url の HTTP の答えの番号 (はじめの 1 バイトだけ取る。HEAD を受けない配布元もあるので GET の Range で)。
/// 答えがなければ None
fn http_status(url: &str) -> Option<u16> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return None;
    }
    let mut cmd = Command::new("curl");
    cmd.args(["-sL", "-r", "0-0", "-o", "/dev/null", "-w", "%{http_code}", "-m", &GIVE_UP.to_string(), url]);
    let out = output_within(cmd, GIVE_UP + 5).ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok().filter(|c| *c != 0)
}

/// url を取ってきて sha256 (取ってきたものは消す)
fn sha256_url(url: &str) -> Result<String, String> {
    use sha2::Digest;
    use std::io::Read;
    // ないもの (404、410) は取りなおしても来ない (前は 10 回やりなおして 1 分待った)
    if let Some(code @ (404 | 410)) = http_status(url) {
        return Err(format!("{}: {} (the file is not out yet: a tag can come before its release tarball)", url, code));
    }
    let tmp = std::env::temp_dir().join(format!("aish-pkg-{}", std::process::id()));
    let ok = if Command::new("fetch").arg("--help").output().is_ok() {
        Command::new("fetch").arg(url).arg("-o").arg(&tmp).status()
    } else {
        // 止まったまま (つながっても何も来ない) なら 60 秒で切り、続きから 10 回まで取りなおす
        // (archive.mesa3d.org が切れたり止まったりして、前は pkg_edit がいつまでも返らなかった)
        Command::new("curl")
            .args(["-fsSL", "--connect-timeout", "30", "--speed-limit", "1000", "--speed-time", "60", "--retry", "10", "--retry-delay", "5", "--retry-all-errors", "-C", "-", "-o"])
            .arg(&tmp)
            .arg(url)
            .status()
    }
    .is_ok_and(|s| s.success());
    if !ok {
        let _ = fs::remove_file(&tmp);
        return Err(format!("{}: could not download", url));
    }
    let mut f = fs::File::open(&tmp).map_err(|e| e.to_string())?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    let _ = fs::remove_file(&tmp);
    Ok(h.finalize().iter().map(|b| format!("{:02x}", b)).collect())
}

/// .aios.json の pkg の下の "NAME": "版" と "updated" を書きかえる (形はそのまま)。NAME がなければ false
fn aios_json(path: &Path, name: &str, ver: &str) -> Result<bool, String> {
    let Ok(text) = fs::read_to_string(path) else { return Ok(false) };
    let Some(out) = json_set(&text, name, ver) else { return Ok(false) };
    fs::write(path, touch(&out)?).map_err(|e| e.to_string())?;
    Ok(true)
}

/// "pkg" の下の "NAME": "..." の版を ver に (形はそのまま)。NAME がなければ None
fn json_set(text: &str, name: &str, ver: &str) -> Option<String> {
    let start = text.find("\"pkg\"").unwrap_or(0);
    let re = regex::Regex::new(&format!(r#""{}":(\s*)"[^"]*""#, regex::escape(name))).ok()?;
    let m = re.captures_at(text, start)?;
    let whole = m.get(0)?;
    Some(format!("{}\"{}\":{}\"{}\"{}", &text[..whole.start()], name, &m[1], ver, &text[whole.end()..]))
}

/// "updated" をきょうの日付に
fn touch(text: &str) -> Result<String, String> {
    let up = regex::Regex::new(r#""updated":(\s*)"[^"]*""#).map_err(|e| e.to_string())?;
    Ok(up.replace(text, format!("\"updated\":${{1}}\"{}\"", today())).into_owned())
}

/// きょうの日付 (UTC、YYYY-MM-DD)
fn today() -> String {
    date(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()))
}

/// 1970-01-01 からの秒を YYYY-MM-DD (UTC) に
pub(crate) fn date(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    // 1970-01-01 からの日数を暦に (Howard Hinnant の civil_from_days)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_reads_the_source_directory() {
        let m = listing("https://ftp.gnu.org/gnu/diffutils/diffutils-$pkgver.tar.xz").unwrap();
        assert_eq!(m["url"], "https://ftp.gnu.org/gnu/diffutils/");
        let re = regex::Regex::new(m["regex"].as_str().unwrap()).unwrap();
        let page = r#"<a href="diffutils-3.11.tar.xz">x</a> <a href="diffutils-3.12.tar.xz.sig">s</a> <a href="diffutils-3.9.tar.gz">"#;
        let vs: Vec<&str> = re.captures_iter(page).map(|c| c.get(1).unwrap().as_str()).collect();
        assert_eq!(vs, ["3.11", "3.12"]);
        // ディレクトリに版があるもの、git、版を使わないものは見ない
        assert!(listing("https://archive.example.org/$pkgver/foo-$pkgver.tar.xz").is_none());
        assert!(listing("git+https://github.com/a/b#tag=v$pkgver").is_none());
        assert!(listing("https://example.org/pub/foo.tar.xz").is_none());
    }

    const J: &str = r#"{
  "updated": "2000-01-01",
  "pkg": {
    "aios": {
      "rust": { "base": "0.0.1" }
    },
    "linux": {
      "rust": {
        "awk": "1", "fd": "2",
        "sed": "3"
      },
      "c": { "zlib": "1.3" },
      "npm": { "pnpm": "1" }
    }
  }
}
"#;

    #[test]
    fn versions() {
        use std::cmp::Ordering::*;
        assert_eq!(vercmp("157.0.1-1", "157.0-3"), Greater);
        assert_eq!(vercmp("157.0-3", "157.0-2"), Greater);
        assert_eq!(vercmp("1.2", "1.2.1"), Less);
        assert_eq!(vercmp("0.0.1.r348.g96b598c-1", "0.0.1.r347.gddb9e93-1"), Greater);
    }

    #[test]
    fn source_tags() {
        let t = from_source("https://github.com/libexpat/libexpat/releases/download/R_${pkgver//./_}/expat-$pkgver.tar.xz").unwrap().unwrap();
        assert_eq!(t, ("https://github.com/libexpat/libexpat.git".to_string(), "R_${pkgver//./_}".to_string()));
        let (re, under) = template_regex(&t.1).unwrap();
        assert!(under && regex::Regex::new(&re).unwrap().is_match("R_2_9_0"));
        let t = from_source("https://gitlab.freedesktop.org/a/b/-/releases/v$pkgver/downloads/b-$pkgver.tar.xz").unwrap().unwrap();
        assert_eq!(t, ("https://gitlab.freedesktop.org/a/b.git".to_string(), "v$pkgver".to_string()));
    }

    #[test]
    fn sync_dir() {
        let root = std::env::temp_dir().join(format!("aios-sync-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (k, n, v) in [("rust", "base", "0.0.1"), ("rust", "fd", "2"), ("rust", "sed", "4"), ("c", "xz", "5.8")] {
            let d = root.join("pkg").join(k).join(n);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("PKGBUILD"), format!("pkgname={}\npkgver={}\npkgrel=1\n", n, v)).unwrap();
        }
        fs::write(root.join("pkg").join(FILE), "[\n  {\"name\":\"base\",\"skip\":\"aios\"}\n]\n").unwrap();
        fs::write(root.join(".aios.json"), J).unwrap();
        let mut ch = aios_sync(&root).unwrap();
        ch.sort();
        // awk と zlib は PKGBUILD がないので消え、sed は 4 に、xz は足される
        assert_eq!(ch, ["awk", "sed", "xz", "zlib"]);
        let v: Value = serde_json::from_str(&fs::read_to_string(root.join(".aios.json")).unwrap()).unwrap();
        assert_eq!(v["pkg"]["linux"]["rust"], serde_json::json!({"fd": "2", "sed": "4"}));
        assert_eq!(v["pkg"]["linux"]["c"], serde_json::json!({"xz": "5.8"}));
        assert_eq!(v["pkg"]["linux"]["npm"]["pnpm"], "1");
        assert_ne!(v["updated"], "2000-01-01");
        assert!(aios_sync(&root).unwrap().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sync_moves_kind() {
        // diffutils と sed は pkg/rust から pkg/c へ (uutils から GNU に)。fd は版だけ。
        // diffutils を動かした (text の上) あとで fd の版を直しても、動かしたものが消えない
        const K: &str = r#"{
  "updated": "2000-01-01",
  "pkg": {
    "aios": {
      "rust": { "base": "0.0.1" }
    },
    "linux": {
      "rust": {
        "awk": "1", "diffutils": "0.5.0",
        "fd": "2", "sed": "3"
      },
      "c": { "zlib": "1.3" }
    }
  }
}
"#;
        let root = std::env::temp_dir().join(format!("aios-move-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (k, n, v) in [("rust", "base", "0.0.1"), ("rust", "awk", "1"), ("c", "diffutils", "3.12"), ("rust", "fd", "3"), ("c", "sed", "4.10"), ("c", "zlib", "1.3")] {
            let d = root.join("pkg").join(k).join(n);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("PKGBUILD"), format!("pkgname={}\npkgver={}\npkgrel=1\n", n, v)).unwrap();
        }
        fs::write(root.join("pkg").join(FILE), "[\n  {\"name\":\"base\",\"skip\":\"aios\"}\n]\n").unwrap();
        fs::write(root.join(".aios.json"), K).unwrap();
        assert_eq!(aios_sync(&root).unwrap(), ["diffutils", "fd", "sed"]);
        let t = fs::read_to_string(root.join(".aios.json")).unwrap();
        let v: Value = serde_json::from_str(&t).unwrap();
        assert_eq!(v["pkg"]["linux"]["rust"], serde_json::json!({"awk": "1", "fd": "3"}));
        assert_eq!(v["pkg"]["linux"]["c"], serde_json::json!({"zlib": "1.3", "diffutils": "3.12", "sed": "4.10"}));
        assert_eq!(v["pkg"]["aios"]["rust"], serde_json::json!({"base": "0.0.1"}));
        assert!(t.contains("        \"awk\": \"1\",\n        \"fd\": \"3\"\n"), "{}", t);
        assert!(!t.contains(" \n"), "trailing space: {}", t);
        assert!(aios_sync(&root).unwrap().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sync_moves_group() {
        // aimodel は自作 (upstream.json の skip が aios) なのに linux に、claude は自作でないのに aios にある: 移す
        const G: &str = r#"{
  "updated": "2000-01-01",
  "pkg": {
    "aios": {
      "c": { "base-devel": "0.0.1", "claude": "2.1" }
    },
    "linux": {
      "c": { "zlib": "1.3", "aimodel": "0.0.1" }
    }
  }
}
"#;
        let root = std::env::temp_dir().join(format!("aios-group-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (n, v) in [("base-devel", "0.0.1"), ("claude", "2.1"), ("zlib", "1.3"), ("aimodel", "0.0.1")] {
            let d = root.join("pkg").join("c").join(n);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("PKGBUILD"), format!("pkgname={}\npkgver={}\npkgrel=1\n", n, v)).unwrap();
        }
        fs::write(root.join("pkg").join(FILE), "[\n  {\"name\":\"aimodel\",\"skip\":\"aios\"},\n  {\"name\":\"base-devel\",\"skip\":\"aios\"}\n]\n").unwrap();
        fs::write(root.join(".aios.json"), G).unwrap();
        let mut ch = aios_sync(&root).unwrap();
        ch.sort();
        assert_eq!(ch, ["aimodel", "claude"]);
        let v: Value = serde_json::from_str(&fs::read_to_string(root.join(".aios.json")).unwrap()).unwrap();
        assert_eq!(v["pkg"]["aios"]["c"], serde_json::json!({"base-devel": "0.0.1", "aimodel": "0.0.1"}));
        assert_eq!(v["pkg"]["linux"]["c"], serde_json::json!({"zlib": "1.3", "claude": "2.1"}));
        assert!(aios_sync(&root).unwrap().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sync_only() {
        // zlib はどちらの CPU でも、fonts は any、git は aarch64 だけ、gpu は x86_64 だけ。cargo は前は any だった
        const O: &str = r#"{
  "arch": ["aarch64", "x86_64"],
  "updated": "2000-01-01",
  "pkg": {
    "aios": {
      "c": { "gpu": "1" }
    },
    "linux": {
      "c": { "cargo": "1", "fonts": "1", "git": "1", "zlib": "1" }
    },
    "only": {
      "aarch64": ["git", "zlib"],
      "x86_64": []
    }
  }
}
"#;
        let root = std::env::temp_dir().join(format!("aios-only-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (n, a) in [("cargo", "'aarch64'"), ("fonts", "'any'"), ("git", "\"aarch64\""), ("gpu", "x86_64"), ("zlib", "'aarch64' 'x86_64'")] {
            let d = root.join("pkg/c").join(n);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("PKGBUILD"), format!("pkgname={}\npkgver=1\npkgrel=1\narch=({})\n", n, a)).unwrap();
        }
        fs::write(root.join("pkg").join(FILE), "[\n  {\"name\":\"gpu\",\"skip\":\"aios\"}\n]\n").unwrap();
        fs::write(root.join(".aios.json"), O).unwrap();
        let mut ch = aios_sync(&root).unwrap();
        ch.sort();
        assert_eq!(ch, ["cargo", "gpu", "zlib"]);
        let t = fs::read_to_string(root.join(".aios.json")).unwrap();
        let v: Value = serde_json::from_str(&t).unwrap();
        assert_eq!(v["pkg"]["only"], serde_json::json!({"aarch64": ["cargo", "git"], "x86_64": ["gpu"]}));
        assert_eq!(v["pkg"]["linux"]["c"]["zlib"], "1");
        assert!(!t.contains(" \n"), "trailing space: {}", t);
        assert!(aios_sync(&root).unwrap().is_empty());
        // 新しいパッケージが only の中に入らず、版のほうにも足される
        let d = root.join("pkg/c/new");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("PKGBUILD"), "pkgname=new\npkgver=2\npkgrel=1\narch=('aarch64')\n").unwrap();
        assert_eq!(aios_sync(&root).unwrap(), ["new"]);
        let v: Value = serde_json::from_str(&fs::read_to_string(root.join(".aios.json")).unwrap()).unwrap();
        assert_eq!(v["pkg"]["linux"]["c"]["new"], "2");
        assert_eq!(v["pkg"]["only"]["aarch64"], serde_json::json!(["cargo", "git", "new"]));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn latest_in_the_list() {
        let up = json!({ "name": "pkgconf", "from": "arch:pkgconf" });
        // pkg_edit で上げたあと: 前に見た latest より PKGBUILD のほうが新しい
        assert_eq!(known_latest(Some(&up), "3.0.7".into(), "3.0.8"), "3.0.8");
        assert_eq!(known_latest(Some(&up), "3.7c".into(), "3.8"), "3.8");
        // 配布元のほうが新しいときはそのまま。足したばかりでまだ見ていないものは PKGBUILD の版
        assert_eq!(known_latest(Some(&up), "3.0.9".into(), "3.0.8"), "3.0.9");
        assert_eq!(known_latest(Some(&up), String::new(), "3.0.24"), "3.0.24");
        assert_eq!(known_latest(Some(&up), "(aios)".into(), "1.2"), "1.2");
        // 見ないものは印、コミットで決めているものは見たときのまま
        assert_eq!(known_latest(Some(&json!({ "name": "aiwm", "skip": "aios" })), "0.0.1".into(), "0.0.1"), "(aios)");
        assert_eq!(known_latest(Some(&json!({ "name": "x", "skip": "the source tag $_llvm does not use pkgver" })), String::new(), "1"), "(follows another version)");
        assert_eq!(known_latest(Some(&json!({ "name": "awk", "from": "commit" })), "commit 5e3a13c".into(), "0.1.0.20261010"), "commit 5e3a13c");
    }

    #[test]
    fn sync_kernel() {
        // core と extra の名前は写さない。driver は種類ごとに、quirk は名前だけ。人が書いたところはそのまま
        const A: &str = r#"{
  "updated": "2000-01-01",
  "aish": { "plugins": ["git",   "pkg"] },
  "graphics": { "pkg": "ap -S mesa" },
  "kernel": {
    "core": ["boot"],
    "quirk": ["old"]
  },

  "pkg": {
    "linux": {
    }
  }
}
"#;
        const P: &str = r#"[
  {"name": "boot", "type": "core", "src": "src/boot.rs", "what": "x"},
  {"name": "xhci", "type": "driver", "class": "usb", "tested": "real", "src": "src/xhci.rs", "what": "x"},
  {"name": "nvme", "type": "driver", "class": "disk", "tested": "qemu", "src": "src/nvme.rs", "what": "x"},
  {"name": "q", "type": "quirk", "src": ["src/boot.rs"], "cause": "x", "what": "x", "until": "x"}
]
"#;
        let root = std::env::temp_dir().join(format!("aios-kernel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("pkg/c/zlib")).unwrap();
        fs::create_dir_all(root.join("kernel")).unwrap();
        fs::write(root.join("pkg/c/zlib/PKGBUILD"), "pkgname=zlib\npkgver=1.4\npkgrel=1\narch=('any')\n").unwrap();
        fs::write(root.join(KERNEL), P).unwrap();
        fs::write(root.join(".aios.json"), A).unwrap();
        assert_eq!(aios_sync(&root).unwrap(), ["boot", "nvme", "old", "parts", "q", "xhci", "zlib"]);
        let t = fs::read_to_string(root.join(".aios.json")).unwrap();
        let want = r#"  "aish": { "plugins": ["git",   "pkg"] },
  "graphics": { "pkg": "ap -S mesa" },
  "kernel": {
    "parts": "kernel/kernel.json",
    "driver": {
      "disk": { "nvme": "qemu" },
      "usb": { "xhci": "real" }
    },
    "quirk": ["q"]
  },

  "pkg": {
    "aios": {},
    "linux": {
      "c": {
        "zlib": "1.4"
      }
    }
  }
}
"#;
        assert!(t.ends_with(want), "{}", t);
        assert!(aios_sync(&root).unwrap().is_empty());
        let _ = fs::remove_dir_all(&root);
    }
}
