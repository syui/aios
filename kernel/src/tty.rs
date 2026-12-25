// 端末 (tty) と行規律 (termios)。コンソールと疑似端末 (pty) で同じものを使う
//
// 疑似端末は /dev/ptmx を開くと 1 組でき、親 (master) の口がその fd、
// 子 (slave) の口が /dev/pts/N になる。親に書いたものは子の入力として
// 行規律を通り、子に書いたものは親から読める。部屋やコンテナの /dev/pts は、マウントごとに別の組 (devpts.rs)。
use crate::cell::Bkl;
use crate::proc;
use crate::signal::{self, SigInfo};
use crate::uart;
use alloc::collections::VecDeque;
use alloc::rc::{Rc, Weak};
use alloc::vec::Vec;
use core::cell::RefCell;

const EIO: i64 = 5;
const EINTR: i64 = 4;
const EAGAIN: i64 = 11;
const EPERM: i64 = 1;
const ENOTTY: i64 = 25;
const EFAULT: i64 = 14;

// c_iflag
const ISTRIP: u32 = 0o40;
const INLCR: u32 = 0o100;
const IGNCR: u32 = 0o200;
const ICRNL: u32 = 0o400;
const IUTF8: u32 = 0o40000;
// c_oflag
const OPOST: u32 = 0o1;
const ONLCR: u32 = 0o4;
const OCRNL: u32 = 0o10;
// c_cflag (B38400 | CS8 | CREAD | HUPCL)
const CFLAG: u32 = 0o17 | 0o60 | 0o200 | 0o2000;
// c_lflag
const ISIG: u32 = 0o1;
const ICANON: u32 = 0o2;
const ECHO: u32 = 0o10;
const ECHOE: u32 = 0o20;
const ECHOK: u32 = 0o40;
const ECHONL: u32 = 0o100;
const NOFLSH: u32 = 0o200;
const ECHOCTL: u32 = 0o1000;
const ECHOKE: u32 = 0o4000;
const IEXTEN: u32 = 0o100000;

// c_cc の添字
const VINTR: usize = 0;
const VQUIT: usize = 1;
const VERASE: usize = 2;
const VKILL: usize = 3;
const VEOF: usize = 4;
const VTIME: usize = 5;
const VMIN: usize = 6;
const VSUSP: usize = 10;
const VEOL: usize = 11;
const VWERASE: usize = 14;
const VLNEXT: usize = 15;
const VEOL2: usize = 16;
const NCCS: usize = 19;

const SIGHUP: i32 = 1;

/// 入力をためておける量
const INQ: usize = 4096;
/// 子が書いて親がまだ読んでいない量の上限
const OUTQ: usize = 64 * 1024;
/// 入力の列で「ここでファイルの終わり」(行頭の Ctrl-D) を表す印
const EOF_MARK: u16 = 0x100;

/// カーネルの struct termios (36 バイト) と、うしろに速さの 2 つがついた termios2 (44 バイト)
#[derive(Clone, Copy)]
pub struct Termios {
    pub iflag: u32,
    pub oflag: u32,
    pub cflag: u32,
    pub lflag: u32,
    pub line: u8,
    pub cc: [u8; NCCS],
    pub ispeed: u32,
    pub ospeed: u32,
}

/// c_cflag の速さ (CBAUD) が「c_ispeed と c_ospeed の数のまま」
const BOTHER: u32 = 0o10000;
const CBAUD: u32 = 0o10017;
/// c_cflag の入力の速さのところ (IBSHIFT)
const IBSHIFT: u32 = 16;
/// B0 から B4000000 までの速さ (Linux の baud_table)。B57600 からは BOTHER のビットに 1 から足していく
static BAUD: [u32; 31] = [
    0, 50, 75, 110, 134, 150, 200, 300, 600, 1200, 1800, 2400, 4800, 9600, 19200, 38400, 57600, 115200, 230400, 460800, 500000, 576000, 921600,
    1000000, 1152000, 1500000, 2000000, 2500000, 3000000, 3500000, 4000000,
];

/// c_cflag の速さ b を数に (BOTHER なら other)
fn baud(b: u32, other: u32) -> u32 {
    match b & CBAUD {
        BOTHER => other,
        b => BAUD[if b & BOTHER != 0 { (b & !BOTHER) + 15 } else { b } as usize],
    }
}

impl Termios {
    const DEFAULT: Termios = Termios {
        iflag: ICRNL | IUTF8,
        oflag: OPOST | ONLCR,
        cflag: CFLAG,
        lflag: ISIG | ICANON | ECHO | ECHOE | ECHOK | ECHOCTL | ECHOKE | IEXTEN,
        line: 0,
        // ^C ^\ DEL ^U ^D 0 1 0 ^Q ^S ^Z 0 ^R ^O ^W ^V 0 0 0
        cc: [3, 0x1c, 0x7f, 0x15, 4, 0, 1, 0, 0x11, 0x13, 0x1a, 0, 0x12, 0x0f, 0x17, 0x16, 0, 0, 0],
        ispeed: 38400,
        ospeed: 38400,
    };

    fn to_bytes(&self) -> [u8; 44] {
        let mut b = [0u8; 44];
        b[0..4].copy_from_slice(&self.iflag.to_le_bytes());
        b[4..8].copy_from_slice(&self.oflag.to_le_bytes());
        b[8..12].copy_from_slice(&self.cflag.to_le_bytes());
        b[12..16].copy_from_slice(&self.lflag.to_le_bytes());
        b[16] = self.line;
        b[17..36].copy_from_slice(&self.cc);
        b[36..40].copy_from_slice(&self.ispeed.to_le_bytes());
        b[40..44].copy_from_slice(&self.ospeed.to_le_bytes());
        b
    }

