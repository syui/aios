// ap log と ap undo (aipkg.rs の中)。記録の形と、どの回を戻すかは pkglog.rs、使いかたは doc/tools.md の「パッケージを戻す」
//
// 戻すには前の版のパッケージのファイルが要る。置き場 (ai/repo) には新しい版しかないので、上げるときに /var/cache/aipkg を見て、
// なければ (イメージにはじめから入っていたもの、-U で入れたもの)、入っているファイルから作っておく (keep_old)。手で変えた設定
// (/etc/shadow など) の中身は写さず、「いまのものをそのまま」(.PKGINFO の keep) とだけ書く。なので戻しても、手で変えたものは変わらない

use crate::pkglog::{self, Change, Run};
use crate::*;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::sync::OnceLock;

/// この ap の回 (はじめに何か変えたときに番号がきまる)
static RUN: OnceLock<Run> = OnceLock::new();
/// 前の版に戻れるものを上げた
static UPGRADED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// ap undo で戻している回
static UNDOING: OnceLock<u64> = OnceLock::new();

/// 1 つ変えおわるごとに 1 行。書けなくても、入れるのは止めない
pub fn record(c: Change) {
    let r = RUN.get_or_init(|| {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mut cmd = format!("ap {}", args.join(" "));
        if cmd.chars().count() > 200 {
            cmd = cmd.chars().take(200).collect::<String>() + "...";
        }
        let n = pkglog::read().iter().map(|r| r.n).max().unwrap_or(0) + 1;
        Run { n, t: now(), by: who(), cmd, undo: UNDOING.get().copied(), changes: vec![] }
    });
    let write = || -> io::Result<()> {
        use std::io::Write;
        fs::create_dir_all("/var/log")?;
        // 前の行が書きかけ (電源が切れた) なら、改行してから
        let torn = fs::read(pkglog::LOG).is_ok_and(|b| b.last().is_some_and(|c| *c != b'\n'));
        let mut f = fs::OpenOptions::new().create(true).append(true).open(pkglog::LOG)?;
        f.write_all(format!("{}{}\n", if torn { "\n" } else { "" }, r.line(&c)).as_bytes())
    };
    match write() {
        Ok(()) if c.file.is_some() && c.to.is_some() => UPGRADED.store(true, std::sync::atomic::Ordering::Relaxed),
        Ok(()) => {}
        Err(e) => eprintln!("warning: {}: {} (ap undo will not know this change)", pkglog::LOG, e),
    }
}

/// 終わりに: 上げたものがあれば、戻しかたを (戻した回は undo が言う)
pub fn tell() {
    if let Some(r) = RUN.get().filter(|r| r.undo.is_none())
        && UPGRADED.load(std::sync::atomic::Ordering::Relaxed)
    {
        println!(":: run {} is in ap log; to go back to the versions before it: ap undo {}", r.n, r.n);
    }
}

/// だれが動かしたか: aiosd が言う人、sudo の前の人、なければ、root でない親をさがす
fn who() -> String {
    for k in ["AIPKG_BY", "SUDO_USER"] {
        if let Ok(v) = std::env::var(k)
            && !v.is_empty()
        {
            return v;
        }
    }
    let mut pid = unsafe { libc::getppid() }.to_string();
    for _ in 0..64 {
        let Ok(st) = fs::read_to_string(format!("/proc/{}/status", pid)) else { break };
        let field = |k: &str| st.lines().find_map(|l| l.strip_prefix(k)).and_then(|v| v.split_whitespace().next()).unwrap_or("").to_string();
        let uid = field("Uid:");
        if uid != "0" && !uid.is_empty() {
            let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
            let name = passwd.lines().map(|l| l.split(':').collect::<Vec<_>>()).find(|f| f.len() > 2 && f[2] == uid).map(|f| f[0].to_string());
            return name.unwrap_or(uid);
        }
        pid = field("PPid:");
        if matches!(pid.as_str(), "" | "0") {
            break;
        }
    }
    "root".into()
}

