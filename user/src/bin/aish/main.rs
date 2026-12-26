// aish: aios のシェル (POSIX sh のだいたい + 対話の機能)。aish -c CMD、aish FILE ARGS...、対話も
//   /bin/sh は aish へのリンク (bash と同じやり方)。sh として呼ばれたら POSIX の sh として
//   設定は $ENV だけ読み、aish として呼ばれたら /etc/aishrc と ~/.config/ai.syui.os/sh/config と ~/.aishrc を読む
//   パイプ | |&、つけかえ < > >> <> >| N>&M N<&- &> &>> <<EOF <<-EOF <<<、<(cmd) >(cmd)、並べる ; && || &、! パイプライン
//   if / while / until / for / case / { } / ( )、関数 NAME() { ... } (local, return)
//   展開: ~ $NAME ${NAME} ${NAME:-x} ${NAME:=x} ${NAME:+x} ${NAME:?x} ${#NAME} ${NAME#p} ${NAME##p} ${NAME%p} ${NAME%%p}
//         $(cmd) `cmd` $((式)) "$@"、IFS で分ける、ワイルドカード * ? [...] (UTF-8 でない名前と出力もそのまま: bytes.rs)
//   組み込み: cd pwd exit export unset set shift read local eval . source echo test [ true false :
//             return break continue exec command type、ジョブ: jobs fg bg wait kill %N
//   set -e (失敗で終わる)、-x (実行するコマンドを見せる)、-u -f -a -C、-E -T (ERR と RETURN の trap を関数の中でも)、-o pipefail
//   展開のまちがい (${x:?}、set -u、0 での割り算) は、スクリプトならそこで終わり、人が打った行や mcp の run ならそれだけをやめる
//   bash と zsh から: ブレース展開 {a,b} {1..3}、[[ ... ]] (== のパターン、=~ の正規表現、&& || ! ( ) < >)、
//   ** (下のディレクトリぜんぶ)、配列 a=(x y) a+=(z) a=([3]=x) $a ${a[@]} ${a[*]} ${a[N]} ${#a} ${!a[@]}
//   (bash と同じ: 番号は 0 から、とんでいてもよい、$a と ${a} は最初の要素、全部は ${a[@]})、連想配列 declare -A、
//   path=(...) は $PATH とつながる、
//   ${x:t} ${x:h} ${x:r} ${x:e} ${x:l} ${x:u} (zsh)、${x:OFF:LEN} (bash)、*.zsh(N) (.) (/) (@) (zsh のワイルドカードの修飾)、
//   setopt / unsetopt / shopt (nullglob と dotglob が効く)、typeset / declare、{ echo a } (zsh。} の前の ; はいらない)、
//   zmodload zstyle autoload compinit compdef と bindkey -M はなにもしない (.zshrc をそのまま読めるように)、$OSTYPE
//   対話するときはジョブ制御: パイプラインごとにプロセスグループを作り、Ctrl-Z で止めて fg / bg で戻す
//   対話するときは行の編集と履歴 (edit.rs)、alias
//   読むファイル: ログインのとき /etc/profile, ~/.profile。対話するとき aish は /etc/aishrc, ~/.config/ai.syui.os/sh/config,
//   ~/.aishrc、sh は $ENV

// std のものは、書けないと panic する (release では abort)。閉じた端末のうしろに残ったものが、エラーを 1 つ出しただけで
// 消えないように、書けなくても続ける
macro_rules! eprint { ($($a:tt)*) => { { use std::io::Write as _; let _ = std::io::stderr().write_all(&crate::bytes::enc(&format!($($a)*))); } } }
macro_rules! eprintln { () => { eprint!("\n") }; ($($a:tt)*) => { eprint!("{}\n", format_args!($($a)*)) } }
macro_rules! print { ($($a:tt)*) => { { crate::put(crate::bytes::enc(&format!($($a)*))); } } }
macro_rules! println { () => { print!("\n") }; ($($a:tt)*) => { print!("{}\n", format_args!($($a)*)) } }

mod bytes;
#[path = "../../lib/base64.rs"]
mod base64;
mod edit;
mod expand;
mod glob;
mod jobs;
mod mcp;
mod trap;
mod parse;
mod plugin;
#[path = "../../lib/place.rs"]
mod place;
mod printf;
mod room;
mod why;

use bytes::{cwd, dec, enc, env, envs, path, set_env, unset_env};
use expand::Mode;
use jobs::{exit_code, interactive, jobs};
use parse::{After, AndOr, Cmd, Compound, Error, List, Parser, Pipeline, RKind, Redir};
use std::collections::HashMap;
use std::sync::OnceLock;

/// 呼ばれた名前 ("aish" か "sh")。エラーの頭にも使う
static NAME: OnceLock<&'static str> = OnceLock::new();

fn shell_name() -> &'static str {
    NAME.get().copied().unwrap_or("aish")
}
use std::ffi::CString;
use std::io::{self, Write};
use std::os::fd::FromRawFd;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Flow {
    None,
    Break(u32),
    Continue(u32),
    Return,
    /// 打った行、run (mcp)、設定のファイルを、そこでやめる (スクリプトなら、シェルごと終わるところ: Shell::fatal)
    Abort,
}

/// 配列の中身: 番号と値 (番号はとんでいてもよい)
type Cells = std::collections::BTreeMap<usize, String>;

/// 配列の番号 (負なら終わりから)。はじめより前なら None
pub fn cell(a: &Cells, n: i64) -> Option<usize> {
    usize::try_from(if n < 0 { next_cell(a) as i64 + n } else { n }).ok()
}

/// いちばん大きな番号の次
fn next_cell(a: &Cells) -> usize {
    a.last_key_value().map_or(0, |(k, _)| k.saturating_add(1))
}

/// 関数の local で隠れた、もとの変数
struct Hidden {
    name: String,
    val: Option<String>,
    exported: bool,
    array: Option<Cells>,
    assoc: Option<Vec<(String, String)>>,
    int: bool,
    case: Option<char>,
    nameref: Option<String>,
    readonly: bool,
}

/// 展開したつけかえ
#[derive(Clone)]
enum RT {
    File(String, i32),
    Dup(i32),
    Close,
    Here(String),
    /// つなげない (わけ)
    Bad(String),
}

/// 展開を終えた外のコマンド
struct Ready {
    args: Vec<String>,
    assigns: Vec<(String, String)>,
    /// 配列の代入 (名前, 足すか, 要素)。コマンドのないときだけ
    arrays: Vec<(String, bool, Vec<String>)>,
    redirs: Vec<(i32, RT)>,
}

/// パイプラインの 1 つ (子の中で動かす)
enum Part {
    Ready(Ready),
    Ast(Cmd),
    AndOr(AndOr),
}

pub struct Shell {
    /// export していない変数 (export したものは環境変数)
    vars: HashMap<String, String>,
    funcs: HashMap<String, Rc<Compound>>,
    /// $0 と $1 以降
    pub params: Vec<String>,
    pub status: i32,
    pub pid: i32,
    pub errexit: bool,
    /// set -a (allexport): 入れた変数をみな export する (POSIX)
    pub allexport: bool,
    /// set -u: 決めていない変数を使ったらしくじる
    pub nounset: bool,
    pub xtrace: bool,
    /// set -n (noexec): 読んで書き方だけ見て、動かさない (sh -n FILE)。対話するシェルでは効かない (bash と同じ)
    pub noexec: bool,
    /// set -f (noglob): * ? [ をファイルの名前に広げない
    pub noglob: bool,
    /// set -C (noclobber): > で、もうあるファイルを書きつぶさない
    pub noclobber: bool,
    /// set -E (errtrace): ERR の trap を、関数とサブシェルの中でも
    pub errtrace: bool,
    /// set -T (functrace): RETURN の trap を、関数の中でも
    pub functrace: bool,
    /// 設定のファイル (/etc/profile、~/.aishrc など) を読んでいる: まちがいがあっても、シェルは終わらない
    in_rc: bool,
    /// いまの複合コマンドは、つけかえられなくて動いていない (中を見ていないので、set -e で終わる)
    not_run: bool,
    flow: Flow,
    /// if / while の条件、! の中 (set -e で終わらない)
    cond: u32,
    loops: u32,
    /// 関数ごとに local で変えたもの
    locals: Vec<Vec<Hidden>>,
    /// getopts: いまの引数の何文字目か (-abc を 1 文字ずつ)。$OPTIND を変えたら 1 に
    optpos: usize,
    /// . で読んでいる深さ (return できる)
    sourcing: u32,
    /// $( ) の終了ステータス (代入だけのコマンドの $? に)
    subst_status: Option<i32>,
    /// <(...) >(...) の (親が持つ口, 子の pid)。その行が終わったら閉じて待つ
    procsubs: Vec<(i32, i32)>,
    /// ジョブの表示に使う、いま動かしているもののソース
    text: String,
    /// alias NAME=VALUE
    aliases: HashMap<String, String>,
    /// いま展開している alias (自分自身をくりかえし展開しない)
    expanding: Vec<String>,
    /// プラグイン (plugin.rs。対話するシェルだけ)
    plugins: plugin::Plugins,
    /// 履歴のファイル (プラグインに教える)
    histfile: Option<String>,
    /// setopt でつけたもの (zsh の名前を小文字にして _ を除いたもの。nullglob が効く)
    opts: std::collections::BTreeSet<String>,
    /// 配列 (a=(x y z))。path は $PATH とつながっている (zsh と同じ)
    arrays: HashMap<String, Cells>,
    /// 連想配列 (declare -A)。キーと値を入れた順に
    pub assoc: HashMap<String, Vec<(String, String)>>,
    /// declare -i の変数 (代入を式として計算する)
    pub int_vars: std::collections::HashSet<String>,
    /// 起きた時刻 ($SECONDS)
    pub started: std::time::Instant,
    /// pushd の積み重ね (新しいものが後ろ)
    pub dirstack: Vec<String>,
    /// readonly (declare -r) の変数: 代入と unset はエラー
    pub readonly: std::collections::HashSet<String>,
    /// 呼ばれている関数の名前 (新しいものが後ろ。$FUNCNAME はこれを逆にしたもの)
    pub funcstack: Vec<String>,
    /// declare -l (小文字に) と -u (大文字に) の変数
    pub case_vars: HashMap<String, char>,
    /// declare -n / local -n: 名前 → 指す先の変数の名前
    pub namerefs: HashMap<String, String>,
}

const BUILTINS: &[&str] = &[
    ":", "true", "false", "setopt", "unsetopt", "typeset", "declare", "readonly", "zmodload", "zstyle", "autoload", "compinit", "compdef", "cd", "pwd", "exit", "export", "unset", "set", "shift", "read", "local", "eval", ".", "source", "echo", "test", "[", "return",
    "break", "continue", "exec", "command", "type", "umask", "jobs", "fg", "bg", "wait", "alias", "unalias", "plugin", "bindkey", "trap", "tool", "hash",
    "let", "mapfile", "readarray", "getopts", "pushd", "popd", "dirs", "shopt", "compgen",
    "builtin", "ulimit", "printf", "why", "times",
];

fn is_builtin(args: &[String]) -> bool {
    BUILTINS.contains(&args[0].as_str())
        || (args[0] == "kill" && args.iter().any(|a| a.starts_with('%')))
}

/// 標準出力へ、ためずに書く (ためると、書けなかったものが、あとで別のところへ出る)
fn put(s: impl AsRef<[u8]>) -> bool {
    io::stdout().flush().ok();
    let out = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(1) });
    (&*out).write_all(s.as_ref()).is_ok()
}

fn flush() {
    io::stdout().flush().ok();
    io::stderr().flush().ok();
}

fn exit_shell(st: i32) -> ! {
    // EXIT の trap (trap を置いたシェルのプロセスだけ)
    trap::run_exit();
    flush();
    std::process::exit(st)
}

