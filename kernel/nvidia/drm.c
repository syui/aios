// /dev/dri (nvdrm.rs) の下の部分: 画面の部品 NVKMS の、カーネルの中の人むけの口 (KAPI: nvkms-kapi.h) を、aios.h の小さな形で。
// やることは Linux の nvidia-drm (kernel-open/nvidia-drm) と同じで、様子を持つのは nvdrm.rs のほう: ここは型を写すだけ。
// どれも眠るので、大きなロックを放して呼ぶ
#include "nvkms-kapi.h"
#include "nvkms.h"
#include "nvkms-format.h"
#include "aios.h"

static struct NvKmsKapiFunctionsTable kapi;

// DRM の形 (drm_fourcc.h)。NVKMS の番号の順 (nvidia-drm-format.c)。0 は DRM にないもの
#define F(a, b, c, d) ((aios_u32)(a) | (aios_u32)(b) << 8 | (aios_u32)(c) << 16 | (aios_u32)(d) << 24)
static const aios_u32 formats[] = {
    [NvKmsSurfaceMemoryFormatA1R5G5B5] = F('A', 'R', '1', '5'),
    [NvKmsSurfaceMemoryFormatX1R5G5B5] = F('X', 'R', '1', '5'),
    [NvKmsSurfaceMemoryFormatR5G6B5] = F('R', 'G', '1', '6'),
    [NvKmsSurfaceMemoryFormatA8R8G8B8] = F('A', 'R', '2', '4'),
    [NvKmsSurfaceMemoryFormatX8R8G8B8] = F('X', 'R', '2', '4'),
    [NvKmsSurfaceMemoryFormatX8B8G8R8] = F('X', 'B', '2', '4'),
    [NvKmsSurfaceMemoryFormatA2B10G10R10] = F('A', 'B', '3', '0'),
    [NvKmsSurfaceMemoryFormatX2B10G10R10] = F('X', 'B', '3', '0'),
    [NvKmsSurfaceMemoryFormatA8B8G8R8] = F('A', 'B', '2', '4'),
    [NvKmsSurfaceMemoryFormatR16G16B16A16] = F('A', 'B', '4', '8'),
    [NvKmsSurfaceMemoryFormatRF16GF16BF16AF16] = F('A', 'B', '4', 'H'),
    [NvKmsSurfaceMemoryFormatRF16GF16BF16XF16] = F('X', 'B', '4', 'H'),
    [NvKmsSurfaceMemoryFormatY8_U8__Y8_V8_N422] = F('Y', 'U', 'Y', 'V'),
    [NvKmsSurfaceMemoryFormatU8_Y8__V8_Y8_N422] = F('U', 'Y', 'V', 'Y'),
    [NvKmsSurfaceMemoryFormatY8___V8U8_N444] = F('N', 'V', '2', '4'),
    [NvKmsSurfaceMemoryFormatY8___U8V8_N444] = F('N', 'V', '4', '2'),
    [NvKmsSurfaceMemoryFormatY8___V8U8_N422] = F('N', 'V', '1', '6'),
    [NvKmsSurfaceMemoryFormatY8___U8V8_N422] = F('N', 'V', '6', '1'),
    [NvKmsSurfaceMemoryFormatY8___V8U8_N420] = F('N', 'V', '1', '2'),
    [NvKmsSurfaceMemoryFormatY8___U8V8_N420] = F('N', 'V', '2', '1'),
    [NvKmsSurfaceMemoryFormatY10___V10U10_N420] = F('P', '0', '1', '0'),
    [NvKmsSurfaceMemoryFormatY12___V12U12_N420] = F('P', '0', '1', '2'),
    [NvKmsSurfaceMemoryFormatY10___V10U10_N422] = F('P', '2', '1', '0'),
    [NvKmsSurfaceMemoryFormatY12___V12U12_N422] = F('P', '2', '1', '2'),
    [NvKmsSurfaceMemoryFormatY10___V10U10_N444] = F('P', '4', '1', '0'),
    [NvKmsSurfaceMemoryFormatY12___V12U12_N444] = F('P', '4', '1', '2'),
};

aios_u32 aios_nv_drm_format(aios_u32 i) { return i < sizeof formats / sizeof *formats ? formats[i] : 0; }

// ---- 装置 ----

