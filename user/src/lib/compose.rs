// compose.yml を読んで、サービスごとの aibox --image の引数にする (動かすのは composeup.rs)
//   いくつもの -f は順に重ね、${VAR} は外の環境と .env から、env_file も docker compose と同じ読みかた。
//   守り (cap なし、no-new-privileges、読むだけの根、/tmp の noexec、分けた NET) は書いてなくてもつくので、守りを頼む行は
//   たしかめるだけ。aibox にできないこと (privileged、devices、cap_add など) と知らないキーは、だまって飛ばさずに断る
use crate::yaml;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub type R<T> = Result<T, String>;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Restart {
    No,
    Always,
    /// 0 は何度でも
    OnFailure(u32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum When {
    Started,
    Healthy,
    Completed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Health {
    pub test: Vec<String>,
    pub interval: Duration,
    pub timeout: Duration,
    pub retries: u32,
    pub start_period: Duration,
    pub start_interval: Duration,
}

/// healthcheck の行: 書いてない、しない、する (test がなければ image のもの)
#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    Image,
    Off,
    On(Map<String, Value>),
}

#[derive(Debug)]
pub struct Service {
    pub name: String,
    pub image: String,
    /// build のあるもの: registry からは取らない (同じ名前の、よその image を動かさないように)
    pub build: bool,
    /// aibox の引数 (--image より前)
    pub args: Vec<String>,
    pub entrypoint: bool,
    /// init: false と書いてある (コマンドが中の 1 番。exec はできない)
    pub bare: bool,
    pub command: Vec<String>,
    /// -b の外のパス (なければ作るもの)。名前のついた volume なら、作ったときに image のそのパスの中身を写す
    pub made: Vec<(PathBuf, Option<String>)>,
    /// 環境 (引数には出さない)
    pub env: Vec<(String, String)>,
    /// ほかのサービスから見た名前
    pub names: Vec<String>,
    pub networks: Vec<String>,
    /// /etc/hosts に足すもの
    pub hosts: Vec<(String, String)>,
    pub restart: Restart,
    pub after: Vec<(String, When)>,
    pub check: Check,
    pub grace: Duration,
    /// ログの 1 つの大きさと、いくつ残すか (0 は残さない)
    pub log: (u64, u32),
}

impl Service {
    /// 起こしなおさなくても、いまのものが o のとおりか。見はり役だけが見るもの (restart、depends_on、止めるまでの時間、ログ) は
    /// ちがっていてもよい
    pub fn same(&self, o: &Service) -> bool {
        (&self.image, &self.args, self.bare, &self.command, &self.env) == (&o.image, &o.args, o.bare, &o.command, &o.env)
            && (&self.names, &self.networks, &self.hosts, &self.check) == (&o.names, &o.networks, &o.hosts, &o.check)
    }
}

#[derive(Debug)]
pub struct Project {
    pub name: String,
    /// ファイルにあるみなの名前 (起こさないものも)
    pub all: Vec<String>,
    pub services: Vec<Service>,
}

pub struct Options {
    pub files: Vec<PathBuf>,
    pub project: Option<String>,
    pub profiles: Vec<String>,
    /// 名前のついた volume の置き場 (PROJECT/volumes/NAME)
    pub data: PathBuf,
    /// 起こすサービス (空ならみな)。要るものもいっしょに
    pub only: Vec<String>,
}

const FILES: [&str; 4] = ["compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml"];

type Vars<'a> = &'a dyn Fn(&str) -> Option<String>;

pub fn load(o: &Options) -> R<Project> {
    let mut files = o.files.clone();
    if files.is_empty() {
        let f = FILES.iter().find(|f| Path::new(f).is_file()).ok_or(format!("no {} here (-f FILE)", FILES[1]))?;
        files.push(f.into());
        let (stem, ext) = f.rsplit_once('.').unwrap();
        files.extend([ext, if ext == "yml" { "yaml" } else { "yml" }].map(|e| PathBuf::from(format!("{stem}.override.{e}"))).into_iter().filter(|p| p.is_file()).take(1));
    }
    let dir = std::fs::canonicalize(&files[0]).map_err(|e| format!("{}: {e}", files[0].display()))?.parent().unwrap().to_path_buf();
    let host = |k: &str| std::env::var(k).ok();
    let dot = match std::fs::read_to_string(dir.join(".env")) {
        Ok(t) => dotenv(&t, &host).map_err(|e| format!(".env: {e}"))?.into_iter().filter_map(|(k, v)| Some((k, v?))).collect(),
        Err(_) => HashMap::new(),
    };
    let vars = |k: &str| host(k).or_else(|| dot.get(k).cloned());
    let mut all = Value::Null;
    for f in &files {
        let at = |e: String| format!("{}: {e}", f.display());
        let mut v = yaml::parse(&std::fs::read_to_string(f).map_err(|e| at(e.to_string()))?).map_err(at)?;
        expand(&mut v, &vars).map_err(at)?;
        for s in v["services"].as_object_mut().into_iter().flat_map(|m| m.values_mut()) {
            tidy(s);
        }
        all = merge(all, v, "");
    }
    project(&all, &dir, &vars, o)
}

// ---- 変数 ----

/// $VAR、${VAR}、${VAR:-x}、${VAR-x}、${VAR:?わけ}、${VAR:+x} をひろげる。$$ は $
fn subst(s: &str, vars: Vars) -> R<String> {
    let mut out = String::new();
    let mut s = s;
    while let Some(i) = s.find('$') {
        out.push_str(&s[..i]);
        s = &s[i + 1..];
        let word = |s: &str| s.bytes().take_while(|b| b.is_ascii_alphanumeric() || *b == b'_').count();
        if let Some(r) = s.strip_prefix('$') {
            out.push('$');
            s = r;
        } else if let Some(r) = s.strip_prefix('{') {
            let mut deep = 1;
            let end = r.bytes().position(|b| {
                deep += (b == b'{') as i32 - (b == b'}') as i32;
                deep == 0
            });
            let end = end.ok_or(format!("${{{r}: not closed"))?;
            let (name, rest) = r[..end].split_at(word(&r[..end]));
            s = &r[end + 1..];
            let (empty_too, op) = rest.strip_prefix(':').map_or((false, rest), |r| (true, r));
            let v = vars(name).filter(|v| !(empty_too && v.is_empty()));
            match (op.chars().next(), v) {
                _ if name.is_empty() => return Err(format!("${{{}}}: bad variable", &r[..end])),
                (None, v) if !empty_too => out.push_str(&v.unwrap_or_default()),
                (Some('+'), v) => out.push_str(&if v.is_some() { subst(&op[1..], vars)? } else { String::new() }),
                (Some('-' | '?'), Some(v)) => out.push_str(&v),
                (Some('-'), None) => out.push_str(&subst(&op[1..], vars)?),
                (Some('?'), None) => return Err(format!("{name}: {}", if op.len() > 1 { &op[1..] } else { "not set" })),
                _ => return Err(format!("${{{}}}: bad variable", &r[..end])),
            }
        } else {
            let n = word(s);
            if n == 0 || s.as_bytes()[0].is_ascii_digit() {
                return Err("a lone $ (write $$)".to_string());
            }
            out.push_str(&vars(&s[..n]).unwrap_or_default());
            s = &s[n..];
        }
    }
    Ok(out + s)
}

fn expand(v: &mut Value, vars: Vars) -> R<()> {
    match v {
        Value::String(s) if s.contains('$') => *s = subst(s, vars).map_err(|e| format!("{s:?}: {e}"))?,
        Value::Array(a) => a.iter_mut().try_for_each(|v| expand(v, vars))?,
        Value::Object(m) => m.values_mut().try_for_each(|v| expand(v, vars))?,
        _ => {}
    }
    Ok(())
}

/// .env と env_file: K=V、# のコメント、'そのまま'、"\n と ${VAR} をひろげる" (何行でも)。K だけなら外の環境から (値は None)
fn dotenv(text: &str, vars: Vars) -> R<Vec<(String, Option<String>)>> {
    let mut out: Vec<(String, Option<String>)> = vec![];
    let mut lines = text.lines().enumerate();
    while let Some((n, l)) = lines.next() {
        let at = |e: &str| format!("line {}: {e}", n + 1);
        let l = l.trim_start();
        let l = l.strip_prefix("export ").unwrap_or(l).trim_start();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let Some((k, v)) = l.split_once('=') else {
            out.push((l.trim_end().to_string(), None));
            continue;
        };
        let k = k.trim_end();
        if k.is_empty() || k.contains(char::is_whitespace) {
            return Err(at("bad name"));
        }
        let mut v = v.trim_start().to_string();
        let find = |k: &str| out.iter().rev().find(|(n, _)| n == k).and_then(|(_, v)| v.clone()).or_else(|| vars(k));
        let val = match v.chars().next().filter(|q| "\"'".contains(*q)) {
            Some(q) => {
                let end = loop {
                    let mut skip = false;
                    let e = v[1..].char_indices().find(|&(_, c)| {
                        let hit = c == q && !skip;
                        skip = q == '"' && c == '\\' && !skip;
                        hit
                    });
                    match (e, lines.next_if_open(e.is_none())) {
                        (Some((i, _)), _) => break i + 1,
                        (None, Some(l)) => v = format!("{v}\n{l}"),
                        (None, None) => return Err(at("a quote is not closed")),
                    }
                };
                let body = &v[1..end];
                if q == '\'' {
                    body.to_string()
                } else {
                    // \$ は $ のまま (ひろげない)
                    let mut s = String::new();
                    let mut it = body.chars();
                    while let Some(c) = it.next() {
                        match (c, if c == '\\' { it.next() } else { None }) {
                            ('\\', Some('n')) => s.push('\n'),
                            ('\\', Some('r')) => s.push('\r'),
                            ('\\', Some('t')) => s.push('\t'),
                            ('\\', Some('$')) => s.push_str("$$"),
                            ('\\', Some(c @ ('"' | '\\'))) => s.push(c),
                            ('\\', Some(c)) => s.extend(['\\', c]),
                            (c, _) => s.push(c),
                        }
                    }
                    subst(&s, &find).map_err(|e| at(&e))?
                }
            }
            None => {
                let end = v.char_indices().find(|&(i, c)| c == '#' && (i == 0 || v[..i].ends_with(char::is_whitespace))).map_or(v.len(), |(i, _)| i);
                subst(v[..end].trim_end(), &find).map_err(|e| at(&e))?
            }
        };
        out.push((k.to_string(), Some(val)));
    }
    Ok(out)
}

trait NextIf<'a> {
    fn next_if_open(&mut self, open: bool) -> Option<&'a str>;
}

impl<'a> NextIf<'a> for std::iter::Enumerate<std::str::Lines<'a>> {
    fn next_if_open(&mut self, open: bool) -> Option<&'a str> {
        if open { self.next().map(|(_, l)| l) } else { None }
    }
}

