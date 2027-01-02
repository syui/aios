// aipkg: pacman と同じ形式 (.pkg.tar.zst, .PKGINFO, repo の .db) を扱う小さなパッケージマネージャ
//
//   aipkg -S pkg...     リポジトリから入れる (依存も)
//   aipkg -Sy / -Syu [pkg...]   データベースの更新 / 全部を新しくする (pkg も一緒に入れる)
//   aipkg -Ss [word]    リポジトリを探す
//   aipkg -Si pkg       リポジトリのパッケージの情報
//   aipkg -Sc / -Scc    取ってきたファイルの置き場 (/var/cache/aipkg) の、いま入っている版のほか / ぜんぶを消す
//   aipkg -U file...    パッケージファイルを入れる
//   aipkg -R pkg...     外す (-Rs で、ほかに使うもののない依存も)
//   aipkg -Q / -Qi / -Ql [pkg]  入っているもの / 情報 / ファイル一覧
//   aipkg -Qo FILE...          そのファイルのパッケージ (/ のない名前は PATH から)
//   aipkg -Qe / -Qd / -Qdt     自分で入れたもの / 依存で入ったもの / そのうち、もうだれも使っていないもの
//   aipkg -Qu [NAME...]        入っているもののうち、同期データベース (ap -Sy) に新しい版があるもの (名前 版 -> 新しい版)
//   -S --needed で、同じ版が入っているものは飛ばす。-Qq -Qlq -Quq は名前だけ。--help で一覧
//   知らないオプションは、なにもせずに断る (pacman と同じ)。入れはじめたら、出力の読み手がいなくなっても (ap -Syu | head)
//   続けて、Ctrl-C や切れた端末では、いま入れているパッケージを入れおわってから止まる
//   aipkg log [--all] [--json] [RUN|NAME]   ap がしたこと (いつ、だれが、どの版からどの版へ: lib/pkglog.rs)
//   aipkg undo [-n] [RUN] [NAME...]         1 回ぶんを前の版に戻す (lib/undo.rs)
//   aipkg image [--conf FILE] [-o OUT] DEF.json   パッケージから最小の container image (OCI) を作る (src/lib/oci.rs)
//   aipkg image pull NAME... / ls / rm NAME...      registry の image を置き場 (~/.cache/ai.syui.os/images) に (aibox --image が動かす)
//
// 設定は /etc/aipkg.conf (pacman.conf と同じ書き方で、[repo] の Server と、[options] の NoExtract を読む)。
// Server のところの db は aios.db (aarch64/rust/aios.db, aarch64/c/aios.db)。aipkg だけの書き方で、ほかの名前なら
// DbFile = core.db、中身を決めておくなら DbSha256 = HEX (日付で止まった Arch の置き場を x86_64 で使う。db の中に
// パッケージごとの sha256 があるので、db のハッシュを決めれば、入るものはぜんぶ決まる)。ハッシュを決めていない db は、署名
// (aios.db.sig: lib/dbsig.rs) を確かめる。鍵は ai のもので、ほかの鍵なら SigKey = HEX (ed25519 の公開鍵。いくつでも)、
// 見ないなら SigLevel = Never ([options] に書けば、そのあとのみな)。file:// だけのところは見ない。PkgServer は、パッケージだけを
// 先に取りにいく近いミラー (db は取らない。中身は db の sha256 で確かめるので、なくても、ちがっても、Server へ行く)
// パッケージはメモリにためずに /var/cache/aipkg へ書き (切れたら続きから)、そこから入れる
/// 出力。読み手がいなくなっても panic しない (書きかえるときは SIGPIPE を無視しているので。main を見る)
fn out(fd: i32, a: std::fmt::Arguments) {
    use std::io::Write;
    let r = if fd == 1 { io::stdout().write_fmt(a) } else { io::stderr().write_fmt(a) };
    if r.is_err_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
        && let Ok(null) = fs::OpenOptions::new().write(true).open("/dev/null")
    {
        // このあと動かす post_install なども、そのパイプで死なないように
        unsafe { libc::dup2(std::os::fd::AsRawFd::as_raw_fd(&null), fd) };
    }
}
macro_rules! println {
    () => { crate::out(1, format_args!("\n")) };
    ($($a:tt)*) => { crate::out(1, format_args!("{}\n", format_args!($($a)*))) };
}
macro_rules! eprintln {
    ($($a:tt)*) => { crate::out(2, format_args!("{}\n", format_args!($($a)*))) };
}

#[path = "../lib/dbsig.rs"]
mod dbsig;
#[path = "../lib/hooks.rs"]
mod hooks;
#[path = "../lib/http.rs"]
mod http;
#[path = "../lib/meter.rs"]
mod meter;
#[path = "../lib/tls.rs"]
mod tls;
#[path = "../lib/trial.rs"]
mod trial;
#[path = "../lib/oci.rs"]
mod oci;
#[path = "../lib/ocistore.rs"]
mod ocistore;
#[path = "../lib/pkglog.rs"]
mod pkglog;
#[path = "../lib/place.rs"]
mod place;
#[path = "../lib/undo.rs"]
mod undo;

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::process::exit;

const CONF: &str = "/etc/aipkg.conf";
const DBPATH: &str = "/var/lib/aipkg";
const CACHE: &str = "/var/cache/aipkg";
/// Server のところにあるデータベースの名前 (リポジトリの名前によらない。DbFile で変えられる)
const DB_FILE: &str = "aios.db";
const ROOT: &str = "/";
const ARCH: &str = std::env::consts::ARCH;
/// これより大きいパッケージは、入れたらキャッシュに残さない (airse のデータで、落としたものと広げたものの 2 つぶんの
/// 場所をとりつづけないように)
const CACHE_MAX: u64 = 512 << 20;

type Desc = BTreeMap<String, Vec<String>>;

/// 入れた・消したパッケージに systemd のユニットがあった (おしまいに init に読みなおさせる)
static UNITS_CHANGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 共有ライブラリを入れたか消したか (終わりに ldconfig)
static LIBS_CHANGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 取ってこられなかったデータベースがある (-Sy、-Syu の終わりの番号)
static NOT_UPDATED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// init がユニットを読むところ (unit.rs の UNIT_DIRS。aiwm.service.d/ のような drop-in も) のファイルか
fn is_unit(path: &str) -> bool {
    let p = path.trim_start_matches('/');
    (p.starts_with("usr/lib/systemd/system/") || p.starts_with("etc/systemd/system/")) && !p.ends_with('/')
}

/// 新しいカーネルを、試すところに置いた (終わりに、起こしなおすと試すことを言う)
static KERNEL_ON_TRIAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// カーネル (/boot/Image) を上げるとき: いまのものはそのままにして、新しいものは 1 回だけ試す (trial.rs: 起動しなければ、
/// つぎは前のもので起きる。aios install kernel と同じ)。試せない機械 (QEMU がじかに起動する、ラズパイなど) では、これまで
/// どおりに置きかえる (false)
fn on_trial(rel: &str, dest: &str) -> bool {
    if format!("{}{}", ROOT, rel) != trial::IMAGE || !fs::metadata(dest).is_ok_and(|m| m.is_file()) {
        return false;
    }
    match trial::can() {
        Ok(()) => true,
        Err(why) => {
            println!("\nnote: the new kernel replaces {} at once, without a trial: {}", trial::IMAGE, why);
            false
        }
    }
}

/// 展開しおわったカーネル (/boot/Image.new) を試す entry を作る。いまのものと同じなら、試すものはない
fn start_trial() {
    if fs::read(trial::NEW).is_ok_and(|n| fs::read(trial::IMAGE).is_ok_and(|i| i == n)) {
        trial::cancel();
        return KERNEL_ON_TRIAL.store(false, std::sync::atomic::Ordering::Relaxed);
    }
    match trial::stage() {
        Ok(_) => KERNEL_ON_TRIAL.store(true, std::sync::atomic::Ordering::Relaxed),
        Err(e) => {
            // 試す entry が作れない: 置きかえる (上げたのに古いまま、にはしない)
            println!("warning: {}: replacing {} without a trial", e, trial::IMAGE);
            if let Err(e) = trial::promote() {
                println!("warning: {}", e);
            }
        }
    }
}

fn tell_trial() {
    if KERNEL_ON_TRIAL.load(std::sync::atomic::Ordering::Relaxed) {
        println!(":: the new kernel is on trial: reboot to use it. It is started once ({}); if it does not come up, the next boot goes back to the one you have now (aios get boot.last)", trial::NEW);
    }
}

/// ユニットを入れた・消したら、init に読みなおさせる (systemctl daemon-reload。pacman の systemd のフックと同じ。
/// 前は入れたばかりの aiwm.service を systemctl start が見つけられなかった)。init のいないところ (chroot など) では
/// systemctl がすぐにしくじるだけ
fn reload_units() {
    if !UNITS_CHANGED.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    println!(":: reloading systemd units");
    let ok = std::process::Command::new("/usr/bin/systemctl")
        .arg("daemon-reload")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        println!(" init is not running here; the units are read at the next boot");
    }
}

/// あるあいだ、Ctrl-C と、切れた端末と、止める合図を待たせる (パッケージを入れかけのまま終わらないように。
/// 子のプロセスでは std がもとにもどす)
struct Whole(libc::sigset_t);

impl Whole {
    fn new() -> Whole {
        unsafe {
            let (mut set, mut old) = (std::mem::zeroed(), std::mem::zeroed());
            libc::sigemptyset(&mut set);
            for s in [libc::SIGINT, libc::SIGHUP, libc::SIGTERM] {
                libc::sigaddset(&mut set, s);
            }
            libc::sigprocmask(libc::SIG_BLOCK, &set, &mut old);
            Whole(old)
        }
    }
}

impl Drop for Whole {
    fn drop(&mut self) {
        unsafe { libc::sigprocmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut()) };
    }
}

fn die(msg: impl std::fmt::Display) -> ! {
    eprintln!("error: {}", msg);
    exit(1)
}

/// %KEY%\n値\n値\n\n の並び (pacman の desc 形式)
fn parse_desc(s: &str) -> Desc {
    let mut d = Desc::new();
    let mut key: Option<String> = None;
    for line in s.lines() {
        if line.len() > 2 && line.starts_with('%') && line.ends_with('%') {
            key = Some(line[1..line.len() - 1].to_string());
            d.entry(key.clone().unwrap()).or_default();
        } else if line.is_empty() {
            key = None;
        } else if let Some(k) = &key {
            d.get_mut(k).unwrap().push(line.to_string());
        }
    }
    d
}

fn write_desc(d: &Desc) -> String {
    let mut s = String::new();
    for (k, vs) in d {
        s.push_str(&format!("%{}%\n", k));
        for v in vs {
            s.push_str(v);
            s.push('\n');
        }
        s.push('\n');
    }
    s
}

fn get<'a>(d: &'a Desc, k: &str) -> &'a str {
    d.get(k).and_then(|v| v.first()).map_or("", |s| s.as_str())
}

fn list<'a>(d: &'a Desc, k: &str) -> &'a [String] {
    d.get(k).map_or(&[], |v| v.as_slice())
}

/// 依存の書き方 (name>=1.0 など) から名前だけ
fn dep_name(dep: &str) -> &str {
    dep.split(['<', '>', '=']).next().unwrap_or(dep)
}

/// .PKGINFO の名前と desc の名前
const PKGINFO_KEYS: &[(&str, &str)] = &[
    ("pkgname", "NAME"),
    ("pkgbase", "BASE"),
    ("pkgver", "VERSION"),
    ("pkgdesc", "DESC"),
    ("url", "URL"),
    ("builddate", "BUILDDATE"),
    ("packager", "PACKAGER"),
    ("size", "SIZE"),
    ("arch", "ARCH"),
    ("license", "LICENSE"),
    ("depend", "DEPENDS"),
    ("optdepend", "OPTDEPENDS"),
    ("provides", "PROVIDES"),
    ("conflict", "CONFLICTS"),
    ("replaces", "REPLACES"),
    ("backup", "BACKUP"),
    // ap が入っているファイルから作ったものだけ (undo.rs): 中身のない、いまのままにしておく設定。「パス<TAB>もとの sha256」
    ("keep", "KEEP"),
];

/// .PKGINFO (key = value) を desc の形に
fn parse_pkginfo(s: &str) -> Desc {
    let mut d = Desc::new();
    for line in s.lines() {
        let Some((k, v)) = line.split_once(" = ") else { continue };
        if let Some((_, key)) = PKGINFO_KEYS.iter().find(|(pk, _)| *pk == k.trim()) {
            d.entry(key.to_string()).or_default().push(v.trim().to_string());
        }
    }
    d
}

// ---- バージョン比較 (pacman の vercmp と同じ) ----

/// epoch (数字だけのとき。なければ 0)、版、pkgrel
fn split_evr(v: &str) -> (&str, &str, Option<&str>) {
    let (epoch, rest) = match v.split_once(':') {
        Some((e, r)) if e.bytes().all(|c| c.is_ascii_digit()) => (if e.is_empty() { "0" } else { e }, r),
        _ => ("0", v),
    };
    match rest.rsplit_once('-') {
        Some((ver, rel)) => (epoch, ver, Some(rel)),
        None => (epoch, rest, None),
    }
}

