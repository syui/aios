#!/usr/bin/env python3
# bin/aivoice-serve.py の読みかえ (TTS_READINGS): 声にする字と、もとの字に戻した時刻。声は作らず、ネットにも行かない
import importlib.util, json, os, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location('serve', ROOT + '/bin/aivoice-serve.py')
serve = importlib.util.module_from_spec(spec)
spec.loader.exec_module(serve)

# 来た文を 3 字ずつ、1 字 0.1 秒の声にする代わりのもの
FAKE = '''
import sys, json
t = sys.stdin.read()
for i in range(0, len(t), 3):
    c = list(t[i:i + 3])
    print(json.dumps({"audio_base64": "AAAA", "alignment": {"characters": c, "character_start_times_seconds": [round((i + k) / 10, 1) for k in range(len(c))],
                      "character_end_times_seconds": [round((i + k + 1) / 10, 1) for k in range(len(c))]}}))
'''
bad = 0


def check(what, ok):
    global bad
    bad += not ok
    print('ok  ' if ok else 'FAIL', what)


def run(text, table):
    out = []
    why = serve.once({'id': 1, 'text': text}, [sys.executable, '-c', FAKE], {**os.environ, 'TTS_READINGS': table}, out.append, set())
    a = [v['alignment'] for v in out if v['alignment']]
    chars = [c for x in a for c in zip(x['characters'], x['character_start_times_seconds'], x['character_end_times_seconds'])]
    return why, len(out), chars


TABLE = 'hoshi=ほし, 大空 = おおぞら,bad,=x,y='
said = lambda t: ''.join(c for c, _ in serve.read(t, TABLE) or [(t, t)])
check('the word is replaced, in any case of its letters', said('Hoshi と大空') == 'ほし とおおぞら')
check('nothing to replace: the sentence as it is', serve.read('こんにちは bad y', TABLE) is None and serve.read('あ', '') is None)
for t in ('Hoshiだよ。', '大空は、hoshi', 'hoshi大空hoshi', 'あhoshi'):
    why, n, chars = run(t, TABLE)
    times = [x for _, a, b in chars for x in (a, b)]
    check('%s: the times come back with its own letters' % t, not why and ''.join(c for c, *_ in chars) == t and times == sorted(times))
    check('%s: the sound of every line is passed on' % t, n == -(-len(said(t)) // 3))
check('without a table the times are untouched', ''.join(c for c, *_ in run('hoshi\nだよ', '')[2]) == 'hoshi\nだよ')
print('%d failed' % bad)
sys.exit(bad > 0)
