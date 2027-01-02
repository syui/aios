// aiwm への頼み: AI (aish-desk) が、窓を見て、動かし、マウスとキーを使う (口は door.rs)
//   $XDG_RUNTIME_DIR/aiwm。1 行に 1 つ、上からする。読めない行が 1 つでもあれば、何もしない。答えは 1 行の JSON
//     see                        モニター、ワークスペース、窓 (番号、場所、題、プロセスの番号)、ポインタの下の窓 (over。題の帯も) も答える
//     read                       見えている字と場所: 窓が ai_words_manager_v1 で伝えたもの、バーのもの。伝えない窓は silent に
//     since [N]                  番号 N のあとに、どの窓の絵のどこが変わったか、静かになってからのミリ秒 (still_ms)、いまの番号 (turn)。
//                                N がなければ番号だけ。まだキーやボタンを読んでいない窓は waiting に。さいごの頼みから 10 秒くらべる (feel.rs)
//     do [窓] 命令                sway の書き方の命令 (config.rs)。窓 (see の id) を言えば、それを作業中にしてから
//     point X Y                  ポインタをそこへ (場所はどれも、モニターをみな並べた絵の中の画素)。窓がポインタを留めていれば (ゲームの中)、
//                                前に言ったところからの動きだけが届く
//     button left|right|middle 1|0   押す、離す
//     wheel N                    ホイールを N 段 (正で下)
//     key Ctrl+s                 キーを押して離す (bindsym の書き方)。作業中の窓に、そのまま
//     text 字                     作業中の窓に打つ。日本語も (入力欄に、確定した字として)
//     say 字                      画面の下に出す (なければ消す)
//     said N 字                   声が、そのことばのはじめの N 字 (空白は数えない) まで言った: 言った字に色をつけ、出しておく。
//                                もうほかのことばを出していれば、何もしない (aivoice の字幕)
//     mark X Y W H                そこを光るわくでかこむ (mark だけなら消す)。ことばが出ているあいだは、消えない
//   いつも答えるもの: pointer (場所)、person (人がマウスかキーボードを使った数)、できなければ error。
//   person が増えたら、頼んだほうは手を止める (人が先)。押したままのボタンは、頼みがとだえるか人が使えば、aiwm が離す
// 見ている人にも (配信でも) 何をしているかわかるように、AI が動かすポインタには光の輪、押したところには波を描く。
// aiwm の絵に描くので、録ったもの (capture.rs) にも入る
use crate::config::{self, Action};
use crate::keys;

/// 光の輪: 動いてからそのままの時間、消えていく時間、半径、線の太さ
const HALO_MS: u32 = 1200;
const FADE_MS: u32 = 300;
const HALO_R: i32 = 24;
const HALO_W: f32 = 3.0;
/// 波: 広がる時間と、さいごの半径
const WAVE_MS: u32 = 400;
const WAVE_R: i32 = 46;
/// かこみ: ことばがないとき出しておく時間、線の太さ、角の丸み、まわりのぼんやりした光の広さ
const MARK_MS: u32 = 4000;
const MARK_W: f32 = 4.0;
const MARK_R: f32 = 12.0;
const MARK_GLOW: f32 = 14.0;
/// ことばを出しておく時間: はじめの分と、1 字ごと、いちばん長く
const SAY_MS: (u32, u32, u32) = (2500, 110, 14_000);
/// 声のとちゅうのことばは、said がこれだけ来なければ消えはじめる
const SAID_MS: u32 = 1500;
/// 頼みがこれだけ来なければ、押したままのボタンを離す
const HOLD_MS: u32 = 3000;
/// 人がマウスを動かした、とみる長さ (画素) と、足しあわせる時間 (机がゆれただけの 1 画素ずつは数えない)
const NUDGE: (i32, u32) = (12, 300);
/// 動いているあいだの、絵と絵のあいだ
const FRAME_MS: u32 = 16;

#[derive(Debug, PartialEq)]
pub enum Ask {
    See,
    Read,
    Since(Option<u32>),
    /// 窓 (クライアント, surface) と、命令 (窓を作業中にするだけなら None)
    Do(Option<(usize, u32)>, Option<Action>),
    Point(i32, i32),
    Button(u16, bool),
    Wheel(i32),
    /// 修飾キー、ほかのキー (押す順)
    Key(u32, Vec<u16>),
    Text(String),
    Say(String),
    Said(u32, String),
    Mark(Option<(i32, i32, i32, i32)>),
}