// ---- 重ねる ----

/// 短い書きかたを、長いほうに (重ねられるように)
fn tidy(s: &mut Value) {
    let Some(m) = s.as_object_mut() else { return };
    for k in ["environment", "labels", "sysctls"] {
        if let Some(Value::Array(a)) = m.get(k) {
            let map = a.iter().filter_map(|e| e.as_str()).map(|e| e.split_once('=').map_or((e.into(), Value::Null), |(k, v)| (k.into(), v.into()))).collect();
            m.insert(k.into(), Value::Object(map));
        }
    }
    for (k, v) in [("depends_on", json!({"condition": "service_started"})), ("networks", Value::Null)] {
        if let Some(Value::Array(a)) = m.get(k) {
            let map = a.iter().filter_map(|e| e.as_str()).map(|e| (e.to_string(), v.clone())).collect();
            m.insert(k.into(), Value::Object(map));
        }
    }
    for k in ["env_file", "tmpfs"] {
        if let Some(v) = m.get(k).filter(|v| v.is_string() || v.is_object()).cloned() {
            m.insert(k.into(), json!([v]));
        }
    }
}

/// b を a の上に: map は中まで、list は足す (コマンドの list は入れかえる)
fn merge(a: Value, b: Value, key: &str) -> Value {
    match (a, b) {
        (Value::Object(mut a), Value::Object(b)) => {
            for (k, v) in b {
                let old = a.remove(&k).unwrap_or(Value::Null);
                a.insert(k.clone(), merge(old, v, &k));
            }
            Value::Object(a)
        }
        (Value::Array(mut a), Value::Array(b)) if !matches!(key, "command" | "entrypoint" | "test") => {
            for v in b {
                if !a.contains(&v) {
                    a.push(v);
                }
            }
            Value::Array(a)
        }
        (a, Value::Null) => a,
        (_, b) => b,
    }
}

