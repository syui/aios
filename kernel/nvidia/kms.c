// 画面の部品 NVKMS (src/nvidia-modeset) が OS に求める関数 (nvidia-modeset-os-interface.h)。ふるまいは Linux 用のつなぎ
// (kernel-open/nvidia-modeset/nvidia-modeset-linux.c) と同じに。モジュールの引数はみな既定のまま。RM は同じカーネルの中なので
// じかに呼ぶ
#include "nvidia-modeset-os-interface.h"
#include "nvkms.h"
#include "nvkms-ioctl.h"
#include "aios.h"

struct nvidia_stack_s;
void rm_kernel_rmapi_op(struct nvidia_stack_s *sp, void *ops); // RM のもの (nv.h)

// NVKMS の中に入るときの 1 つのロック (nvkms_lock) と、スリープとの入れかわり (nvkms_pm_lock)
static struct aios_sem lock = { 1 };
static struct aios_rw pm;

enum { PERM = 1, FAULT = 14, NOTTY = 25 };

// ---- 設定の既定 ----

NvBool nvkms_test_fail_alloc_core_channel(enum NvKmsFailAllocCoreChannelMethod m) { return NV_FALSE; }
enum NvKmsFrlRateForce nvkms_force_frl_rate(void) { return NVKMS_FRL_RATE_FORCE_NONE; }
NvBool nvkms_conceal_vrr_caps(void) { return NV_FALSE; }
NvBool nvkms_enhanced_pcon_support(void) { return NV_FALSE; }
NvBool nvkms_output_rounding_fix(void) { return NV_TRUE; }
NvBool nvkms_disable_hdmi_frl(void) { return NV_FALSE; }
NvBool nvkms_disable_vrr_memclk_switch(void) { return NV_FALSE; }
NvBool nvkms_hdmi_deepcolor(void) { return NV_TRUE; }
NvU32 nvkms_max_output_color_bpc(void) { return 10; }
NvBool nvkms_opportunistic_display_sync(void) { return NV_TRUE; }
enum NvKmsDebugForceColorSpace nvkms_debug_force_color_space(void) { return NVKMS_DEBUG_FORCE_COLOR_SPACE_NONE; }
NvBool nvkms_enable_overlay_layers(void) { return NV_TRUE; }
NvBool nvkms_opportunistic_flip_sync(void) { return NV_TRUE; }
NvBool nvkms_debug_logging(void) { return NV_FALSE; }
NvBool nvkms_kernel_supports_syncpts(void) { return NV_FALSE; }
NvBool nvkms_syncpt_op(enum NvKmsSyncPtOp op, NvKmsSyncPtOpParams *p) { return NV_FALSE; }
NvBool nvkms_allow_write_combining(void) { return NV_TRUE; }
void nvkms_extcon_report_hdmi(NvBool on) {}
void nvkms_extcon_report_hdmi_audio(NvBool on) {}

// ---- メモリと文字 ----

void *nvkms_alloc(size_t n, NvBool zero)
{
    void *p = aios_nv_alloc(n);
    if (p && zero) __builtin_memset(p, 0, n);
    return p;
}

void nvkms_free(void *p, size_t n) { aios_nv_free(p); }
void *nvkms_memset(void *p, NvU8 c, size_t n) { return __builtin_memset(p, c, n); }
void *nvkms_memcpy(void *d, const void *s, size_t n) { return __builtin_memcpy(d, s, n); }
void *nvkms_memmove(void *d, const void *s, size_t n) { return __builtin_memmove(d, s, n); }
int nvkms_memcmp(const void *a, const void *b, size_t n) { return __builtin_memcmp(a, b, n); }

size_t nvkms_strlen(const char *s)
{
    size_t n = 0;
    while (s[n]) n++;
    return n;
}

int nvkms_strcmp(const char *a, const char *b)
{
    while (*a && *a == *b) a++, b++;
    return (NvU8)*a - (NvU8)*b;
}

