// ACPI の AML (DSDT と SSDT) の名前空間と、メソッドを動かす小さな実行 (Linux の ACPICA: acpi_load_tables、
// acpi_evaluate_object、acpi_install_notify_handler)
//   名前空間: Scope、Device、Name、Method、OperationRegion、Field を読んで、名前の木に (ACPICA があらかじめ置く
//   \_GPE、\_PR_、\_SB_、\_SI_、\_TZ_ も)。IndexField、BankField、Processor、PowerResource、ThermalZone の中は見ない
//   動かす (eval): メソッドの中の Store、算術とビット、論理、If / Else / While、Return、Notify、メソッドの呼び出し、
//   Local と Arg、Field の読み書き (SystemMemory の OperationRegion: 写して mmio で)。知らないものに会えば止める
//   (None)。1 回に動かす命令の数と呼び出しの深さに上限 (ACPICA の acpi_gbl_max_loop_iterations のかわり)。
//   Notify は受けるもの (install_notify) をその場で呼ぶ (ACPICA はメソッドのあとで呼ぶ)
// 大きなロック (BKL) を持って使う (割り込みの中でも: GED の _EVT)
use crate::cell::Bkl;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// AML の値と、名前空間の名前の中身
#[derive(Clone)]
pub enum Obj {
    Int(u64),
    Str(String),
    Buf(Vec<u8>),
    Pkg(Vec<Obj>),
    /// 名前空間の名前 (Device や Scope を値として読んだもの: Notify の相手など)
    Ref(usize),
    /// メソッドの中身と引数の数
    Method {
        code: &'static [u8],
        args: u8,
    },
    /// OperationRegion: 空間 (0 は SystemMemory)、番地、長さ
    Region {
        space: u8,
        base: u64,
        len: u64,
    },
    /// Field の名前: OperationRegion (名前空間の番号)、ビットの位置と長さ、アクセスの幅 (AccessType: 0 Any、1 Byte、
    /// 2 Word、3 DWord、4 QWord)、書くときの決まり (UpdateRule: 0 Preserve、1 WriteAsOnes、2 WriteAsZeros)
    Field {
        region: usize,
        off: u32,
        bits: u32,
        acc: u8,
        rule: u8,
    },
    /// Buffer Field (CreateBitField、CreateByteField、CreateWordField、CreateDWordField、CreateQWordField、
    /// CreateField): Buffer のあるところと、はじめのビットとビットの数
    BufField {
        at: Loc,
        bit: usize,
        bits: usize,
    },
    /// Buffer か文字の Index の参照 (そのバイトの値)。ACPICA と同じく数としては使えず、DerefOf で読む
    ByteRef(u8),
    /// わからないもの (値にできない Package の中の名前、中を見ない Field など)
    Other,
}

/// 書きかえられる値のあるところ: 名前空間の名前か、動いているメソッド (呼び出しの深さ) の Local と Arg
#[derive(Clone, Copy)]
pub enum Loc {
    Node(usize),
    Local(u32, u8),
    Arg(u32, u8),
}

/// 名前空間の名前
pub struct Node {
    /// \ からの NameSeg (根は空)
    pub segs: Vec<[u8; 4]>,
    /// 親 (根は 0 で自分)
    pub parent: usize,
    /// Device か (根と \_SB_、\_TZ_ も)
    pub dev: bool,
    /// 下の名前 (作った順: ACPICA と同じ)
    pub children: Vec<usize>,
    /// 中身 (Name、Method、OperationRegion、Field)。Scope と Device は None
    pub obj: Option<Obj>,
}

struct Ns {
    nodes: Vec<Node>,
    /// Notify を受けるもの (名前空間の番号と、呼ぶもの)
    notify: Vec<(usize, fn(usize, u64))>,
    /// 写した SystemMemory の OperationRegion (名前空間の番号と仮想アドレス)
    mapped: Vec<(usize, usize)>,
}

static NS: Bkl<Option<Ns>> = Bkl::new(None);

/// 名前空間 (はじめて使うときに DSDT と SSDT から作る)
fn ns() -> &'static mut Ns {
    NS.get().get_or_insert_with(load)
}

/// 名前空間のみな (番号は Node の番号。0 は根)
pub fn nodes() -> &'static [Node] {
    &ns().nodes
}

// ---- 読む ----

fn pkglen(b: &[u8], i: usize) -> Option<(usize, usize)> {
    let lead = *b.get(i)?;
    let n = (lead >> 6) as usize;
    if n == 0 {
        return Some(((lead & 0x3f) as usize, 1));
    }
    let mut v = (lead & 0x0f) as usize;
    for k in 0..n {
        v |= (*b.get(i + 1 + k)? as usize) << (4 + 8 * k);
    }
    Some((v, n + 1))
}

/// NameString: (NameSeg、\ から、^ の数、長さ)
fn namestr(b: &[u8], i: usize) -> Option<(Vec<[u8; 4]>, bool, usize, usize)> {
    let mut j = i;
    let abs = *b.get(j)? == b'\\';
    if abs {
        j += 1;
    }
    let mut up = 0;
    while *b.get(j)? == b'^' {
        up += 1;
        j += 1;
    }
    let seg = |k: usize| -> Option<[u8; 4]> { b.get(k..k + 4)?.try_into().ok() };
    let segs = match *b.get(j)? {
        0x00 => {
            j += 1;
            Vec::new()
        }
        0x2e => {
            let s = vec![seg(j + 1)?, seg(j + 5)?];
            j += 9;
            s
        }
        0x2f => {
            let c = *b.get(j + 1)? as usize;
            let s = (0..c).map(|k| seg(j + 2 + 4 * k)).collect::<Option<Vec<_>>>()?;
            j += 2 + 4 * c;
            s
        }
        c if c == b'_' || c.is_ascii_uppercase() => {
            let s = vec![seg(j)?];
            j += 4;
            s
        }
        _ => return None,
    };
    Some((segs, abs, up, j - i))
}

/// NameString のはじまりか
fn is_name(c: u8) -> bool {
    matches!(c, b'\\' | b'^' | b'_' | 0x2e | 0x2f) || c.is_ascii_uppercase()
}