    /// 速さは c_cflag から決めて数にもする (Linux の set_termios): BOTHER でなければ b の数は見ない
    fn from_bytes(b: &[u8; 44]) -> Termios {
        let w = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        let mut cc = [0u8; NCCS];
        cc.copy_from_slice(&b[17..36]);
        let cflag = w(8);
        let ospeed = baud(cflag, w(40));
        let ispeed = if cflag >> IBSHIFT & CBAUD == 0 { ospeed } else { baud(cflag >> IBSHIFT, w(36)) };
        Termios { iflag: w(0), oflag: w(4), cflag, lflag: w(12), line: b[16], cc, ispeed, ospeed }
    }
}

/// 疑似端末の親子の状態
pub struct Pty {
    pub index: usize,
    /// 部屋やコンテナの組 (devpts のマウント) のもの。None は機械の /dev/pts
    group: Option<Rc<dyn Group>>,
    /// 親の口が開いているか
    pub master: bool,
    /// 開いている子の口の数
    pub slaves: usize,
    /// 開いていた子の口がみんな閉じた (Linux の TTY_OTHER_CLOSED)。親が読むと EIO、poll で POLLHUP。
    /// まだ一度も子を開いていないうちは立てない: シェルが /dev/pts/N を開くより先に端末が読みに来ても、
    /// 「シェルが終わった」にならない
    pub hung: bool,
    /// unlockpt するまでは子を開けない
    pub locked: bool,
    /// 子が書いて、親が読むもの
    out: VecDeque<u8>,
}

/// 機械の /dev/pts のほかの、端末の組 (devpts.rs が add_group でつなぐ)
pub trait Group {
    /// 組の端末をみな
    fn ttys(&self) -> Vec<TtyRef>;
    /// 親の口が閉じた
    fn remove(&self, index: usize);
    /// 端末の口の inode (fstat)
    fn inode(&self, index: usize, tty: &TtyRef, master: bool) -> crate::vfs::InodeRef;
}

static GROUPS: Bkl<Vec<Weak<dyn Group>>> = Bkl::new(Vec::new());

pub fn add_group(g: Weak<dyn Group>) {
    let v = GROUPS.get();
    v.retain(|w| w.strong_count() != 0);
    v.push(g);
}

pub enum Dev {
    Console,
    Pty(Pty),
}

pub struct Tty {
    pub t: Termios,
    /// 入出力が動くたびに増える (epoll の EPOLLET 用)
    pub generation: core::cell::Cell<u64>,
    /// 読める入力 (カノニカルでは確定した行)
    inq: VecDeque<u16>,
    /// inq の中の行の区切りの数
    lines: usize,
    /// 編集中の行
    edit: Vec<u8>,
    /// Ctrl-V の直後 (次の 1 文字をそのまま入れる)
    lnext: bool,
    /// 前にいるプロセスグループ
    pub pgrp: u32,
    /// この端末を制御端末にしているセッション (0 はなし)
    pub session: u32,
    winsize: [u8; 8],
    pub dev: Dev,
}

pub type TtyRef = Rc<RefCell<Tty>>;

impl Tty {
    fn new(dev: Dev) -> Tty {
        let mut winsize = [0u8; 8];
        winsize[0..2].copy_from_slice(&24u16.to_le_bytes());
        winsize[2..4].copy_from_slice(&80u16.to_le_bytes());
        Tty {
            t: Termios::DEFAULT,
            inq: VecDeque::new(),
            lines: 0,
            edit: Vec::new(),
            lnext: false,
            pgrp: 0,
            session: 0,
            winsize,
            dev,
            generation: core::cell::Cell::new(0),
        }
    }

    fn lflag(&self, f: u32) -> bool {
        self.t.lflag & f != 0
    }

    fn canon(&self) -> bool {
        self.lflag(ICANON)
    }

    fn pty(&mut self) -> Option<&mut Pty> {
        match &mut self.dev {
            Dev::Pty(p) => Some(p),
            Dev::Console => None,
        }
    }

    /// 親が閉じられた疑似端末
    fn hung_up(&self) -> bool {
        matches!(&self.dev, Dev::Pty(p) if !p.master)
    }

    /// 出力処理 (OPOST) をして、画面 (または親の口) へ
    fn emit(&mut self, src: &[u8]) {
        let post = self.t.oflag & OPOST != 0;
        let onlcr = post && self.t.oflag & ONLCR != 0;
        let ocrnl = post && self.t.oflag & OCRNL != 0;
        match &mut self.dev {
            Dev::Console => {
                // 輪にためて、送信の割り込みで出す (write が送り終わるのを待たない)
                let mut out = alloc::vec::Vec::with_capacity(src.len() * 2);
                for &c in src {
                    match c {
                        b'\n' if onlcr => out.extend_from_slice(b"\r\n"),
                        b'\r' if ocrnl => out.push(b'\n'),
                        _ => out.push(c),
                    }
                }
                uart::tx_push(&out);
            }
            Dev::Pty(p) => {
                for &c in src {
                    match c {
                        b'\n' if onlcr => p.out.extend([b'\r', b'\n']),
                        b'\r' if ocrnl => p.out.push_back(b'\n'),
                        _ => p.out.push_back(c),
                    }
                }
            }
        }
    }

    /// エコー: 疑似端末の親が読まないままいっぱいなら捨てる (Linux も、エコーの輪に入らない分は捨てる。親が書きつづけて読まないと、
    /// 入力は捨てていてもエコーだけがたまる)
    fn show(&mut self, src: &[u8]) {
        if !matches!(&self.dev, Dev::Pty(p) if p.out.len() >= OUTQ) {
            self.emit(src);
        }
    }

    /// 打った文字を見せる (制御文字は ^X の形で)
    fn echo(&mut self, c: u8) {
        if !self.lflag(ECHO) {
            if c == b'\n' && self.lflag(ECHONL) && self.canon() {
                self.show(b"\n");
            }
            return;
        }
        if self.lflag(ECHOCTL) && (c < 0x20 && c != b'\t' && c != b'\n' || c == 0x7f) {
            self.show(&[b'^', c ^ 0x40]);
        } else {
            self.show(&[c]);
        }
    }

