#!/usr/bin/env python3
# bin/mkusb.py で作った x86_64 のイメージを、QEMU の UEFI の PC に USB のストレージとしてつないで、起きるか
#   test/mkusb.py                    (公開しているパッケージを取るので、ネットが要る)
#   test/mkusb.py --image FILE KEY ...  bin/mkusb.py で作るかわりに、もうあるイメージの写しで。KEY は中に入れてある鍵 (sshd も要る)
#   test/mkusb.py --install [--new] [--kernel IMAGE]
#                                    aios install kernel と、ap で上げた aikernel のパッケージ (新しいカーネルを 1 回だけ試して、だめなら
#                                    前のもので起きる。doc/tools.md の「改造」。aarch64 は test/vm-boot.sh) を見る。--new はこのソースの
#                                    aios、aiosd、ap を入れてから。--kernel は、よく起動するほうのカーネル (なければイメージの中のものから作る。
#                                    番犬 (/dev/watchdog) のあるものなら、それが起こしなおすのも見る)
# 見ること: UEFI → aiboot → カーネルが USB の root を見つける、入れた鍵の ssh、デスクトップ (virtio-vga の画面)、持ち主と setuid、
# ap が公開の置き場を読めること、イメージのディスクの大きさいっぱいの root
import os, re, shutil, socket, struct, subprocess, sys, tempfile, time

TOP = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CODE = ["/opt/homebrew/share/qemu/edk2-x86_64-code.fd", "/usr/local/share/qemu/edk2-x86_64-code.fd", "/usr/share/OVMF/OVMF_CODE_4M.fd", "/usr/share/edk2/x64/OVMF_CODE.4m.fd"]
VARS = ["/opt/homebrew/share/qemu/edk2-i386-vars.fd", "/usr/local/share/qemu/edk2-i386-vars.fd", "/usr/share/OVMF/OVMF_VARS_4M.fd", "/usr/share/edk2/x64/OVMF_VARS.4m.fd"]
CHECKS = [
    ("the kernel and the root on the stick", "uname -s; df / | tail -1 | cut -d' ' -f1", lambda o: o == "aios\n/dev/sda2"),
    ("the root fills the disk", "df -m / | awk 'END { print $2 }'", lambda o: 5200 < int(o) < 5700),
    ("owners and modes", "stat -c '%a %U %n' /usr/bin/sudo /usr/bin/su /etc/shadow /etc/sudoers /home/ai/.ssh /home/ai/.ssh/authorized_keys /boot/Image",
     lambda o: [l.rsplit(" ", 1)[0] for l in o.splitlines()[:6]] == ["4755 root", "4755 root", "600 root", "440 root", "700 ai", "600 ai"]),
    ("sudo", "sudo -n id -u", lambda o: o == "0"),
    ("the desktop", "pidof aiwm > /dev/null && pidof aiterm > /dev/null && echo up", lambda o: o == "up"),
    ("nothing of the package files left in /", "ls -A / | grep '^\\.' ; echo end", lambda o: o == "end"),
    ("ap reads the public packages", "sudo -n ap -Sy 2>&1 | grep -c 'up to date'; ap -Qu 2>&1 | tail -1", lambda o: int(o.split()[0]) >= 4),
]


