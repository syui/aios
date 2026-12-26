// aibox: コマンドを砂場 (landlock と seccomp) の中で動かす
//   aibox [-w PATH]... [-W PATH]... [-n PORT]... [--no-net] [--tmp] [--root] [--deny SYSCALL,...] [--kill SYSCALL,...] [-v] [--] CMD [ARG]...
//   読む・動かすのはどこでも。書く (作る・消す・名前を変える) のは、いまのディレクトリ、/tmp、/dev と -w の下だけ。
//   打鍵と音の装置 (/dev/input、/dev/snd)、画面 (/dev/dri/card*、/dev/fb0)、ほかのプログラムの口 (/run/user: aiwm、aiterm、
//   vim など) は、中から見えない (hide)。-w /dev/snd のように名前を言えば見える
//   --no-net でネットワークを分ける (NET の namespace: 中には lo だけ。aibox が UP にする。中どうしの 127.0.0.1 の
//   ほかは、TCP も UDP もどこへもとどかない)。-n PORT でその口だけつなげる (TCP だけ。--no-net がなくても、-n があればそれだけ)。
//   ホスト名も分ける (UTS の namespace。中で変えても外には見えない)。プロセスの番号も分ける (PID の namespace:
//   CMD は中の 1 番で、外のプロセスは見えず kill もできない。aibox は外で待って、CMD の終わりかたで終わる)。
//   --tmp で /tmp を自分だけのもの (空の tmpfs) にする (マウントの namespace。外の /tmp は見えず、中で作ったものは
//   終わると消える)。マウントの表はいつも分ける。
//   --root で中では root (uid 0 / gid 0) に見せる (ユーザーの namespace: 本当は外の自分のままなので、できることは
//   ふえない。root でないと動かないと言うインストーラなどを砂場で動かすため)
//   システムコール: ptrace、mount、モジュールの読みこみ、reboot など、カーネルの深いところにさわるもの
//   (seccomp.rs の DEFAULT_DENY) は EPERM。--deny で足し (名前か番号)、--kill のものは呼んだら止める
//   砂場は子にも引き継がれ、外せない。sudo (setuid) も効かなくなる
//   -W PATH は -w と同じだが、なければだまって飛ばす (~/.cargo のように、入れたら使うもの。-w はなければ知らせる)
//   CMD がなければ $SHELL (なければ /bin/sh)。-w と -W の ~ はホーム
//   /etc/claude-code/managed-mcp.json は aish --mcp をこれで起こす (Claude が動かすものはみな砂場の中)。
//   root のする操作は aios do (aiosd が wheel の人かを見てする) を通す
//
//   aibox new | shell | clone | ls | stop | rm NAME、aibox use NAME: 残る砂場 (部屋。machinectl のようなもの)。lib/room.rs
//
//   aibox [-b HOST:PATH[:ro][,size=N]]... [-e K[=V]]... [-u USER] [--entrypoint CMD] [--uname aios|linux] [-p [IP:]HOST:PORT]...
//         [--link [IP:]HOST:PORT]... [--allow IP[/N][:PORT]]... [--net out|host|none] [-n PORT]... [--tmpfs PATH[:size=SIZE,mode=MODE,exec]]... [-m SIZE] [--pids-limit N] [--cpus N] [--device-read-bps|--device-write-bps|--device-read-iops|--device-write-iops PATH:RATE]... [--ulimit NAME=SOFT[:HARD]]... [--init] [-v] --image IMAGE [ARG]...
//   container image (OCI) をそのまま動かす (docker run のかわり。root も docker もいらない)。IMAGE は
//   ap image -o X.tar で作ったもの (OCI のアーカイブ。置き場に入れる)、OCI layout のディレクトリ (パスは / ./ ../ で
//   始めるか .tar で終わる)、置き場の名前
//   (ghcr.io/syui/aios-node:26.13.1、alpine:3.22。なければ ap image pull で取る)。層は ~/.cache/ai.syui.os/rootfs に一度だけひろげる。
//   ユーザーの namespace で自分を image の User (の uid と gid) に見せ、マウントの namespace で image の根を読むだけにして
//   chroot する。/tmp と /dev は空の tmpfs (/dev は null zero full random urandom tty だけ)、/proc はこの中のもの、
//   /etc/hosts と /etc/resolv.conf は外のもの、家 (/etc/passwd の) が空のディレクトリなら tmpfs。-b で外のパスを中へ
//   (:ro で読むだけ。:size=10g なら、そこが使えるディスクはそこまで: volume.rs)。書けるのは /tmp、/dev、家、-b のところだけ (landlock)。PID と UTS (ホスト名は image の名前) と IPC も分け、
//   システムコールも同じようにしぼる。IMAGE のあとはみな ARG (docker run と同じ): image の Cmd のかわり (Entrypoint のあとに)。
//   中の uname は linux の形 (sysname Linux、release 7.4.0-aios-...: /proc/sys/kernel/uname。image は Linux のための
//   もので、glibc を静的につないだものは release の版を見る)。--uname aios で aios の形のまま
//   守りはいつもつく (docker の --cap-drop ALL、no-new-privileges、--read-only、--tmpfs /tmp と同じもの): cap はみな捨て、
//   システムコールは Docker の既定が止めるものも止め (seccomp.rs の IMAGE_DENY)、書けるところ (/tmp、/dev、家) の
//   ファイルは動かせない (-b のところは動かせる)。--tmpfs で空の tmpfs をほかにも (/tmp と言えばその大きさなどを)。メモリ、プロセスの数、CPU の上限は aiosd が作る入れもの (cage.rs) で、
//   -m と --pids-limit と --cpus と --device-write-bps など (docker と同じ名前。PATH はディスクか、そこにあるファイル)。言わなければ RAM の 4 分の 3 と 2048。頼んだ上限がつけられなければ
//   動かさない。--ulimit は nofile、nproc、core、fsize、stack、memlock、as、cpu、data (core は言わなければ 0)。
//   ネットワークも分ける (netgate.rs と kernel/src/gate.rs)。言わなければ、インターネットへは出られ、この機械のほかのサービスと
//   LAN にはとどかず、外からは入れない。-p で外の口を中へ (docker の -p と同じ。IP を言わなければ 0.0.0.0)、--link で中の
//   127.0.0.1:PORT を外のサービス (言わなければ 127.0.0.1) へ、--allow で LAN の番地へも。--net none (--no-net) は出ない、
//   --net host は外と同じ
//   --init なら中の 1 番は小さな親になる (ゾンビを片づけ、TERM などを渡す: docker run --init)
#[path = "../lib/cage.rs"]
mod cage;
#[path = "../lib/volume.rs"]
mod volume;
#[path = "../lib/compose.rs"]
mod compose;
#[path = "../lib/composeup.rs"]
mod composeup;
#[path = "../lib/landlock.rs"]
mod landlock;
#[path = "../lib/netgate.rs"]
mod netgate;
#[path = "../lib/ocistore.rs"]
mod ocistore;
#[path = "../lib/place.rs"]
mod place;
#[path = "../lib/room.rs"]
mod room;
#[path = "../lib/roomui.rs"]
mod roomui;
#[path = "../lib/seccomp.rs"]
mod seccomp;
#[path = "../lib/yaml.rs"]
mod yaml;

// 窓の部品 (aiwm のほかのアイコンと同じもの)
use aikit_window::{self as panel, keys};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;

