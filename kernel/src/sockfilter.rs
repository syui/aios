//! ソケットのフィルター (classic BPF。Linux の net/core/filter.c の sk_attach_filter、bpf_check_classic、
//! sk_filter_trim_cap と、classic のものを eBPF に直した bpf_convert_filter のふるまい)
//!
//! SO_ATTACH_FILTER でつけたプログラムを、受けるもの 1 つごとに動かす。答えが 0 なら捨て、ほかはその長さに切る
//! (受けたものより長ければそのまま)。パケットの読みは skb->data から (負の SKF_NET_OFF と SKF_LL_OFF は IP と
//! MAC の頭から)、外を読めば 0 を返して終わる。SKF_AD_* (protocol、pkttype、ifindex ...) は skb の値
//! 使うところ: AF_UNIX の dgram と seqpacket (unix_dgram_sendmsg: 受ける側のもの)、UDP (udp_queue_rcv_one_skb)、
//! netlink (netlink_unicast と do_one_broadcast)

use alloc::sync::Arc;
use alloc::vec::Vec;

const EFAULT: i64 = 14;

/// BPF_MAXINSNS
const MAX_INSNS: usize = 4096;
/// BPF_MEMWORDS
const MEMWORDS: u32 = 16;
/// SKF_AD_OFF (-0x1000)、SKF_NET_OFF (-0x100000)、SKF_LL_OFF (-0x200000)
const AD_OFF: u32 = 0xffff_f000;
const NET_OFF: i32 = -0x10_0000;
const LL_OFF: i32 = -0x20_0000;

// 命令の形 (linux/bpf_common.h と filter.h)
const LD: u16 = 0x00;
const LDX: u16 = 0x01;
const ST: u16 = 0x02;
const STX: u16 = 0x03;
const ALU: u16 = 0x04;
const JMP: u16 = 0x05;
const RET: u16 = 0x06;
const MISC: u16 = 0x07;
const W: u16 = 0x00;
const H: u16 = 0x08;
const B: u16 = 0x10;
const ABS: u16 = 0x20;
const IND: u16 = 0x40;
const MEM: u16 = 0x60;
const LEN: u16 = 0x80;
const MSH: u16 = 0xa0;
const X: u16 = 0x08;
const A: u16 = 0x10;
const JA: u16 = 0x00;
const DIV: u16 = 0x30;
const MOD: u16 = 0x90;
const LSH: u16 = 0x60;
const RSH: u16 = 0x70;
const NEG: u16 = 0x80;
const TAX: u16 = 0x00;
const TXA: u16 = 0x80;

