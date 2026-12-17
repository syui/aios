#!/usr/bin/env python3
# bin/mkusb.py で作った x86_64 のイメージを、QEMU の UEFI の PC に USB のストレージとしてつないで、起きるか
#   test/mkusb.py          (公開しているパッケージを取るので、ネットが要る)
# 見ること: UEFI → aiboot → カーネルが USB の root を見つける、入れた鍵の ssh、デスクトップ (virtio-vga の画面)、持ち主と setuid、
# ap が公開の置き場を読めること、イメージのディスクの大きさいっぱいの root
import os, shutil, socket, subprocess, sys, tempfile, time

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


def main():
    code, vars_ = (next((p for p in l if os.path.exists(p)), None) for l in (CODE, VARS))
    if not code or not vars_:
        sys.exit("mkusb: no UEFI firmware for x86_64 (OVMF)")
    d, bad, vm = tempfile.mkdtemp(prefix="mkusb-test-"), 0, None
    try:
        key, img = d + "/key", d + "/usb.img"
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
                               "-vga", "none", "-device", "virtio-vga", "-display", "none", "-serial", "file:%s/serial.log" % d, "-no-reboot"], stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        ssh = ["ssh", "-F", "/dev/null", "-i", key, "-p", str(port), "-o", "IdentitiesOnly=yes", "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
               "-o", "LogLevel=ERROR", "-o", "ConnectTimeout=5", "-o", "BatchMode=yes", "ai@127.0.0.1"]

        def sh(cmd):
            try:
                r = subprocess.run(ssh + [cmd], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=90)
                return r.returncode, r.stdout.decode(errors="replace").strip()
            except subprocess.TimeoutExpired:
                return None, ""

        end = time.time() + 240
        while sh("true")[0] != 0:
            if time.time() > end or vm.poll() is not None:
                print("FAIL no ssh\n" + open(d + "/serial.log", "rb").read().decode(errors="replace")[-3000:])
                sys.exit("mkusb: 1 failed")
            time.sleep(3)
        time.sleep(8)
        for name, cmd, ok in CHECKS:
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
