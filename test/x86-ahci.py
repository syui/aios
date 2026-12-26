#!/usr/bin/env python3
# SATA のディスク (AHCI: kernel/src/drivers/disk/ahci.rs) が QEMU の x86_64 の PC (q35 の ich9-ahci) で動くか: python3 test/x86-ahci.py BUSYBOX [名前...]
#   BUSYBOX は静的な x86_64 のもの。カーネルはここでビルドする (AIOS_KERNEL に ELF があればそれを)。/dev/kvm が使えれば KVM で
#   keep   root は USB。SATA のディスクは起動では起こさず、modprobe ahci のあとも読むだけ (ぜんぶ読んで、外の md5 と同じ。書けない。
#          1 バイトも変わらない)。光学ドライブと空のポートはとばす。/sys の木
#   root   SATA のディスクから起きる (rd.modules_load=ahci)。書いて、電源を切って、もう一度起きて同じか。e2fsck も。2 つのディスクに
#          いっしょに書く。捨てる (TRIM)
#   intx   同じことを INTx で (pci=nomsi)
#   bad    読めないセクタ: そこは EIO で、ほかは読める。1 度だけのしくじりは、出しなおして読める
#   slow   とても遅いディスク (1 つの読みが 30 秒より長い): 時間切れで COMRESET をして、出しなおして読める (1 分かかる。COMRESET を
#          見たら、速さのしばりを外す)
#   名前を書かなければ、slow のほかをみな。しくじった数を終了コードで
import hashlib
import importlib.util
import json
import os
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import time

top = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
out = os.path.join(top, "build", "x86-ahci")
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("x86disk", os.path.join(top, "test", "x86-disk.py"))
D = importlib.util.module_from_spec(spec)
spec.loader.exec_module(D)
D.out = out
MIB = 1 << 20
STICK, SATA = ("00000000-0000-4000-8000-0000000000%02x" % n for n in (0x50, 0x60))

