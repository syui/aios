// UDP の bind のぶつかり (Linux の udp_lib_lport_inuse) を SO_REUSEADDR と SO_REUSEPORT の組で:
//   - どちらも SO_REUSEADDR ならぶつからない
//   - 重なるものが、どちらも SO_REUSEPORT で同じ持ち主: 7.4-rc5 からは、そのうえ family、IPV6_V6ONLY、SO_REUSEADDR、
//     番地 (ワイルドカードでなくそのもの) がそろったときだけ「ぶつからない」で終わり、そろわなければそのソケットはとばして
//     ほかのものも見る (rc4 までは、はじめに見つかったそれで「ぶつからない」になり、あとのぶつかるものを見のがした)
//   - TCP も同じ組で (TCP は inet_bind_conflict: rc5 で変わっていない)
// 出すだけのテスト: test/ldiff.sh reuseport で Linux とくらべる。ポートの番号は出さない
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

enum { RA = 1, RP = 2, V6ONLY = 4 };

static const char *en(int e) {
  switch (e) {
  case 0: return "ok";
  case EADDRINUSE: return "EADDRINUSE";
  case EINVAL: return "EINVAL";
  case EACCES: return "EACCES";
  case EADDRNOTAVAIL: return "EADDRNOTAVAIL";
  default: return strerror(e);
  }
}

// 空いているポート (いちど 0 で bind して番号をもらい、閉じる)
static int free_port(int type) {
  int s = socket(AF_INET6, type, 0);
  struct sockaddr_in6 a = {.sin6_family = AF_INET6};
  socklen_t l = sizeof a;
  bind(s, (void *)&a, sizeof a);
  getsockname(s, (void *)&a, &l);
  close(s);
  return ntohs(a.sin6_port);
}

static int sk(int type, int family, int fl) {
  int s = socket(family, type, 0);
  int one = 1;
  if (fl & RA)
    setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
  if (fl & RP)
    setsockopt(s, SOL_SOCKET, SO_REUSEPORT, &one, sizeof one);
  if (family == AF_INET6)
    setsockopt(s, IPPROTO_IPV6, IPV6_V6ONLY, &(int){!!(fl & V6ONLY)}, sizeof(int));
  return s;
}

static int bind_at(int s, int family, const char *ip, int port) {
  if (family == AF_INET) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
    inet_pton(AF_INET, ip, &a.sin_addr);
    return bind(s, (void *)&a, sizeof a);
  }
  struct sockaddr_in6 a = {.sin6_family = AF_INET6, .sin6_port = htons(port)};
  inet_pton(AF_INET6, ip, &a.sin6_addr);
  return bind(s, (void *)&a, sizeof a);
}

static const char *flags(int fl) {
  static char b[4][32];
  static int k;
  k = (k + 1) % 4;
  snprintf(b[k], sizeof b[k], "%s%s%s%s", fl & RA ? "+addr" : "", fl & RP ? "+port" : "", fl & V6ONLY ? "+v6only" : "",
           fl ? "" : "-");
  return b[k];
}

struct b {
  int family;
  const char *ip;
  int fl;
};

// 並びのとおりに bind して、それぞれの答え (ソケットは最後まで閉じない)
static void seq(const char *name, int type, int n, const struct b *v) {
  int port = free_port(type);
  int fds[8];
  printf("%s %s:", type == SOCK_DGRAM ? "udp" : "tcp", name);
  for (int i = 0; i < n; i++) {
    fds[i] = sk(type, v[i].family, v[i].fl);
    int r = bind_at(fds[i], v[i].family, v[i].ip, port);
    printf(" [%s %s] %s", v[i].ip, flags(v[i].fl), en(r < 0 ? errno : 0));
    if (r < 0) {
      close(fds[i]);
      fds[i] = -1;
    }
  }
  putchar('\n');
  for (int i = 0; i < n; i++)
    if (fds[i] >= 0)
      close(fds[i]);
}

#define SEQ(name, type, ...)                                                                                             \
  do {                                                                                                                 \
    const struct b v_[] = {__VA_ARGS__};                                                                               \
    seq(name, type, sizeof v_ / sizeof *v_, v_);                                                                       \
  } while (0)

int main(void) {
  setvbuf(stdout, 0, _IOLBF, 0);
  for (int t = 0; t < 2; t++) {
    int ty = t ? SOCK_STREAM : SOCK_DGRAM;
    // ふつうの組
    SEQ("plain", ty, {AF_INET, "127.0.0.1", 0}, {AF_INET, "127.0.0.1", 0});
    SEQ("both addr", ty, {AF_INET, "127.0.0.1", RA}, {AF_INET, "127.0.0.1", RA});
    SEQ("both port", ty, {AF_INET, "127.0.0.1", RP}, {AF_INET, "127.0.0.1", RP});
    SEQ("port, then plain", ty, {AF_INET, "127.0.0.1", RP}, {AF_INET, "127.0.0.1", 0});
    SEQ("port any, port lo", ty, {AF_INET, "0.0.0.0", RP}, {AF_INET, "127.0.0.1", RP});
    SEQ("port lo, port any", ty, {AF_INET, "127.0.0.1", RP}, {AF_INET, "0.0.0.0", RP});
    SEQ("port+addr, port", ty, {AF_INET, "127.0.0.1", RA | RP}, {AF_INET, "127.0.0.1", RP});
    SEQ("v4 port, v6 port", ty, {AF_INET, "0.0.0.0", RP}, {AF_INET6, "::", RP});
    SEQ("v6 port, v4 port", ty, {AF_INET6, "::", RP}, {AF_INET, "0.0.0.0", RP});
    SEQ("v6only port, v6 port", ty, {AF_INET6, "::", RP | V6ONLY}, {AF_INET6, "::", RP});
    // rc5 で変わる並び: ぶつかるもの (addr だけ) のあとに、port の (でもそろわない) ものがあると、rc4 は port のものだけを
    // 見て通した。rc5 はそれをとばして、ぶつかるものを見る
    SEQ("addr lo, addr+port any, port lo", ty, {AF_INET, "127.0.0.1", RA}, {AF_INET, "0.0.0.0", RA | RP},
        {AF_INET, "127.0.0.1", RP});
    SEQ("addr lo, addr+port lo, port lo", ty, {AF_INET, "127.0.0.1", RA}, {AF_INET, "127.0.0.1", RA | RP},
        {AF_INET, "127.0.0.1", RP});
    SEQ("addr lo, port+addr any, port any", ty, {AF_INET, "127.0.0.1", RA}, {AF_INET, "0.0.0.0", RA | RP},
        {AF_INET, "0.0.0.0", RP});
    SEQ("addr ::1, addr+port ::, port ::1", ty, {AF_INET6, "::1", RA}, {AF_INET6, "::", RA | RP}, {AF_INET6, "::1", RP});
    SEQ("addr lo, addr+port ::, port lo", ty, {AF_INET, "127.0.0.1", RA}, {AF_INET6, "::", RA | RP},
        {AF_INET, "127.0.0.1", RP});
    SEQ("addr lo, addr+port v4 any, port ::", ty, {AF_INET, "127.0.0.1", RA}, {AF_INET, "0.0.0.0", RA | RP},
        {AF_INET6, "::", RP});
  }
  return 0;
}
