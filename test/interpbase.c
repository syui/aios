// インタプリタ (PT_INTERP の ld.so) に渡す AT_BASE が、それを置いたところ (ファイルの番地 0 が来るところ) か。ld.so (musl の
// _dlstart_c) は AT_BASE で自分を再配置するので、ちがうと、動的リンクのプログラムが始まってすぐ、再配置していない番地に飛んで落ちる。
// セグメントは 64 KiB にそろえる (aarch64 の musl の libc.so と同じ。aios は ASLR の番地をそのそろえに下げたとき、まちがえていた。
// Linux はインタプリタをそろえないので、そろっているかは見ない)。
// 自分をインタプリタにした小さなプログラムを /tmp に作り、何度も動かす (ASLR で、置くところが毎回ちがう)。Linux でも 0 failed。
// libc なしで、再配置の要らないコードだけ (インタプリタとして動くときは、だれも再配置しない):
//   gcc -O2 -static-pie -fPIE -nostdlib -ffreestanding -fno-stack-protector -fno-builtin -Wl,-z,max-page-size=0x10000 -o interpbase interpbase.c
typedef unsigned long u64;
typedef long i64;
typedef unsigned char u8;

#ifdef __x86_64__
enum { WRITE = 1, CLOSE = 3, EXECVE = 59, CLONE = 56, WAIT4 = 61, OPENAT = 257, UNLINKAT = 263, READLINKAT = 267, GETPID = 39, EXIT_GROUP = 231 };
enum { MACHINE = 62 };
static i64 sys(i64 n, i64 a, i64 b, i64 c, i64 d) {
  register i64 r10 __asm__("r10") = d;
  i64 r;
  __asm__ volatile("syscall" : "=a"(r) : "a"(n), "D"(a), "S"(b), "d"(c), "r"(r10) : "rcx", "r11", "memory");
  return r;
}
__asm__(".globl _start\n_start:\n xor %ebp,%ebp\n mov %rsp,%rdi\n and $-16,%rsp\n call start_c\n hlt\n");
#else
enum { WRITE = 64, CLOSE = 57, EXECVE = 221, CLONE = 220, WAIT4 = 260, OPENAT = 56, UNLINKAT = 35, READLINKAT = 78, GETPID = 172, EXIT_GROUP = 94 };
enum { MACHINE = 183 };
static i64 sys(i64 n, i64 a, i64 b, i64 c, i64 d) {
  register i64 x8 __asm__("x8") = n, x0 __asm__("x0") = a, x1 __asm__("x1") = b, x2 __asm__("x2") = c, x3 __asm__("x3") = d;
  __asm__ volatile("svc 0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2), "r"(x3) : "memory");
  return x0;
}
__asm__(".globl _start\n_start:\n mov x29,#0\n mov x30,#0\n mov x0,sp\n and sp,x0,#-16\n b start_c\n");
#endif
#define S(n, a, b, c, d) sys(n, (i64)(a), (i64)(b), (i64)(c), (i64)(d))
enum { AT_BASE = 7, RUNS = 32 };

void *memcpy(void *d, const void *s, u64 n) { u8 *p = d; const u8 *q = s; while (n--) { *p++ = *q++; __asm__ volatile(""); } return d; }
void *memset(void *d, int c, u64 n) { u8 *p = d; while (n--) { *p++ = c; __asm__ volatile(""); } return d; }
static u64 len(const char *s) { u64 n = 0; while (s[n]) { n++; __asm__ volatile(""); } return n; }
static void say(const char *s) { S(WRITE, 1, s, len(s), 0); }
static void hex(u64 v) {
  char b[19];
  b[0] = '0', b[1] = 'x', b[18] = 0;
  for (int i = 17; i > 1; i--, v >>= 4) b[i] = "0123456789abcdef"[v & 15];
  say(b);
}
static void quit(int c) { for (;;) S(EXIT_GROUP, c, 0, 0, 0); }
static void put(u8 *p, u64 v, int n) { for (int i = 0; i < n; i++) p[i] = v >> (8 * i); }

// 自分のファイルの頭 (いちばん低い PT_LOAD は 0 なので、ここがずらした量)
extern const u8 __ehdr_start[] __attribute__((visibility("hidden")));

// path に、interp をインタプリタにした ELF (PT_INTERP と PT_LOAD だけ。中のコードは走らない) を作る
static int make(const char *path, const char *interp) {
  static u8 elf[512];
  u64 n = len(interp) + 1, at = 64 + 2 * 56, size = at + n;
  if (size > sizeof elf) return 0;
  memset(elf, 0, sizeof elf);
  put(elf, 0x464c457f, 4), elf[4] = 2, elf[5] = 1, elf[6] = 1;
  put(elf + 16, 3, 2), put(elf + 18, MACHINE, 2), put(elf + 20, 1, 4), put(elf + 24, at, 8), put(elf + 32, 64, 8);
  put(elf + 52, 64, 2), put(elf + 54, 56, 2), put(elf + 56, 2, 2);
  u8 *ph = elf + 64;
  put(ph, 3, 4), put(ph + 4, 4, 4), put(ph + 8, at, 8), put(ph + 16, at, 8), put(ph + 24, at, 8), put(ph + 32, n, 8), put(ph + 40, n, 8), put(ph + 48, 1, 8);
  ph += 56;
  put(ph, 1, 4), put(ph + 4, 5, 4), put(ph + 32, size, 8), put(ph + 40, size, 8), put(ph + 48, 0x1000, 8);
  memcpy(elf + at, interp, n);
  i64 fd = S(OPENAT, -100, path, 01 | 0100 | 01000, 0755);
  if (fd < 0) return 0;
  int ok = S(WRITE, fd, elf, size, 0) == (i64)size;
  S(CLOSE, fd, 0, 0, 0);
  return ok;
}

void start_c(u64 *sp) {
  char **argv = (char **)(sp + 1), **envp = argv + sp[0] + 1;
  u64 *av = (u64 *)envp;
  while (*av) av++;
  u64 base = 0;
  for (av++; av[0]; av += 2)
    if (av[0] == AT_BASE) base = av[1];
  if (base) {
    // インタプリタとして動いている
    u64 me = (u64)__ehdr_start;
    if (base != me) say("#   AT_BASE "), hex(base), say(", but loaded at "), hex(me), say("\n");
    quit(base != me ? 3 : 0);
  }
  char self[256], path[64] = "/tmp/interpbase.";
  i64 n = S(READLINKAT, -100, "/proc/self/exe", self, sizeof self - 1);
  if (n <= 0) say("FAIL /proc/self/exe\n"), quit(1);
  self[n] = 0;
  u64 pid = S(GETPID, 0, 0, 0, 0), k = len(path);
  for (u64 p = pid; p; p /= 10) k++;
  path[k] = 0;
  for (u64 p = pid; p; p /= 10) path[--k] = '0' + p % 10;
  if (!make(path, self)) say("FAIL cannot write "), say(path), say("\n"), quit(1);
  char *args[2] = {path, 0};
  int bad = 0, last = 0;
  for (int i = 0; i < RUNS; i++) {
    i64 c = S(CLONE, 17, 0, 0, 0);
    if (c == 0) {
      S(EXECVE, path, args, envp, 0);
      quit(5);
    }
    int st = -1;
    if (c < 0 || S(WAIT4, c, &st, 0, 0) != c || st != 0) bad++, last = st;
  }
  S(UNLINKAT, -100, path, 0, 0);
  if (bad) say("# exit status "), hex(last), say(" (3: AT_BASE is not where it was loaded, 5: execve failed)\n");
  say(bad ? "FAIL" : "ok"), say(" the interpreter's AT_BASE is where it was loaded (32 runs)\n");
  quit(bad != 0);
}