INIT = r"""#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/bin
mount -t proc p /proc; mount -t sysfs s /sys; mount -t tmpfs t /tmp
echo "root: $(grep ' / ' /proc/mounts | cut -d' ' -f1,3)"
arg() { sed -n "s/.*aiostest=\([a-z]*\).*/\1/p" /proc/cmdline; }
same() { echo 3 > /proc/sys/vm/drop_caches; md5sum < $1 | cut -c1-32; }
load() { echo "aios-module ahci" > /tmp/ahci.ko; insmod /tmp/ahci.ko && echo "insmod: ok"; }
disk() { for d in /sys/block/sd*; do case $(readlink $d) in */ata$1/*) echo ${d##*/};; esac; done; }
case $(arg) in
keep)
  echo "before: $(ls /sys/block | tr '\n' ' ')"; load; d=$(disk 1); echo "after: $(ls /sys/block | tr '\n' ' ')"
  echo "link: $(readlink /sys/block/$d)"; s=/sys/block/$d
  echo "who: $(cat $s/device/vendor $s/device/model $s/device/rev $s/device/serial | sed 's/ *$//' | tr '\n' ',') $(cat $s/queue/rotational $s/queue/write_cache $s/queue/discard_max_bytes $s/queue/max_hw_sectors_kb $s/queue/nr_requests | tr '\n' ',')"
  echo "host: $(ls -d /sys/class/scsi_host/host* | wc -l) $(cat $s/device/../../scsi_host/host*/proc_name) $(ls /sys/bus/pci/drivers/ahci | grep -c ^0000)"
  echo "parts: $(awk '{print $4}' /proc/partitions | grep "^$d" | tr '\n' ' ')"
  echo "md5: $(same /dev/$d)"
  dd if=/dev/zero of=/dev/$d bs=512 count=1 conv=notrunc 2>&1 | sed -n 's/.*: /write: /p'
  blkdiscard /dev/$d 2>&1 | sed -n 's/.*: /discard: /p'
  mkdir /tmp/m; mount -t ext4 /dev/${d}2 /tmp/m 2>&1 | sed 's/^/mount: /'
  (dd if=/dev/$d bs=1M 2>/dev/null | md5sum > /tmp/1) & (dd if=/dev/$d bs=4k 2>/dev/null | md5sum > /tmp/2) & (dd if=/dev/$d bs=100k 2>/dev/null | md5sum > /tmp/3) & wait
  echo "together: $(cut -c1-32 /tmp/1 /tmp/2 /tmp/3 | sort -u | tr '\n' ' ')";;
root)
  n=$(cat /count 2>/dev/null); echo $((n+1)) > /count; echo "count: $(cat /count)"; echo "boot: $(cat /boot/esp)"
  # / のある区画とディスクを、番号から (SATA だけの機械で、/sys/dev/block がなかった)
  v=/sys/dev/block/$(awk '$5 == "/" {print $3}' /proc/self/mountinfo); echo "of root: $(cat $v/partition) $(cat $v/../dev) $(ls /sys/class/block | tr '\n' ' ')"
  [ -e /big.md5 ] && { md5sum -c /big.md5 2>&1 | sed 's/^/kept: /'; cmp /big /boot/big && echo "kept on fat: ok"; }
  o=$(disk 2); blockdev --setrw /dev/$o
  dd if=/dev/urandom of=/tmp/r bs=1M count=48 2>/dev/null; a=$(md5sum < /tmp/r | cut -c1-32)
  (dd if=/tmp/r of=/dev/$o bs=1M conv=fsync 2>/dev/null) & (cp /tmp/r /big; cp /tmp/r /boot/big; sync) & wait
  md5sum /big > /big.md5; sync
  [ "$(same /big)" = "$a" ] && echo "file: same"; [ "$(dd if=/dev/$o bs=64k count=768 2>/dev/null | md5sum | cut -c1-32)" = "$a" ] && echo "disk: same"
  i=0; while [ $i -lt 300 ]; do echo $i > /small.$i; i=$((i+1)); done; sync; [ "$(cat /small.* | wc -l)" = 300 ] && rm /small.* && echo "small: ok"
  for x in 1 3 7 513 4095 4097 65537; do dd if=/tmp/r of=/dev/$o bs=$x count=3 seek=5 skip=5 conv=notrunc 2>/dev/null; done; sync
  [ "$(dd if=/dev/$o bs=64k count=768 2>/dev/null | md5sum | cut -c1-32)" = "$a" ] && echo "odd: same"
  sync; fstrim -v / 2>&1 | grep -qE 'bytes (were )?trimmed|: [1-9]' && echo "fstrim: ok"; [ "$(same /big)" = "$a" ] && echo "file after trim: same"
  blkdiscard -o 1048576 -l 8388608 /dev/$o && echo "discard: ok $(dd if=/dev/$o bs=1M skip=1 count=8 2>/dev/null | tr -d '\0' | wc -c)"
  [ "$(dd if=/dev/$o bs=1M count=1 2>/dev/null | md5sum)" = "$(dd if=/tmp/r bs=1M count=1 2>/dev/null | md5sum)" ] && echo "before the hole: same"
  # /proc/stat の intr の列は CPU のベクタの番号 (236 からはタイマと CPU どうしのもの)。ほかに、たくさん来る装置はない
  echo "irq: $(awk '/^intr/ {for (i = 3; i < 239; i++) if ($i > 300) n++; print n + 0}' /proc/stat) $(ls /sys/bus/pci/drivers/ahci/0000*/msi_irqs 2>/dev/null | wc -l)"
  echo "errors: $(dmesg | grep -cE 'ata[0-9.]+: .*(failed|reset)')";;
bad)
  load; d=$(disk 1); r() { dd if=/dev/$d of=/dev/null bs=512 skip=$1 count=1 2>/tmp/e && echo ok || sed -n 's/.*: //p' /tmp/e; }
  echo "once: $(r 40000)"; echo "bad: $(r 50000)"; echo "next: $(r 50100)"; echo "bad again: $(r 50000)"; echo "first: $(r 0)"
  echo "errors: $(cat /sys/block/$d/device/ioerr_cnt)";;
slow)
  load; d=$(disk 1); echo 128 > /sys/block/$d/queue/read_ahead_kb; for n in 720 800; do echo "at $n: $(dd if=/dev/$d bs=128k skip=$n count=1 2>/dev/null | md5sum | cut -c1-32)"; done
  echo "resets: $(dmesg | grep -c 'hard resetting') $(dmesg | grep -c 'link up again')";;
esac
sync; echo "x86-ahci: done"
poweroff -f
"""


