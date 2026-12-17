#!/usr/bin/env python3
"""usage: bin/mkusb.py [-k KEY.pub] [-p "PACKAGE ..."] [-w] [-y] DISK
       bin/mkusb.py [-k KEY.pub] [-p "PACKAGE ..."] [-w] -s SIZE FILE
       bin/mkusb.py -l

x86_64 の aios を、USB のディスク (DISK。中身は全部消える) か、ファイル (FILE。SIZE は 8G など) に入れる。

  -l          書けるディスク (USB だけ) の一覧
  -k KEY.pub  ssh で入る公開鍵 (ssh-mldsa44-ed25519)。付けると sshd が起動のたびに動く (ユーザーは ai)
  -p "..."    入れるパッケージ (依存も入る。既定: %s)
  -w          Windows も入っている PC で使う (PC の時計がローカル時刻)
  -y          聞かずに書く

時刻帯は、これを動かしたコンピュータと同じになる。

要るもの: Mac は brew install e2fsprogs mtools zstd、Linux は e2fsprogs mtools zstd curl
"""
import binascii
import glob
import hashlib
import json
import os
import plistlib
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import uuid

TOP = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PACKAGES = "aikernel aiboot aiwm aifile aiclip aikey aibt aivol openssh curl-static less"
SERVICES = ["aiwm", "aibt"]
MAC = sys.platform == "darwin"
SECTOR, MIB = 512, 1 << 20
ESP_AT, ESP_SIZE = MIB, 512 * MIB
ESP, ROOT = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B", "4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709"
MIN_DISK = 3 << 30


def die(why):
    sys.exit("mkusb: %s" % why)


def tool(name):
    p = shutil.which(name) or shutil.which(name, path="/usr/sbin:/sbin:/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin")
    return p or die("no %s (%s)" % (name, "brew install e2fsprogs mtools zstd" if MAC else "e2fsprogs, mtools, zstd, curl"))


def run(*a, **k):
    r = subprocess.run(a, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, **k)
    if r.returncode:
        die("%s: %s" % (" ".join(a[:3]), r.stdout.decode(errors="replace").strip()[-800:]))
    return r.stdout.decode(errors="replace")


def mac_disks():
    for d in plistlib.loads(subprocess.run(["diskutil", "list", "-plist", "external", "physical"], check=True, stdout=subprocess.PIPE).stdout)["WholeDisks"]:
        i = plistlib.loads(subprocess.run(["diskutil", "info", "-plist", d], check=True, stdout=subprocess.PIPE).stdout)
        if i.get("BusProtocol") == "USB" and not i.get("Internal") and i.get("WholeDisk") and i.get("WritableMedia"):
            yield "/dev/" + d, i["TotalSize"], i.get("MediaName", ""), parts_mac(d)


def parts_mac(d):
    r = plistlib.loads(subprocess.run(["diskutil", "list", "-plist", d], check=True, stdout=subprocess.PIPE).stdout)
    return [p.get("VolumeName") or p.get("Content") or "?" for x in r["AllDisksAndPartitions"] for p in x.get("Partitions", [])]


def linux_disks():
    r = json.loads(run("lsblk", "-bJo", "PATH,TRAN,TYPE,SIZE,MODEL,RO,LABEL,FSTYPE,MOUNTPOINTS"))
    for d in r["blockdevices"]:
        if d["type"] != "disk" or d["tran"] != "usb" or d["ro"] or not d["size"]:
            continue
        kids = d.get("children", [])
        if any(m for p in [d, *kids] for m in p.get("mountpoints") or []):
            print("mkusb: %s is mounted; left out" % d["path"], file=sys.stderr)
            continue
        yield d["path"], int(d["size"]), d["model"] or "", [p["label"] or p["fstype"] or "?" for p in kids]


def disks():
    return list(mac_disks() if MAC else linux_disks())


def show(d):
    return "%s  %.1f GB  %s  [%s]" % (d[0], d[1] / 1e9, d[2].strip(), ", ".join(d[3]))


