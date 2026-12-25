#!/bin/sh
# aios の中で動かす (test/vm-boot.sh と test/mkusb.py): 入っている aikernel のファイルに、べつの Image を入れたパッケージを作る
#   kernelpkg.sh VERSION IMAGE OUT
set -e
ver=$1 image=$2 out=$3 d=$HOME/.kernelpkg
rm -rf "$d"
mkdir -p "$d/boot"
ap -Qlq aikernel | sed 's|^/||' | grep -v '/$' | grep -v '^boot/Image$' > "$d/list"
(cd / && xargs tar -cf - < "$d/list") | tar -xf - -C "$d"
cp "$image" "$d/boot/Image"
{
  echo 'pkgname = aikernel'
  echo "pkgver = $ver"
  echo "arch = $(ap -Qi aikernel | sed -n 's/^Architecture *: *//p')"
  echo 'backup = boot/loader/entries/aios.conf'
  sed -n '/^%PROVIDES%$/,/^$/s/^[^%].*/provides = &/p' /var/lib/aipkg/local/aikernel-*/desc
} > "$d/.PKGINFO"
cd "$d"
tar -cf "$out" .PKGINFO boot usr