/// エラーの文 ("(os error N)" を除く)
fn err_text(e: &io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

fn last_err() -> String {
    err_text(&io::Error::last_os_error())
}

/// 動かせるファイルか (PATH で探すとき。動かせないファイルは飛ばして先を探す。bash と同じ)
pub fn is_exec(p: &str) -> bool {
    std::fs::metadata(path(p)).is_ok_and(|m| m.is_file()) && unsafe { libc::access(cstr(p).as_ptr(), libc::X_OK) } == 0
}

fn cstr(s: &str) -> CString {
    CString::new(&*enc(&s.replace('\0', ""))).unwrap_or_default()
}

impl Shell {
    fn new(params: Vec<String>) -> Shell {
        // IFS は、環境から受けつがない (POSIX)。はじめから入れておく (OIFS=$IFS ... IFS=$OIFS で戻せるように)
        unset_env("IFS");
        unset_env("OPTIND");
        Shell {
            vars: HashMap::from([("IFS".into(), " \t\n".into()), ("OPTIND".into(), "1".into())]),
            funcs: HashMap::new(),
            params,
            status: 0,
            pid: {
                let pid = std::process::id() as i32;
                why::set_shell(pid);
                pid
            },
            errexit: false,
            allexport: false,
            nounset: false,
            xtrace: false,
            noexec: false,
            noglob: false,
            noclobber: false,
            errtrace: false,
            functrace: false,
            in_rc: false,
            not_run: false,
            flow: Flow::None,
            cond: 0,
            loops: 0,
            locals: vec![],
            optpos: 1,
            sourcing: 0,
            subst_status: None,
            procsubs: Vec::new(),
            text: String::new(),
            aliases: HashMap::new(),
            expanding: vec![],
            plugins: plugin::Plugins::default(),
            histfile: None,
            opts: Default::default(),
            arrays: HashMap::new(),
            assoc: HashMap::new(),
            int_vars: Default::default(),
            started: std::time::Instant::now(),
            readonly: Default::default(),
            funcstack: vec![],
            case_vars: HashMap::new(),
            namerefs: HashMap::new(),
            dirstack: vec![],
        }
        // zsh と bash の $OSTYPE (.zshrc の case $OSTYPE in linux*) で分けられるように)
        .with_var("OSTYPE", "linux-musl")
    }

    fn with_var(mut self, k: &str, v: &str) -> Shell {
        if self.get_var(k).is_none() {
            self.vars.insert(k.into(), v.into());
        }
        self
    }

    /// nameref をたどった先の名前 (nameref でなければそのまま)
    pub fn deref<'a>(&'a self, k: &'a str) -> &'a str {
        let mut k = k;
        for _ in 0..8 {
            match self.namerefs.get(k) {
                Some(t) => k = t.as_str(),
                None => break,
            }
        }
        k
    }

    /// path が $PATH とつながった配列か (zsh と同じ。sh の名前のとき、path という変数を自分で決めたときは、ただの変数)
    fn is_path(&self, k: &str) -> bool {
        k == "path" && shell_name() == "aish" && self.get_var(k).is_none() && !self.arrays.contains_key(k)
    }

    /// 配列 (なければ None)。path は $PATH を : で分けたもの
    pub fn cells(&self, k: &str) -> Option<Cells> {
        let k = self.deref(k);
        if self.is_path(k) {
            return Some(self.get_var("PATH").unwrap_or_default().split(':').filter(|x| !x.is_empty()).map(String::from).enumerate().collect());
        }
        self.arrays.get(k).cloned()
    }

    pub fn is_array(&self, k: &str) -> bool {
        let k = self.deref(k);
        self.is_path(k) || self.arrays.contains_key(k)
    }

    /// 配列の要素をみな、番号の順に
    pub fn array(&self, k: &str) -> Option<Vec<String>> {
        Some(self.cells(k)?.into_values().collect())
    }

    /// 配列の 1 つ (配列でない変数は、0 番だけの配列と同じ)
    pub fn element(&self, k: &str, n: i64) -> Option<String> {
        let k = self.deref(k);
        match self.arrays.get(k) {
            Some(a) => a.get(&cell(a, n)?).cloned(),
            None => match self.cells(k) {
                Some(a) => a.get(&cell(&a, n)?).cloned(),
                None => self.special(k).filter(|_| n == 0 || n == -1),
            },
        }
    }

    pub fn set_array(&mut self, k: &str, v: Vec<String>) {
        self.set_cells(k, v.into_iter().enumerate().collect());
    }

    fn set_cells(&mut self, k: &str, v: Cells) {
        let k = &self.deref(k).to_string();
        if self.is_path(k) {
            let p = v.into_values().collect::<Vec<_>>().join(":");
            return self.set_var("PATH", &p);
        }
        self.vars.remove(k);
        unset_env(k);
        self.assoc.remove(k);
        self.arrays.insert(k.to_string(), v);
    }

    /// (( 式 )) と for (( )) の式: $x などを広げてから計算する
    pub fn arith_expr(&mut self, e: &str) -> Result<i64, String> {
        let t = self.expand_math(&format!("\"{}\"", e.replace('"', "\\\"")))?;
        self.arith(&t)
    }

    /// a=(x y) と a+=(x): 要素が [k]=v の形なら、連想配列のキーか、配列の番号 (bash の a=([0]=x [3]=y))
    pub fn set_items(&mut self, name: &str, items: Vec<String>, add: bool) -> Result<(), String> {
        let name = &self.deref(name).to_string();
        if self.readonly.contains(name) {
            return Err(format!("{}: readonly variable", name));
        }
        let assoc = self.assoc.contains_key(name);
        let keyed = items.iter().any(|x| x.starts_with(parse::ARRAY));
        if !keyed && !assoc {
            let mut v = match self.cells(name) {
                Some(a) if add => a,
                None if add => self.get_var(name).into_iter().enumerate().collect(),
                _ => Cells::new(),
            };
            let n = next_cell(&v);
            v.extend(items.into_iter().enumerate().map(|(k, x)| (n + k, x)));
            self.set_cells(name, v);
            return Ok(());
        }
        match (add, assoc) {
            (false, true) => drop(self.assoc.insert(name.to_string(), vec![])),
            (false, false) => self.set_array(name, vec![]),
            _ => {}
        }
        // キーのないものは、配列なら前のものの次へ、連想配列なら (キー 値 キー 値) と読む
        let mut next = self.cells(name).map_or(0, |a| next_cell(&a));
        let mut it = items.into_iter();
        while let Some(x) = it.next() {
            let mut f = x.strip_prefix(parse::ARRAY).unwrap_or("").splitn(3, parse::ARRAY);
            let (k, plus, v) = match (f.next(), f.next(), f.next()) {
                (Some(k), Some(plus), Some(v)) if assoc => (k.to_string(), plus, v.to_string()),
                (Some(k), Some(plus), Some(v)) => (self.arith(k)?.to_string(), plus, v.to_string()),
                _ if assoc => (x.clone(), "", it.next().unwrap_or_default()),
                _ => (next.to_string(), "", x.clone()),
            };
            self.assign(&format!("{}[{}]{}", name, k, plus), &v)?;
            next = k.parse::<usize>().map_or(next, |k| k + 1);
        }
        Ok(())
    }

    /// 代入: NAME=v、NAME+=v (配列なら要素を足す、ほかは文字をつなぐ)、NAME[i]=v (配列の i 番。負は終わりから。
    /// 連想配列ならキー i)、NAME[i]+=v
    pub fn assign(&mut self, key: &str, v: &str) -> Result<(), String> {
        let key = match key.find(['[', '+']) {
            Some(i) => format!("{}{}", self.deref(&key[..i]), &key[i..]),
            None => self.deref(key).to_string(),
        };
        let key = key.as_str();
        let (key, add) = match key.strip_suffix('+') {
            Some(k) => (k, true),
            None => (key, false),
        };
        let base = key.split_once('[').map_or(key, |(n, _)| n);
        if self.readonly.contains(base) {
            return Err(format!("{}: readonly variable", base));
        }
        let cased;
        let v = match self.case_vars.get(base) {
            Some('l') => {
                cased = v.to_lowercase();
                cased.as_str()
            }
            Some(_) => {
                cased = v.to_uppercase();
                cased.as_str()
            }
            None => v,
        };
        let Some((name, sub)) = key.split_once('[').map(|(n, r)| (n, &r[..r.len() - 1])) else {
            if !add && let Some(a) = self.arrays.get_mut(key) {
                // 配列なら、はじめの要素だけを変える (bash と同じ)
                a.insert(0, v.to_string());
            } else if add {
                if let Some(mut a) = self.cells(key) {
                    // sh (bash) は、はじめの要素の字につなぐ。aish は、要素を足す (zsh と同じ)
                    if shell_name() == "sh" {
                        a.entry(0).or_default().push_str(v);
                    } else {
                        a.insert(next_cell(&a), v.to_string());
                    }
                    self.set_cells(key, a);
                } else {
                    let old = self.get_var(key).unwrap_or_default();
                    // declare -i なら足し算
                    let new = if self.int_vars.contains(key) { self.arith(&old).unwrap_or(0).wrapping_add(self.arith(v)?).to_string() } else { old + v };
                    self.set_var(key, &new);
                }
            } else if self.int_vars.contains(key) {
                let n = self.arith(v)?;
                self.set_var(key, &n.to_string());
            } else {
                self.set_var(key, v);
            }
            return Ok(());
        };
        if let Some(m) = self.assoc.get_mut(name) {
            match m.iter_mut().find(|(k, _)| k == sub) {
                Some(e) if add => e.1.push_str(v),
                Some(e) => e.1 = v.to_string(),
                None => m.push((sub.to_string(), v.to_string())),
            }
            return Ok(());
        }
        let n = self.arith(sub)?;
        // 配列なら、その場で (大きな配列を 1 つずつうめても、おそくならないように)
        let mut a = match self.arrays.remove(name) {
            Some(a) => a,
            None => self.cells(name).unwrap_or_else(|| self.get_var(name).into_iter().enumerate().collect()),
        };
        let k = cell(&a, n);
        match k {
            Some(k) if add => a.entry(k).or_default().push_str(v),
            Some(k) => drop(a.insert(k, v.to_string())),
            None => {}
        }
        self.set_cells(name, a);
        if k.is_none() {
            return Err(format!("{}[{}]: bad array subscript", name, sub));
        }
        Ok(())
    }

    /// $PIPESTATUS や $FUNCNAME (コマンドや関数のたびに変わるので、同じ名前の環境変数は見ない)
    fn own_array(&mut self, k: &str, v: impl Iterator<Item = String>) {
        let v = v.enumerate().collect();
        match self.arrays.get_mut(k) {
            Some(a) => *a = v,
            None => drop(self.arrays.insert(k.into(), v)),
        }
    }

    fn pipestatus(&mut self, st: &[i32]) {
        self.own_array("PIPESTATUS", st.iter().map(|s| s.to_string()));
    }

    /// $FUNCNAME: いまの関数、それを呼んだ関数…
    fn funcname(&mut self) {
        match self.funcstack.is_empty() {
            true => drop(self.arrays.remove("FUNCNAME")),
            false => {
                let v: Vec<String> = self.funcstack.iter().rev().cloned().collect();
                self.own_array("FUNCNAME", v.into_iter());
            }
        }
    }

    /// setopt / shopt -s でつけたか (nullglob: 当たらないワイルドカードを消す、dotglob: . で始まる名前にも当てる)
    pub fn opt(&self, name: &str) -> bool {
        self.opts.contains(name)
    }

    // ---- 変数 ----

    pub fn get_var(&self, k: &str) -> Option<String> {
        let k = self.deref(k);
        self.vars.get(k).cloned().or_else(|| env(k))
    }

    pub fn set_var(&mut self, k: &str, v: &str) {
        let k = &self.deref(k).to_string();
        self.arrays.remove(k);
        self.assoc.remove(k);
        if k == "OPTIND" {
            self.optpos = 1;
        }
        if env(k).is_some() || self.allexport {
            self.vars.remove(k);
            set_env(k, v);
        } else {
            self.vars.insert(k.to_string(), v.to_string());
        }
    }

    fn export(&mut self, k: &str, v: Option<String>) {
        let v = v.or_else(|| self.vars.get(k).cloned());
        self.vars.remove(k);
        if let Some(v) = v {
            set_env(k, &v);
        }
    }

    /// test の -v NAME (変数があるか): シェルを見ないとわからないので、先に -n 1 か -n "" にしておく
    fn test_v(&mut self, a: &mut [String]) {
        for i in 0..a.len().saturating_sub(1) {
            if a[i] != "-v" || (i > 0 && BINARY.contains(&a[i - 1].as_str())) {
                continue;
            }
            let n = a[i + 1].clone();
            let set = match n.split_once('[').and_then(|(b, r)| Some((b, r.strip_suffix(']')?))) {
                Some((b, k)) => match self.assoc.get(b) {
                    Some(m) => m.iter().any(|(x, _)| x == k),
                    None if matches!(k, "@" | "*") => self.cells(b).is_some_and(|a| !a.is_empty()),
                    None => self.arith(k).is_ok_and(|i| self.element(b, i).is_some()),
                },
                // 配列は 0 番があるか (bash と同じ)
                None => self.get_var(&n).is_some() || self.is_array(&n) && self.element(&n, 0).is_some() || self.assoc.get(&n).is_some_and(|m| m.iter().any(|(k, _)| k == "0")),
            };
            a[i] = "-n".into();
            a[i + 1] = if set { "1".into() } else { String::new() };
        }
    }

    fn unset(&mut self, k: &str) {
        // unset 'a[1]' (配列の 1 つ。ほかの番号はそのまま) と unset 'm[k]' (連想配列のキー)
        if let Some((n, r)) = k.split_once('[')
            && let Some(sub) = r.strip_suffix(']')
        {
            if let Some(m) = self.assoc.get_mut(n) {
                m.retain(|(x, _)| x != sub);
            } else if matches!(sub, "@" | "*") {
                self.arrays.remove(n);
            } else if let Ok(i) = self.arith(sub)
                && let Some(a) = self.arrays.get_mut(n)
                && let Some(i) = cell(a, i)
            {
                a.remove(&i);
            }
            return;
        }
        self.vars.remove(k);
        self.arrays.remove(k);
        self.assoc.remove(k);
        self.int_vars.remove(k);
        unset_env(k);
    }

    // ---- まちがい ----

    /// 展開のまちがい (決めていない変数、${X:?}、0 での割り算など): スクリプトは、関数の中でもそこで終わる (POSIX)。
    /// 人が打った行、run (mcp)、設定のファイルなら、それだけをやめる
    fn fatal(&mut self, st: i32) -> i32 {
        if !interactive() && !self.in_rc && !mcp::main_process() {
            exit_shell(st);
        }
        self.flow = Flow::Abort;
        self.status = st;
        st
    }

    /// 展開できなかったときに、わけを出して fatal
    fn bad_word(&mut self, e: &str) -> i32 {
        eprintln!("{}: {}", shell_name(), e);
        self.fatal(1)
    }

    /// (( )) と let の式のまちがい: ふつうは 1 になるだけ
    fn bad_expr(&mut self, e: &str) -> i32 {
        eprintln!("{}: {}", shell_name(), e);
        if e.ends_with("unbound variable") { self.fatal(1) } else { 1 }
    }

    // ---- 動かす ----

    /// ソースを 1 コマンドずつ読んで動かす (sh FILE、sh -c、. 、eval)
    fn run_source(&mut self, src: &str, name: &str) -> i32 {
        let mut p = Parser::new(src);
        // trap の中の $LINENO は、trap を起こしたところの行のまま (bash と同じ)
        if name == "trap" {
            p.no_lines();
        }
        loop {
            match p.complete_command() {
                Ok(Some(list)) => {
                    self.run_list(&list);
                    if self.flow != Flow::None {
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    let msg = match e {
                        Error::Incomplete => "syntax error: unexpected end of file".into(),
                        Error::Syntax(s) => s,
                    };
                    eprintln!("{}: {}", name, msg);
                    self.status = 2;
                    break;
                }
            }
        }
        self.status
    }

    /// 来たシグナルの trap を動かす ($? は変えない)
    fn run_traps(&mut self) {
        for cmd in trap::take_pending() {
            let st = self.status;
            self.run_source(&cmd, "trap");
            self.status = st;
        }
    }

    fn run_list(&mut self, list: &List) -> i32 {
        self.run_traps();
        for item in list {
            if self.flow != Flow::None || self.noexec || mcp::stopped() {
                break;
            }
            self.text = item.text.clone();
            if item.line > 0 {
                self.vars.insert("LINENO".into(), item.line.to_string());
            }
            if item.bg {
                let parts = if item.ao.rest.is_empty() && !item.ao.first.neg {
                    item.ao.first.cmds.iter().cloned().map(Part::Ast).collect()
                } else {
                    vec![Part::AndOr(item.ao.clone())]
                };
                let text = item.text.clone();
                self.status = self.spawn(parts, true, &text);
            } else {
                self.status = self.run_andor(&item.ao);
            }
            self.run_traps();
        }
        self.status
    }

    fn run_andor(&mut self, ao: &AndOr) -> i32 {
        let mut st = self.run_pipeline(&ao.first, ao.rest.is_empty());
        for (k, (and, p)) in ao.rest.iter().enumerate() {
            if self.flow != Flow::None || self.noexec || mcp::stopped() {
                break;
            }
            if (*and && st != 0) || (!*and && st == 0) {
                continue;
            }
            st = self.run_pipeline(p, k + 1 == ao.rest.len());
        }
        st
    }

    /// last: && || の最後 (set -e で見る)
    fn run_pipeline(&mut self, p: &Pipeline, last: bool) -> i32 {
        let subs = self.procsubs.len();
        let st = self.run_pipeline1(p, last);
        // この行で作った <(...) >(...): 口を閉じて (読む子は SIGPIPE、書く子は EOF で終わる)、待つ
        for (fd, pid) in self.procsubs.split_off(subs) {
            unsafe {
                libc::close(fd);
                let mut w = 0;
                while jobs::wait_child(pid, &mut w, 0) < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {}
            }
        }
        st
    }

    fn run_pipeline1(&mut self, p: &Pipeline, last: bool) -> i32 {
        if !last || p.neg {
            self.cond += 1;
        }
        let start = p.time.then(|| {
            jobs::take_maxrss();
            (std::time::Instant::now(), cpu_times())
        });
        // ERR は、コマンドの前から効いていたときに (関数の中で置いた trap は、その関数の終わりの番号では動かない。bash と同じ)
        let err = trap::on_err();
        let mut st = if p.cmds.len() == 1 {
            let st = self.run_cmd(&p.cmds[0]);
            self.pipestatus(&[st]);
            st
        } else {
            let text = self.text.clone();
            let st = self.spawn(p.cmds.iter().cloned().map(Part::Ast).collect(), false, &text);
            let ps = jobs::pipestatus();
            let ps = if ps.len() == p.cmds.len() { ps } else { vec![st] };
            self.pipestatus(&ps);
            st
        };
        if !last || p.neg {
            self.cond -= 1;
        }
        let not_run = std::mem::take(&mut self.not_run);
        if let Some((t0, (u0, s0))) = start {
            let (u1, s1) = cpu_times();
            // bash と同じ: time -p は POSIX の形、TIMEFORMAT があればその形 (空なら出さない)、なければ既定の形
            let fmt = if p.time_posix { Some(POSIX_TIMEFORMAT.to_string()) } else { self.get_var("TIMEFORMAT") };
            let fmt = fmt.unwrap_or_else(|| BASH_TIMEFORMAT.to_string());
            if !fmt.is_empty() {
                match time_text(&fmt, t0.elapsed().as_secs_f64(), u1 - u0, s1 - s0, jobs::take_maxrss()) {
                    Ok(t) => eprintln!("{}", t),
                    Err(c) => eprintln!("aish: TIMEFORMAT: `{}': invalid format character", c),
                }
            }
        }
        if p.neg {
            st = (st == 0) as i32;
        }
        self.status = st;
        // 複合コマンド (if、for、case、{ } など。サブシェルのほか) の終わりの番号では -e と ERR を見ない: 中のコマンドで
        // もう見ている (POSIX: -e を見ないところ (&& の前など) のしくじりが複合コマンドの番号になっても、-e は効かない。
        // dash と bash も同じ。前は for の中の `[ -e "$f" ] && ...` が空のディレクトリで 1 になり、for のあとで終わっていた:
        // aios-postgres の entrypoint が /docker-entrypoint-initdb.d が空のときに止まった)
        // (( 式 )) と [[ ]] はコマンドと同じ (bash: 0 や、ちがうときは -e で終わる)。つけかえられなくて動いていないものも
        let compound = !not_run && p.cmds.len() == 1 && matches!(&p.cmds[0], Cmd::Compound(c, _) if !matches!(**c, Compound::Subshell(_) | Compound::Arith(_) | Compound::Cond(_)));
        if st != 0 && last && !p.neg && !compound && self.cond == 0 && self.flow == Flow::None {
            if err {
                trap::take_err();
            }
        }
        if self.errexit && st != 0 && last && !p.neg && !compound && self.cond == 0 && self.flow == Flow::None {
            exit_shell(st);
        }
        st
    }

    fn run_cmd(&mut self, cmd: &Cmd) -> i32 {
        match cmd {
            Cmd::Func(name, body) => {
                self.funcs.insert(name.clone(), body.clone());
                0
            }
            Cmd::Compound(c, _) if matches!(**c, Compound::Subshell(_)) => {
                let text = self.text.clone();
                self.spawn(vec![Part::Ast(cmd.clone())], false, &text)
            }
            Cmd::Compound(c, redirs) => match self.expand_redirs(redirs) {
                Ok(r) => {
                    let mut ran = false;
                    let st = self.with_redirs(&r, |sh| {
                        ran = true;
                        sh.run_compound(c)
                    });
                    self.not_run = !ran;
                    st
                }
                Err(e) => self.bad_word(&e),
            },
            Cmd::Simple { assigns, words, redirs } => self.run_simple(assigns, words, redirs, false),
        }
    }

    /// 代入を入れる
    fn apply_assigns(&mut self, avals: &[(String, String)], arrays: &[(String, bool, Vec<String>)]) -> Result<(), String> {
        for (k, v) in avals {
            if let Err(e) = self.assign(k, v) {
                return Err(e);
            }
        }
        for (k, add, vals) in arrays {
            self.set_items(k, vals.clone(), *add)?;
        }
        Ok(())
    }

    /// a=(...) の要素 (parse::ARRAY のあと) を展開する
    fn expand_items(&mut self, items: &str) -> Result<Vec<String>, String> {
        let mut vals = vec![];
        for x in items.split(parse::SEP).filter(|x| !x.is_empty()) {
            // [k]=v の形 (書いてあるものだけ。広げてそうなったものは、ただの字): 印つきにして set_items へ
            let whole = format!("_{}", x);
            match parse::split_assign(&whole).filter(|(k, _)| k.len() > 1) {
                Some((k, v)) => {
                    let (k, add) = k.strip_suffix('+').map_or((k, ""), |k| (k, "+"));
                    let key = self.expand_one(&k[2..k.len() - 1])?;
                    let v = self.expand(v, Mode::Assign)?.pop().unwrap_or_default();
                    vals.push(format!("{}{}{}{}{}{}", parse::ARRAY, key, parse::ARRAY, add, parse::ARRAY, v));
                }
                None => vals.extend(self.expand(x, Mode::Fields)?),
            }
        }
        Ok(vals)
    }

    /// 単純なコマンドの語、代入、つけかえを展開する
    fn prepare(&mut self, assigns: &[(String, String)], words: &[String], redirs: &[Redir]) -> Result<Ready, String> {
        self.subst_status = None;
        let words = self.expand_alias(words);
        let mut args = vec![];
        // export X=$v のような引数は、代入と同じく、分けず、ワイルドカードも広げない (bash と POSIX)
        let k = usize::from(words.first().is_some_and(|w| matches!(w.as_str(), "command" | "builtin")));
        let decl = words.get(k).is_some_and(|w| matches!(w.as_str(), "export" | "readonly" | "local" | "declare" | "typeset"));
        for w in &words {
            match parse::split_assign(w) {
                Some((k, v)) if decl => match v.strip_prefix(parse::ARRAY) {
                    // 要素ごとに広げて、1 つずつ SEP で終わらせる (空の要素も残る)
                    Some(items) => {
                        let mut x = format!("{}={}", k, parse::ARRAY);
                        for i in self.expand_items(items)? {
                            x.push_str(&i);
                            x.push(parse::SEP);
                        }
                        args.push(x);
                    }
                    None => {
                        let v = self.expand(v, Mode::Assign)?.pop().unwrap_or_default();
                        args.push(format!("{}={}", k, v));
                    }
                },
                // make PREFIX=~/x: 代入の形の引数の ~ も (bash と同じ)
                Some((k, v)) if v.starts_with('~') => {
                    let n = v.find('/').unwrap_or(v.len());
                    let home = quote(&self.expand_one(&v[..n])?);
                    args.extend(self.expand(&format!("{}={}{}", k, home, &v[n..]), Mode::Fields)?);
                }
                _ => args.extend(self.expand(w, Mode::Fields)?),
            }
        }
        let mut avals = vec![];
        let mut arrays = vec![];
        // 代入だけのとき (IFS=, a=($x)) は、前から 1 つずつ展開して入れる (前の代入が後ろの展開に効く。bash と同じ)
        let direct = words.is_empty() && assigns.len() > 1;
        // a=1 b=$a cmd でも、前のものが見える。展開が終わったら、もとに戻す
        let mut hidden = vec![];
        let mut bad = None;
        for (k, w) in assigns {
            if direct && (!avals.is_empty() || !arrays.is_empty()) {
                self.apply_assigns(&std::mem::take(&mut avals), &std::mem::take(&mut arrays))?;
            } else if let Some((k, v)) = self.for_env(avals.last().map_or(&[], std::slice::from_ref)).pop()
                && !self.readonly.contains(&k)
            {
                hidden.push(self.hide(&k));
                self.set_var(&k, &v);
            }
            if let Some(items) = w.strip_prefix(parse::ARRAY) {
                let vals = self.expand_items(items)?;
                let (name, add) = match k.strip_suffix('+') {
                    Some(n) => (n.to_string(), true),
                    None => (k.clone(), false),
                };
                arrays.push((name, add, vals));
                continue;
            }
            // NAME[i]=v の i を展開する (連想配列のキーにも、配列の番号の式にも)
            let k = match k.split_once('[') {
                Some((n, r)) => {
                    let (r, plus) = match r.strip_suffix('+') {
                        Some(r) => (r, "+"),
                        None => (r, ""),
                    };
                    format!("{}[{}]{}", n, self.expand_one(&r[..r.len() - 1])?, plus)
                }
                None => k.clone(),
            };
            match self.expand(w, Mode::Assign) {
                Ok(mut v) => avals.push((k, v.pop().unwrap_or_default())),
                Err(e) => {
                    bad = Some(e);
                    break;
                }
            }
        }
        for h in hidden.into_iter().rev() {
            self.unhide(h);
        }
        if let Some(e) = bad {
            return Err(e);
        }
        let redirs = self.expand_redirs(redirs)?;
        if self.xtrace {
            let a: Vec<String> = avals.iter().map(|(k, v)| format!("{}={}", k, v)).chain(args.iter().cloned()).collect();
            eprintln!("+ {}", a.join(" "));
        }
        Ok(Ready { args, assigns: avals, arrays, redirs })
    }

    /// 行の編集に渡す、補完などのための様子
    fn edit_ctx(&self) -> edit::Ctx {
        let home = self.get_var("HOME").unwrap_or_default();
        let mut cmds: Vec<String> = BUILTINS.iter().map(|s| s.to_string()).collect();
        cmds.extend(self.aliases.keys().cloned());
        cmds.extend(self.funcs.keys().cloned());
        let mut vars: Vec<String> = self.vars.keys().cloned().collect();
        vars.extend(envs().into_iter().map(|(k, _)| k));
        edit::Ctx { cmds, vars, path: self.get_var("PATH").unwrap_or_default(), home, pwd: cwd() }
    }

    /// 最初の語が alias なら置きかえる (引用していない語だけ)。
    /// 値が 1 つの単純なコマンドなら語を並べかえ、ほか (| ; && など) なら eval にまかせる
    fn expand_alias(&mut self, words: &[String]) -> Vec<String> {
        let Some(first) = words.first() else { return vec![] };
        let Some(value) = self.aliases.get(first).cloned().filter(|_| !self.expanding.contains(first)) else {
            return words.to_vec();
        };
        if let Ok(list) = Parser::new(&format!("{}\n", value)).program()
            && let [item] = list.as_slice()
            && item.ao.rest.is_empty()
            && !item.bg
            && !item.ao.first.neg
            && let [Cmd::Simple { assigns, words: aw, redirs }] = item.ao.first.cmds.as_slice()
            && assigns.is_empty()
            && redirs.is_empty()
            && !aw.is_empty()
        {
            // 置きかえた先の最初の語も alias かもしれない (自分自身はのぞく)
            self.expanding.push(first.clone());
            let mut out = self.expand_alias(aw);
            self.expanding.pop();
            out.extend(words[1..].iter().cloned());
            return out;
        }
        let mut src = value;
        for w in &words[1..] {
            src.push(' ');
            src.push_str(w);
        }
        vec!["eval".into(), quote(&src)]
    }

    /// child: fork した子の中 (外のコマンドは、もう fork せずに exec する)
    fn run_simple(&mut self, assigns: &[(String, String)], words: &[String], redirs: &[Redir], child: bool) -> i32 {
        let mut r = match self.prepare(assigns, words, redirs) {
            Ok(r) => r,
            Err(e) => return self.bad_word(&e),
        };
        if !r.args.is_empty() {
            // readonly のものは変えずに、コマンドは動かす (bash と同じ)
            r.assigns.retain(|(k, _)| {
                let ro = self.readonly.contains(k.strip_suffix('+').unwrap_or(k));
                if ro {
                    eprintln!("{}: {}: readonly variable", shell_name(), k);
                }
                !ro
            });
        } else {
            for (k, v) in &r.assigns {
                if let Err(e) = self.assign(k, v) {
                    // readonly への代入: スクリプトはそこで止まる (bash と POSIX)
                    if e.ends_with("readonly variable") {
                        return self.bad_word(&e);
                    }
                    eprintln!("{}: {}", shell_name(), e);
                    return 1;
                }
            }
            for (k, add, vals) in &r.arrays {
                if let Err(e) = self.set_items(k, vals.clone(), *add) {
                    if e.ends_with("readonly variable") {
                        return self.bad_word(&e);
                    }
                    eprintln!("{}: {}", shell_name(), e);
                    return 1;
                }
            }
            let st = self.with_redirs(&r.redirs, |_| 0);
            return if st != 0 { st } else { self.subst_status.unwrap_or(0) };
        }
        if let Some(body) = self.funcs.get(&r.args[0]).cloned() {
            let args = r.args.clone();
            return self.with_temp_vars(&r.assigns, |sh| sh.with_redirs(&r.redirs, |sh| sh.call(&body, &args)));
        }
        if is_builtin(&r.args) {
            // exec だけならつけかえはそのまま残す
            if r.args[0] == "exec" && r.args.len() == 1 {
                flush();
                for (fd, t) in &r.redirs {
                    if !apply_redir(*fd, t) {
                        return 1;
                    }
                }
                return 0;
            }
            let args = r.args.clone();
            return self.with_temp_vars(&r.assigns, |sh| sh.with_redirs(&r.redirs, |sh| sh.builtin(&args)));
        }
        if child {
            return self.exec_ready(r);
        }
        // コマンドが見つからない: not_found のプラグインにまかせる (答えに status があれば、それが結果)
        if self.plugins.wants("not_found") && self.find(&r.args[0]).is_none() {
            // env: いまの環境 (export したものと、このコマンドの前の VAR=x)。プラグインは起こされたときの環境しか
            // 知らないので、あとで変えた PATH などもここで渡す
            let mut env: serde_json::Map<String, serde_json::Value> = envs().into_iter().map(|(k, v)| (k, serde_json::Value::String(v))).collect();
            for (k, v) in &r.assigns {
                env.insert(k.clone(), serde_json::Value::String(v.clone()));
            }
            let ev = serde_json::json!({
                "args": r.args,
                "line": self.text,
                "pwd": cwd(),
                "status": self.status,
                "env": env,
            });
            if let Some(st) = self.plugins.ask("not_found", ev).and_then(|v| v["status"].as_i64()) {
                return st as i32;
            }
        }
        let text = self.text.clone();
        self.spawn(vec![Part::Ready(r)], false, &text)
    }

    fn run_compound(&mut self, c: &Compound) -> i32 {
        match c {
            Compound::Brace(l) | Compound::Subshell(l) => self.run_list(l),
            Compound::If(arms, els) => {
                for (cond, body) in arms {
                    self.cond += 1;
                    let st = self.run_list(cond);
                    self.cond -= 1;
                    if self.flow != Flow::None {
                        return st;
                    }
                    if st == 0 {
                        return self.run_list(body);
                    }
                }
                match els {
                    Some(e) => self.run_list(e),
                    None => 0,
                }
            }
            Compound::While(cond, body, until) => {
                let mut last = 0;
                self.loops += 1;
                loop {
                    self.cond += 1;
                    let st = self.run_list(cond);
                    self.cond -= 1;
                    if mcp::stopped() {
                        break;
                    }
                    if self.flow != Flow::None || (st == 0) == *until {
                        if self.loop_flow() {
                            continue;
                        }
                        // 条件の中の return と exit の番号
                        if self.flow != Flow::None {
                            last = st;
                        }
                        break;
                    }
                    last = self.run_list(body);
                    if self.flow != Flow::None && !self.loop_flow() {
                        break;
                    }
                }
                self.loops -= 1;
                self.status = last;
                last
            }
            Compound::Arith(e) => {
                let st = match self.arith_expr(e) {
                    Ok(v) => (v == 0) as i32,
                    Err(err) => self.bad_expr(&err),
                };
                self.status = st;
                st
            }
            Compound::Cond(w) => {
                let st = self.cond_cmd(w);
                self.status = st;
                st
            }
            Compound::ArithFor(init, cond, step, body) => {
                if !init.is_empty()
                    && let Err(e) = self.arith_expr(init)
                {
                    return self.bad_expr(&e);
                }
                let mut last = 0;
                self.loops += 1;
                loop {
                    if mcp::stopped() {
                        break;
                    }
                    match if cond.is_empty() { Ok(1) } else { self.arith_expr(cond) } {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(e) => {
                            last = self.bad_expr(&e);
                            break;
                        }
                    }
                    last = self.run_list(body);
                    if self.flow != Flow::None && !self.loop_flow() {
                        break;
                    }
                    if !step.is_empty()
                        && let Err(e) = self.arith_expr(step)
                    {
                        last = self.bad_expr(&e);
                        break;
                    }
                }
                self.loops -= 1;
                self.status = last;
                last
            }
            Compound::For(name, items, body) => {
                let vals = match items {
                    None => self.params.get(1..).unwrap_or(&[]).to_vec(),
                    Some(ws) => {
                        let mut v = vec![];
                        for w in ws {
                            match self.expand(w, Mode::Fields) {
                                Ok(x) => v.extend(x),
                                Err(e) => return self.bad_word(&e),
                            }
                        }
                        v
                    }
                };
                let mut last = 0;
                self.loops += 1;
                for v in vals {
                    self.set_var(name, &v);
                    last = self.run_list(body);
                    if self.flow != Flow::None && !self.loop_flow() {
                        break;
                    }
                }
                self.loops -= 1;
                self.status = last;
                last
            }
            Compound::Select(name, items, body) => {
                let vals = match items {
                    None => self.params.get(1..).unwrap_or(&[]).to_vec(),
                    Some(ws) => {
                        let mut v = vec![];
                        for w in ws {
                            match self.expand(w, Mode::Fields) {
                                Ok(x) => v.extend(x),
                                Err(e) => return self.bad_word(&e),
                            }
                        }
                        v
                    }
                };
                let menu = |vals: &[String]| {
                    for (k, v) in vals.iter().enumerate() {
                        eprintln!("{}) {}", k + 1, v);
                    }
                };
                let mut last;
                let mut show = true;
                self.loops += 1;
                loop {
                    if show {
                        menu(&vals);
                    }
                    eprint!("{}", self.get_var("PS3").unwrap_or_else(|| "#? ".into()));
                    flush();
                    // 1 行 (1 バイトずつ読む。あとのコマンドの分を読みすぎない)
                    let mut line = vec![];
                    let mut got = false;
                    let mut b = [0u8; 1];
                    while unsafe { libc::read(0, b.as_mut_ptr() as *mut libc::c_void, 1) } == 1 {
                        got = true;
                        if b[0] == b'\n' {
                            break;
                        }
                        line.push(b[0]);
                    }
                    if !got {
                        // 終わり (EOF) は 1。改行は標準出力に (bash と同じ)
                        println!();
                        last = 1;
                        break;
                    }
                    let reply = dec(&line).trim().to_string();
                    // 空なら、メニューをもう一度
                    show = reply.is_empty();
                    if show {
                        continue;
                    }
                    let pick = reply.parse::<usize>().ok().filter(|&n| n >= 1 && n <= vals.len()).map(|n| vals[n - 1].clone());
                    self.set_var("REPLY", &reply);
                    self.set_var(name, &pick.unwrap_or_default());
                    last = self.run_list(body);
                    if self.flow != Flow::None && !self.loop_flow() {
                        break;
                    }
                }
                self.loops -= 1;
                self.status = last;
                last
            }
            Compound::Case(w, arms) => {
                let s: Vec<char> = match self.expand_one(w) {
                    Ok(s) => s.chars().collect(),
                    Err(e) => return self.bad_word(&e),
                };
                let (mut st, mut fall) = (0, false);
                for (pats, body, after) in arms {
                    let mut hit = fall;
                    for p in pats {
                        if hit {
                            break;
                        }
                        let pat: Vec<char> = match self.expand(p, Mode::Pattern) {
                            Ok(mut v) => v.pop().unwrap_or_default().chars().collect(),
                            Err(e) => return self.bad_word(&e),
                        };
                        hit = glob::glob_match(&pat, &s);
                    }
                    if hit {
                        // 中が空なら 0 ($? はそのまま見える)
                        st = if body.is_empty() { 0 } else { self.run_list(body) };
                        if *after == After::Stop || self.flow != Flow::None {
                            return st;
                        }
                        fall = *after == After::Fall;
                    }
                }
                st
            }
        }
    }

    /// ループの中で break / continue を受けとる。続けるなら true
    fn loop_flow(&mut self) -> bool {
        match self.flow {
            Flow::Break(n) => {
                self.flow = if n > 1 { Flow::Break(n - 1) } else { Flow::None };
                false
            }
            Flow::Continue(n) if n > 1 => {
                self.flow = Flow::Continue(n - 1);
                false
            }
            Flow::Continue(_) => {
                self.flow = Flow::None;
                true
            }
            _ => false,
        }
    }

    fn call(&mut self, body: &Rc<Compound>, args: &[String]) -> i32 {
        let mut ps = vec![self.params[0].clone()];
        ps.extend_from_slice(&args[1..]);
        let saved = std::mem::replace(&mut self.params, ps);
        let saved_loops = std::mem::replace(&mut self.loops, 0);
        self.locals.push(vec![]);
        self.funcstack.push(args[0].clone());
        self.funcname();
        let mut st = match **body {
            // f() ( ... ): 呼ぶたびにサブシェルで
            Compound::Subshell(_) => {
                let text = self.text.clone();
                self.spawn(vec![Part::Ast(Cmd::Compound(body.clone(), vec![]))], false, &text)
            }
            _ => self.run_compound(body),
        };
        if self.flow == Flow::Return {
            self.flow = Flow::None;
            st = self.status;
        }
        trap::run_return();
        self.funcstack.pop();
        trap::returned(self.funcstack.len());
        self.funcname();
        for h in self.locals.pop().unwrap_or_default().into_iter().rev() {
            self.unhide(h);
        }
        self.loops = saved_loops;
        self.params = saved;
        self.status = st;
        st
    }

    /// local で隠す前の変数の、ぜんぶの様子
    fn hide(&self, k: &str) -> Hidden {
        Hidden {
            name: k.to_string(),
            val: self.vars.get(k).cloned().or_else(|| env(k)),
            exported: env(k).is_some(),
            array: self.arrays.get(k).cloned(),
            assoc: self.assoc.get(k).cloned(),
            int: self.int_vars.contains(k),
            case: self.case_vars.get(k).copied(),
            nameref: self.namerefs.get(k).cloned(),
            readonly: self.readonly.contains(k),
        }
    }

    /// この名前を、なにもない変数に
    fn clear(&mut self, k: &str) {
        if k == "OPTIND" {
            self.optpos = 1;
        }
        self.namerefs.remove(k);
        self.case_vars.remove(k);
        self.readonly.remove(k);
        self.unset(k);
    }

    fn unhide(&mut self, h: Hidden) {
        let k = h.name;
        self.clear(&k);
        match h.val {
            Some(v) if h.exported => set_env(&k, &v),
            Some(v) => drop(self.vars.insert(k.clone(), v)),
            None => {}
        }
        if let Some(a) = h.array {
            self.arrays.insert(k.clone(), a);
        }
        if let Some(a) = h.assoc {
            self.assoc.insert(k.clone(), a);
        }
        if h.int {
            self.int_vars.insert(k.clone());
        }
        if let Some(c) = h.case {
            self.case_vars.insert(k.clone(), c);
        }
        if let Some(n) = h.nameref {
            self.namerefs.insert(k.clone(), n);
        }
        if h.readonly {
            self.readonly.insert(k);
        }
    }

    /// VAR=x cmd の代入を、環境に入れる形に: VAR+=y は足したあとの値、VAR[i]=y は環境に入れられないので、なし
    fn for_env(&self, assigns: &[(String, String)]) -> Vec<(String, String)> {
        assigns
            .iter()
            .filter_map(|(k, v)| match k.strip_suffix('+') {
                Some(n) => Some((n.to_string(), self.get_var(n).unwrap_or_default() + v)),
                None => Some((k.clone(), v.clone())),
            })
            .filter(|(k, _)| parse::valid_name(k))
            .collect()
    }

    /// VAR=x cmd (関数か組み込み): cmd の間だけ変数を変える。その中で動かすもの (exec も) の環境にも
    fn with_temp_vars(&mut self, assigns: &[(String, String)], f: impl FnOnce(&mut Shell) -> i32) -> i32 {
        let assigns = self.for_env(assigns);
        let saved: Vec<Hidden> = assigns.iter().map(|(k, _)| self.hide(k)).collect();
        for (k, v) in &assigns {
            self.set_var(k, v);
            self.export(k, None);
        }
        let st = f(self);
        for h in saved.into_iter().rev() {
            self.unhide(h);
        }
        st
    }

    // ---- つけかえ ----

    fn expand_redirs(&mut self, redirs: &[Redir]) -> Result<Vec<(i32, RT)>, String> {
        let mut out = vec![];
        // > の開きかた: set -C なら、ないファイルだけを作る (apply_redir が、ふつうのファイルでないものは開きなおす)
        let new = libc::O_WRONLY | libc::O_CREAT | if self.noclobber { libc::O_EXCL } else { libc::O_TRUNC };
        for r in redirs {
            let t = match &r.kind {
                RKind::File(w, flags) => RT::File(self.expand_one(w)?, *flags),
                RKind::Out(w) => RT::File(self.expand_one(w)?, new),
                RKind::Dup(w) => {
                    let n = self.expand_one(w)?;
                    match n.parse() {
                        Ok(n) => RT::Dup(n),
                        Err(_) if n == "-" => RT::Close,
                        // >&3-: 3 を写して、3 は閉じる
                        Err(_) if n.strip_suffix('-').is_some_and(|x| x.parse::<i32>().is_ok()) => {
                            let from = n[..n.len() - 1].parse().unwrap_or(-1);
                            out.push((r.fd, RT::Dup(from)));
                            out.push((from, RT::Close));
                            continue;
                        }
                        // >&FILE: 標準出力も標準エラーも (&>FILE と同じ)
                        Err(_) if r.fd == 1 && !n.is_empty() => {
                            out.push((1, RT::File(n, new)));
                            out.push((2, RT::Dup(1)));
                            continue;
                        }
                        Err(_) => RT::Bad(if n.is_empty() { w.clone() } else { n }),
                    }
                }
                RKind::Here(body, expand) => {
                    let b = body.borrow().clone();
                    RT::Here(if *expand { self.expand_heredoc(&b)? } else { b })
                }
                RKind::HereStr(w) => RT::Here(self.expand_one(w)? + "\n"),
            };
            out.push((r.fd, t));
        }
        Ok(out)
    }

    /// つけかえて f を動かし、もとに戻す (組み込みや { } で)
    fn with_redirs(&mut self, r: &[(i32, RT)], f: impl FnOnce(&mut Shell) -> i32) -> i32 {
        if r.is_empty() {
            return f(self);
        }
        flush();
        let mut saved = vec![];
        let mut ok = true;
        for (fd, t) in r {
            if !saved.iter().any(|(s, _)| s == fd) {
                let s = unsafe { libc::fcntl(*fd, libc::F_DUPFD_CLOEXEC, 10) };
                saved.push((*fd, s));
            }
            if !apply_redir(*fd, t) {
                ok = false;
                break;
            }
        }
        let st = if ok { f(self) } else { 1 };
        flush();
        for (fd, s) in saved.into_iter().rev() {
            unsafe {
                if s >= 0 {
                    libc::dup2(s, fd);
                    libc::close(s);
                } else {
                    libc::close(fd);
                }
            }
        }
        st
    }

    // ---- 子のプロセス ----

    fn spawn(&mut self, parts: Vec<Part>, bg: bool, text: &str) -> i32 {
        let n = parts.len();
        let job_ctl = interactive();
        let mut pgid = 0;
        let mut pids = vec![];
        let mut prev_read = -1;
        for (i, part) in parts.into_iter().enumerate() {
            let mut fds = [-1, -1];
            if i + 1 < n && unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
                eprintln!("{}: pipe: {}", shell_name(), last_err());
                break;
            }
            flush();
            let pid = unsafe { libc::fork() };
            if pid == 0 {
                unsafe {
                    trap::in_child(self.errtrace);
                    if job_ctl {
                        // パイプラインごとに 1 つのプロセスグループ。前で動くならそれを端末の前に
                        libc::setpgid(0, pgid);
                        if !bg {
                            libc::tcsetpgrp(0, libc::getpgrp());
                        }
                    } else if bg && prev_read < 0 {
                        // ジョブ制御のないうしろのジョブは端末を読まない
                        apply_redir(0, &RT::File("/dev/null".into(), libc::O_RDONLY));
                    }
                    // (前のもののための Ctrl-C と Ctrl-\\ でも、終わらない。POSIX)
                    let alone = bg && !job_ctl;
                    // Rust は SIGPIPE を、シェルは SIGINT/SIGQUIT (と止めるシグナル) を無視するが、
                    // 子には既定の動作で渡す
                    for sig in [libc::SIGPIPE, libc::SIGINT, libc::SIGQUIT, libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU] {
                        if alone && matches!(sig, libc::SIGINT | libc::SIGQUIT) {
                            libc::signal(sig, libc::SIG_IGN);
                        } else if !trap::ignored(sig) {
                            libc::signal(sig, libc::SIG_DFL);
                        }
                    }
                    if prev_read >= 0 {
                        libc::dup2(prev_read, 0);
                        libc::close(prev_read);
                    }
                    if fds[1] >= 0 {
                        libc::dup2(fds[1], 1);
                        libc::close(fds[1]);
                        libc::close(fds[0]);
                    }
                    jobs::INTERACTIVE = false;
                }
                jobs().clear();
                let st = self.in_child(part);
                exit_shell(st);
            }
            if prev_read >= 0 {
                unsafe { libc::close(prev_read) };
            }
            if fds[1] >= 0 {
                unsafe { libc::close(fds[1]) };
            }
            prev_read = fds[0];
            if pid > 0 {
                if job_ctl {
                    if pgid == 0 {
                        pgid = pid;
                    }
                    // 子と同じことを親でもする (どちらが先に動いても揃うように)
                    unsafe { libc::setpgid(pid, pgid) };
                }
                pids.push(pid);
            } else {
                eprintln!("{}: fork: {}", shell_name(), last_err());
            }
        }
        jobs::add_job(pgid, pids, text, bg)
    }

    /// 子の中で動かす。外のコマンドなら exec して戻らない
    fn in_child(&mut self, part: Part) -> i32 {
        match part {
            Part::Ready(r) => self.exec_ready(r),
            Part::AndOr(ao) => self.run_andor(&ao),
            Part::Ast(Cmd::Compound(c, redirs)) => match self.expand_redirs(&redirs) {
                Ok(r) => {
                    for (fd, t) in &r {
                        if !apply_redir(*fd, t) {
                            return 1;
                        }
                    }
                    self.run_compound(&c)
                }
                Err(e) => self.bad_word(&e),
            },
            Part::Ast(Cmd::Simple { assigns, words, redirs }) => self.run_simple(&assigns, &words, &redirs, true),
            Part::Ast(cmd) => self.run_cmd(&cmd),
        }
    }

    fn find(&self, cmd: &str) -> Option<String> {
        if cmd.contains('/') {
            return Some(cmd.to_string());
        }
        let path = self.get_var("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
        path.split(':')
            .map(|d| format!("{}/{}", if d.is_empty() { "." } else { d }, cmd))
            .find(|p| is_exec(p))
    }

    fn exec_ready(&mut self, r: Ready) -> i32 {
        for (fd, t) in &r.redirs {
            if !apply_redir(*fd, t) {
                return 1;
            }
        }
        for (k, v) in self.for_env(&r.assigns) {
            set_env(&k, &v);
        }
        self.exec_args(&r.args)
    }

    /// コマンドに入れかわる。できなければ番号を返す: ないなら 127、動かせないなら 126 (POSIX)
    fn exec_args(&mut self, args: &[String]) -> i32 {
        let Some(prog) = self.find(&args[0]) else {
            eprintln!("{}: {}: command not found", shell_name(), args[0]);
            return 127;
        };
        let e = self.execve(&prog, args);
        match e.raw_os_error() {
            // #! のないスクリプト
            Some(libc::ENOEXEC) => return self.script(&prog, args),
            Some(libc::EACCES) if path(&prog).is_dir() => eprintln!("{}: {}: Is a directory", shell_name(), args[0]),
            _ => eprintln!("{}: {}: {}", shell_name(), args[0], err_text(&e)),
        }
        if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) { 127 } else { 126 }
    }

    /// 環境は export したもの。戻るのは、しくじったときだけ
    fn execve(&self, prog: &str, args: &[String]) -> io::Error {
        let prog = cstr(prog);
        let ptrs = |v: &[CString]| -> Vec<*const libc::c_char> { v.iter().map(|a| a.as_ptr()).chain([std::ptr::null()]).collect() };
        let args: Vec<CString> = args.iter().map(|a| cstr(a)).collect();
        let env: Vec<CString> = envs().into_iter().map(|(k, v)| cstr(&format!("{k}={v}"))).collect();
        let (argv, envp) = (ptrs(&args), ptrs(&env));
        flush();
        unsafe {
            if interactive() {
                // exec CMD: 対話するシェルが無視しているものを、もとに (子では spawn がしている)
                for sig in [libc::SIGQUIT, libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU] {
                    if !trap::ignored(sig) {
                        libc::signal(sig, libc::SIG_DFL);
                    }
                }
            }
            if !trap::ignored(libc::SIGPIPE) {
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            }
            libc::execve(prog.as_ptr(), argv.as_ptr(), envp.as_ptr());
        }
        io::Error::last_os_error()
    }

    /// #! のないスクリプト (execve が ENOEXEC): 新しいシェルとして読む (POSIX)。変数は export したものだけ
    fn script(&mut self, prog: &str, args: &[String]) -> i32 {
        let b = match std::fs::read(path(prog)) {
            Ok(b) if !b.iter().take_while(|&&c| c != b'\n').any(|&c| c == 0) => b,
            r => {
                let why = r.map_or_else(|e| err_text(&e), |_| "cannot execute binary file".into());
                eprintln!("{}: {}: {}", shell_name(), args[0], why);
                return 126;
            }
        };
        let mut ps = args.to_vec();
        ps[0] = prog.to_string();
        trap::forget();
        unsafe {
            jobs::INTERACTIVE = false;
            jobs::PIPEFAIL = false;
        }
        let mut sh = Shell::new(ps);
        trap::set_shell(&mut sh);
        let st = sh.run_source(&dec(&b), prog);
        exit_shell(st)
    }

    /// <(...) (write なら >(...)): 子で動かし、その出力 (入力) とつないだパイプの口の名前 /dev/fd/N
    pub fn proc_subst(&mut self, src: &str, write: bool) -> String {
        let list = match Parser::new(src).program() {
            Ok(l) => l,
            Err(e) => {
                eprintln!("{}: <(...): {}", shell_name(), match e {
                    Error::Incomplete => "syntax error: unexpected end of file".into(),
                    Error::Syntax(s) => s,
                });
                return String::new();
            }
        };
        let mut fds = [-1, -1];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
            return String::new();
        }
        // 親が持つ口と、子が使う口
        let (mine, theirs, to) = if write { (fds[1], fds[0], 0) } else { (fds[0], fds[1], 1) };
        flush();
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            trap::in_child(self.errtrace);
            unsafe {
                libc::close(mine);
                libc::dup2(theirs, to);
                libc::close(theirs);
                for sig in [libc::SIGINT, libc::SIGQUIT, libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU] {
                    if !trap::ignored(sig) {
                        libc::signal(sig, libc::SIG_DFL);
                    }
                }
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                jobs::INTERACTIVE = false;
            }
            jobs().clear();
            let st = self.run_list(&list);
            exit_shell(st);
        }
        unsafe { libc::close(theirs) };
        if pid < 0 {
            unsafe { libc::close(mine) };
            return String::new();
        }
        // 小さい番号のままだと exec 3< <(...) の 3 とぶつかる (行の終わりに閉じてしまう)。bash と同じく 60 から上へ
        let high = unsafe { libc::fcntl(mine, libc::F_DUPFD, 60) };
        let mine = if high >= 0 {
            unsafe { libc::close(mine) };
            high
        } else {
            mine
        };
        self.procsubs.push((mine, pid));
        format!("/dev/fd/{}", mine)
    }

    /// $( ): 子で動かして、出力の最後の改行を除いたもの
    pub fn command_subst(&mut self, src: &str) -> String {
        let list = match Parser::new(src).program() {
            Ok(l) => l,
            Err(e) => {
                eprintln!("{}: $(...): {}", shell_name(), match e {
                    Error::Incomplete => "syntax error: unexpected end of file".into(),
                    Error::Syntax(s) => s,
                });
                self.subst_status = Some(2);
                return String::new();
            }
        };
        let mut fds = [-1, -1];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
            return String::new();
        }
        flush();
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            trap::in_child(self.errtrace);
            unsafe {
                libc::close(fds[0]);
                libc::dup2(fds[1], 1);
                libc::close(fds[1]);
                for sig in [libc::SIGINT, libc::SIGQUIT, libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU] {
                    if !trap::ignored(sig) {
                        libc::signal(sig, libc::SIG_DFL);
                    }
                }
                jobs::INTERACTIVE = false;
            }
            jobs().clear();
            let st = self.run_list(&list);
            exit_shell(st);
        }
        unsafe { libc::close(fds[1]) };
        let mut out = vec![];
        let mut buf = [0u8; 4096];
        loop {
            let n = unsafe { libc::read(fds[0], buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n > 0 {
                out.extend_from_slice(&buf[..n as usize]);
            } else if n == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                break;
            }
        }
        unsafe { libc::close(fds[0]) };
        if pid > 0 {
            let mut st = 0;
            while jobs::wait_child(pid, &mut st, 0) < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {}
            self.subst_status = Some(exit_code(st));
            jobs::reap();
        }
        let mut s = dec(&out);
        while s.ends_with('\n') {
            s.pop();
        }
        s
    }

    // ---- 組み込み ----

    fn builtin(&mut self, args: &[String]) -> i32 {
        if let Some(s) = jobs::job_builtin(args) {
            return s;
        }
        let a = &args[1..];
        let name = args[0].as_str();
        match name {
            ":" | "true" => 0,
            "false" => 1,
            "exit" => {
                let st = a.first().and_then(|s| s.parse().ok()).unwrap_or(self.status);
                // aish --mcp では、サーバーは終わらずにその run だけを終える
                if mcp::main_process() {
                    self.flow = Flow::Abort;
                    self.status = st & 0xff;
                    return st & 0xff;
                }
                exit_shell(st & 0xff)
            }
            "cd" => {
                // -L / -P (POSIX)。aish の cd はいつもリンクをたどったあとの場所 (カーネルの getcwd) なので、どちらも同じ
                let a: Vec<String> = {
                    let k = a.iter().take_while(|x| matches!(x.as_str(), "-L" | "-P" | "-LP" | "-PL")).count();
                    let k = if a.get(k).is_some_and(|x| x == "--") { k + 1 } else { k };
                    a[k..].to_vec()
                };
                let dir = match a.first().map(|s| s.as_str()) {
                    None => self.get_var("HOME").unwrap_or_else(|| "/".into()),
                    Some("-") => {
                        let d = self.get_var("OLDPWD").unwrap_or_default();
                        println!("{}", d);
                        d
                    }
                    Some(d) => d.to_string(),
                };
                let old = cwd();
                match std::env::set_current_dir(path(&dir)) {
                    Ok(()) => {
                        let new = cwd();
                        self.export("OLDPWD", Some(old.clone()));
                        self.export("PWD", Some(new.clone()));
                        if new != old {
                            self.plugins.tell("chpwd", serde_json::json!({ "pwd": new, "old": old }));
                            // zsh と同じく、chpwd という関数があれば動かす。ただし人と話している一番上のシェルだけ
                            // ($(cd d && pwd) やパイプの中の cd で ls が答えにまざらないように)
                            if interactive()
                                && let Some(body) = self.funcs.get("chpwd").cloned()
                            {
                                return self.call(&body, &["chpwd".to_string()]);
                            }
                        }
                        0
                    }
                    Err(e) => {
                        eprintln!("cd: {}: {}", dir, err_text(&e));
                        1
                    }
                }
            }
            "trap" => trap::builtin(a),
            // builtin NAME ARGS...: 関数を飛ばして組み込みを
            "builtin" => {
                let Some(x) = a.first() else { return 0 };
                if !is_builtin(a) {
                    eprintln!("builtin: {}: not a shell builtin", x);
                    return 1;
                }
                self.builtin(a)
            }
            // ulimit [-H|-S] [-a | -n -c -s -f -v -u -l -m -t [N|unlimited]]: 資源の上限 (既定は -f)
            "ulimit" => {
                const RES: &[(char, i32, &str, u64)] = &[
                    ('c', libc::RLIMIT_CORE as i32, "core file size (blocks)", 512),
                    ('d', libc::RLIMIT_DATA as i32, "data seg size (kbytes)", 1024),
                    ('f', libc::RLIMIT_FSIZE as i32, "file size (blocks)", 512),
                    ('l', libc::RLIMIT_MEMLOCK as i32, "max locked memory (kbytes)", 1024),
                    ('m', libc::RLIMIT_RSS as i32, "max memory size (kbytes)", 1024),
                    ('n', libc::RLIMIT_NOFILE as i32, "open files", 1),
                    ('s', libc::RLIMIT_STACK as i32, "stack size (kbytes)", 1024),
                    ('t', libc::RLIMIT_CPU as i32, "cpu time (seconds)", 1),
                    ('u', libc::RLIMIT_NPROC as i32, "max user processes", 1),
                    ('v', libc::RLIMIT_AS as i32, "virtual memory (kbytes)", 1024),
                ];
                let (mut hard, mut soft, mut all, mut which, mut val) = (false, false, false, vec![], None);
                for x in a {
                    if let Some(f) = x.strip_prefix('-').filter(|f| !f.is_empty()) {
                        for c in f.chars() {
                            match c {
                                'H' => hard = true,
                                'S' => soft = true,
                                'a' => all = true,
                                c => match RES.iter().find(|r| r.0 == c) {
                                    Some(r) => which.push(*r),
                                    None => {
                                        eprintln!("ulimit: -{}: invalid option", c);
                                        return 2;
                                    }
                                },
                            }
                        }
                    } else {
                        val = Some(x.clone());
                    }
                }
                if all {
                    which = RES.to_vec();
                } else if which.is_empty() {
                    which.push(RES[2]);
                }
                let get = |r: i32| {
                    let mut l: libc::rlimit = unsafe { std::mem::zeroed() };
                    unsafe { libc::getrlimit(r as _, &mut l) };
                    l
                };
                let show = |v: libc::rlim_t, unit: u64| if v == libc::RLIM_INFINITY { "unlimited".to_string() } else { (v / unit).to_string() };
                match val {
                    None => {
                        for (c, r, desc, unit) in &which {
                            let l = get(*r);
                            let v = show(if hard { l.rlim_max } else { l.rlim_cur }, *unit);
                            if which.len() > 1 { println!("{:<32}(-{}) {}", desc, c, v) } else { println!("{}", v) }
                        }
                        0
                    }
                    Some(v) => {
                        let (_, r, _, unit) = which[0];
                        let n = match v.as_str() {
                            "unlimited" => libc::RLIM_INFINITY,
                            "hard" => get(r).rlim_max,
                            "soft" => get(r).rlim_cur,
                            v => match v.parse::<u64>() {
                                Ok(n) => n.saturating_mul(unit) as libc::rlim_t,
                                Err(_) => {
                                    eprintln!("ulimit: {}: invalid number", v);
                                    return 1;
                                }
                            },
                        };
                        let mut l = get(r);
                        if hard || !soft {
                            l.rlim_max = if hard { n } else { l.rlim_max };
                        }
                        if soft || !hard {
                            l.rlim_cur = n;
                        }
                        if unsafe { libc::setrlimit(r as _, &l) } != 0 {
                            eprintln!("ulimit: {}: {}", v, last_err());
                            return 1;
                        }
                        0
                    }
                }
            }
            "why" => why::builtin(a),
            "umask" => {
                match a.first() {
                    None => {
                        let m = unsafe { libc::umask(0) };
                        unsafe { libc::umask(m) };
                        println!("{:04o}", m);
                    }
                    Some(x) if x == "-p" => println!("umask {:04o}", unsafe {
                        let m = libc::umask(0);
                        libc::umask(m);
                        m
                    }),
                    Some(x) if x == "-S" && a.len() == 1 => {
                        let m = unsafe { libc::umask(0) };
                        unsafe { libc::umask(m) };
                        let of = |sh: u32| -> String { [('r', 4), ('w', 2), ('x', 1)].iter().filter(|(_, b)| m >> sh & b == 0).map(|(c, _)| *c).collect() };
                        println!("u={},g={},o={}", of(6), of(3), of(0));
                    }
                    Some(x) => {
                        let x = if x == "-S" || x == "--" { &a[1] } else { x };
                        let now = unsafe { libc::umask(0) };
                        let new = match u32::from_str_radix(x, 8) {
                            Ok(m) if m <= 0o777 => Some(m),
                            Ok(_) => None,
                            Err(_) => symbolic_umask(x, now),
                        };
                        unsafe { libc::umask(new.unwrap_or(now) as libc::mode_t) };
                        if new.is_none() {
                            eprintln!("umask: {}: invalid mode", x);
                            return 1;
                        }
                    }
                }
                0
            }
            // times: このシェルと、終わった子の CPU 時間 (ユーザー、カーネル)
            "times" => {
                for who in [libc::RUSAGE_SELF, libc::RUSAGE_CHILDREN] {
                    let (u, s) = cpu_time(who);
                    let f = |t: f64| format!("{}m{:.3}s", (t / 60.0) as u64, t % 60.0);
                    println!("{} {}", f(u), f(s));
                }
                0
            }
            "pwd" => {
                // -L / -P も (どちらもリンクをたどったあとの場所)。消されたディレクトリにいる (getcwd が ENOENT) ときは bash と
                // 同じ: -P はしくじり、-L (既定) は覚えている $PWD
                match std::env::current_dir() {
                    Ok(p) => {
                        println!("{}", bytes::dec_os(p.as_os_str()));
                        0
                    }
                    Err(e) => match self.get_var("PWD").filter(|d| d.starts_with('/') && !a.iter().any(|x| x == "-P")) {
                        Some(d) => {
                            println!("{}", d);
                            0
                        }
                        None => {
                            let why = if e.kind() == io::ErrorKind::NotFound { "No such file or directory".to_string() } else { e.to_string() };
                            eprintln!("pwd: error retrieving current directory: getcwd: cannot access parent directories: {}", why);
                            1
                        }
                    },
                }
            }
            "export" => {
                // -n: export をやめる。-f (関数) は、aish の関数は環境に入れないので、なにもしない
                let k = a.iter().take_while(|x| x.starts_with('-') && x.len() > 1).count();
                let (flags, a) = (a[..k].concat(), &a[k..]);
                if a.is_empty() {
                    let mut vs = envs();
                    vs.sort();
                    for (k, v) in vs {
                        println!("export {}={}", k, quote(&v));
                    }
                    return 0;
                }
                if flags.contains('f') {
                    return 0;
                }
                let mut st = 0;
                for x in a {
                    let (k, v) = x.split_once('=').map_or((x.as_str(), None), |(k, v)| (k, Some(v)));
                    let (name, add) = k.strip_suffix('+').map_or((k, false), |n| (n, true));
                    if !parse::valid_name(name) {
                        eprintln!("export: `{}': not a valid identifier", x);
                        st = 1;
                        continue;
                    }
                    if v.is_some() && self.readonly.contains(name) {
                        eprintln!("export: {}: readonly variable", name);
                        st = 1;
                        continue;
                    }
                    let v = v.map(|v| if add { self.get_var(name).unwrap_or_default() + v } else { v.to_string() });
                    if flags.contains('n') {
                        if let Some(v) = v.or_else(|| env(name)) {
                            unset_env(name);
                            self.set_var(name, &v);
                        }
                    } else {
                        self.export(name, v);
                    }
                }
                st
            }
            "unset" => {
                let mut funcs = false;
                let mut st = 0;
                for x in a {
                    match x.as_str() {
                        "-f" => funcs = true,
                        "-v" => funcs = false,
                        _ if funcs => {
                            self.funcs.remove(x);
                        }
                        _ if self.readonly.contains(x.split_once('[').map_or(x.as_str(), |(n, _)| n)) => {
                            eprintln!("unset: {}: cannot unset: readonly variable", x);
                            st = 1;
                        }
                        // 変数がなければ、関数 (bash と同じ)
                        _ if self.funcs.contains_key(x) && self.get_var(x).is_none() && self.array(x).is_none() && !self.assoc.contains_key(x) => {
                            self.funcs.remove(x);
                        }
                        _ => self.unset(x),
                    }
                }
                st
            }
            "set" => self.set(a),
            "shift" => {
                let n: usize = a.first().and_then(|s| s.parse().ok()).unwrap_or(1);
                if n + 1 > self.params.len() {
                    return 1;
                }
                self.params.drain(1..1 + n);
                0
            }
            "read" => self.read(a),
            // zsh: setopt NAME (no を前につけると外す)。名前は大文字小文字と _ を気にしない
            "setopt" | "unsetopt" => {
                if a.is_empty() {
                    for o in &self.opts {
                        println!("{}", o);
                    }
                    return 0;
                }
                for x in a {
                    let mut n: String = x.chars().filter(|c| *c != '_').collect::<String>().to_lowercase();
                    let mut on = name == "setopt";
                    if let Some(r) = n.strip_prefix("no").filter(|r| !r.is_empty() && *r != "tify") {
                        n = r.to_string();
                        on = !on;
                    }
                    if on {
                        self.opts.insert(n);
                    } else {
                        self.opts.remove(&n);
                    }
                }
                0
            }
            // zsh の補完とモジュールの設定: aish では補完はプラグインなので、なにもしない
            "zmodload" | "zstyle" | "autoload" | "compinit" | "compdef" => 0,
            // typeset / declare: 関数の中なら local、外なら代入。-x は export。ほかの印 (-U -r -i -g ...) は気にしない
            "typeset" | "declare" | "local" | "readonly" => {
                // -a 配列、-A 連想配列、-i 数、-x export、-r 書きかえない (aish は止めない)、-g 関数の中でも外の変数。
                // NAME=(...) は配列の印つきの語で来る (parse.rs)
                if name == "local" && self.locals.is_empty() {
                    eprintln!("local: can only be used in a function");
                    return 1;
                }
                let flags: String = a.iter().filter(|x| (x.starts_with('-') || x.starts_with('+')) && x.len() > 1).flat_map(|x| x.chars().skip(1)).collect();
                let names: Vec<String> = a.iter().filter(|x| !((x.starts_with('-') || x.starts_with('+')) && x.len() > 1)).cloned().collect();
                // declare -F [NAME...] 関数の名前、declare -f [NAME...] 関数の中身 (なければ 1)
                if flags.contains('f') || flags.contains('F') {
                    let list: Vec<String> = if names.is_empty() {
                        let mut v: Vec<String> = self.funcs.keys().cloned().collect();
                        v.sort();
                        v
                    } else {
                        names.clone()
                    };
                    let mut st = 0;
                    for f in &list {
                        let Some(body) = self.funcs.get(f) else {
                            st = 1;
                            continue;
                        };
                        if flags.contains('F') {
                            if names.is_empty() { println!("declare -f {}", f) } else { println!("{}", f) }
                        } else {
                            println!("{}", func_text(f, body));
                        }
                    }
                    return st;
                }
                if names.is_empty() && flags.contains('p') {
                    return 0;
                }
                // readonly は、関数の中でも外の変数 (bash と同じ)
                let global = (flags.contains('g') || self.locals.is_empty() || name == "readonly") && name != "local";
                for x in &names {
                    let (k, v) = match x.split_once('=') {
                        Some((k, v)) => (k.to_string(), Some(v.to_string())),
                        None => (x.clone(), None),
                    };
                    let (k, add) = match k.strip_suffix('+') {
                        Some(k) => (k.to_string(), true),
                        None => (k, false),
                    };
                    if !parse::valid_name(&k) {
                        eprintln!("{}: {}: not a valid identifier", name, k);
                        return 1;
                    }
                    if self.readonly.contains(&k) && (v.is_some() || !(name == "readonly" || flags.contains('r'))) {
                        eprintln!("{}: {}: readonly variable", name, k);
                        return 1;
                    }
                    if !global {
                        let frame = self.locals.len() - 1;
                        if !self.locals[frame].iter().any(|h| h.name == k) {
                            let h = self.hide(&k);
                            let (exported, old) = (h.exported, h.val.clone());
                            self.locals[frame].push(h);
                            // 新しい変数から (もとの配列や -i は、ついてこない。export は、ついてくる: bash と同じ)
                            self.clear(&k);
                            if exported {
                                set_env(&k, "");
                            }
                            if add && let Some(o) = old {
                                self.set_var(&k, &o);
                            }
                        }
                    }
                    if flags.contains('n') {
                        // nameref: 値は指す先の名前
                        match v.as_deref() {
                            Some(t) if parse::valid_name(t) && t != k => {
                                self.namerefs.insert(k.clone(), t.to_string());
                            }
                            Some(t) => {
                                eprintln!("{}: {}: invalid variable name for name reference", name, t);
                                return 1;
                            }
                            None => {}
                        }
                        continue;
                    }
                    if flags.contains('i') {
                        self.int_vars.insert(k.clone());
                    }
                    if let Some(c) = flags.chars().rev().find(|c| matches!(c, 'l' | 'u')) {
                        self.case_vars.insert(k.clone(), c);
                    }
                    if flags.contains('A') && !self.assoc.contains_key(&k) {
                        self.vars.remove(&k);
                        self.arrays.remove(&k);
                        self.assoc.insert(k.clone(), vec![]);
                    }
                    let items = v.as_deref().and_then(|v| v.strip_prefix(parse::ARRAY));
                    if let Some(items) = items {
                        // prepare が、要素を 1 つずつ SEP で終わらせている
                        let items: Vec<String> = items.split_terminator(parse::SEP).map(String::from).collect();
                        if let Err(e) = self.set_items(&k, items, add) {
                            eprintln!("{}: {}", name, e);
                            return 1;
                        }
                    } else if flags.contains('x') {
                        self.export(&k, v);
                    } else if let Some(v) = v {
                        let key = if add { format!("{}+", k) } else { k.clone() };
                        if let Err(e) = self.assign(&key, &v) {
                            eprintln!("{}: {}", name, e);
                            return 1;
                        }
                    } else if flags.contains('a') && !self.arrays.contains_key(&k) {
                        self.set_array(&k, vec![]);
                    }
                    if name == "readonly" || flags.contains('r') {
                        self.readonly.insert(k);
                    }
                }
                0
            }
            "plugin" => {
                // plugin NAME [ARGS...] / plugin (一覧)
                let Some(name) = a.first() else {
                    print!("{}", self.plugins.describe());
                    return 0;
                };
                let home = self.get_var("HOME").unwrap_or_default();
                let extra = serde_json::json!({ "histfile": self.histfile.clone().unwrap_or_default() });
                let (pv, path) = (self.get_var("AISH_PLUGIN_PATH"), self.get_var("PATH").unwrap_or_default());
                match self.plugins.load(name, &a[1..], &home, pv, &path, extra) {
                    Ok(()) => 0,
                    Err(e) => {
                        eprintln!("plugin: {}", e);
                        1
                    }
                }
            }
            "tool" => {
                // tool NAME [JSON | KEY=VALUE...]: プラグインのツールをシェルから呼ぶ (VALUE は JSON として読めればそれ、
                // ほかは文字)。MCP の客がツールの新しい引数をまだ知らないとき (つなぎなおすまで) も run から使える
                let Some(name) = a.first() else {
                    for (plugin, t) in self.plugins.tools() {
                        println!("{}\t(aish-{}) {}", t["name"].as_str().unwrap_or(""), plugin, t["description"].as_str().unwrap_or(""));
                    }
                    return 0;
                };
                let args = match &a[1..] {
                    [j] if j.trim_start().starts_with('{') => match serde_json::from_str::<serde_json::Value>(j) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("tool: {}: {}", j, e);
                            return 2;
                        }
                    },
                    kv => {
                        let mut m = serde_json::Map::new();
                        for x in kv {
                            let Some((k, v)) = x.split_once('=') else {
                                eprintln!("usage: tool NAME [JSON | KEY=VALUE...]");
                                return 2;
                            };
                            m.insert(k.into(), serde_json::from_str(v).unwrap_or_else(|_| serde_json::Value::String(v.into())));
                        }
                        serde_json::Value::Object(m)
                    }
                };
                let ev = serde_json::json!({ "args": args, "pwd": cwd(), "home": self.get_var("HOME").unwrap_or_default(), "histfile": self.histfile.clone().unwrap_or_default() });
                let Some(r) = self.plugins.tool(name, ev) else {
                    eprintln!("tool: {}: no such tool (or the plugin stopped)", name);
                    return 1;
                };
                // 本文は標準出力、残り (行の数などの JSON) は標準エラーへ ($(...) やパイプで本文だけ使える)
                let (text, meta) = mcp::render_split(&r);
                print!("{}", text);
                if !text.is_empty() && !text.ends_with('\n') {
                    println!();
                }
                if !meta.is_empty() {
                    eprintln!("{}", meta);
                }
                if r.get("error").is_some() { 1 } else { 0 }
            }
            "bindkey" => match a {
                [] => {
                    print!("{}", self.plugins.describe_keys());
                    0
                }
                [r, key] if r == "-r" => {
                    self.plugins.unbind(key);
                    0
                }
                // zsh の bindkey -M (メニューのキー) や、zsh の widget 名 (: のないもの) は、aish にはないので黙って通す
                // (↑ ↓ の履歴の部分一致は aish にはじめからある)
                [m, ..] if m == "-M" || m == "-e" || m == "-v" => 0,
                [_, target] if !target.contains(':') => 0,
                [key, target] => match self.plugins.bindkey(key, target) {
                    Ok(()) => 0,
                    Err(e) => {
                        eprintln!("bindkey: {}", e);
                        1
                    }
                },
                _ => {
                    eprintln!("usage: bindkey KEY PLUGIN:WIDGET | bindkey -r KEY | bindkey");
                    2
                }
            },
            "alias" => {
                if a.is_empty() {
                    let mut v: Vec<_> = self.aliases.iter().collect();
                    v.sort();
                    for (k, x) in v {
                        println!("alias {}={}", k, quote(x));
                    }
                    return 0;
                }
                let mut st = 0;
                for x in a {
                    match x.split_once('=') {
                        Some((k, v)) if !k.is_empty() => {
                            self.aliases.insert(k.to_string(), v.to_string());
                        }
                        _ => match self.aliases.get(x) {
                            Some(v) => println!("alias {}={}", x, quote(v)),
                            None => {
                                eprintln!("alias: {}: not found", x);
                                st = 1;
                            }
                        },
                    }
                }
                st
            }
            "unalias" => {
                if a.first().map(|s| s.as_str()) == Some("-a") {
                    self.aliases.clear();
                    return 0;
                }
                let mut st = 0;
                for x in a {
                    if self.aliases.remove(x).is_none() {
                        eprintln!("unalias: {}: not found", x);
                        st = 1;
                    }
                }
                st
            }
            "eval" => {
                let src = a.join(" ");
                self.run_source(&src, "eval")
            }
            "." | "source" => {
                let Some(file) = a.first() else {
                    eprintln!("{}: filename argument required", name);
                    return 2;
                };
                let found = if file.contains('/') { file.clone() } else { self.find(file).unwrap_or(file.clone()) };
                let text = match std::fs::read(path(&found)) {
                    Ok(b) => dec(&b),
                    Err(e) => {
                        eprintln!("{}: {}: {}", name, file, err_text(&e));
                        return 1;
                    }
                };
                let saved = (a.len() > 1).then(|| {
                    let mut ps = vec![self.params[0].clone()];
                    ps.extend_from_slice(&a[1..]);
                    std::mem::replace(&mut self.params, ps)
                });
                self.sourcing += 1;
                let st = self.run_source(&text, file);
                self.sourcing -= 1;
                if self.flow == Flow::Return {
                    self.flow = Flow::None;
                }
                if let Some(p) = saved {
                    self.params = p;
                }
                st
            }
            "return" => {
                if self.locals.is_empty() && self.sourcing == 0 {
                    eprintln!("return: can only `return' from a function or sourced script");
                    return 1;
                }
                let st = match a.first().map(|s| s.parse::<i64>()) {
                    None => self.status,
                    Some(Ok(n)) => n as i32 & 0xff,
                    Some(Err(_)) => {
                        eprintln!("return: {}: numeric argument required", a[0]);
                        2
                    }
                };
                self.status = st;
                self.flow = Flow::Return;
                st
            }
            "break" | "continue" => {
                if self.loops == 0 {
                    eprintln!("{}: only meaningful in a loop", name);
                    return 0;
                }
                let n = a.first().and_then(|s| s.parse().ok()).unwrap_or(1u32).clamp(1, self.loops);
                self.flow = if name == "break" { Flow::Break(n) } else { Flow::Continue(n) };
                0
            }
            "echo" => echo(a),
            "test" | "[" => {
                let mut a = a.to_vec();
                if name == "[" {
                    if a.last().map(|s| s.as_str()) != Some("]") {
                        eprintln!("[: missing `]'");
                        return 2;
                    }
                    a.pop();
                }
                self.test_v(&mut a);
                test(&a)
            }
            "exec" => {
                // exec できなければ、スクリプトは終わる (人と話しているシェルと run は、つづける)
                let st = self.exec_args(a);
                if interactive() || mcp::main_process() {
                    shell_signals();
                    return st;
                }
                exit_shell(st)
            }
            // let 式...: 最後の式が 0 なら 1 (bash)
            "let" => {
                let mut last = 0;
                for x in a {
                    match self.arith(x) {
                        Ok(v) => last = v,
                        Err(e) => return self.bad_expr(&format!("let: {}", e)),
                    }
                }
                (last == 0) as i32
            }
            // printf -v VAR FORMAT ARGS...: printf のコマンドの出力を変数に
            // printf [-v VAR] FORMAT [ARG...] (printf.rs)
            "printf" => {
                let mut a = a;
                let mut var = None;
                if a.first().is_some_and(|x| x == "-v") {
                    var = a.get(1).cloned();
                    a = a.get(2..).unwrap_or(&[]);
                }
                if a.first().is_some_and(|x| x == "--") {
                    a = &a[1..];
                }
                let Some(fmt) = a.first() else {
                    eprintln!("printf: usage: printf [-v var] format [arguments]");
                    return 2;
                };
                let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64) - self.started.elapsed().as_secs() as i64;
                // %(FMT)T の時刻は、シェルの TZ で (TZ=UTC printf ... も。localtime_r は、このプロセスの環境変数を見る)
                let was = fmt.contains(")T").then(|| std::env::var_os("TZ"));
                if was.is_some()
                    && let Some(tz) = self.get_var("TZ")
                {
                    unsafe { std::env::set_var("TZ", tz) };
                }
                let (out, st) = printf::format(fmt, &a[1..], started);
                match was {
                    Some(Some(tz)) => unsafe { std::env::set_var("TZ", tz) },
                    Some(None) => unsafe { std::env::remove_var("TZ") },
                    None => {}
                }
                match var {
                    Some(v) => {
                        if let Err(e) = self.assign(&v, &dec(&out)) {
                            eprintln!("printf: {}", e);
                            return 1;
                        }
                    }
                    None => {
                        if !put(&out) {
                            return 1;
                        }
                    }
                }
                st
            }
            // mapfile / readarray [-t] [-d C] [-n N] [-s N] [NAME]: 標準入力の行を配列に (既定は MAPFILE)
            "mapfile" | "readarray" => {
                let (mut trim, mut delim, mut max, mut skip, mut arr) = (false, b'\n', 0usize, 0usize, "MAPFILE".to_string());
                let mut i = 0;
                while i < a.len() {
                    match a[i].as_str() {
                        "-t" => trim = true,
                        "-d" => {
                            i += 1;
                            delim = a.get(i).and_then(|v| v.bytes().next()).unwrap_or(0);
                        }
                        "-n" => {
                            i += 1;
                            max = a.get(i).and_then(|v| v.parse().ok()).unwrap_or(0);
                        }
                        "-s" => {
                            i += 1;
                            skip = a.get(i).and_then(|v| v.parse().ok()).unwrap_or(0);
                        }
                        x if !x.starts_with('-') => arr = x.to_string(),
                        _ => {}
                    }
                    i += 1;
                }
                let mut data = vec![];
                let _ = io::Read::read_to_end(&mut io::stdin(), &mut data);
                let mut items = vec![];
                for chunk in data.split_inclusive(|&b| b == delim) {
                    let mut c = chunk.to_vec();
                    if trim && c.last() == Some(&delim) {
                        c.pop();
                    }
                    items.push(dec(&c));
                }
                let items: Vec<String> = items.into_iter().skip(skip).take(if max == 0 { usize::MAX } else { max }).collect();
                self.set_array(&arr, items);
                0
            }
            // getopts OPTSTRING NAME [ARGS...]: OPTIND と OPTARG (POSIX)
            "getopts" => {
                let (Some(spec), Some(var)) = (a.first(), a.get(1)) else {
                    eprintln!("getopts: usage: getopts optstring name [arg ...]");
                    return 2;
                };
                let args: Vec<String> = if a.len() > 2 { a[2..].to_vec() } else { self.params.get(1..).unwrap_or(&[]).to_vec() };
                let silent = spec.starts_with(':');
                let spec = spec.trim_start_matches(':');
                let mut ind: usize = self.get_var("OPTIND").and_then(|v| v.parse().ok()).unwrap_or(1).max(1);
                let Some(arg) = args.get(ind - 1).cloned() else {
                    self.set_var(var, "?");
                    return 1;
                };
                let cs: Vec<char> = arg.chars().collect();
                // 引数が前とちがえば (set -- や、ほかの関数で)、はじめの字から
                let mut pos = if self.optpos < cs.len() { self.optpos } else { 1 };
                if pos == 1 && (!arg.starts_with('-') || arg == "-") {
                    self.set_var(var, "?");
                    return 1;
                }
                if pos == 1 && arg == "--" {
                    self.set_var("OPTIND", &(ind + 1).to_string());
                    self.set_var(var, "?");
                    return 1;
                }
                let c = cs[pos];
                pos += 1;
                let at_end = pos >= cs.len();
                let next = |sh: &mut Shell, ind: &mut usize, pos: &mut usize| {
                    *ind += 1;
                    *pos = 1;
                    sh.set_var("OPTIND", &ind.to_string());
                };
                match spec.find(c) {
                    Some(k) if spec[k + 1..].starts_with(':') => {
                        let val = if !at_end {
                            cs[pos..].iter().collect::<String>()
                        } else {
                            match args.get(ind) {
                                Some(v) => {
                                    ind += 1;
                                    v.clone()
                                }
                                None => {
                                    next(self, &mut ind, &mut pos);
                                    if silent {
                                        self.set_var(var, ":");
                                        self.set_var("OPTARG", &c.to_string());
                                    } else {
                                        eprintln!("{}: option requires an argument -- {}", shell_name(), c);
                                        self.set_var(var, "?");
                                    }
                                    return 0;
                                }
                            }
                        };
                        self.set_var("OPTARG", &val);
                        next(self, &mut ind, &mut pos);
                    }
                    Some(_) => {
                        self.unset("OPTARG");
                        if at_end {
                            next(self, &mut ind, &mut pos);
                        }
                    }
                    None => {
                        if silent {
                            self.set_var("OPTARG", &c.to_string());
                        } else {
                            eprintln!("{}: illegal option -- {}", shell_name(), c);
                        }
                        self.set_var(var, "?");
                        if at_end {
                            next(self, &mut ind, &mut pos);
                        }
                        self.optpos = pos;
                        return 0;
                    }
                }
                self.set_var(var, &c.to_string());
                self.set_var("OPTIND", &ind.to_string());
                self.optpos = pos;
                0
            }
            // pushd DIR / popd / dirs: ディレクトリの積み重ね (bash と zsh)
            "pushd" | "popd" | "dirs" => {
                let was = cwd();
                match name {
                    "pushd" => {
                        let target = match a.iter().find(|x| !x.starts_with('-') || x.len() == 1) {
                            Some(d) => d.clone(),
                            None => match self.dirstack.pop() {
                                Some(d) => d,
                                None => {
                                    eprintln!("pushd: no other directory");
                                    return 1;
                                }
                            },
                        };
                        let st = self.builtin(&["cd".into(), target]);
                        if st != 0 {
                            return st;
                        }
                        self.dirstack.push(was);
                    }
                    "popd" => {
                        let Some(d) = self.dirstack.pop() else {
                            eprintln!("popd: directory stack empty");
                            return 1;
                        };
                        let st = self.builtin(&["cd".into(), d]);
                        if st != 0 {
                            return st;
                        }
                    }
                    _ => {}
                }
                if a.iter().any(|x| x == "-c") && name == "dirs" {
                    self.dirstack.clear();
                    return 0;
                }
                let now = cwd();
                let home = self.get_var("HOME").unwrap_or_default();
                let show = |d: &str| if !home.is_empty() && d.starts_with(&home) { format!("~{}", &d[home.len()..]) } else { d.to_string() };
                let all: Vec<String> = std::iter::once(now).chain(self.dirstack.iter().rev().cloned()).map(|d| show(&d)).collect();
                if a.iter().any(|x| x == "-v") {
                    for (k, d) in all.iter().enumerate() {
                        println!("{:2}  {}", k, d);
                    }
                } else if name == "dirs" || !a.iter().any(|x| x == "-q") {
                    println!("{}", all.join(" "));
                }
                0
            }
            // shopt -s/-u NAME (bash): nullglob と dotglob は setopt と同じ。extglob、globstar などは受けるだけ
            // (aish の ** はいつも使える)。-q は様子だけ
            "shopt" => {
                let on = a.iter().any(|x| x == "-s");
                let off = a.iter().any(|x| x == "-u");
                let q = a.iter().any(|x| x == "-q");
                let mut st = 0;
                for n in a.iter().filter(|x| !x.starts_with('-')) {
                    let key = match n.as_str() {
                        "nullglob" | "dotglob" | "nocaseglob" | "failglob" => n.to_string(),
                        _ => format!("shopt_{}", n),
                    };
                    if on {
                        self.opts.insert(key);
                    } else if off {
                        self.opts.remove(&key);
                    } else {
                        let set = self.opts.contains(&key);
                        if !q {
                            println!("{:<15}{}", n, if set { "on" } else { "off" });
                        }
                        st |= (!set) as i32;
                    }
                }
                st
            }
            // compgen -c / -f / -d PREFIX (補完の候補を出す)
            "compgen" => {
                let mode = a.iter().find(|x| x.starts_with('-')).map(|s| s.as_str()).unwrap_or("-c");
                let pre = a.iter().find(|x| !x.starts_with('-')).cloned().unwrap_or_default();
                let mut out: Vec<String> = vec![];
                match mode {
                    "-c" | "-b" | "-A" => {
                        out.extend(BUILTINS.iter().map(|s| s.to_string()));
                        out.extend(self.funcs.keys().cloned());
                        out.extend(self.aliases.keys().cloned());
                        if mode == "-c" {
                            for d in self.get_var("PATH").unwrap_or_default().split(':') {
                                if let Ok(rd) = std::fs::read_dir(path(d)) {
                                    out.extend(rd.flatten().map(|e| bytes::dec_os(&e.file_name())));
                                }
                            }
                        }
                    }
                    "-f" | "-d" => {
                        let (dir, base) = match pre.rsplit_once('/') {
                            Some((d, b)) => (if d.is_empty() { "/".to_string() } else { d.to_string() }, b.to_string()),
                            None => (".".to_string(), pre.clone()),
                        };
                        if let Ok(rd) = std::fs::read_dir(path(&dir)) {
                            for e in rd.flatten() {
                                let n = bytes::dec_os(&e.file_name());
                                if n.starts_with(&base) && (mode == "-f" || e.path().is_dir()) {
                                    out.push(if dir == "." { n } else { format!("{}/{}", dir.trim_end_matches('/'), n) });
                                }
                            }
                        }
                        out.retain(|x| x.starts_with(&pre) || !pre.contains('/'));
                    }
                    _ => {}
                }
                out.retain(|x| x.starts_with(&pre) || mode == "-f" || mode == "-d");
                out.sort();
                for x in &out {
                    println!("{}", x);
                }
                (out.is_empty()) as i32
            }
            // hash: aish はコマンドの場所を覚えない (毎回 PATH から探す) ので、hash -r は何もしない。
            // hash NAME は、見つからなければ 1 (bash と同じ。スクリプトが「入っているか」に使う)
            "hash" => {
                let mut st = 0;
                for x in a.iter().filter(|x| !x.starts_with('-')) {
                    if !BUILTINS.contains(&x.as_str()) && self.find(x).is_none_or(|p| !path(&p).exists()) {
                        eprintln!("{}: hash: {}: not found", shell_name(), x);
                        st = 1;
                    }
                }
                st
            }
            // type -t NAME: keyword / function / builtin / file / alias だけ
            "type" if a.first().is_some_and(|x| x == "-t") => {
                let mut st = 0;
                for x in &a[1..] {
                    let t = if parse::is_reserved(x) {
                        "keyword"
                    } else if self.aliases.contains_key(x) {
                        "alias"
                    } else if self.funcs.contains_key(x) {
                        "function"
                    } else if BUILTINS.contains(&x.as_str()) {
                        "builtin"
                    } else if self.find(x).is_some_and(|p| path(&p).exists()) {
                        "file"
                    } else {
                        st = 1;
                        continue;
                    };
                    println!("{}", t);
                }
                st
            }
            "command" | "type" => {
                let verbose = name == "type";
                let list: Vec<&String> = a.iter().filter(|x| !x.starts_with('-')).collect();
                if name == "command" && a.first().map(|s| s.as_str()) != Some("-v") && a.first().map(|s| s.as_str()) != Some("-V") {
                    // -p (決まった PATH で) は、いまの PATH のまま
                    let a = &a[a.iter().take_while(|x| matches!(x.as_str(), "-p" | "--")).count()..];
                    // command CMD ...: 関数を飛ばして動かす
                    if a.is_empty() {
                        return 0;
                    }
                    if is_builtin(a) {
                        return self.builtin(a);
                    }
                    let text = self.text.clone();
                    return self.spawn(vec![Part::Ready(Ready { args: a.to_vec(), assigns: vec![], arrays: vec![], redirs: vec![] })], false, &text);
                }
                let mut st = 0;
                // type -p / -P: ファイルのパスだけ (-p は、組み込みや関数なら何も出さない)
                let only = a.first().filter(|x| verbose && matches!(x.as_str(), "-p" | "-P"));
                for x in list {
                    if let Some(o) = only {
                        let shadowed = o == "-p" && (parse::is_reserved(x) || self.funcs.contains_key(x) || BUILTINS.contains(&x.as_str()));
                        match self.find(x).filter(|p| path(p).exists()) {
                            _ if shadowed => {}
                            Some(p) => println!("{}", p),
                            None => st = 1,
                        }
                    } else if parse::is_reserved(x) {
                        if verbose { println!("{} is a shell keyword", x) } else { println!("{}", x) }
                    } else if self.funcs.contains_key(x) {
                        if verbose {
                            println!("{} is a function\n{}", x, func_text(x, &self.funcs[x]));
                        } else {
                            println!("{}", x);
                        }
                    } else if BUILTINS.contains(&x.as_str()) {
                        if verbose { println!("{} is a shell builtin", x) } else { println!("{}", x) }
                    } else if let Some(p) = self.find(x).filter(|p| path(p).exists()) {
                        if verbose { println!("{} is {}", x, p) } else { println!("{}", p) }
                    } else {
                        if verbose {
                            eprintln!("type: {}: not found", x);
                        }
                        st = 1;
                    }
                }
                st
            }
            _ => {
                eprintln!("{}: {}: not a builtin", shell_name(), name);
                1
            }
        }
    }

    fn set(&mut self, a: &[String]) -> i32 {
        if a.is_empty() {
            let mut vs: Vec<(String, String)> = self.vars.iter().map(|(k, v)| (k.clone(), v.clone())).chain(envs()).collect();
            vs.sort();
            for (k, v) in vs {
                println!("{}={}", k, quote(&v));
            }
            return 0;
        }
        let mut i = 0;
        while i < a.len() {
            let x = &a[i];
            if x == "--" {
                i += 1;
                break;
            }
            let on = x.starts_with('-');
            if !(on || x.starts_with('+')) || x.len() < 2 {
                break;
            }
            // -euo pipefail のように、まとめた中の o は次の引数を名前として読む
            for c in x[1..].chars() {
                match c {
                    'o' => {
                        i += 1;
                        match a.get(i).map(|s| s.as_str()) {
                            Some("errexit") => self.errexit = on,
                            Some("allexport") => self.allexport = on,
                            Some("xtrace") => self.xtrace = on,
                            Some("noglob") => self.noglob = on,
                            Some("noclobber") => self.noclobber = on,
                            Some("errtrace") => self.errtrace = on,
                            Some("functrace") => self.functrace = on,
                            Some("noexec") => self.noexec = on && !unsafe { jobs::INTERACTIVE },
                            Some("nounset") => self.nounset = on,
                            Some("pipefail") => unsafe { jobs::PIPEFAIL = on },
                            Some(_) => {}
                            None => {
                                // set -o だけ: 今の様子
                                let p = unsafe { jobs::PIPEFAIL };
                                for (n, v) in [("allexport", self.allexport), ("errexit", self.errexit), ("errtrace", self.errtrace), ("functrace", self.functrace), ("noclobber", self.noclobber), ("noexec", self.noexec), ("noglob", self.noglob), ("nounset", self.nounset), ("pipefail", p), ("xtrace", self.xtrace)] {
                                    println!("{:<15}{}", n, if v { "on" } else { "off" });
                                }
                            }
                        }
                    }
                    'e' => self.errexit = on,
                    'a' => self.allexport = on,
                    'x' => self.xtrace = on,
                    'u' => self.nounset = on,
                    'n' => self.noexec = on && !unsafe { jobs::INTERACTIVE },
                    'f' => self.noglob = on,
                    'C' => self.noclobber = on,
                    'E' => self.errtrace = on,
                    'T' => self.functrace = on,
                    'h' | 'm' | 'b' | 'v' | 'B' | 'H' | 'P' | 'k' | 't' => {}
                    _ => {
                        eprintln!("set: -{}: invalid option", c);
                        return 2;
                    }
                }
            }
            i += 1;
        }
        if i < a.len() || a.last().is_some_and(|x| x == "--") {
            let mut ps = vec![self.params[0].clone()];
            ps.extend_from_slice(&a[i..]);
            self.params = ps;
        }
        0
    }

    /// read [-r] [-p PROMPT] [NAME...]。区切りまで読めれば 0 (終わりまでになければ、読めたものを入れて 1)
    fn read(&mut self, a: &[String]) -> i32 {
        // -r (\ をそのまま) -a NAME (配列に) -d C (区切り。'' は NUL) -n N / -N N (N 文字まで) -p 文字 (前に出す)
        // -t 秒 (待つ時間) -u FD (読むところ) -s (打った字を見せない) -e -i (気にしない)。-ra のようにまとめてよい
        let (mut hide, mut exact, mut prompt) = (false, false, None);
        let (mut raw, mut arr, mut delim, mut count, mut timeout, mut fd) = (false, None::<String>, b'\n', None::<usize>, None::<f64>, 0);
        let mut names = vec![];
        let mut i = 0;
        while i < a.len() {
            let x = &a[i];
            if !names.is_empty() || !x.starts_with('-') || x.len() < 2 {
                names.push(x.to_string());
                i += 1;
                continue;
            }
            let cs: Vec<char> = x[1..].chars().collect();
            let mut k = 0;
            while k < cs.len() {
                let c = cs[k];
                k += 1;
                // 値をとるもの: 残りか、次の引数
                let mut val = || -> Option<String> {
                    if k < cs.len() {
                        let v: String = cs[k..].iter().collect();
                        k = cs.len();
                        Some(v)
                    } else {
                        i += 1;
                        a.get(i).cloned()
                    }
                };
                match c {
                    'r' => raw = true,
                    's' => hide = true,
                    'e' => {}
                    'a' => arr = val(),
                    'd' => delim = val().and_then(|v| v.bytes().next()).unwrap_or(0),
                    'n' | 'N' => {
                        exact = c == 'N';
                        count = val().and_then(|v| v.parse().ok());
                    }
                    't' => timeout = Some(val().and_then(|v| v.parse().ok()).unwrap_or(-1.0)),
                    'u' => fd = val().and_then(|v| v.parse().ok()).unwrap_or(0),
                    'p' => prompt = val(),
                    'i' => {
                        val();
                    }
                    _ => {
                        eprintln!("read: -{}: invalid option", c);
                        return 2;
                    }
                }
            }
            i += 1;
        }
        if names.is_empty() {
            names.push("REPLY".into());
        }
        if let Some(n) = names.iter().chain(&arr).find(|n| !parse::is_assign_key(n) || n.ends_with('+')) {
            eprintln!("read: `{}': not a valid identifier", n);
            return 1;
        }
        let tty = unsafe { libc::isatty(fd) } == 1;
        if tty && let Some(p) = prompt {
            eprint!("{}", p);
        }
        let deadline = match timeout.map(std::time::Duration::try_from_secs_f64) {
            None => None,
            // -t 0: 読まずに、読めるものがあるかだけ
            Some(Ok(d)) if d.is_zero() => return !readable(fd, 0) as i32,
            Some(Ok(d)) => std::time::Instant::now().checked_add(d),
            Some(Err(_)) => {
                eprintln!("read: invalid timeout specification");
                return 1;
            }
        };
        // -s は打った字を見せない、-n は改行を待たない (端末のとき)。読んでいるあいだだけ
        let mode = (tty && (hide || count.is_some())).then(|| ReadMode::new(fd, hide, count.is_some())).flatten();
        // 字ごとに: \ で守られているか
        let mut line: Vec<(char, bool)> = vec![];
        let mut part: Vec<u8> = vec![];
        let mut kept = false;
        let mut st = 1;
        loop {
            if count.is_some_and(|n| line.len() >= n) {
                st = 0;
                break;
            }
            if let Some(d) = deadline {
                let left = d.saturating_duration_since(std::time::Instant::now()).as_millis().min(i32::MAX as u128) as i32;
                if !readable(fd, left) {
                    st = 142;
                    break;
                }
            }
            let mut c = 0u8;
            let n = unsafe { libc::read(fd, &mut c as *mut u8 as *mut libc::c_void, 1) };
            if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                if mode.as_ref().is_some_and(|m| m.killed()) || interactive() {
                    st = 130;
                    break;
                }
                continue;
            }
            if n <= 0 {
                break;
            }
            // 何バイトかの字は、そろってから 1 字に
            if part.is_empty() && !kept && !exact && c == delim {
                st = 0;
                break;
            }
            part.push(c);
            match std::str::from_utf8(&part) {
                Err(e) if e.error_len().is_none() => continue,
                _ => {}
            }
            for c in dec(&std::mem::take(&mut part)).chars() {
                if !raw && !kept && c == '\\' {
                    kept = true;
                } else {
                    // \ と改行は、つぎの行へつづく
                    if !(kept && c == '\n') {
                        line.push((c, kept));
                    }
                    kept = false;
                }
            }
        }
        line.extend(dec(&part).chars().map(|c| (c, false)));
        if let Some(m) = mode {
            m.end();
        }
        let ifs = self.get_var("IFS").unwrap_or_else(|| " \t\n".into());
        // -a: IFS で分けて配列に
        if let Some(name) = arr {
            self.set_array(&name, expand::split_ifs(&line, &ifs));
            return st;
        }
        let vals = if exact { vec![line.iter().map(|x| x.0).collect()] } else { read_words(&line, &ifs, names.len()) };
        for (k, name) in names.iter().enumerate() {
            if let Err(e) = self.assign(name, vals.get(k).map_or("", |v| v)) {
                eprintln!("read: {}", e);
                return 1;
            }
        }
        st
    }
}

