// RM (src/nvidia) が OS に求める関数のうち、aikernel が持つもの。型は NVIDIA のヘッダー (os-interface.h と nv.h) が見る。
// ふるまいは Linux 用のつなぎ (kernel-open/nvidia の os-interface.c、nv.c、os-registry.c) と同じに。中身は nvidia.rs の
// 小さな口 (aios.h) で。要るのにまだないものは ABSENT() (呼ばれたら 1 度だけ名前を出す)、aios にはいらないものは none.c
#define NV_DEFINE_REGISTRY_KEY_TABLE
#include "nvUnixVersion.h"
#define NV_FIRMWARE_FOR_NAME(n) "/lib/firmware/nvidia/" NV_VERSION_STRING "/" n ".bin"
#include "os-interface.h"
#include "nv.h"
#include "nv-reg.h"
#include "nv-ioctl.h"
#include "nv-ioctl-numa.h"
#include "nv-gpu-info.h"
#include "os/nv_memory_type.h"
#include "aios.h"

#define PAGE 4096ull

// RM は番地を見くらべるだけ (GPU どうしのやりとり)
struct nv_dma_device {
    NvU64 dev;
};

// GPU ごとに 1 つ (Linux の nv_linux_state_t)。nv は頭に置く (nv->os_state も同じ番地)
struct gpu {
    nv_state_t nv;
    NvU64 dev; // aios_nv_pci_* の番号
    nv_dma_device_t dma;
    void *bh_mutex;
    NvU32 irq_bh, fault_bh; // 列に入っている
    struct aios_timer rc;
    struct aios_sem mmap;
    NvBool revoked, safe_to_mmap;
};

#define GPUS 8
#define CTL_MINOR 255
static struct gpu *gpus[GPUS]; // 番号は /dev/nvidiaN の N。増えるだけ

static struct gpu *gpu_of(nv_state_t *nv)
{
    return (struct gpu *)nv;
}

// /dev/nvidia* を 1 つ開いたもの (Linux の nv_linux_file_private_t)。f は頭に置く
struct event {
    struct event *next;
    nv_event_t ev;
};

struct file {
    nv_file_private_t f;
    nv_state_t *nv;
    void *owner; // nvidia.rs の持ちもの
    struct aios_spin lock; // 下の 3 つの
    struct event *head, *tail;
    NvU32 pending, seen, shown; // 中身のないできごとの数と、そのうち poll が見たもの、人に渡したもの
    struct aios_spin va_lock;
    NvU64 va_flags;
    nv_alloc_mapping_list_node_t *va; // 次の mmap で写すもの
    struct aios_sem attach_lock;
    NvU32 *attached, nattached;
};

static struct file *file_of(nv_file_private_t *f)
{
    return (struct file *)f;
}

// nv_alloc_pages の渡したもの
struct pages {
    NvU32 n;     // ページの数
    NvU32 chunk; // 続いたかたまりのページの数 (返すときの単位)
    NvU32 cache;
    NvU32 refs;
    NvBool owned; // ここで取ったもの (でなければ、番地を借りているだけ)
    void **user;  // ユーザーのページ (os_lock_user_pages の答え) を借りている
    void *import;
    NvU64 pa[];
};

// 参照を数えられる RAM のページか (でなければ、ほかの装置のメモリなどの番地)
static NvBool is_ram(const struct pages *p)
{
    return p->owned || p->user;
}

// 起動の引数から上書きできるもの (ほかは nv-reg.h の既定のまま)
NvU64 os_page_size = 4096;
NvU64 os_page_mask = ~4095ull;
NvU8 os_page_shift = 12;
NvU64 os_max_page_size = 4096 << 10; // kalloc.rs の MAX_ORDER
NvBool os_cc_enabled, os_cc_sev_snp_enabled, os_cc_sme_enabled, os_cc_snp_vtom_enabled, os_cc_tdx_enabled, os_tdisp_enabled;
NvBool os_dma_buf_enabled, os_imex_channel_is_supported;
nv_cap_t *nvidia_caps_root;

static nv_state_t ctl; // /dev/nvidiactl の分
static NvU32 debug_level = ~0u;

static size_t len(const char *s)
{
    size_t n = 0;
    while (s[n]) n++;
    return n;
}

// ---- 出すもの ----

static struct aios_spin print_lock;
static char print_buf[1024];

static int print(const char *fmt, va_list ap)
{
    NvU64 f = aios_nv_spin(&print_lock);
    int n = aios_nv_vsnprintf(print_buf, sizeof print_buf, fmt, ap);
    aios_nv_log(print_buf, n < (int)sizeof print_buf ? n : sizeof print_buf - 1);
    aios_nv_unspin(&print_lock, f);
    return n;
}

int NV_API_CALL nv_printf(NvU32 level, const char *fmt, ...)
{
    int n = 0;
    if (level >= ((debug_level >> 4) & 3)) {
        va_list ap;
        va_start(ap, fmt);
        n = print(fmt, ap);
        va_end(ap);
    }
    return n;
}

int NV_API_CALL nv_dev_vprintf(struct nv_state_t *nv, NV_LOG_LEVEL level, const char *fmt, va_list ap)
{
    if (nv == NULL || nv == &ctl || level < NV_LOG_LEVEL_NOTICE)
        return 0;
    nv_printf(NV_DBG_ERRORS, "nvidia " NV_PCI_DEV_FMT ": ", NV_PCI_DEV_FMT_ARGS(nv));
    return print(fmt, ap);
}

void NV_API_CALL out_string(const char *s)
{
    aios_nv_log(s, len(s));
}

// Xid の知らせ (Linux では dev_err と trace へ)。文は RM が nv_printf でも出す
NV_STATUS NV_API_CALL nv_log_error(nv_state_t *nv, NvU32 xid, const char *fmt, va_list ap)
{
    return NV_OK;
}

void NV_API_CALL os_dbg_init(void)
{
    NvU32 v;
    if (rm_read_registry_dword(NULL, NULL, "ResmanDebugLevel", &v) == NV_OK && v != ~0u)
        debug_level = v;
}

void NV_API_CALL os_dbg_set_level(NvU32 v)
{
    debug_level = v;
}

void NV_API_CALL os_bug_check(NvU32 code, const char *why)
{
    aios_nv_panic(why);
}

// ---- メモリと文字 ----

NV_STATUS NV_API_CALL os_alloc_mem(void **p, NvU64 size)
{
    if (p == NULL)
        return NV_ERR_INVALID_ARGUMENT;
    *p = aios_nv_alloc(size);
    return *p ? NV_OK : NV_ERR_NO_MEMORY;
}

void NV_API_CALL os_free_mem(void *p)
{
    aios_nv_free(p);
}

void *NV_API_CALL os_mem_copy(void *d, const void *s, NvU32 n)
{
    return __builtin_memcpy(d, s, n);
}

void *NV_API_CALL os_mem_set(void *d, NvU8 c, NvU32 n)
{
    return __builtin_memset(d, c, n);
}

NvS32 NV_API_CALL os_mem_cmp(const NvU8 *a, const NvU8 *b, NvU32 n)
{
    return __builtin_memcmp(a, b, n);
}

NV_STATUS NV_API_CALL os_memcpy_from_user(void *d, const void *s, NvU32 n)
{
    return aios_nv_copy_in(d, (NvU64)s, n) ? NV_OK : NV_ERR_INVALID_POINTER;
}

NV_STATUS NV_API_CALL os_memcpy_to_user(void *d, const void *s, NvU32 n)
{
    return aios_nv_copy_out((NvU64)d, s, n) ? NV_OK : NV_ERR_INVALID_POINTER;
}

char *NV_API_CALL os_string_copy(char *d, const char *s)
{
    return __builtin_memcpy(d, s, len(s) + 1);
}

NvU32 NV_API_CALL os_string_length(const char *s)
{
    return len(s);
}

NvS32 NV_API_CALL os_string_compare(const char *a, const char *b)
{
    while (*a && *a == *b) a++, b++;
    return (NvU8)*a - (NvU8)*b;
}

// Linux の simple_strtoul (頭の空白と符号は見ない)
NvU32 NV_API_CALL os_strtoul(const char *s, char **end, NvU32 base)
{
    NvU64 v = 0;
    if ((base == 0 || base == 16) && s[0] == '0' && (s[1] | 32) == 'x' &&
        ((s[2] >= '0' && s[2] <= '9') || ((s[2] | 32) >= 'a' && (s[2] | 32) <= 'f'))) {
        s += 2;
        base = 16;
    } else if (base == 0) {
        base = s[0] == '0' ? 8 : 10;
    }
    for (;; s++) {
        NvU32 d = *s >= '0' && *s <= '9' ? *s - '0' : (*s | 32) >= 'a' && (*s | 32) <= 'z' ? (*s | 32) - 'a' + 10 : 99;
        if (d >= base) break;
        v = v * base + d;
    }
    if (end) *end = (char *)s;
    return v;
}

