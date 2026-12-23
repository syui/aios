// Copyright 2026 syui

//! あわせ語。ai/lang の awase (71cc7d16e) から awase/rust.py が書き出したもの。ここは直さず、あちらを直す

use bun::Port;

pub mod bun {
    //! 字で書いた文を読む。動いているときも、コンパイルのときも (const)、おなじもので読む。
    //! プログラムに書きこんだ文は、まちがっていればコンパイルが通らず、読めたものは、証明からそのまま見える。
    //!
    //! ここは ailang でも Rust でも、おなじ字のまま動く (証明のための印だけ、rust.py がとる)。だから、for と ? は使わない。

    /// 1 本の光。にぎった光かどうかと、四分まわしの回数
    pub type Ray = (bool, u8);

    /// かさねた 2 本の光の、片方の口。やみ口かどうかと、その 2 本
    pub type Port = (bool, Ray, Ray);

    /// 1 つのたまりに合わさる口の数の、上かぎり
    pub const MOST: usize = 64;

    /// 1 つの文の中の名前の数と、1 行のことばの数の、上かぎり
    const ROOM: usize = 64;

    /// たまり。ports の、はじめの len こが、合わさっている口
    #[derive(Clone, Copy)]
    pub struct Pool {
        pub ports: [Port; MOST],
        pub len: usize,
    }

    /// 読んだ文。names は、つかう おぼえ の名前 (空白で分ける) が、文の何バイトめから何バイトめまでにあるか
    #[derive(Clone, Copy)]
    pub struct Bun {
        pub names: (usize, usize),
        pub bright: Pool,
        pub dim: Pool,
    }

