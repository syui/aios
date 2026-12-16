// kernel/nvidia/fmt.c (RM と NVKMS の vsnprintf) が libc のものと同じものを書くか。ふつうのプログラムとして:
//   cc -O2 -Wno-format -o /tmp/nvfmt test/nvidia-fmt.c kernel/nvidia/fmt.c && /tmp/nvfmt
// 旗、幅、桁、大きさ、形を総当たりで (幅と桁は * でも)。ちがいの数を終了コードで
#include "../kernel/nvidia/aios.h"
#include <stdio.h>
#include <string.h>

static int bad, n;

static int mine(char *b, size_t z, const char *f, ...)
{
    va_list ap;
    va_start(ap, f);
    int r = aios_nv_vsnprintf(b, z, f, ap);
    va_end(ap);
    return r;
}

#define TRY(size, ...) do { \
    char a[128], b[128]; \
    memset(a, 'Z', sizeof a); \
    memset(b, 'Z', sizeof b); \
    int x = snprintf(a, size, __VA_ARGS__), y = mine(b, size, __VA_ARGS__); \
    n++; \
    if (x != y || memcmp(a, b, sizeof a)) { \
        if (bad++ < 20) printf("FAIL \"%s\" (%d): libc %d \"%s\", ours %d \"%s\"\n", fmt, (int)(size), x, a, y, b); \
    } } while (0)

int main(void)
{
    static const char *flags[] = { "", "-", "0", "+", " ", "#", "-0", "0+", "#0", "-#", "+ ", "0 ", "-+#0 " };
    static const char *widths[] = { "", "1", "5", "18", "25" };
    static const char *precs[] = { "", ".", ".0", ".1", ".6", ".20" };
    static const char *lens[] = { "hh", "h", "", "l", "ll", "z", "j", "t" };
    static const long long vals[] = { 0, 1, -1, 7, 8, 255, -128, 65535, 1234567890, -2147483648ll, 0x7fffffffffffffffll, (long long)0x8000000000000000ull };
    static const size_t sizes[] = { 100, 1, 4, 0 };
    char fmt[64];
#define EACH(a, i) for (unsigned i = 0; i < sizeof a / sizeof *a; i++)
    EACH(flags, f) EACH(widths, w) EACH(precs, p) {
        EACH(lens, l) for (const char *c = "diuxXo"; *c; c++) {
            // 使えない旗の組は libc ごとにちがうのでのぞく (+ と空白は符号のあるもの、# は x X o だけ)
            if (strpbrk(flags[f], "+ ") && !strchr("di", *c)) continue;
            if (strchr(flags[f], '#') && strchr("diu", *c)) continue;
            snprintf(fmt, sizeof fmt, "<%%%s%s%s%s%c>", flags[f], widths[w], precs[p], lens[l], *c);
            EACH(vals, v) EACH(sizes, z)
                if (l < 3) TRY(sizes[z], fmt, (int)vals[v]);
                else TRY(sizes[z], fmt, vals[v]);
        }
        if (strpbrk(flags[f], "0+ #")) continue;
        snprintf(fmt, sizeof fmt, "<%%%s%s%ss>", flags[f], widths[w], precs[p]);
        EACH(sizes, z) {
            TRY(sizes[z], fmt, "");
            TRY(sizes[z], fmt, "NVRM: hello");
        }
        if (*precs[p]) continue;
        snprintf(fmt, sizeof fmt, "<%%%s%sc%%%%>", flags[f], widths[w]);
        TRY(100, fmt, 'a');
        snprintf(fmt, sizeof fmt, "<%%%s%sp>", flags[f], widths[w]);
        TRY(100, fmt, (void *)0x1234abcd);
    }
    for (int w = -9; w < 10; w++)
        for (int p = -2; p < 8; p++) {
            strcpy(fmt, "%*.*d %*.*s|%.*s");
            TRY(100, fmt, w, p, 42, w, p, "abcdef", p, "xyz");
        }
    printf("nvidia-fmt: %d of %d differ\n", bad, n);
    return bad != 0;
}