/// fd から読めるようになるのを ms ミリ秒まで待つ
fn readable(fd: i32, ms: i32) -> bool {
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    unsafe { libc::poll(&mut p, 1, ms) > 0 }
}

/// read の 1 行を、IFS で n 個に分ける。さいごの名前には残りをぜんぶ (残りが 1 語なら、うしろの区切り 1 つは除く。
/// ほかは、うしろの IFS の空白だけを除く。bash と同じ)
fn read_words(line: &[(char, bool)], ifs: &str, n: usize) -> Vec<String> {
    let sep = |k: usize| line.get(k).is_some_and(|&(c, kept)| !kept && ifs.contains(c));
    let space = |k: usize| sep(k) && matches!(line[k].0, ' ' | '\t' | '\n');
    let text = |a: usize, b: usize| line[a..b].iter().map(|x| x.0).collect::<String>();
    // k からの 1 語の終わりと、つぎの語のはじめ
    let word = |mut k: usize| {
        while k < line.len() && !sep(k) {
            k += 1;
        }
        let end = k;
        while space(k) {
            k += 1;
        }
        if sep(k) {
            k += 1;
            while space(k) {
                k += 1;
            }
        }
        (end, k)
    };
    let mut k = 0;
    while space(k) {
        k += 1;
    }
    let mut v = vec![];
    while v.len() < n && k < line.len() {
        let (end, next) = word(k);
        if v.len() + 1 < n || next == line.len() {
            v.push(text(k, end));
            k = next;
        } else {
            let mut end = line.len();
            while end > k && space(end - 1) {
                end -= 1;
            }
            v.push(text(k, end));
            break;
        }
    }
    v
}

