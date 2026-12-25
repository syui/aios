// aish --mcp の run が変えたファイル: 動かす前と後の git status をくらべて、changed に出し、undo で戻せるようにする。
//   run の前: git status に出ているもの (コミットしていない変更と、git の知らないファイル) の中身をメモリーに写す。
//             出ていないものは HEAD と同じなので、写さない (undo は git restore で)
//   run の後: もういちど見て、変わったものを (A 作った、M 変えた、D 消した)
// 見るのは、いまのディレクトリ (か、行の頭の cd の先) の git のリポジトリの中だけ。.gitignore のものと、bg のものは見ない。
// AISH_CHANGED=0 で止める
use super::{Snap, Was};
use aish_plugin::{Value, json, s};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

/// 写しておく中身: 1 つのファイルと、みなで
const FILE_MAX: u64 = 4 << 20;
const ALL_MAX: usize = 32 << 20;
/// これより多ければ、見るのをやめる
const MANY: usize = 4000;
/// git status を待つ長さと、これより遅いのが 2 度つづいたらそのリポジトリを見ない長さ
const GIT_WAIT: Duration = Duration::from_millis(1500);
const GIT_SLOW: Duration = Duration::from_millis(400);
/// changed と undo の答えに出す数
const SHOW: usize = 20;
/// ファイルの作られた時刻は、カーネルの刻み (10 ms まで) だけ前になる
const TICK: Duration = Duration::from_millis(20);

/// ファイルのいまの様子
enum State {
    Gone,
    /// 中身は、大きければない
    File { sig: Sig, mode: u32, bytes: Option<Vec<u8>> },
    Link(PathBuf),
    /// ディレクトリや装置
    Other,
}

/// 変わっていないかを、中身を読まずに見るもの (i-node、大きさ、mtime、ctime)
type Sig = (u64, u64, i64, i64);

struct Before {
    top: PathBuf,
    head: String,
    at: SystemTime,
    cmd: String,
    /// git status に出ていたもの
    files: HashMap<PathBuf, State>,
}

#[derive(Default)]
pub struct Ran {
    before: Option<Before>,
    /// git status の遅かった回数 (リポジトリごと。2 で見ない)
    slow: HashMap<PathBuf, u32>,
}

impl Ran {
    /// run の前。見ているなら {"watch": true}
    pub fn before(&mut self, v: &Value) -> Value {
        self.before = None;
        if std::env::var("AISH_CHANGED").is_ok_and(|x| x == "0") {
            return json!({});
        }
        let Some(top) = top(&start(s(v, "pwd"), s(v, "cmd"))) else { return json!({}) };
        if self.slow.get(&top).is_some_and(|n| *n >= 2) {
            return json!({});
        }
        let t = Instant::now();
        let st = status(&top);
        let many = st.as_ref().is_some_and(|x| x.1.len() > MANY);
        if many || t.elapsed() > GIT_SLOW {
            let n = self.slow.entry(top.clone()).or_default();
            *n += if many { 2 } else { 1 };
            if *n >= 2 {
                let why = if many { format!("more than {} uncommitted files", MANY) } else { "git status is slow here".into() };
                return json!({ "note": format!("files that run changes in {} are no longer listed (changed), and undo does not cover them: {}", top.display(), why) });
            }
        } else {
            self.slow.remove(&top);
        }
        let Some((head, list)) = st else { return json!({}) };
        let mut left = ALL_MAX;
        let files = list.into_iter().map(|p| (look(&top.join(&p), &mut left), p)).map(|(s, p)| (p, s)).collect();
        self.before = Some(Before { top, head, at: SystemTime::now() - TICK, cmd: s(v, "cmd").trim().to_string(), files });
        json!({ "watch": true })
    }

