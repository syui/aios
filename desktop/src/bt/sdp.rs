// SDP (ふつうの Bluetooth の「何ができるか」の聞きかた) の形。聞くのは HID の記録 (report descriptor) と、PnP の記録
// (作った会社と製品の番号) だけ。聞かれたら、こちらには何もないと答える
pub const HID: u16 = 0x1124;
pub const PNP: u16 = 0x1200;

/// 値: 数、文字やバイト、ならび
#[derive(Debug, PartialEq)]
pub enum Val {
    Num(u64),
    Bytes(Vec<u8>),
    List(Vec<Val>),
    Other,
}

/// 1 つ読む。残りも
fn value(b: &[u8], deep: usize) -> Option<(Val, &[u8])> {
    let (&h, b) = b.split_first()?;
    let (typ, size) = (h >> 3, h as usize & 7);
    let (n, b) = match size {
        0 if typ == 0 => (0, b),
        0..=4 => (1 << size, b),
        _ => {
            let (l, b) = b.split_at_checked(1 << (size - 5))?;
            (l.iter().fold(0usize, |a, &v| a << 8 | v as usize), b)
        }
    };
    let (v, rest) = b.split_at_checked(n)?;
    let val = match typ {
        // 数、UUID、真偽
        1 | 3 | 5 if n <= 8 => Val::Num(v.iter().fold(0, |a, &x| a << 8 | x as u64)),
        4 | 8 => Val::Bytes(v.to_vec()),
        6 | 7 if deep < 8 => {
            let (mut l, mut v) = (vec![], v);
            while !v.is_empty() {
                let (x, r) = value(v, deep + 1)?;
                l.push(x);
                v = r;
            }
            Val::List(l)
        }
        _ => Val::Other,
    };
    Some((val, rest))
}

impl Val {
    pub fn list(&self) -> &[Val] {
        if let Val::List(l) = self { l } else { &[] }
    }

    pub fn num(&self) -> Option<u64> {
        if let Val::Num(n) = self { Some(*n) } else { None }
    }
}

/// 記録のならびを、それぞれ (attribute の番号, 値) に
pub struct Records(Vec<Val>);

impl Records {
    pub fn parse(b: &[u8]) -> Option<Records> {
        match value(b, 0)?.0 {
            Val::List(l) => Some(Records(l)),
            _ => None,
        }
    }

    /// はじめに見つかった値
    pub fn get(&self, id: u16) -> Option<&Val> {
        self.0.iter().find_map(|r| r.list().chunks(2).find(|c| c.len() == 2 && c[0] == Val::Num(id as u64)).map(|c| &c[1]))
    }

    /// HIDDescriptorList の中の report descriptor (種類 0x22)
    pub fn descriptor(&self) -> Option<&[u8]> {
        self.get(0x0206)?.list().iter().find_map(|d| match d.list() {
            [Val::Num(0x22), Val::Bytes(b)] => Some(&b[..]),
            _ => None,
        })
    }
}

/// ServiceSearchAttributeRequest: この UUID の記録の、ぜんぶの attribute
pub fn request(tid: u16, uuid: u16, cont: &[u8]) -> Vec<u8> {
    let mut p = vec![0x35, 3, 0x19, (uuid >> 8) as u8, uuid as u8, 0xff, 0xff, 0x35, 5, 0x0a, 0, 0, 0xff, 0xff, cont.len() as u8];
    p.extend(cont);
    let mut b = vec![6];
    b.extend(tid.to_be_bytes());
    b.extend((p.len() as u16).to_be_bytes());
    b.extend(p);
    b
}

/// 答え: 中身と、続きを聞くためのもの
pub fn response(tid: u16, b: &[u8]) -> Option<(&[u8], &[u8])> {
    if b.first() != Some(&7) || b.get(1..3)? != tid.to_be_bytes() {
        return None;
    }
    let n = u16::from_be_bytes([*b.get(5)?, *b.get(6)?]) as usize;
    let (list, rest) = b.get(7..)?.split_at_checked(n)?;
    let (&c, rest) = rest.split_first()?;
    Some((list, rest.get(..c as usize)?))
}

/// 聞かれたことへの答え: 何もない
pub fn nothing(b: &[u8]) -> Option<Vec<u8>> {
    let (op, p): (u8, &[u8]) = match b.first()? {
        2 => (3, &[0, 0, 0, 0, 0]),
        6 => (7, &[0, 2, 0x35, 0, 0]),
        // この番号の記録はない
        4 => (1, &[0, 2]),
        _ => (1, &[0, 3]),
    };
    let mut r = vec![op, *b.get(1)?, *b.get(2)?, 0, p.len() as u8];
    r.extend(p);
    Some(r)
}