/// 頼みをみな読む。1 つでも読めなければ、そのわけ
pub fn asks(b: &[u8]) -> Result<Vec<Ask>, String> {
    let text = std::str::from_utf8(b).map_err(|_| "not UTF-8".to_string())?;
    text.lines().filter(|l| !l.is_empty()).map(ask).collect()
}

fn ask(line: &str) -> Result<Ask, String> {
    let (head, rest) = line.split_once(' ').unwrap_or((line, ""));
    let words: Vec<&str> = rest.split_whitespace().collect();
    let bad = || format!("cannot read: {}", line);
    Ok(match (head, words.as_slice()) {
        ("see", []) => Ask::See,
        ("read", []) => Ask::Read,
        ("since", []) => Ask::Since(None),
        ("since", [n]) => Ask::Since(Some(n.parse().map_err(|_| bad())?)),
        ("do", words) => {
            let id = words.first().and_then(|w| win_id(w));
            let cmd = &words[id.is_some() as usize..];
            if id.is_some() && cmd == ["focus"] {
                return Ok(Ask::Do(id, None));
            }
            match config::parse_action(cmd) {
                Some(Action::Exit) => return Err("exit would close every window: a person does that".into()),
                Some(a) => Ask::Do(id, Some(a)),
                None => return Err(format!("unknown command: {}", cmd.join(" "))),
            }
        }
        ("point", [x, y]) => Ask::Point(x.parse().map_err(|_| bad())?, y.parse().map_err(|_| bad())?),
        ("button", [name, on @ ("0" | "1")]) => {
            let code = match *name {
                "left" => keys::BTN_LEFT,
                "right" => keys::BTN_RIGHT,
                "middle" => 0x112,
                _ => return Err(bad()),
            };
            Ask::Button(code, *on == "1")
        }
        ("wheel", [n]) => Ask::Wheel(n.parse().ok().filter(|n: &i32| n.abs() <= 100).ok_or_else(bad)?),
        ("key", [combo]) => {
            let (mods, keys) = config::parse_combo(combo).ok_or(format!("unknown key {}", combo))?;
            Ask::Key(mods, keys)
        }
        ("text", _) if !rest.is_empty() => Ask::Text(rest.into()),
        ("say", _) => Ask::Say(rest.trim().into()),
        ("mark", []) => Ask::Mark(None),
        ("mark", at) => match at.iter().map(|n| n.parse().ok()).collect::<Option<Vec<i32>>>().as_deref() {
            Some(&[x, y, w, h]) if w > 0 && h > 0 => Ask::Mark(Some((x, y, w, h))),
            _ => return Err(bad()),
        },
        ("said", _) => {
            let (n, text) = rest.split_once(' ').ok_or_else(bad)?;
            Ask::Said(n.parse().map_err(|_| bad())?, text.trim().into())
        }
        _ => return Err(bad()),
    })
}

/// 窓の番号 (see の id): クライアント.surface
fn win_id(s: &str) -> Option<(usize, u32)> {
    let (c, w) = s.split_once('.')?;
    Some((c.parse().ok()?, w.parse().ok()?))
}

/// 画面の下に出していることば
struct Said {
    text: String,
    lines: Vec<String>,
    /// 声が言った字の数
    spoken: u32,
    /// どのモニターに
    out: usize,
    from: u32,
    ms: u32,
}

/// 描くもの 1 つ。濃さは 0 から 255
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Glow {
    /// ポインタの場所、濃さ
    Halo(i32, i32, u32),
    /// 押したところ、半径、濃さ
    Wave(i32, i32, i32, u32),
    /// かこみ (x, y, 幅, 高さ)、濃さ
    Mark(i32, i32, i32, i32, u32),
    /// ことば (lines) の濃さと、声が言った字の数
    Say(u32, u32),
}

#[derive(Default)]
pub struct Hand {
    /// 押したままのボタンと、さいごに頼まれた時刻
    pub held: Vec<u16>,
    asked: u32,
    /// さいごに動かした時刻と、さいごに押したところ
    moved: Option<u32>,
    /// 窓がポインタを留めているあいだに、さいごに頼まれたところ (ポインタは動かないので、つぎの動きはここから数える)
    pub at: Option<(i32, i32)>,
    wave: Option<(i32, i32, u32)>,
    said: Option<Said>,
    mark: Option<((i32, i32, i32, i32), u32)>,
    /// いま画面に出ているもの
    pub shown: Vec<Glow>,
    /// 人が使った数と、さいごの時刻
    pub person: u32,
    seen: Option<u32>,
    nudge: (i32, u32),
}

