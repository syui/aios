#!/bin/sh
# systemctl、journalctl、dmesg を、Linux のくせのまま打って、正しい答えか、「ない」と言うか (だまってちがう答えを出さないか)。
# aios の中で (sudo が要る。init も新しいもので起動していること)。しくじった数を終了コードで返す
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
S='sudo -n systemctl'
clean() {
  $S unmask svcflap > /dev/null 2>&1
  $S disable --now svcok svcbad svcflap > /dev/null 2>&1
  $S stop svcok svcbad svcflap > /dev/null 2>&1
  sudo -n rm -f /etc/systemd/system/svcok.service.d/x.conf
  sudo -n rmdir /etc/systemd/system/svcok.service.d 2> /dev/null
  sudo -n rm -f /etc/systemd/system/svcok.service /etc/systemd/system/svcbad.service /etc/systemd/system/svcflap.service
  sudo -n rm -f /var/log/svcok.service.log /var/log/svcbad.service.log /var/log/svcflap.service.log
  sudo -n rm -f /var/log/init.at/svcok.service /var/log/init.at/svcbad.service /var/log/init.at/svcflap.service
  sudo -n rm -f /usr/bin/svcok
  $S daemon-reload
}
clean
unit() { printf "$2" | sudo -n tee "/etc/systemd/system/$1.service" > /dev/null; }
printf '#!/bin/sh\ntrap "echo got HUP" HUP\necho "<3>a bad thing"\nprintf "\\033[1mHello\\033[0m World\\n"\nn=0\nwhile :; do n=$((n + 1)); echo "tick $n"; sleep 1; done\n' > /tmp/svcok
sudo -n install -m 755 /tmp/svcok /usr/bin/svcok
unit svcok '[Unit]\nDescription=works\n[Service]\nExecStart=/usr/bin/sh /usr/bin/svcok\nExecReload=/bin/kill -HUP $MAINPID\n[Install]\nWantedBy=multi-user.target\n'
unit svcbad '[Unit]\nDescription=fails\n[Service]\nExecStart=/usr/bin/sh -c "echo no luck; exit 3"\n'
unit svcflap '[Unit]\nDescription=again and again\n[Service]\nExecStart=/usr/bin/sh -c "sleep 0.3; exit 4"\nRestart=always\nRestartSec=0.1\n'
rc 0 $S daemon-reload

echo '--- systemctl'
rc 1 systemctl is-enabled svcok
is 'is-enabled says disabled' "$out" disabled
rc 0 $S enable --now svcok
rc 0 systemctl is-enabled --quiet svcok
is 'and nothing more with --quiet' "$out" ''
rc 0 systemctl is-active -q svcok
is '-q is not a unit' "$out" ''
rc 0 systemctl --quiet is-active svcok.service
$S start svcbad svcflap
sleep 3
rc 3 systemctl is-active svcbad
rc 0 systemctl is-failed svcbad
rc 1 systemctl is-failed svcok
rc 4 systemctl is-active nosuch
rc 1 systemctl is-system-running
is 'a failed service makes it degraded' "$out" degraded
for o in '--failed' 'list-units --failed' 'list-units --state=failed' '--state failed --no-pager' 'list-units --failed --no-legend --plain'; do
  out=$(systemctl $o)
  has "systemctl $o" "$out" 'svcbad.service' 'svcflap.service'
  hasnt "systemctl $o: only those" "$out" 'svcok.service' 'aiosd.service'