/// DataRefObject (数、文字、Buffer、Package): 値と長さ
fn data(b: &[u8], i: usize) -> Option<(Obj, usize)> {
    let int = |n: usize| -> Option<u64> { Some(b.get(i + 1..i + 1 + n)?.iter().rev().fold(0u64, |a, &x| a << 8 | x as u64)) };
    Some(match *b.get(i)? {
        0x00 => (Obj::Int(0), 1),
        0x01 => (Obj::Int(1), 1),
        0xff => (Obj::Int(u64::MAX), 1),
        0x0a => (Obj::Int(int(1)?), 2),
        0x0b => (Obj::Int(int(2)?), 3),
        0x0c => (Obj::Int(int(4)?), 5),
        0x0e => (Obj::Int(int(8)?), 9),
        0x0d => {
            let n = b.get(i + 1..)?.iter().position(|&c| c == 0)?;
            (Obj::Str(String::from_utf8_lossy(&b[i + 1..i + 1 + n]).into()), n + 2)
        }
        0x11 => {
            let (len, n) = pkglen(b, i + 1)?;
            let (sz, m) = data(b, i + 1 + n)?;
            let Obj::Int(sz) = sz else { return None };
            let body = b.get(i + 1 + n + m..i + 1 + len)?;
            let mut v = body[..(sz as usize).min(body.len())].to_vec();
            v.resize(sz as usize, 0);
            (Obj::Buf(v), 1 + len)
        }
        0x12 => {
            let (len, n) = pkglen(b, i + 1)?;
            let end = i + 1 + len;
            let count = *b.get(i + 1 + n)? as usize;
            let mut j = i + 2 + n;
            let mut v = Vec::new();
            while j < end && v.len() < count {
                match data(b, j) {
                    Some((o, l)) => {
                        v.push(o);
                        j += l;
                    }
                    None => {
                        // 名前への参照など
                        let (_, _, _, l) = namestr(b, j)?;
                        v.push(Obj::Other);
                        j += l;
                    }
                }
            }
            // 書いていないものは Uninitialized (ここでは 0)
            v.resize(count.max(v.len()), Obj::Int(0));
            (Obj::Pkg(v), 1 + len)
        }
        0x13 => (Obj::Other, 1 + pkglen(b, i + 1)?.0),
        0x5b if b.get(i + 1) == Some(&0x30) => (Obj::Int(0), 2),
        _ => return None,
    })
}

/// パスの名前 (なければ作る。間の名前も Device でないものとして)
fn node_at(ns: &mut Vec<Node>, segs: &[[u8; 4]]) -> usize {
    let mut cur = 0;
    for (k, s) in segs.iter().enumerate() {
        cur = match ns[cur].children.iter().copied().find(|&c| ns[c].segs.last() == Some(s)) {
            Some(c) => c,
            None => {
                ns.push(Node { segs: segs[..=k].to_vec(), parent: cur, dev: false, children: Vec::new(), obj: None });
                let n = ns.len() - 1;
                ns[cur].children.push(n);
                n
            }
        };
    }
    cur
}

fn resolve(ns: &[Node], cur: usize, segs: Vec<[u8; 4]>, abs: bool, up: usize) -> Vec<[u8; 4]> {
    if abs {
        return segs;
    }
    let base = &ns[cur].segs;
    let mut p = base[..base.len().saturating_sub(up)].to_vec();
    p.extend(segs);
    p
}

/// 名前 n の下の seg
fn child_in(ns: &[Node], n: usize, seg: &[u8; 4]) -> Option<usize> {
    ns.get(n)?.children.iter().copied().find(|&c| ns[c].segs.last() == Some(seg))
}

/// 名前を探す (ACPI の名前の探しかた: \ や ^ のない 1 つの NameSeg だけ、見つかるまで上の Scope へ)
fn lookup(ns: &[Node], scope: usize, segs: &[[u8; 4]], abs: bool, up: usize) -> Option<usize> {
    let mut start = if abs { 0 } else { scope };
    for _ in 0..up {
        start = ns[start].parent;
    }
    if abs || up > 0 || segs.len() != 1 {
        return segs.iter().try_fold(start, |c, s| child_in(ns, c, s));
    }
    let mut c = start;
    loop {
        if let Some(n) = child_in(ns, c, &segs[0]) {
            return Some(n);
        }
        if c == 0 {
            return None;
        }
        c = ns[c].parent;
    }
}

/// FieldList [i, end) の名前を cur の下に (region の Field)
fn fields(ns: &mut Vec<Node>, b: &[u8], mut i: usize, end: usize, cur: usize, region: usize, flags: u8) {
    let mut off = 0u32;
    let mut acc = flags & 0x0f;
    let rule = (flags >> 5) & 3;
    while i < end {
        match b[i] {
            // ReservedField (飛ばすビットの数)
            0x00 => {
                let Some((bits, n)) = pkglen(b, i + 1) else { return };
                off += bits as u32;
                i += 1 + n;
            }
            // AccessField (AccessType と AccessAttrib)、ExtendedAccessField
            0x01 => {
                acc = b.get(i + 1).map_or(acc, |a| a & 0x0f);
                i += 3;
            }
            0x03 => {
                acc = b.get(i + 1).map_or(acc, |a| a & 0x0f);
                i += 4;
            }
            // NamedField
            c if c == b'_' || c.is_ascii_uppercase() => {
                let Some(seg) = b.get(i..i + 4).and_then(|s| <[u8; 4]>::try_from(s).ok()) else { return };
                let Some((bits, n)) = pkglen(b, i + 4) else { return };
                let mut p = ns[cur].segs.clone();
                p.push(seg);
                let at = node_at(ns, &p);
                ns[at].obj = Some(Obj::Field { region, off, bits: bits as u32, acc, rule });
                off += bits as u32;
                i += 4 + n;
            }
            // ConnectField など
            _ => return,
        }
    }
}