/// pacman の rpmvercmp と同じ: 数字のならびと字のならびを、前から順にくらべる。数字は字より新しく、終わったものは、字の
/// のこるもの (1.0rc1) より新しく、数字ののこるもの (1.0.1) より古い
fn rpmvercmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    // 頭から f の続くところと、そののこり
    fn split(s: &[u8], f: impl Fn(&u8) -> bool) -> (&[u8], &[u8]) {
        s.split_at(s.iter().position(|c| !f(c)).unwrap_or(s.len()))
    }
    if a == b {
        return Equal;
    }
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    while !a.is_empty() && !b.is_empty() {
        let (sa, sb);
        (sa, a) = split(a, |c| !c.is_ascii_alphanumeric());
        (sb, b) = split(b, |c| !c.is_ascii_alphanumeric());
        if a.is_empty() || b.is_empty() {
            break;
        }
        if sa.len() != sb.len() {
            return sa.len().cmp(&sb.len());
        }
        let num = a[0].is_ascii_digit();
        let kind = |c: &u8| if num { c.is_ascii_digit() } else { c.is_ascii_alphabetic() };
        let (mut x, mut y);
        (x, a) = split(a, kind);
        (y, b) = split(b, kind);
        if y.is_empty() {
            return if num { Greater } else { Less };
        }
        if num {
            (x, y) = (split(x, |c| *c == b'0').1, split(y, |c| *c == b'0').1);
        }
        let o = if num { x.len().cmp(&y.len()).then(x.cmp(y)) } else { x.cmp(y) };
        if o != Equal {
            return o;
        }
    }
    match (a.first(), b.first()) {
        (None, None) => Equal,
        (Some(c), _) if c.is_ascii_alphabetic() => Less,
        (None, Some(c)) if !c.is_ascii_alphabetic() => Less,
        _ => Greater,
    }
}

fn vercmp(a: &str, b: &str) -> std::cmp::Ordering {
    let (ea, va, ra) = split_evr(a);
    let (eb, vb, rb) = split_evr(b);
    rpmvercmp(ea, eb).then_with(|| rpmvercmp(va, vb)).then_with(|| match (ra, rb) {
        (Some(ra), Some(rb)) => rpmvercmp(ra, rb),
        _ => std::cmp::Ordering::Equal,
    })
}

/// vercmp という名前で呼ばれたとき (Arch のパッケージの .INSTALL が、前の版を見るのに使う)。答えも終わりの番号も pacman のものと同じ
fn vercmp_main(args: &[String]) -> i32 {
    let usage = "Usage: vercmp <ver1> <ver2>";
    let help = args.first().is_some_and(|a| a == "-h" || a == "--help");
    if help || args.is_empty() {
        eprintln!("{}\n\nPrints -1, 0 or 1: ver1 is older than ver2, the same, or newer.", usage);
        return if help { 0 } else { 2 };
    }
    let [a, b] = args else {
        eprintln!("error: {} argument(s) specified\n\n{}", args.len(), usage);
        return 1;
    };
    println!("{}", vercmp(a, b) as i32);
    0
}

// ---- 設定とリポジトリ ----

#[derive(Clone)]
struct Repo {
    name: String,
    servers: Vec<String>,
    /// パッケージだけを先に取りにいくところ (PkgServer)
    mirrors: Vec<String>,
    /// Server のところの db の名前
    db: String,
    /// db の sha256 (決めてあれば)
    sum: Option<String>,
    /// db の署名の鍵 (SigKey。なければ dbsig::KEYS)
    keys: Vec<[u8; 32]>,
    /// 署名を見ない (SigLevel = Never)
    never: bool,
}

impl Repo {
    /// db の署名を確かめるか: 中身を決めていないもので、外から取るもの
    fn signed(&self) -> bool {
        !self.never && self.sum.is_none() && !self.servers.iter().all(|s| s.starts_with("file://"))
    }

    /// db を取ってきて確かめる: (db, 署名とその時刻)
    fn fetch_db(&self) -> Result<(Vec<u8>, Option<(Vec<u8>, u32)>), String> {
        let mut why = String::new();
        // db と署名は別に取るので、あいだに新しいものが置かれると合わない: もう 1 度
        for _ in 0..2 {
            let db = fetch_any(&self.servers, &self.db).map_err(|e| e.to_string())?;
            if self.sum.as_ref().is_some_and(|want| *want != sha256_hex(&db)) {
                return Err(format!("{} does not match DbSha256", self.db));
            }
            if !self.signed() {
                return Ok((db, None));
            }
            let file = format!("{}.sig", self.db);
            let sig = fetch_any(&self.servers, &file).map_err(|e| format!("{}: {}", file, e))?;
            match self.check(&db, &sig) {
                Ok(at) => return Ok((db, Some((sig, at)))),
                Err(e) => why = format!("{}: {}", file, e),
            }
        }
        Err(why)
    }

    fn check(&self, db: &[u8], sig: &[u8]) -> Result<u32, String> {
        dbsig::check(db, sig, if self.keys.is_empty() { &dbsig::KEYS } else { &self.keys }, &format!("{}/{}", ARCH, self.name))
    }
}

fn read_conf() -> Vec<Repo> {
    parse_conf(CONF)
}

fn parse_conf(path: &str) -> Vec<Repo> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let mut repos: Vec<Repo> = vec![];
    let mut never = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            if name != "options" {
                repos.push(Repo { name: name.to_string(), servers: vec![], mirrors: vec![], db: DB_FILE.to_string(), sum: None, keys: vec![], never });
            }
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        if k.trim() == "SigLevel" {
            let v = match v.trim() {
                "Never" => true,
                "Required" => false,
                v => die(format!("{}: SigLevel is Required or Never, not {}", path, v)),
            };
            *repos.last_mut().map_or(&mut never, |r| &mut r.never) = v;
        } else if let Some(r) = repos.last_mut() {
            match k.trim() {
                "Server" => r.servers.push(v.trim().replace("$repo", &r.name).replace("$arch", ARCH)),
                "PkgServer" => r.mirrors.push(v.trim().replace("$repo", &r.name).replace("$arch", ARCH)),
                "DbFile" => r.db = v.trim().to_string(),
                "DbSha256" => r.sum = Some(v.trim().to_lowercase()),
                "SigKey" => r.keys.push(dbsig::key(v).unwrap_or_else(|| die(format!("{}: SigKey is an ed25519 public key in 64 hex digits", path)))),
                _ => {}
            }
        }
    }
    repos
}

/// [options] の NoExtract: 広げないファイルの名前 (頭の / なし、* はなんでも。! をつけると、その前の行から外す。
/// あとに書いたものが勝つ。pacman.conf と同じ)
fn no_extract(text: &str) -> Vec<String> {
    let lines = text.lines().map(str::trim).skip_while(|l| *l != "[options]").skip(1).take_while(|l| !l.starts_with('['));
    lines
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| k.trim() == "NoExtract")
        .flat_map(|(_, v)| v.split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .collect()
}

/// * だけの glob (/ も * に入る。pacman の NoExtract の fnmatch と同じ)
fn glob(pat: &str, s: &str) -> bool {
    match pat.split_once('*') {
        None => pat == s,
        Some((head, rest)) => {
            let Some(s) = s.strip_prefix(head) else { return false };
            (0..=s.len()).filter(|i| s.is_char_boundary(*i)).any(|i| glob(rest, &s[i..]))
        }
    }
}

fn skipped(pats: &[String], file: &str) -> bool {
    pats.iter().rev().find_map(|p| match p.strip_prefix('!') {
        Some(p) => glob(p, file).then_some(false),
        None => glob(p, file).then_some(true),
    }) == Some(true)
}

fn fetch(url: &str) -> io::Result<Vec<u8>> {
    if let Some(path) = url.strip_prefix("file://") {
        return fs::read(path);
    }
    http::get(url, Some(tls::connect))
}

/// url を path へ (http(s) は続きから取れる download、file:// は写す)
fn fetch_to(url: &str, path: &str, progress: &mut dyn FnMut(u64, u64)) -> io::Result<()> {
    if let Some(src) = url.strip_prefix("file://") {
        return fs::copy(src, path).map(|n| progress(n, n));
    }
    http::download_checked_later(url, Some(tls::connect), path, progress)
}

/// リポジトリ r のパッケージ file を path へ取って、sha256 (want) を確かめる。ミラー (want のあるときだけ) が先で、
/// ないか、中身がちがえば、つぎへ。つながらないミラーには、もう聞かない
fn fetch_pkg(r: &Repo, file: &str, want: &str, path: &str, progress: &mut dyn FnMut(u64, u64)) -> io::Result<()> {
    static DEAD: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(vec![]);
    let mut last = io::Error::other("no Server configured");
    let mirrors = r.mirrors.iter().filter(|_| !want.is_empty()).map(|s| (s, true));
    for (s, mirror) in mirrors.chain(r.servers.iter().map(|s| (s, false))) {
        if mirror && DEAD.lock().unwrap().contains(s) {
            continue;
        }
        let url = format!("{}/{}", s.trim_end_matches('/'), file);
        // 前の、とちゅうまでのもの (ほかのところから取ったかもしれない) の続きが合わなければ、はじめから取りなおす
        let resumed = !want.is_empty() && fs::metadata(format!("{}.part", path)).is_ok();
        let good = || want.is_empty() || sha256_file(path).is_ok_and(|h| h == want);
        let mut r = fetch_to(&url, path, &mut *progress);
        if resumed && r.is_ok() && !good() {
            r = fetch_to(&url, path, &mut *progress);
        }
        match r {
            Ok(()) if good() => return Ok(()),
            Ok(()) => {
                let _ = fs::remove_file(path);
                last = io::Error::other("checksum mismatch");
            }
            Err(e) => {
                if mirror && !e.to_string().contains("HTTP 4") {
                    DEAD.lock().unwrap().push(s.clone());
                }
                last = e;
            }
        }
    }
    Err(last)
}

fn fetch_any(servers: &[String], file: &str) -> io::Result<Vec<u8>> {
    let mut last = io::Error::other("no Server configured");
    for s in servers {
        match fetch(&format!("{}/{}", s.trim_end_matches('/'), file)) {
            Ok(b) => return Ok(b),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// zstd / gzip / 無圧縮の tar (頭の数バイトで見分ける)
fn tar_reader<'a>(mut r: Box<dyn BufRead + 'a>) -> Box<dyn Read + 'a> {
    let head = r.fill_buf().map(|b| b.get(..4).map(|h| h.to_vec()).unwrap_or_default()).unwrap_or_default();
    match head.as_slice() {
        [0x28, 0xb5, 0x2f, 0xfd] => match ruzstd::decoding::StreamingDecoder::new(r) {
            Ok(d) => Box::new(d),
            Err(e) => die(format!("bad zstd data: {}", e)),
        },
        [0x1f, 0x8b, ..] => Box::new(flate2::read::GzDecoder::new(r)),
        _ => Box::new(r),
    }
}

/// 読んだバイト数を数えて progress(合わせて何バイト目か) を呼ぶ
struct Count<'a, R: Read> {
    r: R,
    n: u64,
    progress: &'a mut dyn FnMut(u64),
}

impl<R: Read> Read for Count<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let k = self.r.read(buf)?;
        self.n += k as u64;
        (self.progress)(self.n);
        Ok(k)
    }
}

/// パッケージのファイルを tar として開く。読み進めるたびに progress(読んだバイト数) を呼ぶ
fn open_pkg<'a>(path: &str, progress: &'a mut dyn FnMut(u64)) -> io::Result<Box<dyn Read + 'a>> {
    let f = fs::File::open(path)?;
    let c = Count { r: f, n: 0, progress };
    Ok(tar_reader(Box::new(BufReader::with_capacity(256 * 1024, c))))
}

/// パッケージのファイルの .PKGINFO だけ。-U が入れる前に依存を見る。tar のはじめに、. で始まるファイル (.BUILDINFO、.MTREE、
/// .PKGINFO、.INSTALL) が並んでいて、順は決まっていない (Arch のものは .PKGINFO が 3 つめのことがある)。中身まで来たら、ない
fn file_pkginfo(path: &str) -> Option<Desc> {
    let mut quiet = |_: u64| {};
    pkginfo_in(open_pkg(path, &mut quiet).ok()?)
}

fn pkginfo_in(r: impl Read) -> Option<Desc> {
    for e in tar::Archive::new(r).entries().ok()? {
        let mut e = e.ok()?;
        let name = e.path().ok()?.to_string_lossy().into_owned();
        if name == ".PKGINFO" {
            let mut s = String::new();
            e.read_to_string(&mut s).ok()?;
            return Some(parse_pkginfo(&s));
        }
        if !name.starts_with('.') || name.contains('/') {
            return None;
        }
    }
    None
}

/// ファイルの sha256 (少しずつ読む)
fn sha256_file(path: &str) -> io::Result<String> {
    let mut f = fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|x| format!("{:02x}", x)).collect())
}

/// 同期データベース (repo.db) の中身: パッケージ名 → desc
fn sync_db(repo: &str) -> BTreeMap<String, Desc> {
    let mut out = BTreeMap::new();
    let Ok(bytes) = fs::read(format!("{}/sync/{}.db", DBPATH, repo)) else { return out };
    let mut ar = tar::Archive::new(tar_reader(Box::new(io::Cursor::new(bytes))));
    let Ok(entries) = ar.entries() else { return out };
    for e in entries.flatten() {
        let mut e = e;
        let path = e.path().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
        if path.ends_with("/desc") {
            let mut s = String::new();
            if e.read_to_string(&mut s).is_ok() {
                let d = parse_desc(&s);
                out.insert(get(&d, "NAME").to_string(), d);
            }
        }
    }
    out
}

