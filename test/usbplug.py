#!/usr/bin/env python3
# test/usbplug.c を手本の Linux と aios で同時に動かし、それぞれの「usbplug: ready N」を見て QEMU のモニタに N 番目の
# コマンド (device_del ID、device_add usb-kbd,id=ID,bus=xhci.0,port=P など) を送る。終わったら出力をくらべる
#   test/usbplug.py [--linux-only] [--aios-only] [--kernel .] CMD...
# QEMU の装置は USBPLUG_QEMU_ARGS (既定は下の ARGS: xHCI のルートのポートに 3 つ)。aios は VM をそれで起こしなおす
# (test/vm.py start --kernel KERNEL --snapshot --www test。modprobe usbhid と usb-storage も)。Linux は
# test/linux-vm.sh rootexec (LINUX_QEMU_ARGS にモニタの unix のソケットを足す。シリアルは linux-vm.sh の一時
# ディレクトリの serial)
# 出力は build/usbplug/{linux,aios}.out。同じなら 0、ちがえば 1 (diff を出す)
import glob
import json
import os
import socket
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ARGS = ('-device qemu-xhci,id=xhci,p2=8,p3=8 -device usb-tablet,id=tab,bus=xhci.0,port=1 '
        '-device usb-kbd,id=kbd,bus=xhci.0,port=2 -device usb-mouse,id=mouse,bus=xhci.0,port=3')
OUT = ROOT + '/build/usbplug'


def sh(*a, **k):
    return subprocess.run(a, cwd=ROOT, capture_output=True, text=True, **k)


def vm(*a, t=60):
    return sh('python3', 'test/vm.py', *a, timeout=t).stdout


def mon_linux(sock, cmd):
    s = socket.socket(socket.AF_UNIX)
    s.connect(sock)
    s.settimeout(2)
    s.sendall((cmd + '\n').encode())
    time.sleep(0.5)
    try:
        s.recv(65536)
    except OSError:
        pass
    s.close()


def main():
    av = sys.argv[1:]
    lonly = '--linux-only' in av
    aonly = '--aios-only' in av
    kernel = '.'
    if '--kernel' in av:
        kernel = av[av.index('--kernel') + 1]
        av.remove('--kernel')
        av.remove(kernel)
    cmds = [a for a in av if not a.startswith('--')]
    args = os.environ.get('USBPLUG_QEMU_ARGS', ARGS)
    os.makedirs(OUT, exist_ok=True)
    os.makedirs(ROOT + '/test/bin', exist_ok=True)
    b = sh('aarch64-linux-gnu-gcc', '-O2', '-static', '-o', 'test/bin/usbplug', 'test/usbplug.c')
    if b.returncode:
        sys.exit('usbplug: cannot build: ' + b.stderr)
    n = str(len(cmds))
    sides = {}
    t0 = time.time()
    if not aonly:
        sock = '/tmp/usbplug-mon-%d' % os.getpid()
        env = dict(os.environ, LINUX_QEMU_ARGS=args + ' -monitor unix:%s,server,nowait' % sock)
        out = open(OUT + '/linux.out', 'w')
        p = subprocess.Popen(['sh', 'test/linux-vm.sh', 'rootexec', 'mainline', 'test/bin/usbplug', n], cwd=ROOT, env=env, stdout=out,
                             stderr=subprocess.DEVNULL)
        sides['linux'] = {'p': p, 'sent': 0, 'sock': sock}
    if not lonly:
        env = dict(os.environ, AIOS_QEMU_ARGS=args)
        vm('stop')
        r = subprocess.run(['python3', 'test/vm.py', 'start', '--kernel', kernel, '--snapshot', '--www', 'test'], cwd=ROOT, env=env,
                           capture_output=True, text=True, timeout=600)
        if '"ready": true' not in r.stdout:
            sys.exit('usbplug: the aios VM did not come up: ' + r.stdout + r.stderr)
        # 手本の Linux は usbhid と usb-storage がカーネルの中
        vm('run', "for m in usbhid usb_storage; do printf 'aios-module %s\\n' $m > /tmp/u.ko; "
           'sudo -n cp /tmp/u.ko /usr/lib/modules/$m.ko; done; '
           'sudo -n modprobe usbhid; sudo -n modprobe usb-storage; rm -f /tmp/usbplug-ready', '-t', '50')
        job = vm('bg', 'cd /tmp && fetch http://10.0.2.2:8000/bin/usbplug -o usbplug >/dev/null && chmod +x usbplug && '
                 'sudo -n ./usbplug %s > /tmp/usbplug.out 2>&1' % n)
        sides['aios'] = {'job': job, 'sent': 0}
    end = time.time() + 900
    while time.time() < end:
        busy = False
        for name, s in sides.items():
            if s['sent'] >= len(cmds):
                continue
            busy = True
            want = s['sent'] + 1
            if name == 'linux':
                ser = [f for f in glob.glob('/tmp/tmp.*/serial') if os.path.getmtime(f) >= t0]
                seen = any(('usbplug: ready %d' % want) in open(f, errors='replace').read() for f in ser)
            else:
                seen = vm('run', 'cat /tmp/usbplug-ready 2>/dev/null', '-t', '10').strip() == str(want)
            if seen:
                cmd = cmds[want - 1]
                print('usbplug: %s: step %d: %s' % (name, want, cmd), file=sys.stderr)
                if name == 'linux':
                    mon_linux(s['sock'], cmd)
                else:
                    vm('mon', cmd)
                s['sent'] = want
        if not busy:
            break
        time.sleep(0.5)
    # 終わるまで (最後の変わったようすを出すまで)
    if 'aios' in sides:
        jid = json.loads(sides['aios']['job'])['job']
        for _ in range(30):
            if json.loads(vm('job', str(jid), '-w', '30', t=60) or '{}').get('done'):
                break
        r = subprocess.run(['python3', 'test/vm.py', 'get', '/tmp/usbplug.out', OUT + '/aios.out'], cwd=ROOT, capture_output=True, text=True)
        if r.returncode:
            sys.exit('usbplug: cannot get the aios output: ' + r.stderr)
    if 'linux' in sides:
        sides['linux']['p'].wait(timeout=900)
    if lonly or aonly:
        print(open(OUT + ('/linux.out' if lonly else '/aios.out')).read(), end='')
        return 0
    d = sh('diff', '-u', OUT + '/linux.out', OUT + '/aios.out')
    if d.returncode == 0:
        print('same: %d lines' % len(open(OUT + '/linux.out').read().splitlines()))
        return 0
    print(d.stdout, end='')
    print('differ')
    return 1


if __name__ == '__main__':
    sys.exit(main())