/// sock_filter
#[derive(Clone, Copy)]
struct Insn {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

/// つけたプログラム (sk_filter: accept で作る子とは同じものを分けあう)
pub struct Prog {
    insns: Vec<Insn>,
}

/// 使える命令か (chk_code_allowed)
fn allowed(code: u16) -> bool {
    let alu = |op: u16| op <= 0xa0 && op & 0x0f == 0;
    match code & 0x07 {
        LD => matches!(code, 0x20 | 0x28 | 0x30 | 0x80 | 0x40 | 0x48 | 0x50 | 0x00 | 0x60),
        LDX => matches!(code, 0x81 | 0xb1 | 0x01 | 0x61),
        ST | STX => code & !0x07 == 0,
        ALU => code == ALU | NEG || (code & 0xf0 != NEG && alu(code & 0xf0) && code & !0xf8 == ALU),
        JMP => matches!(code, 0x05 | 0x15 | 0x1d | 0x25 | 0x2d | 0x35 | 0x3d | 0x45 | 0x4d),
        RET => code == RET || code == RET | A,
        _ => code == MISC | TAX || code == MISC | TXA,
    }
}

/// SKF_AD_* の読み (bpf_anc_helper: 知っているもの)
fn ancillary(k: u32) -> bool {
    k >= AD_OFF && (k - AD_OFF) < 64 && (k - AD_OFF).is_multiple_of(4)
}

/// プログラムを確かめる (bpf_check_classic と check_load_and_stores)。どれも EINVAL
fn check(p: &[Insn]) -> Result<(), i64> {
    let n = p.len();
    for (pc, f) in p.iter().enumerate() {
        if !allowed(f.code) {
            return Err(crate::why::inval());
        }
        let ok = match f.code {
            c if c == ALU | DIV || c == ALU | MOD => f.k != 0,
            c if c == ALU | LSH || c == ALU | RSH => f.k < 32,
            c if c == LD | MEM || c == LDX | MEM || c == ST || c == STX => f.k < MEMWORDS,
            c if c == JMP | JA => (f.k as usize) < n - pc - 1,
            c if c & 0x07 == JMP => pc + f.jt as usize + 1 < n && pc + f.jf as usize + 1 < n,
            c if c == LD | W | ABS || c == LD | H | ABS || c == LD | B | ABS => f.k < AD_OFF || ancillary(f.k),
            _ => true,
        };
        if !ok {
            return Err(crate::why::inval());
        }
    }
    if p[n - 1].code & 0x07 != RET {
        return Err(crate::why::inval());
    }
    // 書いていない M[] を読まない (跳び先へは、そこまでのどの道でも書いたものだけ)
    let mut masks = alloc::vec![0xffffu16; n];
    let mut valid: u16 = 0;
    for (pc, f) in p.iter().enumerate() {
        valid &= masks[pc];
        match f.code {
            c if c == ST || c == STX => valid |= 1 << f.k,
            c if c == LD | MEM || c == LDX | MEM => {
                if valid & (1 << f.k) == 0 {
                    return Err(crate::why::inval());
                }
            }
            c if c == JMP | JA => {
                masks[pc + 1 + f.k as usize] &= valid;
                valid = !0;
            }
            c if c & 0x07 == JMP => {
                masks[pc + 1 + f.jt as usize] &= valid;
                masks[pc + 1 + f.jf as usize] &= valid;
                valid = !0;
            }
            _ => {}
        }
    }
    Ok(())
}

/// struct sock_fprog (len u16、間 6 バイト、filter のアドレス) の大きさ
pub const FPROG: usize = 16;

/// sock_fprog の言う (命令のバイト数, アドレス)。0 か 4096 より多ければ None
fn place(fprog: &[u8]) -> Option<(usize, usize)> {
    let len = u16::from_le_bytes([fprog[0], fprog[1]]) as usize;
    let ptr = u64::from_le_bytes(fprog[8..16].try_into().unwrap()) as usize;
    (ptr != 0 && (1..=MAX_INSNS).contains(&len)).then_some((len * 8, ptr))
}

/// setsockopt の写した中身 b (言われた長さは len) がフィルターのもの (SO_ATTACH_FILTER、SO_ATTACH_REUSEPORT_CBPF) なら、うしろに
/// 命令も写しておく (load が読む)。ユーザーのメモリを写すと眠ることがあるので、ソケットを借りる前に。大きさのちがうものは
/// FPROG より短くする (つけるところが EINVAL に)
pub fn fetch(level: u64, opt: u64, b: &mut Vec<u8>, len: usize) {
    if level != 1 || !matches!(opt, 26 | 51) {
        return;
    }
    if len != FPROG {
        b.truncate(FPROG - 1);
    } else if let Some((n, ptr)) = place(b) {
        b.resize(FPROG + n, 0);
        if crate::proc::current().pt().copy_in(&mut b[FPROG..], ptr).is_none() {
            b.truncate(FPROG);
        }
    }
}

/// SO_ATTACH_FILTER の sock_fprog (とうしろの命令: fetch) から読む (__get_filter: 0 か 4096 より多ければ EINVAL、
/// 読めなければ EFAULT、確かめて EINVAL)
pub fn load(fprog: &[u8]) -> Result<Arc<Prog>, i64> {
    let (n, _) = place(fprog).ok_or_else(crate::why::inval)?;
    let raw = fprog.get(FPROG..FPROG + n).ok_or(-EFAULT)?;
    let insns: Vec<Insn> = raw
        .chunks(8)
        .map(|c| Insn {
            code: u16::from_le_bytes([c[0], c[1]]),
            jt: c[2],
            jf: c[3],
            k: u32::from_le_bytes([c[4], c[5], c[6], c[7]]),
        })
        .collect();
    check(&insns)?;
    Ok(Arc::new(Prog { insns }))
}

impl Prog {
    /// つけたときのままの命令 (SO_GET_FILTER で写すもの)
    pub fn orig_insns(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.insns.len() * 8);
        for i in &self.insns {
            v.extend_from_slice(&i.code.to_le_bytes());
            v.push(i.jt);
            v.push(i.jf);
            v.extend_from_slice(&i.k.to_le_bytes());
        }
        v
    }

