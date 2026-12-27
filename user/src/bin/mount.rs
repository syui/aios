// mount / umount / blkid: ファイルシステムをつける / 外す / 装置の中身を見る (どれもこのプログラム。名前で決める)
//   mount                          いまのマウント (-t TYPE で種類だけ)
//   mount [-t TYPE] [-o OPTS] DEV DIR     DEV は /dev/X、UUID=、LABEL=、PARTUUID=、ファイル (loop に)
//   mount [-o OPTS] DEV|DIR        /etc/fstab の行を
//   mount -a [--wait=SEC] [--guard]       /etc/fstab の行をみな (もうあるものと noauto は飛ばす)。装置が出てくるのを、合わせて SEC 秒まで
//                                  待つ。--guard は、つけられなかったところを、空の読むだけにしておく (起動のとき: fstab.service)
//   mount --bind|--rbind|--move A B       mount -o remount,ro DIR
//   umount [-l] [-f] [-R] DIR|DEV...
//   blkid [-s TAG] [-o value] [DEV...]    UUID、LABEL、TYPE、PARTUUID、PARTLABEL
#[path = "../lib/mounts.rs"]
mod mounts;
use mounts::{Entry, FSTAB, MOUNTS};
use std::time::{Duration, Instant};

fn main() {
    let mut args = std::env::args();
    let name = args.next().unwrap_or_default().rsplit('/').next().unwrap_or_default().to_string();
    let args = split(args.collect(), if name == "blkid" { "so" } else { "to" });
    std::process::exit(match name.as_str() {
        "umount" => umount(&args),
        "blkid" => blkid(&args),
        _ => mount(&args),
    })
}

/// -abc を -a -b -c に、--key=value を --key と value に。with は、値のつく 1 字
fn split(args: Vec<String>, with: &str) -> Vec<String> {
    let mut v = Vec::new();
    for a in args {
        match a.strip_prefix("--") {
            Some(l) => v.extend(l.split_once('=').map_or(vec![a.clone()], |(k, x)| vec![format!("--{}", k), x.into()])),
            None if a.starts_with('-') => {
                for (i, c) in a.char_indices().skip(1) {
                    v.push(format!("-{}", c));
                    if with.contains(c) && i + 1 < a.len() {
                        v.push(a[i + 1..].into());
                        break;
                    }
                }
            }
            None => v.push(a),
        }
    }
    v
}

fn usage(s: &str) -> ! {
    eprintln!("usage: {}", s);
    std::process::exit(1)
}

/// しくじったものを言って、終わりの番号に (util-linux と同じ: 32 はしくじり)
fn tell<T>(who: &str, r: Result<T, String>) -> i32 {
    r.err().map_or(0, |e| {
        eprintln!("{}: {}", who, e);
        32
    })
}

fn mount(args: &[String]) -> i32 {
    const USAGE: &str = "mount [-a [--wait=SEC] [--guard]] [-t TYPE] [-o OPTS] [-r|-w] [--bind|--rbind|--move] [-m] [DEV] [DIR]";
    let (mut kind, mut opts, mut all, mut wait, mut guard, mut mkdir, mut moved, mut at) = (String::new(), Vec::new(), false, 0.0, false, false, false, Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().unwrap_or_else(|| usage(USAGE));
        match a.as_str() {
            "-t" | "--types" => kind = value(),
            "-o" | "--options" => opts.push(value()),
            "--wait" => wait = value().parse().unwrap_or_else(|_| usage(USAGE)),
            "--guard" => guard = true,
            "-a" | "--all" => all = true,
            "-r" | "--read-only" => opts.push("ro".into()),
            "-w" | "--rw" | "--read-write" => opts.push("rw".into()),
            "-B" | "--bind" => opts.push("bind".into()),
            "-R" | "--rbind" => opts.push("rbind".into()),
            "-M" | "--move" => moved = true,
            "-m" | "--mkdir" => mkdir = true,
            "-n" | "-v" | "--no-mtab" | "--verbose" => {}
            _ if a.starts_with('-') => usage(USAGE),
            _ => at.push(a.clone()),
        }
    }
    let opts = opts.join(",");
    if all {
        return boot(Duration::from_secs_f64(wait), guard);
    }
    let now = mounts::read(MOUNTS);
    let e = match &at[..] {
        [] => {
            let show = |e: &&Entry| kind.is_empty() || kind.split(',').any(|k| k == e.kind);
            now.iter().filter(show).for_each(|e| println!("{} on {} type {} ({})", e.dev, e.dir, e.kind, e.opts));
            return 0;
        }
        // 片ほうだけ: remount はいまのマウント、ほかは /etc/fstab から
        [one] => {
            let again = opts.split(',').any(|o| o == "remount");
            let dir = std::fs::canonicalize(one).map_or(one.clone(), |p| p.display().to_string());
            let list = if again { now } else { mounts::read(FSTAB) };
            let Some(mut e) = list.into_iter().rev().find(|e| e.dir == *one || e.dir == dir || e.dev == *one) else {
                return tell("mount", Err::<(), _>(format!("{}: not {}", one, if again { "mounted" } else { "in /etc/fstab" })));
            };
            e.opts = format!("{},{}", if again { "" } else { &e.opts }, opts);
            e
        }
        [dev, dir] => Entry { dev: dev.clone(), dir: dir.clone(), kind: if kind.is_empty() { "auto".into() } else { kind }, opts },
        _ => usage(USAGE),
    };
    if mkdir {
        let _ = std::fs::create_dir_all(&e.dir);
    }
    if moved {
        return tell("mount", mounts::move_to(&e.dev, &e.dir));
    }
    one(&e)
}

