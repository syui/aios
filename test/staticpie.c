// static-PIE の再配置を、カーネルがふれたページだけにする (kernel/src/reloc.rs): 見える中身が、自分でみな書きかえたときと同じか。
// libc なしで、始まりのコードは musl の rcrt1.o と同じに自分で再配置する (DT_RELASZ が 0 なら何もしない: aios)。Linux でも 0 failed。
//   gcc -O2 -static-pie -fPIE -nostdlib -ffreestanding -fno-stack-protector -fno-builtin -o staticpie staticpie.c
//   zig cc -target x86_64-linux-musl ... も同じ (test/vm-ctests.sh が、この旗で作る)
// aios (/proc/ai/parts で reloc が切れていないとき) では、カーネルがしていること、ふれる前のページがないことも見る
typedef unsigned long u64;
typedef long i64;
typedef unsigned char u8;

#ifdef __x86_64__
enum { READ = 0, WRITE = 1, CLOSE = 3, LSEEK = 8, MMAP = 9, MPROTECT = 10, MUNMAP = 11, PREAD = 17, PWRITE = 18, MREMAP = 25, MADVISE = 28, EXIT = 60, WAIT4 = 61, EXECVE = 59, CLONE = 56, OPENAT = 257, UNLINKAT = 263, PIPE2 = 293, FUTEX = 202, EXIT_GROUP = 231, UTIMENSAT = 280 };
static i64 sys(i64 n, i64 a, i64 b, i64 c, i64 d, i64 e, i64 f) {
  register i64 r10 __asm__("r10") = d, r8 __asm__("r8") = e, r9 __asm__("r9") = f;
  i64 r;
  __asm__ volatile("syscall" : "=a"(r) : "a"(n), "D"(a), "S"(b), "d"(c), "r"(r10), "r"(r8), "r"(r9) : "rcx", "r11", "memory");
  return r;
}
__asm__(".globl _start\n_start:\n xor %ebp,%ebp\n mov %rsp,%rdi\n .hidden _DYNAMIC\n lea _DYNAMIC(%rip),%rsi\n and $-16,%rsp\n call start_c\n"
        // thread(fn, stack, flags): 子は stack で fn を走らせて終わる
        ".globl thread\nthread:\n mov %rdi,%r9\n mov %rdx,%rdi\n xor %edx,%edx\n xor %r10d,%r10d\n xor %r8d,%r8d\n mov $56,%eax\n syscall\n"
        " test %eax,%eax\n jnz 1f\n xor %ebp,%ebp\n call *%r9\n xor %edi,%edi\n mov $60,%eax\n syscall\n1: ret\n");
