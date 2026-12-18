// NETLINK_SOCK_DIAG の知らせ (ss -E: SKNLGRP_INET_TCP_DESTROY、INET_UDP、INET6_TCP、INET6_UDP の組) が Linux と同じか:
//   ソケットが消えたとき (Linux の __sk_free の sock_diag_broadcast_destroy)、組に入っているソケットに 1 つずつ
//   (inet_diag_handler_get_info: nlmsghdr、inet_diag_msg、INET_DIAG_PROTOCOL、TCP は INET_DIAG_INFO)
//   作っただけ、bind しただけ、listen (accept を待つ子も)、自分から閉じる (FIN_WAIT2 から TIME_WAIT のかわりに消える)、
//   相手から閉じる (LAST_ACK)、読んでいないものがあって RST、SO_LINGER 0、UDP (つないだもの、読んでいないもの)、
//   IPv6、組をえらぶ (NETLINK_ADD_MEMBERSHIP と DROP)、dup、子のプロセスの終わり
// 番地とポートは名前に、cookie は閉じる前の SO_COOKIE の名前に。tcp_info は test/tcpinfo.c と同じくまるめる。
// 閉じるたびに知らせを待つ (Linux は FIN の ACK を 40 ms おくらせるので、すぐ相手も閉じると FIN と ACK が 1 つになる)
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <linux/netlink.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define NETLINK_SOCK_DIAG 4
#define SOCK_DIAG_BY_FAMILY 20
#ifndef SO_COOKIE
#define SO_COOKIE 57
#endif

struct sockid {
  uint16_t sport, dport;
  uint32_t src[4], dst[4];
  uint32_t ifindex;
  uint32_t cookie[2];
};
struct diag_msg {
  uint8_t family, state, timer, retrans;
  struct sockid id;
  uint32_t expires, rqueue, wqueue, uid, inode;
};

// Linux 7.4 の struct tcp_info (280 バイト)
struct ti {
  uint8_t state, ca_state, retransmits, probes, backoff, options, wscale, flags;
  uint32_t rto, ato, snd_mss, rcv_mss;
  uint32_t unacked, sacked, lost, retrans, fackets;
  uint32_t last_data_sent, last_ack_sent, last_data_recv, last_ack_recv;
  uint32_t pmtu, rcv_ssthresh, rtt, rttvar, snd_ssthresh, snd_cwnd, advmss, reordering;
  uint32_t rcv_rtt, rcv_space;
  uint32_t total_retrans;
  uint64_t pacing_rate, max_pacing_rate, bytes_acked, bytes_received;
  uint32_t segs_out, segs_in;
  uint32_t notsent_bytes, min_rtt, data_segs_in, data_segs_out;
  uint64_t delivery_rate;
  uint64_t busy_time, rwnd_limited, sndbuf_limited;
  uint32_t delivered, delivered_ce;
  uint64_t bytes_sent, bytes_retrans;
  uint32_t dsack_dups, reord_seen;
  uint32_t rcv_ooopack;
  uint32_t snd_wnd, rcv_wnd;
  uint32_t rehash;
  uint16_t total_rto, total_rto_recoveries;
  uint32_t total_rto_time;
  uint32_t received_ce;
  uint32_t ecn_bytes[6];
  uint32_t ecn;
};
_Static_assert(sizeof(struct ti) == 280, "tcp_info");

#define P 47500

static void ms(int n) {
  struct timespec ts = {n / 1000, (n % 1000) * 1000000L};
  nanosleep(&ts, 0);
}

static const char *us(uint32_t v) { return v == 0 ? "0" : v == 0xffffffffu ? "~0" : "+"; }

static const char *rto(uint32_t v) {
  static char b[16];
  if (v == 0) return "0";
  if (v == 1000000) return "1s";
  if (v >= 200000 && v < 400000) return "200ms+";
  snprintf(b, sizeof b, "%u", v);
  return b;
}

// まだない時刻 (jiffies の 0 から: Linux も aios も起きてから 5 分で 1 まわりして小さくなる) は、つないでいない
// ソケットの tcpi_last_data_sent といまくらべる (起きてからの長さによらない)
static int never_fd = -1;