    /// 画面上の幅 (^X で出した文字は 2)
    fn width(&self, c: u8) -> usize {
        if self.lflag(ECHOCTL) && (c < 0x20 && c != b'\t' || c == 0x7f) { 2 } else { 1 }
    }

    /// 編集中の行から 1 文字消す (UTF-8 の続きのバイトもまとめて)
    fn erase_one(&mut self) -> bool {
        let Some(mut c) = self.edit.pop() else { return false };
        while c & 0xc0 == 0x80 {
            match self.edit.pop() {
                Some(p) => c = p,
                None => break,
            }
        }
        if self.lflag(ECHO) && self.lflag(ECHOE) {
            for _ in 0..self.width(c) {
                self.show(b"\x08 \x08");
            }
        }
        true
    }

    fn flush_input(&mut self) {
        self.inq.clear();
        self.lines = 0;
        self.edit.clear();
    }

    /// 編集中の行を確定して読めるようにする
    fn commit(&mut self, end: Option<u16>) {
        self.inq.extend(self.edit.drain(..).map(u16::from));
        if let Some(e) = end {
            self.inq.push_back(e);
        }
        self.lines += 1;
    }

    fn is_eol(&self, c: u8) -> bool {
        c == b'\n' || (c != 0 && (c == self.t.cc[VEOL] || c == self.t.cc[VEOL2]))
    }

    /// 入力 1 文字。送るべきシグナルがあれば返す (Err は入力がいっぱいでたまらなかった)
    fn input(&mut self, mut c: u8) -> Result<Option<i32>, ()> {
        let cc = self.t.cc;
        if self.lnext {
            self.lnext = false;
            return self.put(c).map(|_| None);
        }
        if self.t.iflag & ISTRIP != 0 {
            c &= 0x7f;
        }
        if c == b'\r' {
            if self.t.iflag & IGNCR != 0 {
                return Ok(None);
            }
            if self.t.iflag & ICRNL != 0 {
                c = b'\n';
            }
        } else if c == b'\n' && self.t.iflag & INLCR != 0 {
            c = b'\r';
        }
        if self.lflag(ISIG) && c != 0 {
            let sig = if c == cc[VINTR] {
                Some(signal::SIGINT)
            } else if c == cc[VQUIT] {
                Some(signal::SIGQUIT)
            } else if c == cc[VSUSP] {
                Some(signal::SIGTSTP)
            } else {
                None
            };
            if let Some(sig) = sig {
                if !self.lflag(NOFLSH) {
                    self.flush_input();
                }
                self.echo(c);
                return Ok(Some(sig));
            }
        }
        if !self.canon() {
            return self.put(c).map(|_| None);
        }
        if self.lflag(IEXTEN) && c != 0 && c == cc[VLNEXT] {
            self.lnext = true;
            return Ok(None);
        }
        if c != 0 && (c == cc[VERASE] || c == 0x08) {
            self.erase_one();
        } else if c != 0 && c == cc[VKILL] {
            while self.erase_one() {}
            if self.lflag(ECHO) && !self.lflag(ECHOE) && self.lflag(ECHOK) {
                self.show(b"\n");
            }
        } else if self.lflag(IEXTEN) && c != 0 && c == cc[VWERASE] {
            while self.edit.last().is_some_and(|&b| b == b' ' || b == b'\t') {
                self.erase_one();
            }
            while self.edit.last().is_some_and(|&b| b != b' ' && b != b'\t') {
                self.erase_one();
            }
        } else if c != 0 && c == cc[VEOF] {
            self.commit(Some(EOF_MARK));
            self.wake();
        } else if self.is_eol(c) {
            self.edit.push(c);
            self.commit(None);
            self.echo(c);
            self.wake();
        } else {
            // 1 行にはいりきらない分は捨てる (最後の改行のぶんは空けておく)
            if self.inq.len() + self.edit.len() + 1 < INQ {
                self.edit.push(c);
                self.echo(c);
            }
        }
        Ok(None)
    }

    /// ノンカノニカル (と Ctrl-V) で 1 文字入れる
    fn put(&mut self, c: u8) -> Result<(), ()> {
        if self.canon() {
            if self.inq.len() + self.edit.len() + 1 < INQ {
                self.edit.push(c);
                self.echo(c);
            }
            return Ok(());
        }
        if self.inq.len() >= INQ {
            return Err(());
        }
        self.inq.push_back(c as u16);
        self.echo(c);
        self.wake();
        Ok(())
    }

    fn wake(&self) {
        self.generation.set(self.generation.get() + 1);
        proc::wakeup(self.chan(READ));
        proc::poll_wake(self.chan(0));
    }

    /// 入力がもう 1 文字入るか。カノニカルなら、読める行があるうちは、いっぱいになったら書く側を待たせる (改行がなく、読める
    /// ものもなければ、待たせると進まなくなるので、受け取って捨てる: Linux の n_tty_receive_buf_common の overflow)
    fn room(&self) -> bool {
        if self.canon() { self.inq.len() + self.edit.len() + 1 < INQ || self.lines == 0 } else { self.inq.len() < INQ }
    }

    fn chan(&self, what: usize) -> usize {
        self as *const Tty as usize + what
    }

    /// poll で待つときの印 (この端末で何か変わったら poll_wake する)
    pub fn poll_key(&self) -> usize {
        self.chan(0)
    }

    /// 読める (poll)
    fn readable(&self) -> bool {
        if self.hung_up() {
            return true;
        }
        if self.canon() { self.lines > 0 } else { self.inq.iter().any(|&c| c != EOF_MARK) }
    }