static void event(const struct NvKmsKapiEvent *e)
{
    switch (e->type) {
    case NVKMS_EVENT_TYPE_FLIP_OCCURRED: aios_nv_drm_event(e->privateData, AIOS_DRM_FLIP, e->u.flipOccurred.head); break;
    case NVKMS_EVENT_TYPE_DPY_CHANGED: aios_nv_drm_event(e->privateData, AIOS_DRM_DISPLAY, e->u.displayChanged.display); break;
    case NVKMS_EVENT_TYPE_DYNAMIC_DPY_CONNECTED: aios_nv_drm_event(e->privateData, AIOS_DRM_DISPLAY, e->u.dynamicDisplayConnected.display); break;
    default: break;
    }
}

static aios_u32 want;
static aios_u32 want_id;

static void pick(const struct NvKmsKapiGpuInfo *i)
{
    const nv_gpu_info_t *g = &i->gpuInfo;
    if ((g->pci_info.bus << 8 | g->pci_info.slot << 3 | g->pci_info.function) == want)
        want_id = g->gpu_id;
}

// 透けかたを DRM のプロパティ (pixel blend mode と alpha) で決められるか
static aios_u32 blends(aios_u32 modes)
{
    aios_u32 both = 1 << NVKMS_COMPOSITION_BLENDING_MODE_PREMULT_SURFACE_ALPHA | 1 << NVKMS_COMPOSITION_BLENDING_MODE_NON_PREMULT_SURFACE_ALPHA;
    return (modes & both) == both;
}

// bdf (bus << 8 | slot << 3 | func) の GPU の画面。できなければ NULL (画面のない GPU も)
void *aios_nv_drm_start(aios_u32 bdf, void *data, struct aios_drm_caps *c)
{
    kapi.versionString = aios_nv_version();
    if (!nvKmsKapiGetFunctionsTableInternal(&kapi))
        return NULL;
    want = bdf;
    want_id = 0;
    kapi.enumerateGpus(pick);
    struct NvKmsKapiAllocateDeviceParams p = { .gpuId = want_id, .migDevice = NO_MIG_DEVICE, .privateData = data, .eventCallback = event };
    struct NvKmsKapiDevice *d = want_id ? kapi.allocateDevice(&p) : NULL;
    if (!d)
        return NULL;
    struct NvKmsKapiDeviceResourcesInfo *r = aios_nv_alloc(sizeof *r);
    if (r)
        __builtin_memset(r, 0, sizeof *r);
    if (!r || !kapi.getDeviceResourcesInfo(d, r)) {
        aios_nv_free(r);
        kapi.freeDevice(d);
        return NULL;
    }
    *c = (struct aios_drm_caps){
        .gpu = want_id,
        .heads = r->numHeads,
        .size = { r->caps.minWidthInPixels, r->caps.minHeightInPixels, r->caps.maxWidthInPixels, r->caps.maxHeightInPixels },
        .cursor = r->caps.maxCursorSizeInPixels,
        .cursor_blend = blends(r->caps.validCursorCompositionModes),
        .cursor_formats = r->caps.supportedCursorSurfaceMemoryFormats,
        .pitch = r->caps.pitchAlignment,
        .vidmem = r->caps.hasVideoMemory,
        .kind = r->caps.genericPageKind,
        .sems = r->caps.numDisplaySemaphores,
        .sem_stride = r->caps.semsurf.stride,
        .sem_max = r->caps.semsurf.maxSubmittedOffset,
    };
    for (int i = 0; i < 4 && i < NVKMS_KAPI_MAX_HEADS; i++)
        c->layers[i] = r->numLayers[i];
    for (int i = 0; i < AIOS_DRM_LAYERS; i++) {
        c->layer[i].formats = r->supportedSurfaceMemoryFormats[i];
        c->layer[i].blend = blends(r->caps.layer[i].validCompositionModes);
        c->layer[i].rotate = r->caps.layer[i].validRRTransforms;
    }
    aios_nv_free(r);
    return d;
}

// できごとを受けはじめる
int aios_nv_drm_listen(void *d)
{
    return kapi.declareEventInterest(d, 1 << NVKMS_EVENT_TYPE_DPY_CHANGED | 1 << NVKMS_EVENT_TYPE_DYNAMIC_DPY_CONNECTED | 1 << NVKMS_EVENT_TYPE_FLIP_OCCURRED);
}

// 装置を返す (nv_drm_dev_unload)。返すと、NVKMS は起動のときの画面を映しなおして、GPU を放す
void aios_nv_drm_stop(void *d)
{
    kapi.declareEventInterest(d, 0);
    kapi.freeDevice(d);
}