NvS32 NV_API_CALL os_snprintf(char *p, NvU32 size, const char *fmt, ...)
{
    va_list ap;
    va_start(ap, fmt);
    int n = aios_nv_vsnprintf(p, size, fmt, ap);
    va_end(ap);
    return n;
}

NvU64 NV_API_CALL os_get_reclaimable_memory_usage(void)
{
    return 0; // 返せるページキャッシュの分。空きの数 (nv_get_num_phys_pages など) をつなぐときに
}

NvU64 NV_API_CALL os_get_max_user_va(void)
{
    return aios_nv_user_top();
}

// ---- 時計と CPU ----

NV_STATUS NV_API_CALL os_get_system_time(NvU32 *s, NvU32 *us)
{
    NvU64 t = aios_nv_epoch_ns();
    *s = t / 1000000000;
    *us = t % 1000000000 / 1000;
    return NV_OK;
}

// Linux では tick ごとに進む粗い時計。aios の時計は読むだけなら軽いので、どちらも細かいもの
NvU64 NV_API_CALL os_get_monotonic_time_ns(void)
{
    return aios_nv_uptime_ns();
}

NvU64 NV_API_CALL os_get_monotonic_time_ns_hr(void)
{
    return aios_nv_uptime_ns();
}

NvU64 NV_API_CALL os_get_monotonic_tick_resolution_ns(void)
{
    return 1;
}

NV_STATUS NV_API_CALL os_delay(NvU32 ms)
{
    aios_nv_sleep_us(ms * 1000ull);
    return NV_OK;
}

// 短いもの: 眠らずに回る (Linux の udelay)
NV_STATUS NV_API_CALL os_delay_us(NvU32 us)
{
    aios_nv_spin_us(us);
    return NV_OK;
}

NvU64 NV_API_CALL os_get_cpu_frequency(void)
{
    return aios_nv_counter_hz();
}

NvU32 NV_API_CALL os_get_cpu_count(void)
{
    return aios_nv_cpus();
}

NvU32 NV_API_CALL os_get_cpu_number(void)
{
    return aios_nv_cpu();
}

NV_STATUS NV_API_CALL os_get_random_bytes(NvU8 *p, NvU16 n)
{
    aios_nv_random(p, n);
    return NV_OK;
}

void NV_API_CALL os_flush_cpu_write_combine_buffer(void)
{
    __asm__ volatile("sfence" ::: "memory");
}

NvU8 NV_API_CALL os_io_read_byte(NvU32 a) { NvU8 v; __asm__ volatile("inb %w1, %0" : "=a"(v) : "Nd"(a)); return v; }
NvU16 NV_API_CALL os_io_read_word(NvU32 a) { NvU16 v; __asm__ volatile("inw %w1, %0" : "=a"(v) : "Nd"(a)); return v; }
NvU32 NV_API_CALL os_io_read_dword(NvU32 a) { NvU32 v; __asm__ volatile("inl %w1, %0" : "=a"(v) : "Nd"(a)); return v; }
void NV_API_CALL os_io_write_byte(NvU32 a, NvU8 v) { __asm__ volatile("outb %0, %w1" :: "a"(v), "Nd"(a)); }
void NV_API_CALL os_io_write_word(NvU32 a, NvU16 v) { __asm__ volatile("outw %0, %w1" :: "a"(v), "Nd"(a)); }
void NV_API_CALL os_io_write_dword(NvU32 a, NvU32 v) { __asm__ volatile("outl %0, %w1" :: "a"(v), "Nd"(a)); }

// ---- ロックと待つところ ----

static NV_STATUS alloc_zero(void **p, NvU64 n)
{
    NV_STATUS s = os_alloc_mem(p, n);
    if (s == NV_OK) __builtin_memset(*p, 0, n);
    return s;
}

NvBool NV_API_CALL os_semaphore_may_sleep(void)
{
    return aios_nv_may_sleep();
}

NvBool NV_API_CALL os_is_isr(void)
{
    return aios_nv_in_isr();
}

void *NV_API_CALL os_alloc_semaphore(NvU32 n)
{
    struct aios_sem *s;
    if (alloc_zero((void **)&s, sizeof *s) != NV_OK)
        return NULL;
    s->count = n;
    return s;
}

void NV_API_CALL os_free_semaphore(void *s)
{
    os_free_mem(s);
}

NV_STATUS NV_API_CALL os_acquire_semaphore(void *s)
{
    if (!aios_nv_may_sleep())
        return NV_ERR_INVALID_REQUEST;
    aios_nv_down(s);
    return NV_OK;
}

NV_STATUS NV_API_CALL os_release_semaphore(void *s)
{
    aios_nv_up(s);
    return NV_OK;
}

NV_STATUS NV_API_CALL os_alloc_mutex(void **m)
{
    *m = os_alloc_semaphore(1);
    return *m ? NV_OK : NV_ERR_NO_MEMORY;
}

void NV_API_CALL os_free_mutex(void *m)
{
    os_free_mem(m);
}

NV_STATUS NV_API_CALL os_acquire_mutex(void *m)
{
    return os_acquire_semaphore(m);
}

void NV_API_CALL os_release_mutex(void *m)
{
    aios_nv_up(m);
}

void *NV_API_CALL os_alloc_rwlock(void)
{
    void *l;
    return alloc_zero(&l, sizeof(struct aios_rw)) == NV_OK ? l : NULL;
}

void NV_API_CALL os_free_rwlock(void *l)
{
    os_free_mem(l);
}

NV_STATUS NV_API_CALL os_acquire_rwlock_read(void *l)
{
    if (!aios_nv_may_sleep())
        return NV_ERR_INVALID_REQUEST;
    aios_nv_read(l);
    return NV_OK;
}

NV_STATUS NV_API_CALL os_acquire_rwlock_write(void *l)
{
    if (!aios_nv_may_sleep())
        return NV_ERR_INVALID_REQUEST;
    aios_nv_write(l);
    return NV_OK;
}

NV_STATUS NV_API_CALL os_cond_acquire_rwlock_read(void *l)
{
    return aios_nv_try_read(l) ? NV_OK : NV_ERR_TIMEOUT_RETRY;
}

NV_STATUS NV_API_CALL os_cond_acquire_rwlock_write(void *l)
{
    return aios_nv_try_write(l) ? NV_OK : NV_ERR_TIMEOUT_RETRY;
}

void NV_API_CALL os_release_rwlock_read(void *l)
{
    aios_nv_unread(l);
}

void NV_API_CALL os_release_rwlock_write(void *l)
{
    aios_nv_unwrite(l);
}

NV_STATUS NV_API_CALL os_alloc_spinlock(void **l)
{
    return alloc_zero(l, sizeof(struct aios_spin));
}

void NV_API_CALL os_free_spinlock(void *l)
{
    os_free_mem(l);
}

NvU64 NV_API_CALL os_acquire_spinlock(void *l)
{
    return aios_nv_spin(l);
}

void NV_API_CALL os_release_spinlock(void *l, NvU64 flags)
{
    aios_nv_unspin(l, flags);
}

NV_STATUS NV_API_CALL os_alloc_wait_queue(os_wait_queue **q)
{
    return alloc_zero((void **)q, sizeof(struct aios_done));
}

void NV_API_CALL os_free_wait_queue(os_wait_queue *q)
{
    os_free_mem(q);
}

void NV_API_CALL os_wait_interruptible(os_wait_queue *q)
{
    aios_nv_wait((struct aios_done *)q);
}

void NV_API_CALL os_wake_up(os_wait_queue *q)
{
    aios_nv_complete((struct aios_done *)q);
}

NV_STATUS NV_API_CALL os_schedule(void)
{
    if (!aios_nv_may_sleep())
        return NV_ERR_ILLEGAL_ACTION;
    aios_nv_yield();
    return NV_OK;
}

// ---- 呼んだプロセス ----

NvU32 NV_API_CALL os_get_current_process(void)
{
    return aios_nv_pid();
}

NvU32 NV_API_CALL os_get_current_process_flags(void)
{
    return aios_nv_is_kthread() ? OS_CURRENT_PROCESS_FLAG_KERNEL_THREAD : OS_CURRENT_PROCESS_FLAG_NONE;
}

void NV_API_CALL os_get_current_process_name(char *p, NvU32 n)
{
    aios_nv_comm(p, n);
}

NV_STATUS NV_API_CALL os_get_current_thread(NvU64 *t)
{
    *t = aios_nv_tid();
    return NV_OK;
}

NV_STATUS NV_API_CALL os_get_euid(NvU32 *u)
{
    *u = aios_nv_euid();
    return NV_OK;
}

