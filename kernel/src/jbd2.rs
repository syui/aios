// ext4 のジャーナル (jbd2)。extfs の子モジュール
//
// flush のたびに、書きかえたメタデータのブロックを 1 つのトランザクションとして
// ジャーナルに書き (記述ブロック + ブロックの写し + コミットブロック)、それから
// 本当の場所へ書き、ジャーナルの頭を次へ進める (data=ordered: ファイルの中身は先に直接書く)。
// マウントのときに書きかけのトランザクションが残っていれば、それを再生する。
//
// Linux と同じく、書いているあいだはずっと ext4 のスーパーブロックに回復の印 (needs_recovery) を立てておき、きれいに
// 止めるとき (読むだけにする、電源を切る: journal_settle) に、ジャーナルを空にしてから消す。ジャーナルのスーパーブロックは、
// 次のトランザクションを書くところと番号を先に指しておくので (そこにまだなければ、再生するものがないだけ)、コミットのたびに
// 書かなくてよい。前はコミットのたびに印を立てて消していて、印といっしょに、まだコミットしていない空きの数と orphan の頭が
// 先に行き、ディスクのキャッシュが順を入れかえると、ジャーナルに中身があるのに印がなかった (test/everycut.py)
//
// ジャーナルの中はビッグエンディアン。metadata_csum のファイルシステムでは Linux と同じく
// CSUM_V3 (crc32c) を使う。
use super::{crc32c, ExtFs, INCOMPAT_RECOVER};
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

const MAGIC: u32 = 0xc03b_3998;
const DESCRIPTOR: u32 = 1;
const COMMIT: u32 = 2;
const SB_V2: u32 = 4;
const REVOKE: u32 = 5;

const INCOMPAT_REVOKE: u32 = 0x1;
const INCOMPAT_64BIT: u32 = 0x2;
const INCOMPAT_CSUM_V3: u32 = 0x10;
const KNOWN_INCOMPAT: u32 = INCOMPAT_REVOKE | INCOMPAT_64BIT | INCOMPAT_CSUM_V3;
const CRC32C_CHKSUM: u8 = 4;
/// いちばん短いもの (Linux の JBD2_MIN_JOURNAL_BLOCKS) と、いちばん長いもの (e2fsprogs の mke2fs が作るところまで)
const MIN_BLOCKS: u64 = 1024;
const MAX_BLOCKS: u32 = 10_240_000;

const FLAG_ESCAPE: u32 = 1;
const FLAG_SAME_UUID: u32 = 2;
const FLAG_LAST_TAG: u32 = 8;

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}

fn put_be32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_be_bytes());
}

impl Journal {
    /// ジャーナルのブロックの数 (Linux の j_total_len。statfs の「使えない」ぶん)
    pub fn total(&self) -> u64 {
        self.maxlen as u64
    }
}

pub struct Journal {
    /// ジャーナルの i 番目のブロックがディスクのどこか
    blocks: Vec<u64>,
    first: u32,
    maxlen: u32,
    /// 次のトランザクションの番号
    seq: u32,
    /// 次のトランザクションを書くところ。first から maxlen の前までを輪のように使う
    head: u32,
    /// ディスクにあるかもしれないジャーナルのスーパーブロックが、指しているかもしれない、いちばん前のところから head までの
    /// 長さ。そこには上書きしない (前のものが再生されるかもしれない)。スーパーブロックを書いて (moved)、FLUSH がすめば 0
    live: u32,
    /// head を指すスーパーブロックを書いた (FLUSH はまだ)
    moved: bool,
    /// 回復の印を立ててある
    marked: bool,
    /// コミットがとちゅうでしくじった: 前の試しののこりが head にある
    torn: bool,
    uuid: [u8; 16],
    v3: bool,
    bit64: bool,
    seed: u32,
    /// ジャーナルのスーパーブロックの入ったブロック (先頭 1024 バイトがそれ)
    sb: Vec<u8>,
}

impl Journal {
    /// 次のトランザクションの番号 (/proc/ai/fs)
    pub fn seq(&self) -> u32 {
        self.seq
    }

