// 作ったパッケージを確かめる (pkg_test)
//   1. パッケージと、それが使うもの (.PKGINFO の depend をたどる) と musl を build/aish-pkg/test/NAME/ に広げる
//   2. 中の ELF がみな aarch64 か。PIC でないプログラムが COPY で写したライブラリのデータを、別のものなのに 1 つの場所に
//      まとめていないか (copies。Zig の古い libc.so の見本でリンクしたものは stdin stdout stderr が 1 つ。elf.rs)
//      NEEDED のライブラリが、パッケージと depends (と musl) の中にみなあるか (needs。なければ aios で動かない)
//   3. .PKGINFO の版が PKGBUILD (pkgver-pkgrel) と同じか。repo/aarch64 のほかのパッケージとファイルがぶつかっていないか
//   4. bin/ のプログラムを --version (なければ -version、-V、version、--help) で動かす (aarch64 の上ならそのまま、ほかでは qemu-aarch64 -L 広げたところ)。
//      1 つでも動けばよい。出力に pkgver があるかも見る
// 通ったら build/aish-pkg/test/FILE.ok を置く。pkg_push は、変わるもののうち .ok のないものがあると止まる
// scan は、repo/aarch64 のパッケージみなを動かさずに確かめる (copies と、どのパッケージにもない NEEDED。aish-pkg scan [NAME...])
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const KINDS: [&str; 4] = ["rust", "c", "desktop", "lang"];

/// 確かめた印
pub fn stamp(root: &Path, file: &str) -> PathBuf {
    root.join("build/aish-pkg/test").join(format!("{}.ok", file))
}

/// repo/aarch64 の中の NAME のパッケージ (いちばん新しいもの)
pub fn find(root: &Path, name: &str) -> Option<PathBuf> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for k in KINDS {
        for e in fs::read_dir(root.join("repo/aarch64").join(k)).into_iter().flatten().flatten() {
            let f = e.file_name().to_string_lossy().into_owned();
            if crate::repo::parse(&f).is_some_and(|(n, _)| n == name)
                && let Ok(t) = e.metadata().and_then(|m| m.modified())
                && best.as_ref().is_none_or(|b| t > b.0)
            {
                best = Some((t, e.path()));
            }
        }
    }
    best.map(|b| b.1)
}

/// repo/aarch64 のパッケージみな (名前ごとにいちばん新しいもの。名前の順)
pub fn latest(root: &Path) -> Vec<(String, PathBuf)> {
    let mut pkgs: Vec<(String, PathBuf)> = Vec::new();
    for k in KINDS {
        for e in fs::read_dir(root.join("repo/aarch64").join(k)).into_iter().flatten().flatten() {
            let Some((n, _)) = crate::repo::parse(&e.file_name().to_string_lossy()) else { continue };
            if !pkgs.iter().any(|(m, _)| *m == n)
                && let Some(f) = find(root, &n)
            {
                pkgs.push((n, f));
            }
        }
    }
    pkgs.sort();
    pkgs
}

pub fn untar(file: &Path, dir: &Path) -> Result<(), String> {
    let st = Command::new("tar").arg("-I").arg("zstd").arg("-xf").arg(file).arg("-C").arg(dir).arg("--exclude=.PKGINFO").arg("--exclude=.INSTALL").stdout(Stdio::null()).status().map_err(|e| e.to_string())?;
    if st.success() { Ok(()) } else { Err(format!("tar {}: {}", file.display(), st)) }
}

fn pkginfo(file: &Path) -> String {
    Command::new("tar").arg("-I").arg("zstd").arg("-xOf").arg(file).arg(".PKGINFO").output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

fn field<'a>(info: &'a str, key: &str) -> Vec<&'a str> {
    info.lines().filter_map(|l| l.strip_prefix(&format!("{} = ", key))).collect()
}

/// 依存の書き方 (name>=1.0 など) から名前だけ
fn dep(d: &str) -> String {
    d.split(['<', '>', '=']).next().unwrap_or("").to_string()
}