    /// ICANON を切り替えたときに行の数を数えなおす
    fn recount(&mut self) {
        if self.canon() {
            let eol = |c: u16| c == EOF_MARK || c < 0x100 && self.is_eol(c as u8);
            self.lines = self.inq.iter().filter(|&&c| eol(c)).count();
        } else {
            // 編集中だったものはそのまま読めるように
            let e: Vec<u8> = self.edit.drain(..).collect();
            self.inq.extend(e.into_iter().map(u16::from));
            self.lines = 0;
        }
    }
}

// sleep に使うチャンネル (Tty のアドレス + これ)
const READ: usize = 0; // 子 (とコンソール) が入力を待つ
const MREAD: usize = 1; // 親が出力を待つ
const SWRITE: usize = 2; // 子が親の読むのを待つ
const MWRITE: usize = 3; // 親が子の読むのを待つ

static CONSOLE: Bkl<Option<TtyRef>> = Bkl::new(None);
static PTYS: Bkl<Vec<Option<TtyRef>>> = Bkl::new(Vec::new());

pub fn console() -> TtyRef {
    CONSOLE
        .get()
        .get_or_insert_with(|| {
            let mut t = Tty::new(Dev::Console);
            // シリアルの口がなければ、見ているのは画面だけ: その大きさに (長い行を打つシェルが、折りかえすところを知る)
            if let Some((cols, rows)) = crate::fbcon::size().filter(|_| !crate::arch::serial::present()) {
                t.winsize[0..2].copy_from_slice(&rows.to_le_bytes());
                t.winsize[2..4].copy_from_slice(&cols.to_le_bytes());
            }
            Rc::new(RefCell::new(t))
        })
        .clone()
}

/// コンソールがふつうの (行ごとの) モードか。1 文字ずつ読むプログラム (シェルの行の編集など) なら false
pub fn console_canonical() -> bool {
    console().borrow().canon()
}

#[track_caller]
fn ptys() -> &'static mut Vec<Option<TtyRef>> {
    PTYS.get()
}

/// 使える端末ぜんぶ
pub fn all() -> Vec<TtyRef> {
    let mut v = alloc::vec![console()];
    v.extend(ptys().iter().flatten().cloned());
    for g in GROUPS.get().iter().filter_map(|w| w.upgrade()) {
        v.extend(g.ttys());
    }
    v
}

/// シグナルは借用を返してから送る
fn send(pgrp: u32, sig: i32) {
    if pgrp != 0 {
        signal::send_pgrp(pgrp, sig, SigInfo { code: signal::SI_KERNEL, ..SigInfo::ZERO });
    }
}

/// O_ASYNC の表の鍵 (fasync.rs): 子の口 (とコンソール) と親の口
pub fn fasync_key(tty: &TtyRef, master: bool) -> usize {
    Rc::as_ptr(tty) as *const u8 as usize + master as usize
}

/// 入力の知らせ (Linux の n_tty): カノニカルなら行が終わるたびに、でなければ読めるものがあれば POLL_IN
fn input_async(tty: &TtyRef, lines_before: usize) {
    let (canon, lines, any) = {
        let t = tty.borrow();
        (t.canon(), t.lines, !t.inq.is_empty())
    };
    let n = if canon { lines.saturating_sub(lines_before) } else { any as usize };
    for _ in 0..n {
        crate::fasync::kill(fasync_key(tty, false), signal::SIGIO, crate::fasync::POLL_IN);
    }
}

/// UART の受信割り込みから
pub fn console_input(c: u8) {
    let tty = console();
    let lines = tty.borrow().lines;
    let r = tty.borrow_mut().input(c);
    if let Ok(Some(sig)) = r {
        let pg = tty.borrow().pgrp;
        send(pg, sig);
    }
    input_async(&tty, lines);
}

/// コンソールにもう 1 文字入る場所があるか (UART の受信を止めるか: uart::intr)。止めているあいだ、文字は
/// QEMU (ハードウェアの FIFO) に残る。カノニカルで 1 行が入りきらないとき (改行がなく、読めるものもない) は、
/// 止めると進まなくなるので受け取る (入りきらない分は捨てる)
pub fn console_room() -> bool {
    console().borrow().room()
}

/// 子の口 (とコンソール) から読む
pub fn read(tty: &TtyRef, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
    let r = read_inner(tty, dst, nonblock);
    // コンソールなら、場所が空いたので止めていた受信を再開
    if Rc::ptr_eq(tty, &console()) {
        crate::uart::rx_resume();
    }
    r
}

