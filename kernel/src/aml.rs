// ACPI の AML (DSDT と SSDT) の名前空間と、メソッドを動かす小さな実行 (Linux の ACPICA: acpi_load_tables、
// acpi_evaluate_object、acpi_install_notify_handler)
//   名前空間: Scope、Device、Name、Method、OperationRegion、Field を読んで、名前の木に (ACPICA があらかじめ置く
//   \_GPE、\_PR_、\_SB_、\_SI_、\_TZ_ も)。表の中にじかに書かれた If は、みな読んでから条件を動かす。BankField、
//   Processor、PowerResource、ThermalZone の中は見ない
//   動かす (eval): メソッドの中の Store、算術とビット、論理、If / Else / While、Return、Notify、メソッドの呼び出し、
//   Local と Arg、Field と IndexField の読み書き (OperationRegion は SystemMemory を写して mmio で、SystemIO を x86_64 の
//   ポートで。番地が式なら使うときに計算する)。知らないものに会えば止める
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
    /// 番地か長さが式 (名前など) の OperationRegion: はじめて使うときに計算する (ACPICA の acpi_ds_eval_region_operands)
    RegionExpr {
        space: u8,
        code: &'static [u8],
        scope: usize,
    },
    /// Field の名前: OperationRegion (名前空間の番号)、ビットの位置と長さ、アクセスの幅 (AccessType: 0 Any、1 Byte、
    /// 2 Word、3 DWord、4 QWord)、書くときの決まり (UpdateRule: 0 Preserve、1 WriteAsOnes、2 WriteAsZeros)
    /// IndexField なら region は番号を書く Field、data は中身の Field (ふつうの Field では 0)
    Field {
        region: usize,
        data: usize,
        off: u32,
        bits: u32,
        acc: u8,
        rule: u8,
    },
    /// Buffer Field (CreateBitField、CreateByteField、CreateWordField、CreateDWordField、CreateQWordField、
    /// CreateField): Buffer のあるところと、はじめのビットとビットの数
    /// raw は CreateField のもの (短くても Buffer で読む: ACPICA の is_create_field)
    BufField {
        at: Loc,
        bit: usize,
        bits: usize,
        raw: bool,
    },
    /// Buffer か文字の Index の参照 (そのバイトの値)。ACPICA と同じく数としては使えず、DerefOf で読む
    ByteRef(u8),
    /// Package の中の名前 (表を読むときは、相手がまだないかもしれない): 使うときに target で
    Named {
        segs: Vec<[u8; 4]>,
        abs: bool,
        up: usize,
    },
    /// わからないもの (中を見ない Field など)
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
    /// Alias の相手 (名前を探すとき、相手の名前にかわる)
    alias: Option<usize>,
}

struct Ns {
    nodes: Vec<Node>,
    /// Notify を受けるもの (名前空間の番号と、呼ぶもの)
    notify: Vec<(usize, fn(usize, u64))>,
    /// \_OSI (中身は call の中)
    osi: usize,
    /// 数の幅 (バイト): DSDT の版が 1 なら 4、ほかは 8 (ACPICA の acpi_ut_set_integer_width)
    width: usize,
}

static NS: Bkl<Option<Ns>> = Bkl::new(None);

/// 名前空間 (はじめて使うときに DSDT と SSDT から作る)
fn ns() -> &'static mut Ns {
    if NS.get().is_none() {
        let tables = crate::acpi::sysfs_tables();
        let old = tables.iter().any(|(name, t)| name == "DSDT" && t.get(8).is_some_and(|&v| v < 2));
        *NS.get() = Some(base(if old { 4 } else { 8 }));
        for (name, t) in tables {
            if (name == "DSDT" || name.starts_with("SSDT")) && t.len() > 36 {
                walk(t, 36, t.len(), 0);
            }
        }
    }
    NS.get().as_mut().unwrap()
}

/// 表を読む前からある名前 (ACPICA の acpi_ns_root_initialize)
fn base(width: usize) -> Ns {
    let mut nodes = vec![Node { segs: Vec::new(), parent: 0, dev: true, children: Vec::new(), obj: None, alias: None }];
    for (s, dev) in [(b"_GPE", false), (b"_PR_", false), (b"_SB_", true), (b"_SI_", false), (b"_TZ_", true)] {
        let n = node_at(&mut nodes, &[*s]);
        nodes[n].dev = dev;
    }
    for (s, o) in [
        (b"_REV", Obj::Int(2)),
        (b"_OS_", Obj::Str("Microsoft Windows NT".into())),
        (b"_GL_", Obj::Other),
        (b"_OSI", Obj::Method { code: &[], args: 1 }),
    ] {
        let n = node_at(&mut nodes, &[*s]);
        nodes[n].obj = Some(o);
    }
    let osi = nodes.len() - 1;
    Ns { nodes, notify: Vec::new(), osi, width }
}

/// 数を幅に切る (ACPICA の acpi_ex_truncate_for32bit_table: 定数と、命令ごとの答え)
fn trunc(v: u64) -> u64 {
    if ns().width == 4 { v & u32::MAX as u64 } else { v }
}

fn num(v: u64) -> Obj {
    Obj::Int(trunc(v))
}

