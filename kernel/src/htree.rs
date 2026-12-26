// ext4 の htree (dir_index): ディレクトリの名前のハッシュで、どの葉のブロックに入れるかを引く索引
//
// ブロック 0 (dx_root): "." と "..", 索引の情報 (hash_version, indirect_levels)、(hash, 論理ブロック) の並び
// indirect_levels が 1 なら、間に dx_node のブロックがもう 1 段ある。葉はふつうのディレクトリブロック。
// 名前を探すときも足すときも索引をたどって、1 つの葉だけを見る。葉がいっぱいならハッシュで半分に分けて、索引に入口を足す。
// 索引のブロックもいっぱいなら分け、根がいっぱいなら 1 段増やす (2 段まで。largedir の 3 段は使わない)。
// 名前を消すときは葉から消すだけ (Linux と同じく、索引は縮めない)。
use super::*;

const DX_HASH_LEGACY: u8 = 0;
const DX_HASH_HALF_MD4: u8 = 1;
const DX_HASH_TEA: u8 = 2;
/// superblock の s_flags: 名前のハッシュで char を unsigned として扱う
const FLAGS_UNSIGNED_HASH: u32 = 0x2;
/// 索引では決められない (全部を読んで探す)
const EAGAIN: i64 = 11;

/// このディレクトリのハッシュの求め方
#[derive(Clone, Copy)]
struct Hasher {
    version: u8,
    unsigned: bool,
    seed: [u32; 4],
}

impl Hasher {
    fn hash(&self, n: &[u8]) -> u32 {
        dirhash(n, self.version, self.unsigned, &self.seed)
    }
    /// (ハッシュ, 小さいハッシュ)
    // [lockless]
    fn hash2(&self, n: &[u8]) -> (u32, u32) {
        dirhash2(n, self.version, self.unsigned, &self.seed)
    }
}

// ---- ハッシュ (Linux の fs/ext4/hash.c と同じ) ----

// [lockless]
fn dx_hack_hash(name: &[u8], signed: bool) -> u32 {
    let (mut hash0, mut hash1) = (0x12a3fe2du32, 0x37abe8f9u32);
    for &c in name {
        let v = if signed { c as i8 as i32 } else { c as i32 };
        let mut hash = hash1.wrapping_add(hash0 ^ (v.wrapping_mul(7152373) as u32));
        if hash & 0x8000_0000 != 0 {
            hash = hash.wrapping_sub(0x7fff_ffff);
        }
        hash1 = hash0;
        hash0 = hash;
    }
    hash0 << 1
}

/// 名前を num 個の u32 に詰める (足りないところは長さから作った値)
// [lockless]
fn str2hashbuf(msg: &[u8], num: usize, signed: bool) -> [u32; 8] {
    let len = msg.len();
    let mut pad = (len as u32) | ((len as u32) << 8);
    pad |= pad << 16;
    let mut out = [0u32; 8];
    let mut k = 0;
    let mut val = pad;
    let mut num = num as isize;
    for (i, &c) in msg.iter().take(num as usize * 4).enumerate() {
        let v = if signed { c as i8 as i32 as u32 } else { c as u32 };
        val = v.wrapping_add(val << 8);
        if i % 4 == 3 {
            out[k] = val;
            k += 1;
            val = pad;
            num -= 1;
        }
    }
    num -= 1;
    if num >= 0 {
        out[k] = val;
        k += 1;
    }
    while num > 0 {
        out[k] = pad;
        k += 1;
        num -= 1;
    }
    out
}

