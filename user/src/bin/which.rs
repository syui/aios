// which: PATH からコマンドを探して、見つかったパスを出す
//   which [-a] NAME...   -a (--all) は見つかったものをぜんぶ。見つからなければ stderr にそう言って、その数で終わる (GNU which と同じ)
use std::os::unix::fs::PermissionsExt;

fn main() {
    // 読み手のいないパイプに書いたら (| head など)、ほかのコマンドと同じように静かに終わる
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let mut all = false;
    let mut names = vec![];
    let mut args = std::env::args();
    let me = args.next().unwrap_or_else(|| "which".into());
    while let Some(a) = args.next() {
        match a.as_str() {
            "-a" | "--all" => all = true,
            "--" => names.extend(args.by_ref()),
            _ => names.push(a),
        }
    }
    if names.is_empty() {
        eprintln!("usage: which [-a] name...");
        std::process::exit(255);
    }
    let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    let mut missing = 0;
    for n in &names {
        let found: Vec<String> = if n.contains('/') {
            vec![n.clone()].into_iter().filter(|p| executable(p)).collect()
        } else {
            path.split(':').map(|d| format!("{}/{}", if d.is_empty() { "." } else { d }, n)).filter(|p| executable(p)).collect()
        };
        if found.is_empty() {
            missing += 1;
            let (dir, name) = match n.rsplit_once('/') {
                Some((d, b)) if n.starts_with(['/', '.']) => (d.to_string(), b),
                Some((d, b)) => (format!("./{}", d), b),
                None => (path.clone(), n.as_str()),
            };
            eprintln!("{}: no {} in ({})", me, name, dir);
        }
        for p in found.iter().take(if all { usize::MAX } else { 1 }) {
            println!("{}", p);
        }
    }
    std::process::exit(missing);
}

fn executable(p: &str) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