impl Hand {
    /// 頼みが来た
    pub fn asked(&mut self, now: u32) {
        self.asked = now;
    }

    /// AI がポインタを動かした
    pub fn moved(&mut self, now: u32) {
        self.moved = Some(now);
    }

    /// AI がボタンを押した
    pub fn pressed(&mut self, (x, y): (i32, i32), now: u32) {
        self.moved = Some(now);
        self.wave = Some((x, y, now));
    }

    /// ことば text をモニター out に出す (lines はそれを行に分けたもの。空なら消す)。いままでのものは、すぐかわる
    pub fn say(&mut self, text: &str, lines: Vec<String>, out: usize, now: u32) {
        // もう消えはじめたかこみが、このことばで、また出てこないように
        if self.mark.zip(self.mark_ms()).is_some_and(|((_, from), ms)| now.wrapping_sub(from) >= ms) {
            self.mark = None;
        }
        let n = lines.iter().map(|l| l.chars().count() as u32).sum::<u32>();
        let ms = (SAY_MS.0 + n * SAY_MS.1).min(SAY_MS.2);
        self.said = (!lines.is_empty()).then_some(Said { text: text.into(), lines, spoken: 0, out, from: now, ms });
        // 同じ濃さでも、中身がちがうので描きなおす
        self.shown.retain(|g| !matches!(g, Glow::Say(..)));
    }

    /// 声が、ことば text の n 字めまで言った
    pub fn spoken(&mut self, n: u32, text: &str, now: u32) {
        if let Some(s) = self.said.as_mut().filter(|s| s.text == text) {
            (s.spoken, s.from, s.ms) = (n, now, SAID_MS);
        }
    }

    /// そこをかこむ (None なら消す)
    pub fn mark(&mut self, at: Option<(i32, i32, i32, i32)>, now: u32) {
        self.mark = at.map(|r| (r, now));
    }

    /// かこみを消しはじめるとき: 出してから MARK_MS か、ことばが消えるときの、あとのほう (かこんだときから数えて)
    fn mark_ms(&self) -> Option<u32> {
        let (_, from) = self.mark?;
        let said = self.said.as_ref().map(|s| s.from.wrapping_add(s.ms).wrapping_sub(from)).filter(|ms| *ms < 1 << 31);
        Some(MARK_MS.max(said.unwrap_or(0)))
    }

    /// 出していることばと、モニター
    pub fn said(&self) -> Option<(&[String], usize)> {
        self.said.as_ref().map(|s| (&s.lines[..], s.out))
    }

    /// 人が使った。ポインタはもう人のものなので、光の輪は消す
    pub fn person(&mut self, now: u32) {
        self.person = self.person.wrapping_add(1);
        self.seen = Some(now);
        (self.moved, self.at) = (None, None);
    }

    /// 人のマウスが d だけ動いた。使ったとみるなら true
    pub fn nudged(&mut self, d: i32, now: u32) -> bool {
        if now.wrapping_sub(self.nudge.1) > NUDGE.1 {
            self.nudge = (0, now);
        }
        self.nudge.0 += d.abs();
        let used = self.nudge.0 >= NUDGE.0;
        if used {
            self.nudge = (0, now);
        }
        used
    }

    /// 人がさいごに使ってから、どれだけたったか (まだなら None)
    pub fn idle(&self, now: u32) -> Option<u32> {
        self.seen.map(|t| now.wrapping_sub(t))
    }

    /// 頼みがとだえて、離さないといけないか
    pub fn lost(&self, now: u32) -> bool {
        !self.held.is_empty() && now.wrapping_sub(self.asked) >= HOLD_MS
    }