/// ユーザーの namespace に入り、外の自分を中の root に見せる (gid_map の前に setgroups を deny: Linux と同じ決まり)
fn enter_userns() -> std::io::Result<()> {
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    if unsafe { libc::unshare(libc::CLONE_NEWUSER) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    std::fs::write("/proc/self/uid_map", format!("0 {} 1\n", uid))?;
    std::fs::write("/proc/self/setgroups", "deny")?;
    std::fs::write("/proc/self/gid_map", format!("0 {} 1\n", gid))?;
    Ok(())
}

/// 分けた NET の lo を UP に (新しい NET の lo ははじめ DOWN: Linux と同じ。中どうしの 127.0.0.1 のため。ip link set lo up)
fn lo_up() {
    unsafe {
        let s = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if s < 0 {
            return;
        }
        let mut q: libc::ifreq = std::mem::zeroed();
        q.ifr_name[0] = b'l' as libc::c_char;
        q.ifr_name[1] = b'o' as libc::c_char;
        if libc::ioctl(s, libc::SIOCGIFFLAGS as _, &mut q) == 0 {
            q.ifr_ifru.ifru_flags |= libc::IFF_UP as libc::c_short;
            if libc::ioctl(s, libc::SIOCSIFFLAGS as _, &q) != 0 {
                eprintln!("aibox: lo up: {}", std::io::Error::last_os_error());
            }
        }
        libc::close(s);
    }
}

fn usage() -> ! {
    eprintln!("usage: aibox [-w PATH]... [-W PATH]... [-n PORT]... [--no-net] [--tmp] [--root] [--deny SYSCALL,...] [--kill SYSCALL,...] [-v] [--] CMD [ARG]...");
    eprintln!("       aibox new | shell | clone | ls | stop | rm | use | toggle ...   (rooms; a command with such a name: aibox -- ls)");
    eprintln!("       aibox [-b HOST:PATH[:ro][,size=N]]... [-e K[=V]]... [-u USER] [--entrypoint CMD] [--uname aios|linux] [-p [IP:]HOST:PORT]... [--link [IP:]HOST:PORT]... [--allow IP[/N][:PORT]]... [--net out|host|none] [-n PORT]... [--tmpfs PATH[:size=SIZE,mode=MODE,exec]]... [-m SIZE] [--pids-limit N] [--cpus N] [--device-read-bps|--device-write-bps|--device-read-iops|--device-write-iops PATH:RATE]... [--ulimit NAME=SOFT[:HARD]]... [--workdir DIR] [--hostname NAME] [--stop-signal SIG] [--init] [-v] --image IMAGE [ARG]...");
    eprintln!("       aibox compose [-f FILE]... up | down | restart | ps | logs | exec | config   (compose.yml)");
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // 部屋 (lib/room.rs)。同じ名前のコマンドを砂場で動かすなら、aibox -- ls
    match args.first().map(String::as_str) {
        Some("compose") => std::process::exit(composeup::main(&args[1..]).unwrap_or_else(|e| {
            eprintln!("{}{}", if e.starts_with("usage") { "" } else { "aibox compose: " }, e);
            1
        })),
        Some("--room-init") if args.len() == 2 => return room::init(&args[1]),
        Some(c) if room::COMMANDS.contains(&c) => {
            if let Err(e) = room::main(c, &args[1..]) {
                eprintln!("{}{}", if e.starts_with("usage") { "" } else { "aibox: " }, e);
                std::process::exit(1);
            }
            return;
        }
        _ => {}
    }
    let mut write = landlock::default_write();
    let mut ports: Option<Vec<u16>> = None;
    let mut verbose = false;
    let mut private_tmp = false;
    let mut as_root = false;
    let mut deny: Vec<u32> = seccomp::DEFAULT_DENY.iter().filter_map(|n| seccomp::number(n)).collect();
    let mut kill: Vec<u32> = vec![];
    // -W のもの (なくても知らせない)
    let mut quiet: Vec<String> = vec![];
    let mut img = Image::default();
    let mut host_only = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            o @ ("-w" | "-W") => {
                host_only = true;
                let quietly = o == "-W";
                i += 1;
                let w = args.get(i).cloned().unwrap_or_else(|| usage());
                // ~ はホーム (JSON の設定から呼ばれても、シェルが広げないので)
                let w = match (w.strip_prefix('~'), std::env::var("HOME")) {
                    (Some(rest), Ok(h)) if rest.is_empty() || rest.starts_with('/') => format!("{}{}", h, rest),
                    _ => w,
                };
                if quietly {
                    quiet.push(w.clone());
                }
                write.push(w);
            }
            "-n" => {
                i += 1;
                let p = args.get(i).and_then(|p| p.parse().ok()).unwrap_or_else(|| usage());
                ports.get_or_insert_with(Vec::new).push(p);
            }
            "--no-net" => {
                ports.get_or_insert_with(Vec::new);
                img.net.mode = netgate::Mode::None;
            }
            o @ ("-p" | "--publish" | "--link" | "--allow" | "--net") => {
                i += 1;
                let v = args.get(i).cloned().unwrap_or_else(|| usage());
                let ok = match o {
                    "--net" => match v.as_str() {
                        "out" => Some(netgate::Mode::Out),
                        "host" => Some(netgate::Mode::Host),
                        "none" => Some(netgate::Mode::None),
                        _ => None,
                    }
                    .map(|m| img.net.mode = m),
                    "--allow" => netgate::allowed(&v).map(|a| img.net.allow.push(a)),
                    "--link" => netgate::port_pair(&v, std::net::Ipv4Addr::LOCALHOST).map(|p| img.net.link.push(p)),
                    _ => netgate::published(&v).map(|p| img.net.publish.push(p)),
                };
                if ok.is_none() {
                    eprintln!("aibox: {} {}: bad value", o, v);
                    std::process::exit(2);
                }
            }
            "--tmp" => private_tmp = true,
            "--root" => {
                host_only = true;
                as_root = true;
            }
            "--init" => img.init = true,
            o @ ("-m" | "--memory" | "--pids-limit" | "--cpus" | "--ulimit" | "--tmpfs") => {
                i += 1;
                let v = args.get(i).cloned().unwrap_or_else(|| usage());
                let ok = match o {
                    "--pids-limit" => v.parse().map(|n| img.limits.pids = Some(n)).is_ok(),
                    "--cpus" => v.parse().map(|n| img.limits.cpus = Some(n)).is_ok(),
                    "--tmpfs" => tmpfs_of(&v).map(|t| img.tmpfs.push(t)).is_some(),
                    "--ulimit" => ulimit_of(&v).map(|u| img.ulimits.push(u)).is_some(),
                    _ => cage::bytes(&v).map(|n| img.limits.memory = Some(n)).is_some(),
                };
                if !ok {
                    eprintln!("aibox: {} {}: bad value", o, v);
                    std::process::exit(2);
                }
            }
            o if o.starts_with("--device-") => {
                i += 1;
                let v = args.get(i).cloned().unwrap_or_else(|| usage());
                if let Err(e) = img.limits.device(o, &v) {
                    eprintln!("aibox: {} {}: {}", o, v, e);
                    std::process::exit(2);
                }
            }
            // compose が使うもの (lib/composeup.rs)。FD は、受けついだ口 (中へは渡さない)
            o @ ("--door" | "--peer" | "--probe" | "--env-fd" | "--hosts") => {
                i += 1;
                let v = args.get(i).cloned().unwrap_or_else(|| usage());
                let member = || v.split_once(':').and_then(|(f, a)| Some((inherited(f)?, a.parse().ok()?)));
                let ok = match o {
                    "--door" => member().map(|d| img.net.door = Some(d)),
                    "--peer" => member().map(|d| img.net.peers.push(d)),
                    "--probe" => inherited(&v).map(|f| img.probe = Some(f)),
                    "--hosts" => Some(img.hosts = Some(v.clone())),
                    _ => inherited(&v).and_then(env_of).map(|e| img.env.extend(e)),
                };
                if ok.is_none() {
                    eprintln!("aibox: {} {}: bad value", o, v);
                    std::process::exit(2);
                }
            }
            o @ ("--image" | "-b" | "-e" | "-u" | "--entrypoint" | "--uname" | "--workdir" | "--hostname" | "--stop-signal") => {
                i += 1;
                let v = args.get(i).cloned().unwrap_or_else(|| usage());
                match o {
                    // IMAGE のあとはみな image へ (docker run と同じ。-- があれば飛ばす)
                    "--image" => {
                        img.image = Some(v);
                        i += 1;
                        if args.get(i).map(String::as_str) == Some("--") {
                            i += 1;
                        }
                        break;
                    }
                    "-b" => {
                        img.binds.push(bind_of(&v).unwrap_or_else(|e| {
                            eprintln!("aibox: {}", e);
                            std::process::exit(2);
                        }));
                    }
                    "-e" => img.env.push(v),
                    "-u" => img.user = Some(v),
                    "--uname" => {
                        if !matches!(v.as_str(), "aios" | "linux") {
                            eprintln!("aibox: --uname {}: aios or linux", v);
                            std::process::exit(2);
                        }
                        img.uname = Some(v);
                    }
                    "--workdir" if v.starts_with('/') => img.workdir = Some(v),
                    "--hostname" if !v.is_empty() && v.len() < 64 => img.hostname = Some(v),
                    "--stop-signal" if signal_of(&v).is_some() => img.stop = signal_of(&v),
                    "--entrypoint" => img.entrypoint = Some(vec![v]),
                    _ => {
                        eprintln!("aibox: {} {}: bad value", o, v);
                        std::process::exit(2);
                    }
                }
            }
            "--deny" | "--kill" => {
                let opt = args[i].clone();
                i += 1;
                for n in args.get(i).unwrap_or_else(|| usage()).split(',').filter(|n| !n.is_empty()) {
                    let Some(v) = seccomp::number(n) else {
                        eprintln!("aibox: {}: unknown system call", n);
                        std::process::exit(2);
                    };
                    if opt == "--deny" { deny.push(v) } else { kill.push(v) }
                }
            }
            "-v" => verbose = true,
            "-h" | "--help" => usage(),
            "--" => {
                i += 1;
                break;
            }
            a if a.starts_with('-') => usage(),
            _ => break,
        }
        i += 1;
    }
    if img.image.is_some() {
        if host_only {
            eprintln!("aibox: -w, -W and --root are not for --image (use -b HOST:PATH)");
            std::process::exit(2);
        }
        run_image(&img, &args[i..], ports.as_deref(), &deny, &kill, verbose);
    }
    let cmd: Vec<String> = if i < args.len() { args[i..].to_vec() } else { vec![std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into())] };
    // --root: ユーザーの namespace を作って、自分の uid / gid を中の 0 に (ほかの namespace より先に)
    if as_root && let Err(e) = enter_userns() {
        eprintln!("aibox: user namespace: {}", e);
        std::process::exit(1);
    }
    // マウントの表を分けて、--tmp なら /tmp に空の tmpfs を (landlock の前に: 砂場の中からはマウントできない)
    unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
    if unsafe { libc::unshare(libc::CLONE_NEWNS) } != 0 {
        eprintln!("aibox: unshare: {}", std::io::Error::last_os_error());
        std::process::exit(1);
    }
    if let Err(e) = hide(&write) {
        eprintln!("aibox: {}", e);
        std::process::exit(1);
    }
    if private_tmp {
        let r = unsafe { libc::mount(c"tmpfs".as_ptr(), c"/tmp".as_ptr(), c"tmpfs".as_ptr(), 0, std::ptr::null()) };
        if r != 0 {
            eprintln!("aibox: mount /tmp: {}", std::io::Error::last_os_error());
            std::process::exit(1);
        }
    }
    // --no-net (ポートなし) は NET の namespace で分けるだけ (中は lo だけなので外へはとどかない)。landlock の TCP は
    // -n PORT のときだけ (でないと中どうしの 127.0.0.1 の bind も connect も止まる)
    match landlock::restrict(&write, ports.as_deref().filter(|p| !p.is_empty())) {
        Ok(missing) => {
            for m in missing.iter().filter(|m| !quiet.contains(m)) {
                eprintln!("aibox: {}: not found (not writable)", m);
            }
            if verbose {
                let net = match &ports {
                    None => "any".to_string(),
                    Some(p) if p.is_empty() => "none".to_string(),
                    Some(p) => p.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(","),
                };
                eprintln!("aibox: write {} / tcp {}", write.iter().filter(|w| !missing.contains(w)).cloned().collect::<Vec<_>>().join(" "), net);
            }
        }
        Err(e) => {
            eprintln!("aibox: {}", e);
            std::process::exit(1);
        }
    }
    // namespace を分ける (no_new_privs のあとで): UTS はいつも、NET は --no-net (ポートの指定なし) のとき
    let mut ns = libc::CLONE_NEWUTS | libc::CLONE_NEWPID;
    if ports.as_ref().is_some_and(|p| p.is_empty()) {
        ns |= libc::CLONE_NEWNET;
    }
    if unsafe { libc::unshare(ns) } != 0 {
        eprintln!("aibox: unshare: {}", std::io::Error::last_os_error());
        std::process::exit(1);
    }
    if ns & libc::CLONE_NEWNET != 0 {
        lo_up();
    }
    // システムコールをしぼる (landlock が no_new_privs をつけたあとで)
    if let Err(e) = seccomp::restrict(&deny, &kill) {
        eprintln!("aibox: {}", e);
        std::process::exit(1);
    }
    if verbose {
        eprintln!("aibox: seccomp deny {} kill {}", deny.len(), kill.len());
    }
    // 中のプログラムが「どこに書けるか」を知れるように (aish --mcp が Permission denied のときに教える)
    let writable: Vec<String> = write.iter().filter(|w| std::path::Path::new(w).exists()).cloned().collect();
    // PID の namespace は、このあと作る子から: 子 (中の 1 番) が CMD になり、ここは待つ
    let child = unsafe { libc::fork() };
    if child < 0 {
        eprintln!("aibox: fork: {}", std::io::Error::last_os_error());
        std::process::exit(1);
    }
    if child == 0 {
        let e = std::process::Command::new(&cmd[0]).args(&cmd[1..]).env("AIBOX_WRITE", writable.join(":")).exec();
        eprintln!("aibox: {}: {}", cmd[0], e);
        std::process::exit(127);
    }
    wait_child(child)
}

