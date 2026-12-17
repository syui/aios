#!/usr/bin/env python3
# カーネルの関数 1 つが使うスタックの大きさを見る (Linux の CONFIG_FRAME_WARN のかわり)。LIMIT をこえたら FAIL
#   test/framesize.py [ELF]      既定は cargo build したもの (target/) か、パッケージを作ったときのもの (build/makepkg/) の新しいほう
# カーネルのスタックは 16 KiB で、呼び出しの並びで足しあわさる。大きな構造体を値で渡すと、写しが関数ごとにのって、ビルドの
# しかたが少し違うだけであふれる (uhid がそうだった)。配列はヒープに置く (Box か Vec)
import glob, os, re, shutil, subprocess, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LIMIT = 4096
# 大きくてよいもの: 起動のとき 1 度だけ (浅いところで)、例外の入口 (足しているのは、あふれの調べのずれ)、
# 並べかえ (core の 4 KiB の置き場。いちばん深いところで使う)、/proc/ai/stack
ALLOW = r'^aios::net::init\b|^aios::kalloc::init\b|^vectors|::driftsort_main::<|^aios::aiproc::ai_stack\b'

T = 'target/aarch64-unknown-none-softfloat/release/aios'
elfs = sys.argv[1:] or sorted(filter(os.path.exists, (ROOT + '/' + T, ROOT + '/build/makepkg/aikernel/src/' + T)), key=os.path.getmtime)
if not elfs:
    sys.exit('framesize: no %s (cargo build --release in kernel/)' % T)
elf = elfs[-1]
sysroot = subprocess.run(['rustc', '--print', 'sysroot'], cwd=ROOT + '/kernel', capture_output=True, text=True, check=True).stdout.strip()
tools = glob.glob(sysroot + '/lib/rustlib/*/bin/llvm-objdump') + [shutil.which(t) for t in ('llvm-objdump', 'aarch64-linux-gnu-objdump', 'objdump')]
tool = next(filter(None, tools))
out = subprocess.run([tool, '-d', '--no-show-raw-insn', '--demangle', elf], capture_output=True, text=True, check=True).stdout
size, fn = {}, None
for l in out.split('\n'):
    m = re.match(r'[0-9a-f]+ <(.*)>:$', l)
    if m:
        fn = m[1]
        size.setdefault(fn, 0)
        continue
    # sub sp, sp, #N[, lsl #12] と、stp / str の [sp, #-N]!
    m = re.search(r'\tsub\tsp, sp, #(0x[0-9a-f]+|\d+)(, lsl #12)?', l)
    if m:
        size[fn] += int(m[1], 0) << (12 if m[2] else 0)
        continue
    m = re.search(r'\tst[pr]\t.*\[sp, #-(0x[0-9a-f]+|\d+)\]!', l)
    if m:
        size[fn] += int(m[1], 0)
# net::init はいつも大きい。見つからなければ、逆アセンブルを読めていない
if max(size.values(), default=0) <= LIMIT:
    sys.exit('framesize: cannot read the output of %s (%d functions)' % (tool, len(size)))
bad = sorted((-n, f) for f, n in size.items() if n > LIMIT and not re.search(ALLOW, f))
for n, f in bad:
    print('FAIL %d bytes: %s' % (-n, f))
print('framesize: %d functions, %d over %d bytes' % (len(size), len(bad), LIMIT))
sys.exit(bool(bad))
