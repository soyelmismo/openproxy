#define _GNU_SOURCE
#include "onnx_bridge.h"
#include "onnxruntime_c_api.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#define DL_OPEN(path) (void*)LoadLibraryA(path)
#define DL_SYM(handle, sym) (void*)GetProcAddress((HMODULE)(handle), sym)
#define DL_CLOSE(handle) FreeLibrary((HMODULE)(handle))
#define DL_ERROR() "LoadLibrary failed"
static SRWLOCK g_ort_lock = SRWLOCK_INIT;
#define ORT_LOCK() AcquireSRWLockExclusive(&g_ort_lock)
#define ORT_UNLOCK() ReleaseSRWLockExclusive(&g_ort_lock)
#else
#include <dlfcn.h>
#include <pthread.h>
#include <unistd.h>
#define DL_OPEN(path) dlopen(path, RTLD_NOW | RTLD_GLOBAL)
#define DL_SYM(handle, sym) dlsym(handle, sym)
#define DL_CLOSE(handle) dlclose(handle)
#define DL_ERROR() "failed to load dynamic library"
static pthread_mutex_t g_ort_lock = PTHREAD_MUTEX_INITIALIZER;
#define ORT_LOCK() pthread_mutex_lock(&g_ort_lock)
#define ORT_UNLOCK() pthread_mutex_unlock(&g_ort_lock)
#endif
static void* g_ort_dl_handle = NULL;
static const OrtApi* g_ort_api = NULL;

static void set_error(char* err_buf, size_t err_buf_len, const char* msg) {
    if (err_buf && err_buf_len > 0) {
        snprintf(err_buf, err_buf_len, "%s", msg);
    }
}

static const char* candidate_paths[] = {
    "/usr/local/lib/libonnxruntime.so",
    "/usr/lib/libonnxruntime.so",
    "/usr/lib/x86_64-linux-gnu/libonnxruntime.so",
    "/usr/lib/aarch64-linux-gnu/libonnxruntime.so",
    "/opt/homebrew/lib/libonnxruntime.dylib",
    "/usr/local/lib/libonnxruntime.dylib",
#ifdef _WIN32
    "C:\\onnxruntime\\onnxruntime.dll",
    "onnxruntime.dll",
#endif
    NULL
};

/* Security (OP-12): the ONNX library is loaded INTO the isolated worker via
 * dlopen/LoadLibrary. Bare relative names ("libonnxruntime.so") resolved
 * through LD_LIBRARY_PATH and the current working directory, letting anyone
 * who controls either inject code directly into the process. Only explicit
 * absolute paths are accepted. */
static int is_absolute_lib_path(const char* path) {
    if (!path || path[0] == '\0') return 0;
#ifdef _WIN32
    if (path[0] == '\\' || (path[0] != '\0' && path[1] == ':')) return 1;
    /* Fall back to the classic DLL search for the bare Windows name kept in
     * candidate_paths; every other name must be absolute. */
    return strcmp(path, "onnxruntime.dll") == 0;
#else
    return path[0] == '/';
#endif
}

/* ---------- shared runtime handle ---------- */

/* Every session in this file needs the same five ORT objects. Opening them
 * once here keeps the dlopen policy, the API version pin and the teardown
 * order in a single place instead of once per model. */
typedef struct OnnxHandle {
    void* dl_handle;
    const OrtApi* ort;
    OrtEnv* env;
    OrtSessionOptions* opts;
    OrtSession* session;
    OrtMemoryInfo* mem_info;
} OnnxHandle;

static void onnx_handle_close(OnnxHandle* h);

