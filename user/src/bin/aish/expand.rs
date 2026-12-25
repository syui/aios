// 語の展開: ~、$NAME ${...} $(...) `...` $((...))、クォート、IFS で分ける、ワイルドカード
use crate::Shell;
use crate::bytes::{self, dec};
use crate::glob::{self, GLOB_ONE, GLOB_SET, GLOB_STAR};
use crate::parse;

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    /// コマンドの引数: 分けて、ワイルドカードを広げる
    Fields,
    /// case の語、つけかえ先、heredoc: 1 つの文字列のまま
    Single,
    /// 代入の右辺: Single と同じで、: のあとの ~ も広げる
    Assign,
    /// case のパターン、${x#pat}: クォートの外の * ? [ を印にしたまま
    Pattern,
    /// [[ x =~ 正規表現 ]]: クォートの中の記号は \ をつけて、ただの字に
    Regex,
}

/// クォートの中のように広げるところ
#[derive(Clone, Copy, PartialEq)]
enum Within {
    /// "..." (閉じる " まで)
    Quotes,
    /// ヒアドキュメントの中身 (" はただの文字で、前の \ も残る)
    Here,
    /// "..." かヒアドキュメントの中の ${x-ここ} (" ははずす。' はただの文字)
    Word,
}

/// 展開の途中: できた語と作りかけの語
struct Out {
    mode: Mode,
    ifs: String,
    fields: Vec<String>,
    cur: String,
    /// 作りかけの語が (空でも) ある ("" や '' があった)
    has: bool,
    /// いまの語の前を、IFS の空白で切った (つぎの空白でない区切りは、それと合わせて 1 つ)
    spaced: bool,
    /// 要素のない "$@" か "${a[@]}" があった ("..." がそれだけなら、語を作らない)
    empty_at: bool,
}

impl Out {
    fn new(mode: Mode, ifs: String) -> Out {
        Out { mode, ifs, fields: vec![], cur: String::new(), has: false, spaced: false, empty_at: false }
    }

    fn lit(&mut self, c: char, quoted: bool) {
        match (self.mode, c) {
            (Mode::Fields | Mode::Pattern, '*') if !quoted => return self.cur.push(GLOB_STAR),
            (Mode::Fields | Mode::Pattern, '?') if !quoted => return self.cur.push(GLOB_ONE),
            (Mode::Fields | Mode::Pattern, '[') if !quoted => return self.cur.push(GLOB_SET),
            (Mode::Regex, _) if quoted => self.cur.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
            _ => self.cur.push(c),
        }
    }

    fn quoted(&mut self, s: &str) {
        match self.mode {
            Mode::Regex => self.cur.push_str(&regex::escape(s)),
            _ => self.cur.push_str(s),
        }
        self.has = true;
    }

    /// クォートの外の展開の結果: IFS で分け、* ? [ は広げる
    fn unquoted(&mut self, s: &str) {
        if self.mode != Mode::Fields {
            for c in s.chars() {
                self.lit(c, false);
            }
            return;
        }
        for c in s.chars() {
            if self.ifs.contains(c) {
                self.separate(c);
            } else {
                self.lit(c, false);
            }
        }
    }

    /// IFS の文字 c で切る。空白 (スペース、タブ、改行) はいくつ続いても 1 つで、語を作らない。ほかのもの (: など) は
    /// 1 つごとに語を終わらせるので、続けば空の語ができる (終わりの 1 つのあとには、できない)
    fn separate(&mut self, c: char) {
        let making = self.has || !self.cur.is_empty();
        if matches!(c, ' ' | '\t' | '\n') {
            if making {
                self.split();
                self.spaced = true;
            }
            return;
        }
        if making || !self.spaced {
            self.has = true;
            self.split();
        }
        self.spaced = false;
    }

    fn split(&mut self) {
        if self.has || !self.cur.is_empty() {
            self.fields.push(std::mem::take(&mut self.cur));
        }
        self.has = false;
        self.spaced = false;
    }
}

/// 字のならび (字, \ で守られているか) を IFS で分ける (read -a)
pub fn split_ifs(s: &[(char, bool)], ifs: &str) -> Vec<String> {
    let mut o = Out::new(Mode::Fields, String::new());
    for &(c, kept) in s {
        if !kept && ifs.contains(c) { o.separate(c) } else { o.cur.push(c) }
    }
    o.split();
    o.fields
}

/// i の ( を閉じる ) の位置 (なければ cs の長さ)。クォート、\、$( )、${ }、` `、行の終わりまでの #、ヒアドキュメントの中身は
/// 飛ばし、case の「パターン)」の ) は数えない
pub fn close_paren(cs: &[char], i: usize) -> usize {
    let quote = |mut j: usize, q: char, esc: bool| {
        j += 1;
        while j < cs.len() && cs[j] != q {
            j += if esc && cs[j] == '\\' { 2 } else { 1 };
        }
        j
    };
    let arith = cs.get(i + 1) == Some(&'(');
    let mut depth = 0;
    let mut cases: Vec<usize> = vec![]; // 開いている case のある ( の深さ
    let mut header = false; // case と in のあいだ
    let mut command = true; // ここの語はコマンドの名前 (case と esac は、そこでだけ特別)
    let mut docs: Vec<(String, bool)> = vec![]; // つぎの行から始まるヒアドキュメント (終わりの語、<<- か)
    let mut j = i;
    while j < cs.len() {
        let c = cs[j];
        let begin = j == i || cs[j - 1].is_whitespace() || matches!(cs[j - 1], ';' | '&' | '|' | '(' | ')');
        match c {
            '\\' => j += 1,
            '\'' => {
                j = quote(j, '\'', j > 0 && cs[j - 1] == '$');
                command = false;
            }
            '"' => {
                j = dquote_end(cs, j);
                command = false;
            }
            '`' => {
                j = quote(j, '`', true);
                command = false;
            }
            '$' if cs.get(j + 1) == Some(&'(') => {
                j = close_paren(cs, j + 1);
                command = false;
            }
            '$' if cs.get(j + 1) == Some(&'{') => {
                j = matching(cs, j + 1, '{', '}');
                command = false;
            }
            '#' if begin && !arith => {
                while j + 1 < cs.len() && cs[j + 1] != '\n' {
                    j += 1;
                }
            }
            '<' if !arith && cs[j..].starts_with(&['<', '<', '<']) => j += 2,
            '<' if !arith && cs.get(j + 1) == Some(&'<') => {
                let strip = cs.get(j + 2) == Some(&'-');
                j += 2 + strip as usize;
                while matches!(cs.get(j), Some(' ' | '\t')) {
                    j += 1;
                }
                let mut word = String::new();
                while let Some(&x) = cs.get(j).filter(|x| !x.is_whitespace() && !matches!(x, ';' | '&' | '|' | '<' | '>' | '(' | ')')) {
                    if !matches!(x, '\'' | '"' | '\\') {
                        word.push(x);
                    }
                    j += 1;
                }
                docs.push((word, strip));
                continue;
            }
            '\n' => {
                command = true;
                for (word, strip) in docs.drain(..) {
                    // 終わりの語の行まで。なければ、ヒアドキュメントではなかった ((( x << 2 )) など)
                    let mut k = j + 1;
                    while k < cs.len() {
                        let end = cs[k..].iter().position(|&x| x == '\n').map_or(cs.len(), |p| k + p);
                        let line: String = cs[k..end].iter().collect();
                        if if strip { line.trim_start_matches('\t') } else { &line } == word {
                            j = end - 1;
                            break;
                        }
                        k = end + 1;
                    }
                }
            }
            ';' | '&' | '|' => command = true,
            '(' => {
                depth += 1;
                command = true;
            }
            ')' if cases.last() == Some(&depth) && !header => command = true,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return j;
                }
            }
            _ if begin && !arith && !c.is_whitespace() => {
                let n = cs[j..].iter().take_while(|x| !x.is_whitespace() && !matches!(x, ';' | '&' | '|' | '<' | '>' | '(' | ')' | '\'' | '"' | '`' | '$' | '\\')).count();
                let w: String = cs[j..j + n].iter().collect();
                match w.as_str() {
                    "case" if command => {
                        cases.push(depth);
                        (header, command) = (true, false);
                    }
                    "in" if header => (header, command) = (false, true),
                    "esac" if command && cases.last() == Some(&depth) => {
                        cases.pop();
                        command = false;
                    }
                    "if" | "then" | "elif" | "else" | "while" | "until" | "do" | "{" | "!" | "time" if command => {}
                    _ => command = false,
                }
                j += n.max(1) - 1;
            }
            _ => {}
        }
        j += 1;
    }
    cs.len()
}

