// ap image: aios のパッケージから最小の container image (OCI) を作る (Google の distroless と同じ考え: 動かすものと、
// それが要るものだけ。シェルもパッケージの道具もない)
//
//   ap image [--conf FILE] [-o OUT] DEF.json
//
// DEF.json (image/node.json など):
//   name      image の名前 (aios-node)。版は packages のはじめのものの版 (pkgrel を除く: 26.13.1)
//   packages  使うパッケージ (依存もたどる)
//   files     入れるパス。ELF なら、musl のローダーと同じ探し方 (PT_INTERP、DT_NEEDED、RPATH と RUNPATH、
//             /etc/ld-musl-aarch64.path、なければ /lib:/usr/local/lib:/usr/lib) で要るライブラリもいっしょに。
//             ディレクトリなら中をみな、リンクはその先も
//   exclude   files のディレクトリの中の、入れないもの (* は 1 つまで。postgres の JIT が要る libLLVM は 150 MB)
//   config    OCI の config (Entrypoint、Cmd、User、WorkingDir、Env ...)
//   x86_64    その CPU のときに置きかえるキー (aarch64 も同じ。config は中のキーごと)。x86_64 の node と PostgreSQL は Arch の
//             パッケージ (glibc) なので、ファイルの場所がちがう
//   add       自分のファイル: [{"from": DEF のところからのパス, "to": image の中のパス}] (ファイル、ディレクトリ、リンク)。
//             いちばん上の層に入れ、ELF なら要るライブラリを packages からたどる (静的なものは何も足さない)。
//             "owner": "UID:GID" と "mode": "0640" で、写したものみなの持ち主と mode を (Dockerfile の COPY --chown --chmod)
//   version   タグ (なければ packages のはじめのものの版。packages がなければ latest)
//   dirs      持ち主と mode を決めたディレクトリ: [{"path": "/var/lib/gitea", "mode": "0750", "owner": "65532:65532"}]
//             (いちばん上の層に、空で)。docker の名前つきボリュームは、はじめにこの持ち主を写すので、nonroot のサービス
//             がそのまま書ける (データの置き場)
//   install   true ならパッケージをまるごと入れ、aipkg と同じ入れた記録 (/var/lib/aipkg/local/NAME-VER の desc、files、
//             install) をそのパッケージの層に書く (土台の層は作らない: base パッケージが /etc や /tmp を持つ)。
//             image/aios.json (builder: docker build の FROM にして ap -Sy で足す)
// 層: はじめは aios の土台 (/etc/passwd と group: root、nobody、nonroot 65532、/etc/os-release、/tmp、/home/nonroot、/root、
// /lib → usr/lib)、あとはパッケージごとに 1 層 (依存が先。同じパッケージの同じファイルなら、ほかの image と同じ層)。
// 入れたファイルのパッケージの usr/share/licenses も入れる。どのパッケージのどの版かは、層と image の annotation
// (ai.syui.os.pkg) に書く (image から、どのパッケージのどの版かがわかる)。
// 時刻はパッケージのもの (土台は 0、image はパッケージのいちばん新しい BUILDDATE。SOURCE_DATE_EPOCH があればそれ)、
// 持ち主は 0 (nonroot の家だけ 65532)、
// 名前の順、gzip に時刻を入れない: 同じパッケージからはいつも同じ digest。
// OUT が .tar なら OCI archive (docker load、skopeo copy oci-archive:)、ほかは OCI layout のディレクトリ。既定は NAME.tar。
// パッケージは /etc/aipkg.conf (--conf) の Server から取る。置き場は $XDG_CACHE_HOME/ai.syui.os/pkg か ~/.cache/ai.syui.os/pkg
// (/var/cache/aipkg にチェックサムの合うものがあれば、それを使う)。root でなくてよい
use crate::ocistore::{self, Ref};
use crate::place;
use crate::{dep_name, die, fetch_pkg, get, list, parse_conf, parse_desc, parse_pkginfo, provider, satisfies, sha256_file, tar_reader, write_desc, Desc, CACHE, CONF};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Write};

/// nonroot (distroless と同じ番号)
const NONROOT: u32 = 65532;

/// パッケージの中のもの
#[derive(Clone)]
enum Kind {
    File,
    Dir,
    Link(String),
}

#[derive(Clone)]
struct Meta {
    kind: Kind,
    mode: u32,
    mtime: u64,
    /// どの層 (0 は土台、1 からはパッケージの順)
    layer: usize,
}

struct Image {
    /// 広げた中身 (ファイルだけ)
    root: String,
    meta: BTreeMap<String, Meta>,
    /// 入れるもの (先頭の / を除いたパス)
    want: BTreeSet<String>,
    /// ELF をたどったもの
    seen: BTreeSet<String>,
    /// 入れないもの
    exclude: Vec<String>,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}

fn norm(p: &str) -> String {
    let mut out: Vec<&str> = vec![];
    for c in p.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out.join("/")
}

fn parent(p: &str) -> &str {
    p.rsplit_once('/').map_or("", |(d, _)| d)
}

/// aios.db (tar) の中身: 名前 → desc
fn read_db(bytes: Vec<u8>) -> BTreeMap<String, Desc> {
    let mut out = BTreeMap::new();
    let mut ar = tar::Archive::new(tar_reader(Box::new(io::Cursor::new(bytes))));
    let Ok(entries) = ar.entries() else { return out };
    for mut e in entries.flatten() {
        let path = e.path().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
        if path.ends_with("/desc") {
            let mut s = String::new();
            if e.read_to_string(&mut s).is_ok() {
                let d = parse_desc(&s);
                out.insert(get(&d, "NAME").to_string(), d);
            }
        }
    }
    out
}

/// packages と、その依存 (依存が先)。いくつものパッケージが provides で持つ名前 (libssl.so=4-64) は、もう入れるもの (名前を言った
/// packages も) が持っていればそれ、なければ版の合うただ 1 つ (aipkg の resolve と同じ)
fn closure(pkgs: &[String], sync: &BTreeMap<String, (usize, Desc)>) -> Vec<String> {
    fn visit(dep: &str, pkgs: &[String], sync: &BTreeMap<String, (usize, Desc)>, seen: &mut BTreeSet<String>, out: &mut Vec<String>) {
        let has = |n: &&String| sync.get(*n).is_some_and(|(_, d)| satisfies(d, dep));
        let n = match sync.contains_key(dep_name(dep)) {
            true => provider(sync, dep),
            false => seen.iter().chain(pkgs).find(has).cloned().unwrap_or_else(|| provider(sync, dep)),
        };
        if !seen.insert(n.clone()) {
            return;
        }
        let Some((_, d)) = sync.get(&n) else {
            let some: Vec<&str> = sync.iter().filter(|(_, (_, d))| satisfies(d, dep)).map(|(n, _)| n.as_str()).collect();
            die(if some.is_empty() { format!("image: package not found: {}", dep) } else { format!("image: {} is provided by {}: name one in packages", dep, some.join(", ")) })
        };
        for dep in list(d, "DEPENDS") {
            visit(dep, pkgs, sync, seen, out);
        }
        out.push(n);
    }
    let (mut seen, mut out) = (BTreeSet::new(), vec![]);
    for p in pkgs {
        visit(p, pkgs, sync, &mut seen, &mut out);
    }
    out
}

