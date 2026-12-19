// aish --mcp のツール room: これからのツールを、みな aibox の部屋の中で動かす
// 部屋の中でも aish --mcp を 1 つ起こして (aibox shell NAME -- aish --mcp --json)、呼ばれたツールをそのまま渡す。
// cd も変数もうしろのジョブも、部屋のシェルに残る。room という引数を持つツール (vim、term: 画面の窓は部屋の外に
// しかない) は、こちらで動かして、いまの部屋と、そのディレクトリを教える
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;

pub const OUTSIDE: &str = "outside";

#[derive(Default)]
struct Place {
    /// 言われた部屋 (OUTSIDE なら、言われて外)。まだ言われていなければ空
    now: String,
    /// 部屋の中の aish。外に戻っても、ほかの部屋に行くまではつないでおく (シェルもジョブも残る)
    link: Option<Link>,
    /// 部屋の中のいまのディレクトリ (つなぎなおしたとき、そこに戻る)
    pwd: String,
}

struct Link {
    room: String,
    child: Child,
    w: ChildStdin,
    r: BufReader<ChildStdout>,
    n: u64,
    tools: Vec<String>,
}

static PLACE: Mutex<Place> = Mutex::new(Place { now: String::new(), link: None, pwd: String::new() });

fn with<T>(f: impl FnOnce(&mut Place) -> T) -> T {
    f(&mut PLACE.lock().unwrap_or_else(|e| e.into_inner()))
}

/// 言われた場所 (部屋の名前か OUTSIDE。まだなら空) と、部屋のディレクトリ
pub fn now() -> (String, String) {
    with(|p| (p.now.clone(), p.pwd.clone()))
}

/// ツールは部屋の中で動かすか
pub fn inside() -> bool {
    with(|p| !matches!(p.now.as_str(), "" | OUTSIDE))
}

/// 部屋の中の aish (外の時間切れで止めないように。入れかわるときは、終わるのを待つ)
pub fn pid() -> Option<i32> {
    with(|p| p.link.as_ref().map(|l| l.child.id() as i32))
}

/// fork した子で: 部屋との口を閉じる (持ったままだと、サーバーが終わっても部屋の aish が気づかない)
pub fn forget() {
    with(|p| p.link = None);
}

/// 入れかわったあとに、同じ部屋にいるように (つなぐのは、つぎに使うとき)
pub fn save() -> String {
    with(|p| json!([p.now, p.pwd]).to_string())
}

pub fn restore(t: &str) {
    if let Ok(Value::Array(v)) = serde_json::from_str(t) {
        let s = |i: usize| v.get(i).and_then(|x| x.as_str()).unwrap_or("").to_string();
        with(|p| (p.now, p.pwd) = (s(0), s(1)));
    }
}

/// 部屋のジョブが動いているか、まだ読まれていない (入れかわると、なくなる)
pub fn busy() -> bool {
    with(|p| p.link.as_mut().and_then(|l| l.tool("job", &json!({}))).is_some_and(|r| r["jobs"].as_array().is_some_and(|j| !j.is_empty())))
}