/// パッケージ名 → (リポジトリ, desc)。先に書いたリポジトリが勝つ
fn sync_all(repos: &[Repo]) -> BTreeMap<String, (usize, Desc)> {
    let mut out = BTreeMap::new();
    for (i, r) in repos.iter().enumerate() {
        for (name, d) in sync_db(&r.name) {
            out.entry(name).or_insert((i, d));
        }
    }
    out
}

// ---- ローカルデータベース ----

fn local_dir(name: &str, ver: &str) -> String {
    format!("{}/local/{}-{}", DBPATH, name, ver)
}

/// local のディレクトリの名前 (NAME-VERSION-RELEASE) の NAME
fn local_name(dir: &str) -> Option<&str> {
    Some(dir.rsplit_once('-')?.0.rsplit_once('-')?.0)
}

/// 入っているもの: 名前 → (desc, ファイル一覧)。上げるとちゅうで止まって 2 つの版があれば、あとから入れたもの
fn installed() -> BTreeMap<String, (Desc, Vec<String>)> {
    let mut out = BTreeMap::new();
    let Ok(rd) = fs::read_dir(format!("{}/local", DBPATH)) else { return out };
    for e in rd.flatten() {
        let dir = e.path();
        let Ok(desc) = fs::read_to_string(dir.join("desc")) else { continue };
        let d = parse_desc(&desc);
        let at = |d: &Desc| get(d, "INSTALLDATE").parse().unwrap_or(0u64);
        let name = get(&d, "NAME").to_string();
        if out.get(&name).is_some_and(|(o, _)| at(o) > at(&d)) {
            continue;
        }
        let files = fs::read_to_string(dir.join("files")).map(|f| list(&parse_desc(&f), "FILES").to_vec()).unwrap_or_default();
        out.insert(name, (d, files));
    }
    out
}

// ---- 入れる / 外す ----

/// パッケージを入れる。中身は 1 回だけ読む (先頭の .PKGINFO を読んでから、ファイルを順に展開する)。
/// ほかのパッケージのファイルとぶつかったら、ここで作ったファイルを消して止まる。later: このあと新しくするもの。
/// その古い版のファイルとなら、ぶつかっても引きつぐ (新しい版にもまだあれば、それを入れるときに止まる)。sum: わかっている sha256
fn install(path: &str, explicit: bool, later: &[String], sum: Option<&str>) {
    let _whole = Whole::new();
    let size = fs::metadata(path).map_or(0, |m| m.len());
    let read = std::cell::Cell::new(0u64);
    let mut progress = |n: u64| read.set(n);
    let mut ar = tar::Archive::new(open_pkg(path, &mut progress).unwrap_or_else(|e| die(format!("{}: {}", path, e))));
    ar.set_preserve_permissions(true);
    ar.set_preserve_mtime(true);
    ar.set_overwrite(true);

    // .PKGINFO を読んでから決まるもの
    struct Ready<'a> {
        info: Desc,
        name: String,
        ver: String,
        old: Option<&'a (Desc, Vec<String>)>,
        /// ほかのパッケージのファイル → そのパッケージ
        owners: BTreeMap<&'a str, &'a str>,
        backup: BTreeSet<String>,
        old_hashes: BTreeMap<String, String>,
        meter: meter::Meter,
    }
    let db = installed();
    let skip = no_extract(&fs::read_to_string(CONF).unwrap_or_default());
    let mut ready: Option<Ready> = None;
    let mut files: Vec<String> = vec![];
    let mut created: Vec<String> = vec![];
    // 新しい版が置いたリンク (古い版だけのファイルを消すとき、この先はたどらない)
    let mut new_links: Vec<String> = vec![];
    let mut new_backup = vec![];
    // カーネルを、試すところに置いた
    let mut trying = false;
    // 引きついだファイル (前の持ち主, ファイル)
    let mut taken: Vec<(String, String)> = vec![];
    // .INSTALL (post_install などの関数)
    let mut script: Option<String> = None;
    // 上げる前の版のファイル (ap undo のため)
    let mut kept: Option<(String, String)> = None;
    let fail = |created: &[String], msg: String| -> ! {
        // メーターの行のあとに出す
        if unsafe { libc::isatty(1) } == 1 {
            println!();
        }
        // 作りかけのファイルを片付ける (前からあったものは触らない)
        for f in created.iter().rev() {
            let p = format!("{}{}", ROOT, f);
            let _ = if f.ends_with('/') { fs::remove_dir(&p) } else { fs::remove_file(&p) };
        }
        die(msg)
    };
    for e in ar.entries().unwrap_or_else(|e| die(e)) {
        let mut e = e.unwrap_or_else(|e| fail(&created, format!("{}: {}", path, e)));
        let epath = e.path().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
        if epath.starts_with('.') {
            if epath == ".PKGINFO" {
                let mut s = String::new();
                e.read_to_string(&mut s).unwrap_or_else(|err| die(format!("{}: {}", path, err)));
                let info = parse_pkginfo(&s);
                let name = get(&info, "NAME").to_string();
                let ver = get(&info, "VERSION").to_string();
                let arch = get(&info, "ARCH");
                if arch != ARCH && arch != "any" {
                    die(format!("{}: package is for {}, not {}", name, arch, ARCH));
                }
                // replaces: -U でも、置きかえられる古いパッケージ (入っていれば) を先に外す (-S と同じ)
                let replaced: Vec<String> = db.iter().filter(|(o, (od, _))| **o != name && takes_over(&info, od)).map(|(o, _)| o.clone()).collect();
                if !replaced.is_empty() {
                    let after: Vec<&Desc> = db.iter().filter(|(o, _)| !replaced.contains(o) && **o != name).map(|(_, (d, _))| d).chain([&info]).collect();
                    stop_if_broken(&info, &db, &after);
                    println!(":: replacing {} with {}", replaced.join(", "), name);
                    remove_with(&replaced, false);
                    return install(path, explicit, later, sum);
                }
                // conflicts: いっしょに入れられないもの (どちらに書いてあっても)。広げはじめる前に止める
                if let Some((c, _)) = db.iter().find(|(o, (od, _))| **o != name && named_in(&info, "CONFLICTS", od)) {
                    die(format!("{}: conflicts with {} (installed). remove it first, or keep {}", name, c, c));
                }
                if let Some((c, _)) = db.iter().find(|(o, (od, _))| **o != name && named_in(od, "CONFLICTS", &info)) {
                    die(format!("{}: {} (installed) conflicts with it", name, c));
                }
                let old = db.get(&name);
                let mut owners = BTreeMap::new();
                for (other, (_, ofiles)) in &db {
                    if *other != name {
                        for f in ofiles.iter().filter(|f| !f.ends_with('/')) {
                            owners.insert(f.as_str(), other.as_str());
                        }
                    }
                }
                if let Some((od, of)) = old.filter(|(od, _)| get(od, "VERSION") != ver) {
                    kept = undo::keep_old(od, of);
                }
                let label = match old {
                    Some((od, _)) => format!("upgrading {} ({} -> {})", name, get(od, "VERSION"), ver),
                    None => format!("installing {} ({})", name, ver),
                };
                let backup = list(&info, "BACKUP").iter().cloned().collect();
                let old_hashes = old.map(|(od, _)| backups(od).collect()).unwrap_or_default();
                ready = Some(Ready { info, name, ver, old, owners, backup, old_hashes, meter: meter::Meter::new(&label, size) });
            } else if epath == ".INSTALL" {
                let mut s = String::new();
                if e.read_to_string(&mut s).is_ok() {
                    script = Some(s);
                }
            }
            continue;
        }
        let Some(r) = ready.as_mut() else { die(format!("{}: no .PKGINFO before the files", path)) };
        r.meter.update(read.get());
        let mut rel = epath.trim_start_matches("./").to_string();
        if e.header().entry_type().is_dir() && !rel.ends_with('/') {
            rel.push('/');
        }
        if skipped(&skip, rel.trim_end_matches('/')) {
            continue;
        }
        if let Some(other) = r.owners.get(rel.as_str()) {
            if !later.iter().any(|l| l == other) {
                let msg = format!("{}: /{} exists in {}", r.name, rel, other);
                fail(&created, msg);
            }
            taken.push((other.to_string(), rel.clone()));
        }
        files.push(rel.clone());
        let dest = format!("{}{}", ROOT, rel.trim_end_matches('/'));
        if e.header().entry_type().is_symlink() {
            new_links.push(rel.clone());
        }
        // 種類がかわった (古い版のディレクトリがリンクに、リンクがディレクトリに。xkeyboard-config 2.48 のように
        // 配布元が置き場所を変えたとき): 古い版のもの (か、だれのものでもないリンク) なら外してから広げる。
        // ほかのパッケージのものはそのまま (広げられずに止まる)
        if let Ok(m) = fs::symlink_metadata(&dest) {
            let is_dir = e.header().entry_type().is_dir();
            let key = rel.trim_end_matches('/');
            if is_dir && m.file_type().is_symlink() && !r.owners.contains_key(key) {
                let _ = fs::remove_file(&dest);
            } else if !is_dir && m.is_dir() {
                let old_files: BTreeSet<&str> = r.old.map(|(_, of)| of.iter().map(|f| f.trim_end_matches('/')).collect()).unwrap_or_default();
                if only_these(&dest, key, &old_files) {
                    let _ = fs::remove_dir_all(&dest);
                }
            }
        }
        // /etc のリンクを、前に入れてからだれかがファイルに替えた (/etc/resolv.conf: networkd.service が、書いてある DNS を
        // 書く)。リンクにもどすと、次の起動まで名前が引けない。そのまま残す
        let replaced = e.header().entry_type().is_symlink()
            && epath.starts_with("etc/")
            && r.old.is_some_and(|(_, of)| of.contains(&rel))
            && fs::symlink_metadata(&dest).is_ok_and(|m| m.is_file());
        if replaced {
            continue;
        }
        if fs::symlink_metadata(&dest).is_err() {
            created.push(rel.clone());
        }
        if r.backup.contains(&epath) {
            let mut data = vec![];
            e.read_to_end(&mut data).unwrap_or_else(|err| fail(&created, format!("{}: /{}: {}", r.name, epath, err)));
            let mode = e.header().mode().unwrap_or(0o644);
            let hash = sha256_hex(&data);
            let old_hash = r.old_hashes.get(&epath).map(String::as_str);
            // 今あるものが新しい版とも、前に入れた版とも違えば、手で変えたもの
            let changed = fs::read(&dest).is_ok_and(|cur| {
                let h = sha256_hex(&cur);
                h != hash && old_hash != Some(h.as_str())
            });
            // 手で変えていても、パッケージの版が前と同じなら今のものをそのまま使う (pacman と同じ)
            if changed && old_hash == Some(hash.as_str()) {
                new_backup.push(format!("{}\t{}", epath, hash));
                continue;
            }
            let target = if changed {
                println!("warning: /{} installed as /{}.pacnew", epath, epath);
                format!("{}.pacnew", dest)
            } else {
                dest
            };
            write_file(&target, &data, mode).unwrap_or_else(|err| fail(&created, format!("{}: {}: {}", r.name, target, err)));
            new_backup.push(format!("{}\t{}", epath, hash));
            continue;
        }
        // 古い版では設定ファイルだったもの: 手で変えてあれば、上書きする前に残す
        if let Some(hash) = r.old_hashes.get(&epath) {
            save_edited(&epath, hash);
        }
        // ハードリンク (gzip の gunzip → uncompress、git など): 入れなおしや更新で同じ名前があると、tar の
        // unpack は作れずに止まる (ふつうのファイルは上書きするのに)。先に外す
        if e.header().entry_type().is_hard_link() && fs::symlink_metadata(&dest).is_ok_and(|m| !m.is_dir()) {
            let _ = fs::remove_file(&dest);
        }
        // ふつうのファイルは、別名に広げてから置きかえる (新しい inode に)。上書きすると、動いているプログラム (のコードの
        // ページ: ファイルのページは 1 枚) が変わる (カーネルは ETXTBSY にする)。先に外すと、その名前がないときがあり、
        // libc.so.6 なら、そのあいだ何も起動できず、そこで電源が切れると起きられない
        if e.header().entry_type().is_file() && !rel.split('/').any(|c| c == "..") && fs::symlink_metadata(&dest).is_ok_and(|m| m.is_file()) {
            if on_trial(&rel, &dest) {
                trial::make_room(e.size());
                if let Err(err) = spread(&mut e, trial::NEW) {
                    trial::cancel();
                    fail(&created, format!("{}: {}: {}", r.name, trial::NEW, err));
                }
                trying = true;
                continue;
            }
            let tmp = format!("{}.aipkg-new", dest);
            if let Err(err) = spread(&mut e, &tmp).and_then(|_| fs::rename(&tmp, &dest)) {
                let _ = fs::remove_file(&tmp);
                fail(&created, format!("{}: /{}: {}", r.name, epath, err));
            }
            continue;
        }
        let owner = set_id(&e);
        if let Err(err) = e.unpack_in(ROOT).and_then(|_| owner.map_or(Ok(()), |(uid, gid, mode)| give(&dest, uid, gid, mode))) {
            let msg = format!("{}: /{}: {}", r.name, epath, err);
            fail(&created, msg);
        }
    }
    drop(ar);
    let Some(Ready { info, name, ver, old, owners, mut meter, .. }) = ready else { die(format!("{}: no .PKGINFO in package", path)) };
    meter.finish(size);
    // 中身のない設定 (undo.rs の写し): いまあるものをそのまま持つ
    for k in list(&info, "KEEP") {
        let (f, hash) = k.split_once('\t').unwrap_or((k, ""));
        if f.split('/').any(|c| c == "..") || files.iter().any(|x| x == f) {
            continue;
        }
        if let Some(other) = owners.get(f) {
            if !later.iter().any(|l| l == other) {
                continue;
            }
            taken.push((other.to_string(), f.to_string()));
        }
        files.push(f.to_string());
        if !hash.is_empty() {
            new_backup.push(k.clone());
        }
    }

    for other in taken.iter().map(|(o, _)| o).collect::<BTreeSet<_>>() {
        let (od, of) = &db[other];
        let left: Vec<String> = of.iter().filter(|f| !taken.iter().any(|(o, t)| o == other && t == *f)).cloned().collect();
        write_file(&format!("{}/files", local_dir(other, get(od, "VERSION"))), write_desc(&Desc::from([("FILES".into(), left)])).as_bytes(), 0o644).unwrap_or_else(|e| die(e));
    }

    let old_ver = old.map(|(od, _)| get(od, "VERSION").to_string());
    let mut desc = info.clone();
    desc.remove("KEEP");
    desc.insert("INSTALLDATE".into(), vec![now().to_string()]);
    // どのファイルから入れたか (次に上げるとき、置き場のものと同じかを見る)
    if let Some(h) = sum.map(String::from).or_else(|| sha256_file(path).ok()) {
        desc.insert("SHA256SUM".into(), vec![h]);
    }
    if let Some(f) = path.strip_prefix(CACHE).and_then(|f| f.strip_prefix('/')).filter(|f| !f.contains('/')) {
        desc.insert("FILENAME".into(), vec![f.into()]);
    }
    // BACKUP は「パス<TAB>入れたときの sha256」で覚えておく (次の更新と削除で比べる)
    if !new_backup.is_empty() {
        desc.insert("BACKUP".into(), new_backup);
    }
    let reason = match old {
        Some((od, _)) => get(od, "REASON").to_string(),
        None if explicit => "0".into(),
        None => "1".into(),
    };
    desc.insert("REASON".into(), vec![reason.clone()]);
    let dir = local_dir(&name, &ver);
    fs::create_dir_all(&dir).unwrap_or_else(|e| die(format!("{}: {}", dir, e)));
    let put = |f: &str, data: &str| write_file(&format!("{}/{}", dir, f), data.as_bytes(), 0o644).unwrap_or_else(|e| die(format!("{}/{}: {}", dir, f, e)));
    put("files", &write_desc(&Desc::from([("FILES".into(), files.clone())])));
    // .INSTALL は pacman と同じく local の install に残す (消すときの pre_remove / post_remove のため)
    match &script {
        Some(s) => put("install", s),
        None => drop(fs::remove_file(format!("{}/install", dir))),
    }
    // desc があれば「入っている」(installed) なので、さいごに。古い版の印は、新しいものを書いてから消す (先に消すと、そこで
    // 止まったとき、入っていないことになって、そのファイルはだれのものでもなくなる)
    put("desc", &write_desc(&desc));
    // 古い版にだけあったファイルを消す
    if let Some((od, ofiles)) = old {
        let keep: BTreeSet<&String> = files.iter().collect();
        // 新しい版がリンクにしたところの下は、たどると新しい版のファイルなので消さない
        let under_link = |f: &String| new_links.iter().any(|l| f.starts_with(&format!("{}/", l)));
        let gone = |f: &String| !keep.contains(f) && !under_link(f);
        for (path, hash) in backups(od).filter(|(p, _)| gone(p)) {
            save_edited(&path, &hash);
        }
        remove_files(ofiles.iter().filter(|f| gone(f)));
    }
    for e in fs::read_dir(format!("{}/local", DBPATH)).into_iter().flatten().flatten() {
        if e.path() != std::path::Path::new(&dir) && local_name(&e.file_name().to_string_lossy()) == Some(name.as_str()) {
            let _ = fs::remove_dir_all(e.path());
        }
    }
    // ユニットが増えた・変わった・(古い版だけにあって) なくなった
    if files.iter().any(|f| is_unit(f)) || old.is_some_and(|(_, of)| of.iter().any(|f| is_unit(f))) {
        UNITS_CHANGED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    if files.iter().any(|f| f.contains(".so")) {
        LIBS_CHANGED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    hooks::note(&name, old.map(|(_, of)| &of[..]), Some(&files));
    undo::record(pkglog::Change { pkg: name.clone(), from: old_ver.clone(), to: Some(ver.clone()), file: kept, reason });
    // 新しい版の aios.conf を置いたあとで (options をそこから写す)
    if trying {
        start_trial();
    }
    // はじめて入れたものは、あとから足せるもの (optdepends) を知らせる (pacman と同じ。firefox の ffmpeg (H.264 と
    // AAC: これがないと YouTube の音が出ない) や mesa (WebGL) は、言われないと気づかない)
    if old_ver.is_none() && !list(&info, "OPTDEPENDS").is_empty() {
        println!("Optional dependencies for {}", name);
        for o in optdeps(&info, &installed()) {
            println!("    {}", o);
        }
    }
    if script.is_some() {
        let at = format!("{}/install", dir);
        match &old_ver {
            Some(o) => run_script(&at, "post_upgrade", &[&ver, o]),
            None => run_script(&at, "post_install", &[&ver]),
        }
    }
}

/// .INSTALL の関数 (post_install など) を、あれば動かす (pacman と同じく bash の書き方。zsh を sh のふりで
/// (aios build pkg の PKGBUILD と同じ)、なければ /bin/sh で)。
/// しくじっても入れたもの・消したものはそのまま (pacman と同じ)
fn run_script(script: &str, func: &str, args: &[&str]) {
    let Ok(text) = fs::read_to_string(script) else { return };
    let defined = text.lines().any(|l| {
        let l = l.trim_start();
        l.strip_prefix(func).is_some_and(|r| r.trim_start().starts_with("()")) || l.strip_prefix("function ").is_some_and(|r| r.trim_start().starts_with(func))
    });
    if !defined || ROOT != "/" {
        return;
    }
    let zsh = ["/opt/c/bin/zsh", "/usr/bin/zsh", "/bin/zsh"].into_iter().find(|p| fs::metadata(p).is_ok());
    println!(":: running {}", func);
    let run = format!(". \"$0\"; {} \"$@\"", func);
    let st = match zsh {
        Some(z) => std::process::Command::new(z).arg("-c").arg(format!("emulate -R sh\n{}", run)).arg(script).args(args).current_dir("/").env("AIPKG_LOCKED", "1").status(),
        None => std::process::Command::new("/bin/sh").arg("-c").arg(run).arg(script).args(args).current_dir("/").env("AIPKG_LOCKED", "1").status(),
    };
    if !st.is_ok_and(|s| s.success()) {
        println!("warning: {} of {} failed", func, script);
    }
}

fn sha256_hex(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{:02x}", x)).collect()
}

/// 入っているパッケージの設定ファイル (BACKUP): パスと、入れたときの sha256
fn backups(d: &Desc) -> impl Iterator<Item = (String, String)> {
    list(d, "BACKUP").iter().filter_map(|b| b.split_once('\t')).map(|(p, h)| (p.to_string(), h.to_string()))
}

/// 手で変えた設定ファイル (入れたときの hash とちがうもの) を、消したり上書きしたりする前に .pacsave にする (pacman と同じ)
fn save_edited(path: &str, hash: &str) {
    let p = format!("{}{}", ROOT, path);
    if fs::read(&p).is_ok_and(|cur| sha256_hex(&cur) != hash) && fs::rename(&p, format!("{}.pacsave", p)).is_ok() {
        println!("warning: /{} saved as /{}.pacsave", path, path);
    }
}

/// setuid / setgid のもので、その持ち主が root でなければ、持ち主とモード (setgid tty の write を setgid root にしない)。
/// ほかのものは root の持ちもの
fn set_id<R: Read>(e: &tar::Entry<R>) -> Option<(u32, u32, u32)> {
    let h = e.header();
    let mode = h.mode().ok()?;
    let id = |bit: u32, id: io::Result<u64>| id.ok().filter(|_| mode & bit != 0).map_or(0, |v| v as u32);
    let (uid, gid) = (id(0o4000, h.uid()), id(0o2000, h.gid()));
    ((uid, gid) != (0, 0) && !h.entry_type().is_symlink()).then_some((uid, gid, mode & 0o7777))
}

/// 持ち主を変える (変えると setuid が外れるので、モードはそのあと)
fn give(path: &str, uid: u32, gid: u32, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::os::unix::fs::lchown(path, Some(uid), Some(gid))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

/// tar のふつうのファイル 1 つを to に (持ち主は set_id のほかは自分のまま、モードと時刻は tar のもの)。1 MB ずつ書く: tar の unpack の
/// 8 KB ずつだと、/boot のある USB のメモリで 20 MB に数分かかる
fn spread<R: Read>(e: &mut tar::Entry<R>, to: &str) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let (mode, mtime, owner) = (e.header().mode()?, e.header().mtime()?, set_id(e));
    let _ = fs::remove_file(to);
    let mut w = io::BufWriter::with_capacity(1 << 20, fs::File::create_new(to)?);
    io::copy(e, &mut w)?;
    let f = w.into_inner().map_err(|e| e.into_error())?;
    match owner {
        Some((uid, gid, mode)) => give(to, uid, gid, mode)?,
        None => f.set_permissions(fs::Permissions::from_mode(mode & 0o7777))?,
    }
    f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime))
}