static OnnxHandle* onnx_handle_open(
    const char* onnx_lib_path,
    const char* model_path,
    int num_threads,
    const char* env_name,
    char* err_buf,
    size_t err_buf_len
) {
    /* Reuse the cached ORT handle/API when already loaded (critical for lazy
     * vision/audio sessions created after Landlock blocks dlopen). */
    ORT_LOCK();
    void* handle = g_ort_dl_handle;
    const OrtApi* ort = g_ort_api;
    if (!handle || !ort) {
        const char* env_path = getenv("OPENPROXY_ONNX_LIB");
        if (onnx_lib_path && onnx_lib_path[0] != '\0') {
            if (!is_absolute_lib_path(onnx_lib_path)) {
                ORT_UNLOCK();
                set_error(err_buf, err_buf_len,
                          "onnx lib path must be absolute (relative paths would "
                          "resolve through LD_LIBRARY_PATH/CWD)");
                return NULL;
            }
            handle = DL_OPEN(onnx_lib_path);
        }
        if (!handle && env_path && env_path[0] != '\0') {
            if (!is_absolute_lib_path(env_path)) {
                ORT_UNLOCK();
                set_error(err_buf, err_buf_len, "OPENPROXY_ONNX_LIB must be an absolute path");
                return NULL;
            }
            handle = DL_OPEN(env_path);
        }
        if (!handle) {
            for (int i = 0; candidate_paths[i] != NULL; ++i) {
                handle = DL_OPEN(candidate_paths[i]);
                if (handle) break;
            }
        }
        if (!handle) {
            ORT_UNLOCK();
            set_error(err_buf, err_buf_len, DL_ERROR());
            return NULL;
        }
        OrtApiBase* (*get_api_base)(void) = (OrtApiBase* (*)(void))DL_SYM(handle, "OrtGetApiBase");
        const OrtApiBase* base = get_api_base ? get_api_base() : NULL;
        ort = base ? base->GetApi(20) : NULL;
        if (!ort) {
            DL_CLOSE(handle);
            ORT_UNLOCK();
            set_error(err_buf, err_buf_len,
                      !get_api_base ? "dlsym / GetProcAddress OrtGetApiBase failed"
                      : !base       ? "OrtGetApiBase returned NULL"
                                    : "OrtApi version 20 not supported by runtime");
            return NULL;
        }
        g_ort_dl_handle = handle;
        g_ort_api = ort;
    }
    ORT_UNLOCK();

    OnnxHandle* h = (OnnxHandle*)calloc(1, sizeof(OnnxHandle));
    if (!h) {
        set_error(err_buf, err_buf_len, "out of memory allocating ONNX handle");
        return NULL;
    }
    h->dl_handle = handle;
    h->ort = ort;

    OrtStatus* status = ort->CreateEnv(ORT_LOGGING_LEVEL_WARNING, env_name, &h->env);
    if (status) {
        set_error(err_buf, err_buf_len, ort->GetErrorMessage(status));
        ort->ReleaseStatus(status);
        onnx_handle_close(h);
        return NULL;
    }

    status = ort->CreateSessionOptions(&h->opts);
    if (status) {
        set_error(err_buf, err_buf_len, ort->GetErrorMessage(status));
        ort->ReleaseStatus(status);
        onnx_handle_close(h);
        return NULL;
    }
    if (num_threads > 0) {
        ort->SetIntraOpNumThreads(h->opts, num_threads);
    }
    ort->SetSessionGraphOptimizationLevel(h->opts, ORT_ENABLE_ALL);
    /* ORT's CPU memory arena never releases activation buffers: it grows to the
     * high-water mark of every tensor shape ever run and keeps those pages as
     * anonymous dirty RSS for the life of the session. Measured on this host,
     * resident memory after inference versus arena off:
     *
     *   laya (max_len 1024, batch 4)      2168 MB -> 670 MB
     *   embeddinggemma seq 512, batch 4    789 MB -> 195 MB
     *   embeddinggemma seq 1024, batch 4  1850 MB -> 215 MB
     *   embeddinggemma seq 2048, batch 4  >5 GB  -> ~200 MB
     *
     * Latency is unchanged within noise in every configuration tested, so the
     * arena buys nothing and costs hundreds of megabytes to gigabytes of RSS. */
    ort->DisableCpuMemArena(h->opts);

#ifdef _WIN32
    wchar_t w_model_path[1024];
    MultiByteToWideChar(CP_UTF8, 0, model_path, -1, w_model_path, 1024);
    status = ort->CreateSession(h->env, w_model_path, h->opts, &h->session);
#else
    status = ort->CreateSession(h->env, model_path, h->opts, &h->session);
#endif
    if (status) {
        set_error(err_buf, err_buf_len, ort->GetErrorMessage(status));
        ort->ReleaseStatus(status);
        onnx_handle_close(h);
        return NULL;
    }

    status = ort->CreateCpuMemoryInfo(OrtArenaAllocator, OrtMemTypeDefault, &h->mem_info);
    if (status) {
        set_error(err_buf, err_buf_len, ort->GetErrorMessage(status));
        ort->ReleaseStatus(status);
        onnx_handle_close(h);
        return NULL;
    }

    return h;
}

