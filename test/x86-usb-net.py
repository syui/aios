#!/usr/bin/env python3
# USB の有線 LAN の AX88772 (kernel/src/drivers/net/ax88772.rs) が QEMU の x86_64 の PC で動くか: python3 test/x86-usb-net.py BUSYBOX
#   BUSYBOX は静的な x86_64 のもの。QEMU にはない装置なので、test/qemu-hs-hub.patch と test/qemu-asix.patch をあてた QEMU を AIOS_QEMU に。
#   カーネルはここでビルドする (AIOS_KERNEL に ELF があればそれを)。EHCI (HS のハブの下) と xHCI (じか) で:
#     plain  DHCP、受けと送り (md5)、長さ 0 のパケットがいるところの大きさ、外からの接続 (先に待っているサーバーへ)、リンクの上げ下げ、
#            抜き差しと、抜いたあとの答え、/sys
#     stall  bulk の IN と OUT が途中で止まっても、もどって続くか
#     peer   むこうのできることごとに、MAC に書く値 (PAUSE を使わないほかは Linux と同じ)、PHY に書くこちらのできること、
#            チップごとの起こしかた
#   装置のまねは、まちがった使いかたを asixcheck: に書く (手本の Linux のドライバでは 1 つも出ない)。しくじった数を終了コードで
import hashlib
import http.server
import os
import re
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request

top = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
out = os.path.join(top, "build", "x86-usb-net")
QEMU = os.environ.get("AIOS_QEMU", "qemu-system-x86_64")
BLOB = hashlib.shake_128(b"aios").digest(8 << 20)
MAC = "52:54:00:12:34:56"

INIT = r"""#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/bin
mount -t proc p /proc; mount -t sysfs s /sys; mount -t tmpfs t /tmp
addr() { ifconfig eth0 2>/dev/null | sed -n 's/.*inet addr:\([0-9.]*\).*/\1/p'; }
up() { n=0; while [ -z "$(addr)" ] && [ $n -lt 250 ]; do sleep 0.1; n=$((n+1)); done; echo "$1: $(addr) carrier $(cat /sys/class/net/eth0/carrier)"; }
get() { echo "get $1: $(wget -q -O - http://10.0.2.2:PORT/$1 | md5sum | cut -d' ' -f1)"; }
post() { head -c $1 /dev/zero | tr '\0' a > /tmp/p; [ "$(md5sum < /tmp/p | cut -d' ' -f1)" = "$(wget -q -O - --post-file=/tmp/p http://10.0.2.2:PORT/)" ] && echo "post $1: same"; }
echo "before: $(ls /sys/class/net | tr '\n' ' ')$(ping -c 1 10.0.2.2 2>&1 | tail -1)"
mkdir /tmp/w; echo "from inside" > /tmp/w/x; httpd -p 80 -h /tmp/w
echo "aios-module asix" > /tmp/asix.ko; insmod /tmp/asix.ko
up first
"""
PLAIN = r"""
echo "sys: $(cat /sys/class/net/eth0/address) $(basename $(readlink -f /sys/class/net/eth0/device)) $(basename $(readlink /sys/class/net/eth0/device/driver))"
get 8388608; post 1000000
for s in 1 464 465 466 467 468 469 470 471 472 976 977 978 979 980 981 982 983 984 1472; do ping -c 1 -W 3 -s $s 10.0.2.2 > /dev/null || echo "ping $s is lost"; done; echo "ping: done"
echo "@MON !x"; sleep 2
echo "@MON set_link nic off"; sleep 2.5; echo "off: carrier $(cat /sys/class/net/eth0/carrier) $(cat /sys/class/net/eth0/operstate)"
echo "@MON set_link nic on"; sleep 4; echo "on: carrier $(cat /sys/class/net/eth0/carrier) $(cat /sys/class/net/eth0/operstate)"; get 100000
(wget -q -O /dev/null http://10.0.2.2:PORT/8388608 2> /dev/null) & sleep 0.1
echo "@MON device_del nic"; sleep 2; echo "gone: $(ls /sys/class/net | tr '\n' ' ')$(ping -c 1 10.0.2.2 2>&1 | tail -1)"
echo "@MON @NIC"; sleep 1; up again; get 1000000; post 300000; echo "@MON !x"; sleep 2
"""
BULK = "\nget 1000000; get 3000000; post 1000000; get 1000000\n"
END = "echo 'x86-usb-net: done'; sleep 0.5; poweroff -f\n"


def md5(n):
    return hashlib.md5(BLOB[:n]).hexdigest()