/// 別名に書いてから置きかえる (途中で止まっても半端なファイルを残さない)
fn write_file(path: &str, data: &[u8], mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = format!("{}.aipkg-new", path);
    fs::write(&tmp, data)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode & 0o7777))?;
    fs::rename(&tmp, path)
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// 基本のディレクトリ (Arch では filesystem パッケージが持つもの)。空になっても消さない
const KEEP_DIRS: &[&str] = &[
    "bin/", "etc/", "home/", "lib/", "opt/", "root/", "run/", "srv/", "tmp/", "var/", "var/lib/", "var/cache/", "var/log/",
    "var/lib/aipkg/", "var/lib/aipkg/local/", "var/cache/aipkg/",
    "usr/", "usr/bin/", "usr/lib/", "usr/share/", "usr/share/licenses/", "usr/local/",
];

/// ファイルを消し、空になったディレクトリも片付ける
/// dir (パッケージの中の名前は rel) の下にあるものが、みな files (古い版のファイル) か。空でもよい
fn only_these(dir: &str, rel: &str, files: &BTreeSet<&str>) -> bool {
    let Ok(rd) = fs::read_dir(dir) else { return false };
    rd.flatten().all(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        let r = format!("{}/{}", rel, name);
        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
        files.contains(r.as_str()) && (!is_dir || only_these(&format!("{}/{}", dir, name), &r, files))
    })
}

fn remove_files<'a>(files: impl Iterator<Item = &'a String>) {
    let mut dirs = vec![];
    for f in files {
        let p = format!("{}{}", ROOT, f);
        if f.ends_with('/') {
            if !KEEP_DIRS.contains(&f.as_str()) {
                dirs.push(p);
            }
        } else {
            let _ = fs::remove_file(&p);
        }
    }
    dirs.sort_by_key(|d| std::cmp::Reverse(d.len()));
    for d in dirs {
        let _ = fs::remove_dir(&d);
    }
}

/// -Sc / -Scc: 取ってきたファイルを消す。all でなければ、いま入っている版のもの (入れなおすときに取りにいかないように) と、
/// つぎの ap undo が使うものは残す。
/// pacman とちがって聞かない (-S も聞かない)。消しても、いるときにまた取ってくるだけ
fn clean_cache(all: bool) {
    let name = |d: &Desc| format!("{}-{}-", get(d, "NAME"), get(d, "VERSION"));
    let mut keep: Vec<String> = if all { vec![] } else { installed().values().map(|(d, _)| name(d)).collect() };
    if !all {
        keep.extend(undo::needed_files());
    }
    let (mut n, mut size) = (0, 0);
    for e in fs::read_dir(CACHE).into_iter().flatten().flatten() {
        let Ok(m) = e.metadata() else { continue };
        let file = e.file_name().to_string_lossy().into_owned();
        if !m.is_file() || keep.iter().any(|k| file.starts_with(k.as_str())) {
            continue;
        }
        fs::remove_file(e.path()).unwrap_or_else(|err| die(format!("{}: {}", e.path().display(), err)));
        n += 1;
        size += m.len();
    }
    println!("removed {} files ({:.1} MiB) from {}", n, size as f64 / 1048576.0, CACHE);
}