/// 中から見えなくする (自分のマウントの表で、空の tmpfs をかぶせる。中からは seccomp で外せない)。外のキーボードのまねをしたり、
/// aiwm (仮想キーボード) や vim に頼んだりすると、砂場の外でコマンドが動いてしまうので。あとからつないだキーボードも見えない。
/// 画面は /dev/null に (/dev/dri の renderD* は、GPU で計算するのに使う)。書くところ (write) がその中にあれば、そのまま
fn hide(write: &[String]) -> Result<(), String> {
    let write: Vec<_> = write.iter().filter_map(|w| std::fs::canonicalize(w).ok()).collect();
    let hidden = |p: &std::path::Path| p.exists() && !write.iter().any(|w| w.starts_with(p));
    for p in ["/dev/input", "/dev/snd", "/run/user"].map(std::path::Path::new).into_iter().filter(|p| hidden(p)) {
        mount(Some("tmpfs"), p, Some("tmpfs"), libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV).map_err(|e| format!("hide {}: {}", p.display(), e))?;
    }
    let dri = std::fs::read_dir("/dev/dri").into_iter().flatten().flatten().filter(|e| e.file_name().as_encoded_bytes().starts_with(b"card")).map(|e| e.path());
    for p in dri.chain(["/dev/fb0".into()]).filter(|p| hidden(p)) {
        mount(Some("/dev/null"), &p, None, libc::MS_BIND).map_err(|e| format!("hide {}: {}", p.display(), e))?;
    }
    Ok(())
}

static CHILD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// SIGTERM のかわりに 1 番に渡すもの (image の StopSignal。PostgreSQL は SIGINT)
static STOP: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(libc::SIGTERM);

/// 中の 1 番の受けないシグナルのかわりに KILL したとき、そのシグナル
static INSTEAD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// 外で待つほう (wait_child) が、中の 1 番に渡す
extern "C" fn forward(sig: libc::c_int) {
    let c = CHILD.load(std::sync::atomic::Ordering::Relaxed);
    // 端末の Ctrl-C などは、中にも届いている
    let tty = [libc::SIGINT, libc::SIGQUIT].contains(&sig);
    let sig = if sig == libc::SIGTERM { STOP.load(std::sync::atomic::Ordering::Relaxed) } else { sig };
    if c <= 0 {
        return;
    }
    if !takes(c, sig) {
        INSTEAD.store(sig, std::sync::atomic::Ordering::Relaxed);
        unsafe { libc::kill(c, libc::SIGKILL) };
    } else if !tty {
        unsafe { libc::kill(c, sig) };
    }
}

