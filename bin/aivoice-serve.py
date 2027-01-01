#!/usr/bin/env python3
# ほかの機械の aivoice の、声の元になる (鍵はこの機械に置いたまま): ssh HOST aivoice source とつなぎ、頼まれた文を声にして返す
#   bin/aivoice-serve.py HOST [CMD...]   CMD は、標準入力の文を、標準出力に声にするもの (既定 desktop/share/elevenlabs.sh)
#   リポジトリの .env の ELEVENLABS_... と、AIVOICE_ENV に書いたファイルの ELEVENLABS_... を、CMD の環境に入れる
#   切れたらつなぎなおす。Ctrl+C で終わる
import json, os, re, subprocess, sys, threading, time
from concurrent.futures import ThreadPoolExecutor

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def names(path):
    try:
        with open(path) as f:
            return {m[1]: m[2].strip('"\'') for m in re.finditer(r'^([A-Z_]+)=(.*?)\s*$', f.read(), re.M)}
    except OSError:
        return {}


def make(job, cmd, env, send, gone):
    """1 つの文を声にして、1 行ずつ番号をつけて返す。とめられたら、やめる。同時に頼みすぎだと断られたら (429)、少し待って、もう 1 度"""
    for wait in (0.3, 0.6, 1.2, 2.4, 0):
        if job['id'] in gone:
            return
        why = once(job, cmd, env, send, gone)
        if not wait or not why or '429' not in why:
            break
        time.sleep(wait)
    send({'id': job['id'], 'error': why} if why else {'id': job['id'], 'done': True})


def once(job, cmd, env, send, gone):
    """しくじったら、そのわけ"""
    t0, n = time.time(), 0
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env)
    p.stdin.write(job['text'].encode())
    p.stdin.close()
    first = None
    for l in p.stdout:
        if job['id'] in gone:
            p.kill()
            break
        if l.strip():
            first = first or time.time() - t0
            n += 1
            v = json.loads(l)
            send({'id': job['id'], 'audio_base64': v.get('audio_base64'), 'alignment': v.get('alignment')})
    why = p.stderr.read().decode(errors='replace').strip()
    bad = p.wait() and job['id'] not in gone
    print('%s  %d characters, first sound %.2f s, all %.2f s%s' % (time.strftime('%H:%M:%S'), len(job['text']), first or 0, time.time() - t0, '  ' + why if bad else ''), flush=True)
    return (why or 'exit %d' % p.returncode) if bad else None


def main():
    if len(sys.argv) < 2:
        sys.exit('usage: aivoice-serve.py HOST [CMD...]')
    host, cmd = sys.argv[1], sys.argv[2:] or ['sh', ROOT + '/desktop/share/elevenlabs.sh']
    here = names(ROOT + '/.env')
    more = {**names(os.path.expanduser(here.get('AIVOICE_ENV', ''))), **here}
    env = {**{k: v for k, v in more.items() if k.startswith('ELEVENLABS_')}, **os.environ}
    pool = ThreadPoolExecutor(2)
    while True:
        s = subprocess.Popen(['ssh', '-o', 'ServerAliveInterval=15', host, 'aivoice', 'source'], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        lock, gone = threading.Lock(), set()

        def send(v, to=s.stdin):
            with lock:
                try:
                    to.write(json.dumps(v, separators=(',', ':')).encode() + b'\n')
                    to.flush()
                except OSError:
                    pass

        for l in s.stdout:
            v = json.loads(l)
            if 'cancel' in v:
                gone.add(v['cancel'])
            else:
                pool.submit(make, v, cmd, env, send, gone)
        print('%s  %s: the connection ended (%d); again in 3 s' % (time.strftime('%H:%M:%S'), host, s.wait()), flush=True)
        time.sleep(3)


try:
    main()
except KeyboardInterrupt:
    pass