fn one(e: &Entry) -> i32 {
    // 前につけられなかった印を外してから
    if mounts::missing(&mounts::read(MOUNTS), &e.dir) && mounts::ready(e) {
        let _ = mounts::umount(&e.dir, 0);
    }
    let r = mounts::mount(e);
    if let Ok(Some(note)) = &r {
        eprintln!("mount: {}", note);
    }
    tell("mount", r)
}

/// /etc/fstab の行をみな。装置がまだないもの (USB のディスクは、出てくるまで少しかかる) は待つ。nofail は、なくてもしくじりでない
fn boot(wait: Duration, guard: bool) -> i32 {
    let end = Instant::now() + wait;
    let mut bad = 0;
    for e in mounts::read(FSTAB) {
        let now = mounts::read(MOUNTS);
        if e.kind == "swap" || e.dir == "none" || e.has("noauto") || now.iter().any(|m| m.dir == e.dir) && !mounts::missing(&now, &e.dir) {
            continue;
        }
        let _ = std::fs::create_dir_all(&e.dir);
        while mounts::device(&e) && !mounts::ready(&e) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        if !mounts::ready(&e) && e.has("nofail") {
            println!("mount: {}: {} is not here (nofail)", e.dir, e.dev);
            continue;
        }
        let r = one(&e);
        bad |= r;
        if r != 0 && guard && !e.has("nofail") && !mounts::missing(&mounts::read(MOUNTS), &e.dir) && tell("mount", mounts::guard(&e.dir)) == 0 {
            eprintln!("mount: {} stays empty and read-only until its disk is there: mount {}", e.dir, e.dir);
        }
    }
    bad
}

fn umount(args: &[String]) -> i32 {
    const USAGE: &str = "umount [-l] [-f] [-R] DIR|DEV...";
    let (mut flags, mut deep, mut at) = (0, false, Vec::new());
    for a in args {
        match a.as_str() {
            "-l" | "--lazy" => flags |= libc::MNT_DETACH,
            "-f" | "--force" => flags |= libc::MNT_FORCE,
            "-R" | "--recursive" => deep = true,
            "-n" | "-v" | "-d" | "--verbose" | "--detach-loop" => {}
            _ if a.starts_with('-') => usage(USAGE),
            _ => at.push(a),
        }
    }
    if at.is_empty() {
        usage(USAGE);
    }
    let mut bad = 0;
    for a in at {
        let now = mounts::read(MOUNTS);
        let path = std::fs::canonicalize(a).map_or(a.clone(), |p| p.display().to_string());
        // 装置なら、さいごにつけたところ
        let dir = now.iter().rev().find(|m| m.dir == path).or(now.iter().rev().find(|m| m.dev == path)).map_or(path.clone(), |m| m.dir.clone());
        if deep {
            for m in now.iter().rev().filter(|m| m.dir != dir && std::path::Path::new(&m.dir).starts_with(&dir)) {
                bad |= tell("umount", mounts::umount(&m.dir, flags));
            }
        }
        bad |= tell("umount", mounts::umount(&dir, flags));
    }
    bad
}

fn blkid(args: &[String]) -> i32 {
    const USAGE: &str = "blkid [-s TAG] [-o value] [DEV...]";
    let (mut only, mut bare, mut at, mut it) = (Vec::new(), false, Vec::new(), args.iter());
    while let Some(a) = it.next() {
        match a.as_str() {
            "-s" | "--match-tag" => only.push(it.next().cloned().unwrap_or_else(|| usage(USAGE))),
            "-o" | "--output" if it.next().is_some_and(|v| v == "value") => bare = true,
            _ if a.starts_with('-') => usage(USAGE),
            _ => at.push(a.clone()),
        }
    }
    if at.is_empty() {
        at = mounts::devices().into_iter().map(|n| format!("/dev/{}", n)).collect();
    }
    let mut found = false;
    for dev in at {
        let id = mounts::probe(&dev).ok().flatten().unwrap_or_default();
        let part = |key| dev.strip_prefix("/dev/").and_then(|n| mounts::part(n, key)).unwrap_or_default();
        let tags = [("LABEL", id.label), ("UUID", id.uuid), ("TYPE", id.kind.into()), ("PARTLABEL", part("PARTNAME")), ("PARTUUID", part("PARTUUID"))];
        let tags: Vec<_> = tags.into_iter().filter(|(k, v)| !v.is_empty() && (only.is_empty() || only.iter().any(|o| o == k))).collect();
        found |= !tags.is_empty();
        if bare {
            tags.iter().for_each(|t| println!("{}", t.1));
        } else if !tags.is_empty() {
            println!("{}:{}", dev, tags.iter().map(|(k, v)| format!(" {}=\"{}\"", k, v)).collect::<String>());
        }
    }
    if found { 0 } else { 2 }
}