static uint32_t never_now(void) {
  if (never_fd < 0) never_fd = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
  struct ti t;
  socklen_t len = sizeof t;
  if (getsockopt(never_fd, IPPROTO_TCP, TCP_INFO, &t, &len) < 0) return 0;
  return t.last_data_sent;
}

static const char *ago(uint32_t v) {
  uint32_t n = never_now();
  if (n - v <= 5000) return "never";
  return v < 30000 ? "now" : "?";
}

static const char *rate(uint64_t v) { return v == 0 ? "0" : v == ~0ull ? "inf" : "+"; }

static void pr(struct ti *t) {
  printf("    info: st=%u ca=%u rx=%u pr=%u bo=%u opt=%u ws=%u/%u rto=%s ato=%s mss=%u rmss=%u un=%u sa=%u lost=%u re=%u\n", t->state,
         t->ca_state, t->retransmits, t->probes, t->backoff, t->options, t->wscale & 15, t->wscale >> 4, rto(t->rto),
         t->ato == 0 ? "0" : t->ato >= 40000 && t->ato <= 200000 ? "40ms+" : "?", t->snd_mss, t->rcv_mss, t->unacked, t->sacked,
         t->lost, t->retrans);
  printf("      sent=%s ack=%s recv=%s pmtu=%u rssth=%u rtt=%s/%s ssth=%u cwnd=%u advmss=%u reord=%u rrtt=%s rspace=%u tret=%u\n",
         ago(t->last_data_sent), ago(t->last_ack_recv), ago(t->last_data_recv), t->pmtu, t->rcv_ssthresh, us(t->rtt),
         t->rttvar == 250000 ? "250000" : us(t->rttvar), t->snd_ssthresh, t->snd_cwnd, t->advmss, t->reordering, us(t->rcv_rtt),
         t->rcv_space, t->total_retrans);
  printf("      pace=%s/%s acked=%llu received=%llu notsent=%u minrtt=%s dsin=%u dsout=%u drate=%s deliv=%u sent=%llu wnd=%u/%u\n",
         rate(t->pacing_rate), rate(t->max_pacing_rate), (unsigned long long)t->bytes_acked, (unsigned long long)t->bytes_received,
         t->notsent_bytes, us(t->min_rtt), t->data_segs_in, t->data_segs_out, rate(t->delivery_rate), t->delivered,
         (unsigned long long)(t->bytes_sent - t->bytes_retrans), t->snd_wnd, t->rcv_wnd);
}

// 名前のあるもの: ポートと cookie
static struct {
  char name[16];
  int port;
  uint64_t cookie;
} names[64];
static int nnames;

static void keep(const char *name, int fd) {
  struct sockaddr_in6 a;
  socklen_t l = sizeof a;
  int port = 0;
  if (getsockname(fd, (struct sockaddr *)&a, &l) == 0) port = ntohs(a.sin6_port);
  uint64_t c = 0;
  l = sizeof c;
  getsockopt(fd, SOL_SOCKET, SO_COOKIE, &c, &l);
  snprintf(names[nnames].name, sizeof names[nnames].name, "%s", name);
  names[nnames].port = port;
  names[nnames].cookie = c;
  nnames++;
}

static const char *pname(int port) {
  static char b[4][16];
  static int i;
  if (port == 0) return "0";
  for (int k = nnames - 1; k >= 0; k--)
    if (names[k].port == port) return names[k].name;
  i = (i + 1) % 4;
  snprintf(b[i], sizeof b[i], "%s", port >= P && port < P + 100 ? "P+?" : "eph");
  return b[i];
}

static const char *cname(uint64_t c) {
  if (c == 0) return "0";
  for (int k = 0; k < nnames; k++)
    if (names[k].cookie == c) return names[k].name;
  return "other";
}

static const char *addr(int family, const uint32_t *w) {
  static char b[2][64];
  static int i;
  i ^= 1;
  inet_ntop(family, w, b[i], sizeof b[i]);
  return b[i];
}