// [lockless]
fn half_md4(buf: &mut [u32; 4], inp: &[u32; 8]) {
    let f = |x: u32, y: u32, z: u32| z ^ (x & (y ^ z));
    let g = |x: u32, y: u32, z: u32| (x & y).wrapping_add((x ^ y) & z);
    let h = |x: u32, y: u32, z: u32| x ^ y ^ z;
    let (mut a, mut b, mut c, mut d) = (buf[0], buf[1], buf[2], buf[3]);
    const K2: u32 = 0x5a82_7999;
    const K3: u32 = 0x6ed9_eba1;
    macro_rules! round {
        ($f:expr, $a:ident, $b:ident, $c:ident, $d:ident, $x:expr, $s:expr) => {
            $a = $a.wrapping_add($f($b, $c, $d)).wrapping_add($x).rotate_left($s)
        };
    }
    round!(f, a, b, c, d, inp[0], 3);
    round!(f, d, a, b, c, inp[1], 7);
    round!(f, c, d, a, b, inp[2], 11);
    round!(f, b, c, d, a, inp[3], 19);
    round!(f, a, b, c, d, inp[4], 3);
    round!(f, d, a, b, c, inp[5], 7);
    round!(f, c, d, a, b, inp[6], 11);
    round!(f, b, c, d, a, inp[7], 19);
    round!(g, a, b, c, d, inp[1].wrapping_add(K2), 3);
    round!(g, d, a, b, c, inp[3].wrapping_add(K2), 5);
    round!(g, c, d, a, b, inp[5].wrapping_add(K2), 9);
    round!(g, b, c, d, a, inp[7].wrapping_add(K2), 13);
    round!(g, a, b, c, d, inp[0].wrapping_add(K2), 3);
    round!(g, d, a, b, c, inp[2].wrapping_add(K2), 5);
    round!(g, c, d, a, b, inp[4].wrapping_add(K2), 9);
    round!(g, b, c, d, a, inp[6].wrapping_add(K2), 13);
    round!(h, a, b, c, d, inp[3].wrapping_add(K3), 3);
    round!(h, d, a, b, c, inp[7].wrapping_add(K3), 9);
    round!(h, c, d, a, b, inp[2].wrapping_add(K3), 11);
    round!(h, b, c, d, a, inp[6].wrapping_add(K3), 15);
    round!(h, a, b, c, d, inp[1].wrapping_add(K3), 3);
    round!(h, d, a, b, c, inp[5].wrapping_add(K3), 9);
    round!(h, c, d, a, b, inp[0].wrapping_add(K3), 11);
    round!(h, b, c, d, a, inp[4].wrapping_add(K3), 15);
    buf[0] = buf[0].wrapping_add(a);
    buf[1] = buf[1].wrapping_add(b);
    buf[2] = buf[2].wrapping_add(c);
    buf[3] = buf[3].wrapping_add(d);
}

// [lockless]
fn tea(buf: &mut [u32; 4], inp: &[u32; 8]) {
    let (mut sum, mut b0, mut b1) = (0u32, buf[0], buf[1]);
    let (a, b, c, d) = (inp[0], inp[1], inp[2], inp[3]);
    for _ in 0..16 {
        sum = sum.wrapping_add(0x9e37_79b9);
        b0 = b0.wrapping_add(((b1 << 4).wrapping_add(a)) ^ (b1.wrapping_add(sum)) ^ ((b1 >> 5).wrapping_add(b)));
        b1 = b1.wrapping_add(((b0 << 4).wrapping_add(c)) ^ (b0.wrapping_add(sum)) ^ ((b0 >> 5).wrapping_add(d)));
    }
    buf[0] = buf[0].wrapping_add(b0);
    buf[1] = buf[1].wrapping_add(b1);
}

/// 名前のハッシュ (下の 1 ビットは 0。索引では「同じハッシュの続き」の印に使う)
pub fn dirhash(name: &[u8], version: u8, unsigned: bool, seed: &[u32; 4]) -> u32 {
    dirhash2(name, version, unsigned, seed).0
}

/// (ハッシュ, 小さいハッシュ) (Linux の ext4fs_dirhash の hash と minor_hash。readdir の並びと位置に使う)
// [lockless]
pub fn dirhash2(name: &[u8], version: u8, unsigned: bool, seed: &[u32; 4]) -> (u32, u32) {
    let mut buf = if seed.iter().any(|&s| s != 0) { *seed } else { [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476] };
    let signed = !unsigned;
    let (hash, minor) = match version {
        DX_HASH_LEGACY => (dx_hack_hash(name, signed), 0),
        DX_HASH_HALF_MD4 => {
            let mut p = name;
            loop {
                half_md4(&mut buf, &str2hashbuf(p, 8, signed));
                if p.len() <= 32 {
                    break;
                }
                p = &p[32..];
            }
            (buf[1], buf[2])
        }
        _ => {
            let mut p = name;
            loop {
                tea(&mut buf, &str2hashbuf(p, 4, signed));
                if p.len() <= 16 {
                    break;
                }
                p = &p[16..];
            }
            (buf[0], buf[1])
        }
    };
    let hash = hash & !1;
    (if hash == 0x7fff_ffff << 1 { (0x7fff_ffff - 1) << 1 } else { hash }, minor)
}

// ---- readdir の並び (Linux の ext4_dx_readdir) ----
// dir_index のあるファイルシステムでは、索引のあるディレクトリも 1 ブロックだけのものも、名前のハッシュの順に
// 読む。読む位置 (telldir / d_off / lseek) は (ハッシュ >> 1) << 32 | 小さいハッシュ、終わりは i64::MAX。
// 名前が増えたり減ったりしても位置がずれない (読みながら消してもとばさない)