/// i から始まる open に対応する close の位置 (クォートと \ を飛ばす)
fn matching(cs: &[char], i: usize, open: char, close: char) -> usize {
    if open == '(' {
        return close_paren(cs, i);
    }
    let mut depth = 0;
    let mut j = i;
    while j < cs.len() {
        match cs[j] {
            '\\' => j += 1,
            '"' => j = dquote_end(cs, j),
            '$' if cs.get(j + 1) == Some(&'(') => j = close_paren(cs, j + 1),
            c if c == open => depth += 1,
            c if c == close => {
                depth -= 1;
                if depth == 0 {
                    return j;
                }
            }
            _ => {}
        }
        j += 1;
    }
    cs.len()
}

/// cs[i] の " を閉じる " の位置 (なければ終わり)。中の $(...) は、その中の " ごと飛ばす
fn dquote_end(cs: &[char], i: usize) -> usize {
    let mut j = i + 1;
    while j < cs.len() && cs[j] != '"' {
        match cs[j] {
            '\\' => j += 1,
            '$' if cs.get(j + 1) == Some(&'(') => j = matching(cs, j + 1, '(', ')'),
            _ => {}
        }
        j += 1;
    }
    j.min(cs.len())
}

/// ブレース展開 (bash と zsh): a{b,c}d → abd acd、{1..3} → 1 2 3、{a..c} → a b c。
/// クォートの中、${...}、$(...) の中は見ない。広げるものがなければ None
pub fn braces(w: &str) -> Option<Vec<String>> {
    let cs: Vec<char> = w.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        match cs[i] {
            '\\' => i += 2,
            '\'' => {
                i += 1;
                while i < cs.len() && cs[i] != '\'' {
                    i += 1;
                }
                i += 1;
            }
            '"' => i = dquote_end(&cs, i) + 1,
            '$' if matches!(cs.get(i + 1), Some('{' | '(')) => {
                let (o, c) = if cs[i + 1] == '{' { ('{', '}') } else { ('(', ')') };
                i = matching(&cs, i + 1, o, c) + 1;
            }
            '{' => {
                // 対になる } と、いちばん外の , を探す
                let mut depth = 0;
                let mut j = i;
                let mut commas = vec![];
                let mut end = None;
                while j < cs.len() {
                    match cs[j] {
                        '\\' => j += 1,
                        '"' => j = dquote_end(&cs, j),
                        q @ ('\'' | '`') => {
                            j += 1;
                            while j < cs.len() && cs[j] != q {
                                j += 1;
                            }
                        }
                        '$' if cs.get(j + 1) == Some(&'(') => j = matching(&cs, j + 1, '(', ')'),
                        '$' if cs.get(j + 1) == Some(&'{') => j = matching(&cs, j + 1, '{', '}'),
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                end = Some(j);
                                break;
                            }
                        }
                        ',' if depth == 1 => commas.push(j),
                        _ => {}
                    }
                    j += 1;
                }
                let Some(e) = end else { return None };
                let pre: String = cs[..i].iter().collect();
                let post: String = cs[e + 1..].iter().collect();
                let inner: String = cs[i + 1..e].iter().collect();
                let items: Vec<String> = if !commas.is_empty() {
                    let mut v = vec![];
                    let mut st = i + 1;
                    for &c in commas.iter().chain(std::iter::once(&e)) {
                        v.push(cs[st..c].iter().collect());
                        st = c + 1;
                    }
                    v
                } else if let Some(r) = range(&inner) {
                    r
                } else {
                    // {x} や ${ でないただの { は、そのまま (find -exec {} など)。その先を見る
                    i += 1;
                    continue;
                };
                let mut out = vec![];
                for it in items {
                    let w = format!("{}{}{}", pre, it, post);
                    match braces(&w) {
                        Some(v) => out.extend(v),
                        None => out.push(w),
                    }
                }
                return Some(out);
            }
            _ => i += 1,
        }
    }
    None
}

/// 語の終わりの zsh の修飾 (N) (.) (/) (@) とその前
pub fn glob_qualifier(w: &str) -> Option<(&str, String)> {
    let base = w.strip_suffix(')')?;
    let k = base.rfind('(')?;
    let q = &base[k + 1..];
    if q.is_empty() || !q.chars().all(|c| matches!(c, 'N' | '.' | '/' | '@')) {
        return None;
    }
    let base = &base[..k];
    // ワイルドカードのない語 (a(/) や top.rs(.)) にも、zsh と同じく修飾をつけられる
    (!base.is_empty()).then(|| (base, q.to_string()))
}

/// {1..5} {5..1} {01..10} {a..e} {1..10..2} の中身
fn range(s: &str) -> Option<Vec<String>> {
    let p: Vec<&str> = s.split("..").collect();
    if !(2..=3).contains(&p.len()) {
        return None;
    }
    let step: i64 = p.get(2).map_or(Some(1), |x| x.parse::<i64>().ok().map(|n| n.abs().max(1)))?;
    if let (Ok(a), Ok(b)) = (p[0].parse::<i64>(), p[1].parse::<i64>()) {
        // 0 で始まるものは桁をそろえる
        let width = if (p[0].starts_with('0') && p[0].len() > 1) || (p[1].starts_with('0') && p[1].len() > 1) { p[0].len().max(p[1].len()) } else { 0 };
        let n = ((a - b).abs() / step + 1) as usize;
        if n > 100_000 {
            return None;
        }
        let dir = if a <= b { step } else { -step };
        return Some((0..n).map(|k| format!("{:0w$}", a + dir * k as i64, w = width)).collect());
    }
    let (a, b): (Vec<char>, Vec<char>) = (p[0].chars().collect(), p[1].chars().collect());
    if a.len() == 1 && b.len() == 1 && a[0].is_ascii_alphabetic() && b[0].is_ascii_alphabetic() {
        let (x, y) = (a[0] as i64, b[0] as i64);
        let n = ((x - y).abs() / step + 1) as usize;
        let dir = if x <= y { step } else { -step };
        return Some((0..n).map(|k| char::from_u32((x + dir * k as i64) as u32).unwrap_or('?').to_string()).collect());
    }
    None
}

impl Shell {
    /// 語を展開する。Fields なら 0 個以上の語、ほかは 1 つ
    pub fn expand(&mut self, w: &str, mode: Mode) -> Result<Vec<String>, String> {
        // ブレース展開は引数のときだけ、ほかの展開の前に
        if mode == Mode::Fields
            && let Some(ws) = braces(w)
        {
            let mut out = vec![];
            for x in ws {
                out.extend(self.expand_nobrace(&x)?);
            }
            return Ok(out);
        }
        self.expand_nobrace_mode(w, mode)
    }

    fn expand_nobrace(&mut self, w: &str) -> Result<Vec<String>, String> {
        self.expand_nobrace_mode(w, Mode::Fields)
    }