static void event(const struct nlmsghdr *h, const struct sockaddr_nl *from) {
  const struct diag_msg *m = NLMSG_DATA(h);
  uint64_t cookie = (uint64_t)m->id.cookie[1] << 32 | m->id.cookie[0];
  printf("  from pid=%u groups=%#x len=%u type=%u flags=%#x seq=%u pid=%u\n", from->nl_pid, from->nl_groups, h->nlmsg_len,
         h->nlmsg_type, h->nlmsg_flags, h->nlmsg_seq, h->nlmsg_pid);
  if (h->nlmsg_type != SOCK_DIAG_BY_FAMILY || h->nlmsg_len < NLMSG_LENGTH(sizeof *m)) return;
  printf("    fam=%u st=%u timer=%u retrans=%u %s:%s -> %s:%s if=%u cookie=%s exp=%u rq=%u wq=%u uid=%u ino=%u\n", m->family,
         m->state, m->timer, m->retrans, addr(m->family, m->id.src), pname(ntohs(m->id.sport)), addr(m->family, m->id.dst),
         pname(ntohs(m->id.dport)), m->id.ifindex, cname(cookie), m->expires, m->rqueue, m->wqueue, m->uid, m->inode);
  const char *p = (const char *)NLMSG_DATA(h) + NLMSG_ALIGN(sizeof *m);
  int left = h->nlmsg_len - NLMSG_LENGTH(NLMSG_ALIGN(sizeof *m));
  while (left >= 4) {
    const struct nlattr *a = (const struct nlattr *)p;
    if (a->nla_len < 4 || a->nla_len > left) {
      printf("    bad attr len %u\n", a->nla_len);
      break;
    }
    const unsigned char *v = (const unsigned char *)(a + 1);
    int vl = a->nla_len - 4;
    if (a->nla_type == 10 && vl == 1) {
      printf("    PROTOCOL %u\n", v[0]);
    } else if (a->nla_type == 2 && vl == (int)sizeof(struct ti)) {
      struct ti t;
      memcpy(&t, v, sizeof t);
      pr(&t);
    } else {
      printf("    attr %u len %d\n", a->nla_type, vl);
    }
    p += NLA_ALIGN(a->nla_len);
    left -= NLA_ALIGN(a->nla_len);
  }
}

// 知らせをみな読む (Linux は workqueue から送る: 少し待つ)
static void events(const char *what, int nl) {
  printf("%s:\n", what);
  int n = 0;
  for (;;) {
    struct pollfd pf = {nl, POLLIN, 0};
    if (poll(&pf, 1, n == 0 ? 300 : 100) <= 0) break;
    char b[8192];
    struct sockaddr_nl from;
    socklen_t fl = sizeof from;
    int r = recvfrom(nl, b, sizeof b, MSG_DONTWAIT, (struct sockaddr *)&from, &fl);
    if (r < 0) {
      printf("  recv: %s\n", strerrorname_np(errno));
      break;
    }
    for (struct nlmsghdr *h = (struct nlmsghdr *)b; NLMSG_OK(h, (unsigned)r); h = NLMSG_NEXT(h, r)) event(h, &from), n++;
  }
  if (n == 0) printf("  (none)\n");
}

static int sock(int af, int type, const char *a, int port) {
  int s = socket(af, type | SOCK_CLOEXEC, 0);
  if (s < 0) {
    printf("socket: %s\n", strerrorname_np(errno));
    exit(2);
  }
  int one = 1;
  setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
  if (a) {
    struct sockaddr_in6 b6 = {0};
    struct sockaddr_in b4 = {0};
    int r;
    if (af == AF_INET6) {
      b6.sin6_family = AF_INET6;
      b6.sin6_port = htons(port);
      inet_pton(AF_INET6, a, &b6.sin6_addr);
      r = bind(s, (struct sockaddr *)&b6, sizeof b6);
    } else {
      b4.sin_family = AF_INET;
      b4.sin_port = htons(port);
      inet_pton(AF_INET, a, &b4.sin_addr);
      r = bind(s, (struct sockaddr *)&b4, sizeof b4);
    }
    if (r < 0) printf("bind %s %d: %s\n", a, port, strerrorname_np(errno));
  }
  return s;
}

static int conn(int af, int type, const char *a, int port) {
  int s = sock(af, type, 0, 0);
  struct sockaddr_in6 b6 = {0};
  struct sockaddr_in b4 = {0};
  int r;
  if (af == AF_INET6) {
    b6.sin6_family = AF_INET6;
    b6.sin6_port = htons(port);
    inet_pton(AF_INET6, a, &b6.sin6_addr);
    r = connect(s, (struct sockaddr *)&b6, sizeof b6);
  } else {
    b4.sin_family = AF_INET;
    b4.sin_port = htons(port);
    inet_pton(AF_INET, a, &b4.sin_addr);
    r = connect(s, (struct sockaddr *)&b4, sizeof b4);
  }
  if (r < 0) printf("connect %s %d: %s\n", a, port, strerrorname_np(errno));
  return s;
}