impl ExtFs {
    /// ハッシュの求め方。version はディスクに書かれた番号 (3 から 5 は unsigned の版)。知らないもの (casefold の siphash など) は None
    // [lockless]
    fn hasher(&self, version: u8) -> Option<Hasher> {
        let sb = self.sb.borrow();
        let seed = [u32_at(&sb, 0xec), u32_at(&sb, 0xf0), u32_at(&sb, 0xf4), u32_at(&sb, 0xf8)];
        let (version, unsigned) = if version <= DX_HASH_TEA { (version, u32_at(&sb, 0x160) & FLAGS_UNSIGNED_HASH != 0) } else { (version - 3, true) };
        (version <= DX_HASH_TEA).then_some(Hasher { version, unsigned, seed })
    }

    /// dir の位置 pos から先の項目を、位置の順に f へ ((位置, inode, 種類 (ft), 名前) を、false を返すまで)。葉を 1 つ (同じハッシュが
    /// つぎの葉に続いていれば、それも) ずつ読んでならべるので、名前がいくつあっても、持つのはその分だけ (Linux の ext4_dx_readdir)。
    /// ハッシュの順に読まないディレクトリ (dir_index がない、索引なしで 2 ブロック以上、知らないハッシュ、索引がこわれている) は None
    // [lockless]
    pub(super) fn dir_from(&self, dir: u32, pos: u64, f: &mut dyn FnMut(u64, u32, u8, &[u8]) -> bool) -> Result<Option<()>, i64> {
        const COMPAT_DIR_INDEX: u32 = 0x20;
        let mut r = self.read_inode(dir)?;
        let indexed = r.flags() & INDEX_FL != 0;
        let (compat, def) = {
            let sb = self.sb.borrow();
            (u32_at(&sb, 0x5c), sb[0xfc])
        };
        if compat & COMPAT_DIR_INDEX == 0 || !indexed && r.size() != self.bsize as u64 {
            return Ok(None);
        }
        // 葉への道 (索引がなければ空で、葉はブロック 0)
        let (h, mut path) = if indexed {
            match self.dx_descend(dir, &mut r, |_| (pos >> 32 << 1) as u32) {
                Ok((h, _, path)) => (h, path),
                Err(_) => return Ok(None),
            }
        } else {
            let Some(h) = self.hasher(def) else { return Ok(None) };
            (h, Vec::new())
        };
        if pos >= DIR_END {
            return Ok(Some(()));
        }
        // 葉の項目: (位置, inode, ft, 名前の始まり, 名前の長さ)
        let (mut v, mut names): (Vec<(u64, u32, u8, u32, u8)>, Vec<u8>) = (Vec::new(), Vec::new());
        let mut from = pos;
        // . と .. は葉になく、索引の根の頭に (位置はハッシュ 0 と 2: いちばん先の葉のものとならべる)
        if let Some((root, _)) = path.first()
            && path.iter().all(|p| p.1 == 0)
        {
            for (at, p, len) in [(0, 0, 1), (12, 1 << 32, 2)] {
                v.push((p, u32_at(&root.data, at), root.data[at + 7], names.len() as u32, len));
                names.extend_from_slice(&b".."[..len as usize]);
            }
        }
        loop {
            let next = loop {
                let lb = path.last().map_or(0, |(dx, at)| dx.get(*at).1);
                let pb = self.dir_map(dir, &mut r, lb as u64)?;
                self.with_block(pb, |d| {
                    let mut o = 0;
                    while o + 8 <= self.bsize {
                        let Some((i, rl, nl, ft)) = dirent(d, o, self.bsize, self.inodes) else {
                            broken();
                            break;
                        };
                        if i != 0 {
                            let name = &d[o + 8..o + 8 + nl.min(rl - 8)];
                            v.push((hashed_pos(&h, name), i, ft, names.len() as u32, name.len() as u8));
                            names.extend_from_slice(name);
                        }
                        o += rl;
                    }
                })?;
                match self.dx_next(dir, &mut r, &mut path)? {
                    Some(h) if h & 1 != 0 => {}
                    h => break h,
                }
            };
            // この葉のものは、つぎの葉のはじめより前 (こわれていて、ほかの葉のものがいれば、見せない: 位置が後もどりする)
            let end = next.map_or(DIR_END, |h| ((h >> 1) as u64) << 32);
            v.retain(|e| (from..end).contains(&e.0));
            v.sort_by_key(|e| e.0);
            for &(p, i, ft, at, len) in &v {
                if !f(p, i, ft, &names[at as usize..at as usize + len as usize]) {
                    return Ok(Some(()));
                }
            }
            if next.is_none() {
                return Ok(Some(()));
            }
            v.clear();
            names.clear();
            from = end;
        }
    }
}

/// 終わりの位置 (Linux の EXT4_HTREE_EOF_64BIT)
pub const DIR_END: u64 = i64::MAX as u64;

/// 名前の読む位置: (ハッシュ >> 1) << 32 | 小さいハッシュ
// [lockless]
fn hashed_pos(h: &Hasher, name: &[u8]) -> u64 {
    let (major, minor) = h.hash2(name);
    ((major >> 1) as u64) << 32 | minor as u64
}