/// パッケージを root に広げ、中のものを meta に (ファイルの中身だけを書く。持ち主と mode は meta に)
/// パッケージの .PKGINFO と .INSTALL の中身、ファイルの並び (aipkg の local の files と同じ: ディレクトリは / で終わる)
#[derive(Default)]
struct Pkg {
    info: String,
    install: Option<String>,
    files: Vec<String>,
}

fn extract(path: &str, root: &str, layer: usize, meta: &mut BTreeMap<String, Meta>) -> io::Result<Pkg> {
    let f = fs::File::open(path)?;
    let mut ar = tar::Archive::new(tar_reader(Box::new(io::BufReader::with_capacity(256 * 1024, f))));
    let mut pkg = Pkg::default();
    for e in ar.entries()? {
        let mut e = e?;
        let p = norm(&e.path()?.to_string_lossy());
        if p == ".PKGINFO" || p == ".INSTALL" {
            let mut t = String::new();
            e.read_to_string(&mut t)?;
            if p == ".PKGINFO" { pkg.info = t } else { pkg.install = Some(t) }
            continue;
        }
        if p.is_empty() || p.starts_with('.') {
            continue;
        }
        pkg.files.push(if e.header().entry_type().is_dir() { format!("{}/", p) } else { p.clone() });
        let h = e.header();
        let (mode, mtime) = (h.mode().unwrap_or(0o644) & 0o7777, h.mtime().unwrap_or(0));
        let kind = match h.entry_type() {
            tar::EntryType::Directory => Kind::Dir,
            tar::EntryType::Symlink => Kind::Link(e.link_name()?.map(|l| l.to_string_lossy().to_string()).unwrap_or_default()),
            tar::EntryType::Link => {
                // ハードリンク: 先のファイルの写し (親のディレクトリが、まだ別の名前でしか出てきていないこともある:
                // postgresql のタイムゾーンの表は、Asia/X が Etc/Y へのハードリンク)
                let to = norm(&e.link_name()?.map(|l| l.to_string_lossy().to_string()).unwrap_or_default());
                fs::create_dir_all(format!("{}/{}", root, parent(&p)))?;
                fs::copy(format!("{}/{}", root, to), format!("{}/{}", root, p))?;
                Kind::File
            }
            _ => {
                let dst = format!("{}/{}", root, p);
                fs::create_dir_all(format!("{}/{}", root, parent(&p)))?;
                let mut out = fs::File::create(&dst)?;
                io::copy(&mut e, &mut out)?;
                Kind::File
            }
        };
        // ディレクトリは、はじめに見たパッケージのもの (あとのパッケージの層にも同じ形で入る)。setuid と setgid は落とす
        // (パッケージを作ったところのなごり。sticky は残す)
        if matches!(kind, Kind::Dir) {
            meta.entry(p).or_insert(Meta { kind, mode: mode & 0o1777, mtime, layer });
        } else {
            meta.insert(p, Meta { kind, mode, mtime, layer });
        }
    }
    Ok(pkg)
}

/// add の from (ファイル、ディレクトリ、リンク) を根の to へ写し、meta に (層は layer)
fn copy_add(from: &std::path::Path, to: &str, root: &str, layer: usize, mtime: u64, meta: &mut BTreeMap<String, Meta>) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let m = fs::symlink_metadata(from)?;
    let dst = format!("{}/{}", root, to);
    // とちゅうのディレクトリ (パッケージになければ、この層に)
    let mut q = parent(to).to_string();
    while !q.is_empty() {
        fs::create_dir_all(format!("{}/{}", root, q))?;
        meta.entry(q.clone()).or_insert(Meta { kind: Kind::Dir, mode: 0o755, mtime, layer });
        q = parent(&q).to_string();
    }
    if let Some(p) = std::path::Path::new(&dst).parent() {
        fs::create_dir_all(p)?;
    }
    // 根の中の同じところにあるもの (パッケージのもの) は置きかえる
    if let Ok(old) = fs::symlink_metadata(&dst)
        && !(old.is_dir() && m.is_dir())
    {
        if old.is_dir() { fs::remove_dir_all(&dst)? } else { fs::remove_file(&dst)? }
    }
    if m.file_type().is_symlink() {
        meta.insert(to.to_string(), Meta { kind: Kind::Link(fs::read_link(from)?.to_string_lossy().to_string()), mode: 0o777, mtime, layer });
    } else if m.is_dir() {
        fs::create_dir_all(&dst)?;
        meta.insert(to.to_string(), Meta { kind: Kind::Dir, mode: 0o755, mtime, layer });
        let mut names: Vec<_> = fs::read_dir(from)?.flatten().map(|e| e.file_name()).collect();
        names.sort();
        for n in names {
            copy_add(&from.join(&n), &format!("{}/{}", to, n.to_string_lossy()), root, layer, mtime, meta)?;
        }
    } else {
        fs::copy(from, &dst)?;
        let mode = if m.permissions().mode() & 0o111 != 0 { 0o755 } else { 0o644 };
        meta.insert(to.to_string(), Meta { kind: Kind::File, mode, mtime, layer });
    }
    Ok(())
}

impl Image {
    /// パスをたどる (とちゅうのリンクは record なら want に入れて、その先へ)。たどりついたところ (なければ None)
    fn resolve(&mut self, path: &str, record: bool) -> Option<String> {
        let mut todo: Vec<String> = norm(path).split('/').filter(|c| !c.is_empty()).map(String::from).collect();
        todo.reverse();
        let mut cur = String::new();
        let mut hops = 0;
        while let Some(c) = todo.pop() {
            let next = if cur.is_empty() { c.clone() } else { format!("{}/{}", cur, c) };
            match self.meta.get(&next).map(|m| m.kind.clone()) {
                Some(Kind::Link(to)) => {
                    hops += 1;
                    if hops > 40 {
                        return None;
                    }
                    if record {
                        self.want.insert(next.clone());
                    }
                    let target = if to.starts_with('/') { norm(&to) } else { norm(&format!("{}/{}", cur, to)) };
                    // リンクの先を、のこりの前に
                    let mut parts: Vec<String> = target.split('/').filter(|c| !c.is_empty()).map(String::from).collect();
                    parts.reverse();
                    todo.extend(parts);
                    cur.clear();
                }
                Some(_) => cur = next,
                None => return None,
            }
        }
        Some(cur)
    }

    /// path を入れる (ELF ならライブラリも、ディレクトリなら中もみな)
    fn add(&mut self, path: &str, why: &str) {
        let Some(p) = self.resolve(path, true) else { die(format!("image: {} ({}) is not in the packages", path, why)) };
        if p.is_empty() || self.exclude.iter().any(|x| x.split_once('*').map_or(*x == p, |(a, b)| p.len() >= a.len() + b.len() && p.starts_with(a) && p.ends_with(b))) {
            return;
        }
        match self.meta.get(&p).map(|m| m.kind.clone()) {
            Some(Kind::Dir) => {
                self.want.insert(p.clone());
                let under: Vec<String> = self.meta.range(format!("{}/", p)..).take_while(|(k, _)| k.starts_with(&format!("{}/", p))).map(|(k, _)| k.clone()).collect();
                for k in under {
                    self.add(&format!("/{}", k), why);
                }
            }
            Some(Kind::File) => {
                self.want.insert(p.clone());
                self.elf(&p);
            }
            _ => {}
        }
    }