NvBool NV_API_CALL os_is_administrator(void)
{
    return aios_nv_capable(21); // CAP_SYS_ADMIN
}

NvBool NV_API_CALL os_check_access(RsAccessRight right)
{
    switch (right) {
    case RS_ACCESS_PERFMON: return aios_nv_capable(38); // CAP_PERFMON
    case RS_ACCESS_NICE: return aios_nv_capable(23);    // CAP_SYS_NICE
    default: return NV_FALSE;
    }
}

// pid の名前空間: いちばん外の番号をそのまま持つ (中の番号に直すのは、ユーザーのプログラムが使うようになってから)
void *NV_API_CALL os_get_pid_info(void)
{
    return (void *)(NvU64)aios_nv_pid();
}

void NV_API_CALL os_put_pid_info(void *p)
{
}

NV_STATUS NV_API_CALL os_find_ns_pid(void *p, NvU32 *pid)
{
    if (p == NULL || pid == NULL)
        return NV_ERR_INVALID_ARGUMENT;
    *pid = (NvU64)p;
    return NV_OK;
}

NvBool NV_API_CALL os_is_init_ns(void)
{
    return NV_TRUE;
}

NV_STATUS NV_API_CALL os_get_version_info(os_version_info *v)
{
    const char *s = aios_nv_release();
    char *e;
    v->os_build_version_str = s;
    v->os_build_date_plus_str = "aios";
    v->os_major_version = os_strtoul(s, &e, 10);
    v->os_minor_version = *e == '.' ? os_strtoul(e + 1, &e, 10) : 0;
    v->os_build_number = *e == '.' ? os_strtoul(e + 1, &e, 10) : 0;
    return NV_OK;
}

NV_STATUS NV_API_CALL os_device_vm_present(void)
{
    return NV_ERR_NOT_SUPPORTED;
}

// ---- 設定 (Linux のモジュールの引数) ----

// nv-reg.h の既定を RM の registry に入れ、起動の引数 nvidia.NVreg_RegistryDwords=名前=値;… と nvidia.NVreg_RmMsg=… を
// (Linux でモジュールが組みこみのときと同じ名前)
NV_STATUS NV_API_CALL os_registry_init(void)
{
    static char v[512];
    if (aios_nv_arg("nvidia.NVreg_RmMsg", v, sizeof v))
        rm_write_registry_string(NULL, NULL, "RmMsg", v, len(v));
    if (aios_nv_arg("nvidia.NVreg_RegistryDwords", v, sizeof v))
        rm_parse_option_string(NULL, v);
    for (nv_parm_t *e = nv_parms; e->name; e++)
        rm_write_registry_dword(NULL, NULL, e->name, *e->data);
    return NV_OK;
}

// ---- PCI、ACPI、UEFI、ファームウェア ----

void *NV_API_CALL os_pci_init_handle(NvU32 domain, NvU8 bus, NvU8 slot, NvU8 func, NvU16 *vendor, NvU16 *device)
{
    NvU64 d = aios_nv_pci_find(domain, bus, slot, func);
    if (d) {
        if (vendor) *vendor = aios_nv_pci_read(d, 0, 2);
        if (device) *device = aios_nv_pci_read(d, 2, 2);
    }
    return (void *)d;
}

#define CFG_MAX 4096

NV_STATUS NV_API_CALL os_pci_read_byte(void *h, NvU32 off, NvU8 *v)
{
    *v = off < CFG_MAX ? aios_nv_pci_read((NvU64)h, off, 1) : 0xff;
    return off < CFG_MAX ? NV_OK : NV_ERR_NOT_SUPPORTED;
}

NV_STATUS NV_API_CALL os_pci_read_word(void *h, NvU32 off, NvU16 *v)
{
    *v = off < CFG_MAX ? aios_nv_pci_read((NvU64)h, off, 2) : 0xffff;
    return off < CFG_MAX ? NV_OK : NV_ERR_NOT_SUPPORTED;
}

NV_STATUS NV_API_CALL os_pci_read_dword(void *h, NvU32 off, NvU32 *v)
{
    *v = off < CFG_MAX ? aios_nv_pci_read((NvU64)h, off, 4) : 0xffffffff;
    return off < CFG_MAX ? NV_OK : NV_ERR_NOT_SUPPORTED;
}

NV_STATUS NV_API_CALL os_pci_write_word(void *h, NvU32 off, NvU16 v)
{
    if (off >= CFG_MAX)
        return NV_ERR_NOT_SUPPORTED;
    aios_nv_pci_write((NvU64)h, off, 2, v);
    return NV_OK;
}

NV_STATUS NV_API_CALL os_pci_write_dword(void *h, NvU32 off, NvU32 v)
{
    if (off >= CFG_MAX)
        return NV_ERR_NOT_SUPPORTED;
    aios_nv_pci_write((NvU64)h, off, 4, v);
    return NV_OK;
}

NV_STATUS NV_API_CALL os_enable_pci_req_atomics(void *h, enum os_pci_req_atomics_type t)
{
    return NV_ERR_NOT_SUPPORTED;
}

NvBool NV_API_CALL os_is_efi_enabled(void)
{
    return aios_nv_efi();
}

NV_STATUS NV_API_CALL os_get_acpi_rsdp_from_uefi(NvU32 *pa)
{
    NvU64 v = aios_nv_rsdp();
    if (pa == NULL)
        return NV_ERR_INVALID_STATE;
    *pa = v >> 32 ? 0 : v;
    return *pa ? NV_OK : NV_ERR_OPERATING_SYSTEM;
}

// 机の PC の板では、どの装置にも NVIF や WMMX はない (ノート PC の画面の切りかえのもの)
void NV_API_CALL nv_acpi_methods_init(NvU32 *present)
{
    if (present) *present = 0;
}

void NV_API_CALL nv_acpi_methods_uninit(void)
{
}

NV_STATUS NV_API_CALL nv_acpi_dsm_method(nv_state_t *nv, NvU8 *guid, NvU32 rev, NvBool nvpcf, NvU32 fn, void *args, NvU16 nargs, NvU32 *status, void *out, NvU16 *nout)
{
    return NV_ERR_NOT_SUPPORTED;
}

// GSP のファームウェア: RM と同じ版のものが、ルートの /lib/firmware/nvidia/VERSION/ に要る
const void *NV_API_CALL nv_get_firmware(nv_state_t *nv, nv_firmware_type_t type, nv_firmware_chip_family_t family, const void **buf, NvU32 *size)
{
    return aios_nv_file(nv_firmware_for_chip_family(type, family), buf, size);
}

void NV_API_CALL nv_put_firmware(const void *h)
{
    aios_nv_put_file((void *)h);
}

// ファームウェアが GPU のメモリに置いた画面 (kernel/src/fbcon.rs が字を出している)。RM は、モードを決めるまでそこをよける
void NV_API_CALL nv_get_screen_info(nv_state_t *nv, NvU64 *pa, NvU32 *w, NvU32 *h, NvU32 *depth, NvU32 *pitch, NvU64 *size)
{
    aios_u64 base = 0;
    aios_u32 g[3] = { 0 };
    aios_nv_screen(&base, g);
    // ほかの GPU の画面なら、この GPU にはない
    if (!nv->fb || base < nv->fb->cpu_address || base - nv->fb->cpu_address >= nv->fb->size)
        base = g[0] = g[1] = g[2] = 0;
    *pa = base;
    *w = g[0];
    *h = g[1];
    *pitch = g[2];
    *depth = base ? 32 : 0;
    *size = (NvU64)g[1] * g[2];
}

// RM は、画面を映している GPU を起こすあいだと止めるあいだに頼む (Linux の console_lock)。GSP が BAR1 を用意する途中に、そこを
// 通して字を書くと、BAR1 がこわれたままになる
void NV_API_CALL os_disable_console_access(void)
{
    aios_nv_screen_hold(1);
}

void NV_API_CALL os_enable_console_access(void)
{
    aios_nv_screen_hold(0);
}

void NV_API_CALL nv_get_updated_emu_seg(NvU32 *start, NvU32 *end)
{
}

// ---- 装置のメモリの写し ----

void *NV_API_CALL os_map_kernel_space(NvU64 pa, NvU64 size, NvU32 mode)
{
    NvU64 off = pa % PAGE;
    NvU32 m = mode == NV_MEMORY_CACHED ? AIOS_NV_CACHED : mode == NV_MEMORY_WRITECOMBINED && !rm_disable_iomap_wc() ? AIOS_NV_COMBINED : AIOS_NV_UNCACHED;
    if (size == 0 || !aios_nv_may_sleep())
        return NULL;
    char *p = aios_nv_map_range(pa - off, (off + size + PAGE - 1) / PAGE, m);
    return p ? p + off : NULL;
}