#else
enum { READ = 63, WRITE = 64, CLOSE = 57, LSEEK = 62, MMAP = 222, MPROTECT = 226, MUNMAP = 215, PREAD = 67, PWRITE = 68, MREMAP = 216, MADVISE = 233, EXIT = 93, WAIT4 = 260, EXECVE = 221, CLONE = 220, OPENAT = 56, UNLINKAT = 35, PIPE2 = 59, FUTEX = 98, EXIT_GROUP = 94, UTIMENSAT = 88 };
static i64 sys(i64 n, i64 a, i64 b, i64 c, i64 d, i64 e, i64 f) {
  register i64 x8 __asm__("x8") = n, x0 __asm__("x0") = a, x1 __asm__("x1") = b, x2 __asm__("x2") = c, x3 __asm__("x3") = d, x4 __asm__("x4") = e, x5 __asm__("x5") = f;
  __asm__ volatile("svc 0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x5) : "memory");
  return x0;
}
__asm__(".globl _start\n_start:\n mov x29,#0\n mov x30,#0\n mov x0,sp\n .hidden _DYNAMIC\n adrp x1,_DYNAMIC\n add x1,x1,#:lo12:_DYNAMIC\n and sp,x0,#-16\n b start_c\n"
        ".globl thread\nthread:\n mov x9,x0\n mov x0,x2\n mov x2,#0\n mov x3,#0\n mov x4,#0\n mov x8,#220\n svc 0\n"
        " cbnz w0,1f\n mov x29,#0\n blr x9\n mov x0,#0\n mov x8,#93\n svc 0\n1: ret\n");
#endif
__attribute__((visibility("hidden"))) i64 thread(void (*fn)(void), void *stack, u64 flags);
#define S(n, a, b, c, d) sys(n, (i64)(a), (i64)(b), (i64)(c), (i64)(d), 0, 0)
#define PG 4096UL

void *memcpy(void *d, const void *s, u64 n) { u8 *p = d; const u8 *q = s; while (n--) { *p++ = *q++; __asm__ volatile(""); } return d; }
void *memset(void *d, int c, u64 n) { u8 *p = d; while (n--) { *p++ = c; __asm__ volatile(""); } return d; }
static u64 len(const char *s) { u64 n = 0; while (s[n]) { n++; __asm__ volatile(""); } return n; }
static int same(const void *a, const void *b, u64 n) { const u8 *p = a, *q = b; while (n--) if (*p++ != *q++) return 0; return 1; }

// ポインタの表: RO は .data.rel.ro、RW は .data。どの項目も target の中の、番号から決まるところを指す
#define N 32768UL
#define PAGES (N * 8 / PG)
static u8 target[N + 64];
#define A1(i) &target[i],
#define A8(i) A1(i) A1((i) + 1) A1((i) + 2) A1((i) + 3) A1((i) + 4) A1((i) + 5) A1((i) + 6) A1((i) + 7)
#define A64(i) A8(i) A8((i) + 8) A8((i) + 16) A8((i) + 24) A8((i) + 32) A8((i) + 40) A8((i) + 48) A8((i) + 56)
#define A512(i) A64(i) A64((i) + 64) A64((i) + 128) A64((i) + 192) A64((i) + 256) A64((i) + 320) A64((i) + 384) A64((i) + 448)
#define A4K(i) A512(i) A512((i) + 512) A512((i) + 1024) A512((i) + 1536) A512((i) + 2048) A512((i) + 2560) A512((i) + 3072) A512((i) + 3584)
#define A32K A4K(0) A4K(4096) A4K(8192) A4K(12288) A4K(16384) A4K(20480) A4K(24576) A4K(28672)
__attribute__((aligned(4096))) static u8 *const ro_[N] = {A32K};
__attribute__((aligned(4096))) static u8 *rw_[N] = {A32K};
// 再配置のないページのとなり: それを読むフォルトが、まわりのページもいっしょに写すとき (fault-around の 16 ページのまどの中)
#define A1K A512(0) A512(512)
static struct {
  u8 *before[1024], plain[PG], *after[1024];
} __attribute__((aligned(32768))) mixed_ = {{A1K}, {7}, {A1K}};
// 書きかえたファイルを動かすための: patch は足す数を、spare は書くところを変える
static u8 *volatile patch[1] = {target};
static u8 *volatile spare[2] = {target, 0};
// ファイルにない .bss のページ (終わりのもの)
static u8 *volatile bss_[2048];
static int failed, by_kernel, must;

// 表への番地。コンパイラに、中身を先に知らせない
static u8 *const volatile *ro(void) { void *p = (void *)ro_; __asm__("" : "+r"(p)); return p; }
static u8 *volatile *rw(void) { void *p = rw_; __asm__("" : "+r"(p)); return p; }

// plain を先に読んで、それからまわりを
static int mixed_ok(void) {
  void *q = &mixed_;
  __asm__("" : "+r"(q));
  volatile __typeof__(mixed_) *m = q;
  if (m->plain[5] || m->plain[0] != 7) return 0;
  for (u64 i = 0; i < 1024; i++)
    if (m->before[i] != &target[i] || m->after[i] != &target[i]) return 0;
  return 1;
}

static void say(const char *s) { S(WRITE, 1, s, len(s), 0); }
static void num(i64 v) {
  char b[24];
  int i = 23, neg = v < 0;
  b[i] = 0;
  u64 u = neg ? -v : v;
  do b[--i] = '0' + u % 10; while (u /= 10);
  if (neg) b[--i] = '-';
  say(b + i);
}
static void check(const char *name, int ok) {
  say(ok ? "ok " : "FAIL "), say(name), say("\n");
  failed += !ok;
}
static void quit(int c) { for (;;) S(EXIT_GROUP, c, 0, 0, 0); }
static i64 forked(void) { return sys(CLONE, 17, 0, 0, 0, 0, 0); }
static int wait_ok(i64 pid) {
  int st = -1;
  return pid > 0 && S(WAIT4, pid, &st, 0, 0) == pid && st == 0;
}
static int ro_ok(u64 page) {
  for (u64 i = page * 512; i < (page + 1) * 512; i++)
    if (ro()[i] != &target[i]) return 0;
  return 1;
}
static int rw_ok(u64 page) {
  for (u64 i = page * 512; i < (page + 1) * 512; i++)
    if (rw()[i] != &target[i]) return 0;
  return 1;
}
// 表のうち、もうあるページの数 (/proc/self/pagemap)
static i64 present(const volatile void *at) {
  u64 e[PAGES], n = 0;
  i64 fd = S(OPENAT, -100, "/proc/self/pagemap", 0, 0);
  if (fd < 0 || S(PREAD, fd, e, sizeof e, (u64)at / PG * 8) != sizeof e) return -1;
  S(CLOSE, fd, 0, 0, 0);
  for (u64 i = 0; i < PAGES; i++) n += e[i] >> 62 != 0;
  return n;
}
static int run(const char *path, const char *arg) {
  const char *av[] = {path, arg, 0}, *ev[] = {0};
  i64 p = forked();
  if (!p) {
    S(EXECVE, path, av, ev, 0);
    quit(99);
  }
  return wait_ok(p);
}

// いくつものスレッドが、同じ順に同じページへ
#define THREADS 4
static volatile int go, done, bad;
static void racer(void) {
  __atomic_fetch_add(&go, 1, __ATOMIC_SEQ_CST);
  while (__atomic_load_n(&go, __ATOMIC_SEQ_CST) < THREADS) ;
  for (u64 p = 32; p < PAGES; p++) {
    u64 i = p * 512 + 511;
    if (ro()[i] != &target[i]) __atomic_fetch_add(&bad, 1, __ATOMIC_SEQ_CST);
    if (rw()[i] != &target[i]) __atomic_fetch_add(&bad, 1, __ATOMIC_SEQ_CST);
  }
  __atomic_fetch_add(&done, 1, __ATOMIC_SEQ_CST);
}

static int threads(void) {
  u64 sz = 65536;
  for (int i = 0; i < THREADS; i++) {
    i64 st = sys(MMAP, 0, sz, 3, 0x22, -1, 0);
    if (st < 0) return 0;
    // VM FS FILES SIGHAND THREAD SYSVSEM
    if (thread(racer, (void *)(st + sz - 64), 0x100 | 0x200 | 0x400 | 0x800 | 0x10000 | 0x40000) <= 0) return 0;
  }
  while (__atomic_load_n(&done, __ATOMIC_SEQ_CST) < THREADS) ;
  return !bad;
}

static u64 rela_at, rela_n;  // ファイルの中の再配置の表
static u8 *base;

// 自分の写しを path に作り、which のポインタの再配置を変える: off だけ書くところを、add だけ足す数を
static int edit(const char *path, const volatile void *which, int off, int add) {
  i64 fd = S(OPENAT, -100, path, 2, 0);
  if (fd < 0) return 0;
  u64 want = (u64)which - (u64)base, r[3];
  static u64 last;  // 前に見つけたところから
  int ok = 0;
  for (u64 k = 0; k < rela_n && !ok; k++) {
    u64 i = (last + k) % rela_n;
    if (S(PREAD, fd, r, 24, rela_at + i * 24) != 24) break;
    if (r[0] != want) continue;
    r[0] += off, r[2] += add;
    ok = S(PWRITE, fd, r, 24, rela_at + i * 24) == 24;
    last = i;
  }
  S(CLOSE, fd, 0, 0, 0);
  return ok;
}
static int copy_self(const char *path) {
  static u8 buf[65536];
  i64 n, in = S(OPENAT, -100, "/proc/self/exe", 0, 0), out = S(OPENAT, -100, path, 01 | 0100 | 01000, 0755);
  if (in < 0 || out < 0) return 0;
  while ((n = S(READ, in, buf, sizeof buf, 0)) > 0)
    if (S(WRITE, out, buf, n, 0) != n) return 0;
  S(CLOSE, in, 0, 0, 0), S(CLOSE, out, 0, 0, 0);
  return n == 0;
}

static void tests(void) {
  int p[2];
  static u8 buf[PG], want[PG];
  i64 a = present(ro()), b = present(rw());
  say("# pages present before use: "), num(a), say(" + "), num(b), say(" of "), num(PAGES), say(" + "), num(PAGES), say("\n");
  if (must) check("pages are not there before use", a == 0 && b == 0);
  check("read-only table, one page", ro_ok(3));
  check("writable table, one page", rw_ok(3));
  if (must) check("only the touched pages are there", present(ro()) == 1 && present(rw()) == 1);

  check("pages next to one without relocations", mixed_ok());

  // カーネルが、まだないページを読む・書く
  if (S(PIPE2, p, 0, 0, 0)) quit(98);
  for (u64 i = 0; i < 512; i++) ((u8 **)want)[i] = &target[5 * 512 + i];
  i64 w = S(WRITE, p[1], ro() + 5 * 512, PG, 0), r = S(READ, p[0], buf, PG, 0);
  check("write(2) from an untouched page", w == PG && r == PG && same(buf, want, PG));
  S(WRITE, p[1], "ABCDEFGH", 8, 0);
  r = S(READ, p[0], rw() + 6 * 512 + 7, 8, 0);
  int ok = r == 8 && same((void *)(rw() + 6 * 512 + 7), "ABCDEFGH", 8);
  rw()[6 * 512 + 7] = &target[6 * 512 + 7];
  check("read(2) into an untouched page", ok && rw_ok(6));
  i64 fd = S(OPENAT, -100, "/proc/self/mem", 0, 0);
  for (u64 i = 0; i < 512; i++) ((u8 **)want)[i] = &target[7 * 512 + i];
  check("/proc/self/mem of an untouched page", fd >= 0 && S(PREAD, fd, buf, PG, ro() + 7 * 512) == PG && same(buf, want, PG));
  S(CLOSE, fd, 0, 0, 0);

  // はじめてさわるのが書くとき: そのページののこりも正しい
  rw()[8 * 512 + 100] = target;
  ok = rw()[8 * 512 + 100] == target;
  rw()[8 * 512 + 100] = &target[8 * 512 + 100];
  check("first touch is a write", ok && rw_ok(8));

  // fork: まだないページは、親と子でべつべつに
  i64 pid = forked();
  if (!pid) {
    int good = ro_ok(9) && rw_ok(9) && rw_ok(3);
    rw()[9 * 512] = 0;
    quit(!good);
  }
  ok = wait_ok(pid);
  check("fork: the child's pages", ok);
  check("fork: the parent's pages", ro_ok(9) && rw_ok(9));

  // 領域を分ける (mprotect、munmap)、動かす (mremap)
  check("mprotect", !S(MPROTECT, rw() + 10 * 512, 2 * PG, 1, 0) && rw_ok(10) && rw_ok(11) && !S(MPROTECT, rw() + 10 * 512, 2 * PG, 3, 0) && rw_ok(12));
  check("munmap in the middle", !S(MUNMAP, rw() + 14 * 512, PG, 0, 0) && rw_ok(13) && rw_ok(15));
  for (u64 i = 0; i < 512; i++) ((u8 **)want)[i] = &target[17 * 512 + i];
  i64 m = S(MREMAP, rw() + 16 * 512, 2 * PG, 4 * PG, 1);
  check("mremap of untouched pages", m > 0 && m % PG == 0 && same((void *)(m + PG), want, PG));
  // Linux は、捨てるとファイルの中身 (再配置の前) にもどる。aios はまた書きかえる
  if (must) check("MADV_DONTNEED", !S(MADVISE, rw() + 20 * 512, PG, 4, 0) && rw_ok(20) && !S(MADVISE, rw() + 20 * 512, PG, 4, 0) && rw_ok(20));
  check("threads touch the same pages", threads());

  // 同じファイルをもう一度、書きかえたファイル、しないもの (そろっていないところ、ファイルにないところ)
  check("exec again", run("/proc/self/exe", "plain"));
  const char *t = "staticpie.tmp";
  ok = copy_self(t) && run(t, "plain");
  check("exec a copy", ok);
  // すぐ続けて変える: 更新時刻は tick ごと (ここでは、いつも同じにもどす) なので、大きさも時刻も同じまま、中身だけがちがう
  i64 when[4] = {1000000000, 0, 1000000000, 0};
  int again = ok;
  for (int i = 0; i < 6; i++) again = again && edit(t, patch, 0, i % 2 ? -8 : 8) && !S(UTIMENSAT, -100, t, when, 0) && run(t, i % 2 ? "plain" : "patch");
  check("exec after each of many changes", again);
  check("exec after the file changed", ok && edit(t, patch, 0, 8) && run(t, "patch"));
  check("a relocation at an odd address", ok && edit(t, spare, 4, 0) && run(t, "spare"));
  S(UNLINKAT, -100, t, 0, 0);
  check("a relocation in .bss", copy_self(t) && edit(t, spare, (u8 *)&bss_[2047] - (u8 *)spare, 0) && run(t, "bss"));
  S(UNLINKAT, -100, t, 0, 0);
  for (u64 i = 21; i < 32; i++) ok &= ro_ok(i) && rw_ok(i);
  check("the rest of the tables", ok && ro_ok(0) && ro_ok(PAGES - 1) && rw_ok(PAGES - 1));
}

__attribute__((visibility("hidden"), used)) void start_c(u64 *sp, u64 *dyn) {
  u64 rela = 0, size = 0, *aux = sp + 1 + sp[0] + 1;
  while (*aux++) ;
  u8 *ph = 0;
  for (; aux[0]; aux += 2)
    if (aux[0] == 3) ph = (u8 *)aux[1];
  // 置かれた番地: PT_DYNAMIC から。表のファイルの中の場所は PT_LOAD から
  u8 *b = 0;
  u64 phs = (u64)ph;
  for (u64 i = 0; i < 64 && !b; i++)
    if (*(unsigned *)(phs + i * 56) == 2) b = (u8 *)dyn - *(u64 *)(phs + i * 56 + 16);
  for (u64 *d = dyn; d[0]; d += 2) {
    if (d[0] == 7) rela = d[1];
    if (d[0] == 8) size = d[1];
  }
  for (u64 *r = (u64 *)(b + rela), k = size; k >= 24; k -= 24, r += 3) {
    u64 v = (u64)b + r[2];
    memcpy(b + r[0], &v, 8);
  }
  // ここからは、ふつうのデータが使える
  base = b;
  by_kernel = size == 0;
  for (u64 i = 0; i < 4; i++)
    if (*(unsigned *)(phs + i * 56) == 1 && rela >= *(u64 *)(phs + i * 56 + 16) && rela < *(u64 *)(phs + i * 56 + 16) + *(u64 *)(phs + i * 56 + 32))
      rela_at = rela - *(u64 *)(phs + i * 56 + 16) + *(u64 *)(phs + i * 56 + 8);
  const char *arg = sp[0] > 1 ? (const char *)sp[2] : "";
  if (arg[0] == 'p' && arg[1] == 'l') quit(!(mixed_ok() && ro_ok(1) && rw_ok(2) && patch[0] == target && spare[0] == target && ro_ok(PAGES - 1)));
  if (arg[0] == 'p') quit(!(mixed_ok() && ro_ok(1) && rw_ok(2) && patch[0] == target + 8));
  if (arg[0] == 's') {
    u64 v;
    memcpy(&v, (u8 *)spare + 4, 8);
    quit(!(ro_ok(1) && rw_ok(2) && patch[0] == target + 8 && (u8 *)v == target && size));
  }
  if (arg[0] == 'b') quit(!(ro_ok(1) && rw_ok(2) && patch[0] == target && bss_[2047] == target && size));
  // 表の数: 見えている大きさは aios では 0 なので、ファイルの .dynamic から
  i64 fd = S(OPENAT, -100, "/proc/self/exe", 0, 0);
  for (u64 i = 0; i < 64; i++)
    if (*(unsigned *)(phs + i * 56) == 2) {
      u64 d[2], at = *(u64 *)(phs + i * 56 + 8);
      do
        if (S(PREAD, fd, d, 16, at) != 16) break;
        else if (d[0] == 8) rela_n = d[1] / 24;
      while (at += 16, d[0]);
      break;
    }
  S(CLOSE, fd, 0, 0, 0);
  static char parts[4096];
  fd = S(OPENAT, -100, "/proc/ai/parts", 0, 0);
  if (fd >= 0) {
    i64 n = S(READ, fd, parts, sizeof parts - 1, 0);
    const char *k = "\"reloc\",\"off\":false";
    for (i64 i = 0; i + (i64)len(k) <= n; i++) must |= same(parts + i, k, len(k));
    S(CLOSE, fd, 0, 0, 0);
  }
  say("# "), num(rela_n), say(by_kernel ? " relocations, by the kernel\n" : " relocations, by the program itself\n");
  if (must) check("the kernel relocates", by_kernel);
  tests();
  num(failed), say(" failed\n");
  quit(failed != 0);
}
