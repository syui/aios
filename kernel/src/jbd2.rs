// ext4 のジャーナル (jbd2)。extfs の子モジュール
//
// flush のたびに、書きかえたメタデータのブロックを 1 つのトランザクションとして
// ジャーナルに書き (記述ブロック + ブロックの写し + コミットブロック)、それから
// 本当の場所へ書き、ジャーナルを空に戻す (data=ordered: ファイルの中身は先に直接書く)。
// マウントのときに書きかけのトランザクションが残っていれば、それを再生する。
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

const FLAG_ESCAPE: u32 = 1;
const FLAG_SAME_UUID: u32 = 2;
const FLAG_LAST_TAG: u32 = 8;

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}

fn put_be32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_be_bytes());
}

pub struct Journal {
    /// ジャーナルの i 番目のブロックがディスクのどこか
    blocks: Vec<u64>,
    first: u32,
    maxlen: u32,
    /// 次のトランザクションの番号
    seq: u32,
    uuid: [u8; 16],
    v3: bool,
    bit64: bool,
    seed: u32,
    /// ジャーナルのスーパーブロックの入ったブロック (先頭 1024 バイトがそれ)
    sb: Vec<u8>,
}

impl Journal {
    /// 1 つのトランザクションに使えるブロックの数
    /// 次のトランザクションの番号 (/proc/ai/fs)
    pub fn seq(&self) -> u32 {
        self.seq
    }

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
pub(super) fn bwrite(sector: u64, buf: &[u8], sleep: bool) -> Result<(), i64> {
    if sleep { crate::block::write_wait(sector, buf) } else { crate::block::write(sector, buf) }
}

impl Journal {
    /// meta こ のブロックが 1 つのトランザクションに入るか (記述ブロックとコミットブロックもこみで)
    pub(super) fn fits(&self, meta: usize, bsize: usize) -> bool {
        let tail = if self.v3 { 4 } else { 0 };
        let per_desc = (bsize - 12 - tail - 16) / self.tag_bytes();
        self.first as usize + meta.div_ceil(per_desc) + meta + 1 <= self.maxlen as usize
    }
}

impl ExtFs {
    fn jwrite(&self, j: &Journal, lb: u32, data: &[u8], sleep: bool) -> Result<(), i64> {
        let spb = (self.bsize / crate::block::SECTOR) as u64;
        bwrite(j.blocks[lb as usize] * spb, data, sleep)
    }

    /// lb から続くブロックを書く。ディスクの上で続いているところは 1 回の要求にまとめる
    fn jwrite_blocks(&self, j: &Journal, lb: u32, blocks: &[Vec<u8>], sleep: bool) -> Result<(), i64> {
        let spb = (self.bsize / crate::block::SECTOR) as u64;
        let mut i = 0;
        while i < blocks.len() {
            let start = j.blocks[lb as usize + i];
            let mut k = i + 1;
            while k < blocks.len() && j.blocks[lb as usize + k] == start + (k - i) as u64 && k - i < 64 {
                k += 1;
            }
            let buf: Vec<u8> = blocks[i..k].concat();
            bwrite(start * spb, &buf, sleep)?;
            i = k;
        }
        Ok(())
    }