/* Releases the ONNX Runtime resources a handle owns. Deliberately does NOT
 * free `h`: callers pass either an owning heap pointer (error paths in
 * onnx_handle_open) or the address of a handle embedded as the first member
 * of a session struct. `OnnxHandle` is the first field of every session, so
 * &session->handle == session — freeing through it here would make the
 * caller's own free(session) a double free. */
static void onnx_handle_release(OnnxHandle* h) {
    if (!h) return;
    if (h->ort) {
        if (h->mem_info) h->ort->ReleaseMemoryInfo(h->mem_info);
        if (h->session) h->ort->ReleaseSession(h->session);
        if (h->opts) h->ort->ReleaseSessionOptions(h->opts);
        if (h->env) h->ort->ReleaseEnv(h->env);
    }
    if (h->dl_handle && h->dl_handle != g_ort_dl_handle) DL_CLOSE(h->dl_handle);
    h->mem_info = NULL;
    h->session = NULL;
    h->opts = NULL;
    h->env = NULL;
    h->dl_handle = NULL;
}

/* Frees an owning heap handle. Only for handles allocated by onnx_handle_open
 * on its success path; session structs use onnx_handle_release + free. */
static void onnx_handle_close(OnnxHandle* h) {
    if (!h) return;
    onnx_handle_release(h);
    free(h);
}

/* Wraps a caller-owned buffer as an OrtValue. The caller keeps ownership of
 * the memory; only the OrtValue wrapper is released afterwards. */
static OrtStatus* wrap_tensor(
    const OrtApi* ort,
    OrtMemoryInfo* mem_info,
    const void* data,
    size_t byte_len,
    const int64_t* dims,
    size_t num_dims,
    ONNXTensorElementDataType type,
    OrtValue** out
) {
    return ort->CreateTensorWithDataAsOrtValue(
        mem_info, (void*)data, byte_len, dims, num_dims, type, out);
}

typedef struct TensorInput {
    const void* data;
    size_t byte_len;
    const int64_t* dims;
    size_t num_dims;
    ONNXTensorElementDataType type;
} TensorInput;

static int validate_handle(const OnnxHandle* h, char* err_buf, size_t err_buf_len) {
    if (!h || !h->ort || !h->session || !h->mem_info) {
        set_error(err_buf, err_buf_len, "invalid session");
        return -1;
    }
    return 0;
}

static int run_onnx_tensors(
    const OnnxHandle* h,
    const TensorInput* inputs,
    const char* const* input_names,
    size_t num_inputs,
    const char* output_name,
    OrtValue** out_val,
    int run_err_code,
    char* err_buf,
    size_t err_buf_len
) {
    const OrtApi* ort = h->ort;
    OrtValue* in_vals[8] = {NULL};
    if (num_inputs > 8) {
        set_error(err_buf, err_buf_len, "too many ONNX inputs");
        return -1;
    }
    for (size_t i = 0; i < num_inputs; ++i) {
        OrtStatus* status = wrap_tensor(ort, h->mem_info, inputs[i].data,
                                        inputs[i].byte_len, inputs[i].dims,
                                        inputs[i].num_dims, inputs[i].type, &in_vals[i]);
        if (status) {
            set_error(err_buf, err_buf_len, ort->GetErrorMessage(status));
            ort->ReleaseStatus(status);
            for (size_t j = 0; j < i; ++j) ort->ReleaseValue(in_vals[j]);
            return -((int)i + 2);
        }
    }
    const char* output_names[1] = {output_name};
    OrtValue* out_vals[1] = {NULL};
    OrtStatus* status = ort->Run(
        h->session, NULL, input_names, (const OrtValue* const*)in_vals,
        num_inputs, output_names, 1, out_vals);
    for (size_t i = 0; i < num_inputs; ++i) ort->ReleaseValue(in_vals[i]);
    if (status) {
        set_error(err_buf, err_buf_len, ort->GetErrorMessage(status));
        ort->ReleaseStatus(status);
        return run_err_code;
    }
    *out_val = out_vals[0];
    return 0;
}