// ---- サービス ----

fn text(v: &Value) -> R<String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Null => Ok(String::new()),
        _ => Err("expected a word".into()),
    }
}

fn list(v: &Value) -> R<Vec<String>> {
    v.as_array().ok_or("expected a list")?.iter().map(text).collect()
}

fn map(v: &Value) -> R<&Map<String, Value>> {
    v.as_object().ok_or_else(|| "expected KEY: VALUE".to_string())
}

fn yes(v: &Value) -> R<bool> {
    match v.as_str().map(str::to_ascii_lowercase).as_deref() {
        Some("true" | "yes" | "on") => Ok(true),
        Some("false" | "no" | "off") => Ok(false),
        _ => Err("expected true or false".into()),
    }
}

/// 1m30s、500ms、10s
pub fn duration(s: &str) -> R<Duration> {
    let bad = || format!("{s}: bad duration (30s, 1m30s, 500ms)");
    let (mut t, mut r) = (0.0, s);
    while !r.is_empty() {
        let n = r.bytes().take_while(|b| b.is_ascii_digit() || *b == b'.').count();
        let u = r[n..].bytes().take_while(u8::is_ascii_alphabetic).count();
        let v: f64 = r[..n].parse().map_err(|_| bad())?;
        t += v * match &r[n..n + u] {
            "h" => 3600.0,
            "m" => 60.0,
            "s" => 1.0,
            "ms" => 1e-3,
            "us" => 1e-6,
            _ => return Err(bad()),
        };
        r = &r[n + u..];
    }
    Duration::try_from_secs_f64(t).ok().filter(|_| !s.is_empty()).ok_or_else(bad)
}

/// シェルのように語に分ける ('...'、"..."、\x)
fn words(s: &str) -> R<Vec<String>> {
    let (mut out, mut cur, mut quote) = (vec![], None::<String>, None);
    let mut it = s.chars();
    while let Some(c) = it.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('\''), c) => cur.get_or_insert_default().push(c),
            (Some(_), '\\') => match it.next() {
                Some(c @ ('"' | '\\' | '$' | '`')) => cur.get_or_insert_default().push(c),
                Some(c) => cur.get_or_insert_default().extend(['\\', c]),
                None => {}
            },
            (Some(_), c) => cur.get_or_insert_default().push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                cur.get_or_insert_default();
            }
            (None, '\\') => cur.get_or_insert_default().extend(it.next()),
            (None, c) if c.is_whitespace() => out.extend(cur.take()),
            (None, c) => cur.get_or_insert_default().push(c),
        }
    }
    if quote.is_some() {
        return Err("a quote is not closed".into());
    }
    out.extend(cur);
    Ok(out)
}

fn command(v: &Value) -> R<Vec<String>> {
    if v.is_array() { list(v) } else { words(&text(v)?) }
}

pub fn health(m: &Map<String, Value>) -> R<Health> {
    let mut h = Health { test: vec![], interval: Duration::from_secs(30), timeout: Duration::from_secs(30), retries: 3, start_period: Duration::ZERO, start_interval: Duration::from_secs(5) };
    for (k, v) in m {
        let time = || duration(&text(v)?).map_err(|e| format!("{k}: {e}"));
        match k.as_str() {
            "test" => {
                h.test = match v {
                    Value::Array(_) => list(v)?,
                    _ => vec!["CMD-SHELL".into(), text(v)?],
                }
            }
            "interval" => h.interval = time()?.max(Duration::from_millis(100)),
            "timeout" => h.timeout = time()?.max(Duration::from_millis(100)),
            "start_period" => h.start_period = time()?,
            "start_interval" => h.start_interval = time()?.max(Duration::from_millis(100)),
            "retries" => h.retries = text(v)?.parse().map_err(|_| "retries: expected a number")?,
            "disable" => {}
            _ => return Err(format!("{k}: not supported")),
        }
    }
    h.test = match h.test.first().map(String::as_str) {
        Some("CMD") if h.test.len() > 1 => h.test.split_off(1),
        Some("CMD-SHELL") if h.test.len() == 2 => vec!["/bin/sh".into(), "-c".into(), h.test.pop().unwrap()],
        None => vec![],
        _ => return Err("test: expected [CMD, ...], [CMD-SHELL, ...] or a command".into()),
    };
    Ok(h)
}