    fn expand_nobrace_mode(&mut self, w: &str, mode: Mode) -> Result<Vec<String>, String> {
        // zsh のワイルドカードの修飾: *.zsh(N) (当たらなければ消す)、(.) (/) (@)
        let (w, qual) = match glob_qualifier(w) {
            Some((base, q)) if mode == Mode::Fields => (base, q),
            _ => (w, String::new()),
        };
        let ifs = self.get_var("IFS").unwrap_or_else(|| " \t\n".into());
        let mut o = Out::new(mode, ifs);
        self.walk(w, &mut o, false)?;
        o.split();
        let fields = o.fields;
        Ok(match mode {
            Mode::Fields => {
                let null = self.opt("nullglob") || qual.contains('N');
                let dots = self.opt("dotglob");
                let mut v: Vec<String> = fields.iter().flat_map(|f| if self.noglob { vec![glob::unmark(f)] } else if null { glob::glob_or_none(f, dots) } else { glob::glob(f, dots) }).collect();
                // 修飾 (.) はふつうのファイル、(/) はディレクトリ、(@) はリンクだけ
                if qual.contains(['.', '/', '@']) {
                    v.retain(|p| {
                        let p = bytes::path(p);
                        let m = std::fs::symlink_metadata(&p);
                        (qual.contains('.') && m.as_ref().is_ok_and(|m| m.is_file()))
                            || (qual.contains('/') && std::fs::metadata(&p).is_ok_and(|m| m.is_dir()))
                            || (qual.contains('@') && m.as_ref().is_ok_and(|m| m.file_type().is_symlink()))
                    });
                }
                v
            }
            _ => vec![fields.join(" ")],
        })
    }

    /// 語を、クォートの外から読んで o に足す。alt: 語ではなく ${x-ここ} ${x+ここ} の中 (そのままの字も IFS で分ける)
    fn walk(&mut self, w: &str, o: &mut Out, alt: bool) -> Result<(), String> {
        let cs: Vec<char> = w.chars().collect();
        let mut i = 0;
        let assign = o.mode == Mode::Assign;
        if let Some((home, n)) = self.tilde(&cs, assign) {
            o.quoted(&home);
            i = n;
        }
        while i < cs.len() {
            let c = cs[i];
            i += 1;
            match c {
                '\\' => {
                    if let Some(&n) = cs.get(i) {
                        o.lit(n, true);
                        o.has = true;
                        i += 1;
                    }
                }
                '\'' => {
                    let end = cs[i..].iter().position(|&c| c == '\'').map_or(cs.len(), |p| i + p);
                    o.quoted(&cs[i..end].iter().collect::<String>());
                    i = end + 1;
                }
                '"' => {
                    let had = o.has;
                    o.has = true;
                    o.empty_at = false;
                    let before = (o.fields.len(), o.cur.len());
                    i = self.dquoted(&cs, i, o, Within::Quotes)? + 1;
                    // "$@" だけで引数がなければ、語を作らない
                    if o.empty_at && before == (o.fields.len(), o.cur.len()) {
                        o.has = had;
                    }
                }
                '$' => i = self.dollar(&cs, i, o, false)?,
                '`' => i = self.backquote(&cs, i, o, false, false),
                // <(...) >(...): コマンドとパイプでつないで、その口の名前 (/dev/fd/N)
                '<' | '>' if cs.get(i) == Some(&'(') => {
                    let end = matching(&cs, i, '(', ')');
                    let src: String = cs[i + 1..end.min(cs.len())].iter().collect();
                    let v = self.proc_subst(&src, c == '>');
                    o.quoted(&v);
                    i = end + 1;
                }
                c if alt => o.unquoted(c.encode_utf8(&mut [0; 4])),
                ':' if assign => {
                    o.lit(c, false);
                    if let Some((home, n)) = self.tilde(&cs[i..], true) {
                        o.quoted(&home);
                        i += n;
                    }
                }
                c => o.lit(c, false),
            }
        }
        Ok(())
    }

