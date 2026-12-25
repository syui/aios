// compose.yml を読むための、小さな YAML (使われる形だけ): 段組みの map と list、[a, b] と {a: b}、"..." と '...'、| と > の文、
// & と * (アンカー)、<< (まぜる)、コメント。値はみな文字 (数や true のまま読まない: 1.0 も 0644 も書いたとおり)、空と null と ~ は null。
// ここにない形 (? のキー、!tag、いくつもの文書) は、行の番号をつけて断る
use serde_json::{Map, Value};
use std::collections::HashMap;

type R<T> = Result<T, String>;

struct Yaml<'a> {
    lines: Vec<&'a str>,
    at: usize,
    anchors: HashMap<String, Value>,
    depth: usize,
}

pub fn parse(text: &str) -> R<Value> {
    let mut y = Yaml { lines: text.lines().collect(), at: 0, anchors: HashMap::new(), depth: 0 };
    let v = match y.peek()? {
        Some((n, _)) => y.block(n)?,
        None => Value::Null,
    };
    match y.peek()? {
        Some(_) => Err(y.err("unexpected indentation")),
        None => Ok(v),
    }
}

/// 文字の外のコメントを落とす (# は、はじめか空白のあとだけ)
fn bare(l: &str) -> &str {
    let (mut quote, mut prev, mut skip) = (None, ' ', false);
    for (i, c) in l.char_indices() {
        match quote {
            Some('"') if skip => skip = false,
            Some('"') if c == '\\' => skip = true,
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '#' && prev.is_whitespace() => return l[..i].trim_end(),
            // 'it''s' の '' は、閉じてまた開く
            None if (c == '"' || c == '\'') && (prev.is_whitespace() || "[{,:".contains(prev) || (c, prev) == ('\'', '\'')) => quote = Some(c),
            None => {}
        }
        prev = c;
    }
    l.trim_end()
}

/// 「キー: のこり」に分ける
fn key(s: &str) -> Option<(String, &str)> {
    if let Some(q) = s.chars().next().filter(|c| "\"'".contains(*c)) {
        let end = s[1..].find(q)? + 1;
        let rest = s[end + 1..].trim_start().strip_prefix(':')?;
        return Some((s[1..end].to_string(), rest.trim()));
    }
    if s.starts_with(['[', '{', '&', '*', '!', '|', '>', '%', '@']) {
        return None;
    }
    let i = s.find(": ").or_else(|| s.ends_with(':').then(|| s.len() - 1))?;
    Some((s[..i].trim().to_string(), s[i + 1..].trim()))
}

fn dash(s: &str) -> bool {
    s == "-" || s.starts_with("- ")
}

fn plain(s: &str) -> Value {
    if matches!(s, "" | "~" | "null") { Value::Null } else { Value::String(s.to_string()) }
}

impl<'a> Yaml<'a> {
    fn err(&self, what: &str) -> String {
        format!("line {}: {}", (self.at + 1).min(self.lines.len()), what)
    }

    /// つぎの中身のある行: (字下げ, 中身)
    fn peek(&mut self) -> R<Option<(usize, &'a str)>> {
        while let Some(l) = self.lines.get(self.at) {
            let s = bare(l);
            let t = s.trim_start_matches(' ');
            if t.starts_with('\t') {
                return Err(self.err("a tab in the indentation"));
            }
            if !(t.is_empty() || t == "---") {
                return Ok(Some((s.len() - t.len(), t)));
            }
            self.at += 1;
        }
        Ok(None)
    }

    fn block(&mut self, indent: usize) -> R<Value> {
        self.depth += 1;
        if self.depth > 64 {
            return Err(self.err("too deep"));
        }
        let Some((_, first)) = self.peek()? else { return Ok(Value::Null) };
        let v = if dash(first) {
            self.list(indent)
        } else if key(first).is_some() {
            self.map(indent)
        } else {
            self.at += 1;
            self.value(first, indent)
        };
        self.depth -= 1;
        v
    }

    fn list(&mut self, indent: usize) -> R<Value> {
        let mut out = vec![];
        while let Some((n, s)) = self.peek()?.filter(|(n, s)| *n == indent && dash(s)) {
            let rest = s[1..].trim_start();
            if key(rest).is_some() || dash(rest) {
                // 「- a: b」: のこりを、深いところの段とみる
                let inner = n + (s.len() - rest.len());
                out.push(self.inline(rest, inner)?);
                continue;
            }
            self.at += 1;
            out.push(self.value(rest, indent)?);
        }
        Ok(Value::Array(out))
    }

    /// いまの行の rest からはじまる段 (字下げは inner)
    fn inline(&mut self, rest: &'a str, inner: usize) -> R<Value> {
        if dash(rest) {
            return Err(self.err("a list in a list on one line"));
        }
        let mut m = Map::new();
        let (k, v) = key(rest).ok_or_else(|| self.err("expected KEY: VALUE"))?;
        self.at += 1;
        let v = self.value(v, inner)?;
        self.put(&mut m, k, v)?;
        self.rest_of(m, inner)
    }

