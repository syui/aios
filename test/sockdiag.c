// NETLINK_SOCK_DIAG (inet_diag: ss が TCP と UDP のソケットの一覧を読む口) が Linux と同じか:
//   一覧 (SOCK_DIAG_BY_FAMILY の NLM_F_DUMP): 家族、状態 (listen、つながり、accept を待つ子、半分閉じたもの、
//     TIME_WAIT、bind しただけのもの: TCPF_BOUND_INACTIVE)、id の sport と dport、昔の TCPDIAG_GETSOCK、
//     INET_DIAG_REQ_PROTOCOL、たのむ属性 (TOS、TCLASS と CLASS_ID、MEMINFO と SKMEMINFO)
//   フィルターのバイトコード (ポートの大小、番地と prefix、写した番地、AUTO、口、JMP) と、だめなもの
//   1 つ (inet_lookup: つながりを先に、なければ listen。cookie、UDP は src と dst が逆)
//   エラー (家族、短いもの、type、SOCK_DESTROY)
// 番地とポートは名前に (tl4 などは決まったポート、cN は connect で決まったもの)、cookie と inode は持っている fd の
// 名前に、uid は自分なら me。一覧はならべてから出す (Linux の表の順は起こすたびにちがう)
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <linux/netlink.h>
#include <netinet/in.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <unistd.h>

#define TCPDIAG_GETSOCK 18
#define SOCK_DIAG_BY_FAMILY 20
#define SOCK_DESTROY 21
#define NOCOOKIE 0xffffffffu

struct sockid {
  uint16_t sport, dport;
  uint32_t src[4], dst[4];
  uint32_t ifindex;
  uint32_t cookie[2];
};
struct req_v2 {
  uint8_t family, protocol, ext, pad;
  uint32_t states;
  struct sockid id;
};
struct req_v1 {
  uint8_t family, src_len, dst_len, ext;
  struct sockid id;
  uint32_t states, dbs;
};
struct diag_msg {
  uint8_t family, state, timer, retrans;
  struct sockid id;
  uint32_t expires, rqueue, wqueue, uid, inode;
};

enum { BC_NOP, BC_JMP, BC_S_GE, BC_S_LE, BC_D_GE, BC_D_LE, BC_AUTO, BC_S_COND, BC_D_COND, BC_DEV_COND, BC_MARK_COND, BC_S_EQ, BC_D_EQ, BC_CGROUP_COND };

#define P 47300
static const char *fixed[] = {"tl4", "tl6d", "tl6o", "tb4", "tb6", "u4", "u4c", "u6"};

// connect で決まったポートと、名前のある fd (cookie と inode)
static int cport[8];
static struct {
  const char *name;
  uint64_t cookie;
  uint64_t ino;
} fds[32];
static int nfds;
static int nl;
static uint32_t me_pid;
static uint32_t seq = 100;
// いまの答えが UDP のものか (UDP の受ける行列は skb の大きさ (truesize) なので、あるかないかだけ出す)
static int is_udp, udp_attr;

static void keep(const char *name, int fd) {
  uint64_t c = 0;
  socklen_t l = sizeof c;
  getsockopt(fd, SOL_SOCKET, SO_COOKIE, &c, &l);
  struct stat st;
  fstat(fd, &st);
  fds[nfds].name = name;
  fds[nfds].cookie = c;
  fds[nfds].ino = st.st_ino;
  nfds++;
}

static int port_of(int fd) {
  struct sockaddr_in6 a;
  socklen_t l = sizeof a;
  getsockname(fd, (struct sockaddr *)&a, &l);
  return ntohs(a.sin6_port);
}

static const char *pname(int port, char *b) {
  if (port == 0) return "0";
  if (port >= P && port < P + 8) return fixed[port - P];
  for (int i = 0; i < 8; i++)
    if (cport[i] == port) {
      sprintf(b, "c%d", i);
      return b;
    }
  return NULL;
}

static const char *en(int e) { return e == 0 ? "0" : strerrorname_np(e); }