/// \_OSI が「ある」と答えるもの (ACPICA の acpi_default_supported_interfaces と、Linux の osi_setup_entries)
const OSI: [&str; 27] = [
    "Windows 2000",
    "Windows 2001",
    "Windows 2001 SP1",
    "Windows 2001.1",
    "Windows 2001 SP2",
    "Windows 2001.1 SP1",
    "Windows 2006",
    "Windows 2006.1",
    "Windows 2006 SP1",
    "Windows 2006 SP2",
    "Windows 2009",
    "Windows 2012",
    "Windows 2013",
    "Windows 2015",
    "Windows 2016",
    "Windows 2017",
    "Windows 2017.2",
    "Windows 2018",
    "Windows 2018.2",
    "Windows 2019",
    "Windows 2020",
    "Windows 2021",
    "Windows 2022",
    "Extended Address Space Descriptor",
    "Module Device",
    "Processor Device",
    "Processor Aggregator Device",
];

/// 名前空間のみな (番号は Node の番号。0 は根)
pub fn nodes() -> &'static [Node] {
    &ns().nodes
}

// ---- 読む ----

/// Buffer の大きさの上限 (おかしな表でメモリを使いきらないように)
const BUF_MAX: u64 = 1 << 20;

/// PkgLength (中身の長さ (自分もふくむ) と、自分のバイト数)。b をはみ出す、おかしな表なら None
fn pkglen(b: &[u8], i: usize) -> Option<(usize, usize)> {
    bitlen(b, i).filter(|&(len, n)| len >= n && len <= b.len() - i)
}