int nvkms_vsnprintf(char *p, size_t n, const char *fmt, va_list ap)
{
    return aios_nv_vsnprintf(p, n, fmt, ap);
}

int nvkms_snprintf(char *p, size_t n, const char *fmt, ...)
{
    va_list ap;
    va_start(ap, fmt);
    int r = aios_nv_vsnprintf(p, n, fmt, ap);
    va_end(ap);
    return r;
}

void nvkms_log(const int level, const char *gpu, const char *msg)
{
    char b[512];
    int n = nvkms_snprintf(b, sizeof b, "nvidia-modeset: %s%s%s\n", level == NVKMS_LOG_LEVEL_WARN ? "WARNING: " : level == NVKMS_LOG_LEVEL_ERROR ? "ERROR: " : "", gpu, msg);
    if (n >= (int)sizeof b) {
        n = sizeof b - 1;
        b[n - 1] = '\n';
    }
    aios_nv_log(b, n);
}

int nvkms_copyin(void *p, NvU64 ua, size_t n) { return aios_nv_copy_in(p, ua, n) ? 0 : -FAULT; }
int nvkms_copyout(NvU64 ua, const void *p, size_t n) { return aios_nv_copy_out(ua, p, n) ? 0 : -FAULT; }

// ---- 時計、譲る、セマフォ ----

NvU64 nvkms_get_usec(void) { return aios_nv_uptime_ns() / 1000; }
void nvkms_usleep(NvU64 us) { aios_nv_sleep_us(us); }
void nvkms_yield(void) { aios_nv_yield(); }

nvkms_sema_handle_t *nvkms_sema_alloc(void)
{
    struct aios_sem *s = nvkms_alloc(sizeof *s, NV_TRUE);
    if (s) s->count = 1;
    return (nvkms_sema_handle_t *)s;
}

void nvkms_sema_free(nvkms_sema_handle_t *s) { aios_nv_free(s); }
void nvkms_sema_down(nvkms_sema_handle_t *s) { aios_nv_down((struct aios_sem *)s); }
void nvkms_sema_up(nvkms_sema_handle_t *s) { aios_nv_up((struct aios_sem *)s); }

// ---- 数えるポインタ ----

struct nvkms_ref_ptr { int refs; void *ptr; };

struct nvkms_ref_ptr *nvkms_alloc_ref_ptr(void *ptr)
{
    struct nvkms_ref_ptr *r = nvkms_alloc(sizeof *r, NV_FALSE);
    if (r) *r = (struct nvkms_ref_ptr){ 1, ptr };
    return r;
}

void nvkms_inc_ref(struct nvkms_ref_ptr *r)
{
    __atomic_add_fetch(&r->refs, 1, __ATOMIC_RELAXED);
}

void *nvkms_dec_ref(struct nvkms_ref_ptr *r)
{
    void *p = r->ptr;
    if (__atomic_sub_fetch(&r->refs, 1, __ATOMIC_ACQ_REL) == 0)
        aios_nv_free(r);
    return p;
}

void nvkms_free_ref_ptr(struct nvkms_ref_ptr *r)
{
    if (r) {
        r->ptr = NULL;
        nvkms_dec_ref(r);
    }
}

// ---- タイマー: たったら、nvkms_lock を持って f(p, v) ----

struct timer {
    struct aios_timer t;
    nvkms_timer_proc_t *f;
    void *p;
    NvU32 v;
    NvBool ref, cancel, complete; // あとの 2 つは nvkms_lock の中で
};

static void fire(void *data)
{
    struct timer *t = data;
    aios_nv_timer_cancel(&t->t); // タイマのスレッドが t を見終わるまで
    aios_nv_read(&pm);
    aios_nv_down(&lock);
    void *p = t->ref ? nvkms_dec_ref(t->p) : t->p;
    if (t->ref && p == NULL)
        t->cancel = NV_TRUE; // 相手はもうない
    if (!t->cancel) {
        t->f(p, t->v);
        t->complete = NV_TRUE;
    }
    if (t->ref || t->cancel)
        aios_nv_free(t);
    aios_nv_up(&lock);
    aios_nv_unread(&pm);
}