/* Validates a 2-D float output against the expected row count and width,
 * then copies it out. Guards against a replaced model declaring a smaller
 * tensor, which would otherwise make the memcpy read past the buffer. */
static int copy_f32_output(
    const OrtApi* ort,
    OrtValue* value,
    int64_t expected_rows,
    int64_t expected_width,
    int dynamic_rows,
    const char* what,
    float* out,
    int64_t* out_rows,
    char* err_buf,
    size_t err_buf_len
) {
    OrtTensorTypeAndShapeInfo* shape_info = NULL;
    ONNXTensorElementDataType element_type = ONNX_TENSOR_ELEMENT_DATA_TYPE_UNDEFINED;
    size_t element_count = 0;
    size_t rank = 0;
    int64_t dimensions[2] = {0, 0};
    OrtStatus* status = ort->GetTensorTypeAndShape(value, &shape_info);
    if (!status) status = ort->GetTensorElementType(shape_info, &element_type);
    if (!status) status = ort->GetTensorShapeElementCount(shape_info, &element_count);
    if (!status) status = ort->GetDimensionsCount(shape_info, &rank);
    if (!status && rank == 2) status = ort->GetDimensions(shape_info, dimensions, 2);
    if (shape_info) ort->ReleaseTensorTypeAndShapeInfo(shape_info);
    if (status) {
        set_error(err_buf, err_buf_len, ort->GetErrorMessage(status));
        ort->ReleaseStatus(status);
        return -9;
    }
    if (element_type != ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT || rank != 2 ||
        dimensions[0] < 0 || dimensions[1] != expected_width ||
        element_count != (size_t)dimensions[0] * (size_t)expected_width ||
        (!dynamic_rows && dimensions[0] != expected_rows) ||
        (dynamic_rows && dimensions[0] > expected_rows)) {
        char msg[224];
        snprintf(msg, sizeof(msg),
                 "%s tensor mismatch: type=%d rank=%zu shape=[%lld,%lld], expected [%s<=%lld,%lld] FLOAT",
                 what, (int)element_type, rank,
                 (long long)dimensions[0], (long long)dimensions[1],
                 dynamic_rows ? "0.." : "", (long long)expected_rows, (long long)expected_width);
        set_error(err_buf, err_buf_len, msg);
        return -10;
    }
    if (dynamic_rows && out_rows) *out_rows = dimensions[0];

    void* data = NULL;
    status = ort->GetTensorMutableData(value, &data);
    if (status) {
        set_error(err_buf, err_buf_len, ort->GetErrorMessage(status));
        ort->ReleaseStatus(status);
        return -11;
    }
    memcpy(out, data, element_count * sizeof(float));
    return 0;
}

/* ---------------- */
/* Laya             */
/* ---------------- */

struct LayaSession {
    OnnxHandle handle;
};

LayaSession* laya_session_create(
    const char* onnx_lib_path,
    const char* model_path,
    int num_threads,
    char* err_buf,
    size_t err_buf_len
) {
    OnnxHandle* h = onnx_handle_open(onnx_lib_path, model_path, num_threads,
                                     "laya_engine", err_buf, err_buf_len);
    if (!h) return NULL;
    LayaSession* s = (LayaSession*)calloc(1, sizeof(LayaSession));
    if (!s) {
        set_error(err_buf, err_buf_len, "out of memory allocating LayaSession");
        onnx_handle_close(h);
        return NULL;
    }
    s->handle = *h;
    free(h);
    return s;
}

void laya_session_destroy(LayaSession* session) {
    if (!session) return;
    onnx_handle_release(&session->handle);
    free(session);
}