def kernels(image, d, given):
    # 試すカーネル (イメージに入れた aikernel から): good は版の字だけちがうもの (シリアルに出る起動の 1 行目で
    # 見わける。uname -r の字は命令の中に散っているので変わらない)、load は頭だけで中のないもの (LoadImage がしくじる)、
    # hang は入口で回りつづけるもの、arm64 はほかの CPU のもの
    good, n = re.subn(rb"(0\.0\.1\.)r\d+(\.g[0-9a-f]+-\d)", lambda m: m[1] + b"rGOOD".ljust(len(m[0]) - len(m[1]) - len(m[2]), b"D") + m[2], image)
    assert n, "no version in the kernel"
    if given:
        with open(given, "rb") as f:
            image = good = f.read()
    pe = struct.unpack_from("<I", image, 0x3C)[0]
    entry, at = struct.unpack_from("<I", image, pe + 40)[0], pe + 24 + struct.unpack_from("<H", image, pe + 20)[0]
    secs = [struct.unpack_from("<IIII", image, at + 40 * i + 8) for i in range(struct.unpack_from("<H", image, pe + 6)[0])]
    off = next(entry - va + raw for size, va, _, raw in secs if va <= entry < va + size)
    arm = bytearray(4096)
    arm[0x38:0x3C] = b"ARM\x64"
    for name, b in (("good", good), ("load", image[:4096]), ("hang", good[:off] + b"\xeb\xfe" + good[off + 2:]), ("arm64", bytes(arm)), ("text", b"hello\n")):
        with open("%s/%s" % (d, name), "wb") as f:
            f.write(b)
    # good をパッケージの形でも
    os.makedirs(d + "/pkg/boot")
    shutil.copy(d + "/good", d + "/pkg/boot/Image")
    with open(d + "/good.pkg.tar.zst", "wb") as f:
        tar = subprocess.Popen(["tar", "-C", d + "/pkg", "-cf", "-", "boot"], stdout=subprocess.PIPE)
        subprocess.run(["zstd", "-q", "-3"], stdin=tar.stdout, stdout=f, check=True)
    return None if given else re.search(rb"0\.0\.1\.rGOOD+\.g[0-9a-f]+-\d", good)[0].decode()