int aios_nv_drm_own(void *d, int on)
{
    if (on)
        return kapi.grabOwnership(d);
    kapi.releaseOwnership(d);
    return 1;
}

int aios_nv_drm_crc(void *d, aios_u32 head, aios_u32 *v)
{
    struct NvKmsKapiCrcs c = { 0 };
    if (!kapi.getCRC32(d, head, &c))
        return 0;
    const struct NvKmsKapiDpyCRC32 *p[] = { &c.compositorCrc32, &c.rasterGeneratorCrc32, &c.outputCrc32 };
    for (int i = 0; i < 3; i++) {
        v[i * 2] = p[i]->value;
        v[i * 2 + 1] = p[i]->supported;
    }
    return 1;
}

// ---- モニター ----

// 画面の出口 (NvKmsKapiDisplay) の番号を h に (n まで) 入れて、数を返す
aios_u32 aios_nv_drm_displays(void *d, aios_u32 *h, aios_u32 n)
{
    NvU32 k = 0;
    if (!kapi.getDisplays(d, &k, NULL) || k == 0 || k > n)
        return 0;
    return kapi.getDisplays(d, &k, h) ? k : 0;
}

int aios_nv_drm_display(void *d, aios_u32 h, struct aios_drm_display *o)
{
    static const aios_u8 types[] = { // DRM_MODE_CONNECTOR_*
        [NVKMS_CONNECTOR_TYPE_DP] = 10, [NVKMS_CONNECTOR_TYPE_VGA] = 1, [NVKMS_CONNECTOR_TYPE_DVI_I] = 2, [NVKMS_CONNECTOR_TYPE_DVI_D] = 3,
        [NVKMS_CONNECTOR_TYPE_HDMI] = 11, [NVKMS_CONNECTOR_TYPE_LVDS] = 7, [NVKMS_CONNECTOR_TYPE_DSI] = 16, [NVKMS_CONNECTOR_TYPE_DP_SERIALIZER] = 10,
    };
    struct NvKmsKapiStaticDisplayInfo *s = aios_nv_alloc(sizeof *s);
    struct NvKmsKapiConnectorInfo *c = aios_nv_alloc(sizeof *c);
    int ok = 0;
    if (s && c) {
        __builtin_memset(s, 0, sizeof *s);
        __builtin_memset(c, 0, sizeof *c);
        ok = kapi.getStaticDisplayInfo(d, h, s) && kapi.getConnectorInfo(d, s->connectorHandle, c);
    }
    if (ok) {
        *o = (struct aios_drm_display){ .handle = s->handle, .heads = s->headMask, .index = c->physicalIndex };
        o->connector = c->type < sizeof types ? types[c->type] : 0;
        if (c->type == NVKMS_CONNECTOR_TYPE_DP && s->internal)
            o->connector = 14; // eDP
        switch (c->signalFormat) { // DRM_MODE_ENCODER_*
        case NVKMS_CONNECTOR_SIGNAL_FORMAT_TMDS:
        case NVKMS_CONNECTOR_SIGNAL_FORMAT_DP: o->encoder = 2; break;
        case NVKMS_CONNECTOR_SIGNAL_FORMAT_LVDS: o->encoder = 3; break;
        case NVKMS_CONNECTOR_SIGNAL_FORMAT_VGA: o->encoder = 1; break;
        case NVKMS_CONNECTOR_SIGNAL_FORMAT_DSI: o->encoder = 6; break;
        default: break;
        }
        __builtin_memcpy(o->path, s->dpAddress, sizeof o->path < sizeof s->dpAddress ? sizeof o->path : sizeof s->dpAddress);
    }
    aios_nv_free(s);
    aios_nv_free(c);
    return ok;
}

// 出口にモニターがつながっているか。edid は 2048 バイトまで (長さは *len に)
int aios_nv_drm_detect(void *d, aios_u32 h, struct aios_drm_monitor *m, aios_u8 *edid)
{
    struct NvKmsKapiDynamicDisplayParams *p = aios_nv_alloc(sizeof *p);
    if (!p)
        return 0;
    __builtin_memset(p, 0, sizeof *p);
    p->handle = h;
    int ok = kapi.getDynamicDisplayInfo(d, p);
    if (ok) {
        *m = (struct aios_drm_monitor){ p->connected, p->vrrSupported, p->maxWidthInPixels, p->maxHeightInPixels, p->edid.bufferSize };
        __builtin_memcpy(edid, p->edid.buffer, sizeof p->edid.buffer);
    }
    aios_nv_free(p);
    return ok;
}