fn read_inner(tty: &TtyRef, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
    if dst.is_empty() {
        return Ok(0);
    }
    let mut deadline = 0u64;
    loop {
        // 端末の前にいないグループ (うしろのジョブ) が読もうとしたら SIGTTIN で止める
        {
            let me = proc::current();
            let (session, pgrp) = {
                let t = tty.borrow();
                (t.session, t.pgrp)
            };
            if session == me.sid && pgrp != 0 && me.pgid != pgrp {
                // 孤児のグループは止めてもだれも続けさせられない (止まらないので、読みなおしつづけることになる)
                if signal::blocked_or_ignored(me, signal::SIGTTIN) || proc::pgrp_orphaned(me.pgid) {
                    return Err(-EIO);
                }
                let pg = me.pgid;
                send(pg, signal::SIGTTIN);
                return Err(-EINTR);
            }
        }
        {
            let mut t = tty.borrow_mut();
            if t.canon() {
                if t.lines > 0 {
                    let mut n = 0;
                    while n < dst.len() {
                        let Some(c) = t.inq.pop_front() else { break };
                        if c == EOF_MARK {
                            t.lines -= 1;
                            break;
                        }
                        let c = c as u8;
                        dst[n] = c;
                        n += 1;
                        if t.is_eol(c) {
                            t.lines -= 1;
                            break;
                        }
                    }
                    t.wake_writers();
                    return Ok(n);
                }
            } else {
                let vmin = t.t.cc[VMIN] as usize;
                let vtime = t.t.cc[VTIME] as u64;
                let have = t.inq.iter().filter(|&&c| c != EOF_MARK).count();
                let timed_out = deadline != 0 && crate::timer::ticks() >= deadline;
                if have > 0 && (have >= vmin.min(dst.len()) || timed_out) || vmin == 0 && (vtime == 0 || timed_out) {
                    let mut n = 0;
                    while n < dst.len() {
                        match t.inq.pop_front() {
                            Some(EOF_MARK) => continue,
                            Some(c) => {
                                dst[n] = c as u8;
                                n += 1;
                            }
                            None => break,
                        }
                    }
                    t.wake_writers();
                    return Ok(n);
                }
                // VTIME は 0.1 秒単位 (tick は 10ms)。VMIN > 0 なら 1 文字来てからの時間
                if vtime > 0 && deadline == 0 && (vmin == 0 || have > 0) {
                    deadline = crate::timer::ticks_after(vtime * 100_000_000);
                }
            }
            if t.hung_up() {
                return Ok(0);
            }
            if nonblock {
                return Err(-EAGAIN);
            }
        }
        let chan = tty.borrow().chan(READ);
        if deadline != 0 {
            proc::sleep_until(chan, deadline)?;
        } else {
            proc::sleep(chan)?;
        }
    }
}

impl Tty {
    /// 入力を読んだので、親の書き込みを待っているものを起こす
    fn wake_writers(&self) {
        if let Dev::Pty(_) = self.dev {
            proc::wakeup(self.chan(MWRITE));
            proc::poll_wake(self.chan(0));
        }
    }
}

/// 子の口 (とコンソール) へ書く
pub fn write(tty: &TtyRef, src: &[u8], nonblock: bool) -> Result<usize, i64> {
    let mut done = 0;
    loop {
        {
            let mut t = tty.borrow_mut();
            let room = match &t.dev {
                // 1 文字が \r\n の 2 つになることがあるので半分
                Dev::Console => uart::tx_room() / 2,
                Dev::Pty(p) if !p.master => return Err(-EIO),
                Dev::Pty(p) => OUTQ.saturating_sub(p.out.len()),
            };
            if room > 0 {
                let n = (src.len() - done).min(room);
                t.emit(&src[done..done + n]);
                done += n;
                if let Dev::Pty(_) = t.dev {
                    proc::wakeup(t.chan(MREAD));
                    proc::poll_wake(t.chan(0));
                    // O_ASYNC: 親の口に読めるものが来た (Linux の pty_write から親の n_tty)
                    drop(t);
                    crate::fasync::kill(fasync_key(tty, true), signal::SIGIO, crate::fasync::POLL_IN);
                    t = tty.borrow_mut();
                }
            }
            if done == src.len() {
                return Ok(done);
            }
            if nonblock {
                return if done > 0 { Ok(done) } else { Err(-EAGAIN) };
            }
        }
        let chan = match &tty.borrow().dev {
            Dev::Console => uart::tx_chan(),
            _ => tty.borrow().chan(SWRITE),
        };
        if let Err(e) = proc::sleep(chan) {
            return if done > 0 { Ok(done) } else { Err(e) };
        }
    }
}

/// 親の口から読む (子が書いたもの)
pub fn master_read(tty: &TtyRef, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
    loop {
        {
            let mut t = tty.borrow_mut();
            let chan = t.chan(SWRITE);
            let key = t.chan(0);
            let p = t.pty().unwrap();
            if !p.out.is_empty() {
                let n = dst.len().min(p.out.len());
                for (d, c) in dst.iter_mut().zip(p.out.drain(..n)) {
                    *d = c;
                }
                proc::wakeup(chan);
                proc::poll_wake(key);
                return Ok(n);
            }
            if p.hung {
                return Err(-EIO);
            }
            if nonblock {
                return Err(-EAGAIN);
            }
        }
        let chan = tty.borrow().chan(MREAD);
        proc::sleep(chan)?;
    }
}

/// 親の口へ書く (子への入力になる)
pub fn master_write(tty: &TtyRef, src: &[u8], nonblock: bool) -> Result<usize, i64> {
    let mut done = 0;
    loop {
        let (lines, echoed) = {
            let mut t = tty.borrow_mut();
            (t.lines, t.pty().map_or(0, |p| p.out.len()))
        };
        let start = done;
        while done < src.len() && tty.borrow().room() {
            let r = tty.borrow_mut().input(src[done]);
            match r {
                Ok(sig) => {
                    done += 1;
                    if let Some(sig) = sig {
                        let pg = tty.borrow().pgrp;
                        send(pg, sig);
                    }
                }
                Err(()) => break,
            }
        }
        {
            // 子のエコーが親の読むものに入ったかもしれない
            let t = tty.borrow();
            proc::wakeup(t.chan(MREAD));
            proc::poll_wake(t.chan(0));
        }
        // O_ASYNC: 子の入力 (行が終わったか、カノニカルでなければ読めるもの) と、親に返ったエコー
        if done > start {
            input_async(tty, lines);
            let more = tty.borrow_mut().pty().map_or(0, |p| p.out.len()) > echoed;
            if more {
                crate::fasync::kill(fasync_key(tty, true), signal::SIGIO, crate::fasync::POLL_IN);
            }
        }
        if done == src.len() {
            return Ok(done);
        }
        if nonblock {
            return if done > 0 { Ok(done) } else { Err(-EAGAIN) };
        }
        let chan = tty.borrow().chan(MWRITE);
        if let Err(e) = proc::sleep(chan) {
            return if done > 0 { Ok(done) } else { Err(e) };
        }
    }
}

