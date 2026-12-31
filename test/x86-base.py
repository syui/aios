#!/usr/bin/env python3
# x86_64 の土台 (base aikernel aiboot aiwm と、openssh curl-static less) が、Arch Linux のものなしで動くか:
#   CARCH=x86_64 bin/mkpkg.sh pkg/...; CARCH=x86_64 bin/mkrepo.sh
#   CARCH=x86_64 bin/mkrootfs.sh aikernel aiboot aiwm openssh curl-static less && python3 test/x86-base.py
# rootfs/ を QEMU で本物の init から起こし、ssh (mldsa44-ed25519 の鍵) で入って、道具を 1 つずつ動かす。ap は、ここで配る
# repo/x86_64 から取る。カーネルは rootfs/boot/Image (AIOS_KERNEL に ELF があればそれを)。しくじった数を終了コードで
# --tools: 土台のあとで、x86_64 でも作るようにした道具 (TOOLS_PKGS) を ap -S で入れて動かす (Arch のものをつれてこないことも)
import functools
import http.server
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time

top = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
out = os.path.join(top, "build", "x86-base")
ROOTS = ["base", "aikernel", "aiboot", "aiwm", "openssh", "curl-static", "less"]
FIRST = """#!/usr/bin/sh
export PATH=/usr/bin:/opt/c/bin
mount -t proc proc /proc 2>/dev/null
chown -R 0:0 /bin /boot /etc /lib /lib64 /opt /root /sbin /srv /usr /var 2>/dev/null
chown -R 1000:1000 /home/ai
chmod 4755 /usr/bin/passwd /usr/bin/su /usr/bin/sudo
exec /init
"""
# 名前、動かすもの、答えにあるはずのもの (正規表現)
CHECKS = [
    ("no glibc", "ls /usr/lib/libc.so.6 /usr/lib/ld-linux-x86-64.so.2 2>&1 | grep -c 'No such file'", r"^2$"),
    ("only static programs", "for f in /usr/bin/* /opt/c/bin/* /opt/c/sbin/*; do [ -L $f ] || ! head -c 4096 $f | grep -q ld-linux || echo $f; done; echo end", r"^end$"),
    ("sed", "echo aios | sed 's/a/A/;s&o&O&'", r"^AiOs$"),
    ("awk", "echo 'a b c' | awk '{split($0, x, \" \"); printf \"%s-%d\\n\", x[2], NF}'", r"^b-3$"),
    ("diff -r", "mkdir -p /tmp/a /tmp/b; echo 1 > /tmp/a/f; echo 2 > /tmp/b/f; diff -ru /tmp/a /tmp/b | tail -2 | tr '\\n' ' '", r"^-1 \+2 $"),
    ("tar.gz tar.xz tar.zst", "cd /tmp; for z in gz xz zst; do tar -caf t.tar.$z a b && tar -tf t.tar.$z | wc -l; done | tr '\\n' ' '", r"^4 4 4 $"),
    ("gzip", "echo hello | gzip -9 | gunzip; echo hi | gzip | zcat", r"^hello\nhi$"),
    ("grep egrep", "printf 'foo\\nbar\\n' | egrep 'o{2}|x'", r"^foo$"),
    ("rg", "cd /tmp; rg --no-heading 2 b", r"^b/f:1:2$|^1:2$|2$"),
    ("find xargs", "find /tmp/a /tmp/b -type f | sort | xargs -n1 basename | tr '\\n' ' '", r"^f f $"),
    ("ps", "ps -ef | grep -c '[s]shd'", r"^[1-9]"),
    ("ps aux", "ps aux | head -1", r"^USER +PID"),
    ("pgrep free uptime sysctl", "pgrep -x sshd > /dev/null && free | grep -c Mem; uptime | grep -c load; sysctl -n kernel.ostype", r"^1\n1\naios$"),
    ("zsh", "zsh -c 'a=(x y z); print ${(j:,:)a} $#a'", r"^x,y,z 3$"),
    ("zsh compinit", "zsh -fc 'autoload -Uz compinit && compinit -D && print ok'", r"^ok$"),
    ("tput clear", "TERM=xterm-256color tput colors; TERM=linux clear | wc -c", r"^256\n *\d+$"),
    ("less", "echo page | less -F -X", r"^page$"),
    ("ssh-keygen", "ssh-keygen -q -t mldsa44-ed25519 -N '' -f /tmp/k && cut -d' ' -f1 /tmp/k.pub", r"^ssh-mldsa44-ed25519$"),
    # 10.7 の上流の既定は ecdsa で、OpenSSL なしでは作れない (pkg/c/openssh が ed25519 にもどす)
    ("ssh-keygen (no -t)", "ssh-keygen -q -N '' -f /tmp/k0 && cut -d' ' -f1 /tmp/k0.pub", r"^ssh-ed25519$"),
    ("curl http", "curl -fsS http://10.0.2.2:%(port)d/x86_64/rust/aios.db | gzip -dc | tar -tf - | grep -c desc", r"^[1-9]"),
    ("curl https", "curl -fsS -o /dev/null -w '%%{http_code}' https://git.syui.ai/", r"^200$"),
    ("ap -Sy and -S", "echo | sudo ap -Sy less 2>&1 | tail -1; ap -Q less", r"less 710"),
    ("ap -Sc and -Scc", "cd /var/cache/aipkg; sudo touch old-1-1-any.pkg.tar.zst; sudo ap -Sc > /dev/null; ls | cut -d- -f1 | tr '\\n' ' '; sudo ap -Scc | cut -d'(' -f1; ls | wc -l", r"^(?!.*old).*less removed [1-9]\d* files \n0$"),
    ("ap -S git", "echo | sudo ap -S git > /tmp/ap.log 2>&1; ap -Q git; command -v git; ap -Q | grep -c '^shadow\\|^perl\\|^glibc'", r"^git [0-9.]+-\d+\n/opt/c/bin/git\n0$"),
    ("git commit, log, diff, gc, fsck", "mkdir /tmp/g; cd /tmp/g; git init -q; git config user.name a; git config user.email a@b; seq 1 2000 > f; git add f; git commit -qm one; echo x >> f; "
     "git commit -qam two; git log --oneline | wc -l; git diff --stat HEAD~1 | tail -1; git gc -q; git fsck 2>&1 | wc -l", r"^2\n 1 file changed, 1 insertion\(\+\)\n0$"),
    ("git clone, push (file)", "cd /tmp; git clone -q --bare g g.git; git clone -q file:///tmp/g.git h; cd h; tail -1 f; git config user.name a; git config user.email a@b; git rm -q f; git commit -qm three; "
     "git push -q; git -C /tmp/g.git log --oneline | wc -l", r"^x\n3$"),
    ("git clone ssh", "cd /tmp; ssh-keygen -q -t mldsa44-ed25519 -N '' -f gk; cat gk.pub >> ~/.ssh/authorized_keys; "
     "GIT_SSH_COMMAND='ssh -i /tmp/gk -o StrictHostKeyChecking=no -o LogLevel=ERROR' git clone -q ssh://ai@127.0.0.1/tmp/g s; tail -1 s/f", r"^x$"),
    ("git clone https", "cd /tmp; git clone -q --depth 1 https://git.syui.ai/ai/font font; git -C font log --oneline | wc -l; git -C font status -s | wc -l", r"^1\n0$"),
    ("sudo", "sudo id -u", r"^0$"),
    ("the keyboard is for root and input", "id -nG | grep -cw input; stat -c '%a %U:%G' /dev/input/event* | sort -u; head -c0 /dev/input/event0 && echo ai; sudo -u nobody head -c0 /dev/input/event0 2>&1 | grep -c denied",
     r"^1\n660 root:input\nai\n1$"),
    ("locales in names", "touch '/tmp/あ'; ls /tmp | grep あ", r"^あ$"),
]
# --tools で入れるもの (どれも静的。uv は CI が作るもの: CARCH=x86_64 bin/cipkg.sh uv)
TOOLS_PKGS = ["bash", "vim", "tmux", "jq", "file", "make", "patch", "tree", "toybox", "iproute2", "nftables", "conntrack-tools", "apparmor",
              "openssl-static", "redis", "gitea", "zig", "base-devel", "go", "protobuf", "aigpt", "ailog", "aimg", "ailm", "mcpfs", "uv"]
