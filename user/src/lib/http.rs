// 小さな HTTP/1.1 クライアント (GET だけ)。Content-Length / chunked / 切断まで、リダイレクト、プロキシ (CONNECT) に対応。
// download はメモリにためずにファイルへ書き、切れたら Range で続きから取る
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

#[path = "base64.rs"]
mod base64;
use base64::base64;

pub struct Url<'a> {
    pub scheme: &'a str,
    pub host: &'a str,
    pub port: u16,
    pub path: &'a str,
}

pub fn parse_url(url: &str) -> io::Result<Url<'_>> {
    let bad = || io::Error::new(io::ErrorKind::InvalidInput, format!("bad url: {}", url));
    let (scheme, rest) = url.split_once("://").ok_or_else(bad)?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let default = match scheme {
        "http" => 80,
        "https" => 443,
        _ => return Err(bad()),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| bad())?),
        None => (hostport, default),
    };
    Ok(Url { scheme, host, port, path })
}

/// url を取れなかった (e) わけを調べる命令: aios net SCHEME://HOST。相手が HTTP の番号で答えているとき (404 など) は、つながって
/// いるので、いらない
#[allow(dead_code)]
pub fn why(url: &str, e: &dyn std::fmt::Display) -> Option<String> {
    let u = parse_url(url).ok()?;
    let answered = e.to_string().rsplit_once("HTTP ").is_some_and(|(_, c)| c.len() == 3 && c.parse::<u16>().is_ok());
    let site = &url[..url.len() - u.path.len().min(url.len() - url.find("://")? - 3)];
    (!answered && std::path::Path::new("/usr/bin/aios").exists()).then(|| format!("aios net {}/", site.trim_end_matches('/')))
}

/// 中身を out へ (Content-Length / chunked / 切断まで)。書いたバイト数
fn read_body_to(r: &mut impl BufRead, headers: &[(String, String)], out: &mut dyn Write) -> io::Result<u64> {
    let h = |k: &str| headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str());
    let short = || io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed before the end of the body");
    if h("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        let mut total = 0;
        loop {
            let mut line = String::new();
            r.read_line(&mut line)?;
            let size = u64::from_str_radix(line.trim().split(';').next().unwrap_or(""), 16)
                .map_err(|_| io::Error::other("bad chunk size"))?;
            if size == 0 {
                return Ok(total);
            }
            if io::copy(&mut r.by_ref().take(size), out)? < size {
                return Err(short());
            }
            total += size;
            let mut crlf = String::new();
            r.read_line(&mut crlf)?;
        }
    } else if let Some(len) = h("content-length").and_then(|v| v.parse::<u64>().ok()) {
        if io::copy(&mut r.by_ref().take(len), out)? < len {
            return Err(short());
        }
        Ok(len)
    } else {
        io::copy(r, out)
    }
}

pub type Headers = Vec<(String, String)>;

/// 要求を送って、応答の頭まで読む。(status, headers, 中身の読み手)。from > 0 なら Range: bytes=from-。
/// extra はほかのヘッダー (Accept があれば */* のかわりに)
fn send(url: &Url, stream: Box<dyn ReadWrite>, from: u64, extra: &[(String, String)]) -> io::Result<(u16, Headers, BufReader<Box<dyn ReadWrite>>)> {
    let mut r = BufReader::new(stream);
    let host = if (url.scheme, url.port) == ("http", 80) || (url.scheme, url.port) == ("https", 443) {
        url.host.to_string()
    } else {
        format!("{}:{}", url.host, url.port)
    };
    let range = if from > 0 { format!("Range: bytes={}-\r\n", from) } else { String::new() };
    let mut more = String::new();
    if !extra.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept")) {
        more.push_str("Accept: */*\r\n");
    }
    for (k, v) in extra {
        more.push_str(&format!("{}: {}\r\n", k, v));
    }
    write!(
        r.get_mut(),
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: aipkg/0.1 (aios)\r\n{}{}Connection: close\r\n\r\n",
        url.path, host, more, range
    )?;
    r.get_mut().flush()?;
    let mut status = String::new();
    r.read_line(&mut status)?;
    let code = status.split_whitespace().nth(1).and_then(|c| c.parse().ok()).ok_or_else(|| io::Error::other("bad response"))?;
    let mut headers = vec![];
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    Ok((code, headers, r))
}