/// TermList [i, end) を名前空間 cur の中として読む
fn walk(ns: &mut Vec<Node>, b: &'static [u8], mut i: usize, end: usize, cur: usize) {
    while i < end {
        let ext = b.get(i + 1).copied();
        let step = match (b[i], ext) {
            // Scope と Device
            (0x10, _) | (0x5b, Some(0x82)) => {
                let o = if b[i] == 0x10 { 1 } else { 2 };
                let Some((len, n)) = pkglen(b, i + o) else { return };
                let Some((segs, abs, up, nl)) = namestr(b, i + o + n) else { return };
                let p = resolve(ns, cur, segs, abs, up);
                let at = node_at(ns, &p);
                if o == 2 {
                    ns[at].dev = true;
                }
                walk(ns, b, i + o + n + nl, (i + o + len).min(end), at);
                o + len
            }
            // Name
            (0x08, _) => {
                let Some((segs, abs, up, nl)) = namestr(b, i + 1) else { return };
                let Some((v, dl)) = data(b, i + 1 + nl) else { return };
                let p = resolve(ns, cur, segs, abs, up);
                let at = node_at(ns, &p);
                ns[at].obj = Some(v);
                1 + nl + dl
            }
            // Method: 中身 (MethodFlags の下の 3 ビットが引数の数)
            (0x14, _) => {
                let Some((len, n)) = pkglen(b, i + 1) else { return };
                let Some((segs, abs, up, nl)) = namestr(b, i + 1 + n) else { return };
                let flags = b.get(i + 1 + n + nl).copied().unwrap_or(0);
                let code = b.get(i + 2 + n + nl..(i + 1 + len).min(b.len())).unwrap_or(&[]);
                let p = resolve(ns, cur, segs, abs, up);
                let at = node_at(ns, &p);
                ns[at].obj = Some(Obj::Method { code, args: flags & 7 });
                1 + len
            }
            // Field: OperationRegion の名前、FieldFlags、FieldList
            (0x5b, Some(0x81)) => {
                let Some((len, n)) = pkglen(b, i + 2) else { return };
                let fend = (i + 2 + len).min(end);
                if let Some((segs, abs, up, nl)) = namestr(b, i + 2 + n) {
                    let region = match lookup(ns, cur, &segs, abs, up) {
                        Some(r) => r,
                        None => {
                            let p = resolve(ns, cur, segs, abs, up);
                            node_at(ns, &p)
                        }
                    };
                    let flags = b.get(i + 2 + n + nl).copied().unwrap_or(0);
                    fields(ns, b, i + 3 + n + nl, fend, cur, region, flags);
                }
                2 + len
            }
            // IndexField、BankField、Processor、PowerResource、ThermalZone (中は見ない)
            (0x5b, Some(0x86 | 0x87 | 0x83 | 0x84 | 0x85)) => {
                let Some((len, _)) = pkglen(b, i + 2) else { return };
                2 + len
            }
            // If、Else (名前空間の中の条件は見ない)
            (0xa0 | 0xa1, _) => {
                let Some((len, _)) = pkglen(b, i + 1) else { return };
                1 + len
            }
            // OperationRegion: 名前、空間、番地、長さ
            (0x5b, Some(0x80)) => {
                let Some((segs, abs, up, nl)) = namestr(b, i + 2) else { return };
                let space = b.get(i + 2 + nl).copied().unwrap_or(0xff);
                let mut j = i + 3 + nl;
                let mut v = [0u64; 2];
                for x in &mut v {
                    let Some((o, l)) = data(b, j) else { return };
                    *x = match o {
                        Obj::Int(k) => k,
                        _ => u64::MAX,
                    };
                    j += l;
                }
                let p = resolve(ns, cur, segs, abs, up);
                let at = node_at(ns, &p);
                ns[at].obj = Some(if v[0] == u64::MAX { Obj::Other } else { Obj::Region { space, base: v[0], len: v[1] } });
                j - i
            }
            // Scope や Device の中の CreateBitField などと CreateField: Buffer の名前、位置 (と CreateField の
            // ビットの数)、名前 (ACPICA は使うときに Buffer を引く: まだない名前はここに作っておく)
            (0x8a | 0x8b | 0x8c | 0x8d | 0x8f, _) | (0x5b, Some(0x13)) => {
                let o = if b[i] == 0x5b { 2 } else { 1 };
                let Some((segs, abs, up, sl)) = namestr(b, i + o) else { return };
                let src = match lookup(ns, cur, &segs, abs, up) {
                    Some(n) => n,
                    None => {
                        let p = resolve(ns, cur, segs, abs, up);
                        node_at(ns, &p)
                    }
                };
                let Some((Obj::Int(x), xl)) = data(b, i + o + sl) else { return };
                let mut j = i + o + sl + xl;
                let (bit, bits) = match field_of(b[i], x as usize) {
                    Some(f) => f,
                    None => {
                        let Some((Obj::Int(n), nl)) = data(b, j) else { return };
                        j += nl;
                        (x as usize, n as usize)
                    }
                };
                let Some((nsegs, nabs, nup, nl)) = namestr(b, j) else { return };
                let p = resolve(ns, cur, nsegs, nabs, nup);
                let at = node_at(ns, &p);
                ns[at].obj = Some(Obj::BufField { at: Loc::Node(src), bit, bits });
                j + nl - i
            }
            // Mutex (名前と SyncFlags)、Event
            (0x5b, Some(0x01)) => 2 + namestr(b, i + 2).map_or(0, |n| n.3) + 1,
            (0x5b, Some(0x02)) => 2 + namestr(b, i + 2).map_or(0, |n| n.3),
            // Alias、External
            (0x06, _) => {
                let Some((_, _, _, a)) = namestr(b, i + 1) else { return };
                let Some((_, _, _, c)) = namestr(b, i + 1 + a) else { return };
                1 + a + c
            }
            (0x15, _) => 1 + namestr(b, i + 1).map_or(0, |n| n.3) + 2,
            _ => return,
        };
        if step == 0 {
            return;
        }
        i += step;
    }
}

/// CreateBitField (0x8d)、CreateByteField (0x8c)、CreateWordField (0x8b)、CreateDWordField (0x8a)、
/// CreateQWordField (0x8f) の (はじめのビット, ビットの数)。x はビットかバイトの位置。CreateField (0x5b 0x13) は None
fn field_of(op: u8, x: usize) -> Option<(usize, usize)> {
    Some(match op {
        0x8d => (x, 1),
        0x8c => (x * 8, 8),
        0x8b => (x * 8, 16),
        0x8a => (x * 8, 32),
        0x8f => (x * 8, 64),
        _ => return None,
    })
}

/// DSDT と SSDT を読んで名前空間に (根と、ACPICA があらかじめ置く名前: Linux と同じ並び。_SB_ と _TZ_ は Device)
fn load() -> Ns {
    let mut nodes = vec![Node { segs: Vec::new(), parent: 0, dev: true, children: Vec::new(), obj: None }];
    for (s, dev) in [(b"_GPE", false), (b"_PR_", false), (b"_SB_", true), (b"_SI_", false), (b"_TZ_", true)] {
        let n = node_at(&mut nodes, &[*s]);
        nodes[n].dev = dev;
    }
    for (name, t) in crate::acpi::sysfs_tables() {
        if (name == "DSDT" || name.starts_with("SSDT")) && t.len() > 36 {
            walk(&mut nodes, t, 36, t.len(), 0);
        }
    }
    Ns { nodes, notify: Vec::new(), mapped: Vec::new() }
}

// ---- 名前 ----

/// 名前 n の下の seg (Linux の acpi_get_handle(n, "_HID"))
pub fn child(n: usize, seg: &[u8; 4]) -> Option<usize> {
    child_in(&ns().nodes, n, seg)
}

/// 名前 n の AML のパス (\_SB_.PCI0 など。根は \)
pub fn path(n: usize) -> String {
    let mut p = String::from("\\");
    for (j, s) in ns().nodes.get(n).map_or(&[][..], |d| &d.segs[..]).iter().enumerate() {
        if j > 0 {
            p.push('.');
        }
        p.push_str(core::str::from_utf8(s).unwrap_or("????"));
    }
    p
}

/// 名前 n に Notify が来たら f(n, 値) を呼ぶ (Linux の acpi_install_notify_handler)
pub fn install_notify(n: usize, f: fn(usize, u64)) {
    let ns = ns();
    if !ns.notify.iter().any(|h| h.0 == n && h.1 as usize == f as usize) {
        ns.notify.push((n, f));
    }
}

fn notify(n: usize, v: u64) {
    let hs: Vec<fn(usize, u64)> = ns().notify.iter().filter(|h| h.0 == n).map(|h| h.1).collect();
    for f in hs {
        f(n, v);
    }
}

// ---- 動かす ----

/// 1 回の eval で動かす命令の数と、呼び出しの深さの上限
const STEPS: u32 = 100_000;
const DEPTH: u32 = 16;

struct Run {
    steps: u32,
    depth: u32,
}