    /// run の後: {"changed": ["M a.rs", ...], "head": "前..後"}。戻すためのものは snaps に
    pub fn after(&mut self, v: &Value, group: u64, snaps: &mut Vec<Snap>) -> Value {
        let Some(b) = self.before.take() else { return json!({}) };
        let Some((head, list)) = status(&b.top) else { return json!({}) };
        let mut out = json!({});
        if head != b.head {
            let short = |h: &str| h.get(..9).unwrap_or(h).to_string();
            out["head"] = json!(format!("{}..{}", short(&b.head), short(&head)));
        }
        let fresh: Vec<PathBuf> = list.into_iter().filter(|p| !b.files.contains_key(p)).collect();
        if fresh.len() > MANY {
            out["changed"] = json!([format!("{} files (too many to list, or for undo)", fresh.len())]);
            return out;
        }
        // 前は HEAD と同じだったもの (HEAD の木にあるもの)。中身がいまも同じなら、変わっていない (git reset --soft など)
        let base = tree(&b.top, &b.head, &fresh);
        let oids = hashes(&b.top, &fresh);
        let (top, src) = (Rc::new(b.top.clone()), Rc::<str>::from(b.head.as_str()));
        let run: Rc<str> = b.cmd.as_str().into();
        // (パス, 印, 前のもの (なければ戻せない), 作ったもの)
        let mut all: Vec<(PathBuf, char, Option<Was>, bool)> = Vec::new();
        let mut gone: HashSet<u64> = HashSet::new();
        let mut gone_oid: HashSet<String> = HashSet::new();
        for p in fresh {
            let now = std::fs::symlink_metadata(b.top.join(&p)).ok();
            match (base.get(&p), now) {
                (Some((_, oid)), None) => {
                    gone_oid.insert(oid.clone());
                    all.push((p, 'D', Some(Was::Git(top.clone(), src.clone())), false));
                }
                (Some((mode, oid)), Some(m)) => {
                    let same = m.is_file() && mode.starts_with("100") && (mode == "100755") == (m.mode() & 0o100 != 0) && oids.get(&p) == Some(oid);
                    if !same {
                        all.push((p, 'M', Some(Was::Git(top.clone(), src.clone())), false));
                    }
                }
                (None, None) => {}
                (None, Some(_)) => {
                    let made = born(&b.top.join(&p)).is_some_and(|t| t >= b.at);
                    all.push((p, 'A', Some(Was::None), made));
                }
            }
        }
        for (p, was) in b.files {
            let path = b.top.join(&p);
            let now = std::fs::symlink_metadata(&path).ok();
            let (mark, was) = match (was, now) {
                (State::Gone, None) | (State::Other, _) => continue,
                (State::Gone, Some(_)) => {
                    let made = born(&b.top.join(&p)).is_some_and(|t| t >= b.at);
                    all.push((p, 'A', Some(Was::None), made));
                    continue;
                }
                (State::Link(to), None) => ('D', Some(Was::Link(to))),
                (State::Link(to), Some(_)) if std::fs::read_link(&path).is_ok_and(|x| x == to) => continue,
                (State::Link(to), Some(_)) => ('M', Some(Was::Link(to))),
                (State::File { bytes, mode, .. }, None) => {
                    if let Some(x) = &bytes {
                        gone.insert(hash(x));
                    }
                    ('D', bytes.map(|x| Was::File(x, mode)))
                }
                (State::File { sig: old, mode, bytes }, Some(m)) => {
                    let same_mode = m.mode() & 0o7777 == mode;
                    if m.is_file() && same_mode && (sig(&m) == old || bytes.as_ref().is_some_and(|x| m.len() == x.len() as u64 && std::fs::read(&path).is_ok_and(|y| y == *x))) {
                        continue;
                    }
                    ('M', bytes.map(|x| Was::File(x, mode)))
                }
            };
            all.push((p, mark, was, false));
        }
        if all.is_empty() {
            return out;
        }
        all.sort_by(|a, b| a.0.cmp(&b.0));
        let pwd = s(v, "pwd");
        let mut shown: Vec<String> = Vec::new();
        let n = all.len();
        for (p, mark, was, made) in all {
            let path = b.top.join(&p);
            if shown.len() < SHOW {
                shown.push(format!("{} {}{}", mark, short(&path, pwd), if was.is_none() { " (too big to keep: undo cannot bring it back)" } else { "" }));
            }
            let Some(was) = was else { continue };
            // 前からあったものを消すと、なくなってしまう (外から mv した、.gitignore から外した)。中身がほかに残るとき
            // (リポジトリの中の mv: もとの名前のほうを戻す) だけは消してよい
            let made = made || matches!(was, Was::None) && (oids.get(&p).is_some_and(|o| gone_oid.contains(o)) || !gone.is_empty() && small(&path).is_some_and(|x| gone.contains(&hash(&x))));
            // この run が作ったディレクトリ (深いものが先)
            let dirs = if made { path.ancestors().skip(1).take_while(|d| *d != b.top).filter(|d| born(d).is_some_and(|t| t >= b.at)).map(Path::to_path_buf).collect() } else { vec![] };
            snaps.push(Snap { group, after: Some(mark_of(&path)), run: Some(run.clone()), keep: matches!(was, Was::None) && !made, passed: false, path, before: was, dirs });
        }
        if n > shown.len() {
            shown.push(format!("... and {} more", n - shown.len()));
        }
        out["changed"] = json!(shown);
        out
    }
}