pub type Connector = fn(&Url) -> io::Result<Box<dyn ReadWrite>>;

pub trait ReadWrite: Read + Write {}
impl<T: Read + Write> ReadWrite for T {}

/// url のホストへの TCP。https_proxy / http_proxy (all_proxy, no_proxy も) があれば
/// そのプロキシに CONNECT してトンネルを作る (curl や pacman と同じ環境変数)
pub fn tcp(url: &Url) -> io::Result<TcpStream> {
    let s = match proxy_for(url) {
        Some(p) => connect_via(&p, url)?,
        None => connect(url.host, url.port)?,
    };
    s.set_read_timeout(Some(Duration::from_secs(60)))?;
    Ok(s)
}

/// 返事のないアドレスは 10 秒であきらめて、つぎへ。みなだめなら、もう 1 周 (待ちつづけると、ap がわけも言わずに止まる)
fn connect(host: &str, port: u16) -> io::Result<TcpStream> {
    let addrs: Vec<_> = (host, port).to_socket_addrs()?.collect();
    let mut last = io::Error::other("no address");
    for a in addrs.iter().chain(&addrs) {
        match TcpStream::connect_timeout(a, Duration::from_secs(10)) {
            Ok(s) => return Ok(s),
            Err(e) => last = io::Error::new(e.kind(), format!("{} ({}): {}", host, a, e)),
        }
    }
    Err(last)
}

fn env_any(names: &[&str]) -> Option<String> {
    names.iter().find_map(|n| std::env::var(n).ok()).filter(|v| !v.is_empty())
}

/// 使うプロキシの URL (no_proxy に当たれば None)
pub fn proxy_for(url: &Url) -> Option<String> {
    let p = if url.scheme == "https" {
        env_any(&["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"])
    } else {
        env_any(&["http_proxy", "all_proxy", "ALL_PROXY"])
    }?;
    let no = env_any(&["no_proxy", "NO_PROXY"]).unwrap_or_default();
    let host = url.host.trim_start_matches('[').trim_end_matches(']');
    let skip = no.split(',').map(str::trim).filter(|d| !d.is_empty()).any(|d| {
        let d = d.trim_start_matches('.');
        d == "*" || host == d || host.ends_with(&format!(".{}", d))
    });
    (!skip).then_some(p)
}

/// http://[user:pass@]host:port のプロキシ: (user:pass、host、port)
pub fn proxy_parts(proxy: &str) -> io::Result<(Option<&str>, &str, u16)> {
    let rest = proxy.split_once("://").map_or(proxy, |(_, r)| r);
    let rest = rest.trim_end_matches('/');
    let (auth, hostport) = match rest.rsplit_once('@') {
        Some((a, h)) => (Some(a), h),
        None => (None, rest),
    };
    Ok(match hostport.rsplit_once(':') {
        // user:pass は、しくじりの文に出さない
        Some((h, p)) => (auth, h, p.parse().map_err(|_| io::Error::other(format!("bad proxy: {}", hostport)))?),
        None => (auth, hostport, 80),
    })
}

/// プロキシに CONNECT host:port を送る
fn connect_via(proxy: &str, url: &Url) -> io::Result<TcpStream> {
    let (auth, ph, pp) = proxy_parts(proxy)?;
    let mut s = connect(ph, pp)?;
    s.set_read_timeout(Some(Duration::from_secs(60)))?;
    let target = format!("{}:{}", url.host, url.port);
    let mut req = format!("CONNECT {t} HTTP/1.1\r\nHost: {t}\r\nUser-Agent: aipkg/0.1 (aios)\r\n", t = target);
    if let Some(a) = auth {
        req.push_str(&format!("Proxy-Authorization: Basic {}\r\n", base64(a.as_bytes())));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes())?;
    // 応答の頭だけを 1 バイトずつ読む (その後ろは TLS なので読みすぎない)
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if s.read(&mut b)? == 0 || head.len() > 16 * 1024 {
            return Err(io::Error::other("proxy closed the connection"));
        }
        head.push(b[0]);
    }
    let status = String::from_utf8_lossy(&head);
    let code = status.split_whitespace().nth(1).unwrap_or("");
    if code != "200" {
        return Err(io::Error::other(format!("proxy {}:{}: CONNECT {}: {}", ph, pp, target, status.lines().next().unwrap_or(""))));
    }
    Ok(s)
}