    /// 回復の印を立ててある (きれいに止めていない)
    pub(super) fn marked(&self) -> bool {
        self.marked
    }

    /// 1 つのトランザクションに使えるブロックの数
    // [lockless]
    pub fn capacity(&self) -> usize {
        (self.maxlen - self.first) as usize
    }

    fn tag_bytes(&self) -> usize {
        if self.v3 { 16 } else if self.bit64 { 12 } else { 8 }
    }

    fn header(&self, b: &mut [u8], kind: u32, seq: u32) {
        put_be32(b, 0, MAGIC);
        put_be32(b, 4, kind);
        put_be32(b, 8, seq);
    }
}

/// ディスクへ書く。sleep なら眠って待つ (眠って書く書き出し: extfs の flush_sleeping。buf はそのあいだ呼ぶ側のもの)
pub(super) fn bwrite(p: &crate::block::Part, sector: u64, buf: &[u8], sleep: bool) -> Result<(), i64> {
    if sleep { crate::block::write_wait(p, sector, buf) } else { crate::block::write(p, sector, buf) }
}

impl Journal {
    /// meta こ のブロックが 1 つのトランザクションに入るか (記述ブロックとコミットブロックもこみで)
    pub(super) fn fits(&self, meta: usize, bsize: usize) -> bool {
        let tail = if self.v3 { 4 } else { 0 };
        let per_desc = (bsize - 12 - tail - 16) / self.tag_bytes();
        self.first as usize + meta.div_ceil(per_desc) + meta + 1 <= self.maxlen as usize
    }

    /// 輪の中で、lb の i 先
    fn at(&self, lb: u32, i: usize) -> u32 {
        self.first + ((lb - self.first) as usize + i).rem_euclid(self.capacity()) as u32
    }

    /// FLUSH がすんだ: 書いておいたスーパーブロックはディスクに
    fn flushed(&mut self) {
        if core::mem::take(&mut self.moved) {
            self.live = 0;
        }
    }
}

impl ExtFs {
    fn jwrite(&self, j: &Journal, lb: u32, data: &[u8], sleep: bool) -> Result<(), i64> {
        let spb = (self.bsize / crate::block::SECTOR) as u64;
        bwrite(&self.part, j.blocks[lb as usize] * spb, data, sleep)
    }

    /// lb から (輪のように) 続くブロックを書く。ディスクの上で続いているところは 1 回の要求にまとめる
    fn jwrite_blocks(&self, j: &Journal, lb: u32, blocks: &[Vec<u8>], sleep: bool) -> Result<(), i64> {
        let spb = (self.bsize / crate::block::SECTOR) as u64;
        let mut i = 0;
        while i < blocks.len() {
            let start = j.blocks[j.at(lb, i) as usize];
            let mut k = i + 1;
            while k < blocks.len() && j.blocks[j.at(lb, k) as usize] == start + (k - i) as u64 && k - i < 64 {
                k += 1;
            }
            let buf: Vec<u8> = blocks[i..k].concat();
            bwrite(&self.part, start * spb, &buf, sleep)?;
            i = k;
        }
        Ok(())
    }

    fn jread(&self, j: &Journal, lb: u32) -> Result<Vec<u8>, i64> {
        let spb = (self.bsize / crate::block::SECTOR) as u64;
        // こわれたジャーナルの、外を指す番号
        let at = *j.blocks.get(lb as usize).ok_or(-super::EIO)?;
        let mut b = vec![0u8; self.bsize];
        self.mount_read(at * spb, &mut b)?;
        Ok(b)
    }

    /// マウントのとちゅうで、眠って待ってよいか: ルートでないものは、だれかのシステムコールの中 (ほかの人は、そのあいだ
    /// 動ける: 遅い USB のディスクの、長い再生)。ルートのものは起動のとちゅうで、まだ眠れない
    fn may_nap(&self) -> bool {
        !self.name.is_empty()
    }

    /// 区画のセクタ at から buf に (マウントのとき)
    fn mount_read(&self, at: u64, buf: &mut [u8]) -> Result<(), i64> {
        if self.may_nap() { crate::block::read_wait(&self.part, at, buf) } else { crate::block::read(&self.part, at, buf) }
    }