/// 中の 1 番 c は sig を受けるか (受けると言っていないシグナルは、カーネルが 1 番には届けない。それなら待っても止まらない)。
/// シグナルのハンドラの中なので、メモリの割りあてをしない。読めなければ、受けるものとする
fn takes(c: libc::pid_t, sig: libc::c_int) -> bool {
    use std::io::Write;
    let (mut path, mut buf) = ([0u8; 32], [0u8; 4096]);
    _ = write!(&mut path[..31], "/proc/{c}/status");
    let n = unsafe {
        let fd = libc::open(path.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC);
        let n = libc::read(fd, buf.as_mut_ptr().cast(), buf.len());
        libc::close(fd);
        n.max(0) as usize
    };
    let mut sets = buf[..n].split(|&b| b == b'\n').filter(|l| [&b"SigBlk"[..], b"SigIgn", b"SigCgt"].iter().any(|k| l.starts_with(k)));
    let has = |l: &[u8]| l.rsplit(|&b| b == b'\t').next().and_then(|h| u64::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok()).is_none_or(|m| m >> (sig - 1) & 1 == 1);
    n == 0 || sets.any(has)
}

/// 中から見えるコマンドの引数を消す (外のパスや口の番号が並んでいる)
fn hide_args() {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let f: Vec<usize> = stat.rsplit(')').next().unwrap_or("").split_whitespace().map(|f| f.parse().unwrap_or(0)).collect();
    // arg_start と arg_end (48 と 49 番め。ここは 3 番めから)
    if let (Some(&a), Some(&b)) = (f.get(45), f.get(46))
        && a != 0
        && b > a
    {
        let args = unsafe { std::slice::from_raw_parts_mut(a as *mut u8, b - a) };
        args.fill(0);
        args.iter_mut().zip(b"aibox-init").for_each(|(d, s)| *d = *s);
    }
}

fn code_of(st: libc::c_int) -> i32 {
    if libc::WIFEXITED(st) { libc::WEXITSTATUS(st) } else { 128 + libc::WTERMSIG(st) }
}

/// 1 通を、いっしょに来た口 (4 つまで) と受ける
fn take(fd: i32, buf: &mut [u8]) -> std::io::Result<(usize, Vec<OwnedFd>)> {
    use std::os::fd::FromRawFd;
    let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
    let mut ctl = [0u64; 8];
    let mut m: libc::msghdr = unsafe { std::mem::zeroed() };
    (m.msg_iov, m.msg_iovlen) = (&mut iov, 1);
    (m.msg_control, m.msg_controllen) = (ctl.as_mut_ptr().cast(), size_of_val(&ctl) as _);
    let n = unsafe { libc::recvmsg(fd, &mut m, libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC) };
    if n < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut fds = vec![];
    unsafe {
        let mut c = libc::CMSG_FIRSTHDR(&m);
        while !c.is_null() {
            if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let k = ((*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / 4;
                (0..k).for_each(|i| fds.push(OwnedFd::from_raw_fd(libc::CMSG_DATA(c).cast::<i32>().add(i).read_unaligned())));
            }
            c = libc::CMSG_NXTHDR(&m, c);
        }
    }
    Ok((n as usize, fds))
}

/// 1 通を、口といっしょに送る (to は、名前で送るときのあて先)
fn give(fd: i32, to: Option<&libc::sockaddr_un>, msg: &[u8], fds: &[i32]) -> bool {
    let mut iov = libc::iovec { iov_base: msg.as_ptr().cast_mut().cast(), iov_len: msg.len() };
    let mut ctl = [0u64; 8];
    let mut m: libc::msghdr = unsafe { std::mem::zeroed() };
    (m.msg_iov, m.msg_iovlen) = (&mut iov, 1);
    if let Some(a) = to {
        (m.msg_name, m.msg_namelen) = ((a as *const libc::sockaddr_un).cast_mut().cast(), size_of_val(a) as u32);
    }
    unsafe {
        if !fds.is_empty() {
            (m.msg_control, m.msg_controllen) = (ctl.as_mut_ptr().cast(), libc::CMSG_SPACE(4 * fds.len() as u32) as _);
            let c = libc::CMSG_FIRSTHDR(&m);
            ((*c).cmsg_level, (*c).cmsg_type, (*c).cmsg_len) = (libc::SOL_SOCKET, libc::SCM_RIGHTS, libc::CMSG_LEN(4 * fds.len() as u32) as _);
            fds.iter().enumerate().for_each(|(i, f)| libc::CMSG_DATA(c).cast::<i32>().add(i).write_unaligned(*f));
        }
        libc::sendmsg(fd, &m, libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) >= 0
    }
}

/// 送られたものだけを渡す (端末の Ctrl-C は、子にもじかに届いている)
extern "C" fn forward_sent(sig: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    // 渡す子は 1 番でないので、ふつうに届く
    let c = CHILD.load(std::sync::atomic::Ordering::Relaxed);
    if c > 0 && unsafe { (*info).si_code } <= 0 {
        unsafe { libc::kill(c, sig) };
    }
}

/// 止めているシグナルをみなほどく (Command は、呼んだ人のものをそのまま渡す)
fn unblock() {
    unsafe {
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
    }
}

/// 中の 1 番 (--init): 親をなくしたものを片づけ、シグナルを子 (stop は止めるもの) に渡す。probe (compose の healthcheck の口) が
/// あれば、頼まれたコマンドを、中のものと同じ守りの中で動かして、終わりの番号を答える:
///   r ARGV        healthcheck (1 度に 1 つ。答えは probe へ。k で止める)
///   x TERM ARGV   compose exec。いっしょに来た口は、標準入出力の 3 つと、答えを返すところ (閉じれば HUP で止める)
fn init(child: libc::pid_t, stop: i32, probe: Option<i32>, env: &[(String, String)]) -> ! {
    hide_args();
    CHILD.store(child, std::sync::atomic::Ordering::Relaxed);
    extern "C" fn woke(_: libc::c_int) {}
    let none = unsafe {
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        let mut chld = none;
        libc::sigaddset(&mut chld, libc::SIGCHLD);
        libc::sigprocmask(libc::SIG_BLOCK, &chld, std::ptr::null_mut());
        libc::signal(libc::SIGCHLD, woke as *const () as libc::sighandler_t);
        for s in [libc::SIGINT, libc::SIGQUIT] {
            libc::signal(s, libc::SIG_IGN);
        }
        for s in [libc::SIGTERM, libc::SIGHUP, stop] {
            let mut a: libc::sigaction = std::mem::zeroed();
            a.sa_sigaction = forward_sent as *const () as libc::sighandler_t;
            a.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
            libc::sigaction(s, &a, std::ptr::null_mut());
        }
        none
    };
    let mut fd = probe.unwrap_or(-1);
    let mut execs: Vec<(i32, Option<OwnedFd>)> = vec![];
    let say = |fd: i32, code: i32| unsafe { libc::send(fd, [code as u8].as_ptr().cast(), 1, libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT) };
    let mut running = 0;
    let mut buf = vec![0u8; 1 << 16];
    loop {
        loop {
            let mut st = 0;
            let r = unsafe { libc::waitpid(-1, &mut st, libc::WNOHANG) };
            if r <= 0 {
                break;
            }
            if r == child {
                end_as(st);
            }
            if r == running {
                running = 0;
                say(fd, code_of(st));
            }
            if let Some(i) = execs.iter().position(|e| e.0 == r)
                && let Some(back) = execs.swap_remove(i).1
            {
                say(back.as_raw_fd(), code_of(st));
            }
        }
        let mut p: Vec<_> = std::iter::once(fd).chain(execs.iter().map(|e| e.1.as_ref().map_or(-1, |b| b.as_raw_fd()))).map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
        if unsafe { libc::ppoll(p.as_mut_ptr(), p.len() as _, std::ptr::null(), &none) } <= 0 {
            continue;
        }
        for (e, _) in execs.iter_mut().zip(&p[1..]).filter(|(_, p)| p.revents != 0) {
            unsafe { libc::kill(-e.0, libc::SIGHUP) };
            e.1 = None;
        }
        if p[0].revents == 0 {
            continue;
        }
        let Ok((n, mut fds)) = take(fd, &mut buf) else { continue };
        let words = |b: &[u8]| -> Vec<String> { b.split(|&b| b == 0).map(|a| String::from_utf8_lossy(a).to_string()).collect() };
        let spawn = |argv: &[String], io: [std::process::Stdio; 3], more: Option<&String>| {
            let [i, o, e] = io;
            let mut c = std::process::Command::new(&argv[0]);
            c.args(&argv[1..]).env_clear().envs(env.iter().cloned()).stdin(i).stdout(o).stderr(e);
            if let Some(t) = more.filter(|t| !t.is_empty()) {
                c.env("TERM", t);
            }
            let term = more.is_some();
            unsafe {
                c.pre_exec(move || {
                    unblock();
                    libc::setsid();
                    if term && libc::isatty(0) == 1 {
                        libc::ioctl(0, libc::TIOCSCTTY, 0);
                    }
                    Ok(())
                })
            };
            c.spawn().map(|c| c.id() as i32)
        };
        match buf[0] {
            _ if n == 0 => fd = -1,
            b'k' if running > 0 => unsafe { _ = libc::kill(-running, libc::SIGKILL) },
            b'r' => match spawn(&words(&buf[1..n]), [0; 3].map(|_| std::process::Stdio::null()), None) {
                Ok(pid) => running = pid,
                Err(_) => _ = say(fd, 127),
            },
            b'x' if fds.len() == 4 => {
                let (w, back) = (words(&buf[1..n]), fds.pop().unwrap());
                let mut io = fds.into_iter().map(std::process::Stdio::from);
                match spawn(&w[1..], [0; 3].map(|_| io.next().unwrap()), w.first()) {
                    Ok(pid) => execs.push((pid, Some(back))),
                    Err(_) => _ = say(back.as_raw_fd(), 127),
                }
            }
            _ => {}
        }
    }
}

/// -b で見せるところ
struct Bind {
    host: String,
    path: String,
    ro: bool,
    /// そこが使ってよいディスク (バイト。0 は、前の上限をなくす)
    size: Option<u64>,
}

/// -b HOST:PATH[:ro][,size=N]
fn bind_of(v: &str) -> Result<Bind, String> {
    let mut f = v.splitn(3, ':');
    let (h, c, m) = (f.next().unwrap_or(""), f.next().unwrap_or(""), f.next().unwrap_or(""));
    let mut b = Bind { host: String::new(), path: c.to_string(), ro: false, size: None };
    let mut ok = !h.is_empty() && c.starts_with('/');
    for o in m.split(',') {
        match o.split_once('=') {
            None if o == "ro" => b.ro = true,
            None if matches!(o, "" | "rw") => {}
            Some(("size", n)) => {
                b.size = cage::bytes(n).filter(|&n| n == 0 || n >= volume::LEAST);
                ok &= b.size.is_some();
            }
            _ => ok = false,
        }
    }
    if !ok {
        return Err(format!("-b {}: HOST:PATH[:ro][,size=N], like ~/db:/data:size=10g (PATH is absolute, N is 1m or more)", v));
    }
    b.host = std::fs::canonicalize(h).map_err(|e| format!("-b {}: {}", h, e))?.display().to_string();
    Ok(b)
}

/// 子 (CMD) を待ち、同じ終わりかたで終わる。TERM と HUP (ここだけに来たもの) は子に渡す。端末の Ctrl-C などは子にも届くので、
/// 子が受けないときだけ、かわりに止める
fn wait_child(child: libc::pid_t) -> ! {
    CHILD.store(child, std::sync::atomic::Ordering::Relaxed);
    unsafe {
        for s in [libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGHUP] {
            libc::signal(s, forward as *const () as libc::sighandler_t);
        }
    }
    loop {
        let mut st = 0;
        let r = unsafe { libc::waitpid(-1, &mut st, 0) };
        if r < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            std::process::exit(1);
        }
        if r == child && (libc::WIFEXITED(st) || libc::WIFSIGNALED(st)) {
            let instead = INSTEAD.load(std::sync::atomic::Ordering::Relaxed);
            end_as(if instead != 0 && libc::WIFSIGNALED(st) && libc::WTERMSIG(st) == libc::SIGKILL { instead } else { st });
        }
    }
}