/// 同じ形の数 (Field のビットの数)
fn bitlen(b: &[u8], i: usize) -> Option<(usize, usize)> {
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
    let int = |n: usize| -> Option<u64> { Some(trunc(b.get(i + 1..i + 1 + n)?.iter().rev().fold(0u64, |a, &x| a << 8 | x as u64))) };
    Some(match *b.get(i)? {
        0x00 => (Obj::Int(0), 1),
        0x01 => (Obj::Int(1), 1),
        0xff => (Obj::Int(trunc(u64::MAX)), 1),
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
            let Obj::Int(sz @ 0..=BUF_MAX) = sz else { return None };
            let body = b.get(i + 1 + n + m..i + 1 + len)?;
            let mut v = body[..(sz as usize).min(body.len())].to_vec();
            v.resize(sz as usize, 0);
            (Obj::Buf(v), 1 + len)
        }
        // Package と、VarPackage のうち数が定数のもの (数が式のものは値にしない)
        op @ (0x12 | 0x13) => {
            let (len, n) = pkglen(b, i + 1)?;
            let end = i + 1 + len;
            let (count, m) = match if op == 0x12 { None } else { Some(data(b, i + 1 + n)) } {
                None => (*b.get(i + 1 + n)? as usize, 1),
                // 要素は 1 バイトより短くならないので、表の長さより多くはならない
                Some(Some((Obj::Int(c), m))) => ((c as usize).min(len), m),
                Some(_) => return Some((Obj::Other, 1 + len)),
            };
            let mut j = i + 1 + n + m;
            let mut v = Vec::new();
            while j < end && v.len() < count {
                match data(b, j) {
                    Some((o, l)) => {
                        v.push(o);
                        j += l;
                    }
                    None => {
                        let (segs, abs, up, l) = namestr(b, j)?;
                        v.push(Obj::Named { segs, abs, up });
                        j += l;
                    }
                }
            }
            // 書いていないものは Uninitialized (ここでは 0)
            v.resize(count.max(v.len()), Obj::Int(0));
            (Obj::Pkg(v), 1 + len)
        }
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
                ns.push(Node { segs: segs[..=k].to_vec(), parent: cur, dev: false, children: Vec::new(), obj: None, alias: None });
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
    let c = ns.get(n)?.children.iter().copied().find(|&c| ns[c].segs.last() == Some(seg))?;
    Some(ns[c].alias.unwrap_or(c))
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
fn fields(ns: &mut Vec<Node>, b: &[u8], mut i: usize, end: usize, cur: usize, (region, data): (usize, usize), flags: u8) {
    let mut off = 0u32;
    let mut acc = flags & 0x0f;
    let rule = (flags >> 5) & 3;
    while i < end {
        match b[i] {
            // ReservedField (飛ばすビットの数)
            0x00 => {
                let Some((bits, n)) = bitlen(b, i + 1) else { return };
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
                let Some((bits, n)) = bitlen(b, i + 4) else { return };
                let mut p = ns[cur].segs.clone();
                p.push(seg);
                let at = node_at(ns, &p);
                ns[at].obj = Some(Obj::Field { region, data, off, bits: bits as u32, acc, rule });
                off += bits as u32;
                i += 4 + n;
            }
            // ConnectField など
            _ => return,
        }
    }
}

/// TermList [i, end) を名前空間 scope の中として、前から動かす (Linux の acpi_ns_execute_table: 表そのものもメソッドのように。
/// じかに書かれた If の中の名前や Store も)
fn walk(b: &'static [u8], i: usize, end: usize, scope: usize) {
    // Scope と Device の入れ子 (スタックを使わずに)
    let mut todo = vec![(i, end, scope)];
    while let Some((mut i, end, scope)) = todo.pop() {
        let mut f = frame(b, scope);
        while i < end {
            if let Some((at, from, to)) = inside(&f, i, end) {
                todo.push((to, end, scope));
                todo.push((from, to, at));
                break;
            }
            i = match step(&mut run(), &mut f, i, end) {
                Some((_, next)) if next > i => next,
                // 動かせないもの: 長さのわかるものだけ飛ばして、次へ
                _ => match (b[i], pkglen(b, i + 1)) {
                    (0xa0..=0xa2, Some((len, _))) if len > 0 => i + 1 + len,
                    _ => {
                        println!("acpi: AML {:02x?} in {} not understood", &b[i..(i + 8).min(end)], path(scope));
                        break;
                    }
                },
            };
        }
    }
}

/// i が Scope (あるものを探し、なければ作る) か Device なら、その名前と、中身のはじめと終わり
fn inside(f: &Frame, i: usize, end: usize) -> Option<(usize, usize, usize)> {
    let b = f.code;
    let o = match (b[i], b.get(i + 1)) {
        (0x10, _) => 1,
        (0x5b, Some(0x82)) => 2,
        _ => return None,
    };
    let (len, n) = pkglen(b, i + o)?;
    let (at, nl) = if o == 1 {
        named(f, i + o + n)?
    } else {
        let (segs, abs, up, nl) = namestr(b, i + o + n)?;
        let ns = &mut ns().nodes;
        let p = resolve(ns, f.scope, segs, abs, up);
        let at = node_at(ns, &p);
        ns[at].dev = true;
        (at, nl)
    };
    let from = i + o + n + nl;
    Some((at, from, (i + o + len).min(end).max(from)))
}

/// 名前を置く命令 (Scope、Device、Method、Field など) の長さ (f は動いているメソッドか、表)。ほかの命令は None
fn declare(r: &mut Run, f: &mut Frame, i: usize, end: usize) -> Option<usize> {
    let b = f.code;
    let cur = f.scope;
    let ext = b.get(i + 1).copied();
    Some(match (b[i], ext) {
        // じかに書かれた If の中の Scope と Device
        (0x10, _) | (0x5b, Some(0x82)) => {
            let (at, from, to) = inside(f, i, end)?;
            walk(b, from, to, at);
            to - i
        }
        // Method: 中身 (MethodFlags の下の 3 ビットが引数の数)
        (0x14, _) => {
            let (len, n) = pkglen(b, i + 1)?;
            let (_, _, _, nl) = namestr(b, i + 1 + n)?;
            let flags = b.get(i + 1 + n + nl).copied().unwrap_or(0);
            let code = b.get(i + 2 + n + nl..(i + 1 + len).min(b.len())).unwrap_or(&[]);
            put(f, i + 1 + n, Obj::Method { code, args: flags & 7 })?;
            1 + len
        }
        // Field: OperationRegion の名前、FieldFlags、FieldList
        (0x5b, Some(0x81)) => {
            let (len, n) = pkglen(b, i + 2)?;
            if let Some((region, nl)) = named(f, i + 2 + n) {
                let flags = b.get(i + 2 + n + nl).copied().unwrap_or(0);
                fields(&mut ns().nodes, b, i + 3 + n + nl, (i + 2 + len).min(end), cur, (region, 0), flags);
            }
            2 + len
        }
        // IndexField: 番号の Field の名前、中身の Field の名前、FieldFlags、FieldList
        (0x5b, Some(0x86)) => {
            let (len, n) = pkglen(b, i + 2)?;
            let (index, l) = named(f, i + 2 + n)?;
            let (data, l2) = named(f, i + 2 + n + l)?;
            let j = i + 2 + n + l + l2;
            let flags = b.get(j).copied().unwrap_or(0);
            fields(&mut ns().nodes, b, j + 1, (i + 2 + len).min(end), cur, (index, data), flags);
            2 + len
        }
        // BankField、Processor、PowerResource、ThermalZone (中は見ない)
        (0x5b, Some(0x87 | 0x83 | 0x84 | 0x85)) => 2 + pkglen(b, i + 2)?.0,
        // OperationRegion: 名前、空間、番地、長さ。メソッドの中のものは Arg や Local から今の番地を決める。表のものは、
        // 数でなければ使うときに (番地を読む Field がまだないこともある)
        (0x5b, Some(0x80)) => {
            let (_, _, _, nl) = namestr(b, i + 2)?;
            let space = b.get(i + 2 + nl).copied().unwrap_or(0xff);
            let at = i + 3 + nl;
            let (obj, l) = if f.depth > 0 {
                let (x, xl) = term(r, f, at)?;
                let (y, yl) = term(r, f, at + xl)?;
                (Obj::Region { space, base: int(&x)?, len: int(&y)? }, xl + yl)
            } else {
                let x = expr_len(&ns().nodes, cur, b, at)?;
                let y = expr_len(&ns().nodes, cur, b, at + x)?;
                let obj = match (data(b, at), data(b, at + x)) {
                    (Some((Obj::Int(base), _)), Some((Obj::Int(len), _))) => Obj::Region { space, base, len },
                    _ => Obj::RegionExpr { space, code: b.get(at..at + x + y)?, scope: cur },
                };
                (obj, x + y)
            };
            put(f, i + 2, obj)?;
            3 + nl + l
        }
        // DataTableRegion: 名前と、表の名前、OEM ID、OEM の表の ID (中は見ない)
        (0x5b, Some(0x88)) => {
            let mut j = i + 2 + namestr(b, i + 2)?.3;
            for _ in 0..3 {
                j += expr_len(&ns().nodes, cur, b, j)?;
            }
            j - i
        }
        // Scope や Device の中の CreateBitField などと CreateField: Buffer の名前、位置 (と CreateField の
        // ビットの数)、名前 (ACPICA は使うときに Buffer を引く: まだない名前はここに作っておく)
        (0x8a | 0x8b | 0x8c | 0x8d | 0x8f, _) | (0x5b, Some(0x13)) if f.depth == 0 => {
            let o = if b[i] == 0x5b { 2 } else { 1 };
            let (src, sl) = named(f, i + o)?;
            let (x, xl) = term(r, f, i + o + sl)?;
            let x = int(&x)? as usize;
            let mut j = i + o + sl + xl;
            let (bit, bits) = match field_of(b[i], x) {
                Some(v) => v,
                None => {
                    let (n, nl) = term(r, f, j)?;
                    j += nl;
                    (x, int(&n)? as usize)
                }
            };
            j + put(f, j, Obj::BufField { at: Loc::Node(src), bit, bits, raw: b[i] == 0x5b })? - i
        }
        // Name
        (0x08, _) => {
            let nl = namestr(b, i + 1)?.3;
            let (v, dl) = term(r, f, i + 1 + nl)?;
            put(f, i + 1, v)?;
            1 + nl + dl
        }
        // Mutex (名前と SyncFlags)、Event
        (0x5b, Some(0x01)) => 3 + put(f, i + 2, Obj::Other)?,
        (0x5b, Some(0x02)) => 2 + put(f, i + 2, Obj::Other)?,
        // Alias (もとの名前、新しい名前)
        (0x06, _) => {
            let (segs, abs, up, l) = namestr(b, i + 1)?;
            let (nsegs, nabs, nup, nl) = namestr(b, i + 1 + l)?;
            let ns = &mut ns().nodes;
            if let Some(to) = lookup(ns, cur, &segs, abs, up) {
                let p = resolve(ns, cur, nsegs, nabs, nup);
                let n = node_at(ns, &p);
                if n != to {
                    ns[n].alias = Some(to);
                }
            }
            1 + l + nl
        }
        // External
        (0x15, _) => 3 + namestr(b, i + 1)?.3,
        _ => return None,
    })
}

/// i の名前を f の Scope から探す (なければ作っておく): 番号と、名前の長さ
fn named(f: &Frame, i: usize) -> Option<(usize, usize)> {
    let (segs, abs, up, nl) = namestr(f.code, i)?;
    let ns = &mut ns().nodes;
    let n = match lookup(ns, f.scope, &segs, abs, up) {
        Some(n) => n,
        None => {
            let p = resolve(ns, f.scope, segs, abs, up);
            node_at(ns, &p)
        }
    };
    Some((n, nl))
}

/// i の名前を f の Scope に作って、中身を o に。名前の長さを返す
fn put(f: &Frame, i: usize, o: Obj) -> Option<usize> {
    let (segs, abs, up, nl) = namestr(f.code, i)?;
    let ns = &mut ns().nodes;
    let p = resolve(ns, f.scope, segs, abs, up);
    let n = node_at(ns, &p);
    ns[n].obj = Some(o);
    Some(nl)
}

/// 式の長さ (動かさずに): 数など、名前 (メソッドなら引数も)、算術と論理、Index、DerefOf、SizeOf
fn expr_len(ns: &[Node], cur: usize, b: &[u8], i: usize) -> Option<usize> {
    if let Some((_, l)) = data(b, i) {
        return Some(l);
    }
    let op = *b.get(i)?;
    let mut l = 1;
    match op {
        // Add、Subtract、Multiply、ShiftLeft、ShiftRight、And、Nand、Or、Nor、Xor、Mod、Index
        0x72 | 0x74 | 0x77 | 0x79 | 0x7a | 0x7b | 0x7c | 0x7d | 0x7e | 0x7f | 0x85 | 0x88 => {
            l += expr_len(ns, cur, b, i + l)?;
            l += expr_len(ns, cur, b, i + l)?;
            l += target_len(b, i + l)?;
        }
        // Not、ToInteger
        0x80 | 0x99 => {
            l += expr_len(ns, cur, b, i + l)?;
            l += target_len(b, i + l)?;
        }
        // DerefOf、LNot
        0x83 | 0x92 => l += expr_len(ns, cur, b, i + l)?,
        // LAnd、LOr、LEqual、LGreater、LLess
        0x90 | 0x91 | 0x93 | 0x94 | 0x95 => {
            l += expr_len(ns, cur, b, i + l)?;
            l += expr_len(ns, cur, b, i + l)?;
        }
        // SizeOf
        0x87 => l += target_len(b, i + l)?,
        c if is_name(c) => {
            let (segs, abs, up, nl) = namestr(b, i)?;
            l = nl;
            if let Some(Obj::Method { args, .. }) = lookup(ns, cur, &segs, abs, up).and_then(|n| ns[n].obj.as_ref()) {
                for _ in 0..*args {
                    l += expr_len(ns, cur, b, i + l)?;
                }
            }
        }
        _ => return None,
    }
    Some(l)
}

/// CreateBitField (0x8d)、CreateByteField (0x8c)、CreateWordField (0x8b)、CreateDWordField (0x8a)、
/// CreateQWordField (0x8f) の (はじめのビット, ビットの数)。x はビットかバイトの位置。CreateField (0x5b 0x13) は None
fn field_of(op: u8, x: usize) -> Option<(usize, usize)> {
    Some(match op {
        0x8d => (x, 1),
        0x8c => (x.saturating_mul(8), 8),
        0x8b => (x.saturating_mul(8), 16),
        0x8a => (x.saturating_mul(8), 32),
        0x8f => (x.saturating_mul(8), 64),
        _ => return None,
    })
}

/// DSDT と SSDT を読んで名前空間に (根と、ACPICA があらかじめ置く名前: Linux と同じ並び。_SB_ と _TZ_ は Device)
// ---- 名前 ----

/// 名前 n の下の seg (Linux の acpi_get_handle(n, "_HID"))
pub fn child(n: usize, seg: &[u8; 4]) -> Option<usize> {
    child_in(&ns().nodes, n, seg)
}

/// Package の中の名前 o の相手を、名前 scope から探す
pub fn target(scope: usize, o: &Obj) -> Option<usize> {
    match o {
        Obj::Named { segs, abs, up } => lookup(&ns().nodes, scope, segs, *abs, *up),
        Obj::Ref(n) => Some(*n),
        _ => None,
    }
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

/// 1 回の eval で Stall と Sleep が待つ時間の合計の上限
const WAIT_NS: u64 = 1_000_000_000;

struct Run {
    steps: u32,
    depth: u32,
    /// あと待ってよい時間 (Stall と Sleep)
    wait: u64,
}

fn run() -> Run {
    Run { steps: STEPS, depth: 0, wait: WAIT_NS }
}

/// 動いているメソッド
struct Frame {
    code: &'static [u8],
    /// 名前を探しはじめるところ (メソッドの名前)
    scope: usize,
    /// 呼び出しの深さ (Buffer Field の Loc::Local と Loc::Arg がどのメソッドのものか)
    depth: u32,
    /// Local0〜7 と Arg0〜6 (スタックに置かない)
    vars: Vec<Obj>,
}

/// カーネルのスタックがまだあるか (式やメソッドの入れ子の深い表で、あふれさせない)
fn room() -> bool {
    use crate::memlayout::{KSTACK_STRIDE, KSTACK_VA};
    let mark = 0u8;
    let sp = &raw const mark as usize;
    !crate::kstack::contains(sp, 1) || (sp - KSTACK_VA) % KSTACK_STRIDE > 5 << 10
}

/// Frame の vars の中の Arg0
const ARG0: usize = 8;

/// メソッドの外の式を動かすときのもの
fn frame(code: &'static [u8], scope: usize) -> Frame {
    Frame { code, scope, depth: 0, vars: vec![Obj::Int(0); ARG0 + 7] }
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
    let mut r = run();
    value(&mut r, n, args.to_vec())
}

/// 名前 n の下の seg の値 (Linux の acpi_evaluate_object(n, "_STA", ...))。ないか動かせなければ None
pub fn eval_child(n: usize, seg: &[u8; 4], args: &[Obj]) -> Option<Obj> {
    eval(child(n, seg)?, args)
}

fn value(r: &mut Run, n: usize, args: Vec<Obj>) -> Option<Obj> {
    match ns().nodes.get(n)?.obj.clone() {
        Some(Obj::Method { code, .. }) => call(r, n, code, args),
        Some(Obj::Field { .. }) => field_read(n),
        Some(Obj::BufField { at, bit, bits, raw }) => bf_read(None, at, (bit, bits, raw)),
        Some(o) => Some(o),
        None => Some(Obj::Ref(n)),
    }
}

fn call(r: &mut Run, n: usize, code: &'static [u8], args: Vec<Obj>) -> Option<Obj> {
    if n == ns().osi {
        let Some(Obj::Str(s)) = args.first() else { return None };
        return Some(truth(OSI.contains(&s.as_str())));
    }
    if r.depth >= DEPTH {
        return None;
    }
    r.depth += 1;
    let mut f = frame(code, n);
    f.depth = r.depth;
    for (v, a) in f.vars[ARG0..].iter_mut().zip(args) {
        *v = a;
    }
    let flow = exec(r, &mut f, 0, code.len());
    r.depth -= 1;
    match flow? {
        Flow::Ret(v) => Some(v),
        _ => Some(Obj::Int(0)),
    }
}

/// 数にする (ACPI の暗黙の変換: Buffer は先頭 (数の幅だけ) の little endian (空はしくじる)、文字は 16 進: ACPICA の
/// acpi_ex_convert_to_integer と acpi_ut_implicit_strtoul64)
fn int(o: &Obj) -> Option<u64> {
    match o {
        Obj::Int(v) => Some(*v),
        Obj::Buf(b) if b.is_empty() => None,
        Obj::Buf(b) => Some(b.iter().take(ns().width).rev().fold(0u64, |a, &x| a << 8 | x as u64)),
        Obj::Str(s) => {
            let s = s.trim_start();
            Some(digits(s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s), 16))
        }
        _ => None,
    }
}

/// s のはじめの radix 進の数 (数の幅を超えるところからは見ない)
fn digits(s: &str, radix: u32) -> u64 {
    let mut v = 0u64;
    for d in s.chars().map_while(|c| c.to_digit(radix)) {
        match v.checked_mul(radix as u64).and_then(|x| x.checked_add(d as u64)) {
            Some(x) if trunc(x) == x => v = x,
            _ => break,
        }
    }
    v
}

/// 論理の値 (Ones か Zero)
fn truth(b: bool) -> Obj {
    num(if b { u64::MAX } else { 0 })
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

/// Buffer にする (数はその幅のバイトの little endian、文字はバイトと終わりの 0)
fn to_buf(o: &Obj) -> Option<Vec<u8>> {
    match o {
        Obj::Int(v) => Some(v.to_le_bytes()[..ns().width].to_vec()),
        Obj::Buf(b) => Some(b.clone()),
        Obj::Str(s) => {
            let mut v = s.as_bytes().to_vec();
            v.push(0);
            Some(v)
        }
        _ => None,
    }
}

/// 文字にする (ACPICA の acpi_ex_convert_to_string): 数は 0 を詰めた 16 桁 (32 ビットなら 8 桁) の 16 進 (hex なら ToHexString の 0x を
/// つけて 0 を詰めないもの)、Buffer は 0xNN を空白で (hex なら , で) 並べたもの
fn to_str(o: &Obj, hex: bool) -> Option<String> {
    Some(match o {
        Obj::Str(s) => s.clone(),
        Obj::Int(v) if hex => alloc::format!("0x{:X}", trunc(*v)),
        Obj::Int(v) => alloc::format!("{:0w$X}", trunc(*v), w = 2 * ns().width),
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
    Some(digits(s, radix))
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
        Some(Obj::Region { .. } | Obj::RegionExpr { .. }) => 10,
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
        Loc::Local(d, k) => f.filter(|f| f.depth == d).map(|f| &mut f.vars[k as usize]),
        Loc::Arg(d, k) => f.filter(|f| f.depth == d).map(|f| &mut f.vars[ARG0 + k as usize]),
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

/// Buffer Field (はじめのビット、ビットの数、CreateField のものか) を読む: 数の幅までは数、それより長いものと CreateField の
/// ものは Buffer (ACPICA の acpi_ex_read_data_from_field)
fn bf_read(f: Option<&mut Frame>, at: Loc, (bit, bits, raw): (usize, usize, bool)) -> Option<Obj> {
    let Obj::Buf(b) = slot(f, at)? else { return None };
    if bit.saturating_add(bits) > b.len() * 8 {
        return None;
    }
    let get = |k: usize| (b[k / 8] >> (k % 8)) & 1;
    if bits <= 8 * ns().width && !raw {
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
    if bit.saturating_add(bits) > b.len() * 8 {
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
    while i < end {
        let (flow, next) = step(r, f, i, end)?;
        if !matches!(flow, Flow::Next) {
            return Some(flow);
        }
        i = next;
    }
    Some(Flow::Next)
}

/// 命令 i (TermList は end まで) を動かす: 流れと、次の命令のところ
fn step(r: &mut Run, f: &mut Frame, mut i: usize, end: usize) -> Option<(Flow, usize)> {
    let b = f.code;
    r.steps = r.steps.checked_sub(1)?;
    if !room() {
        return None;
    }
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
                return Some((flow, next));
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
                    ret => return Some((ret, wend)),
                }
            }
            i = wend;
        }
        (0xa4, _) => return Some((Flow::Ret(term(r, f, i + 1)?.0), i)),
        (0xa5, _) => return Some((Flow::Break, i)),
        (0x9f, _) => return Some((Flow::Continue, i)),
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
        // Stall (マイクロ秒)、Sleep (ミリ秒): どちらもその場で回って待つ (合計は WAIT_NS まで)
        (0x5b, Some(0x21 | 0x22)) => {
            let (v, l) = term(r, f, i + 2)?;
            let ns = int(&v)?.saturating_mul(if ext == Some(0x21) { 1_000 } else { 1_000_000 }).min(r.wait);
            r.wait -= ns;
            let t = crate::timer::uptime_ns();
            while crate::timer::uptime_ns() - t < ns {
                core::hint::spin_loop();
            }
            i += 2 + l;
        }
        // Release (Mutex)、Signal と Reset (Event)
        (0x5b, Some(0x27 | 0x24 | 0x26)) => i += 2 + namestr(b, i + 2)?.3,
        // CreateBitField、CreateByteField、CreateWordField、CreateDWordField、CreateQWordField (SourceBuff, Index,
        // Name) と CreateField (SourceBuff, BitIndex, NumBits, Name): Buffer は Local、Arg か名前のもの (_OSC の
        // Arg3 など)。はみ出すものは ACPICA と同じくしくじる (AE_AML_BUFFER_LIMIT)
        (0x8a | 0x8b | 0x8c | 0x8d | 0x8f, _) | (0x5b, Some(0x13)) if f.depth > 0 => {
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
            match slot(Some(&mut *f), at)? {
                Obj::Buf(v) if bits > 0 && bit.saturating_add(bits) <= v.len() * 8 => {}
                _ => return None,
            }
            i = j + put(f, j, Obj::BufField { at, bit, bits, raw: op == 0x5b })?;
        }
        // 名前を置くもの (メソッドの中のものはメソッドの下に)
        (0x06 | 0x08 | 0x10 | 0x14 | 0x15, _) | (0x8a..=0x8d | 0x8f, _) | (0x5b, Some(0x01 | 0x02 | 0x13 | 0x80..=0x88)) => i += declare(r, f, i, end)?,
        _ => i += term(r, f, i)?.1,
    }
    Some((Flow::Next, i))
}

/// TermArg (と、値を返す命令) を動かして、値と長さ
fn term(r: &mut Run, f: &mut Frame, i: usize) -> Option<(Obj, usize)> {
    if !room() {
        return None;
    }
    let b = f.code;
    let op = *b.get(i)?;
    Some(match op {
        0x00 | 0x01 | 0xff | 0x0a | 0x0b | 0x0c | 0x0d | 0x0e | 0x12 | 0x13 => data(b, i)?,
        // Buffer (BufferSize は TermArg)
        0x11 => {
            let (len, n) = pkglen(b, i + 1)?;
            let (sz, m) = term(r, f, i + 1 + n)?;
            let sz = Some(int(&sz)?).filter(|&n| n <= BUF_MAX)? as usize;
            let body = b.get(i + 1 + n + m..i + 1 + len)?;
            let mut v = body[..sz.min(body.len())].to_vec();
            v.resize(sz, 0);
            (Obj::Buf(v), 1 + len)
        }
        0x60..=0x67 => (f.vars[(op - 0x60) as usize].clone(), 1),
        0x68..=0x6e => (f.vars[ARG0 + (op - 0x68) as usize].clone(), 1),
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
                0x79 | 0x7a if y >= 8 * ns().width as u64 => 0,
                0x79 => x << y,
                0x7a => x >> y,
                0x7b => x & y,
                0x7c => !(x & y),
                0x7d => x | y,
                0x7e => !(x | y),
                0x7f => x ^ y,
                _ => x.checked_rem(y)?,
            };
            let tl = store(r, f, i + 1 + la + lc, num(v))?;
            (num(v), 1 + la + lc + tl)
        }
        // Divide (Dividend, Divisor, Remainder, Quotient)
        0x78 => {
            let (a, la) = term(r, f, i + 1)?;
            let (c, lc) = term(r, f, i + 1 + la)?;
            let (x, y) = (int(&a)?, int(&c)?);
            let (q, m) = (x.checked_div(y)?, x % y);
            let rl = store(r, f, i + 1 + la + lc, num(m))?;
            let ql = store(r, f, i + 1 + la + lc + rl, num(q))?;
            (num(q), 1 + la + lc + rl + ql)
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
                    let mut v = to_buf(&Obj::Int(*x))?;
                    v.extend(to_buf(&Obj::Int(int(y)?))?);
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
            let v = num(if op == 0x75 { x.wrapping_add(1) } else { x.wrapping_sub(1) });
            store(r, f, i + 1, v.clone())?;
            (v, 1 + l)
        }
        // Not、FindSetLeftBit、FindSetRightBit、ToInteger、ToBuffer (Operand, Target)
        0x80 | 0x81 | 0x82 | 0x99 | 0x96 => {
            let (a, la) = term(r, f, i + 1)?;
            let v = match op {
                0x80 => num(!int(&a)?),
                0x81 => Obj::Int(64 - int(&a)?.leading_zeros() as u64),
                0x82 => Obj::Int(int(&a).map(|x| if x == 0 { 0 } else { x.trailing_zeros() as u64 + 1 })?),
                0x99 => num(explicit_int(&a)?),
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
                Obj::Int(_) => ns().width,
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
            0x33 => (num(crate::timer::uptime_ns() / 100), 2),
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
                Some(Obj::BufField { at, bit, bits, raw }) => (bf_read(Some(&mut *f), at, (bit, bits, raw))?, nl),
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
            f.vars[(op - 0x60) as usize] = v;
            1
        }
        0x68..=0x6e => {
            f.vars[ARG0 + (op - 0x68) as usize] = v;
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
                    field_write(n, &v)?;
                }
                Some(Obj::BufField { at, bit, bits, .. }) => bf_write(Some(&mut *f), at, bit, bits, &v)?,
                Some(Obj::Method { .. } | Obj::Region { .. } | Obj::RegionExpr { .. }) | None => return None,
                Some(Obj::Int(_)) if !copy => ns().nodes[n].obj = Some(Obj::Int(trunc(int(&v)?))),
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

/// OperationRegion n の空間、番地、長さ (式なら、はじめて使うときに計算して覚える)
fn region(n: usize) -> Option<(u8, u64, u64)> {
    match ns().nodes.get(n)?.obj.clone()? {
        Obj::Region { space, base, len } => Some((space, base, len)),
        Obj::RegionExpr { space, code, scope } => {
            let mut r = run();
            let mut f = frame(code, scope);
            let (a, l) = term(&mut r, &mut f, 0)?;
            let (c, _) = term(&mut r, &mut f, l)?;
            let (base, len) = (int(&a)?, int(&c)?);
            ns().nodes[n].obj = Some(Obj::Region { space, base, len });
            Some((space, base, len))
        }
        _ => None,
    }
}

/// SystemMemory の仮想アドレス (Linux の acpi_os_map_memory)。RAM として写してあるところ (ACPI NVS など) はその写しで、ほかは
/// 装置として写す (写してあれば使いまわす)
fn mem_va(pa: u64, len: u32) -> Option<usize> {
    let (pa, len) = (pa as usize, len as usize);
    if crate::memlayout::is_mapped_ram(pa, len) { Some(crate::memlayout::p2v(pa)) } else { crate::memlayout::map_device(pa, len) }
}

/// Field の 1 回のアクセス (幅は wb バイト) の相手
struct Units {
    wb: u32,
    at: At,
}

enum At {
    /// SystemMemory の物理アドレス
    Mem(u64),
    /// SystemIO (x86_64 のポート)
    Port(u64),
    /// IndexField: 番号を書く Field と、中身の Field
    Index(usize, usize),
}

impl Units {
    /// end はその Field が使うおわり (バイト)。PCI_Config、EmbeddedControl などの空間はまだ (None)
    fn new(reg: usize, data: usize, wb: u32, end: u64) -> Option<Units> {
        if data != 0 {
            // 番号と中身の Field は、ふつうの Field だけ (IndexField の中の IndexField はない。自分をさす表で止まらないように)
            let plain = |n: usize| matches!(ns().nodes.get(n).and_then(|d| d.obj.as_ref()), Some(Obj::Field { data: 0, .. }));
            return (plain(reg) && plain(data)).then_some(Units { wb, at: At::Index(reg, data) });
        }
        let (space, base, len) = region(reg)?;
        if end > len {
            return None;
        }
        let at = match space {
            0 if base.checked_add(len).is_some() => At::Mem(base),
            1 if crate::arch::HAS_PORTS && wb <= 4 && base.checked_add(len)? <= 0x1_0000 => At::Port(base),
            _ => return None,
        };
        Some(Units { wb, at })
    }

    fn read(&self, off: u64) -> Option<u64> {
        Some(match self.at {
            At::Mem(base) => {
                let a = mem_va(base + off, self.wb)?;
                match self.wb {
                    2 => crate::mmio::r16(a) as u64,
                    4 => crate::mmio::r32(a) as u64,
                    8 => crate::mmio::r64(a),
                    _ => crate::mmio::r8(a) as u64,
                }
            }
            At::Port(base) => crate::arch::port_in((base + off) as u16, self.wb),
            At::Index(i, d) => {
                field(i, Some(off))?;
                field(d, None)?
            }
        })
    }

    fn write(&self, off: u64, x: u64) -> Option<()> {
        match self.at {
            At::Mem(base) => {
                let a = mem_va(base + off, self.wb)?;
                match self.wb {
                    2 => crate::mmio::w16(a, x as u16),
                    4 => crate::mmio::w32(a, x as u32),
                    8 => crate::mmio::w64(a, x),
                    _ => crate::mmio::w8(a, x as u8),
                }
            }
            At::Port(base) => crate::arch::port_out((base + off) as u16, self.wb, x),
            At::Index(i, d) => {
                field(i, Some(off))?;
                field(d, Some(x))?;
            }
        }
        Some(())
    }
}

/// Field n を読む: 数の幅までは数、それより長ければ Buffer
fn field_read(n: usize) -> Option<Obj> {
    let Some(&Obj::Field { bits, .. }) = ns().nodes.get(n)?.obj.as_ref() else { return None };
    if bits as usize <= 8 * ns().width {
        return field(n, None).map(Obj::Int);
    }
    let mut out = Vec::new();
    for at in (0..bits).step_by(64) {
        out.extend(field_part(n, at, (bits - at).min(64), None)?.to_le_bytes());
    }
    out.truncate(bits.div_ceil(8) as usize);
    Some(Obj::Buf(out))
}

/// Field n に書く: 長いものは Buffer のバイトを (足りないところは 0)
fn field_write(n: usize, v: &Obj) -> Option<()> {
    let Some(&Obj::Field { bits, .. }) = ns().nodes.get(n)?.obj.as_ref() else { return None };
    if bits <= 64 && matches!(v, Obj::Int(_)) {
        return field(n, Some(int(v)?)).map(|_| ());
    }
    let src = to_buf(v)?;
    for at in (0..bits).step_by(64) {
        let x = src.iter().skip(at as usize / 8).take(8).rev().fold(0u64, |a, &x| a << 8 | x as u64);
        field_part(n, at, (bits - at).min(64), Some(x))?;
    }
    Some(())
}

/// 64 ビットまでの Field n を読む (w が None) か書く
fn field(n: usize, w: Option<u64>) -> Option<u64> {
    let Some(&Obj::Field { bits, .. }) = ns().nodes.get(n)?.obj.as_ref() else { return None };
    field_part(n, 0, bits, w)
}

/// Field n の at ビットから bits ビット (64 まで) を読む (w が None) か書く
fn field_part(n: usize, at: u32, bits: u32, w: Option<u64>) -> Option<u64> {
    let Some(&Obj::Field { region, data, off, acc, rule, .. }) = ns().nodes.get(n)?.obj.as_ref() else { return None };
    let off = off.checked_add(at)?;
    if bits == 0 || bits > 64 {
        return None;
    }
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
    let units = Units::new(region, data, wb, (last as u64 + 1) * wb as u64)?;
    let rd = |u: u32| units.read(u as u64 * wb as u64);
    let umask = if ub == 64 { u64::MAX } else { (1u64 << ub) - 1 };
    match w {
        None => {
            let mut v: u128 = 0;
            for u in first..=last {
                v |= (rd(u)? as u128) << ((u - first) * ub);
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
                    _ => rd(u)? & !um,
                };
                units.write(u as u64 * wb as u64, ux | rest)?;
            }
            Some(0)
        }
    }
}
