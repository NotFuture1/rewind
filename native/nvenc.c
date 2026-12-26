// Thin C bridge to the NVENC driver API, so struct layouts come from NVIDIA's own header.
#define COBJMACROS
#include <windows.h>
#include <d3d11.h>
#include <stdio.h>
#include <stdlib.h>
#include "nvEncodeAPI.h"
#define SLOTS 8
typedef NVENCSTATUS(NVENCAPI *CreateFn)(NV_ENCODE_API_FUNCTION_LIST *);
typedef struct {
    NV_ENCODE_API_FUNCTION_LIST f; void *enc; uint32_t w, h;
    NV_ENC_REGISTERED_PTR reg[SLOTS]; NV_ENC_INPUT_PTR map[SLOTS]; NV_ENC_OUTPUT_PTR out[SLOTS];
} Rw;
static int fail(char *err, int n, const char *what, int st) { snprintf(err, n, "%s: NVENC status %d", what, st); return st ? st : -1; }
void rw_nv_close(Rw *r) {
    if (!r) return;
    if (r->enc) {
        for (int i = 0; i < SLOTS; i++) {
            if (r->map[i]) r->f.nvEncUnmapInputResource(r->enc, r->map[i]);
            if (r->reg[i]) r->f.nvEncUnregisterResource(r->enc, r->reg[i]);
            if (r->out[i]) r->f.nvEncDestroyBitstreamBuffer(r->enc, r->out[i]);
        }
        r->f.nvEncDestroyEncoder(r->enc);
    }
    free(r);
}
Rw *rw_nv_open(void *dev, uint32_t w, uint32_t h, uint32_t fps, uint32_t avg, uint32_t max, uint32_t cq, char *err, int n) {
    HMODULE m = LoadLibraryExW(L"nvEncodeAPI64.dll", NULL, LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (!m) { fail(err, n, "nvEncodeAPI64.dll missing", (int)GetLastError()); return NULL; }
    CreateFn create = (CreateFn)(void *)GetProcAddress(m, "NvEncodeAPICreateInstance");
    Rw *r = calloc(1, sizeof *r); int st;
    r->w = w; r->h = h; r->f.version = NV_ENCODE_API_FUNCTION_LIST_VER;
    if (!create || (st = create(&r->f))) { fail(err, n, "CreateInstance", create ? st : -1); goto bad; }
    NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS o = {.version = NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER, .deviceType = NV_ENC_DEVICE_TYPE_DIRECTX, .device = dev, .apiVersion = NVENCAPI_VERSION};
    if ((st = r->f.nvEncOpenEncodeSessionEx(&o, &r->enc))) { fail(err, n, "OpenSession", st); goto bad; }
    NV_ENC_PRESET_CONFIG pc = {.version = NV_ENC_PRESET_CONFIG_VER, .presetCfg = {.version = NV_ENC_CONFIG_VER}};
    if ((st = r->f.nvEncGetEncodePresetConfigEx(r->enc, NV_ENC_CODEC_H264_GUID, NV_ENC_PRESET_P4_GUID, NV_ENC_TUNING_INFO_HIGH_QUALITY, &pc))) { fail(err, n, "PresetConfig", st); goto bad; }
    NV_ENC_CONFIG c = pc.presetCfg;
    c.version = NV_ENC_CONFIG_VER; c.profileGUID = NV_ENC_H264_PROFILE_HIGH_GUID;
    c.gopLength = fps; c.frameIntervalP = 1;
    c.rcParams.rateControlMode = NV_ENC_PARAMS_RC_VBR; c.rcParams.averageBitRate = avg; c.rcParams.maxBitRate = max;
    c.rcParams.vbvBufferSize = max; c.rcParams.vbvInitialDelay = max / 2; c.rcParams.targetQuality = cq;
    c.rcParams.enableLookahead = 0; c.rcParams.lookaheadDepth = 0; c.rcParams.enableAQ = 1; c.rcParams.multiPass = NV_ENC_MULTI_PASS_DISABLED;
    NV_ENC_CONFIG_H264 *a = &c.encodeCodecConfig.h264Config;
    a->idrPeriod = fps; a->repeatSPSPPS = 1; a->chromaFormatIDC = 1; a->outputAUD = 0;
    NV_ENC_CONFIG_H264_VUI_PARAMETERS *v = &a->h264VUIParameters;
    v->videoSignalTypePresentFlag = 1; v->videoFormat = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED; v->videoFullRangeFlag = 0; v->colourDescriptionPresentFlag = 1;
    v->colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT709; v->transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709; v->colourMatrix = NV_ENC_VUI_MATRIX_COEFFS_BT709;
    v->timingInfoPresentFlag = 1; v->numUnitInTicks = 1; v->timeScale = fps * 2;
    NV_ENC_INITIALIZE_PARAMS ip = {.version = NV_ENC_INITIALIZE_PARAMS_VER, .encodeGUID = NV_ENC_CODEC_H264_GUID, .presetGUID = NV_ENC_PRESET_P4_GUID, .encodeWidth = w, .encodeHeight = h,
        .darWidth = w, .darHeight = h, .frameRateNum = fps, .frameRateDen = 1, .enablePTD = 1, .encodeConfig = &c, .maxEncodeWidth = w, .maxEncodeHeight = h, .tuningInfo = NV_ENC_TUNING_INFO_HIGH_QUALITY};
    if ((st = r->f.nvEncInitializeEncoder(r->enc, &ip))) { fail(err, n, "InitializeEncoder", st); goto bad; }
    for (int i = 0; i < SLOTS; i++) {
        NV_ENC_CREATE_BITSTREAM_BUFFER b = {.version = NV_ENC_CREATE_BITSTREAM_BUFFER_VER};
        if ((st = r->f.nvEncCreateBitstreamBuffer(r->enc, &b))) { fail(err, n, "CreateBitstream", st); goto bad; }
        r->out[i] = b.bitstreamBuffer;
    }
    return r;
bad:
    rw_nv_close(r); return NULL;
}
int rw_nv_register(Rw *r, int s, void *tex) {
    NV_ENC_REGISTER_RESOURCE g = {.version = NV_ENC_REGISTER_RESOURCE_VER, .resourceType = NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX, .width = r->w, .height = r->h, .resourceToRegister = tex, .bufferFormat = NV_ENC_BUFFER_FORMAT_NV12, .bufferUsage = NV_ENC_INPUT_IMAGE};
    int st = r->f.nvEncRegisterResource(r->enc, &g);
    r->reg[s] = st ? NULL : g.registeredResource; return st;
}
// Encodes one frame and blocks until its bitstream is ready. *ptr stays valid until rw_nv_release.
int rw_nv_encode(Rw *r, int s, uint64_t pts, int idr, void **ptr, uint32_t *size, int *key) {
    NV_ENC_MAP_INPUT_RESOURCE m = {.version = NV_ENC_MAP_INPUT_RESOURCE_VER, .registeredResource = r->reg[s]};
    int st = r->f.nvEncMapInputResource(r->enc, &m); if (st) return st;
    r->map[s] = m.mappedResource;
    NV_ENC_PIC_PARAMS p = {.version = NV_ENC_PIC_PARAMS_VER, .inputWidth = r->w, .inputHeight = r->h, .inputPitch = r->w, .encodePicFlags = idr ? NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS : 0,
        .inputTimeStamp = pts, .inputBuffer = m.mappedResource, .outputBitstream = r->out[s], .bufferFmt = m.mappedBufferFmt, .pictureStruct = NV_ENC_PIC_STRUCT_FRAME};
    if ((st = r->f.nvEncEncodePicture(r->enc, &p))) return st;
    NV_ENC_LOCK_BITSTREAM l = {.version = NV_ENC_LOCK_BITSTREAM_VER, .outputBitstream = r->out[s]};
    if ((st = r->f.nvEncLockBitstream(r->enc, &l))) return st;
    *ptr = l.bitstreamBufferPtr; *size = l.bitstreamSizeInBytes; *key = l.pictureType == NV_ENC_PIC_TYPE_IDR; return 0;
}
int rw_nv_release(Rw *r, int s) {
    int st = r->f.nvEncUnlockBitstream(r->enc, r->out[s]);
    if (r->map[s]) { int u = r->f.nvEncUnmapInputResource(r->enc, r->map[s]); r->map[s] = NULL; if (!st) st = u; }
    return st;
}
