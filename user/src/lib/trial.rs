#![allow(dead_code)] // aios、aiosd、aipkg で使うものが違う
// 新しいカーネルを 1 回だけ試す (systemd-boot と同じ boot counting。doc/tools.md の「改造」): 新しいものは /boot/Image.new に
// 置き、試す entry (aios-new+1.conf) を作る。それで起動できれば aiosd が /boot/Image にし、できなければ前のものに戻る。
// 置くのは aiosd (aios install kernel) と aipkg (aikernel のパッケージを上げたとき)、起動のあとを決めるのは aiosd
mod file;
use std::fs;

/// 起動の一覧 (systemd-boot と同じ entry)
pub const ENTRIES: &str = "/boot/loader/entries";
pub const IMAGE: &str = "/boot/Image";
pub const PREV: &str = "/boot/Image.prev";
/// 試している新しいカーネル。entry は aios-new+LEFT-DONE.conf (entry())
pub const NEW: &str = "/boot/Image.new";
const PREV_ENTRY: &str = "/boot/loader/entries/prev-aios.conf";
/// 新しいカーネルを試す回数 (ローダーが起動のたびに名前の LEFT を減らし、0 になった entry はうしろに並ぶ)
const TRIES: u32 = 1;
/// 試すときだけ足すもの。aios.new=1 は aiosd が見分けるため。ほかは、だれも電源を入れなおさなくても戻れるように: 落ちたら
/// (panic) 10 秒で、大きなロックを放さない CPU があれば落ちたことにして、aiosd まで 5 分で来なければ番犬 (/dev/watchdog) が
/// 起こしなおす。起動できたら aiosd がもとにもどす (settle)。aios.conf に同じ名前があれば、先に書いてあるそちらが効く
const OPTIONS: &str = "aios.new=1 panic=10 softlockup_panic=1 softdog.soft_active_on_boot=1 softdog.soft_margin=300 softdog.soft_panic=1";
/// 数える entry のわかるローダーの印 (中の字): 数えの付いた entry が読めなかったときの aiboot のもの、systemd-boot の .sdmagic
const LOADERS: [&[u8]; 2] = [b"aios.fallback_why=", b"LoaderInfo: systemd-boot"];

/// 試している新しいカーネルの entry (systemd-boot と aiboot が起動のたびに名前の数を進める): ファイルの名前と、残りと済んだ
/// 回数 (数えの名前でなければ None)
pub fn entry() -> Option<(String, Option<(u64, u64)>)> {
    let mut names: Vec<String> = fs::read_dir(ENTRIES).ok()?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names.into_iter().find_map(|n| {
        let lower = n.to_ascii_lowercase();
        let stem = lower.strip_suffix(".conf")?;
        if stem == "aios-new" {
            return Some((n, None));
        }
        let rest = stem.strip_prefix("aios-new+")?;
        let tries = match rest.split_once('-') {
            Some((l, d)) => (l.parse().ok()?, d.parse().ok()?),
            None => (rest.parse().ok()?, 0),
        };
        Some((n, Some(tries)))
    })
}

/// この機械で試せるか。試せないときは、わけ (試すつもりで置いても、読むものがなければ、新しいカーネルは使われないまま)
pub fn can() -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    if fs::metadata("/sys/firmware/efi").is_err() {
        return Err("this machine was not started by UEFI".into());
    }
    let dev = |p: &str| fs::metadata(p).map(|m| m.dev()).ok();
    if dev("/boot").is_none() || dev("/boot") == dev("/") {
        return Err("/boot is not the EFI system partition".into());
    }
    let conf = fs::read_to_string(format!("{}/aios.conf", ENTRIES)).unwrap_or_default();
    if !boots_image(&conf) {
        return Err(format!("{}/aios.conf does not start /Image", ENTRIES));
    }
    if !picks_new(&fs::read_to_string("/boot/loader/loader.conf").unwrap_or_default()) {
        return Err("/boot/loader/loader.conf has a default that is not aios".into());
    }
    let efi = if cfg!(target_arch = "x86_64") { ["BOOT/BOOTX64.EFI", "systemd/systemd-bootx64.efi"] } else { ["BOOT/BOOTAA64.EFI", "systemd/systemd-bootaa64.efi"] };
    if !efi.iter().any(|f| fs::read(format!("/boot/EFI/{}", f)).is_ok_and(|b| counts(&b))) {
        return Err("the boot loader does not count boots (aiboot and systemd-boot do; sudo ap -S aiboot)".into());
    }
    // 起動できたと言うのは aiosd。いなければ、よいカーネルでも次の起動で前のものに戻ってしまう
    if std::os::unix::net::UnixStream::connect("/run/aiosd.sock").is_err() {
        return Err("aiosd is not running, and it is what keeps a kernel that boots".into());
    }
    Ok(())
}