/// 動いているメソッド
struct Frame {
    code: &'static [u8],
    /// 名前を探しはじめるところ (メソッドの名前)
    scope: usize,
    /// 呼び出しの深さ (Buffer Field の Loc::Local と Loc::Arg がどのメソッドのものか)
    depth: u32,
    args: [Obj; 7],
    locals: [Obj; 8],
}

enum Flow {
    Next,
    Ret(Obj),
    Break,
    Continue,
}

/// 名前 n の値 (Linux の acpi_evaluate_object): メソッドなら args で動かして Return した値 (Return しなければ 0)、
/// Field なら読んだ値、ほかは中身 (Device や Scope は Ref)。動かせなければ None
pub fn eval(n: usize, args: &[Obj]) -> Option<Obj> {
    let mut r = Run { steps: STEPS, depth: 0 };
    value(&mut r, n, args.to_vec())
}

/// 名前 n の下の seg の値 (Linux の acpi_evaluate_object(n, "_STA", ...))。ないか動かせなければ None
pub fn eval_child(n: usize, seg: &[u8; 4], args: &[Obj]) -> Option<Obj> {
    eval(child(n, seg)?, args)
}

fn value(r: &mut Run, n: usize, args: Vec<Obj>) -> Option<Obj> {
    match ns().nodes.get(n)?.obj.clone() {
        Some(Obj::Method { code, .. }) => call(r, n, code, args),
        Some(Obj::Field { .. }) => field(n, None).map(Obj::Int),
        Some(Obj::BufField { at, bit, bits }) => bf_read(None, at, bit, bits),
        Some(o) => Some(o),
        None => Some(Obj::Ref(n)),
    }
}

fn call(r: &mut Run, n: usize, code: &'static [u8], args: Vec<Obj>) -> Option<Obj> {
    if r.depth >= DEPTH {
        return None;
    }
    r.depth += 1;
    let mut a: [Obj; 7] = core::array::from_fn(|_| Obj::Int(0));
    for (k, v) in args.into_iter().take(7).enumerate() {
        a[k] = v;
    }
    let mut f = Frame { code, scope: n, depth: r.depth, args: a, locals: core::array::from_fn(|_| Obj::Int(0)) };
    let flow = exec(r, &mut f, 0, code.len());
    r.depth -= 1;
    match flow? {
        Flow::Ret(v) => Some(v),
        _ => Some(Obj::Int(0)),
    }
}

/// 数にする (ACPI の暗黙の変換: Buffer は先頭 8 バイトの little endian、文字は 16 進: ACPICA の
/// acpi_ut_implicit_strtoul64)
fn int(o: &Obj) -> Option<u64> {
    match o {
        Obj::Int(v) => Some(*v),
        Obj::Buf(b) => Some(b.iter().take(8).rev().fold(0u64, |a, &x| a << 8 | x as u64)),
        Obj::Str(s) => {
            let s = s.trim_start();
            let s = s.trim_start_matches("0x").trim_start_matches("0X");
            let n = s.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(s.len());
            Some(u64::from_str_radix(&s[..n.min(16)], 16).unwrap_or(0))
        }
        _ => None,
    }
}

/// 論理の値 (Ones か Zero)
fn truth(b: bool) -> Obj {
    Obj::Int(if b { u64::MAX } else { 0 })
}

/// LEqual、LGreater、LLess のくらべ (数か、文字か Buffer のバイトの並び)
fn cmp(a: &Obj, b: &Obj) -> Option<core::cmp::Ordering> {
    match (a, b) {
        (Obj::Str(x), Obj::Str(y)) => Some(x.as_bytes().cmp(y.as_bytes())),
        (Obj::Buf(x), Obj::Buf(y)) => Some(x.cmp(y)),
        (Obj::Str(x), y) => Some(x.as_bytes().cmp(to_buf(y)?.as_slice())),
        (Obj::Buf(x), y) => Some(x.as_slice().cmp(to_buf(y)?.as_slice())),
        _ => Some(int(a)?.cmp(&int(b)?)),
    }
}

/// Buffer にする (数は 8 バイトの little endian、文字はバイトと終わりの 0)
fn to_buf(o: &Obj) -> Option<Vec<u8>> {
    match o {
        Obj::Int(v) => Some(v.to_le_bytes().to_vec()),
        Obj::Buf(b) => Some(b.clone()),
        Obj::Str(s) => {
            let mut v = s.as_bytes().to_vec();
            v.push(0);
            Some(v)
        }
        _ => None,
    }
}

/// 文字にする (ACPICA の acpi_ex_convert_to_string): 数は 0 を詰めた 16 桁の 16 進 (hex なら ToHexString の 0x を
/// つけて 0 を詰めないもの)、Buffer は 0xNN を空白で (hex なら , で) 並べたもの
fn to_str(o: &Obj, hex: bool) -> Option<String> {
    Some(match o {
        Obj::Str(s) => s.clone(),
        Obj::Int(v) if hex => alloc::format!("0x{:X}", v),
        Obj::Int(v) => alloc::format!("{:016X}", v),
        Obj::Buf(b) => b.iter().map(|x| alloc::format!("0x{:02X}", x)).collect::<Vec<_>>().join(if hex { "," } else { " " }),
        _ => return None,
    })
}

/// ToDecimalString: 数は 10 進、Buffer はバイトを 10 進で , で並べたもの
fn to_dec(o: &Obj) -> Option<String> {
    Some(match o {
        Obj::Str(s) => s.clone(),
        Obj::Int(v) => alloc::format!("{}", v),
        Obj::Buf(b) => b.iter().map(|x| alloc::format!("{}", x)).collect::<Vec<_>>().join(","),
        _ => return None,
    })
}

/// ToInteger: 文字は 0x があれば 16 進、なければ 10 進 (ACPICA の acpi_ut_explicit_strtoul64)
fn explicit_int(o: &Obj) -> Option<u64> {
    let Obj::Str(s) = o else { return int(o) };
    let s = s.trim_start();
    let (s, radix) = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => (h, 16),
        None => (s, 10),
    };
    let n = s.find(|c: char| !c.is_digit(radix)).unwrap_or(s.len());
    Some(u64::from_str_radix(&s[..n], radix).unwrap_or(0))
}

/// Buffer か文字の Index に書くバイト (数は下の 8 ビット、Buffer と文字ははじめのバイト)
fn byte_of(v: &Obj) -> Option<u8> {
    match v {
        Obj::Int(x) => Some(*x as u8),
        Obj::Buf(b) => Some(b.first().copied().unwrap_or(0)),
        Obj::Str(s) => Some(s.as_bytes().first().copied().unwrap_or(0)),
        Obj::ByteRef(x) => Some(*x),
        _ => None,
    }
}