/// パッケージ (file、.PKGINFO が info) と、depend をたどったものと musl を dir に広げる。広げた depend の名前
fn unpack(root: &Path, name: &str, file: &Path, info: &str, dir: &Path) -> Result<Vec<String>, String> {
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    untar(file, dir)?;
    let mut seen: Vec<String> = vec![name.to_string()];
    let mut todo: Vec<String> = field(info, "depend").iter().map(|d| dep(d)).collect();
    todo.push("musl".into());
    let mut deps = Vec::new();
    while let Some(d) = todo.pop() {
        if d.is_empty() || seen.contains(&d) {
            continue;
        }
        seen.push(d.clone());
        if let Some(f) = find(root, &d) {
            untar(&f, dir)?;
            todo.extend(field(&pkginfo(&f), "depend").iter().map(|x| dep(x)));
            deps.push(d);
        }
    }
    // /lib は /usr/lib (base と同じ)
    if !dir.join("lib").exists() {
        let _ = std::os::unix::fs::symlink("usr/lib", dir.join("lib"));
    }
    Ok(deps)
}

/// パッケージのファイル (rels。広げたところ dir の下) の COPY: (ライブラリのデータを写すプログラムの数,
/// 別のものなのに 1 つの場所にまとめたもの)
fn copies(dir: &Path, rels: &[PathBuf]) -> (usize, Vec<Value>) {
    let mut libs = crate::elf::Libs::new(vec![dir.to_path_buf()]);
    let (mut n, mut bad) = (0, Vec::new());
    for r in rels {
        let p = dir.join(r);
        // リンクはたどらない (/ で始まるリンク先はこのマシンのもの。リンク先がパッケージにあれば、そちらを見る)
        if !fs::symlink_metadata(&p).is_ok_and(|m| m.is_file()) {
            continue;
        }
        let Some(info) = crate::elf::read(&p).filter(|i| i.copies()) else { continue };
        n += 1;
        for s in libs.shared(&p, &info) {
            bad.push(json!({ "bin": r.display().to_string(), "lib": s.lib, "names": s.sets, "text": crate::elf::describe(&s, 6) }));
        }
    }
    (n, bad)
}

/// dir の下の *.so* の名前 (ファイルもリンクも。ディレクトリへのリンクはたどらない)
fn so_names(dir: &Path, out: &mut BTreeSet<String>) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        match e.file_type() {
            Ok(t) if t.is_dir() => so_names(&e.path(), out),
            Ok(_) if n.contains(".so") => {
                out.insert(n);
            }
            _ => {}
        }
    }
}

/// パッケージの中のファイル (ディレクトリと .PKGINFO などをのぞく)
pub fn files(file: &Path) -> Vec<PathBuf> {
    let list = Command::new("tar").arg("-I").arg("zstd").arg("-tf").arg(file).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    list.lines().filter(|l| !l.ends_with('/') && !l.starts_with('.')).map(PathBuf::from).collect()
}

/// ELF なら (aarch64 か, 動かせるものか)
fn elf(path: &Path) -> Option<(bool, bool)> {
    let mut b = [0u8; 20];
    fs::File::open(path).ok()?.read_exact(&mut b).ok()?;
    if &b[..4] != b"\x7fELF" {
        return None;
    }
    let ty = u16::from_le_bytes([b[16], b[17]]);
    let machine = u16::from_le_bytes([b[18], b[19]]);
    // ET_EXEC か、ET_DYN でも bin/ にあるもの (PIE) は動かす
    Some((machine == 183, ty == 2 || ty == 3))
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => walk(&p, out),
            // bin/ のリンク (opt/c/bin/zig → ../../zig/zig) も、パッケージの中の ELF を指していれば
            Ok(t) if t.is_file() || (t.is_symlink() && p.is_file()) => out.push(p),
            _ => {}
        }
    }
}

/// cmd を timeout まで動かす: (終わりの番号, 出力の最初の行, 出力)
fn run(mut cmd: Command, timeout: Duration) -> (Option<i32>, String, String) {
    let Ok(mut c) = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() else { return (None, "cannot start".into(), String::new()) };
    let t0 = Instant::now();
    let st = loop {
        match c.try_wait() {
            Ok(Some(s)) => break s.code(),
            Ok(None) if t0.elapsed() < timeout => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = c.kill();
                let _ = c.wait();
                return (None, "timeout".into(), String::new());
            }
        }
    };
    let mut out = String::new();
    if let Some(mut o) = c.stdout.take() {
        let _ = o.read_to_string(&mut out);
    }
    if out.trim().is_empty()
        && let Some(mut e) = c.stderr.take()
    {
        let _ = e.read_to_string(&mut out);
    }
    (st, out.lines().find(|l| !l.trim().is_empty()).unwrap_or("").chars().take(120).collect(), out)
}