    /// ~ ~/... ~USER ~+ ~- (assign なら : でも終わる) ではじまるなら、そのディレクトリと、使った字の数
    fn tilde(&self, cs: &[char], assign: bool) -> Option<(String, usize)> {
        if cs.first() != Some(&'~') {
            return None;
        }
        let n = cs.iter().position(|&c| c == '/' || assign && c == ':').unwrap_or(cs.len());
        let name: String = cs[1..n].iter().collect();
        let home = |pw: *const libc::passwd| (!pw.is_null()).then(|| dec(unsafe { std::ffi::CStr::from_ptr((*pw).pw_dir) }.to_bytes()));
        let dir = match name.as_str() {
            "" => self.get_var("HOME").or_else(|| home(unsafe { libc::getpwuid(libc::getuid()) }))?,
            "+" => self.get_var("PWD")?,
            "-" => self.get_var("OLDPWD")?,
            _ if name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) => home(unsafe { libc::getpwnam(crate::cstr(&name).as_ptr()) })?,
            _ => return None,
        };
        Some((dir, n))
    }

    /// 1 つの文字列に
    pub fn expand_one(&mut self, w: &str) -> Result<String, String> {
        Ok(self.expand(w, Mode::Single)?.pop().unwrap_or_default())
    }

    /// クォートの中のように、$ ` \ だけを広げて、分けない (どこの中かは Within)。i から読んで、終わったところを返す
    /// (Quotes なら閉じる " の位置)
    fn dquoted(&mut self, cs: &[char], mut i: usize, o: &mut Out, within: Within) -> Result<usize, String> {
        while i < cs.len() && !(within == Within::Quotes && cs[i] == '"') {
            let c = cs[i];
            i += 1;
            match c {
                '"' if within == Within::Word => {}
                '\\' if match cs.get(i) {
                    Some('$' | '`' | '\\' | '\n') => true,
                    Some('"') => within != Within::Here,
                    Some('}') => within == Within::Word,
                    _ => false,
                } =>
                {
                    if cs[i] != '\n' {
                        o.lit(cs[i], true);
                    }
                    i += 1;
                }
                '$' if cs.get(i) == Some(&'@') => {
                    // "$@" は引数ごとに別の語
                    i += 1;
                    let ps = self.params.get(1..).unwrap_or(&[]).to_vec();
                    self.put_array(o, &ps, true, true);
                }
                '$' => i = self.dollar(cs, i, o, true)?,
                '`' => i = self.backquote(cs, i, o, true, within != Within::Here),
                c => o.lit(c, true),
            }
        }
        Ok(i)
    }

    /// ヒアドキュメントの中身 (区切りにクォートがないもの)
    pub fn expand_heredoc(&mut self, s: &str) -> Result<String, String> {
        let cs: Vec<char> = s.chars().collect();
        let mut o = Out::new(Mode::Single, String::new());
        o.has = true;
        self.dquoted(&cs, 0, &mut o, Within::Here)?;
        o.split();
        Ok(o.fields.join(" "))
    }

    /// 式の中 ($(( ))、(( ))、${x:式}): $ と ` だけを広げる ("..." の中のように。<( や ~ は、式の記号)
    pub fn expand_math(&mut self, s: &str) -> Result<String, String> {
        self.expand_heredoc(s)
    }

    /// `...` (i は ` の次)。dq: "..." の中 (\" は " になる。ヒアドキュメントの中では、ならない)
    fn backquote(&mut self, cs: &[char], mut i: usize, o: &mut Out, quoted: bool, dq: bool) -> usize {
        let mut src = String::new();
        while i < cs.len() && cs[i] != '`' {
            if cs[i] == '\\' && (matches!(cs.get(i + 1), Some('$' | '`' | '\\')) || dq && cs.get(i + 1) == Some(&'"')) {
                i += 1;
            }
            src.push(cs[i]);
            i += 1;
        }
        let v = self.command_subst(&src);
        if quoted { o.quoted(&v) } else { o.unquoted(&v) }
        i + 1
    }

    /// $ の後ろ (i は $ の次)。続きの位置を返す
    fn dollar(&mut self, cs: &[char], i: usize, o: &mut Out, quoted: bool) -> Result<usize, String> {
        let put = |sh: &mut Shell, o: &mut Out, v: &str| {
            let _ = sh;
            if quoted { o.quoted(v) } else { o.unquoted(v) }
        };
        match cs.get(i) {
            // ${v//$'\n'/,} のように ${...} の中に残った $'...' (語の中のものは字句のときにほどいてある)
            Some('\'') if !quoted => {
                let mut k = i + 1;
                let mut raw = String::new();
                while k < cs.len() && cs[k] != '\'' {
                    if cs[k] == '\\' && k + 1 < cs.len() {
                        raw.push(cs[k]);
                        k += 1;
                    }
                    raw.push(cs[k]);
                    k += 1;
                }
                o.quoted(&parse::ansi_c(&raw));
                Ok(k + 1)
            }
            Some('(') if cs.get(i + 1) == Some(&'(') => {
                // $(( 式 ))
                let end = matching(cs, i, '(', ')');
                let inner: String = cs[i + 2..end.saturating_sub(1).max(i + 2)].iter().collect();
                let text = self.expand_math(&inner)?;
                let v = self.arith(&text)?;
                put(self, o, &v.to_string());
                Ok(end + 1)
            }
            Some('[') => {
                // $[ 式 ] (古い bash の $(( )))
                let end = matching(cs, i, '[', ']');
                let inner: String = cs[i + 1..end.min(cs.len())].iter().collect();
                let text = self.expand_math(&inner)?;
                let v = self.arith(&text)?;
                put(self, o, &v.to_string());
                Ok(end + 1)
            }
            Some('(') => {
                let end = matching(cs, i, '(', ')');
                let src: String = cs[i + 1..end.min(cs.len())].iter().collect();
                // $(< FILE): ファイルの中身 (cat を起こさない。bash と同じ)
                if let Some(f) = src.trim().strip_prefix('<').filter(|f| !f.starts_with(['<', '('])) {
                    let f = self.expand_one(f.trim())?;
                    let v = match std::fs::read(bytes::path(&f)) {
                        Ok(b) => dec(&b).trim_end_matches('\n').to_string(),
                        Err(e) => {
                            eprintln!("{}: {}: {}", crate::shell_name(), f, crate::err_text(&e));
                            self.subst_status = Some(1);
                            String::new()
                        }
                    };
                    put(self, o, &v);
                    return Ok(end + 1);
                }
                let v = self.command_subst(&src);
                put(self, o, &v);
                Ok(end + 1)
            }
            Some('{') => {
                let end = matching(cs, i, '{', '}');
                let inner: String = cs[i + 1..end.min(cs.len())].iter().collect();
                self.param_expr(&inner, o, quoted)?;
                Ok(end + 1)
            }
            Some('@' | '*') if !quoted => {
                let ps = self.params.get(1..).unwrap_or(&[]).to_vec();
                self.put_array(o, &ps, false, cs[i] == '@');
                Ok(i + 1)
            }
            Some(&c) if matches!(c, '?' | '$' | '#' | '!' | '*' | '-') || c.is_ascii_digit() => {
                let v = match self.special(&c.to_string()) {
                    None if self.nounset => return Err(format!("${}: unbound variable", c)),
                    v => v.unwrap_or_default(),
                };
                put(self, o, &v);
                Ok(i + 1)
            }
            // $"...": 訳のある文 (訳はしないので、"..." と同じ)
            Some('"') if !quoted => Ok(i),
            Some(&c) if c.is_ascii_alphabetic() || c == '_' => {
                let mut j = i;
                while j < cs.len() && (cs[j].is_ascii_alphanumeric() || cs[j] == '_') {
                    j += 1;
                }
                let name: String = cs[i..j].iter().collect();
                let name = self.deref(&name).to_string();
                // 配列: bash と同じく、$a は最初の要素だけ (全部は ${a[@]})
                if self.is_array(&name) {
                    let v = self.element(&name, 0).unwrap_or_default();
                    put(self, o, &v);
                    return Ok(j);
                }
                if let Some(m) = self.assoc.get(&name) {
                    let v = m.iter().find(|(k, _)| k == "0").map(|(_, v)| v.clone()).unwrap_or_default();
                    put(self, o, &v);
                    return Ok(j);
                }
                let v = match self.special(&name) {
                    Some(v) => v,
                    None if self.nounset => return Err(format!("{}: unbound variable", name)),
                    None => String::new(),
                };
                put(self, o, &v);
                Ok(j)
            }
            _ => {
                o.lit('$', quoted);
                Ok(i)
            }
        }
    }

    /// "$*" や "${a[*]}" をつなぐ字: IFS の最初の字 (IFS がなければ空白、空なら何もなし)
    fn ifs_sep(&self) -> String {
        match self.get_var("IFS") {
            None => " ".into(),
            Some(v) => v.chars().next().map(String::from).unwrap_or_default(),
        }
    }

    /// $? $# $1 ${10} など (なければ None)
    pub fn special(&self, name: &str) -> Option<String> {
        Some(match name {
            "?" => self.status.to_string(),
            "$" => self.pid.to_string(),
            "#" => self.params.len().saturating_sub(1).to_string(),
            "!" => match crate::jobs::last_bg() {
                0 => return None,
                p => p.to_string(),
            },
            "-" => {
                let on = [('a', self.allexport), ('e', self.errexit), ('f', self.noglob), ('i', crate::interactive()), ('n', self.noexec), ('u', self.nounset), ('x', self.xtrace), ('C', self.noclobber), ('E', self.errtrace)];
                on.iter().filter(|(_, on)| *on).map(|(c, _)| *c).collect()
            }
            "@" => self.params.get(1..).unwrap_or(&[]).join(" "),
            // "$*" は IFS の最初の字でつなぐ
            "*" => self.params.get(1..).unwrap_or(&[]).join(&self.ifs_sep()),
            // 読むたびに変わるもの (bash と zsh)。代入されていればそちら
            "RANDOM" if self.get_var("RANDOM").is_none() => (crate::rand_u32() & 0x7fff).to_string(),
            "SECONDS" if self.get_var("SECONDS").is_none() => self.started.elapsed().as_secs().to_string(),
            // いまのプロセス ($$ はサブシェルでも親のまま、こちらは本当の pid)
            "BASHPID" => unsafe { libc::getpid() }.to_string(),
            "UID" if self.get_var("UID").is_none() => unsafe { libc::getuid() }.to_string(),
            "EUID" if self.get_var("EUID").is_none() => unsafe { libc::geteuid() }.to_string(),
            "HOSTNAME" if self.get_var("HOSTNAME").is_none() => {
                let mut b = [0u8; 256];
                unsafe { libc::gethostname(b.as_mut_ptr() as *mut libc::c_char, b.len() - 1) };
                dec(b.split(|&c| c == 0).next().unwrap_or(&[]))
            }
            "EPOCHSECONDS" => std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()).to_string(),
            n if n.chars().all(|c| c.is_ascii_digit()) => return n.parse::<usize>().ok().and_then(|i| self.params.get(i)).cloned(),
            n => return self.get_var(n),
        })
    }

    /// ${...} の中
    /// 配列を語に: 1 つずつ別の語 ("" の中の [@] も)。join なら空白でつないで 1 つ ("" の中の [*] と $a)
    fn put_array(&mut self, o: &mut Out, a: &[String], quoted: bool, at: bool) {
        if quoted && !at {
            return o.quoted(&a.join(&self.ifs_sep()));
        }
        if quoted {
            o.empty_at |= a.is_empty();
            for (k, x) in a.iter().enumerate() {
                if k > 0 {
                    o.fields.push(std::mem::take(&mut o.cur));
                }
                o.quoted(x);
            }
            return;
        }
        // 代入や case の語のように、分けないところ: a=$@ は空白で、a=$* は IFS のはじめの字でつなぐ
        if o.mode != Mode::Fields {
            return o.unquoted(&a.join(&if at { " ".into() } else { self.ifs_sep() }));
        }
        // クォートの外: bash と同じく、要素ごとに分けたうえで、それぞれをまた IFS で分け、ワイルドカードも広げる。
        // 空の要素は消える。分けるのは要素のあいだだけで、x$@y の y は終わりの要素につづく
        for (k, x) in a.iter().enumerate() {
            if k > 0 {
                o.split();
            }
            o.unquoted(x);
        }
    }

    /// ${...} の中が、引数か配列のぜんぶ (@ * a[@] a[*]) ではじまるなら、その要素と、@ のほうか、残り
    fn list<'a>(&self, s: &'a str) -> Option<(Vec<String>, bool, &'a str)> {
        if let Some(rest) = s.strip_prefix(['@', '*']) {
            return Some((self.params.get(1..).unwrap_or(&[]).to_vec(), s.starts_with('@'), rest));
        }
        let (name, rest) = s.split_once('[')?;
        let rest = rest.strip_prefix(['@', '*'])?.strip_prefix(']')?;
        if !parse::valid_name(name) {
            return None;
        }
        let a = match self.assoc.get(name) {
            Some(m) => m.iter().map(|(_, v)| v.clone()).collect(),
            None => self.array(name).unwrap_or_else(|| self.get_var(name).map(|v| vec![v]).unwrap_or_default()),
        };
        Some((a, s[name.len() + 1..].starts_with('@'), rest))
    }

    /// ${@...} ${a[@]...}: rest は list の残り
    fn list_expr(&mut self, a: &[String], at: bool, rest: &str, s: &str, o: &mut Out, quoted: bool) -> Result<(), String> {
        let params = s.starts_with(['@', '*']);
        let word = rest.strip_prefix(':').unwrap_or(rest);
        // ないときのかわり: ${a[@]-x} ${@:-x} ${a[@]+"${a[@]}"}
        if let Some(op) = word.chars().next().filter(|c| "-+?=".contains(*c)) {
            let unset = a.is_empty() || rest.starts_with(':') && a.len() == 1 && a[0].is_empty();
            match (op, unset) {
                ('-', true) | ('+', false) => return self.alternative(&word[1..], o, quoted),
                // "${a[@]+x}" も、要素がなければ語を作らない
                ('+', true) => o.empty_at |= at && a.is_empty(),
                ('?', true) => {
                    let w = self.expand_one(&word[1..])?;
                    return Err(format!("{}: {}", &s[..s.len() - rest.len()], if w.is_empty() { "parameter null or not set" } else { &w }));
                }
                ('=', true) => return Err(format!("{}: cannot assign in this way", &s[..s.len() - rest.len()])),
                _ => self.put_array(o, a, quoted, at),
            }
            return Ok(());
        }
        // 要素ごとに: ${a[@]/p/r} ${a[@]^} ${a[@],,} ${a[@]#p} ${a[@]%p} ${a[@]@Q} (bash)、${@:t} (zsh の修飾)
        let each = rest.starts_with(['/', '^', ',', '#', '%', '@']) || params && rest.len() == 2 && ":h:t:r:e:l:u".contains(rest);
        if each {
            const EL: &str = "_AISH_EL";
            let mut r = vec![];
            for x in a {
                self.vars.insert(EL.into(), x.clone());
                let mut t = Out::new(Mode::Single, String::new());
                let res = self.param_expr(&format!("{}{}", EL, rest), &mut t, true);
                self.vars.remove(EL);
                res?;
                r.push(t.cur);
            }
            self.put_array(o, &r, quoted, at);
            return Ok(());
        }
        // 一部: ${a[@]:OFF} ${a[@]:OFF:LEN} (番号は 0 から) ${@:2} (引数は 1 から。0 は $0)
        if let Some(m) = rest.strip_prefix(':') {
            let a = if params { self.params.clone() } else { a.to_vec() };
            let (off, len) = match m.split_once(':') {
                Some((x, y)) => (x, Some(y)),
                None => (m, None),
            };
            let cells = self.cells(s.split('[').next().unwrap_or("")).filter(|_| !params);
            let mut num = |x: &str| -> Result<i64, String> {
                let x = self.expand_math(x)?;
                if x.trim().is_empty() { Ok(0) } else { self.arith(&x) }
            };
            let l = a.len() as i64;
            let off = num(off)?;
            // 番号のとんだ配列: OFF は番号 (負は、いちばん大きな番号の次から)。LEN は数
            let start = match cells {
                Some(c) => crate::cell(&c, off).map_or(-1, |k| c.range(..k).count() as i64),
                None if off < 0 => l + off,
                None => off,
            };
            let end = match len {
                Some(x) => match num(x)? {
                    n if n < 0 => return Err(format!("{}: substring expression < 0", x.trim())),
                    n => start.saturating_add(n).min(l),
                },
                None => l,
            };
            let part = if start < 0 || start >= end { &[][..] } else { &a[start as usize..end as usize] };
            self.put_array(o, part, quoted, at);
            return Ok(());
        }
        if !rest.is_empty() {
            return Err(format!("${{{}}}: bad substitution", s));
        }
        self.put_array(o, a, quoted, at);
        Ok(())
    }

    /// ${name[sub]...} の値 (なければ None) と、代入するときのキー。sub がなければ、配列は最初の要素、連想配列はキー 0
    fn param_val(&mut self, name: &str, sub: Option<&str>) -> Result<(Option<String>, String), String> {
        let find = |m: &[(String, String)], k: &str| m.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone());
        if let Some(m) = self.assoc.get(name).cloned() {
            let Some(sub) = sub else { return Ok((find(&m, "0"), name.into())) };
            let k = self.expand_one(sub)?;
            return Ok((find(&m, &k), format!("{}[{}]", name, k)));
        }
        let Some(sub) = sub else {
            return Ok((if self.is_array(name) { self.element(name, 0) } else { self.special(name) }, name.into()));
        };
        let ix = self.expand_one(sub)?;
        let n = self.arith(&ix)?;
        Ok((self.element(name, n), format!("{}[{}]", name, n)))
    }

    fn param_expr(&mut self, s: &str, o: &mut Out, quoted: bool) -> Result<(), String> {
        // nameref (declare -n): 前の名前を指す先にかえる (${#r[@]} ${r[1]} ${r:-x} など)
        let renamed;
        let s = if self.namerefs.is_empty() {
            s
        } else {
            let pre = if s.starts_with('#') && s.len() > 1 { 1 } else { 0 };
            let end = s[pre..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).map_or(s.len(), |e| e + pre);
            match self.namerefs.contains_key(&s[pre..end]) {
                true => {
                    renamed = format!("{}{}{}", &s[..pre], self.deref(&s[pre..end]), &s[end..]);
                    renamed.as_str()
                }
                false => s,
            }
        };
        let put = |o: &mut Out, v: &str| if quoted { o.quoted(v) } else { o.unquoted(v) };
        // ${!...}: ${!a[@]} 番号 (連想配列ならキー)、${!pre*} ${!pre@} その名前で始まる変数、${!name} 間接参照
        if let Some(r) = s.strip_prefix('!')
            && !r.is_empty()
        {
            if let Some(n) = r.strip_suffix("[@]").or_else(|| r.strip_suffix("[*]"))
                && parse::valid_name(n)
            {
                let keys: Vec<String> = match self.assoc.get(n) {
                    Some(m) => m.iter().map(|(k, _)| k.clone()).collect(),
                    None => match self.cells(n) {
                        Some(a) => a.keys().map(|i| i.to_string()).collect(),
                        None => self.get_var(n).map(|_| "0".into()).into_iter().collect(),
                    },
                };
                self.put_array(o, &keys, quoted, r.ends_with("[@]"));
                return Ok(());
            }
            if let Some(p) = r.strip_suffix('*').or_else(|| r.strip_suffix('@'))
                && parse::valid_name(p)
            {
                let mut names: Vec<String> = self.vars.keys().cloned().chain(bytes::envs().into_iter().map(|(k, _)| k)).chain(self.arrays.keys().cloned()).chain(self.assoc.keys().cloned()).filter(|k| k.starts_with(p)).collect();
                names.sort();
                names.dedup();
                self.put_array(o, &names, quoted, r.ends_with('@'));
                return Ok(());
            }
            // ${!name} ${!name:-x} ${!a[1]} ${!#}
            if let Some((name, sub, rest)) = split_param(r)
                && (parse::valid_name(name) || name == "#" || name.starts_with(|c: char| c.is_ascii_digit()))
            {
                let target = self.param_val(name, sub)?.0.unwrap_or_default();
                if split_param(&target).is_none_or(|(_, _, r)| !r.is_empty()) {
                    if target.is_empty() && rest.is_empty() && !self.nounset {
                        return Ok(());
                    }
                    if !target.is_empty() || rest.is_empty() {
                        return Err(format!("{}: invalid variable name", if target.is_empty() { r } else { &target }));
                    }
                    return self.param_expr(&format!("_AISH_NONE{}", rest), o, quoted);
                }
                return self.param_expr(&format!("{}{}", target, rest), o, quoted);
            }
        }
        // 引数か配列のぜんぶ: ${@...} ${*...} ${a[@]...} ${a[*]...}
        if let Some((a, at, rest)) = self.list(s) {
            return self.list_expr(&a, at, rest, s, o, quoted);
        }
        // 長さと数: ${#x} ${#a[N]} ${#@} ${#a[@]}
        if let Some(b) = s.strip_prefix('#')
            && let Some((name, sub, "")) = split_param(b)
        {
            let n = match (name, sub) {
                ("@" | "*", _) | (_, Some("@" | "*")) => self.list(b).map_or(0, |(a, ..)| a.len()),
                _ => self.param_val(name, sub)?.0.map_or(0, |v| v.chars().count()),
            };
            put(o, &n.to_string());
            return Ok(());
        }
        let Some((name, sub, rest)) = split_param(s) else {
            return Err(format!("${{{}}}: bad substitution", s));
        };
        let (val, key) = self.param_val(name, sub)?;
        if rest.is_empty() {
            if val.is_none() && self.nounset {
                return Err(format!("{}: unbound variable", key));
            }
            put(o, &val.unwrap_or_default());
            return Ok(());
        }
        // bash の大文字・小文字: ${x^^} ${x^} ${x,,} ${x,}
        if matches!(rest, "^^" | "^" | ",," | ",") {
            let v = val.unwrap_or_default();
            let mut cs = v.chars();
            let r = match rest {
                "^^" => v.to_uppercase(),
                ",," => v.to_lowercase(),
                "^" => cs.next().map_or(String::new(), |c| c.to_uppercase().chain(cs).collect()),
                _ => cs.next().map_or(String::new(), |c| c.to_lowercase().chain(cs).collect()),
            };
            put(o, &r);
            return Ok(());
        }
        // bash の ${x@Q} (シェルでそのまま読めるようにクォート) ${x@U} ${x@L} ${x@u}
        if let Some(op) = rest.strip_prefix('@') {
            let v = val.unwrap_or_default();
            let r = match op {
                "Q" => format!("'{}'", v.replace('\'', "'\\''")),
                "U" => v.to_uppercase(),
                "L" => v.to_lowercase(),
                "u" => {
                    let mut cs = v.chars();
                    cs.next().map_or(String::new(), |c| c.to_uppercase().chain(cs).collect())
                }
                "E" | "P" | "A" | "a" | "K" => v,
                _ => return Err(format!("${{{}}}: bad substitution", s)),
            };
            put(o, &r);
            return Ok(());
        }
        // bash の置きかえ: ${x/pat/rep} (はじめの 1 つ) ${x//pat/rep} (ぜんぶ) ${x/#pat/rep} (前) ${x/%pat/rep} (後ろ)
        if let Some(r) = rest.strip_prefix('/') {
            let (mode, r) = match r.chars().next() {
                Some('/') => ('a', &r[1..]),
                Some('#') => ('b', &r[1..]),
                Some('%') => ('e', &r[1..]),
                _ => ('1', r),
            };
            // pat と rep を分ける / (\/ はそのまま)
            let rc: Vec<char> = r.chars().collect();
            let mut k = 0;
            while k < rc.len() && rc[k] != '/' {
                if rc[k] == '\\' {
                    k += 1;
                }
                k += 1;
            }
            let pat_src: String = rc[..k.min(rc.len())].iter().collect();
            let rep_src: String = if k < rc.len() { rc[k + 1..].iter().collect() } else { String::new() };
            let v = val.unwrap_or_default();
            let pat: Vec<char> = self.expand(&pat_src, Mode::Pattern)?.pop().unwrap_or_default().chars().collect();
            let rep = self.expand_one(&rep_src)?;
            // ワイルドカードのないものは、そのまま文字の置きかえ (長い文字列でも速い)
            if !pat.iter().any(|&c| glob::is_mark(c) || c == '(') && !pat.is_empty() {
                let pat: String = pat.iter().collect();
                put(o, &match mode {
                    'a' => v.replace(&pat, &rep),
                    '1' => v.replacen(&pat, &rep, 1),
                    'b' => v.strip_prefix(&pat).map_or(v.clone(), |x| format!("{}{}", rep, x)),
                    _ => v.strip_suffix(&pat).map_or(v.clone(), |x| format!("{}{}", x, rep)),
                });
                return Ok(());
            }
            let vc: Vec<char> = v.chars().collect();
            let n = vc.len();
            let mut out = String::new();
            let r = match mode {
                'b' => match glob::affix(&pat, &vc, false, true) {
                    Some(e) => format!("{}{}", rep, vc[e..].iter().collect::<String>()),
                    None => v.clone(),
                },
                'e' => match glob::affix(&pat, &vc, true, true) {
                    Some(e) => format!("{}{}", vc[..n - e].iter().collect::<String>(), rep),
                    None => v.clone(),
                },
                _ if n == 0 => if glob::glob_match(&pat, &vc) { rep } else { String::new() },
                _ => {
                    // 前から、いちばん長く合うところを置きかえる (all ならくり返す)
                    let mut i = 0;
                    let mut done = false;
                    while i < n {
                        if !done && !pat.is_empty() && let Some(e) = glob::affix(&pat, &vc[i..], false, true).filter(|&e| e > 0) {
                            out.push_str(&rep);
                            i += e;
                            if mode == '1' {
                                done = true;
                            }
                            continue;
                        }
                        out.push(vc[i]);
                        i += 1;
                    }
                    out
                }
            };
            put(o, &r);
            return Ok(());
        }
        // zsh の修飾 ${x:t} (最後の要素) :h (その前) :r (拡張子を除く) :e (拡張子) :l :u (小文字 / 大文字)。:t:r のように続けてよい
        if let Some(m) = rest.strip_prefix(':')
            && !m.is_empty()
            && m.split(':').all(|x| x.len() == 1 && "htrelu".contains(x))
        {
            let mut v = val.unwrap_or_default();
            for x in m.split(':') {
                v = match x {
                    "t" => v.rsplit('/').next().unwrap_or("").to_string(),
                    "h" => match v.rfind('/') {
                        Some(0) => "/".into(),
                        Some(k) => v[..k].to_string(),
                        None => ".".into(),
                    },
                    "r" => match v.rfind('.') {
                        Some(k) if !v[k..].contains('/') => v[..k].to_string(),
                        _ => v,
                    },
                    "e" => match v.rfind('.') {
                        Some(k) if !v[k..].contains('/') => v[k + 1..].to_string(),
                        _ => String::new(),
                    },
                    "l" => v.to_lowercase(),
                    _ => v.to_uppercase(),
                };
            }
            put(o, &v);
            return Ok(());
        }
        // bash の ${x:OFFSET} ${x:OFFSET:LENGTH} (文字の番号。負は終わりから)
        if let Some(m) = rest.strip_prefix(':')
            && m.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, ' ' | '(' | '$' | '_' | ':'))
        {
            let v: Vec<char> = val.unwrap_or_default().chars().collect();
            let (off, len) = match m.split_once(':') {
                Some((a, b)) => (a, Some(b)),
                None => (m, None),
            };
            let off = self.expand_math(off)?;
            let off = if off.trim().is_empty() { 0 } else { self.arith(&off)? };
            let n = v.len() as i64;
            let start = if off < 0 { (n + off).max(0) } else { off.min(n) } as usize;
            let end = match len {
                Some(l) => {
                    let l = self.expand_math(l)?;
                    let l = self.arith(&l)?;
                    if l < 0 { ((n + l).max(start as i64)) as usize } else { (start + l as usize).min(v.len()) }
                }
                None => v.len(),
            };
            put(o, &v[start..end.max(start)].iter().collect::<String>());
            return Ok(());
        }
        for op in [":-", ":=", ":+", ":?", "-", "=", "+", "?", "##", "#", "%%", "%"] {
            let Some(word) = rest.strip_prefix(op) else { continue };
            let colon = op.starts_with(':');
            // : つきは空も「ない」とみなす
            let unset = match &val {
                None => true,
                Some(v) => colon && v.is_empty(),
            };
            match op.trim_start_matches(':') {
                "-" => {
                    if unset {
                        self.alternative(word, o, quoted)?;
                    } else {
                        put(o, &val.unwrap());
                    }
                }
                "=" => {
                    if unset {
                        let w = self.expand_one(word)?;
                        if !parse::is_assign_key(&key) {
                            return Err(format!("${}: cannot assign in this way", key));
                        }
                        self.assign(&key, &w)?;
                        put(o, &w);
                    } else {
                        put(o, &val.unwrap());
                    }
                }
                "+" => {
                    if !unset {
                        self.alternative(word, o, quoted)?;
                    }
                }
                "?" => {
                    if unset {
                        let w = self.expand_one(word)?;
                        return Err(format!("{}: {}", key, if w.is_empty() { "parameter null or not set" } else { &w }));
                    }
                    put(o, &val.unwrap());
                }
                pat_op => {
                    let v = val.unwrap_or_default();
                    let pat: Vec<char> = self.expand(word, Mode::Pattern)?.pop().unwrap_or_default().chars().collect();
                    let vc: Vec<char> = v.chars().collect();
                    // # は前から、% は後ろから。2 つ重ねると、いちばん長く
                    let back = pat_op.starts_with('%');
                    let cut = glob::affix(&pat, &vc, back, pat_op.len() == 2).map(|k| if back { &vc[..vc.len() - k] } else { &vc[k..] }.iter().collect());
                    put(o, &cut.unwrap_or(v));
                }
            }
            return Ok(());
        }
        Err(format!("${{{}}}: bad substitution", s))
    }

    /// ${x-word} ${x+word} の word。中のクォートは生きていて、${1+"$@"} は引数をそのまま渡す (autoconf の書き方)
    fn alternative(&mut self, word: &str, o: &mut Out, quoted: bool) -> Result<(), String> {
        if !quoted {
            return self.walk(word, o, true);
        }
        let cs: Vec<char> = word.chars().collect();
        self.dquoted(&cs, 0, o, Within::Word)?;
        Ok(())
    }

    // ---- $(( )) ----

    pub fn arith(&mut self, s: &str) -> Result<i64, String> {
        self.arith_at(s, 0)
    }

    /// deep: 変数の中身を、また式として読んでいる深さ
    fn arith_at(&mut self, s: &str, deep: u32) -> Result<i64, String> {
        let mut p = Arith { toks: arith_lex(s)?, i: 0, off: 0, deep };
        if p.toks.is_empty() {
            return Ok(0);
        }
        let v = p.comma(self)?;
        if p.i < p.toks.len() {
            return Err(format!("{}: syntax error in expression", s.trim()));
        }
        Ok(v)
    }

    /// 式の中の変数。中身も式として読む (x=1+2 なら 3。bash と同じ)
    fn arith_get(&mut self, name: &str, sub: Option<&str>, deep: u32) -> Result<i64, String> {
        let v = match sub {
            None if self.is_array(name) => self.element(name, 0),
            None => self.special(name),
            Some(k) => match self.assoc.get(self.deref(name)) {
                Some(m) => m.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone()),
                None => self.element(name, k.parse().unwrap_or(0)),
            },
        };
        let Some(v) = v else {
            return if self.nounset { Err(format!("{}: unbound variable", name)) } else { Ok(0) };
        };
        if deep >= 200 {
            return Err(format!("{}: expression recursion level exceeded", name));
        }
        self.arith_at(&v, deep + 1)
    }
}