    /// ELF のインタプリタとライブラリ (musl のローダーと同じ探し方)
    fn elf(&mut self, p: &str) {
        if !self.seen.insert(p.to_string()) {
            return;
        }
        let Ok(b) = fs::read(format!("{}/{}", self.root, p)) else { return };
        let Some((interp, needed, paths)) = elf_deps(&b) else { return };
        if let Some(i) = interp {
            self.add(&i, &format!("interpreter of /{}", p));
            // musl のローダーは /etc/ld-musl-ARCH.path で探す場所を読む
            if i.contains("ld-musl-") {
                let conf = format!("etc/{}", i.rsplit('/').next().unwrap_or("").replace(".so.1", ".path"));
                if self.meta.contains_key(&conf) {
                    self.add(&format!("/{}", conf), "musl's search path");
                }
            }
        }
        let origin = parent(p).to_string();
        let mut dirs: Vec<String> = paths.iter().flat_map(|r| r.split(':').map(|d| d.replace("$ORIGIN", &format!("/{}", origin)).replace("${ORIGIN}", &format!("/{}", origin))).collect::<Vec<_>>()).collect();
        let conf = self.meta.keys().find(|k| k.starts_with("etc/ld-musl-") && k.ends_with(".path")).cloned();
        match conf.and_then(|c| fs::read_to_string(format!("{}/{}", self.root, c)).ok()) {
            Some(s) => dirs.extend(s.split(|c: char| c == ':' || c.is_whitespace()).filter(|d| !d.is_empty()).map(String::from)),
            None => dirs.extend(["/lib", "/usr/local/lib", "/usr/lib"].map(String::from)),
        }
        for n in needed {
            // libc、libpthread、librt、libm、libdl、libutil、libxnet は musl そのもの (glibc のものは libc.so.6 のように番号がつく)
            if ["libc.so", "libpthread.so", "librt.so", "libm.so", "libdl.so", "libutil.so", "libxnet.so"].contains(&n.as_str()) {
                continue;
            }
            let found = if n.contains('/') {
                Some(n.clone())
            } else {
                dirs.iter().map(|d| format!("{}/{}", d.trim_end_matches('/'), n)).find(|c| self.resolve(c, false).is_some())
            };
            match found {
                Some(f) => self.add(&f, &format!("needed by /{}", p)),
                None => die(format!("image: {} (needed by /{}) is not in the packages; add the package that has it", n, p)),
            }
        }
    }
}

/// ELF (64 ビット、リトルエンディアン) の (PT_INTERP, DT_NEEDED, RPATH と RUNPATH)。ELF でなければ None
fn elf_deps(b: &[u8]) -> Option<(Option<String>, Vec<String>, Vec<String>)> {
    if b.len() < 64 || &b[..4] != b"\x7fELF" || b[4] != 2 || b[5] != 1 {
        return None;
    }
    let u16_ = |o: usize| b.get(o..o + 2).map(|x| u16::from_le_bytes([x[0], x[1]]) as usize);
    let u32_ = |o: usize| b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()));
    let u64_ = |o: usize| b.get(o..o + 8).map(|x| u64::from_le_bytes(x.try_into().unwrap()) as usize);
    let cstr = |o: usize| b.get(o..).map(|s| String::from_utf8_lossy(&s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())]).to_string());
    let (phoff, phent, phnum) = (u64_(32)?, u16_(54)?, u16_(56)?);
    let (mut loads, mut interp, mut dynamic) = (vec![], None, None);
    for i in 0..phnum {
        let p = phoff + i * phent;
        let (typ, off, va, sz) = (u32_(p)?, u64_(p + 8)?, u64_(p + 16)?, u64_(p + 32)?);
        match typ {
            1 => loads.push((va, off, sz)),
            2 => dynamic = Some((off, sz)),
            3 => interp = cstr(off),
            _ => {}
        }
    }
    let at = |va: usize| loads.iter().find(|(v, _, s)| va >= *v && va < v + s).map(|(v, o, _)| o + (va - v));
    let (mut strtab, mut needed, mut paths) = (None, vec![], vec![]);
    if let Some((off, sz)) = dynamic {
        for i in 0..sz / 16 {
            let (tag, val) = (u64_(off + i * 16)?, u64_(off + i * 16 + 8)?);
            match tag {
                0 => break,
                1 => needed.push(val),
                5 => strtab = at(val),
                15 | 29 => paths.push(val),
                _ => {}
            }
        }
    }
    let s = |o: usize| strtab.and_then(|t| cstr(t + o));
    Some((interp, needed.into_iter().filter_map(s).collect(), paths.into_iter().filter_map(s).collect()))
}

/// 書いたバイトの sha256 と数を数える
struct Hash<W: Write> {
    w: W,
    h: Sha256,
    n: u64,
}

impl<W: Write> Write for Hash<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let k = self.w.write(b)?;
        self.h.update(&b[..k]);
        self.n += k as u64;
        Ok(k)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

/// 層 (gzip の tar) を blobs に書く: (digest, 大きさ, diff_id)
fn write_layer(blobs: &str, entries: &[(String, Meta, Option<String>)], root: &str, owners: &BTreeMap<String, (u64, u64)>) -> io::Result<(String, u64, String)> {
    let tmp = format!("{}/layer.tmp", blobs);
    let file = Hash { w: fs::File::create(&tmp)?, h: Sha256::new(), n: 0 };
    let gz = flate2::GzBuilder::new().mtime(0).write(file, flate2::Compression::default());
    let mut b = tar::Builder::new(Hash { w: gz, h: Sha256::new(), n: 0 });
    for (p, m, data) in entries {
        let mut h = tar::Header::new_gnu();
        h.set_mode(m.mode);
        h.set_mtime(m.mtime);
        let (uid, gid) = owners.get(p).copied().unwrap_or((0, 0));
        h.set_uid(uid);
        h.set_gid(gid);
        match &m.kind {
            Kind::Dir => {
                h.set_entry_type(tar::EntryType::Directory);
                h.set_size(0);
                b.append_data(&mut h, format!("{}/", p), io::empty())?;
            }
            Kind::Link(to) => {
                h.set_entry_type(tar::EntryType::Symlink);
                h.set_size(0);
                b.append_link(&mut h, p, to)?;
            }
            Kind::File => {
                h.set_entry_type(tar::EntryType::Regular);
                match data {
                    Some(d) => {
                        h.set_size(d.len() as u64);
                        b.append_data(&mut h, p, d.as_bytes())?;
                    }
                    None => {
                        let f = fs::File::open(format!("{}/{}", root, p))?;
                        h.set_size(f.metadata()?.len());
                        b.append_data(&mut h, p, f)?;
                    }
                }
            }
        }
    }
    let inner = b.into_inner()?;
    let diff = hex(&inner.h.finalize());
    let mut file = inner.w.finish()?;
    file.flush()?;
    let (digest, size) = (hex(&file.h.finalize()), file.n);
    fs::rename(&tmp, format!("{}/{}", blobs, digest))?;
    Ok((digest, size, diff))
}

