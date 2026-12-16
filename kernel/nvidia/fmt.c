// RM と NVKMS の vsnprintf (C の標準のもの。浮動小数はない)。返すのは、切らなければ書いたはずの数。
// ふつうのプログラムとしてもコンパイルできる: test/nvidia-fmt.c が libc のものとくらべる
#include "aios.h"

struct out { char *p; size_t size, n; };

static void put(struct out *o, char c)
{
    if (o->n + 1 < o->size)
        o->p[o->n] = c;
    o->n++;
}

static void pad(struct out *o, char c, long n)
{
    while (n-- > 0)
        put(o, c);
}

int aios_nv_vsnprintf(char *buf, size_t size, const char *f, va_list ap)
{
    struct out o = { buf, size, 0 };

    for (; *f; f++) {
        if (*f != '%') {
            put(&o, *f);
            continue;
        }
        const char *from = f++;
        int left = 0, zero = 0, plus = 0, space = 0, alt = 0;
        for (;; f++) {
            if (*f == '-') left = 1;
            else if (*f == '0') zero = 1;
            else if (*f == '+') plus = 1;
            else if (*f == ' ') space = 1;
            else if (*f == '#') alt = 1;
            else break;
        }
        long width = 0, prec = -1;
        if (*f == '*') {
            width = va_arg(ap, int);
            if (width < 0) {
                left = 1;
                width = -width;
            }
            f++;
        } else {
            for (; *f >= '0' && *f <= '9'; f++)
                width = width * 10 + *f - '0';
        }
        if (*f == '.') {
            f++;
            prec = 0;
            if (*f == '*') {
                prec = va_arg(ap, int); // 負なら、ないのと同じ
                f++;
            } else {
                for (; *f >= '0' && *f <= '9'; f++)
                    prec = prec * 10 + *f - '0';
            }
        }
        // 大きさ: 1 hh、2 h、4 なし、8 l ll z t j
        int bytes = 4;
        if (*f == 'h') {
            bytes = 2;
            if (*++f == 'h') {
                bytes = 1;
                f++;
            }
        } else if (*f == 'l' || *f == 'z' || *f == 't' || *f == 'j') {
            bytes = 8;
            if (*f++ == 'l' && *f == 'l')
                f++;
        }

        char c = *f;
        if (c == '%') {
            put(&o, '%');
            continue;
        }
        if (c == 'c') {
            char ch = (char)va_arg(ap, int);
            if (!left) pad(&o, ' ', width - 1);
            put(&o, ch);
            if (left) pad(&o, ' ', width - 1);
            continue;
        }
        if (c == 's') {
            const char *s = va_arg(ap, const char *);
            if (!s) s = "(null)";
            long n = 0;
            while ((prec < 0 || n < prec) && s[n]) n++;
            if (!left) pad(&o, ' ', width - n);
            for (long i = 0; i < n; i++) put(&o, s[i]);
            if (left) pad(&o, ' ', width - n);
            continue;
        }

        unsigned long long v;
        unsigned base = 10;
        int neg = 0, sign = 0;
        switch (c) {
        case 'd': case 'i': sign = 1; break;
        case 'u': break;
        case 'o': base = 8; break;
        case 'p': bytes = 8; alt = 1; // fall through
        case 'x': case 'X': base = 16; break;
        default:
            // 知らないもの: そのまま出す (引数の並びはもう合わないので、ここで終わり)
            while (*from) put(&o, *from++);
            goto end;
        }
        if (bytes == 8) v = va_arg(ap, unsigned long long);
        else v = va_arg(ap, unsigned int);
        if (sign) {
            long long s = bytes == 8 ? (long long)v : bytes == 4 ? (int)v : bytes == 2 ? (short)v : (signed char)v;
            neg = s < 0;
            v = neg ? 0ull - (unsigned long long)s : (unsigned long long)s;
        } else if (bytes == 2) {
            v = (unsigned short)v;
        } else if (bytes == 1) {
            v = (unsigned char)v;
        }

        char d[24];
        long n = 0;
        const char *digits = c == 'X' ? "0123456789ABCDEF" : "0123456789abcdef";
        // 割り算の関数 (__udivdi3) の要らない形: 64 ビットの CPU なのでそのまま割れる
        for (unsigned long long t = v; t; t /= base) d[n++] = digits[t % base];
        if (!n && prec != 0) d[n++] = '0';
        char pre[3];
        int np = 0;
        if (neg) pre[np++] = '-';
        else if (sign && plus) pre[np++] = '+';
        else if (sign && space) pre[np++] = ' ';
        if (alt && base == 16 && (v || c == 'p')) {
            pre[np++] = '0';
            pre[np++] = c == 'X' ? 'X' : 'x';
        }
        long zeros = prec > n ? prec - n : 0;
        if (alt && base == 8 && !zeros && (!n || d[n - 1] != '0')) zeros = 1;
        if (zero && !left && prec < 0 && width > np + n + zeros) zeros = width - np - n;
        long fill = width - np - zeros - n;
        if (!left) pad(&o, ' ', fill);
        for (int i = 0; i < np; i++) put(&o, pre[i]);
        pad(&o, '0', zeros);
        while (n) put(&o, d[--n]);
        if (left) pad(&o, ' ', fill);
    }
end:
    if (size)
        buf[o.n < size ? o.n : size - 1] = 0;
    return (int)o.n;
}