/// ${...} の中を、名前 (か 1 字の $? などの字)、[ ] の中、残りに。@ * は名前として (list が先に見る)
fn split_param(s: &str) -> Option<(&str, Option<&str>, &str)> {
    let digits = s.starts_with(|c: char| c.is_ascii_digit());
    let n = s.find(|c: char| !(if digits { c.is_ascii_digit() } else { c.is_ascii_alphanumeric() || c == '_' })).unwrap_or(s.len());
    if n == 0 {
        return s.starts_with(['?', '$', '#', '!', '@', '*', '-']).then(|| (&s[..1], None, &s[1..]));
    }
    if !digits && s[n..].starts_with('[') {
        let cs: Vec<char> = s[n..].chars().collect();
        let end = matching(&cs, 0, '[', ']');
        let len: usize = cs.get(..end)?.iter().map(|c| c.len_utf8()).sum();
        return (end < cs.len()).then(|| (&s[..n], Some(&s[n + 1..n + len]), &s[n + len + 1..]));
    }
    Some((&s[..n], None, &s[n..]))
}

#[derive(Clone, Debug, PartialEq)]
enum AT {
    Num(i64),
    /// 名前と [ ] の中
    Name(String, Option<String>),
    Op(String),
}

/// 数: 10 進、0x 16 進、0 ではじまる 8 進、BASE#N。大きすぎれば回りこむ (bash と同じ)
fn parse_num(s: &str) -> Result<i64, String> {
    let (base, digits) = match s.split_once('#') {
        Some((b, d)) => (b.parse::<i64>().ok().filter(|b| (2..=64).contains(b)).ok_or_else(|| format!("{}: invalid arithmetic base", s))?, d),
        None => match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            Some(h) => (16, h),
            None if s.len() > 1 && s.starts_with('0') => (8, &s[1..]),
            None => (10, s),
        },
    };
    digits.chars().try_fold(0i64, |a, c| {
        let d = match c {
            '0'..='9' => c as i64 - '0' as i64,
            'a'..='z' => c as i64 - 'a' as i64 + 10,
            'A'..='Z' => c as i64 - 'A' as i64 + if base <= 36 { 10 } else { 36 },
            '@' => 62,
            _ => 63,
        };
        if d >= base { Err(format!("{}: value too great for base (error token is \"{}\")", s, s)) } else { Ok(a.wrapping_mul(base).wrapping_add(d)) }
    })
}