TOOLS = [
    ("ap -S tools (no Arch)", "echo | sudo ap -S %s > /tmp/ap2.log 2>&1; tail -1 /tmp/ap2.log | grep -c error; ap -Q | grep -c '^glibc \\|^shadow \\|^readline '" % " ".join(TOOLS_PKGS), r"^0\n0$", 1200),
    ("bash (/bin/bash)", "/bin/bash -c 'a=(x y z); echo ${#a[@]} ${a[1]} ${BASH_VERSINFO[0]}'", r"^3 y 5$"),
    ("vim -es", "printf 'abc\\n' > /tmp/v; vim -Nu NONE -es -c '%%s/b/B/' -c 'wq' /tmp/v; cat /tmp/v", r"^aBc$"),
    ("tmux", "tmux -S /tmp/tm new -d 'sleep 60'; tmux -S /tmp/tm ls | wc -l; tmux -S /tmp/tm kill-server", r"^ *1$"),
    ("jq", "echo '{\"a\":[1,2]}' | jq -c '.a|map(.*2)'", r"^\[2,4\]$"),
    ("file", "file -b /opt/c/bin/jq | cut -d, -f1,2", r"^ELF 64-bit LSB executable, x86-64$"),
    ("make patch", "mkdir -p /tmp/m; cd /tmp/m; printf 'all:\\n\\t@echo made\\n' > Makefile; make; printf 'a\\n' > f; printf 'b\\n' > g; diff -u f g > p; patch -s f < p; cat f",
     r"^made\nb$"),
    ("tree", "mkdir -p /tmp/tr/a/b; tree /tmp/tr | tail -1", r"^3 directories, 0 files$"),
    ("toybox bc rev", "echo 'scale=3; 1/8' | bc; echo abc | rev", r"^\.125\ncba$"),
    # NETLINK_SOCK_DIAG (inet_diag) で読む: エラーなし (Cannot open netlink socket が出ない) で sshd の口が見える
    ("ss", "ss -tln 2>&1 >/dev/null | wc -c; ss -tln | grep -c ':22 '", r"^0\n[1-9]"),
    ("nft conntrack aa", "nft --version; conntrack --version 2>&1 | cut -d' ' -f1,2; apparmor_parser --version | head -1", r"^nftables v1\.\S+.*\nconntrack v1\.\S+\nAppArmor parser version \d"),
    ("openssl", "printf abc | openssl dgst -sha256 | cut -d' ' -f2", r"^ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad$"),
    ("redis", "redis-server --port 6390 --save '' --daemonize yes > /dev/null; sleep 2; redis-cli -p 6390 set k v; redis-cli -p 6390 get k; redis-cli -p 6390 shutdown nosave", r"^OK\nv"),
    ("gitea", "gitea --version | cut -d' ' -f1-3", r"^gitea version 28\."),
    ("cc (base-devel, zig)", "printf '#include <stdio.h>\\nint main(void){puts(\"hi\");}\\n' > /tmp/hi.c; cc -O2 -o /tmp/hi /tmp/hi.c && /tmp/hi; file -b /tmp/hi | cut -d, -f2", r"^hi\n x86-64$", 1200),
    ("go gofmt", "go version | cut -d' ' -f3,4; echo 'package main;func main(){}' | gofmt | head -1", r"^go1\.\S+ linux/amd64\npackage main$"),
    ("protoc (uname linux)", "echo linux | sudo tee /proc/sys/kernel/uname > /dev/null; protoc --version; echo aios | sudo tee /proc/sys/kernel/uname > /dev/null", r"^libprotoc \d"),
    ("fusermount3 setuid", "ls -l /opt/c/bin/fusermount3 | cut -c1-10; fusermount3 -V", r"^-rwsr-xr-x\nfusermount3 version: 3\."),
    ("ai tools", "aigpt --version 2>&1 | head -1; aimg --version; ailm 2>&1 | head -1 | grep -c .; ailog --help | grep -ci usage; mcpfs --help 2>&1 | grep -c '^mcpfs invoke'", r"^\S+\naimg \S+\n1\n[1-9]\n[1-9]$"),
    ("uv", "uv --version | cut -d' ' -f1", r"^uv$"),
]
# おしまいに: 20 秒で止めるまでに、回線が速いと glibc などが本当に入る (ほかの項目は、それがないことを見る)
LAST = [
    ("nvidia brings no mesa", "timeout 20 sudo ap -S nvidia 2>&1 | grep '^Packages' | tr ' ' '\\n' | grep '^mesa\\|^llvm-libs\\|^curl\\|^nvidia' | cut -d- -f1,2 | tr '\\n' ' '", r"^nvidia-utils nvidia-620[0-9.]* $"),
]