    fn jread(&self, j: &Journal, lb: u32) -> Result<Vec<u8>, i64> {
        let spb = (self.bsize / crate::block::SECTOR) as u64;
        // こわれたジャーナルの、外を指す番号
        let at = *j.blocks.get(lb as usize).ok_or(-super::EIO)?;
        let mut b = vec![0u8; self.bsize];
        crate::block::read(at * spb, &mut b)?;
        Ok(b)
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
        const COMPAT_HAS_JOURNAL: u32 = 0x4;
        let (has, inum) = {
            let sb = self.sb.borrow();
            (super::u32_at(&sb, 92) & COMPAT_HAS_JOURNAL != 0, super::u32_at(&sb, 0xe0))
        };
        if !has || inum == 0 {
            return Ok(None);
        }
        let mut raw = self.read_inode(inum).map_err(|_| "journal inode")?;
        let nblocks = (raw.size() / self.bsize as u64) as u32;
        if nblocks == 0 {
            return Err("journal is too short");
        }
        let mut blocks = Vec::with_capacity(nblocks as usize);
        for lb in 0..nblocks {
            let b = self.map(inum, &mut raw, lb as u64, false).map_err(|_| "journal map")?;
            if b == 0 {
                return Err("journal has holes");
            }
            blocks.push(b);
        }
        let spb = (self.bsize / crate::block::SECTOR) as u64;
        let mut sb = vec![0u8; self.bsize];
        crate::block::read(blocks[0] * spb, &mut sb).map_err(|_| "read error")?;
        if be32(&sb, 0) != MAGIC || be32(&sb, 4) != SB_V2 && be32(&sb, 4) != 3 {
            return Err("bad journal superblock");
        }
        if be32(&sb, 0xc) as usize != self.bsize {
            return Err("journal block size differs");
        }
        let incompat = be32(&sb, 0x28);
        if incompat & !KNOWN_INCOMPAT != 0 {
            println!("extfs: journal features {:#x} not supported, writing without journal", incompat & !KNOWN_INCOMPAT);
            return Ok(None);
        }
        let mut uuid = [0u8; 16];
        uuid.copy_from_slice(&sb[0x30..0x40]);
        let mut j = Journal {
            first: be32(&sb, 0x14),
            maxlen: be32(&sb, 0x10).min(nblocks),
            seq: be32(&sb, 0x18),
            v3: incompat & INCOMPAT_CSUM_V3 != 0,
            bit64: incompat & INCOMPAT_64BIT != 0,
            seed: crc32c(!0, &uuid),
            uuid,
            blocks,
            sb,
        };
        // Linux の journal_check_superblock と同じ (first は 1 から maxlen の前まで)
        if j.first == 0 || j.first >= j.maxlen {
            return Err("invalid start block of journal");
        }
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
        // 回復の印が残っていれば消す
        let recover = super::u32_at(&self.sb.borrow(), 96) & INCOMPAT_RECOVER != 0;
        if recover {
            self.set_recover(false, false).map_err(|_| "write error")?;
        }
        Ok(Some(j))
    }

    /// ext4 のスーパーブロックの needs_recovery を立てる / 消す (直接ディスクへ)
    fn set_recover(&self, on: bool, sleep: bool) -> Result<(), i64> {
        // 眠って書く書き出しのとちゅう (sb_disk がある): いまのスーパーブロックには、眠っているあいだにほかが変えた
        // もの (まだジャーナルを通していない空きの数や orphan の頭) が入っている。それを直接書くと、指す先の inode が
        // まだディスクにないまま頭だけが行く (e2fsck: corrupted orphan linked list)。ジャーナルに入れたときの写しに
        // 印だけ立てて書く (いまのものとキャッシュは変えない: 次の書き出しが、ジャーナルを通して書く)
        if let Some(img) = self.sb_disk.borrow_mut().as_mut() {
            let v = super::u32_at(img, 96);
            super::put32(img, 96, if on { v | INCOMPAT_RECOVER } else { v & !INCOMPAT_RECOVER });
            if self.csum {
                let c = crc32c(!0, &img[..0x3fc]);
                super::put32(img, 0x3fc, c);
            }
            let data = img.clone();
            return bwrite(2, &data, sleep);
        }
        let data = {
            let mut sb = self.sb.borrow_mut();
            let v = super::u32_at(&sb, 96);
            super::put32(&mut sb, 96, if on { v | INCOMPAT_RECOVER } else { v & !INCOMPAT_RECOVER });
            if self.csum {
                let c = crc32c(!0, &sb[..0x3fc]);
                super::put32(&mut sb, 0x3fc, c);
            }
            sb.clone()
        };
        bwrite(2, &data, sleep)?;
        // キャッシュにあるスーパーブロックの入ったブロックにも映す
        self.sync_sb_cache(&data);
        Ok(())
    }