/// read -s / -n のあいだの端末の設定。Ctrl-C で終わるときも、もとに戻してから
struct ReadMode {
    fd: i32,
    was: libc::termios,
    int: libc::sigaction,
}

impl ReadMode {
    fn new(fd: i32, hide: bool, now: bool) -> Option<ReadMode> {
        unsafe {
            let mut m = ReadMode { fd, was: std::mem::zeroed(), int: std::mem::zeroed() };
            if libc::tcgetattr(fd, &mut m.was) != 0 {
                return None;
            }
            trap::INT.store(false, std::sync::atomic::Ordering::Relaxed);
            libc::sigaction(libc::SIGINT, std::ptr::null(), &mut m.int);
            if m.int.sa_sigaction == libc::SIG_DFL {
                catch_sigint();
            }
            let mut t = m.was;
            if hide {
                t.c_lflag &= !libc::ECHO;
            }
            if now {
                t.c_lflag &= !libc::ICANON;
                t.c_cc[libc::VMIN] = 1;
                t.c_cc[libc::VTIME] = 0;
            }
            libc::tcsetattr(fd, libc::TCSADRAIN, &t);
            Some(m)
        }
    }

    /// Ctrl-C が来た (受けていなければ、それで終わるはずだった)
    fn killed(&self) -> bool {
        self.int.sa_sigaction == libc::SIG_DFL && trap::INT.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn end(self) {
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSADRAIN, &self.was);
            if self.int.sa_sigaction == libc::SIG_DFL {
                libc::sigaction(libc::SIGINT, &self.int, std::ptr::null_mut());
                if self.killed() {
                    libc::raise(libc::SIGINT);
                }
            }
        }
    }
}