/// ObjectType の値 (ACPICA の ACPI_TYPE_*: 名前の中身。dev は Device の名前)。Ref はその名前の中身の種類
fn type_of(o: Option<&Obj>, dev: bool) -> u64 {
    match o {
        Some(Obj::Int(_)) => 1,
        Some(Obj::Str(_)) => 2,
        Some(Obj::Buf(_)) => 3,
        Some(Obj::Pkg(_)) => 4,
        Some(Obj::Field { .. }) => 5,
        Some(Obj::Method { .. }) => 8,
        Some(Obj::Region { .. }) => 10,
        Some(Obj::BufField { .. } | Obj::ByteRef(_)) => 14,
        Some(Obj::Ref(n)) => ns().nodes.get(*n).map_or(0, |d| match d.obj {
            Some(Obj::Ref(_)) => 0,
            ref o => type_of(o.as_ref(), d.dev),
        }),
        None if dev => 6,
        _ => 0,
    }
}

/// SuperName が Local、Arg か名前なら、そのあるところと長さ
fn loc(f: &Frame, i: usize) -> Option<(Loc, usize)> {
    let b = f.code;
    let op = *b.get(i)?;
    Some(match op {
        0x60..=0x67 => (Loc::Local(f.depth, op - 0x60), 1),
        0x68..=0x6e => (Loc::Arg(f.depth, op - 0x68), 1),
        c if is_name(c) => {
            let (segs, abs, up, nl) = namestr(b, i)?;
            (Loc::Node(lookup(&ns().nodes, f.scope, &segs, abs, up)?), nl)
        }
        _ => return None,
    })
}

/// あるところの値 (f は動いているメソッド。Local と Arg はそのメソッドのものだけ)
fn slot(f: Option<&mut Frame>, at: Loc) -> Option<&mut Obj> {
    match at {
        Loc::Node(n) => ns().nodes.get_mut(n)?.obj.as_mut(),
        Loc::Local(d, k) => f.filter(|f| f.depth == d).map(|f| &mut f.locals[k as usize]),
        Loc::Arg(d, k) => f.filter(|f| f.depth == d).map(|f| &mut f.args[k as usize]),
    }
}

/// Target の長さ (書かずに)
fn target_len(b: &[u8], i: usize) -> Option<usize> {
    Some(match *b.get(i)? {
        0x00 | 0x60..=0x6e => 1,
        0x5b if b.get(i + 1) == Some(&0x31) => 2,
        c if is_name(c) => namestr(b, i)?.3,
        _ => return None,
    })
}

/// Buffer Field を読む: 64 ビットまでは数、それより長ければ Buffer (ACPICA の acpi_ex_read_data_from_field)
fn bf_read(f: Option<&mut Frame>, at: Loc, bit: usize, bits: usize) -> Option<Obj> {
    let Obj::Buf(b) = slot(f, at)? else { return None };
    if bit + bits > b.len() * 8 {
        return None;
    }
    let get = |k: usize| (b[k / 8] >> (k % 8)) & 1;
    if bits <= 64 {
        return Some(Obj::Int((0..bits).fold(0u64, |a, k| a | (get(bit + k) as u64) << k)));
    }
    let mut out = vec![0u8; bits.div_ceil(8)];
    for k in 0..bits {
        out[k / 8] |= get(bit + k) << (k % 8);
    }
    Some(Obj::Buf(out))
}

/// Buffer Field に書く: 数は 8 バイト、文字と Buffer はそのバイトで、足りないビットは 0
fn bf_write(f: Option<&mut Frame>, at: Loc, bit: usize, bits: usize, v: &Obj) -> Option<()> {
    let src = match v {
        Obj::Int(x) => x.to_le_bytes().to_vec(),
        Obj::Buf(b) => b.clone(),
        Obj::Str(s) => s.as_bytes().to_vec(),
        _ => return None,
    };
    let Obj::Buf(b) = slot(f, at)? else { return None };
    if bit + bits > b.len() * 8 {
        return None;
    }
    for k in 0..bits {
        let x = src.get(k / 8).map_or(0, |c| (c >> (k % 8)) & 1);
        let p = bit + k;
        b[p / 8] = (b[p / 8] & !(1 << (p % 8))) | (x << (p % 8));
    }
    Some(())
}

/// TermList [i, end) を動かす
fn exec(r: &mut Run, f: &mut Frame, mut i: usize, end: usize) -> Option<Flow> {
    let b = f.code;
    while i < end {
        r.steps = r.steps.checked_sub(1)?;
        let op = b[i];
        let ext = b.get(i + 1).copied();
        match (op, ext) {
            // If (Predicate) {...} [Else {...}]
            (0xa0, _) => {
                let (len, n) = pkglen(b, i + 1)?;
                let tend = i + 1 + len;
                let (c, cl) = term(r, f, i + 1 + n)?;
                let mut next = tend;
                let mut other = None;
                if b.get(tend) == Some(&0xa1) {
                    let (el, en) = pkglen(b, tend + 1)?;
                    next = tend + 1 + el;
                    other = Some((tend + 1 + en, next));
                }
                let flow = if int(&c)? != 0 {
                    exec(r, f, i + 1 + n + cl, tend)?
                } else if let Some((s, e)) = other {
                    exec(r, f, s, e)?
                } else {
                    Flow::Next
                };
                if !matches!(flow, Flow::Next) {
                    return Some(flow);
                }
                i = next;
            }
            // 前の If のない Else
            (0xa1, _) => i += 1 + pkglen(b, i + 1)?.0,
            // While (Predicate) {...}
            (0xa2, _) => {
                let (len, n) = pkglen(b, i + 1)?;
                let wend = i + 1 + len;
                loop {
                    r.steps = r.steps.checked_sub(1)?;
                    let (c, cl) = term(r, f, i + 1 + n)?;
                    if int(&c)? == 0 {
                        break;
                    }
                    match exec(r, f, i + 1 + n + cl, wend)? {
                        Flow::Next | Flow::Continue => {}
                        Flow::Break => break,
                        ret => return Some(ret),
                    }
                }
                i = wend;
            }
            (0xa4, _) => return Some(Flow::Ret(term(r, f, i + 1)?.0)),
            (0xa5, _) => return Some(Flow::Break),
            (0x9f, _) => return Some(Flow::Continue),
            // Noop、BreakPoint
            (0xa3 | 0xcc, _) => i += 1,
            // Notify (Object, Value)
            (0x86, _) => {
                let (o, ol) = term(r, f, i + 1)?;
                let (v, vl) = term(r, f, i + 1 + ol)?;
                let Obj::Ref(n) = o else { return None };
                notify(n, int(&v)?);
                i += 1 + ol + vl;
            }
            // Stall (マイクロ秒)、Sleep (ミリ秒): 待たない
            (0x5b, Some(0x21 | 0x22)) => i += 2 + term(r, f, i + 2)?.1,
            // Release (Mutex)、Signal と Reset (Event)
            (0x5b, Some(0x27 | 0x24 | 0x26)) => i += 2 + namestr(b, i + 2)?.3,
            // CreateBitField、CreateByteField、CreateWordField、CreateDWordField、CreateQWordField (SourceBuff, Index,
            // Name) と CreateField (SourceBuff, BitIndex, NumBits, Name): Buffer は Local、Arg か名前のもの (_OSC の
            // Arg3 など)。はみ出すものは ACPICA と同じくしくじる (AE_AML_BUFFER_LIMIT)
            (0x8a | 0x8b | 0x8c | 0x8d | 0x8f, _) | (0x5b, Some(0x13)) => {
                let o = if op == 0x5b { 2 } else { 1 };
                let (at, sl) = loc(f, i + o)?;
                let (x, xl) = term(r, f, i + o + sl)?;
                let x = int(&x)? as usize;
                let mut j = i + o + sl + xl;
                let (bit, bits) = match field_of(op, x) {
                    Some(v) => v,
                    None => {
                        let (n, nl) = term(r, f, j)?;
                        j += nl;
                        (x, int(&n)? as usize)
                    }
                };
                let (segs, abs, up, nl) = namestr(b, j)?;
                match slot(Some(&mut *f), at)? {
                    Obj::Buf(v) if bits > 0 && bit + bits <= v.len() * 8 => {}
                    _ => return None,
                }
                let ns = &mut ns().nodes;
                let p = resolve(ns, f.scope, segs, abs, up);
                let n = node_at(ns, &p);
                ns[n].obj = Some(Obj::BufField { at, bit, bits });
                i = j + nl;
            }
            // メソッドの中の Name (メソッドの下に置く)
            (0x08, _) => {
                let (segs, abs, up, nl) = namestr(b, i + 1)?;
                let (v, dl) = term(r, f, i + 1 + nl)?;
                let ns = &mut ns().nodes;
                let p = resolve(ns, f.scope, segs, abs, up);
                let at = node_at(ns, &p);
                ns[at].obj = Some(v);
                i += 1 + nl + dl;
            }
            _ => i += term(r, f, i)?.1,
        }
    }
    Some(Flow::Next)
}