// ---- 索引のブロック ----

/// 索引のブロックの中の並び (根なら 0x20、dx_node なら 8 から)
struct Dx {
    /// 物理ブロック
    pb: u64,
    data: Vec<u8>,
    /// count / limit の位置
    off: usize,
}

impl Dx {
    // [lockless]
    fn limit(&self) -> usize {
        u16_at(&self.data, self.off) as usize
    }
    fn count(&self) -> usize {
        u16_at(&self.data, self.off + 2) as usize
    }
    // [lockless]
    fn set_count(&mut self, n: usize) {
        put16(&mut self.data, self.off + 2, n as u16);
    }
    /// i 番目の (hash, 論理ブロック)。0 番目の hash は 0 (その場所は count / limit)
    fn get(&self, i: usize) -> (u32, u32) {
        let o = self.off + i * 8;
        (if i == 0 { 0 } else { u32_at(&self.data, o) }, u32_at(&self.data, o + 4))
    }
    // [lockless]
    fn set(&mut self, i: usize, hash: u32, blk: u32) {
        let o = self.off + i * 8;
        if i > 0 {
            put32(&mut self.data, o, hash);
        }
        put32(&mut self.data, o + 4, blk);
    }
    /// hash が入るところ (hash 以下で最後のもの)
    fn find(&self, hash: u32) -> usize {
        let mut at = 0;
        for i in 1..self.count() {
            if self.get(i).0 > hash {
                break;
            }
            at = i;
        }
        at
    }
    /// at の次に入れる (空きがあること)
    // [lockless]
    fn insert_after(&mut self, at: usize, hash: u32, blk: u32) {
        let n = self.count();
        for i in (at + 1..n).rev() {
            let (h, b) = self.get(i);
            self.set(i + 1, h, b);
        }
        self.set(at + 1, hash, blk);
        self.set_count(n + 1);
    }
}

impl ExtFs {
    // [lockless]
    fn dx_limit(&self, off: usize) -> usize {
        (self.bsize - off) / 8 - if self.csum { 1 } else { 0 }
    }

    /// 索引のブロックのチェックサム (count / limit の後ろの dx_tail)
    // [lockless]
    fn dx_write(&self, dir: u32, generation: u32, dx: &mut Dx) -> Result<(), i64> {
        if self.csum {
            let t = dx.off + dx.limit() * 8;
            if t + 8 <= self.bsize {
                let size = dx.off + dx.count() * 8;
                let mut c = crc32c(self.inode_seed(dir, generation), &dx.data[..size]);
                c = crc32c(c, &dx.data[t..t + 4]);
                c = crc32c(c, &[0u8; 4]);
                put32(&mut dx.data, t + 4, c);
            }
        }
        // lockless-ok: ブロックのバイト (Vec<u8>)
        let data = dx.data.clone();
        self.modify_block(dx.pb, |d| d.copy_from_slice(&data))
    }

    /// dx_node の空のブロック (偽のエントリ 1 つで、ディレクトリとして読むと空)
    // [lockless]
    fn dx_new_node(&self, dir: u32, r: &mut Raw) -> Result<(u32, Dx), i64> {
        let lb = (r.size() / self.bsize as u64) as u32;
        let pb = self.map(dir, r, lb as u64, true)?;
        r.set_size(r.size() + self.bsize as u64);
        let mut data = vec![0u8; self.bsize];
        put16(&mut data, 4, self.bsize as u16);
        let mut dx = Dx { pb, data, off: 8 };
        put16(&mut dx.data, 8, self.dx_limit(8) as u16);
        dx.set_count(0);
        Ok((lb, dx))
    }

    /// ディレクトリの論理ブロック lb の場所。索引の指すところに穴はない
    // [lockless]
    fn dir_map(&self, dir: u32, r: &mut Raw, lb: u64) -> Result<u64, i64> {
        match self.map(dir, r, lb, false)? {
            0 => Err(broken()),
            b => Ok(b),
        }
    }

    /// 根を読んで、名前のハッシュを求める関数と、探すハッシュ (aim がそれで求める) と、根からその葉への道を返す
    // [lockless]
    fn dx_descend(&self, dir: u32, r: &mut Raw, aim: impl FnOnce(&Hasher) -> u32) -> Result<(Hasher, u32, Vec<(Dx, usize)>), i64> {
        let root_pb = self.dir_map(dir, r, 0)?;
        let rdata = self.read_block(root_pb)?;
        let info_len = rdata[0x1d] as usize;
        let levels = rdata[0x1e] as usize;
        let off = 0x18 + info_len;
        // Linux の dx_probe: 段の数、情報の長さ (8 だけ)、しるし
        if levels > 1 || info_len != 8 || rdata[0x1f] & 1 != 0 {
            return Err(broken());
        }
        let Some(hasher) = self.hasher(rdata[0x1c]) else { return Err(-EROFS) };
        let hash = aim(&hasher);

        // 根から葉へ
        let mut path: Vec<(Dx, usize)> = vec![];
        let mut dx = Dx { pb: root_pb, data: rdata, off };
        self.dx_sane(&dx)?;
        loop {
            let at = dx.find(hash);
            let blk = dx.get(at).1;
            path.push((dx, at));
            if path.len() > levels {
                return Ok((hasher, hash, path));
            }
            dx = self.dx_node(dir, r, blk)?;
        }
    }