/// url を開いて (リダイレクトをたどって) 応答の頭まで。https は tls で包む。extra のヘッダーは、ほかのホストへ
/// リダイレクトしたら Authorization を落とす (registry の blob は CDN へ行く: そこへ鍵を見せない)
fn open(url: &str, tls: Option<Connector>, from: u64, extra: &[(String, String)]) -> io::Result<(u16, Headers, BufReader<Box<dyn ReadWrite>>, String)> {
    let mut url = url.to_string();
    let mut extra = extra.to_vec();
    for _ in 0..5 {
        let u = parse_url(&url)?;
        let stream: Box<dyn ReadWrite> = match u.scheme {
            "http" => Box::new(tcp(&u)?),
            _ => match tls {
                Some(c) => c(&u)?,
                None => return Err(io::Error::other("https is not supported")),
            },
        };
        let (code, headers, r) = send(&u, stream, from, &extra)?;
        if matches!(code, 301 | 302 | 303 | 307 | 308) {
            let loc = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("location")).map(|(_, v)| v.clone());
            let loc = loc.ok_or_else(|| io::Error::other("redirect without location"))?;
            let next = if loc.starts_with("http") { loc } else { format!("{}://{}:{}{}", u.scheme, u.host, u.port, loc) };
            if parse_url(&next).map_or(true, |n| (n.scheme, n.host, n.port) != (u.scheme, u.host, u.port)) {
                extra.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
            }
            url = next;
            continue;
        }
        return Ok((code, headers, r, url));
    }
    Err(io::Error::other("too many redirects"))
}

/// ヘッダーをつけて GET し、(status, headers, 中身) を返す (200 でなくても。registry の 401 の WWW-Authenticate を見る)
#[allow(dead_code)]
pub fn get_with(url: &str, tls: Option<Connector>, extra: &[(String, String)]) -> io::Result<(u16, Headers, Vec<u8>)> {
    let (code, headers, mut r, _) = open(url, tls, 0, extra)?;
    let mut body = Vec::new();
    read_body_to(&mut r, &headers, &mut body)?;
    Ok((code, headers, body))
}

/// url を GET して中身を返す (小さいもの用。大きいものは download)
pub fn get(url: &str, tls: Option<Connector>) -> io::Result<Vec<u8>> {
    let (code, headers, mut r, url) = open(url, tls, 0, &[])?;
    if code != 200 {
        return Err(io::Error::other(format!("{}: HTTP {}", url, code)));
    }
    let mut body = Vec::new();
    read_body_to(&mut r, &headers, &mut body)?;
    Ok(body)
}

/// 書いたバイト数を数えて progress(合わせて何バイト目か) を呼ぶ
struct Count<'a, W: Write> {
    w: W,
    n: u64,
    progress: &'a mut dyn FnMut(u64, u64),
    total: u64,
}

impl<W: Write> Write for Count<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let k = self.w.write(buf)?;
        self.n += k as u64;
        (self.progress)(self.n, self.total);
        Ok(k)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

/// 続きから (Range) 取るとき、サーバーのものが前と同じかを見る印 (If-Range): 強い ETag か、なければ Last-Modified
fn validator(headers: &Headers) -> Option<String> {
    let get = |name: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone());
    get("etag").filter(|t| t.starts_with('"')).or_else(|| get("last-modified"))
}

/// 206 の Content-Range が from から始まるか
fn starts_at(headers: &Headers, from: u64) -> bool {
    let range = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-range"));
    range.and_then(|(_, v)| v.trim_start_matches("bytes").trim().split('-').next()?.parse().ok()) == Some(from)
}

