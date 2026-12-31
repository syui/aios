// NET の namespace ごとの値 (/proc/sys/net。Linux の struct net の sysctl_*): 名前と形は sysctl.rs、使うところは inet.rs と unix.rs
//   書いていない NET は既定のまま (表に入れない)。新しい NET もはじめは既定 (Linux も親のものは受けつがない。輻輳制御の名前だけは
//   はじめの NET のものから)。書けるのは root と、その NET の CAP_NET_ADMIN を持つ人 (Linux の net_ctl_permissions)
use crate::cell::Bkl;
use alloc::collections::BTreeMap;

#[derive(Clone, Copy)]
pub struct NetConf {
    /// net.core.somaxconn: listen の backlog の上限
    pub somaxconn: u32,
    /// net.unix.max_dgram_qlen: UNIX のソケットの行列の長さ (作ったときのものを、ずっと使う)
    pub dgram_qlen: u32,
    /// net.ipv4.ip_local_port_range: ポート 0 のときに選ぶところ
    pub ports: (u16, u16),
    /// net.ipv4.ip_unprivileged_port_start: これより下のポートの bind には CAP_NET_BIND_SERVICE がいる
    pub prot_sock: u32,
    /// net.ipv4.tcp_keepalive_time、intvl、probes (TCP_KEEPIDLE などの既定)
    pub keepalive: [i32; 3],
    /// net.ipv4.tcp_congestion_control (tcpinfo::CONG の番号)
    pub cong: u8,
    /// net.ipv6.conf.{all,default,lo}.disable_ipv6 (分けた NET だけ。はじめの NET のものは addrconf::CONF)
    pub disable_ipv6: [i32; 3],
}

const DEFAULT: NetConf = NetConf { somaxconn: 4096, dgram_qlen: 10, ports: (32768, 60999), prot_sock: 1024, keepalive: [7200, 75, 9], cong: 0, disable_ipv6: [0; 3] };

static CONF: Bkl<BTreeMap<u64, NetConf>> = Bkl::new(BTreeMap::new());

/// netns (0 ははじめの NET) の値
pub fn get(netns: u64) -> NetConf {
    let m = CONF.get();
    m.get(&netns).copied().unwrap_or_else(|| {
        // all は 0 から、default と lo は起動の引数の ipv6.disable_ipv6 から (addrconf_init_net)
        let v = crate::addrconf::boot_disable();
        NetConf { cong: m.get(&0).map_or(0, |c| c.cong), disable_ipv6: [0, v, v], ..DEFAULT }
    })
}

/// いまのプロセスの NET の値
pub fn mine() -> NetConf {
    get(crate::ns::net().unwrap_or(0))
}

/// いまのプロセスの NET の値を変える (許しは sysctl.rs の may_write)
pub fn change(f: impl FnOnce(&mut NetConf)) {
    let n = crate::ns::net().unwrap_or(0);
    let mut c = get(n);
    f(&mut c);
    CONF.get().insert(n, c);
}

/// NET がなくなった
pub fn gone(netns: u64) {
    CONF.get().remove(&netns);
}