    /// 入るだけの数か、いまの数がそれをこえないか (dx_probe の dx_get_limit と dx_get_count)
    // [lockless]
    fn dx_sane(&self, dx: &Dx) -> Result<(), i64> {
        if dx.limit() != self.dx_limit(dx.off) || dx.count() == 0 || dx.count() > dx.limit() {
            return Err(broken());
        }
        Ok(())
    }

    // [lockless]
    fn dx_node(&self, dir: u32, r: &mut Raw, blk: u32) -> Result<Dx, i64> {
        let pb = self.dir_map(dir, r, blk as u64)?;
        let dx = Dx { pb, data: self.read_block(pb)?, off: 8 };
        self.dx_sane(&dx)?;
        Ok(dx)
    }

    /// 道 path を、つぎの葉へ。その葉のはじめのハッシュ (下の 1 ビットは、前の葉のさいごのハッシュが続いている印)。もうなければ None
    /// (Linux の ext4_htree_next_block)
    // [lockless]
    fn dx_next(&self, dir: u32, r: &mut Raw, path: &mut [(Dx, usize)]) -> Result<Option<u32>, i64> {
        let Some(up) = path.iter().rposition(|(dx, at)| at + 1 < dx.count()) else { return Ok(None) };
        path[up].1 += 1;
        let (hash, mut blk) = path[up].0.get(path[up].1);
        for p in &mut path[up + 1..] {
            *p = (self.dx_node(dir, r, blk)?, 0);
            blk = p.0.get(0).1;
        }
        Ok(Some(hash))
    }

    /// 索引で名前を探す。Ok(None) はない、Err(EAGAIN) は索引では決められない (全部を読んで探す)
    pub(super) fn dx_find(&self, dir: u32, name: &str) -> Result<Option<u32>, i64> {
        Ok(self.dx_locate(dir, name)?.map(|(_, ino)| ino))
    }

    /// 名前を消す (葉の中で前のエントリに吸収させる)。索引で見つからなければ Err(EAGAIN)
    pub(super) fn dx_remove(&self, dir: u32, generation: u32, name: &str) -> Result<(), i64> {
        let Some((pb, _)) = self.dx_locate(dir, name)? else { return Err(-ENOENT) };
        let end = if self.csum { self.bsize - DIR_TAIL } else { self.bsize };
        let at = self.with_block(pb, |d| {
            let (mut o, mut prev) = (0, None);
            while o < end {
                let Some((i, rl, nl, _)) = dirent(d, o, end, self.inodes) else {
                    broken();
                    break;
                };
                if i != 0 && &d[o + 8..o + 8 + nl] == name.as_bytes() {
                    return Some((o, rl, prev));
                }
                prev = Some((o, rl));
                o += rl;
            }
            None
        })?;
        let Some((o, rl, prev)) = at else { return Err(-ENOENT) };
        self.modify_dir_block(dir, generation, pb, |d| match prev {
            Some((p, prl)) => put16(d, p + 4, (prl + rl) as u16),
            None => put32(d, o, 0),
        })
    }

    /// 名前の項目: (inode, 場所 (葉の物理ブロック, 位置, rec_len, 前の項目)。extfs の entry_at と同じ形: remove_at が消せる)。
    /// Ok(None) はない、Err(EAGAIN) は索引では決められない
    // [lockless]
    pub(super) fn dx_entry_at(&self, dir: u32, name: &str) -> Result<Option<(u32, Entry)>, i64> {
        let Some((pb, _)) = self.dx_locate(dir, name)? else { return Ok(None) };
        let end = if self.csum { self.bsize - DIR_TAIL } else { self.bsize };
        self.with_block(pb, |d| {
            let (mut o, mut prev) = (0, None);
            while o < end {
                let Some((i, rl, nl, _)) = dirent(d, o, end, self.inodes) else {
                    broken();
                    break;
                };
                if i != 0 && nl <= rl - 8 && &d[o + 8..o + 8 + nl] == name.as_bytes() {
                    return Some((i, (pb, o, rl, prev)));
                }
                prev = Some((o, rl));
                o += rl;
            }
            None
        })
    }

