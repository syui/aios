use super::*;

use crate::socket::tcp::Socket;

impl InterfaceInner {
    pub(crate) fn process_tcp<'frame>(
        &mut self,
        sockets: &mut SocketSet,
        ip_repr: IpRepr,
        ip_payload: &'frame [u8],
    ) -> Option<Packet<'frame>> {
        let (src_addr, dst_addr) = (ip_repr.src_addr(), ip_repr.dst_addr());
        // aios: TCP is between two unicast addresses (Linux's tcp_v4_rcv and tcp_v6_rcv take only PACKET_HOST, and a
        // martian source is dropped before). A SYN from 0.0.0.0 to a listening socket would answer to 0.0.0.0
        let unicast = |a: &IpAddress| a.is_unicast() && !self.is_broadcast(a);
        if !unicast(&src_addr) || !unicast(&dst_addr) {
            return None;
        }
        let tcp_packet = check!(TcpPacket::new_checked(ip_payload));
        let tcp_repr = check!(TcpRepr::parse(
            &tcp_packet,
            &src_addr,
            &dst_addr,
            &self.caps.checksum
        ));

        // aios: a socket that has this connection first, then a listening one (a retransmitted SYN belongs to the
        // half-open connection, wherever it is in the set)
        let ends = Key::Tcp(
            IpEndpoint::new(dst_addr, tcp_repr.dst_port),
            IpEndpoint::new(src_addr, tcp_repr.src_port),
        );
        sockets.settle(self);
        for key in [ends, Key::Listen] {
            let found = sockets.find(key, |s| {
                Socket::downcast_mut(s).is_some_and(|s| s.accepts(self, &ip_repr, &tcp_repr))
            });
            if let Some(tcp_socket) = found.and_then(Socket::downcast_mut) {
                return tcp_socket
                    .process(self, &ip_repr, &tcp_repr)
                    .map(|(ip, tcp)| Packet::new(ip, IpPayload::Tcp(tcp)));
            }
        }

        // aios: nor to a multicast destination (Linux's tcp_v4_rcv and tcp_v6_rcv drop what is not PACKET_HOST)
        if tcp_repr.control == TcpControl::Rst
            || ip_repr.dst_addr().is_unspecified()
            || ip_repr.src_addr().is_unspecified()
            || ip_repr.dst_addr().is_multicast()
        {
            // Never reply to a TCP RST packet with another TCP RST packet. We also never want to
            // send a TCP RST packet with unspecified addresses.
            return None;
        }

        // aios: the host's listeners
        let (ip, tcp) = match self.tcp_door.map(|f| f(sockets, &ip_repr, &tcp_repr)) {
            Some(TcpDoor::Drop) => return None,
            Some(TcpDoor::Socket(handle)) => {
                sockets.touch(handle);
                let tcp_socket = sockets.get_mut::<Socket>(handle);
                if !tcp_socket.accepts(self, &ip_repr, &tcp_repr) {
                    return None;
                }
                tcp_socket.process(self, &ip_repr, &tcp_repr)?
            }
            Some(TcpDoor::Cookie(c)) => Socket::cookie_reply(self, &ip_repr, &tcp_repr, c),
            // The packet wasn't handled by a socket, send a TCP RST packet.
            Some(TcpDoor::Closed) | None => Socket::rst_reply(&ip_repr, &tcp_repr),
        };
        Some(Packet::new(ip, IpPayload::Tcp(tcp)))
    }
}