/// umask u=rwx,g-w,o= のような形: 新しい umask (読めなければ None)
fn symbolic_umask(s: &str, now: u32) -> Option<u32> {
    let mut allow = !now & 0o777;
    for part in s.split(',') {
        let k = part.find(['+', '-', '='])?;
        let who = part[..k].chars().try_fold(0, |m, c| Some(m | match c {
            'u' => 0o700,
            'g' => 0o070,
            'o' => 0o007,
            'a' => 0o777,
            _ => return None,
        }))?;
        let who = if who == 0 { 0o777 } else { who };
        let mut bits = 0;
        for c in part[k + 1..].chars() {
            bits |= match c {
                'r' => 0o444,
                'w' => 0o222,
                'x' => 0o111,
                'X' | 's' | 't' => 0,
                'u' => (allow >> 6 & 7) * 0o111,
                'g' => (allow >> 3 & 7) * 0o111,
                'o' => (allow & 7) * 0o111,
                _ => return None,
            };
        }
        match part.as_bytes()[k] {
            b'+' => allow |= bits & who,
            b'-' => allow &= !(bits & who),
            _ => allow = allow & !who | bits & who,
        }
    }
    Some(!allow & 0o777)
}

/// export や set で見せるクォート
fn quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "_-./:,+@%".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// つけかえる (fd を置きかえる)。失敗したら知らせて false
fn apply_redir(fd: i32, t: &RT) -> bool {
    unsafe {
        match t {
            RT::File(path, flags) => {
                let p = cstr(path);
                let mut f = libc::open(p.as_ptr(), *flags, 0o666);
                // set -C: もうあるもののうち、ふつうのファイルでないもの (/dev/null など) には書いてよい
                let kept = f < 0 && flags & libc::O_EXCL != 0 && io::Error::last_os_error().kind() == io::ErrorKind::AlreadyExists;
                if kept && !std::fs::metadata(bytes::path(path)).is_ok_and(|m| m.is_file()) {
                    f = libc::open(p.as_ptr(), libc::O_WRONLY);
                }
                if f < 0 {
                    eprintln!("{}: {}: {}", shell_name(), path, if kept { "cannot overwrite existing file".into() } else { last_err() });
                    crate::why::after_self(path);
                    return false;
                }
                if f != fd {
                    libc::dup2(f, fd);
                    libc::close(f);
                }
            }
            RT::Dup(n) => {
                if *n != fd && libc::dup2(*n, fd) < 0 {
                    eprintln!("{}: {}: {}", shell_name(), n, last_err());
                    return false;
                }
            }
            RT::Close => {
                libc::close(fd);
            }
            RT::Bad(why) => {
                eprintln!("{}: {}: ambiguous redirect", shell_name(), why);
                return false;
            }
            RT::Here(text) => {
                // 小さければパイプに、大きければ名前のないファイル (memfd) に
                let b = &*enc(text);
                let f = if b.len() <= 4096 {
                    let mut p = [-1, -1];
                    if libc::pipe(p.as_mut_ptr()) < 0 {
                        return false;
                    }
                    libc::write(p[1], b.as_ptr() as *const libc::c_void, b.len());
                    libc::close(p[1]);
                    p[0]
                } else {
                    let f = libc::memfd_create(c"sh-here".as_ptr(), 0);
                    if f < 0 {
                        eprintln!("{}: heredoc: {}", shell_name(), last_err());
                        return false;
                    }
                    libc::write(f, b.as_ptr() as *const libc::c_void, b.len());
                    libc::lseek(f, 0, libc::SEEK_SET);
                    f
                };
                if f != fd {
                    libc::dup2(f, fd);
                    libc::close(f);
                }
            }
        }
    }
    true
}