/// ports の 1 つ (短いのも長いのも) を、-p の形に
fn port(v: &Value) -> R<Vec<String>> {
    if let Some(m) = v.as_object() {
        for k in m.keys() {
            if !matches!(k.as_str(), "target" | "published" | "host_ip" | "protocol" | "mode" | "name" | "app_protocol") {
                return Err(format!("{k}: not supported"));
            }
        }
        let g = |k: &str| m.get(k).map(text).transpose();
        let ip = g("host_ip")?.map_or(String::new(), |ip| ip + ":");
        let (h, c, p) = (g("published")?.unwrap_or_default(), g("target")?.unwrap_or_default(), g("protocol")?.unwrap_or("tcp".into()));
        return port(&json!(format!("{ip}{h}:{c}/{p}")));
    }
    let s = text(v)?;
    let (t, proto) = s.split_once('/').unwrap_or((&s, "tcp"));
    let tail = match proto {
        "tcp" => "",
        "udp" => "/udp",
        _ => return Err(format!("{s}: only tcp and udp")),
    };
    let (left, inner) = t.rsplit_once(':').ok_or(format!("{s}: write HOST:{t}"))?;
    let (ip, host) = left.rsplit_once(':').map_or((None, left), |(i, h)| (Some(i), h));
    let bad = || format!("{s}: bad port");
    if ip.is_some_and(|ip| ip.parse::<std::net::Ipv4Addr>().is_err()) {
        return Err(format!("{s}: only IPv4 addresses"));
    }
    let range = |r: &str| -> R<(u16, u16)> {
        let (a, b) = r.split_once('-').unwrap_or((r, r));
        let (a, b): (u16, u16) = (a.parse().map_err(|_| bad())?, b.parse().map_err(|_| bad())?);
        if a == 0 || a > b { Err(bad()) } else { Ok((a, b)) }
    };
    let ((ha, hb), (ca, cb)) = (range(host)?, range(inner)?);
    if hb - ha != cb - ca {
        return Err(bad());
    }
    Ok((0..=hb - ha).map(|i| format!("{}{}:{}{tail}", ip.map_or(String::new(), |i| format!("{i}:")), ha + i, ca + i)).collect())
}

struct At<'a> {
    dir: &'a Path,
    volumes: PathBuf,
}

impl At<'_> {
    /// 外のパス (compose.yml のあるディレクトリから)
    fn host(&self, p: &str) -> R<PathBuf> {
        let home = || std::env::var("HOME").map_err(|_| "~: no HOME".to_string());
        Ok(match p.strip_prefix('~') {
            Some(r) if r.is_empty() || r.starts_with('/') => PathBuf::from(home()? + r),
            _ => self.dir.join(p.strip_prefix("./").unwrap_or(p)),
        })
    }

    /// volumes の 1 つ: (外のパス, 中のパス, 読むだけ, image の中身を写さない) か tmpfs の引数
    fn volume(&self, service: &str, v: &Value) -> R<Result<(PathBuf, String, bool, bool), String>> {
        let named = |n: &str| self.volumes.join(n.trim_matches('/').replace('/', "_"));
        if let Some(m) = v.as_object() {
            let g = |k: &str| m.get(k).map(text).transpose();
            for (k, v) in m {
                if !matches!(k.as_str(), "type" | "source" | "target" | "read_only" | "tmpfs" | "bind" | "volume" | "consistency") {
                    return Err(format!("{k}: not supported"));
                }
                if k == "volume" && !v["subpath"].is_null() {
                    return Err("volume.subpath: not supported".into());
                }
            }
            let (src, dst) = (g("source")?.unwrap_or_default(), g("target")?.ok_or("no target")?);
            let ro = m.get("read_only").map(yes).transpose()?.unwrap_or(false);
            return Ok(match g("type")?.as_deref() {
                Some("bind") => Ok((self.host(&src)?, dst, ro, true)),
                Some("volume") | None => Ok((if src.is_empty() { named(&format!("{service}{dst}")) } else { named(&src) }, dst, ro, v["volume"]["nocopy"].as_str() == Some("true"))),
                Some("tmpfs") => {
                    let o: Vec<String> = ["size", "mode"].iter().filter_map(|k| m["tmpfs"][k].as_str().map(|v| format!("{k}={v}"))).collect();
                    Err(if o.is_empty() { dst } else { format!("{dst}:{}", o.join(",")) })
                }
                Some(t) => return Err(format!("type {t}: not supported")),
            });
        }
        let s = text(v)?;
        let p: Vec<&str> = s.split(':').collect();
        let (src, dst, opts) = match p[..] {
            [d] => (named(&format!("{service}{d}")), d, ""),
            [s, d] | [s, d, _] => (if s.starts_with(['.', '/', '~']) { self.host(s)? } else { named(s) }, d, p.get(2).copied().unwrap_or("")),
            _ => return Err(format!("{s}: bad volume")),
        };
        if !dst.starts_with('/') || opts.split(',').any(|o| !matches!(o, "" | "ro" | "rw" | "z" | "Z" | "cached" | "delegated" | "consistent" | "nocopy")) {
            return Err(format!("{s}: bad volume"));
        }
        let has = |k: &str| opts.split(',').any(|o| o == k);
        Ok(Ok((src, dst.to_string(), has("ro"), has("nocopy"))))
    }
}

/// 分けた NET では、いつもこのとおりのもの
fn known_sysctl(k: &str, v: &str) -> bool {
    let off = ["send_redirects", "accept_redirects", "secure_redirects", "accept_source_route", "accept_ra", "forwarding", "ip_forward", "enabled"];
    let last = k.rsplit('.').next().unwrap_or("");
    let net = k.starts_with("net.ipv4.") || k.starts_with("net.ipv6.conf.") || k == "net.mptcp.enabled";
    net && ((v == "0" && off.contains(&last)) || matches!(k, "net.ipv4.ping_group_range" | "net.ipv4.ip_unprivileged_port_start") || last == "disable_ipv6")
}