void NV_API_CALL os_unmap_kernel_space(void *p, NvU64 size)
{
    NvU64 off = (NvU64)p % PAGE;
    if (p)
        aios_nv_unmap((char *)p - off, (off + size + PAGE - 1) / PAGE);
}

void *NV_API_CALL os_map_device_paddr_range_protected(NvU64 pa, NvU64 size)
{
    return NULL;
}

// RAM のページは、どれもふつうに (WB で) 写す。GPU が「キャッシュしない」と思っているものも: 装置の DMA はいつも CPU のキャッシュを
// 見る (pci.rs の always_snoop)。続いていれば、カーネルのいつもの写しのまま。priv は写したページの数
void *NV_API_CALL nv_alloc_kernel_mapping(nv_state_t *nv, void *alloc, NvU64 page, NvU32 off, NvU64 size, void **priv)
{
    struct pages *p = alloc;
    NvU64 n = (off + size + PAGE - 1) / PAGE, i;
    *priv = NULL;
    if (page + n > p->n)
        return NULL;
    for (i = 1; i < n && p->pa[page + i] == p->pa[page] + i * PAGE; i++)
        ;
    if (i == n && is_ram(p))
        return (char *)aios_nv_ram(p->pa[page]) + off;
    char *va = aios_nv_map(p->pa + page, n, is_ram(p) || p->cache == NV_MEMORY_CACHED ? AIOS_NV_CACHED : p->cache == NV_MEMORY_WRITECOMBINED ? AIOS_NV_COMBINED : AIOS_NV_UNCACHED);
    if (va == NULL)
        return NULL;
    *priv = (void *)n;
    return va + off;
}

void NV_API_CALL nv_free_kernel_mapping(nv_state_t *nv, void *alloc, void *p, void *priv)
{
    if (priv)
        aios_nv_unmap((void *)((NvU64)p & ~(PAGE - 1)), (NvU64)priv);
}

// ユーザーの mmap (aios_nv_mmap) は、すぐ前の ioctl が決めたもの (nv_acquire_file_va) で写すので、ここでは番地を答えるだけ
NV_STATUS NV_API_CALL nv_alloc_user_mapping(nv_state_t *nv, void *alloc, NvU64 page, NvU32 off, NvU64 size, NvU32 prot, NvU64 *va, void **priv)
{
    *va = ((struct pages *)alloc)->pa[page] + off;
    return NV_OK;
}

void NV_API_CALL nv_free_user_mapping(nv_state_t *nv, void *alloc, NvU64 va, void *priv)
{
}

// va がほかの装置のメモリの写しなら、その番地
NV_STATUS NV_API_CALL os_lookup_user_io_memory(void *va, NvU64 n, NvU64 **pte)
{
    NvU64 *p;
    if (n > ~0ull / sizeof *p)
        return NV_ERR_INVALID_ADDRESS;
    NV_STATUS s = os_alloc_mem((void **)&p, n * sizeof *p);
    if (s != NV_OK)
        return s;
    if (!aios_nv_device_pages((NvU64)va, n, p)) {
        os_free_mem(p);
        return NV_ERR_INVALID_ADDRESS;
    }
    *pte = p;
    return NV_OK;
}

nv_alloc_mapping_list_node_t **NV_API_CALL nv_acquire_file_va(nv_file_private_t *f, NvBool write)
{
    // 見て置くだけなので、眠れるロックでなくてよい (aios_nv_mmap は大きなロックを持って来る)
    NvU64 flags = aios_nv_spin(&file_of(f)->va_lock);
    file_of(f)->va_flags = flags;
    return &file_of(f)->va;
}

void NV_API_CALL nv_release_file_va(nv_file_private_t *f, NvBool write)
{
    aios_nv_unspin(&file_of(f)->va_lock, file_of(f)->va_flags);
}

void NV_API_CALL nv_acquire_mmap_lock(nv_state_t *nv)
{
    aios_nv_down(&gpu_of(nv)->mmap);
}

void NV_API_CALL nv_release_mmap_lock(nv_state_t *nv)
{
    aios_nv_up(&gpu_of(nv)->mmap);
}

NvBool NV_API_CALL nv_get_all_mappings_revoked_locked(nv_state_t *nv)
{
    return gpu_of(nv)->revoked;
}

void NV_API_CALL nv_set_safe_to_mmap_locked(nv_state_t *nv, NvBool safe)
{
    gpu_of(nv)->safe_to_mmap = safe;
}

NV_STATUS NV_API_CALL nv_revoke_gpu_mappings(nv_state_t *nv)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

// ---- DMA のページ ----

static struct pages *new_pages(NvU32 n, NvU32 chunk, NvU32 cache, NvBool owned)
{
    struct pages *p = aios_nv_alloc(sizeof *p + (NvU64)n * sizeof p->pa[0]);
    if (p) {
        p->n = n;
        p->chunk = chunk;
        p->cache = cache;
        p->refs = 1;
        p->owned = owned;
        p->user = NULL;
        p->import = NULL;
    }
    return p;
}

// 始めの n ページだけ取れているもの
static void drop_pages(struct pages *p, NvU32 n)
{
    for (NvU32 i = 0; p->owned && i < n; i += p->chunk)
        aios_nv_put_pages(p->pa[i], p->chunk < p->n - i ? p->chunk : p->n - i);
    aios_nv_free(p);
}

NV_STATUS NV_API_CALL nv_alloc_pages(nv_state_t *nv, NvU32 n, NvU64 page, NvBool contig, NvU32 cache, NvBool zero, NvBool unenc, NvS32 node, NvU64 *pte, void **priv)
{
    NvU32 chunk = contig ? n : page / PAGE;
    if (n == 0 || chunk == 0)
        return NV_ERR_INVALID_ARGUMENT;
    struct pages *p = new_pages(n, chunk, cache, NV_TRUE);
    if (p == NULL)
        return NV_ERR_NO_MEMORY;
    for (NvU32 i = 0; i < n; i += chunk) {
        NvU32 k = chunk < n - i ? chunk : n - i;
        NvU64 pa = aios_nv_pages(k);
        if (pa == 0) {
            drop_pages(p, i);
            return NV_ERR_NO_MEMORY;
        }
        for (NvU32 j = 0; j < k; j++)
            p->pa[i + j] = pa + j * PAGE;
    }
    // 続いたものは、頭の番地だけ
    __builtin_memcpy(pte, p->pa, (contig ? 1 : n) * sizeof *pte);
    *priv = p;
    return NV_OK;
}

NV_STATUS NV_API_CALL nv_free_pages(nv_state_t *nv, NvU32 n, NvBool contig, NvU32 cache, void *priv)
{
    struct pages *p = priv;
    // ユーザーの写しがまだ残っていれば、最後のものが返す (nv_dec_alloc_refcount)
    if (__atomic_sub_fetch(&p->refs, 1, __ATOMIC_ACQ_REL) == 0)
        drop_pages(p, p->n);
    return NV_OK;
}

NV_STATUS NV_API_CALL os_alloc_pages_node(NvS32 node, NvU32 size, NvU32 flags, NvU64 *pa)
{
    // ページ表など、RM が自分でページを数えるもの
    *pa = aios_nv_pages((size + PAGE - 1) / PAGE);
    return *pa ? NV_OK : NV_ERR_NO_MEMORY;
}

NV_STATUS NV_API_CALL os_get_page(NvU64 pa)
{
    aios_nv_get_page(pa);
    return NV_OK;
}

NV_STATUS NV_API_CALL os_put_page(NvU64 pa)
{
    aios_nv_put_pages(pa, 1);
    return NV_OK;
}

NvU32 NV_API_CALL os_get_page_refcount(NvU64 pa)
{
    return aios_nv_page_refs(pa);
}

NvU32 NV_API_CALL os_count_tail_pages(NvU64 pa)
{
    return 1;
}

// ユーザーのページを GPU に見せる。答えの pages は RM が持って、os_unlock_user_pages に返す
NV_STATUS NV_API_CALL os_lock_user_pages(void *va, NvU64 n, void **pages, NvU32 flags)
{
    if (!aios_nv_may_sleep())
        return NV_ERR_NOT_SUPPORTED;
    if (n > ~0ull / sizeof(void *))
        return NV_ERR_INVALID_ADDRESS;
    void **p;
    NV_STATUS s = os_alloc_mem((void **)&p, n * sizeof *p);
    if (s != NV_OK)
        return s;
    if (!aios_nv_pin((NvU64)va, n, DRF_VAL(_LOCK_USER_PAGES, _FLAGS, _WRITE, flags), p)) {
        os_free_mem(p);
        return NV_ERR_INVALID_ADDRESS;
    }
    *pages = p;
    return NV_OK;
}