class Web(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def answer(self, b):
        self.send_response(200)
        self.send_header("Content-Length", str(len(b)))
        self.end_headers()
        try:
            self.wfile.write(b)
        except OSError:
            pass

    def do_GET(self):
        self.answer(BLOB[:int(self.path[1:])])

    def do_POST(self):
        self.answer(hashlib.md5(self.rfile.read(int(self.headers["Content-Length"]))).hexdigest().encode() + b"\n")


def tool(name):
    for d in os.environ["PATH"].split(":") + ["/sbin", "/usr/sbin", "/opt/homebrew/opt/e2fsprogs/sbin"]:
        if os.access(os.path.join(d, name), os.X_OK):
            return os.path.join(d, name)
    sys.exit("x86-usb-net: %s is needed" % name)


def kernel():
    if os.environ.get("AIOS_KERNEL"):
        return os.environ["AIOS_KERNEL"]
    target = os.path.join(top, "build", "x86-disk", "target")
    subprocess.run([os.path.join(top, "bin", "kernel-x86.sh")], env=dict(os.environ, AIOS_INITRD="none", CARGO_TARGET_DIR=target), check=True)
    return os.path.join(target, "x86_64-unknown-none", "release", "aios")


def run(elf, busybox, name, port, body, hcd, opts=""):
    root, img = (os.path.join(out, name + e) for e in (".root", ".ext4"))
    shutil.rmtree(root, ignore_errors=True)
    for d in ("bin", "dev", "proc", "sys", "tmp"):
        os.makedirs(os.path.join(root, d))
    shutil.copy(busybox, os.path.join(root, "bin", "busybox"))
    open(os.path.join(root, "init"), "w").write((INIT + body + END).replace("PORT", str(port)))
    for f in ("bin/busybox", "init"):
        os.chmod(os.path.join(root, f), 0o755)
    subprocess.run([tool("mke2fs"), "-q", "-F", "-t", "ext4", "-E", "root_owner=0:0", "-d", root, img, "32M"], check=True)
    accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
    mon = os.path.join(tempfile.mkdtemp(), "mon")
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    fwd = s.getsockname()[1]
    s.close()
    nic = "usb-asix,id=nic,netdev=n,log=on,mac=%s,%s%s" % (MAC, hcd[-1], "," + opts if opts else "")
    qemu = [QEMU, "-M", "q35", "-accel", accel, "-cpu", "host" if accel == "kvm" else "max", "-smp", "2", "-m", "1G", "-nographic", "-no-reboot", "-vga", "std", "-net", "none",
            "-monitor", "unix:%s,server,nowait" % mon, "-kernel", elf, "-append", "console=ttyS0 root=/dev/vda rw init=/init",
            "-drive", "if=none,id=r,format=raw,file=" + img, "-device", "virtio-blk-pci,drive=r", "-netdev", "user,id=n,hostfwd=tcp:127.0.0.1:%d-:80" % fwd]
    p = subprocess.Popen(qemu + hcd[:-1] + ["-device", nic] + os.environ.get("AIOS_QEMU_ARGS", "").split(), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    buf, end, sent, came = b"", time.time() + 150, 0, []
    while time.time() < end and p.poll() is None and b"panic:" not in buf:
        if select.select([p.stdout], [], [], 0.1)[0]:
            buf += os.read(p.stdout.fileno(), 65536).replace(b"\r", b"")
        for m in re.findall(rb"@MON (.*)\n", buf)[sent:]:
            sent += 1
            c = m.decode()
            if c == "!x":
                try:
                    came.append(urllib.request.urlopen("http://127.0.0.1:%d/x" % fwd, timeout=5).read().decode())
                except OSError as e:
                    came.append(str(e))
                continue
            s = socket.socket(socket.AF_UNIX)
            s.connect(mon)
            s.sendall(c.replace("@NIC", "device_add " + nic).encode() + b"\n")
            time.sleep(0.15)
            s.close()
    if p.poll() is None:
        p.kill()
    buf += p.communicate()[0].replace(b"\r", b"")
    log = buf.decode(errors="replace")
    open(os.path.join(out, name + ".log"), "w").write(log)
    return log, came


def main():
    if len(sys.argv) != 2 or not os.path.isfile(sys.argv[1]):
        print("usage: python3 test/x86-usb-net.py BUSYBOX   (a static x86_64 busybox)", file=sys.stderr)
        return 2
    if "usb-asix" not in subprocess.run([QEMU, "-device", "help"], capture_output=True, text=True).stdout:
        sys.exit("x86-usb-net: AIOS_QEMU must be a QEMU with test/qemu-asix.patch")
    os.makedirs(out, exist_ok=True)
    web = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Web)
    threading.Thread(target=web.serve_forever, daemon=True).start()
    elf, bad, port = kernel(), 0, web.server_address[1]

    def check(name, log, want, no=()):
        nonlocal bad
        # 装置のまねの行は、ほかの行の途中に入ることがある
        text = re.sub(r"(asix: |ttcheck: ok).*\n", "", log)
        # 同じエラーを、musl の busybox は「Network unreachable」、glibc のものは「Network is unreachable」と書く
        text = text.replace("Network is unreachable", "Network unreachable")
        miss = [w for w in want if w not in text]
        found = [w for w in ("asixcheck:", "ttcheck: BAD", "panic:", "the controller is dead", "is lost") + tuple(no) if w in text]
        print("%s %s" % ("FAIL" if miss or found else "ok", name))
        bad += bool(miss or found)
        for w in miss:
            print("   no: " + w)
        for w in found:
            print("   there is: " + w)
        if miss or found:
            print("\n".join("   | " + l for l in text.split("\n")[-50:]))

    both = [("ehci, behind a high speed hub", "ehci", ["-device", "usb-ehci,id=u", "-device", "usb-hub,bus=u.0,port=1", "bus=u.0,port=1.1"], "1-1.1:1.0"),
            ("xhci", "xhci", ["-device", "qemu-xhci,id=u", "bus=u.0,port=1"], "1-1:1.0")]
    done = ["first: 10.0.2.15 carrier 1", "x86-usb-net: done"]
    for what, name, hcd, at in both:
        log, came = run(elf, sys.argv[1], name, port, PLAIN, hcd)
        check(what + ": traffic, link, unplugging and plugging", log, done + [
            "before: lo ping: sendto: Network unreachable", "sys: %s %s asix" % (MAC, at), "get 8388608: " + md5(8388608), "post 1000000: same", "ping: done", "off: carrier 0 down",
            "on: carrier 1 up", "get 100000: " + md5(100000), "gone: lo ping: sendto: Network unreachable", "again: 10.0.2.15 carrier 1", "get 1000000: " + md5(1000000), "post 300000: same"])
        print("%s %s: connections from outside, before and after plugging again" % ("ok" if came == ["from inside\n"] * 2 else "FAIL", what))
        bad += came != ["from inside\n"] * 2
        log, _ = run(elf, sys.argv[1], name + "-stall", port, BULK, hcd, "stall-in=100,stall-out=60")
        check(what + ": stalled endpoints", log, done + ["get 3000000: " + md5(3000000), "post 1000000: same"])
        n = len(re.findall("asix: clear halt", log))
        print("%s %s: %d halts are cleared" % ("ok" if n == 2 else "FAIL", what, n))
        bad += n != 2
    # (OPTS, MAC の medium mode): Linux の ax88772_mac_link_up と同じ値から、PAUSE (0x30) をのぞいたもの
    for opts, medium in [("lpa=0x0021", 0x104), ("lpa=0x0061", 0x106), ("lpa=0x00a1", 0x304), ("lpa=0x0000", 0x104), ("lpa=0x09e1", 0x306), ("lpa=0x41e1", 0x306), ("lpa=0x45e1", 0x306),
                         ("chip=0x00", 0x306), ("chip=0x20", 0x306)]:
        log, _ = run(elf, sys.argv[1], "peer", port, "\nget 300000\n", both[1][2], opts)
        check("%s: the MAC is told %#06x" % (opts, medium), log, done + ["get 300000: " + md5(300000)])
        got = re.findall(r"asix: 40 1b v=([0-9a-f]{4})", log)
        if not got or int(got[-1], 16) != medium:
            print("FAIL %s: the medium mode is %s" % (opts, got[-1:]))
            bad += 1
    # PAUSE をできると言って始まる PHY でも、言わないように書く (受けとるカーネルが止まった機械が、同じスイッチのほかの機械を止めないように)
    log, _ = run(elf, sys.argv[1], "peer", port, "\nget 300000\n", both[1][2], "anar=0x0de1,lpa=0x45e1")
    check("a PHY that offers PAUSE at first", log, done + ["get 300000: " + md5(300000)])
    told = re.findall(r"asix: 40 08 v=[0-9a-f]{4} i=0004 ([0-9a-f]{2}) ([0-9a-f]{2})", log)
    ok = bool(told) and all(int(hi + lo, 16) & 0xc00 == 0 for lo, hi in told)
    print("%s the PHY is told not to offer PAUSE: %s" % ("ok" if ok else "FAIL", told))
    bad += not ok
    print("x86-usb-net: %d failed" % bad)
    return min(bad, 125)


sys.exit(main())