static void to_mode(const struct NvKmsKapiDisplayMode *s, struct aios_drm_mode *m)
{
    const struct NvKmsKapiDisplayModeTimings *t = &s->timings;
    *m = (struct aios_drm_mode){
        .clock = (t->pixelClockHz + 500) / 1000,
        .h = { t->hVisible, t->hSyncStart, t->hSyncEnd, t->hTotal, t->hSkew },
        .v = { t->vVisible, t->vSyncStart, t->vSyncEnd, t->vTotal },
        // DRM_MODE_FLAG_PHSYNC、NHSYNC、PVSYNC、NVSYNC、INTERLACE、DBLSCAN
        .flags = t->flags.hSyncPos | t->flags.hSyncNeg << 1 | t->flags.vSyncPos << 2 | t->flags.vSyncNeg << 3 | t->flags.interlaced << 4 | t->flags.doubleScan << 5,
    };
    __builtin_memcpy(m->name, s->name, sizeof m->name);
    m->name[sizeof m->name - 1] = 0;
}

static void from_mode(const struct aios_drm_mode *m, struct NvKmsKapiDisplayMode *o)
{
    struct NvKmsKapiDisplayModeTimings *t = &o->timings;
    __builtin_memset(o, 0, sizeof *o);
    t->refreshRate = m->hz * 1000;
    t->pixelClockHz = m->clock * 1000;
    t->hVisible = m->h[0];
    t->hSyncStart = m->h[1];
    t->hSyncEnd = m->h[2];
    t->hTotal = m->h[3];
    t->hSkew = m->h[4];
    t->vVisible = m->v[0];
    t->vSyncStart = m->v[1];
    t->vSyncEnd = m->v[2];
    t->vTotal = m->v[3];
    t->flags.hSyncPos = m->flags & 1;
    t->flags.hSyncNeg = m->flags >> 1 & 1;
    t->flags.vSyncPos = m->flags >> 2 & 1;
    t->flags.vSyncNeg = m->flags >> 3 & 1;
    t->flags.interlaced = m->flags >> 4 & 1;
    t->flags.doubleScan = m->flags >> 5 & 1;
    __builtin_memcpy(o->name, m->name, sizeof m->name);
}

// i 番目のモード。0 はもうない、負はしくじった。使えるなら 1、モニターのいちばんよいものなら 2 を足す
int aios_nv_drm_mode(void *d, aios_u32 h, aios_u32 i, struct aios_drm_mode *m)
{
    struct NvKmsKapiDisplayMode k = { 0 };
    NvBool valid = 0, best = 0;
    int r = kapi.getDisplayMode(d, h, i, &k, &valid, &best);
    if (r <= 0)
        return r;
    to_mode(&k, m);
    return 4 | (valid ? 1 : 0) | (best ? 2 : 0);
}

int aios_nv_drm_mode_ok(void *d, aios_u32 h, const struct aios_drm_mode *m)
{
    struct NvKmsKapiDisplayMode k;
    from_mode(m, &k);
    return kapi.validateDisplayMode(d, h, &k);
}

// ---- メモリ ----

void *aios_nv_drm_alloc(void *d, aios_u64 size, aios_u32 flags, aios_u8 *compressible)
{
    struct NvKmsKapiAllocateMemoryParams p = {
        .layout = flags & AIOS_DRM_TILED ? NvKmsSurfaceMemoryLayoutBlockLinear : NvKmsSurfaceMemoryLayoutPitch,
        .type = flags & AIOS_DRM_OFFSCREEN ? NVKMS_KAPI_ALLOCATION_TYPE_OFFSCREEN : NVKMS_KAPI_ALLOCATION_TYPE_SCANOUT,
        .size = size,
        .noDisplayCaching = !!(flags & AIOS_DRM_UNCACHED),
        .useVideoMemory = !!(flags & AIOS_DRM_VIDMEM),
        .compressible = compressible,
    };
    return kapi.allocateMemory(d, &p);
}