    /// 名前の入っている葉 (物理ブロック) と inode
    // [lockless]
    fn dx_locate(&self, dir: u32, name: &str) -> Result<Option<(u64, u32)>, i64> {
        let mut r = self.read_inode(dir)?;
        let Ok((_, hash, path)) = self.dx_descend(dir, &mut r, |h| h.hash(name.as_bytes())) else { return Err(-EAGAIN) };
        let (node, at) = path.last().unwrap();
        let mut at = *at;
        loop {
            let pb = self.dir_map(dir, &mut r, node.get(at).1 as u64)?;
            if let Some(ino) = self.block_find(pb, name.as_bytes())? {
                return Ok(Some((pb, ino)));
            }
            // 同じハッシュが次の葉に続いているか
            if at + 1 < node.count() {
                let h = node.get(at + 1).0;
                if h & 1 != 0 && h & !1 == hash {
                    at += 1;
                    continue;
                }
                return Ok(None);
            }
            // 根だけの索引の最後の葉なら、続きはない (Linux の ext4_htree_next_block も根で終わる)。dx_node が
            // あれば、次の dx_node に続いているかもしれない
            return if path.len() == 1 { Ok(None) } else { Err(-EAGAIN) };
        }
    }

    /// 索引つきのディレクトリに name を足すすき間 (Linux の ext4_dx_add_entry が葉を分けずに入れるところ: ハッシュの
    /// 入る葉の中)。もうあれば EEXIST、葉にすき間がなければ Ok(None) (分けるのは dx_add_entry)、Err(EAGAIN) は索引では
    /// 決められない。大きなロックなしの create (fast_create) は、すき間があるときだけ 1 つのブロックを書きかえる
    // [lockless]
    pub(super) fn dx_new_slot(&self, dir: u32, name: &str) -> Result<Option<Slot>, i64> {
        let mut r = self.read_inode(dir)?;
        let Ok((_, hash, path)) = self.dx_descend(dir, &mut r, |h| h.hash(name.as_bytes())) else { return Err(-EAGAIN) };
        let (node, first) = path.last().unwrap();
        let first_pb = self.dir_map(dir, &mut r, node.get(*first).1 as u64)?;
        // もうないか (同じハッシュが続く葉も: dx_locate と同じ)
        let mut at = *first;
        loop {
            let pb = if at == *first { first_pb } else { self.dir_map(dir, &mut r, node.get(at).1 as u64)? };
            if self.block_find(pb, name.as_bytes())?.is_some() {
                return Err(-EEXIST);
            }
            if at + 1 < node.count() {
                let h = node.get(at + 1).0;
                if h & 1 != 0 && h & !1 == hash {
                    at += 1;
                    continue;
                }
                break;
            }
            if path.len() == 1 {
                break;
            }
            return Err(-EAGAIN);
        }
        // すき間は leaf_insert と同じ探しかた
        let need = rec_len_for(name.len());
        let end = if self.csum { self.bsize - DIR_TAIL } else { self.bsize };
        self.with_block(first_pb, |d| {
            let mut o = 0;
            while o < end {
                let Some((i, rl, nl, _)) = dirent(d, o, end, self.inodes) else {
                    broken();
                    break;
                };
                let used = if i == 0 { 0 } else { rec_len_for(nl) };
                if rl - used >= need {
                    return Some((first_pb, o, rl, used));
                }
                o += rl;
            }
            None
        })
    }

    /// 1 ブロックのディレクトリがいっぱいになったら、索引つきに変える (Linux の make_indexed_dir と同じ)。
    /// ブロック 0 を根にし、名前はぜんぶ新しいブロック 1 (葉) へ移す。変えたら true
    // [lockless]
    pub(super) fn make_indexed(&self, dir: u32, r: &mut Raw) -> Result<bool, i64> {
        const COMPAT_DIR_INDEX: u32 = 0x20;
        let (compat, def_hash) = {
            let sb = self.sb.borrow();
            (u32_at(&sb, 0x5c), sb[0xfc])
        };
        if compat & COMPAT_DIR_INDEX == 0 || r.size() != self.bsize as u64 || r.flags() & INDEX_FL != 0 || def_hash > DX_HASH_TEA {
            return Ok(false);
        }
        let generation = r.gen_no();
        let root_pb = self.dir_map(dir, r, 0)?;
        let all = self.leaf_entries(root_pb)?;
        // 先頭の 2 つが . と .. でなければ変えない
        if all.len() < 2 || all[0].name != b"." || all[1].name != b".." {
            return Ok(false);
        }
        let (dot, dotdot) = (all[0].ino, all[1].ino);
        let ents = &all[2..];
        let leaf_pb = self.map(dir, r, 1, true)?;
        r.set_size(2 * self.bsize as u64);
        self.leaf_write(dir, generation, leaf_pb, ents)?;
        // 根: "." (12) と ".." (残りぜんぶ) の後ろに索引
        let mut data = vec![0u8; self.bsize];
        put32(&mut data, 0, dot);
        put16(&mut data, 4, 12);
        data[6] = 1;
        data[7] = self.file_type(S_IFDIR);
        data[8] = b'.';
        put32(&mut data, 12, dotdot);
        put16(&mut data, 16, (self.bsize - 12) as u16);
        data[18] = 2;
        data[19] = self.file_type(S_IFDIR);
        data[20] = b'.';
        data[21] = b'.';
        data[0x1c] = def_hash;
        data[0x1d] = 8;
        data[0x1e] = 0;
        let mut root = Dx { pb: root_pb, data, off: 0x20 };
        put16(&mut root.data, 0x20, self.dx_limit(0x20) as u16);
        root.set_count(1);
        root.set(0, 0, 1);
        self.dx_write(dir, generation, &mut root)?;
        r.set_flags(r.flags() | INDEX_FL);
        self.write_inode(dir, r)?;
        Ok(true)
    }