/// 書きかえる ap は 1 度に 1 つ (AI がうしろで 2 つ動かしても、データベースがまざらないように)。post_install などの中の ap は、
/// 外の ap が持っているので待たない
pub fn lock() -> Option<fs::File> {
    if std::env::var_os("AIPKG_LOCKED").is_some() {
        return None;
    }
    let _ = fs::create_dir_all(DBPATH);
    let f = fs::OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(format!("{}/lock", DBPATH)).unwrap_or_else(|e| die(format!("{}/lock: {}", DBPATH, e)));
    let fd = std::os::fd::AsRawFd::as_raw_fd(&f);
    unsafe {
        if libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) != 0 {
            eprintln!(":: another ap is running: waiting for it to finish");
            while libc::flock(fd, libc::LOCK_EX) != 0 {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    die(format!("{}/lock: {}", DBPATH, e));
                }
            }
        }
    }
    Some(f)
}

// ---- 前の版のファイル ----

/// 置き場での名前。-S で入れたものは db の FILENAME (local の desc に覚えておく)
fn file_name(d: &Desc) -> String {
    match get(d, "FILENAME") {
        "" => format!("{}-{}-{}.pkg.tar.zst", get(d, "NAME"), get(d, "VERSION"), get(d, "ARCH")),
        f => f.to_string(),
    }
}

/// 入っているもの d の、パッケージのファイルが置き場にあるか (名前と sha256)。同じ版でも、べつに作ったものはちがうとする
fn cached(d: &Desc) -> Option<(String, String)> {
    let file = file_name(d);
    let path = format!("{}/{}", CACHE, file);
    let want = get(d, "SHA256SUM");
    if fs::metadata(&path).ok()?.len() < 64 {
        return None;
    }
    if want.is_empty() {
        // sha256 を覚えていないもの (前の ap か、イメージ作りが入れた): 作った時刻まで同じなら
        let i = file_pkginfo(&path)?;
        if get(d, "BUILDDATE").is_empty() || ["NAME", "VERSION", "BUILDDATE"].iter().any(|k| get(&i, k) != get(d, k)) {
            return None;
        }
    }
    let sha = sha256_file(&path).ok()?;
    (want.is_empty() || sha == want).then_some((file, sha))
}

/// 上げる (か、ほかのものに置きかえる) 前に: 入っている版に戻れるようにしておく
pub fn keep_old(d: &Desc, files: &[String]) -> Option<(String, String)> {
    cached(d).or_else(|| match snapshot(d, files) {
        Ok(k) => Some(k),
        Err(e) => {
            println!("note: no copy of {} {} is kept: {} (ap undo cannot bring it back)", get(d, "NAME"), get(d, "VERSION"), e);
            None
        }
    })
}

/// 外す前に: 場所をあけるために外すのかもしれないので、写しは作らず、置き場にあるものを覚えるだけ
pub fn have_old(d: &Desc) -> Option<(String, String)> {
    cached(d)
}

/// 圧縮のさき。しくじっても ruzstd を落とさずに (中で unwrap している) 覚えておき、あとで言う
struct Drain {
    f: fs::File,
    h: Sha256,
    err: Option<io::Error>,
}