fn arith_lex(s: &str) -> Result<Vec<AT>, String> {
    let cs: Vec<char> = s.chars().collect();
    let mut v = vec![];
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        let st = i;
        if c.is_whitespace() || c == '"' {
            i += 1;
        } else if c.is_ascii_digit() {
            while i < cs.len() && (cs[i].is_ascii_alphanumeric() || matches!(cs[i], '#' | '@' | '_')) {
                i += 1;
            }
            v.push(AT::Num(parse_num(&cs[st..i].iter().collect::<String>())?));
        } else if c.is_ascii_alphabetic() || c == '_' {
            while i < cs.len() && (cs[i].is_ascii_alphanumeric() || cs[i] == '_') {
                i += 1;
            }
            let name = cs[st..i].iter().collect();
            let mut sub = None;
            if cs.get(i) == Some(&'[') {
                let end = matching(&cs, i, '[', ']');
                if end >= cs.len() {
                    return Err(format!("{}: missing `]'", s.trim()));
                }
                let t: String = cs[i + 1..end].iter().collect();
                // m["k"] と m['k'] のクォートは、キーに入れない
                let q = ['"', '\''].into_iter().find_map(|q| t.strip_prefix(q)?.strip_suffix(q));
                sub = Some(q.unwrap_or(&t).to_string());
                i = end + 1;
            }
            v.push(AT::Name(name, sub));
        } else {
            let three: String = cs[i..(i + 3).min(cs.len())].iter().collect();
            let op = ["**", "<<=", ">>=", "<=", ">=", "==", "!=", "&&", "||", "<<", ">>", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "++", "--"]
                .into_iter()
                .find(|o| three.starts_with(o))
                .map(|o| o.to_string())
                .unwrap_or_else(|| c.to_string());
            // ++ と -- は、変数のとなりだけ。7--3 は 7 - (-3) (bash と同じ)
            let op = match op.as_str() {
                "++" | "--" if !matches!(v.last(), Some(AT::Name(..))) && !cs[i + 2..].iter().find(|c| !c.is_whitespace()).is_some_and(|c| c.is_ascii_alphabetic() || *c == '_') => c.to_string(),
                _ => op,
            };
            if !op.starts_with(|c| "+-*/%<>=!&|^~?:(),".contains(c)) {
                return Err(format!("{}: syntax error in expression", s.trim()));
            }
            i += op.chars().count();
            v.push(AT::Op(op));
        }
    }
    Ok(v)
}