    /// 索引つきのディレクトリに名前を足す
    // [lockless]
    pub(super) fn dx_add_entry(&self, dir: u32, r: &mut Raw, name: &str, ino: u32, mode: u32) -> Result<(), i64> {
        let generation = r.gen_no();
        let (hasher, hash, path) = self.dx_descend(dir, r, |h| h.hash(name.as_bytes()))?;
        let hash_of = |n: &[u8]| hasher.hash(n);
        let (last, at) = path.last().unwrap();
        let leaf_lb = last.get(*at).1;
        let leaf_pb = self.dir_map(dir, r, leaf_lb as u64)?;

        let entry = DirEnt { ino, name: name.as_bytes().to_vec(), ft: self.file_type(mode) };
        if self.leaf_insert(dir, generation, leaf_pb, &entry)? {
            return Ok(());
        }

        // 索引に、分けた葉の入口を足せなければ、葉を分ける前に索引を広げる (Linux の ext4_dx_add_entry も。葉を分けてから
        // 入口を足せないと、移した名前がなくなる)
        if last.count() >= last.limit() {
            self.dx_grow(dir, r, generation, path)?;
            return self.dx_add_entry(dir, r, name, ino, mode);
        }

        // 葉を分ける: ハッシュの順に並べて、後ろ半分を新しいブロックへ
        let mut ents = self.leaf_entries(leaf_pb)?;
        // ハッシュは 1 つに 1 度だけ (sort_by_key はくらべるたびに計算する)
        ents.sort_by_cached_key(|e| hash_of(&e.name));
        let hashes: Vec<u32> = ents.iter().map(|e| hash_of(&e.name)).collect();
        // 長さで半分に (Linux の do_split。数で半分にすると、長い名前のかたよったほうに入らないことがある)
        let sizes: Vec<usize> = ents.iter().map(|e| rec_len_for(e.name.len())).collect();
        let (mut half, mut size) = (ents.len(), 0);
        while half > 0 && size + sizes[half - 1] / 2 <= self.bsize / 2 {
            half -= 1;
            size += sizes[half];
        }
        if half == 0 {
            half = ents.len() / 2;
        }
        // 同じハッシュは同じ側に。ずらせないか、ずらすと後ろがいっぱいになるなら「続き」の印をつける
        let mut split = half;
        while split > 0 && hashes[split] == hashes[split - 1] {
            split -= 1;
        }
        if split == 0 || sizes[split..].iter().sum::<usize>() + rec_len_for(name.len()) > self.bsize - DIR_TAIL {
            split = half;
        }
        let hash2 = hashes.get(split).copied().unwrap_or(hash);
        let continued = split > 0 && hashes[split - 1] == hash2;
        let (new_lb, new_pb) = {
            let lb = r.size() / self.bsize as u64;
            let pb = self.map(dir, r, lb, true)?;
            r.set_size(r.size() + self.bsize as u64);
            (lb as u32, pb)
        };
        let upper = ents.split_off(split);
        self.leaf_write(dir, generation, leaf_pb, &ents)?;
        self.leaf_write(dir, generation, new_pb, &upper)?;
        let target = if hash >= hash2 { new_pb } else { leaf_pb };
        if !self.leaf_insert(dir, generation, target, &entry)? {
            return Err(-ENOSPC);
        }
        self.write_inode(dir, r)?;
        let (mut node, at) = path.into_iter().next_back().unwrap();
        node.insert_after(at, hash2 | continued as u32, new_lb);
        self.dx_write(dir, generation, &mut node)
    }

