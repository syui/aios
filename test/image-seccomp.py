#!/usr/bin/env python3
# aibox --image が止めるシステムコール (user/src/lib/seccomp.rs の DEFAULT_DENY と IMAGE_DENY) が、Docker の既定
# (github.com/moby/profiles の seccomp/default.json) より広くないか: python3 test/image-seccomp.py
#   aikernel にあるシステムコール (kernel/src/arch/*/sysno.rs) はみな、Docker の既定が cap なしで許すもの
#   (test/image-seccomp.txt) か、止めるもののどちらかに入る。カーネルに足して、どちらにもなければ落ちる
#   一覧を新しく: python3 test/image-seccomp.py update default.json
import json
import os
import re
import sys

root = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
listed = os.path.join(root, "test", "image-seccomp.txt")

if sys.argv[1:2] == ["update"]:
    names = set()
    for s in json.load(open(sys.argv[2], encoding="utf-8"))["syscalls"]:
        inc = s.get("includes") or {}
        arches = inc.get("arches")
        if s["action"] == "SCMP_ACT_ALLOW" and not inc.get("caps") and (not arches or set(arches) & {"arm64", "amd64"}):
            names |= set(s["names"])
    with open(listed, "w", encoding="utf-8") as f:
        f.write("".join(n + "\n" for n in sorted(names)))
    print("%d names" % len(names))
    sys.exit()

allowed = set(open(listed, encoding="utf-8").read().split())
src = open(os.path.join(root, "user", "src", "lib", "seccomp.rs"), encoding="utf-8").read()
deny = {}
for table in ("DEFAULT_DENY", "IMAGE_DENY"):
    m = re.search(r"const %s: &\[&str\] = &\[(.*?)\];" % table, src, re.S)
    deny[table] = set(re.findall(r'"(\w+)"', re.sub(r"//.*", "", m.group(1))))
# 番号の表 (CALLS、MORE、NEW)。ここにない名前は、だまって飛ばされる
known = set(re.findall(r"SYS_(\w+)[,\"]", src))
# 引数しだいのもの (Docker と同じく): clone3 は ENOSYS、personality はずらすのをやめる印など、clone は namespace の印
by_args = {"clone3", "personality", "clone"}
fail = 0
for arch in ("aarch64", "x86_64"):
    t = open(os.path.join(root, "kernel", "src", "arch", arch, "sysno.rs"), encoding="utf-8").read()
    names = {n.lower() for n in re.findall(r"^\s+([A-Z0-9_]+) = \d+", t, re.M)}
    if len(names) < 250:
        print("FAIL %s: only %d system calls found" % (arch, len(names)))
        fail += 1
    for n in sorted(names - allowed - deny["DEFAULT_DENY"] - deny["IMAGE_DENY"] - by_args):
        print("FAIL %s: Docker denies %s, aibox --image does not" % (arch, n))
        fail += 1
for n in sorted((deny["IMAGE_DENY"] | deny["DEFAULT_DENY"]) - known):
    print("FAIL no number for %s" % n)
    fail += 1
for n in sorted(by_args):
    if "SYS_%s as u32" % n not in src:
        print("FAIL the filter has no rule for %s" % n)
        fail += 1
for n in sorted(deny["IMAGE_DENY"] & deny["DEFAULT_DENY"]):
    print("FAIL %s is in both tables" % n)
    fail += 1
for n in sorted(deny["IMAGE_DENY"] & allowed):
    print("FAIL Docker allows %s, IMAGE_DENY does not" % n)
    fail += 1
print("image-seccomp: %d failed" % fail)
sys.exit(1 if fail else 0)