impl Link {
    fn open(room: &str, pwd: &str) -> Result<(Link, String), String> {
        if room.starts_with('-') || !room.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) {
            return Err("name: an aibox room (aibox ls)".into());
        }
        // 入れなかったわけ (部屋がないなど) は、aibox が標準エラーに書く
        let err = super::mcp::memfile("aish-room");
        let mut child = Command::new("aibox")
            .args(["shell", room, "--", "aish", "--mcp", "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(err.try_clone().map_err(|e| e.to_string())?)
            .spawn()
            .map_err(|e| format!("aibox: {}", e))?;
        let (w, r) = (child.stdin.take().unwrap(), BufReader::new(child.stdout.take().unwrap()));
        let mut l = Link { room: room.into(), child, w, r, n: 0, tools: vec![] };
        let hello = json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "aish", "version": env!("CARGO_PKG_VERSION") } });
        if l.ask("initialize", &hello).is_none() {
            let _ = l.child.wait();
            let (mut f, mut why) = (err, String::new());
            let _ = f.rewind().and_then(|_| f.read_to_string(&mut why));
            let why = why.trim();
            return Err(if why.is_empty() { format!("the aish in the room {} did not answer", room) } else { why.into() });
        }
        let all = l.ask("tools/list", &json!({})).unwrap_or_default();
        l.tools = all["tools"].as_array().into_iter().flatten().filter_map(|t| t["name"].as_str().map(String::from)).collect();
        let cd = if pwd.is_empty() { ":".into() } else { format!("cd {} 2>/dev/null", super::quote(pwd)) };
        let at = l.tool("run", &json!({ "cmd": cd })).unwrap_or_default();
        Ok((l, at["pwd"].as_str().unwrap_or("").into()))
    }

    /// 答え (つながりが切れたら None)
    fn ask(&mut self, method: &str, params: &Value) -> Option<Value> {
        self.n += 1;
        let q = json!({ "jsonrpc": "2.0", "id": self.n, "method": method, "params": params });
        self.w.write_all(format!("{}\n", q).as_bytes()).ok()?;
        loop {
            let mut line = String::new();
            if self.r.read_line(&mut line).ok()? == 0 {
                return None;
            }
            // ほかは知らせ (tools/list_changed など)
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && v["id"] == self.n
            {
                return Some(v["result"].clone());
            }
        }
    }

    fn tool(&mut self, name: &str, args: &Value) -> Option<Value> {
        self.ask("tools/call", &json!({ "name": name, "arguments": args })).map(|r| r["structuredContent"].clone())
    }
}

impl Place {
    /// room の中の aish (いなければ起こす)
    fn link(&mut self, room: &str) -> Result<&mut Link, String> {
        if let Some(l) = &mut self.link
            && l.room == room
            && matches!(l.child.try_wait(), Ok(None))
        {
            return Ok(self.link.as_mut().unwrap());
        }
        // 前の部屋のものを閉じて、終わるのを待つ (標準入力が閉じると終わる)
        if let Some(Link { child: mut c, w, r, room: was, .. }) = self.link.take() {
            drop((w, r));
            std::thread::spawn(move || c.wait());
            if was != room {
                self.pwd.clear();
            }
        }
        let (l, pwd) = Link::open(room, &self.pwd)?;
        self.pwd = pwd;
        Ok(self.link.insert(l))
    }
}

/// 部屋の中のツールを呼ぶ
pub fn call(name: &str, args: &Value) -> Value {
    with(|p| {
        let room = p.now.clone();
        let l = match p.link(&room) {
            Ok(l) => l,
            Err(e) => return json!({ "error": e }),
        };
        if !l.tools.iter().any(|t| t == name) {
            return json!({ "error": format!("{}: the aish in this room has no such tool (install its package there, or go outside with the tool room)", name) });
        }
        match l.tool(name, args) {
            Some(r) => {
                if let Some(d) = r["pwd"].as_str() {
                    p.pwd = d.into();
                }
                r
            }
            None => {
                p.link = None;
                json!({ "error": "the room was stopped (or the aish in it ended) before the answer came: this may be half done. The next call starts it again" })
            }
        }
    })
}

/// ツール room。tools は、こちらのツールの名前 (部屋の中で動くもの)
pub fn tool(name: &str, tools: &[String]) -> Value {
    if name.is_empty() {
        let list = Command::new("aibox").arg("ls").stdin(Stdio::null()).output();
        let text = list.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        let (room, pwd) = now();
        let at = json!({ "room": if room.is_empty() { OUTSIDE } else { &room }, "text": text });
        return if inside() { json!({ "room": at["room"], "pwd": pwd, "text": at["text"] }) } else { at };
    }
    if name == OUTSIDE {
        with(|p| p.now = OUTSIDE.into());
        return json!({ "room": OUTSIDE, "pwd": std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default() });
    }
    with(|p| match p.link(name) {
        Ok(l) => {
            let lacks: Vec<&String> = tools.iter().filter(|t| !l.tools.contains(t)).collect();
            let r = json!({ "room": name, "not_there": lacks });
            p.now = name.into();
            json!({ "room": r["room"], "pwd": p.pwd, "not_there": r["not_there"] })
        }
        Err(e) => json!({ "error": e }),
    })
}