/// poll: (読める, 書ける, 切れた)
pub fn readiness(tty: &TtyRef) -> (bool, bool, bool) {
    let t = tty.borrow();
    match &t.dev {
        Dev::Console => (t.readable(), true, false),
        Dev::Pty(p) => (t.readable(), !p.master || p.out.len() < OUTQ, !p.master),
    }
}

pub fn master_readiness(tty: &TtyRef) -> (bool, bool, bool) {
    let t = tty.borrow();
    let Dev::Pty(p) = &t.dev else { return (false, false, false) };
    (!p.out.is_empty() || p.hung, t.room(), p.hung && p.out.is_empty())
}

// ---- 疑似端末を作る・閉じる ----

/// 新しい端末 (親の口が開いたところ)
pub fn new_pty(index: usize, group: Option<Rc<dyn Group>>) -> TtyRef {
    let pty = Pty { index, group, master: true, slaves: 0, hung: false, locked: true, out: VecDeque::new() };
    Rc::new(RefCell::new(Tty::new(Dev::Pty(pty))))
}

/// 機械の /dev/pts (fs.rs が起動のときに作るもの)。パスで引くと、開いた人や閉じた人のマウントの表では、ほかのもののことがある:
/// 部屋の中で閉じると口が残り、別のディレクトリをかぶせれば、そこの数字の名前のファイルが消えた
static DIR: Bkl<Option<crate::vfs::InodeRef>> = Bkl::new(None);

pub fn set_dir(d: crate::vfs::InodeRef) {
    *DIR.get() = Some(d);
}

/// /dev/ptmx を開いた: 新しい端末を機械の /dev/pts に作る
pub fn open_ptmx() -> Result<TtyRef, i64> {
    let list = ptys();
    let index = match list.iter().position(|p| p.is_none()) {
        Some(i) => i,
        None => {
            if list.len() >= 256 {
                return Err(-28); // ENOSPC
            }
            list.push(None);
            list.len() - 1
        }
    };
    let tty = new_pty(index, None);
    list[index] = Some(tty.clone());
    // /dev/pts/N を作り、開いた人のものにする
    let c = proc::current_cred();
    if let Some(dir) = DIR.get() {
        if let Ok(node) = dir.create(&alloc::format!("{}", index), 0o620, crate::vfs::NewNode::Dev(136, index as u32)) {
            let _ = node.set_owner(Some(c.uid), Some(5)); // tty グループ
        }
    }
    Ok(tty)
}

/// 機械の /dev/pts/N を開いた
pub fn open_host_slave(index: usize) -> Result<TtyRef, i64> {
    let tty = ptys().get(index).cloned().flatten().ok_or(-EIO)?;
    open_slave(&tty)?;
    Ok(tty)
}

/// 子の口を開いた
pub fn open_slave(tty: &TtyRef) -> Result<(), i64> {
    let mut t = tty.borrow_mut();
    let p = t.pty().ok_or(-EIO)?;
    if p.locked || !p.master {
        return Err(-EIO);
    }
    p.slaves += 1;
    p.hung = false;
    Ok(())
}

/// 組の端末なら、その口の inode
pub fn group_inode(tty: &TtyRef, master: bool) -> Option<crate::vfs::InodeRef> {
    let (g, i) = match &tty.borrow().dev {
        Dev::Pty(p) => (p.group.clone()?, p.index),
        Dev::Console => return None,
    };
    Some(g.inode(i, tty, master))
}

/// /dev/tty から疑似端末の子を開いた: 開いている数に入れる (閉じるときに close_slave で減る)
pub fn ref_slave(tty: &TtyRef) {
    if let Some(p) = tty.borrow_mut().pty() {
        p.slaves += 1;
        p.hung = false;
    }
}

/// 子の口を閉じた (最後の OpenFile が消えた)
pub fn close_slave(tty: &TtyRef) {
    let mut t = tty.borrow_mut();
    let chan = t.chan(MREAD);
    let key = t.chan(0);
    if let Some(p) = t.pty() {
        p.slaves -= 1;
        p.hung = p.slaves == 0;
    }
    proc::wakeup(chan);
    proc::poll_wake(key);
}

/// 親の口を閉じた: 子の側はハングアップ
pub fn close_master(tty: &TtyRef) {
    let (index, group, pgrp, session) = {
        let mut t = tty.borrow_mut();
        let (pgrp, session) = (t.pgrp, t.session);
        t.session = 0;
        t.pgrp = 0;
        let p = t.pty().unwrap();
        p.master = false;
        let (index, group) = (p.index, p.group.clone());
        t.wake();
        proc::wakeup(t.chan(SWRITE));
        (index, group, pgrp, session)
    };
    if let Some(g) = group {
        g.remove(index);
    } else {
        if let Some(slot) = ptys().get_mut(index) {
            *slot = None;
        }
        if let Some(dir) = DIR.get() {
            let _ = dir.unlink(&alloc::format!("{}", index), false);
        }
    }
    if session != 0 {
        send(pgrp, SIGHUP);
        send(pgrp, signal::SIGCONT);
        if let Some(l) = proc::find_leader(session) {
            if l.pgid != pgrp {
                send(l.pgid, SIGHUP);
            }
        }
    }
}

// ---- 制御端末 ----

/// そのセッションがまだ生きているか
fn session_alive(sid: u32) -> bool {
    sid != 0 && proc::all_leader_procs().iter().any(|p| p.sid == sid)
}

/// 今のプロセスの制御端末
pub fn controlling() -> Option<TtyRef> {
    let sid = proc::current().sid;
    all().into_iter().find(|t| t.borrow().session == sid)
}

/// O_NOCTTY なしで端末を開いた: セッションリーダーで制御端末がなければそれにする
pub fn maybe_acquire(tty: &TtyRef) {
    let me = proc::current();
    if me.sid != me.tgid || controlling().is_some() {
        return;
    }
    let mut t = tty.borrow_mut();
    if t.hung_up() || session_alive(t.session) {
        return;
    }
    t.session = me.sid;
    t.pgrp = me.pgid;
}

