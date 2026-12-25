// ファイルを書きかえる。となりに作って、中身をディスクまで書いてから名前を入れかえる: いっぱいのディスクや途中の電源断でも、
// 前のままか、新しいものかのどちらかになる (std の fs::write は、はじめに空にしてから書く)
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, fchown};
use std::path::Path;

/// path の中身を data に。own は (mode, uid, gid) で、None なら前のファイルのもの (なければふつうに作る)。リンクなら、その先を
pub fn put(path: &str, data: impl AsRef<[u8]>, own: Option<(u32, u32, u32)>) -> io::Result<()> {
    let real = match fs::canonicalize(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        r => r.unwrap_or_else(|_| path.into()),
    };
    let old = fs::metadata(&real).ok().map(|m| (m.mode() & 0o7777, m.uid(), m.gid()));
    let name = real.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let dir = real.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let tmp = dir.join(format!(".{}.{}.new", name, std::process::id()));
    let _ = fs::remove_file(&tmp);
    let r = (|| {
        // 中身より先に、見えてよい人だけに
        let first = own.or(old).map_or(0o666, |o| o.0 & 0o700);
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(first).open(&tmp)?;
        f.write_all(data.as_ref())?;
        if let Some((mode, uid, gid)) = own.or(old) {
            // 前の持ち主にできないとき (root でない) は、自分のものに
            let c = fchown(&f, Some(uid), Some(gid));
            if own.is_some() {
                c?;
            }
            f.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        f.sync_all()?;
        fs::rename(&tmp, &real)
    })();
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
        return r;
    }
    // 名前の入れかえも (できないファイルシステムなら、そのまま)
    let _ = fs::File::open(dir).and_then(|d| d.sync_all());
    Ok(())
}