struct Arith {
    toks: Vec<AT>,
    i: usize,
    /// 0 でなければ、読むだけ (&& || ?: の、通らないほう): 変数を見ず、代入もせず、0 で割ってもよい
    off: u32,
    deep: u32,
}

impl Arith {
    fn peek_op(&self) -> Option<&str> {
        match self.toks.get(self.i) {
            Some(AT::Op(o)) => Some(o),
            _ => None,
        }
    }

    fn eat(&mut self, op: &str) -> bool {
        if self.peek_op() == Some(op) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    /// 通るときだけ計算する
    fn when(&mut self, on: bool, f: impl FnOnce(&mut Arith) -> Result<i64, String>) -> Result<i64, String> {
        self.off += !on as u32;
        let v = f(self);
        self.off -= !on as u32;
        v
    }

    /// NAME[式] の式を、1 回だけ計算しておく (連想配列ならキーのまま)
    fn index(&self, sh: &mut Shell, name: &str, sub: Option<String>) -> Result<Option<String>, String> {
        match sub {
            Some(k) if self.off == 0 && !sh.assoc.contains_key(sh.deref(name)) => Ok(Some(sh.arith_at(&k, self.deep + 1)?.to_string())),
            sub => Ok(sub),
        }
    }

    fn get(&self, sh: &mut Shell, name: &str, sub: &Option<String>) -> Result<i64, String> {
        if self.off > 0 { Ok(0) } else { sh.arith_get(name, sub.as_deref(), self.deep) }
    }

    fn set(&self, sh: &mut Shell, name: &str, sub: &Option<String>, v: i64) -> Result<i64, String> {
        if self.off == 0 {
            let key = sub.as_ref().map_or(name.to_string(), |k| format!("{}[{}]", name, k));
            sh.assign(&key, &v.to_string())?;
        }
        Ok(v)
    }

    fn comma(&mut self, sh: &mut Shell) -> Result<i64, String> {
        let mut v = self.assign(sh)?;
        while self.eat(",") {
            v = self.assign(sh)?;
        }
        Ok(v)
    }

    fn assign(&mut self, sh: &mut Shell) -> Result<i64, String> {
        // NAME = 式 / NAME += 式 ...
        if let (Some(AT::Name(n, sub)), Some(AT::Op(op))) = (self.toks.get(self.i).cloned(), self.toks.get(self.i + 1).cloned())
            && matches!(op.as_str(), "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "<<=" | ">>=" | "&=" | "|=" | "^=")
        {
            self.i += 2;
            let sub = self.index(sh, &n, sub)?;
            let l = if op == "=" { 0 } else { self.get(sh, &n, &sub)? };
            let r = self.assign(sh)?;
            let v = if op == "=" { r } else { self.binop(&op[..op.len() - 1], l, r)? };
            return self.set(sh, &n, &sub, v);
        }
        self.ternary(sh)
    }

    fn ternary(&mut self, sh: &mut Shell) -> Result<i64, String> {
        let c = self.binary(sh, 0)?;
        if self.eat("?") {
            let a = self.when(c != 0, |p| p.comma(sh))?;
            if !self.eat(":") {
                return Err("expected : in ?:".into());
            }
            let b = self.when(c == 0, |p| p.ternary(sh))?;
            return Ok(if c != 0 { a } else { b });
        }
        Ok(c)
    }

    fn binop(&self, op: &str, l: i64, r: i64) -> Result<i64, String> {
        if self.off > 0 { Ok(0) } else { binop(op, l, r) }
    }

    fn binary(&mut self, sh: &mut Shell, min: u8) -> Result<i64, String> {
        let mut l = self.unary(sh)?;
        loop {
            let Some(op) = self.peek_op().map(|s| s.to_string()) else { break };
            let p = match op.as_str() {
                "||" => 1,
                "&&" => 2,
                "|" => 3,
                "^" => 4,
                "&" => 5,
                "==" | "!=" => 6,
                "<" | ">" | "<=" | ">=" => 7,
                "<<" | ">>" => 8,
                "+" | "-" => 9,
                "*" | "/" | "%" => 10,
                "**" => 11,
                _ => break,
            };
            if p < min {
                break;
            }
            self.i += 1;
            // && と || は、左で決まれば右を計算しない
            let on = !(op == "&&" && l == 0 || op == "||" && l != 0);
            // ** は右から (2**3**2 は 2**9)
            let r = self.when(on, |a| a.binary(sh, if p == 11 { p } else { p + 1 }))?;
            l = self.binop(&op, l, r)?;
        }
        Ok(l)
    }

    fn unary(&mut self, sh: &mut Shell) -> Result<i64, String> {
        for (op, d) in [("++", 1), ("--", -1)] {
            if self.eat(op) {
                let Some(AT::Name(n, sub)) = self.toks.get(self.i).cloned() else { return Err("syntax error in expression".into()) };
                self.i += 1;
                let sub = self.index(sh, &n, sub)?;
                let v = self.get(sh, &n, &sub)?.wrapping_add(d);
                return self.set(sh, &n, &sub, v);
            }
        }
        if self.eat("-") {
            return Ok(self.unary(sh)?.wrapping_neg());
        }
        if self.eat("+") {
            return self.unary(sh);
        }
        if self.eat("!") {
            return Ok((self.unary(sh)? == 0) as i64);
        }
        if self.eat("~") {
            return Ok(!self.unary(sh)?);
        }
        if self.eat("(") {
            let v = self.comma(sh)?;
            if !self.eat(")") {
                return Err("expected )".into());
            }
            return Ok(v);
        }
        match self.toks.get(self.i).cloned() {
            Some(AT::Num(n)) => {
                self.i += 1;
                Ok(n)
            }
            Some(AT::Name(n, sub)) => {
                self.i += 1;
                let sub = self.index(sh, &n, sub)?;
                let v = self.get(sh, &n, &sub)?;
                // NAME++ / NAME--
                for (op, d) in [("++", 1), ("--", -1)] {
                    if self.eat(op) {
                        self.set(sh, &n, &sub, v.wrapping_add(d))?;
                        break;
                    }
                }
                Ok(v)
            }
            _ => Err("syntax error in expression".into()),
        }
    }
}

fn binop(op: &str, l: i64, r: i64) -> Result<i64, String> {
    Ok(match op {
        "+" => l.wrapping_add(r),
        "-" => l.wrapping_sub(r),
        "*" => l.wrapping_mul(r),
        "**" if r < 0 => return Err("exponent less than 0".into()),
        "**" => l.wrapping_pow(r.min(u32::MAX as i64) as u32),
        "/" | "%" if r == 0 => return Err("division by 0".into()),
        "/" => l.wrapping_div(r),
        "%" => l.wrapping_rem(r),
        "<<" => l.wrapping_shl(r as u32),
        ">>" => l.wrapping_shr(r as u32),
        "<" => (l < r) as i64,
        ">" => (l > r) as i64,
        "<=" => (l <= r) as i64,
        ">=" => (l >= r) as i64,
        "==" => (l == r) as i64,
        "!=" => (l != r) as i64,
        "&" => l & r,
        "|" => l | r,
        "^" => l ^ r,
        "&&" => (l != 0 && r != 0) as i64,
        "||" => (l != 0 || r != 0) as i64,
        _ => return Err(format!("{}: bad operator", op)),
    })
}