/// vm なら aios の VM の中でも (vmtest.rs)
pub fn test(root: &Path, name: &str, vm: bool) -> Result<Value, String> {
    let file = find(root, name).ok_or_else(|| format!("{}: not built (pkg_build)", name))?;
    let fname = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let info = pkginfo(&file);
    let mut checks: Vec<Value> = Vec::new();
    let mut ok = true;
    // 版: PKGBUILD と .PKGINFO
    let want = crate::up::pkgbuilds(&root.join("pkg")).into_iter().find(|(n, _)| n == name).map(|(_, p)| crate::up::version(&p)).unwrap_or_default();
    let have = field(&info, "pkgver").first().copied().unwrap_or("").to_string();
    let same = have == want || have.ends_with(&format!(":{}", want)) || want.is_empty();
    ok &= same;
    checks.push(json!({ "check": "version", "ok": same, "pkginfo": have, "pkgbuild": want }));
    // 広げる: パッケージ、depend をたどったもの、musl
    let dir = root.join("build/aish-pkg/test").join(name);
    let deps = unpack(root, name, &file, &info, &dir)?;
    // ELF: このパッケージのものがみな aarch64 か
    let mut mine = Vec::new();
    let pkgdir = root.join("build/aish-pkg/test").join(format!("{}.files", name));
    let _ = fs::remove_dir_all(&pkgdir);
    let _ = fs::create_dir_all(&pkgdir);
    untar(&file, &pkgdir)?;
    walk(&pkgdir, &mut mine);
    let elves: Vec<(PathBuf, bool, bool)> = mine.iter().filter_map(|p| elf(p).map(|(a, x)| (p.clone(), a, x))).collect();
    let wrong: Vec<String> = elves.iter().filter(|e| !e.1).map(|e| e.0.strip_prefix(&pkgdir).unwrap_or(&e.0).display().to_string()).collect();
    ok &= wrong.is_empty();
    checks.push(json!({ "check": "aarch64", "ok": wrong.is_empty(), "elf": elves.len(), "wrong": wrong }));
    // COPY: ライブラリの別のデータを 1 つの場所にまとめていないか (広げたほうで。ライブラリもそこにある)
    let rels: Vec<PathBuf> = elves.iter().filter_map(|e| e.0.strip_prefix(&pkgdir).ok().map(Path::to_path_buf)).collect();
    let (progs, shared) = copies(&dir, &rels);
    ok &= shared.is_empty();
    checks.push(json!({ "check": "copies", "ok": shared.is_empty(), "programs": progs, "shared": shared }));
    // NEEDED: パッケージの中にないものが、広げた depends (と musl) にあるか (ld.so はファイルの名前で探す)
    let needs = crate::elf::dynamic(&pkgdir, &files(&file)).needs;
    let mut have = BTreeSet::new();
    so_names(&dir, &mut have);
    let missing: Vec<&String> = needs.iter().filter(|n| !have.contains(*n)).collect();
    ok &= missing.is_empty();
    checks.push(json!({ "check": "needs", "ok": missing.is_empty(), "needs": needs, "missing": missing }));
    // ほかのパッケージとファイルがぶつかっていないか (pango 1.58 が glib を抱えこんで glib2 とぶつかった)
    let mine_rel: std::collections::HashSet<String> = mine.iter().filter_map(|p| p.strip_prefix(&pkgdir).ok()).map(|p| p.display().to_string()).collect();
    let mut clashes: Vec<String> = Vec::new();
    let mine_info: &str = &info;
    for k in KINDS {
        for e in fs::read_dir(root.join("repo/aarch64").join(k)).into_iter().flatten().flatten() {
            let f = e.file_name().to_string_lossy().into_owned();
            let Some((other, _)) = crate::repo::parse(&f) else { continue };
            if other == name {
                continue;
            }
            // conflicts と書いてある組 (どちらかに) は、いっしょに入らないので重なってよい (egl-headers と mesa)
            let theirs = pkginfo(&e.path());
            if field(mine_info, "conflict").iter().any(|c| dep(c) == other) || field(&theirs, "conflict").iter().any(|c| dep(c) == name) {
                continue;
            }
            let list = Command::new("tar").arg("-I").arg("zstd").arg("-tf").arg(e.path()).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
            for l in list.lines().filter(|l| !l.ends_with('/') && *l != ".PKGINFO" && *l != ".INSTALL") {
                if mine_rel.contains(l) {
                    clashes.push(format!("{} ({})", l, other));
                }
            }
        }
    }
    ok &= clashes.is_empty();
    checks.push(json!({ "check": "files", "ok": clashes.is_empty(), "clashes": clashes.len(), "with": clashes.iter().take(5).cloned().collect::<Vec<_>>() }));
    // 動かす: bin/ の ELF を --version で
    let native = std::env::consts::ARCH == "aarch64" && std::env::consts::OS == "linux";
    // qemu はこのマシンの PATH で探しておく (動かすときは PATH を広げたところだけにするので、Command はその PATH で探してしまう)
    let qemu = ["qemu-aarch64-static", "qemu-aarch64"].into_iter().find_map(|q| std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).map(|d| d.join(q)).find(|p| p.is_file()));
    let bins: Vec<PathBuf> = elves.iter().filter(|e| e.1 && e.2 && e.0.parent().is_some_and(|d| d.ends_with("bin"))).map(|e| e.0.strip_prefix(&pkgdir).unwrap_or(&e.0).to_path_buf()).collect();
    let short = want.split(':').next_back().unwrap_or("").split('-').next().unwrap_or("").to_string();
    // このマシンで動かしたもの (vm で aios の中のものとくらべる)
    let mut host_runs: Vec<Value> = Vec::new();
    if bins.is_empty() {
        checks.push(json!({ "check": "run", "ok": true, "note": "no programs in bin/ (a library)" }));
    } else if !native && qemu.is_none() {
        checks.push(json!({ "check": "run", "ok": true, "note": "skipped: not aarch64 Linux and no qemu-aarch64" }));
    } else {
        let mut runs = Vec::new();
        let mut any = false;
        let mut seen_ver = false;
        // root で動かなかったものは nobody (65534) でもう一度 (VLC のように root では動かないものがある)
        let root_user = Command::new("id").arg("-u").output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "0");
        // 動かす場所は捨ててよいディレクトリ (NAME.run)。qemu-user の git は aarch64 のプログラム (git-* など) を exec して
        // ENOEXEC になると、musl の execvp がそれを /bin/sh のスクリプトとして読み、ELF の中の > でおかしな名前の空の
        // ファイルをいまいるところ (リポジトリ) に作った
        let rundir = dir.with_extension("run");
        let _ = fs::remove_dir_all(&rundir);
        let _ = fs::create_dir_all(&rundir);
        for b in &bins {
            let path = dir.join(b);
            // --version がなければ -version (ffmpeg)、-V (tmux)、version (zig)、それもなければ --help
            let (mut st, mut first) = (None, String::new());
            let (mut nobody, mut printed, mut usage) = (false, false, false);
            for flag in ["--version", "-version", "-V", "version", "--help"] {
                let cmd = |as_nobody: bool| {
                    let mut c = if native {
                        let mut c = Command::new(&path);
                        c.env("LD_LIBRARY_PATH", format!("{}/usr/lib:{}/opt/c/lib", dir.display(), dir.display()));
                        c
                    } else {
                        let mut c = Command::new(qemu.clone().unwrap_or_default());
                        c.arg("-L").arg(&dir).arg(&path);
                        c
                    };
                    c.arg(flag).current_dir(&rundir);
                    // データ (GSettings の schema、アイコンなど) は広げたところからだけ (aiwm がつけるものと同じ並び)。qemu-user は
                    // 広げたところにないファイルをこのマシンのもので代わりにするので、既定の /usr/share のままだと Ubuntu の
                    // schema で gsettings が動いた (aios では No schemas installed)
                    c.env("XDG_DATA_DIRS", format!("{d}/opt/c/share:{d}/usr/local/share:{d}/usr/share", d = dir.display()));
                    // 呼ぶプログラムも広げたところからだけ (git-upload-pack --help は man を動かす。このマシンの man で動いて、
                    // man のない aios では 128 だった)
                    c.env("PATH", format!("{d}/opt/c/bin:{d}/usr/local/bin:{d}/usr/bin:{d}/bin", d = dir.display()));
                    if as_nobody {
                        use std::os::unix::process::CommandExt;
                        c.uid(65534).gid(65534);
                    }
                    c
                };
                let all;
                (st, first, all) = run(cmd(false), Duration::from_secs(15));
                if st != Some(0) && root_user {
                    let (s, f, _) = run(cmd(true), Duration::from_secs(15));
                    if s == Some(0) {
                        (st, first, nobody) = (s, f, true);
                    }
                }
                // 版を出して 0 でない番号で終わるものも動いたとみる (musl の ldd は、動かすプログラムがなければ
                // Version 1.2.6 と使い方を出して 1 で終わる)。シグナルで落ちたもの (番号がない) はそうみない
                printed = st.is_some_and(|s| s != 0) && short.len() >= 3 && all.contains(&short);
                // 版を出す引数がなく、使い方を出して 1 か 2 で終わるもの (vulkaninfo、vkcube) も main まで来ている。
                // ライブラリが読めないときは Error loading shared library と 127 なので、それとは分かれる
                usage |= matches!(st, Some(1 | 2)) && all.to_ascii_lowercase().contains("usage");
                if st == Some(0) || printed {
                    break;
                }
            }
            any |= st == Some(0) || printed || usage;
            seen_ver |= !short.is_empty() && (printed || first.contains(&short));
            let mut r = json!({ "bin": b.display().to_string(), "status": st, "out": first });
            if nobody {
                r["note"] = json!("as nobody (it does not run as root)");
            }
            if printed {
                r["note"] = json!(format!("printed its version {} and exits {}", short, st.unwrap_or(0)));
            } else if usage && st != Some(0) {
                r["note"] = json!(format!("printed its usage and exits {} (no version flag)", st.unwrap_or(0)));
            }
            // qemu-user ではそのプログラムが exec する aarch64 のプログラム (uvx → uv など) は動かない
            // (binfmt がないので)。aios の中なら動くので、そう書いておく
            if !native && st != Some(0) && first.contains("Exec format error") {
                r["note"] = json!("qemu-user only: it execs another aarch64 program (works in aios)");
            }
            runs.push(r);
        }
        ok &= any;
        host_runs = runs.clone();
        checks.push(json!({ "check": "run", "ok": any, "version_seen": seen_ver, "bins": runs }));
    }
    // aios の VM の中で (ap -S で入れて、bin/ のものを aios のカーネルの上で)
    if vm {
        // PKGBUILD の _uname=linux: glibc を静的につないだもの (公式の protoc など) は、uname が Linux の版でないと
        // 「kernel too old」で止まる。aios の VM では uname を linux の形 (/proc/sys/kernel/uname) にして動かす
        let linux = crate::up::pkgbuilds(&root.join("pkg"))
            .into_iter()
            .find(|(n, _)| n == name)
            .and_then(|(_, p)| fs::read_to_string(p).ok())
            .and_then(|t| crate::up::scalar(&t, "_uname"))
            .is_some_and(|u| u == "linux");
        let c = crate::vmtest::check(root, name, &bins, &host_runs, linux);
        ok &= c["ok"] == true;
        checks.push(c);
    }
    let _ = fs::remove_dir_all(&pkgdir);
    let _ = fs::remove_dir_all(&dir);
    let st = stamp(root, &fname);
    if ok {
        let _ = fs::write(&st, "");
    } else {
        let _ = fs::remove_file(&st);
    }
    let text = checks
        .iter()
        .map(|c| format!("{} {}{}", if c["ok"] == true { "ok  " } else { "FAIL" }, c["check"].as_str().unwrap_or(""), match c["check"].as_str() {
            Some("version") => format!(" {} (PKGBUILD {})", c["pkginfo"].as_str().unwrap_or(""), c["pkgbuild"].as_str().unwrap_or("")),
            Some("files") => c["with"].as_array().filter(|w| !w.is_empty()).map_or(" no clash with other packages".to_string(), |w| format!(" {} files also in other packages: {}", c["clashes"], w.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "))),
            Some("aarch64") => format!(" {} ELF{}", c["elf"], c["wrong"].as_array().filter(|w| !w.is_empty()).map_or(String::new(), |w| format!(", not aarch64: {}", w.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" ")))),
            Some("copies") => describe_copies(c),
            Some("vm") => crate::vmtest::describe(c),
            Some("needs") => match (c["missing"].as_array().filter(|m| !m.is_empty()), c["needs"].as_array().map_or(0, Vec::len)) {
                (Some(m), _) => format!(" not in the package or its depends: {} (add the package that has it to depends)", m.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" ")),
                (None, 0) => " uses no library from another package".to_string(),
                (None, 1) => " 1 library from another package, in the depends".to_string(),
                (None, n) => format!(" {} libraries from other packages, all in the depends", n),
            },
            Some("run") => c["note"].as_str().map(|n| format!(" ({})", n)).unwrap_or_else(|| {
                c["bins"].as_array().map_or(String::new(), |bs| bs.iter().map(|b| format!("\n       {} → {} {}{}", b["bin"].as_str().unwrap_or(""), b["status"], b["out"].as_str().unwrap_or(""), b["note"].as_str().map_or(String::new(), |n| format!(" ({})", n)))).collect())
            }),
            _ => String::new(),
        }))
        .collect::<Vec<_>>()
        .join("\n");
    Ok(json!({ "name": name, "file": fname, "ok": ok, "deps": deps, "checks": checks, "text": format!("{}\n{}\n", fname, text) }))
}

