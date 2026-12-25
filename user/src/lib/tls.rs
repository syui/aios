// https: rustls (暗号は ring)。ルート証明書は /etc/ssl/certs/ca-certificates.crt (パッケージの ca-certificates)。
// Linux のディストリビューションと同じく、システムの一覧がすべて。組みこみの webpki-roots は、そのファイルがない
// (入れる前や、ほかの OS) か、1 つも読めないときだけ
use crate::http::{self, ReadWrite, Url};
use rustls::crypto::ring::kx_group::{SECP256R1, SECP384R1, X25519};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::io;
use std::sync::Arc;

#[path = "pqkx.rs"]
mod pqkx;

const CA_FILE: &str = "/etc/ssl/certs/ca-certificates.crt";

pub fn config() -> io::Result<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    if let Ok(certs) = CertificateDer::pem_file_iter(CA_FILE) {
        for c in certs.flatten() {
            let _ = roots.add(c);
        }
    }
    // いっしょに入れると、ca-certificates が外した認証局を組みこみの一覧がまだ信頼する (2026-10 の eMudhra の件:
    // cacert 2026-10-20 は emSign Root CA - C1 と ECC Root CA - C3 を外したが、webpki-roots 1.0.10 にはまだある)
    if roots.is_empty() {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }
    // 鍵の交換は、耐量子のもの (pqkx.rs) が先。はじめに送る鍵は 1 つめのものだけで、それを持たない相手は、つづきから選んで
    // 聞きなおす (1 往復ふえる)。耐量子のない相手とは P-384 から
    let mut provider = rustls::crypto::ring::default_provider();
    provider.kx_groups = vec![pqkx::X25519MLKEM768, pqkx::SECP384R1MLKEM1024, SECP384R1, X25519, SECP256R1];
    let cfg = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

pub fn connect(url: &Url) -> io::Result<Box<dyn ReadWrite>> {
    let name = ServerName::try_from(url.host.to_string()).map_err(io::Error::other)?;
    let conn = ClientConnection::new(config()?, name).map_err(io::Error::other)?;
    let sock = http::tcp(url)?;
    Ok(Box::new(Eof(StreamOwned::new(conn, Quiet(sock)))))
}

/// 相手がもう切っていても SIGPIPE の出ないソケット。std の TcpStream は、write は MSG_NOSIGNAL の send なのに、write_vectored
/// (rustls が使う) は writev なので、SIGPIPE をもとにもどしたプログラム (aios や fetch) は、わけを言う前に終わってしまう。
/// write_vectored を書かなければ、はじめのかたまりを write で送る (rustls の記録は 1 つが 1 かたまり)
pub struct Quiet(pub std::net::TcpStream);

impl io::Read for Quiet {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl io::Write for Quiet {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// close_notify を送らずに切るサーバーも多いので、その切断は終わりとして扱う
struct Eof<T>(T);

impl<T: io::Read> io::Read for Eof<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
            r => r,
        }
    }
}

impl<T: io::Write> io::Write for Eof<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{IoSlice, Read, Write};
    use std::net::{TcpListener, TcpStream};

    /// 切った相手へ、まとめ書きを、しくじるまでと、もう 1 度。SIGPIPE が来たか
    fn piped(wrap: fn(TcpStream) -> Box<dyn Write>) -> bool {
        // このスレッドで止めておけば、SIG_IGN でもたまって見える (Linux の sig_ignored)。ほかのテストには届かない
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigaddset(&mut set, libc::SIGPIPE);
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        }
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        c.write_all(b"unread").unwrap();
        // 読まずに切る: RST
        drop(l.accept().unwrap());
        assert!(c.read(&mut [0]).is_err());
        let mut w = wrap(c);
        for _ in 0..2 {
            let _ = w.write_vectored(&[IoSlice::new(b"a"), IoSlice::new(b"b")]);
        }
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigpending(&mut set);
            libc::sigismember(&set, libc::SIGPIPE) == 1
        }
    }

    #[test]
    fn no_sigpipe() {
        let run = |w: fn(TcpStream) -> Box<dyn Write>| std::thread::spawn(move || piped(w)).join().unwrap();
        assert!(run(|c| Box::new(c)));
        assert!(!run(|c| Box::new(Quiet(c))));
    }
}