/// JSON を blobs に書く: (digest, 大きさ)
fn write_json(blobs: &str, v: &Value) -> io::Result<(String, u64)> {
    let b = serde_json::to_vec(v).map_err(io::Error::other)?;
    let d = hex(&Sha256::digest(&b));
    fs::write(format!("{}/{}", blobs, d), &b)?;
    Ok((d, b.len() as u64))
}

/// OCI layout のディレクトリを tar に (名前の順、時刻 t)
fn archive(dir: &str, out: &str, t: u64) -> io::Result<()> {
    let mut b = tar::Builder::new(fs::File::create(out)?);
    let mut paths = vec!["oci-layout".to_string(), "index.json".to_string(), "manifest.json".to_string(), "blobs".to_string(), "blobs/sha256".to_string()];
    let mut blobs: Vec<String> = fs::read_dir(format!("{}/blobs/sha256", dir))?.flatten().map(|e| format!("blobs/sha256/{}", e.file_name().to_string_lossy())).collect();
    blobs.sort();
    paths.extend(blobs);
    for p in paths {
        let full = format!("{}/{}", dir, p);
        let mut h = tar::Header::new_gnu();
        h.set_mtime(t);
        h.set_uid(0);
        h.set_gid(0);
        if fs::metadata(&full)?.is_dir() {
            h.set_entry_type(tar::EntryType::Directory);
            h.set_mode(0o755);
            h.set_size(0);
            b.append_data(&mut h, format!("{}/", p), io::empty())?;
        } else {
            let f = fs::File::open(&full)?;
            h.set_entry_type(tar::EntryType::Regular);
            h.set_mode(0o644);
            h.set_size(f.metadata()?.len());
            b.append_data(&mut h, &p, f)?;
        }
    }
    b.into_inner()?.flush()
}

/// docker での名前 (NAME:TAG)。タグに使えない文字 (版の + など) は _ に
fn docker_name(name: &str, version: &str) -> String {
    let tag: String = version.chars().map(|c| if c.is_ascii_alphanumeric() || "_.-".contains(c) { c } else { '_' }).take(128).collect();
    format!("{}:{}", name, tag)
}

/// docker save と同じ manifest.json。containerd の置き場でない docker load は index.json を見ずに、これだけを読む
fn docker_manifest(tagged: &str, manifest: &Value) -> Value {
    let blob = |d: &Value| format!("blobs/{}", d["digest"].as_str().unwrap_or("").replace(':', "/"));
    json!([{
        "Config": blob(&manifest["config"]),
        "RepoTags": [tagged],
        "Layers": manifest["layers"].as_array().into_iter().flatten().map(blob).collect::<Vec<_>>(),
    }])
}