/// run が変えたものを、run の前に戻す。run のあとで変わったものと、消すとなくなるものは、そのまま残して言う。
/// force (パスを言われた) なら、あとで変わっていても戻す。答えと、あとで変わっていたので残したもの
pub fn undo(take: Vec<Snap>, force: bool, pwd: &str) -> (Value, Vec<Snap>) {
    let cmd = take.iter().find_map(|x| x.run.clone()).unwrap_or_default();
    let (mut restored, mut removed, mut left, mut passed) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut git: Vec<(Rc<PathBuf>, Rc<str>, Vec<PathBuf>)> = Vec::new();
    for x in take.into_iter().rev() {
        let name = short(&x.path, pwd);
        if !force && x.after.is_some_and(|m| m != mark_of(&x.path)) {
            left.push(json!({ "path": name, "why": "changed again after the run (undo with path restores it anyway)" }));
            passed.push(Snap { passed: true, ..x });
            continue;
        }
        if x.keep {
            left.push(json!({ "path": name, "why": "the run did not create it (moved in, or ignored before): removing it would lose it" }));
            continue;
        }
        let now = std::fs::symlink_metadata(&x.path).ok();
        // リンクの先に書かないように。もとがリンクなら、いまのものをどける
        if let Some(m) = &now
            && (m.is_symlink() || matches!(x.before, Was::Link(_)) && m.is_file())
            && !matches!(x.before, Was::None)
        {
            let _ = std::fs::remove_file(&x.path);
        }
        if let Some(d) = x.path.parent()
            && !matches!(x.before, Was::None)
        {
            let _ = std::fs::create_dir_all(d);
        }
        let r = match &x.before {
            Was::None => match std::fs::remove_file(&x.path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => {
                    for d in &x.dirs {
                        let _ = std::fs::remove_dir(d);
                    }
                    removed.push(name.clone());
                    continue;
                }
            },
            Was::Git(top, head) => {
                match git.iter_mut().find(|g| g.0 == *top && g.1 == *head) {
                    Some(g) => g.2.push(x.path.clone()),
                    None => git.push((top.clone(), head.clone(), vec![x.path.clone()])),
                }
                continue;
            }
            Was::Bytes(b) => std::fs::write(&x.path, b),
            Was::File(b, mode) => std::fs::write(&x.path, b).and_then(|_| std::fs::set_permissions(&x.path, std::fs::Permissions::from_mode(*mode))),
            Was::Link(to) => std::os::unix::fs::symlink(to, &x.path),
        };
        match r {
            Ok(()) => restored.push(name),
            Err(e) => left.push(json!({ "path": name, "why": e.to_string() })),
        }
    }
    for (top, head, paths) in git {
        let mut list = Vec::new();
        for p in &paths {
            list.extend_from_slice(p.strip_prefix(&*top).unwrap_or(p).as_os_str().as_bytes());
            list.push(0);
        }
        // index はそのまま、ファイルだけ (改行やフィルターの決まりも、checkout と同じに)
        let r = feed(gitc(&top).args(["--literal-pathspecs", "restore", "--worktree", "--no-progress", "--pathspec-from-file=-", "--pathspec-file-nul", &format!("--source={}", head)]), list);
        match r {
            Ok(_) => restored.extend(paths.iter().map(|p| short(p, pwd))),
            Err(e) => left.extend(paths.iter().map(|p| json!({ "path": short(p, pwd), "why": e }))),
        }
    }
    restored.sort();
    removed.sort();
    let mut r = json!({ "undid": cmd.lines().next().unwrap_or("").chars().take(80).collect::<String>() });
    for (k, mut l) in [("restored", restored), ("removed", removed)] {
        if l.len() > SHOW {
            let more = l.len() - SHOW;
            l.truncate(SHOW);
            l.push(format!("... and {} more", more));
        }
        if !l.is_empty() {
            r[k] = json!(l);
        }
    }
    if !left.is_empty() {
        r["left"] = json!(left);
    }
    (r, passed)
}

/// 見るディレクトリ: いまのところ。行が cd DIR && ... で始まれば (いくつつづいても)、その DIR
fn start(pwd: &str, cmd: &str) -> PathBuf {
    let mut here = PathBuf::from(pwd);
    let mut line = cmd.trim_start();
    while let Some(rest) = line.strip_prefix("cd ").map(str::trim_start) {
        let quoted = rest.chars().next().filter(|c| matches!(c, '\'' | '"'));
        let (dir, end) = match quoted {
            Some(q) => match rest[1..].split_once(q) {
                Some(x) => x,
                None => break,
            },
            None => rest.split_at(rest.find([' ', ';', '&', '|', '\n']).unwrap_or(rest.len())),
        };
        let end = end.trim_start_matches(' ');
        let next = ["&&", ";", "\n"].iter().find_map(|s| end.strip_prefix(s));
        // 変数などのあるものは、どこか分からない
        if dir.is_empty() || dir.contains(['$', '`', '*', '\\', '~']) || next.is_none() && !end.is_empty() {
            break;
        }
        here = here.join(dir);
        line = next.unwrap_or("").trim_start();
    }
    here
}

