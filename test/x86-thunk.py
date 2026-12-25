#!/usr/bin/env python3
# x86_64 のカーネルに、手当て (kernel/src/arch/x86_64/cpuvuln.rs) を通らない分岐がないか: 裸の ret と、間接の call と jmp は
# thunk の中だけ。bin/kernel-x86.sh で建てたもの (NVIDIA つきも) を
#   python3 test/x86-thunk.py build/x86-vm/target/x86_64-unknown-none/release/aios
# objdump (binutils) か llvm-objdump (rustup component add llvm-tools) を使う
import collections
import glob
import re
import shutil
import subprocess
import sys

# 関数の名前 → そこにあってよい数と、わけ
ALLOW = {
    "primary64": (1, "起動のはじめ、下の番地から上の番地へ (ユーザーはまだいない)"),
    "__x86_return_thunk": (1, "Zen 3 と 4 では書きかわる"),
    "srso_alias_safe_ret": (1, "予測を決めた ret"),
}

# 命令ではなくデータ: カーネルの頭の PE ヘッダー (boot.rs)。大きさの数字が、たまたま ret (0xc3) に見えることがある
DATA = ("_start", "pe_header", "opt_header", "opt_end")


def objdump():
    root = subprocess.run(["rustc", "--print", "sysroot"], capture_output=True, text=True).stdout.strip()
    for p in glob.glob(root + "/lib/rustlib/*/bin/llvm-objdump") + [shutil.which("llvm-objdump"), shutil.which("objdump")]:
        if p:
            return p
    sys.exit("x86-thunk: objdump がない")


def main():
    p = subprocess.Popen([objdump(), "-d", "--no-show-raw-insn", "-M", "intel", sys.argv[1]], stdout=subprocess.PIPE, text=True)
    fn, n, found = "?", 0, collections.defaultdict(list)
    for l in p.stdout:
        m = re.match(r"^[0-9a-f]+ <(.*)>:$", l)
        if m:
            fn = m.group(1)
            continue
        m = re.match(r"^\s*[0-9a-f]+:\s+(\S.*)$", l)
        if not m or fn in DATA:
            continue
        n += 1
        i = re.sub(r"^(notrack|bnd|rep|repz)\s+", "", m.group(1).split("#")[0].strip())
        # じかの分岐は番地 (0x…か16進の数) へ。それ以外 (レジスタ、メモリ) は間接
        if re.match(r"^l?ret[nfq]?\b", i) or re.match(r"^(jmp|call)q?\s+(?!\s|(0x)?[0-9a-f]{6,}\b)", i):
            found[fn].append(i)
    if p.wait() or n < 10000:
        sys.exit("x86-thunk: 逆アセンブルできない")
    bad = 0
    for fn, l in sorted(found.items()):
        if len(l) > ALLOW.get(fn, (0,))[0]:
            bad += 1
            print("NG %s: %s" % (fn, ", ".join(sorted(set(l)))))
    for fn in ALLOW:
        if fn not in found:
            bad += 1
            print("NG %s がない" % fn)
    print("x86-thunk: %d instructions, %d failed" % (n, bad))
    sys.exit(bad != 0)


main()
