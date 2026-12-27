#!/bin/sh
# mount、umount、blkid (user/src/bin/mount.rs) と /etc/fstab を、Linux のくせのまま打つ。aios の中で root で (sudo -n sh mountcmds.sh)
# 像は test/extmount.c の mkfs で作る (MKFS にその道。なければ、CI の VM の口から取る)。しくじった数を終了コードで
bad=0
say() { [ "$1" = 0 ] && echo "ok   $2" || { echo "FAIL $2: $3"; bad=$((bad + 1)); }; }
# rc CODE WANT CMD...: 終わりの番号と、出したものに WANT があるか ('' なら見ない)
rc() {
  code=$1 want=$2
  shift 2
  out=$("$@" 2>&1)
  r=$?
  case $out in *"$want"*) hit=0 ;; *) hit=1 ;; esac
  [ $r = "$code" ] && [ $hit = 0 ]
  say $? "$*" "exit $r (not $code) or no [$want] in: $out"
}
d=$(mktemp -d "${1:-/root}/mountcmds.XXXXXX")
cd "$d" || exit 1
if [ -z "$MKFS" ]; then
  MKFS=$d/extmount
  fetch http://10.0.2.2:8000/bin/extmount -o "$MKFS" > /dev/null && chmod +x "$MKFS" || exit 1
fi
mkdir m n
name() { printf "$2" | dd of="$1" bs=1 seek=$((1024 + $3)) conv=notrunc 2> /dev/null; }
"$MKFS" mkfs a.img 4 4096 && "$MKFS" mkfs b.img 2 4096 || exit 1
name a.img data 120
name b.img '\1\2\3\4\5\6\7\10\11\12\13\14\15\16\17\20' 104

echo '--- blkid'
rc 0 'LABEL="data" UUID="' blkid a.img
rc 0 'TYPE="ext4"' blkid a.img
rc 0 '01020304-0506-0708-090a-0b0c0d0e0f10' blkid -s UUID -o value b.img
rc 0 ext2 blkid -sTYPE -ovalue b.img
rc 2 '' blkid /dev/null

echo '--- mount と umount'
rc 0 '' mount a.img m
rc 0 "on $d/m type ext4 (rw" mount
rc 0 "on $d/m type ext4" mount -t ext4
echo hello > m/f
rc 32 'already mounted or in use' mount -r "$(mount -t ext4 | sed -n "s| on $d/m .*||p")" n
rc 0 '' mount -o remount,ro m
rc 0 "on $d/m type ext4 (ro" mount
sh -c 'echo x > m/g' 2> /dev/null
[ ! -e m/g ]
say $? 'a read-only file system takes no writes' ''
rc 0 '' mount -o remount,rw,noexec m
rc 0 "on $d/m type ext4 (rw,noexec" mount
rc 0 '' mount --bind -o ro m n
rc 0 hello cat n/f
rc 32 'by the mounts below it' sh -c "mkdir m/x && mount -t tmpfs t m/x && umount m"
rc 0 '' umount -R m
rc 0 '' umount n
sleep 1000 < /dev/null &
p=$!
rc 0 '' mount -r a.img m
sh -c 'cd m && exec sleep 1000' &
q=$!
sleep 0.3
rc 32 "$q sleep" umount m
kill $p $q
wait $p $q 2> /dev/null
rc 0 '' umount m
rc 32 'not mounted' umount m
rc 32 'no such directory' mount a.img nothing
rc 0 '' mount -m a.img made/here
rc 0 '' umount made/here
rc 32 'is not a block device' mount /dev/zero m
dd if=/dev/zero of=zero.img bs=1M count=1 2> /dev/null
rc 32 'no file system that aios can mount' mount zero.img m
rc 32 'has no file system called nofs' mount -t nofs a.img m
rc 32 'a bad option' mount -o nosuchoption a.img m
rc 1 usage mount --nosuch
rc 1 usage umount
[ -z "$(blkid | grep loop)" ]
say $? 'every loop is free again' "$(blkid)"

echo '--- /etc/fstab'
cp /etc/fstab fstab.was
{
  echo '# comment'
  echo "$d/a.img $d/m auto defaults,nosuid 0 2"
  echo "UUID=01020304-0506-0708-090a-0b0c0d0e0f10 $d/n ext2 nofail,ro 0 2"
  echo "$d/no.img $d/o ext4 loop,nofail 0 0"
  echo "LABEL=nothing $d/made ext4 noauto 0 0"
  echo '/dev/none none swap defaults'
} > /etc/fstab
rc 0 "$d/o: $d/no.img is not here (nofail)" mount -a
rc 0 "on $d/m type ext4 (rw,nosuid" mount
rc 0 '' mount -a
[ "$(mount | grep -c " on $d/m ")" = 1 ]
say $? 'mount -a twice mounts once' ''
rc 32 'LABEL=nothing: no such device' mount "$d/made"
rc 32 'not in /etc/fstab' mount "$d"
# 装置があとから出てくる: --wait で待つ
(
  sleep 1
  "$MKFS" attach b.img 6
) &
rc 0 '' mount -a --wait=20
rc 0 "on $d/n type ext2 (ro" mount
rc 0 '' umount n
wait
"$MKFS" attach b.img 4 &
sleep 0.5
rc 0 'UUID="01020304' blkid
cp b.img c.img
"$MKFS" attach c.img 3 &
sleep 0.5
rc 32 'more than one device' mount "$d/n"
wait
# つけられなかったところには、だれも書けない。ディスクがもどれば、つけられる
echo "UUID=01020304-0506-0708-090a-0b0c0d0e0f10 $d/new/data ext2 defaults 0 2" > /etc/fstab
rc 32 'stays empty and read-only' mount -a --wait=0.1 --guard
rc 0 "missing on $d/new/data type tmpfs (ro" mount
sh -c 'echo x > new/data/x' 2> /dev/null
[ -z "$(ls -A new/data)" ]
say $? 'nobody writes under a missing disk' "$(ls -A new/data)"
rc 32 'no such device' mount "$d/new/data"
"$MKFS" attach b.img 3 &
sleep 0.5
rc 0 '' mount -a
rc 0 "on $d/new/data type ext2 (rw" mount
[ -z "$(mount | grep "^missing")" ]
say $? 'and the mark is gone' ''
rc 0 '' umount new/data
[ -z "$(ls -A new/data)" ]
say $? 'nothing was left on the disk below' "$(ls -A new/data)"
wait
cp fstab.was /etc/fstab
umount m
cd /
rm -rf "$d"
echo "mountcmds: $bad failed"
exit $bad
