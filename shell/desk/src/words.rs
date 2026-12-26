// 画面に見えている字 (aiwm の read と、端末の see) と、その中からさがすところ。絵を撮らなくても、読んで、字で押せるように
use aish_plugin::aiwm::{ask, ints, places};
use aish_plugin::{Value, aiterm, json, s};

/// 答えに書く字の数の上限 (1 つの窓に)
const MOST: usize = 300;

/// 見えている字 1 つ
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    /// 窓の id (バーなら空)
    pub win: String,
    /// 窓の app (バーなら bar)
    pub app: String,
    /// 画面の画素で [x, y, 幅, 高さ]
    pub at: [i32; 4],
    pub text: String,
}

impl Word {
    /// 窓を、人が読めるように
    pub fn of(&self) -> String {
        format!("{} {}", self.win, self.app).trim_start().to_string()
    }
}

/// アイコンの字か (フォントの、名前のない字)
fn icon(c: char) -> bool {
    ('\u{e000}'..='\u{f8ff}').contains(&c) || c >= '\u{f0000}'
}

/// 読めるように: アイコンだけなら <f0581>、字の中のアイコンは落とす。空白は 1 つに
fn plain(t: &str) -> String {
    match t.trim() {
        t if t.chars().all(icon) => t.chars().map(|c| format!("<{:x}>", c as u32)).collect(),
        t => t.replace(icon, " ").split_whitespace().collect::<Vec<_>>().join(" "),
    }
}

/// aiwm の read の答えから
pub fn words(v: &Value) -> Vec<Word> {
    let parts = v["read"].as_array().into_iter().flatten();
    let row = |p: &Value, w: &Value| {
        let app = if s(p, "in").is_empty() { s(p, "app") } else { s(p, "in") };
        let text = plain(w[4].as_str()?);
        let at = ints(&json!(w.as_array()?.get(..4)?))?;
        (!text.is_empty()).then(|| Word { win: s(p, "id").into(), app: app.into(), at, text })
    };
    parts.flat_map(|p| p["words"].as_array().into_iter().flatten().filter_map(move |w| row(p, w))).collect()
}

/// 答えに: 窓ごとの、[x, y, 幅, 高さ, 字]。rect は画面の画素を、絵の画素に
pub fn shown<'a>(all: impl IntoIterator<Item = &'a Word>, most: usize, rect: impl Fn([i32; 4]) -> [i32; 4]) -> Value {
    let mut out = json!({});
    for w in all {
        let to = &mut out[w.of()];
        if to.is_null() {
            *to = json!([]);
        }
        let to = to.as_array_mut().unwrap();
        if to.len() < most.min(MOST) {
            let [x, y, a, b] = rect(w.at);
            to.push(json!([x, y, a, b, w.text]));
        } else if to.len() == most.min(MOST) {
            to.push(json!("... (more)"));
        }
    }
    out
}

/// 見えている端末の、窓の id と、いまの画面の字
pub fn terminals(windows: &Value) -> Vec<(String, String)> {
    let names = std::fs::read_dir(aiterm::dir()).into_iter().flatten().flatten().filter_map(|e| Some(e.file_name().to_str()?.strip_prefix("aiterm.")?.to_string()));
    let one = |name: String| {
        let t = aiterm::ask(&name, "see 0", b"").ok()?;
        let mut lines = t.lines();
        let pid = lines.next()?.split(' ').find_map(|f| f.strip_prefix("pid=")?.parse::<i64>().ok())?;
        let w = windows.as_array()?.iter().find(|w| w["pid"].as_i64() == Some(pid) && w["rect"].is_array())?;
        let text = lines.skip(1).map(str::trim_end).collect::<Vec<_>>().join("\n");
        Some((s(w, "id").to_string(), text.trim_end().to_string()))
    };
    names.filter_map(one).collect()
}

/// all にあって had にないもの (窓と字でくらべる。同じ字がいくつもあれば、数も。動いただけのものは入れない)
pub fn more<'a>(all: &'a [Word], had: &[Word]) -> Vec<&'a Word> {
    let mut had: Vec<&Word> = had.iter().collect();
    let mut left: Vec<&Word> = all.iter().collect();
    // 同じ場所のものを、先に合わせる
    for still in [|a: &Word, b: &Word| a.at == b.at, |_: &Word, _: &Word| true] {
        left.retain(|w| match had.iter().position(|h| (&h.win, &h.text) == (&w.win, &w.text) && still(h, w)) {
            Some(i) => {
                had.swap_remove(i);
                false
            }
            None => true,
        });
    }
    left
}