    fn map(&mut self, indent: usize) -> R<Value> {
        self.rest_of(Map::new(), indent)
    }

    fn rest_of(&mut self, mut m: Map<String, Value>, indent: usize) -> R<Value> {
        while let Some((_, s)) = self.peek()?.filter(|(n, _)| *n == indent) {
            let Some((k, v)) = key(s) else { return Err(self.err("expected KEY: VALUE")) };
            self.at += 1;
            let v = self.value(v, indent)?;
            self.put(&mut m, k, v)?;
        }
        if self.peek()?.is_some_and(|(n, _)| n > indent) {
            return Err(self.err("unexpected indentation"));
        }
        // <<: もう書いてあるキーが勝つ (list なら、先のものが勝つ)
        if let Some(from) = m.remove("<<") {
            for f in if let Value::Array(a) = from { a } else { vec![from] } {
                let Value::Object(f) = f else { return Err(self.err("<< needs a map")) };
                for (k, v) in f {
                    m.entry(k).or_insert(v);
                }
            }
        }
        Ok(Value::Object(m))
    }

    fn put(&self, m: &mut Map<String, Value>, k: String, v: Value) -> R<()> {
        match m.insert(k.clone(), v) {
            Some(_) => Err(self.err(&format!("{k} is written twice"))),
            None => Ok(()),
        }
    }

    /// キーか - のあとの値。空なら、もっと深い段 (map の下の list は同じ深さでもよい)
    fn value(&mut self, s: &'a str, indent: usize) -> R<Value> {
        if let Some(r) = s.strip_prefix('&') {
            let (name, rest) = r.split_once(' ').unwrap_or((r, ""));
            let v = self.value(rest.trim(), indent)?;
            self.anchors.insert(name.to_string(), v.clone());
            return Ok(v);
        }
        if let Some(n) = s.strip_prefix('*') {
            return self.anchors.get(n).cloned().ok_or_else(|| self.err(&format!("no anchor &{n}")));
        }
        if s.starts_with(['!', '?', '%', '@', '`']) {
            return Err(self.err(&format!("{s}: not supported")));
        }
        if s.is_empty() {
            return match self.peek()? {
                Some((n, _)) if n > indent => self.block(n),
                Some((n, t)) if n == indent && dash(t) => {
                    let after_dash = self.lines[..self.at].iter().rev().find(|l| !bare(l).is_empty()).is_some_and(|l| dash(bare(l).trim_start()) && key(bare(l).trim_start()).is_none());
                    if after_dash { Ok(Value::Null) } else { self.list(n) }
                }
                _ => Ok(Value::Null),
            };
        }
        if s.starts_with(['|', '>']) {
            return self.text(s, indent);
        }
        if s.starts_with(['[', '{', '"', '\'']) {
            // 閉じるまで、つぎの行もつなぐ
            let mut all = s.to_string();
            loop {
                let mut f = Flow { s: &all, y: self };
                match f.item() {
                    Ok(v) if f.s.trim().is_empty() => return Ok(v),
                    Ok(_) => return Err(self.err("something after the value")),
                    Err(e) if e.is_empty() => {}
                    Err(e) => return Err(self.err(&e)),
                }
                let Some((_, l)) = self.peek()? else { return Err(self.err("not closed")) };
                self.at += 1;
                all = format!("{all} {l}");
            }
        }
        // ふつうの文字は、深い行がつづけば空白でつなぐ
        let mut all = s.to_string();
        while let Some((n, l)) = self.peek()?.filter(|(n, _)| *n > indent) {
            if key(l).is_some() || dash(l) {
                return Err(format!("line {}: unexpected indentation ({n})", self.at + 1));
            }
            self.at += 1;
            all = format!("{all} {l}");
        }
        Ok(plain(&all))
    }

    /// | (そのまま) と > (行をつなぐ)。- は終わりの改行なし、+ はみな残す
    fn text(&mut self, head: &str, indent: usize) -> R<Value> {
        let (fold, keep) = (head.starts_with('>'), &head[1..]);
        if !matches!(keep, "" | "-" | "+") {
            return Err(self.err(&format!("{head}: not supported")));
        }
        let mut out: Vec<&str> = vec![];
        let mut width = None;
        while let Some(l) = self.lines.get(self.at) {
            let n = l.len() - l.trim_start_matches(' ').len();
            if l.trim().is_empty() {
                out.push("");
            } else if n > indent && width.is_none_or(|w| n >= w) {
                out.push(&l[*width.get_or_insert(n)..]);
            } else {
                break;
            }
            self.at += 1;
        }
        let blank = out.iter().rev().take_while(|l| l.is_empty()).count();
        let mut s = out[..out.len() - blank].join(if fold { " " } else { "\n" });
        s.push_str(match keep {
            "-" => "",
            "+" => &"\n\n\n\n\n\n\n\n"[..(blank + 1).min(8)],
            _ => "\n",
        });
        Ok(Value::String(s))
    }
}

/// [a, b]、{a: b}、"..."、'...' (1 行につないだもの)。足りなければ空のエラー
struct Flow<'a, 'b, 'c> {
    s: &'a str,
    y: &'b Yaml<'c>,
}

