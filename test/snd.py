#!/usr/bin/env python3
# HD Audio (kernel/src/drivers/sound/hda.rs) と ALSA の口 (kernel/src/sound.rs) を、QEMU の HD Audio の装置で鳴らし、QEMU が書いた WAV で確かめる
#   test/snd.py [--kernel .|FILE|COMMIT]      aarch64 の VM (test/vm.py)。alsa-utils を ap で入れる (ネットが要る)
#   test/snd.py --x86                         x86_64 の VM (test/x86-vm.py の build でできたもの。TCG でよい)
# 見ること:
#   - test/snd.c: 形の決めかた、書き込み、mmap、一時停止、鳴らしおわるまでの長さ、アンダーランなし (virtio-sound でも)、mmap したままのリングバッファ
#     (x86_64)。x86_64 ではこれだけ
#   - 録れた音の高さと大きさ。途切れ (波のとび) がない
#   - aplay の hw と、dmix (alsa-lib の既定) の 2 つ同時。音量 (amixer の Master) と消音。使用中は EBUSY。kill -9 のあとも鳴る
#   - いま鳴っている音を録る口 (test/sndmon.c と arecord): 高さ、大きさ、途切れなし。どの形とレートで鳴らしても。dmix の 2 つも。
#     鳴っていなければ無音が、同じ速さで。読むのがおそければ EPIPE で、立てなおせる
#   - 音量の部品のない codec (HDMI と同じ) では、カーネルがかける Master: 大きさ、消音、鳴っている途中で変える、dmix。録る口には
#     いつももとの大きさで入る
#   - 割り込みが INTx でも (aarch64 の VM)、MSI でも (x86_64)
# 終わりに FAIL の数を終了コードで。QEMU の codec は約 20 ms 先まで読んで、止めると捨てるので、録れた音はそれだけ短い
import array, importlib.util, math, os, re, shutil, struct, subprocess, sys, time, wave

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = ROOT + '/build/snd'
REC = OUT + '/rec.wav'
fails = 0


def check(name, ok, why=''):
    global fails
    fails += not ok
    print(('ok   ' if ok else 'FAIL ') + name + ('' if ok else ': %s' % (why,)), flush=True)


def compile(arch):
    sys.path.insert(0, ROOT)
    m = {'arm64': 'aarch64'}.get(os.uname().machine, os.uname().machine)
    host = m + ('-macos' if sys.platform == 'darwin' else '-linux')
    zig = next((ROOT + '/build/zig/' + d + '/zig' for d in os.listdir(ROOT + '/build/zig') if d.startswith('zig-' + host) and os.path.isdir(ROOT + '/build/zig/' + d)), 'zig')
    for n in ('snd', 'sndmon'):
        subprocess.run([zig, 'cc', '-target', arch + '-linux-musl', '-static', '-O2', '-o', OUT + '/' + n, ROOT + '/test/%s.c' % n, '-lm'], check=True)


def tone(name, hz, secs):
    w = wave.open(OUT + '/' + name, 'wb')
    w.setnchannels(2), w.setsampwidth(2), w.setframerate(48000)
    w.writeframes(array.array('h', (int(16384 * math.sin(2 * math.pi * f * i / 48000)) for i in range(int(48000 * secs)) for f in (hz, hz))).tobytes())
    w.close()