NV_STATUS NV_API_CALL os_unlock_user_pages(NvU64 n, void *pages, NvU32 flags)
{
    aios_nv_unpin(pages, n);
    os_free_mem(pages);
    return NV_OK;
}

NV_STATUS NV_API_CALL nv_dma_map_alloc(nv_dma_device_t *d, NvU64 n, NvU64 *pte, NvBool contig, NvBool encrypted, void **priv)
{
    // IOMMU は使わないので、物理の番地のまま
    *priv = NULL;
    return NV_OK;
}

NV_STATUS NV_API_CALL nv_dma_unmap_alloc(nv_dma_device_t *d, NvU64 n, NvU64 *pte, void **priv)
{
    *priv = NULL;
    return NV_OK;
}

void NV_API_CALL nv_dma_release_dma_buf(nv_dma_buf_t *b)
{
    ABSENT();
}

NvBool NV_API_CALL nv_requires_dma_remap(nv_state_t *nv)
{
    return NV_FALSE; // IOMMU は使わない: 物理の番地がそのままバスの番地
}

void NV_API_CALL nv_set_dma_address_size(nv_state_t *nv, NvU32 bits)
{
    nv->dma_mask = bits >= 64 ? ~0ull : (1ull << bits) - 1;
}

// *priv は os_lock_user_pages の答えで来て、こちらの struct pages にして返す (nv_unregister_user_pages で戻す)
NV_STATUS NV_API_CALL nv_register_user_pages(nv_state_t *nv, NvU64 n, NvU64 *pa, void *import, void **priv, NvBool unenc)
{
    struct pages *p = new_pages(n, 1, NV_MEMORY_UNCACHED, NV_FALSE);
    if (p == NULL)
        return NV_ERR_NO_MEMORY;
    p->user = *priv;
    p->import = import;
    for (NvU64 i = 0; i < n; i++)
        p->pa[i] = pa[i] = aios_nv_page_pa(p->user[i]);
    *priv = p;
    return NV_OK;
}

void NV_API_CALL nv_unregister_user_pages(nv_state_t *nv, NvU64 n, void **import, void **priv)
{
    struct pages *p = *priv;
    *priv = p->user;
    if (import)
        *import = p->import;
    nv_free_pages(nv, 0, NV_FALSE, 0, p);
}

NV_STATUS NV_API_CALL nv_register_phys_pages(nv_state_t *nv, NvU64 *pa, NvU64 n, NvU32 cache, void **priv)
{
    struct pages *p = new_pages(n, 1, cache, NV_FALSE);
    if (p == NULL)
        return NV_ERR_NO_MEMORY;
    for (NvU64 i = 0; i < n; i++)
        p->pa[i] = pa[i];
    *priv = p;
    return NV_OK;
}

void NV_API_CALL nv_unregister_phys_pages(nv_state_t *nv, void *priv)
{
    nv_free_pages(nv, 0, NV_FALSE, 0, priv);
}

NV_STATUS NV_API_CALL nv_get_num_phys_pages(void *alloc, NvU32 *n)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

// Linux は struct page だが、使うのはつなぎ (drm.c) だけなので番地で
NV_STATUS NV_API_CALL nv_get_phys_pages(void *alloc, void *pages, NvU32 *n)
{
    const struct pages *p = alloc;
    if (!pages || !n)
        return NV_ERR_INVALID_ARGUMENT;
    *n = NV_MIN(*n, p->n);
    os_mem_copy(pages, p->pa, *n * sizeof p->pa[0]);
    return NV_OK;
}

// ---- 割り込みのあとの仕事とタイマ ----

struct os_work_queue {
    NvU32 q;
};
static struct os_work_queue work = { AIOS_NV_Q_WORK }, gpu_work = { AIOS_NV_Q_GPU };

static void run_work(void *data)
{
    rm_execute_work_item(NULL, data);
}

NV_STATUS NV_API_CALL os_queue_work_item(struct os_work_queue *q, void *data)
{
    aios_nv_queue((q ? q : &work)->q, run_work, data);
    return NV_OK;
}

NV_STATUS NV_API_CALL os_flush_work_queue(struct os_work_queue *q, NvBool unload)
{
    if (!aios_nv_may_sleep())
        return NV_ERR_ILLEGAL_ACTION;
    aios_nv_flush((q ? q : &work)->q);
    return NV_OK;
}

NvBool NV_API_CALL os_is_queue_flush_ongoing(struct os_work_queue *q)
{
    return NV_FALSE; // ドライバを外すときのもの
}

struct nv_nano_timer {
    struct aios_timer t;
    nv_state_t *nv;
    void *event;
};

static void run_nano(void *data)
{
    nv_nano_timer_t *t = data;
    if (rm_run_nano_timer_callback(NULL, t->nv, t->event) != NV_OK)
        nv_printf(NV_DBG_ERRORS, "NVRM: a timer callback failed\n");
}

void NV_API_CALL nv_create_nano_timer(nv_state_t *nv, void *ev, nv_nano_timer_t **t)
{
    if ((*t = aios_nv_alloc(sizeof **t)))
        **t = (nv_nano_timer_t){ { run_nano, *t }, nv, ev };
}

void NV_API_CALL nv_start_nano_timer(nv_state_t *nv, nv_nano_timer_t *t, NvU64 ns)
{
    aios_nv_timer_set(&t->t, ns);
}

void NV_API_CALL nv_cancel_nano_timer(nv_state_t *nv, nv_nano_timer_t *t)
{
    aios_nv_timer_cancel(&t->t);
}

void NV_API_CALL nv_destroy_nano_timer(nv_state_t *nv, nv_nano_timer_t *t)
{
    aios_nv_timer_cancel(&t->t);
    aios_nv_free(t);
}

// 1 秒ごと (RM が GPU のようすを見る)
static void run_rc(void *data)
{
    struct gpu *g = data;
    if (rm_run_rc_callback(NULL, &g->nv) == NV_OK && g->nv.rc_timer_enabled)
        aios_nv_timer_set(&g->rc, 1000000000);
}

NvS32 NV_API_CALL nv_start_rc_timer(nv_state_t *nv)
{
    struct gpu *g = gpu_of(nv);
    if (nv->rc_timer_enabled)
        return -1;
    g->rc = (struct aios_timer){ run_rc, g };
    nv->rc_timer_enabled = 1;
    aios_nv_timer_set(&g->rc, 1000000000);
    return 0;
}

NvS32 NV_API_CALL nv_stop_rc_timer(nv_state_t *nv)
{
    if (!nv->rc_timer_enabled)
        return -1;
    nv->rc_timer_enabled = 0;
    aios_nv_timer_cancel(&gpu_of(nv)->rc);
    return 0;
}

// ---- GPU の割り込み (Linux の nvidia_isr と、そのあとの 2 つのスレッド) ----

static void irq_bh(void *data)
{
    struct gpu *g = data;
    __atomic_store_n(&g->irq_bh, 0, __ATOMIC_SEQ_CST);
    rm_isr_bh(NULL, &g->nv);
}

static void fault_bh(void *data)
{
    struct gpu *g = data;
    __atomic_store_n(&g->fault_bh, 0, __ATOMIC_SEQ_CST);
    if (os_acquire_mutex(g->bh_mutex) == NV_OK) {
        rm_isr_bh_unlocked(NULL, &g->nv);
        os_release_mutex(g->bh_mutex);
    }
}

static void isr(void *data)
{
    struct gpu *g = data;
    NvU32 faults = 0, bh = 0;
    rm_gpu_handle_mmu_faults(NULL, &g->nv, &faults);
    rm_isr(NULL, &g->nv, &bh);
    if (bh) {
        if (!__atomic_exchange_n(&g->irq_bh, 1, __ATOMIC_SEQ_CST))
            aios_nv_queue(AIOS_NV_Q_IRQ, irq_bh, g);
    } else if (faults && !__atomic_exchange_n(&g->fault_bh, 1, __ATOMIC_SEQ_CST)) {
        aios_nv_queue(AIOS_NV_Q_FAULT, fault_bh, g);
    }
}

nv_soc_irq_type_t NV_API_CALL nv_get_current_irq_type(nv_state_t *nv)
{
    return NV_SOC_IRQ_INVALID_TYPE;
}

// ---- /dev/nvidia* を開いたものと、装置の一覧: N2 と N3 ----

nv_state_t *NV_API_CALL nv_get_ctl_state(void)
{
    return &ctl;
}

nv_state_t *NV_API_CALL nv_get_adapter_state(NvU32 domain, NvU8 bus, NvU8 slot)
{
    for (int i = 0; i < GPUS && gpus[i]; i++) {
        nv_pci_info_t *p = &gpus[i]->nv.pci_info;
        if (p->domain == domain && p->bus == bus && p->slot == slot)
            return &gpus[i]->nv;
    }
    return NULL;
}