// ---- ioctl ----

const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const TCSETSW: u64 = 0x5403;
const TCSETSF: u64 = 0x5404;
/// 速さを数で持つ termios2 のもの。glibc は 2.42 から、tcgetattr も isatty もこれだけ
const TCGETS2: u64 = 0x802c542a;
const TCSETS2: u64 = 0x402c542b;
const TCSETSW2: u64 = 0x402c542c;
const TCSETSF2: u64 = 0x402c542d;
const TCSBRK: u64 = 0x5409;
const TCXONC: u64 = 0x540a;
const TCFLSH: u64 = 0x540b;
const TIOCEXCL: u64 = 0x540c;
const TIOCNXCL: u64 = 0x540d;
const TIOCSCTTY: u64 = 0x540e;
const TIOCGPGRP: u64 = 0x540f;
const TIOCSPGRP: u64 = 0x5410;
const TIOCOUTQ: u64 = 0x5411;
const TIOCGWINSZ: u64 = 0x5413;
const TIOCSWINSZ: u64 = 0x5414;
const FIONREAD: u64 = 0x541b;
const TIOCNOTTY: u64 = 0x5422;
const TIOCGSID: u64 = 0x5429;
const TIOCGPTN: u64 = 0x80045430;
const TIOCSPTLCK: u64 = 0x40045431;
const TIOCSIG: u64 = 0x40045436;

use crate::proc::put_user as out;

fn inp<const N: usize>(va: usize) -> Result<[u8; N], i64> {
    let mut b = [0u8; N];
    proc::current().pt().copy_in(&mut b, va).ok_or(-EFAULT)?;
    Ok(b)
}

fn in_u32(va: usize) -> Result<u32, i64> {
    Ok(u32::from_le_bytes(inp::<4>(va)?))
}

/// 端末の設定を変えるもの (TCSETS*、TCFLSH、TCXONC、TCSBRK、TIOCSPGRP) を、端末の前にいないグループ (うしろの
/// ジョブ) がしようとしたら SIGTTOU で止める (Linux の tty_check_change)。SIGTTOU をブロックか無視していればよい。
/// 孤児のグループは EIO。
/// 止まって続けたら、ioctl はやりなおす (syscall.rs: ERESTARTSYS と同じ)。前は止めず、うしろの node が端末を cooked
/// にして、前のシェル (aish) には Enter が C-j に見えた
fn check_change(tty: &TtyRef) -> Result<(), i64> {
    let me = proc::current();
    let (session, pgrp) = {
        let t = tty.borrow();
        (t.session, t.pgrp)
    };
    if session == me.sid && pgrp != 0 && me.pgid != pgrp && !signal::blocked_or_ignored(me, signal::SIGTTOU) {
        if proc::pgrp_orphaned(me.pgid) {
            return Err(-EIO);
        }
        send(me.pgid, signal::SIGTTOU);
        return Err(-EINTR);
    }
    Ok(())
}