/// copies の行 (まとめたものがあれば、プログラムごとに 1 行)
fn describe_copies(c: &Value) -> String {
    match c["shared"].as_array().filter(|s| !s.is_empty()) {
        None => match c["programs"].as_u64().unwrap_or(0) {
            0 => " no program copies library data".to_string(),
            1 => " 1 program copies library data: each object has its own place".to_string(),
            n => format!(" {} programs copy library data: each object has its own place", n),
        },
        Some(s) => format!(
            " separate library data copied to one place (linked with Zig's libc.so stub before zig.sh fixed it? rebuild){}",
            s.iter().map(|x| format!("\n       {}: {}", x["bin"].as_str().unwrap_or(""), x["text"].as_str().unwrap_or(""))).collect::<String>()
        ),
    }
}

/// repo/aarch64 のパッケージ (names がなければみな) を、動かさずに確かめる。1 つずつ depend と musl といっしょに
/// build/aish-pkg/scan/ に広げて、pkg_test と同じ copies と needs (NEEDED のうち、広げたところにないもの。
/// ほかのパッケージにあれば、それを depends に足す。どこにもなければ、そう言う)
pub fn scan(root: &Path, names: &[String]) -> Value {
    let all = latest(root);
    let pkgs: Vec<&(String, PathBuf)> = all.iter().filter(|(n, _)| names.is_empty() || names.contains(n)).collect();
    // ライブラリの名前 → それのあるパッケージ (中身は embed.json に覚えておく)
    let mut who: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for (n, d) in crate::embed::dynamics(root) {
        for p in d.provides {
            who.entry(p).or_default().push(n.clone());
        }
    }
    let dir = root.join("build/aish-pkg/scan");
    let (mut text, mut affected, mut unresolved, mut programs) = (String::new(), Vec::new(), Vec::new(), 0);
    for (n, f) in &pkgs {
        let fname = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if let Err(e) = unpack(root, n, f, &pkginfo(f), &dir) {
            text.push_str(&format!("{}: {}\n", fname, e));
            continue;
        }
        let mine = files(f);
        let (p, shared) = copies(&dir, &mine);
        programs += p;
        if !shared.is_empty() {
            text.push_str(&format!("{}\n", fname));
            for s in &shared {
                text.push_str(&format!("  {}: {}\n", s["bin"].as_str().unwrap_or(""), s["text"].as_str().unwrap_or("")));
            }
            affected.push(json!({ "name": n, "file": fname, "shared": shared }));
        }
        let mut have = BTreeSet::new();
        so_names(&dir, &mut have);
        let missing: Vec<String> = crate::elf::dynamic(&dir, &mine).needs.into_iter().filter(|x| !have.contains(x)).collect();
        if !missing.is_empty() {
            let say: Vec<String> = missing.iter().map(|m| match who.get(m) {
                Some(ps) => format!("{} (in {}: add to depends)", m, ps.join(" ")),
                None => format!("{} (no package has it)", m),
            }).collect();
            text.push_str(&format!("{}: needs {}\n", n, say.join(", ")));
            unresolved.push(json!({ "name": n, "missing": missing }));
        }
    }
    let _ = fs::remove_dir_all(&dir);
    let bad: Vec<&str> = affected.iter().filter_map(|a| a["name"].as_str()).collect();
    text.push_str(&format!(
        "{} packages: {} programs copy library data; {} packages copy separate data to one place{}; {} packages need a library that is not in their depends\n",
        pkgs.len(),
        programs,
        bad.len(),
        if bad.is_empty() { String::new() } else { format!(" (rebuild: {})", bad.join(" ")) },
        unresolved.len()
    ));
    json!({ "text": text, "packages": pkgs.len(), "programs": programs, "affected": affected, "unresolved": unresolved })
}