/// 子と同じ終わりかたで終わる (st は waitpid のもの)
fn end_as(st: libc::c_int) -> ! {
    if libc::WIFEXITED(st) {
        std::process::exit(libc::WEXITSTATUS(st));
    }
    // 同じシグナルで終わる (呼んだシェルが「Killed」などと言えるように)
    let sig = libc::WTERMSIG(st);
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
        libc::kill(libc::getpid(), sig);
    }
    std::process::exit(128 + sig);
}

// ---- --image: container image を動かす ----

#[derive(Default)]
struct Image {
    image: Option<String>,
    /// (外のパス, 中のパス, 読むだけ)
    binds: Vec<Bind>,
    env: Vec<String>,
    user: Option<String>,
    entrypoint: Option<Vec<String>>,
    workdir: Option<String>,
    hostname: Option<String>,
    /// 止めるシグナル (言わなければ image の StopSignal、なければ SIGTERM)
    stop: Option<i32>,
    /// 中の /etc/hosts にするファイル (言わなければ外のもの)
    hosts: Option<String>,
    /// healthcheck の口 (init)
    probe: Option<std::os::fd::OwnedFd>,
    /// 中の uname の形 (aios か linux。既定は linux)
    uname: Option<String>,
    limits: cage::Limits,
    /// (RLIMIT_*, soft, hard)
    ulimits: Vec<(i32, u64, u64)>,
    init: bool,
    /// (中のパス, 動かせるか, tmpfs のオプション)
    tmpfs: Vec<(String, bool, String)>,
    net: netgate::Net,
}

/// 受けついだ口 (0〜2 のほか)。exec したものへは渡さない
fn inherited(v: &str) -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    let fd = v.parse::<i32>().ok().filter(|&f| f > 2)?;
    (unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == 0).then(|| unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
}

/// 環境の「K=V」を NUL で区切ったもの (コマンドの引数は、だれにでも見えるので)
fn env_of(fd: std::os::fd::OwnedFd) -> Option<Vec<String>> {
    let mut s = String::new();
    std::io::Read::read_to_string(&mut std::fs::File::from(fd), &mut s).ok()?;
    Some(s.split('\0').filter(|e| e.contains('=')).map(String::from).collect())
}

/// シグナルの名前か番号 (SIGINT、INT、2)
fn signal_of(v: &str) -> Option<i32> {
    Some(match v.strip_prefix("SIG").unwrap_or(v) {
        "HUP" => libc::SIGHUP,
        "INT" => libc::SIGINT,
        "QUIT" => libc::SIGQUIT,
        "KILL" => libc::SIGKILL,
        "USR1" => libc::SIGUSR1,
        "USR2" => libc::SIGUSR2,
        "TERM" => libc::SIGTERM,
        "WINCH" => libc::SIGWINCH,
        n => n.parse().ok().filter(|n| (1..32).contains(n))?,
    })
}

/// --tmpfs PATH[:OPTION,...] (docker と同じ形。size、mode、exec。rw、noexec、nosuid、nodev はいつものことなので読みとばす。
/// uid と gid も: 中にいるのは 1 人だけで、その人のものになる)
fn tmpfs_of(v: &str) -> Option<(String, bool, String)> {
    let (p, opts) = v.split_once(':').unwrap_or((v, ""));
    let (mut exec, mut data) = (false, vec![]);
    for o in opts.split(',').filter(|o| !o.is_empty()) {
        match o.split_once('=') {
            Some(("size", n)) => data.push(format!("size={}", cage::bytes(n)?)),
            Some(("mode", m)) if u32::from_str_radix(m, 8).is_ok_and(|m| m <= 0o1777) => data.push(o.to_string()),
            None if o == "exec" => exec = true,
            None if matches!(o, "rw" | "noexec" | "nosuid" | "nodev") => {}
            Some(("uid" | "gid", _)) => {}
            _ => return None,
        }
    }
    (p.starts_with('/') && p.len() > 1).then(|| (p.trim_end_matches('/').to_string(), exec, data.join(",")))
}