static int nl_open(unsigned groups) {
  int nl = socket(AF_NETLINK, SOCK_DGRAM | SOCK_CLOEXEC, NETLINK_SOCK_DIAG);
  if (nl < 0) {
    printf("netlink: %s\n", strerrorname_np(errno));
    exit(2);
  }
  struct sockaddr_nl a = {.nl_family = AF_NETLINK, .nl_groups = groups};
  if (bind(nl, (struct sockaddr *)&a, sizeof a) < 0) printf("bind groups %#x: %s\n", groups, strerrorname_np(errno));
  return nl;
}

static char buf[4096];

static void xfer(int a, int b, int n) {
  if (write(a, buf, n) != n) printf("write %d: %s\n", n, strerrorname_np(errno));
  ms(50);
  if (read(b, buf, sizeof buf) != n) printf("read %d: %s\n", n, strerrorname_np(errno));
}

static int acc(int l) {
  int s = accept4(l, 0, 0, SOCK_CLOEXEC);
  if (s < 0) printf("accept: %s\n", strerrorname_np(errno));
  return s;
}

int main(void) {
  int nl = nl_open(0xf);

  int s = sock(AF_INET, SOCK_STREAM, 0, 0);
  keep("t-new", s);
  close(s);
  events("tcp4 never bound", nl);

  s = sock(AF_INET, SOCK_STREAM, "127.0.0.1", P);
  keep("t-bound", s);
  close(s);
  events("tcp4 bound", nl);

  s = sock(AF_INET6, SOCK_STREAM, 0, 0);
  int one = 1;
  setsockopt(s, IPPROTO_IPV6, IPV6_V6ONLY, &one, sizeof one);
  struct sockaddr_in6 b6 = {.sin6_family = AF_INET6, .sin6_port = htons(P + 1), .sin6_addr = IN6ADDR_LOOPBACK_INIT};
  if (bind(s, (struct sockaddr *)&b6, sizeof b6) < 0) printf("bind6: %s\n", strerrorname_np(errno));
  keep("t6-bound", s);
  close(s);
  events("tcp6 bound v6only", nl);

  // listen と、accept を待つ子 (listen を閉じると子は切られる: RST)
  int l = sock(AF_INET, SOCK_STREAM, "127.0.0.1", P + 2);
  listen(l, 4);
  keep("l", l);
  int c = conn(AF_INET, SOCK_STREAM, "127.0.0.1", P + 2);
  keep("c-wait", c);
  ms(100);
  events("connected (nothing yet)", nl);
  close(l);
  events("listener closed with a waiting child", nl);
  int r = read(c, buf, sizeof buf);
  printf("client read: %d %s\n", r, r < 0 ? strerrorname_np(errno) : "");
  close(c);
  events("reset client closed", nl);

  // 自分から閉じる: FIN_WAIT2 で TIME_WAIT のかわりになって消える。相手は CLOSE_WAIT のまま
  l = sock(AF_INET, SOCK_STREAM, "127.0.0.1", P + 3);
  listen(l, 4);
  keep("l2", l);
  c = conn(AF_INET, SOCK_STREAM, "127.0.0.1", P + 3);
  keep("c-act", c);
  s = acc(l);
  keep("s-pas", s);
  xfer(c, s, 10);
  xfer(s, c, 20);
  ms(300);
  events("established (nothing yet)", nl);
  close(c);
  events("active close", nl);
  ms(100);
  close(s);
  events("passive close (LAST_ACK)", nl);

  // 読んでいないものがあって閉じる: RST
  c = conn(AF_INET, SOCK_STREAM, "127.0.0.1", P + 3);
  keep("c-rst", c);
  s = acc(l);
  keep("s-unread", s);
  if (write(c, buf, 5) != 5) printf("write: %s\n", strerrorname_np(errno));
  ms(300);
  close(s);
  events("close with unread data", nl);
  r = write(c, buf, 1);
  printf("client write after reset: %d %s\n", r, r < 0 ? strerrorname_np(errno) : "");
  close(c);
  events("reset client closed", nl);

  // SO_LINGER 0: 切る (tcp_disconnect)
  c = conn(AF_INET, SOCK_STREAM, "127.0.0.1", P + 3);
  keep("c-linger", c);
  s = acc(l);
  keep("s-linger", s);
  xfer(c, s, 7);
  ms(300);
  struct linger lg = {1, 0};
  setsockopt(c, SOL_SOCKET, SO_LINGER, &lg, sizeof lg);
  close(c);
  events("SO_LINGER 0", nl);
  close(s);
  events("reset server closed", nl);
  close(l);
  events("listener closed", nl);

  // IPv6 のつながり
  l = sock(AF_INET6, SOCK_STREAM, "::1", P + 4);
  listen(l, 4);
  keep("l6", l);
  c = conn(AF_INET6, SOCK_STREAM, "::1", P + 4);
  keep("c6", c);
  s = acc(l);
  keep("s6", s);
  xfer(c, s, 3);
  ms(300);
  close(c);
  events("tcp6 active close", nl);
  close(s);
  events("tcp6 passive close", nl);
  close(l);
  events("tcp6 listener closed", nl);

  // UDP
  int u = sock(AF_INET, SOCK_DGRAM, 0, 0);
  keep("u-new", u);
  close(u);
  events("udp4 never bound", nl);
  int u1 = sock(AF_INET, SOCK_DGRAM, "127.0.0.1", P + 5);
  keep("u1", u1);
  int u2 = conn(AF_INET, SOCK_DGRAM, "127.0.0.1", P + 5);
  keep("u2", u2);
  for (int i = 0; i < 3; i++)
    if (write(u2, buf, 100) != 100) printf("udp write: %s\n", strerrorname_np(errno));
  ms(100);
  close(u1);
  events("udp4 bound with 3 unread", nl);
  close(u2);
  events("udp4 connected", nl);
  u = sock(AF_INET6, SOCK_DGRAM, "::", P + 6);
  keep("u6", u);
  close(u);
  events("udp6 dual", nl);

  // 組をえらぶ: INET6_TCP (3) だけ。DROP すれば来ない
  int nl2 = nl_open(0);
  int g = 3;
  if (setsockopt(nl2, SOL_NETLINK, NETLINK_ADD_MEMBERSHIP, &g, sizeof g) < 0) printf("add membership: %s\n", strerrorname_np(errno));
  s = sock(AF_INET, SOCK_STREAM, 0, 0);
  keep("t4-x", s);
  close(s);
  s = sock(AF_INET6, SOCK_STREAM, 0, 0);
  keep("t6-x", s);
  close(s);
  u = sock(AF_INET6, SOCK_DGRAM, 0, 0);
  keep("u6-x", u);
  close(u);
  events("group 3 only", nl2);
  events("all groups", nl);
  if (setsockopt(nl2, SOL_NETLINK, NETLINK_DROP_MEMBERSHIP, &g, sizeof g) < 0) printf("drop membership: %s\n", strerrorname_np(errno));
  s = sock(AF_INET6, SOCK_STREAM, 0, 0);
  keep("t6-y", s);
  close(s);
  events("group 3 dropped", nl2);
  events("all groups again", nl);

  // dup: 最後の fd で消える
  s = sock(AF_INET, SOCK_STREAM, "127.0.0.1", P + 7);
  keep("t-dup", s);
  int d = dup(s);
  close(s);
  events("first of two fds closed", nl);
  close(d);
  events("second fd closed", nl);

  // 子のプロセスが終わる (fd を閉じずに)
  pid_t pid = fork();
  if (pid == 0) {
    int x = sock(AF_INET, SOCK_DGRAM, "127.0.0.1", P + 8);
    (void)x;
    _exit(0);
  }
  waitpid(pid, 0, 0);
  names[nnames].port = P + 8;
  snprintf(names[nnames++].name, 16, "u-child");
  events("child exited", nl);

  // 組に入っているソケットがなければ知らせない (あとから入っても来ない)
  close(nl);
  close(nl2);
  s = sock(AF_INET, SOCK_STREAM, 0, 0);
  close(s);
  nl = nl_open(0xf);
  events("closed while nobody listened", nl);
  return 0;
}