    /// ジャーナルのスーパーブロックを (チェックサムを直して) 書く
    fn write_jsb(&self, j: &mut Journal, sleep: bool) -> Result<(), i64> {
        if j.v3 {
            put_be32(&mut j.sb, 0xfc, 0);
            let c = crc32c(!0, &j.sb[..1024]);
            put_be32(&mut j.sb, 0xfc, c);
        }
        let data = j.sb.clone();
        self.jwrite(j, 0, &data, sleep)
    }

    /// マウントのとき: ジャーナルを開き、残っていれば再生する。
    /// 使えないジャーナル (知らない機能など) なら None (書くときはジャーナルなし)
    pub(super) fn journal_open(&self) -> Result<Option<Journal>, &'static str> {
        let (has, inum) = {
            let sb = self.sb.borrow();
            (super::u32_at(&sb, 92) & super::COMPAT_HAS_JOURNAL != 0, super::u32_at(&sb, 0xe0))
        };
        if !has || inum == 0 {
            return Ok(None);
        }
        let mut raw = self.read_inode(inum).map_err(|_| "journal inode")?;
        if raw.links() == 0 || raw.mode() & super::S_IFMT != super::S_IFREG {
            return Err("invalid journal inode");
        }
        let total = raw.size() / self.bsize as u64;
        let mut place = |lb: u32| match self.map(inum, &mut raw, lb as u64, false) {
            Ok(0) => Err("journal has holes"),
            Ok(b) => Ok(b),
            Err(_) => Err("journal map"),
        };
        let spb = (self.bsize / crate::block::SECTOR) as u64;
        let mut sb = vec![0u8; self.bsize];
        self.mount_read(place(0)? * spb, &mut sb).map_err(|_| "read error")?;
        if be32(&sb, 0) != MAGIC || be32(&sb, 4) != SB_V2 && be32(&sb, 4) != 3 {
            return Err("bad journal superblock");
        }
        if be32(&sb, 0xc) as usize != self.bsize {
            return Err("journal block size differs");
        }
        // Linux の journal_check_superblock と journal_reset: 長さ (ファイルに入り、MIN_BLOCKS より短くない)、はじめのところ
        let (first, maxlen) = (be32(&sb, 0x14), be32(&sb, 0x10));
        if maxlen as u64 > total {
            return Err("journal file too short");
        }
        if maxlen > MAX_BLOCKS {
            return Err("journal too long");
        }
        if first == 0 || first >= maxlen {
            return Err("invalid start block of journal");
        }
        if first as u64 + MIN_BLOCKS > maxlen as u64 + 1 {
            return Err("journal too short");
        }
        // 古い版 (V1) のものには、機能の印も uuid もない (そこは使っていない)
        let v1 = be32(&sb, 4) != SB_V2;
        let incompat = if v1 { 0 } else { be32(&sb, 0x28) };
        if incompat & INCOMPAT_CSUM_V3 != 0 {
            let mut c = sb[..1024].to_vec();
            put_be32(&mut c, 0xfc, 0);
            if sb[0x50] != CRC32C_CHKSUM || crc32c(!0, &c) != be32(&sb, 0xfc) {
                return Err("journal superblock checksum does not match");
            }
        }
        if incompat & !KNOWN_INCOMPAT != 0 {
            // 再生するものがあるのに読めない: ジャーナルなしで書くと、あとで Linux が古いものを上に再生する
            if be32(&sb, 0x1c) != 0 {
                println!("extfs: {}journal features {:#x} not supported", self.name, incompat & !KNOWN_INCOMPAT);
                return Err("journal needs recovery");
            }
            println!("extfs: {}journal features {:#x} not supported, writing without journal", self.name, incompat & !KNOWN_INCOMPAT);
            return Ok(None);
        }
        let mut blocks = Vec::new();
        for lb in 0..maxlen {
            blocks.push(place(lb)?);
        }
        // 同じところを 2 度使わない (重なるなら、ほかのものの上に書く)
        let zone = super::join_runs(blocks.iter().map(|&b| (b, b + 1)).collect()).ok_or("journal blocks overlap")?;
        let _ = self.zone_log.set(zone);
        let mut uuid = [0u8; 16];
        uuid.copy_from_slice(&sb[0x30..0x40]);
        let mut j = Journal {
            first,
            maxlen,
            // Linux の jbd2_journal_recover と同じく 1 つとばす (前にこの番号で書きかけたものが残っているかもしれない)
            seq: be32(&sb, 0x18).wrapping_add(1),
            head: first,
            live: 0,
            moved: false,
            marked: false,
            torn: false,
            v3: incompat & INCOMPAT_CSUM_V3 != 0,
            bit64: incompat & INCOMPAT_64BIT != 0,
            seed: crc32c(!0, &uuid),
            uuid,
            blocks,
            sb,
        };
        if be32(&j.sb, 0x1c) != 0 {
            self.journal_replay(&mut j).map_err(|_| "journal replay failed")?;
        }
        // Linux と同じく、metadata_csum なら CSUM_V3 (と 64bit) のジャーナルにする
        if self.csum && !j.v3 {
            let bit64 = super::u32_at(&self.sb.borrow(), 96) & super::INCOMPAT_64BIT != 0;
            let mut inc = incompat | INCOMPAT_CSUM_V3;
            if bit64 {
                inc |= INCOMPAT_64BIT;
            }
            put_be32(&mut j.sb, 0x28, inc);
            put_be32(&mut j.sb, 4, SB_V2);
            j.sb[0x50] = CRC32C_CHKSUM;
            j.v3 = true;
            j.bit64 = bit64;
            self.write_jsb(&mut j, false).map_err(|_| "write error")?;
        }
        // 回復の印が残っていれば消す (はじめて書くときに、また立てる: journal_mark)
        *self.sb_disk.borrow_mut() = self.sb.borrow().clone();
        let recover = super::u32_at(&self.sb.borrow(), 96) & INCOMPAT_RECOVER != 0;
        if recover {
            self.set_recover(false, false).map_err(|_| "write error")?;
        }
        Ok(Some(j))
    }

    /// ext4 のスーパーブロックの needs_recovery を立てる / 消す (直接ディスクへ)。いまのスーパーブロックには、まだジャーナルを
    /// 通していない空きの数や orphan の頭が入っている。それを書くと、指す先の inode がまだディスクにないまま頭だけが行くので、
    /// ディスクにあるもの (sb_disk) の印だけを変えて書く
    fn set_recover(&self, on: bool, sleep: bool) -> Result<(), i64> {
        self.stamp(sleep, |img| {
            let v = super::u32_at(img, 96);
            super::put32(img, 96, if on { v | INCOMPAT_RECOVER } else { v & !INCOMPAT_RECOVER });
        })
    }

    /// ジャーナルのないものの、書きはじめと、きれいに止めたとき: s_state の「きれいに外した」印を消す / つける (Linux の
    /// ext4_setup_super と ext4_put_super。消してあれば、次の e2fsck は -f がなくても全部を調べる)
    fn set_valid(&self, on: bool, sleep: bool) -> Result<(), i64> {
        self.stamp(sleep, |img| {
            let v = super::u16_at(img, 0x3a);
            super::put16(img, 0x3a, if on { v | super::VALID_FS } else { v & !super::VALID_FS });
        })?;
        self.unclean.set(!on);
        Ok(())
    }

    /// ディスクにあるスーパーブロックの印だけを、set で変えて書く
    fn stamp(&self, sleep: bool, set: impl Fn(&mut [u8])) -> Result<(), i64> {
        let flag = |img: &mut [u8]| {
            set(img);
            if self.csum {
                let c = crc32c(!0, &img[..0x3fc]);
                super::put32(img, 0x3fc, c);
            }
        };
        let data = {
            let mut d = self.sb_disk.borrow_mut();
            flag(&mut d);
            d.clone()
        };
        bwrite(&self.part, 2, &data, sleep)?;
        // これから書くもの (いまのものと、キャッシュにある、その入ったブロック) にも
        flag(&mut self.sb.borrow_mut());
        self.sb_cached(|img| flag(img));
        Ok(())
    }

    /// はじめて書く前に: 回復の印を立て、ジャーナルのスーパーブロックに、次のトランザクションを書くところを指させる。印が先に
    /// ディスクへ行くように、あいだで FLUSH する (マウントして、きれいに止めるまでに 1 度だけ)。書くものの写しをとる前に呼ぶ
    /// (写しのスーパーブロックにも印が入るように)
    pub(super) fn journal_mark(&self) -> Result<(), i64> {
        if self.still_valid() {
            return self.set_valid(false, false);
        }
        match self.journal.borrow_mut().as_mut().filter(|j| !j.marked) {
            Some(j) => self.mark_journal(j, false),
            None => Ok(()),
        }
    }

    /// ジャーナルがなく、「きれいに外した」印がまだ立っている
    fn still_valid(&self) -> bool {
        self.was_valid && !self.unclean.get()
    }

    /// journal_mark を、眠って待って: 書き出しのはじめ、まだ何も写していないところで (USB のスティックは、起動して 1 度めの FLUSH に
    /// 何百 ms もかかることがある)。ほかの書き出しは、眠って書いているときと同じく待つ。したら true (番からやりなおす)
    pub(super) fn journal_mark_wait(&self) -> bool {
        if self.still_valid() {
            return self.alone(|| self.set_valid(false, true)).is_ok();
        }
        let Some(mut j) = self.journal.borrow_mut().take_if(|j| !j.marked) else { return false };
        self.alone(|| {
            let r = self.mark_journal(&mut j, true);
            *self.journal.borrow_mut() = Some(j);
            r.is_ok()
        })
    }

    fn mark_journal(&self, j: &mut Journal, sleep: bool) -> Result<(), i64> {
        self.set_recover(true, sleep)?;
        crate::block::flush_part(&self.part, sleep)?;
        self.journal_point(j, sleep)?;
        j.marked = true;
        Ok(())
    }

    /// ジャーナルのスーパーブロックを、次のトランザクションを書くところ (head と seq) に
    fn journal_point(&self, j: &mut Journal, sleep: bool) -> Result<(), i64> {
        put_be32(&mut j.sb, 0x1c, j.head);
        put_be32(&mut j.sb, 0x18, j.seq);
        self.write_jsb(j, sleep)?;
        j.moved = true;
        Ok(())
    }

    /// きれいに止める (読むだけにする、電源を切る): ジャーナルを空にしてから、回復の印を消す。みな書き終えたあとに呼ぶ。
    /// このあとまた書けば、また印が立つ。sleep なら眠って待ち (ジャーナルは取りだしておく)、ほかの書き出しはそのあいだ待つ
    pub(super) fn journal_settle(&self, sleep: bool) -> Result<(), i64> {
        let flush = || crate::block::flush_part(&self.part, sleep);
        let Some(mut j) = self.journal.borrow_mut().take_if(|j| j.marked) else {
            if self.unclean.get() {
                self.alone(|| flush().and_then(|_| self.set_valid(true, sleep)).and_then(|_| flush()))?;
            }
            return Ok(());
        };
        self.alone(|| {
            let r = (|| {
                flush()?;
                put_be32(&mut j.sb, 0x1c, 0);
                put_be32(&mut j.sb, 0x18, j.seq);
                self.write_jsb(&mut j, sleep)?;
                flush()?;
                j.live = 0;
                j.moved = false;
                j.marked = false;
                self.set_recover(false, sleep)?;
                flush()
            })();
            *self.journal.borrow_mut() = Some(j);
            r
        })
    }

    /// 書き出しの番を取って f を (眠っても、ほかの書き出しは終わるまで待つ)
    fn alone<R>(&self, f: impl FnOnce() -> R) -> R {
        self.flushing.set(1);
        let r = f();
        self.flushing.set(0);
        crate::proc::wakeup(self.flush_chan());
        r
    }

    /// 残っているトランザクションを本当の場所へ書き、ジャーナルを空にする
    fn journal_replay(&self, j: &mut Journal) -> Result<(), i64> {
        let mut pos = be32(&j.sb, 0x1c);
        let mut seq = be32(&j.sb, 0x18);
        // (トランザクション番号, 書き先, ジャーナルの位置, エスケープ)
        let mut writes: Vec<(u32, u64, u32, bool)> = Vec::new();
        let mut revoked: BTreeMap<u64, u32> = BTreeMap::new();
        let mut pending: Vec<(u32, u64, u32, bool)> = Vec::new();
        // 取り消したブロック。コミットまで行ったトランザクションのものだけ (Linux の PASS_REVOKE も、PASS_SCAN で見つけた終わり
        // まで)。前は行かなかったものも数えて、その前にコミットした書きこみを飛ばした (test/goodext.py の revoke)
        let mut revoking: Vec<u64> = Vec::new();
        // CSUM_V3: 中身のブロックのチェックサム (コミットのときに確かめる)
        let mut sums: Vec<(u32, u32)> = Vec::new();
        let next = |p: u32| if p + 1 >= j.maxlen { j.first } else { p + 1 };
        // CSUM_V3: 記述ブロックか取り消しのブロックのチェックサムが合わない (中身の行き先がわからない)
        let mut torn = false;
        // 見たブロックの数 (輪を 1 まわりまで)
        let mut n = 0;
        let sealed = |b: &[u8]| {
            let t = self.bsize - 4;
            !j.v3 || crc32c(crc32c(j.seed, &b[..t]), &[0u8; 4]) == be32(b, t)
        };
        while n < j.capacity() {
            let b = self.jread(j, pos)?;
            if be32(&b, 0) != MAGIC || be32(&b, 8) != seq {
                break;
            }
            match be32(&b, 4) {
                DESCRIPTOR => {
                    let tb = j.tag_bytes();
                    let end = self.bsize - if j.v3 { 4 } else { 0 };
                    let mut o = 12;
                    let mut dpos = next(pos);
                    n += 1;
                    torn |= !sealed(&b);
                    while o + tb <= end && n < j.capacity() {
                        let lo = be32(&b, o) as u64;
                        let (flags, hi) = if j.v3 {
                            (be32(&b, o + 4), be32(&b, o + 8) as u64)
                        } else {
                            (u16::from_be_bytes([b[o + 6], b[o + 7]]) as u32, if j.bit64 { be32(&b, o + 8) as u64 } else { 0 })
                        };
                        let target = lo | if j.bit64 { hi << 32 } else { 0 };
                        pending.push((seq, target, dpos, flags & FLAG_ESCAPE != 0));
                        if j.v3 {
                            sums.push((dpos, be32(&b, o + 12)));
                        }
                        dpos = next(dpos);
                        n += 1;
                        o += tb;
                        if flags & FLAG_SAME_UUID == 0 {
                            o += 16;
                        }
                        if flags & FLAG_LAST_TAG != 0 {
                            break;
                        }
                    }
                    pos = dpos;
                }
                COMMIT => {
                    // CSUM_V3 なら、コミットと中身のチェックサムが合うトランザクションだけ
                    // (中身とコミットはまとめて書くので、途中で切れたものはここで捨てる)
                    if j.v3 {
                        let mut c = b.clone();
                        let want = be32(&c, 16);
                        put_be32(&mut c, 16, 0);
                        let mut ok = !torn && crc32c(j.seed, &c) == want;
                        for &(jp, sum) in &sums {
                            if !ok {
                                break;
                            }
                            let d = self.jread(j, jp)?;
                            ok = crc32c(crc32c(j.seed, &seq.to_be_bytes()), &d) == sum;
                        }
                        sums.clear();
                        if !ok {
                            println!("extfs: {}journal transaction {} is incomplete, dropped", self.name, seq);
                            break;
                        }
                    }
                    writes.append(&mut pending);
                    revoked.extend(revoking.drain(..).map(|b| (b, seq)));
                    seq = seq.wrapping_add(1);
                    pos = next(pos);
                    n += 1;
                }
                REVOKE => {
                    let count = be32(&b, 12) as usize;
                    let rsize = if j.bit64 { 8 } else { 4 };
                    let mut o = 16;
                    while o + rsize <= count.min(self.bsize - if j.v3 { 4 } else { 0 }) {
                        let blk = if j.bit64 { u64::from_be_bytes(b[o..o + 8].try_into().unwrap()) } else { be32(&b, o) as u64 };
                        revoking.push(blk);
                        o += rsize;
                    }
                    torn |= !sealed(&b);
                    pos = next(pos);
                    n += 1;
                }
                _ => break,
            }
        }
        let spb = (self.bsize / crate::block::SECTOR) as u64;
        let mut replayed = 0;
        for (s, target, jpos, escaped) in writes {
            if revoked.get(&target).is_some_and(|&r| r >= s) {
                continue;
            }
            let mut d = self.jread(j, jpos)?;
            if escaped {
                put_be32(&mut d, 0, MAGIC);
            }
            // こわれた行き先の、ディスクの外を指す番号
            bwrite(&self.part, target.checked_mul(spb).ok_or(-super::EIO)?, &d, self.may_nap())?;
            replayed += 1;
        }
        if replayed > 0 {
            println!("extfs: {}journal replayed {} blocks (up to transaction {})", self.name, replayed, seq.wrapping_sub(1));
        }
        crate::block::flush_part(&self.part, self.may_nap())?;
        // 書きかけのトランザクションがこの番号で残っているかもしれないので、1 つとばす (Linux の ++info.end_transaction)
        j.seq = seq.wrapping_add(1);
        put_be32(&mut j.sb, 0x1c, 0);
        put_be32(&mut j.sb, 0x18, j.seq);
        self.write_jsb(j, self.may_nap())?;
        // スーパーブロックとグループディスクリプタは再生で変わったかもしれないので読みなおす
        let mut sb = vec![0u8; 1024];
        self.mount_read(2, &mut sb)?;
        *self.sb.borrow_mut() = sb;
        Ok(())
    }

    /// meta のブロックを 1 つのトランザクションとしてジャーナルに書く。
    /// 入りきらなければ Ok(false) (呼ぶ側がジャーナルなしで書く)
    pub(super) fn journal_commit(&self, j: &mut Journal, meta: &[u64]) -> Result<bool, i64> {
        if !j.fits(meta.len(), self.bsize) {
            return Ok(false);
        }
        let mut snap = Vec::with_capacity(meta.len());
        for &blk in meta {
            self.settle_csum(blk)?;
            snap.push((blk, self.read_block(blk)?));
        }
        self.journal_commit_snap(j, &snap, false)
    }

    /// snap (ブロックの番号と、その中身の写し) を 1 つのトランザクションとしてジャーナルに書く。sleep なら眠って待つ
    /// (眠って書く書き出しは、眠る前に写しをとる: 書いているあいだにほかが変えたものは、次のトランザクションへ)。
    /// 入りきらなければ Ok(false)
    pub(super) fn journal_commit_snap(&self, j: &mut Journal, snap: &[(u64, Vec<u8>)], sleep: bool) -> Result<bool, i64> {
        let _p = crate::prof::span("jbd2:commit");
        let tb = j.tag_bytes();
        let tail = if j.v3 { 4 } else { 0 };
        // 記述ブロック 1 つに入るタグの数 (先頭のタグの後ろには UUID が付く)
        let per_desc = (self.bsize - 12 - tail - 16) / tb;
        let ndesc = snap.len().div_ceil(per_desc);
        let total = ndesc + snap.len() + 1;
        if j.first as usize + total > j.maxlen as usize {
            return Ok(false);
        }
        let (seq, start) = (j.seq, j.head);
        // 前のトランザクション (まだ再生されるかもしれない) に重なるなら、頭が進んだことを先にディスクへ
        if j.live as usize + total > j.capacity() {
            if !j.moved {
                self.journal_point(j, sleep)?;
            }
            crate::block::flush_part(&self.part, sleep)?;
            j.flushed();
        }
        if j.torn {
            self.jwrite(j, start, &vec![0u8; self.bsize], sleep)?;
            crate::block::flush_part(&self.part, sleep)?;
            j.flushed();
        }
        j.torn = true;
        let mut out: Vec<Vec<u8>> = Vec::with_capacity(total);
        for chunk in snap.chunks(per_desc) {
            let mut desc = vec![0u8; self.bsize];
            j.header(&mut desc, DESCRIPTOR, seq);
            let mut datas = Vec::with_capacity(chunk.len());
            let mut o = 12;
            for (i, (blk, data)) in chunk.iter().enumerate() {
                let blk = *blk;
                let mut d = data.clone();
                let mut flags = 0;
                if be32(&d, 0) == MAGIC {
                    put_be32(&mut d, 0, 0);
                    flags |= FLAG_ESCAPE;
                }
                if i > 0 {
                    flags |= FLAG_SAME_UUID;
                }
                if i + 1 == chunk.len() {
                    flags |= FLAG_LAST_TAG;
                }
                put_be32(&mut desc, o, blk as u32);
                if j.v3 {
                    put_be32(&mut desc, o + 4, flags);
                    put_be32(&mut desc, o + 8, (blk >> 32) as u32);
                    let c = crc32c(crc32c(j.seed, &seq.to_be_bytes()), &d);
                    put_be32(&mut desc, o + 12, c);
                } else {
                    desc[o + 6..o + 8].copy_from_slice(&(flags as u16).to_be_bytes());
                    if j.bit64 {
                        put_be32(&mut desc, o + 8, (blk >> 32) as u32);
                    }
                }
                o += tb;
                if i == 0 {
                    desc[o..o + 16].copy_from_slice(&j.uuid);
                    o += 16;
                }
                datas.push(d);
            }
            if j.v3 {
                let c = crc32c(j.seed, &desc);
                put_be32(&mut desc, self.bsize - 4, c);
            }
            out.push(desc);
            out.extend(datas);
        }
        let mut commit = vec![0u8; self.bsize];
        j.header(&mut commit, COMMIT, seq);
        let now = super::now_secs() as u64;
        commit[48..56].copy_from_slice(&now.to_be_bytes());
        if j.v3 {
            let c = crc32c(j.seed, &commit);
            put_be32(&mut commit, 16, c);
        }
        if j.v3 && !crate::block::disk_write_cache(self.part.disk) {
            // チェックサムで確かめられ、書いた順にディスクへ行くので、コミットも一緒に書く
            out.push(commit);
            self.jwrite_blocks(j, start, &out, sleep)?;
        } else {
            // 中身を書き終えてからコミットを書く (チェックサムがないか、ディスクのキャッシュが順を入れかえる: 中身を
            // ディスクへ送ってから。Linux の jbd2 のコミットのブロックの REQ_PREFLUSH)
            self.jwrite_blocks(j, start, &out, sleep)?;
            crate::block::flush_part(&self.part, sleep)?;
            j.flushed();
            self.jwrite(j, j.at(start, out.len()), &commit, sleep)?;
        }
        // コミットがディスクのキャッシュからディスクへ行ってから、本当の場所へ書く (Linux のコミットのブロックの REQ_FUA)。
        // トランザクションと fsync は、ここで確かになる
        crate::block::flush_part(&self.part, sleep)?;
        j.flushed();
        j.torn = false;
        j.live += total as u32;
        j.head = j.at(start, total);
        j.seq = seq.wrapping_add(1);
        Ok(true)
    }

    /// 本当の場所へ書き終えたら、ジャーナルの頭を次へ
    pub(super) fn journal_done(&self, j: &mut Journal, sleep: bool) -> Result<(), i64> {
        // 本当の場所へ書いたものがディスクへ行ってから (Linux の jbd2_cleanup_journal_tail の flush)
        crate::block::flush_part(&self.part, sleep)?;
        self.journal_point(j, sleep)
    }

    /// ジャーナルを通さずに本当の場所へ書く前に: 前のトランザクションが、そのあとに再生されて上書きしないように
    pub(super) fn journal_bypass(&self, j: &mut Journal, sleep: bool) -> Result<(), i64> {
        crate::block::flush_part(&self.part, sleep)?;
        j.flushed();
        if j.live > 0 {
            self.journal_point(j, sleep)?;
            crate::block::flush_part(&self.part, sleep)?;
            j.flushed();
        }
        Ok(())
    }
}