/// url を path へ、メモリにためずに書く。途中は path.part に置き、切れたら続きから (Range) 取りなおす。サーバーのものが
/// あいだに変わっていれば (path.part.tag に置いた印でくらべる)、はじめから。
/// 進むたびに progress(書けたバイト数, 全体のバイト数 (わからなければ 0)) を呼ぶ。ディスクに届いてから path に置く
#[allow(dead_code)]
pub fn download(url: &str, tls: Option<Connector>, path: &str, progress: &mut dyn FnMut(u64, u64)) -> io::Result<()> {
    get_to(url, tls, &[], path, (true, false), progress)
}

/// download と同じだが、ディスクに届くのを待たない。使う前にいつも sha256 をくらべるもの (aipkg のパッケージ) に:
/// 途中で電源が切れて中身が欠けても、合わずに取りなおす。遅い USB のディスクでは、待つのが数分になることがあった
#[allow(dead_code)]
pub fn download_checked_later(url: &str, tls: Option<Connector>, path: &str, progress: &mut dyn FnMut(u64, u64)) -> io::Result<()> {
    get_to(url, tls, &[], path, (false, true), progress)
}

#[allow(dead_code)]
/// download と同じだが、ヘッダーをつけて (registry の blob: Authorization。中身は digest でくらべる)
pub fn download_with(url: &str, tls: Option<Connector>, extra: &[(String, String)], path: &str, progress: &mut dyn FnMut(u64, u64)) -> io::Result<()> {
    get_to(url, tls, extra, path, (true, true), progress)
}

/// checked: あとで中身を sha256 でくらべるので、同じものかわからなくても (サーバーが印をくれない) 続きから取ってよい
fn get_to(url: &str, tls: Option<Connector>, extra: &[(String, String)], path: &str, (sync, checked): (bool, bool), progress: &mut dyn FnMut(u64, u64)) -> io::Result<()> {
    use std::fs::{self, OpenOptions};
    let part = format!("{}.part", path);
    let tag = format!("{}.tag", part);
    let mut last = io::Error::other("download failed");
    for _ in 0..5 {
        let mut have = fs::metadata(&part).map_or(0, |m| m.len());
        let mut extra = extra.to_vec();
        match fs::read_to_string(&tag) {
            Ok(t) if have > 0 && !t.contains(['\r', '\n']) => extra.push(("If-Range".into(), t)),
            _ if checked => {}
            _ => have = 0,
        }
        let (code, headers, mut r, u) = match open(url, tls, have, &extra) {
            Ok(x) => x,
            Err(e) => {
                last = e;
                continue;
            }
        };
        let mut f = match code {
            // 続きから
            206 if starts_at(&headers, have) => OpenOptions::new().append(true).open(&part)?,
            200 => {
                let f = fs::File::create(&part)?;
                match validator(&headers) {
                    Some(t) => fs::write(&tag, t)?,
                    None => drop(fs::remove_file(&tag)),
                }
                f
            }
            // 範囲の外: .part がおかしいので、はじめから
            206 | 416 => {
                fs::remove_file(&part)?;
                last = io::Error::other(format!("{}: HTTP {}", u, code));
                continue;
            }
            // サーバーの一時的なエラーはやりなおす
            500..=599 => {
                last = io::Error::other(format!("{}: HTTP {}", u, code));
                continue;
            }
            c => return Err(io::Error::other(format!("{}: HTTP {}", u, c))),
        };
        // 続きからなら、すでにあるところから数える
        let base = if code == 206 { have } else { 0 };
        let len = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.parse::<u64>().ok());
        let total = len.map_or(0, |l| base + l);
        let mut w = Count { w: io::BufWriter::with_capacity(64 * 1024, &mut f), n: base, progress: &mut *progress, total };
        let res = read_body_to(&mut r, &headers, &mut w).and_then(|_| w.flush());
        drop(w);
        match res {
            Ok(()) => {
                if sync {
                    f.sync_all()?;
                }
                let _ = fs::remove_file(&tag);
                return fs::rename(&part, path);
            }
            // 切れた: 書けたところまで残して、続きから
            Err(e) => last = e,
        }
    }
    Err(last)
}