NvU32 NV_API_CALL nv_get_dev_minor(nv_state_t *nv)
{
    for (NvU32 i = 0; i < GPUS; i++)
        if (gpus[i] && &gpus[i]->nv == nv)
            return i;
    return CTL_MINOR;
}

// info は nv_get_file_private の priv
NvBool NV_API_CALL nv_match_gpu_os_info(nv_state_t *nv, void *info)
{
    return info && ((struct file *)info)->nv == nv;
}

NvBool NV_API_CALL nv_is_gpu_accessible(nv_state_t *nv)
{
    return aios_nv_has_fd(nv_get_dev_minor(nv)) != 0;
}

nv_file_private_t *NV_API_CALL nv_get_file_private(NvS32 fd, void **priv)
{
    struct file *f = aios_nv_get_fd(fd);
    if (f == NULL)
        return NULL;
    *priv = f;
    return &f->f;
}

void NV_API_CALL nv_put_file_private(void *priv)
{
    aios_nv_put_fd(((struct file *)priv)->owner);
}

nv_state_t *NV_API_CALL nv_get_state_ptr_from_nvfp(nv_file_private_t *f)
{
    return f ? file_of(f)->nv : NULL;
}

void NV_API_CALL nv_inc_alloc_refcount(void *alloc)
{
    __atomic_add_fetch(&((struct pages *)alloc)->refs, 1, __ATOMIC_RELAXED);
}

void NV_API_CALL nv_dec_alloc_refcount(nv_state_t *nv, void *alloc)
{
    nv_free_pages(nv, 0, NV_FALSE, 0, alloc);
}

void NV_API_CALL nv_post_event(nv_event_t *ev, NvHandle h, NvU32 index, NvU32 info32, NvU16 info16, NvBool valid)
{
    struct file *f = file_of(ev->nvfp);
    struct event *e = valid ? aios_nv_alloc(sizeof *e) : NULL;
    if (valid && e == NULL)
        return;
    NvU64 flags = aios_nv_spin(&f->lock);
    if (e) {
        *e = (struct event){ NULL, *ev };
        e->ev.hObject = h;
        e->ev.index = index;
        e->ev.info32 = info32;
        e->ev.info16 = info16;
        if (f->tail)
            f->tail->next = e;
        else
            f->head = e;
        f->tail = e;
    } else {
        f->pending++;
    }
    aios_nv_unspin(&f->lock, flags);
    aios_nv_poll_wake(f);
}

NvS32 NV_API_CALL nv_get_event(nv_file_private_t *p, nv_event_t *ev, NvU32 *pending)
{
    struct file *f = file_of(p);
    NvU64 flags = aios_nv_spin(&f->lock);
    struct event *e = f->head;
    if (e) {
        *ev = e->ev;
        f->head = e->next;
        if (f->head == NULL)
            f->tail = NULL;
        *pending = f->head != NULL;
    }
    aios_nv_unspin(&f->lock, flags);
    if (e == NULL)
        return NV_ERR_GENERIC;
    aios_nv_free(e);
    return NV_OK;
}

NV_STATUS NV_API_CALL os_read_file(void *h, NvU8 *p, NvU64 n, NvU64 off)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

void NV_API_CALL os_close_file(void *h)
{
    ABSENT();
}

// ---- nvidia.rs が呼ぶもの ----

const char *aios_nv_kms_start(void);
void aios_nv_kms_stop(void);

const char *aios_nv_version(void)
{
    return NV_VERSION_STRING;
}

// Linux の nvidia.ko と nvidia-modeset.ko を入れたときの順に (GPU を探す前まで)
const char *aios_nv_start(void)
{
    ctl.os_state = &ctl;
    ctl.flags = NV_FLAG_CONTROL | NV_FLAG_INITIALIZED;
    if (!rm_init_rm(NULL))
        return "rm_init_rm";
    const char *bad = rm_init_event_locks(NULL, &ctl) ? NULL : "rm_init_event_locks";
    if (bad == NULL) {
        bad = aios_nv_kms_start();
        if (bad)
            rm_destroy_event_locks(NULL, &ctl);
    }
    if (bad)
        rm_shutdown_rm(NULL);
    return bad;
}

void aios_nv_stop(void)
{
    aios_nv_kms_stop();
    rm_destroy_event_locks(NULL, &ctl);
    rm_shutdown_rm(NULL);
}

// GPU を 1 つ見つけて始める (Linux の nv_pci_probe_body と nv_start_device の順に)。しくじれば、その場所の名前
const char *aios_nv_probe(NvU64 dev, NvU32 *where)
{
    struct aios_pci p;
    int minor = 0;
    aios_nv_pci_info(dev, &p);
    while (minor < GPUS && gpus[minor]) minor++;
    if (minor == GPUS)
        return "too many GPUs";
    if (!rm_wait_for_bar_firewall(NULL, 0, p.bus, p.slot, p.func, p.device, p.subdevice))
        return "rm_wait_for_bar_firewall";
    if (!rm_is_supported_pci_device(p.class >> 16, p.class >> 8, p.vendor, p.device, p.subvendor, p.subdevice, NV_FALSE))
        return "rm_is_supported_pci_device";
    aios_nv_pci_enable(dev);

    struct gpu *g;
    if (alloc_zero((void **)&g, sizeof *g) != NV_OK)
        return "no memory";
    nv_state_t *nv = &g->nv;
    g->dev = dev;
    g->mmap.count = 1;
    g->revoked = g->safe_to_mmap = NV_TRUE;
    __builtin_memcpy(nv->cached_gpu_info.vbios_version, "??.??.??.??.??", 15);
    nv->os_state = g;
    g->dma.dev = dev;
    nv->dma_dev = &g->dma;
    nv->dma_mask = 0xffffffff;
    nv->pci_info = (nv_pci_info_t){ .domain = 0, .bus = p.bus, .slot = p.slot, .function = p.func, .vendor_id = p.vendor, .device_id = p.device };
    nv->subsystem_id = p.subdevice;
    nv->subsystem_vendor = p.subvendor;
    nv->handle = (void *)dev;
    nv->cpu_numa_node_id = -1; // NUMA_NO_NODE
    // メモリの BAR を、小さい番号から: レジスタ、GPU のメモリ、のこり (64 ビットのものは 2 つ分の場所をとる)
    for (int i = 0, j = 0; i < 6 && j < NV_GPU_NUM_BARS; i++) {
        if (p.size[i] == 0)
            continue;
        nv->bars[j].offset = 0x10 + i * 4;
        nv->bars[j].cpu_address = p.bar[i];
        nv->bars[j++].size = p.size[i];
    }
    nv->regs = &nv->bars[NV_GPU_BAR_INDEX_REGS];
    nv->fb = &nv->bars[NV_GPU_BAR_INDEX_FB];
    if (nv->regs->size == 0 || nv->fb->size == 0)
        return "no BAR";
    if (!rm_init_event_locks(NULL, nv))
        return "rm_init_event_locks";
    if (rm_is_supported_device(NULL, nv) != NV_OK)
        return "rm_is_supported_device";
    if (!rm_init_private_state(NULL, nv))
        return "rm_init_private_state";
    rm_init_dynamic_power_management(NULL, nv, NV_FALSE);
    rm_get_gpu_uuid_raw(NULL, nv);
    rm_set_rm_firmware_requested(NULL, nv);
    gpus[minor] = g;
    rm_notify_gpu_addition(NULL, nv);
    rm_enable_dynamic_power_management(NULL, nv);

    if (rm_ref_dynamic_power(NULL, nv, NV_DYNAMIC_PM_COARSE) != NV_OK)
        return "rm_ref_dynamic_power";
    if (os_alloc_mutex(&g->bh_mutex) != NV_OK)
        return "no memory";
    nv->queue = &gpu_work;
    nv->interrupt_line = aios_nv_irq(dev, isr, g);
    if (nv->interrupt_line == 0)
        return "no MSI";
    nv->flags |= NV_FLAG_USES_MSI;
    if (!rm_init_adapter(NULL, nv))
        return "rm_init_adapter";
    rm_get_gpu_uuid_raw(NULL, nv);
    nv->flags |= NV_FLAG_INITIALIZED;
    rm_request_dnotifier_state(NULL, nv);
    rm_unref_dynamic_power(NULL, nv, NV_DYNAMIC_PM_FINE);
    *where = minor;
    return NULL;
}