def tool(name):
    for d in (None, "/usr/sbin:/sbin", "/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin"):
        p = shutil.which(name, path=d)
        if p:
            return p
    sys.exit("x86-base: no %s (e2fsprogs)" % name)


def names():
    d = os.path.join(top, "rootfs", "var", "lib", "aipkg", "local")
    got = []
    for n in os.listdir(d):
        t = open(os.path.join(d, n, "desc"), encoding="utf-8").read()
        got.append((re.search(r"%NAME%\n(.*)", t).group(1), re.search(r"%PACKAGER%\n(.*)", t).group(1)))
    return got


def disk(tmp, port):
    r = os.path.join(tmp, "root")
    subprocess.run(["cp", "-Rp", os.path.join(top, "rootfs"), r], check=True)
    key = os.path.join(tmp, "key")
    subprocess.run(["ssh-keygen", "-q", "-t", "mldsa44-ed25519", "-N", "", "-f", key], check=True)
    h = os.path.join(r, "home", "ai", ".ssh")
    os.makedirs(h, mode=0o700)
    shutil.copy(key + ".pub", os.path.join(h, "authorized_keys"))
    os.chmod(os.path.join(h, "authorized_keys"), 0o600)
    w = os.path.join(r, "etc", "systemd", "system", "multi-user.target.wants")
    os.makedirs(w, exist_ok=True)
    os.symlink("/usr/lib/systemd/system/sshd.service", os.path.join(w, "sshd.service"))
    c = os.path.join(r, "etc", "aipkg.conf")
    t = open(c, encoding="utf-8").read()
    open(c, "w", encoding="utf-8").write(t.replace("https://git.syui.ai/ai/repo/raw/branch/main", "http://10.0.2.2:%d" % port).replace("[options]\n", "[options]\nSigLevel = Never\n"))
    open(os.path.join(r, "first"), "w").write(FIRST)
    os.chmod(os.path.join(r, "first"), 0o755)
    img = os.path.join(tmp, "root.img")
    with open(img, "wb") as f:
        f.truncate(2 << 30)
    subprocess.run([tool("mke2fs"), "-q", "-F", "-t", "ext4", "-d", r, "-E", "root_owner=0:0", img], check=True)
    return img, key