    /// いま描くもの (ptr は、見えているポインタの場所)
    pub fn glow(&self, now: u32, ptr: Option<(i32, i32)>) -> Vec<Glow> {
        let mut out = vec![];
        let fade = |t: u32, keep: u32| if t < keep { 255 } else { 255 - (t - keep).min(FADE_MS) * 255 / FADE_MS };
        if let (Some((x, y)), Some(t)) = (ptr, self.moved) {
            // 押しているあいだは消さない
            let t = if self.held.is_empty() { now.wrapping_sub(t) } else { 0 };
            out.push(Glow::Halo(x, y, fade(t, HALO_MS)));
        }
        if let Some((x, y, t)) = self.wave {
            let t = now.wrapping_sub(t).min(WAVE_MS);
            let left = (WAVE_MS - t) as i32;
            // はじめは速く、だんだんゆっくり
            let r = WAVE_R - (WAVE_R - 6) * left * left / (WAVE_MS * WAVE_MS) as i32;
            out.push(Glow::Wave(x, y, r, left as u32 * 255 / WAVE_MS));
        }
        if let (Some(((x, y, w, h), from)), Some(ms)) = (self.mark, self.mark_ms()) {
            out.push(Glow::Mark(x, y, w, h, fade(now.wrapping_sub(from), ms)));
        }
        if let Some(s) = &self.said {
            out.push(Glow::Say(fade(now.wrapping_sub(s.from), s.ms), s.spoken));
        }
        out.retain(|g| !matches!(g, Glow::Halo(.., 0) | Glow::Wave(.., 0) | Glow::Mark(.., 0) | Glow::Say(0, _)));
        out
    }

    /// 次に見るまでのミリ秒 (なければ None): 絵が動いているか、消えはじめるか、ボタンを離すとき
    pub fn wait(&self, now: u32) -> Option<u32> {
        let until = |from: u32, keep: u32| {
            let t = now.wrapping_sub(from);
            if t < keep { Some(keep - t) } else { (t < keep + FADE_MS + FRAME_MS).then_some(FRAME_MS) }
        };
        let halo = self.moved.filter(|_| self.held.is_empty()).and_then(|t| until(t, HALO_MS));
        let wave = self.wave.filter(|w| now.wrapping_sub(w.2) < WAVE_MS + FRAME_MS).map(|_| FRAME_MS);
        let said = self.said.as_ref().and_then(|s| until(s.from, s.ms));
        let held = (!self.held.is_empty()).then(|| HOLD_MS.saturating_sub(now.wrapping_sub(self.asked)));
        let mark = self.mark.zip(self.mark_ms()).and_then(|((_, from), ms)| until(from, ms));
        [halo, wave, mark, said, held].into_iter().flatten().min()
    }
}

impl Glow {
    /// 描く四角 (x, y, 幅, 高さ)。かこみは、中を描かないので 4 つ。ことばは、窓の大きさしだいなので aiwm が決める
    pub fn rects(&self) -> Vec<(i32, i32, i32, i32)> {
        let (x, y, r) = match *self {
            Glow::Halo(x, y, _) => (x + TIP.0, y + TIP.1, HALO_R),
            Glow::Wave(x, y, r, _) => (x, y, r),
            Glow::Mark(x, y, w, h, _) => {
                // 線の外側と内側の幅
                let (out, inn) = ((MARK_GLOW + MARK_W) as i32 + 1, MARK_R as i32 + 1);
                let (x, y, w, h) = (x - out, y - out, w + 2 * out, h + 2 * out);
                let b = out + inn;
                if h <= 2 * b || w <= 2 * b {
                    return vec![(x, y, w, h)];
                }
                return vec![(x, y, w, b), (x, y + h - b, w, b), (x, y + b, b, h - 2 * b), (x + w - b, y + b, b, h - 2 * b)];
            }
            Glow::Say(..) => return vec![],
        };
        let r = r + HALO_W as i32 + 1;
        vec![(x - r, y - r, 2 * r + 1, 2 * r + 1)]
    }

