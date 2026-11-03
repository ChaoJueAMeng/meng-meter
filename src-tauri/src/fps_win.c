/* PresentMon 同款采集：DXGI/D3D9 Present_Start + DxgKrnl Flip_Start。
   数的是运行时提交的帧（HWiNFO Framerate Presented），不是 DWM 脏区。
   Vulkan / 部分 DX12 没有 DXGI event 42，改走内核 Flip。已有 DXGI/D3D9 的进程
   忽略 Flip，避免双计。 */

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <evntrace.h>
#include <evntcons.h>
#include <tlhelp32.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>

#ifndef PROCESS_TRACE_MODE_RAW_TIMESTAMP
#define PROCESS_TRACE_MODE_RAW_TIMESTAMP 0x00001000
#endif
#ifndef EVENT_FILTER_TYPE_EVENT_ID
#define EVENT_FILTER_TYPE_EVENT_ID 0x80000200
#endif
#ifndef ENABLE_TRACE_PARAMETERS_VERSION_2
#define ENABLE_TRACE_PARAMETERS_VERSION_2 2
#endif
#ifndef EVENT_TRACE_CONTROL_FLUSH
#define EVENT_TRACE_CONTROL_FLUSH 3
#endif

#define SESSION_NAME L"MengMeterFps"
#define DXGI_PRESENT_START 0x002a
#define DXGI_MPO_PRESENT_START 0x0037
#define D3D9_PRESENT_START 0x0001
#define DXGI_PRESENT_TEST 0x1
#define DXGKRNL_TASK_FLIP 14
#define DXGKRNL_OPCODE_START 1
#define DXGKRNL_KEYWORD_PRESENT 0x0000040000000000ULL
#define UM_TTL_QPC_SECS 2
#define NAME_CACHE 256

static const GUID DXGI_GUID = {
    0xCA11C036, 0x0102, 0x4A2D, {0xA6, 0xAD, 0xF0, 0x3C, 0xFE, 0xD5, 0xD3, 0xC9}};
static const GUID D3D9_GUID = {
    0x783ACA0A, 0x790E, 0x4D7F, {0x84, 0x51, 0xAA, 0x85, 0x05, 0x11, 0xC6, 0xB9}};
static const GUID DXGKRNL_GUID = {
    0x802EC45A, 0x1E99, 0x4B83, {0x99, 0x20, 0x87, 0xC9, 0x82, 0x77, 0xBA, 0x9D}};


static TRACEHANDLE g_session;
static volatile LONG g_stopping;
static void (*g_ready)(void *);
static void (*g_present)(uint32_t, uint64_t, int64_t, void *);
static void *g_user;
static int64_t g_freq;

struct UmSlot {
    uint32_t pid;
    int64_t qpc;
};

struct NameSlot {
    uint32_t pid;
    int ignored;
};

static struct UmSlot g_um[128];
static struct NameSlot g_names[NAME_CACHE];

int fps_is_self_tree(uint32_t pid);

static int guid_eq(const GUID *a, const GUID *b) {
    return memcmp(a, b, sizeof(GUID)) == 0;
}

static void enable_debug_privilege(void) {
    HANDLE tok = NULL;
    TOKEN_PRIVILEGES tp;
    LUID luid;

    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &tok)) {
        return;
    }
    if (!LookupPrivilegeValueW(NULL, L"SeDebugPrivilege", &luid)) {
        CloseHandle(tok);
        return;
    }
    tp.PrivilegeCount = 1;
    tp.Privileges[0].Luid = luid;
    tp.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
    AdjustTokenPrivileges(tok, FALSE, &tp, sizeof(tp), NULL, NULL);
    CloseHandle(tok);
}

static void mark_usermode(uint32_t pid, int64_t qpc) {
    struct UmSlot *slot = &g_um[pid % (sizeof(g_um) / sizeof(g_um[0]))];
    slot->pid = pid;
    slot->qpc = qpc;
}

static int recently_usermode(uint32_t pid, int64_t qpc) {
    struct UmSlot *slot = &g_um[pid % (sizeof(g_um) / sizeof(g_um[0]))];
    if (slot->pid != pid || g_freq <= 0) {
        return 0;
    }
    return qpc - slot->qpc < UM_TTL_QPC_SECS * g_freq;
}

