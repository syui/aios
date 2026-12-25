#!/bin/sh
# aios log (いつ、何が起きたか) と aios why (サービスがなぜしくじっているか)。aios の中で (sudo が要る)。init も新しいもので
# 起動していること (/var/log/init.log を書くのは init)。しくじった数を終了コードで返す。機械を起動しなおすところは見ない
# (user/src/lib/events.rs の単体テストが、電源が切れたあとの起動などを見る)
bad=0
say() { [ "$1" = 0 ] && echo "ok   $2" || { echo "FAIL $2: $3"; bad=$((bad + 1)); }; }
# has NAME TEXT WANT...: みな TEXT にあるか。hasnt は、どれもないか
has() {
  name=$1 text=$2 miss=
  shift 2
  for w; do case $text in *"$w"*) ;; *) miss="$miss [$w]" ;; esac; done
  [ -z "$miss" ]
  say $? "$name" "no$miss in: $text"
}
hasnt() { case $2 in *"$3"*) say 1 "$1" "[$3] in: $2" ;; *) say 0 "$1" ;; esac; }
me=$(id -un)
u=evdemo
conf=/etc/$u.conf
clean() {
  sudo -n systemctl stop $u > /dev/null 2>&1
  sudo -n systemctl stop ${u}2 > /dev/null 2>&1
  sudo -n rm -f /etc/systemd/system/$u.service /etc/systemd/system/${u}2.service /etc/systemd/system/${u}3.service /usr/bin/$u $conf /etc/evother.conf /var/log/$u.service.log /var/log/${u}2.service.log /var/log/${u}3.service.log
  sudo -n systemctl daemon-reload
}
clean
# このテストがはじめてからのものだけを見る (記録には、前の回のものも残っている)
t0=$(date '+%Y-%m-%d %H:%M:%S')
n0=$(sudo -n cat /var/log/init.log | wc -l)
printf '#!/bin/sh\n. %s || exit 7\n[ "$MODE" = good ] || { echo "%s: bad MODE=$MODE"; exit 3; }\nexec sleep 100000\n' $conf $u > /tmp/$u
sudo -n install -m 755 /tmp/$u /usr/bin/$u
echo MODE=good | sudo -n tee $conf > /dev/null
printf '[Unit]\nDescription=reads its file\n[Service]\nExecStart=/usr/bin/sh /usr/bin/%s\nRestart=always\nRestartSec=0.2\n' $u | sudo -n tee /etc/systemd/system/$u.service > /dev/null
printf '[Unit]\nDescription=not there\n[Service]\nExecStart=/usr/bin/no-such-program\n' | sudo -n tee /etc/systemd/system/${u}2.service > /dev/null
sudo -n systemctl daemon-reload

has "the boot" "$(aios log -k boot --since boot)" "started, kernel $(uname -r)" " services"
# 動いていて (10 秒より長く)、設定を変えて起こしなおすと、倒れる
aios do service start $u > /dev/null
has "started, and by whom" "$(aios log $u -k service --since "$t0")" "$u started (by $me)"
sleep 11
echo x=1 | sudo -n tee /etc/evother.conf > /dev/null
echo MODE=wrong | sudo -n tee $conf > /dev/null
sudo -n systemctl restart $u
sleep 2
out=$(aios log $u --since "$t0")
has "restarted, then failed" "$out" "$u restarted (by $me)" "! " "$u failed right away: exit 3, init starts it again" "[aios why $u]" "$conf changed"
hasnt "the stop of a restart is not a line of its own" "$out" "$u stopped"
[ "$(sudo -n tail -n +$((n0 + 1)) /var/log/init.log | grep -c "\"unit\":\"$u.service\"")" -le 8 ]
say $? "a service that fails again and again does not fill the log" "$(sudo -n grep "\"unit\":\"$u.service\"" /var/log/init.log | tail -12)"
out=$(aios why $u)
has "why" "$out" "$u: failed" "exit 3" "ran well" "changed in between" "conf  /etc/evother.conf changed" "$u: bad MODE=wrong  ("
case $(echo "$out" | grep "$conf changed") in *"* "*) r=0 ;; *) r=1 ;; esac
say $r "why marks its own file" "$out"
case $(echo "$out" | grep "/etc/evother.conf") in *"* "*) r=1 ;; *) r=0 ;; esac
say $r "why does not mark another file" "$out"
has "why --json" "$(aios why $u --json)" '"related": true' '"good"' '"how": "exit 3"'
has "health" "$(aios health)" "crit" "failed: $u: exit 3" "changed before that: $conf" "aios why "
# 直すと、もう failed でない
echo MODE=good | sudo -n tee $conf > /dev/null
sudo -n systemctl restart $u
sleep 1
has "why of one that runs" "$(aios why $u)" "$u: active" "exit 3"
hasnt "health after the repair" "$(aios health)" "$u: exit 3"
sudo -n systemctl stop $u
has "stopped, and by whom" "$(aios log $u -k service --since "$t0")" "$u stopped (by $me)"
# プログラムのないもの
sudo -n systemctl start ${u}2 > /dev/null 2>&1
sleep 0.5
has "no such program" "$(aios why ${u}2)" "exit 203 (init could not run the program" "ran well never"
# シグナルで終わったもの (落ちたプログラムの記録とのつながりは crash.sh で)
printf '[Unit]\nDescription=falls\n[Service]\nExecStart=/usr/bin/sh -c "kill -6 $$"\n' | sudo -n tee /etc/systemd/system/${u}3.service > /dev/null
sudo -n systemctl daemon-reload
sudo -n systemctl start ${u}3
sleep 3
has "killed by a signal" "$(sudo -n aios why ${u}3)" "${u}3: failed" "killed by SIGABRT"
has "why without a name" "$(aios why)" "${u}2: "
aios why no-such-service > /dev/null 2>&1
[ $? = 1 ]
say $? "why of no such service" "status"
# えらぶもの
hasnt "--kind" "$(aios log -k conf)" " service "
hasnt "--bad" "$(aios log --bad $u)" "started"
[ "$(aios log -n 2 --json | grep -c '"kind"')" = 2 ]
say $? "-n and --json" "$(aios log -n 2 --json)"
has "--until before everything" "$(aios log --until 2001-01-01)" "nothing like that"
aios log --since yesterdayish > /dev/null 2>&1
[ $? = 2 ]
say $? "a time it cannot read" "status"
has "the state tree" "$(aios get log.events)" "log.events"
# ふつうの人 (wheel でない): 読めるものだけで、倒れない
sudo -n useradd -M evuser > /dev/null 2>&1
# 落ちたものの記録は、フォルダーは見えて、ファイルは root と wheel だけ (名前が番号でないものは、aios は記録として読まない)
sudo -n mkdir -p /var/log/crash
sudo -n install -m 640 /dev/null /var/log/crash/evtest.json
has "for someone else" "$(sudo -n -u evuser aios log -n 100000 2>&1)" "started, kernel" "not shown" "crashed programs"
sudo -n rm -f /var/log/crash/evtest.json
clean
echo "events.sh: $bad failed"
exit $bad