impl io::Write for Drain {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.err.is_none() {
            self.h.update(b);
            self.err = self.f.write_all(b).err();
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 入っているファイルから、パッケージの形のもの (bacman のように) を置き場に作る。中には人に見せないファイルもあるので 0600
fn snapshot(d: &Desc, files: &[String]) -> Result<(String, String), String> {
    let hashes: BTreeMap<&str, &str> = list(d, "BACKUP").iter().filter_map(|b| b.split_once('\t')).collect();
    let since: i64 = get(d, "INSTALLDATE").parse().unwrap_or(i64::MAX);
    let (mut take, mut keep, mut size) = (vec![], vec![], 0u64);
    for f in files {
        let mut p = format!("{}{}", ROOT, f.trim_end_matches('/'));
        // 起動を待っている新しいカーネルが、この版のもの
        if p == trial::IMAGE && fs::metadata(trial::NEW).is_ok() {
            p = trial::NEW.into();
        }
        let Ok(m) = fs::symlink_metadata(&p) else { continue };
        if m.is_file() {
            // 入れたあとで変わった設定: 中身は写さない
            let hash = hashes.get(f.as_str());
            if hash.map_or(f.starts_with("etc/") && m.mtime() >= since, |h| sha256_file(&p).ok().as_deref() != Some(h)) {
                keep.push(format!("{}\t{}", f, hash.unwrap_or(&"")));
                continue;
            }
            size += m.len();
        } else if !m.is_dir() && !m.is_symlink() {
            continue;
        }
        take.push((f.clone(), p, m));
    }
    if size > CACHE_MAX {
        return Err(format!("it is {} MiB", size >> 20));
    }
    fs::create_dir_all(CACHE).map_err(|e| e.to_string())?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let c = std::ffi::CString::new(CACHE).unwrap();
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0 && st.f_bavail as u64 * st.f_frsize as u64 <= size + (32 << 20) {
        return Err(format!("not enough room in {}", CACHE));
    }

    let mut info = String::from("# made by ap from the installed files\n");
    for (k, key) in PKGINFO_KEYS.iter().filter(|(_, key)| *key != "KEEP") {
        for v in list(d, key) {
            info.push_str(&format!("{} = {}\n", k, if *key == "BACKUP" { v.split('\t').next().unwrap_or(v) } else { v }));
        }
    }
    for k in &keep {
        info.push_str(&format!("keep = {}\n", k));
    }
    let script = fs::read_to_string(format!("{}/install", local_dir(get(d, "NAME"), get(d, "VERSION")))).ok();

    // -S の名前でなく、決まった名前に (同じ版でべつに作ったものがあれば、置きかえる)
    let file = format!("{}-{}-{}.pkg.tar.zst", get(d, "NAME"), get(d, "VERSION"), get(d, "ARCH"));
    let (path, tmp) = (format!("{}/{}", CACHE, file), format!("{}/{}.new", CACHE, file));
    let make = || -> io::Result<String> {
        let _ = fs::remove_file(&tmp);
        let mut out = Drain { f: fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?, h: Sha256::new(), err: None };
        let (rx, tx) = io::pipe()?;
        let writer = std::thread::spawn(move || write_tar(tx, &info, script.as_deref(), &take));
        ruzstd::encoding::compress(rx, &mut out, ruzstd::encoding::CompressionLevel::Fastest);
        writer.join().map_err(|_| io::Error::other("the writer stopped"))??;
        if let Some(e) = out.err {
            return Err(e);
        }
        out.f.sync_all()?;
        fs::rename(&tmp, &path)?;
        Ok(out.h.finalize().iter().map(|x| format!("{:02x}", x)).collect())
    };
    make().map(|sha| (file.clone(), sha)).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.to_string()
    })
}