/// TermArg (と、値を返す命令) を動かして、値と長さ
fn term(r: &mut Run, f: &mut Frame, i: usize) -> Option<(Obj, usize)> {
    let b = f.code;
    let op = *b.get(i)?;
    Some(match op {
        0x00 | 0x01 | 0xff | 0x0a | 0x0b | 0x0c | 0x0d | 0x0e | 0x12 | 0x13 => data(b, i)?,
        // Buffer (BufferSize は TermArg)
        0x11 => {
            let (len, n) = pkglen(b, i + 1)?;
            let (sz, m) = term(r, f, i + 1 + n)?;
            let sz = int(&sz)? as usize;
            let body = b.get(i + 1 + n + m..i + 1 + len)?;
            let mut v = body[..sz.min(body.len())].to_vec();
            v.resize(sz, 0);
            (Obj::Buf(v), 1 + len)
        }
        0x60..=0x67 => (f.locals[(op - 0x60) as usize].clone(), 1),
        0x68..=0x6e => (f.args[(op - 0x68) as usize].clone(), 1),
        // Store (TermArg, SuperName)、CopyObject (TermArg, SimpleName: 型をそろえずに置く)
        0x70 | 0x9d => {
            let (v, l) = term(r, f, i + 1)?;
            let tl = store_to(r, f, i + 1 + l, v.clone(), op == 0x9d)?;
            (v, 1 + l + tl)
        }
        // Add、Subtract、Multiply、ShiftLeft、ShiftRight、And、Nand、Or、Nor、Xor、Mod (Operand, Operand, Target)
        0x72 | 0x74 | 0x77 | 0x79 | 0x7a | 0x7b | 0x7c | 0x7d | 0x7e | 0x7f | 0x85 => {
            let (a, la) = term(r, f, i + 1)?;
            let (c, lc) = term(r, f, i + 1 + la)?;
            let (x, y) = (int(&a)?, int(&c)?);
            let v = match op {
                0x72 => x.wrapping_add(y),
                0x74 => x.wrapping_sub(y),
                0x77 => x.wrapping_mul(y),
                0x79 => x.checked_shl(y.min(64) as u32).unwrap_or(0),
                0x7a => x.checked_shr(y.min(64) as u32).unwrap_or(0),
                0x7b => x & y,
                0x7c => !(x & y),
                0x7d => x | y,
                0x7e => !(x | y),
                0x7f => x ^ y,
                _ => x.checked_rem(y)?,
            };
            let tl = store(r, f, i + 1 + la + lc, Obj::Int(v))?;
            (Obj::Int(v), 1 + la + lc + tl)
        }
        // Divide (Dividend, Divisor, Remainder, Quotient)
        0x78 => {
            let (a, la) = term(r, f, i + 1)?;
            let (c, lc) = term(r, f, i + 1 + la)?;
            let (x, y) = (int(&a)?, int(&c)?);
            let (q, m) = (x.checked_div(y)?, x % y);
            let rl = store(r, f, i + 1 + la + lc, Obj::Int(m))?;
            let ql = store(r, f, i + 1 + la + lc + rl, Obj::Int(q))?;
            (Obj::Int(q), 1 + la + lc + rl + ql)
        }
        // Concatenate (Data, Data, Target): 2 つめは 1 つめの型に (ACPICA の acpi_ex_do_concatenate)
        0x73 => {
            let (a, la) = term(r, f, i + 1)?;
            let (c, lc) = term(r, f, i + 1 + la)?;
            let v = match (&a, &c) {
                (Obj::Str(x), y) => {
                    let mut s = x.clone();
                    s.push_str(&to_str(y, false)?);
                    Obj::Str(s)
                }
                (Obj::Int(x), y) => {
                    let mut v = x.to_le_bytes().to_vec();
                    v.extend(int(y)?.to_le_bytes());
                    Obj::Buf(v)
                }
                (x, y) => {
                    let mut v = to_buf(x)?;
                    v.extend(to_buf(y)?);
                    Obj::Buf(v)
                }
            };
            let tl = store(r, f, i + 1 + la + lc, v.clone())?;
            (v, 1 + la + lc + tl)
        }
        // Increment、Decrement (SuperName)
        0x75 | 0x76 => {
            let (v, l) = term(r, f, i + 1)?;
            let x = int(&v)?;
            let v = Obj::Int(if op == 0x75 { x.wrapping_add(1) } else { x.wrapping_sub(1) });
            store(r, f, i + 1, v.clone())?;
            (v, 1 + l)
        }
        // Not、FindSetLeftBit、FindSetRightBit、ToInteger、ToBuffer (Operand, Target)
        0x80 | 0x81 | 0x82 | 0x99 | 0x96 => {
            let (a, la) = term(r, f, i + 1)?;
            let v = match op {
                0x80 => Obj::Int(!int(&a)?),
                0x81 => Obj::Int(64 - int(&a)?.leading_zeros() as u64),
                0x82 => Obj::Int(int(&a).map(|x| if x == 0 { 0 } else { x.trailing_zeros() as u64 + 1 })?),
                0x99 => Obj::Int(explicit_int(&a)?),
                _ => Obj::Buf(to_buf(&a)?),
            };
            let tl = store(r, f, i + 1 + la, v.clone())?;
            (v, 1 + la + tl)
        }
        // LAnd、LOr (Operand, Operand)
        0x90 | 0x91 => {
            let (a, la) = term(r, f, i + 1)?;
            let (c, lc) = term(r, f, i + 1 + la)?;
            let (x, y) = (int(&a)? != 0, int(&c)? != 0);
            (truth(if op == 0x90 { x && y } else { x || y }), 1 + la + lc)
        }
        // LNot (Operand)。LNotEqual、LLessEqual、LGreaterEqual は LNot と LEqual、LGreater、LLess を並べたもの
        0x92 => {
            let (v, l) = term(r, f, i + 1)?;
            (truth(int(&v)? == 0), 1 + l)
        }
        // LEqual、LGreater、LLess (Operand, Operand)
        0x93..=0x95 => {
            let (a, la) = term(r, f, i + 1)?;
            let (c, lc) = term(r, f, i + 1 + la)?;
            let o = cmp(&a, &c)?;
            let want = match op {
                0x93 => core::cmp::Ordering::Equal,
                0x94 => core::cmp::Ordering::Greater,
                _ => core::cmp::Ordering::Less,
            };
            (truth(o == want), 1 + la + lc)
        }
        // SizeOf (SuperName)
        0x87 => {
            let (v, l) = term(r, f, i + 1)?;
            let n = match v {
                Obj::Str(s) => s.len(),
                Obj::Buf(b) => b.len(),
                Obj::Pkg(p) => p.len(),
                _ => return None,
            };
            (Obj::Int(n as u64), 1 + l)
        }
        // Index (BuffPkgStrObj, IndexValue, Target): Package はその要素の値 (ACPICA も使うときに参照をたどる)、
        // Buffer と文字はそのバイトの参照 (ByteRef: ACPICA と同じく数としては使えない)。Index へ書くのは store
        0x88 => {
            let (a, la) = term(r, f, i + 1)?;
            let (c, lc) = term(r, f, i + 1 + la)?;
            let k = int(&c)? as usize;
            let v = match a {
                Obj::Pkg(p) => p.get(k)?.clone(),
                Obj::Buf(b) => Obj::ByteRef(*b.get(k)?),
                Obj::Str(s) => Obj::ByteRef(*s.as_bytes().get(k)?),
                _ => return None,
            };
            let tl = store(r, f, i + 1 + la + lc, v.clone())?;
            (v, 1 + la + lc + tl)
        }
        // DerefOf (ObjReference): Index の参照はそのバイト、RefOf の名前はその値、Package の Index は値のまま
        0x83 => {
            let (v, l) = term(r, f, i + 1)?;
            let v = match v {
                Obj::ByteRef(x) => Obj::Int(x as u64),
                Obj::Ref(n) if ns().nodes.get(n).is_some_and(|d| d.obj.is_some()) => value(r, n, Vec::new())?,
                v => v,
            };
            (v, 1 + l)
        }
        // RefOf (SuperName): 名前は Ref (DerefOf で読む)。Local と Arg はその値
        0x71 => match *b.get(i + 1)? {
            c if is_name(c) => {
                let (segs, abs, up, nl) = namestr(b, i + 1)?;
                (Obj::Ref(lookup(&ns().nodes, f.scope, &segs, abs, up)?), 1 + nl)
            }
            _ => {
                let (v, l) = term(r, f, i + 1)?;
                (v, 1 + l)
            }
        },
        // ObjectType (SuperName): 名前は動かさずに中身の種類 (メソッドは 8、Buffer Field は 14)
        0x8e => match *b.get(i + 1)? {
            c if is_name(c) => {
                let (segs, abs, up, nl) = namestr(b, i + 1)?;
                let d = &ns().nodes[lookup(&ns().nodes, f.scope, &segs, abs, up)?];
                (Obj::Int(type_of(d.obj.as_ref(), d.dev)), 1 + nl)
            }
            _ => {
                let (v, l) = term(r, f, i + 1)?;
                (Obj::Int(type_of(Some(&v), false)), 1 + l)
            }
        },
        // ToDecimalString、ToHexString (Operand, Result)
        0x97 | 0x98 => {
            let (a, la) = term(r, f, i + 1)?;
            let v = Obj::Str(if op == 0x97 { to_dec(&a)? } else { to_str(&a, true)? });
            let tl = store(r, f, i + 1 + la, v.clone())?;
            (v, 1 + la + tl)
        }
        // ToString (Source, Length, Result): Buffer のバイトを 0 か Length まで (Ones はみな)
        0x9c => {
            let (a, la) = term(r, f, i + 1)?;
            let (n, ln) = term(r, f, i + 1 + la)?;
            let bv = to_buf(&a)?;
            let end = bv.iter().position(|&c| c == 0).unwrap_or(bv.len()).min(usize::try_from(int(&n)?).unwrap_or(usize::MAX));
            let v = Obj::Str(String::from_utf8_lossy(&bv[..end]).into());
            let tl = store(r, f, i + 1 + la + ln, v.clone())?;
            (v, 1 + la + ln + tl)
        }
        // Mid (Source, Index, Length, Result): 文字か Buffer の一部 (外は切る)
        0x9e => {
            let (a, la) = term(r, f, i + 1)?;
            let (x, lx) = term(r, f, i + 1 + la)?;
            let (n, ln) = term(r, f, i + 1 + la + lx)?;
            let x = usize::try_from(int(&x)?).unwrap_or(usize::MAX);
            let n = usize::try_from(int(&n)?).unwrap_or(usize::MAX);
            let cut = |len: usize| (x.min(len), x.saturating_add(n).min(len));
            let v = match a {
                Obj::Str(s) => {
                    let (p, q) = cut(s.len());
                    Obj::Str(String::from_utf8_lossy(&s.as_bytes()[p..q]).into())
                }
                a => {
                    let bv = to_buf(&a)?;
                    let (p, q) = cut(bv.len());
                    Obj::Buf(bv[p..q].to_vec())
                }
            };
            let used = 1 + la + lx + ln;
            let tl = store(r, f, i + used, v.clone())?;
            (v, used + tl)
        }
        0x5b => match *b.get(i + 1)? {
            // CondRefOf (SuperName, Target): 名前があるか
            0x12 => {
                let (segs, abs, up, nl) = namestr(b, i + 2)?;
                let n = lookup(&ns().nodes, f.scope, &segs, abs, up);
                let tl = match n {
                    Some(n) => store(r, f, i + 2 + nl, Obj::Ref(n))?,
                    None => store(r, f, i + 2 + nl, Obj::Int(0))?,
                };
                (truth(n.is_some()), 2 + nl + tl)
            }
            // Acquire (Mutex, Timeout): いつも取れる (1 つの CPU が BKL を持って動かすので)
            0x23 => (Obj::Int(0), 2 + namestr(b, i + 2)?.3 + 2),
            // Revision (ACPICA の版)、Timer (100 ns ごと)
            0x30 => (Obj::Int(0x2025_0404), 2),
            0x33 => (Obj::Int(crate::timer::uptime_ns() / 100), 2),
            _ => return None,
        },
        // 名前: メソッドなら呼ぶ (引数の数はメソッドのもの)、Field なら読む
        c if is_name(c) => {
            let (segs, abs, up, nl) = namestr(b, i)?;
            let n = lookup(&ns().nodes, f.scope, &segs, abs, up)?;
            match ns().nodes[n].obj.clone() {
                Some(Obj::Method { code, args }) => {
                    let mut j = i + nl;
                    let mut av = Vec::new();
                    for _ in 0..args {
                        let (v, l) = term(r, f, j)?;
                        av.push(v);
                        j += l;
                    }
                    (call(r, n, code, av)?, j - i)
                }
                Some(Obj::BufField { at, bit, bits }) => (bf_read(Some(&mut *f), at, bit, bits)?, nl),
                _ => (value(r, n, Vec::new())?, nl),
            }
        }
        _ => return None,
    })
}