// 始めた GPU をみな止める (Linux の nv_pci_remove_helper と nv_stop_device と nv_shutdown_adapter の順に)
aios_u32 aios_nv_shutdown(void)
{
    aios_u32 n = 0;
    for (int i = 0; i < GPUS && gpus[i]; i++) {
        struct gpu *g = gpus[i];
        nv_state_t *nv = &g->nv;
        if (!(nv->flags & NV_FLAG_INITIALIZED))
            continue;
        rm_notify_gpu_removal(NULL, nv);
        rm_check_for_gpu_surprise_removal(NULL, nv);
        rm_ref_dynamic_power(NULL, nv, NV_DYNAMIC_PM_FINE);
        rm_disable_adapter(NULL, nv);
        // 割り込みのあとの仕事が終わってから、割り込みを外す
        aios_nv_flush(AIOS_NV_Q_IRQ);
        aios_nv_flush(AIOS_NV_Q_FAULT);
        nv->queue = NULL;
        aios_nv_flush(AIOS_NV_Q_GPU);
        aios_nv_irq_free(g->dev, nv->interrupt_line);
        rm_shutdown_adapter(NULL, nv);
        nv->flags &= ~NV_FLAG_INITIALIZED;
        rm_unref_dynamic_power(NULL, nv, NV_DYNAMIC_PM_COARSE);
        aios_nv_pci_clear_master(g->dev);
        n++;
    }
    return n;
}

// Linux の nv-procfs.c と同じ形
aios_u32 aios_nv_proc(NvU32 what, NvU32 minor, char *p, NvU32 n)
{
    static char dwords[512], msg[512];
    NvU32 at = 0;
#define PUT(...) do { if (at < n) at += os_snprintf(p + at, n - at, __VA_ARGS__); } while (0)
    if (what == AIOS_NV_PARAMS) {
        if (!aios_nv_arg("nvidia.NVreg_RegistryDwords", dwords, sizeof dwords))
            dwords[0] = 0;
        if (!aios_nv_arg("nvidia.NVreg_RmMsg", msg, sizeof msg))
            msg[0] = 0;
        for (nv_parm_t *e = nv_parms; e->name; e++)
            PUT("%s: %u\n", e->name, *e->data);
        PUT("CoherentGPUMemoryMode: \"driver\"\nRegistryDwords: \"%s\"\nRegistryDwordsPerDevice: \"\"\n", dwords);
        PUT("RegistryBinaryFilePerDevice: \"\"\nRmMsg: \"%s\"\nGpuBlacklist: \"\"\nTemporaryFilePath: \"\"\nExcludedGpus: \"\"\n", msg);
    } else if (what == AIOS_NV_VERSION) {
        PUT("NVRM version: %s\nGCC version:  %s\n", pNVRM_ID, __VERSION__);
    } else {
        nv_state_t *nv = &gpus[minor]->nv;
        char *uuid = nv->nv_uuid_cache.valid ? rm_get_gpu_uuid(NULL, nv) : NULL;
        int bits = 0;
        for (NvU64 m = nv->dma_mask; m; m >>= 1)
            bits += m & 1;
        PUT("Model: \t\t %s\n", rm_get_device_name(nv->pci_info.device_id, nv->subsystem_vendor, nv->subsystem_id));
        PUT("IRQ:   \t\t %d\n", nv->interrupt_line);
        if (uuid)
            PUT("GPU UUID: \t %s\n", uuid);
        os_free_mem(uuid);
        PUT("Video BIOS: \t %s\nBus Type: \t PCIe\n", nv->cached_gpu_info.vbios_version);
        PUT("DMA Size: \t %d bits\nDMA Mask: \t 0x%llx\n", bits, nv->dma_mask);
        PUT("Bus Location: \t %04x:%02x:%02x.%x\n", nv->pci_info.domain, nv->pci_info.bus, nv->pci_info.slot, nv->pci_info.function);
        PUT("Device Minor: \t %u\n", minor);
        PUT("GPU Firmware: \t %s\n", nv->cached_gpu_info.firmware_version[0] ? nv->cached_gpu_info.firmware_version : "N/A");
        PUT("GPU Excluded:\t No\n");
    }
#undef PUT
    return at < n ? at : n - 1;
}

// ---- /dev/nvidia* (Linux の nvidia_open、nvidia_ioctl、nvidia_poll、nvidia_mmap、nvidia_close) ----

enum { IO = 5, NXIO = 6, AGAIN = 11, NOMEM = 12, ACCES = 13, FAULT = 14, NODEV = 19, INVAL = 22, RANGE = 34 };

void *aios_nv_open(NvU32 minor, void *owner)
{
    // GPU は起動のときに始めてあって、だれも開いていなくても止めない
    nv_state_t *nv = minor == CTL_MINOR ? &ctl : minor < GPUS && gpus[minor] ? &gpus[minor]->nv : NULL;
    struct file *f;
    if (nv == NULL || !(nv->flags & NV_FLAG_INITIALIZED) || alloc_zero((void **)&f, sizeof *f) != NV_OK)
        return NULL;
    f->nv = nv;
    f->owner = owner;
    f->attach_lock.count = 1;
    return f;
}

static struct gpu *gpu_with_id(NvU32 id)
{
    for (int i = 0; i < GPUS; i++)
        if (gpus[i] && gpus[i]->nv.gpu_id == id && (gpus[i]->nv.flags & NV_FLAG_INITIALIZED))
            return gpus[i];
    return NULL;
}

aios_u32 aios_nv_gpu_list(void *info)
{
    nv_gpu_info_t *p = info;
    NvU32 n = 0;
    for (int i = 0; i < GPUS && n < NV_MAX_GPUS; i++) {
        const nv_state_t *nv = gpus[i] ? &gpus[i]->nv : NULL;
        if (nv == NULL || !(nv->flags & NV_FLAG_INITIALIZED))
            continue;
        p[n++] = (nv_gpu_info_t){
            .gpu_id = nv->gpu_id,
            .pci_info = { nv->pci_info.domain, nv->pci_info.bus, nv->pci_info.slot, nv->pci_info.function },
            .os_device_ptr = gpus[i],
        };
    }
    return n;
}

// GPU は始めたままなので、使う人を RM に数えさせるだけ (Linux の nvidia_dev_get と nvidia_dev_put)
int aios_nv_gpu_use(NvU32 id, int on, int reset_aware)
{
    struct gpu *g = gpu_with_id(id);
    if (g && !reset_aware)
        rm_set_external_kernel_client_count(NULL, &g->nv, on != 0);
    return g != NULL;
}

static void detach(struct file *f, NvU32 n)
{
    for (NvU32 i = 0; i < n; i++)
        if (f->attached[i])
            rm_set_external_kernel_client_count(NULL, &gpu_with_id(f->attached[i])->nv, NV_FALSE);
    aios_nv_free(f->attached);
    f->attached = NULL;
    f->nattached = 0;
}

void aios_nv_close(void *p)
{
    struct file *f = p;
    rm_cleanup_file_private(NULL, f->nv, &f->f);
    if (f->nattached)
        detach(f, f->nattached);
    // できごとを入れている途中のもの
    while (f->f.event_posting_refcount)
        aios_nv_yield();
    for (struct event *e = f->head, *next; e; e = next) {
        next = e->next;
        aios_nv_free(e);
    }
    for (nv_alloc_mapping_list_node_t *v = f->va, *next; v; v = next) {
        next = v->pNext;
        aios_nv_free(v->context.memArea.pRanges);
        aios_nv_free(v);
    }
    aios_nv_free(f);
}

NvU32 aios_nv_poll(void *p)
{
    struct file *f = p;
    NvU64 flags = aios_nv_spin(&f->lock);
    NvU32 mask = f->head || f->pending != f->shown ? 3 : 0; // POLLIN と POLLPRI
    f->seen = f->pending;
    aios_nv_unspin(&f->lock, flags);
    return mask;
}

// poll の答えを人に渡した: 中身のないできごとは 1 度だけ見せる
void aios_nv_poll_shown(void *p)
{
    struct file *f = p;
    f->shown = f->seen;
}

// 大きさが決まったとおりか: RM の知っているものは RM に、ほかはここで
static NvBool valid(NvU32 nr, NvU64 size)
{
    NV_STATUS s = rm_validate_ioctls(NULL, nr, size);
    if (s != NV_ERR_INVALID_COMMAND)
        return s == NV_OK;
    switch (nr) {
    case NV_ESC_CHECK_VERSION_STR: return size == sizeof(nv_ioctl_rm_api_version_t);
    case NV_ESC_IOCTL_XFER_CMD: return size == sizeof(nv_ioctl_xfer_t);
    case NV_ESC_ATTACH_GPUS_TO_FD: return size && size % sizeof(NvU32) == 0;
    case NV_ESC_CARD_INFO: return size && size % sizeof(nv_ioctl_card_info_t) == 0;
    case NV_ESC_QUERY_DEVICE_INTR: return size == sizeof(nv_ioctl_query_device_intr_t);
    case NV_ESC_SYS_PARAMS: return size == sizeof(nv_ioctl_sys_params_t);
    case NV_ESC_WAIT_OPEN_COMPLETE: return size == sizeof(nv_ioctl_wait_open_complete_t);
    case NV_ESC_NUMA_INFO: return size == sizeof(nv_ioctl_numa_info_t);
    }
    return NV_FALSE;
}