    /// 読めなかったわけ。what は、その所の字
    #[derive(Clone, Copy)]
    pub struct Wrong<'a> {
        pub line: usize,
        pub why: &'static str,
        pub what: &'a [u8],
    }

    /// 文の中の名前が、指しているもの。のこり は、2 つのたまりの番号
    #[derive(Clone, Copy)]
    enum Wire {
        Light(Ray),
        Mouth(Port),
        Pool(Pool),
        Rest(usize, usize),
    }

    /// 1 行のことば
    #[derive(Clone, Copy)]
    struct Row<'a> {
        words: [&'a [u8]; ROOM],
        len: usize,
        /// 入りきらなかったかどうか
        over: bool,
        /// 2 つめのことばから、行のおわりまで
        rest: (usize, usize),
        /// つぎの行の、はじまる所
        next: usize,
    }

    /// ここまでに名前のついたもの
    #[derive(Clone, Copy)]
    struct Known<'a> {
        names: [&'a [u8]; ROOM],
        wires: [Wire; ROOM],
        len: usize,
    }

    /// text の i 番め。なければ、行のおわり
    const fn at(text: &[u8], i: usize) -> u8 {
        if i < text.len() { text[i] } else { 10 }
    }
    const fn part(text: &[u8], from: usize, to: usize) -> &[u8] {
        if from <= to && to <= text.len() { text.split_at(to).0.split_at(from).1 } else { text }
    }
    const fn is(word: &[u8], want: &str) -> bool {
        same(word, want.as_bytes())
    }
    const fn same(a: &[u8], b: &[u8]) -> bool {
        let mut i = 0;
        while i < a.len() {
            if i >= b.len() || a[i] != b[i] {
                return false;
            }
            i += 1;
        }
        a.len() == b.len()
    }

    /// i からの字が want か
    const fn here(text: &[u8], i: usize, want: &str) -> bool {
        i < text.len() && want.len() <= text.len() - i && is(part(text, i, i + want.len()), want)
    }

    /// i にある空白の長さ。空白でなければ 0
    const fn blank(text: &[u8], i: usize) -> usize {
        match at(text, i) {
            9 | 13 | 32 => 1,
            _ => if here(text, i, "\u{3000}") { 3 } else { 0 },
        }
    }

    /// i にある、1 つでことばになる字 (→ と 、 と ,) の長さ。そうでなければ 0
    const fn mark(text: &[u8], i: usize) -> usize {
        if at(text, i) == 44 {
            1
        } else if here(text, i, "→") || here(text, i, "、") {
            3
        } else {
            0
        }
    }

    /// 読むのは、行のおわりか … まで
    const fn ends(text: &[u8], i: usize) -> bool {
        at(text, i) == 10 || here(text, i, "…")
    }

    /// from からの 1 行を、ことばに分ける
    const fn split(text: &[u8], from: usize) -> Row<'_> {
        let none = part(text, 0, 0);
        let mut row = Row { words: [none; ROOM], len: 0, over: false, rest: (0, 0), next: text.len() };
        let mut second = text.len();
        let mut i = from;
        while i < text.len() && !ends(text, i) {
            let skip = blank(text, i);
            if skip > 0 {
                i += skip;
                continue;
            }
            let start = i;
            i += mark(text, i);
            if i == start {
                while i < text.len() && !ends(text, i) && blank(text, i) == 0 && mark(text, i) == 0 {
                    i += 1;
                }
            }
            if row.len < ROOM {
                row.words[row.len] = part(text, start, i);
                row.len += 1;
            } else {
                row.over = true;
            }
            if row.len == 2 && second == text.len() {
                second = start;
            }
        }
        if second < i {
            row.rest = (second, i);
        }
        while i < text.len() && text[i] != 10 {
            i += 1;
        }
        if i < text.len() {
            row.next = i + 1;
        }
        row
    }

    /// row の i 番めのことば。なければ、からっぽ
    const fn word<'a>(row: &Row<'a>, i: usize) -> &'a [u8] {
        if i < row.len && i < ROOM { row.words[i] } else { &[] }
    }

    /// row の from から先が、want (空白で分ける) とちょうどおなじか
    const fn reads(row: &Row<'_>, from: usize, want: &str) -> bool {
        let want = split(want.as_bytes(), 0);
        if row.over || from > row.len || row.len - from != want.len {
            return false;
        }
        let mut i = 0;
        while i < want.len && i < ROOM {
            if !same(word(row, from + i), want.words[i]) {
                return false;
            }
            i += 1;
        }
        true
    }

    /// 名前のついたものの番号。なければ ROOM
    const fn find(known: &Known<'_>, name: &[u8]) -> usize {
        let mut i = 0;
        while i < known.len && i < ROOM {
            if same(known.names[i], name) {
                return i;
            }
            i += 1;
        }
        ROOM
    }
    const fn light(known: &Known<'_>, name: &[u8]) -> Option<Ray> {
        let i = find(known, name);
        if i < ROOM && let Wire::Light(ray) = known.wires[i] { Some(ray) } else { None }
    }
    const fn pool(known: &Known<'_>, i: usize) -> Option<Pool> {
        if i < ROOM && let Wire::Pool(pool) = known.wires[i] { Some(pool) } else { None }
    }

    /// 口が 1 つもないたまり
    const EMPTY: Pool = Pool { ports: [(false, (false, 0), (false, 0)); MOST], len: 0 };

    /// 2 つのたまりを合わせる。入りきらなければ None
    const fn joined(mut to: Pool, from: &Pool) -> Option<Pool> {
        let mut i = 0;
        while i < from.len && i < MOST {
            if to.len >= MOST {
                return None;
            }
            to.ports[to.len] = from.ports[i];
            to.len += 1;
            i += 1;
        }
        Some(to)
    }

    /// 光を、四分まわし times 回ぶん、まわす
    const fn turned(ray: Ray, times: u8) -> Ray {
        (ray.0, (ray.1 % 4 + times % 4) % 4)
    }

    /// うごき 1 つで、できるもの。1 つか 2 つ
    #[derive(Clone, Copy)]
    struct Made {
        wires: [Wire; 2],
        len: usize,
    }
    const fn one(wire: Wire) -> Made {
        Made { wires: [wire; 2], len: 1 }
    }

    /// → の左がわ (row の、はじめの arrow こ) のとおりに、うごかす
    const fn act<'a>(known: &Known<'a>, row: &Row<'a>, arrow: usize) -> Result<Made, (&'static str, &'a [u8])> {
        let mut who = [word(row, ROOM); ROOM];
        let mut len = 0;
        let mut i = 0;
        while i < arrow && i < ROOM {
            let mut it = word(row, i);
            if it.len() >= 3 && is(part(it, it.len() - 3, it.len()), "を") {
                it = part(it, 0, it.len() - 3);
            }
            if !it.is_empty() && !is(it, "と") && !is(it, "のわけまえ") && len < ROOM {
                who[len] = it;
                len += 1;
            }
            i += 1;
        }
        if len == 0 || len > ROOM {
            return Err(("there is no move here", word(row, 0)));
        }
        let verb = who[len - 1];
        len -= 1;
        if is(verb, "かさね") && len == 2 {
            let a = match light(known, who[0]) {
                Some(ray) => ray,
                None => return Err(("not a ひかり", who[0])),
            };
            return match light(known, who[1]) {
                Some(b) => Ok(Made { wires: [Wire::Mouth((false, a, b)), Wire::Mouth((true, a, b))], len: 2 }),
                None => Err(("not a ひかり", who[1])),
            };
        }
        if (is(verb, "半まわし") || is(verb, "四分まわし")) && len == 1 {
            return match light(known, who[0]) {
                Some(ray) => Ok(one(Wire::Light(turned(ray, if is(verb, "半まわし") { 2 } else { 1 })))),
                None => Err(("not a ひかり", who[0])),
            };
        }
        if is(verb, "うけ") && len == 1 {
            let i = find(known, who[0]);
            if i < ROOM && let Wire::Mouth(port) = known.wires[i] {
                let mut pool = EMPTY;
                pool.ports[0] = port;
                pool.len = 1;
                return Ok(one(Wire::Pool(pool)));
            }
            return Err(("not a mouth of かさね", who[0]));
        }
        if is(verb, "ながし") && len >= 2 {
            let mut all = EMPTY;
            let mut i = 0;
            while i < len && i < ROOM {
                all = match pool(known, find(known, who[i])) {
                    Some(pool) => match joined(all, &pool) {
                        Some(all) => all,
                        None => return Err(("too much flows together", who[i])),
                    },
                    None => return Err(("not a たまり", who[i])),
                };
                i += 1;
            }
            return Ok(one(Wire::Pool(all)));
        }
        if is(verb, "つりあわせ") && (len == 2 || len == 3 && is(who[2], "ながして")) {
            let (a, b) = (find(known, who[0]), find(known, who[1]));
            if pool(known, a).is_none() {
                return Err(("not a たまり", who[0]));
            }
            if pool(known, b).is_none() {
                return Err(("not a たまり", who[1]));
            }
            return Ok(one(Wire::Rest(a, b)));
        }
        Err(("not a move", verb))
    }

    /// 名前のまえに書いた ひかり、たまり、のこり が、できたものと合うか
    const fn is_kind(kind: &[u8], wire: &Wire) -> bool {
        match wire {
            Wire::Light(_) => is(kind, "ひかり"),
            Wire::Mouth(_) => false,
            Wire::Pool(_) => is(kind, "たまり"),
            Wire::Rest(_, _) => is(kind, "のこり"),
        }
    }

    /// 名前をつける
    const fn bound<'a>(mut known: Known<'a>, name: &'a [u8], wire: Wire) -> Result<Known<'a>, (&'static str, &'a [u8])> {
        if find(&known, name) < ROOM {
            return Err(("this name is already taken", name));
        }
        if known.len >= ROOM {
            return Err(("too many names", name));
        }
        known.names[known.len] = name;
        known.wires[known.len] = wire;
        known.len += 1;
        Ok(known)
    }

    /// → のある行。できたものに、右がわの名前をつける
    const fn moved<'a>(mut known: Known<'a>, row: &Row<'a>) -> Result<Known<'a>, (&'static str, &'a [u8])> {
        let mut arrow = 0;
        while arrow < row.len && arrow < ROOM && !is(word(row, arrow), "→") {
            arrow += 1;
        }
        if arrow >= row.len || arrow >= ROOM {
            return Err(("not a line of a sentence", word(row, 0)));
        }
        let made = match act(&known, row, arrow) {
            Ok(made) => made,
            Err(why) => return Err(why),
        };
        let mut i = arrow + 1;
        let mut count = 0;
        while count < made.len && count < 2 && i < ROOM {
            let wire = made.wires[count];
            if count > 0 {
                if !is(word(row, i), ",") && !is(word(row, i), "、") {
                    return Err(("two things come out of this, so it takes two names", word(row, i)));
                }
                i += 1;
            }
            if is_kind(word(row, i), &wire) && i + 1 < row.len && !is(word(row, i + 1), ",") && !is(word(row, i + 1), "、") {
                i += 1;
            }
            let name = word(row, i);
            if name.is_empty() || is(name, ",") || is(name, "、") || is(name, "→") {
                return Err(("there is no name for what comes out", name));
            }
            known = match bound(known, name, wire) {
                Ok(known) => known,
                Err(why) => return Err(why),
            };
            i += 1;
            count += 1;
        }
        if i < row.len { Err(("not a name for what comes out", word(row, i))) } else { Ok(known) }
    }

    /// 字で書いた文を読む
    pub const fn read(text: &str) -> Result<Bun, Wrong<'_>> {
        let text = text.as_bytes();
        let none = part(text, 0, 0);
        let mut known = Known { names: [none; ROOM], wires: [Wire::Rest(0, 0); ROOM], len: 0 };
        let mut bun = Bun { names: (0, 0), bright: EMPTY, dim: EMPTY };
        // きめるものを書いたか、どれでもないときのことも書いたか
        let (mut chosen, mut closed) = (false, false);
        let mut from = 0;
        let mut line = 0;
        while from < text.len() {
            let row = split(text, from);
            if row.next <= from {
                break;
            }
            from = row.next;
            if line < usize::MAX {
                line += 1;
            }
            if row.len == 0 {
                continue;
            }
            let first = word(&row, 0);
            if closed {
                return Err(Wrong { line, why: "the sentence has already ended", what: first });
            }
            if chosen {
                if !reads(&row, 0, "どれも しきいのたまりに とどかない → どれでもない") {
                    return Err(Wrong { line, why: "not the end of a sentence", what: first });
                }
                closed = true;
                continue;
            }
            let bind = row.len == 2 && is(first, "ひかり") || is(first, "おぼえ") && reads(&row, 2, "のそれぞれを、ならべる:");
            if !bind && is(first, "おぼえ") && row.len >= 2 {
                if bun.names.1 > 0 {
                    return Err(Wrong { line, why: "おぼえ is already named", what: word(&row, 1) });
                }
                bun.names = row.rest;
                continue;
            }
            if row.over {
                return Err(Wrong { line, why: "too long a line", what: first });
            }
            if is(first, "のこり") && reads(&row, 2, "たちを あらそわせて きめ → ひとつだけ ともる") {
                let i = find(&known, word(&row, 1));
                if i < ROOM && let Wire::Rest(a, b) = known.wires[i] && let Some(bright) = pool(&known, a) && let Some(dim) = pool(&known, b) {
                    bun.bright = bright;
                    bun.dim = dim;
                    chosen = true;
                    continue;
                }
                return Err(Wrong { line, why: "not a のこり", what: word(&row, 1) });
            }
            let result = if bind {
                bound(known, word(&row, 1), Wire::Light((is(first, "おぼえ"), 0)))
            } else {
                moved(known, &row)
            };
            known = match result {
                Ok(known) => known,
                Err((why, what)) => return Err(Wrong { line, why, what }),
            };
        }
        if !closed {
            return Err(Wrong { line, why: "the sentence does not end", what: none });
        }
        if bun.names.1 == 0 {
            return Err(Wrong { line, why: "there is no おぼえ", what: none });
        }
        Ok(bun)
    }

    /// プログラムに書きこむ文。まちがっていれば、コンパイルが止まる
    pub const fn bun(text: &str) -> Bun {
        match read(text) {
            Ok(bun) => bun,
            Err(wrong) => panic!("{}", wrong.why),
        }
    }
}