fn remove(names: &[String], recursive: bool) {
    let mut names = names.to_vec();
    if recursive {
        let db = installed();
        let more = unneeded(&db, &names);
        names.extend(more);
        println!("Packages: {}", names.join(" "));
    }
    remove_with(&names, true);
}

type Local = BTreeMap<String, (Desc, Vec<String>)>;

/// names を外すと、もうだれも使わない依存 (-Rs)。自分で入れたもの (REASON 0) は入らない
fn unneeded(db: &Local, names: &[String]) -> Vec<String> {
    let deps = |n: &String| db.get(n).map(|(d, _)| list(d, "DEPENDS").to_vec()).unwrap_or_default();
    // 依存をたどって集めてから、ほかに使うもののあるものを、なくなるまで除く (たがいに依存していてもよいように)
    let (mut out, mut todo): (BTreeSet<String>, Vec<String>) = (BTreeSet::new(), names.to_vec());
    while let Some(n) = todo.pop() {
        for dep in deps(&n) {
            for (p, (d, _)) in db.iter().filter(|(p, (d, _))| get(d, "REASON") == "1" && satisfies(d, &dep) && !names.contains(p)) {
                if get(d, "NAME") == p && out.insert(p.clone()) {
                    todo.push(p.clone());
                }
            }
        }
    }
    loop {
        let used = |p: &String| db.iter().any(|(q, (d, _))| !names.contains(q) && !out.contains(q) && list(d, "DEPENDS").iter().any(|dep| satisfies(&db[p].0, dep)));
        let keep: Vec<String> = out.iter().filter(|p| used(p)).cloned().collect();
        if keep.is_empty() {
            return out.into_iter().collect();
        }
        out.retain(|p| !keep.contains(p));
    }
}

