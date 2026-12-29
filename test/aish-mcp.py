#!/usr/bin/env python3
# aish --mcp のテスト (test/aish.sh から): python3 test/aish-mcp.py AISH PLUGINS
#   run、長い出力を切って out で読む、job の新しい分だけ、edit と sed の答え、run が変えたファイル (changed) と undo、
#   つながったときの知らせ (aios health)、where の body、ツールのスキーマ (check)、
#   ビルドしなおしたときの入れかわり (相対パスの RC を読んでから cd しても、プラグインがそろう)
import base64, json, os, shutil, subprocess, sys, tempfile, time

aish, plugins = sys.argv[1], sys.argv[2]
work = tempfile.mkdtemp()
fails = []


def check(name, ok, detail=''):
    if not ok:
        fails.append(name)
        print('FAIL', name, detail[:400])


def alive(t, n):
    """プラグインが n 個、みな生きている (/etc/aishrc の aish-pick は数えない)"""
    n += '\n  pick ' in t
    return 'plugins %d/%d alive' % (n, n) in t


# 入れかわりをためすので、aish とプラグインはコピーを使う
os.makedirs(work + '/plug')
shutil.copy(aish, work + '/aish')
for p in ['aish-edit', 'aish-map', 'aish-wait', 'aish-fetch', 'aish-git']:
    shutil.copy(os.path.join(plugins, p), work + '/plug/' + p)
# 設定のまちがい (${x:?}) は、そこで設定を読むのをやめるだけ (はじめの run は動く)
open(work + '/my.rc', 'w').write('plugin aish-edit\nplugin aish-map\nplugin aish-wait\n: ${nope:?in my.rc}\n')
os.makedirs(work + '/home')
# /etc/aishrc のあるところ (aios) では、そこに書いてある aish-pick も。git は aios (x86_64) では /opt/c/bin
if os.path.exists(os.path.join(plugins, 'aish-pick')):
    shutil.copy(os.path.join(plugins, 'aish-pick'), work + '/plug/aish-pick')
env = {'PATH': '/usr/bin:/bin:/opt/c/bin', 'HOME': work + '/home', 'AISH_PLUGIN_PATH': work + '/plug', 'AISH_MCP_MAX_KEEP': '4'}
p = subprocess.Popen([work + '/aish', '--mcp', 'my.rc'], cwd=work, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env)
notes = []


def send(o):
    p.stdin.write(json.dumps(o) + '\n')
    p.stdin.flush()


def recv():
    while True:
        m = json.loads(p.stdout.readline())
        if 'id' in m:
            return m
        notes.append(m.get('method'))