// 1 つのメッセージを 1 行に (ポートが自分のものでなければ NULL)
static char *line(const struct nlmsghdr *h) {
  const struct diag_msg *m = NLMSG_DATA(h);
  char b1[16], b2[16], a1[64], a2[64];
  const char *sp = pname(ntohs(m->id.sport), b1), *dp = pname(ntohs(m->id.dport), b2);
  if (!sp || !dp || (m->id.sport == 0)) return NULL;
  int af = m->family == AF_INET6 ? AF_INET6 : AF_INET;
  inet_ntop(af, m->id.src, a1, sizeof a1);
  inet_ntop(af, m->id.dst, a2, sizeof a2);
  uint64_t ck = m->id.cookie[0] | (uint64_t)m->id.cookie[1] << 32;
  const char *ckn = ck ? "new" : "zero", *ino = m->inode ? "?" : "0";
  for (int i = 0; i < nfds; i++) {
    if (fds[i].cookie == ck) ckn = fds[i].name;
    if (m->inode && fds[i].ino == m->inode) ino = fds[i].name;
  }
  char exp[16];
  if (m->timer == 3)
    strcpy(exp, m->expires > 50000 && m->expires <= 60000 ? "60s" : "?");
  else
    strcpy(exp, m->expires ? ">0" : "0");
  char *s, rq[16];
  if (is_udp)
    strcpy(rq, m->rqueue ? "+" : "0");
  else
    sprintf(rq, "%u", m->rqueue);
  int n = asprintf(&s, "%s st%d %s->%s %s %s t%d/%d/%s q%s/%u uid=%s ino=%s ck=%s if%u |", af == AF_INET6 ? "v6" : "v4", m->state, sp, dp, a1, a2,
                   m->timer, m->retrans, exp, rq, m->wqueue, m->uid == getuid() ? "me" : "other", ino, ckn, m->id.ifindex);
  (void)n;
  // 属性
  const struct nlattr *a = (const void *)(m + 1);
  int rest = h->nlmsg_len - NLMSG_LENGTH(sizeof *m);
  while (rest >= (int)sizeof *a && a->nla_len >= sizeof *a && a->nla_len <= rest) {
    const unsigned char *v = (const void *)(a + 1);
    int len = a->nla_len - sizeof *a;
    char t[64];
    switch (a->nla_type) {
    case 8: sprintf(t, " shut=%d", v[0]); break;
    case 5: sprintf(t, " tos=%#x", v[0]); break;
    case 6: sprintf(t, " tclass=%#x", v[0]); break;
    case 11: sprintf(t, " v6only=%d", v[0]); break;
    case 15: sprintf(t, " mark=%u", *(uint32_t *)v); break;
    case 17: sprintf(t, " class=%u", *(uint32_t *)v); break;
    case 22: sprintf(t, " sockopt=%02x%02x", v[0], v[1]); break;
    case 1: sprintf(t, " mem/%d", len); break;
    case 7: sprintf(t, " skmem/%d", len); break;
    default: sprintf(t, " a%d/%d", a->nla_type, len); break;
    }
    char *s2;
    if (asprintf(&s2, "%s%s", s, t) > 0) {
      free(s);
      s = s2;
    }
    rest -= NLA_ALIGN(a->nla_len);
    a = (const void *)((const char *)a + NLA_ALIGN(a->nla_len));
  }
  return s;
}