/// check_deps: ほかのパッケージが依存していれば止める (replaces で置きかえるときは見ない。
/// 新しいパッケージが provides で同じ名前を持つ)
fn remove_with(names: &[String], check_deps: bool) {
    let _whole = Whole::new();
    let db = installed();
    for name in names {
        let Some((d, files)) = db.get(name) else { die(format!("target not found: {}", name)) };
        for (other, (od, _)) in db.iter().filter(|_| check_deps) {
            if !names.contains(other) && list(od, "DEPENDS").iter().any(|x| dep_name(x) == name) {
                die(format!("{} is required by {}", name, other));
            }
        }
        println!("removing {} ({})", name, get(d, "VERSION"));
        // 頼まれて外すもの (check_deps) は、置き場にあればそれを覚えるだけ。ほかのものに置きかわるもの (と ap undo) は写しも
        let kept = if check_deps { undo::have_old(d) } else { undo::keep_old(d, files) };
        // 手で変えた設定ファイルは .pacsave として残す
        for (path, hash) in backups(d) {
            save_edited(&path, &hash);
        }
        let ver = get(d, "VERSION");
        let script = format!("{}/install", local_dir(name, ver));
        // 消すまえに pre_remove。post_remove は local を消すまえに、とっておいた中身で
        let saved = fs::read_to_string(&script).ok();
        run_script(&script, "pre_remove", &[ver]);
        hooks::before_remove(name, files, &|p| db.values().any(|(d, _)| satisfies(d, p)));
        hooks::note(name, Some(files), None);
        if files.iter().any(|f| is_unit(f)) {
            UNITS_CHANGED.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if files.iter().any(|f| f.contains(".so")) {
            LIBS_CHANGED.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        remove_files(files.iter());
        // カーネルを消すなら、試すのを待っているものも
        if files.iter().any(|f| format!("{}{}", ROOT, f) == trial::IMAGE) {
            trial::cancel();
        }
        let _ = fs::remove_dir_all(local_dir(name, ver));
        undo::record(pkglog::Change { pkg: name.clone(), from: Some(ver.into()), to: None, file: kept, reason: get(d, "REASON").into() });
        if let Some(text) = saved {
            // /tmp には置かない (決まった名前なので、だれかが先に作っておける)
            let tmp = format!("{}/{}.post_remove", DBPATH, name);
            if fs::write(&tmp, text).is_ok() {
                run_script(&tmp, "post_remove", &[ver]);
                let _ = fs::remove_file(&tmp);
            }
        }
    }
}

// ---- 同期 ----

fn refresh(repos: &[Repo]) {
    fs::create_dir_all(format!("{}/sync", DBPATH)).unwrap_or_else(|e| die(e));
    let mut why = None;
    for r in repos {
        let at = format!("{}/sync/{}.db", DBPATH, r.name);
        // 中身の決まった db は、もう同じものがあれば取ってこない
        if r.sum.is_some() && sha256_file(&at).ok() == r.sum {
            println!(":: {} is up to date", r.name);
            continue;
        }
        // いまあるものの署名の時刻 (自分で書いた、確かめたあとのもの)。それより古い db は、正しい署名でも入れない (直したものを
        // 入れさせないように、前の db を出しなおすことができる)
        let mine = format!("{}.sig", at);
        let have = fs::read(&at).ok().zip(fs::read(&mine).ok()).and_then(|(db, sig)| r.check(&db, &sig).ok());
        match r.fetch_db() {
            Ok((_, Some((_, t)))) if have.is_some_and(|have| t < have) => {
                eprintln!("error: failed to update {} ({} is older than the one here; delete {} to take it)", r.name, r.db, mine);
                NOT_UPDATED.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            Ok((b, sig)) => {
                // とちゅうで止まっても、db と合わない署名がのこらないように
                let _ = fs::remove_file(&mine);
                write_file(&at, &b, 0o644).unwrap_or_else(|e| die(format!("{}: {}", at, e)));
                if let Some((sig, _)) = sig {
                    write_file(&mine, &sig, 0o644).unwrap_or_else(|e| die(format!("{}: {}", mine, e)));
                }
                println!(":: {} is up to date", r.name);
            }
            Err(e) => {
                eprintln!("error: failed to update {} ({})", r.name, e);
                NOT_UPDATED.store(true, std::sync::atomic::Ordering::Relaxed);
                why = why.or_else(|| http::why(r.servers.first()?, &e));
            }
        }
    }
    if let Some(w) = why {
        eprintln!("why: {}", w);
    }
}

/// targets を依存が先に来る順に並べる
/// 入っているパッケージの依存のうち、入っていないもの (名前か provides で)
fn missing_deps() -> Vec<String> {
    let db = installed();
    missing(db.values().map(|(d, _)| d), db.values().map(|(d, _)| d))
}

/// which の依存のうち、have のどれも (名前で) 持たないもの
fn missing<'a>(which: impl Iterator<Item = &'a Desc>, have: impl Iterator<Item = &'a Desc>) -> Vec<String> {
    let mut names = BTreeSet::new();
    for d in have {
        names.insert(get(d, "NAME"));
        names.extend(list(d, "PROVIDES").iter().map(|p| dep_name(p)));
    }
    let mut out: Vec<String> = vec![];
    for dep in which.flat_map(|d| list(d, "DEPENDS")) {
        if !names.contains(dep_name(dep)) && !out.contains(dep) {
            out.push(dep.clone());
        }
    }
    out
}

/// n という名前のパッケージがどのリポジトリにもなければ、n を provides で持つただ 1 つのパッケージ
/// (desktop → aiwm のような名前の変更。pacman の -S と同じ)。ないか、2 つ以上あれば n のまま
fn provider(sync: &BTreeMap<String, (usize, Desc)>, n: &str) -> String {
    let name = dep_name(n);
    if sync.contains_key(name) {
        return name.to_string();
    }
    let mut found = providers(sync, name).filter(|p| satisfies(&sync[*p].1, n));
    match (found.next(), found.next()) {
        (Some(p), None) => p.clone(),
        _ => n.to_string(),
    }
}

/// 依存に版の決まり (nvidia-rm=620.85.02、glibc>=2.40) のあるもので、入れたあとの版が合わないもの
fn version_gaps(order: &[String], sync: &BTreeMap<String, (usize, Desc)>, db: &BTreeMap<String, (Desc, Vec<String>)>) -> Vec<String> {
    let after: Vec<&Desc> = order.iter().map(|n| &sync[n].1).chain(db.iter().filter(|(n, _)| !order.contains(n)).map(|(_, (d, _))| d)).collect();
    let mut out = vec![];
    for n in order {
        for dep in list(&sync[n].1, "DEPENDS").iter().filter(|d| dep_name(d) != d.as_str()) {
            if !after.iter().any(|d| satisfies(d, dep)) {
                if let Some(d) = after.iter().find(|d| satisfies(d, dep_name(dep))) {
                    out.push(format!("{} needs {} ({} {} does not match)", n, dep, get(d, "NAME"), get(d, "VERSION")));
                }
            }
        }
    }
    out
}

fn providers<'a>(sync: &'a BTreeMap<String, (usize, Desc)>, n: &'a str) -> impl Iterator<Item = &'a String> {
    sync.iter().filter(move |(_, (_, d))| list(d, "PROVIDES").iter().any(|p| dep_name(p) == n)).map(|(name, _)| name)
}

/// 依存「名前[=<>版]」を、パッケージ d が (名前か provides で) 満たすか。版つきの依存は、版つきの provides でだけ満たす
/// (libxml2.so=16-64 は、libxml2 の libxml2.so=16-64 が満たし、libxml2-legacy の libxml2.so=2-64 は満たさない)
fn satisfies(d: &Desc, dep: &str) -> bool {
    let (name, op, want) = split_dep(dep);
    if get(d, "NAME") == name && (op.is_empty() || fits(get(d, "VERSION"), op, want)) {
        return true;
    }
    list(d, "PROVIDES").iter().any(|p| {
        let (n, _, v) = split_dep(p);
        n == name && (op.is_empty() || (!v.is_empty() && fits(v, op, want)))
    })
}

/// d の conflicts か replaces (key) に、パッケージ o の名前 (と、あれば版の決まり) があるか。libverto の
/// krb5<1.19.3-2 は、古い krb5 とだけぶつかる
fn named_in(d: &Desc, key: &str, o: &Desc) -> bool {
    list(d, key).iter().any(|x| {
        let (n, op, want) = split_dep(x);
        n == get(o, "NAME") && (op.is_empty() || fits(get(o, "VERSION"), op, want))
    })
}

/// d を入れるときに、入っている o を外してよいか: replaces に書いてあるか、d が provides で o の名前を持ち、conflicts にも
/// 書いてあるもの (o のかわりをする: mesa のかわりをする nvidia など。pacman が「o を外しますか」と聞くところ)
fn takes_over(d: &Desc, o: &Desc) -> bool {
    named_in(d, "REPLACES", o) || stands_in(d, o)
}

fn stands_in(d: &Desc, o: &Desc) -> bool {
    named_in(d, "CONFLICTS", o) && list(d, "PROVIDES").iter().any(|p| dep_name(p) == get(o, "NAME"))
}

/// d が外すもの (stands_in) に依存していて、入れたあと (after) のどれも、その依存を満たさないもの
fn broken(d: &Desc, db: &BTreeMap<String, (Desc, Vec<String>)>, after: &[&Desc]) -> Vec<String> {
    let gone: Vec<&Desc> = db.values().map(|(o, _)| o).filter(|o| get(o, "NAME") != get(d, "NAME") && stands_in(d, o)).collect();
    let mut out = vec![];
    for p in after {
        for dep in list(p, "DEPENDS") {
            if gone.iter().any(|o| satisfies(o, dep)) && !after.iter().any(|a| satisfies(a, dep)) {
                out.push(format!("{} needs {}", get(p, "NAME"), dep));
            }
        }
    }
    out
}

fn stop_if_broken(d: &Desc, db: &BTreeMap<String, (Desc, Vec<String>)>, after: &[&Desc]) {
    let bad = broken(d, db, after);
    if !bad.is_empty() {
        die(format!("{}: cannot stand in for what it conflicts with: {}", get(d, "NAME"), bad.join(", ")));
    }
}

/// 「nvidia-rm=620.85.02」→ (名前, 記号, 版)。決まりがなければ記号と版は空
fn split_dep(dep: &str) -> (&str, &str, &str) {
    let name = dep_name(dep);
    let rest = &dep[name.len()..];
    let want = rest.trim_start_matches(['<', '>', '=']);
    (name, &rest[..rest.len() - want.len()], want)
}

fn fits(have: &str, op: &str, want: &str) -> bool {
    let c = vercmp(have, want);
    match op {
        "=" => c.is_eq(),
        ">=" => c.is_ge(),
        "<=" => c.is_le(),
        ">" => c.is_gt(),
        "<" => c.is_lt(),
        _ => true,
    }
}

fn resolve(targets: &[String], sync: &BTreeMap<String, (usize, Desc)>) -> Vec<String> {
    struct Walk<'a> {
        sync: &'a BTreeMap<String, (usize, Desc)>,
        local: Vec<Desc>,
        targets: BTreeSet<&'a str>,
        seen: BTreeSet<String>,
        out: Vec<String>,
    }
    // 依存が入っていれば飛ばす。ただし上げるもの (targets) なら、依存しているものより先に上げる
    // (前は base の依存として「入っている」と見て印をつけ、あとの sed や diffutils の更新を飛ばした: -Syu が 2 回いった)
    fn visit(w: &mut Walk, dep: &str) {
        let n = dep_name(dep);
        let sync = w.sync;
        if !w.targets.contains(n) && w.local.iter().any(|d| satisfies(d, dep)) {
            return;
        }
        let has = |t: &&str| sync.get(*t).is_some_and(|(_, d)| satisfies(d, dep));
        let some: Vec<&str> = providers(sync, n).map(String::as_str).filter(has).collect();
        let n = if w.targets.contains(n) && sync.contains_key(n) {
            n
        } else if let Some(t) = some.iter().copied().find(|t| w.targets.contains(t) || w.seen.contains(*t)) {
            // いっしょに入れるものが provides で持っていれば、それ (pacman と同じ。x86_64 の glibc は filesystem に依存し、
            // base がそれを持つ。持つものが 2 つより多い vulkan-driver なども)
            t
        } else if sync.contains_key(n) {
            n
        } else if some.len() == 1 {
            some[0]
        } else if some.is_empty() && w.local.iter().any(|d| satisfies(d, n)) {
            // 合う版はどこにもないが、名前では入っている (version_gaps が知らせる)
            return;
        } else if some.is_empty() {
            die(format!("target not found: {}", dep))
        } else {
            die(format!("{} is provided by {}: choose one and name it too", dep, some.join(", ")))
        };
        if !w.seen.insert(n.to_string()) {
            return;
        }
        for dep in list(&sync[n].1, "DEPENDS") {
            visit(w, dep);
        }
        w.out.push(n.to_string());
    }
    let mut w = Walk {
        sync,
        local: installed().into_values().map(|(d, _)| d).collect(),
        targets: targets.iter().map(String::as_str).collect(),
        seen: BTreeSet::new(),
        out: vec![],
    };
    for t in targets {
        visit(&mut w, t);
    }
    w.out
}

fn sync_install(repos: &[Repo], targets: &[String], explicit: &[String]) {
    let no_db = |r: &&Repo| fs::metadata(format!("{}/sync/{}.db", DBPATH, r.name)).is_err();
    let mut sync = sync_all(repos);
    // 1 度も取ってきていないデータベース (できたばかりの aibox の部屋など) は、名前が見つからないときに取ってくる。
    // もうあるものは、-Sy と言われるまで新しくしない
    if targets.iter().any(|t| !sync.contains_key(&provider(&sync, t))) {
        let new: Vec<Repo> = repos.iter().filter(no_db).cloned().collect();
        if !new.is_empty() {
            refresh(&new);
            sync = sync_all(repos);
        }
    }
    // 名前がなければ、それを provides で持つもの (ap -S desktop → aiwm)。知らせるのは targets のときだけ
    let named = |v: &[String], say: bool| -> Vec<String> {
        v.iter()
            .map(|t| {
                let p = provider(&sync, t);
                if say && p != *t {
                    println!(":: {} is provided by {}", t, p);
                }
                p
            })
            .collect()
    };
    let (targets, explicit) = (named(targets, true), named(explicit, false));
    let (targets, explicit) = (&targets[..], &explicit[..]);
    if let Some(t) = targets.iter().find(|t| !sync.contains_key(*t)) {
        let missing: Vec<&str> = repos.iter().filter(no_db).map(|r| r.name.as_str()).collect();
        if !missing.is_empty() {
            die(format!("target not found: {} (no database for {}; run aipkg -Sy)", t, missing.join(", ")));
        }
        // 設定を書きかえていると、更新で増えたリポジトリは /etc/aipkg.conf.pacnew にだけある
        let new: Vec<String> = parse_conf(&format!("{}.pacnew", CONF))
            .into_iter()
            .filter(|n| !repos.iter().any(|r| r.name == n.name))
            .map(|n| format!("[{}]", n.name))
            .collect();
        if !new.is_empty() {
            die(format!(
                "target not found: {} ({} is not in {}; see {}.pacnew, add it and run aipkg -Sy)",
                t,
                new.join(", "),
                CONF,
                CONF
            ));
        }
    }
    let order = resolve(targets, &sync);
    if order.is_empty() {
        println!(" there is nothing to do");
        return;
    }
    // conflicts: いっしょに入れられないものがあれば、取ってくる前に止める (pacman と同じく、どれも入れない。install でも
    // 見るが、そこで止まると前のものだけ入って、あとのものが入らない)。replaces で外すものは見ず、このときに上げるものは
    // 新しい版の conflicts で見る
    let db = installed();
    for n in &order {
        let d = &sync[n].1;
        for (c, (od, _)) in db.iter().filter(|(c, (od, _))| *c != n && !takes_over(d, od)) {
            let od = if order.contains(c) { &sync[c].1 } else { od };
            if named_in(d, "CONFLICTS", od) {
                die(format!("{}: conflicts with {} (installed). remove it first, or keep {}", n, c, c));
            }
            if named_in(od, "CONFLICTS", d) {
                die(format!("{}: {} (installed) conflicts with it", n, c));
            }
        }
    }
    let gone = |o: &Desc| order.iter().any(|n| get(o, "NAME") != n && takes_over(&sync[n].1, o));
    let after: Vec<&Desc> =
        order.iter().map(|n| &sync[n].1).chain(db.iter().filter(|(n, (o, _))| !order.contains(n) && !gone(o)).map(|(_, (d, _))| d)).collect();
    for n in &order {
        stop_if_broken(&sync[n].1, &db, &after);
    }
    for w in version_gaps(&order, &sync, &db) {
        println!("warning: {}", w);
    }
    let mut line = String::from("Packages:");
    for n in &order {
        line.push_str(&format!(" {}-{}", n, get(&sync[n].1, "VERSION")));
    }
    println!("{}", line);
    fs::create_dir_all(CACHE).unwrap_or_else(|e| die(e));
    for (k, n) in order.iter().enumerate() {
        let (ri, d) = &sync[n];
        let file = get(d, "FILENAME");
        let want = get(d, "SHA256SUM");
        let path = format!("{}/{}", CACHE, file);
        // キャッシュにあってチェックサムが合えば、それを使う
        let cached = !want.is_empty() && sha256_file(&path).is_ok_and(|h| h == want);
        if !cached {
            let csize = get(d, "CSIZE").parse().unwrap_or(0);
            let mut m = meter::Meter::new(file, csize);
            let mut done = 0;
            let r = fetch_pkg(&repos[*ri], file, want, &path, &mut |n, total| {
                m.set_total(total);
                m.update(n);
                done = n;
            });
            m.finish(done);
            r.unwrap_or_else(|e| {
                // リポジトリには新しい版だけがあるので、404 はたいてい、手元のデータベースが古い
                let old = if e.to_string().ends_with("HTTP 404") { "\nthe database here may be older than the repository: run aipkg -Sy and try again" } else { "" };
                let why = repos[*ri].servers.first().and_then(|s| http::why(s, &e)).map_or(String::new(), |w| format!("\nwhy: {}", w));
                die(format!("{}: {}{}{}", file, e, old, why))
            });
        }
        // replaces: 置きかえられる古いパッケージ (入っていれば) を外してから入れる (同じファイルを持っているので)
        let db = installed();
        let old: Vec<String> = db.iter().filter(|(o, (od, _))| *o != n && takes_over(d, od)).map(|(o, _)| o.clone()).collect();
        if !old.is_empty() {
            println!(":: replacing {} with {}", old.join(", "), n);
            remove_with(&old, false);
        }
        let named = explicit.contains(n) || old.iter().any(|o| db.get(o).is_some_and(|(od, _)| get(od, "REASON") != "1"));
        install(&path, named, &order[k + 1..], Some(want).filter(|w| !w.is_empty()));
        if fs::metadata(&path).is_ok_and(|m| m.len() > CACHE_MAX) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// 新しい版を探すとき、new を、入っている old のかわりにしてよいか。old が、先に書いたリポジトリにその名前であるなら、
/// あとのリポジトリの replaces は見ない (pacman と同じ。Arch の rust は cargo を replaces していて、aios の cargo が
/// llvm や perl ごと入れかわっていた)
fn may_replace(sync: &BTreeMap<String, (usize, Desc)>, new: &str, old: &str) -> bool {
    sync.get(old).is_none_or(|(i, _)| sync[new].0 <= *i)
}

/// -Su: 新しい版のあるものを全部。名前を渡されたら、それも一緒に入れる (pacman -Syu pkg と同じ)
fn upgrade_all(repos: &[Repo], extra: &[String]) {
    let sync = sync_all(repos);
    let mut targets = vec![];
    for (name, (d, _)) in installed() {
        if let Some((_, sd)) = sync.get(&name) {
            if vercmp(get(sd, "VERSION"), get(&d, "VERSION")) == std::cmp::Ordering::Greater {
                targets.push(name);
            }
        }
    }
    // replaces: 入っているものを置きかえる新しいパッケージ (unix → aikernel のような名前の変更)
    let local = installed();
    for (name, (_, sd)) in &sync {
        if !local.contains_key(name) && local.values().any(|(d, _)| named_in(sd, "REPLACES", d) && may_replace(&sync, name, get(d, "NAME"))) && !targets.contains(name) {
            targets.push(name.clone());
        }
    }
    // 置きかえられるもの (libarchive が tar を、gawk が awk を replaces) は上げない。上げると、置きかえたあとに
    // 古い名前をまた入れようとして conflicts で止まる
    let replaced: BTreeSet<String> =
        targets.iter().filter_map(|t| sync.get(t).map(|s| (t, &s.1))).flat_map(|(t, sd)| local.iter().filter(move |(n, (d, _))| *n != t && takes_over(sd, d)).map(|(n, _)| n.clone())).collect();
    targets.retain(|t| !replaced.contains(t));
    // まだどのリポジトリにもない名前は、更新で増えるリポジトリにあるかもしれないので後で入れる
    let (now, later): (Vec<String>, Vec<String>) = extra.iter().cloned().partition(|t| sync.contains_key(t));
    for t in &now {
        if !targets.contains(t) {
            targets.push(t.clone());
        }
    }
    if targets.is_empty() && later.is_empty() {
        if !add_missing(repos) {
            println!(" there is nothing to do");
        }
        return;
    }
    if !targets.is_empty() {
        sync_install(repos, &targets, &now);
    }
    let repos = refresh_new(repos);
    if !later.is_empty() {
        sync_install(&repos, &later, &later);
    }
    add_missing(&repos);
}

/// 入っているものの依存で、足りないものを入れる。入れたものがあれば true。上げたものが provides をやめると、上げていない
/// ものの依存が足りなくなる (base が kmod を provides していたのを、kmod のパッケージに分けたとき)
fn add_missing(repos: &[Repo]) -> bool {
    let missing = missing_deps();
    if missing.is_empty() {
        return false;
    }
    // どこにもないものは言うだけ (それで、あるものまで入らなくならないように)
    let sync = sync_all(repos);
    let (have, none): (Vec<String>, Vec<String>) = missing.into_iter().partition(|m| sync.contains_key(&provider(&sync, m)));
    for m in &none {
        eprintln!("warning: {} is needed, but it is not installed and no repository has it", m);
    }
    if !have.is_empty() {
        println!(":: installing missing dependencies: {}", have.join(" "));
        sync_install(repos, &have, &[]);
    }
    !have.is_empty()
}

/// 更新で /etc/aipkg.conf が新しくなり、リポジトリが増えていたら、そのデータベースも取ってくる
/// (aipkg -Syu の一度で、base の新しい設定にある [desktop] なども使えるように)
fn refresh_new(old: &[Repo]) -> Vec<Repo> {
    let repos = read_conf();
    let new: Vec<Repo> = repos
        .iter()
        .filter(|r| !old.iter().any(|o| o.name == r.name) || fs::metadata(format!("{}/sync/{}.db", DBPATH, r.name)).is_err())
        .cloned()
        .collect();
    if !new.is_empty() {
        let names: Vec<String> = new.iter().map(|r| format!("[{}]", r.name)).collect();
        println!(":: new repository {} in {}", names.join(", "), CONF);
        refresh(&new);
    }
    repos
}

fn info(d: &Desc, repo: Option<&str>) {
    if let Some(r) = repo {
        println!("Repository      : {}", r);
    }
    let rows = [
        ("Name", "NAME"),
        ("Version", "VERSION"),
        ("Description", "DESC"),
        ("Architecture", "ARCH"),
        ("URL", "URL"),
        ("Licenses", "LICENSE"),
        ("Depends On", "DEPENDS"),
        ("Optional Deps", "OPTDEPENDS"),
        ("Packager", "PACKAGER"),
    ];
    let have = installed();
    for (label, k) in rows {
        if k == "OPTDEPENDS" {
            // pacman と同じく 1 行に 1 つ、入っていれば [installed]
            let v = optdeps(d, &have);
            println!("{:<16}: {}", label, if v.is_empty() { "None".to_string() } else { v.join(&format!("\n{:<18}", "")) });
            continue;
        }
        let v = list(d, k).join("  ");
        println!("{:<16}: {}", label, if v.is_empty() { "None" } else { &v });
    }
    println!();
}

/// optdepends (「名前: わけ」) を、入っているものに [installed] をつけて
fn optdeps(d: &Desc, have: &BTreeMap<String, (Desc, Vec<String>)>) -> Vec<String> {
    list(d, "OPTDEPENDS")
        .iter()
        .map(|o| {
            let n = dep_name(o.split(':').next().unwrap_or(o).trim());
            if have.contains_key(n) { format!("{} [installed]", o) } else { o.clone() }
        })
        .collect()
}

const USAGE: &str = "usage: ap OPERATION [--needed] [--noconfirm] [NAME...]
  -S NAME...        install from the repositories (with dependencies)
  -Sy  -Syu [NAME]  refresh the databases / and upgrade everything
  -Ss [WORD]  -Si NAME   search / show a package in the repositories
  -Sc  -Scc         clean /var/cache/aipkg (old files / all)
  -U FILE...        install package files
  -R NAME...        remove (-Rs: with the dependencies nothing else needs)
  -Q [NAME]  -Qi  -Ql    installed packages / information / files
  -Qo FILE  -Qu     which package owns a file / what can be upgraded
  -Qe  -Qd  -Qdt    installed by name / as a dependency / and not needed any more
     q (-Qq -Ssq)   names only
  log [RUN|NAME]    what ap changed, and when (--help)
  undo [-n] [RUN] [NAME...]   put back what the last run (or RUN) changed (--help)
  image [--conf FILE] [-o OUT] DEF.json | image pull|ls|rm NAME
There is no question before installing (--noconfirm is accepted and changes nothing).";

struct Parsed {
    flags: BTreeSet<char>,
    targets: Vec<String>,
    needed: bool,
}

/// 引数を読む。Err(None) は使い方を出すだけ、Err(Some) は断る。知らないものは黙って捨てない
/// (ap -Su --help が、説明を出さずに全部を新しくしはじめた)
fn parse_args(args: &[String]) -> Result<Parsed, Option<String>> {
    let (mut short, mut targets, mut needed) = (String::new(), vec![], false);
    for a in args {
        match a.as_str() {
            "-h" | "--help" => return Err(None),
            "--needed" => needed = true,
            "--noconfirm" => {}
            _ if a.starts_with("--") => return Err(Some(format!("unrecognized option '{}'", a))),
            _ => match a.strip_prefix('-').filter(|s| !s.is_empty()) {
                Some(s) => short.push_str(s),
                None => targets.push(a.clone()),
            },
        }
    }
    let ops: Vec<char> = short.chars().filter(|c| c.is_ascii_uppercase()).collect();
    let allowed = match ops[..] {
        ['S'] => "yusicq",
        ['U'] => "",
        ['R'] => "ns",
        ['Q'] => "iloqudet",
        [] => return Err(Some("no operation specified".into())),
        [_] => return Err(Some(format!("unrecognized operation '-{}'", short))),
        _ => return Err(Some("only one operation may be used at a time".into())),
    };
    if let Some(c) = short.chars().find(|c| !c.is_ascii_uppercase() && !allowed.contains(*c)) {
        return Err(Some(format!("unrecognized option '-{}' for -{}", c, ops[0])));
    }
    let flags: BTreeSet<char> = short.chars().collect();
    let needs = matches!(ops[0], 'U' | 'R') || flags.contains(&'o') || ops[0] == 'S' && !"yusc".chars().any(|c| flags.contains(&c));
    if needs && targets.is_empty() {
        return Err(Some("no targets specified".into()));
    }
    Ok(Parsed { flags, targets, needed })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if std::env::args().next().is_some_and(|a| a.rsplit('/').next() == Some("vercmp")) {
        exit(vercmp_main(&args));
    }
    // image: パッケージから container image を (root でなくてよい)
    if args.first().map(String::as_str) == Some("image") {
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
        oci::main(&args[1..]);
        return;
    }
    match args.first().map(String::as_str) {
        Some("log") => return undo::log(&args[1..], &read_conf()),
        Some("undo") => {
            undo::undo(&args[1..], &read_conf());
            return finish();
        }
        _ => {}
    }
    let Parsed { flags, targets, needed } = match parse_args(&args) {
        Ok(p) => p,
        Err(None) => {
            println!("{}", USAGE);
            return;
        }
        Err(Some(e)) => die(format!("{} (ap --help)", e)),
    };
    let quiet = flags.contains(&'q');
    // 書きかえるもの (-Sy、-Su、-Sc、-S で入れる、-U、-R) は root だけ。pacman と同じく、なにかする前に止める
    // (前は sudo を忘れると、途中で /var/lib/aipkg/sync/rust.db の Permission denied で落ちた)
    let writes = flags.contains(&'U')
        || flags.contains(&'R')
        || (flags.contains(&'S') && ("yuc".chars().any(|c| flags.contains(&c)) || (!flags.contains(&'s') && !flags.contains(&'i') && !targets.is_empty())));
    if writes && unsafe { libc::geteuid() } != 0 {
        eprintln!("error: you cannot perform this operation unless you are root.");
        exit(1);
    }
    // 読み手のいないパイプに書いたら、ほかのコマンドと同じように静かに終わる。書きかえるときは、終わらずに続ける
    // (ap -Syu | head で、入れかけのまま終わっていた)
    unsafe { libc::signal(libc::SIGPIPE, if writes { libc::SIG_IGN } else { libc::SIG_DFL }) };
    let _lock = if writes { undo::lock() } else { None };
    let repos = read_conf();

    if flags.contains(&'S') && flags.contains(&'c') {
        clean_cache(args.iter().filter(|a| a.starts_with('-') && !a.starts_with("--")).map(|a| a.matches('c').count()).sum::<usize>() > 1);
    } else if flags.contains(&'S') {
        if flags.contains(&'y') {
            refresh(&repos);
        }
        if flags.contains(&'s') {
            let word = targets.first().map_or("", |s| s.as_str());
            for (name, (ri, d)) in sync_all(&repos) {
                if quiet && (name.contains(word) || get(&d, "DESC").contains(word)) {
                    println!("{}", name);
                } else if name.contains(word) || get(&d, "DESC").contains(word) {
                    println!("{}/{} {}\n    {}", repos[ri].name, name, get(&d, "VERSION"), get(&d, "DESC"));
                }
            }
        } else if flags.contains(&'i') {
            let sync = sync_all(&repos);
            for t in &targets {
                let Some((ri, d)) = sync.get(t) else { die(format!("package '{}' was not found", t)) };
                info(d, Some(&repos[*ri].name));
            }
        } else if flags.contains(&'u') {
            upgrade_all(&repos, &targets);
        } else if !targets.is_empty() {
            // --needed: もう同じ版が入っているものは入れなおさない (pacman と同じ。名前は provides でも)
            let targets: Vec<String> = if needed {
                let (sync, db) = (sync_all(&repos), installed());
                let targets: Vec<String> = targets.iter().map(|t| provider(&sync, t)).collect();
                let (skip, keep): (Vec<String>, Vec<String>) = targets.iter().cloned().partition(|t| {
                    matches!((sync.get(t), db.get(t)), (Some((_, sd)), Some((d, _))) if get(sd, "VERSION") == get(d, "VERSION"))
                });
                for t in &skip {
                    eprintln!("warning: {} is up to date -- skipping", t);
                }
                keep
            } else {
                targets
            };
            if !targets.is_empty() {
                sync_install(&repos, &targets, &targets);
            }
        }
    } else if flags.contains(&'U') {
        // pacman と同じく、足りない依存はリポジトリから先に入れる (入れるものの post_install が、依存がそろってから動く
        // ように。前は入れたあとで足していたので、ai-model の post_install が、llama.cpp のないうちに llama-server を
        // 起こそうとして、Condition で起きなかった)。いっしょに -U するもの (と、その provides) は足りている
        let infos: Vec<Desc> = targets.iter().filter_map(|t| file_pkginfo(t)).collect();
        let db = installed();
        let first = missing(infos.iter(), db.values().map(|(d, _)| d).chain(infos.iter()));
        if !first.is_empty() {
            println!(":: installing missing dependencies: {}", first.join(" "));
            sync_install(&repos, &first, &[]);
        }
        for t in &targets {
            install(t, true, &[], None);
        }
        // 入れたもの (新しい base など) の依存の依存が、まだ足りなければ
        add_missing(&repos);
    } else if flags.contains(&'R') {
        remove(&targets, flags.contains(&'s'));
    } else if flags.contains(&'Q') && flags.contains(&'u') {
        // -Qu: 入っているもののうち、同期データベース (いちばん新しい ap -Sy のとき) により新しい版があるもの
        // (pacman と同じ「名前 いまの版 -> 新しい版」。なければ終わりの番号 1)
        let repos = read_conf();
        let sync = sync_all(&repos);
        let mut n = 0;
        for (name, (d, _)) in installed() {
            if !targets.is_empty() && !targets.contains(&name) {
                continue;
            }
            let have = get(&d, "VERSION").to_string();
            if let Some((_, nd)) = sync.get(&name) {
                let want = get(nd, "VERSION");
                if vercmp(want, &have) == std::cmp::Ordering::Greater {
                    match quiet {
                        true => println!("{}", name),
                        false => println!("{} {} -> {}", name, have, want),
                    }
                    n += 1;
                }
            }
        }
        exit(if n == 0 { 1 } else { 0 });
    } else if flags.contains(&'Q') && flags.contains(&'o') {
        // -Qo FILE: どのパッケージのファイルか (pacman と同じ。/ のない名前は PATH から)
        let db = installed();
        let mut st = 0;
        for t in &targets {
            let path = if t.contains('/') {
                std::path::PathBuf::from(t)
            } else {
                match std::env::var("PATH").unwrap_or_default().split(':').map(|d| std::path::Path::new(d).join(t)).find(|p| p.exists()) {
                    Some(p) => p,
                    None => {
                        eprintln!("error: failed to find '{}' in PATH", t);
                        st = 1;
                        continue;
                    }
                }
            };
            // ディレクトリのリンク (/bin → usr/bin など) はたどる。ファイルそのもののリンクはたどらない
            let abs = std::fs::canonicalize(path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(std::path::Path::new(".")))
                .map(|d| d.join(path.file_name().unwrap_or_default()))
                .unwrap_or(path.clone());
            let rel = abs.to_string_lossy().trim_start_matches('/').to_string();
            let owners: Vec<_> = db.iter().filter(|(_, (_, files))| files.iter().any(|f| f.trim_end_matches('/') == rel)).collect();
            if owners.is_empty() {
                eprintln!("error: No package owns {}", abs.display());
                st = 1;
            }
            for (name, (d, _)) in owners {
                println!("{} is owned by {} {}", abs.display(), name, get(d, "VERSION"));
            }
        }
        exit(st);
    } else if flags.contains(&'Q') {
        let db = installed();
        let pick: Vec<(&String, &(Desc, Vec<String>))> = if targets.is_empty() {
            db.iter().collect()
        } else {
            let find = |t: &String| db.get_key_value(t).unwrap_or_else(|| die(format!("package '{}' was not found", t)));
            targets.iter().map(find).collect()
        };
        for (name, (d, files)) in pick {
            // -Qd 依存で入ったもの、-Qe 自分で入れたもの、-Qt だれも使っていないもの (-Qdt: もういらない依存)
            let dep = get(d, "REASON") == "1";
            if flags.contains(&'d') && !dep
                || flags.contains(&'e') && dep
                || flags.contains(&'t') && db.iter().any(|(q, (o, _))| q != name && list(o, "DEPENDS").iter().any(|x| satisfies(d, x)))
            {
                continue;
            }
            if flags.contains(&'i') {
                info(d, None);
            } else if flags.contains(&'l') {
                for f in files {
                    match quiet {
                        true => println!("/{}", f),
                        false => println!("{} /{}", name, f),
                    }
                }
            } else if quiet {
                println!("{}", name);
            } else {
                println!("{} {}", name, get(d, "VERSION"));
            }
        }
    }
    finish();
}

fn finish() {
    reload_units();
    ldconfig();
    {
        let _whole = Whole::new();
        hooks::after(|| {
            let db = installed();
            Box::new(move |p| db.values().any(|(d, _)| satisfies(d, p)))
        });
    }
    undo::tell();
    tell_trial();
    // 取ってこられなかったデータベースがあれば、ほかのことはしても、終わりの番号で知らせる
    if NOT_UPDATED.load(std::sync::atomic::Ordering::Relaxed) {
        exit(1);
    }
}

/// glibc の共有ライブラリの索引 (/etc/ld.so.cache) を新しくする。glibc を入れてあるときだけ (pacman と同じ決まり)
fn ldconfig() {
    if LIBS_CHANGED.load(std::sync::atomic::Ordering::Relaxed) && fs::metadata("/etc/ld.so.conf").is_ok() {
        let _ = std::process::Command::new("/usr/bin/ldconfig").status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(provides: &[&str]) -> (usize, Desc) {
        let mut d = Desc::new();
        d.insert("PROVIDES".into(), provides.iter().map(|p| p.to_string()).collect());
        (0, d)
    }

    #[test]
    fn pkginfo_optdepends() {
        let d = parse_pkginfo("pkgname = firefox\ndepend = gtk3\noptdepend = ffmpeg: H.264、AAC\noptdepend = mesa: WebGL\n");
        assert_eq!(list(&d, "DEPENDS"), ["gtk3"]);
        assert_eq!(list(&d, "OPTDEPENDS"), ["ffmpeg: H.264、AAC", "mesa: WebGL"]);
    }

    #[test]
    fn arguments() {
        let p = |s: &str| parse_args(&s.split_whitespace().map(String::from).collect::<Vec<_>>());
        let ok = |s: &str| p(s).map(|p| (p.flags.into_iter().collect::<String>(), p.targets.join(" "), p.needed)).unwrap();
        let no = |s: &str| p(s).err().unwrap().unwrap_or("usage".into());
        assert_eq!(ok("-S a b --needed"), ("S".into(), "a b".into(), true));
        assert_eq!(ok("-Syyu --noconfirm"), ("Suy".into(), "".into(), false));
        assert_eq!(ok("-S -y a"), ("Sy".into(), "a".into(), false));
        assert_eq!(ok("-Rns a").0, "Rns");
        assert_eq!(ok("-Qdt").0, "Qdt");
        assert_eq!(no("-Rc a"), "unrecognized option '-c' for -R");
        assert_eq!(ok("-Scc").0, "Sc");
        assert_eq!(no("-Su --help"), "usage");
        assert_eq!(no("-Su --dry-run"), "unrecognized option '--dry-run'");
        assert_eq!(no("-Sw a"), "unrecognized option '-w' for -S");
        assert_eq!(no("-Sup"), "unrecognized option '-p' for -S");
        assert_eq!(no("-S"), "no targets specified");
        assert_eq!(no("a"), "no operation specified");
        assert_eq!(no("-SR a"), "only one operation may be used at a time");
    }

    #[test]
    fn unneeded_dependencies() {
        let p = |name: &str, reason: &str, deps: &[&str], provides: &[&str]| {
            let mut d = pkg(provides).1;
            d.insert("NAME".into(), vec![name.into()]);
            d.insert("VERSION".into(), vec!["1-1".into()]);
            d.insert("REASON".into(), vec![reason.into()]);
            d.insert("DEPENDS".into(), deps.iter().map(|s| s.to_string()).collect());
            (name.to_string(), (d, vec![]))
        };
        // rust → llvm ⇄ lld、libz.so=1 (zlib)、perl (自分で入れた)、curl (git も使う)
        let db: Local = [
            p("rust", "0", &["llvm", "perl", "curl"], &[]),
            p("llvm", "1", &["lld", "libz.so=1"], &[]),
            p("lld", "1", &["llvm"], &[]),
            p("zlib", "1", &[], &["libz.so=1"]),
            p("perl", "0", &["db"], &[]),
            p("db", "1", &[], &[]),
            p("curl", "1", &[], &[]),
            p("git", "0", &["curl"], &[]),
        ]
        .into();
        assert_eq!(unneeded(&db, &["rust".into()]), ["lld", "llvm", "zlib"]);
        assert_eq!(unneeded(&db, &["git".into()]), Vec::<String>::new());
        assert_eq!(unneeded(&db, &["rust".into(), "git".into()]), ["curl", "lld", "llvm", "zlib"]);
    }

    #[test]
    fn replaced_only_by_earlier_repositories() {
        let mut sync: BTreeMap<String, (usize, Desc)> = BTreeMap::new();
        for (n, i) in [("cargo", 1), ("rust", 4), ("aikernel", 0)] {
            sync.insert(n.into(), (i, Desc::new()));
        }
        assert!(!may_replace(&sync, "rust", "cargo"));
        assert!(may_replace(&sync, "aikernel", "cargo") && may_replace(&sync, "aikernel", "unix"));
    }

    #[test]
    fn versions() {
        // pacman の vercmptest.sh の並び
        for (a, b, want) in [
            ("1.5.0", "1.5.0", 0),
            ("1.5.1", "1.5.0", 1),
            ("1.5.1", "1.5", 1),
            ("1.5.0-1", "1.5.0-2", -1),
            ("1.5.0-2", "1.5.1-1", -1),
            ("1.5-1", "1.5.b-1", -1),
            ("1.5b-1", "1.5-1", -1),
            ("1.5b", "1.5.1", -1),
            ("1.0a", "1.0alpha", -1),
            ("1.0alpha", "1.0b", -1),
            ("1.0b", "1.0beta", -1),
            ("1.0beta", "1.0rc", -1),
            ("1.0rc", "1.0", -1),
            ("1.5.a", "1.5", 1),
            ("1.5.1", "1.5.b", 1),
            ("2.0", "2_0", 0),
            ("2.0", "2__0", -1),
            ("2.0.", "2.0", 1),
            ("0:1.0", "1.0", 0),
            ("1:1.0", "2.0", 1),
            ("1.5-1", "1.5", 0),
            ("1.01", "1.1", 0),
            ("7.1.rc3-1", "7.1-1", 1),
            ("7.1rc3-1", "7.1-1", -1),
            ("r1666.g14afc0ac-1", "r1670.gb4980d5f-1", -1),
            ("20261225-1", "20261224-9", 1),
            (":1", "1", 0),
            ("a:1", "1", -1),
            ("99999999999999999999:1", "1:1", 1),
            ("1-", "1", 0),
            ("1-", "1-1", -1),
            ("", "1", -1),
        ] {
            assert_eq!(vercmp(a, b) as i32, want, "{} {}", a, b);
            assert_eq!(vercmp(b, a) as i32, -want, "{} {}", b, a);
        }
    }

    #[test]
    fn local_names() {
        assert_eq!(local_name("gtk4-1:4.20.0-2"), Some("gtk4"));
        assert_eq!(local_name("ai-model-1-1"), Some("ai-model"));
        assert_eq!(local_name("x-1"), None);
    }

    #[test]
    fn unit_paths() {
        assert!(is_unit("usr/lib/systemd/system/aiwm.service"));
        assert!(is_unit("/etc/systemd/system/aiwm.service.d/override.conf"));
        assert!(!is_unit("usr/lib/systemd/system/"));
        assert!(!is_unit("usr/lib/systemd/user/foo.service"));
        assert!(!is_unit("usr/bin/aiwm"));
    }

    #[test]
    fn no_extract_last_wins() {
        let p = no_extract("[options]\n# c\nNoExtract = usr/include/* usr/lib/systemd/*\nNoExtract = !usr/lib/systemd/system/ai*\n\n[rust]\nNoExtract = x\n");
        assert_eq!(p.len(), 3);
        assert!(skipped(&p, "usr/include/a/b.h"));
        assert!(skipped(&p, "usr/lib/systemd/system/nvidia.service"));
        assert!(!skipped(&p, "usr/lib/systemd/system/aiwm.service"));
        assert!(!skipped(&p, "usr/include"));
        assert!(!skipped(&p, "x"));
        assert!(glob("a*b*c", "a/x/b/c") && !glob("a*b", "a/b/c"));
    }

    #[test]
    fn conflicts_with_versions() {
        let krb5 = |v: &str| Desc::from([("NAME".to_string(), vec!["krb5".to_string()]), ("VERSION".to_string(), vec![v.to_string()])]);
        let verto = Desc::from([("CONFLICTS".to_string(), vec!["krb5<1.19.3-2".to_string(), "old".to_string()])]);
        assert!(!named_in(&verto, "CONFLICTS", &krb5("1.22.4-1")));
        assert!(named_in(&verto, "CONFLICTS", &krb5("1.19.3-1")));
        assert!(!named_in(&verto, "REPLACES", &krb5("1.19.3-1")));
    }

    #[test]
    fn stands_in_for() {
        let d = |n: &str, keys: &[(&str, &[&str])]| {
            let mut d = Desc::from([("NAME".to_string(), vec![n.to_string()]), ("VERSION".to_string(), vec!["2-1".to_string()])]);
            d.extend(keys.iter().map(|(k, v)| (k.to_string(), v.iter().map(|x| x.to_string()).collect())));
            d
        };
        let mesa = d("mesa", &[("PROVIDES", &["opengl-driver", "libx.so=1-64"])]);
        let nvidia = d("nvidia", &[("PROVIDES", &["mesa", "opengl-driver"]), ("CONFLICTS", &["mesa"])]);
        // conflicts だけ、provides だけでは外さない
        assert!(takes_over(&nvidia, &mesa) && !takes_over(&mesa, &nvidia));
        assert!(!takes_over(&d("a", &[("CONFLICTS", &["mesa"])]), &mesa) && !takes_over(&d("a", &[("PROVIDES", &["mesa"])]), &mesa));
        assert!(takes_over(&d("a", &[("REPLACES", &["mesa"])]), &mesa));
        // mesa に依存するものは、nvidia の provides で足りる。mesa だけが持つもの (版つきの依存や .so) に依存していれば言う
        let game = d("game", &[("DEPENDS", &["mesa", "opengl-driver", "never"])]);
        let tool = d("tool", &[("DEPENDS", &["mesa>=2", "libx.so=1-64"])]);
        let db: BTreeMap<String, (Desc, Vec<String>)> = [&mesa, &game, &tool].map(|d| (get(d, "NAME").to_string(), (d.clone(), vec![]))).into();
        assert!(broken(&nvidia, &db, &[&nvidia, &game]).is_empty());
        assert_eq!(broken(&nvidia, &db, &[&nvidia, &game, &tool]), ["tool needs mesa>=2", "tool needs libx.so=1-64"]);
    }

    #[test]
    fn gaps_in_versions() {
        let named = |n: &str, v: &str, provides: &[&str], deps: &[&str]| {
            let mut p = pkg(provides);
            p.1.insert("NAME".into(), vec![n.into()]);
            p.1.insert("VERSION".into(), vec![v.into()]);
            p.1.insert("DEPENDS".into(), deps.iter().map(|d| d.to_string()).collect());
            p
        };
        let mut sync = BTreeMap::new();
        sync.insert("nvidia".to_string(), named("nvidia", "2-1", &[], &["rm=2", "libc>=3", "lib=1-64", "any"]));
        sync.insert("kernel".to_string(), named("kernel", "9-1", &["rm=2"], &[]));
        sync.insert("libc".to_string(), named("libc", "3.1-1", &["lib=1-64"], &[]));
        let order: Vec<String> = ["kernel", "libc", "nvidia"].map(String::from).to_vec();
        assert!(version_gaps(&order, &sync, &BTreeMap::new()).is_empty());
        sync.insert("kernel".to_string(), named("kernel", "9-1", &["rm=3"], &[]));
        assert_eq!(version_gaps(&order, &sync, &BTreeMap::new()), ["nvidia needs rm=2 (kernel 9-1 does not match)"]);
        // もう入っているもの (いっしょに上げないもの) の版でも
        let db = BTreeMap::from([("kernel".to_string(), (named("kernel", "8-1", &["rm=1"], &[]).1, vec![]))]);
        assert_eq!(version_gaps(&["nvidia".into()], &sync, &db), ["nvidia needs rm=2 (kernel 8-1 does not match)"]);
    }

    #[test]
    fn several_providers() {
        let mut sync = BTreeMap::new();
        sync.insert("nvidia".to_string(), pkg(&["vulkan-driver"]));
        sync.insert("other".to_string(), pkg(&["vulkan-driver"]));
        let mut game = pkg(&[]);
        game.1.insert("DEPENDS".into(), vec!["vulkan-driver".into()]);
        sync.insert("game".to_string(), game);
        // .so の名前は、版で 1 つに決まる
        let mut a = pkg(&["libx.so=16-64"]);
        a.1.insert("NAME".into(), vec!["x".into()]);
        sync.insert("x".into(), a);
        sync.insert("x-legacy".into(), pkg(&["libx.so=2-64"]));
        let mut z = pkg(&[]);
        z.1.insert("DEPENDS".into(), vec!["libx.so=16-64".into()]);
        sync.insert("z".to_string(), z);
        assert_eq!(resolve(&["z".into()], &sync), ["x", "z"]);
        // 名前のパッケージがあっても、いっしょに入れるものが provides で持っていれば、そちら (入れるものどうしの輪でも)
        let mut libc = pkg(&[]);
        libc.1.insert("DEPENDS".into(), vec!["filesystem".into()]);
        let mut base = pkg(&["filesystem"]);
        base.1.insert("DEPENDS".into(), vec!["libc".into()]);
        sync.insert("libc".into(), libc);
        sync.insert("base".into(), base);
        sync.insert("filesystem".into(), pkg(&[]));
        assert_eq!(resolve(&["base".into()], &sync), ["libc", "base"]);
        assert_eq!(resolve(&["libc".into()], &sync), ["filesystem", "libc"]);
        // 持つものが 2 つでも、いっしょに入れるものにあれば、それ
        assert_eq!(resolve(&["game".into(), "nvidia".into()], &sync), ["nvidia", "game"]);
        assert_eq!(providers(&sync, "vulkan-driver").count(), 2);
    }

    #[test]
    fn provider_by_provides() {
        let mut sync = BTreeMap::new();
        sync.insert("aiwm".to_string(), pkg(&["desktop"]));
        sync.insert("gawk".to_string(), pkg(&["awk"]));
        sync.insert("awk".to_string(), pkg(&[]));
        sync.insert("a".to_string(), pkg(&["two=1"]));
        sync.insert("b".to_string(), pkg(&["two"]));
        // 名前がなければ provides で持つもの
        assert_eq!(provider(&sync, "desktop"), "aiwm");
        // 名前があればそれ (gawk が awk を provides していても)
        assert_eq!(provider(&sync, "awk"), "awk");
        // 持つものが 2 つ (版つきでも) なら選ばない。どこにもなければそのまま
        assert_eq!(provider(&sync, "two"), "two");
        assert_eq!(provider(&sync, "nope"), "nope");
    }
}