fn service(name: &str, m: &Map<String, Value>, top: &Value, at: &At, vars: Vars) -> R<Service> {
    let mut s = Service {
        name: name.into(),
        image: String::new(),
        build: m.contains_key("build"),
        args: vec![],
        entrypoint: false,
        bare: false,
        command: vec![],
        made: vec![],
        env: vec![],
        names: vec![name.into()],
        networks: vec!["default".into()],
        hosts: vec![],
        restart: Restart::No,
        after: vec![],
        check: Check::Image,
        grace: Duration::from_secs(10),
        log: (10 << 20, 2),
    };
    let mut env: Vec<(String, String)> = vec![];
    let put = |env: &mut Vec<(String, String)>, k: &str, v: String| {
        env.retain(|e| e.0 != k);
        env.push((k.into(), v));
    };
    let mut binds: BTreeMap<String, (PathBuf, bool, bool)> = BTreeMap::new();
    let mut entry = vec![];
    let mut mode = None;
    // env_file より environment が勝つ
    if let Some(files) = m.get("env_file") {
        for f in files.as_array().ok_or("env_file: expected a list")? {
            let p = if f.is_object() { text(&f["path"])? } else { text(f)? };
            let need = f.get("required").map(yes).transpose()?.unwrap_or(true);
            let raw = f["format"].as_str() == Some("raw");
            match std::fs::read_to_string(at.host(&p)?) {
                Ok(t) if raw => t.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once('=')).for_each(|(k, v)| put(&mut env, k, v.into())),
                Ok(t) => {
                    for (k, v) in dotenv(&t, vars).map_err(|e| format!("{p}: {e}"))? {
                        if let Some(v) = v.or_else(|| vars(&k)) {
                            put(&mut env, &k, v);
                        }
                    }
                }
                Err(e) if need => return Err(format!("env_file: {p}: {e}")),
                Err(_) => {}
            }
        }
    }
    for (k, v) in m {
        let arg = |s: &mut Service, o: &str, v: String| s.args.extend([o.to_string(), v]);
        let r: R<()> = (|| {
            match k.as_str() {
                "image" => s.image = text(v)?,
                "env_file" | "build" => {}
                "environment" => {
                    for (k, v) in map(v)? {
                        if let Some(v) = if v.is_null() { vars(k) } else { Some(text(v)?) } {
                            put(&mut env, k, v);
                        }
                    }
                }
                "command" => s.command = command(v)?,
                "entrypoint" if !v.is_null() => (s.entrypoint, entry) = (true, command(v)?),
                "entrypoint" => {}
                "user" => arg(&mut s, "-u", text(v)?),
                "working_dir" => arg(&mut s, "--workdir", text(v)?),
                "hostname" => {
                    s.names.push(text(v)?);
                    arg(&mut s, "--hostname", text(v)?)
                }
                "container_name" => s.names.push(text(v)?),
                "stop_signal" => arg(&mut s, "--stop-signal", text(v)?),
                "stop_grace_period" => s.grace = duration(&text(v)?)?,
                "init" if yes(v)? => s.args.push("--init".into()),
                "init" => s.bare = true,
                "restart" => {
                    let t = text(v)?;
                    s.restart = match t.split_once(':').unwrap_or((&t, "0")) {
                        ("no", _) => Restart::No,
                        ("always" | "unless-stopped", _) => Restart::Always,
                        ("on-failure", n) => Restart::OnFailure(n.parse().map_err(|_| format!("{t}: bad value"))?),
                        _ => return Err(format!("{t}: bad value")),
                    }
                }
                "ports" => {
                    for p in v.as_array().ok_or("expected a list")? {
                        port(p)?.into_iter().for_each(|p| arg(&mut s, "-p", p));
                    }
                }
                "volumes" => {
                    for v in v.as_array().ok_or("expected a list")? {
                        match at.volume(name, v)? {
                            Ok((src, dst, ro, plain)) => _ = binds.insert(dst.trim_end_matches('/').to_string(), (src, ro, plain)),
                            Err(t) => arg(&mut s, "--tmpfs", t),
                        }
                    }
                }
                "secrets" | "configs" => {
                    for c in v.as_array().ok_or("expected a list")? {
                        let src = if c.is_object() { text(&c["source"])? } else { text(c)? };
                        let file = top[k.as_str()][&src]["file"].as_str().ok_or(format!("{src}: no file: in {k}"))?;
                        let dst = c["target"].as_str().unwrap_or(&src);
                        let dst = if dst.starts_with('/') { dst.to_string() } else { format!("{}/{dst}", if k == "secrets" { "/run/secrets" } else { "" }) };
                        binds.insert(dst, (at.host(file)?, true, true));
                    }
                }
                "tmpfs" => list(v)?.into_iter().for_each(|t| arg(&mut s, "--tmpfs", t)),
                "mem_limit" => arg(&mut s, "-m", text(v)?),
                "pids_limit" if text(v)? != "-1" => arg(&mut s, "--pids-limit", text(v)?),
                "cpus" => arg(&mut s, "--cpus", text(v)?),
                "blkio_config" => {
                    for (k, v) in map(v)? {
                        let o = match k.as_str() {
                            "device_read_bps" | "device_write_bps" | "device_read_iops" | "device_write_iops" => format!("--{}", k.replace('_', "-")),
                            _ => return Err(format!("{k}: not supported")),
                        };
                        for d in v.as_array().ok_or("expected a list")? {
                            arg(&mut s, &o, format!("{}:{}", text(&d["path"])?, text(&d["rate"])?));
                        }
                    }
                }
                "deploy" => {
                    for (k, v) in map(v)? {
                        match k.as_str() {
                            "resources" => {
                                for (k, v) in v["limits"].as_object().into_iter().flatten() {
                                    let o = match k.as_str() {
                                        "memory" => "-m",
                                        "pids" => "--pids-limit",
                                        "cpus" => "--cpus",
                                        _ => return Err(format!("resources.limits.{k}: not supported")),
                                    };
                                    arg(&mut s, o, text(v)?);
                                }
                            }
                            "replicas" if text(v)? == "1" => {}
                            "labels" => {}
                            _ => return Err(format!("{k}: not supported")),
                        }
                    }
                }
                "ulimits" => {
                    for (k, v) in map(v)? {
                        let l = if v.is_object() { format!("{}:{}", text(&v["soft"])?, text(&v["hard"])?) } else { text(v)? };
                        arg(&mut s, "--ulimit", format!("{k}={l}"));
                    }
                }
                "healthcheck" => {
                    let h = map(v)?;
                    let none = h.get("test").is_some_and(|t| t[0] == "NONE") || h.get("disable").map(yes).transpose()?.unwrap_or(false);
                    s.check = if none { Check::Off } else { Check::On(h.clone()) };
                    if !none {
                        health(h)?;
                    }
                }
                "depends_on" => {
                    for (d, how) in map(v)? {
                        for k in map(how)?.keys() {
                            if !matches!(k.as_str(), "condition" | "required" | "restart") {
                                return Err(format!("{d}.{k}: not supported"));
                            }
                        }
                        let when = match how["condition"].as_str() {
                            Some("service_started") | None => When::Started,
                            Some("service_healthy") => When::Healthy,
                            Some("service_completed_successfully") => When::Completed,
                            Some(c) => return Err(format!("{c}: bad condition")),
                        };
                        let there = top["services"].get(d).is_some();
                        if !there && how.get("required").map(yes).transpose()?.unwrap_or(true) {
                            return Err(format!("{d}: no such service"));
                        }
                        if there {
                            s.after.push((d.clone(), when));
                        }
                    }
                }
                "networks" => {
                    s.networks = map(v)?.keys().cloned().collect();
                    for (n, c) in map(v)? {
                        for (k, v) in c.as_object().into_iter().flatten() {
                            match k.as_str() {
                                "aliases" => s.names.extend(list(v)?),
                                "priority" => {}
                                _ => return Err(format!("{n}.{k}: not supported")),
                            }
                        }
                    }
                }
                "network_mode" => {
                    mode = Some(match text(v)?.as_str() {
                        m @ ("host" | "none") => m.to_string(),
                        "bridge" => "out".into(),
                        m => return Err(format!("{m}: not supported")),
                    });
                    s.networks = vec![];
                }
                "extra_hosts" => {
                    let l: Vec<String> = if let Some(m) = v.as_object() { m.iter().map(|(k, v)| Ok(format!("{k}={}", text(v)?))).collect::<R<_>>()? } else { list(v)? };
                    for h in l {
                        let (n, ip) = h.split_once(['=', ':']).ok_or(format!("{h}: expected NAME:IP"))?;
                        ip.parse::<std::net::IpAddr>().map_err(|_| format!("{h}: expected NAME:IP"))?;
                        s.hosts.push((ip.into(), n.into()));
                    }
                }
                "logging" => {
                    match v["driver"].as_str() {
                        Some("json-file" | "local") | None => {}
                        Some("none") => s.log = (0, 0),
                        Some(d) => return Err(format!("driver {d}: not supported")),
                    }
                    for (k, v) in v["options"].as_object().into_iter().flatten() {
                        let bad = || format!("options.{k}: bad value");
                        match k.as_str() {
                            "max-size" => s.log.0 = crate::cage::bytes(&text(v)?).filter(|&n| n >= 1024).ok_or_else(bad)?,
                            "max-file" => s.log.1 = text(v)?.parse().ok().filter(|&n| n >= 1).ok_or_else(bad)?,
                            _ => {}
                        }
                    }
                }
                // いつもつく守り。ゆるめる頼みは聞かない
                "security_opt" => {
                    for o in list(v)? {
                        if !matches!(o.as_str(), "no-new-privileges:true" | "no-new-privileges" | "no-new-privileges=true" | "apparmor:docker-default" | "apparmor=docker-default") {
                            return Err(format!("{o}: not supported"));
                        }
                    }
                }
                "cap_drop" => _ = list(v)?,
                "cap_add" => {
                    // 1024 より下のポートは、cap がなくても listen できる
                    if let Some(c) = list(v)?.iter().find(|c| !matches!(c.as_str(), "NET_BIND_SERVICE" | "CAP_NET_BIND_SERVICE")) {
                        return Err(format!("{c}: aibox gives no capabilities"));
                    }
                }
                "privileged" if yes(v)? => return Err("aibox gives no capabilities".into()),
                "ipc" if matches!(v.as_str(), Some("private" | "none")) => {}
                "sysctls" => {
                    for (k, v) in map(v)? {
                        if !known_sysctl(k, &text(v)?) {
                            return Err(format!("{k}: not supported"));
                        }
                    }
                }
                "x-aios" => {
                    for (k, v) in map(v)? {
                        match k.as_str() {
                            "allow" | "link" => list(v)?.into_iter().for_each(|a| arg(&mut s, &format!("--{k}"), a)),
                            _ => return Err(format!("{k}: not supported (allow, link)")),
                        }
                    }
                }
                "pull_policy" if matches!(v.as_str(), Some("missing" | "if_not_present" | "build")) => {}
                "pull_policy" if v.as_str() == Some("never") => s.build = true,
                // 根はいつも読むだけ、swap はいつもなし、ほかは動きかたを変えないもの
                "read_only" | "memswap_limit" | "privileged" | "expose" | "labels" | "annotations" | "profiles" | "tty" | "stdin_open" | "mem_reservation" | "shm_size" | "pids_limit" | "platform" => {}
                k if k.starts_with("x-") => {}
                _ => return Err("not supported".into()),
            }
            Ok(())
        })();
        r.map_err(|e| format!("{k}: {e}"))?;
    }
    if s.image.is_empty() {
        return Err("no image (aibox does not build: make the image, and name it with image:)".into());
    }
    if s.entrypoint {
        // --entrypoint は 1 語。のこりはコマンドの前に
        let mut it = entry.into_iter();
        s.args.extend(["--entrypoint".into(), it.next().ok_or("entrypoint: empty")?]);
        s.command = it.chain(std::mem::take(&mut s.command)).collect();
    }
    let internal = !s.networks.is_empty() && s.networks.iter().all(|n| top["networks"][n]["internal"].as_str() == Some("true"));
    if let Some(m) = mode.or(internal.then(|| "none".into())) {
        s.args.extend(["--net".into(), m]);
    }
    for (dst, (src, ro, plain)) in binds {
        let named = src.starts_with(&at.volumes);
        // 名前のついた volume の、ディスクの上限 (Docker の local の driver_opts の size)
        let size = src.file_name().filter(|_| named).and_then(|n| top["volumes"][n.to_str()?]["driver_opts"]["size"].as_str());
        let opts: Vec<String> = ro.then(|| "ro".into()).into_iter().chain(size.map(|n| format!("size={n}"))).collect();
        s.args.extend(["-b".into(), format!("{}:{dst}{}{}", src.display(), if opts.is_empty() { "" } else { ":" }, opts.join(","))]);
        if !ro || named {
            s.made.push((src, (named && !plain).then_some(dst)));
        }
    }
    if !s.args.iter().any(|a| a == "--hostname") {
        s.args.extend(["--hostname".into(), name.into()]);
    }
    s.env = env;
    Ok(s)
}