static int cmp(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

static void send_msg(uint16_t type, uint16_t flags, const void *body, int blen, const void *attrs, int alen) {
  char buf[4096];
  struct nlmsghdr *h = (void *)buf;
  memset(buf, 0, sizeof buf);
  h->nlmsg_len = NLMSG_LENGTH(blen) + alen;
  h->nlmsg_type = type;
  h->nlmsg_flags = flags;
  h->nlmsg_seq = ++seq;
  memcpy(NLMSG_DATA(h), body, blen);
  memcpy((char *)NLMSG_DATA(h) + NLMSG_ALIGN(blen), attrs, alen);
  struct sockaddr_nl to = {.nl_family = AF_NETLINK};
  if (sendto(nl, buf, h->nlmsg_len, 0, (struct sockaddr *)&to, sizeof to) < 0) printf("  send %s\n", en(errno));
}

// 答えを読む: NLMSG_DONE か NLMSG_ERROR まで。自分のソケットの行をならべて出し、終わりを出す
static void answer(const char *what) {
  char *lines[256];
  int n = 0, hdr = 0;
  char buf[65536];
  printf("%s\n", what);
  for (;;) {
    int r = recv(nl, buf, sizeof buf, 0);
    if (r < 0) {
      printf("  recv %s\n", en(errno));
      return;
    }
    for (struct nlmsghdr *h = (void *)buf; NLMSG_OK(h, r); h = NLMSG_NEXT(h, r)) {
      if (h->nlmsg_type == NLMSG_DONE || h->nlmsg_type == NLMSG_ERROR) {
        qsort(lines, n, sizeof *lines, cmp);
        for (int i = 0; i < n; i++) {
          printf("  %s\n", lines[i]);
          free(lines[i]);
        }
        int e = *(int *)NLMSG_DATA(h);
        printf("  %s %s flags=%#x seq=%s\n", h->nlmsg_type == NLMSG_DONE ? "done" : "ack", en(-e), h->nlmsg_flags,
               h->nlmsg_seq == seq ? "ok" : "bad");
        return;
      }
      if (!hdr++)
        printf("  hdr type=%d flags=%#x seq=%s pid=%s\n", h->nlmsg_type, h->nlmsg_flags, h->nlmsg_seq == seq ? "ok" : "bad",
               h->nlmsg_pid == me_pid ? "ok" : "bad");
      char *s = line(h);
      if (s && n < 256) lines[n++] = s;
    }
  }
}

static void dump(const char *what, uint8_t family, uint8_t proto, uint8_t ext, uint32_t states, int sport, int dport, const void *attrs, int alen) {
  struct req_v2 r = {.family = family, .protocol = proto, .ext = ext, .states = states};
  r.id.sport = htons(sport);
  r.id.dport = htons(dport);
  is_udp = proto == IPPROTO_UDP || udp_attr;
  send_msg(SOCK_DIAG_BY_FAMILY, NLM_F_REQUEST | NLM_F_DUMP, &r, sizeof r, attrs, alen);
  answer(what);
}

// バイトコードを INET_DIAG_REQ_BYTECODE の属性に
static int bc_attr(char *out, const void *code, int len) {
  struct nlattr *a = (void *)out;
  a->nla_len = NLA_HDRLEN + len;
  a->nla_type = 1;
  memcpy(out + NLA_HDRLEN, code, len);
  return NLA_ALIGN(a->nla_len);
}

static void bc(const char *what, uint8_t family, uint8_t proto, const void *code, int len) {
  char a[512];
  int alen = bc_attr(a, code, len);
  dump(what, family, proto, 0, 0xfff | 1 << 13, 0, 0, a, alen);
}

struct op {
  uint8_t code, yes;
  uint16_t no;
};

// 条件 1 つ (合えば終わりへ、合わなければ終わりの先へ)
static int cond_port(struct op *o, int code, int port) {
  o[0] = (struct op){code, 8, 12};
  o[1] = (struct op){0, 0, port};
  return 8;
}

static int hostcond(unsigned char *o, int code, int family, int plen, int port, const char *addr) {
  int alen = family == AF_INET ? 4 : family == AF_INET6 ? 16 : 0;
  int len = 4 + 8 + alen;
  o[0] = code;
  o[1] = len;
  *(uint16_t *)(o + 2) = len + 4;
  o[4] = family;
  o[5] = plen;
  o[6] = o[7] = 0;
  memcpy(o + 8, &port, 4);
  if (alen) inet_pton(family, addr, o + 12);
  return len;
}

static void exact(const char *what, uint16_t type, uint8_t family, uint8_t proto, const char *src, int sport, const char *dst, int dport, uint64_t cookie) {
  struct req_v2 r = {.family = family, .protocol = proto};
  int af = family == AF_INET6 ? AF_INET6 : AF_INET;
  if (src) inet_pton(af, src, r.id.src);
  if (dst) inet_pton(af, dst, r.id.dst);
  r.id.sport = htons(sport);
  r.id.dport = htons(dport);
  r.id.cookie[0] = cookie;
  r.id.cookie[1] = cookie >> 32;
  is_udp = proto == IPPROTO_UDP;
  send_msg(type, NLM_F_REQUEST | NLM_F_ACK, &r, sizeof r, NULL, 0);
  answer(what);
}

static uint64_t cookie_of(const char *name) {
  for (int i = 0; i < nfds; i++)
    if (!strcmp(fds[i].name, name)) return fds[i].cookie;
  return 0;
}

static int tcp(int af) { return socket(af, SOCK_STREAM, 0); }

static int listen_on(int af, const char *addr, int port, int v6only) {
  int fd = tcp(af), one = 1;
  setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
  if (af == AF_INET6) setsockopt(fd, IPPROTO_IPV6, IPV6_V6ONLY, &v6only, sizeof v6only);
  struct sockaddr_in6 a6 = {.sin6_family = AF_INET6, .sin6_port = htons(port)};
  struct sockaddr_in a4 = {.sin_family = AF_INET, .sin_port = htons(port)};
  int r = af == AF_INET6 ? (inet_pton(AF_INET6, addr, &a6.sin6_addr), bind(fd, (void *)&a6, sizeof a6)) : (inet_pton(AF_INET, addr, &a4.sin_addr), bind(fd, (void *)&a4, sizeof a4));
  if (r < 0) printf("bind %d %s\n", port, en(errno));
  return fd;
}

static int conn(int af, const char *addr, int port) {
  int fd = tcp(af);
  struct sockaddr_in6 a6 = {.sin6_family = AF_INET6, .sin6_port = htons(port)};
  struct sockaddr_in a4 = {.sin_family = AF_INET, .sin_port = htons(port)};
  int r = af == AF_INET6 ? (inet_pton(AF_INET6, addr, &a6.sin6_addr), connect(fd, (void *)&a6, sizeof a6)) : (inet_pton(AF_INET, addr, &a4.sin_addr), connect(fd, (void *)&a4, sizeof a4));
  if (r < 0) printf("connect %d %s\n", port, en(errno));
  return fd;
}

static int udp(int af, const char *addr, int port) {
  int fd = socket(af, SOCK_DGRAM, 0);
  struct sockaddr_in6 a6 = {.sin6_family = AF_INET6, .sin6_port = htons(port)};
  struct sockaddr_in a4 = {.sin_family = AF_INET, .sin_port = htons(port)};
  int r = af == AF_INET6 ? (inet_pton(AF_INET6, addr, &a6.sin6_addr), bind(fd, (void *)&a6, sizeof a6)) : (inet_pton(AF_INET, addr, &a4.sin_addr), bind(fd, (void *)&a4, sizeof a4));
  if (r < 0) printf("bind udp %d %s\n", port, en(errno));
  return fd;
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);
  int one = 1;
  // ---- ソケット ----
  int tl4 = listen_on(AF_INET, "127.0.0.1", P, 0);
  listen(tl4, 5);
  int tl6d = listen_on(AF_INET6, "::", P + 1, 0);
  int tc = 0x20;
  setsockopt(tl6d, IPPROTO_IPV6, IPV6_TCLASS, &tc, sizeof tc);
  listen(tl6d, 4);
  int tl6o = listen_on(AF_INET6, "::1", P + 2, 1);
  listen(tl6o, 3);
  int tb4 = listen_on(AF_INET, "127.0.0.1", P + 3, 0);
  setsockopt(tb4, IPPROTO_IP, IP_BIND_ADDRESS_NO_PORT, &one, sizeof one);
  int tb6 = listen_on(AF_INET6, "::1", P + 4, 1);
  int unbound = tcp(AF_INET);
  // c0: tl4 につないで accept (s0)。c0 から 3 バイト送って s0 は読まない。c0 は TOS と SO_PRIORITY
  int c0 = conn(AF_INET, "127.0.0.1", P);
  int tos = 0x10, prio = 3;
  setsockopt(c0, IPPROTO_IP, IP_TOS, &tos, sizeof tos);
  setsockopt(c0, SOL_SOCKET, SO_PRIORITY, &prio, sizeof prio);
  int s0 = accept(tl4, NULL, NULL);
  if (write(c0, "abc", 3) != 3) printf("write %s\n", en(errno));
  // c2: IPv4 で IPv6 の両方の listen (tl6d) に (受けたものは写した番地)
  int c2 = conn(AF_INET, "127.0.0.1", P + 1);
  int s2 = accept(tl6d, NULL, NULL);
  // c3: IPv6 だけの listen (tl6o) に
  int c3 = conn(AF_INET6, "::1", P + 2);
  int s3 = accept(tl6o, NULL, NULL);
  // c4: 先に閉じて TIME_WAIT に
  int c4 = conn(AF_INET, "127.0.0.1", P);
  int s4 = accept(tl4, NULL, NULL);
  // c5: shutdown(SHUT_WR) で FIN_WAIT2 (s5 は CLOSE_WAIT)
  int c5 = conn(AF_INET, "127.0.0.1", P);
  int s5 = accept(tl4, NULL, NULL);
  // c1: tl4 につなぐが accept しない (listen の行列に 1 つ。accept はつないだ順なので最後に)
  int c1 = conn(AF_INET, "127.0.0.1", P);
  int u4 = udp(AF_INET, "127.0.0.1", P + 5);
  setsockopt(u4, IPPROTO_IP, IP_RECVERR, &one, sizeof one);
  setsockopt(u4, IPPROTO_IP, IP_FREEBIND, &one, sizeof one);
  int u4c = udp(AF_INET, "127.0.0.1", P + 6);
  struct sockaddr_in ua = {.sin_family = AF_INET, .sin_port = htons(P + 5), .sin_addr = {htonl(INADDR_LOOPBACK)}};
  connect(u4c, (void *)&ua, sizeof ua);
  send(u4c, "hello", 5, 0);
  int u6 = udp(AF_INET6, "::1", P + 7);
  int un = socket(AF_INET, SOCK_DGRAM, 0);
  (void)unbound;
  (void)un;
  int cs[] = {c0, c1, c2, c3, c4, c5};
  for (int i = 0; i < 6; i++) cport[i] = port_of(cs[i]);
  const char *names[] = {"tl4", "tl6d", "tl6o", "tb4", "tb6", "c0", "s0", "c1", "c2", "s2", "c3", "s3", "c4", "c5", "s5", "u4", "u4c", "u6"};
  int nfd[] = {tl4, tl6d, tl6o, tb4, tb6, c0, s0, c1, c2, s2, c3, s3, c4, c5, s5, u4, u4c, u6};
  for (int i = 0; i < 18; i++) keep(names[i], nfd[i]);
  close(c4);
  usleep(50000);
  close(s4);
  shutdown(c5, SHUT_WR);
  usleep(300000);

  nl = socket(AF_NETLINK, SOCK_RAW, 4);
  if (nl < 0) {
    printf("socket NETLINK_SOCK_DIAG %s\n", en(errno));
    return 1;
  }
  struct sockaddr_nl sa = {.nl_family = AF_NETLINK};
  bind(nl, (void *)&sa, sizeof sa);
  socklen_t sl = sizeof sa;
  getsockname(nl, (void *)&sa, &sl);
  me_pid = sa.nl_pid;

  // ---- 一覧 ----
  dump("tcp4 all", AF_INET, IPPROTO_TCP, 0, 0xfff, 0, 0, NULL, 0);
  dump("tcp4 bound-inactive", AF_INET, IPPROTO_TCP, 0, 1 << 13, 0, 0, NULL, 0);
  dump("tcp6 all+bound", AF_INET6, IPPROTO_TCP, 0, 0x3fff, 0, 0, NULL, 0);
  dump("tcp4 listen", AF_INET, IPPROTO_TCP, 0, 1 << 10, 0, 0, NULL, 0);
  dump("tcp4 established", AF_INET, IPPROTO_TCP, 0, 1 << 1, 0, 0, NULL, 0);
  dump("tcp4 time-wait fin-wait2 close-wait", AF_INET, IPPROTO_TCP, 0, 1 << 6 | 1 << 5 | 1 << 8, 0, 0, NULL, 0);
  dump("tcp4 sport=tl4", AF_INET, IPPROTO_TCP, 0, 0xfff, P, 0, NULL, 0);
  dump("tcp4 dport=tl4", AF_INET, IPPROTO_TCP, 0, 0xfff, 0, P, NULL, 0);
  dump("tcp4 states=0", AF_INET, IPPROTO_TCP, 0, 0, 0, 0, NULL, 0);
  dump("tcp6 ext tos tclass", AF_INET6, IPPROTO_TCP, 1 << 4 | 1 << 5, 0x3fff, 0, 0, NULL, 0);
  dump("tcp4 ext tos tclass sport=c0", AF_INET, IPPROTO_TCP, 1 << 4 | 1 << 5, 0xfff, cport[0], 0, NULL, 0);
  dump("udp4 all", AF_INET, IPPROTO_UDP, 0, 0xfff, 0, 0, NULL, 0);
  dump("udp4 established", AF_INET, IPPROTO_UDP, 0, 1 << 1, 0, 0, NULL, 0);
  dump("udp6 all", AF_INET6, IPPROTO_UDP, 0, 0xfff, 0, 0, NULL, 0);
  dump("udp4 ext mem skmem dport=u4", AF_INET, IPPROTO_UDP, 1 << 0 | 1 << 6, 0xfff, 0, P + 5, NULL, 0);
  // 昔の TCPDIAG_GETSOCK (家族は AF_UNSPEC: 両方)
  {
    struct req_v1 r = {.family = AF_INET, .states = 0xfff};
    is_udp = 0;
    send_msg(TCPDIAG_GETSOCK, NLM_F_REQUEST | NLM_F_ROOT | NLM_F_MATCH, &r, sizeof r, NULL, 0);
    answer("compat dump");
    send_msg(TCPDIAG_GETSOCK, NLM_F_REQUEST | NLM_F_DUMP, &r, sizeof r - 4, NULL, 0);
    answer("compat short");
  }
  // INET_DIAG_REQ_PROTOCOL (u32 でなければ EINVAL。道具のない protocol は DONE の ENOENT)
  {
    char a[16];
    struct nlattr *na = (void *)a;
    na->nla_len = NLA_HDRLEN + 4;
    na->nla_type = 3;
    uint32_t v = IPPROTO_UDP;
    memcpy(a + NLA_HDRLEN, &v, 4);
    udp_attr = 1;
    dump("protocol attr udp (sdiag tcp)", AF_INET, IPPROTO_TCP, 0, 0xfff, 0, 0, a, 8);
    udp_attr = 0;
    v = 262;
    memcpy(a + NLA_HDRLEN, &v, 4);
    dump("protocol attr mptcp", AF_INET, IPPROTO_TCP, 0, 0xfff, 0, 0, a, 8);
    na->nla_len = NLA_HDRLEN + 2;
    dump("protocol attr short", AF_INET, IPPROTO_TCP, 0, 0xfff, 0, 0, a, 8);
    dump("sdiag_protocol raw", AF_INET, IPPROTO_RAW, 0, 0xfff, 0, 0, NULL, 0);
  }

  // ---- バイトコード ----
  {
    struct op o[16];
    unsigned char b[128];
    // sport >= P+1 かつ sport <= P+3 (connect で決まるポートは起こすたびにちがうので、決まったポートの間で)
    o[0] = (struct op){BC_S_GE, 8, 20};
    o[1] = (struct op){0, 0, P + 1};
    o[2] = (struct op){BC_S_LE, 8, 12};
    o[3] = (struct op){0, 0, P + 3};
    bc("bc tl6d<=sport<=tb4 (tcp4)", AF_INET, IPPROTO_TCP, o, 16);
    bc("bc tl6d<=sport<=tb4 (tcp6)", AF_INET6, IPPROTO_TCP, o, 16);
    int n = cond_port(o, BC_D_EQ, P);
    bc("bc dport==tl4 (tcp4)", AF_INET, IPPROTO_TCP, o, n);
    n = cond_port(o, BC_S_EQ, P + 5);
    bc("bc sport==u4 (udp4)", AF_INET, IPPROTO_UDP, o, n);
    n = hostcond(b, BC_S_COND, AF_INET, 32, -1, "127.0.0.1");
    bc("bc src 127.0.0.1/32 (tcp6: mapped)", AF_INET6, IPPROTO_TCP, b, n);
    n = hostcond(b, BC_D_COND, AF_INET6, 128, -1, "::1");
    bc("bc dst ::1/128 (tcp6)", AF_INET6, IPPROTO_TCP, b, n);
    n = hostcond(b, BC_S_COND, AF_INET, 8, P, "127.9.9.9");
    bc("bc src 127.0.0.0/8 port tl4 (tcp4)", AF_INET, IPPROTO_TCP, b, n);
    n = hostcond(b, BC_D_COND, AF_UNSPEC, 0, P + 1, NULL);
    bc("bc dst any port tl6d (tcp4)", AF_INET, IPPROTO_TCP, b, n);
    o[0] = (struct op){BC_AUTO, 4, 8};
    bc("bc auto (tcp4)", AF_INET, IPPROTO_TCP, o, 4);
    o[0] = (struct op){BC_DEV_COND, 8, 12};
    o[1] = (struct op){0, 0, 0};
    bc("bc dev 0 (udp6)", AF_INET6, IPPROTO_UDP, o, 8);
    // NOP と JMP (JMP は no へ: 終わりの先なので何も通らない)
    o[0] = (struct op){BC_NOP, 4, 0};
    o[1] = (struct op){BC_JMP, 4, 8};
    bc("bc nop jmp (udp4)", AF_INET, IPPROTO_UDP, o, 8);
    // だめなもの
    o[0] = (struct op){BC_MARK_COND, 12, 16};
    o[1] = (struct op){0, 0, 0};
    o[2] = (struct op){0, 0, 0};
    bc("bc mark (not admin)", AF_INET, IPPROTO_TCP, o, 12);
    o[0] = (struct op){BC_CGROUP_COND, 12, 16};
    bc("bc cgroup", AF_INET, IPPROTO_TCP, o, 12);
    o[0] = (struct op){99, 4, 8};
    bc("bc unknown op", AF_INET, IPPROTO_TCP, o, 4);
    bc("bc too short", AF_INET, IPPROTO_TCP, o, 2);
    o[0] = (struct op){BC_S_GE, 6, 12};
    o[1] = (struct op){0, 0, P};
    bc("bc yes not aligned", AF_INET, IPPROTO_TCP, o, 8);
    o[0] = (struct op){BC_S_GE, 8, 16};
    bc("bc no too far", AF_INET, IPPROTO_TCP, o, 8);
    // JMP の行き先が op のまん中 (S_GE のポートのところ)
    o[0] = (struct op){BC_JMP, 4, 8};
    o[1] = (struct op){BC_S_GE, 8, 12};
    o[2] = (struct op){0, 0, P};
    bc("bc jump into op", AF_INET, IPPROTO_TCP, o, 12);
    n = hostcond(b, BC_S_COND, AF_INET, 33, -1, "127.0.0.1");
    bc("bc prefix too long", AF_INET, IPPROTO_TCP, b, n);
    n = hostcond(b, BC_S_COND, AF_INET6, 0, -1, "::");
    bc("bc hostcond short", AF_INET, IPPROTO_TCP, b, n - 4);
    b[4] = 7;
    bc("bc hostcond family 7", AF_INET, IPPROTO_TCP, b, n);
  }

  // ---- 1 つ ----
  exact("exact tcp4 listen tl4", SOCK_DIAG_BY_FAMILY, AF_INET, IPPROTO_TCP, "127.0.0.1", P, NULL, 0, ~0ull);
  exact("exact tcp4 s0 (tl4->c0)", SOCK_DIAG_BY_FAMILY, AF_INET, IPPROTO_TCP, "127.0.0.1", P, "127.0.0.1", cport[0], ~0ull);
  exact("exact tcp4 c0 cookie", SOCK_DIAG_BY_FAMILY, AF_INET, IPPROTO_TCP, "127.0.0.1", cport[0], "127.0.0.1", P, cookie_of("c0"));
  exact("exact tcp4 c0 wrong cookie", SOCK_DIAG_BY_FAMILY, AF_INET, IPPROTO_TCP, "127.0.0.1", cport[0], "127.0.0.1", P, cookie_of("c0") + 1000);
  exact("exact tcp4 c4 time-wait", SOCK_DIAG_BY_FAMILY, AF_INET, IPPROTO_TCP, "127.0.0.1", cport[4], "127.0.0.1", P, cookie_of("c4"));
  exact("exact tcp6 mapped s2", SOCK_DIAG_BY_FAMILY, AF_INET6, IPPROTO_TCP, "::ffff:127.0.0.1", P + 1, "::ffff:127.0.0.1", cport[2], ~0ull);
  exact("exact tcp6 s3", SOCK_DIAG_BY_FAMILY, AF_INET6, IPPROTO_TCP, "::1", P + 2, "::1", cport[3], ~0ull);
  exact("exact tcp6 listen tl6d", SOCK_DIAG_BY_FAMILY, AF_INET6, IPPROTO_TCP, "::1", P + 1, NULL, 0, ~0ull);
  exact("exact tcp4 nothing", SOCK_DIAG_BY_FAMILY, AF_INET, IPPROTO_TCP, "127.0.0.1", P + 9, NULL, 0, ~0ull);
  exact("exact tcp4 bound-only tb4", SOCK_DIAG_BY_FAMILY, AF_INET, IPPROTO_TCP, "127.0.0.1", P + 3, NULL, 0, ~0ull);
  exact("exact udp4 u4 (src is the peer)", SOCK_DIAG_BY_FAMILY, AF_INET, IPPROTO_UDP, "127.0.0.1", 9, "127.0.0.1", P + 5, ~0ull);
  exact("exact udp4 u4c", SOCK_DIAG_BY_FAMILY, AF_INET, IPPROTO_UDP, "127.0.0.1", P + 5, "127.0.0.1", P + 6, cookie_of("u4c"));
  exact("exact udp4 u4c wrong cookie", SOCK_DIAG_BY_FAMILY, AF_INET, IPPROTO_UDP, "127.0.0.1", P + 5, "127.0.0.1", P + 6, 12345);
  exact("exact udp6 u6", SOCK_DIAG_BY_FAMILY, AF_INET6, IPPROTO_UDP, "::1", 9, "::1", P + 7, ~0ull);
  exact("exact udp4 nothing", SOCK_DIAG_BY_FAMILY, AF_INET, IPPROTO_UDP, "127.0.0.1", 9, "127.0.0.1", P + 9, ~0ull);
  exact("exact raw", SOCK_DIAG_BY_FAMILY, AF_INET, IPPROTO_RAW, "127.0.0.1", P, NULL, 0, ~0ull);
  exact("destroy tcp4 c0", SOCK_DESTROY, AF_INET, IPPROTO_TCP, "127.0.0.1", cport[0], "127.0.0.1", P, ~0ull);
  exact("destroy raw", SOCK_DESTROY, AF_INET, IPPROTO_RAW, "127.0.0.1", cport[0], "127.0.0.1", P, ~0ull);
  {
    struct req_v1 r = {.family = AF_INET};
    inet_pton(AF_INET, "127.0.0.1", r.id.src);
    r.id.sport = htons(P);
    r.id.cookie[0] = r.id.cookie[1] = NOCOOKIE;
    send_msg(TCPDIAG_GETSOCK, NLM_F_REQUEST | NLM_F_ACK, &r, sizeof r, NULL, 0);
    answer("compat exact tl4");
    r.family = AF_UNIX;
    send_msg(TCPDIAG_GETSOCK, NLM_F_REQUEST | NLM_F_ACK, &r, sizeof r, NULL, 0);
    answer("compat exact family unix");
  }

  // ---- エラー ----
  {
    struct req_v2 r = {.family = AF_UNIX, .states = ~0u};
    send_msg(SOCK_DIAG_BY_FAMILY, NLM_F_REQUEST | NLM_F_DUMP, &r, sizeof r, NULL, 0);
    answer("family unix");
    r.family = AF_NETLINK;
    send_msg(SOCK_DIAG_BY_FAMILY, NLM_F_REQUEST | NLM_F_DUMP, &r, sizeof r, NULL, 0);
    answer("family netlink");
    r.family = 45;
    send_msg(SOCK_DIAG_BY_FAMILY, NLM_F_REQUEST | NLM_F_DUMP, &r, sizeof r, NULL, 0);
    answer("family 45");
    r.family = 46;
    send_msg(SOCK_DIAG_BY_FAMILY, NLM_F_REQUEST | NLM_F_DUMP, &r, sizeof r, NULL, 0);
    answer("family 46 (AF_MAX)");
    r.family = AF_INET;
    send_msg(SOCK_DIAG_BY_FAMILY, NLM_F_REQUEST | NLM_F_DUMP, &r, 1, NULL, 0);
    answer("body 1 byte");
    send_msg(SOCK_DIAG_BY_FAMILY, NLM_F_REQUEST | NLM_F_DUMP, &r, 2, NULL, 0);
    answer("body 2 bytes inet");
    send_msg(SOCK_DIAG_BY_FAMILY, NLM_F_REQUEST | NLM_F_DUMP, &r, sizeof r - 4, NULL, 0);
    answer("body 52 bytes inet");
    int types[] = {16, 17, 19, 22, 100};
    for (int i = 0; i < 5; i++) {
      char w[32];
      sprintf(w, "type %d", types[i]);
      send_msg(types[i], NLM_F_REQUEST | NLM_F_DUMP, &r, sizeof r, NULL, 0);
      answer(w);
    }
    send_msg(SOCK_DIAG_BY_FAMILY, NLM_F_ACK, &r, sizeof r, NULL, 0);
    answer("no NLM_F_REQUEST, ack");
    send_msg(NLMSG_NOOP, NLM_F_REQUEST | NLM_F_ACK, &r, sizeof r, NULL, 0);
    answer("NLMSG_NOOP, ack");
    send_msg(SOCK_DIAG_BY_FAMILY, NLM_F_REQUEST | NLM_F_DUMP | NLM_F_ACK, &(struct req_v2){.family = AF_INET, .protocol = IPPROTO_UDP, .states = 1 << 1}, sizeof r, NULL, 0);
    answer("dump with NLM_F_ACK");
    usleep(20000);
    char buf[256];
    int k = recv(nl, buf, sizeof buf, MSG_DONTWAIT);
    printf("after dump: %s\n", k < 0 ? en(errno) : "more");
    send_msg(SOCK_DIAG_BY_FAMILY, 0, &r, sizeof r, NULL, 0);
    usleep(20000);
    k = recv(nl, buf, sizeof buf, MSG_DONTWAIT);
    printf("no flags: %s\n", k < 0 ? en(errno) : "answered");
  }
  // cookie はかわらない (2 度目の一覧でも同じ: 決めたら覚えている)
  {
    uint64_t c = 0;
    socklen_t l = sizeof c;
    getsockopt(s0, SOL_SOCKET, SO_COOKIE, &c, &l);
    printf("s0 cookie same: %s\n", c == cookie_of("s0") ? "yes" : "no");
  }
  return 0;
}