int laya_session_run(
    LayaSession* session,
    int64_t batch_size,
    int64_t seq_len,
    int64_t max_markers,
    const int64_t* input_ids,
    const int64_t* attention_mask,
    const int64_t* marker_pos,
    const uint8_t* marker_mask,
    const int64_t* qtype,
    float* out_logits,
    char* err_buf,
    size_t err_buf_len
) {
    if (validate_handle(session ? &session->handle : NULL, err_buf, err_buf_len)) return -1;
    if (batch_size <= 0 || batch_size > 64 || seq_len <= 0 || seq_len > 8192 ||
        max_markers <= 0 || max_markers > 128 || !input_ids || !attention_mask ||
        !marker_pos || !marker_mask || !qtype || !out_logits) {
        set_error(err_buf, err_buf_len, "invalid or oversized inference buffers");
        return -1;
    }

    int64_t dims_seq[2] = {batch_size, seq_len};
    int64_t dims_markers[2] = {batch_size, max_markers};
    int64_t dims_qtype[1] = {batch_size};
    TensorInput inputs[5] = {
        {input_ids, (size_t)(batch_size * seq_len * sizeof(int64_t)), dims_seq, 2, ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64},
        {attention_mask, (size_t)(batch_size * seq_len * sizeof(int64_t)), dims_seq, 2, ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64},
        {marker_pos, (size_t)(batch_size * max_markers * sizeof(int64_t)), dims_markers, 2, ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64},
        {marker_mask, (size_t)(batch_size * max_markers * sizeof(uint8_t)), dims_markers, 2, ONNX_TENSOR_ELEMENT_DATA_TYPE_BOOL},
        {qtype, (size_t)(batch_size * sizeof(int64_t)), dims_qtype, 1, ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64},
    };
    const char* const input_names[5] = {"input_ids", "attention_mask", "marker_pos", "marker_mask", "qtype"};
    OrtValue* out_val = NULL;
    int rc = run_onnx_tensors(&session->handle, inputs, input_names, 5, "logits",
                              &out_val, -7, err_buf, err_buf_len);
    if (rc != 0) return rc;

    rc = copy_f32_output(session->handle.ort, out_val, batch_size, max_markers, 0, "logits",
                         out_logits, NULL, err_buf, err_buf_len);
    session->handle.ort->ReleaseValue(out_val);
    return rc;
}

/* ---------------- */
/* EmbeddingGemma text backbone */
/* ---------------- */

struct EmbedSession {
    OnnxHandle handle;
    int embedding_dim;
};

/* Read the declared feature width of a named graph output.
 *
 * The text tower exports both `last_hidden_state` (rank 3) and
 * `sentence_embedding` (rank 2), and `sentence_embedding` is NOT output 0 —
 * reading index 0 blindly reports rank 3 and yields no dimension. Resolve the
 * output by name, the same way embed_session_run requests it.
 *
 * Returns 0 when the name is absent or the shape is dynamic; the caller then
 * learns the dimension from the first real run instead of failing.
 */
static int discover_embedding_dim(const OrtApi* ort, OrtSession* session) {
    size_t count = 0;
    if (!ort) return 0;
    OrtStatus* status = ort->SessionGetOutputCount(session, &count);
    if (status) {
        ort->ReleaseStatus(status);
        return 0;
    }
    OrtAllocator* alloc = NULL;
    OrtStatus* alloc_status = ort->GetAllocatorWithDefaultOptions(&alloc);
    if (alloc_status || !alloc) {
        if (alloc_status) ort->ReleaseStatus(alloc_status);
        return 0;
    }

    int dim = 0;
    for (size_t i = 0; i < count && dim == 0; ++i) {
        char* name = NULL;
        status = ort->SessionGetOutputName(session, i, alloc, &name);
        if (status || !name) {
            if (status) ort->ReleaseStatus(status);
            continue;
        }
        int is_target = strcmp(name, "sentence_embedding") == 0;
        alloc->Free(alloc, name);
        if (!is_target) continue;

        OrtTypeInfo* type_info = NULL;
        status = ort->SessionGetOutputTypeInfo(session, i, &type_info);
        if (status || !type_info) {
            if (status) ort->ReleaseStatus(status);
            continue;
        }
        const OrtTensorTypeAndShapeInfo* shape_info = NULL;
        /* CastTypeInfoToTensorInfo returns a borrowed reference — do NOT
           release it (ReleaseTypeInfo below owns the allocation). */
        status = ort->CastTypeInfoToTensorInfo(type_info, &shape_info);
        if (status) {
            ort->ReleaseStatus(status);
        } else if (shape_info) {
            size_t rank = 0;
            status = ort->GetDimensionsCount(shape_info, &rank);
            if (status) {
                ort->ReleaseStatus(status);
            } else if (rank == 2) {
                int64_t dimensions[2] = {0, 0};
                status = ort->GetDimensions(shape_info, dimensions, 2);
                if (status) {
                    ort->ReleaseStatus(status);
                } else if (dimensions[1] > 0) {
                    dim = (int)dimensions[1];
                }
            }
        }
        ort->ReleaseTypeInfo(type_info);
    }
    return dim;
}