void *aios_nv_drm_import(void *d, aios_u64 size, aios_u64 p, aios_u64 n) { return kapi.importMemory(d, size, p, n); }
int aios_nv_drm_export(void *d, void *m, aios_u64 p, aios_u64 n) { return kapi.exportMemory(d, m, p, n); }
void aios_nv_drm_free(void *d, void *m) { kapi.freeMemory(d, m); }
int aios_nv_drm_is_vidmem(void *m) { return kapi.isVidmem(m); }

// GPU のメモリの、CPU から見る番地 (つづいている)。0 はできない。返すのは unmap
aios_u64 aios_nv_drm_map(void *d, void *m)
{
    void *p = NULL;
    if (!kapi.mapMemory(d, m, NVKMS_KAPI_MAPPING_TYPE_USER, &p))
        return 0;
    kapi.gc6BlockerRefCntInc(d);
    return (aios_u64)p;
}

void aios_nv_drm_unmap(void *d, void *m, aios_u64 pa)
{
    kapi.gc6BlockerRefCntDec(d);
    kapi.unmapMemory(d, m, NVKMS_KAPI_MAPPING_TYPE_USER, (void *)pa);
}

// RAM にあるものの、ページの番地を ctx へ 1 枚ずつ (aios_nv_map_page)
int aios_nv_drm_pages(void *d, void *m, void *ctx)
{
    NvU64 *p = NULL;
    NvU32 n = 0;
    if (!kapi.getMemoryPages(d, m, &p, &n))
        return 0;
    for (NvU32 i = 0; i < n; i++)
        aios_nv_map_page(ctx, p[i]);
    kapi.freeMemoryPages(p);
    return 1;
}

// modifier は、あれば *mod (ADDFB2 の MODIFIERS)
void *aios_nv_drm_surface(void *d, const struct aios_drm_surface *s)
{
    struct NvKmsKapiCreateSurfaceParams p = { .width = s->w, .height = s->h, .format = s->format };
    for (int i = 0; i < NVKMS_MAX_PLANES_PER_SURFACE && i < 3; i++) {
        p.planes[i].memory = s->mem[i];
        p.planes[i].offset = s->offset[i];
        p.planes[i].pitch = s->pitch[i];
    }
    if (s->explicit) {
        p.explicit_layout = NV_TRUE;
        p.layout = s->modifier & 0x10 ? NvKmsSurfaceMemoryLayoutBlockLinear : NvKmsSurfaceMemoryLayoutPitch;
        p.log2GobsPerBlockY = s->modifier & 0xf;
    }
    return kapi.createSurface(d, &p);
}

void aios_nv_drm_free_surface(void *d, void *s) { kapi.destroySurface(d, s); }

// ---- 映す ----

// plane の重ねかた (DRM の pixel blend mode: 0 は PREMULTI、1 は COVERAGE、2 は NONE)。alpha があれば全体の濃さも
static aios_u32 blend(const struct aios_drm_layer *l)
{
    if (l->blend == AIOS_DRM_OPAQUE || l->blend == 2)
        return NVKMS_COMPOSITION_BLENDING_MODE_OPAQUE;
    return l->blend == 1 ? NVKMS_COMPOSITION_BLENDING_MODE_NON_PREMULT_SURFACE_ALPHA : NVKMS_COMPOSITION_BLENDING_MODE_PREMULT_SURFACE_ALPHA;
}