/// 上へたどって .git のあるところ
fn top(dir: &Path) -> Option<PathBuf> {
    let dir = dir.canonicalize().ok()?;
    dir.ancestors().find(|d| d.join(".git").exists()).map(Path::to_path_buf)
}

fn gitc(top: &Path) -> Command {
    let mut c = Command::new("git");
    // fsmonitor はリポジトリの設定が言うプログラムを動かすので、使わない。index は書きなおさない
    c.args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-C"]).arg(top);
    for k in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"] {
        c.env_remove(k);
    }
    c
}

/// git status: (HEAD, 変わったファイルと知らないファイル)。GIT_WAIT のうちに終わらなければ止めて None
fn status(top: &Path) -> Option<(String, Vec<PathBuf>)> {
    let mut c = gitc(top)
        .args(["status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all", "--no-renames", "--ignore-submodules=all"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut o = c.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = o.read_to_end(&mut b);
        let _ = tx.send(b);
    });
    let Ok(b) = rx.recv_timeout(GIT_WAIT) else {
        let _ = c.kill();
        let _ = c.wait();
        return None;
    };
    c.wait().ok()?.success().then(|| parse(&b))
}

/// status --porcelain=v2 --branch -z を読む
fn parse(b: &[u8]) -> (String, Vec<PathBuf>) {
    let mut head = String::new();
    let mut files = BTreeSet::new();
    for r in b.split(|c| *c == 0) {
        if let Some(h) = r.strip_prefix(b"# branch.oid ") {
            head = String::from_utf8_lossy(h).into_owned();
            continue;
        }
        // 1 XY sub mH mI mW hH hI path / u XY sub m1 m2 m3 mW h1 h2 h3 path / ? path
        let skip = match r.first() {
            Some(b'1') => 8,
            Some(b'u') => 10,
            Some(b'?') => 1,
            _ => continue,
        };
        // 中に別のリポジトリのあるディレクトリは、終わりが /
        if let Some(p) = r.splitn(skip + 1, |c| *c == b' ').nth(skip)
            && !p.ends_with(b"/")
        {
            files.insert(PathBuf::from(std::ffi::OsStr::from_bytes(p)));
        }
    }
    (head, files.into_iter().collect())
}

/// c に input を渡して、出力を
fn feed(c: &mut Command, input: Vec<u8>) -> Result<Vec<u8>, String> {
    let mut c = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("git: {}", e))?;
    let mut w = c.stdin.take().unwrap();
    let t = std::thread::spawn(move || drop(w.write_all(&input)));
    let o = c.wait_with_output().map_err(|e| format!("git: {}", e))?;
    let _ = t.join();
    if o.status.success() { Ok(o.stdout) } else { Err(String::from_utf8_lossy(&o.stderr).trim().to_string()) }
}

/// head の木の中の、paths の (mode, blob)。なかったものは出ない
fn tree(top: &Path, head: &str, paths: &[PathBuf]) -> HashMap<PathBuf, (String, String)> {
    let mut m = HashMap::new();
    if head.starts_with('(') {
        // まだコミットがない ("(initial)")
        return m;
    }
    for part in paths.chunks(500) {
        let Ok(o) = gitc(top).args(["ls-tree", "-z", head, "--"]).args(part).stderr(Stdio::null()).output() else { continue };
        for r in o.stdout.split(|c| *c == 0) {
            // MODE TYPE OID\tPATH
            let Some(k) = r.iter().position(|c| *c == b'\t') else { continue };
            let meta = String::from_utf8_lossy(&r[..k]).into_owned();
            let f: Vec<&str> = meta.split(' ').collect();
            if let [mode, "blob", oid] = f[..] {
                m.insert(PathBuf::from(std::ffi::OsString::from_vec(r[k + 1..].to_vec())), (mode.to_string(), oid.to_string()));
            }
        }
    }
    m
}