pub mod ji {
    //! 字を光にする、入口。字の組 1 つが、1 本の光。みんなを色ごとのたまりに流しこんで、かたむいたほうが、その色のふりになる。
    //! 組は、となりあう 2 字 (字のはしも)、向きを見ない 2 字、1 字ずつ (2 本ぶん)、はじめの 1 字。だから、1 字ぬけても、入れかわっても、
    //! のこりの組がおなじで、似た光になる。
    //!
    //! ここも ailang と Rust で、おなじ字のまま動く。

    /// 光の色の数は、64 × WIDE
    pub const WIDE: usize = 8;

    /// これより長いことばは、ここまでの字だけを見る
    const LONG: usize = 256;

    /// ふりのそろわない、ばらばらな 64 色 (splitmix64)
    const fn mix(seed: u64) -> u64 {
        let mut z = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// たまりに流しこんだところ。counts は、色ごとの、さかさの光の本数。total は、流した光の本数
    #[derive(Clone, Copy)]
    struct Pour {
        counts: [[u16; 64]; WIDE],
        total: u16,
    }

    impl Pour {
        /// 組 (kind, a, b) の光を、times 本ぶん流す
        fn add(&mut self, kind: u8, a: u8, b: u8, times: u16) {
            let mut seed = mix((kind as u64) << 16 | (a as u64) << 8 | b as u64);
            for counts in &mut self.counts {
                seed = mix(seed);
                let mut bits = seed;
                for count in counts {
                    *count = count.wrapping_add(times.wrapping_mul((bits & 1) as u16));
                    bits >>= 1;
                }
            }
            self.total = self.total.wrapping_add(times);
        }
    }

    /// ことばの光。1 つめが、光のある色 (つりあった色は、くらい)。2 つめが、さかさの色。
    /// full なら、くらい色が 1 つもないように、いつもの光を足す。おぼえのほうは、これ
    pub fn shine(word: &[u8], full: bool) -> ([u64; WIDE], [u64; WIDE]) {
        let mut pour = Pour { counts: [[0; 64]; WIDE], total: 0 };
        let mut before = 2;
        let mut seen = 0;
        for &letter in word {
            if seen < LONG {
                pour.add(1, before, letter, 1);
                pour.add(3, letter, 0, 2);
                if seen == 0 {
                    pour.add(4, letter, 0, 1);
                } else if before < letter {
                    pour.add(2, before, letter, 1);
                } else {
                    pour.add(2, letter, before, 1);
                }
                before = letter;
                seen += 1;
            }
        }
        pour.add(1, before, 3, 1);
        if full && pour.total % 2 == 0 {
            pour.add(5, 0, 0, 1);
        }
        let (mut colours, mut turns) = ([0; WIDE], [0; WIDE]);
        for ((counts, colours), turns) in pour.counts.iter().zip(&mut colours).zip(&mut turns) {
            let mut bit = 1u64;
            for &count in counts {
                let twice = count.wrapping_mul(2);
                if twice != pour.total {
                    *colours |= bit;
                }
                if twice > pour.total {
                    *turns |= bit;
                }
                bit = bit.wrapping_shl(1);
            }
        }
        (colours, turns)
    }
}

/// てんびんの、つりあう所。ここより下なら、1 つめのたまりのほうが多い
const LEVEL: usize = 1 << 60;

/// やみ口に来る色の数
fn dark(colours: &[u64], light: &[u64], own: &[u64]) -> usize {
    let mut count = 0;
    for i in 0..colours.len() {
        count += ((light[i] ^ own[i]) & colours[i]).count_ones() as usize;
    }
    count
}

/// 色の数
fn amount(colours: &[u64]) -> usize {
    let mut count = 0;
    for &colour in colours {
        count += colour.count_ones() as usize;
    }
    count
}

/// 2 本の光が、四分まわし turns 回ぶんずれて会うとき、1 つの色から、あかり口に来る光
fn share(turns: usize) -> usize {
    match turns % 4 {
        0 => 4,
        2 => 0,
        _ => 2,
    }
}

/// 1 つの口に来る光。same はふりのそろう色の数、other はさかさの色の数
fn charge(port: Port, same: usize, other: usize) -> usize {
    let (dim, left, right) = port;
    let turns = right.1 as usize + 3 * (left.1 as usize) + if dim { 2 } else { 0 };
    if left.0 == right.0 {
        share(turns) * (same + other)
    } else {
        share(turns) * same + share(turns + 2) * other
    }
}

/// 1 つのたまりに、口をぜんぶ合わせる
fn collect(ports: &[Port], same: usize, other: usize) -> usize {
    let mut sum = 0;
    for &port in ports {
        sum += charge(port, same, other);
    }
    sum
}

/// 光が own に 1 回会って、文のとおりにうけた、2 つのたまり
fn scales(bright: &[Port], dim: &[Port], total: usize, colours: &[u64], light: &[u64], own: &[u64]) -> (usize, usize) {
    let other = dark(colours, light, own);
    let same = total - other;
    (collect(bright, same, other), collect(dim, same, other))
}

/// 文のとおりにつないだ機械に、光を入れる。bright と dim は、つりあわせる 2 つのたまり。ともるあかりの番号か、どれでもなければ None
pub fn speak(bright: &[Port], dim: &[Port], colours: &[u64], light: &[u64], memory: &[Vec<u64>]) -> Option<usize> {
    let total = amount(colours);
    let mut best = LEVEL;
    let mut winner = None;
    let mut index = 0;
    for own in memory {
        let (up, down) = scales(bright, dim, total, colours, light, own);
        let now = LEVEL + down - up;
        if now < best {
            best = now;
            winner = Some(index);
        } else if now == best {
            winner = None;
        }
        index += 1;
    }
    match winner {
        None => None,
        Some(name) => {
            let (up, down) = scales(bright, dim, total, colours, light, &memory[name]);
            if up > 3 * down { Some(name) } else { None }
        }
    }
}

/// lamp と speak に渡してよいか
pub fn fits(colours: &[u64], light: &[u64], memory: &[Vec<u64>]) -> bool {
    let mut same = light.len() == colours.len() && colours.len() <= 1 << 32;
    for own in memory {
        if own.len() != colours.len() {
            same = false;
        }
    }
    same
}