pub fn main(args: &[String]) {
    match args.first().map(String::as_str) {
        Some("pull") => {
            if args.len() < 2 {
                die("usage: ap image pull NAME...");
            }
            for a in &args[1..] {
                pull(a).unwrap_or_else(|e| die(format!("pull {}: {}", a, e)));
            }
            return;
        }
        Some("ls") => return ls(),
        Some("rm") => {
            if args.len() < 2 {
                die("usage: ap image rm NAME...");
            }
            return rm(&args[1..]);
        }
        _ => {}
    }
    let (mut conf, mut out, mut def) = (CONF.to_string(), None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--conf" => conf = it.next().cloned().unwrap_or_else(|| die("--conf FILE")),
            "-o" => out = it.next().cloned(),
            a if a.starts_with('-') => die(format!("image: unknown option {}", a)),
            a => def = Some(a.to_string()),
        }
    }
    let Some(def) = def else { die("usage: ap image [--conf FILE] [-o OUT] DEF.json") };
    let mut d: Value = serde_json::from_str(&fs::read_to_string(&def).unwrap_or_else(|e| die(format!("{}: {}", def, e)))).unwrap_or_else(|e| die(format!("{}: {}", def, e)));
    // CPU ごとにちがうところ ("x86_64": {...}): 中のキーで置きかえる (config は、その中のキーごとに)
    if let Value::Object(over) = d[std::env::consts::ARCH].take() {
        for (k, v) in over {
            match (k.as_str(), v) {
                ("config", Value::Object(c)) => c.into_iter().for_each(|(k, v)| d["config"][k] = v),
                (_, v) => d[k] = v,
            }
        }
    }
    let strs = |k: &str| -> Vec<String> { d[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default() };
    let name = d["name"].as_str().unwrap_or_else(|| die(format!("{}: no name", def))).to_string();
    let (pkgs, files) = (strs("packages"), strs("files"));
    // install: パッケージをまるごと入れて、入れたことを記録する (builder: その中で ap -S が使える)
    let install = d["install"].as_bool().unwrap_or(false);
    // add: 自分のファイル ([{"from": DEF のところからのパス, "to": image の中のパス}])。いちばん上の層に入れ、ELF なら
    // 要るライブラリを packages からたどる
    let def_dir = std::path::Path::new(&def).parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let owner_of = |v: &Value, what: &str| -> Option<(u32, u32)> {
        let o = v.as_str()?;
        let (u, g) = o.split_once(':').unwrap_or((o, o));
        match (u.parse(), g.parse()) {
            (Ok(u), Ok(g)) => Some((u, g)),
            _ => die(format!("{}: {}: bad owner {}", def, what, o)),
        }
    };
    let mode_of = |v: &Value, what: &str| -> Option<u32> {
        v.as_str().map(|m| u32::from_str_radix(m, 8).map(|m| m & 0o7777).unwrap_or_else(|_| die(format!("{}: {}: bad mode {}", def, what, m))))
    };
    let adds: Vec<(std::path::PathBuf, String, Option<(u32, u32)>, Option<u32>)> = d["add"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            let (Some(from), Some(to)) = (a["from"].as_str(), a["to"].as_str()) else { die(format!("{}: add needs from and to", def)) };
            if !to.starts_with('/') {
                die(format!("{}: add: {} is not an absolute path", def, to));
            }
            (def_dir.join(from), to.to_string(), owner_of(&a["owner"], "add"), mode_of(&a["mode"], "add"))
        })
        .collect();
    // dirs: 持ち主と mode を決めた空のディレクトリ (いちばん上の層に)
    let dirs: Vec<(String, u32, u32, u32)> = d["dirs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| {
            let Some(path) = x["path"].as_str().filter(|p| p.starts_with('/') && norm(p) != "") else { die(format!("{}: dirs needs an absolute path", def)) };
            let (u, g) = owner_of(&x["owner"], "dirs").unwrap_or((0, 0));
            (norm(path), mode_of(&x["mode"], "dirs").unwrap_or(0o755), u, g)
        })
        .collect();
    if pkgs.is_empty() && adds.is_empty() && dirs.is_empty() {
        die(format!("{}: no packages", def));
    }
    let repos = parse_conf(&conf);
    if repos.is_empty() {
        die(format!("image: no repositories in {}", conf));
    }

    // 同期データベース (いつも取りなおす: 小さいので)。取れないリポジトリは -Sy と同じく知らせて飛ばす
    // (足りないパッケージは closure が言う)
    let mut sync: BTreeMap<String, (usize, Desc)> = BTreeMap::new();
    for (i, r) in repos.iter().enumerate() {
        match r.fetch_db() {
            Ok((b, _)) => {
                for (n, desc) in read_db(b) {
                    sync.entry(n).or_insert((i, desc));
                }
            }
            Err(e) => eprintln!("warning: image: {}: {}", r.name, e),
        }
    }
    let order = closure(&pkgs, &sync);
    let cache = place::cache("pkg").to_string_lossy().into_owned();
    let work = format!("{}/image-{}", cache, std::process::id());
    let root = format!("{}/root", work);
    fs::create_dir_all(&root).unwrap_or_else(|e| die(format!("{}: {}", root, e)));

    // 取ってきて広げる (層 1 から: パッケージの順)
    let mut meta: BTreeMap<String, Meta> = BTreeMap::new();
    let mut built = 0u64;
    let mut infos: Vec<Pkg> = vec![];
    for (k, n) in order.iter().enumerate() {
        let (ri, desc) = &sync[n];
        let (file, want) = (get(desc, "FILENAME"), get(desc, "SHA256SUM"));
        built = built.max(get(desc, "BUILDDATE").parse().unwrap_or(0));
        let sys = format!("{}/{}", CACHE, file);
        let mine = format!("{}/{}", cache, file);
        let ok = |p: &str| !want.is_empty() && sha256_file(p).is_ok_and(|h| h == want);
        let path = if ok(&sys) {
            sys
        } else {
            if !ok(&mine) {
                println!("fetch: {}", file);
                fetch_pkg(&repos[*ri], file, want, &mine, &mut |_, _| {}).unwrap_or_else(|e| die(format!("{}: {}", file, e)));
            }
            mine
        };
        infos.push(extract(&path, &root, k + 1, &mut meta).unwrap_or_else(|e| die(format!("{}: {}", file, e))));
    }
    // 時刻: SOURCE_DATE_EPOCH があればそれ (reproducible-builds.org と同じ)
    if let Some(t) = std::env::var("SOURCE_DATE_EPOCH").ok().and_then(|v| v.parse().ok()) {
        built = t;
    }
    // add (層は packages のあと)。持ち主は 0、mode は実行できるものは 0755、ほかは 0644 (作ったマシンの umask に
    // よらない)、時刻は built
    let add_layer = order.len() + 1;
    for (from, to, _, mode) in &adds {
        let to = norm(to);
        copy_add(from, &to, &root, add_layer, built, &mut meta).unwrap_or_else(|e| die(format!("add {}: {}", from.display(), e)));
        // mode: 写したものみな (リンクはそのまま)
        if let Some(mode) = mode {
            let sub = format!("{}/", to);
            for (_, m) in meta.range_mut(to.clone()..).take_while(|(p, _)| p.starts_with(&to)).filter(|(p, _)| **p == to || p.starts_with(&sub)) {
                if !matches!(m.kind, Kind::Link(_)) {
                    m.mode = *mode;
                }
            }
        }
    }

    // 土台 (層 0): ユーザー、os-release、/tmp、家、/lib → usr/lib (aios のローダーは /lib/ld-musl-aarch64.so.1)。
    // 時刻は 0 (どの image でも同じ層: 分けあえる)
    let dir = |mode| Meta { kind: Kind::Dir, mode, mtime: 0, layer: 0 };
    let file = Meta { kind: Kind::File, mode: 0o644, mtime: 0, layer: 0 };
    let mut base: Vec<(String, Meta, Option<String>)> = if install { vec![] } else { vec![
        ("etc".into(), dir(0o755), None),
        ("etc/group".into(), file.clone(), Some("root:x:0:\ntty:x:5:\nnobody:x:65534:\nnonroot:x:65532:\n".into())),
        ("etc/os-release".into(), file.clone(), Some("NAME=\"aios\"\nID=aios\nPRETTY_NAME=\"aios (distroless)\"\nHOME_URL=\"https://git.syui.ai/ai/os\"\n".into())),
        (
            "etc/passwd".into(),
            file.clone(),
            Some("root:x:0:0:root:/root:/sbin/nologin\nnobody:x:65534:65534:nobody:/nonexistent:/sbin/nologin\nnonroot:x:65532:65532:nonroot:/home/nonroot:/sbin/nologin\n".into()),
        ),
        ("home".into(), dir(0o755), None),
        ("home/nonroot".into(), dir(0o700), None),
        ("lib".into(), Meta { kind: Kind::Link("usr/lib".into()), mode: 0o777, mtime: 0, layer: 0 }, None),
        ("root".into(), dir(0o700), None),
        ("tmp".into(), dir(0o1777), None),
        ("usr".into(), dir(0o755), None),
        ("usr/lib".into(), dir(0o755), None),
    ] };
    for (p, m, _) in &base {
        if !meta.contains_key(p) || p == "lib" {
            meta.insert(p.clone(), m.clone());
        }
    }

    // 入れるものを選ぶ
    let exclude = strs("exclude").iter().map(|p| norm(p)).collect();
    let mut img = Image { root: root.clone(), meta, want: BTreeSet::new(), seen: BTreeSet::new(), exclude };
    // install: パッケージをまるごと (ap -S で入れたのと同じ根)
    if install {
        img.want = img.meta.keys().cloned().collect();
    }
    for f in &files {
        img.add(f, "files");
    }
    for (_, to, _, _) in &adds {
        img.add(to, "add");
    }
    // 入れたファイルのパッケージの usr/share/licenses
    let used: BTreeSet<usize> = img.want.iter().filter_map(|p| img.meta.get(p).map(|m| m.layer)).collect();
    for (k, n) in order.iter().enumerate() {
        let lic = format!("usr/share/licenses/{}", n);
        if used.contains(&(k + 1)) && img.meta.get(&lic).is_some_and(|m| m.layer == k + 1) {
            img.add(&format!("/{}", lic), "license");
        }
    }

    // 層ごとに: 入れるものと、その親のディレクトリ (土台にあるものは土台に)
    let mut layers: Vec<Vec<(String, Meta, Option<String>)>> = vec![vec![]; order.len() + 2];
    let base_paths: BTreeSet<String> = base.iter().map(|(p, _, _)| p.clone()).collect();
    for p in &img.want {
        if base_paths.contains(p) {
            continue;
        }
        let m = img.meta[p].clone();
        let l = m.layer;
        let mut q = parent(p).to_string();
        while !q.is_empty() {
            if !base_paths.contains(&q) && !layers[l].iter().any(|(x, _, _)| *x == q) {
                let dm = img.meta.get(&q).filter(|m| matches!(m.kind, Kind::Dir)).cloned().unwrap_or(Meta { kind: Kind::Dir, mode: 0o755, mtime: m.mtime, layer: l });
                layers[l].push((q.clone(), dm, None));
            }
            q = parent(&q).to_string();
        }
        layers[l].push((p.clone(), m, None));
    }
    layers[0].append(&mut base);
    // 持ち主: nonroot の家と dirs のもの (ほかは 0)
    let mut owners: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    owners.insert("home/nonroot".into(), (NONROOT as u64, NONROOT as u64));
    for (_, to, owner, _) in &adds {
        let Some((u, g)) = owner else { continue };
        let to = norm(to);
        for p in layers[add_layer].iter().map(|(p, _, _)| p).filter(|p| **p == to || p.starts_with(&format!("{}/", to))) {
            owners.insert(p.clone(), (*u as u64, *g as u64));
        }
    }
    for (p, mode, uid, gid) in &dirs {
        let mut q = parent(p).to_string();
        while !q.is_empty() {
            if !base_paths.contains(&q) && !layers[add_layer].iter().any(|(x, _, _)| *x == q) {
                let dm = img.meta.get(&q).filter(|m| matches!(m.kind, Kind::Dir)).cloned().unwrap_or(Meta { kind: Kind::Dir, mode: 0o755, mtime: built, layer: add_layer });
                layers[add_layer].push((q.clone(), dm, None));
            }
            q = parent(&q).to_string();
        }
        layers[add_layer].retain(|(x, _, _)| x != p);
        layers[add_layer].push((p.clone(), Meta { kind: Kind::Dir, mode: *mode, mtime: built, layer: add_layer }, None));
        owners.insert(p.clone(), (*uid as u64, *gid as u64));
    }
    // install: 入れたことの記録 (aipkg の /var/lib/aipkg/local/NAME-VER の desc、files、install) を、そのパッケージの層に。
    // aipkg の install と同じ形 (INSTALLDATE は image の時刻、REASON は packages に書いたものが 0、依存は 1、BACKUP は
    // 「パス<TAB>sha256」)。これで image の中の ap -S は、入っているものを入れなおさない
    if install {
        for (k, (n, pk)) in order.iter().zip(&infos).enumerate() {
            let l = k + 1;
            let mut d = parse_pkginfo(&pk.info);
            let ver = get(&d, "VERSION").to_string();
            d.insert("INSTALLDATE".into(), vec![built.to_string()]);
            d.insert("REASON".into(), vec![if pkgs.contains(n) { "0" } else { "1" }.to_string()]);
            let backup: Vec<String> = list(&d, "BACKUP").iter().filter_map(|b| sha256_file(&format!("{}/{}", root, b)).ok().map(|h| format!("{}\t{}", b, h))).collect();
            d.remove("BACKUP");
            if !backup.is_empty() {
                d.insert("BACKUP".into(), backup);
            }
            let mut fl = Desc::new();
            fl.insert("FILES".into(), pk.files.clone());
            let dir = format!("var/lib/aipkg/local/{}-{}", n, ver);
            let file = |data: String| (Meta { kind: Kind::File, mode: 0o644, mtime: built, layer: l }, Some(data));
            let mut add = vec![(format!("{}/desc", dir), file(write_desc(&d))), (format!("{}/files", dir), file(write_desc(&fl)))];
            if let Some(i) = &pk.install {
                add.push((format!("{}/install", dir), file(i.clone())));
            }
            let mut q = dir.clone();
            while !q.is_empty() {
                if !layers[l].iter().any(|(x, _, _)| *x == q) {
                    let dm = img.meta.get(&q).filter(|m| matches!(m.kind, Kind::Dir)).cloned().unwrap_or(Meta { kind: Kind::Dir, mode: 0o755, mtime: built, layer: l });
                    layers[l].push((q.clone(), dm, None));
                }
                q = parent(&q).to_string();
            }
            for (p, (m, data)) in add {
                layers[l].push((p, m, data));
            }
        }
    }
    // install: /etc/resolv.conf は aios の OS では /proc/net/pnp (DHCP の DNS) へのリンク。container では docker や podman が
    // ファイルとして bind する (リンクの先がないと runc が起こせない) ので、空のふつうのファイルに (Docker の init の層と
    // 同じ。中身はじかに書く: リンクをたどると、作るマシンの /proc/net/pnp が入る)
    if install {
        for l in layers.iter_mut() {
            for e in l.iter_mut().filter(|e| e.0 == "etc/resolv.conf" && matches!(e.1.kind, Kind::Link(_))) {
                e.1 = Meta { kind: Kind::File, mode: 0o644, mtime: e.1.mtime, layer: e.1.layer };
                e.2 = Some(String::new());
            }
        }
    }
    for l in layers.iter_mut() {
        l.sort_by(|a, b| a.0.cmp(&b.0));
        l.dedup_by(|a, b| a.0 == b.0);
    }

    // OCI layout
    let layout = format!("{}/oci", work);
    let blobs = format!("{}/blobs/sha256", layout);
    fs::create_dir_all(&blobs).unwrap_or_else(|e| die(e));
    let created = aikit_date::rfc3339(built);
    let (mut descs, mut diffs, mut history, mut names) = (vec![], vec![], vec![], vec![]);
    for (k, l) in layers.iter().enumerate() {
        if l.is_empty() {
            continue;
        }
        let what = if k == 0 {
            "aios base (users, os-release, /tmp)".to_string()
        } else if k == add_layer {
            "add".to_string()
        } else {
            format!("{} {}", order[k - 1], get(&sync[&order[k - 1]].1, "VERSION"))
        };
        let (digest, size, diff) = write_layer(&blobs, l, &root, &owners).unwrap_or_else(|e| die(format!("image: layer {}: {}", what, e)));
        let mut desc = json!({"mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": format!("sha256:{}", digest), "size": size});
        if k > 0 && k != add_layer {
            desc["annotations"] = json!({"ai.syui.os.pkg": what});
            names.push(what.replace(' ', "="));
        }
        println!("layer: {} ({} files, {} KiB)", what, l.iter().filter(|(_, m, _)| matches!(m.kind, Kind::File)).count(), size / 1024);
        descs.push(desc);
        diffs.push(format!("sha256:{}", diff));
        history.push(json!({"created": created, "created_by": format!("ap image: {}", what)}));
    }
    // 版 (タグ): DEF の version か、packages のはじめのものの版 (pkgrel と epoch をのぞく)
    let version = match d["version"].as_str() {
        Some(v) => v.to_string(),
        None if pkgs.is_empty() => "latest".to_string(),
        None => {
            let v = get(&sync[&provider(&sync, &pkgs[0])].1, "VERSION").rsplit_once('-').map_or("", |(v, _)| v).to_string();
            v.split_once(':').map_or(v.as_str(), |(_, v)| v).to_string()
        }
    };
    // 中身の名前と出どころ (docker inspect の Labels。ghcr.io は source でリポジトリにつなぐ)。DEF の config.Labels が勝つ
    let source = "https://github.com/syui/aios";
    let about = d.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let mut labels = json!({
        "org.opencontainers.image.title": name,
        "org.opencontainers.image.version": version,
        "org.opencontainers.image.source": source,
    });
    if !about.is_empty() {
        labels["org.opencontainers.image.description"] = json!(about);
    }
    let mut cfg = d.get("config").cloned().unwrap_or(json!({}));
    if let (Some(l), Some(c)) = (labels.as_object_mut(), cfg.as_object_mut()) {
        if let Some(mine) = c.get("Labels").and_then(|v| v.as_object()) {
            l.extend(mine.clone());
        }
        c.insert("Labels".into(), labels);
    }
    let config = json!({
        "architecture": ocistore::ARCH,
        "os": "linux",
        "created": created,
        "config": cfg,
        "rootfs": {"type": "layers", "diff_ids": diffs},
        "history": history,
    });
    let (cd, cs) = write_json(&blobs, &config).unwrap_or_else(|e| die(e));
    let mut manifest = json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {"mediaType": "application/vnd.oci.image.config.v1+json", "digest": format!("sha256:{}", cd), "size": cs},
        "layers": descs,
        "annotations": {
            "org.opencontainers.image.title": name,
            "org.opencontainers.image.version": version,
            "org.opencontainers.image.created": created,
            "org.opencontainers.image.source": source,
            "ai.syui.os.pkg": names.join(" "),
        },
    });
    if !about.is_empty() {
        manifest["annotations"]["org.opencontainers.image.description"] = json!(about);
    }
    let (md, ms) = write_json(&blobs, &manifest).unwrap_or_else(|e| die(e));
    let tagged = docker_name(&name, &version);
    let index = json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.index.v1+json",
        "manifests": [{
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "digest": format!("sha256:{}", md),
            "size": ms,
            "platform": {"architecture": ocistore::ARCH, "os": "linux"},
            "annotations": {"org.opencontainers.image.ref.name": version, (ocistore::DOCKER_NAME): Ref::parse(&tagged).full()},
        }],
    });
    fs::write(format!("{}/index.json", layout), serde_json::to_vec(&index).unwrap()).unwrap_or_else(|e| die(e));
    fs::write(format!("{}/oci-layout", layout), b"{\"imageLayoutVersion\":\"1.0.0\"}").unwrap_or_else(|e| die(e));

    let out = out.unwrap_or_else(|| format!("{}.tar", name));
    if out.ends_with(".tar") {
        fs::write(format!("{}/manifest.json", layout), serde_json::to_vec(&docker_manifest(&tagged, &manifest)).unwrap()).unwrap_or_else(|e| die(e));
        archive(&layout, &out, built).unwrap_or_else(|e| die(format!("{}: {}", out, e)));
    } else {
        let _ = fs::remove_dir_all(&out);
        move_dir(layout.as_ref(), out.as_ref()).unwrap_or_else(|e| die(format!("{}: {}", out, e)));
    }
    let _ = fs::remove_dir_all(&work);
    println!("image: {}:{} sha256:{} ({})", name, version, md, out);
}

