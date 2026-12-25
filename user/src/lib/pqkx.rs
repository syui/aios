// TLS 1.3 の耐量子の鍵の交換 (draft-ietf-tls-ecdhe-mlkem): ふつうの ECDH (ring) と ML-KEM (FIPS 203) を
// 両方して、2 つの秘密をつなぐ。どちらかが破られても、もう片方が守る。いま録っておいて、量子計算機ができてから読む、ができない。
// ring には ML-KEM がないので、RustCrypto の ml-kem (Rust だけ。C のいる aws-lc-rs は使わない)。
// 乱数はみな ring の SystemRandom (getrandom)。ここは頼む側だけ (答える側の start_and_complete は使わない)
use ml_kem::kem::KeyExport;
use ml_kem::{DecapsulationKey768, DecapsulationKey1024, Decapsulate};
use ring::rand::{SecureRandom, SystemRandom};
use rustls::crypto::{ActiveKeyExchange, GetRandomFailed, SharedSecret, SupportedKxGroup, ring::kx_group};
use rustls::{Error, NamedGroup, PeerMisbehaved, ProtocolVersion};

/// X25519MLKEM768: ML-KEM のものが先 (名前とは逆)。いまのサーバーがほぼみな持つのはこれ
pub static X25519MLKEM768: &dyn SupportedKxGroup = &Hybrid { name: NamedGroup::X25519MLKEM768, ecdh: &kx_group::X25519 };
/// SecP384r1MLKEM1024: ECDH のものが先
pub static SECP384R1MLKEM1024: &dyn SupportedKxGroup = &Hybrid { name: NamedGroup::secp384r1MLKEM1024, ecdh: &kx_group::SECP384R1 };

#[derive(Debug)]
struct Hybrid {
    name: NamedGroup,
    ecdh: &'static &'static dyn SupportedKxGroup,
}

enum Kem {
    K768(Box<DecapsulationKey768>),
    K1024(Box<DecapsulationKey1024>),
}

struct Active {
    name: NamedGroup,
    ecdh: Box<dyn ActiveKeyExchange>,
    kem: Kem,
    share: Vec<u8>,
}

impl SupportedKxGroup for Hybrid {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let ecdh = self.ecdh.start()?;
        let mut seed = ml_kem::Seed::default();
        SystemRandom::new().fill(&mut seed).map_err(|_| GetRandomFailed)?;
        let (kem, share) = if self.name == NamedGroup::X25519MLKEM768 {
            let k = Box::new(DecapsulationKey768::from_seed(seed));
            let share = [&k.encapsulation_key().to_bytes()[..], ecdh.pub_key()].concat();
            (Kem::K768(k), share)
        } else {
            let k = Box::new(DecapsulationKey1024::from_seed(seed));
            let share = [ecdh.pub_key(), &k.encapsulation_key().to_bytes()[..]].concat();
            (Kem::K1024(k), share)
        };
        Ok(Box::new(Active { name: self.name, ecdh, kem, share }))
    }

    fn name(&self) -> NamedGroup {
        self.name
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        version == ProtocolVersion::TLSv1_3
    }
}

impl ActiveKeyExchange for Active {
    fn complete(self: Box<Self>, peer: &[u8]) -> Result<SharedSecret, Error> {
        // 長さがちがえば、ここでことわる (ML-KEM の暗号文は長さが決まっている)。中身のちがう暗号文は、ML-KEM では、でたらめな
        // 秘密になり (implicit rejection)、そのあとの Finished が合わない
        let bad = || Error::from(PeerMisbehaved::InvalidKeyShare);
        let secret = match self.kem {
            Kem::K768(k) => {
                let (ct, point) = peer.split_at_checked(1088).ok_or_else(bad)?;
                let e = self.ecdh.complete(point)?;
                [&k.decapsulate_slice(ct).map_err(|_| bad())?[..], e.secret_bytes()].concat()
            }
            Kem::K1024(k) => {
                let (point, ct) = peer.split_at_checked(97).ok_or_else(bad)?;
                let e = self.ecdh.complete(point)?;
                [e.secret_bytes(), &k.decapsulate_slice(ct).map_err(|_| bad())?[..]].concat()
            }
        };
        Ok(SharedSecret::from(secret))
    }

    fn pub_key(&self) -> &[u8] {
        &self.share
    }

    fn group(&self) -> NamedGroup {
        self.name
    }
}