/// declare -f の形: 中身はコマンドごとに 1 行 (ソースの字のまま)
fn func_text(name: &str, body: &Compound) -> String {
    let mut out = format!("{} () \n{{ \n", name);
    match body {
        Compound::Brace(list) => {
            for it in list {
                out.push_str(&format!("    {}{}\n", it.text, if it.bg { " &" } else { "" }));
            }
        }
        _ => out.push_str("    ...\n"),
    }
    out.push('}');
    out
}

fn echo(a: &[String]) -> i32 {
    let mut newline = true;
    let mut escapes = false;
    let mut i = 0;
    while i < a.len() && a[i].len() > 1 && a[i].starts_with('-') && a[i][1..].chars().all(|c| "neE".contains(c)) {
        for c in a[i][1..].chars() {
            match c {
                'n' => newline = false,
                'e' => escapes = true,
                _ => escapes = false,
            }
        }
        i += 1;
    }
    let text = a[i..].join(" ");
    let mut out = if escapes {
        let (out, stop) = printf::unescape(&text, false);
        newline &= !stop;
        out
    } else {
        enc(&text).into_owned()
    };
    if newline {
        out.push(b'\n');
    }
    !put(&out) as i32
}

// ---- test / [ ----

fn test(a: &[String]) -> i32 {
    let mut t = Test { a, i: 0 };
    if a.is_empty() {
        return 1;
    }
    match t.or() {
        Ok(v) if t.i == a.len() => !v as i32,
        Ok(_) => {
            eprintln!("test: {}: unexpected argument", a[t.i]);
            2
        }
        Err(e) => {
            eprintln!("test: {}", e);
            2
        }
    }
}