EmbedSession* embed_session_create(
    const char* onnx_lib_path,
    const char* model_path,
    int num_threads,
    char* err_buf,
    size_t err_buf_len
) {
    OnnxHandle* h = onnx_handle_open(onnx_lib_path, model_path, num_threads,
                                     "embed_engine", err_buf, err_buf_len);
    if (!h) return NULL;
    EmbedSession* s = (EmbedSession*)calloc(1, sizeof(EmbedSession));
    if (!s) {
        set_error(err_buf, err_buf_len, "out of memory allocating EmbedSession");
        onnx_handle_close(h);
        return NULL;
    }
    s->handle = *h;
    free(h);

    s->embedding_dim = discover_embedding_dim(s->handle.ort, s->handle.session);

    return s;
}

void embed_session_destroy(EmbedSession* session) {
    if (!session) return;
    onnx_handle_release(&session->handle);
    free(session);
}

int embed_session_embedding_dim(EmbedSession* session) {
    if (!session) return 0;
    return session->embedding_dim;
}

/* Optional inputs must be present even when empty: the graph declares them as
 * fixed names, so a zero-row [0, 512] tensor is passed instead of omitting
 * them. A non-NULL pointer keeps CreateTensorWithDataAsOrtValue happy. */
static const float empty_features[1] = {0.0f};

int embed_session_run(
    EmbedSession* session,
    int64_t batch_size,
    int64_t seq_len,
    const int64_t* input_ids,
    const int64_t* attention_mask,
    const float* image_features,
    int64_t image_feature_rows,
    const float* video_features,
    int64_t video_feature_rows,
    const float* audio_features,
    int64_t audio_feature_rows,
    float* out_embeddings,
    char* err_buf,
    size_t err_buf_len
) {
    if (validate_handle(session ? &session->handle : NULL, err_buf, err_buf_len)) return -1;
    if (batch_size <= 0 || batch_size > 64 || seq_len <= 0 || seq_len > 8192 ||
        !input_ids || !attention_mask || !out_embeddings) {
        set_error(err_buf, err_buf_len, "invalid or oversized inference buffers");
        return -1;
    }
    /* The placeholders inside the sequences must be matched by exactly this
     * many feature rows, otherwise the graph silently misaligns modalities. */
    if (image_feature_rows < 0 || image_feature_rows > EMBED_MAX_IMAGE_TOKENS ||
        video_feature_rows < 0 || video_feature_rows > EMBED_MAX_IMAGE_TOKENS ||
        audio_feature_rows < 0 || audio_feature_rows > EMBED_MAX_AUDIO_TOKENS) {
        set_error(err_buf, err_buf_len, "feature row count out of range");
        return -1;
    }
    if ((image_feature_rows > 0 && !image_features) ||
        (video_feature_rows > 0 && !video_features) ||
        (audio_feature_rows > 0 && !audio_features)) {
        set_error(err_buf, err_buf_len, "feature rows declared without a buffer");
        return -1;
    }

    int64_t dims_seq[2] = {batch_size, seq_len};
    int64_t dims_image[2] = {image_feature_rows, EMBED_FEATURE_DIM};
    int64_t dims_video[2] = {video_feature_rows, EMBED_FEATURE_DIM};
    int64_t dims_audio[2] = {audio_feature_rows, EMBED_FEATURE_DIM};
    TensorInput inputs[5] = {
        {input_ids, (size_t)(batch_size * seq_len * sizeof(int64_t)), dims_seq, 2, ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64},
        {attention_mask, (size_t)(batch_size * seq_len * sizeof(int64_t)), dims_seq, 2, ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64},
        {image_feature_rows > 0 ? (const void*)image_features : (const void*)empty_features,
         (size_t)image_feature_rows * EMBED_FEATURE_DIM * sizeof(float), dims_image, 2, ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT},
        {video_feature_rows > 0 ? (const void*)video_features : (const void*)empty_features,
         (size_t)video_feature_rows * EMBED_FEATURE_DIM * sizeof(float), dims_video, 2, ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT},
        {audio_feature_rows > 0 ? (const void*)audio_features : (const void*)empty_features,
         (size_t)audio_feature_rows * EMBED_FEATURE_DIM * sizeof(float), dims_audio, 2, ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT},
    };
    const char* const input_names[5] = {"input_ids", "attention_mask", "image_features",
                                  "video_features", "audio_features"};
    OrtValue* out_val = NULL;
    int rc = run_onnx_tensors(&session->handle, inputs, input_names, 5, "sentence_embedding",
                              &out_val, -3, err_buf, err_buf_len);
    if (rc != 0) return rc;

    rc = copy_f32_output(session->handle.ort, out_val, batch_size, EMBED_EMBEDDING_DIM, 0,
                         "embedding", out_embeddings, NULL, err_buf, err_buf_len);
    session->handle.ort->ReleaseValue(out_val);
    if (rc == 0 && session->embedding_dim == 0) {
        session->embedding_dim = EMBED_EMBEDDING_DIM;
    }
    return rc;
}