    /// 残っているトランザクションを本当の場所へ書き、ジャーナルを空にする
    fn journal_replay(&self, j: &mut Journal) -> Result<(), i64> {
        let mut pos = be32(&j.sb, 0x1c);
        let mut seq = be32(&j.sb, 0x18);
        // (トランザクション番号, 書き先, ジャーナルの位置, エスケープ)
        let mut writes: Vec<(u32, u64, u32, bool)> = Vec::new();
        let mut revoked: BTreeMap<u64, u32> = BTreeMap::new();
        let mut pending: Vec<(u32, u64, u32, bool)> = Vec::new();
        // CSUM_V3: 中身のブロックのチェックサム (コミットのときに確かめる)
        let mut sums: Vec<(u32, u32)> = Vec::new();
        let next = |p: u32| if p + 1 >= j.maxlen { j.first } else { p + 1 };
        let mut n = 0;
        loop {
            n += 1;
            if n > j.maxlen {
                break;
            }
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
                    while o + tb <= end {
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
                        let mut ok = crc32c(j.seed, &c) == want;
                        for &(jp, sum) in &sums {
                            if !ok {
                                break;
                            }
                            let d = self.jread(j, jp)?;
                            ok = crc32c(crc32c(j.seed, &seq.to_be_bytes()), &d) == sum;
                        }
                        sums.clear();
                        if !ok {
                            println!("extfs: journal transaction {} is incomplete, dropped", seq);
                            break;
                        }
                    }
                    writes.append(&mut pending);
                    seq = seq.wrapping_add(1);
                    pos = next(pos);
                }
                REVOKE => {
                    let count = be32(&b, 12) as usize;
                    let rsize = if j.bit64 { 8 } else { 4 };
                    let mut o = 16;
                    while o + rsize <= count.min(self.bsize) {
                        let blk = if j.bit64 { u64::from_be_bytes(b[o..o + 8].try_into().unwrap()) } else { be32(&b, o) as u64 };
                        let e = revoked.entry(blk).or_insert(seq);
                        *e = (*e).max(seq);
                        o += rsize;
                    }
                    pos = next(pos);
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
            crate::block::write(target * spb, &d)?;
            replayed += 1;
        }
        println!("extfs: journal replayed {} blocks (up to transaction {})", replayed, seq.wrapping_sub(1));
        crate::block::flush(false)?;
        put_be32(&mut j.sb, 0x1c, 0);
        put_be32(&mut j.sb, 0x18, seq);
        j.seq = seq;
        self.write_jsb(j, false)?;
        // スーパーブロックとグループディスクリプタは再生で変わったかもしれないので読みなおす
        let mut sb = vec![0u8; 1024];
        crate::block::read(2, &mut sb)?;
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
        let seq = j.seq;
        let start = j.first;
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
        if j.v3 && !crate::block::write_cache() {
            // チェックサムで確かめられ、書いた順にディスクへ行くので、コミットも一緒に書く
            out.push(commit);
            self.jwrite_blocks(j, start, &out, sleep)?;
        } else {
            // 中身を書き終えてからコミットを書く (チェックサムがないか、ディスクのキャッシュが順を入れかえる: 中身を
            // ディスクへ送ってから。Linux の jbd2 のコミットのブロックの REQ_PREFLUSH)
            self.jwrite_blocks(j, start, &out, sleep)?;
            crate::block::flush(sleep)?;
            self.jwrite(j, start + out.len() as u32, &commit, sleep)?;
        }
        // ここでトランザクションは確かになる: 回復の印を立ててから、ジャーナルの頭を指す。逆の順だと、そのあいだで電源が
        // 切れたとき、ジャーナルに中身があるのに印がない (e2fsck: needs_recovery flag is clear, but journal has data。
        // 2026-11-14 の test/powercut.sh で 18 回に 2 回)。この順なら、切れても「印があってジャーナルが空」で、e2fsck も
        // aios のマウントもだまって印を消す (Linux はマウントしているあいだずっと印を立てておく)
        self.set_recover(true, sleep)?;
        put_be32(&mut j.sb, 0x1c, j.first);
        put_be32(&mut j.sb, 0x18, seq);
        self.write_jsb(j, sleep)?;
        // コミットと回復の印がディスクのキャッシュからディスクへ行ってから、本当の場所へ書く (Linux のコミットの
        // ブロックの REQ_FUA。fsync はここで確かになる)
        crate::block::flush(sleep)?;
        Ok(true)
    }

    /// 本当の場所へ書き終えたら、ジャーナルを空に戻す
    pub(super) fn journal_done(&self, j: &mut Journal, sleep: bool) -> Result<(), i64> {
        // 本当の場所へ書いたものがディスクへ行ってから (Linux の jbd2_cleanup_journal_tail の flush)
        crate::block::flush(sleep)?;
        j.seq = j.seq.wrapping_add(1);
        put_be32(&mut j.sb, 0x1c, 0);
        put_be32(&mut j.sb, 0x18, j.seq);
        self.write_jsb(j, sleep)?;
        self.set_recover(false, sleep)
    }
}
