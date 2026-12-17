// cef-shim: CEF (libcef.so、Chromium をほかのプログラムの中に入れる部品) がリンクしているだけで、画面を持たない形
// (--ozone-platform=headless) では使わないライブラリの、小さなかわり。名前は names (ライブラリ 版 関数) にある。
// airse (Unreal Engine) の画面の部品は web で、CEF が描く。そのために本物を入れると、Arch のパッケージが 57 来る。
//
// 実機で、本物のライブラリを呼んだところを全部書き出してみると、527 のうち 46 だけだった (起動、画面の部品、終わるまで)。
// その 46 は、本物が「つながらない」「見つからない」と答えたときと同じに、ここで答える:
//   dbus   バスはない。送る文は作れるが、どこにも行かない
//   glib   CEF は、Unreal Engine に呼ばれて動くので、glib のループは回らない。元になるものを作れればよい
//   nss    証明書の倉はからっぽ。サイトの証明書は Chromium の中の根 (Chrome Root Store) で確かめるので、そのまま
//   udev   見はりはできない (aios に udevd はない)
// ほかが呼ばれたら 0 を返して、stderr に 1 度だけ名前を書く。
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/time.h>
#include <unistd.h>

#define API __attribute__((visibility("default")))

__attribute__((noinline)) static long unexpected(const char *name, atomic_flag *said) {
  if (!atomic_flag_test_and_set(said)) {
    char b[128] = "cef-shim: ";
    strncat(b, name, 80);
    strcat(b, " was called, and does nothing here\n");
    (void)!write(2, b, strlen(b));
  }
  return 0;
}
#define STUB(name) API long name(void) { static atomic_flag said = ATOMIC_FLAG_INIT; return unexpected(#name, &said); }
#include "stubs.h"

// 中身を見られない相手に渡す、からの物
static long nothing[32];

// ---- libdbus ----

struct error { const char *name, *message; unsigned flags; void *pad; };
struct message { atomic_int refs; int type; char *text[4]; };  // path、interface、member、destination

API void dbus_error_init(struct error *e) { memset(e, 0, sizeof *e); }
API void dbus_error_free(struct error *e) { memset(e, 0, sizeof *e); }
API unsigned dbus_error_is_set(const struct error *e) { return e->name != 0; }
API unsigned dbus_threads_init_default(void) { return 1; }

static void *no_bus(struct error *e) {
  if (e) e->name = "org.freedesktop.DBus.Error.NoServer", e->message = "there is no D-Bus here";
  return 0;
}
API void *dbus_bus_get(int type, struct error *e) { return no_bus(e); }
API void *dbus_bus_get_private(int type, struct error *e) { return no_bus(e); }
API void *dbus_connection_open(const char *address, struct error *e) { return no_bus(e); }
API void *dbus_connection_open_private(const char *address, struct error *e) { return no_bus(e); }

API unsigned dbus_validate_bus_name(const char *s, struct error *e) { return 1; }
API unsigned dbus_validate_interface(const char *s, struct error *e) { return 1; }
API unsigned dbus_validate_member(const char *s, struct error *e) { return 1; }

API struct message *dbus_message_new(int type) {
  struct message *m = calloc(1, sizeof *m);
  if (m) m->refs = 1, m->type = type;
  return m;
}
API struct message *dbus_message_ref(struct message *m) { m->refs++; return m; }
API void dbus_message_unref(struct message *m) {
  if (--m->refs) return;
  for (int i = 0; i < 4; i++) free(m->text[i]);
  free(m);
}
static unsigned set(struct message *m, int i, const char *s) {
  char *old = m->text[i];
  m->text[i] = s ? strdup(s) : 0;
  free(old);
  return !s || m->text[i];
}
API unsigned dbus_message_set_path(struct message *m, const char *s) { return set(m, 0, s); }
API unsigned dbus_message_set_interface(struct message *m, const char *s) { return set(m, 1, s); }
API unsigned dbus_message_set_member(struct message *m, const char *s) { return set(m, 2, s); }
API unsigned dbus_message_set_destination(struct message *m, const char *s) { return set(m, 3, s); }
API const char *dbus_message_get_path(struct message *m) { return m->text[0]; }
API const char *dbus_message_get_interface(struct message *m) { return m->text[1]; }
API const char *dbus_message_get_member(struct message *m) { return m->text[2]; }
API const char *dbus_message_get_destination(struct message *m) { return m->text[3]; }
API int dbus_message_get_type(struct message *m) { return m->type; }