    /// 受けたものに動かす。答えは残す長さ (0 なら捨てる)
    pub fn run(&self, s: &Skb) -> u32 {
        run(&self.insns, s)
    }
}

/// 受けたもの (sk_buff のうちフィルターが読むところ)。buf は頭 (MAC か IP の頭、なければ中身) から終わりまで
pub struct Skb<'a> {
    pub buf: &'a [u8],
    /// skb->data (buf の中の位置)。len は ここから終わりまで
    pub data: usize,
    /// IP の頭 (skb_network_header)、MAC の頭 (なければ None: SKF_LL_OFF は読めない)
    pub net: usize,
    pub mac: Option<usize>,
    /// skb->protocol (ETH_P_IP など)、pkt_type、mark、queue_mapping、hash
    pub protocol: u16,
    pub pkttype: u8,
    pub mark: u32,
    pub queue: u16,
    pub hash: u32,
    /// skb->dev の ifindex と type (ARPHRD_*)。dev がなければ None (SKF_AD_IFINDEX と HATYPE はそこで A を返して終わる)
    pub dev: Option<(i32, u16)>,
}

impl<'a> Skb<'a> {
    /// IP の頭のない中身だけのもの (AF_UNIX と netlink: skb->data が head で、network_header もそこ)
    pub fn plain(data: &'a [u8]) -> Self {
        Skb {
            buf: data,
            data: 0,
            net: 0,
            mac: None,
            protocol: 0,
            pkttype: 0,
            mark: 0,
            queue: 0,
            hash: 0,
            dev: None,
        }
    }

    fn len(&self) -> u32 {
        (self.buf.len() - self.data) as u32
    }

    /// k (data からの、負なら SKF_NET_OFF か SKF_LL_OFF からの位置) から size バイト (bpf_skb_load_helper_*)
    fn load(&self, k: i32, size: usize) -> Option<u32> {
        let at = if k >= 0 {
            self.data as i64 + k as i64
        } else if k >= NET_OFF {
            self.net as i64 + (k - NET_OFF) as i64
        } else if k >= LL_OFF {
            self.mac? as i64 + (k - LL_OFF) as i64
        } else {
            return None;
        };
        let at = usize::try_from(at).ok()?;
        let b = self.buf.get(at..at.checked_add(size)?)?;
        Some(b.iter().fold(0u32, |v, &x| (v << 8) | x as u32))
    }

    /// SKF_AD_PAY_OFFSET (skb_get_poff: IP の次の頭のあと。わからなければ 0、UDP なら頭の 8 バイトのあと)
    fn pay_offset(&self) -> u32 {
        let ip = &self.buf[self.net.min(self.buf.len())..];
        let (thoff, proto) = match self.protocol {
            0x0800 if ip.len() >= 20 && ip[0] >> 4 == 4 => {
                let ihl = ((ip[0] & 0x0f) as usize) * 4;
                // 2 つめからのかけら: 頭の次のところまで
                if u16::from_be_bytes([ip[6], ip[7]]) & 0x1fff != 0 {
                    return (self.net + ihl - self.data) as u32;
                }
                (ihl, ip[9])
            }
            0x86dd if ip.len() >= 40 && ip[0] >> 4 == 6 => (40, ip[6]),
            _ => return 0,
        };
        let th = self.net + thoff;
        let base = (th as i64 - self.data as i64) as u32;
        let more = match proto {
            6 => self.buf.get(th + 12).map_or(0, |d| ((d >> 4) as u32 * 4).max(20)),
            17 | 136 | 1 | 58 | 2 => 8,
            33 => 12,
            132 => 12,
            _ => 0,
        };
        base.wrapping_add(more)
    }

