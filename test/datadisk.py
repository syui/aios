#!/usr/bin/env python3
# ルートのほかのディスク (USB か、--bus なら 2 台めの NVMe か virtio-blk。ext4) を、ふつうに使えるか、黙っても引きぬいても電源を切っても、ルートと中身が無事か (test/datadisk.c)
#   python3 test/datadisk.py KERNEL [--bus=nvme|virtio] [use] [silent] [pull] [limit] [off] [sysrq] [cut[:回数]]     KERNEL は Image (aarch64) か ELF (x86_64)。なければみな (pull は USB だけ)
#     AIOS_SHOW=1 で、カーネルの言ったことも。AIOS_SEED で、黙るところと切るときが変わる
# しくじった数を終了コードで
import os
import random
import re
import shutil
import subprocess
import sys
import time

sys.dont_write_bytecode = True
import deadusb as d

BAD = r".*datadisk: WRONG.*|.*(?:panicked|BUG:|soft lockup|segfault).*"


BUS = "usb"


def fsck(img):
    c = subprocess.run(["e2fsck", "-fn", img], env=d.ENV, capture_output=True, text=True)
    return [] if c.returncode == 0 else ["e2fsck: " + l for l in c.stdout.split("\n") if l and not l.startswith("Pass")][:6]


def make(name):
    img = os.path.join(d.out, name + ".img")
    subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-E", "root_owner=0:0", img, "512M"], check=True, env=d.ENV, stderr=subprocess.DEVNULL)
    return img


def inside(img):
    """像の中に、べつの ext4 の像 inner.img を"""
    inner = img + ".in"
    subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-E", "root_owner=0:0", inner, "32M"], check=True, env=d.ENV, stderr=subprocess.DEVNULL)
    subprocess.run(["debugfs", "-w", "-R", "write %s inner.img" % inner, img], check=True, env=d.ENV, capture_output=True)
    return inner


def dump(img, name, to):
    """像の中のファイル name を to に"""
    subprocess.run(["debugfs", "-R", "dump %s %s" % (name, to), img], check=True, env=d.ENV, capture_output=True)


def start(kernel, name, img, more, rule=lambda *a: None):
    sock = "/tmp/datadisk-%d-%s" % (os.getpid(), name)
    if os.path.exists(sock):
        os.unlink(sock)
    disk = d.Disk(sock, img, rule, 6)
    args, dev = d.usb(sock, "xhci"), ""
    if BUS != "usb":
        # USB のほかは、2 台めだけ: ルートは virtio-blk の vda
        args[2:], dev = ["-device", {"nvme": "nvme,serial=data", "virtio": "virtio-blk-pci"}[BUS] + ",drive=d,id=u"], " dd.dev=" + {"nvme": "nvme0n1", "virtio": "vdb"}[BUS]
    return disk, sock, d.Machine(kernel, name, "xhci", [*args, "-smp", "4"], more + dev)


def one(kernel, what):
    name, _, n = what.partition(":")
    r, bad, says = random.Random(int(os.environ.get("AIOS_SEED", "1"))), [], []
    img, silent, text = make(name), [], ""
    if name == "cut":
        for k in range(int(n or 6)):
            disk, sock, m = start(kernel, name, img, " dd.cut")
            end, after = time.time() + 60, r.randrange(8, 60)
            while time.time() < end and m.p.poll() is None and "synced %d\n" % after not in m.text():
                time.sleep(0.01)
            time.sleep(r.random() * 0.1)
            m.p.kill(), m.p.wait()
            text = m.text()
            upto = max([int(x) for x in re.findall(r"synced (\d+)\n", text)] or [-1])
            bad += re.findall(BAD, text)[:4]
            lost = disk.power(r)
            os.unlink(sock)
            _, sock, m = start(kernel, name, img, " dd.cut2 upto=%d" % upto)
            text = m.wait(60)
            os.unlink(sock)
            bad += re.findall(BAD, text)[:4] + fsck(img) + ([] if "datadisk: done" in text and upto >= 0 else ["did not finish: " + text[-500:]])
            says.append("%d+%d" % (upto + 1, lost))
            if bad:
                break
            os.unlink(img), make(name)
        says = ["%d cuts (synced files + lost writes: %s)" % (len(says), " ".join(says))]
    elif name in ("off", "sysrq"):
        inner = inside(img)
        for step in (name, "off2"):
            disk, sock, m = start(kernel, name, img, " dd." + step)
            text = m.wait(60)
            os.unlink(sock), dump(img, "inner.img", inner)
            bad += re.findall(BAD, text)[:4] + fsck(img) + fsck(inner) + ([] if "datadisk: done" in text else ["did not finish: " + text[-500:]])
            for f in (img, inner):
                with open(f, "rb") as h:
                    h.seek(1024 + 96)
                    if h.read(1)[0] & 4:
                        bad.append("%s: %s was not stopped cleanly" % (step, os.path.basename(f)))
            if bad:
                break
        os.unlink(inner)
        says = ["two mounted disks, one on the other, stopped cleanly by " + ("reboot(2)" if name == "off" else "SysRq u and o")]
    else:
        if name == "limit":
            os.unlink(inside(img))

        def rule(disk, typ, mb, nth):
            if name == "silent" and typ in (d.WRITE, d.READ, d.FLUSH) and len(silent) < 4 and len(disk.log) > 300 * (len(silent) + 1):
                silent.append(typ)
                return "stall"

        disk, sock, m = start(kernel, name, img, " dd." + name, rule)
        state = {}

        def each():
            t = m.text()
            if "datadisk: PULL" in t and "pull" not in state:
                state["pull"] = m.monitor("device_del", id="u")
            if "datadisk: PUSH" in t and "push" not in state:
                state["push"] = m.monitor("device_add", driver="usb-storage", drive="d", bus="hc.0", id="u2")

        text = m.wait(200, each)
        os.unlink(sock)
        bad += re.findall(BAD, text)[:6] + fsck(img)
        if "datadisk: done" not in text:
            bad.append("did not finish: " + text[-800:])
        says = re.findall(r"datadisk: (?!done|WRONG|PULL|PUSH)(.*)", text)
        if name == "silent":
            w = re.search(r"root files waited (\d+) ms, a pipe (\d+) ms, root fsync (\d+) ms, 10 MiB to root (\d+) ms", text)
            if len(silent) < 3:
                bad.append("only %d requests got no answer" % len(silent))
            if not w or max(int(x) for x in w.groups()) > 1500:
                bad.append("the others stood still while the disk was silent")
    os.unlink(img)
    print("%s %s: %s" % ("FAIL" if bad else "ok", name, ", ".join(says)), *bad, *([text] if os.environ.get("AIOS_SHOW") else []), sep="\n    ", flush=True)
    return bool(bad)


def main():
    global BUS
    kernel, names = sys.argv[1], [a for a in sys.argv[2:] if not a.startswith("--bus=")]
    BUS = next((a[6:] for a in sys.argv[2:] if a.startswith("--bus=")), "usb")
    names = names or ["use", "silent", *["pull"] * (BUS == "usb"), "limit", "off", "sysrq", "cut"]
    d.ROOT = "192M"
    d.prog, d.out = "datadisk", os.path.join(d.top, "build", "datadisk-%d" % os.getpid())
    os.makedirs(d.out)
    try:
        head = open(kernel, "rb").read(64)
        d.root(head[:4] != b"\x7fELF" or head[18] == 183)
        bad = sum([one(kernel, n) for n in names])
    finally:
        shutil.rmtree(d.out, ignore_errors=True)
    print("datadisk: %d failed" % bad)
    return bad


if __name__ == "__main__":
    sys.exit(main())