impl Flow<'_, '_, '_> {
    fn eat(&mut self, c: char) -> bool {
        self.s = self.s.trim_start();
        match self.s.strip_prefix(c) {
            Some(r) => {
                self.s = r;
                true
            }
            None => false,
        }
    }

    fn item(&mut self) -> R<Value> {
        if self.eat('[') {
            let mut out = vec![];
            while !self.eat(']') {
                out.push(self.item()?);
                self.sep(']')?;
            }
            return Ok(Value::Array(out));
        }
        if self.eat('{') {
            let mut m = Map::new();
            while !self.eat('}') {
                let Value::String(k) = self.item()? else { return Err("a key must be a word".into()) };
                let v = if self.eat(':') { self.item()? } else { Value::Null };
                m.insert(k, v);
                self.sep('}')?;
            }
            return Ok(Value::Object(m));
        }
        if self.eat('"') {
            let mut out = String::new();
            let mut it = self.s.char_indices();
            while let Some((i, c)) = it.next() {
                match c {
                    '"' => {
                        self.s = &self.s[i + 1..];
                        return Ok(Value::String(out));
                    }
                    '\\' => match it.next().ok_or(String::new())?.1 {
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        'r' => out.push('\r'),
                        '0' => out.push('\0'),
                        c @ ('"' | '\\' | '/' | ' ') => out.push(c),
                        c => return Err(format!("\\{c}: not supported")),
                    },
                    c => out.push(c),
                }
            }
            return Err(String::new());
        }
        if self.eat('\'') {
            let mut out = String::new();
            loop {
                let i = self.s.find('\'').ok_or(String::new())?;
                out.push_str(&self.s[..i]);
                self.s = &self.s[i + 1..];
                match self.s.strip_prefix('\'') {
                    Some(r) => {
                        out.push('\'');
                        self.s = r;
                    }
                    None => return Ok(Value::String(out)),
                }
            }
        }
        self.s = self.s.trim_start();
        if self.s.is_empty() {
            return Err(String::new());
        }
        let end = self.s.char_indices().find(|&(i, c)| ",]}".contains(c) || (c == ':' && self.s[i + 1..].starts_with([' ', '}', ','])) || (c == ':' && i + 1 == self.s.len())).map_or(self.s.len(), |(i, _)| i);
        let w = self.s[..end].trim();
        self.s = &self.s[end..];
        match w.strip_prefix('*') {
            Some(n) => self.y.anchors.get(n).cloned().ok_or_else(|| format!("no anchor &{n}")),
            None => Ok(plain(w)),
        }
    }

    fn sep(&mut self, end: char) -> R<()> {
        if self.eat(',') || self.s.starts_with(end) {
            Ok(())
        } else if self.s.is_empty() {
            Err(String::new())
        } else {
            Err(format!("expected , or {end} at {}", self.s))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_shapes_of_compose_files() {
        let v = parse(
            r#"# top
x-a: &a
  one: "1"   # said
  two: 2
x-b: &b
  <<: *a
  two: 22
services:
  db:
    <<: [*b, {three: 3}]
    image: "x/y:1@sha256:ab"
    cap_drop: [ALL]
    ports:
    - 2582:3000
    - "127.0.0.1:8080:80"
    test: ["CMD", "sh", "-c",
           'it''s # not a comment']
    env:
      URL: http://a:80/#frag
      EMPTY:
      NUL: null
      V: 1.0
    volumes:
      - type: bind
        source: ./a
      - ./b:/b:ro
    script: |
      # kept
      a: b

      c
    long: >-
      one
      two
"#,
        )
        .unwrap();
        let s = &v["services"]["db"];
        assert_eq!((&s["one"], &s["two"], &s["three"]), (&json!("1"), &json!("22"), &json!("3")));
        assert_eq!(s["ports"], json!(["2582:3000", "127.0.0.1:8080:80"]));
        assert_eq!(s["test"], json!(["CMD", "sh", "-c", "it's # not a comment"]));
        assert_eq!(s["env"], json!({"URL": "http://a:80/#frag", "EMPTY": null, "NUL": null, "V": "1.0"}));
        assert_eq!(s["volumes"], json!([{"type": "bind", "source": "./a"}, "./b:/b:ro"]));
        assert_eq!((&s["script"], &s["long"]), (&json!("# kept\na: b\n\nc\n"), &json!("one two")));
        assert_eq!(v["x-a"], json!({"one": "1", "two": "2"}));
    }

    #[test]
    fn what_it_refuses_names_the_line() {
        for (t, e) in [
            ("a: 1\na: 2\n", "line 2: a is written twice"),
            ("a: *x\n", "line 1: no anchor &x"),
            ("a: [1, 2\n", "line 1: not closed"),
            ("a: !tag x\n", "line 1: !tag x: not supported"),
            ("a:\n  b: 1\n c: 2\n", "line 3: unexpected indentation"),
        ] {
            assert!(parse(t).unwrap_err().starts_with(e.split(": ").next().unwrap()), "{t:?}: {:?}", parse(t));
        }
    }
}