    /// いっぱいの索引のブロック (path は根から、(ブロック, 入口の位置)) を分けて、入口を 1 つ足せるようにする。だめなら
    /// 何も変えない
    // [lockless]
    fn dx_grow(&self, dir: u32, r: &mut Raw, generation: u32, mut path: Vec<(Dx, usize)>) -> Result<(), i64> {
        let depth = path.len();
        let (mut node, _) = path.pop().unwrap();
        if depth == 1 {
            // 根がいっぱいで段がない: 根の中身をまるごと新しい dx_node へ移し、1 段増やす
            let (nlb, mut child) = self.dx_new_node(dir, r)?;
            let n = node.count();
            for i in 0..n {
                let (h, b) = node.get(i);
                child.set(i, h, b);
            }
            child.set_count(n);
            node.set_count(1);
            node.set(0, 0, nlb);
            node.data[0x1e] = 1;
            self.write_inode(dir, r)?;
            self.dx_write(dir, generation, &mut child)?;
            return self.dx_write(dir, generation, &mut node);
        }
        // dx_node がいっぱい: 後ろ半分を新しい dx_node へ移し、根に入口を足す
        let (mut root, rat) = path.pop().unwrap();
        if root.count() >= root.limit() {
            // 3 段目 (largedir) は作らない
            return Err(-ENOSPC);
        }
        let (nlb, mut sib) = self.dx_new_node(dir, r)?;
        let n = node.count();
        let half = n / 2;
        let split_hash = node.get(half).0;
        for i in half..n {
            let (h, b) = node.get(i);
            sib.set(i - half, h, b);
        }
        sib.set_count(n - half);
        node.set_count(half);
        // sib の 0 番目の hash は書かれない (根の入口の hash がそれ)
        root.insert_after(rat, split_hash, nlb);
        self.write_inode(dir, r)?;
        self.dx_write(dir, generation, &mut node)?;
        self.dx_write(dir, generation, &mut sib)?;
        self.dx_write(dir, generation, &mut root)
    }

    /// 葉のブロックの名前 (inode 0 と末尾の偽エントリは除く)
    // [lockless]
    fn leaf_entries(&self, pb: u64) -> Result<Vec<DirEnt>, i64> {
        let end = if self.csum { self.bsize - DIR_TAIL } else { self.bsize };
        self.with_block(pb, |d| {
            let mut out = vec![];
            let mut o = 0;
            while o < end {
                // とちゅうでこわれていれば、分けて書きなおさない (そこから先の名前をなくさない)
                let (i, rl, nl, ft) = dirent(d, o, end, self.inodes).ok_or_else(|| broken())?;
                if i != 0 {
                    out.push(DirEnt { ino: i, name: d[o + 8..o + 8 + nl].to_vec(), ft });
                }
                o += rl;
            }
            Ok(out)
        })?
    }

    /// 葉のブロックを ents で書きなおす
    // [lockless]
    fn leaf_write(&self, dir: u32, generation: u32, pb: u64, ents: &[DirEnt]) -> Result<(), i64> {
        let end = if self.csum { self.bsize - DIR_TAIL } else { self.bsize };
        self.modify_dir_block(dir, generation, pb, |d| {
            self.init_dir_block(d);
            let mut o = 0;
            for (k, e) in ents.iter().enumerate() {
                let rl = if k + 1 == ents.len() { end - o } else { rec_len_for(e.name.len()) };
                put32(d, o, e.ino);
                put16(d, o + 4, rl as u16);
                d[o + 6] = e.name.len() as u8;
                d[o + 7] = e.ft;
                d[o + 8..o + 8 + e.name.len()].copy_from_slice(&e.name);
                o += rl;
            }
        })
    }

    /// 葉のすき間に入れる。入らなければ false
    // [lockless]
    fn leaf_insert(&self, dir: u32, generation: u32, pb: u64, e: &DirEnt) -> Result<bool, i64> {
        let need = rec_len_for(e.name.len());
        let end = if self.csum { self.bsize - DIR_TAIL } else { self.bsize };
        let slot = self.with_block(pb, |d| {
            let mut o = 0;
            while o < end {
                let Some((i, rl, nl, _)) = dirent(d, o, end, self.inodes) else {
                    broken();
                    break;
                };
                let used = if i == 0 { 0 } else { rec_len_for(nl) };
                if rl - used >= need {
                    return Some((o, rl, used));
                }
                o += rl;
            }
            None
        })?;
        let Some((o, rl, used)) = slot else { return Ok(false) };
        self.modify_dir_block(dir, generation, pb, |d| {
            let at = if used == 0 {
                o
            } else {
                put16(d, o + 4, used as u16);
                o + used
            };
            put32(d, at, e.ino);
            put16(d, at + 4, (rl - used) as u16);
            d[at + 6] = e.name.len() as u8;
            d[at + 7] = e.ft;
            d[at + 8..at + 8 + e.name.len()].copy_from_slice(&e.name);
        })?;
        Ok(true)
    }
}

pub(super) struct DirEnt {
    ino: u32,
    name: Vec<u8>,
    ft: u8,
}