def heard(start=0):
    # QEMU は、終わるまで WAV の長さを書かないので、中身をじかに読む。左だけ
    b = open(REC, 'rb').read()[44:]
    return list(struct.unpack('<%dh' % (len(b) // 2), b[:len(b) // 2 * 2])[start * 2::2])


def level(x, hz, at, secs=0.1):
    # at 秒から secs 秒の、hz の音の大きさ (0〜1)
    s = x[int(at * 48000):int((at + secs) * 48000)]
    if not s:
        return 0
    c, d = (sum(v * f(2 * math.pi * hz * i / 48000) for i, v in enumerate(s)) for f in (math.cos, math.sin))
    return 2 * math.hypot(c, d) / len(s) / 32768


def jumps(x, hz):
    # 正弦波のとなりどうしの決まりから外れたところ (10 ms ごとに 1 つと数える)
    k = 2 * math.cos(2 * math.pi * hz / 48000)
    return len({i // 480 for i in range(1, len(x) - 1) if abs(x[i - 1] + x[i + 1] - k * x[i]) > 200})


def vm(*a):
    return subprocess.run([sys.executable, ROOT + '/test/vm.py', *a], text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout


def sh(cmd, secs=60):
    return vm('run', cmd, '-t', str(secs))


def up(devs, kernel):
    vm('stop')
    if os.path.exists(REC):
        os.unlink(REC)
    os.environ['AIOS_QEMU_ARGS'] = devs + ' -audiodev wav,id=w,path=%s,out.frequency=48000,out.fixed-settings=on' % REC
    o = vm('start', '--snapshot', '--www', OUT, *kernel)
    if '"ready": true' not in o:
        sys.exit('snd: the VM did not start\n' + o[-2000:])
    print(sh('''[ -e /usr/lib/modules/snd_hda_intel.ko ] || sudo sh -c 'echo aios-module snd_hda_intel > /usr/lib/modules/snd_hda_intel.ko'
sudo modprobe snd_hda_intel; cd /tmp; for x in snd sndmon; do fetch http://10.0.2.2:8000/$x > $x; chmod +x $x; done; cat /proc/asound/cards'''))


def direct(card, names):
    for m in names:
        o = sh('/tmp/snd /dev/snd/pcmC%dD0p 500 1000 %s' % (card, m))
        check('card %d: %s' % (card, m), '\nok %s ' % m in '\n' + o, o)


MON = '/tmp/sndmon rec /dev/snd/pcmC0D31c %d %d %d %s'


def said(o):
    m = re.search(r'ok \w+: (\d+) frames in (\d+) ms, sound at (\d+) ms, \d+ Hz ([\d.]+), \d+ Hz ([\d.]+), right ([\d.]+), (\d+) jumps, (\d+) overruns', o)
    return [float(x) for x in m.groups()] if m else [0] * 8


def monitor():
    # カード 0 (virtio-sound) と 1 (HDA)
    for dev, f, rate, ch, how in ((1, 's16', 48000, 2, 'rw'), (1, 's32', 48000, 2, 'mmap'), (1, 's16', 44100, 2, 'rw'), (0, 's16', 48000, 2, 'rw'), (0, 'float', 48000, 2, 'mmap'), (1, 's16', 48000, 1, 'rw')):
        o = sh('(sleep 0.5; /tmp/sndmon play /dev/snd/pcmC%dD0p 500 2000 %s %d %d) & %s; wait' % (dev, f, rate, ch, MON % (2000, 500, 1500, how)))
        n, ms, at, a, b, r, j, _ = said(o)
        if 'hw_params' in o:
            print('     (card %d does not play %s %d x%d)' % (dev, f, rate, ch))
            continue
        check('record what is playing: card %d %s %d x%d, %s' % (dev, f, rate, ch, how), n == 96000 and 1900 < ms < 2200 and 400 < at < 1000 and abs(a - 0.5) < 0.01 and abs(r - 0.5) < 0.01 and b < 0.01 and j == 0, o)
    o = sh(MON % (1500, 500, 1500, 'rw'))
    n, ms, at, a = said(o)[:4]
    check('nothing is playing: silence at the same speed', n == 72000 and 1450 < ms < 1600 and at == 1500 and a == 0, o)
    o = sh('(/tmp/sndmon play /dev/snd/pcmC1D0p 500 700 s16 48000 2; sleep 0.3; /tmp/sndmon play /dev/snd/pcmC1D0p 500 1500 s16 48000 2) & sleep 0.1; %s; wait' % (MON % (2500, 500, 1500, 'rw')))
    n, ms, _, _, _, _, j, _ = said(o)
    check('it stops and plays again: no time is lost', n == 120000 and 2400 < ms < 2650 and j <= 4, o)
    o = sh('/tmp/sndmon play /dev/snd/pcmC1D0p 500 2500 s16 48000 2 & %s; wait' % (MON % (1000, 500, 1500, 'slow')))
    check('a slow reader gets EPIPE, and can go on', said(o)[7] == 1 and said(o)[0] == 48000, o)
    o = sh('cat /proc/asound/devices /proc/asound/pcm /proc/asound/card0/pcm31c/info; ls -l /dev/snd; %s & sleep 0.3; cat /proc/asound/card0/pcm31c/sub0/status; wait' % (MON % (800, 500, 1500, 'rw')))
    check('/proc/asound', all(x in o for x in ('[ 0-31]: digital audio capture', '00-31: Monitor : What is playing : capture 1', 'stream: CAPTURE', 'pcmC0D31c', 'state: RUNNING')), o)


def soft(kernel):
    # 音量の部品のない codec。録れたもののはじめの 40 ms は見ない (QEMU の codec には、前に鳴らした音の残りがある)
    up('-device intel-hda,id=hda -device hda-output,bus=hda.0,audiodev=w,mixer=off', kernel)
    direct(1, ['rw', 'mmap', 'pause'])
    x = heard()
    check('soft volume: 0 dB, the sound is whole', len(x) > 2.8 * 48000 and jumps(x[:45000], 500) == 0 and abs(level(x, 500, 0.4) - 16000 / 32768) < 0.001, (len(x), jumps(x[:45000], 500), level(x, 500, 0.4)))
    o = sh("""sudo ap -Sy > /dev/null 2>&1; sudo ap -S alsa-utils 2>&1 | tail -1
cd /tmp; for f in a b s; do fetch http://10.0.2.2:8000/$f.wav > $f.wav; done; amixer -c1 sget Master | tail -1""", 200)
    check('  Master is there', '255 [100%] [0.00dB] [on]' in o, o)
    for name, set_, want in (('-20 dB', '155 unmute', 0.05), ('-25.6 dB', '127 unmute', 0.5 * 10 ** -1.28), ('muted', '255 mute', 0), ('the lowest is silence', '0 unmute', 0)):
        n = len(heard())
        o = sh('cd /tmp; amixer -q -c1 sset Master %s; (sleep 0.5; /tmp/sndmon play /dev/snd/pcmC1D0p 500 1500 s32 48000 2 || /tmp/sndmon play /dev/snd/pcmC1D0p 500 1500 s16 48000 2) & %s; wait' % (set_, MON % (1500, 500, 1500, 'rw')))
        x, (_, _, _, a, _, r, j, _) = heard(n), said(o)
        v = level(x, 500, 0.6)
        check('  %s: it is heard so, and recorded whole' % name, abs(v - want) < 0.001 and abs(a - 0.5) < 0.01 and abs(r - 0.5) < 0.01 and j == 0, (v, want, o))
    n = len(heard())
    o = sh('cd /tmp; amixer -q -c1 sset Master 255 unmute; aplay -q -D hw:1 a.wav & sleep 1; amixer -q -c1 sset Master 195; wait; amixer -q -c1 sset Master 255')
    x = heard(n)
    v = [level(x, 300, t) for t in (0.3, 1.6)]
    check('  changed while it plays', abs(v[0] - 0.5) < 0.005 and abs(v[1] - 0.5 * 10 ** -0.6) < 0.005 and jumps(x[1920:int(1.9 * 48000)], 300) <= 2, (v, jumps(x[1920:], 300), o))
    n = len(heard())
    o = sh('cd /tmp; amixer -q -c1 sset Master 215; aplay -q -D default:1 a.wav & sleep 1; aplay -q -D default:1 b.wav & %s; wait' % (MON % (1200, 300, 1000, 'rw')))
    x = heard(n)
    v = [level(x, f, 1.4) for f in (300, 1000)]
    check('  dmix: two sounds', all(abs(k - 0.5 * 10 ** -0.4) < 0.01 for k in v) and abs(said(o)[3] - 0.5) < 0.02, (v, o))
    n = len(heard())
    o = sh('cd /tmp; amixer -q -c1 sset Master 235; aplay -v -D hw:1 --period-size=480 --buffer-size=960 a.wav 2>&1 | grep -iE "underrun|buffer_size"; echo rc $?')
    x = heard(n)
    check('  a small buffer (20 ms)', 'nderrun' in o or (jumps(x[1920:int(1.8 * 48000)], 300) == 0 and abs(level(x, 300, 1) - 0.5 * 10 ** -0.2) < 0.005), (jumps(x, 300), level(x, 300, 1), o))


def aarch64(kernel):
    compile('aarch64')
    tone('a.wav', 300, 2), tone('b.wav', 1000, 2), tone('s.wav', 500, 0.5)
    soft(kernel)
    up('-device ich9-intel-hda,id=hda -device hda-duplex,bus=hda.0,audiodev=w', kernel)
    direct(1, ['rw'])
    x = heard()
    check('hda-duplex: the sound is whole', len(x) > 0.94 * 48000 and jumps(x[:45000], 500) == 0, (len(x), jumps(x, 500)))

    up('-device intel-hda,id=hda -device hda-output,bus=hda.0,audiodev=w', kernel)
    direct(0, ['rw', 'mmap'])
    direct(1, ['rw', 'mmap', 'pause'])
    x = heard()
    check('the sound is whole', len(x) > 2.8 * 48000 and jumps(x[:45000], 500) == 0, (len(x), jumps(x, 500)))
    o = sh('''sudo ap -Sy > /dev/null 2>&1; sudo ap -S alsa-utils 2>&1 | tail -1
cd /tmp; for f in a b s; do fetch http://10.0.2.2:8000/$f.wav > $f.wav; done; aplay -l | grep 'card 1'; amixer -c1 sget Master | tail -1''', 200)
    check('aplay -l and amixer', 'card 1: Intel [HDA Intel], device 0' in o and '[-20.00dB] [on]' in o, o)

    n = len(heard())
    o = sh('cd /tmp; aplay -q -D default:1 a.wav & sleep 1; aplay -q -D default:1 b.wav; echo rc $?; wait')
    x = heard(n)
    both, one = [level(x, f, 1.4) for f in (300, 1000)], [level(x, f, 0.4) for f in (300, 1000)]
    check('dmix: two sounds at once', 'rc 0' in o and all(0.33 < v < 0.4 for v in both) and one[0] > 0.33 and one[1] < 0.01, (o, one, both))

    monitor()
    o = sh('cd /tmp; arecord -l | grep Monitor; aplay -q -D default:1 a.wav & sleep 0.3; aplay -q -D default:1 b.wav & %s; wait; arecord -q -D hw:0,31 -f S16_LE -r 48000 -c 2 -d 1 r.wav; echo rc $?; ls -l r.wav' % (MON % (1200, 300, 1000, 'rw')))
    n, ms, at, a, b, r, j, _ = said(o)
    check('record two sounds at once (dmix), and arecord', n == 57600 and all(0.48 < v < 0.52 for v in (a, b)) and 'rc 0' in o and '192044' in o and 'device 31' in o, o)

    n = len(heard())
    o = sh('''cd /tmp; for v in "74 unmute" 54 "54 mute"; do amixer -q -c1 sset Master $v; aplay -q -D hw:1 s.wav && echo "played $v"; done; amixer -q -c1 sset Master 54 unmute''')
    x = heard(n)
    k = len(x) / 48000 / 3
    v = [level(x, 500, i * k + 0.15) for i in range(3)]
    check('volume and mute', o.count('played') == 3 and abs(v[0] - 0.5) < 0.01 and abs(v[1] - 0.365) < 0.01 and v[2] < 0.001, (o, v))

    o = sh('''cd /tmp; aplay -q -D hw:1 a.wav & A=$!; sleep 0.5; aplay -q -D hw:1 s.wav; echo second $?; kill -9 $A; wait; cat /proc/asound/card1/pcm0p/sub0/status; aplay -q -D hw:1 s.wav; echo after $?''')
    check('busy, then free after kill -9', 'Resource busy' in o and 'second 1' in o and '\nclosed' in o and 'after 0' in o, o)
    o = sh('''cat '/proc/asound/card1/codec#0' | head -3; cat /proc/asound/devices''')
    check('/proc/asound', 'Codec: QEMU' in o and '[ 1- 0]: digital audio playback' in o, o)
    vm('stop')


def x86():
    spec = importlib.util.spec_from_file_location('x86vm', ROOT + '/test/x86-vm.py')
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    compile('x86_64')
    img = m.root(set(), [])
    shutil.copy(OUT + '/snd', m.out + '/root/t/snd-test')
    shutil.copy(OUT + '/sndmon', m.out + '/root/t/sndmon')
    root = m.out + '/root'
    open(root + '/t/todo.sh', 'w').write('''sudo mkdir -p /usr/lib/modules; sudo sh -c "echo aios-module snd_hda_intel > /usr/lib/modules/snd_hda_intel.ko"
sudo insmod /usr/lib/modules/snd_hda_intel.ko; cat /proc/asound/cards; sleep 1
for i in rw mmap pause; do /t/snd-test /dev/snd/pcmC0D0p 500 1000 $i; done
(sleep 0.5; /t/sndmon play /dev/snd/pcmC0D0p 500 2000 s16 48000 2) & /t/sndmon rec /dev/snd/pcmC0D31c 2000 500 1500 mmap; wait
/t/snd-test /dev/snd/pcmC0D0p 0 0 ring
''')
    subprocess.run([m.tool('mke2fs'), '-q', '-F', '-t', 'ext4', '-d', root, '-E', 'root_owner=0:0', img], check=True)
    if os.path.exists(REC):
        os.unlink(REC)
    accel = 'kvm' if os.access('/dev/kvm', os.W_OK) else 'tcg'
    o = subprocess.run(['qemu-system-x86_64', '-M', 'q35', '-accel', accel, '-cpu', 'max', '-smp', '4', '-m', '2G', '-nographic', '-no-reboot', '-kernel', m.kernel(),
                        '-append', 'console=ttyS0 init=/init', '-drive', 'if=none,id=d,format=raw,file=' + img, '-device', 'virtio-blk-pci,drive=d',
                        '-device', 'ich9-intel-hda,id=hda', '-device', 'hda-micro,bus=hda.0,audiodev=w', '-audiodev', 'wav,id=w,path=%s,out.frequency=48000,out.fixed-settings=on' % REC],
                       stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors='replace', timeout=600).stdout.replace('\r', '')
    open(OUT + '/x86.log', 'w').write(o)
    for i in ('rw', 'mmap', 'pause'):
        check('x86_64: ' + i, '\nok %s ' % i in o, o[-3000:] if i == 'rw' else 'see build/snd/x86.log')
    check('x86_64: the ring stays while it is mapped', '\nok ring' in o, 'see build/snd/x86.log')
    n, _, at, a, b, r, j, _ = said(o)
    check('x86_64: record what is playing', n == 96000 and at > 400 and abs(a - 0.5) < 0.01 and abs(r - 0.5) < 0.01 and b < 0.01 and j == 0, o[-2000:])
    x = heard()
    check('x86_64: the sound is whole', len(x) > 2.8 * 48000 and jumps(x[:45000], 500) == 0, (len(x), jumps(x, 500)))


if __name__ == '__main__':
    os.makedirs(OUT, exist_ok=True)
    x86() if '--x86' in sys.argv else aarch64([a for a in sys.argv[1:]])
    print('snd: %d failed' % fails)
    sys.exit(fails)