    /// SKF_AD_NLATTR と NLATTR_NEST (nla_find: data の a から、型 x の netlink の属性の位置。なければ 0)
    fn nlattr(&self, a: u32, x: u32, nest: bool) -> u32 {
        let d = &self.buf[self.data..];
        let len = d.len();
        if len < 4 || a as usize > len - 4 {
            return 0;
        }
        let a = a as usize;
        let (mut at, end) = if nest {
            let l = u16::from_le_bytes([d[a], d[a + 1]]) as usize;
            if l < 4 || l > len - a {
                return 0;
            }
            (a + 4, a + l)
        } else {
            (a, len)
        };
        while at + 4 <= end {
            let l = u16::from_le_bytes([d[at], d[at + 1]]) as usize;
            if l < 4 || l > end - at {
                break;
            }
            if (u16::from_le_bytes([d[at + 2], d[at + 3]]) & 0x3fff) as u32 == x {
                return at as u32;
            }
            at += (l + 3) & !3;
        }
        0
    }
}

/// 動かす (bpf_convert_filter で直したもののふるまい: 32 ビットの演算、X が 0 の割り算と外の読みは 0 を返す)
fn run(p: &[Insn], s: &Skb) -> u32 {
    let (mut a, mut x): (u32, u32) = (0, 0);
    let mut m = [0u32; MEMWORDS as usize];
    let mut pc = 0usize;
    while pc < p.len() {
        let f = p[pc];
        pc += 1;
        let size = match f.code & 0x18 {
            W => 4,
            H => 2,
            _ => 1,
        };
        match f.code & 0x07 {
            LD => match f.code & 0xe0 {
                ABS if f.k >= AD_OFF => match f.k - AD_OFF {
                    0 => a = s.protocol as u32,
                    4 => a = s.pkttype as u32 & 7,
                    8 | 28 => match s.dev {
                        Some((i, t)) => a = if f.k - AD_OFF == 8 { i as u32 } else { t as u32 },
                        None => return a,
                    },
                    12 | 16 => a = s.nlattr(a, x, f.k - AD_OFF == 16),
                    20 => a = s.mark,
                    24 => a = s.queue as u32,
                    32 => a = s.hash,
                    36 => a = crate::smp::id() as u32,
                    40 => a ^= x,
                    44 | 48 | 60 => a = 0,
                    52 => a = s.pay_offset(),
                    _ => a = crate::rand::u32(),
                },
                ABS | IND => {
                    let k = if f.code & 0xe0 == IND { x.wrapping_add(f.k) } else { f.k } as i32;
                    match s.load(k, size) {
                        Some(v) => a = v,
                        None => return 0,
                    }
                }
                LEN => a = s.len(),
                MEM => a = m[f.k as usize],
                _ => a = f.k,
            },
            LDX => match f.code & 0xe0 {
                MSH => match s.load(f.k as i32, 1) {
                    Some(v) => x = (v & 0xf) << 2,
                    None => return 0,
                },
                LEN => x = s.len(),
                MEM => x = m[f.k as usize],
                _ => x = f.k,
            },
            ST => m[f.k as usize] = a,
            STX => m[f.k as usize] = x,
            ALU => {
                let v = if f.code & X != 0 { x } else { f.k };
                a = match f.code & 0xf0 {
                    0x00 => a.wrapping_add(v),
                    0x10 => a.wrapping_sub(v),
                    0x20 => a.wrapping_mul(v),
                    0x30 | 0x90 if v == 0 => return 0,
                    0x30 => a / v,
                    0x90 => a % v,
                    0x40 => a | v,
                    0x50 => a & v,
                    0x60 => a.wrapping_shl(v),
                    0x70 => a.wrapping_shr(v),
                    0x80 => a.wrapping_neg(),
                    _ => a ^ v,
                }
            }
            JMP => {
                let v = if f.code & X != 0 { x } else { f.k };
                let t = match f.code & 0xf0 {
                    JA => {
                        pc += f.k as usize;
                        continue;
                    }
                    0x10 => a == v,
                    0x20 => a > v,
                    0x30 => a >= v,
                    _ => a & v != 0,
                };
                pc += if t { f.jt } else { f.jf } as usize;
            }
            RET => return if f.code & A != 0 { a } else { f.k },
            _ => {
                if f.code & TXA != 0 {
                    a = x;
                } else {
                    x = a;
                }
            }
        }
    }
    0
}

/// sk_filter_trim_cap: 捨てるなら None、ほかは残す長さ (cap より短くは切らない。もとより長ければもとのまま)
pub fn trim(p: &Prog, s: &Skb, cap: usize) -> Option<usize> {
    let len = s.buf.len() - s.data;
    match p.run(s) {
        0 => None,
        n => Some(len.min((n as usize).max(cap))),
    }
}