static void expire(void *data) { aios_nv_queue(AIOS_NV_Q_KMS, fire, data); }

static struct timer *set(nvkms_timer_proc_t *f, void *p, NvU32 v, NvU64 us, NvBool ref)
{
    struct timer *t = aios_nv_alloc(sizeof *t);
    if (t == NULL)
        return NULL;
    *t = (struct timer){ .t = { expire, t }, .f = f, .p = p, .v = v, .ref = ref };
    if (ref)
        nvkms_inc_ref(p);
    if (us)
        aios_nv_timer_set(&t->t, us * 1000);
    else
        expire(t);
    return t;
}

nvkms_timer_handle_t *nvkms_alloc_timer(nvkms_timer_proc_t *f, void *p, NvU32 v, NvU64 us)
{
    return (nvkms_timer_handle_t *)set(f, p, v, us, NV_FALSE);
}

// 割り込みのあとの仕事からも
NvBool nvkms_alloc_timer_with_ref_ptr(nvkms_timer_proc_t *f, struct nvkms_ref_ptr *r, NvU32 v, NvU64 us)
{
    return set(f, r, v, us, NV_TRUE) != NULL;
}

// nvkms_lock の中で呼ばれる。まだなら、たったときに捨てる
void nvkms_free_timer(nvkms_timer_handle_t *h)
{
    struct timer *t = (struct timer *)h;
    if (t && t->complete)
        aios_nv_free(t);
    else if (t)
        t->cancel = NV_TRUE;
}

// ---- RM と GPU ----

void nvkms_call_rm(void *ops) { rm_kernel_rmapi_op(NULL, ops); }

NvU32 nvkms_enumerate_gpus(nv_gpu_info_t *info) { return aios_nv_gpu_list(info); }
NvBool nvkms_open_gpu(NvU32 gpu, NvBool reset) { return aios_nv_gpu_use(gpu, 1, reset); }
void nvkms_close_gpu(NvU32 gpu, NvBool reset) { aios_nv_gpu_use(gpu, 0, reset); }

struct nvkms_backlight_device *nvkms_register_backlight(NvU32 gpu, NvU32 display, void *priv, NvU32 now) { return NULL; }
void nvkms_unregister_backlight(struct nvkms_backlight_device *b) {}

// ---- NVKMS を開いたもの ----

struct nvkms_per_open {
    void *data;
    enum NvKmsClientType type;
    struct NvKmsKapiDevice *device; // カーネルの中の人のもの
    int queued;    // 同じく、知らせる仕事が列に入っている
    int available; // /dev/nvidia-modeset の poll: できごとがたまっている
};

static void tell_kapi(void *p)
{
    struct nvkms_per_open *o = p;
    __atomic_store_n(&o->queued, 0, __ATOMIC_SEQ_CST);
    nvKmsKapiHandleEventQueueChange(o->device);
}

// できごとがたまったか、なくなった (nvkms_lock の中)。カーネルの中の人 (KAPI) には、ロックの外で別のスレッドから
void nvkms_event_queue_changed(nvkms_per_open_handle_t *h, NvBool any)
{
    struct nvkms_per_open *o = h;
    if (o->type == NVKMS_CLIENT_USER_SPACE) {
        __atomic_store_n(&o->available, any, __ATOMIC_SEQ_CST);
        aios_nv_poll_wake(o);
    } else if (any && !__atomic_exchange_n(&o->queued, 1, __ATOMIC_SEQ_CST)) {
        aios_nv_queue(AIOS_NV_Q_KMS, tell_kapi, o);
    }
}