// 文の中身は、書いたことにするだけ。読むときは、なにも入っていない
API void dbus_message_iter_init_append(struct message *m, void *iter) { memset(iter, 0, 72); }
API unsigned dbus_message_iter_append_basic(void *iter, int type, const void *value) { return 1; }
API unsigned dbus_message_iter_append_fixed_array(void *iter, int type, const void *value, int n) { return 1; }
API unsigned dbus_message_iter_open_container(void *iter, int type, const char *sig, void *sub) { memset(sub, 0, 72); return 1; }
API unsigned dbus_message_iter_close_container(void *iter, void *sub) { return 1; }

// ---- libglib ----

// GSource は呼ぶ側が size を決めて、うしろに自分のものを置く。数えるものは前に置く
struct source { atomic_int refs; int attached; long pad; };
#define SOURCE(p) ((struct source *)(p) - 1)

API void *g_main_context_default(void) { return nothing; }
API void *g_source_new(void *funcs, unsigned size) {
  struct source *s = calloc(1, sizeof *s + size);
  if (!s) abort();
  s->refs = 1;
  return s + 1;
}
API void g_source_unref(void *p) {
  if (!--SOURCE(p)->refs) free(SOURCE(p));
}
API unsigned g_source_attach(void *p, void *context) {
  SOURCE(p)->refs++;
  SOURCE(p)->attached = 1;
  return 1;
}
API void g_source_destroy(void *p) {
  if (SOURCE(p)->attached) SOURCE(p)->attached = 0, g_source_unref(p);
}
API void g_source_add_poll(void *p, void *fd) {}
API void g_source_set_can_recurse(void *p, int yes) {}
API void g_source_set_priority(void *p, int n) {}
API unsigned g_log_set_handler(const char *domain, int levels, void *f, void *data) { return 1; }
API const char *const *g_get_language_names(void) {
  static const char *const names[] = {"C", 0};
  return names;
}

// ---- libnspr4、libnss3 ----

API void PR_Init(int type, int priority, unsigned max) {}
API int64_t PR_Now(void) {
  struct timeval t;
  gettimeofday(&t, 0);
  return t.tv_sec * 1000000LL + t.tv_usec;
}
API int PR_GetError(void) { return 0; }
API int PR_GetOSError(void) { return 0; }
API int PR_GetErrorTextLength(void) { return 0; }
API const char *PR_ErrorToName(int code) { return ""; }

// SECMODModule のはじめ: arena、internal、loaded
static struct { void *arena; int internal, loaded; long rest[30]; } module = {.loaded = 1};

API int NSS_VersionCheck(const char *want) { return 1; }
API int NSS_IsInitialized(void) { return 1; }
API int NSS_InitReadWrite(const char *dir) { return 0; }
API int NSS_NoDB_Init(const char *dir) { return 0; }
API int NSS_SetAlgorithmPolicy(int tag, unsigned set, unsigned clear) { return 0; }
API void PK11_SetPasswordFunc(void *f) {}
API void *PK11_GetInternalKeySlot(void) { return nothing; }
API void *PK11_ReferenceSlot(void *slot) { return slot; }
API void PK11_FreeSlot(void *slot) {}
API int PK11_NeedUserInit(void *slot) { return 0; }
API void *SECMOD_LoadUserModule(char *spec, void *parent, int recurse) { return &module; }
API void SECMOD_DestroyModule(void *m) {}
API void *CERT_GetDefaultCertDB(void) { return nothing; }
API void *CERT_FindCertByDERCert(void *db, void *der) { return 0; }
API void *CERT_CreateSubjectCertList(void *list, void *db, void *name, int64_t when, int valid_only) { return 0; }

// ---- libudev ----

API void *udev_new(void) { return nothing; }
API void *udev_unref(void *u) { return 0; }
API void *udev_monitor_new_from_netlink(void *u, const char *name) { return 0; }
