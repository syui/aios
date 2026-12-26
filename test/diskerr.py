#!/usr/bin/env python3
# ディスクがしくじったときと、ext4 がこわれているときに、x86_64 のカーネルがそれを知らせるか: python3 test/diskerr.py BUSYBOX
#   BUSYBOX は静的な x86_64 のもの。カーネルは AIOS_KERNEL の ELF か、なければここでビルドする。/dev/kvm が使えれば KVM で
#   1. 読めないセクタと書けないセクタ (QEMU の blkdebug) のあるディスク (virtio-blk と NVMe): EIO が返り、どこかがログに出る
#      (Linux の "I/O error, dev vda, sector N op 0x0:(READ)")。書けないファイルの fsync はしくじりつづけ、カーネルは生きている
#   2. extent の木の頭がちがう inode: EUCLEAN が返り、ログに出て、スーパーブロックに書きのこす (s_state と s_error_count):
#      e2fsck は -f がなくても全部を調べて直す。次の起動でも、直すまで知らせる
# しくじった数を終了コードで
import os
import re
import shutil
import subprocess
import sys

top = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
out = os.path.join(top, "build", "diskerr")
# 128 MiB のディスクの終わりのほう: 読めないところ、書けないところ (どちらも mke2fs がまだ使っていないブロック)
READ, WRITE = 200000, 208000

INIT = r"""#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/bin
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t devtmpfs dev /dev 2>/dev/null
d=$(ls /sys/block | grep -E '^(vda|nvme0n1)$')
case $(sed -n 's/.*test=\([a-z]*\).*/\1/p' /proc/cmdline) in
bad)
  dd if=/dev/$d of=/dev/null bs=512 skip=READ count=1 2>&1 | grep -c -i 'error' | sed 's/^/read: /'
  dd if=/dev/$d of=/dev/null bs=512 skip=$((READ + 8)) count=1 2>/dev/null && echo "next: ok"
  # 空きをみな使うまで書けば、書けないところもどれかのファイルのもの
  i=0; while dd if=/dev/zero of=/f$i bs=1M count=8 2>/dev/null; do i=$((i+1)); done
  for n in 1 2; do
    k=0; for f in /f*; do dd if=/dev/null of=$f conv=fsync,notrunc 2>/dev/null || k=$((k+1)); done
    echo "fsync $n: $k of the files failed"
  done
  ls / > /dev/null && echo "alive: ok"
  ;;
broken)
  for n in 1 2 3; do cat /victim 2>&1 | sed 's/.*: /victim: /'; done
  cat /other; sync
  ;;
esac
echo "diskerr: done"
poweroff -f
""".replace("READ", str(READ))


def tool(name):
    return shutil.which(name) or shutil.which(name, path="/usr/sbin:/sbin:/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin") or sys.exit("diskerr: no " + name)


def run(*args, ok=(0,)):
    r = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    if ok is not None and r.returncode not in ok:
        sys.exit("diskerr: %s: %s" % (args, r.stdout.decode(errors="replace")))
    return r.returncode, r.stdout.decode(errors="replace")


def kernel():
    if os.environ.get("AIOS_KERNEL"):
        return os.environ["AIOS_KERNEL"]
    env = dict(os.environ, AIOS_INITRD="none", CARGO_TARGET_DIR=os.path.join(out, "target"))
    subprocess.run([os.path.join(top, "bin", "kernel-x86.sh")], env=env, check=True)
    return os.path.join(out, "target", "x86_64-unknown-none", "release", "aios")


def make(busybox):
    root, img = os.path.join(out, "root"), os.path.join(out, "root.img")
    shutil.rmtree(root, ignore_errors=True)
    for d in ("bin", "dev", "proc", "sys", "tmp"):
        os.makedirs(os.path.join(root, d))
    shutil.copy(busybox, os.path.join(root, "bin", "busybox"))
    for name, text in (("init", INIT), ("victim", "victim\n" * 1000), ("other", "other: ok\n")):
        with open(os.path.join(root, name), "w") as f:
            f.write(text)
    for f in ("init", "bin/busybox"):
        os.chmod(os.path.join(root, f), 0o755)
    if os.path.exists(img):
        os.remove(img)
    run(tool("mke2fs"), "-q", "-F", "-t", "ext4", "-b", "4096", "-E", "root_owner=0:0", "-d", root, img, "128M")
    return img