pub fn ioctl(tty: &TtyRef, master: bool, req: u64, arg: usize) -> Result<i64, i64> {
    // 親の口からでも、子の端末を変えるもの (Linux の real_tty) は同じ
    let sets = matches!(req, TCSETS | TCSETSW | TCSETSF | TCSETS2 | TCSETSW2 | TCSETSF2 | TIOCSPGRP);
    if sets || (!master && matches!(req, TCFLSH | TCXONC | TCSBRK)) {
        check_change(tty).map_err(|e| if e == -EIO && req == TIOCSPGRP { -ENOTTY } else { e })?;
    }
    // 呼んだ人の制御端末か (Linux の current->signal->tty)
    let mine = || {
        let sid = proc::current().sid;
        sid != 0 && tty.borrow().session == sid
    };
    match req {
        TCGETS => {
            let b = tty.borrow().t.to_bytes();
            out(arg, &b[..36])?;
        }
        TCGETS2 => {
            let b = tty.borrow().t.to_bytes();
            out(arg, &b)?;
        }
        TCSETS | TCSETSW | TCSETSF | TCSETS2 | TCSETSW2 | TCSETSF2 => {
            let b = if matches!(req, TCSETS | TCSETSW | TCSETSF) {
                // 速さの数はいまのまま
                let old = inp::<36>(arg)?;
                let mut b = tty.borrow().t.to_bytes();
                b[..36].copy_from_slice(&old);
                b
            } else {
                inp::<44>(arg)?
            };
            let t = Termios::from_bytes(&b);
            let mut tt = tty.borrow_mut();
            if matches!(req, TCSETSF | TCSETSF2) {
                tt.flush_input();
            }
            let was = tt.canon();
            tt.t = t;
            if was != tt.canon() {
                tt.recount();
            }
            tt.wake();
        }
        TCSBRK | TCXONC | TIOCEXCL | TIOCNXCL => {}
        TCFLSH => {
            let mut t = tty.borrow_mut();
            let (inq, outq) = match arg {
                0 => (true, false),
                1 => (false, true),
                2 => (true, true),
                _ => return Err(crate::why::inval()),
            };
            // 親から見ると入出力が逆
            let (inq, outq) = if master { (outq, inq) } else { (inq, outq) };
            if inq {
                t.flush_input();
                t.wake_writers();
            }
            if outq {
                let chan = t.chan(SWRITE);
                if let Some(p) = t.pty() {
                    p.out.clear();
                    proc::wakeup(chan);
                }
            }
        }
        TIOCSCTTY => {
            let me = proc::current();
            let current = controlling_of(me.sid);
            if current.as_ref().is_some_and(|c| Rc::ptr_eq(c, tty)) {
                return Ok(0);
            }
            if me.sid != me.tgid || current.is_some() {
                return Err(-EPERM);
            }
            let mut t = tty.borrow_mut();
            if session_alive(t.session) && !(arg == 1 && proc::current_cred().capable(crate::cred::CAP_SYS_ADMIN)) {
                return Err(-EPERM);
            }
            t.session = me.sid;
            t.pgrp = me.pgid;
        }
        TIOCNOTTY => {
            let me = proc::current();
            let (pgrp, leader) = {
                let mut t = tty.borrow_mut();
                if t.session != me.sid {
                    return Err(-ENOTTY);
                }
                let leader = me.sid == me.tgid;
                let pgrp = t.pgrp;
                if leader {
                    t.session = 0;
                    t.pgrp = 0;
                }
                (pgrp, leader)
            };
            if leader {
                send(pgrp, SIGHUP);
                send(pgrp, signal::SIGCONT);
            }
        }
        TIOCGPGRP => {
            if !master && !mine() {
                return Err(-ENOTTY);
            }
            let pg = tty.borrow().pgrp;
            // 番号は、いまのプロセスの PID の namespace のもの (Linux の pid_vnr と find_vpid)
            out(arg, &(crate::ns::local_or_0(pg) as i32).to_le_bytes())?;
        }
        TIOCSPGRP => {
            const ESRCH: i64 = 3;
            let pg = in_u32(arg)?;
            if (pg as i32) < 0 {
                return Err(crate::why::inval());
            }
            // 自分の制御端末で、自分のセッションのグループだけ (Linux の tiocspgrp)。でないと、^C や TIOCSIG の信号を、許しのない
            // 相手のグループへ送れてしまう
            if !mine() {
                return Err(-ENOTTY);
            }
            let pg = crate::ns::to_global(pg).filter(|&g| g != 0).ok_or(-ESRCH)?;
            let sid = proc::session_of_pgrp(pg).ok_or(-ESRCH)?;
            if sid != proc::current().sid {
                return Err(-EPERM);
            }
            tty.borrow_mut().pgrp = pg;
        }
        TIOCGSID => {
            if !master && !mine() {
                return Err(-ENOTTY);
            }
            let sid = tty.borrow().session;
            if sid == 0 {
                return Err(-ENOTTY);
            }
            out(arg, &(crate::ns::local_or_0(sid) as i32).to_le_bytes())?;
        }
        TIOCGWINSZ => {
            let ws = tty.borrow().winsize;
            out(arg, &ws)?;
        }
        TIOCSWINSZ => {
            let ws = inp::<8>(arg)?;
            let (changed, pg) = {
                let mut t = tty.borrow_mut();
                let changed = t.winsize != ws;
                t.winsize = ws;
                (changed, t.pgrp)
            };
            if changed {
                send(pg, signal::SIGWINCH);
            }
        }
        FIONREAD | TIOCOUTQ => {
            // 写すあいだは借りない (フォルトで眠ることがある)
            let (queued, pending) = {
                let mut t = tty.borrow_mut();
                (t.inq.iter().filter(|&&c| c != EOF_MARK).count(), t.pty().map_or(0, |p| p.out.len()))
            };
            // 親から見ると FIONREAD は子の出力、子から見ると入力
            let n = match (req == FIONREAD, master) {
                (true, false) | (false, true) => queued,
                _ => pending,
            };
            out(arg, &(n as i32).to_le_bytes())?;
        }
        TIOCGPTN if master => {
            let i = tty.borrow_mut().pty().unwrap().index as u32;
            out(arg, &i.to_le_bytes())?;
        }
        TIOCSPTLCK if master => {
            let v = in_u32(arg)?;
            tty.borrow_mut().pty().unwrap().locked = v != 0;
        }
        TIOCSIG if master => {
            let sig = arg as i32;
            // Linux の pty_signal
            if !matches!(sig, signal::SIGINT | signal::SIGQUIT | signal::SIGTSTP) {
                return Err(crate::why::inval());
            }
            let pg = tty.borrow().pgrp;
            send(pg, sig);
        }
        _ => return Err(-ENOTTY),
    }
    Ok(0)
}

/// セッションの制御端末の (番号, 前にいるグループ) (/proc/PID/stat 用)
pub fn of_session(sid: u32) -> Option<(u64, u32)> {
    let t = controlling_of(sid)?;
    let r = rdev(&t, false);
    let pg = t.borrow().pgrp;
    Some((r, pg))
}

fn controlling_of(sid: u32) -> Option<TtyRef> {
    // 0 はセッションでない (カーネルのスレッド。セッションを持たない端末の session も 0)
    if sid == 0 {
        return None;
    }
    all().into_iter().find(|t| t.borrow().session == sid)
}

/// 今のプロセスの制御端末の名前 (audit の記録の tty=: Linux の tty_name。なければ "(none)")
pub fn audit_name() -> alloc::string::String {
    match controlling().as_ref().map(|t| match &t.borrow().dev {
        Dev::Console => "ttyAMA0".into(),
        Dev::Pty(p) => alloc::format!("pts{}", p.index),
    }) {
        Some(n) => n,
        None => "(none)".into(),
    }
}

/// 開いた口の名前 (/proc/PID/fd/N)
pub fn name(tty: &TtyRef, master: bool) -> alloc::string::String {
    match &tty.borrow().dev {
        Dev::Console => "/dev/console".into(),
        Dev::Pty(_) if master => "/dev/ptmx".into(),
        Dev::Pty(p) => alloc::format!("/dev/pts/{}", p.index),
    }
}

/// 端末のデバイス番号 (stat 用)。疑似端末の子は Linux と同じく major 136
pub fn rdev(tty: &TtyRef, master: bool) -> u64 {
    match &tty.borrow().dev {
        Dev::Console => (5 << 8) | 1,
        Dev::Pty(_) if master => (5 << 8) | 2,
        Dev::Pty(p) => crate::vfs::encode_dev((136, p.index as u32)),
    }
}