fn write_tar(to: io::PipeWriter, info: &str, script: Option<&str>, take: &[(String, String, fs::Metadata)]) -> io::Result<()> {
    use std::io::Write;
    let mut b = tar::Builder::new(io::BufWriter::with_capacity(1 << 16, to));
    let header = |mode: u32, mtime: i64, size: u64, kind: tar::EntryType| {
        let mut h = tar::Header::new_gnu();
        h.set_mode(mode & 0o7777);
        h.set_mtime(mtime.max(0) as u64);
        h.set_uid(0);
        h.set_gid(0);
        h.set_size(size);
        h.set_entry_type(kind);
        h
    };
    for (name, text) in [(".PKGINFO", Some(info)), (".INSTALL", script)] {
        if let Some(t) = text {
            b.append_data(&mut header(0o644, now() as i64, t.len() as u64, tar::EntryType::Regular), name, t.as_bytes())?;
        }
    }
    for (f, p, m) in take {
        let mode = m.permissions().mode();
        if m.is_dir() {
            b.append_data(&mut header(mode, m.mtime(), 0, tar::EntryType::Directory), format!("{}/", f.trim_end_matches('/')), io::empty())?;
        } else if m.is_symlink() {
            b.append_link(&mut header(mode, m.mtime(), 0, tar::EntryType::Symlink), f, fs::read_link(p)?)?;
        } else {
            b.append_data(&mut header(mode, m.mtime(), m.len(), tar::EntryType::Regular), f, fs::File::open(p)?)?;
        }
    }
    b.into_inner()?.flush()
}

// ---- ap undo ----

/// 入っているものの版
fn versions(db: &Local) -> impl Fn(&str) -> Option<String> + '_ {
    |p| db.get(p).map(|(d, _)| get(d, "VERSION").to_string())
}

/// ap undo がつぎに戻すときに要る、置き場のファイル (-Sc が残す)
pub fn needed_files() -> Vec<String> {
    let (runs, db) = (pkglog::read(), installed());
    let have = versions(&db);
    let Some(r) = pkglog::latest(&runs, &have) else { return vec![] };
    pkglog::plan(&runs, r, &[], &have).todo.into_iter().filter_map(|c| c.file).map(|f| f.0).collect()
}

/// 前の版のパッケージを、どこから取るか
enum Source {
    Cache(String, String),
    /// 置き場になくても、リポジトリがまだその版 (外したものなど)
    Repo(usize, String, String),
    /// あるが、root でないので読めない (写しは 0600)。ap log と ap undo -n だけ
    Unread,
}

fn source(c: &Change, sync: &BTreeMap<String, (usize, Desc)>) -> Result<Source, String> {
    let ver = c.from.as_deref().unwrap_or("");
    let why = match &c.file {
        Some((file, sha)) if !file.contains('/') => match sha256_file(&format!("{}/{}", CACHE, file)) {
            Ok(h) if h == *sha => return Ok(Source::Cache(file.clone(), sha.clone())),
            Ok(_) => format!("{}/{} is not the file it was", CACHE, file),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Ok(Source::Unread),
            Err(_) => format!("{}/{} is gone", CACHE, file),
        },
        _ => "no copy of its package was kept".to_string(),
    };
    match sync.get(&c.pkg) {
        Some((ri, d)) if get(d, "VERSION") == ver && !get(d, "SHA256SUM").is_empty() => Ok(Source::Repo(*ri, get(d, "FILENAME").into(), get(d, "SHA256SUM").into())),
        Some((_, d)) => Err(format!("{} {}: {}, and the repository has {} (ap -S {})", c.pkg, ver, why, get(d, "VERSION"), c.pkg)),
        None => Err(format!("{} {}: {}, and no repository has it", c.pkg, ver, why)),
    }
}

/// 戻したあとの組みあわせで困ること (なければ空): 依存がなくなる、いっしょに入れられない。もとから足りないものは言わない
fn trouble(db: &Local, todo: &[Change], restored: &[Desc]) -> Vec<String> {
    let kept: Vec<&Desc> = db.iter().filter(|(n, _)| !todo.iter().any(|c| c.pkg == **n)).map(|(_, (d, _))| d).collect();
    let after: Vec<&Desc> = kept.iter().copied().chain(restored).collect();
    let mut out = vec![];
    for (i, p) in after.iter().enumerate() {
        let new = i >= kept.len();
        for dep in list(p, "DEPENDS") {
            let had = db.values().any(|(d, _)| satisfies(d, dep));
            if !after.iter().any(|a| satisfies(a, dep)) && (had || new && !after.iter().any(|a| satisfies(a, dep_name(dep)))) {
                out.push(format!("{} needs {}", get(p, "NAME"), dep));
            }
        }
    }
    for d in restored {
        for o in after.iter().filter(|o| get(o, "NAME") != get(d, "NAME")) {
            if named_in(d, "CONFLICTS", o) || named_in(o, "CONFLICTS", d) || named_in(d, "REPLACES", o) {
                out.push(format!("{} conflicts with {}", get(d, "NAME"), get(o, "NAME")));
            }
        }
    }
    out
}