def make(busybox):
    shutil.rmtree(os.path.join(out, "img"), ignore_errors=True)
    os.makedirs(os.path.join(out, "img"))
    D.INIT = INIT
    D.STICK = STICK
    p = lambda n: os.path.join(out, "img", n)
    root = p("root")
    for d in ("bin", "boot", "dev", "proc", "sys", "tmp"):
        os.makedirs(os.path.join(root, d))
    shutil.copy(busybox, os.path.join(root, "bin", "busybox"))
    open(os.path.join(root, "init"), "w").write(INIT)
    for f in ("bin/busybox", "init"):
        os.chmod(os.path.join(root, f), 0o755)
    subprocess.run([D.tool("mke2fs"), "-q", "-F", "-t", "ext4", "-E", "root_owner=0:0", "-d", root, p("ext4"), "200M"], check=True)
    with open(p("fat"), "wb") as f:
        f.truncate(80 * MIB)
    subprocess.run([D.tool("mformat"), "-i", p("fat"), "-F", "::"], check=True)
    open(p("esp.txt"), "w").write("sata\n")
    subprocess.run([D.tool("mcopy"), "-i", p("fat"), p("esp.txt"), "::/esp"], check=True)
    with open(p("junk"), "wb") as f:
        f.write(os.urandom(90 * MIB))
    u = lambda base, n: base[:-1] + str(n)
    D.gpt(p("stick.img"), 300, [(D.ESP, u(STICK, 1), 80, p("fat")), (D.LINUX, u(STICK, 2), 200, p("ext4"))])
    D.gpt(p("sata.img"), 300, [(D.ESP, u(SATA, 1), 80, p("fat")), (D.LINUX, u(SATA, 2), 200, p("ext4"))])
    D.gpt(p("foreign.img"), 200, [(D.ESP, u(SATA, 7), 80, p("fat")), (D.MSDATA, u(SATA, 8), 90, p("junk"))])


def sha(name):
    return hashlib.sha256(open(os.path.join(out, "img", name), "rb").read()).hexdigest()


def unthrottle(path):
    """d0 の速さのしばりを外す (QMP で)"""
    with socket.socket(socket.AF_UNIX) as s:
        s.connect(path)
        f = s.makefile("rw")
        f.readline()
        for c in ({"execute": "qmp_capabilities"}, {"execute": "block_set_io_throttle", "arguments": dict({k: 0 for k in ("bps", "bps_rd", "bps_wr", "iops", "iops_rd", "iops_wr")}, device="d0")}):
            f.write(json.dumps(c) + "\n")
            f.flush()
            while not any(k in json.loads(f.readline()) for k in ("return", "error")):
                pass


