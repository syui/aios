// System V の IPC (shm.rs、msg.rs、sem.rs) の、持ち主と許し (Linux の ipc/util.c の kern_ipc_perm)。
// 番号はみな外の (はじめのユーザーの namespace の) もので持ち、見せるときと受けるときに、見る人の namespace の番号に直す。
// 力 (CAP_IPC_OWNER と CAP_SYS_ADMIN) は、その IPC の namespace を作ったユーザーの namespace のもの: 自分で作った中 (コンテナ) の
// root は、中のみなのものを使えて、外のものには使えない
use crate::cred::{self, CAP_SYS_ADMIN};
use crate::ns;

const EPERM: i64 = 1;
const EACCES: i64 = 13;
const EOVERFLOW: i64 = 75;
const CAP_IPC_OWNER: u32 = 15;

pub struct Perm {
    pub key: i32,
    pub seq: u16,
    pub mode: u32,
    uid: u32,
    gid: u32,
    cuid: u32,
    cgid: u32,
}

/// uid と gid が、いまの IPC の namespace の持ち主のユーザーの namespace に写っているか。写っていなければ EOVERFLOW (Linux 7.5 の
/// kuid_has_mapping: 前は、中からは 65534 に見えるものができた)
fn mapped(uid: u32, gid: u32) -> Result<(), i64> {
    if ns::user_maps(ns::ipc_owner(), uid, gid) { Ok(()) } else { Err(-EOVERFLOW) }
}

impl Perm {
    /// 作る (持ち主は、いまの人。ipcget_new)
    pub fn new(key: i32, seq: u16, flags: u64) -> Perm {
        let c = cred::current();
        Perm { key, seq, mode: (flags & 0o777) as u32, uid: c.euid, gid: c.egid, cuid: c.euid, cgid: c.egid }
    }

    /// いまの人が作ってよいか (あふれや大きさより先に)
    pub fn may_create() -> Result<(), i64> {
        let c = cred::current();
        mapped(c.euid, c.egid)
    }

    /// Linux の ipcperms: flag の rwx (持ち主・組・ほかのどれでも) を、持ち主 (cuid か uid) なら上の 3 つ、組なら中の 3 つ、
    /// ほかは下の 3 つでくらべる。足りなければ CAP_IPC_OWNER。なければ EACCES
    pub fn check(&self, flag: u32) -> Result<(), i64> {
        let c = cred::current();
        let want = ((flag >> 6) | (flag >> 3) | flag) & 7;
        let mut have = self.mode;
        if self.mine() {
            have >>= 6;
        } else if c.in_group(self.cgid) || c.in_group(self.gid) {
            have >>= 3;
        }
        if want & !have & 7 == 0 || Self::capable(CAP_IPC_OWNER) { Ok(()) } else { Err(-EACCES) }
    }

    /// 持ち主か、作った人か
    pub fn mine(&self) -> bool {
        let c = cred::current();
        c.euid == self.cuid || c.euid == self.uid
    }

    /// いまの IPC の namespace に cap の力を持つか (ns_capable(ns->user_ns, cap))
    pub fn capable(cap: u32) -> bool {
        ns::ns_capable(cred::current(), ns::ipc_owner(), cap)
    }

    /// IPC_SET と IPC_RMID を許すか (Linux の ipcctl_obtain_check: 持ち主か作った人か CAP_SYS_ADMIN)
    pub fn control(&self) -> Result<(), i64> {
        if self.mine() || Self::capable(CAP_SYS_ADMIN) { Ok(()) } else { Err(-EPERM) }
    }

    /// IPC_SET の ipc64_perm (b のはじめ) の持ち主と組と mode に変える (ipc_update_perm)。番号は呼んだ人の namespace のもので、
    /// 地図にないものと -1 は EINVAL
    pub fn update(&mut self, b: &[u8]) -> Result<(), i64> {
        let w = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let (uid, gid) = (ns::take_uid(w(4))?, ns::take_gid(w(8))?);
        mapped(uid, gid)?;
        (self.uid, self.gid) = (uid, gid);
        self.mode = (self.mode & !0o777) | (w(20) & 0o777);
        Ok(())
    }

    /// uid、gid、cuid、cgid を、見る人の番号で (from_kuid_munged)
    pub fn ids(&self) -> [u32; 4] {
        [ns::show_uid(self.uid), ns::show_gid(self.gid), ns::show_uid(self.cuid), ns::show_gid(self.cgid)]
    }

    /// struct ipc64_perm (asm-generic: key、uid、gid、cuid、cgid、mode、seq) を b のはじめに
    pub fn put(&self, b: &mut [u8]) {
        b[..4].copy_from_slice(&self.key.to_le_bytes());
        for (i, v) in self.ids().iter().chain([&self.mode]).enumerate() {
            b[4 + i * 4..8 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        b[24..26].copy_from_slice(&self.seq.to_le_bytes());
    }
}