/// Target (SuperName) に v を書いて、Target の長さ
fn store(r: &mut Run, f: &mut Frame, i: usize, v: Obj) -> Option<usize> {
    store_to(r, f, i, v, false)
}

/// store の中身。名前の数、Buffer と文字へは型をそろえる (ACPICA の acpi_ex_store_object_to_node の暗黙の変換:
/// Buffer は長さをかえずに詰めるか切る)。copy (CopyObject) ならそのまま置く
fn store_to(r: &mut Run, f: &mut Frame, i: usize, v: Obj, copy: bool) -> Option<usize> {
    let b = f.code;
    let op = *b.get(i)?;
    Some(match op {
        // NullName (書かない)
        0x00 => 1,
        0x60..=0x67 => {
            f.locals[(op - 0x60) as usize] = v;
            1
        }
        0x68..=0x6e => {
            f.args[(op - 0x68) as usize] = v;
            1
        }
        // Debug
        0x5b if b.get(i + 1) == Some(&0x31) => 2,
        // Index (Source, Index, Target) へ (ACPICA の acpi_ex_store_object_to_index): Package は要素をかえ、Buffer と
        // 文字はそのバイトに。Local、Arg か名前でない一時の値へは書かない
        0x88 => {
            let at = loc(f, i + 1);
            let sl = match at {
                Some((_, l)) => l,
                None => term(r, f, i + 1)?.1,
            };
            let (k, kl) = term(r, f, i + 1 + sl)?;
            let k = int(&k)? as usize;
            let tl = target_len(b, i + 1 + sl + kl)?;
            if let Some((at, _)) = at {
                match slot(Some(&mut *f), at)? {
                    Obj::Pkg(p) => *p.get_mut(k)? = v,
                    Obj::Buf(bv) => *bv.get_mut(k)? = byte_of(&v)?,
                    Obj::Str(s) if k < s.len() => {
                        let mut bs = core::mem::take(s).into_bytes();
                        bs[k] = byte_of(&v).unwrap_or(0);
                        *s = String::from_utf8_lossy(&bs).into();
                    }
                    _ => return None,
                }
            }
            1 + sl + kl + tl
        }
        c if is_name(c) => {
            let (segs, abs, up, nl) = namestr(b, i)?;
            let n = lookup(&ns().nodes, f.scope, &segs, abs, up)?;
            match ns().nodes[n].obj {
                Some(Obj::Field { .. }) => {
                    field(n, Some(int(&v)?))?;
                }
                Some(Obj::BufField { at, bit, bits }) => bf_write(Some(&mut *f), at, bit, bits, &v)?,
                Some(Obj::Method { .. } | Obj::Region { .. }) | None => return None,
                Some(Obj::Int(_)) if !copy => ns().nodes[n].obj = Some(Obj::Int(int(&v)?)),
                Some(Obj::Str(_)) if !copy => ns().nodes[n].obj = Some(Obj::Str(to_str(&v, false)?)),
                Some(Obj::Buf(ref cur)) if !copy => {
                    let len = cur.len();
                    let mut nb = to_buf(&v)?;
                    if len > 0 {
                        nb.resize(len, 0);
                    }
                    ns().nodes[n].obj = Some(Obj::Buf(nb));
                }
                _ => ns().nodes[n].obj = Some(v),
            }
            nl
        }
        _ => return None,
    })
}