def boot(elf, img, name, dev, test):
    log = os.path.join(out, name + ".log")
    accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
    q = subprocess.Popen(["qemu-system-x86_64", "-M", "q35", "-accel", accel, "-cpu", "host" if accel == "kvm" else "max", "-smp", "2", "-m", "512M", "-display", "none", "-nic", "none",
                          "-serial", "file:" + log, "-no-reboot", "-kernel", elf, "-append", "console=ttyS0 root=/dev/%s rw test=%s" % ({"virtio-blk-pci": "vda", "nvme,serial=1": "nvme0n1"}[dev], test),
                          "-drive", "if=none,id=d,format=raw,werror=report,rerror=report,file=" + img, "-device", dev + ",drive=d"] + os.environ.get("AIOS_QEMU_ARGS", "").split(), stdin=subprocess.DEVNULL)
    try:
        q.wait(120)
    except subprocess.TimeoutExpired:
        q.kill()
        q.wait()
    with open(log, errors="replace") as f:
        return f.read().replace("\r", "")


def main():
    if len(sys.argv) != 2 or not os.path.isfile(sys.argv[1]):
        print("usage: python3 test/diskerr.py BUSYBOX   (a static x86_64 busybox)", file=sys.stderr)
        return 2
    os.makedirs(out, exist_ok=True)
    elf, img = kernel(), make(sys.argv[1])
    bad = 0

    def check(name, ok, why=""):
        nonlocal bad
        bad += not ok
        print("%s %s%s" % ("ok" if ok else "FAIL", name, "" if ok else ":\n   | " + str(why)[-3000:].replace("\n", "\n   | ")), flush=True)

    conf = os.path.join(out, "blkdebug")
    with open(conf, "w") as f:
        for ev, at in (("read_aio", READ), ("write_aio", WRITE)):
            f.write('[inject-error]\nevent = "%s"\nerrno = "5"\nsector = "%d"\nonce = "off"\n\n' % (ev, at))
    for dev, name in (("virtio-blk-pci", "vda"), ("nvme,serial=1", "nvme0n1")):
        # (snapshot=on だと、書きこみはしくじるディスクでなく、上の仮のファイルへ行く)
        shutil.copy(img, img + ".bad")
        t = boot(elf, "blkdebug:%s:%s" % (conf, img + ".bad"), name, dev, "bad")
        check("%s: a sector that cannot be read is EIO and in the log" % name, "read: 1\nnext: ok\n" in t.replace("read: 2\n", "read: 1\n") and "I/O error, dev %s, sector %d op 0x0:(READ)" % (name, READ) in t, t)
        w = [int(n) for n in re.findall(r"I/O error, dev %s, sector (\d+) op 0x1:\(WRITE\)" % name, t)]
        check("%s: a sector that cannot be written is in the log, and fsync fails until it is" % name, w and w[0] <= WRITE and all("fsync %d: 1 of the files failed\n" % n in t for n in (1, 2)) and "alive: ok" in t and "diskerr: done" in t, t)

    # inode の i_block の頭 (extent の magic 0xf30a) をちがうものに。debugfs が inode のチェックサムも書きなおす
    run(tool("debugfs"), "-w", "-R", "set_inode_field /victim block[0] 0x11112222", img)
    t = boot(elf, img, "broken", "virtio-blk-pci", "broken")
    check("a damaged inode is EUCLEAN, and in the log", t.count("victim: Structure needs cleaning") == 3 or t.count("victim: Unknown error 117") == 3, t)
    check("and the rest of the file system still works", "other: ok" in t and "extfs: error: corrupted file system" in t and "diskerr: done" in t, t)
    _, sb = run(tool("dumpe2fs"), "-h", img)
    n = re.search(r"FS Error count: +(\d+)", sb)
    check("the superblock says that it has errors", "with errors" in sb and n and int(n.group(1)) >= 1 and "extfs.rs" in sb, sb)
    t = boot(elf, img, "again", "virtio-blk-pci", "none")
    check("the next boot says it too", "extfs: the file system has errors (" in t and "diskerr: done" in t, t)
    code, text = run(tool("e2fsck"), "-y", img, ok=None)
    check("e2fsck checks all of it without -f, and repairs it", code == 1 and "Pass 5" in text, "%d %s" % (code, text))
    _, sb = run(tool("dumpe2fs"), "-h", img)
    t = boot(elf, img, "repaired", "virtio-blk-pci", "none")
    check("and then nothing is said", "with errors" not in sb and "has errors" not in t and "diskerr: done" in t, sb + t)
    print("diskerr: %d failed" % bad)
    return bad


if __name__ == "__main__":
    sys.exit(main())