static int skip_pid(uint32_t pid) {
    static const wchar_t *kSkip[] = {
        L"dwm.exe",
        L"csrss.exe",
        L"winlogon.exe",
        L"wininit.exe",
        L"smss.exe",
        L"services.exe",
        L"lsass.exe",
        L"fontdrvhost.exe",
        NULL,
    };
    WCHAR path[MAX_PATH];
    DWORD n = MAX_PATH;
    HANDLE proc;
    const WCHAR *base;
    int i;
    int ignored = 0;
    struct NameSlot *slot = &g_names[pid % NAME_CACHE];

    if (pid == 0 || pid == 0xFFFFFFFFu) {
        return 1;
    }
    if (slot->pid == pid) {
        return slot->ignored;
    }
    if (fps_is_self_tree(pid)) {
        ignored = 1;
    } else {
        proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
        if (proc) {
            if (QueryFullProcessImageNameW(proc, 0, path, &n)) {
                base = wcsrchr(path, L'\\');
                base = base ? base + 1 : path;
                for (i = 0; kSkip[i]; i++) {
                    if (_wcsicmp(base, kSkip[i]) == 0) {
                        ignored = 1;
                        break;
                    }
                }
            }
            CloseHandle(proc);
        }
    }
    slot->pid = pid;
    slot->ignored = ignored;
    return ignored;
}

static void emit_present(uint32_t pid, uint64_t swap, int64_t qpc) {
    if (!g_present || skip_pid(pid) || qpc <= 0) {
        return;
    }
    g_present(pid, swap, qpc, g_user);
}

static void on_dxgi_start(PEVENT_RECORD rec) {
    const BYTE *data = (const BYTE *)rec->UserData;
    USHORT len = rec->UserDataLength;
    uint32_t flags = 0;
    uint64_t swap = 0;
    int64_t qpc = rec->EventHeader.TimeStamp.QuadPart;
    uint32_t pid = rec->EventHeader.ProcessId;

    if (len >= 12) {
        swap = *(const uint64_t *)data;
        flags = *(const uint32_t *)(data + 8);
    } else if (len >= 8) {
        swap = *(const uint32_t *)data;
        flags = *(const uint32_t *)(data + 4);
    }
    if (flags & DXGI_PRESENT_TEST) {
        return;
    }
    mark_usermode(pid, qpc);
    emit_present(pid, swap, qpc);
}

static void WINAPI on_event(PEVENT_RECORD rec) {
    const GUID *prov;
    USHORT id;
    uint32_t pid;
    int64_t qpc;

    if (!rec) {
        return;
    }
    prov = &rec->EventHeader.ProviderId;
    id = rec->EventHeader.EventDescriptor.Id;
    pid = rec->EventHeader.ProcessId;
    qpc = rec->EventHeader.TimeStamp.QuadPart;

    if (guid_eq(prov, &DXGI_GUID) && (id == DXGI_PRESENT_START || id == DXGI_MPO_PRESENT_START)) {
        on_dxgi_start(rec);
        return;
    }
    if (guid_eq(prov, &D3D9_GUID) && id == D3D9_PRESENT_START) {
        const BYTE *data = (const BYTE *)rec->UserData;
        USHORT len = rec->UserDataLength;
        uint64_t swap = 0;
        if (len >= 8) {
            swap = *(const uint64_t *)data;
        } else if (len >= 4) {
            swap = *(const uint32_t *)data;
        }
        mark_usermode(pid, qpc);
        emit_present(pid, swap, qpc);
        return;
    }
    if (guid_eq(prov, &DXGKRNL_GUID) && rec->EventHeader.EventDescriptor.Task == DXGKRNL_TASK_FLIP &&
        rec->EventHeader.EventDescriptor.Opcode == DXGKRNL_OPCODE_START) {
        if (recently_usermode(pid, qpc)) {
            return;
        }
        emit_present(pid, 0, qpc);
    }
}

