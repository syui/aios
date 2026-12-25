#!/bin/sh
# ip、networkctl、aios net: Linux のくせのまま打って正しく答えるか、わざとつながらなくしたとき、どこがわるいかを正しく言うか。
# aios の中で (sudo が要る)。10.0.2.2:8000 は test/vm.py の --www (slirp)。しくじった数を終了コードで返す
bad=0
say() { [ "$1" = 0 ] && echo "ok   $2" || { echo "FAIL $2: $3"; bad=$((bad + 1)); }; }
# has NAME TEXT WANT...: みな TEXT にあるか。hasnt は、どれもないか。is はちょうど同じか
has() {
  name=$1 text=$2 miss=
  shift 2
  for w; do case $text in *"$w"*) ;; *) miss="$miss [$w]" ;; esac; done
  [ -z "$miss" ]
  say $? "$name" "no$miss in: $text"
}
hasnt() {
  name=$1 text=$2 hit=
  shift 2
  for w; do case $text in *"$w"*) hit="$hit [$w]" ;; esac; done
  [ -z "$hit" ]
  say $? "$name" "$hit in: $text"
}
is() { [ "$2" = "$3" ]; say $? "$1" "[$2] is not [$3]"; }
# rc CODE CMD...: 終わりの番号 (出したものは $out)
rc() {
  want=$1
  shift
  out=$("$@" 2>&1)
  r=$?
  [ $r = "$want" ]
  say $? "$*" "exit $r, not $want: $out"
}
S='sudo -n'
WWW=10.0.2.2:8000
[ -x /tmp/netgate ] || { fetch http://$WWW/bin/netgate -o /tmp/netgate > /dev/null 2>&1; chmod 755 /tmp/netgate; }
[ -x /tmp/netgate ]
say $? 'the test program netgate is here' "http://$WWW/bin/netgate"

# nft (パッケージ nftables) は、わざと落とすところで使う。入っていなければ入れてみる
command -v nft > /dev/null || $S ap -Sy --noconfirm nftables > /tmp/nft.log 2>&1
command -v nft > /dev/null && nft=1 || { nft=; echo 'skip the firewall part: no nft (ap -S nftables did not work)'; }

echo '--- ip'
rc 0 ip addr show dev eth0
has 'ip addr shows both families' "$out" 'link/ether' 'inet 10.0.2.15/24' 'inet6 fe80::' 'valid_lft'
is 'ip -br -4 addr is one short line' "$(ip -br -4 addr show eth0)" 'eth0             UP             10.0.2.15/24 '
rc 0 ip -j addr show eth0
has 'ip -j addr is JSON' "$out" '"ifname":"eth0"' '"addr_info":[{' '"local":"10.0.2.15"' '"prefixlen":24'
is 'ip route show default' "$(ip route show default)" 'default via 10.0.2.2 dev eth0 '
rc 0 ip route get 1.1.1.1
has 'ip route get names the gateway and the source' "$out" '1.1.1.1 via 10.0.2.2 dev eth0 src 10.0.2.15'
rc 0 ip -s link show eth0
has 'ip -s link counts' "$out" 'RX: ' 'bytes' 'TX: '
rc 0 ip neigh
has 'ip neigh knows the gateway' "$out" '10.0.2.2 dev eth0 lladdr'
rc 0 ip -6 route
has 'ip -6 route' "$out" 'fe80::/64 dev eth0'
rc 1 ip addr show nope
is 'a missing interface' "$out" 'Device "nope" does not exist.'
rc 255 ip addr fly
rc 1 ip rule
has 'what aios does not have is said, with what to use' "$out" 'aios does not have this' 'ip route show table all'
rc 1 ip netns add x
has 'ip netns names aibox' "$out" 'aibox'
rc 1 ip link add br0 type bridge
rc 2 $S ip link set eth0 down
has 'eth0 stays up, and that is said' "$out" 'Not supported' 'keeps its interface up'
rc 2 ip addr add 10.9.9.9/24 dev eth0
has 'needs root' "$out" 'Operation not permitted'
rc 0 $S ip addr add 10.9.9.9/24 dev eth0
rc 2 $S ip addr add 10.9.9.9/24 dev eth0
has 'twice' "$out" 'RTNETLINK answers: File exists'
has 'both addresses are there' "$(ip -4 -br addr show eth0)" '10.0.2.15/24' '10.9.9.9/24'
rc 0 $S ip route add 172.16.0.0/12 via 10.0.2.2
has 'the new route is used' "$(ip route get 172.16.1.1)" '172.16.1.1 via 10.0.2.2'
rc 0 $S ip route del 172.16.0.0/12
rc 2 $S ip route del 172.16.0.0/12
is 'a route that is not there' "$out" 'RTNETLINK answers: No such process'
rc 0 $S ip addr del 10.9.9.9/24 dev eth0
hasnt 'the address is gone' "$(ip -4 addr)" 10.9.9.9
(timeout 3 ip monitor addr > /tmp/mon.out 2>&1 &)
sleep 0.5
$S ip addr add 10.9.9.8/24 dev eth0
$S ip addr del 10.9.9.8/24 dev eth0
sleep 0.5
has 'ip monitor tells both' "$(cat /tmp/mon.out)" 'inet 10.9.9.8/24' 'Deleted 2: eth0'

echo '--- aios net, nothing broken'
rc 0 aios net $WWW
has 'the route and the answer' "$out" 'on this network, dev eth0' "$WWW answers"
rc 0 aios net http://$WWW/netcmds.sh
has 'the HTTP answer' "$out" 'http      200 OK' 'is reachable'
rc 0 aios net http://$WWW/no-such-file
has '404 is an answer' "$out" 'http      404'
rc 0 aios net --json $WWW
has 'JSON' "$out" '"status": "ok"' '"checks": [' '"name": "connect"' '"ms": '
rc 2 aios net ftp://x
rc 2 aios net $WWW more
rc 0 aios get net --json
has 'aios get net has the interfaces and the listeners' "$out" '"addrs": [' '"mtu": 1500' '"listen": ['
has 'aios health looks at the network' "$(aios health)" 'ok    net       10.0.2.15/24 (DHCP)' 'default via 10.0.2.2'

echo '--- the other side'
rc 1 aios net 10.0.2.2:9
has 'refused' "$out" 'refuses port 9'
rc 1 aios net 10.0.2.77:80
has 'no such machine here' "$out" 'no machine has the address 10.0.2.77'
rc 1 aios net https://$WWW/
has 'not TLS' "$out" 'does not speak TLS' 'try http://'
rc 1 aios net http://10.0.2.2:9/
rc 1 aios net no-such-name.invalid
has 'no such name' "$out" 'no-such-name.invalid'

echo '--- ports here'
rc 1 aios net :3999
has 'nobody listens' "$out" 'nothing listens on port 3999'
/tmp/netgate serve 3999 hello > /dev/null 2>&1 &
pid=$!
sleep 0.5
rc 0 aios net :3999
has 'who listens' "$out" "netgate (pid $pid)" '3999' 'answers'
has 'aios get net.listen' "$(aios get net.listen --json)" '"port": 3999' '"program": "netgate"'
if [ "$nft" ]; then
  $S nft 'add table ip nettest; add chain ip nettest in { type filter hook input priority 0; }; add rule ip nettest in tcp dport 3999 drop'
  rc 1 aios net :3999
  has 'the firewall is in the way' "$out" 'crit  connect'
  $S nft delete table ip nettest
fi
kill $pid

if [ "$nft" ]; then
  echo '--- broken on purpose: firewall'
  $S nft 'add table ip nettest; add chain ip nettest out { type filter hook output priority 0; }; add rule ip nettest out tcp dport 8000 drop'
  rc 1 aios net $WWW -t 2
  has 'this machine drops it' "$out" 'the firewall of this machine drops it (output'
  $S nft delete table ip nettest
  rc 0 aios net $WWW
fi

echo '--- broken on purpose: DNS'
cp -P /etc/resolv.conf /tmp/resolv.keep
$S rm /etc/resolv.conf
echo 'nameserver 10.0.2.77' | $S tee /etc/resolv.conf > /dev/null
rc 1 aios net some.example
has 'the DNS server does not answer' "$out" '10.0.2.77'
rc 1 aios net
has 'and without a target' "$out" 'crit  dns'
echo | $S tee /etc/resolv.conf > /dev/null
rc 1 aios net some.example
has 'no DNS server at all' "$out" 'no DNS server in /etc/resolv.conf'
has 'health says so too' "$(aios health)" 'warn  net       no DNS server'
rc 0 aios net $WWW
$S cp -P --remove-destination /tmp/resolv.keep /etc/resolv.conf

echo '--- broken on purpose: route'
$S ip route del default
rc 1 aios net
has 'no default route' "$out" 'crit  route     no default route'
rc 1 aios net 1.1.1.1:443
has 'the same for a target, and the kernel says so at once' "$out" 'no default route' 'no route to 1.1.1.1'
rc 1 fetch http://1.1.1.1/
has 'fetch says how to find out why' "$out" 'Network unreachable' 'why: aios net http://1.1.1.1/'
rc 0 aios net $WWW
$S ip route add default via 10.0.2.99
rc 1 aios net -t 4 1.1.1.1:443
has 'a gateway that is not there' "$out" '10.0.2.99 does not answer'
hasnt 'and it does not blame a router' "$out" 'a router on the way'
$S ip route replace default via 10.0.2.2
is 'the route is back' "$(ip route show default)" 'default via 10.0.2.2 dev eth0 '

echo '--- broken on purpose: address, and back with networkctl'
rc 0 $S ip -4 addr flush dev eth0
has 'flush says how to get back' "$out" 'networkctl reconfigure eth0'
rc 1 aios net
has 'no address' "$out" 'crit  address   eth0 has no IPv4 address' 'networkctl reconfigure eth0'
rc 1 aios net $WWW
has 'the same for a target' "$out" 'eth0 has no IPv4 address'
has 'networkctl sees it' "$(networkctl status eth0)" 'Problem: eth0 has no IPv4 address'
rc 1 networkctl reconfigure eth0
has 'needs root' "$out" 'needs root'
rc 0 $S networkctl reconfigure eth0
has 'DHCP gives the address again' "$out" 'eth0: 10.0.2.15/24 via 10.0.2.2'
rc 0 aios net $WWW
rc 0 $S networkctl renew eth0
has 'renew' "$out" 'eth0: 10.0.2.15/24'
rc 0 networkctl
has 'the list' "$out" 'IDX LINK' 'eth0' 'routable' '2 links listed.'
rc 1 networkctl status nope
rc 1 $S networkctl down eth0

echo '--- in a box'
rc 1 aibox --no-net aios net $WWW
has 'only lo in there' "$out" 'only lo' '--no-net'
rc 1 aibox -n 80 aios net $WWW
has 'a port that is not let through' "$out" 'not allowed to connect to port 8000'
rc 0 aibox -n 8000 aios net $WWW

echo "netcmds: $bad failed"
exit $bad