def gpt(size, parts):
    n = size // SECTOR
    table = b"".join(uuid.UUID(t).bytes_le + uuid.UUID(u).bytes_le + struct.pack("<QQQ", at // SECTOR, (at + len_) // SECTOR - 1, 0) + name.encode("utf-16le").ljust(72, b"\0")
                     for t, u, at, len_, name in parts).ljust(128 * 128, b"\0")
    disk = uuid.uuid4().bytes_le

    def head(me, other, tab):
        h = struct.pack("<8sIIIIQQQQ16sQIII", b"EFI PART", 0x10000, 92, 0, 0, me, other, 34, n - 34, disk, tab, 128, 128, binascii.crc32(table))
        return (h[:16] + struct.pack("<I", binascii.crc32(h)) + h[20:]).ljust(SECTOR, b"\0")

    mbr = bytes(446) + struct.pack("<B3sB3sII", 0, b"\0\2\0", 0xee, b"\xff\xff\xff", 1, min(n - 1, 0xffffffff)) + bytes(48) + b"\x55\xaa"
    return mbr + head(1, n - 1, 2) + table, table + head(n - 1, 1, n - 33)


def modes():
    out = {}
    for d in glob.glob(TOP + "/rootfs/var/lib/aipkg/local/*/desc"):
        t = open(d, encoding="utf-8").read()
        name, ver, arch = (re.search(r"%%%s%%\n(.*)" % k, t).group(1) for k in ("NAME", "VERSION", "ARCH"))
        f = glob.glob("%s/repo/x86_64/*/%s-%s-%s.pkg.tar.zst" % (TOP, glob.escape(name), glob.escape(ver), arch))
        if not f:
            die("no package file for %s %s" % (name, ver))
        p = subprocess.Popen([tool("zstd"), "-dcq", f[0]], stdout=subprocess.PIPE)
        with tarfile.open(fileobj=p.stdout, mode="r|") as tar:
            for m in tar:
                out[m.name.strip("/")] = (m.mode & 0o7777, m.uid, m.gid)
        if p.wait():
            die("%s is broken" % f[0])
    return out


def enable(name):
    unit = "/usr/lib/systemd/system/%s.service" % name
    if os.path.exists(TOP + "/rootfs" + unit):
        os.symlink(unit, TOP + "/rootfs/etc/systemd/system/multi-user.target.wants/%s.service" % name)


def make_root(img, size, key, local):
    root, own = TOP + "/rootfs", modes()
    if os.path.exists("/etc/localtime"):
        shutil.copyfile("/etc/localtime", root + "/etc/localtime")
        own["etc/localtime"] = (0o644, 0, 0)
    if local:
        with open(root + "/etc/adjtime", "w") as f:
            f.write("0.0 0 0.0\n0\nLOCAL\n")
        own["etc/adjtime"] = (0o644, 0, 0)
    for s in SERVICES:
        enable(s)
    if key:
        os.makedirs(root + "/home/ai/.ssh")
        shutil.copyfile(key, root + "/home/ai/.ssh/authorized_keys")
        own |= {"home/ai": (0o700, 1000, 1000), "home/ai/.ssh": (0o700, 1000, 1000), "home/ai/.ssh/authorized_keys": (0o600, 1000, 1000)}
        enable("sshd")
    boot = root + "/boot"
    with open(img, "wb") as f:
        f.truncate(size)
    esp = img + ".boot"
    shutil.move(boot, esp)
    os.mkdir(boot)
    run(tool("mke2fs"), "-q", "-F", "-t", "ext4", "-m", "1", "-L", "aios", "-d", root, "-E", "root_owner=0:0,lazy_itable_init=0", img)
    cmds = []
    for d, ds, fs in os.walk(root):
        for n in ds + fs:
            p = os.path.join(d, n)
            rel = os.path.relpath(p, root)
            if '"' in rel or "\n" in rel:
                die("a name that debugfs cannot take: %r" % rel)
            st = os.lstat(p)
            mode, uid, gid = own.get(rel, (st.st_mode & 0o7777, 0, 0))
            cmds += ['sif "/%s" uid %d' % (rel, uid), 'sif "/%s" gid %d' % (rel, gid)]
            if not os.path.islink(p):
                cmds.append('sif "/%s" mode 0%o' % (rel, st.st_mode & 0o170000 | mode))
    r = subprocess.run([tool("debugfs"), "-w", "-f", "/dev/stdin", img], input="\n".join(cmds).encode(), stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    bad = [l for l in r.stderr.decode(errors="replace").splitlines() if l and not l.startswith("debugfs ")]
    if r.returncode or bad:
        die("debugfs: %s" % bad[:5])
    run(tool("e2fsck"), "-fn", img)
    return esp


def make_esp(img, tree, partuuid):
    entry = tree + "/loader/entries/aios.conf"
    with open(entry, encoding="utf-8") as f:
        text = "".join(l for l in f if not l.startswith("#"))
    with open(entry, "w", encoding="utf-8") as f:
        f.write(text + "options root=PARTUUID=%s\n" % partuuid)
    if not os.path.exists(tree + "/EFI/BOOT/BOOTX64.EFI"):
        die("no EFI/BOOT/BOOTX64.EFI (aiboot)")
    with open(img, "wb") as f:
        f.truncate(ESP_SIZE)
    env = dict(os.environ, MTOOLS_SKIP_CHECK="1")
    run(tool("mformat"), "-i", img, "-F", "-v", "AIOS", "-T", str(ESP_SIZE // SECTOR), "-h", "255", "-s", "63", "::", env=env)
    run(tool("mcopy"), "-s", "-i", img, *sorted(glob.glob(tree + "/*")), "::/", env=env)


def used(img):
    t = run(tool("dumpe2fs"), img)
    size, count = (int(re.search(r"^%s: +(\d+)" % k, t, re.M).group(1)) for k in ("Block size", "Block count"))
    at = 0
    for a, b in re.findall(r"(\d+)(?:-(\d+))?", " ".join(re.findall(r"^  Free blocks: (.*)", t, re.M))):
        if int(a) > at:
            yield at * size, int(a) * size
        at = int(b or a) + 1
    if at < count:
        yield at * size, count * size


def tail(img):
    with open(img, "rb") as f:
        at = os.path.getsize(img)
        while at:
            f.seek(at - MIB)
            if f.read(MIB).strip(b"\0"):
                break
            at -= MIB
    return at


def write(disk, size, work):
    with open(work + "/plan.json") as f:
        plan = json.load(f)
    total = sum(b - a for _, _, r in plan for a, b in r)
    flags = os.O_RDWR | (0 if MAC else getattr(os, "O_EXCL", 0))
    fd = os.open(disk, flags)
    done, sums = 0, []
    for name, at, ranges in plan:
        with open(os.path.join(work, name), "rb") as f:
            for a, b in ranges:
                f.seek(a)
                os.lseek(fd, at + a, os.SEEK_SET)
                while a < b:
                    d = f.read(min(MIB, b - a))
                    sums.append((at + a, len(d), hashlib.sha256(d).digest()))
                    if os.write(fd, d) != len(d):
                        die("%s: short write" % disk)
                    a += len(d)
                    done += len(d)
                    print("\rwrite: %d / %d MiB" % (done >> 20, total >> 20), end="", flush=True)
    try:
        os.fsync(fd)
    except OSError:
        pass
    os.close(fd)
    if not MAC and shutil.which("blockdev") and not os.path.isfile(disk):
        run("blockdev", "--flushbufs", disk)
    print()
    fd = os.open(disk, os.O_RDONLY)
    for i, (at, n, want) in enumerate(sums):
        os.lseek(fd, at, os.SEEK_SET)
        if hashlib.sha256(os.read(fd, n)).digest() != want:
            die("%s: what was read back at %d is not what was written" % (disk, at))
        if i % 16 == 0 or i == len(sums) - 1:
            print("\rcheck: %d / %d" % (i + 1, len(sums)), end="", flush=True)
    os.close(fd)
    print()


def main():
    a, opt = sys.argv[1:], {}
    if a[:1] == ["--write"]:
        return write(a[1], int(a[2]), a[3])
    while a and a[0].startswith("-"):
        o = a.pop(0)
        if o in ("-l", "-w", "-y"):
            opt[o] = True
        elif o in ("-k", "-p", "-s") and a:
            opt[o] = a.pop(0)
        else:
            sys.exit(__doc__ % PACKAGES)
    if "-l" in opt:
        for d in disks():
            print(show(d))
        return
    if len(a) != 1:
        sys.exit(__doc__ % PACKAGES)
    for t in ("mke2fs", "debugfs", "dumpe2fs", "e2fsck", "mformat", "mcopy", "zstd", "curl"):
        tool(t)
    key = opt.get("-k")
    if key and not open(key).read().startswith("ssh-mldsa44-ed25519 "):
        die("%s: aios takes ssh-mldsa44-ed25519 keys only (ssh-keygen -t mldsa44-ed25519)" % key)
    disk = a[0]
    if "-s" in opt:
        if os.path.exists(disk) and not os.path.isfile(disk):
            die("%s is not a file (-s is for a file)" % disk)
        m = re.fullmatch(r"(\d+)([MG])", opt["-s"]) or die("-s: 8G or 4096M")
        size = int(m[1]) << {"M": 20, "G": 30}[m[2]]
    else:
        found = [d for d in disks() if d[0] == disk]
        if not found:
            die("%s is not a USB disk that can be written. These are:\n%s" % (disk, "\n".join("  " + show(d) for d in disks()) or "  (none)"))
        size = found[0][1]
        print("%s\nこのディスクの中身は全部消えます。" % show(found[0]))
        if "-y" not in opt and input("続けるなら %s と打ってください: " % disk).strip() != disk:
            die("stopped; nothing was written")
    size = size // MIB * MIB if "-s" in opt else size // SECTOR * SECTOR
    if size < MIN_DISK:
        die("%s is too small (%d GB or more)" % (disk, MIN_DISK >> 30))
    env = dict(os.environ, CARCH="x86_64")
    subprocess.run(["sh", TOP + "/bin/mkrootfs.sh", "-r", *opt.get("-p", PACKAGES).split()], check=True, env=env)
    work = tempfile.mkdtemp(prefix="mkusb-", dir=os.environ.get("TMPDIR"))
    try:
        at = ESP_AT + ESP_SIZE
        length = (size - 33 * SECTOR - at) // MIB * MIB
        ids = [str(uuid.uuid4()) for _ in range(2)]
        make_esp(work + "/esp.img", make_root(work + "/root.img", length, key, "-w" in opt), ids[1])
        first, last = gpt(size, [(ESP, ids[0], ESP_AT, ESP_SIZE, "ESP"), (ROOT, ids[1], at, length, "aios")])
        for name, data in (("first", first), ("last", last)):
            with open(os.path.join(work, name), "wb") as f:
                f.write(data)
        plan = [("root.img", at, list(used(work + "/root.img"))), ("esp.img", ESP_AT, [(0, tail(work + "/esp.img"))]),
                ("last", size - len(last), [(0, len(last))]), ("first", 0, [(0, len(first))])]
        with open(work + "/plan.json", "w") as f:
            json.dump(plan, f)
        if "-s" in opt:
            with open(disk, "wb") as f:
                f.truncate(size)
            write(disk, size, work)
        else:
            if MAC:
                run("diskutil", "unmountDisk", disk)
            raw = disk.replace("/dev/disk", "/dev/rdisk") if MAC else disk
            sudo = [] if os.access(raw, os.W_OK) else ["sudo"]
            subprocess.run([*sudo, sys.executable, os.path.abspath(__file__), "--write", raw, str(size), work], check=True)
            if MAC:
                subprocess.run(["diskutil", "eject", disk])
    finally:
        shutil.rmtree(work)
        shutil.rmtree(TOP + "/rootfs", ignore_errors=True)
    print("%s: aios (x86_64) を入れました" % disk)


if __name__ == "__main__":
    main()