struct Test<'a> {
    a: &'a [String],
    i: usize,
}

const UNARY: &[&str] = &["-e", "-f", "-d", "-r", "-w", "-x", "-s", "-L", "-h", "-z", "-n", "-b", "-c", "-p", "-S", "-t", "-g", "-u", "-k", "-O", "-G"];
const BINARY: &[&str] = &["=", "==", "!=", "<", ">", "-eq", "-ne", "-lt", "-le", "-gt", "-ge", "-nt", "-ot", "-ef"];

impl Test<'_> {
    fn get(&self, k: usize) -> Option<&str> {
        self.a.get(self.i + k).map(|s| s.as_str())
    }

    fn or(&mut self) -> Result<bool, String> {
        let mut v = self.and()?;
        while self.get(0) == Some("-o") {
            self.i += 1;
            let r = self.and()?;
            v = v || r;
        }
        Ok(v)
    }

    fn and(&mut self) -> Result<bool, String> {
        let mut v = self.not()?;
        while self.get(0) == Some("-a") {
            self.i += 1;
            let r = self.not()?;
            v = v && r;
        }
        Ok(v)
    }

    fn not(&mut self) -> Result<bool, String> {
        // "!" の後ろに何かあるときだけ否定
        if self.get(0) == Some("!") && self.get(1).is_some() && !(self.get(1).is_some_and(|x| BINARY.contains(&x)) && self.get(2).is_some()) {
            self.i += 1;
            return Ok(!self.not()?);
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<bool, String> {
        let Some(x) = self.get(0).map(|s| s.to_string()) else { return Err("argument expected".into()) };
        let x = x.as_str();
        let rem = self.a.len() - self.i;
        // 二項 (3 つ以上残っていて真ん中が演算子) を先に
        if rem >= 3
            && let (Some(op), Some(r)) = (self.get(1), self.get(2))
            && BINARY.contains(&op)
        {
            let (l, op, r) = (x.to_string(), op.to_string(), r.to_string());
            self.i += 3;
            return binary_test(&l, &op, &r);
        }
        if x == "(" && rem >= 2 {
            self.i += 1;
            let v = self.or()?;
            if self.get(0) != Some(")") {
                return Err("missing `)'".into());
            }
            self.i += 1;
            return Ok(v);
        }
        if UNARY.contains(&x)
            && let Some(arg) = self.get(1)
        {
            let (op, arg) = (x.to_string(), arg.to_string());
            self.i += 2;
            return Ok(unary_test(&op, &arg));
        }
        self.i += 1;
        Ok(!x.is_empty())
    }
}

/// [[ ]] の途中でやめるわけ。fatal: 展開のまちがい (スクリプトは終わる)
struct CondErr {
    why: String,
    fatal: bool,
}

/// [[ ]] の中: 前から読み、&& || で決まったあとの語は展開しない (${x:-} を見てから $x を使う書き方のため)
struct Cond<'a> {
    w: &'a [String],
    i: usize,
}

impl Cond<'_> {
    fn at(&self, k: usize) -> Option<&str> {
        self.w.get(self.i + k).map(|s| s.as_str())
    }

    /// run でなければ、読みとばすだけ (false)
    fn or(&mut self, sh: &mut Shell, run: bool) -> Result<bool, CondErr> {
        let mut v = self.and(sh, run)?;
        while self.at(0) == Some("||") {
            self.i += 1;
            v |= self.and(sh, run && !v)?;
        }
        Ok(v)
    }

    fn and(&mut self, sh: &mut Shell, run: bool) -> Result<bool, CondErr> {
        let mut v = self.term(sh, run)?;
        while self.at(0) == Some("&&") {
            self.i += 1;
            v &= self.term(sh, run && v)?;
        }
        Ok(v)
    }

    fn term(&mut self, sh: &mut Shell, run: bool) -> Result<bool, CondErr> {
        let bad = |why: &str| CondErr { why: why.into(), fatal: false };
        let word = |sh: &mut Shell, w: &str, mode: Mode| sh.expand(w, mode).map(|mut v| v.pop().unwrap_or_default()).map_err(|why| CondErr { why, fatal: true });
        let Some(x) = self.at(0).map(String::from) else { return Err(bad("[[: argument expected")) };
        match (self.at(1).map(String::from), self.at(2).map(String::from)) {
            // 二項
            (Some(op), Some(r)) if BINARY.contains(&op.as_str()) || op == "=~" => {
                self.i += 3;
                if !run {
                    return Ok(false);
                }
                let l = word(sh, &x, Mode::Single)?;
                let r = word(sh, &r, match op.as_str() {
                    "=" | "==" | "!=" => Mode::Pattern,
                    "=~" => Mode::Regex,
                    _ => Mode::Single,
                })?;
                if sh.xtrace {
                    eprintln!("+ [[ {} {} {} ]]", l, op, glob::unmark(&r));
                }
                match op.as_str() {
                    "=" | "==" | "!=" => Ok(glob::glob_match(&r.chars().collect::<Vec<_>>(), &l.chars().collect::<Vec<_>>()) == (op != "!=")),
                    "=~" => match regex::Regex::new(&ere(&r)) {
                        Ok(re) => {
                            let caps: Vec<String> = re.captures(&l).map(|c| c.iter().map(|m| m.map_or(String::new(), |m| m.as_str().to_string())).collect()).unwrap_or_default();
                            // 合ったもの: BASH_REMATCH (bash) と MATCH / match (zsh)
                            let hit = !caps.is_empty();
                            if hit {
                                sh.set_var("MATCH", &caps[0]);
                                sh.set_array("match", caps[1..].to_vec());
                            }
                            sh.set_array("BASH_REMATCH", caps);
                            Ok(hit)
                        }
                        Err(e) => Err(bad(&format!("[[: =~: {}", e))),
                    },
                    // 数のくらべは、両がわとも式 ([[ x -eq 5 ]])
                    "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
                        let mut num = |s: &str| sh.arith(s).map_err(|e| CondErr { fatal: e.ends_with("unbound variable"), why: format!("[[: {}", e) });
                        let (l, r) = (num(&l)?, num(&r)?);
                        binary_test(&l.to_string(), &op, &r.to_string()).map_err(|e| bad(&e))
                    }
                    _ => binary_test(&l, &op, &r).map_err(|e| bad(&e)),
                }
            }
            (Some(_), _) if x == "!" => {
                self.i += 1;
                Ok(!self.term(sh, run)? && run)
            }
            (Some(_), _) if x == "(" => {
                self.i += 1;
                let v = self.or(sh, run)?;
                if self.at(0) != Some(")") {
                    return Err(bad("[[: missing `)'"));
                }
                self.i += 1;
                Ok(v)
            }
            (Some(arg), _) if (UNARY.contains(&x.as_str()) || x == "-v") && !matches!(arg.as_str(), "&&" | "||" | ")") => {
                self.i += 2;
                if !run {
                    return Ok(false);
                }
                let arg = word(sh, &arg, Mode::Single)?;
                if sh.xtrace {
                    eprintln!("+ [[ {} {} ]]", x, arg);
                }
                if x == "-v" {
                    let mut a = [x, arg];
                    sh.test_v(&mut a);
                    return Ok(!a[1].is_empty());
                }
                Ok(unary_test(&x, &arg))
            }
            _ => {
                self.i += 1;
                if !run {
                    return Ok(false);
                }
                let v = word(sh, &x, Mode::Single)?;
                if sh.xtrace {
                    eprintln!("+ [[ -n {} ]]", v);
                }
                Ok(!v.is_empty())
            }
        }
    }
}

impl Shell {
    /// [[ ... ]]: w は展開する前の語
    fn cond_cmd(&mut self, w: &[String]) -> i32 {
        let mut c = Cond { w, i: 0 };
        let r = c.or(self, true);
        match r {
            Ok(v) if c.i == w.len() => !v as i32,
            Ok(_) => {
                eprintln!("{}: [[: {}: unexpected argument", shell_name(), w[c.i]);
                2
            }
            Err(e) if e.fatal => self.bad_word(&e.why),
            Err(e) => {
                eprintln!("{}: {}", shell_name(), e.why);
                2
            }
        }
    }
}

/// POSIX の正規表現を、regex の crate の書き方に: [ ] の中の [ はただの字、はじめの ] もただの字 (&& と ~~ と -- は、
/// crate では集合の計算になるので、守る)
fn ere(s: &str) -> String {
    let cs: Vec<char> = s.chars().collect();
    let mut o = String::with_capacity(s.len());
    let mut i = 0;
    // [ ] の中のはじまり
    let mut set = None;
    while i < cs.len() {
        let c = cs[i];
        i += 1;
        match (set, c) {
            (_, '\\') => {
                o.push(c);
                o.extend(cs.get(i));
                i += 1;
            }
            (None, '[') => {
                o.push(c);
                if cs.get(i) == Some(&'^') {
                    o.push('^');
                    i += 1;
                }
                set = Some(i);
            }
            (Some(st), ']') if i - 1 > st => {
                o.push(c);
                set = None;
            }
            (Some(_), '[') if cs.get(i) == Some(&':') => {
                let end = cs[i + 1..].iter().position(|&c| c == ']').map_or(cs.len(), |n| i + n + 2);
                o.push(c);
                o.extend(&cs[i..end]);
                i = end;
            }
            (Some(_), '[' | ']' | '&' | '~') => o.extend(['\\', c]),
            (Some(st), '-') if i - 1 > st && cs[i - 2] == '-' => o.extend(['\\', c]),
            _ => o.push(c),
        }
    }
    o
}

fn unary_test(op: &str, arg: &str) -> bool {
    let arg_path = path(arg);
    let md = || std::fs::metadata(&arg_path);
    let access = |m: i32| {
        let p = cstr(arg);
        unsafe { libc::access(p.as_ptr(), m) == 0 }
    };
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    match op {
        "-e" => md().is_ok(),
        "-f" => md().is_ok_and(|m| m.is_file()),
        "-d" => md().is_ok_and(|m| m.is_dir()),
        "-s" => md().is_ok_and(|m| m.len() > 0),
        "-L" | "-h" => std::fs::symlink_metadata(&arg_path).is_ok_and(|m| m.file_type().is_symlink()),
        "-b" => md().is_ok_and(|m| m.file_type().is_block_device()),
        "-c" => md().is_ok_and(|m| m.file_type().is_char_device()),
        "-p" => md().is_ok_and(|m| m.file_type().is_fifo()),
        "-S" => md().is_ok_and(|m| m.file_type().is_socket()),
        "-u" => md().is_ok_and(|m| m.mode() & 0o4000 != 0),
        "-g" => md().is_ok_and(|m| m.mode() & 0o2000 != 0),
        "-k" => md().is_ok_and(|m| m.mode() & 0o1000 != 0),
        "-O" => md().is_ok_and(|m| m.uid() == unsafe { libc::geteuid() }),
        "-G" => md().is_ok_and(|m| m.gid() == unsafe { libc::getegid() }),
        "-r" => access(libc::R_OK),
        "-w" => access(libc::W_OK),
        "-x" => access(libc::X_OK),
        "-z" => arg.is_empty(),
        "-n" => !arg.is_empty(),
        "-t" => arg.parse().is_ok_and(|fd: i32| unsafe { libc::isatty(fd) } == 1),
        _ => false,
    }
}