def boot(elf, name, args, drives, qmp=None):
    accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
    qemu = [os.environ.get("AIOS_QEMU", "qemu-system-x86_64"), "-M", "q35", "-accel", accel, "-cpu", "host" if accel == "kvm" else "max", "-smp", "4", "-m", "2G", "-nographic",
            "-no-reboot", "-kernel", elf, "-append", "console=ttyS0 " + args] + drives
    p = subprocess.Popen(qemu + os.environ.get("AIOS_QEMU_ARGS", "").split(), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    buf, end, t0 = b"", time.time() + 240, time.time()
    while time.time() < end and p.poll() is None and b"panic:" not in buf and b"x86-ahci: done" not in buf:
        if select.select([p.stdout], [], [], 0.2)[0]:
            buf += os.read(p.stdout.fileno(), 65536)
        if qmp and b"hard resetting link" in buf:
            unthrottle(qmp)
            qmp = None
    try:
        buf += p.communicate(timeout=1 if b"panic:" in buf else 20)[0]
    except subprocess.TimeoutExpired:
        p.kill()
        buf += p.communicate()[0] + b"\n(did not power off)\n"
    buf = buf.decode(errors="replace").replace("\r", "")
    open(os.path.join(out, name + ".log"), "w").write(buf)
    print("   (%s: %.0f s)" % (name, time.time() - t0))
    return buf


def main():
    if len(sys.argv) < 2 or not os.path.isfile(sys.argv[1]):
        print("usage: python3 test/x86-ahci.py BUSYBOX [keep|root|intx|bad|slow ...]   (a static x86_64 busybox)", file=sys.stderr)
        return 2
    names = sys.argv[2:] or ["keep", "root", "intx", "bad"]
    make(sys.argv[1])
    elf = D.kernel()
    img = lambda n: os.path.join(out, "img", n)
    usb = ["-device", "qemu-xhci", "-drive", "if=none,id=s,format=raw,file=" + img("stick.img"), "-device", "usb-storage,drive=s"]
    ssd = lambda i, n, more="": ["-drive", "if=none,id=d%d,format=raw,discard=unmap,detect-zeroes=off,file=%s" % (i, img(n)), "-device", "ide-hd,drive=d%d,bus=ide.%d,serial=S%d,model=AIOS SSD %d,rotation_rate=1%s" % (i, i, i, i, more)]
    bad = 0

    def check(name, log, want, ok=True):
        nonlocal bad
        miss = [w for w in want if w not in log] + ([] if ok else ["(outside)"])
        print("%s %s" % ("FAIL" if miss else "ok", name))
        bad += bool(miss)
        for w in miss:
            print("   no: " + w)
        if miss:
            print("\n".join("   | " + l for l in log.split("\n")[-45:]))

    done = ["x86-ahci: done"]
    if "keep" in names:
        was, md5 = sha("foreign.img"), hashlib.md5(open(img("foreign.img"), "rb").read()).hexdigest()
        log = boot(elf, "keep", "aiostest=keep root=PARTUUID=%s2" % STICK[:-1], usb + ssd(0, "foreign.img") + ["-device", "ide-cd,bus=ide.2"])
        check("SATA is left alone until modprobe, and then only read", log,
              ["leaving the SATA disks alone", "root: /dev/sda2 ext4", "before: loop0" if "before: loop0" in log else "before: sda \n", "insmod: ok",
               "/ata1/host", "/block/sdb\n", "who: ATA,AIOS SSD 0,", ",S0, 0,write back,2147450880,32767,64,", "host: 7 ahci 1\n", "parts: sdb sdb1 sdb2 \n", "not a disk (signature 0xeb140101)",
               "md5: " + md5, "write: Operation not permitted", "discard: Operation not permitted", "together: %s \n" % md5] + done, sha("foreign.img") == was)
    for name, more in (("root", ""), ("intx", "pci=nomsi ")):
        if name not in names:
            continue
        shutil.copy(img("sata.img"), img(name + ".img"))
        with open(img(name + "2.img"), "wb") as f:
            f.truncate(64 * MIB)
        args = "aiostest=root rd.modules_load=ahci %sroot=PARTUUID=%s2" % (more, SATA[:-1])
        want = ["root: /dev/sda2 ext4", "boot: sata", "of root: 2 8:0 sda sda1 sda2 sdb \n", "file: same", "disk: same", "small: ok", "odd: same", "fstrim: ok", "file after trim: same", "discard: ok 0\n", "before the hole: same",
                "irq: 1 %d\n" % (not more), "errors: 0\n"] + done
        for n in (1, 2):
            log = boot(elf, "%s%d" % (name, n), args, ssd(0, name + ".img") + ssd(1, name + "2.img"))
            fsck = fs(img(name + ".img"))
            check("root on SATA (%s), boot %d" % (name, n), log, want + ["count: %d\n" % n] + (["kept: /big: OK", "kept on fat: ok"] if n == 2 else []), fsck == "")
            if fsck:
                print("   e2fsck: " + fsck)
    if "bad" in names:
        conf = img("blkdebug")
        open(conf, "w").write('[inject-error]\nevent = "read_aio"\nerrno = "5"\nsector = "40000"\nonce = "on"\n\n[inject-error]\nevent = "read_aio"\nerrno = "5"\nsector = "50000"\nonce = "off"\n')
        log = boot(elf, "bad", "aiostest=bad root=PARTUUID=%s2" % STICK[:-1], usb +
                   ["-drive", "if=none,id=b,format=raw,werror=report,rerror=report,file=blkdebug:%s:%s" % (conf, img("foreign.img")), "-device", "ide-hd,drive=b,bus=ide.0"])
        check("a sector that cannot be read", log, ["once: ok\n", "bad: I/O error\n" if "bad: I/O error" in log else "bad: Input/output error\n", "next: ok\n", "first: ok\n", "errors: 0x7\n", "I/O error, dev sdb, sector 50000 op 0x0:(READ)"] + done)
    if "slow" in names:
        qmp = os.path.join(tempfile.mkdtemp(prefix="ahci"), "q")
        log = boot(elf, "slow", "aiostest=slow root=PARTUUID=%s2" % STICK[:-1], usb +
                   ["-drive", "if=none,id=d0,format=raw,throttling.bps-read=2000,file=" + img("foreign.img"), "-device", "ide-hd,drive=d0,bus=ide.0", "-qmp", "unix:%s,server=on,wait=off" % qmp], qmp)
        shutil.rmtree(os.path.dirname(qmp), ignore_errors=True)
        with open(img("foreign.img"), "rb") as f:
            data = f.read()
        part = lambda n: hashlib.md5(data[n * 131072:(n + 1) * 131072]).hexdigest()
        check("a read that takes longer than the timeout", log, ["at %d: %s\n" % (n, part(n)) for n in (720, 800)] + ["hard resetting link", "link up again"] + done)
    print("x86-ahci: %d failed" % bad)
    return min(bad, 125)


def fs(path):
    """root の区画 (82 MiB めから 200 MiB) を e2fsck で見る"""
    part = path + ".part"
    with open(path, "rb") as f, open(part, "wb") as g:
        f.seek(81 * MIB)
        for _ in range(200):
            g.write(f.read(MIB))
    r = subprocess.run([D.tool("e2fsck"), "-fn", part], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    os.unlink(part)
    return "" if r.returncode == 0 else r.stdout.decode(errors="replace")[-600:]


if __name__ == "__main__":
    sys.exit(main())