/// entry が /Image を起動するか
fn boots_image(conf: &str) -> bool {
    conf.lines().any(|l| {
        let mut w = l.split_whitespace();
        w.next() == Some("linux") && w.next().is_some_and(|p| p.trim_start_matches('/') == "Image")
    })
}

/// loader.conf の default が、試す entry (aios-new) に当たるか。なければ一覧の先頭 (sort-key のある、残りのあるもの)
fn picks_new(conf: &str) -> bool {
    conf.lines().filter_map(|l| l.trim().strip_prefix("default")).filter(|r| r.starts_with([' ', '\t'])).all(|r| {
        let pat = r.trim().to_ascii_lowercase();
        glob(&pat, "aios-new.conf") || glob(&pat, "aios-new")
    })
}

/// `*` だけの glob (aiboot と同じ)
fn glob(pat: &str, s: &str) -> bool {
    match pat.split_once('*') {
        None => pat == s,
        Some((a, b)) => s.strip_prefix(a).is_some_and(|rest| (0..=rest.len()).any(|i| rest.is_char_boundary(i) && glob(b, &rest[i..]))),
    }
}

/// 数える entry のわかるローダーか
fn counts(efi: &[u8]) -> bool {
    LOADERS.iter().any(|m| efi.windows(m.len()).any(|w| w == *m))
}

/// 新しいカーネル (size バイト) を置く場所をあける: 前に試していたものを消し、それでも足りなければ、前のカーネル
/// (/boot/Image.prev) も (/boot/Image は、いま動いているか、動くとわかっているもの)
pub fn make_room(size: u64) {
    cancel();
    if free() < size + (1 << 20) && fs::remove_file(PREV).is_ok() {
        let _ = fs::remove_file(PREV_ENTRY);
    }
}

fn free() -> u64 {
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c"/boot".as_ptr(), &mut s) } != 0 {
        return u64::MAX;
    }
    s.f_bavail as u64 * s.f_frsize as u64
}

/// /boot/Image.new を試す entry を作る。その名前
pub fn stage() -> Result<String, String> {
    let name = format!("aios-new+{}.conf", TRIES);
    // sort-key があるので、残りがあるあいだは一覧の先頭 (default の aios* に当たる)。options は今の aios.conf と同じに
    let text = new_entry(&options("aios.conf"));
    // 途中で電源が切れても、読めないカーネルを試さないように、中身が先
    let _ = fs::File::open(NEW).and_then(|f| f.sync_all());
    fs::create_dir_all(ENTRIES).map_err(|e| format!("{}: {}", ENTRIES, e))?;
    file::put(&format!("{}/{}", ENTRIES, name), text, None).map_err(|e| format!("{}/{}: {}", ENTRIES, name, e))?;
    show_menu();
    Ok(name)
}

/// 試す entry の中身。own は aios.conf の options と initrd の行。前のカーネルは 512 バイトより長いコマンドラインをみな捨てるので、
/// こえそうなら aios.new=1 だけを足す
fn new_entry(own: &str) -> String {
    let add = if own.len() + OPTIONS.len() < 480 { OPTIONS } else { "aios.new=1" };
    format!("title   aios (new kernel)\nsort-key aios\nlinux   /Image.new\n{}options {}\n", own, add)
}

/// 試すのをやめる: 試す entry と /boot/Image.new を消す (/boot/Image はそのまま)
pub fn cancel() {
    while let Some((name, _)) = entry() {
        if fs::remove_file(format!("{}/{}", ENTRIES, name)).is_err() {
            break;
        }
    }
    let _ = fs::remove_file(NEW);
}

/// 試していた新しいカーネルで起動できた: /boot/Image にして (前のものは /boot/Image.prev と一覧の
/// 「previous kernel」)、試す entry を消す。/boot/Image がないときを作らない (そこで電源が切れると起動できない) ように、前のものは
/// 写してから。写す場所のない小さな ESP では、名前を変える
pub fn promote() -> Result<(), String> {
    if let Ok(old) = fs::read(IMAGE) {
        let _ = fs::remove_file(PREV);
        if file::put(PREV, old, None).is_err() {
            fs::rename(IMAGE, PREV).map_err(|e| format!("{} -> {}: {}", IMAGE, PREV, e))?;
        }
    }
    fs::rename(NEW, IMAGE).map_err(|e| format!("{} -> {}: {}", NEW, IMAGE, e))?;
    prev_entry()?;
    cancel();
    Ok(())
}