class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *a):
        pass


def main():
    if not os.path.isdir(os.path.join(top, "rootfs")):
        sys.exit("x86-base: no rootfs/: CARCH=x86_64 bin/mkrootfs.sh aikernel aiboot aiwm openssh curl-static less")
    os.makedirs(out, exist_ok=True)
    tmp = tempfile.mkdtemp(dir=out)
    bad = 0
    p = None
    try:
        got = names()
        print("x86-base: %d packages: %s" % (len(got), " ".join(sorted(n for n, _ in got))))
        alien = [n for n, who in got if "archlinux" in who]
        if alien or not set(ROOTS) <= {n for n, _ in got}:
            print("FAIL packages: from Arch: %s" % alien)
            bad += 1
        else:
            print("ok no package of Arch")
        web = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(Quiet, directory=os.path.join(top, "repo")))
        threading.Thread(target=web.serve_forever, daemon=True).start()
        port = web.server_address[1]
        img, key = disk(tmp, port)
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            sshport = s.getsockname()[1]
        accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
        log = open(os.path.join(out, "serial.log"), "wb")
        p = subprocess.Popen(["qemu-system-x86_64", "-M", "q35", "-accel", accel, "-cpu", "host" if accel == "kvm" else "max", "-smp", "4", "-m", "2G", "-nographic", "-no-reboot",
                              "-kernel", os.environ.get("AIOS_KERNEL") or sys.exit("x86-base: AIOS_KERNEL=ELF"), "-append", "console=ttyS0 init=/first",
                              "-drive", "if=none,id=d,format=raw,file=" + img, "-device", "virtio-blk-pci,drive=d",
                              "-netdev", "user,id=n,hostfwd=tcp:127.0.0.1:%d-:22" % sshport, "-device", "virtio-net-pci,netdev=n"], stdin=subprocess.DEVNULL, stdout=log, stderr=log)
        ssh = ["ssh", "-F", "/dev/null", "-i", key, "-p", str(sshport), "-o", "IdentitiesOnly=yes", "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
               "-o", "LogLevel=ERROR", "-o", "ConnectTimeout=10", "-o", "BatchMode=yes", "ai@127.0.0.1"]

        def sh(cmd, limit=120):
            try:
                r = subprocess.run(ssh + [cmd], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=limit)
            except subprocess.TimeoutExpired:
                return None, "(no answer in %d s)" % limit
            return r.returncode, r.stdout.decode(errors="replace").strip("\n")

        end, t0, up = time.time() + 240, time.time(), None
        while time.time() < end and p.poll() is None:
            rc, up = sh("uname -srm", 15)
            if rc == 0:
                break
            time.sleep(2)
        else:
            print("FAIL ssh: %s" % up)
            print(open(os.path.join(out, "serial.log"), "rb").read().decode(errors="replace")[-3000:])
            return bad + 1
        print("ok ssh (%s, %d s)" % (up, time.time() - t0))
        for name, cmd, want, *limit in CHECKS + (TOOLS if "--tools" in sys.argv else []) + LAST:
            if "%(port)" in cmd or "%%" in cmd:
                cmd = cmd % {"port": port}
            rc, a = sh(cmd, *limit)
            if re.search(want, a):
                print("ok %s" % name)
            else:
                bad += 1
                print("FAIL %s: %s: %r" % (name, rc, a[-600:]))
    finally:
        if p:
            p.kill()
            p.wait()
        shutil.rmtree(tmp, ignore_errors=True)
        print("x86-base: %d failed" % bad)
    return bad


sys.exit(main())
