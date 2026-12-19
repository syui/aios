#!/usr/bin/env python3
# aibox の部屋 (user/src/lib/room.rs) を aios の VM (aarch64) で: python3 test/aibox-room.py [--kernel FILE|COMMIT] (なければ、いまのソースのカーネル)
#   先に作っておく: user/ の aibox と aipkg (aarch64-unknown-linux-musl の release)。公開しているパッケージを取るので、ネットが要る
# 見ること: 作る、入る、複製する、消す。だれもいなければ止まり、うしろで動くものがあれば残る。中から外へ手がとどかない (test/room.c)、
# 端末 (test/roomtty.c)、-b と --no-net、端末を開くところ (use)、こわれた部屋では外のシェルを開かない
import glob, os, re, shutil, subprocess, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = ROOT + '/user/target/aarch64-unknown-linux-musl/release/'
os.environ.setdefault('AIOS_VM_DIR', '/tmp/aios-vm-room')
fails = []


def vm(*a):
    return subprocess.run([sys.executable, ROOT + '/test/vm.py', *a], stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout.decode(errors='replace')


def sh(cmd, t=60):
    # aish が足す「why:」の行は除く
    return '\n'.join(l for l in vm('run', cmd, '-t', str(t)).splitlines() if not l.startswith('aish: why:')).strip()


def check(name, ok, got=''):
    print('%s %s%s' % ('ok  ' if ok else 'FAIL', name, '' if ok else ': %r' % got[-400:]), flush=True)
    if not ok:
        fails.append(name)


def put(path, to):
    vm('put', path, '/tmp/put')
    sh('sudo install -m 755 /tmp/put %s' % to)


def cc(name):
    out = '%s/test/bin/%s' % (ROOT, name)
    src = '%s/test/%s.c' % (ROOT, name)
    if not os.path.exists(out) or os.path.getmtime(out) < os.path.getmtime(src):
        os.makedirs(os.path.dirname(out), exist_ok=True)
        gcc = shutil.which('aarch64-linux-gnu-gcc')
        zig = glob.glob(ROOT + '/build/zig/zig-*/zig')
        subprocess.run(([gcc] if gcc else [zig[0], 'cc', '-target', 'aarch64-linux-musl']) + ['-O2', '-static', '-w', '-o', out, src], check=True)
    return out


def main():
    print(vm('start', '--snapshot', *(sys.argv[1:] or ['--kernel', '.'])).strip().splitlines()[-1])
    # aiwm のいる機械では、ログインのときにある
    sh('sudo mkdir -p /run/user/1000 && sudo chown ai /run/user/1000')
    for b in ('aibox', 'aipkg'):
        put(BIN + b, '/usr/bin/' + b)
    put(cc('roomtty'), '/usr/bin/roomtty')
    put(cc('room'), '/usr/bin/room-test')

    # 作る
    o = sh('aibox new one; echo "rc $?"', 300)
    check('make a room', o.endswith('rc 0'), o)
    check('it is there, stopped', re.search(r'^ *one +stopped +\d+ MiB  aios', sh('aibox ls'), re.M))
    for bad in ('One', '../x', '-x', '', 'a' * 33, 'x/y', '.x'):
        o = sh("aibox new '%s'; echo rc $?" % bad)
        check('no room named %r' % bad, o.endswith('rc 1'), o)
    check('not twice', 'already' in sh('aibox new one'))
    check('nothing half made', sh('ls -A ~/.local/share/ai.syui.os/box') == 'one', sh('ls -A ~/.local/share/ai.syui.os/box'))

    # 入る
    o = sh("""aibox shell one -- sh -c 'id -u; hostname; pwd; echo $HOME $SHELL; uname -s'""")
    check('inside', o.split('\n') == ['0', 'one', '/root', '/root /bin/aish', 'aios'], o)
    check('the status', sh('aibox shell one -- sh -c "exit 7"; echo $?; aibox shell one -- sh -c "kill -9 \\$\\$"; echo $?; aibox shell one -- nothere 2>/dev/null; echo $?').split() == ['7', '137', '127'])
    check('pipes', sh('echo abc | aibox shell one -- tr a-c x-z | cat') == 'xyz')
    check('nothing of the environment', sh('SECRET=abc aibox shell one -- env | grep -c SECRET') == '0')
    check('it keeps files', sh("aibox shell one -- sh -c 'echo kept > /root/f'; sleep 2; aibox ls | grep -c stopped; aibox shell one cat /root/f") == '1\nkept')
    o = sh("""aibox shell one -- sh -c 'ap -Sy 2>&1 | tail -1; ap -S tree 2>&1 | tail -1; tree --version'; which tree; echo "out $?" """, 120)
    check('a package in the room only', 'tree v' in o and o.endswith('out 1'), o)

    # 外へ手がとどかない
    sh('echo x > ~/secret; cp /usr/bin/room-test ~/.local/share/ai.syui.os/box/one/root/usr/bin/room-test')
    o = sh('sleep 100 & aibox shell one room-test $! $HOME/secret; kill $!')
    check('no way out (test/room.c)', 'room: 0 failed' in o, '\n'.join(l for l in o.split('\n') if not l.startswith('ok')))
    o = sh('timeout 100 roomtty one 2>&1 | grep -a "^ok\\|^FAIL\\|^roomtty"', 120)
    check('the terminal (test/roomtty.c)', 'roomtty: 0 failed' in o, o)
    # 部屋だけの端末の組: tmux が動いて、名前もある
    o = sh('''aibox shell one -- sh -c 'ap -S tmux > /dev/null 2>&1; tmux new -d "tty > /root/t; tmux new-window -d \\"tty >> /root/t; sleep 1\\"; sleep 2"; sleep 1; cat /root/t; ls -l /dev/ptmx | grep -o "pts/ptmx"; grep devpts /proc/mounts' ''', 120)
    check('tmux in the room', re.match(r'/dev/pts/\d\n/dev/pts/\d\npts/ptmx\ndevpts /dev/pts devpts ', o), o)

    # 動いているあいだ
    o = sh("aibox shell one -- sh -c 'nohup sleep 300 > /dev/null 2>&1 & sleep 0.2'; sleep 2; aibox ls; aibox shell one -- ps ax | grep -c '[s]leep 300'; aibox clone one two; aibox rm one; time aibox stop one; aibox ls; ps ax | grep -c '[r]oom-init'")
    check('a program left behind keeps it running', re.search(r'one +running', o) and '\n1\n' in o, o)
    check('no copy and no removal while running', o.count('one is running: aibox stop one') == 2, o)
    check('stop', re.search(r'one +stopped', o) and o.endswith('\n0') and re.search(r'real\s+0m0\.', o), o)
    # TERM を無視するもの (開いている zsh など) と、止まっているもの (ctrl-z) がいても
    o = sh("""aibox shell one -- sh -c 'trap "" TERM; sleep 301 & kill -STOP $!; sleep 302' < /dev/null > /dev/null 2>&1 & sleep 2; aibox shell one -- ps ax -o stat,args | grep -c '^[ST] *sleep 30'; time aibox stop one; aibox ls""")
    check('stop, with one that ignores TERM and a stopped one', '2\n' in o and re.search(r'one +stopped', o) and re.search(r'real\s+0m0\.', o), o)
    # 端末のうしろで動かすと止められる。部屋の lock を持ったままにしない
    o = sh("aibox shell one -- sleep 303 & sleep 1; timeout 5 aibox shell one hostname; aibox stop one; kill -9 $!", 20)
    check('one stopped in the background does not shut the room', '\none' in o, o)
    o = sh("aibox shell one -- sh -c 'nohup sleep 3 > /dev/null 2>&1 & sleep 0.2'; sleep 14; aibox ls")
    check('it ends when the last program ends', 'stopped' in o, o)
    o = sh("aibox shell one -- sleep 50 & sleep 1; pkill -9 -f room-init; sleep 1; aibox ls; pgrep -xc sleep")
    check('nothing is left when the watcher dies', 'stopped' in o and o.endswith('\n0'), o)
    o = sh("for i in 1 2 3 4 5 6; do aibox shell one hostname > /tmp/six.$i 2>&1 < /dev/null & done; wait; cat /tmp/six.* | sort | uniq -c", 60)
    check('six at once', o.split()[-2:] == ['6', 'one'], o)

    # 複製
    sh("aibox shell one -- sh -c 'cd /root; echo a > a; ln a b; ln -s a c; mkdir -m 700 d; echo x > d/x; chmod 0 d/x; touch -d 2001-02-03 a'")
    o = sh('aibox clone one two; aibox clone one two; cd ~/.local/share/ai.syui.os/box; for r in one two; do (cd $r/root; find . -xdev \\( -type f -o -type l \\) ! -name hosts ! -name hostname | sort | xargs ls -ld --time-style=+%s 2>/dev/null | awk \'{ $2 = ""; print }\' | sha256sum); done | uniq | wc -l; stat -c "%h %Y" two/root/root/a; stat -c %a two/root/root/d/x', 120)
    check('a copy', 'already' in o and o.split('\n')[-3:] == ['1', '2 981158400', '0'], o)
    o = sh("aibox shell two -- sh -c 'hostname; echo changed > /root/a; rm -rf /usr/share'; aibox shell one cat /root/a; aibox shell one ls -d /usr/share")
    check('a copy of its own', o == 'two\na\n/usr/share', o)

    # -b と --no-net
    sh('mkdir -p ~/shared ~/ro; echo r > ~/ro/r')
    o = sh('aibox new -b ~/shared:/work -b ~/ro:/ro:ro --no-net --image nothere:1 three; echo "rc $?"; ls -A ~/.local/share/ai.syui.os/box | tr "\\n" " "')
    check('a missing image', 'rc ' in o and 'three' not in o.split('\n')[-1], o)
    o = sh('aibox new -b ~/shared:/work -b ~/ro:/ro:ro --no-net three > /dev/null; aibox shell three -- sh -c \'echo w > /work/w; cat /ro/r; echo x > /ro/x; ls /sys/class/net /proc/sys/net/ipv4/conf 2>/dev/null; readlink /proc/self/ns/net\'; cat ~/shared/w; test -e ~/ro/x || echo intact; readlink /proc/self/ns/net', 200)
    nets = re.findall(r'net:\[\d+\]', o)
    check('shared directories', 'r\n' in o and '\nw\nintact\n' in o and ('Read-only' in o or 'read-only' in o), o)
    check('a network of its own', len(nets) == 2 and nets[0] != nets[1], o)
    sh('rm -r ~/shared')
    o = sh('aibox shell three true; echo "rc $?"')
    check('a missing shared directory is told', 'not found' in o and o.endswith('rc 1'), o)

    # 中にいたものが、マウントするところを外へのリンクにすりかえた
    sh('mkdir ~/victim')
    for d in ('run', 'proc', 'dev', 'tmp'):
        o = sh('cd ~/.local/share/ai.syui.os/box/two/root; mv %s .kept; ln -s $HOME/victim %s; aibox shell two true; echo "rc $?"; ls -A ~/victim | wc -l; rm %s; mv .kept %s' % ((d,) * 4))
        check('/%s is a link to outside' % d, 'is not a directory' in o and o.endswith('rc 1\n0'), o)

    # 端末を開くところ
    check('outside at first', sh('aibox use') == 'outside')
    o = sh('aibox toggle; aibox use two; aibox use; aibox ls; aibox rm two; aibox toggle; aibox use; aibox toggle; aibox use; aibox use --none; aibox use; aibox use nothere')
    check('choose, and go out and back', 'which room?' in o and o.split('\n')[1] == 'two' and re.search(r'^\* two', o, re.M) and 'aibox use --none, first' in o and o.split('\n')[-4:] == ['outside', 'two', 'outside', 'aibox: nothere: no such room (aibox ls)'], o)
    check('aibox term opens the room', sh('aibox use two; echo hostname | aibox term').endswith('two'))
    sh('mv ~/.local/share/ai.syui.os/box/two/root ~/.local/share/ai.syui.os/box/two/gone')
    o = sh('echo hostname | aibox term; echo "rc $?"')
    check('a broken room does not open outside', 'does not open outside' in o and 'aios\n' not in o and o.endswith('rc 1'), o)
    sh('mv ~/.local/share/ai.syui.os/box/two ~/.local/share/ai.syui.os/box/away')
    o = sh('echo hostname | aibox term; echo "rc $?"; aibox use --none')
    check('a missing room does not open outside', 'does not open outside' in o and o.endswith('rc 1'), o)

    # 消す
    o = sh('rm -rf ~/.local/share/ai.syui.os/box/away; aibox rm one three; aibox ls; ls -A ~/.local/share/ai.syui.os/box; ps ax | grep -c "[r]oom-init"')
    check('remove', o == '.last\n0', o)
    # 砂場はこれまでどおり
    check('the sandbox as before', sh('aibox -- ls -d /usr; cd /usr/bin; aibox ls | head -1; aibox -- sh -c "echo \\$\\$"').split('\n')[0] == '/usr')
    vm('stop')
    print('aibox-room: %d failed' % len(fails))
    sys.exit(len(fails) != 0)


if __name__ == '__main__':
    main()