/* ---------------- */
/* EmbeddingGemma vision tower */
/* ---------------- */

struct VisionSession {
    OnnxHandle handle;
};

VisionSession* vision_session_create(
    const char* onnx_lib_path,
    const char* model_path,
    int num_threads,
    char* err_buf,
    size_t err_buf_len
) {
    OnnxHandle* h = onnx_handle_open(onnx_lib_path, model_path, num_threads,
                                     "embed_vision", err_buf, err_buf_len);
    if (!h) return NULL;
    VisionSession* s = (VisionSession*)calloc(1, sizeof(VisionSession));
    if (!s) {
        set_error(err_buf, err_buf_len, "out of memory allocating VisionSession");
        onnx_handle_close(h);
        return NULL;
    }
    s->handle = *h;
    free(h);
    return s;
}

void vision_session_destroy(VisionSession* session) {
    if (!session) return;
    onnx_handle_release(&session->handle);
    free(session);
}

int vision_session_run(
    VisionSession* session,
    int64_t batch_size,
    int64_t num_patches,
    const float* pixel_values,
    const int64_t* position_ids,
    float* out_features,
    int64_t max_out_rows,
    int64_t* out_rows,
    char* err_buf,
    size_t err_buf_len
) {
    if (validate_handle(session ? &session->handle : NULL, err_buf, err_buf_len)) return -1;
    /* Every image in the batch is padded to the same patch budget so the
     * tensor stays rectangular; the position ids carry -1 on padding. */
    if (batch_size <= 0 || batch_size > 64 || num_patches != EMBED_IMAGE_PATCHES ||
        max_out_rows <= 0 || max_out_rows > EMBED_MAX_IMAGE_TOKENS ||
        !pixel_values || !position_ids || !out_features || !out_rows) {
        set_error(err_buf, err_buf_len, "invalid or oversized vision buffers");
        return -1;
    }

    int64_t dims_pixels[3] = {batch_size, num_patches, EMBED_IMAGE_PATCH_PIXELS};
    int64_t dims_positions[3] = {batch_size, num_patches, 2};
    TensorInput inputs[2] = {
        {pixel_values, (size_t)(batch_size * num_patches * EMBED_IMAGE_PATCH_PIXELS * sizeof(float)), dims_pixels, 3, ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT},
        {position_ids, (size_t)(batch_size * num_patches * 2 * sizeof(int64_t)), dims_positions, 3, ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64},
    };
    const char* const input_names[2] = {"pixel_values", "pixel_position_ids"};
    OrtValue* out_val = NULL;
    int rc = run_onnx_tensors(&session->handle, inputs, input_names, 2, "image_features",
                              &out_val, -3, err_buf, err_buf_len);
    if (rc != 0) return rc;

    /* Row count is dynamic: pooling collapses the patch grid, so it depends on
     * the resized image shape. Enforce max_out_rows BEFORE memcpy to prevent
     * heap overflow of the caller-allocated out_features buffer. */
    rc = copy_f32_output(session->handle.ort, out_val, max_out_rows, EMBED_FEATURE_DIM, 1,
                         "image_features", out_features, out_rows, err_buf, err_buf_len);
    session->handle.ort->ReleaseValue(out_val);
    return rc;
}