ids = iter(range(1, 10000))
send({'jsonrpc': '2.0', 'id': next(ids), 'method': 'initialize', 'params': {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': 't', 'version': '0'}}})
init = recv()['result']
check('initialize listChanged', init['capabilities']['tools'].get('listChanged') is True, str(init))


def tool(name, args):
    send({'jsonrpc': '2.0', 'id': next(ids), 'method': 'tools/call', 'params': {'name': name, 'arguments': args}})
    return recv()['result']['content'][0]['text']


send({'jsonrpc': '2.0', 'id': next(ids), 'method': 'tools/list'})
tools = {t['name']: t for t in recv()['result']['tools']}
for want in ['run', 'job', 'out', 'check', 'read', 'edit', 'sed', 'grep', 'where', 'wait']:
    check('tool ' + want, want in tools)
check('sed schema has properties', 'pattern' in tools.get('sed', {}).get('inputSchema', {}).get('properties', {}), json.dumps(tools.get('sed')))

t = tool('check', {})
check('check ok', '"ok":true' in t, t)

t = tool('run', {'cmd': 'echo hi; a=(x y z); echo ${a[0]}'})
check('run', t.startswith('hi\nx\n'), t)

t = tool('run', {'cmd': 'echo ran > %s/ran' % work, 'timeout': 5})
check('unknown argument', 'unknown argument timeout' in t and 'timeout_ms' in t and not os.path.exists(work + '/ran'), t)

t = tool('run', {'cmd': 'seq 1 30000'})
check('long output is cut', 'lines,' in t and 'out_id' in t and len(t) < 14000, t[:300])
oid = json.loads(t.strip().splitlines()[-1])['out_id']
t = tool('out', {'id': oid, 'grep': '15000'})
check('out grep', t.startswith('15000: 15000\n'), t)
t = tool('out', {'id': oid, 'from': 20000, 'to': 20001})
check('out range', t.startswith('20000: 20000\n20001: 20001\n'), t)

t = tool('run', {'cmd': 'for i in 1 2 3; do echo s$i; sleep 0.5; done', 'bg': True})
job = json.loads(t)['job']
t1 = tool('job', {'id': job, 'wait_ms': 700})
t2 = tool('job', {'id': job, 'wait_ms': 5000})
check('job only new output', 's1' in t1 and 's1' not in t2 and 's3' in t2 and 'shown_before' in t2, t1 + ' / ' + t2)
# シェルごと終わるはずのもの (exit、${x:?}、set -u、exec のしくじり) は、その run だけをやめる。つぎの run も同じシェル
t = tool('run', {'cmd': 'kept=1; f() { exit 5; }; f; echo no'})
check('exit ends the run only', '"status":5' in t and 'no\n' not in t, t)
t = tool('run', {'cmd': 'f() { echo ${nope:?missing}; }; for i in 1 2; do f; done; echo no'})
check('a bad expansion ends the run only', 'nope: missing' in t and t.count('missing') == 1 and 'no\n' not in t, t)
t = tool('run', {'cmd': 'exec /nosuch; echo $? $kept'})
check('a failed exec goes on', '127 1\n' in t, t)
# 出力が大きすぎるもの (上限は、ここでは 4 MiB) は止める: run、job、run のあとも残るうしろのもの
t0 = time.time()
t = tool('run', {'cmd': 'yes; echo no'})
check('too much output: run', 'more than 4 MiB' in t and '"status":124' in t and 'timeout' not in t and time.time() - t0 < 20, t[-300:])
job = json.loads(tool('run', {'cmd': 'yes', 'bg': True}))['job']
t = tool('job', {'id': job, 'wait_ms': 20000})
check('too much output: job', 'more than 4 MiB' in t and '"done":true' in t, t[-300:])
t = tool('run', {'cmd': 'yes 2> /dev/null & echo $!'})
left = '/proc/%d' % int(t.split()[0])
end = time.time() + 20
while os.path.exists(left) and ') Z' not in open(left + '/stat').read() and time.time() < end:
    time.sleep(0.2)
check('too much output: left behind', time.time() < end, t)
# UTF-8 でない名前と出力
t = tool('run', {'cmd': "cd %s; f=$(printf 'n\\351'); echo in > \"$f\"; cat n?; for i in n?; do [ -e \"$i\" ] && echo there; done; rm n?; cd - > /dev/null" % work})
check('a name that is not UTF-8', t.startswith('in\nthere\n'), t)
# run の中の plugin NAME でツールが増えたら tools/list_changed を知らせる (答えのあとなので、次の答えまでに notes に入る)
n0 = notes.count('notifications/tools/list_changed')
# PATH のはじめに、review のための、にせの claude の置き場 (プラグインの環境は、起こされたときのもの)
tool('run', {'cmd': 'export PATH=%s/fake:$PATH AISH_REVIEW_GAP_MS=100; plugin aish-fetch; plugin aish-git' % work})
tool('check', {})
check('plugin load notifies', notes.count('notifications/tools/list_changed') == n0 + 1, str(notes))
# fetch: file と file:// の url。JSON の道 (path) と fields (配列の 1 つずつを 1 行に)
open(work + '/d.json', 'w').write(json.dumps({'runs': [{'name': 'unix', 'status': 'ok'}, {'name': 'pkg', 'status': 'queued'}]}))
t = tool('fetch', {'file': work + '/d.json', 'path': '.runs', 'fields': ['name', 'status']})
check('fetch fields', t.startswith('name=unix  status=ok\nname=pkg  status=queued\n'), t)
t = tool('fetch', {'url': 'file://' + work + '/d.json', 'path': '.runs[-1].name'})
check('fetch url path', t.startswith('pkg\n'), t)
# git: remote との進み、push していないコミットを、設定とちがう人がコミットしたら problems に (署名はしない設定で)
subprocess.run('git init -q --bare r.git && git clone -q r.git w 2>/dev/null && cd w && git config user.name ai && git config user.email ai@x '
               '&& git config commit.gpgsign false && git config user.signingkey "" && echo a > a && git add a && git commit -q -m one '
               '&& git branch -q -m main && git push -q origin main 2>/dev/null && echo b > b && git add b && git -c user.email=c@x commit -q -m two',
               shell=True, cwd=work, check=True)
t = tool('git', {'dir': work + '/w'})
check('git state', 'ahead 1' in t and 'not pushed (1)' in t and 'committed by ai <c@x>' in t and '"ok":false' in t, t)
# review: にせの claude (見る人は 1 つずつ候補を出し、確かめる人は 1 つ目を本物、残りをまちがいに) で、はじめから答えまで。
# 見せる写しは、変更のあとのソース (新しいファイルも、.git はなし)。リポジトリには何も書かない。同じ変更の 2 度目は、聞かずに同じ答え
os.makedirs(work + '/fake')
open(work + '/fake/claude', 'w').write(r'''#!/usr/bin/env python3
import json, os, sys, time
a = sys.argv
sys_md, ask = open(a[a.index('--system-prompt-file') + 1]).read(), sys.stdin.read()
log = os.path.dirname(os.path.abspath(__file__)) + '/log'
open(log, 'a').write(json.dumps({'src': sorted(os.listdir('.')), 'b': open('b').read(), 'sys': sys_md, 'ask': ask, 'usd': a[a.index('--max-budget-usd') + 1]}) + '\n')
f = {'path': 'b', 'line': 1, 'severity': 'Low', 'title': 'T', 'how': 'H', 'what': 'W', 'proof': 'b:1'}
if '# 候補' in ask:
    n = ask.count('\n## ')
    fs = [dict(f, real=i == 0, severity='High', title='J%d' % i, fix='F', why='' if i == 0 else 'guarded') for i in range(n)]
elif 'BROKEN' in ask:
    sys.exit('no quota')
else:
    time.sleep(1)
    fs = [f]
print(json.dumps({'subtype': 'success', 'total_cost_usd': 0.25, 'structured_output': {'findings': fs}}))
''')
os.chmod(work + '/fake/claude', 0o755)
for n, body in {'look/one.md': 'LOOK-ONE', 'look/two.md': 'LOOK-TWO', 'about.md': 'ABOUT', 'judge.md': 'SEVERITY', 'rules/b.md': 'paths: b\nRULE-B', 'rules/z.md': 'paths: z/\nRULE-Z'}.items():
    os.makedirs(os.path.dirname(work + '/w/test/review/' + n), exist_ok=True)
    open(work + '/w/test/review/' + n, 'w').write(body + '\n')
subprocess.run('git add test && git -c user.email=ai@x commit -q -m papers && echo B2 > b && echo new > c', shell=True, cwd=work + '/w', check=True)
state = lambda: subprocess.run('git status --porcelain -uall; git count-objects -v; sha256sum .git/index', shell=True, cwd=work + '/w', capture_output=True, text=True).stdout
before = state()
t = tool('review', {'dir': work + '/w', 'usd': 6, 'wait_ms': 100})
check('review goes on in the back', '"running":true' in t and 'work uncommitted changes (with new files: c)' in t and 'rules: b' in t, t)
open(work + '/w/b', 'w').write('B3\n')
t = tool('review', {'dir': work + '/w'})
check('review answer', '1 finding(s), 1 dropped as wrong' in t and '1 [High] b:1: J0\n    how: H\n    then: W\n    fix: F\n- dropped b:1: J1 (guarded)' in t and '"ok":false' in t and '$0.75' in t, t)
seen = [json.loads(l) for l in open(work + '/fake/log')]
check('review shows the change as it was, and the rules it hits', len(seen) == 3 and all(x['src'] == ['a', 'b', 'c', 'test'] and x['b'] == 'B2\n' and 'RULE-B' in x['sys'] and 'RULE-Z' not in x['sys'] and '+B2' in x['sys'] and x['usd'] == '2.00' for x in seen)
      and 'SEVERITY' in seen[2]['ask'] and 'ABOUT' not in str(seen), str(seen))
open(work + '/w/b', 'w').write('B2\n')
t = tool('review', {'dir': work + '/w', 'usd': 6})
check('review keeps the answer', 'saved answer' in t and 'J0' in t and len(open(work + '/fake/log').readlines()) == 3, t)
check('review writes nothing in the repository', state() == before, before + state())
open(work + '/w/test/review/look/two.md', 'w').write('BROKEN\n')
t = tool('review', {'dir': work + '/w', 'commit': 'HEAD~1'})
check('review says what was not reviewed', '! look two: claude gave no JSON: no quota' in t and 'not everything was reviewed' in t and '"ok":false' in t, t)
t = tool('review', {'dir': work + '/w', 'commit': 'nope'})
check('review of no commit', 'nope: no such commit' in t, t)
subprocess.run('git checkout -q . && rm c', shell=True, cwd=work + '/w', check=True)
# 終わったジョブは、job で見るまで、ほかのツールの答えに 1 度だけ jobs_done で添える
t = tool('run', {'cmd': 'sleep 0.2; echo zz', 'bg': True})
job = json.loads(t)['job']
time.sleep(0.6)
t1 = tool('run', {'cmd': 'true'})
t2 = tool('run', {'cmd': 'true'})
t3 = tool('job', {'id': job})
check('jobs_done once', ('job %d ended (status 0' % job) in t1 and 'jobs_done' not in t2 and 'zz' in t3, t1 + ' / ' + t2 + ' / ' + t3)

f = work + '/a.txt'
open(f, 'w').write('one\ntwo\nthree\nfour\n')
t = tool('edit', {'path': f, 'old': 'two', 'new': 'TWO'})
check('edit shows lines', '2\tTWO' in t and '"lines":[2]' in t, t)
# ぴったりでない old: 字下げのちがい、... のあいだ。1 つに決まらなければ、どこが似ているか
g = work + '/g.rs'
open(g, 'w').write('fn a() {\n    if x {\n        one();\n    }\n}\n\nfn b() {\n    one();\n}\n')
t = tool('edit', {'path': g, 'edits': [{'old': 'if x {\n    one();\n}', 'new': 'if y {\n    two();\n}'}, {'old': 'fn b() {\n...\n}\n', 'new': 'fn c() {}\n'}]})
check('edit: another indentation, and a gap', 'indented by +4, as in the file; ... was line 8' in t and open(g).read() == 'fn a() {\n    if y {\n        two();\n    }\n}\n\nfn c() {}\n', t)
t = tool('edit', {'path': g, 'old': 'if yy {\n', 'new': 'x'})
check('edit: the nearest lines', 'old not found: nearest, line 2:\\n2\\t    if y {' in t, t)
t = tool('sed', {'path': f, 'pattern': 'four', 'replace': 'FOUR', 'count': 1})
check('sed shows lines', '4\tFOUR' in t, t)
# read の paths: ファイルごとに path と残り (lines や error) の 1 行、そのあと中身 (JSON の文字列の \n \t にしない)
t = tool('read', {'paths': [f + ':1-2', work + '/none.txt']})
check('read paths', t.startswith(f + ' {"lines":4}\n     1\tone\n     2\tTWO\n' + work + '/none.txt {"error":'), t)

# run が変えたファイル: changed に出て、undo で run の前に (コミットしていない変更、知らないファイル、mode、リンクも)
def sh(c):
    return subprocess.run(c, shell=True, cwd=work + '/g', check=True, capture_output=True, text=True).stdout


def tree():
    return sh('git status --porcelain -uall; find . -path ./.git -prune -o -type f -printf "%p %m " -exec cat {} \\; -o -type l -printf "%p -> %l\\n" | sort')


os.mkdir(work + '/g')
sh('git init -q; git config user.name a; git config user.email a@x; git config commit.gpgsign false; mkdir d; echo one > a; echo two > "b c"; '
   'echo three > d/e; ln -s a l; echo ign > .gitignore; echo keep > ign; git add .; git commit -qm one')
tool('run', {'cmd': 'cd ' + work + '/g'})
check('changed: nothing', 'changed' not in tool('run', {'cmd': 'cat a; touch d/e; echo z > ign'}))
sh('echo keep > ign')
for name, before, cmd, want in [
    ('edited and removed', '', 'echo x >> a; sed -i s/two/2/ "b c"; rm -r d l', ['M a', 'M b c', 'D d/e', 'D l']),
    ('created', '', 'mkdir -p n/m; echo 1 > n/m/f; echo 2 > g', ['A g', 'A n/m/f']),
    ('uncommitted work thrown away', 'echo work >> a; echo new > u', 'git checkout -- . && git clean -fdq', ['M a', 'D u']),
    ('mode and links', '', 'chmod +x a; ln -sf d/e l; rm "b c"; ln -s /etc/passwd "b c"', ['M a', 'M b c', 'M l']),
    ('moved', 'echo q > u', 'mv a z; mv u v', ['D a', 'D u', 'A v', 'A z']),
    ('from another directory', '', 'cd /; cd %s/g && echo 1 > a' % work, ['M a']),
]:
    if before:
        sh(before)
    was = tree()
    t = tool('run', {'cmd': cmd})
    check('changed: ' + name, json.loads(t.strip().splitlines()[-1]).get('changed') == want, t)
    u = tool('undo', {})
    check('  and undone', tree() == was, u + tree())
    sh('git reset -q --hard; git clean -fdq')
check('changed: a commit keeps the files', 'changed' not in tool('run', {'cmd': 'echo x >> a'}).replace('"changed":["M a"]', '') and '"head":"' in (t := tool('run', {'cmd': 'git commit -qam two'})) and 'changed' not in t, t)
# 外から持ってきたファイルは消さない (消すと、なくなる)。run のあとで変わったものは残し、パスを言えば戻す
open(work + '/precious', 'w').write('p')
time.sleep(0.1)
tool('run', {'cmd': 'mv ../precious in; echo 1 > a; echo 2 > "b c"'})
open(work + '/g/a', 'a').write('later\n')
t = tool('undo', {})
check('undo leaves what it cannot give back', '"restored":["b c"]' in t and 'changed again' in t and 'did not create it' in t and os.path.exists(work + '/g/in') and 'later' in open(work + '/g/a').read(), t)
t = tool('undo', {'path': 'a'})
check('  and restores it when told', '"restored":["a"]' in t and open(work + '/g/a').read() == 'one\nx\n', t)
# edit と run をまぜて、新しいほうから 1 つずつ
sh('git checkout -q .')
tool('edit', {'path': 'a', 'old': 'one', 'new': 'ONE'})
tool('run', {'cmd': 'sed -i s/ONE/two/ a'})
tool('undo', {})
one = open(work + '/g/a').read()
tool('undo', {})
check('undo walks back through run and edit', one == 'ONE\nx\n' and open(work + '/g/a').read() == 'one\nx\n', one)
tool('run', {'cmd': 'cd ' + work})

# word: 単語ぴったり (rg でも aish の中のものでも)
open(work + '/w.txt', 'w').write('a tool\ntools\ntool_once\n')
t = tool('grep', {'pattern': 'tool', 'path': work + '/w.txt', 'word': True})
check('grep word', '"count":1' in t and 'tools' not in t, t)

# where の body: 定義の中身 ('{' の文字や文字列の中のかっこはかぞえない)
open(work + '/m.rs', 'w').write('fn other() {}\n\nfn target(x: char) -> bool {\n    let s = "}";\n    x == \'{\'\n}\nfn after() {}\n')
t = tool('where', {'name': 'target', 'path': work, 'body': True})
check('where body', 'needs rg' in t or '5\t    x == ' in t and '6\t}' in t and 'after' not in t, t)
# where の path はファイルでもよい (前は rg がファイルの中から始められず、rg がないと言った)
t = tool('where', {'name': 'target', 'path': work + '/m.rs'})
check('where file', 'needs rg' in t or t.startswith('m.rs:3 fn target'), t)

# tool: プラグインのツールをシェルから (パイプの中、$(...) からも)
t = tool('run', {'cmd': 'tool read path=a.txt limit=1; tool read \'{"path":"a.txt","offset":2,"limit":1}\' | cat; x=$(tool read path=a.txt limit=1); echo "[$x]" | head -1; tool nosuch; echo st=$?'})
check('tool builtin', t.startswith('     1\tone\n     2\tTWO\n[     1\tone]\nst=1\n'), t)

# ビルドしなおし (新しい i-node) → 次のツールで入れかわる。cd したあとでも RC (相対パス) は読める
tool('run', {'cmd': 'cd /tmp'})
# 終わっても job で読んでいないジョブがあるあいだは、入れかわらない (入れかわるとその出力がなくなる)
t = tool('run', {'cmd': 'echo kept', 'bg': True})
held = json.loads(t)['job']
shutil.copy(work + '/plug/aish-edit', work + '/plug/n')
os.rename(work + '/plug/n', work + '/plug/aish-edit')
time.sleep(2.5)
t = tool('read', {'path': f, 'limit': 1})
check('reload waits for an unread job', 'reloaded' not in t and 'jobs_done' in t, t)
t = tool('job', {'id': held})
check('unread job kept', 'kept' in t, t)
t = tool('read', {'path': f, 'limit': 1})
check('reload', 'reloaded' in t and 'only' not in t, t)
check('reload notifies', 'notifications/tools/list_changed' in notes, str(notes))
t = tool('check', {})
# 設定の 3 つと、run の中の plugin で読んだ aish-fetch と aish-git も
check('reload keeps plugins', alive(t, 5) and 'fetch' in t and 'git' in t, t)
t = tool('run', {'cmd': 'pwd; a=(x y); echo ${a[0]}'})
check('reload keeps dir and rc', t.startswith('/tmp\nx\n'), t)
# パッケージを外した: 止まったとは言わず、なくなったと 1 度だけ
os.remove(work + '/plug/aish-fetch')
shutil.copy(work + '/plug/aish-edit', work + '/plug/n')
os.rename(work + '/plug/n', work + '/plug/aish-edit')
time.sleep(2.5)
t = tool('read', {'path': f, 'limit': 1})
check('a plugin was uninstalled', 'no longer installed: aish-fetch' in t and 'only' not in t, t)
t = tool('check', {})
check('  and is forgotten', alive(t, 4) and 'stopped' not in t, t)

p.stdin.close()
p.wait(timeout=10)

# ツールのスキーマ: PLUGINS のプラグインをみな読み、どのツールも説明があり、スキーマは object で (SDK が JSON に
# できなかったものは invalid がつく)、required は properties にあり、どの引数にも型 (array なら items) と説明が
# ある (dir はのぞく。AI は説明を読んで引数を決めるので)
names = sorted(n for n in os.listdir(plugins) if n.startswith('aish-') and '.' not in n and os.access(os.path.join(plugins, n), os.X_OK))
open(work + '/all.rc', 'w').write(''.join('plugin %s\n' % n for n in names))
# aios のかわり: つながったとき、health の warn と crit だけが instructions に出る
os.makedirs(work + '/aios')
open(work + '/aios/aios', 'w').write('''#!/bin/sh
echo '{"status": "crit", "checks": [{"name": "disk", "status": "ok", "what": "fine"}, {"name": "service", "status": "crit", "what": "sshd failed", "hint": "aios get service.sshd"}]}'
exit 2
''')
os.chmod(work + '/aios/aios', 0o755)
q = subprocess.Popen([aish, '--mcp', work + '/all.rc'], cwd=work, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=dict(env, AISH_PLUGIN_PATH=plugins, PATH=work + '/aios:' + env['PATH']))


def ask(i, method, params):
    q.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': i, 'method': method, 'params': params}) + '\n')
    q.stdin.flush()
    while True:
        m = json.loads(q.stdout.readline())
        if m.get('id') == i:
            return m


said = ask(1, 'initialize', {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': 't', 'version': '0'}})['result']['instructions']
check('instructions: what is wrong now', '- crit service: sshd failed → aios get service.sshd' in said and 'fine' not in said and len(said) <= 2048, said)
every = ask(2, 'tools/list', {})['result']['tools']
# 見るだけのもの (readOnlyHint): 変えるものと、長く待つものにはつかない
ro = {t['name'] for t in every if t.get('annotations', {}).get('readOnlyHint')}
check('read-only tools', {'read', 'grep', 'out', 'check', 'where', 'health', 'git'} <= ro and not ro & {'run', 'job', 'edit', 'write', 'undo', 'do', 'wait', 'ci', 'ship', 'review', 'vm', 'pkg_push'}, str(sorted(ro)))
TYPES = {'string', 'integer', 'number', 'boolean', 'array', 'object'}
bad = []
for t in every:
    sc, n = t.get('inputSchema', {}), t['name']
    if not t.get('description'):
        bad.append(n + ': no description')
    if sc.get('type') != 'object' or 'invalid' in sc:
        bad.append(n + ': schema ' + json.dumps(sc)[:100])

    def props_ok(where, sc):
        props = sc.get('properties', {})
        bad.extend('%s: required %s is not a property' % (where, r) for r in sc.get('required', []) if r not in props)
        for k, v in props.items():
            if v.get('type') not in TYPES or (v.get('type') == 'array' and 'items' not in v):
                bad.append('%s.%s: type %s' % (where, k, v.get('type')))
            if not v.get('description') and k != 'dir':
                bad.append('%s.%s: no description' % (where, k))
            # 配列の中のオブジェクト (edit の edits、sed の subs) の引数も
            if v.get('type') == 'array' and v['items'].get('type') == 'object':
                props_ok('%s.%s[]' % (where, k), v['items'])
    props_ok(n, sc)
check('tool schemas (%d tools from %d plugins)' % (len(every), len(names)), len(every) > 40 and not bad, '; '.join(bad))
q.stdin.close()
q.wait(timeout=10)

# 遅いディスクから起きるプラグイン: hello の答えは、ふつうの答え (3 秒) より長く待つ
open(work + '/plug/aish-slow', 'w').write('''#!/bin/sh
read l
sleep 4
echo '{"name": "slow", "tools": [{"name": "slow_one", "description": "d", "inputSchema": {"type": "object", "properties": {}}}]}'
while read l; do echo '{}'; done
''')
os.chmod(work + '/plug/aish-slow', 0o755)
open(work + '/slow.rc', 'w').write('plugin aish-slow\n')
q = subprocess.Popen([aish, '--mcp', work + '/slow.rc'], cwd=work, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env)
ask(1, 'initialize', {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': 't', 'version': '0'}})
got = [t['name'] for t in ask(2, 'tools/list', {})['result']['tools']]
q.stdin.close()
q.wait(timeout=10)
check('a plugin that takes 4 s to start', 'slow_one' in got, str(got) + q.stderr.read())
# 部屋 (ツール room): aibox のかわりに、rooms/NAME をホームにして aish を起こすもの。ツールが部屋の中で動き、cd が残る
os.makedirs(work + '/bin')
os.makedirs(work + '/rooms/den/sub')
os.symlink(work + '/aish', work + '/bin/aish')
open(work + '/bin/aibox', 'w').write('''#!/bin/sh
[ "$1" = ls ] && { echo "  den  running"; exit; }
cd "%s/rooms/$2" 2> /dev/null || { echo "aibox: no such room: $2" >&2; exit 1; }
shift 3
HOME=$PWD exec "$@"
''' % work)
os.chmod(work + '/bin/aibox', 0o755)
open(work + '/rooms/den/in', 'w').write('here\n')
# 声と知らせのツール (ここでは試しの notify) は、部屋を選んでいても外のプラグインで動く
open(work + '/plug/aish-desk', 'w').write('''#!/bin/sh
read l
echo '{"name": "desk", "tools": [{"name": "notify", "description": "d", "inputSchema": {"type": "object", "properties": {}}}]}'
while read l; do echo "{\\"at\\": \\"$(pwd)\\", \\"image\\": \\"$(pwd)/pic.png\\"}"; done
''')
open(work + '/pic.png', 'wb').write(bytes(range(256)))
os.chmod(work + '/plug/aish-desk', 0o755)
open(work + '/room.rc', 'w').write('plugin aish-edit\nplugin aish-map\nplugin aish-wait\nplugin aish-desk\n')
q = subprocess.Popen([work + '/aish', '--mcp', '--json', work + '/room.rc'], cwd=work, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=dict(env, PATH=work + '/bin:' + env['PATH']))
n = iter(range(2, 1000))
do = lambda tool, /, **a: ask(next(n), 'tools/call', {'name': tool, 'arguments': a})['result']['structuredContent']
ask(1, 'initialize', {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': 't', 'version': '0'}})
den = os.path.realpath(work) + '/rooms/den'
r = do('room')
check('no room yet', r.get('room') == 'outside' and 'den' in r.get('text', ''), str(r))
r = do('room', name='nosuch')
check('  no such room', 'no such room' in r.get('error', '') and do('room').get('room') == 'outside', str(r))
do('run', cmd='cd /')
r = do('room', name='den')
check('go into a room', r.get('room') == 'den' and os.path.realpath(r.get('pwd', '')) == den, str(r))
check('  notify is not said to be missing there', 'notify' not in r.get('not_there', []), str(r))
r = do('notify')
check('  notify runs outside', os.path.realpath(r.get('at', '')) == os.path.realpath(work), str(r))
c = ask(next(n), 'tools/call', {'name': 'notify', 'arguments': {}})['result']['content']
check('  the picture an answer names comes with it', [x['type'] for x in c] == ['text', 'image'] and c[1]['mimeType'] == 'image/png' and base64.b64decode(c[1]['data']) == bytes(range(256)), str(c))
os.remove(work + '/pic.png')
c = ask(next(n), 'tools/call', {'name': 'notify', 'arguments': {}})['result']['content']
check('    or not, when it is not there', [x['type'] for x in c] == ['text'], str(c))
r = do('run', cmd='cat in; cd sub; X=1')
check('  run there', r.get('out') == 'here\n' and r.get('room') == 'den' and r.get('pwd', '').endswith('/den/sub'), str(r))
r = do('run', cmd='echo $X; pwd')
check('  in the same shell', r.get('out', '').startswith('1\n') and r['out'].rstrip().endswith('/den/sub'), str(r))
os.utime(work + '/aish', (time.time() + 5, time.time() + 5))
r = do('run', cmd='pwd')
r = do('run', cmd='pwd')
check('  still there after a new build', r.get('out', '').rstrip().endswith('/den/sub') and r.get('room') == 'den', str(r))
r = do('run', cmd='kill -9 $PPID; kill -9 $$')
check('  the room stopped', 'half done' in r.get('error', ''), str(r))
r = do('run', cmd='pwd')
check('    and the next call starts it again, in the same place', r.get('out', '').rstrip().endswith('/den/sub'), str(r))
r = do('room', name='outside')
check('outside again', r.get('room') == 'outside' and do('run', cmd='pwd').get('out') == '/\n', str(r))
r = do('room', name='den')
check('  and back, where it was', r.get('pwd', '').endswith('/den/sub'), str(r))
q.stdin.close()
q.wait(timeout=10)
shutil.rmtree(work, ignore_errors=True)
print('mcp: %d failed%s' % (len(fails), (' (' + ', '.join(fails) + ')') if fails else ''))
sys.exit(1 if fails else 0)