/// --ulimit NAME=SOFT[:HARD] (docker と同じ。-1 と unlimited は限りなし)
fn ulimit_of(v: &str) -> Option<(i32, u64, u64)> {
    let (n, v) = v.split_once('=')?;
    let r = match n {
        "nofile" => libc::RLIMIT_NOFILE,
        "nproc" => libc::RLIMIT_NPROC,
        "core" => libc::RLIMIT_CORE,
        "fsize" => libc::RLIMIT_FSIZE,
        "stack" => libc::RLIMIT_STACK,
        "memlock" => libc::RLIMIT_MEMLOCK,
        "as" => libc::RLIMIT_AS,
        "cpu" => libc::RLIMIT_CPU,
        "data" => libc::RLIMIT_DATA,
        _ => return None,
    };
    let num = |s: &str| if matches!(s, "-1" | "unlimited") { Some(libc::RLIM_INFINITY) } else { s.parse().ok() };
    let (soft, hard) = v.split_once(':').unwrap_or((v, v));
    let (soft, hard) = (num(soft)?, num(hard)?);
    (soft <= hard).then_some((r as i32, soft, hard))
}

/// cap をみな捨て、もう持てないように (root に見せていても、exec のあとも)
fn drop_caps() -> std::io::Result<()> {
    for c in 0..64 {
        // 64 より前の、カーネルの知らない番号は EINVAL
        if unsafe { libc::prctl(libc::PR_CAPBSET_DROP, c, 0, 0, 0) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EINVAL) {
                return Err(e);
            }
            break;
        }
    }
    unsafe { libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0) };
    // _LINUX_CAPABILITY_VERSION_3 と自分、effective / permitted / inheritable を 2 組
    let (head, none) = ([0x2008_0522u32, 0], [0u32; 6]);
    if unsafe { libc::syscall(libc::SYS_capset, head.as_ptr(), none.as_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn fail(what: impl std::fmt::Display) -> ! {
    eprintln!("aibox: {}", what);
    std::process::exit(125);
}

fn cstr(s: &str) -> std::ffi::CString {
    std::ffi::CString::new(s).unwrap_or_else(|_| fail(format!("{}: NUL in path", s)))
}

fn mount(src: Option<&str>, target: &std::path::Path, fstype: Option<&str>, flags: libc::c_ulong) -> std::io::Result<()> {
    mount_with(src, target, fstype, flags, "")
}

fn mount_with(src: Option<&str>, target: &std::path::Path, fstype: Option<&str>, flags: libc::c_ulong, data: &str) -> std::io::Result<()> {
    let src = src.map(cstr);
    let t = cstr(&target.display().to_string());
    let ty = fstype.map(cstr);
    let data = (!data.is_empty()).then(|| cstr(data));
    let r = unsafe { libc::mount(src.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()), t.as_ptr(), ty.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()), flags, data.as_ref().map_or(std::ptr::null(), |c| c.as_ptr().cast())) };
    if r != 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

/// マウント t を読むだけに。いまの印 (nosuid、nodev、noexec、atime) は言いなおす: 外から受けついだものは外せないので、
/// 言わないと EPERM になる (Linux も aios も)
pub fn read_only(t: &std::path::Path) -> std::io::Result<()> {
    let t = std::fs::canonicalize(t)?;
    let info = std::fs::read_to_string("/proc/self/mountinfo")?;
    // 名前の中の空白などは \040 の形 (8 進)
    let plain = |s: &str| {
        let mut parts = s.split('\\');
        let mut out = parts.next().unwrap_or("").to_string();
        for p in parts {
            match p.get(..3).and_then(|o| u8::from_str_radix(o, 8).ok()) {
                Some(c) => {
                    out.push(c as char);
                    out.push_str(&p[3..]);
                }
                None => {
                    out.push('\\');
                    out.push_str(p);
                }
            }
        }
        out
    };
    let mut flags = libc::MS_REMOUNT | libc::MS_BIND | libc::MS_RDONLY;
    let now = info.lines().rev().map(|l| l.split(' ').collect::<Vec<_>>()).find(|f| f.len() > 5 && std::path::Path::new(&plain(f[4])) == t);
    for o in now.iter().flat_map(|f| f[5].split(',')) {
        flags |= match o {
            "nosuid" => libc::MS_NOSUID,
            "nodev" => libc::MS_NODEV,
            "noexec" => libc::MS_NOEXEC,
            "noatime" => libc::MS_NOATIME,
            "nodiratime" => libc::MS_NODIRATIME,
            "relatime" => libc::MS_RELATIME,
            _ => 0,
        };
    }
    mount(None, &t, None, flags)
}

/// dev/pts に、外と分かれた端末の組をつけて、dev/ptmx をそこへのリンクに (tmux、script、vim の :terminal が使う)。
/// devpts のないカーネルでは、なにもしない
fn add_pts(dev: &std::path::Path) {
    let p = dev.join("pts");
    if std::fs::create_dir(&p).is_err() {
        return;
    }
    let t = cstr(&p.display().to_string());
    let r = unsafe { libc::mount(c"devpts".as_ptr(), t.as_ptr(), c"devpts".as_ptr(), libc::MS_NOSUID | libc::MS_NOEXEC, c"newinstance,ptmxmode=0666,mode=0620".as_ptr().cast()) };
    if r != 0 {
        let _ = std::fs::remove_dir(&p);
        return;
    }
    let _ = std::os::unix::fs::symlink("pts/ptmx", dev.join("ptmx"));
}

/// IMAGE を置き場 (かディレクトリ) の manifest の記述に: (どこにあるか, 記述, 名前)
fn find_image(arg: &str) -> (ocistore::Layout, serde_json::Value, String) {
    find_or_pull(arg, true).unwrap_or_else(|e| fail(e))
}

fn find_or_pull(arg: &str, pull: bool) -> Result<(ocistore::Layout, serde_json::Value, String), String> {
    let p = std::path::Path::new(arg);
    // パスは / ./ ../ で始まるか .tar で終わるもの (ほかは名前: 置き場か registry)
    let path = arg.starts_with('/') || arg.starts_with("./") || arg.starts_with("../") || arg.ends_with(".tar");
    if path && !p.exists() {
        return Err(format!("{}: no such file or directory", arg));
    }
    if path && p.is_dir() {
        let l = ocistore::Layout { dir: p.to_path_buf() };
        let d = ocistore::pick(&l.index()).ok_or_else(|| format!("{}: no image in index.json", arg))?;
        let name = p.file_name().map_or("image".into(), |n| n.to_string_lossy().to_string());
        return Ok((l, d, name));
    }
    let st = ocistore::store();
    if path {
        let got = ocistore::import_archive(p, &st).map_err(|e| format!("{}: {}", arg, e))?;
        let (name, d) = got.into_iter().next().ok_or_else(|| format!("{}: no image", arg))?;
        return Ok((st, d, name));
    }
    let r = ocistore::Ref::parse(arg);
    let mut names = vec![arg.to_string(), r.full()];
    if r.registry == "docker.io" && r.repo.starts_with("library/") {
        names.push(format!("localhost/{}:{}", r.short(), r.tag));
    }
    for _ in 0..2 {
        if let Some((n, d)) = names.iter().find_map(|n| st.find(n).map(|d| (n.clone(), d))) {
            return Ok((st, d, n));
        }
        if !pull {
            return Err(format!("{}: no such image here (aibox does not build images: ap image, or docker build and docker save)", arg));
        }
        // 置き場になければ registry から (ap image pull)
        let ok = std::process::Command::new("aipkg").args(["image", "pull", arg]).status().is_ok_and(|s| s.success());
        if !ok {
            return Err(format!("{}: cannot pull", arg));
        }
    }
    Err(format!("{}: not found", arg))
}

/// image を置き場に出して、根をひろげる (名前、manifest の sha256、config、根)
fn open_image(arg: &str, pull: bool) -> Result<(String, String, serde_json::Value, std::path::PathBuf), String> {
    let (layout, desc, name) = find_or_pull(arg, pull)?;
    let (m, md) = ocistore::manifest(&layout, &desc).map_err(|e| format!("{}: {}", name, e))?;
    let cfg = m["config"]["digest"].as_str().and_then(|d| layout.read_json(d).ok()).ok_or_else(|| format!("{}: no config", name))?;
    let root = ocistore::rootfs(&layout, &m, &md, &cfg, &mut |s| eprintln!("aibox: {}: {}", name, s)).map_err(|e| format!("{}: {}", name, e))?;
    Ok((name, md, cfg, root))
}

fn run_image(o: &Image, args: &[String], ports: Option<&[u16]>, deny: &[u32], kill: &[u32], verbose: bool) -> ! {
    use std::os::unix::fs::PermissionsExt;
    let (name, md, cfg, root) = open_image(o.image.as_deref().unwrap(), true).unwrap_or_else(|e| fail(e));
    let c = &cfg["config"];
    let strs = |v: &serde_json::Value| -> Vec<String> { v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default() };

    // だれとして: -u か image の User (名前か番号、:group)。なければ root
    let user = o.user.clone().or_else(|| c["User"].as_str().filter(|u| !u.is_empty()).map(String::from)).unwrap_or_else(|| "0".into());
    let (u, g) = match user.split_once(':') {
        Some((u, g)) => (u.to_string(), Some(g.to_string())),
        None => (user.clone(), None),
    };
    let pw = ocistore::passwd(&root, &u);
    let uid: u32 = u.parse().ok().or(pw.as_ref().map(|p| p.0)).unwrap_or_else(|| fail(format!("{}: no user {} in /etc/passwd", name, u)));
    let gid: u32 = match &g {
        Some(g) => g.parse().ok().or_else(|| ocistore::group(&root, g)).unwrap_or_else(|| fail(format!("{}: no group {} in /etc/group", name, g))),
        None => pw.as_ref().map_or(uid, |p| p.1),
    };
    let home = pw.as_ref().map(|p| p.2.clone()).filter(|h| !h.is_empty()).unwrap_or_else(|| if uid == 0 { "/root".into() } else { "/".into() });
    let host = o.hostname.clone().unwrap_or_else(|| ocistore::Ref::parse(&name).short()).chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(63).collect::<String>();
    let host = if host.is_empty() { "aibox".to_string() } else { host };

    // 動かすもの: Entrypoint (か --entrypoint) と、ARG (なければ Cmd。--entrypoint は image の Cmd も消す: docker と同じ)
    let mut argv: Vec<String> = match &o.entrypoint {
        Some(e) => e.clone(),
        None => strs(&c["Entrypoint"]),
    };
    argv.extend(if args.is_empty() && o.entrypoint.is_none() { strs(&c["Cmd"]) } else { args.to_vec() });
    if argv.is_empty() {
        fail(format!("{}: no command (no Entrypoint or Cmd; give ARG)", name));
    }
    let workdir = o.workdir.as_deref().or(c["WorkingDir"].as_str()).filter(|w| !w.is_empty()).unwrap_or("/").to_string();
    let stop = o.stop.or_else(|| c["StopSignal"].as_str().and_then(signal_of)).unwrap_or(libc::SIGTERM);

    // 環境: image の Env、PATH と HOME と HOSTNAME (なければ)、外の TERM、-e
    let mut env: Vec<(String, String)> = strs(&c["Env"]).iter().filter_map(|e| e.split_once('=').map(|(k, v)| (k.to_string(), v.to_string()))).collect();
    let set = |env: &mut Vec<(String, String)>, k: &str, v: String, over: bool| match env.iter_mut().find(|(n, _)| n == k) {
        Some(e) if over => e.1 = v,
        Some(_) => {}
        None => env.push((k.to_string(), v)),
    };
    set(&mut env, "PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into(), false);
    set(&mut env, "HOSTNAME", host.clone(), true);
    set(&mut env, "HOME", home.clone(), false);
    if let Ok(t) = std::env::var("TERM") {
        set(&mut env, "TERM", t, false);
    }
    for e in &o.env {
        match e.split_once('=') {
            Some((k, v)) => set(&mut env, k, v.to_string(), true),
            None => {
                if let Ok(v) = std::env::var(e) {
                    set(&mut env, e, v, true)
                }
            }
        }
    }
    if verbose {
        eprintln!("aibox: {} {} uid {} gid {} home {} cwd {}", name, &md[..19], uid, gid, home, workdir);
        eprintln!("aibox: root {}", root.display());
    }

    // 上限のついた入れものに (aiosd が作る。口 held がつながっているあいだだけ)。頼まれた上限がつかなければ動かさない
    let held = match cage::ask(&o.limits) {
        Ok(c) => Some(c),
        Err(e) if o.limits.asked() => fail(format!("limits: {}", e)),
        Err(e) => {
            // もう入れものの中なら、外の上限のまま
            if !e.ends_with("already in a box") {
                eprintln!("aibox: no limits on memory and processes: {}", e);
            }
            None
        }
    };

    // volume のディスクの上限も aiosd に。つかなければ動かさない
    for b in &o.binds {
        if let Some(n) = b.size {
            volume::ask(cage::SOCK, std::path::Path::new(&b.host), n).unwrap_or_else(|e| fail(format!("-b size: {}", e)));
        }
    }

    if o.net.mode == netgate::Mode::Host && !(o.net.publish.is_empty() && o.net.link.is_empty() && o.net.allow.is_empty()) {
        fail("-p, --link and --allow are not for --net host");
    }
    // 外の口は、分ける前に持つ (使われていれば、ここで終わる)
    let socks = if o.net.isolated() { o.net.open().unwrap_or_else(|e| fail(e)) } else { vec![] };

    // ユーザーの namespace: 外の自分を中の uid と gid に (それより先に作る。中ではマウントと chroot ができる)
    let (me, mygid) = unsafe { (libc::getuid(), libc::getgid()) };
    let userns = || -> std::io::Result<()> {
        if unsafe { libc::unshare(libc::CLONE_NEWUSER) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        std::fs::write("/proc/self/uid_map", format!("{} {} 1\n", uid, me))?;
        std::fs::write("/proc/self/setgroups", "deny")?;
        std::fs::write("/proc/self/gid_map", format!("{} {} 1\n", gid, mygid))?;
        if unsafe { libc::unshare(libc::CLONE_NEWNS) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    };
    userns().unwrap_or_else(|e| fail(format!("namespace: {}", e)));
    let _ = mount(None, std::path::Path::new("/"), None, libc::MS_REC | libc::MS_PRIVATE);

    // -b の中のパス (なければ作る: Docker と同じ。根はまだ書ける)
    let mut binds = vec![];
    for Bind { host: h, path: p, ro, .. } in &o.binds {
        let t = ocistore::path_in(&root, p).unwrap_or_else(|| fail(format!("-b {}: bad path", p)));
        if !t.exists() {
            let made = if std::path::Path::new(h).is_dir() {
                std::fs::create_dir_all(&t)
            } else {
                t.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&t, b""))
            };
            made.unwrap_or_else(|e| fail(format!("-b {}: {}", p, e)));
        }
        binds.push((h.clone(), t, p.clone(), *ro));
    }
    // --tmpfs の場所 (なければ作る) と、いつもの /tmp
    let mut tmpfs = o.tmpfs.clone();
    if !tmpfs.iter().any(|t| t.0 == "/tmp") {
        tmpfs.insert(0, ("/tmp".into(), false, String::new()));
    }
    let tmpfs: Vec<_> = tmpfs
        .into_iter()
        .map(|(p, exec, data)| {
            let t = ocistore::path_in(&root, &p).unwrap_or_else(|| fail(format!("--tmpfs {}: bad path", p)));
            if let Err(e) = std::fs::create_dir_all(&t) {
                fail(format!("--tmpfs {}: {}", p, e));
            }
            (t, p, exec, data)
        })
        .collect();
    let need = |r: std::io::Result<()>, what: &str| r.unwrap_or_else(|e| fail(format!("mount {}: {}", what, e)));
    // 根を自分の上に (あとで読むだけに)
    need(mount(Some(&root.display().to_string()), &root, None, libc::MS_BIND | libc::MS_REC), "root");
    // /dev: 空の tmpfs に、外のデバイスをいくつか (ファイルの bind)
    let dev = root.join("dev");
    need(mount(Some("tmpfs"), &dev, Some("tmpfs"), libc::MS_NOSUID | libc::MS_NOEXEC), "/dev");
    let _ = std::fs::set_permissions(&dev, std::fs::Permissions::from_mode(0o755));
    for d in ["null", "zero", "full", "random", "urandom", "tty"] {
        let h = format!("/dev/{}", d);
        if std::path::Path::new(&h).exists() && std::fs::write(dev.join(d), b"").is_ok() {
            need(mount(Some(&h), &dev.join(d), None, libc::MS_BIND), &h);
        }
    }
    for (l, t) in [("fd", "/proc/self/fd"), ("stdin", "/proc/self/fd/0"), ("stdout", "/proc/self/fd/1"), ("stderr", "/proc/self/fd/2")] {
        let _ = std::os::unix::fs::symlink(t, dev.join(l));
    }
    if std::fs::create_dir(dev.join("shm")).is_ok() {
        let _ = std::fs::set_permissions(dev.join("shm"), std::fs::Permissions::from_mode(0o1777));
    }
    add_pts(&dev);
    // /tmp と --tmpfs (書けるところのファイルは動かせない: docker の --tmpfs の既定と同じ印)
    let plain = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
    let mut write = vec!["/dev".to_string()];
    for (t, p, exec, data) in &tmpfs {
        let flags = if *exec { plain & !libc::MS_NOEXEC } else { plain };
        need(mount_with(Some("tmpfs"), t, Some("tmpfs"), flags, data), p);
        write.push(p.clone());
    }
    // 家が空のディレクトリなら書ける tmpfs に (distroless の /home/nonroot、/root)
    if home != "/" && let Some(h) = ocistore::path_in(&root, &home) {
        if std::fs::read_dir(&h).is_ok_and(|mut d| d.next().is_none()) {
            need(mount(Some("tmpfs"), &h, Some("tmpfs"), plain), &home);
            let _ = std::fs::set_permissions(&h, std::fs::Permissions::from_mode(0o700));
            write.push(home.clone());
        }
    }
    // 名前を引くもの (外のもの。compose では、つながっているサービスの名前)
    for (f, from) in [("/etc/hosts", o.hosts.as_deref().unwrap_or("/etc/hosts")), ("/etc/resolv.conf", "/etc/resolv.conf")] {
        if let Some(t) = ocistore::path_in(&root, f).filter(|t| t.is_file() && std::path::Path::new(from).is_file()) {
            need(mount(Some(from), &t, None, libc::MS_BIND), f);
        }
    }
    for (h, t, p, ro) in &binds {
        need(mount(Some(h), t, None, libc::MS_BIND | libc::MS_REC), p);
        if *ro {
            need(read_only(t), p);
        } else {
            write.push(p.clone());
        }
    }
    // /sys/fs/cgroup に自分の入れもの (読むだけ): node などは memory.max を見て使う量を決める
    let cg = root.join("sys/fs/cgroup");
    if held.is_some() {
        let sys = root.join("sys");
        need(std::fs::create_dir_all(&sys), "/sys");
        need(mount_with(Some("tmpfs"), &sys, Some("tmpfs"), plain, "mode=755"), "/sys");
        need(std::fs::create_dir_all(&cg), "/sys/fs/cgroup");
        need(read_only(&sys), "/sys (ro)");
    }
    need(read_only(&root), "root (ro)");

    // PID と UTS と IPC (System V の共有メモリ: docker と同じく、コンテナごとに) と CGROUP と NET (--net host でなければ) を分けて、
    // 子が中の 1 番になる
    let mut ns = libc::CLONE_NEWPID | libc::CLONE_NEWUTS | libc::CLONE_NEWIPC | libc::CLONE_NEWCGROUP;
    if o.net.isolated() {
        ns |= libc::CLONE_NEWNET;
    }
    if unsafe { libc::unshare(ns) } != 0 {
        fail(format!("unshare: {}", std::io::Error::last_os_error()));
    }
    if ns & libc::CLONE_NEWNET != 0 {
        lo_up();
        o.net.apply(&socks).unwrap_or_else(|e| fail(e));
    }
    unsafe { libc::sethostname(host.as_ptr().cast(), host.len()) };
    // uname の形 (分けた UTS のもの。中のものはみな受けつぐ)
    let uname = o.uname.as_deref().unwrap_or("linux");
    if let Err(e) = std::fs::write("/proc/sys/kernel/uname", uname) {
        eprintln!("aibox: uname {}: {}", uname, e);
    }
    let child = unsafe { libc::fork() };
    if child < 0 {
        fail(format!("fork: {}", std::io::Error::last_os_error()));
    }
    if child == 0 {
        // 外の親が消えたら (kill -9 など)、中もみな止まる
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) };
        if let Err(e) = mount(Some("proc"), &root.join("proc"), Some("proc"), libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC) {
            eprintln!("aibox: mount /proc: {}", e);
        } else if let Err(e) = room::hide(&root.join("proc")) {
            fail(e);
        }
        if held.is_some() && let Err(e) = mount(Some("cgroup2"), &cg, Some("cgroup2"), plain | libc::MS_RDONLY) {
            eprintln!("aibox: mount /sys/fs/cgroup: {}", e);
        }
        // 口を持つのは外の親だけ (親が終われば、中のものもみな止まる)
        drop(held);
        drop(socks);
        let r = cstr(&root.display().to_string());
        if unsafe { libc::chroot(r.as_ptr()) } != 0 {
            fail(format!("chroot: {}", std::io::Error::last_os_error()));
        }
        let w = cstr(&workdir);
        if unsafe { libc::chdir(w.as_ptr()) } != 0 {
            fail(format!("{}: {}", workdir, std::io::Error::last_os_error()));
        }
        match landlock::restrict(&write, ports.filter(|p| !p.is_empty())) {
            Ok(missing) => {
                if verbose {
                    eprintln!("aibox: write {}", write.iter().filter(|w| !missing.contains(w)).cloned().collect::<Vec<_>>().join(" "));
                }
            }
            Err(e) => fail(e),
        }
        let core = libc::RLIMIT_CORE as i32;
        let default = (!o.ulimits.iter().any(|u| u.0 == core)).then_some((core, 0, 0));
        for (r, soft, hard) in o.ulimits.iter().copied().chain(default) {
            let l = libc::rlimit { rlim_cur: soft, rlim_max: hard };
            if unsafe { libc::setrlimit(r as _, &l) } != 0 {
                fail(format!("--ulimit: {}", std::io::Error::last_os_error()));
            }
        }
        if let Err(e) = drop_caps() {
            fail(format!("capabilities: {}", e));
        }
        // chroot も止める (pivot_root でなく chroot で入れたので、中で chroot できると外の / へ出られる)
        if let Err(e) = seccomp::restrict_image(deny, kill) {
            fail(e);
        }
        // 外の口は持ちこまない (healthcheck の口だけ、3 番に)
        let probe = o.probe.as_ref().map(|p| unsafe { libc::dup2(std::os::fd::AsRawFd::as_raw_fd(p), 3) });
        unsafe { libc::syscall(libc::SYS_close_range, 3u32 + probe.is_some() as u32, u32::MAX, 0u32) };
        if o.init || probe.is_some() {
            let c = unsafe { libc::fork() };
            if c < 0 {
                fail(format!("fork: {}", std::io::Error::last_os_error()));
            }
            if c > 0 {
                init(c, stop, probe, &env);
            }
            unsafe { libc::close(3) };
        }
        let e = std::process::Command::new(&argv[0]).args(&argv[1..]).env_clear().envs(env).exec();
        eprintln!("aibox: {}: {}", argv[0], e);
        std::process::exit(127);
    }
    STOP.store(stop, std::sync::atomic::Ordering::Relaxed);
    wait_child(child)
}