/// OperationRegion r (SystemMemory) の仮想アドレス (はじめて使うときに写す: Linux の acpi_os_map_memory)
fn region_va(r: usize, base: u64, len: u64) -> Option<usize> {
    let ns = ns();
    if let Some(m) = ns.mapped.iter().find(|m| m.0 == r) {
        return Some(m.1);
    }
    let va = crate::memlayout::map_device(base as usize, len as usize)?;
    ns.mapped.push((r, va));
    Some(va)
}

/// Field n を読む (w が None) か書く。64 ビットまで
fn field(n: usize, w: Option<u64>) -> Option<u64> {
    let Some(Obj::Field { region, off, bits, acc, rule }) = ns().nodes.get(n)?.obj.clone() else { return None };
    let Some(Obj::Region { space: 0, base, len }) = ns().nodes.get(region)?.obj.clone() else { return None };
    if bits == 0 || bits > 64 {
        return None;
    }
    let va = region_va(region, base, len)?;
    // アクセスの幅 (バイト)。Any と Byte と Buffer は 1 バイトずつ
    let wb: u32 = match acc {
        2 => 2,
        3 => 4,
        4 => 8,
        _ => 1,
    };
    let ub = wb * 8;
    let first = off / ub;
    let last = (off + bits - 1) / ub;
    if (last as u64 + 1) * wb as u64 > len {
        return None;
    }
    let rd = |u: u32| -> u64 {
        let a = va + (u * wb) as usize;
        match wb {
            2 => crate::mmio::r16(a) as u64,
            4 => crate::mmio::r32(a) as u64,
            8 => crate::mmio::r64(a),
            _ => crate::mmio::r8(a) as u64,
        }
    };
    let wr = |u: u32, x: u64| {
        let a = va + (u * wb) as usize;
        match wb {
            2 => crate::mmio::w16(a, x as u16),
            4 => crate::mmio::w32(a, x as u32),
            8 => crate::mmio::w64(a, x),
            _ => crate::mmio::w8(a, x as u8),
        }
    };
    let umask = if ub == 64 { u64::MAX } else { (1u64 << ub) - 1 };
    match w {
        None => {
            let mut v: u128 = 0;
            for u in first..=last {
                v |= (rd(u) as u128) << ((u - first) * ub);
            }
            let v = (v >> (off - first * ub)) as u64;
            Some(if bits == 64 { v } else { v & ((1u64 << bits) - 1) })
        }
        Some(x) => {
            let x = (x as u128) << (off - first * ub);
            let m = (if bits == 64 { u64::MAX as u128 } else { (1u128 << bits) - 1 }) << (off - first * ub);
            for u in first..=last {
                let sh = (u - first) * ub;
                let um = ((m >> sh) as u64) & umask;
                let ux = ((x >> sh) as u64) & umask;
                let rest = match rule {
                    _ if um == umask => 0,
                    1 => umask & !um,
                    2 => 0,
                    _ => rd(u) & !um,
                };
                wr(u, ux | rest);
            }
            Some(0)
        }
    }
}