static struct nvkms_per_open *open(enum NvKmsClientType type, struct NvKmsKapiDevice *device)
{
    struct nvkms_per_open *o = nvkms_alloc(sizeof *o, NV_TRUE);
    if (!o)
        return NULL;
    o->type = type;
    o->device = device;
    aios_nv_read(&pm);
    aios_nv_down(&lock);
    o->data = nvKmsOpen(aios_nv_pid(), type, o);
    aios_nv_up(&lock);
    aios_nv_unread(&pm);
    if (!o->data) {
        aios_nv_free(o);
        return NULL;
    }
    return o;
}

static void close(struct nvkms_per_open *o)
{
    aios_nv_read(&pm);
    aios_nv_down(&lock);
    nvKmsClose(o->data);
    o->data = NULL;
    aios_nv_up(&lock);
    if (o->type == NVKMS_CLIENT_KERNEL_SPACE)
        aios_nv_flush(AIOS_NV_Q_KMS); // tell_kapi が o を見終わるまで
    aios_nv_free(o);
    aios_nv_unread(&pm);
}

struct nvkms_per_open *nvkms_open_from_kapi(struct NvKmsKapiDevice *device) { return open(NVKMS_CLIENT_KERNEL_SPACE, device); }
void nvkms_close_from_kapi(struct nvkms_per_open *o) { close(o); }

// pm を持って来る。返すのはここで
static NvBool ioctl(struct nvkms_per_open *o, NvU32 cmd, NvU64 p, size_t n)
{
    aios_nv_down(&lock);
    NvBool ok = o->data && nvKmsIoctl(o->data, cmd, p, n);
    aios_nv_up(&lock);
    aios_nv_unread(&pm);
    return ok;
}

NvBool nvkms_ioctl_from_kapi(struct nvkms_per_open *o, NvU32 cmd, void *p, const size_t n)
{
    aios_nv_read(&pm);
    return ioctl(o, cmd, (NvU64)p, n);
}

NvBool nvkms_ioctl_from_kapi_try_pmlock(struct nvkms_per_open *o, NvU32 cmd, void *p, const size_t n)
{
    return aios_nv_try_read(&pm) ? ioctl(o, cmd, (NvU64)p, n) : NV_FALSE;
}

void nvkms_lock_pm_from_kapi(void) { aios_nv_read(&pm); }
void nvkms_unlock_pm_from_kapi(void) { aios_nv_unread(&pm); }

// ---- /dev/nvidia-modeset ----

void *aios_nv_kms_open(void) { return open(NVKMS_CLIENT_USER_SPACE, NULL); }
void aios_nv_kms_close(void *o) { close(o); }
aios_u32 aios_nv_kms_poll(void *o) { return __atomic_load_n(&((struct nvkms_per_open *)o)->available, __ATOMIC_SEQ_CST) ? 3 : 0; } // POLLIN と POLLPRI

long aios_nv_kms_ioctl(void *o, aios_u32 cmd, aios_u64 arg)
{
    struct NvKmsIoctlParams p;
    if ((cmd & 0xff) != NVKMS_IOCTL_CMD || (cmd >> 16 & 0x3fff) != sizeof p)
        return -NOTTY;
    if (!aios_nv_copy_in(&p, arg, sizeof p))
        return -FAULT;
    aios_nv_read(&pm);
    return ioctl(o, p.cmd, p.address, p.size) ? 0 : -PERM;
}

// nvkms_lock の中で呼ばれるので、答えを使い終わるまで close は data を捨てられない
void *nvkms_get_per_open_data(int fd)
{
    struct nvkms_per_open *o = aios_nv_kms_fd(fd);
    return o ? o->data : NULL;
}

NvBool nvkms_fd_is_nvidia_chardev(int fd) { return aios_nv_is_fd(fd) != 0; }

// ---- os.c が呼ぶもの ----

const char *aios_nv_kms_start(void)
{
    aios_nv_down(&lock);
    NvBool ok = nvKmsModuleLoad();
    aios_nv_up(&lock);
    return ok ? NULL : "nvKmsModuleLoad";
}

void aios_nv_kms_stop(void)
{
    aios_nv_down(&lock);
    nvKmsModuleUnload();
    aios_nv_up(&lock);
}