fn project(v: &Value, dir: &Path, vars: Vars, o: &Options) -> R<Project> {
    for (k, v) in map(v).map_err(|_| "not a compose file")? {
        match k.as_str() {
            "services" | "name" | "version" | "secrets" | "configs" => {}
            "networks" | "volumes" => {
                for (n, c) in v.as_object().into_iter().flatten() {
                    for (key, v) in c.as_object().into_iter().flatten() {
                        let ok = match (k.as_str(), key.as_str()) {
                            (_, "external") => !yes(v)?,
                            ("networks", "driver") => v == "bridge",
                            ("volumes", "driver") => v == "local",
                            ("networks", "ipam" | "internal" | "enable_ipv6" | "attachable") => true,
                            (_, "name" | "labels") => true,
                            ("networks", "driver_opts") => true,
                            ("volumes", "driver_opts") => {
                                let m = v.as_object().map(|m| m.iter()).into_iter().flatten();
                                for (o, v) in m {
                                    match o.as_str() {
                                        "size" if v.as_str().and_then(crate::cage::bytes).is_some_and(|n| n >= crate::volume::LEAST) => {}
                                        "size" => return Err(format!("{k}.{n}.driver_opts.size: 1m or more, like 10g")),
                                        o => return Err(format!("{k}.{n}.driver_opts.{o}: not supported (size is)")),
                                    }
                                }
                                true
                            }
                            _ => false,
                        };
                        if !ok {
                            return Err(format!("{k}.{n}.{key}: not supported"));
                        }
                    }
                }
            }
            k if k.starts_with("x-") => {}
            _ => return Err(format!("{k}: not supported")),
        }
    }
    let name = o.project.clone().or_else(|| vars("COMPOSE_PROJECT_NAME")).or_else(|| v["name"].as_str().map(String::from));
    let name = name.unwrap_or_else(|| dir.file_name().map_or(String::new(), |n| n.to_string_lossy().to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric() || "-_".contains(*c)).collect()));
    if name.is_empty() || name.len() > 63 || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b)) || name.starts_with(['-', '_']) {
        return Err(format!("{name:?}: bad project name (a-z, 0-9, - and _): use -p NAME"));
    }
    let at = At { dir, volumes: o.data.join(&name).join("volumes") };
    let mut services = vec![];
    for (n, s) in map(&v["services"]).map_err(|_| "no services")? {
        if n.is_empty() || !n.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) || n.starts_with('.') {
            return Err(format!("services.{n}: bad name"));
        }
        let m = map(s).map_err(|e| format!("services.{n}: {e}"))?;
        let profiles = m.get("profiles").map(list).transpose()?.unwrap_or_default();
        if !profiles.is_empty() && !o.only.contains(n) && !profiles.iter().any(|p| o.profiles.contains(p)) {
            continue;
        }
        let s = service(n, m, v, &at, vars).map_err(|e| format!("services.{n}.{e}"))?;
        for net in s.networks.iter().filter(|net| *net != "default" && v["networks"].get(net).is_none()) {
            return Err(format!("services.{n}.networks: {net}: not in networks"));
        }
        services.push(s);
    }
    // 起こすものと、それに要るもの
    let find = |n: &str| services.iter().position(|s: &Service| s.name == n).ok_or(format!("{n}: no such service"));
    let mut todo = if o.only.is_empty() { (0..services.len()).collect() } else { o.only.iter().map(|n| find(n)).collect::<R<Vec<_>>>()? };
    let mut want = vec![false; services.len()];
    while let Some(i) = todo.pop() {
        if !std::mem::replace(&mut want[i], true) {
            for (d, _) in &services[i].after {
                todo.push(find(d).map_err(|e| format!("services.{}.depends_on: {e}", services[i].name))?);
            }
        }
    }
    let mut it = want.into_iter();
    services.retain(|_| it.next().unwrap());
    // 輪になっていないか
    let mut done: Vec<&str> = vec![];
    while done.len() < services.len() {
        let next: Vec<&str> = services.iter().filter(|s| !done.contains(&s.name.as_str()) && s.after.iter().all(|(d, _)| done.contains(&d.as_str()))).map(|s| s.name.as_str()).collect();
        if next.is_empty() {
            let left: Vec<&str> = services.iter().map(|s| s.name.as_str()).filter(|n| !done.contains(n)).collect();
            return Err(format!("depends_on goes round: {}", left.join(", ")));
        }
        done.extend(next);
    }
    if services.is_empty() {
        return Err("no services".into());
    }
    Ok(Project { name, all: map(&v["services"])?.keys().cloned().collect(), services })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(k: &str) -> Option<String> {
        match k {
            "A" => Some("a".into()),
            "E" => Some(String::new()),
            _ => None,
        }
    }

    #[test]
    fn variables() {
        for (s, want) in [("$A-${A}", "a-a"), ("$$A", "$A"), ("${E:-x}${E-y}${N-z}", "xz"), ("${N:-${A}b}", "ab"), ("${A:+yes}${N:+no}", "yes"), ("${N}", "")] {
            assert_eq!(subst(s, &vars).unwrap(), want, "{s}");
        }
        assert_eq!(subst("${N:?set it}", &vars).unwrap_err(), "N: set it");
        assert!(subst("a$", &vars).is_err());
    }

    #[test]
    fn env_files() {
        let t = "# c\nA1=x # said\nexport B=\"l1\\nl2 $A \\$A\"\nC='$A #'\nD=a#b\nF=${A1}y\nG\nH=\"two\nlines\"\nI=\n";
        let v = dotenv(t, &vars).unwrap();
        let get = |k: &str| v.iter().find(|e| e.0 == k).unwrap().1.clone();
        assert_eq!(get("A1").unwrap(), "x");
        assert_eq!(get("B").unwrap(), "l1\nl2 a $A");
        assert_eq!(get("C").unwrap(), "$A #");
        assert_eq!(get("D").unwrap(), "a#b");
        assert_eq!(get("F").unwrap(), "xy");
        assert_eq!(get("G"), None);
        assert_eq!(get("H").unwrap(), "two\nlines");
        assert_eq!(get("I").unwrap(), "");
        assert!(dotenv("A='x", &vars).is_err());
    }

    #[test]
    fn words_ports_and_times() {
        assert_eq!(words(r#"node --x "a b" 'c d'e \" """#).unwrap(), ["node", "--x", "a b", "c de", "\"", ""]);
        assert_eq!(port(&json!("127.0.0.1:80-81:8080-8081")).unwrap(), ["127.0.0.1:80:8080", "127.0.0.1:81:8081"]);
        assert_eq!(port(&json!({"target": "80", "published": "8080"})).unwrap(), ["8080:80"]);
        assert_eq!(port(&json!({"target": "53", "published": "53", "protocol": "udp"})).unwrap(), ["53:53/udp"]);
        assert!(port(&json!("53:53/sctp")).is_err());
        assert!(port(&json!("80")).is_err());
        assert_eq!(duration("1m30s").unwrap(), Duration::from_secs(90));
        assert!(duration("5").is_err());
    }

    fn load_text(files: &[&str]) -> R<Project> {
        let mut all = Value::Null;
        for t in files {
            let mut v = yaml::parse(t)?;
            expand(&mut v, &vars)?;
            v["services"].as_object_mut().into_iter().flat_map(|m| m.values_mut()).for_each(tidy);
            all = merge(all, v, "");
        }
        project(&all, Path::new("/p/My.App"), &vars, &Options { files: vec![], project: None, profiles: vec![], data: "/d".into(), only: vec![] })
    }

    #[test]
    fn a_project() {
        let base = "
services:
  db:
    image: pg:1
    volumes: [./data/:/var/lib/pg/, cache:/c:ro]
    healthcheck: {test: \"ok $$X\", interval: 5s, retries: 20}
    environment: [A, K=v]
    read_only: true
    cap_drop: [ALL]
    stop_grace_period: 1m
  web:
    image: web:1
    build: .
    command: serve --all 'x y'
    entrypoint: [/bin/run, now]
    ports: ['127.0.0.1:80:8080']
    depends_on: {db: {condition: service_healthy}}
    networks: [default, edge]
    deploy: {resources: {limits: {cpus: '0.5'}}}
    blkio_config: {device_write_bps: [{path: /d, rate: 10mb}], device_read_iops: [{path: /dev/sda, rate: 100}]}
networks: {edge: }
volumes: {cache: {driver_opts: {size: 10g}}}
";
        let over = "
services:
  web:
    restart: on-failure:3
    environment: {K: w}
    ports: ['81:8080']
    user: '1:1'
";
        let p = load_text(&[base, over]).unwrap();
        assert_eq!(p.name, "myapp");
        let (db, web) = (&p.services[0], &p.services[1]);
        assert_eq!(db.env, [("A".into(), "a".into()), ("K".into(), "v".to_string())]);
        assert_eq!(db.args, ["-b", "/d/myapp/volumes/cache:/c:ro,size=10g", "-b", "/p/My.App/data/:/var/lib/pg", "--hostname", "db"]);
        assert_eq!(db.grace, Duration::from_secs(60));
        let Check::On(h) = &db.check else { panic!() };
        assert_eq!(health(h).unwrap().test, ["/bin/sh", "-c", "ok $X"]);
        assert_eq!(web.args, ["--device-read-iops", "/dev/sda:100", "--device-write-bps", "/d:10mb", "--cpus", "0.5", "-p", "127.0.0.1:80:8080", "-p", "81:8080", "-u", "1:1", "--entrypoint", "/bin/run", "--hostname", "web"]);
        assert_eq!(web.command, ["now", "serve", "--all", "x y"]);
        assert_eq!((web.restart, web.build, &web.after[..]), (Restart::OnFailure(3), true, &[("db".into(), When::Healthy)][..]));
    }

    #[test]
    fn what_it_cannot_do_is_an_error() {
        for (t, e) in [
            ("privileged: true", "services.a.privileged: aibox gives no capabilities"),
            ("cap_add: [SYS_ADMIN]", "services.a.cap_add: SYS_ADMIN"),
            ("devices: [/dev/sda]", "services.a.devices: not supported"),
            ("security_opt: ['seccomp:unconfined']", "services.a.security_opt: seccomp:unconfined"),
            ("depends_on: [b]", "services.a.depends_on: b: no such service"),
            ("depends_on: [a]", "depends_on goes round: a"),
            ("sysctls: {kernel.shmmax: '1'}", "services.a.sysctls: kernel.shmmax"),
            ("networks: [x]", "services.a.networks: x: not in networks"),
        ] {
            let got = load_text(&[&format!("services:\n  a:\n    image: i\n    {t}\n")]).unwrap_err();
            assert!(got.starts_with(e), "{t}: {got}");
        }
    }
}