/// 名前をかえて置く。ちがうディスクへ (EXDEV) なら写す (中はディレクトリとふつうのファイルだけ)
fn move_dir(from: &std::path::Path, to: &std::path::Path) -> io::Result<()> {
    fn copy(from: &std::path::Path, to: &std::path::Path) -> io::Result<()> {
        fs::create_dir(to)?;
        for e in fs::read_dir(from)? {
            let e = e?;
            let to = to.join(e.file_name());
            if e.file_type()?.is_dir() {
                copy(&e.path(), &to)?;
            } else {
                fs::copy(e.path(), &to)?;
            }
        }
        Ok(())
    }
    match fs::rename(from, to) {
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => copy(from, to),
        r => r,
    }
}

// ---- registry (ap image pull) ----
// OCI の distribution の API (GET /v2/NAME/manifests/TAG と /v2/NAME/blobs/DIGEST) で、名前のない人として
// (401 なら WWW-Authenticate の Bearer の realm から token を取る: ghcr.io も Docker Hub も)。index (いくつもの CPU の
// もの) なら linux のこの機械のものを。blob は sha256 をたしかめてから置き場 (ocistore) へ

const ACCEPT: &str = "application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.docker.distribution.manifest.v2+json";

struct Registry {
    base: String,
    auth: Option<String>,
}