/// いまのファイルの、git の blob の番号 (大きいもの、リンク、名前に改行のあるものはのぞく)
fn hashes(top: &Path, paths: &[PathBuf]) -> HashMap<PathBuf, String> {
    let ok: Vec<&PathBuf> = paths.iter().filter(|p| !p.as_os_str().as_bytes().contains(&b'\n') && std::fs::symlink_metadata(top.join(p)).is_ok_and(|m| m.is_file() && m.len() <= FILE_MAX)).collect();
    if ok.is_empty() {
        return HashMap::new();
    }
    let mut list = Vec::new();
    for p in &ok {
        list.extend_from_slice(p.as_os_str().as_bytes());
        list.push(b'\n');
    }
    let Ok(o) = feed(gitc(top).args(["hash-object", "--stdin-paths"]), list) else { return HashMap::new() };
    let o = String::from_utf8_lossy(&o).into_owned();
    ok.into_iter().cloned().zip(o.lines().map(String::from)).collect()
}

fn sig(m: &std::fs::Metadata) -> Sig {
    (m.ino(), m.len(), m.mtime() * 1_000_000_000 + m.mtime_nsec(), m.ctime() * 1_000_000_000 + m.ctime_nsec())
}

/// ファイルの様子を写す (中身は FILE_MAX と、のこり left まで)
fn look(p: &Path, left: &mut usize) -> State {
    let Ok(m) = std::fs::symlink_metadata(p) else { return State::Gone };
    if m.is_symlink() {
        return std::fs::read_link(p).map_or(State::Other, State::Link);
    }
    if !m.is_file() {
        return State::Other;
    }
    let bytes = if m.len() <= FILE_MAX.min(*left as u64) { std::fs::read(p).ok() } else { None };
    *left = left.saturating_sub(bytes.as_ref().map_or(0, Vec::len));
    State::File { sig: sig(&m), mode: m.mode() & 0o7777, bytes }
}

fn hash(b: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    b.hash(&mut h);
    h.finish()
}

/// 作られた時刻 (statx の btime。std の created() は musl では使えないので、じかに)
fn born(p: &Path) -> Option<SystemTime> {
    const BTIME: u32 = 0x800;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    // struct statx (256 バイト): はじめが stx_mask、80 から stx_btime (秒 i64、ns u32)
    let mut b = [0u64; 32];
    let r = unsafe { libc::syscall(libc::SYS_statx, libc::AT_FDCWD, c.as_ptr(), libc::AT_SYMLINK_NOFOLLOW, BTIME, b.as_mut_ptr()) };
    (r == 0 && b[0] as u32 & BTIME != 0).then(|| SystemTime::UNIX_EPOCH + Duration::new(b[10], b[11] as u32))
}

/// 小さいふつうのファイルの中身
fn small(p: &Path) -> Option<Vec<u8>> {
    std::fs::symlink_metadata(p).ok().filter(|m| m.is_file() && m.len() <= FILE_MAX)?;
    std::fs::read(p).ok()
}

/// undo のとき、run のあとで変わっていないかを見る印 (種類と mode と中身。大きいものは大きさと mtime)
fn mark_of(p: &Path) -> u64 {
    let mut h = DefaultHasher::new();
    if let Ok(m) = std::fs::symlink_metadata(p) {
        m.mode().hash(&mut h);
        if m.is_symlink() {
            std::fs::read_link(p).ok().hash(&mut h);
        } else if let Some(b) = small(p) {
            b.hash(&mut h);
        } else {
            (m.len(), m.mtime(), m.mtime_nsec()).hash(&mut h);
        }
    }
    h.finish()
}

/// 答えに出すパス: いまのディレクトリの下なら、そこから
fn short(p: &Path, pwd: &str) -> String {
    let here = Path::new(pwd).canonicalize().unwrap_or_else(|_| PathBuf::from(pwd));
    p.strip_prefix(&here).unwrap_or(p).display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_a_line_starts() {
        for (cmd, want) in [("ls", "/w"), ("cd /tmp && ls", "/tmp"), ("cd sub; ls", "/w/sub"), ("cd \"a b\" && x", "/w/a b"), ("cd $X && ls", "/w"), ("cd /tmp | x", "/w"), ("cd /tmp\nls", "/tmp"), ("cd /; cd tmp && ls", "/tmp"), ("cd 'a", "/w"), ("cdx /tmp", "/w")] {
            assert_eq!(start("/w", cmd), PathBuf::from(want), "{}", cmd);
        }
    }

    #[test]
    fn porcelain() {
        let (h, f) = parse(b"# branch.oid abc\0# branch.head main\x001 .M N... 100644 100644 100644 aa bb a b.rs\0? new x\0? nested/\0u UU N... 1 2 3 4 h1 h2 h3 c.rs\0");
        assert_eq!(h, "abc");
        assert_eq!(f, ["a b.rs", "c.rs", "new x"].map(PathBuf::from));
    }
}