fn binary_test(l: &str, op: &str, r: &str) -> Result<bool, String> {
    let num = |s: &str| s.trim().parse::<i64>().map_err(|_| format!("{}: integer expression expected", s));
    use std::os::unix::fs::MetadataExt;
    let mtime = |p: &str| std::fs::metadata(path(p)).ok().map(|m| (m.mtime(), m.mtime_nsec()));
    Ok(match op {
        "=" | "==" => l == r,
        "!=" => l != r,
        "<" => l < r,
        ">" => l > r,
        "-eq" => num(l)? == num(r)?,
        "-ne" => num(l)? != num(r)?,
        "-lt" => num(l)? < num(r)?,
        "-le" => num(l)? <= num(r)?,
        "-gt" => num(l)? > num(r)?,
        "-ge" => num(l)? >= num(r)?,
        "-nt" => matches!((mtime(l), mtime(r)), (Some(a), Some(b)) if a > b) || (mtime(l).is_some() && mtime(r).is_none()),
        "-ot" => matches!((mtime(l), mtime(r)), (Some(a), Some(b)) if a < b) || (mtime(l).is_none() && mtime(r).is_some()),
        "-ef" => match (std::fs::metadata(path(l)), std::fs::metadata(path(r))) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        },
        _ => return Err(format!("{}: unknown operator", op)),
    })
}

// ---- 入口 ----

/// 起きたときに POSIX のシェルと同じにそろえるもの
fn bash_like(sh: &mut Shell) {
    // PWD は今のディレクトリ (受けついだものが違えばなおす。POSIX のシェルと同じ)
    let cwd = cwd();
    if !cwd.is_empty() && sh.get_var("PWD").as_deref() != Some(cwd.as_str()) {
        sh.export("PWD", Some(cwd));
    }
}

/// 設定のファイルを読む。中にまちがいがあっても、シェルは終わらない (ログインできなくならないように)
pub fn read_rc(sh: &mut Shell, f: String) {
    sh.in_rc = true;
    sh.builtin(&[".".into(), f]);
    sh.in_rc = false;
    sh.flow = Flow::None;
}

/// ログインシェルは /etc/profile と ~/.profile を読む
fn login_profile(sh: &mut Shell) {
    let home = sh.get_var("HOME").unwrap_or_default();
    for f in ["/etc/profile".to_string(), format!("{}/.profile", home)] {
        if path(&f).is_file() {
            read_rc(sh, f);
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args_os().map(|a| bytes::dec_os(&a)).collect();
    // 呼ばれた名前: sh (と -sh) なら POSIX の sh として
    let base = args.first().map_or("aish", |a| a.rsplit('/').next().unwrap_or(a).trim_start_matches('-'));
    let _ = NAME.set(if base == "sh" { "sh" } else { "aish" });
    // aish --mcp [--json] [RC...]: MCP のサーバー (mcp.rs)
    if args.get(1).is_some_and(|a| a == "--mcp") {
        why::set_ai();
        Shell::new(vec![args[0].clone()]).mcp(&args[2..]);
    }
    // sh [-+euxfvC...] [-o NAME] [-c CMD [NAME ARGS...] | -s [ARGS...] | FILE [ARGS...]] (POSIX)。
    // オプションはまとめてもよい (sh -eu FILE、sh -ec CMD: configure や make がこう呼ぶ)。c s i l のほかは set へ
    // ログインシェル: argv[0] が -aish (login、su -、sshd)、-l か --login。bash と同じく -c やスクリプトのときも
    // /etc/profile を読む (su - USER -c CMD でも /etc/profile.d のものが効く)
    let (mut cmd_mode, mut stdin_mode, mut login) = (false, false, args[0].starts_with('-'));
    let mut sets: Vec<String> = Vec::new();
    let mut i = 1;
    while let Some(a) = args.get(i) {
        if a == "--" {
            i += 1;
            break;
        }
        if a == "--login" {
            login = true;
            i += 1;
            continue;
        }
        if a.len() < 2 || !(a.starts_with('-') || a.starts_with('+')) || a.starts_with("--") {
            break;
        }
        let mut flags = String::new();
        for c in a[1..].chars() {
            match c {
                'c' => cmd_mode = true,
                's' => stdin_mode = true,
                'i' => {}
                'l' => login = true,
                'o' => {
                    i += 1;
                    sets.push(format!("{}o", &a[..1]));
                    sets.push(args.get(i).cloned().unwrap_or_default());
                }
                c => flags.push(c),
            }
        }
        if !flags.is_empty() {
            sets.push(format!("{}{}", &a[..1], flags));
        }
        i += 1;
    }
    // sh -c CMD [NAME ARGS...]: NAME が $0
    if cmd_mode {
        let cmd = args.get(i).cloned().unwrap_or_default();
        let mut ps: Vec<String> = args.get(i + 1..).unwrap_or(&[]).to_vec();
        if ps.is_empty() {
            ps.push(args[0].clone());
        }
        let mut sh = Shell::new(ps);
        trap::set_shell(&mut sh);
        bash_like(&mut sh);
        if !sets.is_empty() && sh.set(&sets) != 0 {
            std::process::exit(2);
        }
        if login {
            login_profile(&mut sh);
        }
        let st = sh.run_source(&cmd, shell_name());
        exit_shell(st);
    }
    let mut sh = Shell::new(vec![args[0].clone()]);
    trap::set_shell(&mut sh);
    bash_like(&mut sh);
    if !sets.is_empty() && sh.set(&sets) != 0 {
        std::process::exit(2);
    }
    if login {
        login_profile(&mut sh);
    }
    // sh -s ARGS...: スクリプトは標準入力から、ARGS は $1...
    if stdin_mode {
        sh.params.extend_from_slice(args.get(i..).unwrap_or(&[]));
    } else if let Some(file) = args.get(i) {
        sh.params = args[i..].to_vec();
        let text = match std::fs::read(path(file)) {
            Ok(b) if b.iter().take_while(|&&c| c != b'\n').any(|&c| c == 0) => {
                eprintln!("{}: {}: cannot execute binary file", shell_name(), file);
                std::process::exit(126);
            }
            Ok(b) => dec(&b),
            Err(e) => {
                eprintln!("{}: {}: {}", shell_name(), file, err_text(&e));
                std::process::exit(if e.kind() == io::ErrorKind::NotFound { 127 } else { 126 });
            }
        };
        let st = sh.run_source(&text, file);
        exit_shell(st);
    }
    let home = sh.get_var("HOME").unwrap_or_default();
    // 対話するシェルは設定も読む: alias や PS1 など
    //   aish: /etc/aishrc と、自分の設定 (rcs)
    //   sh:   $ENV だけ (POSIX)
    if unsafe { libc::isatty(0) } == 1 {
        // 履歴のファイル (プラグインにも教えるので、設定を読む前に決める。設定で HISTFILE を変えたら、あとで読みなおす)
        let file = sh.get_var("HISTFILE").unwrap_or_else(|| format!("{}/.aish_history", home));
        sh.histfile = (!home.is_empty() || file.starts_with('/')).then_some(file);
        let rcs = if shell_name() == "sh" {
            sh.get_var("ENV").and_then(|e| sh.expand_one(&e).ok()).into_iter().collect()
        } else {
            self::rcs(&home)
        };
        for rc in rcs.into_iter().filter(|rc| path(rc).is_file()) {
            read_rc(&mut sh, rc);
        }
    }
    sh.interactive();
}

/// aish の読む設定: /etc/aishrc、~/.config/ai.syui.os/sh/config、~/.aishrc (あるものを、この順に)。
/// ~/.aishrc が sh/config へのリンクなら (その逆も)、1 度だけ
fn rcs(home: &str) -> Vec<String> {
    let mut v = vec!["/etc/aishrc".to_string(), place::config("sh").join("config").to_string_lossy().into_owned()];
    let dot = format!("{}/.aishrc", home);
    let real = |p: &str| std::fs::canonicalize(path(p)).ok();
    if real(&dot).is_some_and(|r| real(&v[1]) != Some(r)) {
        v.push(dot);
    }
    v
}

extern "C" fn on_sigint(_: libc::c_int) {
    trap::INT.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Ctrl-C で終わらず、印だけつける (SA_RESTART なし: 待っているものは EINTR でもどる)
fn catch_sigint() {
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_sigint as *const () as usize;
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
    }
}

/// 対話するシェルなら、trap のない Ctrl-C は受けるだけ、ジョブ制御のシグナルは無視する
fn shell_signals() {
    if !interactive() {
        return;
    }
    if !trap::has(libc::SIGINT) {
        catch_sigint();
    }
    for sig in [libc::SIGQUIT, libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU] {
        if !trap::has(sig) {
            unsafe { libc::signal(sig, libc::SIG_IGN) };
        }
    }
}

impl Shell {
    fn interactive(&mut self) {
        // 対話するシェルは Ctrl-C で終わらず (打ちかけの行を捨てて新しいプロンプトへ)、
        // 自分のグループを端末の前に出す
        let tty = unsafe { libc::isatty(0) == 1 };
        self.noexec &= !tty;
        catch_sigint();
        unsafe {
            if tty {
                // 端末があればジョブ制御をする
                jobs::INTERACTIVE = true;
                shell_signals();
                libc::setpgid(0, 0);
                libc::tcsetpgrp(0, libc::getpgrp());
                let mut t: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(0, &mut t) == 0 {
                    *(&raw mut jobs::SHELL_TMODES) = Some(t);
                }
            }
        }
        // 履歴: $HISTFILE (なければ ~/.aish_history)、$HISTSIZE 行
        let mut ed = edit::Editor::new();
        if tty {
            let size = self.get_var("HISTSIZE").and_then(|n| n.parse().ok()).unwrap_or(10000);
            ed.load(self.histfile.clone(), size);
        }
        let mut buf = String::new();
        loop {
            if buf.is_empty() {
                jobs::report_jobs();
            }
            let read = if tty {
                if buf.is_empty() {
                    self.plugins.tell("precmd", serde_json::json!({ "status": self.status }));
                }
                let p = if buf.is_empty() { self.prompt() } else { self.get_var("PS2").unwrap_or_else(|| "> ".into()) };
                let ctx = self.edit_ctx();
                edit::mark(if buf.is_empty() { "A" } else { "A;k=s" });
                match ed.read(&p, &ctx, &mut self.plugins) {
                    edit::Input::Line(l) => Ok(Some(l)),
                    edit::Input::Silent(l) => {
                        // 履歴に残さずに動かす (プラグインの機能の run と silent)
                        if let Ok(list) = Parser::new(&l).program() {
                            self.run_list(&list);
                            self.flow = Flow::None;
                        }
                        continue;
                    }
                    edit::Input::Eof => Ok(None),
                    edit::Input::Interrupt => Err(io::Error::from(io::ErrorKind::Interrupted)),
                }
            } else {
                read_line()
            };
            let line = match read {
                Ok(Some(l)) => l,
                Ok(None) => {
                    if !buf.is_empty() {
                        eprintln!("{}: syntax error: unexpected end of file", shell_name());
                        exit_shell(2);
                    }
                    if tty {
                        eprintln!();
                    }
                    exit_shell(self.status);
                }
                Err(_) => {
                    if !tty {
                        eprintln!();
                    }
                    buf.clear();
                    self.status = 130;
                    continue;
                }
            };
            buf.push_str(&line);
            if !buf.ends_with('\n') {
                buf.push('\n');
            }
            match Parser::new(&buf).program() {
                Ok(list) => {
                    if tty {
                        ed.add(&buf);
                        self.plugins.tell("preexec", serde_json::json!({ "line": buf.trim_end_matches('\n'), "pwd": cwd() }));
                        edit::mark("C");
                    }
                    buf.clear();
                    self.run_list(&list);
                    self.flow = Flow::None;
                    if tty {
                        flush();
                        edit::mark(&format!("D;{}", self.status));
                    }
                }
                Err(Error::Incomplete) => {}
                Err(Error::Syntax(e)) => {
                    if tty {
                        edit::mark("C");
                    }
                    eprintln!("{}: {}", shell_name(), e);
                    buf.clear();
                    self.status = 2;
                    if tty {
                        edit::mark("D;2");
                    }
                }
            }
        }
    }
}

impl Shell {
    /// プロンプト: PS1 (\u \h \w \W \$ \n \\ \e \[ \] が使える)。なければ「ディレクトリ %」(失敗のあとは !)。
    /// そのあと bash と同じく $NAME や $(cmd) を展開する (zsh の PROMPT_SUBST)
    fn prompt(&mut self) -> String {
        let cwd = cwd();
        let root = unsafe { libc::geteuid() } == 0;
        // prompt のプラグインがあれば、それが作る
        if self.plugins.wants("prompt") {
            let host = std::fs::read_to_string("/etc/hostname").unwrap_or_default();
            let ev = serde_json::json!({
                "pwd": cwd,
                "home": self.get_var("HOME").unwrap_or_default(),
                "user": self.get_var("USER").or_else(|| self.get_var("LOGNAME")).unwrap_or_default(),
                "host": host.trim().split('.').next().unwrap_or(""),
                "status": self.status,
                "root": root,
                "ssh": self.get_var("SSH_CONNECTION").is_some(),
                "jobs": jobs().len(),
            });
            if let Some(p) = self.plugins.ask("prompt", ev).and_then(|r| r["prompt"].as_str().map(String::from)) {
                return p;
            }
        }
        let Some(ps1) = self.get_var("PS1") else {
            let mark = if self.status != 0 { "!" } else if root { "#" } else { "%" };
            return format!("{} {} ", cwd, mark);
        };
        let home = self.get_var("HOME").unwrap_or_default();
        let short = if !home.is_empty() && (cwd == home || cwd.starts_with(&format!("{}/", home))) { format!("~{}", &cwd[home.len()..]) } else { cwd.clone() };
        let mut out = String::new();
        let mut cs = ps1.chars();
        while let Some(c) = cs.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match cs.next() {
                Some('u') => out.push_str(&self.get_var("USER").or_else(|| self.get_var("LOGNAME")).unwrap_or_else(|| if root { "root".into() } else { "?".into() })),
                Some('h') | Some('H') => {
                    let h = std::fs::read_to_string("/etc/hostname").unwrap_or_default();
                    out.push_str(h.trim().split('.').next().unwrap_or(""));
                }
                Some('w') => out.push_str(&short),
                Some('W') => out.push_str(if short == "~" || cwd == "/" { &short } else { short.rsplit('/').next().unwrap_or("") }),
                Some('$') => out.push(if root { '#' } else { '$' }),
                // 色: \e は ESC、\[ \] は幅に数えないところ (bash と同じ)
                Some('e') => out.push('\x1b'),
                Some('[') => out.push('\x01'),
                Some(']') => out.push('\x02'),
                Some('n') => out.push('\n'),
                Some('\\') => out.push('\\'),
                Some(o) => {
                    out.push('\\');
                    out.push(o);
                }
                None => out.push('\\'),
            }
        }
        if out.contains('$') || out.contains('`') {
            // 展開しても $? は変えない
            let st = self.status;
            if let Ok(e) = self.expand_one(&out) {
                out = e;
            }
            self.status = st;
        }
        out
    }
}

/// 端末から 1 行。Ctrl-C (SIGINT で read が EINTR) なら Err、終わりなら None
fn read_line() -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let mut c = 0u8;
        let n = unsafe { libc::read(0, &mut c as *mut u8 as *mut libc::c_void, 1) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if n == 0 {
            return Ok(if buf.is_empty() { None } else { Some(dec(&buf)) });
        }
        buf.push(c);
        if c == b'\n' {
            return Ok(Some(dec(&buf)));
        }
    }
}

/// time の既定の形と、time -p の形 (bash の BASH_TIMEFORMAT と POSIX_TIMEFORMAT)
const BASH_TIMEFORMAT: &str = "\nreal\t%3lR\nuser\t%3lU\nsys\t%3lS";
const POSIX_TIMEFORMAT: &str = "real %2R\nuser %2U\nsys %2S";

/// TIMEFORMAT の形で (bash と同じ): %[p][l]R・U・S は経った時間・ユーザー・カーネルの秒 (p は小数のけた 0〜3、既定 3。
/// l は 1m2.500s の形。けたより下は切り捨て)、%P は CPU の割合 ((U + S) / R)、%% は %。aish が足したもの: %M は、そのあいだに終わった子の
/// いちばん多く使ったメモリ (KiB: wait4 の ru_maxrss。zsh の TIMEFMT の %M と同じ)。知らない文字は Err (bash は何も出さない)
fn time_text(fmt: &str, real: f64, user: f64, sys: f64, maxrss: u64) -> Result<String, char> {
    let mut out = String::new();
    let mut it = fmt.chars().peekable();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let mut prec = 3usize;
        let mut long = false;
        let mut modified = false;
        if let Some(d) = it.peek().and_then(|c| c.to_digit(10)) {
            prec = (d as usize).min(3);
            modified = true;
            it.next();
        }
        if it.peek() == Some(&'l') {
            long = true;
            modified = true;
            it.next();
        }
        let sec = |v: f64, out: &mut String| {
            let scale = 10u64.pow(prec as u32);
            let t = (v.max(0.0) * scale as f64) as u64;
            let (whole, frac) = (t / scale, t % scale);
            let body = |w: u64| if prec == 0 { format!("{}", w) } else { format!("{}.{:0w$}", w, frac, w = prec) };
            if long {
                out.push_str(&format!("{}m{}s", whole / 60, body(whole % 60)));
            } else {
                out.push_str(&body(whole));
            }
        };
        match it.next() {
            Some('%') => out.push('%'),
            Some('R') => sec(real, &mut out),
            Some('U') => sec(user, &mut out),
            Some('S') => sec(sys, &mut out),
            Some('P') => {
                // 1/100 % で切り捨て (bash と同じ)
                let cpu = if real > 0.0 { ((user + sys) / real * 10000.0) as u64 } else { 0 };
                out.push_str(&format!("{}.{:02}", cpu / 100, cpu % 100));
            }
            Some('M') => out.push_str(&maxrss.to_string()),
            Some(o) => return Err(o),
            // おしまいの % だけはそのまま。%3 や %l で終われば、bash と同じく NUL を知らない文字に
            None if modified => return Err('\0'),
            None => out.push('%'),
        }
    }
    Ok(out)
}

/// time 用: このシェルと終わった子の CPU 時間 (user, sys) の秒
fn cpu_times() -> (f64, f64) {
    let (a, b) = (cpu_time(libc::RUSAGE_SELF), cpu_time(libc::RUSAGE_CHILDREN));
    (a.0 + b.0, a.1 + b.1)
}

fn cpu_time(who: libc::c_int) -> (f64, f64) {
    let sec = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    let mut r: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(who, &mut r) };
    (sec(r.ru_utime), sec(r.ru_stime))
}

/// $RANDOM: getrandom があればそれ、なければ時刻から
pub fn rand_u32() -> u32 {
    let mut b = [0u8; 4];
    if unsafe { libc::getrandom(b.as_mut_ptr() as *mut libc::c_void, 4, 0) } == 4 {
        return u32::from_le_bytes(b);
    }
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos())
}