fn header<'a>(h: &'a crate::http::Headers, k: &str) -> Option<&'a str> {
    h.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str())
}

/// Bearer realm="...",service="...",scope="..." の組
fn auth_params(www: &str) -> Option<BTreeMap<String, String>> {
    let rest = www.strip_prefix("Bearer ").or_else(|| www.strip_prefix("bearer "))?;
    let mut out = BTreeMap::new();
    let mut s = rest.trim();
    while !s.is_empty() {
        let (k, v) = s.split_once('=')?;
        let v = v.trim_start();
        let (val, next) = if let Some(q) = v.strip_prefix('"') {
            let end = q.find('"')?;
            (&q[..end], &q[end + 1..])
        } else {
            let end = v.find(',').unwrap_or(v.len());
            (&v[..end], &v[end..])
        };
        out.insert(k.trim().to_ascii_lowercase(), val.to_string());
        s = next.trim_start_matches(|c: char| c == ',' || c.is_whitespace());
    }
    Some(out)
}

impl Registry {
    fn headers(&self, accept: &str) -> Vec<(String, String)> {
        let mut h = vec![("Accept".to_string(), accept.to_string())];
        if let Some(a) = &self.auth {
            h.push(("Authorization".to_string(), a.clone()));
        }
        h
    }

    fn get(&mut self, path: &str, accept: &str) -> io::Result<(u16, crate::http::Headers, Vec<u8>)> {
        let url = format!("{}{}", self.base, path);
        let (code, h, b) = crate::http::get_with(&url, Some(crate::tls::connect), &self.headers(accept))?;
        if code == 401 && self.auth.is_none() {
            let www = header(&h, "www-authenticate").ok_or_else(|| io::Error::other("401 without WWW-Authenticate"))?.to_string();
            self.login(&www)?;
            return self.get(path, accept);
        }
        Ok((code, h, b))
    }

    /// 名前のない人の token (pull だけ)
    fn login(&mut self, www: &str) -> io::Result<()> {
        let p = auth_params(www).ok_or_else(|| io::Error::other(format!("unsupported auth: {}", www)))?;
        let realm = p.get("realm").ok_or_else(|| io::Error::other("no realm"))?;
        let mut q = vec![];
        for k in ["service", "scope"] {
            if let Some(v) = p.get(k) {
                q.push(format!("{}={}", k, v.replace(' ', "%20")));
            }
        }
        let url = if q.is_empty() { realm.clone() } else { format!("{}{}{}", realm, if realm.contains('?') { '&' } else { '?' }, q.join("&")) };
        let b = crate::http::get(&url, Some(crate::tls::connect))?;
        let v: Value = serde_json::from_slice(&b).map_err(|e| io::Error::other(format!("token: {}", e)))?;
        let t = v["token"].as_str().or_else(|| v["access_token"].as_str()).ok_or_else(|| io::Error::other("token: none"))?;
        self.auth = Some(format!("Bearer {}", t));
        Ok(())
    }