    /// 四角の中の (x, y) の濃さ
    pub fn at(&self, x_of: i32, y: i32) -> u32 {
        let (cx, cy, r, a, inner) = match *self {
            Glow::Halo(x, y, a) => (x + TIP.0, y + TIP.1, HALO_R, a, 0.22),
            Glow::Wave(x, y, r, a) => (x, y, r, a, 0.0),
            Glow::Mark(x, y0, w, h, a) => {
                // 角の丸い四角までの長さ (外が正)。線は四角の外側に
                let far = |v: i32, at: i32, n: i32| ((v - at) as f32 + 0.5 - n as f32 / 2.0).abs() - n as f32 / 2.0 + MARK_R;
                let (dx, dy) = (far(x_of, x, w), far(y, y0, h));
                let d = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - MARK_R;
                let ring = (MARK_W / 2.0 + 0.5 - (d - MARK_W / 2.0).abs()).clamp(0.0, 1.0);
                let light = if d > 0.0 { 0.4 * (1.0 - (d - MARK_W).max(0.0) / MARK_GLOW).max(0.0) } else { 0.0 };
                return (ring.max(light) * a as f32) as u32;
            }
            Glow::Say(..) => return 0,
        };
        let d = ((x_of - cx) as f32).hypot((y - cy) as f32);
        let ring = (HALO_W / 2.0 + 0.5 - (d - r as f32).abs()).clamp(0.0, 1.0);
        let fill = if d < r as f32 { inner } else { 0.0 };
        (ring.max(fill) * a as f32) as u32
    }
}

/// 光の輪のまんなか: ポインタの先から、矢印の絵のまんなかまで
const TIP: (i32, i32) = (4, 7);

/// 行の頭に来ないもの
const NOT_FIRST: &str = "、。，．,.!?！？）)」』】ーっゃゅょッャュョぁぃぅぇぉァィゥェォ…";

/// 幅 w に入るように行に分ける (max 行まで。あふれたら、さいごの行を … で終える)。英語は語のあいだで
pub fn wrap(s: &str, w: i32, max: usize, width: impl Fn(&str) -> i32) -> Vec<String> {
    let mut lines: Vec<String> = vec![];
    let mut rest = s.trim();
    while !rest.is_empty() {
        let ends: Vec<usize> = rest.char_indices().map(|(i, c)| i + c.len_utf8()).collect();
        // 入るところまで (1 字も入らなくても、1 字は)
        let n = ends.iter().take_while(|&&e| width(&rest[..e]) <= w).count().max(1);
        let mut cut = ends[n - 1];
        if n < ends.len() {
            let next = |cut: usize| rest[cut..].chars().next().unwrap_or(' ');
            if next(cut).is_ascii_graphic() && rest[..cut].ends_with(|c: char| c.is_ascii_graphic()) {
                // 語のとちゅう: 前の空白まで戻る (なければ、そのまま切る)
                cut = rest[..cut].rfind(' ').map_or(cut, |i| i + 1);
            }
            while NOT_FIRST.contains(next(cut)) && rest[..cut].chars().count() > 1 {
                cut = rest[..cut].char_indices().next_back().unwrap().0;
            }
        }
        lines.push(rest[..cut].trim_end().into());
        rest = rest[cut..].trim_start();
        if lines.len() == max && !rest.is_empty() {
            let last = lines.last_mut().unwrap();
            while !last.is_empty() && width(&format!("{}…", last)) > w {
                last.pop();
            }
            last.push('…');
            break;
        }
    }
    lines
}

/// 行のうち、言ったところの長さ (バイト)。left は、まだ数えていない言った字の数 (この行の分を引く)
pub fn spoken_part(line: &str, left: &mut u32) -> usize {
    let mut end = 0;
    for (i, c) in line.char_indices().filter(|(_, c)| !c.is_whitespace()) {
        if *left == 0 {
            break;
        }
        *left -= 1;
        end = i + c.len_utf8();
    }
    end
}