/// all の中の text。ぴったりのもの、なければふくむもの、なければ大文字と小文字のちがうもの。terms は端末の中で見つけたもの
/// (ぴったりのものと同じに数える)。バーのものは、ほかになければ
fn pick(all: Vec<Word>, mut terms: Vec<Word>, text: &str) -> Vec<Word> {
    let (want, low) = (plain(text), plain(text).to_lowercase());
    let (bar, wins): (Vec<Word>, Vec<Word>) = all.into_iter().partition(|w| w.win.is_empty());
    for all in [wins, bar] {
        let of = |ok: &dyn Fn(&str) -> bool| all.iter().filter(|w| ok(&w.text)).cloned().collect::<Vec<_>>();
        let mut hit = of(&|t| t == want);
        hit.append(&mut terms);
        for ok in [&(|t: &str| t.contains(&want)) as &dyn Fn(&str) -> bool, &|t: &str| t.to_lowercase().contains(&low)] {
            if hit.is_empty() {
                hit = of(ok);
            }
        }
        if !hit.is_empty() {
            return hit;
        }
    }
    vec![]
}

/// 字 text の見えているところ (win なら、その窓だけ。bar はバー) と、読める窓があったか
pub fn spots(text: &str, win: Option<&str>) -> Result<(Vec<Word>, bool), String> {
    let (hit, terms) = if win == Some("bar") { (vec![], vec![]) } else { places(text)? };
    let mut all = match ask("read\n") {
        Ok(v) => words(&v),
        // 前の aiwm
        Err(e) if old(&e) => vec![],
        Err(e) => return Err(e),
    };
    let of = |id: &str| win.is_none_or(|w| w == id || w == "bar" && id.is_empty());
    all.retain(|w| of(&w.win));
    let some = !all.is_empty() || terms.iter().any(|t| of(t));
    let hit = hit.into_iter().filter(|p| of(&p.win)).map(|p| Word { win: p.win, app: "aiterm".into(), at: p.at, text: text.into() }).collect();
    Ok((pick(all, hit, text), some))
}

/// 動いている aiwm が前のもので、この頼みを知らない (入れなおしたあと、まだ起こしなおしていない)
pub fn old(e: &str) -> bool {
    e.starts_with("cannot read: ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(win: &str, text: &str) -> Word {
        Word { win: win.into(), app: if win.is_empty() { "bar" } else { "aivol" }.into(), at: [1, 2, 3, 4], text: text.into() }
    }

    #[test]
    fn reading() {
        let v = json!({ "read": [
            { "in": "bar", "screen": "A", "words": [[0, 0, 30, 26, "aivol"]] },
            { "id": "3.5", "app": "aivol", "words": [[10, 20, 30, 40, "音量  \u{f0581} 42%"], [50, 20, 16, 16, "\u{f0581}"], [1, 2, 3, "x"], [0, 0, 1, 1, " "]] },
        ] });
        let w = words(&v);
        assert_eq!(w.iter().map(|w| (w.of(), &w.text[..])).collect::<Vec<_>>(), [("bar".into(), "aivol"), ("3.5 aivol".into(), "音量 42%"), ("3.5 aivol".into(), "<f0581>")]);
        let half = |r: [i32; 4]| r.map(|n| n / 2);
        assert_eq!(shown(&w, 9, half), json!({ "bar": [[0, 0, 15, 13, "aivol"]], "3.5 aivol": [[5, 10, 15, 20, "音量 42%"], [25, 10, 8, 8, "<f0581>"]] }));
        assert_eq!(shown(&w, 1, half)["3.5 aivol"], json!([[5, 10, 15, 20, "音量 42%"], "... (more)"]));
    }

    #[test]
    fn what_is_new() {
        let had = [word("1.2", "off"), word("1.2", "42%")];
        let now = [word("1.2", "off"), word("1.2", "off"), word("1.2", "消音"), word("3.4", "42%")];
        let texts = |v: Vec<&Word>| v.iter().map(|w| w.text.clone()).collect::<Vec<_>>();
        assert_eq!(texts(more(&now, &had)), ["off", "消音", "42%"]);
        assert_eq!(texts(more(&had, &now)), ["42%"]);
        // 同じ字が 2 つあって 1 つ消えたら、消えたほう
        let two = [word("1.2", "10:47"), Word { at: [1, 30, 3, 4], ..word("1.2", "10:47") }];
        assert_eq!(more(&two, &two[1..]), [&two[0]]);
        assert!(more(&two[..1], &two[1..]).is_empty());
    }

    #[test]
    fn finding() {
        let all = || vec![word("", "aiterm"), word("", "aivol"), word("3.5", "Output"), word("3.5", "Output device"), word("3.5", "42%")];
        let got = |terms: Vec<Word>, t: &str| pick(all(), terms, t).iter().map(|w| format!("{}:{}", w.win, w.text)).collect::<Vec<_>>();
        // ぴったりのものが先。なければ、ふくむもの、大文字と小文字のちがうもの
        assert_eq!(got(vec![], "Output"), ["3.5:Output"]);
        assert_eq!(got(vec![], " Output  dev"), ["3.5:Output device"]);
        assert_eq!(got(vec![], "output").len(), 2);
        // 端末にもあれば、どちらかわからない
        assert_eq!(got(vec![word("7.1", "Output")], "Output").len(), 2);
        // バーのものは、ほかになければ
        assert_eq!((got(vec![], "aivol"), got(vec![word("7.1", "aivol")], "aivol")), (vec![":aivol".to_string()], vec!["7.1:aivol".to_string()]));
        assert!(got(vec![], "消音").is_empty());
    }
}