static ULONG enable_with_ids(TRACEHANDLE session, const GUID *guid, ULONGLONG keyword,
                             const USHORT *ids, ULONG nid) {
    ENABLE_TRACE_PARAMETERS params;
    EVENT_FILTER_DESCRIPTOR desc;
    EVENT_FILTER_EVENT_ID *filter;
    ULONG status;
    ULONG bytes;
    ULONG i;

    bytes = (ULONG)(sizeof(EVENT_FILTER_EVENT_ID) + (nid ? (nid - 1) * sizeof(USHORT) : 0));
    filter = (EVENT_FILTER_EVENT_ID *)calloc(1, bytes);
    if (!filter) {
        return ERROR_NOT_ENOUGH_MEMORY;
    }
    filter->FilterIn = TRUE;
    filter->Count = (USHORT)nid;
    for (i = 0; i < nid; i++) {
        filter->Events[i] = ids[i];
    }
    ZeroMemory(&desc, sizeof(desc));
    desc.Ptr = (ULONGLONG)(ULONG_PTR)filter;
    desc.Size = bytes;
    desc.Type = EVENT_FILTER_TYPE_EVENT_ID;
    ZeroMemory(&params, sizeof(params));
    params.Version = ENABLE_TRACE_PARAMETERS_VERSION_2;
    params.EnableFilterDesc = &desc;
    params.FilterDescCount = 1;
    status = EnableTraceEx2(session, guid, EVENT_CONTROL_CODE_ENABLE_PROVIDER, TRACE_LEVEL_INFORMATION,
                            keyword, 0, 0, &params);
    free(filter);
    return status;
}

static void fill_props(EVENT_TRACE_PROPERTIES *props, ULONG buf_size) {
    ZeroMemory(props, buf_size);
    props->Wnode.BufferSize = buf_size;
    props->Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    props->Wnode.ClientContext = 1;
    props->LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
    props->BufferSize = 64;
    props->MinimumBuffers = 8;
    props->MaximumBuffers = 48;
    props->FlushTimer = 1;
    props->LoggerNameOffset = sizeof(EVENT_TRACE_PROPERTIES);
    wcscpy_s((wchar_t *)((BYTE *)props + props->LoggerNameOffset),
             (buf_size - props->LoggerNameOffset) / sizeof(wchar_t), SESSION_NAME);
}

int fps_is_self_tree(uint32_t pid) {
    DWORD us = GetCurrentProcessId();
    DWORD pids[512];
    DWORD parents[512];
    PROCESSENTRY32W pe;
    HANDLE snap;
    DWORD cur;
    int n = 0;
    int i;
    int step;

    if (pid == 0) {
        return 0;
    }
    if (pid == us) {
        return 1;
    }

    snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snap == INVALID_HANDLE_VALUE) {
        return 0;
    }
    pe.dwSize = sizeof(pe);
    if (Process32FirstW(snap, &pe)) {
        do {
            if (n < 512) {
                pids[n] = pe.th32ProcessID;
                parents[n] = pe.th32ParentProcessID;
                n++;
            }
        } while (Process32NextW(snap, &pe));
    }
    CloseHandle(snap);

    cur = pid;
    for (step = 0; step < 10; step++) {
        DWORD parent = 0;
        int found = 0;
        for (i = 0; i < n; i++) {
            if (pids[i] == cur) {
                parent = parents[i];
                found = 1;
                break;
            }
        }
        if (!found || parent == 0 || parent == cur) {
            return 0;
        }
        if (parent == us) {
            return 1;
        }
        cur = parent;
    }
    return 0;
}

void fps_stop(void) {
    ULONG buf_size = sizeof(EVENT_TRACE_PROPERTIES) + 512;
    EVENT_TRACE_PROPERTIES *props;
    TRACEHANDLE session;

    InterlockedExchange(&g_stopping, 1);
    session = g_session;
    if (!session) {
        return;
    }
    props = (EVENT_TRACE_PROPERTIES *)calloc(1, buf_size);
    if (!props) {
        return;
    }
    props->Wnode.BufferSize = buf_size;
    props->LoggerNameOffset = sizeof(EVENT_TRACE_PROPERTIES);
    ControlTraceW(session, SESSION_NAME, props, EVENT_TRACE_CONTROL_STOP);
    g_session = 0;
    free(props);
}