    /// manifest (か index) を取る: (中身, mediaType, digest)。digest で取るものは中身の sha256 とくらべる
    fn manifest(&mut self, reference: &str) -> io::Result<(Vec<u8>, String, String)> {
        let (code, h, b) = self.get(&format!("/manifests/{}", reference), ACCEPT)?;
        if code != 200 {
            return Err(io::Error::other(format!("manifest {}: HTTP {} {}", reference, code, String::from_utf8_lossy(&b[..b.len().min(200)]).trim())));
        }
        let digest = format!("sha256:{}", ocistore::sha256(&b));
        if reference.starts_with("sha256:") && reference != digest {
            return Err(io::Error::other(format!("manifest {}: sha256 mismatch ({})", reference, digest)));
        }
        let v: Value = serde_json::from_slice(&b).map_err(|e| io::Error::other(format!("manifest: {}", e)))?;
        let media = v["mediaType"].as_str().map(String::from).or_else(|| header(&h, "content-type").map(|c| c.split(';').next().unwrap_or("").trim().to_string())).unwrap_or_default();
        Ok((b, media, digest))
    }
}

/// ap image pull NAME: 置き場に入れて、名前をつける
fn pull(name: &str) -> io::Result<()> {
    let r = Ref::parse(name);
    let st = ocistore::store();
    let mut reg = Registry { base: format!("https://{}/v2/{}", r.host(), r.repo), auth: None };
    println!("pull: {}", r.full());
    let (body, media, top) = reg.manifest(&r.tag)?;
    st.put(&body)?;
    let top_desc = json!({"mediaType": media, "digest": top, "size": body.len()});
    let v: Value = serde_json::from_slice(&body).map_err(|e| io::Error::other(e.to_string()))?;
    let (m, md) = if ocistore::is_index(&v, &media) {
        let d = ocistore::pick(&v).ok_or_else(|| io::Error::other(format!("no linux/{} image", ocistore::ARCH)))?;
        let d = d["digest"].as_str().ok_or_else(|| io::Error::other("no digest"))?.to_string();
        let (b, _, got) = reg.manifest(&d)?;
        st.put(&b)?;
        (serde_json::from_slice::<Value>(&b).map_err(|e| io::Error::other(e.to_string()))?, got)
    } else {
        (v, top.clone())
    };
    let mut blobs = vec![m["config"].clone()];
    blobs.extend(m["layers"].as_array().cloned().unwrap_or_default());
    let n = blobs.len();
    for (i, b) in blobs.iter().enumerate() {
        let d = b["digest"].as_str().ok_or_else(|| io::Error::other("blob without digest"))?;
        let size = b["size"].as_u64().unwrap_or(0);
        if st.has(d) {
            continue;
        }
        let what = if i == 0 { "config".to_string() } else { format!("layer {}/{}", i, n - 1) };
        println!("pull: {} {} ({} KiB)", what, d.get(..19).unwrap_or(d), size / 1024);
        let dst = st.blob(d)?;
        fs::create_dir_all(dst.parent().unwrap())?;
        let tmp = dst.with_extension(format!("tmp-{}", std::process::id()));
        crate::http::download_with(&format!("{}/blobs/{}", reg.base, d), Some(crate::tls::connect), &reg.headers("*/*"), tmp.to_str().unwrap(), &mut |_, _| {})?;
        st.put_file(&tmp, d)?;
    }
    st.tag(&r.full(), top_desc)?;
    println!("pulled: {} {}{}", r.full(), md, if md != top { format!(" (index {})", top) } else { String::new() });
    Ok(())
}

/// ap image ls: 置き場の名前と digest と層の大きさ
fn ls() {
    let st = ocistore::store();
    for (name, d) in ocistore::list(&st) {
        let size = ocistore::manifest(&st, &json!({"digest": d})).ok().map(|(m, _)| m["layers"].as_array().map_or(0, |l| l.iter().filter_map(|x| x["size"].as_u64()).sum::<u64>()));
        let size = size.map_or("?".to_string(), |s| format!("{:.1} MB", s as f64 / 1e6));
        println!("{:<50} {} {}", name, d.get(7..19).unwrap_or(&d), size);
    }
}

/// ap image rm NAME...: 名前を消し、どの名前からも使われなくなった blob と、ひろげた根を消す
fn rm(names: &[String]) {
    let st = ocistore::store();
    for n in names {
        let full = Ref::parse(n).full();
        let name = if st.find(n).is_some() { n.clone() } else { full };
        let Some(_) = st.find(&name) else { die(format!("rm: {}: no such image", n)) };
        let mut idx = st.index();
        if let Some(list) = idx["manifests"].as_array_mut() {
            list.retain(|m| m["annotations"]["org.opencontainers.image.ref.name"].as_str() != Some(name.as_str()));
        }
        fs::write(st.dir.join("index.json"), serde_json::to_vec(&idx).unwrap()).unwrap_or_else(|e| die(e));
        println!("untagged: {}", name);
    }
    // のこった名前から届く blob
    let mut keep: BTreeSet<String> = BTreeSet::new();
    let mut roots = BTreeSet::new();
    for (_, d) in ocistore::list(&st) {
        keep.insert(d.clone());
        if let Ok(v) = st.read_json(&d) {
            for m in v["manifests"].as_array().into_iter().flatten() {
                keep.extend(m["digest"].as_str().map(String::from));
            }
        }
        if let Ok((m, md)) = ocistore::manifest(&st, &json!({"digest": d})) {
            keep.insert(md.clone());
            roots.insert(md[7..].to_string());
            keep.extend(m["config"]["digest"].as_str().map(String::from));
            keep.extend(m["layers"].as_array().into_iter().flatten().filter_map(|l| l["digest"].as_str().map(String::from)));
        }
    }
    let mut freed = 0u64;
    for e in fs::read_dir(st.dir.join("blobs/sha256")).into_iter().flatten().flatten() {
        let d = format!("sha256:{}", e.file_name().to_string_lossy());
        if !keep.contains(&d) {
            freed += e.metadata().map_or(0, |m| m.len());
            let _ = fs::remove_file(e.path());
        }
    }
    for e in fs::read_dir(ocistore::roots()).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if !roots.contains(&n) {
            let _ = ocistore::remove_all(&e.path());
        }
    }
    println!("freed {:.1} MB", freed as f64 / 1e6);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_names() {
        assert_eq!(docker_name("at-chat", "latest"), "at-chat:latest");
        assert_eq!(docker_name("aios-cc", "16.2.1+r23+gd56"), "aios-cc:16.2.1_r23_gd56");
        assert_eq!(Ref::parse(&docker_name("at-chat", "latest")).full(), "docker.io/library/at-chat:latest");
        assert_eq!(Ref::parse(&docker_name("ghcr.io/syui/aios", "1.2")).full(), "ghcr.io/syui/aios:1.2");
    }

    #[test]
    fn docker_save_manifest() {
        let m = json!({"config": {"digest": "sha256:aa"}, "layers": [{"digest": "sha256:bb"}, {"digest": "sha256:cc"}]});
        assert_eq!(docker_manifest("x:1", &m), json!([{"Config": "blobs/sha256/aa", "RepoTags": ["x:1"], "Layers": ["blobs/sha256/bb", "blobs/sha256/cc"]}]));
    }
}