done
is '--no-legend: rows only, the name first' "$(systemctl list-units --failed --no-legend 'svc*' | awk '{print $1}' | tr '\n' ' ')" 'svcbad.service svcflap.service '
has 'running' "$(systemctl list-units --type=service --state=running)" 'svcok.service' 'running'
is '-t timer: there is none' "$(systemctl list-units -t timer --no-legend)" ''
is 'show --value' "$(systemctl show -p ActiveState --value svcok)" active
is 'show, two names' "$(systemctl show svcbad -p Result -p ExecMainStatus | tr '\n' ' ')" 'Result=exit-code ExecMainStatus=3 '
is 'show of what is not there' "$(systemctl show nosuch --property=LoadState)" 'LoadState=not-found'
is 'show, its file' "$(systemctl show svcok -P FragmentPath)" /etc/systemd/system/svcok.service
rc 1 systemctl show svcok -p NoSuchThing
rc 0 systemctl status svcok --no-pager -l
has 'status' "$out" 'svcok.service - works' 'active (running)' 'enabled' 'Main PID' 'svcok: tick 1'
rc 0 systemctl status -n 2 svcok
is 'status -n 2' "$(echo "$out" | grep -c 'svcok: ')" 2
rc 3 systemctl status svcbad
has 'status of one that failed' "$out" 'failed' 'status=3' 'no luck' 'aios why svcbad'
rc 4 systemctl status nosuch
sudo -n mkdir -p /etc/systemd/system/svcok.service.d
printf '[Service]\nEnvironment=A=b\n' | sudo -n tee /etc/systemd/system/svcok.service.d/x.conf > /dev/null
has 'cat, with the drop-in' "$(systemctl cat svcok)" "# /etc/systemd/system/svcok.service" 'ExecStart=' "# /etc/systemd/system/svcok.service.d/x.conf" 'Environment=A=b'
has 'list-unit-files' "$(systemctl list-unit-files 'svc*')" 'svcok.service' 'enabled' 'static' '3 unit files'
pid=$(systemctl show -p MainPID --value svcok)
rc 0 $S reload svcok
rc 0 $S reload-or-restart svcok
sleep 2
is 'reload keeps the process' "$(systemctl show -p MainPID --value svcok)" "$pid"
has 'reload runs ExecReload=' "$(journalctl -u svcok -o cat)" 'got HUP'
rc 1 $S reload svcbad
has 'no ExecReload=' "$out" 'restart'
rc 0 $S try-restart svcok
[ "$(systemctl show -p MainPID --value svcok)" != "$pid" ]
say $? 'try-restart restarts' "the same pid $pid"
rc 0 $S kill -s KILL svcok
sleep 1
is 'kill -s KILL' "$(systemctl show svcok -p Result --value)" signal
rc 0 $S try-restart svcok
rc 3 systemctl is-active svcok
rc 0 $S reset-failed svcok
is 'reset-failed' "$(systemctl show svcok -p ActiveState --value)" inactive
$S stop svcflap
sudo -n rm -f /etc/systemd/system/svcflap.service
rc 0 $S mask svcflap
rc 1 $S start svcflap
has 'a masked one does not start' "$out" 'masked'
rc 0 $S unmask svcflap
rc 0 $S enable --now svcok
rc 1 $S start nosuch2
rc 1 $S enable nosuch2
if [ "$(id -u)" != 0 ]; then
  rc 4 systemctl stop svcok
fi
# できないものは、できないと
for o in '--user status' 'list-timers' 'edit svcok' '--nosuch' 'frobnicate' 'suspend' 'reboot svcok' 'set-default x'; do rc 1 systemctl $o; done
for o in '--nosuch' '+5'; do rc 1 systemctl $o; done
rc 0 systemctl --help