static void layer(const struct aios_drm_layer *n, const struct aios_drm_layer *o, struct NvKmsKapiLayerRequestedConfig *r)
{
    static const aios_u8 spaces[] = { NVKMS_INPUT_COLOR_SPACE_BT601, NVKMS_INPUT_COLOR_SPACE_BT709, NVKMS_INPUT_COLOR_SPACE_BT2020 };
    struct NvKmsKapiLayerConfig *c = &r->config;
    c->csc = NVKMS_IDENTITY_CSC_MATRIX;
    if (n->surface) {
        c->surface = n->surface;
        c->srcX = n->src[0], c->srcY = n->src[1], c->srcWidth = n->src[2], c->srcHeight = n->src[3];
        c->dstX = n->dst[0], c->dstY = n->dst[1], c->dstWidth = n->dst[2], c->dstHeight = n->dst[3];
        // DRM の rotation: ビット 0〜3 が 0、90、180、270 度、4 と 5 が左右と上下の裏返し
        c->rrParams.rotation = n->rotate & 8 ? NVKMS_ROTATION_270 : n->rotate & 4 ? NVKMS_ROTATION_180 : n->rotate & 2 ? NVKMS_ROTATION_90 : NVKMS_ROTATION_0;
        c->rrParams.reflectionX = !!(n->rotate & 16);
        c->rrParams.reflectionY = !!(n->rotate & 32);
        c->compParams.compMode = blend(n);
        c->compParams.surfaceAlpha = n->blend == AIOS_DRM_OPAQUE ? 0 : n->alpha >> 8;
        c->inputColorSpace = n->yuv ? spaces[n->space < 3 ? n->space : 1] : NVKMS_INPUT_COLOR_SPACE_NONE;
        c->inputColorRange = !n->yuv ? NVKMS_INPUT_COLOR_RANGE_DEFAULT : n->full ? NVKMS_INPUT_COLOR_RANGE_FULL : NVKMS_INPUT_COLOR_RANGE_LIMITED;
        c->inputTf = NVKMS_INPUT_TF_LINEAR;
        c->outputTf = NVKMS_OUTPUT_TF_NONE;
        c->minPresentInterval = n->tear ? 0 : 1;
        c->tearing = !!n->tear;
        if (n->sem >= 0) {
            c->syncParams.semaphoreSpecified = NV_TRUE;
            c->syncParams.u.semaphore.index = n->sem;
        }
    }
    if (!n->touched)
        return;
    // 中身が同じでも surface はいつも変わったことに (flip のできごとのため)
    NvBool all = !n->surface || !o->surface;
#define CHANGED(f) (all || __builtin_memcmp(&n->f, &o->f, sizeof n->f) != 0)
    r->flags.surfaceChanged = NV_TRUE;
    r->flags.srcXYChanged = all || n->src[0] != o->src[0] || n->src[1] != o->src[1];
    r->flags.srcWHChanged = all || n->src[2] != o->src[2] || n->src[3] != o->src[3];
    r->flags.dstXYChanged = all || n->dst[0] != o->dst[0] || n->dst[1] != o->dst[1];
    r->flags.dstWHChanged = all || n->dst[2] != o->dst[2] || n->dst[3] != o->dst[3];
    r->flags.inputColorSpaceChanged = CHANGED(yuv) || CHANGED(space);
    r->flags.inputColorRangeChanged = CHANGED(yuv) || CHANGED(full);
#undef CHANGED
    if (all) {
        r->flags.cscChanged = NV_TRUE;
        r->flags.inputTfChanged = NV_TRUE;
        r->flags.outputTfChanged = NV_TRUE;
    }
    if (!n->surface) {
        r->flags.hdrMetadataChanged = NV_TRUE;
        r->flags.matrixOverridesChanged = NV_TRUE;
        r->flags.ilutChanged = NV_TRUE;
        r->flags.tmoChanged = NV_TRUE;
        r->flags.precompColorPassthroughChanged = NV_TRUE;
    }
}

