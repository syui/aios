#!/bin/zsh

set -e

ROOTFS="$(pwd)/root.x86_64"
BUILD_MODE="${1:-tarball}"
BUILD_DATE=$(date +%Y.%m.%d)
GPG_KEY=B6A582E551A2F6181A5CC99E338E6F42F9544D9B

echo "=== aios build $BUILD_DATE (mode: $BUILD_MODE) ==="

rm -rf $ROOTFS
mkdir -p $ROOTFS

pacstrap -c $ROOTFS base

if [[ ! -f $ROOTFS/etc/pacman.conf ]]; then
  cp /etc/pacman.conf $ROOTFS/etc/pacman.conf
fi

cp cfg/etc/pacman.d/mirrorlist $ROOTFS/etc/pacman.d/mirrorlist
sed -i 's/CheckSpace/#CheckSpace/' $ROOTFS/etc/pacman.conf
sed -i '/\[options\]/a NoUpgrade = etc/os-release' $ROOTFS/etc/pacman.conf

arch-chroot $ROOTFS /bin/sh -c 'pacman-key --init && pacman-key --populate archlinux'
arch-chroot $ROOTFS /bin/sh -c 'pacman -Syu --noconfirm vim git zsh rust gcc openssh jq nodejs pnpm uv zsh-autosuggestions zsh-syntax-highlighting zsh-history-substring-search uutils-coreutils sudo-rs nftables'

# AppArmor only on bare metal (cfg/image.zsh adds lsm=...apparmor... to the boot entry):
# in an nspawn container the host kernel's LSM is the host's business, and the
# tarball stays free of the python that apparmor pulls in.
if [[ "$BUILD_MODE" == "image" ]]; then
  arch-chroot $ROOTFS /bin/sh -c 'pacman -S --noconfirm linux-aios linux-firmware mkinitcpio apparmor intel-ucode amd-ucode'
  arch-chroot $ROOTFS /bin/sh -c 'systemctl enable apparmor.service'
fi

# PNPM_HOME=/usr/local/bin (not a dedicated pnpm dir): global bin shims land directly on
# the default PATH, so `claude` stays reachable even under a minimal PATH (e.g. a
# systemd service's) with no extra symlink step.
#
# pnpm skips packages' postinstall scripts by default (supply-chain safety) — but
# claude-code's postinstall is what actually fetches its native binary, so without it
# `claude` installs but exits with "claude native binary not installed" on every run.
# Find and run it explicitly; its path is content-hashed so can't be hardcoded.
arch-chroot $ROOTFS /bin/sh -c '
  export PNPM_HOME=/usr/local/bin PATH="/usr/local/bin:$PATH"
  pnpm add -g @anthropic-ai/claude-code
  node "$(find /usr/local/bin/store -path "*claude-code/install.cjs" | head -1)"
'

cat >> $ROOTFS/etc/pacman.conf <<'EOF'

[aios]
SigLevel = Required DatabaseOptional
Server = https://git.syui.ai/ai/repo/raw/branch/main/$arch/linux
EOF

cp cfg/aios.gpg $ROOTFS/aios.gpg
arch-chroot $ROOTFS /bin/sh -c "
  pacman-key --add /aios.gpg
  pacman-key --lsign-key $GPG_KEY
  rm /aios.gpg
"
synced=0
for i in 1 2 3 4 5; do
  if arch-chroot $ROOTFS /bin/sh -c 'pacman -Sy --noconfirm ailog aigpt aishell'; then
    synced=1; break
  fi
  echo "aios repo sync failed ($i/5), retrying in 10s..."
  sleep 10
done
[[ $synced == 1 ]] || { echo "error: aios repo unreachable after 5 attempts"; exit 1; }

arch-chroot $ROOTFS /bin/sh -c 'chsh -s /bin/zsh'
arch-chroot $ROOTFS /bin/sh -c 'useradd -m -G wheel -s /bin/zsh ai'
arch-chroot $ROOTFS /bin/sh -c 'passwd -l ai'
echo "ai ALL=(ALL:ALL) NOPASSWD: ALL" >> $ROOTFS/etc/sudoers

cp cfg/zshrc $ROOTFS/home/ai/.zshrc
arch-chroot $ROOTFS /bin/sh -c 'chown ai:ai /home/ai/.zshrc'

cp -r cfg/etc/. $ROOTFS/etc/
rm -f $ROOTFS/etc/ssh/sshd_config.d/20-systemd-userdb.conf
arch-chroot $ROOTFS /bin/sh -c 'systemctl enable nftables.service'
arch-chroot $ROOTFS /bin/sh -c 'systemctl mask sleep.target suspend.target hibernate.target hybrid-sleep.target'

# gnu-coreutils -> uutils-coreutils
arch-chroot $ROOTFS /bin/bash -c '
  for b in /usr/bin/uu-*; do [ -e "$b" ] || continue; n=${b##*/uu-}; [ "$n" = coreutils ] && continue; ln -sf "$b" "/usr/local/bin/$n"; done
  for p in sudo:sudo-rs su:su-rs visudo:visudo-rs; do t="/usr/bin/${p#*:}"; [ -e "$t" ] && ln -sf "$t" "/usr/local/bin/${p%:*}"; done
'

# pacman cache 削除 — downloaded pkg は runtime 不要 / イメージ軽量化
rm -rf $ROOTFS/var/cache/pacman/pkg

if [[ "$BUILD_MODE" == "image" ]]; then
  zsh cfg/image.zsh $ROOTFS
  echo "=== build complete: aios.img ==="
else
  tar czf aios.tar.gz --numeric-owner -C $ROOTFS .
  echo "=== build complete: aios.tar.gz ==="
fi