/// 試すカーネルで起動したあと、OPTIONS で足したものをもとにもどす: 番犬を止め ('V' を書いて閉じる)、落ちたときのことは
/// aios.conf に書いてあるとおりに (なければ、カーネルが言われないときの値: lastwords.rs)
pub fn settle() {
    let _ = fs::OpenOptions::new().write(true).open("/dev/watchdog").and_then(|mut f| std::io::Write::write_all(&mut f, b"V"));
    let own = options("aios.conf");
    for (name, or) in [("panic", "10"), ("softlockup_panic", "1")] {
        let v = own.split_whitespace().find_map(|w| w.strip_prefix(name)?.strip_prefix('=')).unwrap_or(or);
        // 古いカーネルにはない
        let _ = fs::write(format!("/proc/sys/kernel/{}", name), v);
    }
}

/// entry の options の行 (root= など) と initrd の行 (CPU のマイクロコード)
fn options(entry: &str) -> String {
    fs::read_to_string(format!("{}/{}", ENTRIES, entry))
        .unwrap_or_default()
        .lines()
        .filter(|l| matches!(l.split_whitespace().next(), Some("options" | "initrd")))
        .map(|l| format!("{}\n", l))
        .collect()
}

/// 起動の一覧に前のカーネルを出す (prev-aios.conf。default の aios* には当たらない名前)
pub fn prev_entry() -> Result<(), String> {
    fs::create_dir_all(ENTRIES).map_err(|e| format!("{}: {}", ENTRIES, e))?;
    let text = format!("title   aios (previous kernel)\nlinux   /Image.prev\n{}", options("aios.conf"));
    file::put(PREV_ENTRY, text, None).map_err(|e| format!("{}: {}", PREV_ENTRY, e))?;
    show_menu();
    Ok(())
}

/// 一覧が出るように、loader.conf の timeout 0 を 3 秒にする
fn show_menu() {
    let conf = "/boot/loader/loader.conf";
    if let Ok(t) = fs::read_to_string(conf) {
        let fixed: Vec<String> = t.lines().map(|l| if l.split_whitespace().collect::<Vec<_>>() == ["timeout", "0"] { "timeout 3".to_string() } else { l.to_string() }).collect();
        let _ = file::put(conf, fixed.join("\n") + "\n", None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_menu_that_would_start_the_new_kernel() {
        // なければ先頭、aiboot のパッケージの aios*
        for ok in ["", "timeout 3\n", "default aios*\ntimeout 0\n", "default  *\n", "default aios-*\n", "default AIOS*.conf\n", "#default arch\n", "defaults arch\n"] {
            assert!(picks_new(ok), "{:?}", ok);
        }
        for no in ["default arch.conf\n", "timeout 3\ndefault\tarch*\n", "default aios.conf\n", "default @saved\n", "default prev-aios*\n"] {
            assert!(!picks_new(no), "{:?}", no);
        }
        assert!(boots_image("title   aios\nlinux   /Image\noptions root=/dev/sda2\n") && boots_image("linux Image"));
        assert!(!boots_image("") && !boots_image("linux /vmlinuz-linux\n") && !boots_image("# linux /Image\n") && !boots_image("linux /Image.prev\n"));
    }

    #[test]
    fn the_command_line_stays_short() {
        assert!(new_entry("options root=/dev/sda2\n").ends_with("\noptions root=/dev/sda2\noptions aios.new=1 panic=10 softlockup_panic=1 softdog.soft_active_on_boot=1 softdog.soft_margin=300 softdog.soft_panic=1\n"));
        assert!(new_entry(&format!("options {}\n", "a=1 ".repeat(100))).ends_with("a=1 \noptions aios.new=1\n"));
    }

    #[test]
    fn knows_the_loaders_that_count() {
        assert!(counts(b"MZ..#### LoaderInfo: systemd-boot 257.13 ####.."));
        assert!(counts(b"MZ.. aios.fallback_why=.."));
        assert!(!counts(b"MZ GRUB") && !counts(b""));
    }
}