// heads (ビット) の様子を n に。o はいまの様子。commit が 0 なら、できるかを見るだけ。できれば 1
int aios_nv_drm_commit(void *d, aios_u32 heads, const struct aios_drm_head *n, const struct aios_drm_head *o, int commit)
{
    struct NvKmsKapiRequestedModeSetConfig *q = aios_nv_alloc(sizeof *q);
    struct NvKmsKapiModeSetReplyConfig *reply = aios_nv_alloc(sizeof *reply);
    int ok = 0;
    if (!q || !reply)
        goto out;
    __builtin_memset(q, 0, sizeof *q);
    __builtin_memset(reply, 0, sizeof *reply);
    q->headsMask = heads;
    for (int h = 0; h < NVKMS_KAPI_MAX_HEADS && h < 4; h++) {
        if (!(heads & 1 << h))
            continue;
        struct NvKmsKapiHeadRequestedConfig *r = &q->headRequestedConfig[h];
        struct NvKmsKapiHeadModeSetConfig *c = &r->modeSetConfig;
        c->bActive = n[h].active;
        // モードを決めるときは、変えたと言わなくてもみな使われる。0 が「そのまま」でないもの:
        c->olutFpNormScale = NVKMS_OLUT_FP_NORM_SCALE_DEFAULT; // 出口の倍率 (0 なら、モニタは真っ黒)
        c->colorFormat = NV_KMS_DPY_ATTRIBUTE_REQUESTED_COLOR_FORMAT_UNKNOWN; // おまかせ (0 は RGB)
        c->vrrEnabled = n[h].vrr;
        c->numDisplays = n[h].displays;
        for (aios_u32 i = 0; i < n[h].displays && i < NVKMS_KAPI_MAX_CLONE_DISPLAYS && i < 4; i++)
            c->displays[i] = n[h].display[i];
        if (n[h].displays)
            from_mode(&n[h].mode, &c->mode);
        r->flags.activeChanged = n[h].active != o[h].active;
        r->flags.displaysChanged = n[h].displays != o[h].displays || __builtin_memcmp(n[h].display, o[h].display, sizeof n[h].display) != 0;
        r->flags.modeChanged = __builtin_memcmp(&n[h].mode, &o[h].mode, sizeof n[h].mode) != 0;
        r->flags.vrrEnabledChanged = n[h].vrr != o[h].vrr;
        const struct aios_drm_layer *cur = &n[h].cursor, *old = &o[h].cursor;
        struct NvKmsKapiCursorRequestedConfig *k = &r->cursorRequestedConfig;
        if (cur->surface) {
            k->surface = cur->surface;
            k->dstX = cur->dst[0];
            k->dstY = cur->dst[1];
            k->compParams.compMode = blend(cur);
            k->compParams.surfaceAlpha = cur->alpha >> 8;
        }
        if (cur->touched) {
            k->flags.surfaceChanged = NV_TRUE;
            k->flags.dstXYChanged = cur->surface && (!old->surface || cur->dst[0] != old->dst[0] || cur->dst[1] != old->dst[1]);
        }
        for (int i = 0; i < AIOS_DRM_LAYERS; i++)
            layer(&n[h].layer[i], &o[h].layer[i], &r->layerRequestedConfig[i]);
    }
    if (commit)
        __asm__ volatile("sfence" ::: "memory"); // CPU で描いたもの (書きためたもの) を、先に出す
    ok = kapi.applyModeSetConfig(d, q, reply, commit != 0);
out:
    aios_nv_free(q);
    aios_nv_free(reply);
    return ok;
}

// ---- 待つもの ----

// 画面が映す前に待つ印 (番号は caps の sems まで): 0 は用意する (使っていれば 0)、1 は進める、2 はやめる
int aios_nv_drm_display_sem(void *d, aios_u32 i, int op)
{
    if (op == 0)
        return kapi.tryInitDisplaySemaphore(d, i);
    if (op == 1)
        kapi.signalDisplaySemaphore(d, i);
    else
        kapi.cancelDisplaySemaphore(d, i);
    return 1;
}

// ユーザーの semaphore surface。*map に値、*max に max submitted の写し (なければ NULL)
// semsurf-size.patch: 写した大きさ
NvU64 nvKmsKapiSemaphoreSurfaceSize(const struct NvKmsKapiSemaphoreSurface *ss);

void *aios_nv_drm_sem_import(void *d, aios_u64 p, aios_u64 n, void **map, void **max, aios_u64 *size)
{
    struct NvKmsKapiSemaphoreSurface *s = kapi.importSemaphoreSurface(d, p, n, map, max);
    *size = s ? nvKmsKapiSemaphoreSurfaceSize(s) : 0;
    return s;
}

void aios_nv_drm_sem_free(void *d, void *s) { kapi.freeSemaphoreSurface(d, s); }

// index の値が wait になったら f(data) (割り込みのあとの仕事から。f がなければ知らせず、値を next にするだけ)。
// 答えは AIOS_DRM_SEM_*。*h は unwait に渡す
int aios_nv_drm_sem_wait(void *d, void *s, void (*f)(void *), void *data, aios_u64 index, aios_u64 wait, aios_u64 next, void **h)
{
    switch (kapi.registerSemaphoreSurfaceCallback(d, s, f, data, index, wait, next, (struct NvKmsKapiSemaphoreSurfaceCallback **)h)) {
    case NVKMS_KAPI_REG_WAITER_SUCCESS: return AIOS_DRM_SEM_WAITING;
    case NVKMS_KAPI_REG_WAITER_ALREADY_SIGNALLED: return AIOS_DRM_SEM_DONE;
    default: return AIOS_DRM_SEM_BAD;
    }
}

// やめられれば 1 (でなければ、f はもう呼ばれたか、呼ばれているところ)
int aios_nv_drm_sem_unwait(void *d, void *s, aios_u64 index, aios_u64 wait, void *h) { return kapi.unregisterSemaphoreSurfaceCallback(d, s, index, wait, h); }
