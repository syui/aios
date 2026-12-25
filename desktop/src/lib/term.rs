// 端末の中身: 文字の升目と、エスケープシーケンス (xterm の よく使うところ) の読み取り
//   feed() でシェルからの出力を入れると升目が変わる。reply にはシェルへ返す答え (カーソルの位置など)
#![allow(dead_code)]

pub const FG: u32 = 0xd8dee9;
pub const BG: u32 = 0x161821;

/// 16 色 (暗い 8 色と明るい 8 色)
const PALETTE: [u32; 16] = [
    0x1d1f28, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xd8dee9, //
    0x5c6370, 0xf07c85, 0xa8d389, 0xf5c518, 0x71bfff, 0xd688ed, 0x66c6d2, 0xffffff,
];

fn color256(n: u16) -> u32 {
    match n {
        0..=15 => PALETTE[n as usize],
        16..=231 => {
            let n = n - 16;
            let v = |k: u16| if k == 0 { 0 } else { 55 + 40 * k as u32 };
            v(n / 36) << 16 | v(n / 6 % 6) << 8 | v(n % 6)
        }
        _ => {
            let g = 8 + 10 * (n as u32 - 232);
            g << 16 | g << 8 | g
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Cell {
    pub c: char,
    pub fg: u32,
    pub bg: u32,
    pub bold: bool,
    pub ul: bool,
    /// 行の右端の升目に: 次の行は、この行の続き (折りかえした)
    fold: Fold,
}

/// 折りかえし。Gap は、2 マスの字が入らずに空けた右端 (字ではない)
#[derive(Clone, Copy, PartialEq)]
enum Fold {
    No,
    Yes,
    Gap,
}

const BLANK: Cell = Cell { c: ' ', fg: FG, bg: BG, bold: false, ul: false, fold: Fold::No };

/// 見えている字と、その升目 (find)
struct Seen {
    c: char,
    x: usize,
    y: usize,
    w: usize,
}

/// row の at から words (あいだは空白) が書いてあれば、その終わり
fn spelled(row: &[Seen], at: usize, words: &[&str]) -> Option<usize> {
    let mut i = at;
    for (n, word) in words.iter().enumerate() {
        let blank = if n > 0 { row[i..].iter().take_while(|s| s.c == ' ').count() } else { 1 };
        i += if n > 0 { blank } else { 0 };
        let len = word.chars().count();
        if blank == 0 || row.len() - i < len || word.chars().zip(&row[i..]).any(|(c, s)| s.c != c) {
            return None;
        }
        i += len;
    }
    Some(i)
}

/// 行を幅 cols に切るか、空白でのばす
fn cut(row: &[Cell], cols: usize) -> Vec<Cell> {
    let mut v: Vec<Cell> = row.iter().take(cols).map(|c| Cell { fold: Fold::No, ..*c }).collect();
    // 半分になった 2 マスの字
    if row.get(cols).is_some_and(|c| c.c == WIDE_CONT) {
        v[cols - 1].c = ' ';
    }
    v.resize(cols, BLANK);
    v
}

/// 行を幅 cols に折りなおす: 端末が折りかえした行をつないで、また折る。fixed から先は、1 行を 1 行のままに (切るか、のばす)。
/// at は、場所 (行, 桁) のいくつか。折りなおしたあとの場所にする (はじめのものはカーソルで、行末の空白の中にあってもよい)
fn rewrap(all: &[Vec<Cell>], fixed: usize, cols: usize, at: &mut [(usize, usize)]) -> Vec<Vec<Cell>> {
    let (mut out, mut to) = (vec![], at.to_vec());
    let mut n = 0;
    while n < fixed {
        let (mut line, mut marks) = (vec![], vec![]);
        loop {
            marks.extend(at.iter().enumerate().filter(|(_, p)| p.0 == n).map(|(i, p)| (i, line.len() + p.1)));
            line.extend(all[n].iter().filter(|c| c.fold != Fold::Gap).map(|c| Cell { fold: Fold::No, ..*c }));
            let more = all[n].last().is_some_and(|c| c.fold != Fold::No);
            n += 1;
            if !more || n == fixed {
                break;
            }
        }
        // 行末の空白 (色つきでも) は、折らずに、さいごの行の右の端まで
        let rest = line.last().copied().filter(|c| c.c == ' ' && !c.ul).unwrap_or(BLANK);
        let text = line.iter().rposition(|c| *c != rest).map_or(0, |i| i + 1);
        let cursor = marks.iter().find(|m| m.0 == 0).map_or(0, |m| m.1);
        line.truncate(text.max(cursor));
        let mut row: Vec<Cell> = vec![];
        let mut x = 0;
        while x < line.len() {
            let w = 1 + line.get(x + 1).is_some_and(|c| c.c == WIDE_CONT) as usize;
            if !row.is_empty() && row.len() + w > cols {
                if row.len() < cols {
                    row.push(BLANK);
                    row[cols - 1].fold = Fold::Gap;
                } else {
                    // 1 桁の窓の、2 マスの字
                    row.truncate(cols);
                    row[cols - 1].fold = Fold::Yes;
                }
                out.push(std::mem::take(&mut row));
            }
            for (i, m) in marks.iter().filter(|m| (x..x + w).contains(&m.1)) {
                to[*i] = (out.len(), row.len() + m - x);
            }
            row.extend(&line[x..x + w]);
            x += w;
        }
        for (i, _) in marks.iter().filter(|m| m.1 >= x) {
            to[*i] = (out.len(), row.len());
        }
        row.resize(cols, rest);
        out.push(row);
    }
    for (i, p) in at.iter().enumerate().filter(|(_, p)| p.0 >= fixed) {
        to[i] = (out.len() + p.0 - fixed, p.1);
    }
    out.extend(all[fixed..].iter().map(|r| cut(r, cols)));
    at.copy_from_slice(&to);
    out
}

/// 2 マスの字 (日本語など) の右半分に置く印 (描かない)
pub const WIDE_CONT: char = '\0';

/// 端末で何マス使うか (East Asian Wide / Fullwidth と絵文字は 2、結合文字は 0)。絵文字の肌の色 (U+1F3FB から) と
/// タグの旗のタグは、前の絵文字を変えるだけなので 0 (升目は 1 字 1 マスなので捨てる。👍🏽 は 👍 の 2 マスで、ほかのプログラムが数える幅と同じ)
pub fn char_width(c: char) -> usize {
    let u = c as u32;
    if matches!(u, 0x0300..=0x036f | 0x200b..=0x200f | 0x20d0..=0x20ff | 0xfe00..=0xfe0f | 0xe0100..=0xe01ef | 0x1f3fb..=0x1f3ff | 0xe0020..=0xe007f) {
        return 0;
    }
    let wide = matches!(u,
        0x1100..=0x115f | 0x231a..=0x231b | 0x2329..=0x232a | 0x23e9..=0x23ec | 0x23f0 | 0x23f3 | 0x25fd..=0x25fe
        | 0x2614..=0x2615 | 0x2648..=0x2653 | 0x267f | 0x2693 | 0x26a1 | 0x26aa..=0x26ab | 0x26bd..=0x26be
        | 0x26c4..=0x26c5 | 0x26ce | 0x26d4 | 0x26ea | 0x26f2..=0x26f3 | 0x26f5 | 0x26fa | 0x26fd | 0x2705
        | 0x270a..=0x270b | 0x2728 | 0x274c | 0x274e | 0x2753..=0x2755 | 0x2757 | 0x2795..=0x2797 | 0x27b0 | 0x27bf
        | 0x2b1b..=0x2b1c | 0x2b50 | 0x2b55 | 0x2e80..=0x303e | 0x3041..=0x33ff | 0x3400..=0x4dbf | 0x4e00..=0x9fff
        | 0xa000..=0xa4cf | 0xa960..=0xa97f | 0xac00..=0xd7a3 | 0xf900..=0xfaff | 0xfe10..=0xfe19 | 0xfe30..=0xfe6f
        | 0xff00..=0xff60 | 0xffe0..=0xffe6 | 0x1f004 | 0x1f0cf | 0x1f18e | 0x1f191..=0x1f19a | 0x1f200..=0x1f251
        | 0x1f300..=0x1f64f | 0x1f680..=0x1f6ff | 0x1f900..=0x1f9ff | 0x1fa70..=0x1faff | 0x20000..=0x3fffd);
    if wide { 2 } else { 1 }
}

#[derive(Clone, Copy)]
struct Pen {
    fg: u32,
    bg: u32,
    bold: bool,
    ul: bool,
    reverse: bool,
}

const PEN: Pen = Pen { fg: FG, bg: BG, bold: false, ul: false, reverse: false };

/// OSC の文字列 (窓の名前など) の長さの上限
const OSC_MAX: usize = 256;

enum State {
    Ground,
    Esc,
    /// ESC ( などのあとの 1 文字を読みとばす
    Skip,
    Csi,
    Osc,
    /// OSC の中の ESC (ESC \ で終わる)
    OscEsc,
}

/// シェルの様子 (OSC 133。aish が、プロンプトとコマンドの前後に出す)
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Shell {
    /// 印を出さないシェル
    Unknown,
    Prompt,
    /// 打ちかけの続き (閉じていない ' や if) を待っている
    More,
    Running,
}

pub struct Term {
    pub cols: usize,
    pub rows: usize,
    grid: Vec<Cell>,
    /// 代わりの画面 (?1049h) に入っている間の、元の画面
    saved_grid: Option<Vec<Cell>>,
    pub cx: usize,
    pub cy: usize,
    /// 右端に書いたあと (次の文字で折り返す)
    wrap: bool,
    saved: (usize, usize, Pen),
    pen: Pen,
    top: usize,
    bottom: usize,
    pub cursor_visible: bool,
    /// アプリケーションのカーソルキー (?1h: 矢印を ESC O A で送る)
    pub app_cursor: bool,
    state: State,
    params: String,
    utf8: Vec<u8>,
    /// 変わった行 (描きなおすところ)
    pub dirty: Vec<bool>,
    /// シェルへ返すもの
    pub reply: Vec<u8>,
    pub title: Option<String>,
    osc: Vec<u8>,
    /// 上へ流れて消えた行 (スクロールバック。古いものから。代わりの画面のあいだはためない)
    history: std::collections::VecDeque<Vec<Cell>>,
    /// いま見ているところ: 何行ぶん上を見ているか (0 なら今の画面)
    pub view: usize,
    /// スクロールバックの古いほうから捨てた行の数 (行の通し番号が、流れても変わらないように)
    dropped: usize,
    /// 貼りつけを ESC[200~ と ESC[201~ で囲む (?2004h)
    pub bracketed: bool,
    sel: Option<Selection>,
    pub shell: Shell,
    /// 終わったコマンドの数と、さいごの終わりの番号
    pub ran: usize,
    pub status: i32,
    /// さいごのコマンドの出力の行 (通し番号。終わりは、動いているあいだは None)
    out: (usize, Option<usize>),
    /// さいごのプロンプトのはじめの行 (通し番号)
    asked: usize,
}

/// 画面の中の場所: 行 (いちばん古いものからの通し番号) と、升目の境 (0 は左端、cols は右端)
pub type Spot = (usize, usize);

/// 選び方: 字、語、(折りかえしもつないだ) 行
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Unit {
    Char,
    Word,
    Line,
}

/// 選んでいるところ
struct Selection {
    unit: Unit,
    /// 押しはじめたところと、いまのところ
    anchor: Spot,
    head: Spot,
    /// 選んだ字。画面が変わってこれとちがってきたら、選ぶのをやめる
    text: String,
}

/// 語に入る字: 文字と数字と、パスや URL の記号
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || "_-./~:@%+=?&#".contains(c)
}

/// スクロールバックにためる行の数
const HISTORY: usize = 5000;

impl Term {
    pub fn new(cols: usize, rows: usize) -> Term {
        let (cols, rows) = (cols.max(1), rows.max(1));
        Term {
            cols,
            rows,
            grid: vec![BLANK; cols * rows],
            saved_grid: None,
            cx: 0,
            cy: 0,
            wrap: false,
            saved: (0, 0, PEN),
            pen: PEN,
            top: 0,
            bottom: rows - 1,
            cursor_visible: true,
            app_cursor: false,
            state: State::Ground,
            params: String::new(),
            utf8: Vec::new(),
            dirty: vec![true; rows],
            reply: Vec::new(),
            title: None,
            osc: vec![],
            history: std::collections::VecDeque::new(),
            view: 0,
            dropped: 0,
            bracketed: false,
            sel: None,
            shell: Shell::Unknown,
            ran: 0,
            status: 0,
            out: (0, Some(0)),
            asked: 0,
        }
    }

    pub fn cell(&self, x: usize, y: usize) -> Cell {
        self.grid[y * self.cols + x]
    }

    /// 見ている画面の (x, y) (view 行ぶん上なら、スクロールバックの行も)
    pub fn view_cell(&self, x: usize, y: usize) -> Cell {
        if self.view == 0 {
            return self.cell(x, y);
        }
        let i = self.history.len() + y - self.view;
        match self.history.get(i) {
            // 幅を変える前の行は、足りなければ空白
            Some(row) => row.get(x).copied().unwrap_or(BLANK),
            None => self.cell(x, i - self.history.len()),
        }
    }

    /// 見るところを delta 行動かす (正で上 = 古いほう)。変わったら true
    pub fn scroll_view(&mut self, delta: isize) -> bool {
        let v = (self.view as isize + delta).clamp(0, self.history.len() as isize) as usize;
        if v == self.view {
            return false;
        }
        self.view = v;
        self.dirty.fill(true);
        true
    }

    /// いまの画面の字と、その前の back 行 (見ているところによらない)。1 行ずつで、行末の空白は落とす
    pub fn text(&self, back: usize) -> String {
        let first = self.lines_end() - self.rows - back.min(self.history.len());
        let row = |n: usize| self.line(n).iter().filter(|c| c.c != WIDE_CONT).map(|c| c.c).collect::<String>().trim_end_matches(' ').to_string();
        (first..self.lines_end()).map(row).collect::<Vec<_>>().join("\n")
    }

    /// 字 want が、いま見えているところのどこにあるか: 升目の (桁, 行, 幅, 高さ)。空白は、いくつでも同じ。端末が折りかえした行は
    /// つなぐ。want が何行かなら、つづく行に 1 つずつ (行のはじめに、字下げや vim の行番号があってもよい)
    pub fn find(&self, want: &str) -> Vec<(usize, usize, usize, usize)> {
        let want: Vec<Vec<&str>> = want.trim().lines().map(|l| l.split_whitespace().collect()).collect();
        let Some((first, more)) = want.split_first() else { return vec![] };
        let from = self.lines_end() - self.rows - self.view;
        let mut rows: Vec<Vec<Seen>> = vec![vec![]];
        for y in 0..self.rows {
            let line = self.line(from + y);
            for (x, c) in line.iter().enumerate().filter(|(_, c)| c.c != WIDE_CONT && c.fold != Fold::Gap) {
                let w = if line.get(x + 1).is_some_and(|n| n.c == WIDE_CONT) { 2 } else { 1 };
                rows.last_mut().unwrap().push(Seen { c: c.c, x, y, w });
            }
            if line.last().is_none_or(|c| c.fold == Fold::No) {
                rows.push(vec![]);
            }
        }
        let mut out = vec![];
        for (n, row) in rows.iter().enumerate() {
            let mut at = 0;
            while at < row.len() {
                let Some(end) = spelled(row, at, first) else {
                    at += 1;
                    continue;
                };
                let next = |(i, words): (usize, &Vec<&str>)| {
                    let row = rows.get(n + 1 + i)?;
                    (0..=row.len()).find_map(|a| Some(&row[a..spelled(row, a, words)?]))
                };
                if let Some(more) = more.iter().enumerate().map(next).collect::<Option<Vec<_>>>() {
                    let all = || row[at..end].iter().chain(more.iter().copied().flatten());
                    let (x, y) = (all().map(|s| s.x).min().unwrap(), row[at].y);
                    out.push((x, y, all().map(|s| s.x + s.w).max().unwrap() - x, all().map(|s| s.y + 1).max().unwrap() - y));
                }
                at = end;
            }
        }
        out
    }

    /// シェルの印 (OSC 133 の ; のあと)
    fn shell_mark(&mut self, m: &str) {
        let here = self.here();
        let mut p = m.split(';');
        match p.next() {
            Some("A") => {
                self.shell = if p.any(|o| o == "k=s") { Shell::More } else { Shell::Prompt };
                // 改行のない出力のつづきなら、プロンプトは次の行から (上に書いて消してしまわないように。印の決まりのとおり)
                if self.cx > 0 {
                    self.cx = 0;
                    self.newline();
                }
                self.asked = self.here();
            }
            Some("C") => {
                self.shell = Shell::Running;
                self.out = (here, None);
            }
            Some("D") => {
                self.ran += 1;
                self.status = p.next().and_then(|n| n.parse().ok()).unwrap_or(0);
                // 中のシェルを抜けたときなど、C なしに来たら、出力はない
                let from = if self.out.1.is_none() { self.out_from() } else { here };
                // カーソルが行の頭なら、その行にはまだ何も出ていない
                self.out = (from, Some(here + (self.cx > 0) as usize));
            }
            _ => {}
        }
    }

    /// カーソルのある行の通し番号
    fn here(&self) -> usize {
        self.dropped + self.history.len() + self.cy
    }

    /// 出力のはじめの行。clear でカーソルが前に戻っていれば、いまの画面の頭から
    fn out_from(&self) -> usize {
        if self.out.0 > self.here() { self.here() - self.cy } else { self.out.0 }
    }

    /// さいごのコマンドの出力 (動いているものなら、いままでの)。端末が折りかえしただけの行はつなぐ
    pub fn output(&self) -> String {
        let to = self.out.1.unwrap_or(self.here() + 1);
        let mut s = String::new();
        for n in self.out_from().max(self.dropped).min(to)..to {
            let line: String = self.line(n).iter().filter(|c| c.c != WIDE_CONT && c.fold != Fold::Gap).map(|c| c.c).collect();
            if self.fold(n) != Fold::No {
                s.push_str(&line);
            } else {
                s.push_str(line.trim_end_matches(' '));
                s.push('\n');
            }
        }
        s
    }

    /// 画面をまるごと使うもの (vim など) が動いている
    pub fn full_screen(&self) -> bool {
        self.saved_grid.is_some()
    }

    /// スクロールバックの行の数
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    // ---- 選ぶ ----

    /// 見ている画面の行 y の通し番号
    pub fn line_at(&self, y: usize) -> usize {
        self.dropped + self.history.len() - self.view + y
    }

    /// いまある行の通し番号の終わり
    fn lines_end(&self) -> usize {
        self.dropped + self.history.len() + self.rows
    }

    /// 通し番号 n の行
    fn line(&self, n: usize) -> &[Cell] {
        let Some(i) = n.checked_sub(self.dropped) else { return &[] };
        match i.checked_sub(self.history.len()) {
            None => &self.history[i],
            Some(y) if y < self.rows => &self.grid[y * self.cols..(y + 1) * self.cols],
            Some(_) => &[],
        }
    }

    fn fold(&self, n: usize) -> Fold {
        self.line(n).last().map_or(Fold::No, |c| c.fold)
    }

    /// 選びはじめる (前のものはやめる)
    pub fn select(&mut self, at: Spot, unit: Unit) {
        self.sel = Some(Selection { unit, anchor: at, head: at, text: String::new() });
        self.select_to(at);
    }

    /// 選んでいるところを at までのばす
    pub fn select_to(&mut self, at: Spot) {
        let Some(s) = &mut self.sel else { return };
        s.head = at;
        let text = self.selected_text();
        self.sel.as_mut().unwrap().text = text;
        self.dirty.fill(true);
    }

    pub fn unselect(&mut self) {
        if self.sel.take().is_some() {
            self.dirty.fill(true);
        }
    }

    /// 選んでいる字 (なければ空)
    pub fn selection(&self) -> &str {
        self.sel.as_ref().map_or("", |s| &s.text)
    }

    /// 選んでいるところ (はじめの升目から、終わりの升目の次まで。選び方に合わせて広げたもの)
    pub fn selected(&self) -> Option<(Spot, Spot)> {
        let s = self.sel.as_ref()?;
        let (mut a, mut b) = (s.anchor.min(s.head), s.anchor.max(s.head));
        match s.unit {
            Unit::Char => {
                // 2 マスの字は、半分だけにならないように
                let half = |p: Spot| self.line(p.0).get(p.1).is_some_and(|c| c.c == WIDE_CONT);
                a.1 -= half(a) as usize;
                b.1 += (half(b) && a != b) as usize;
            }
            Unit::Word => (a, b) = (self.word(a).0, self.word(b).1),
            Unit::Line => {
                while a.0 > self.dropped && self.fold(a.0 - 1) != Fold::No {
                    a.0 -= 1;
                }
                while b.0 + 1 < self.lines_end() && self.fold(b.0) != Fold::No {
                    b.0 += 1;
                }
                (a.1, b.1) = (0, self.line(b.0).len());
            }
        }
        (a < b).then_some((a, b))
    }

    /// at の升目の語 (折りかえしもつなぐ)。語でない字なら、その字だけ
    fn word(&self, at: Spot) -> (Spot, Spot) {
        let at = (at.0, at.1.min(self.line(at.0).len().saturating_sub(1)));
        let inside = |p: Spot| self.line(p.0).get(p.1).is_some_and(|c| c.c == WIDE_CONT || is_word(c.c) || c.fold == Fold::Gap);
        // 1 升前と 1 升後 (折りかえしていれば、となりの行へ)
        let prev = |p: Spot| match p.1 {
            0 if p.0 > self.dropped && self.fold(p.0 - 1) != Fold::No => Some((p.0 - 1, self.line(p.0 - 1).len() - 1)),
            0 => None,
            x => Some((p.0, x - 1)),
        };
        let next = |p: Spot| match p.1 + 1 < self.line(p.0).len() {
            true => Some((p.0, p.1 + 1)),
            false if self.fold(p.0) != Fold::No => Some((p.0 + 1, 0)),
            false => None,
        };
        let (mut a, mut b) = (at, at);
        if inside(at) {
            while let Some(p) = prev(a).filter(|&p| inside(p)) {
                a = p;
            }
            while let Some(p) = next(b).filter(|&p| inside(p)) {
                b = p;
            }
        }
        (a, (b.0, b.1 + 1))
    }

    /// 選んだところの字。2 マスの字は 1 字、行末の空白は落とし、折りかえしただけの行は改行を入れずにつなぐ
    fn selected_text(&self) -> String {
        let Some((a, b)) = self.selected() else { return String::new() };
        let mut out = String::new();
        for n in a.0..=b.0 {
            let line = self.line(n);
            let from = if n == a.0 { a.1 } else { 0 };
            let to = if n == b.0 { b.1 } else { line.len() }.min(line.len());
            let Some(part) = line.get(from..to) else { continue };
            let start = out.len();
            out.extend(part.iter().filter(|c| c.c != WIDE_CONT && c.fold != Fold::Gap).map(|c| c.c));
            let folded = to == line.len() && self.fold(n) != Fold::No;
            if !folded && line[to..].iter().all(|c| c.c == ' ') {
                out.truncate(start + out[start..].trim_end_matches(' ').len());
            }
            if n < b.0 && !folded {
                out.push('\n');
            }
        }
        out
    }

    /// 選んだところの中身が変わった (上書きされた、古くて捨てた) なら、選ぶのをやめる
    fn check_selection(&mut self) {
        let Some(s) = &self.sel else { return };
        let (first, last) = (s.anchor.min(s.head).0, s.anchor.max(s.head).0);
        // スクロールバックに入った行はもう変わらない (語と行は、続きの行まで広がる)
        if first >= self.dropped && s.unit == Unit::Char && last < self.dropped + self.history.len() {
            return;
        }
        if first < self.dropped || self.selected_text() != s.text {
            self.unselect();
        }
    }

    /// 大きさを変える。端末が折りかえした行は、新しい幅で折りなおす (せまくしても、字は消えない)
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.max(1), rows.max(1));
        if cols == self.cols && rows == self.rows {
            return;
        }
        let Some(main) = self.saved_grid.take() else { return self.refit(cols, rows) };
        // 代わりの画面 (vim など) は、動いているものが描きなおすので、カーソルが見えるように切るだけ。元の画面は、戻ったときのために
        let drop = (self.cy + 1).saturating_sub(rows);
        let alt = (0..rows).flat_map(|y| cut(self.grid.chunks(self.cols).nth(y + drop).unwrap_or(&[]), cols)).collect();
        let at = (self.cx.min(cols - 1), (self.cy - drop).min(rows - 1));
        self.grid = main;
        let pen = self.pen;
        self.restore();
        self.pen = pen;
        self.refit(cols, rows);
        (self.saved.0, self.saved.1) = (self.cx + self.wrap as usize, self.cy);
        self.saved_grid = Some(std::mem::replace(&mut self.grid, alt));
        (self.cx, self.cy, self.wrap, self.view) = (at.0, at.1, false, 0);
    }

    /// カーソルを、覚えたところに (桁が cols なら、右端に書いたあと)
    fn restore(&mut self) {
        let (x, y, pen) = self.saved;
        (self.cx, self.cy, self.pen, self.wrap) = (x.min(self.cols - 1), y.min(self.rows - 1), pen, x == self.cols);
    }

    /// 元の画面とスクロールバックを、新しい大きさに
    fn refit(&mut self, cols: usize, rows: usize) {
        let old = self.history.len();
        let used = self.grid.chunks(self.cols).rposition(|r| r.iter().any(|c| *c != BLANK)).map_or(0, |y| y + 1).max(self.cy + 1);
        let mut all: Vec<Vec<Cell>> = self.history.drain(..).collect();
        all.extend(self.grid.chunks(self.cols).take(used).map(<[Cell]>::to_vec));
        // 打っている途中の行は、シェルが「何行上から描いた」と覚えていて、次のキーで描きなおすので、行の数を変えない
        let typing = matches!(self.shell, Shell::Prompt | Shell::More);
        let fixed = if typing { self.asked.saturating_sub(self.dropped).min(old + self.cy) } else { all.len() };
        let index = |line: usize| (line.saturating_sub(self.dropped), 0);
        let mut at = [
            (old + self.cy, self.cx + self.wrap as usize),
            (old + self.saved.1, self.saved.0),
            (old, 0),
            (old - self.view, 0),
            index(self.asked),
            index(self.out.0),
            index(self.out.1.unwrap_or(0)),
        ];
        let mut all = rewrap(&all, fixed, cols, &mut at);
        let [cursor, saved, was, seen, asked, from, to] = at;
        // 画面がいっぱいだったなら、いっぱいのまま (広くなった分は、流れた行を戻す)。でなければ、上の端はそのまま
        let over = all.len().saturating_sub(rows);
        let top = if used == self.rows { over } else { was.0.max(over) }.min(cursor.0);
        let mut grid = all.split_off(top);
        grid.resize(rows, vec![BLANK; cols]);
        self.grid = grid.concat();
        self.asked = self.dropped + asked.0;
        self.out = (self.dropped + from.0, self.out.1.map(|_| self.dropped + to.0));
        self.view = if self.view > 0 { top.saturating_sub(seen.0) } else { 0 };
        let gone = all.len().saturating_sub(HISTORY);
        self.dropped += gone;
        self.history = all.split_off(gone).into();
        self.view = self.view.min(self.history.len());
        (self.cols, self.rows) = (cols, rows);
        (self.cx, self.cy, self.wrap) = (cursor.1.min(cols - 1), cursor.0 - top, cursor.1 == cols);
        (self.saved.0, self.saved.1) = (saved.1.min(cols - 1), saved.0.saturating_sub(top).min(rows - 1));
        (self.top, self.bottom) = (0, rows - 1);
        self.dirty = vec![true; rows];
        self.sel = None;
    }

    fn blank(&self) -> Cell {
        Cell { bg: if self.pen.reverse { self.pen.fg } else { self.pen.bg }, ..BLANK }
    }

    fn put(&mut self, c: char) {
        let (c, width) = match char_width(c) {
            // 1 桁の窓に入らない字
            2 if self.cols == 1 => ('□', 1),
            w => (c, w),
        };
        if width == 0 {
            // 結合文字は前の字に重ねる代わりに捨てる (升目は 1 字 1 マスなので)
            return;
        }
        if self.wrap {
            self.wrap = false;
            self.grid[(self.cy + 1) * self.cols - 1].fold = Fold::Yes;
            self.cx = 0;
            self.newline();
        }
        // 2 マスの字が右端に入らなければ、次の行へ (右端は空けておく)
        if width == 2 && self.cx + 1 >= self.cols {
            let blank = self.blank();
            let i = self.cy * self.cols + self.cx;
            self.grid[i] = Cell { fold: Fold::Gap, ..blank };
            self.dirty[self.cy] = true;
            self.cx = 0;
            self.newline();
        }
        let p = self.pen;
        let (fg, bg) = if p.reverse { (p.bg, p.fg) } else { (p.fg, p.bg) };
        let row = self.cy * self.cols;
        // 2 マスの字の半分だけを上書きするなら、もう半分は空白に
        if self.grid[row + self.cx].c == WIDE_CONT && self.cx > 0 {
            self.grid[row + self.cx - 1] = Cell { c: ' ', ..self.grid[row + self.cx - 1] };
        }
        let end = self.cx + width;
        if end < self.cols && self.grid[row + end].c == WIDE_CONT {
            self.grid[row + end] = Cell { c: ' ', ..self.grid[row + end] };
        }
        self.grid[row + self.cx] = Cell { c, fg, bg, bold: p.bold, ul: p.ul, fold: Fold::No };
        if width == 2 {
            self.grid[row + self.cx + 1] = Cell { c: WIDE_CONT, fg, bg, bold: p.bold, ul: p.ul, fold: Fold::No };
        }
        self.dirty[self.cy] = true;
        if self.cx + width >= self.cols {
            self.cx = self.cols - 1;
            self.wrap = true;
        } else {
            self.cx += width;
        }
    }

    fn newline(&mut self) {
        if self.cy == self.bottom {
            self.scroll_up(1);
        } else if self.cy + 1 < self.rows {
            self.cy += 1;
        }
    }

    /// [top, bottom] を n 行上へ (下に空いた行)
    fn scroll_up(&mut self, n: usize) {
        let (t, b, w) = (self.top, self.bottom, self.cols);
        let n = n.min(b - t + 1);
        // 画面の一番上から流れていく行はスクロールバックへ (代わりの画面 (vim など) と、範囲を決めた上下のスクロールはのぞく)
        if t == 0 && self.saved_grid.is_none() {
            for y in 0..n {
                self.history.push_back(self.grid[y * w..(y + 1) * w].to_vec());
                if self.history.len() > HISTORY {
                    self.history.pop_front();
                    self.dropped += 1;
                } else if self.view > 0 {
                    // 見ているところが流れないように
                    self.view += 1;
                }
            }
            self.view = self.view.min(self.history.len());
        }
        self.grid.copy_within((t + n) * w..(b + 1) * w, t * w);
        let blank = self.blank();
        self.grid[(b + 1 - n) * w..(b + 1) * w].fill(blank);
        for y in t..=b {
            self.dirty[y] = true;
        }
    }

    fn scroll_down(&mut self, n: usize) {
        let (t, b, w) = (self.top, self.bottom, self.cols);
        let n = n.min(b - t + 1);
        self.grid.copy_within(t * w..(b + 1 - n) * w, (t + n) * w);
        let blank = self.blank();
        self.grid[t * w..(t + n) * w].fill(blank);
        for y in t..=b {
            self.dirty[y] = true;
        }
    }

    fn clear(&mut self, from: usize, to: usize) {
        let blank = self.blank();
        let to = to.min(self.grid.len());
        if from >= to {
            return;
        }
        self.grid[from..to].fill(blank);
        for y in from / self.cols..=(to - 1) / self.cols {
            self.dirty[y] = true;
        }
    }

    pub fn feed(&mut self, data: &[u8]) {
        for &b in data {
            self.byte(b);
        }
        self.check_selection();
    }

    fn byte(&mut self, b: u8) {
        match self.state {
            State::Ground => {
                if !self.utf8.is_empty() || b >= 0x80 {
                    self.utf8.push(b);
                    match std::str::from_utf8(&self.utf8) {
                        Ok(s) => {
                            let c = s.chars().next().unwrap_or('?');
                            self.utf8.clear();
                            self.put(c);
                        }
                        Err(e) if e.error_len().is_some() || self.utf8.len() >= 4 => {
                            self.utf8.clear();
                            self.put('\u{fffd}');
                        }
                        Err(_) => {}
                    }
                    return;
                }
                self.control_or_put(b);
            }
            State::Esc => {
                self.state = State::Ground;
                match b {
                    b'[' => {
                        self.params.clear();
                        self.state = State::Csi;
                    }
                    b']' => {
                        self.osc.clear();
                        self.state = State::Osc;
                    }
                    b'(' | b')' | b'*' | b'+' | b'#' | b'%' => self.state = State::Skip,
                    b'7' => self.saved = (self.cx, self.cy, self.pen),
                    b'8' => {
                        self.restore();
                        self.wrap = false;
                    }
                    b'D' => self.newline(),
                    b'E' => {
                        self.cx = 0;
                        self.newline();
                    }
                    b'M' => {
                        if self.cy == self.top {
                            self.scroll_down(1);
                        } else if self.cy > 0 {
                            self.cy -= 1;
                        }
                    }
                    b'c' => {
                        let (c, r) = (self.cols, self.rows);
                        *self = Term::new(c, r);
                    }
                    _ => {}
                }
            }
            State::Skip => self.state = State::Ground,
            State::Csi => {
                if (0x30..=0x3f).contains(&b) || b == b' ' {
                    if self.params.len() < 64 {
                        self.params.push(b as char);
                    }
                } else if (0x40..=0x7e).contains(&b) {
                    self.state = State::Ground;
                    let p = std::mem::take(&mut self.params);
                    self.csi(&p, b);
                } else if b == 0x1b {
                    self.state = State::Esc;
                } else {
                    // CSI の中の制御文字はそのまま効く
                    self.control_or_put(b);
                }
            }
            State::Osc => match b {
                0x07 => self.osc_end(),
                0x1b => self.state = State::OscEsc,
                _ => {
                    if self.osc.len() < OSC_MAX {
                        self.osc.push(b);
                    }
                }
            },
            State::OscEsc => {
                self.osc_end();
                // ESC \\ でなければ、つぎの命令がはじまっている
                if b != b'\\' {
                    self.state = State::Esc;
                    self.byte(b);
                }
            }
        }
    }

    fn osc_end(&mut self) {
        self.state = State::Ground;
        // 長くて切ったところが字のまん中なら、その字は捨てる
        let bytes = std::mem::take(&mut self.osc);
        let s = String::from_utf8_lossy(&bytes);
        let s = if bytes.len() == OSC_MAX { s.trim_end_matches('\u{fffd}') } else { &s };
        if let Some(t) = s.strip_prefix("0;").or_else(|| s.strip_prefix("2;")) {
            self.title = Some(t.to_string());
        } else if let Some(m) = s.strip_prefix("133;") {
            self.shell_mark(m);
        } else if let Some((n @ ("10" | "11"), "?")) = s.split_once(';') {
            // 字と地の色は、と聞かれたら (vim は、これで background=dark か light かを決める)
            let [_, r, g, b] = if n == "10" { FG } else { BG }.to_be_bytes();
            self.reply.extend_from_slice(format!("\x1b]{n};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x1b\\").as_bytes());
        }
    }

    fn control_or_put(&mut self, b: u8) {
        match b {
            0x1b => self.state = State::Esc,
            b'\r' => {
                self.cx = 0;
                self.wrap = false;
            }
            b'\n' | 0x0b | 0x0c => {
                self.wrap = false;
                self.newline();
            }
            0x08 => {
                self.wrap = false;
                self.cx = self.cx.saturating_sub(1);
            }
            b'\t' => {
                self.cx = ((self.cx / 8 + 1) * 8).min(self.cols - 1);
            }
            0x07 | 0x00 | 0x0e | 0x0f => {}
            0x20..=0x7e => self.put(b as char),
            _ => {}
        }
    }

    fn csi(&mut self, p: &str, f: u8) {
        // < = > で始まるものは xterm などの別の命令 (vim の ESC[>4;2m はキーの送り方で、下線ではない)。知っているものはない
        if p.starts_with(['<', '=', '>']) {
            return;
        }
        let private = p.starts_with('?');
        let body = p.trim_start_matches(['?', ' ']);
        let nums: Vec<u16> = body.split(';').map(|s| s.parse().unwrap_or(0)).collect();
        let arg = |i: usize, d: u16| nums.get(i).copied().filter(|&v| v != 0).unwrap_or(d) as usize;
        let (w, h) = (self.cols, self.rows);
        if f != b'm' {
            self.wrap = false;
        }
        match f {
            b'A' => self.cy = self.cy.saturating_sub(arg(0, 1)).max(if self.cy >= self.top { self.top } else { 0 }),
            b'B' | b'e' => self.cy = (self.cy + arg(0, 1)).min(if self.cy <= self.bottom { self.bottom } else { h - 1 }),
            b'C' | b'a' => self.cx = (self.cx + arg(0, 1)).min(w - 1),
            b'D' => self.cx = self.cx.saturating_sub(arg(0, 1)),
            b'E' => {
                self.cy = (self.cy + arg(0, 1)).min(h - 1);
                self.cx = 0;
            }
            b'F' => {
                self.cy = self.cy.saturating_sub(arg(0, 1));
                self.cx = 0;
            }
            b'G' | b'`' => self.cx = (arg(0, 1) - 1).min(w - 1),
            b'd' => self.cy = (arg(0, 1) - 1).min(h - 1),
            b'H' | b'f' => {
                self.cy = (arg(0, 1) - 1).min(h - 1);
                self.cx = (arg(1, 1) - 1).min(w - 1);
            }
            b'J' => {
                let here = self.cy * w + self.cx;
                match arg(0, 0) {
                    0 => self.clear(here, w * h),
                    1 => self.clear(0, here + 1),
                    _ => self.clear(0, w * h),
                }
            }
            b'K' => {
                let row = self.cy * w;
                match arg(0, 0) {
                    0 => self.clear(row + self.cx, row + w),
                    1 => self.clear(row, row + self.cx + 1),
                    _ => self.clear(row, row + w),
                }
            }
            b'L' | b'M' if (self.top..=self.bottom).contains(&self.cy) => {
                let t = self.top;
                self.top = self.cy;
                if f == b'L' {
                    self.scroll_down(arg(0, 1));
                } else {
                    self.scroll_up(arg(0, 1));
                }
                self.top = t;
                self.cx = 0;
            }
            b'S' => self.scroll_up(arg(0, 1)),
            b'T' => self.scroll_down(arg(0, 1)),
            b'P' => {
                let n = arg(0, 1).min(w - self.cx);
                let row = self.cy * w;
                self.grid.copy_within(row + self.cx + n..row + w, row + self.cx);
                self.clear(row + w - n, row + w);
            }
            b'@' => {
                let n = arg(0, 1).min(w - self.cx);
                let row = self.cy * w;
                self.grid.copy_within(row + self.cx..row + w - n, row + self.cx + n);
                self.clear(row + self.cx, row + self.cx + n);
            }
            b'X' => {
                let row = self.cy * w;
                self.clear(row + self.cx, row + (self.cx + arg(0, 1)).min(w));
            }
            b'r' if !private => {
                let t = arg(0, 1) - 1;
                let b = arg(1, h as u16).min(h) - 1;
                if t < b {
                    self.top = t;
                    self.bottom = b;
                }
                self.cx = 0;
                self.cy = 0;
            }
            b's' if !private => self.saved = (self.cx, self.cy, self.pen),
            b'u' if !private => self.restore(),
            b'm' if !private => self.sgr(&nums),
            b'n' if !private && arg(0, 0) == 6 => {
                self.reply.extend_from_slice(format!("\x1b[{};{}R", self.cy + 1, self.cx + 1).as_bytes());
            }
            b'n' if !private && arg(0, 0) == 5 => self.reply.extend_from_slice(b"\x1b[0n"),
            b'c' => self.reply.extend_from_slice(b"\x1b[?6c"),
            b'h' | b'l' if private => {
                let on = f == b'h';
                for &n in &nums {
                    match n {
                        1 => self.app_cursor = on,
                        25 => self.cursor_visible = on,
                        1049 | 47 | 1047 => self.alt_screen(on),
                        2004 => self.bracketed = on,
                        _ => {}
                    }
                }
                self.dirty[self.cy] = true;
            }
            _ => {}
        }
        self.dirty[self.cy.min(h - 1)] = true;
    }

    fn alt_screen(&mut self, on: bool) {
        self.view = 0;
        self.sel = None;
        if on && self.saved_grid.is_none() {
            self.saved = (self.cx, self.cy, self.pen);
            self.saved_grid = Some(std::mem::replace(&mut self.grid, vec![BLANK; self.cols * self.rows]));
        } else if !on {
            if let Some(g) = self.saved_grid.take() {
                self.grid = g;
                self.restore();
            }
        }
        self.dirty.fill(true);
    }

    fn sgr(&mut self, nums: &[u16]) {
        let mut i = 0;
        while i < nums.len() {
            let n = nums[i];
            match n {
                0 => self.pen = PEN,
                1 => self.pen.bold = true,
                4 => self.pen.ul = true,
                7 => self.pen.reverse = true,
                22 => self.pen.bold = false,
                24 => self.pen.ul = false,
                27 => self.pen.reverse = false,
                30..=37 => self.pen.fg = PALETTE[(n - 30) as usize],
                39 => self.pen.fg = FG,
                40..=47 => self.pen.bg = PALETTE[(n - 40) as usize],
                49 => self.pen.bg = BG,
                90..=97 => self.pen.fg = PALETTE[(n - 90 + 8) as usize],
                100..=107 => self.pen.bg = PALETTE[(n - 100 + 8) as usize],
                38 | 48 => {
                    let c = match nums.get(i + 1) {
                        Some(5) => {
                            i += 2;
                            nums.get(i).map(|&v| color256(v))
                        }
                        Some(2) => {
                            i += 4;
                            let g = |k: usize| *nums.get(i + k - 3).unwrap_or(&0) as u32 & 255;
                            Some(g(1) << 16 | g(2) << 8 | g(3))
                        }
                        _ => None,
                    };
                    if let Some(c) = c {
                        if n == 38 {
                            self.pen.fg = c;
                        } else {
                            self.pen.bg = c;
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
}

/// 貼りつけるもの text を、シェルに送るバイトに。よそから来た字なので、制御文字 (ESC や C1 の CSI) は落とす: 囲みの終わり
/// (ESC[201~) をまねて抜けだせないし、端末やプログラムへの合図にもならない。タブは残し、改行は Enter (\r) に。
/// 囲まない (bracketed でない) なら、1 行だけのものの終わりの改行は落とす (見る前に動かない)
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let t: String = text.replace("\r\n", "\n").replace('\r', "\n").chars().filter(|&c| c == '\n' || c == '\t' || !c.is_control()).collect();
    let line = t.trim_end_matches('\n');
    let t = if !bracketed && !line.contains('\n') { line } else { &t };
    let t = t.replace('\n', "\r");
    if bracketed && !t.is_empty() { format!("\x1b[200~{}\x1b[201~", t) } else { t }.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(cols: usize, rows: usize, s: &str) -> Term {
        let mut t = Term::new(cols, rows);
        t.feed(s.as_bytes());
        t
    }

    fn pick(t: &mut Term, unit: Unit, from: Spot, to: Spot) -> String {
        t.select(from, unit);
        t.select_to(to);
        t.selection().to_string()
    }

    /// 頭に < = > ? のつくものを、つかないものと読みまちがえない (vim が送るもの)
    #[test]
    fn emoji_widths() {
        assert_eq!(["🎉", "👍", "🍣", "あ"].map(|s| char_width(s.chars().next().unwrap())), [2; 4]);
        assert_eq!(['\u{1F3FD}', '\u{200D}', '\u{FE0F}', '\u{20E3}', '\u{E0067}'].map(char_width), [0; 5], "前の絵文字を変える字");
    }

    #[test]
    fn private_sequences() {
        let mut t = term(10, 3, "\x1b[>4;2m\x1b[?4m\x1b[=1;1ua\x1b[2;3H\x1b[<u\x1b[>1u\x1b[>cb\x1b[4mc");
        assert!(!t.grid[0].ul && !t.grid[12].ul && t.grid[13].ul);
        assert_eq!((t.grid[0].c, t.grid[12].c, t.grid[13].c), ('a', 'b', 'c'));
        assert!(t.reply.is_empty());
        t.feed(b"\x1b[c");
        assert_eq!(t.reply, b"\x1b[?6c");
        t.reply.clear();
        t.feed(b"\x1b]11;?\x07\x1b]11;#ffffff\x07");
        let [_, r, g, b] = BG.to_be_bytes();
        assert_eq!(t.reply, format!("\x1b]11;rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x1b\\").as_bytes());
    }

    /// aish の印から、コマンドの出力と終わりの番号がわかる
    #[test]
    fn marks_of_the_shell() {
        let mut t = term(10, 4, "\x1b]133;A\x07$ ls\r\n");
        assert_eq!((t.shell, t.ran), (Shell::Prompt, 0));
        // 折りかえした行はつなぎ、流れて消えた行も
        t.feed(b"\x1b]133;C\x07one\r\n0123456789abc\r\n3\r\n4\r\n5");
        assert_eq!((t.shell, t.output().as_str()), (Shell::Running, "one\n0123456789abc\n3\n4\n5\n"));
        t.feed(b"\x1b]133;D;7\x07\r\n\x1b]133;A\x07$ ");
        assert_eq!((t.shell, t.ran, t.status), (Shell::Prompt, 1, 7));
        assert_eq!(t.output(), "one\n0123456789abc\n3\n4\n5\n");
        // 改行のないまま終わった: プロンプトは次の行から
        t.feed(b"\x1b[2K\r\x1b]133;C\x07abc\x1b]133;D;0\x07\x1b]133;A\x07$ ");
        assert_eq!((t.output().as_str(), t.text(0).lines().last()), ("abc\n", Some("$")));
        // 何も出さなかった
        t.feed(b"true\r\n\x1b]133;C\x07\x1b]133;D;0\x07\x1b]133;A\x07$ ");
        assert_eq!((t.ran, t.status, t.output().as_str()), (3, 0, ""));
        // clear のあとのもの
        t.feed(b"clear\r\n\x1b]133;C\x07\x1b[H\x1b[2Jnew\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ ");
        assert_eq!(t.output(), "new\n");
        t.feed(b"if\r\n\x1b]133;A;k=s\x07> ");
        assert_eq!(t.shell, Shell::More);
        // 中のシェルを ctrl-d で抜けた
        t.feed(b"\x1b]133;A\x07$ \r\n\x1b]133;D;0\x07");
        assert_eq!((t.ran, t.output().as_str()), (5, ""));
    }

    #[test]
    fn text_of_the_screen() {
        let mut t = term(6, 2, "one\r\n日本 \r\n  \"3\"");
        assert_eq!(t.text(0), "日本\n  \"3\"");
        assert_eq!(t.text(9), "one\n日本\n  \"3\"");
        t.scroll_view(1);
        assert_eq!(t.text(0), "日本\n  \"3\"");
        t.feed(b"\x1b[?1049h\x1b[Hvi");
        assert!(t.full_screen() && t.text(0) == "vi\n");
        t.feed(b"\x1b[?1049l");
        assert!(!t.full_screen() && t.text(0) == "日本\n  \"3\"");
    }

    #[test]
    fn resizing() {
        // 覚えたカーソルは、小さくなった画面の中に
        let mut t = term(20, 10, "\x1b[10;20H\x1b7\x1b[H");
        t.resize(5, 3);
        t.feed(b"\x1b8x\x1b[ux");
        assert_eq!(t.text(0).lines().last(), Some("    x"));
        // 全画面のもの (vim など) のあいだに大きさが変わっても、もとの画面にもどる
        let mut t = term(10, 4, "one\r\ntwo\r\n$ vi\x1b[?1049h\x1b[Hvi");
        t.resize(8, 2);
        assert!(t.full_screen() && t.text(0) == "vi\n", "{:?}", t.text(0));
        t.resize(12, 5);
        t.feed(b"\x1b[?1049l!");
        assert_eq!((t.full_screen(), t.text(0).trim_end()), (false, "one\ntwo\n$ vi!"));
    }

    #[test]
    fn titles() {
        let t = term(10, 3, "\x1b]2;日本 — vim\x1b\\a\x1b]0;b\x1b[2;2Hc");
        assert_eq!((t.title.as_deref(), t.text(0).as_str()), (Some("b"), "a\n c\n"));
        let t = term(10, 3, &format!("\x1b]2;{}\x07", "あ".repeat(200)));
        assert_eq!(t.title, Some("あ".repeat(84)));
        assert_eq!(term(10, 3, "\x1b]2;日本 — vim\x07").title.as_deref(), Some("日本 — vim"));
    }

    #[test]
    fn finding() {
        let mut t = term(14, 5, "  1 fn a() {\r\n  2   日本 b\r\n  3 }\r\nbb");
        assert_eq!((t.find("fn a"), t.find("本  b")), (vec![(4, 0, 4, 1)], vec![(8, 1, 4, 1)]));
        assert_eq!(t.find("b"), [(11, 1, 1, 1), (0, 3, 1, 1), (1, 3, 1, 1)]);
        // 何行も: 字下げと行番号はとばす。空の行は、何でもよい
        assert_eq!((t.find("fn a() {\n    日本\n}\n"), t.find("fn\n\n}")), (vec![(4, 0, 8, 3)], vec![(4, 0, 2, 3)]));
        assert!(["fn a() {\n}", "bb\nb", "fna", "", " \n "].iter().all(|w| t.find(w).is_empty()));
        // さかのぼって見ていれば、見えているところから。折りかえしは、つなぐ
        t.feed(b"\r\n\r\n");
        assert_eq!((t.find("fn a"), t.find("bb")), (vec![], vec![(0, 2, 2, 1)]));
        t.scroll_view(1);
        assert_eq!(t.find("fn a"), [(4, 0, 4, 1)]);
        assert_eq!(term(5, 3, "abcdefg").find("def"), [(0, 0, 5, 2)]);
    }

    #[test]
    fn selecting() {
        let mut t = term(10, 4, "hello you \r\n\r\nabcdefghijKLM\r\n");
        assert_eq!(pick(&mut t, Unit::Char, (0, 1), (0, 4)), "ell");
        assert_eq!(pick(&mut t, Unit::Char, (0, 4), (0, 1)), "ell");
        assert_eq!(pick(&mut t, Unit::Char, (0, 3), (0, 3)), "");
        // 画面は 1 行流れて、はじめの行はスクロールバックに。通し番号はそのまま
        assert_eq!(t.history_len(), 1);
        assert_eq!(t.line_at(0), 1);
        // 行末の空白は落とし、空の行は残し、折りかえしはつなぐ
        assert_eq!(pick(&mut t, Unit::Char, (0, 6), (3, 2)), "you\n\nabcdefghijKL");
        assert_eq!(pick(&mut t, Unit::Word, (0, 7), (0, 7)), "you");
        assert_eq!(pick(&mut t, Unit::Word, (0, 7), (0, 2)), "hello you");
        assert_eq!(pick(&mut t, Unit::Word, (3, 1), (3, 1)), "abcdefghijKLM");
        assert_eq!(pick(&mut t, Unit::Line, (2, 5), (2, 5)), "abcdefghijKLM");
        assert_eq!(pick(&mut t, Unit::Line, (3, 5), (0, 5)), "hello you\n\nabcdefghijKLM");
    }

    #[test]
    fn selecting_wide() {
        // 7 升に 3 字と、空けた右端。半分を指しても 1 字
        let mut t = term(7, 3, "日本語入力です");
        assert_eq!(pick(&mut t, Unit::Char, (0, 1), (0, 3)), "日本");
        assert_eq!(pick(&mut t, Unit::Char, (0, 2), (1, 2)), "本語入");
        assert_eq!(pick(&mut t, Unit::Line, (1, 0), (1, 0)), "日本語入力です");
        assert_eq!(pick(&mut t, Unit::Word, (0, 4), (0, 4)), "日本語入力です");
        t.feed(b"\x1b[H\x1b[2Jls /usr/bin");
        assert_eq!(t.selection(), "");
        assert_eq!(pick(&mut t, Unit::Word, (0, 4), (0, 4)), "/usr/bin");
    }

    #[test]
    fn selection_and_output() {
        let mut t = term(10, 3, "one\r\ntwo\r\nthree");
        assert_eq!(pick(&mut t, Unit::Char, (1, 0), (1, 3)), "two");
        // 流れても、同じ字のまま
        t.feed(b"\r\nfour\r\nfive");
        assert_eq!((t.selection(), t.selected()), ("two", Some(((1, 0), (1, 3)))));
        // ほかのところが変わるのはよく、選んだところが変わればやめる
        assert_eq!(pick(&mut t, Unit::Char, (3, 0), (3, 4)), "four");
        t.feed(b"!");
        assert_eq!(t.selection(), "four");
        t.feed(b"\x1b[2;2HX");
        assert_eq!(t.selected(), None);
        // 捨てた行
        pick(&mut t, Unit::Char, (1, 0), (1, 3));
        for _ in 0..HISTORY + 5 {
            t.feed(b"\r\n");
        }
        assert_eq!(t.selected(), None);
        assert!(t.line(0).is_empty());
        // 代わりの画面、大きさ
        let top = t.line_at(0);
        pick(&mut t, Unit::Line, (top, 0), (top + 1, 0));
        t.feed(b"\x1b[?1049h\x1b[Hfull");
        assert_eq!(t.selected(), None);
        let top = t.line_at(0);
        assert_eq!(pick(&mut t, Unit::Line, (top, 0), (top, 0)), "full");
        t.resize(20, 2);
        assert_eq!(t.selected(), None);
    }

    /// 折りかえしをつないだ、すべての行 (スクロールバックから)
    fn whole(t: &Term) -> String {
        let mut s = String::new();
        for n in t.dropped..t.lines_end() {
            s.extend(t.line(n).iter().filter(|c| c.c != WIDE_CONT && c.fold != Fold::Gap).map(|c| c.c));
            if t.fold(n) == Fold::No {
                s.truncate(s.trim_end_matches(' ').len());
                s.push('\n');
            }
        }
        s.trim_end_matches('\n').into()
    }

    #[test]
    fn folding_again() {
        let mut t = term(10, 4, "one\r\n0123456789abc\r\nあいうえおかき\r\n$ ");
        assert_eq!(t.text(9), "one\n0123456789\nabc\nあいうえお\nかき\n$");
        // せまくして戻しても、同じ。いっぱいだった画面は、いっぱいのまま
        let was = t.text(9);
        t.resize(7, 4);
        assert_eq!(t.text(0), "あいう\nえおか\nき\n$");
        assert_eq!((t.text(9), t.cx, t.cy), ("one\n0123456\n789abc\nあいう\nえおか\nき\n$".into(), 2, 3));
        t.resize(10, 4);
        assert_eq!((t.text(9), t.text(0), t.cx, t.cy), (was, "abc\nあいうえお\nかき\n$".into(), 2, 3));
        // 広く: 流れた行が戻る
        t.resize(20, 9);
        assert_eq!((t.text(0), t.history_len()), ("one\n0123456789abc\nあいうえおかき\n$\n\n\n\n\n".into(), 0));
        t.feed(b"ls");
        assert_eq!(t.text(0).lines().nth(3), Some("$ ls"));
        // いっぱいでなければ (clear のあとなど)、前のものを戻さない
        let mut t = term(10, 3, "1\r\n2\r\n3\r\n4\r\n\x1b[H\x1b[2Jnew");
        t.resize(12, 5);
        assert_eq!(t.text(0), "new\n\n\n\n");
        // 右端まで書いたところ。つぎの字は、つづきに
        let mut t = term(6, 3, "012345");
        t.resize(4, 3);
        t.feed(b"6");
        assert_eq!((t.text(0).as_str(), whole(&t).as_str()), ("0123\n456\n", "0123456"));
        // さかのぼって見ているところは、そのまま
        let mut t = term(10, 2, &(0..30).map(|i| format!("{}{}\r\n", i, "-".repeat(i % 20))).collect::<String>());
        let top = |t: &Term| (0..3).map(|x| t.view_cell(x, 0).c).collect::<String>();
        while !top(&t).starts_with("15-") {
            assert!(t.scroll_view(1));
        }
        let was = top(&t);
        for (w, h) in [(7, 3), (30, 5), (10, 2)] {
            t.resize(w, h);
            assert_eq!(top(&t), was, "{}x{}", w, h);
        }
    }

    #[test]
    fn folding_under_vim() {
        let mut t = term(12, 4, "$ make a long line\r\n$ vim");
        t.feed(b"\x1b[?1049h\x1b[H~ vim ~ vim ~");
        t.resize(8, 3);
        assert!(t.full_screen() && t.text(0).starts_with("~ vim ~"));
        t.resize(5, 2);
        t.resize(12, 4);
        t.feed(b"\x1b[?1049l");
        assert_eq!((t.text(9).as_str(), t.cx, t.cy), ("$ make a lon\ng line\n$ vim\n", 5, 2));
    }

    #[test]
    fn folding_around_a_prompt() {
        // プロンプトと打っている途中のものは、シェルが描きなおす: 行の数は同じまま。出力は折りなおす
        let mut t = term(10, 6, "\x1b]133;A\x07$ x\r\n\x1b]133;C\x070123456789abc\r\n\x1b]133;D;0\x07\x1b]133;A\x07[dir]\r\n$ 01234567890");
        assert_eq!((t.text(0).as_str(), t.cx, t.cy), ("$ x\n0123456789\nabc\n[dir]\n$ 01234567\n890", 3, 5));
        t.resize(5, 8);
        assert_eq!((t.text(9).as_str(), t.cx), ("$ x\n01234\n56789\nabc\n[dir]\n$ 012\n890\n", 3));
        assert_eq!((t.here() - t.asked, t.output().as_str()), (2, "0123456789abc\n"));
        // シェルは、2 行上から描きなおす
        t.feed(b"\x1b[2A\r\x1b[J[dir]\r\n$ 01234567890!");
        assert_eq!(t.text(9), "$ x\n01234\n56789\nabc\n[dir]\n$ 012\n34567\n890!");
    }

    /// でたらめな字と大きさで: 字は消えず、増えず、カーソルは同じ字のうしろ
    #[test]
    fn folding_keeps_every_letter() {
        let mut seed = 7u32;
        let mut dice = |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) % n
        };
        let mut t = term(4, 3, "あいう\r\nえa");
        for w in [1, 3, 1, 9] {
            t.resize(w, 2);
            t.feed("お".as_bytes());
            assert!(t.grid.len() == w * 2 && t.history.iter().all(|r| r.len() == w));
        }
        for _ in 0..300 {
            let mut t = Term::new(2 + dice(30) as usize, 1 + dice(8) as usize);
            for _ in 0..dice(12) {
                let line: String = (0..dice(50)).map(|_| ['a', 'b', ' ', 'あ', '🎉', '9'][dice(6) as usize]).collect();
                let color = ["", "\x1b[44m", "\x1b[0m"][dice(3) as usize];
                t.feed(format!("{}{}{}", color, line, if dice(4) > 0 { "\r\n" } else { "" }).as_bytes());
            }
            t.feed(b"x");
            let mut was = whole(&t);
            for _ in 0..6 {
                let (w, h) = (2 + dice(40) as usize, 1 + dice(9) as usize);
                t.resize(w, h);
                assert_eq!(whole(&t), was, "{}x{}", w, h);
                t.feed(b"y");
                was.push('y');
                assert_eq!(whole(&t), was, "{}x{}", w, h);
                assert!(t.grid.len() == w * h && t.history.iter().all(|r| r.len() == w));
            }
        }
    }

    #[test]
    fn pasting() {
        let p = |s: &str, b| String::from_utf8(paste_bytes(s, b)).unwrap();
        assert_eq!(p("ls -l\n", false), "ls -l");
        assert_eq!(p("a\r\n\tb\n", false), "a\r\tb\r");
        assert_eq!(p("ls\n", true), "\x1b[200~ls\r\x1b[201~");
        assert_eq!(p("日本\x1b[201~\rrm x\u{9b}201~\x03\x7f", true), "\x1b[200~日本[201~\rrm x201~\x1b[201~");
        assert_eq!(p("", true), "");
        let mut t = term(10, 2, "\x1b[?2004h");
        assert!(t.bracketed);
        t.feed(b"\x1b[?2004l");
        assert!(!t.bracketed);
    }
}
