#![allow(dead_code)]
// Linux のコマンドの引数 (getopt_long と同じ読みかた): -fu X、-n5、--lines=5、--lines 5、-- と、ほかと重ならなければ --no-pag のような
// 途中までの名前も。知らないものは、だまって捨てずに断る (捨てると、--failed で元気なものまで出すような、ちがう答えになる)

/// 値のとりかた
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Val {
    No,
    Must,
    /// くっついているとき (-n5、--boot=1) だけ
    May,
    /// くっついているか、次が数 (-1、+5 も) か all なら
    Num,
}

/// (1 文字の名前。なければ '\0'、長い名前、値)
pub type Opt = (char, &'static str, Val);

/// ほどいたもの: (長い名前か 1 文字、値) と、のこり
pub type Got = (Vec<(String, Option<String>)>, Vec<String>);

fn number(s: &str) -> bool {
    s == "all" || s.trim_start_matches(['-', '+']).parse::<u64>().is_ok()
}

pub fn read(args: &[String], known: &[Opt]) -> Result<Got, String> {
    let (mut got, mut rest) = (vec![], vec![]);
    let mut it = args.iter().peekable();
    while let Some(a) = it.next() {
        if a == "--" {
            rest.extend(it.by_ref().cloned());
        } else if let Some(l) = a.strip_prefix("--") {
            let (name, mut v) = l.split_once('=').map_or((l, None), |(n, v)| (n, Some(v.to_string())));
            let near: Vec<&Opt> = known.iter().filter(|o| o.1.starts_with(name)).collect();
            let o = match (known.iter().find(|o| o.1 == name), &near[..]) {
                (Some(o), _) => o,
                (None, [o]) => *o,
                (None, []) => return Err(format!("unrecognized option '--{}'", name)),
                (None, many) => return Err(format!("option '--{}' is ambiguous; possibilities: {}", name, many.iter().map(|o| format!("'--{}'", o.1)).collect::<Vec<_>>().join(" "))),
            };
            match o.2 {
                Val::No if v.is_some() => return Err(format!("option '--{}' doesn't allow an argument", o.1)),
                Val::Must if v.is_none() => v = Some(it.next().cloned().ok_or(format!("option '--{}' requires an argument", o.1))?),
                Val::Num if v.is_none() => v = it.next_if(|n| number(n)).cloned(),
                _ => {}
            }
            got.push((o.1.to_string(), v));
        } else if let Some(mut s) = a.strip_prefix('-').filter(|s| !s.is_empty()) {
            while let Some(c) = s.chars().next() {
                s = &s[c.len_utf8()..];
                let o = known.iter().find(|o| o.0 == c && c != '\0').ok_or(format!("invalid option -- '{}'", c))?;
                let name = if o.1.is_empty() { c.to_string() } else { o.1.to_string() };
                let v = match o.2 {
                    Val::No => None,
                    _ if !s.is_empty() => Some(std::mem::take(&mut s).to_string()),
                    Val::Must => Some(it.next().cloned().ok_or(format!("option requires an argument -- '{}'", c))?),
                    Val::Num => it.next_if(|n| number(n)).cloned(),
                    Val::May => None,
                };
                got.push((name, v));
            }
        } else {
            rest.push(a.clone());
        }
    }
    Ok((got, rest))
}

/// * と ? と [] のある名前 (systemctl と journalctl のユニット)
pub fn glob(pat: &str, name: &str) -> bool {
    let c = |s: &str| std::ffi::CString::new(s).unwrap_or_default();
    unsafe { libc::fnmatch(c(pat).as_ptr(), c(name).as_ptr(), 0) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_getopt() {
        const K: &[Opt] = &[('u', "unit", Val::Must), ('n', "lines", Val::Num), ('f', "follow", Val::No), ('b', "boot", Val::May), ('\0', "no-pager", Val::No), ('\0', "no-legend", Val::No), ('x', "", Val::No)];
        let r = |s: &str| read(&s.split(' ').filter(|w| !w.is_empty()).map(String::from).collect::<Vec<_>>(), K);
        let ok = |s: &str| {
            let (g, rest) = r(s).unwrap();
            (g.iter().map(|(n, v)| format!("{}{}", n, v.as_ref().map_or(String::new(), |v| format!("={}", v)))).collect::<Vec<_>>().join(" "), rest.join(" "))
        };
        let two = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(ok("-fu sshd -n5"), two("follow unit=sshd lines=5", ""));
        assert_eq!(ok("-n 5 --unit sshd x"), two("lines=5 unit=sshd", "x"));
        assert_eq!(ok("-n --unit=sshd"), two("lines unit=sshd", ""));
        assert_eq!(ok("-n x -b y -b-1"), two("lines boot boot=-1", "x y"));
        assert_eq!(ok("--lines -- -f"), two("lines", "-f"));
        assert_eq!(ok("--no-p -x"), two("no-pager x", ""));
        for bad in ["--no", "--nosuch", "-q", "-u", "--unit", "--follow=1"] {
            assert!(r(bad).is_err(), "{}", bad);
        }
        assert!(glob("ssh*", "sshd.service") && !glob("ssh?", "sshd.service"));
    }
}