/// 字を打つキー (修飾キー, キー)。その配列で打てなければ None
pub fn typed(c: char, layout: &str) -> Option<(u32, u16)> {
    match c {
        '\n' => return Some((0, keys::KEY_ENTER)),
        '\t' => return Some((0, keys::KEY_TAB)),
        _ => {}
    }
    [0, keys::MOD_SHIFT].into_iter().find_map(|m| {
        let mods = keys::Mods::from_mask(m, 0);
        (1..128).find(|&k| keys::char_of(k, &mods, layout) == Some(c)).map(|k| (m, k))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading() {
        let all = asks("see\nread\nsince\nsince 9\ndo 3.7 focus\ndo workspace 2\ndo 3.7 move to workspace 2\npoint 10 -5\nbutton left 1\nwheel -3\nkey Ctrl+Shift+s\ntext  あ b \nsay  やあ \nsay\nsaid 2 や あ \nmark -5 6 70 8\nmark\n".as_bytes());
        let id = Some((3, 7));
        assert_eq!(
            all.unwrap(),
            [
                Ask::See,
                Ask::Read,
                Ask::Since(None),
                Ask::Since(Some(9)),
                Ask::Do(id, None),
                Ask::Do(None, Some(Action::Workspace(2))),
                Ask::Do(id, Some(Action::MoveTo(2))),
                Ask::Point(10, -5),
                Ask::Button(keys::BTN_LEFT, true),
                Ask::Wheel(-3),
                Ask::Key(keys::MOD_CTRL | keys::MOD_SHIFT, vec![31]),
                Ask::Text(" あ b ".into()),
                Ask::Say("やあ".into()),
                Ask::Say("".into()),
                Ask::Said(2, "や あ".into()),
                Ask::Mark(Some((-5, 6, 70, 8))),
                Ask::Mark(None),
            ]
        );
        assert_eq!(asks(b""), Ok(vec![]));
        for bad in ["dance", "see me", "read me", "since x", "since 1 2", "do", "do focus", "do dance", "do 3.7", "do exit", "do 3.7 exit", "point 1", "button left", "button up 1", "wheel x", "wheel 1000", "key", "key nokey", "text", "said", "said 3", "said x あ", "mark 1 2 3", "mark 1 2 0 5", "mark a 2 3 4"] {
            assert!(asks(format!("see\n{}\n", bad).as_bytes()).is_err(), "{}", bad);
        }
        assert!(asks(b"say \xff").is_err());
    }

    #[test]
    fn glowing() {
        let mut h = Hand::default();
        assert_eq!((h.glow(5, Some((1, 2))), h.wait(5)), (vec![], None));
        h.moved(1000);
        assert_eq!((h.glow(1100, Some((1, 2))), h.wait(1100)), (vec![Glow::Halo(1, 2, 255)], Some(HALO_MS - 100)));
        assert_eq!(h.glow(1100, None), []);
        // 消えていき、消えたら待たない
        let half = 1000 + HALO_MS + FADE_MS / 2;
        assert!(matches!(h.glow(half, Some((1, 2)))[..], [Glow::Halo(1, 2, a)] if (100..160).contains(&a)));
        assert_eq!(h.wait(half), Some(FRAME_MS));
        assert_eq!((h.glow(4000, Some((1, 2))), h.wait(4000)), (vec![], None));
        // 押すと波。押しているあいだは輪が消えず、頼みがとだえたら離す
        h.asked(5000);
        h.pressed((3, 4), 5000);
        h.held.push(keys::BTN_LEFT);
        assert!(matches!(h.glow(5000, Some((3, 4)))[..], [Glow::Halo(3, 4, 255), Glow::Wave(3, 4, 6, 255)]));
        assert_eq!((h.lost(7999), h.wait(7990), h.lost(8000)), (false, Some(10), true));
        assert_eq!(h.glow(7999, Some((3, 4))), [Glow::Halo(3, 4, 255)]);
        h.held.clear();
        // 人が使えば、輪はすぐ消える
        h.person(6000);
        assert_eq!((h.person, h.idle(6500), h.glow(6000, Some((3, 4)))), (1, Some(500), vec![]));
    }

    #[test]
    fn saying() {
        let mut h = Hand::default();
        h.say("やあ", vec!["やあ".into()], 1, 100);
        assert_eq!((h.glow(100, None), h.said().map(|s| (s.0.len(), s.1))), (vec![Glow::Say(255, 0)], Some((1, 1))));
        assert_eq!(h.wait(100), Some(SAY_MS.0 + 2 * SAY_MS.1));
        // 声が言っていく。言っているあいだは消えない。ほかのことばの声なら、何もかわらない
        h.spoken(1, "やあ", 9000);
        assert_eq!((h.glow(9000, None), h.wait(9000)), (vec![Glow::Say(255, 1)], Some(SAID_MS)));
        h.spoken(2, "ほか", 9100);
        assert_eq!(h.glow(9100, None), [Glow::Say(255, 1)]);
        h.say("", vec![], 1, 9200);
        assert_eq!((h.glow(9200, None), h.wait(9200)), (vec![], None));
    }

    #[test]
    fn marking() {
        let mut h = Hand::default();
        let at = (100, 200, 300, 150);
        h.mark(Some(at), 1000);
        assert_eq!((h.glow(1000, None), h.wait(1000)), (vec![Glow::Mark(100, 200, 300, 150, 255)], Some(MARK_MS)));
        assert_eq!(h.glow(1000 + MARK_MS + FADE_MS, None), []);
        // 話しているあいだは出しておく。話が先に終わっていても、MARK_MS までは
        h.say("やあ", vec!["やあ".into()], 0, 1000 + MARK_MS - 10);
        h.spoken(1, "やあ", 9000);
        assert_eq!(h.glow(9000 + SAID_MS - 1, None), [Glow::Mark(100, 200, 300, 150, 255), Glow::Say(255, 1)]);
        assert_eq!(h.glow(9000 + SAID_MS + FADE_MS, None), []);
        // 消えたあとに、ほかのことばを出しても、もう出てこない
        h.say("つぎ", vec!["つぎ".into()], 0, 15_000);
        assert_eq!(h.glow(15_000, None), [Glow::Say(255, 0)]);
        h.mark(Some(at), 20_000);
        assert_eq!(h.glow(20_100, None), [Glow::Mark(100, 200, 300, 150, 255)]);
        h.mark(None, 20_200);
        assert_eq!((h.glow(20_200, None), h.wait(20_200)), (vec![], None));
        // 描くのは 4 つの四角の中だけ。中 (かこんだもの) は、すきとおったまま
        for g in [Glow::Mark(100, 200, 300, 150, 255), Glow::Mark(10, 10, 20, 9, 255)] {
            let rects = g.rects();
            let inside = |x: i32, y: i32| rects.iter().filter(|r| x >= r.0 && y >= r.1 && x < r.0 + r.2 && y < r.1 + r.3).count();
            assert!((-40..460).all(|x| (-40..400).all(|y| inside(x, y) == 1 || inside(x, y) == 0 && g.at(x, y) == 0)));
        }
        let g = Glow::Mark(100, 200, 300, 150, 255);
        assert_eq!((g.at(98, 270), g.at(250, 197), g.at(250, 270), g.at(104, 270), g.at(60, 270)), (255, 255, 0, 0, 0));
        assert!((40..120).contains(&g.at(92, 270)));
    }

    #[test]
    fn what_was_said() {
        let mut left = 6;
        let parts = ["ab あ", "い う。", "え"].map(|l| l[..spoken_part(l, &mut left)].to_string());
        assert_eq!((parts, left), (["ab あ".into(), "い う。".into(), "".to_string()], 0));
        assert_eq!((spoken_part("あい", &mut 1), spoken_part("あ い", &mut 0), spoken_part("", &mut 3)), (3, 0, 0));
    }

    #[test]
    fn a_shaking_desk_is_not_a_person() {
        let mut h = Hand::default();
        assert!((0..50).all(|i| !h.nudged(1, i * 100)));
        assert!((0..20).any(|i| h.nudged(-3, 10_000 + i * 8)));
    }

    #[test]
    fn rings() {
        for g in [Glow::Halo(100, 100, 255), Glow::Wave(100, 100, 30, 200)] {
            let (x, y, w, h) = g.rects()[0];
            // 四角のふちには、もう何もない
            assert!((0..w).all(|i| g.at(x + i, y) == 0 && g.at(x + i, y + h - 1) == 0) && (0..h).all(|i| g.at(x, y + i) == 0 && g.at(x + w - 1, y + i) == 0));
            assert!((0..w).any(|i| g.at(x + i, y + h / 2) > 150));
        }
    }

    #[test]
    fn wrapping() {
        let w = |s: &str| s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum();
        assert_eq!(wrap("short", 10, 3, w), ["short"]);
        assert_eq!(wrap("hello wide world", 11, 3, w), ["hello wide", "world"]);
        assert_eq!(wrap("いま、窓をならべるね。", 10, 3, w), ["いま、窓を", "ならべる", "ね。"]);
        assert_eq!(wrap("abcdefghijkl", 5, 2, w), ["abcde", "fgh…"]);
        assert_eq!(wrap("  ", 5, 2, w), Vec::<String>::new());
    }

    #[test]
    fn typing() {
        assert_eq!((typed('a', "us"), typed('A', "us"), typed('"', "us"), typed('"', "jp")), (Some((0, 30)), Some((1, 30)), Some((1, 40)), Some((1, 3))));
        assert_eq!((typed('\n', "jp"), typed('あ', "us")), (Some((0, 28)), None));
    }
}