/* ---------------- */
/* EmbeddingGemma audio tower */
/* ---------------- */

struct AudioSession {
    OnnxHandle handle;
};

AudioSession* audio_session_create(
    const char* onnx_lib_path,
    const char* model_path,
    int num_threads,
    char* err_buf,
    size_t err_buf_len
) {
    OnnxHandle* h = onnx_handle_open(onnx_lib_path, model_path, num_threads,
                                     "embed_audio", err_buf, err_buf_len);
    if (!h) return NULL;
    AudioSession* s = (AudioSession*)calloc(1, sizeof(AudioSession));
    if (!s) {
        set_error(err_buf, err_buf_len, "out of memory allocating AudioSession");
        onnx_handle_close(h);
        return NULL;
    }
    s->handle = *h;
    free(h);
    return s;
}

void audio_session_destroy(AudioSession* session) {
    if (!session) return;
    onnx_handle_release(&session->handle);
    free(session);
}

int audio_session_run(
    AudioSession* session,
    int64_t batch_size,
    int64_t seq_len,
    const float* input_features,
    const uint8_t* input_features_mask,
    float* out_features,
    int64_t max_out_rows,
    int64_t* out_rows,
    char* err_buf,
    size_t err_buf_len
) {
    if (validate_handle(session ? &session->handle : NULL, err_buf, err_buf_len)) return -1;
    /* 480k samples at 16 kHz with a 160-sample hop caps the frame count. */
    if (batch_size <= 0 || batch_size > 64 || seq_len <= 0 || seq_len > 4096 ||
        max_out_rows <= 0 || max_out_rows > EMBED_MAX_AUDIO_TOKENS ||
        !input_features || !input_features_mask || !out_features || !out_rows) {
        set_error(err_buf, err_buf_len, "invalid or oversized audio buffers");
        return -1;
    }

    int64_t dims_features[3] = {batch_size, seq_len, EMBED_AUDIO_FEATURE_SIZE};
    int64_t dims_mask[2] = {batch_size, seq_len};
    TensorInput inputs[2] = {
        {input_features, (size_t)(batch_size * seq_len * EMBED_AUDIO_FEATURE_SIZE * sizeof(float)), dims_features, 3, ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT},
        {input_features_mask, (size_t)(batch_size * seq_len * sizeof(uint8_t)), dims_mask, 2, ONNX_TENSOR_ELEMENT_DATA_TYPE_BOOL},
    };
    const char* const input_names[2] = {"input_features", "input_features_mask"};
    OrtValue* out_val = NULL;
    int rc = run_onnx_tensors(&session->handle, inputs, input_names, 2, "audio_features",
                              &out_val, -3, err_buf, err_buf_len);
    if (rc != 0) return rc;

    /* Row count is dynamic: the subsampling stack reduces the frame count by
     * the audio duration. Enforce max_out_rows BEFORE memcpy to prevent
     * heap overflow of the caller-allocated out_features buffer. */
    rc = copy_f32_output(session->handle.ort, out_val, max_out_rows, EMBED_FEATURE_DIM, 1,
                         "audio_features", out_features, out_rows, err_buf, err_buf_len);
    session->handle.ort->ReleaseValue(out_val);
    return rc;
}
