// 標準出力の読み手がいなくなったら、自分も終わる (aiear、aivoice、ainotify の listen と、aiear bar が使う)
// 書いてはじめて気づくのでは、できごとのないあいだ残る (ssh ごしに聞いていた人が切ったあとなど)

/// うしろで見はる。パイプとソケットの閉じたのは、頼まなくても poll に来る (ファイルなら、来ないまま)
pub fn exit_when_gone() {
    std::thread::spawn(|| {
        let mut p = libc::pollfd { fd: 1, events: 0, revents: 0 };
        while unsafe { libc::poll(&mut p, 1, -1) } < 0 {}
        std::process::exit(0);
    });
}
