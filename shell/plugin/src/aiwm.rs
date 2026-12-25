//! aiwm の画面: 口 ($XDG_RUNTIME_DIR/aiwm。desktop/src/lib/hand.rs) に頼む、端末に見えている字の場所、光るわく

use crate::{Value, aiterm, parse, s};
use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::time::Duration;

/// 字をかこむときの、左右のすきま (丸い角が、はじの字にかからないように。升目の幅よりせまく)
const ROOM: i32 = 6;

/// 口に頼む (何行でも)。答えは JSON
pub fn ask(lines: &str) -> Result<Value, String> {
    let path = aiterm::dir().join("aiwm");
    let talk = || {
        let mut c = UnixStream::connect(&path)?;
        c.set_read_timeout(Some(Duration::from_secs(5)))?;
        c.write_all(lines.as_bytes())?;
        c.shutdown(Shutdown::Write)?;
        let mut t = String::new();
        c.read_to_string(&mut t)?;
        Ok::<_, std::io::Error>(t)
    };
    let t = talk().map_err(|e| match e.kind() {
        ErrorKind::NotFound | ErrorKind::ConnectionRefused => format!("no aiwm desktop here ({}: a sandbox, a machine without a screen, or an older aiwm)", path.display()),
        _ => format!("aiwm: {}", e),
    })?;
    if t.starts_with("refused") {
        return Err("aiwm does not let a program in a sandbox (aibox) use the desktop".into());
    }
    let v = parse(&t).ok_or("aiwm: no answer")?;
    match v["error"].as_str() {
        Some(e) => Err(e.into()),
        None => Ok(v),
    }
}

/// 数の並び [x, y, ...]
pub fn ints<const N: usize>(v: &Value) -> Option<[i32; N]> {
    let v: Vec<i32> = v.as_array()?.iter().map(|n| n.as_f64().map(|n| n.round() as i32)).collect::<Option<_>>()?;
    v.try_into().ok()
}

/// 端末の中の字のあるところ (場所は、画面の画素)
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    /// 窓の id と、その aiterm の pid と、窓の場所
    pub win: String,
    pub pid: i64,
    pub of: [i32; 4],
    /// その字の [x, y, 幅, 高さ]
    pub at: [i32; 4],
}

/// 字 text が、画面に見えている端末 (aiterm) のどこにあるか。2 つ目は、聞けた端末の (窓の id)
pub fn places(text: &str) -> Result<(Vec<Place>, Vec<String>), String> {
    let see = ask("see\n")?;
    let (mut all, mut terms) = (vec![], vec![]);
    for name in std::fs::read_dir(aiterm::dir()).into_iter().flatten().flatten().filter_map(|e| Some(e.file_name().to_str()?.strip_prefix("aiterm.")?.to_string())) {
        let Ok(said) = aiterm::ask(&name, "find", text.as_bytes()) else { continue };
        let mut said = said.lines();
        let Some(pid) = said.next().and_then(|p| p.parse::<i64>().ok()) else { continue };
        let of = |w: &Value| if w["pid"].as_i64() == Some(pid) { Some((s(w, "id").to_string(), ints::<4>(&w["rect"])?)) } else { None };
        let Some((win, of)) = see["windows"].as_array().into_iter().flatten().find_map(of) else { continue };
        all.extend(said.filter_map(|l| Some(Place { win: win.clone(), pid, of, at: inside(of, l)? })));
        terms.push(win);
    }
    Ok((all, terms))
}

/// 窓 r の中の "x y 幅 高さ" を、画面の画素に
fn inside(r: [i32; 4], line: &str) -> Option<[i32; 4]> {
    let n: Vec<i32> = line.split(' ').map(|n| n.parse().ok()).collect::<Option<_>>()?;
    let [x, y, w, h] = n.try_into().ok()?;
    Some([r[0] + x, r[1] + y, w, h])
}

/// 字のあるところ at を、光るわくでかこむ
pub fn mark([x, y, w, h]: [i32; 4]) -> Result<(), String> {
    ask(&format!("mark {} {} {} {}\n", x - ROOM, y, w + 2 * ROOM, h)).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_in_a_window() {
        assert_eq!(inside([9, 67, 500, 300], "84 4 160 19"), Some([93, 71, 160, 19]));
        assert!(["", "1 2 3", "1 2 3 x", "1 2 3 4 5"].iter().all(|l| inside([0; 4], l).is_none()));
    }
}