static long card_info(nv_ioctl_card_info_t *c, NvU32 n)
{
    NvU32 k = 0;
    __builtin_memset(c, 0, n * sizeof *c);
    for (int i = 0; i < GPUS; i++) {
        nv_state_t *nv = gpus[i] ? &gpus[i]->nv : NULL;
        if (nv == NULL || !(nv->flags & NV_FLAG_INITIALIZED))
            continue;
        if (k == n)
            return -INVAL;
        c[k].valid = NV_TRUE;
        c[k].pci_info.domain = nv->pci_info.domain;
        c[k].pci_info.bus = nv->pci_info.bus;
        c[k].pci_info.slot = nv->pci_info.slot;
        c[k].pci_info.vendor_id = nv->pci_info.vendor_id;
        c[k].pci_info.device_id = nv->pci_info.device_id;
        c[k].gpu_id = nv->gpu_id;
        c[k].interrupt_line = nv->interrupt_line;
        c[k].reg_address = nv->regs->cpu_address;
        c[k].reg_size = nv->regs->size;
        c[k].minor_number = i;
        c[k].fb_address = nv->fb->cpu_address;
        c[k++].fb_size = nv->fb->size;
    }
    return 0;
}

static long attach(struct file *f, const NvU32 *ids, NvU32 n)
{
    long r = -INVAL;
    aios_nv_down(&f->attach_lock);
    if (f->nattached == 0) {
        f->attached = aios_nv_alloc(n * sizeof *ids);
        r = f->attached ? 0 : -NOMEM;
        for (NvU32 i = 0; i < n && r == 0; i++) {
            struct gpu *g = gpu_with_id(ids[i]);
            f->attached[i] = ids[i];
            if (ids[i] && g == NULL) {
                detach(f, i);
                r = -INVAL;
            } else if (g) {
                rm_set_external_kernel_client_count(NULL, &g->nv, NV_TRUE);
            }
        }
        if (r == 0)
            f->nattached = n;
    }
    aios_nv_up(&f->attach_lock);
    return r;
}

static long ioctl(struct file *f, NvU32 nr, void *arg, NvU64 size)
{
    static NvU64 numa_block;
    nv_state_t *nv = f->nv;
    NvBool is_ctl = nv == &ctl;
    switch (nr) {
    case NV_ESC_WAIT_OPEN_COMPLETE: {
        nv_ioctl_wait_open_complete_t *p = arg;
        p->rc = 0;
        p->adapterStatus = NV_OK;
        return 0;
    }
    case NV_ESC_QUERY_DEVICE_INTR: {
        nv_ioctl_query_device_intr_t *p = arg;
        if (is_ctl || nv->regs->map == NULL)
            return -INVAL;
        p->intrStatus = *(volatile NvU32 *)(nv->regs->map + (NV_RM_DEVICE_INTR_ADDRESS >> 2));
        p->status = NV_OK;
        return 0;
    }
    case NV_ESC_CARD_INFO:
        return is_ctl ? card_info(arg, size / sizeof(nv_ioctl_card_info_t)) : -INVAL;
    case NV_ESC_ATTACH_GPUS_TO_FD:
        return is_ctl ? attach(f, arg, size / sizeof(NvU32)) : -INVAL;
    case NV_ESC_CHECK_VERSION_STR:
        return is_ctl && rm_perform_version_check(NULL, arg, size) == NV_OK ? 0 : -INVAL;
    case NV_ESC_SYS_PARAMS: {
        // はじめの人の言う大きさで決まる
        NvU64 was = 0, now = ((nv_ioctl_sys_params_t *)arg)->memblock_size;
        if (!is_ctl)
            return -INVAL;
        return __atomic_compare_exchange_n(&numa_block, &was, now, NV_FALSE, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST) || was == now ? 0 : -16;
    }
    case NV_ESC_NUMA_INFO: {
        nv_ioctl_numa_info_t *p = arg;
        if (is_ctl)
            return -INVAL;
        if (rm_get_gpu_numa_info(NULL, nv, p) != NV_OK)
            return -16;
        p->status = NV_IOCTL_NUMA_STATUS_DISABLED;
        p->use_auto_online = NV_FALSE;
        p->memblock_size = numa_block;
        return 0;
    }
    }
    return rm_ioctl(NULL, nv, &f->f, nr, arg, size) == NV_OK ? 0 : -INVAL;
}

// cmd は Linux の _IOC: 下の 8 ビットが番号、16 ビット目から 14 ビットが大きさ
long aios_nv_ioctl(void *p, NvU32 cmd, NvU64 arg)
{
    NvU32 nr = cmd & 0xff;
    NvU64 size = cmd >> 16 & 0x3fff;
    if (!valid(nr, size))
        return -INVAL;
    if (nr == NV_ESC_IOCTL_XFER_CMD) {
        // 大きさが 14 ビットに入らないもの
        nv_ioctl_xfer_t x;
        if (!aios_nv_copy_in(&x, arg, sizeof x))
            return -FAULT;
        nr = x.cmd;
        size = x.size;
        arg = (NvU64)NvP64_VALUE(x.ptr);
        if (size > NV_ABSOLUTE_MAX_IOCTL_SIZE || nr == NV_ESC_IOCTL_XFER_CMD || !valid(nr, size))
            return -INVAL;
    }
    void *copy = aios_nv_alloc(size);
    if (copy == NULL)
        return -NOMEM;
    long r = -FAULT;
    if (aios_nv_copy_in(copy, arg, size)) {
        r = ioctl(p, nr, copy, size);
        if (!aios_nv_copy_out(arg, copy, size))
            r = -FAULT;
    }
    aios_nv_free(copy);
    return r;
}

static int cache_kind(NvU32 cache)
{
    if (cache == NV_MEMORY_WRITECOMBINED && !rm_disable_iomap_wc())
        return AIOS_NV_MAP_COMBINED;
    return cache == NV_MEMORY_CACHED ? AIOS_NV_MAP_CACHED : AIOS_NV_MAP_UNCACHED;
}

// GPU のメモリかレジスタ (BAR の中) を写す: 番地は、すぐ前の ioctl が決めた範囲のつづき
static int mmap_gpu(struct file *f, const nv_alloc_mapping_context_t *c, NvU64 n, void *ctx)
{
    struct gpu *g = gpu_of(f->nv);
    const MemoryArea *m = &c->memArea;
    NvU64 size = 0, i;
    if (f->nv->flags & NV_FLAG_IN_SURPRISE_REMOVAL)
        return -INVAL;
    for (i = 0; i < m->numRanges; i++)
        size += m->pRanges[i].size;
    if (n * PAGE != size)
        return -NXIO;
    // GPU を眠らせているあいだは写せない (起こして、触れたときに写す道は、まだない)
    if (!g->safe_to_mmap) {
        ABSENT();
        return -AGAIN;
    }
    g->revoked = NV_FALSE;
    for (i = 0; i < m->numRanges; i++)
        for (NvU64 at = 0; at < m->pRanges[i].size; at += PAGE)
            aios_nv_map_page(ctx, m->pRanges[i].start + at);
    return cache_kind(c->caching);
}

// n ページの写しの中身を、aios_nv_map_page(ctx, 番地) で 1 枚ずつ答える。戻り値は負ならエラー、でなければ AIOS_NV_MAP_*
int aios_nv_mmap(void *p, NvU64 n, void *ctx, void **hold)
{
    struct file *f = p;
    if (f->f.handles)
        return -INVAL;
    int r = -INVAL;
    nv_alloc_mapping_list_node_t *v = *nv_acquire_file_va(&f->f, NV_FALSE);
    if (v && f->nv != &ctl) {
        r = mmap_gpu(f, &v->context, n, ctx);
    } else if (v) {
        struct pages *a = v->context.alloc;
        NvU64 at = v->context.page_index;
        if (at > a->n || n > a->n - at) {
            r = -RANGE;
        } else {
            for (NvU64 i = 0; i < n; i++)
                aios_nv_map_page(ctx, a->pa[at + i]);
            r = is_ram(a) ? AIOS_NV_MAP_RAM : cache_kind(a->cache);
            if (a->owned) {
                nv_inc_alloc_refcount(a);
                *hold = a;
            }
        }
    }
    if (r >= 0 && (v->context.prot & NV_PROTECT_WRITEABLE))
        r |= AIOS_NV_MAP_WRITE;
    nv_release_file_va(&f->f, NV_FALSE);
    return r;
}

void aios_nv_unhold(void *a)
{
    if (a)
        nv_dec_alloc_refcount(&ctl, a);
}