fn show(c: &Change) -> String {
    let v = |v: &Option<String>| v.clone().unwrap_or_default();
    match (&c.from, &c.to) {
        (None, _) => format!("  + {} {}", c.pkg, v(&c.to)),
        (_, None) => format!("  - {} {}", c.pkg, v(&c.from)),
        (a, b) if a == b => format!("  = {} {} (installed again)", c.pkg, v(&c.to)),
        _ => format!("    {} {} -> {}", c.pkg, v(&c.from), v(&c.to)),
    }
}

/// 戻す向きに
fn back(c: &Change) -> Change {
    Change { from: c.to.clone(), to: c.from.clone(), ..c.clone() }
}

fn time(t: u64) -> String {
    let (t, mut tm) = (t as _, unsafe { std::mem::zeroed::<libc::tm>() });
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!("{:04}-{:02}-{:02} {:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min)
}

fn title(r: &Run) -> String {
    format!("{}  {}  {}  {}", r.n, time(r.t), r.by, r.cmd)
}

const UNDO_USAGE: &str = "usage: ap undo [-n] [RUN] [NAME...]
  puts back what one run of ap changed (the last one that is not undone yet; ap log shows the runs):
  the version before for what it upgraded, and what it installed is removed, what it removed installed.
  Everything is checked first, and nothing is changed if it cannot be done.
  -n      show what would be done
  NAME    only these packages of that run
ap undo again goes back one run more; to undo an undo, name its run.";

/// ap undo [-n] [RUN] [NAME...]
pub fn undo(args: &[String], repos: &[Repo]) {
    let (mut dry, mut n, mut only) = (false, None, vec![]);
    for a in args {
        match a.as_str() {
            "-h" | "--help" => return println!("{}", UNDO_USAGE),
            "-n" | "--dry-run" => dry = true,
            "--noconfirm" => {}
            _ if a.starts_with('-') => die(format!("undo: unrecognized option '{}' (ap undo --help)", a)),
            _ if n.is_none() && only.is_empty() && a.parse::<u64>().is_ok() => n = a.parse::<u64>().ok(),
            _ => only.push(a.clone()),
        }
    }
    if !dry && unsafe { libc::geteuid() } != 0 {
        eprintln!("error: you cannot perform this operation unless you are root.");
        exit(1);
    }
    unsafe { libc::signal(libc::SIGPIPE, if dry { libc::SIG_DFL } else { libc::SIG_IGN }) };
    let _lock = if dry { None } else { lock() };
    let (runs, db) = (pkglog::read(), installed());
    let have = versions(&db);
    let r = match n {
        Some(n) => runs.iter().find(|r| r.n == n).unwrap_or_else(|| die(format!("undo: no run {} in {} (ap log)", n, pkglog::LOG))),
        None => pkglog::latest(&runs, &have).unwrap_or_else(|| die("undo: nothing to undo (ap log)")),
    };
    let net = r.net();
    if let Some(x) = only.iter().find(|x| !net.iter().any(|c| c.pkg == **x)) {
        die(format!("undo: run {} did not change {} (ap log {})", r.n, x, r.n));
    }
    let p = pkglog::plan(&runs, r, &only, &have);
    println!(":: undo run {}", title(r));
    for s in &p.same {
        println!("note: {} was only installed again in the same version: left as it is", s);
    }
    for b in &p.back {
        println!("note: {} is already as it was before", b);
    }
    let mut bad: Vec<String> = p
        .moved
        .iter()
        .map(|(pkg, now, by)| {
            let now = now.as_ref().map_or("not installed any more".into(), |v| format!("{} now", v));
            format!("{} is {}{}", pkg, now, by.map_or(" (changed without a record)".into(), |b| format!(": run {} changed it after this one (ap undo {} first)", b, b)))
        })
        .collect();
    if p.todo.is_empty() && bad.is_empty() {
        return println!(" there is nothing to do");
    }

    // なにかする前に: ファイルがみなあるか、依存がそろうか
    let sync = sync_all(repos);
    let mut from: Vec<(Change, String, String)> = vec![];
    let mut fetch = vec![];
    let mut restored = vec![];
    let mut unread = false;
    for c in p.todo.iter().filter(|c| c.from.is_some()) {
        match source(c, &sync) {
            Ok(Source::Cache(file, sha)) => {
                restored.extend(file_pkginfo(&format!("{}/{}", CACHE, file)));
                from.push((c.clone(), format!("{}/{}", CACHE, file), sha));
            }
            Ok(Source::Repo(ri, file, sha)) => {
                restored.push(sync[&c.pkg].1.clone());
                from.push((c.clone(), format!("{}/{}", CACHE, file), sha.clone()));
                fetch.push((ri, file, sha));
            }
            Ok(Source::Unread) => unread = true,
            Err(e) => bad.push(e),
        }
    }
    // 読めないものがあれば、依存まではわからない
    if bad.is_empty() && !unread {
        bad = trouble(&db, &p.todo, &restored);
    }
    if !bad.is_empty() {
        for b in &bad {
            eprintln!("error: {}", b);
        }
        let part = if net.len() > 1 { format!("; ap undo {} NAME... undoes a part", r.n) } else { String::new() };
        die(format!("run {} is not undone, nothing was changed{}", r.n, part));
    }
    for c in &p.todo {
        println!("{}", show(&back(c)));
    }
    if dry {
        if unread {
            println!("note: the copies are for root to read: sudo ap undo -n checks them, and what depends on them, too");
        }
        return;
    }
    for (ri, file, sha) in &fetch {
        let mut m = meter::Meter::new(file, 0);
        let mut done = 0;
        let path = format!("{}/{}", CACHE, file);
        fs::create_dir_all(CACHE).unwrap_or_else(|e| die(e));
        let got = fetch_pkg(&repos[*ri], file, sha, &path, &mut |n, total| {
            m.set_total(total);
            m.update(n);
            done = n;
        });
        m.finish(done);
        got.unwrap_or_else(|e| die(format!("{}: {} (nothing was changed)", file, e)));
    }

    let _ = UNDOING.set(r.n);
    // この回が入れたものを外す。もどすものといっしょに入れられないものは先に、ほかはあとで (ファイルが移っていれば、
    // もどすものが引きついでから)
    let gone: Vec<String> = p.todo.iter().filter(|c| c.from.is_none()).map(|c| c.pkg.clone()).collect();
    let clash = |g: &String| restored.iter().any(|d| named_in(d, "CONFLICTS", &db[g].0) || named_in(&db[g].0, "CONFLICTS", d) || takes_over(d, &db[g].0) || takes_over(&db[g].0, d));
    let (first, rest): (Vec<String>, Vec<String>) = gone.into_iter().partition(clash);
    if !first.is_empty() {
        remove_with(&first, false);
    }
    for (k, (c, path, sha)) in from.iter().enumerate() {
        let later: Vec<String> = from[k + 1..].iter().map(|x| x.0.pkg.clone()).chain(rest.iter().cloned()).collect();
        install(path, c.reason != "1", &later, Some(sha));
        // 戻した版が、手で変えた設定の横に置いていった .pacnew
        let Some((d, _)) = db.get(&c.pkg) else { continue };
        for (f, hash) in list(d, "BACKUP").iter().filter_map(|b| b.split_once('\t')) {
            let new = format!("{}{}.pacnew", ROOT, f);
            if sha256_file(&new).is_ok_and(|h| h == hash) {
                let _ = fs::remove_file(&new);
            }
        }
    }
    if !rest.is_empty() {
        remove_with(&rest, false);
    }
    if let Some(me) = RUN.get() {
        println!(":: run {} is undone. to put it back: ap undo {}", r.n, me.n);
    }
}

// ---- ap log ----

const LOG_USAGE: &str = "usage: ap log [--all] [--json] [RUN | NAME]
  what ap changed, one run at a time, the newest first (10 of them without --all): when, who, the command.
  RUN     everything in that run, and whether it can be undone
  NAME    only the runs that changed this package";

pub fn log(args: &[String], repos: &[Repo]) {
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let (mut all, mut as_json, mut want) = (false, false, None);
    for a in args {
        match a.as_str() {
            "-h" | "--help" => return println!("{}", LOG_USAGE),
            "--all" => all = true,
            "--json" => as_json = true,
            _ if a.starts_with('-') || want.is_some() => die(format!("log: unexpected '{}' (ap log --help)", a)),
            _ => want = Some(a.clone()),
        }
    }
    let runs = pkglog::read();
    let one = want.as_ref().and_then(|w| w.parse::<u64>().ok());
    let done = pkglog::undone(&runs);
    let picked: Vec<&Run> = runs
        .iter()
        .rev()
        .filter(|r| match (one, &want) {
            (Some(n), _) => r.n == n,
            (_, Some(name)) => r.changes.iter().any(|c| c.pkg == *name),
            _ => true,
        })
        .take(if all || one.is_some() { usize::MAX } else { 10 })
        .collect();
    if as_json {
        return println!("{}", serde_json::to_string_pretty(&picked.iter().map(|r| r.json()).collect::<Vec<_>>()).unwrap_or_default());
    }
    if picked.is_empty() {
        match &want {
            Some(w) => die(format!("log: nothing about {} in {}", w, pkglog::LOG)),
            None => return println!("nothing yet (ap writes {} from its next change on)", pkglog::LOG),
        }
    }
    let all_done = |r: &Run| r.net().iter().all(|c| c.from == c.to || done.get(&r.n).is_some_and(|d| d.contains(&c.pkg)));
    for r in &picked {
        let net = r.net();
        let mut line = title(r);
        if let Some(u) = r.undo {
            line.push_str(&format!("  (undo of {})", u));
        }
        if done.get(&r.n).is_some_and(|d| !d.is_empty()) {
            line.push_str(if all_done(r) { "  (undone)" } else { "  (undone in part)" });
        }
        println!("{}", line);
        let shown: Vec<&Change> = net.iter().filter(|c| one.is_some() || want.as_ref().is_none_or(|w| c.pkg == *w)).collect();
        let max = if one.is_some() { usize::MAX } else { 8 };
        for c in shown.iter().take(max) {
            println!("{}", show(c));
        }
        if shown.len() > max {
            println!("    ... {} more (ap log {})", shown.len() - max, r.n);
        }
    }
    if let (Some(_), [r]) = (one, &picked[..]) {
        if all_done(r) {
            return println!("nothing of it is left to undo");
        }
        let db = installed();
        let have = versions(&db);
        let p = pkglog::plan(&runs, r, &[], &have);
        let sync = sync_all(repos);
        let why = p.moved.first().map(|m| format!("{} has changed since", m.0)).or_else(|| p.todo.iter().filter(|c| c.from.is_some()).find_map(|c| source(c, &sync).err()));
        match why {
            Some(w) => println!("cannot be undone as a whole: {}", w),
            None if p.todo.is_empty() => println!("nothing of it is left to undo"),
            None => println!("to undo it: sudo ap undo {}", r.n),
        }
    }
}