def install(d, sh, get, put, monitor, given):
    bad = 0

    def check(name, got, *want):
        nonlocal bad
        good = all(w in got for w in want)
        print("%s %s%s" % ("ok  " if good else "FAIL", name, "" if good else ": want %s, got %r" % (want, got)), flush=True)
        bad += not good

    def state():
        with open(d + "/serial.log", "rb") as f:
            kernel = re.findall(rb"aios (\S+) \(x86_64\)", f.read())[-1].decode()
        return kernel + " | " + sh('echo "$(aios get boot.last.result) | $(aios get boot.last.why 2>/dev/null) | new=$(aios get boot.new) | $(cd /boot && echo Image*)"')[1]

    def boot_id():
        return sh("cat /proc/sys/kernel/random/boot_id")

    def reboot(reset_after=None):
        was, t = boot_id()[1], time.time()
        sh("sudo -n reboot")
        while time.time() < t + 120:
            time.sleep(1.5)
            if reset_after and time.time() > t + reset_after:
                monitor("system_reset")
                reset_after = None
            rc, now = boot_id()
            if rc == 0 and now != was:
                # aiosd が起動のときの片づけを終えるまで
                for _ in range(10):
                    if "new=null" in state():
                        break
                    time.sleep(1)
                return state()
        return "no answer after the reboot"

    def alone(add, margin):
        # だれも電源を入れなおさない: 試す entry の options に add を足し、番犬の 300 秒を margin に
        sh("sudo -n sed -i 's|^options aios.new=1|options %s aios.new=1|; s|soft_margin=300|soft_margin=%d|' /boot/loader/entries/aios-new+1.conf" % (add, margin))
        return reboot()

    old, new = state().split(" |")[0], kernels(get("/boot/Image"), d, given)
    for f in ("good.pkg.tar.zst", "load", "hang", "arm64", "text"):
        put("%s/%s" % (d, f), "/home/ai/" + f)
    put(TOP + "/test/kernelpkg.sh", "/home/ai/kernelpkg.sh")
    clean = "new=null | Image Image.prev"
    check("a kernel for the other CPU is refused", sh("aios install kernel ~/arm64 2>&1; ls /boot")[1], "a kernel for aarch64, but this machine is x86_64\n", "\nImage\n")
    check("a file that is no kernel is refused", sh("aios install kernel ~/text 2>&1; ls /boot")[1], "not a kernel Image", "\nImage\n")
    check("a package without a kernel is refused", sh("cp ~/text ~/x.pkg.tar.zst; aios install kernel ~/x.pkg.tar.zst 2>&1")[1], "no boot/Image in the package")
    check("a package goes in", sh("aios install kernel ~/good.pkg.tar.zst 2>&1; ls /boot/loader/entries")[1], "reboot to try it", "aios-new+1.conf")
    check("--revert before the reboot", sh("aios install kernel --revert 2>&1; ls /boot /boot/loader/entries")[1], "stopped trying the new kernel")
    sh("aios install kernel ~/good.pkg.tar.zst")
    r = reboot()
    new = new or r.split(" |")[0]
    assert old != new
    check("good: it boots and stays", r, new + " | the new kernel booted | ", clean)
    sh("aios install kernel ~/load")
    check("load: back to the old one", reboot(), new + " | the new kernel could not be loaded", "| load |", clean)
    sh("aios install kernel ~/hang")
    check("hang: a reset goes back to the old one", reboot(25), new + " | the new kernel did not finish booting", "| unfinished |", clean)
    dog = sh("test -e /dev/watchdog")[0] == 0
    sh("aios install kernel ~/good.pkg.tar.zst")
    check("panic: it goes back by itself", alone("init=/nope", 300), new + " | the new kernel did not finish booting", "| unfinished |", clean)
    if dog:
        sh("aios install kernel ~/good.pkg.tar.zst")
        check("stuck before aiosd: the watchdog goes back", alone("init=/usr/bin/cat", 15), new + " | the new kernel did not finish booting", clean)
    sh("aios install kernel --revert")
    check("--revert: the previous kernel again", reboot(), old + " | ")

    # パッケージを上げても、同じように試す
    def pkg(ver, image):
        return sh("sh ~/kernelpkg.sh %s %s ~/k.pkg.tar.zst && sudo -n ap -U ~/k.pkg.tar.zst 2>&1 | tail -3; ap -Q aikernel; ls /boot/loader/entries" % (ver, image))[1]

    sh("cp /boot/Image ~/first; tar -xf ~/good.pkg.tar.zst -C ~ boot/Image && mv ~/boot/Image ~/good")
    check("package: on trial", pkg("9.1-1", "~/good"), "the new kernel is on trial", "aikernel 9.1-1", "aios-new+1.conf")
    check("package: the running kernel stays until the reboot, and a restart of aiosd changes nothing",
          sh("sudo -n systemctl restart aiosd; sleep 2; cmp /boot/Image ~/first && echo same; echo new=$(aios get boot.new); aios health")[1], "same", "new=aios-new+1.conf", "a new kernel is on trial")
    check("package: it boots and stays", alone("", 60), new + " | the new kernel booted | ", clean)
    if dog:
        check("package: the watchdog is off again, the panic timeout is the usual one",
              sh("cat /proc/sys/kernel/panic /proc/sys/kernel/softlockup_panic; while [ $(cut -d. -f1 /proc/uptime) -lt 75 ]; do sleep 1; done; echo up")[1], "10\n1\nup")
    r = pkg("9.2-1", "~/good")
    check("package: nothing to try in the same kernel", r + "|" + str("on trial" in r or "aios-new" in r), "aikernel 9.2-1", "|False")
    pkg("9.3-1", "~/hang")
    check("package: a reset goes back to the old one", reboot(25), new + " | the new kernel did not finish booting", clean)
    check("package: aios health tells", sh("cmp /boot/Image ~/good && echo same; aios health")[1], "same", "the new kernel did not come up (unfinished)")
    return bad


