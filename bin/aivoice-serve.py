#!/usr/bin/env python3
# ほかの機械の aivoice の、声の元になる (鍵はこの機械に置いたまま): ssh HOST aivoice source とつなぎ、頼まれた文を声にして返す
#   bin/aivoice-serve.py HOST [CMD...]   CMD は、標準入力の文を、標準出力に声にするもの (既定 desktop/share/elevenlabs.sh)
#   リポジトリの .env の ELEVENLABS_... と、AIVOICE_ENV に書いたファイルの ELEVENLABS_... を、CMD の環境に入れる
#   TTS_READINGS (同じ所に。name=よみ,other=よみ) の語は、読みにかえて声にする。字の時刻は、もとの字のものにして返す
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


def read(text, table):
    """読みにかえた文を、(声にする字, もとの字) の並びで。かえるものがなければ None"""
    pairs = [[x.strip() for x in p.split('=', 1)] for p in table.split(',') if '=' in p]
    pairs = [p for p in pairs if p[0] and p[1]]
    out, at = [], 0
    for m in re.finditer('|'.join('(%s)' % re.escape(k) for k, _ in pairs), text, re.I) if pairs else ():
        out += [(c, c) for c in text[at:m.start()]]
        to, n = pairs[m.lastindex - 1][1], len(m[0])
        # もとの字を、読みの長さに割りふる
        out += [(c, m[0][i * n // len(to):(i + 1) * n // len(to)]) for i, c in enumerate(to)]
        at = m.end()
    return out + [(c, c) for c in text[at:]] if out or at else None


def back(a, said):
    """読みの字の時刻 a を、もとの字のものに。said は、まだ来ていない字で、来たぶんを減らす"""
    keep = []
    for c, *t in zip(a['characters'], a['character_start_times_seconds'], a['character_end_times_seconds']):
        if said and (said[0][0] == c or c.isspace()):
            c = said.pop(0)[1]
        if c:
            keep.append((c, *t))
    return dict(zip(('characters', 'character_start_times_seconds', 'character_end_times_seconds'), map(list, zip(*keep)))) if keep else None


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
    said = read(job['text'], env.get('TTS_READINGS', ''))
    p.stdin.write((''.join(c for c, _ in said) if said else job['text']).encode())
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
            a = v.get('alignment')
            send({'id': job['id'], 'audio_base64': v.get('audio_base64'), 'alignment': back(a, said) if a and said else a})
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
    env = {**{k: v for k, v in more.items() if k.startswith('ELEVENLABS_') or k == 'TTS_READINGS'}, **os.environ}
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


if __name__ == '__main__':
    try:
        main()
    except KeyboardInterrupt:
        pass