echo '--- journalctl'
rc 0 journalctl -u svcok -n5 --no-pager
is '-n5' "$(echo "$out" | wc -l)" 5
rc 0 journalctl -u svcok -g tick -n 3 -o cat
is '-o cat -n 3' "$(echo "$out" | grep -c '^tick [0-9]*$')" 3
has 'init tells when it started' "$(journalctl -u svcok)" 'init: svcok started' 'svcok: Hello World' 'svcok: tick 1'
has '--unit=, json' "$(journalctl --unit=svcok -o json -g 'bad thing' | head -1)" '"PRIORITY":"3"' '"MESSAGE":"a bad thing"' '"_SYSTEMD_UNIT":"svcok.service"' '"__REALTIME_TIMESTAMP":"'
rc 0 journalctl -p err -b -q
has '-p err' "$out" 'svcbad failed right away: exit 3' 'svcok: a bad thing'
hasnt '-p err: only those' "$out" 'tick'
rc 0 journalctl -u svcok -g 'hello.*world'
rc 1 journalctl -u svcok -g 'HELLO'
rc 1 journalctl -u svcok -g '('
# 時刻: いまからの 3 秒ぶんだけ
sleep 4
n=$(journalctl -u svcok --since '-3s' -o cat -q | wc -l)
[ "$n" -ge 2 ] && [ "$n" -le 5 ]
say $? '--since -3s' "$n lines, not 2 to 5"
out=$(journalctl -u svcok --since '-3s' -q -o short-unix | awk -v now="$(date +%s)" '{ if ($1 < now - 5 || $1 > now + 1) print "off:", $0, now }')
is 'the times are right' "$out" ''
is '--until' "$(journalctl -u svcok --until '2020-01-01' -q)" ''
is '--since tomorrow is nothing' "$(journalctl -u svcok --since "@$(($(date +%s) + 9999))" -q)" ''
rc 1 journalctl --since 'one fine day'
rc 1 journalctl -u nosuch
rc 1 journalctl -u svco
has 'a near name' "$out" 'svcok.service'
is '-r' "$(journalctl -u svcok -o cat -r -n 3 -g tick | cut -d' ' -f2 | sort -rnc 2>&1)" ''
has 'everything, this boot' "$(journalctl -b -q)" 'svcok: tick' 'svcbad failed right away' 'kernel: ' "started, kernel $(uname -r)"
is 'in the order of time' "$(journalctl -b -q -o short-unix | awk '{ if ($1 < p) n++; p = $1 } END { print n + 0 }')" 0
has '-k' "$(journalctl -k -q)" 'kernel: '
hasnt '-k: only the kernel' "$(journalctl -k -q)" 'svcok' 'init: '
is '--list-boots: the last is this one' "$(journalctl --list-boots | tail -1 | awk '{print $1, $2}')" "0 $(tr -d - < /proc/sys/kernel/random/boot_id)"
has '--disk-usage' "$(journalctl --disk-usage)" '/var/log'
timeout 4 journalctl -fu svcok -n 1 -o cat > /tmp/svcf.txt
n=$(grep -c tick /tmp/svcf.txt)
[ "$n" -ge 3 ] && [ -z "$(sort /tmp/svcf.txt | uniq -d)" ]
say $? '-fu' "$(cat /tmp/svcf.txt)"
for o in '--vacuum-size=1M' '--user' '--rotate' '-o verbose' '--nosuch' 'svcok' '-p loud' '-n x'; do rc 1 journalctl $o; done
sudo -n truncate -s 0 /var/log/svcok.service.log
sleep 3
n=$(journalctl -u svcok -b -q -g tick | wc -l)
[ "$n" -ge 1 ] && [ "$n" -le 5 ]
say $? 'after the log is emptied' "$n lines"

echo '--- dmesg'
rc 0 dmesg
is 'the same as /proc/kmsg' "$(dmesg | head -3)" "$(grep '^\[' /proc/kmsg | head -3)"
has 'dmesg -T' "$(dmesg -T | head -1)" "$(date +%Y)]"
is 'dmesg -t' "$(dmesg -t | head -1)" "$(dmesg | head -1 | sed 's/^\[[^]]*\] //')"
is 'dmesg -l debug is nothing' "$(dmesg -l debug)" ''
is 'dmesg --level=info,err is all' "$(dmesg --level=err,info --nopager | wc -l)" "$(dmesg | wc -l)"
has 'dmesg -J' "$(dmesg -J | head -5)" '"dmesg"' '"msg"'
for o in -c --clear --nosuch '-l loud' foo; do rc 1 dmesg $o; done
clean
echo "svccmds: $bad failed"
exit $bad