def main():
    code, vars_ = (next((p for p in l if os.path.exists(p)), None) for l in (CODE, VARS))
    if not code or not vars_:
        sys.exit("mkusb: no UEFI firmware for x86_64 (OVMF)")
    d, bad, vm = tempfile.mkdtemp(prefix="mkusb-test-"), 0, None
    trying, fresh = "--install" in sys.argv, "--new" in sys.argv
    given = sys.argv[sys.argv.index("--kernel") + 1] if "--kernel" in sys.argv else None
    try:
        key, img = d + "/key", d + "/usb.img"
        if "--image" in sys.argv:
            i = sys.argv.index("--image")
            subprocess.run(["cp", "--sparse=always", sys.argv[i + 1], img], check=True)
            key = sys.argv[i + 2]
        else:
            subprocess.run(["ssh-keygen", "-q", "-t", "mldsa44-ed25519", "-N", "", "-f", key], check=True)
            subprocess.run([sys.executable, TOP + "/bin/mkusb.py", "-k", key + ".pub", "-s", "6G", img], check=True, stdout=subprocess.DEVNULL)
        shutil.copy(vars_, d + "/vars.fd")
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        kvm = os.access("/dev/kvm", os.W_OK)
        vm = subprocess.Popen(["qemu-system-x86_64", "-M", "q35", "-accel", "kvm" if kvm else "tcg", "-cpu", "host" if kvm else "max", "-smp", "4", "-m", "4G",
                               "-drive", "if=pflash,format=raw,readonly=on,file=" + code, "-drive", "if=pflash,format=raw,file=%s/vars.fd" % d,
                               "-device", "qemu-xhci,id=x", "-drive", "if=none,id=u,format=raw,file=" + img, "-device", "usb-storage,drive=u,bus=x.0", "-device", "usb-kbd,bus=x.0",
                               "-netdev", "user,id=n,hostfwd=tcp:127.0.0.1:%d-:22" % port, "-device", "virtio-net-pci,netdev=n",
                               "-vga", "none", "-device", "virtio-vga", "-display", "none", "-serial", "file:%s/serial.log" % d,
                               *(["-monitor", "unix:%s/mon,server,nowait" % d] if trying else ["-no-reboot"])], stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        ssh = ["ssh", "-F", "/dev/null", "-i", key, "-p", str(port), "-o", "IdentitiesOnly=yes", "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
               "-o", "LogLevel=ERROR", "-o", "ConnectTimeout=5", "-o", "BatchMode=yes", "ai@127.0.0.1"]

        def sh(cmd):
            try:
                r = subprocess.run(ssh + [cmd], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=90)
                return r.returncode, r.stdout.decode(errors="replace").strip()
            except subprocess.TimeoutExpired:
                return None, ""

        def get(path):
            return subprocess.run(ssh + ["cat " + path], stdout=subprocess.PIPE, timeout=90, check=True).stdout

        def put(path, to):
            with open(path, "rb") as f:
                subprocess.run(ssh + ["cat > " + to], stdin=f, timeout=90, check=True)

        def monitor(cmd):
            with socket.socket(socket.AF_UNIX) as c:
                c.connect(d + "/mon")
                c.sendall(cmd.encode() + b"\n")
                time.sleep(0.5)

        end = time.time() + 240
        while sh("true")[0] != 0:
            if time.time() > end or vm.poll() is not None:
                print("FAIL no ssh\n" + open(d + "/serial.log", "rb").read().decode(errors="replace")[-3000:])
                sys.exit("mkusb: 1 failed")
            time.sleep(3)
        if trying:
            if fresh:
                for b in ("aios", "aiosd", "aipkg"):
                    put("%s/user/target/x86_64-unknown-linux-musl/release/%s" % (TOP, b), "/home/ai/" + b)
                # 動いているプログラムには書けない (ETXTBSY) ので、cp でなく install で (消してから置く)
                if sh("sudo -n install -m755 aios aiosd aipkg /usr/bin/ && sudo -n systemctl restart aiosd")[0] != 0:
                    sys.exit("mkusb: could not put the new aios, aiosd and ap in")
            bad += install(d, sh, get, put, monitor, given)
        else:
            time.sleep(8)
        for name, cmd, ok in [] if trying else CHECKS:
            o = sh(cmd)[1]
            try:
                good = bool(ok(o))
            except (ValueError, IndexError):
                good = False
            print("%s %s%s" % ("ok  " if good else "FAIL", name, "" if good else ": %r" % o))
            bad += not good
        sh("sudo -n poweroff")
    finally:
        if vm:
            try:
                vm.wait(20)
            except subprocess.TimeoutExpired:
                vm.kill()
        shutil.rmtree(d)
    print("mkusb: %d failed" % bad)
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