void fps_flush(void) {
    ULONG buf_size = sizeof(EVENT_TRACE_PROPERTIES) + 512;
    EVENT_TRACE_PROPERTIES *props;
    TRACEHANDLE session = g_session;

    if (!session || g_stopping) {
        return;
    }
    props = (EVENT_TRACE_PROPERTIES *)calloc(1, buf_size);
    if (!props) {
        return;
    }
    props->Wnode.BufferSize = buf_size;
    props->LoggerNameOffset = sizeof(EVENT_TRACE_PROPERTIES);
    ControlTraceW(session, SESSION_NAME, props, EVENT_TRACE_CONTROL_FLUSH);
    free(props);
}

int fps_run(void (*on_ready)(void *), void (*on_present)(uint32_t, uint64_t, int64_t, void *),
            void *user) {
    ULONG name_bytes = (ULONG)((wcslen(SESSION_NAME) + 1) * sizeof(wchar_t));
    ULONG buf_size = sizeof(EVENT_TRACE_PROPERTIES) + name_bytes;
    EVENT_TRACE_PROPERTIES *props;
    TRACEHANDLE session = 0;
    TRACEHANDLE trace;
    EVENT_TRACE_LOGFILEW log;
    ULONG status;
    int rc = 1;
    LARGE_INTEGER freq;
    static const USHORT kDxgiIds[] = {DXGI_PRESENT_START, DXGI_MPO_PRESENT_START};
    static const USHORT kD3d9Ids[] = {D3D9_PRESENT_START};

    g_ready = on_ready;
    g_present = on_present;
    g_user = user;
    InterlockedExchange(&g_stopping, 0);
    QueryPerformanceFrequency(&freq);
    g_freq = freq.QuadPart;

    enable_debug_privilege();

    props = (EVENT_TRACE_PROPERTIES *)calloc(1, buf_size);
    if (!props) {
        return 1;
    }
    fill_props(props, buf_size);
    ControlTraceW(0, SESSION_NAME, props, EVENT_TRACE_CONTROL_STOP);
    fill_props(props, buf_size);

    if (g_stopping) {
        free(props);
        return 1;
    }
    status = StartTraceW(&session, SESSION_NAME, props);
    if (status != ERROR_SUCCESS) {
        free(props);
        return 1;
    }
    g_session = session;
    if (g_stopping) {
        fps_stop();
        free(props);
        return 1;
    }

    status = enable_with_ids(session, &DXGI_GUID, 0, kDxgiIds, 2);
    if (status != ERROR_SUCCESS) {
        EnableTraceEx2(session, &DXGI_GUID, EVENT_CONTROL_CODE_ENABLE_PROVIDER, TRACE_LEVEL_INFORMATION,
                       0, 0, 0, NULL);
    }
    status = enable_with_ids(session, &D3D9_GUID, 0, kD3d9Ids, 1);
    if (status != ERROR_SUCCESS) {
        EnableTraceEx2(session, &D3D9_GUID, EVENT_CONTROL_CODE_ENABLE_PROVIDER, TRACE_LEVEL_INFORMATION,
                       0, 0, 0, NULL);
    }
    EnableTraceEx2(session, &DXGKRNL_GUID, EVENT_CONTROL_CODE_ENABLE_PROVIDER, TRACE_LEVEL_INFORMATION,
                   DXGKRNL_KEYWORD_PRESENT, 0, 0, NULL);

    if (g_ready) {
        g_ready(user);
    }

    ZeroMemory(&log, sizeof(log));
    log.LoggerName = (LPWSTR)SESSION_NAME;
    log.ProcessTraceMode =
        PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
    log.EventRecordCallback = on_event;
    trace = OpenTraceW(&log);
    if (trace == INVALID_PROCESSTRACE_HANDLE) {
        fps_stop();
        free(props);
        return 1;
    }
    if (!g_stopping) {
        ProcessTrace(&trace, 1, NULL, NULL);
        rc = 0;
    }
    CloseTrace(trace);
    fps_stop();
    free(props);
    return rc;
}
