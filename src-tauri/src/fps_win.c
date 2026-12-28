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
#define NAME_VERIFY_QPC_SECS 1
#define NAME_TTL_QPC_SECS 15
#define UM_CACHE 128
#define NAME_CACHE 256
#define FPS_RC_OK 0
#define FPS_RC_ERR 1
#define FPS_RC_ACCESS_DENIED 2

static const GUID DXGI_GUID = {
    0xCA11C036, 0x0102, 0x4A2D, {0xA6, 0xAD, 0xF0, 0x3C, 0xFE, 0xD5, 0xD3, 0xC9}};
static const GUID D3D9_GUID = {
    0x783ACA0A, 0x790E, 0x4D7F, {0x84, 0x51, 0xAA, 0x85, 0x05, 0x11, 0xC6, 0xB9}};
static const GUID DXGKRNL_GUID = {
    0x802EC45A, 0x1E99, 0x4B83, {0x99, 0x20, 0x87, 0xC9, 0x82, 0x77, 0xBA, 0x9D}};

static volatile LONG64 g_session;
static volatile LONG g_stopping;
static volatile LONG g_name_gen = 1;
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
    LONG gen;
    uint64_t created_ft;
    int64_t verified_qpc;
};

typedef struct {
    LONG ExitStatus;
    void *PebBaseAddress;
    ULONG_PTR AffinityMask;
    LONG BasePriority;
    ULONG_PTR UniqueProcessId;
    ULONG_PTR InheritedFromUniqueProcessId;
} PBI_MIN;

typedef LONG(NTAPI *NtQueryInfoProcFn)(HANDLE, ULONG, PVOID, ULONG, PULONG);

static struct UmSlot g_um[UM_CACHE];
static struct NameSlot g_names[NAME_CACHE];

int fps_is_self_tree(uint32_t pid);

static inline uint32_t pid_hash(uint32_t pid) {
    /* Windows PIDs are always multiples of 4; shift right before hashing so all buckets are used. */
    return (pid >> 2) * 2654435761u;
}

static int guid_eq(const GUID *a, const GUID *b) {
    return memcmp(a, b, sizeof(GUID)) == 0;
}

static NtQueryInfoProcFn get_nt_query_info(void) {
    static NtQueryInfoProcFn fn = NULL;
    static volatile LONG init = 0;
    if (InterlockedCompareExchange(&init, 1, 0) == 0) {
        HMODULE ntdll = GetModuleHandleW(L"ntdll.dll");
        if (ntdll) {
            fn = (NtQueryInfoProcFn)GetProcAddress(ntdll, "NtQueryInformationProcess");
        }
        InterlockedExchange(&init, 2);
    } else {
        while (InterlockedCompareExchange(&init, 2, 2) != 2) {
            YieldProcessor();
        }
    }
    return fn;
}

static uint64_t proc_creation_time(HANDLE proc) {
    FILETIME created, exit_t, kernel_t, user_t;
    if (!GetProcessTimes(proc, &created, &exit_t, &kernel_t, &user_t)) {
        return 0;
    }
    return ((uint64_t)created.dwHighDateTime << 32) | (uint64_t)created.dwLowDateTime;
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

void fps_invalidate_pid_cache(void) {
    InterlockedIncrement(&g_name_gen);
}

static void mark_usermode(uint32_t pid, int64_t qpc) {
    struct UmSlot *slot = &g_um[pid_hash(pid) & (UM_CACHE - 1)];
    slot->pid = pid;
    slot->qpc = qpc;
}

static int recently_usermode(uint32_t pid, int64_t qpc) {
    struct UmSlot *slot = &g_um[pid_hash(pid) & (UM_CACHE - 1)];
    if (slot->pid != pid || g_freq <= 0) {
        return 0;
    }
    return qpc - slot->qpc < UM_TTL_QPC_SECS * g_freq;
}

static int skip_pid(uint32_t pid, int64_t qpc) {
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
    uint64_t created_ft = 0;
    LONG gen = InterlockedCompareExchange(&g_name_gen, 0, 0);
    struct NameSlot *slot = &g_names[pid_hash(pid) & (NAME_CACHE - 1)];

    if (pid == 0 || pid == 0xFFFFFFFFu) {
        return 1;
    }
    if (slot->pid == pid && slot->gen == gen && g_freq > 0) {
        int64_t age = qpc - slot->verified_qpc;
        if (age >= 0 && age < NAME_VERIFY_QPC_SECS * g_freq) {
            return slot->ignored;
        }
        /* Re-verify creation time once per second to catch PID reuse without re-walking parent chains. */
        if (slot->created_ft != 0 && age >= 0 && age < NAME_TTL_QPC_SECS * g_freq) {
            proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
            if (proc) {
                uint64_t cur_ft = proc_creation_time(proc);
                CloseHandle(proc);
                if (cur_ft != 0 && cur_ft == slot->created_ft) {
                    slot->verified_qpc = qpc;
                    return slot->ignored;
                }
            }
        }
    }

    proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
    if (proc) {
        created_ft = proc_creation_time(proc);
    }

    if (fps_is_self_tree(pid)) {
        ignored = 1;
    } else if (proc) {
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
    }
    if (proc) {
        CloseHandle(proc);
    }

    slot->pid = pid;
    slot->ignored = ignored;
    slot->gen = gen;
    slot->created_ft = created_ft;
    slot->verified_qpc = qpc;
    return ignored;
}

static void emit_present(uint32_t pid, uint64_t swap, int64_t qpc) {
    if (!g_present || qpc <= 0 || skip_pid(pid, qpc)) {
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
        memcpy(&swap, data, sizeof(uint64_t));
        memcpy(&flags, data + 8, sizeof(uint32_t));
    } else if (len >= 8) {
        uint32_t swap32 = 0;
        memcpy(&swap32, data, sizeof(uint32_t));
        memcpy(&flags, data + 4, sizeof(uint32_t));
        swap = swap32;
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
            memcpy(&swap, data, sizeof(uint64_t));
        } else if (len >= 4) {
            uint32_t swap32 = 0;
            memcpy(&swap32, data, sizeof(uint32_t));
            swap = swap32;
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

static int parent_pid_direct(NtQueryInfoProcFn query_fn, DWORD pid, DWORD *out_parent) {
    HANDLE proc;
    PBI_MIN pbi;
    ULONG ret_len = 0;
    LONG status;

    proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
    if (!proc) {
        return 0;
    }
    ZeroMemory(&pbi, sizeof(pbi));
    status = query_fn(proc, 0, &pbi, sizeof(pbi), &ret_len);
    CloseHandle(proc);
    if (status < 0) {
        return 0;
    }
    *out_parent = (DWORD)pbi.InheritedFromUniqueProcessId;
    return 1;
}

static int is_self_tree_snapshot(DWORD us, DWORD pid) {
    DWORD *pids = NULL;
    DWORD *parents = NULL;
    size_t cap = 512;
    size_t n = 0;
    PROCESSENTRY32W pe;
    HANDLE snap;
    DWORD cur;
    size_t i;
    int step;
    int result = 0;

    snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snap == INVALID_HANDLE_VALUE) {
        return 0;
    }
    pids = (DWORD *)malloc(cap * sizeof(DWORD));
    parents = (DWORD *)malloc(cap * sizeof(DWORD));
    if (!pids || !parents) {
        free(pids);
        free(parents);
        CloseHandle(snap);
        return 0;
    }
    pe.dwSize = sizeof(pe);
    if (Process32FirstW(snap, &pe)) {
        do {
            if (n == cap) {
                size_t next_cap = cap * 2;
                DWORD *next_pids = (DWORD *)realloc(pids, next_cap * sizeof(DWORD));
                DWORD *next_parents = (DWORD *)realloc(parents, next_cap * sizeof(DWORD));
                if (!next_pids || !next_parents) {
                    if (next_pids) pids = next_pids;
                    if (next_parents) parents = next_parents;
                    break;
                }
                pids = next_pids;
                parents = next_parents;
                cap = next_cap;
            }
            pids[n] = pe.th32ProcessID;
            parents[n] = pe.th32ParentProcessID;
            n++;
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
            break;
        }
        if (parent == us) {
            result = 1;
            break;
        }
        cur = parent;
    }
    free(pids);
    free(parents);
    return result;
}

int fps_is_self_tree(uint32_t pid) {
    DWORD us = GetCurrentProcessId();
    NtQueryInfoProcFn query_fn;
    DWORD cur;
    int step;

    if (pid == 0) {
        return 0;
    }
    if (pid == us) {
        return 1;
    }

    query_fn = get_nt_query_info();
    if (query_fn) {
        cur = pid;
        for (step = 0; step < 10; step++) {
            DWORD parent = 0;
            if (!parent_pid_direct(query_fn, cur, &parent)) {
                /* Protected/inaccessible processes cannot be our own child tree. */
                return 0;
            }
            if (parent == 0 || parent == cur) {
                return 0;
            }
            if (parent == us) {
                return 1;
            }
            cur = parent;
        }
        return 0;
    }

    return is_self_tree_snapshot(us, pid);
}

static int is_explorer_process(uint32_t pid) {
    WCHAR path[MAX_PATH];
    DWORD n = MAX_PATH;
    const WCHAR *base;
    HANDLE proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
    int matched = 0;

    if (!proc) {
        return 0;
    }
    if (QueryFullProcessImageNameW(proc, 0, path, &n)) {
        base = wcsrchr(path, L'\\');
        base = base ? base + 1 : path;
        if (_wcsicmp(base, L"explorer.exe") == 0) {
            matched = 1;
        }
    }
    CloseHandle(proc);
    return matched;
}

struct UwpSearch {
    DWORD host_pid;
    DWORD child_pid;
};

static BOOL CALLBACK find_uwp_child(HWND hwnd, LPARAM lparam) {
    struct UwpSearch *s = (struct UwpSearch *)lparam;
    DWORD pid = 0;
    GetWindowThreadProcessId(hwnd, &pid);
    if (pid != 0 && pid != s->host_pid && !fps_is_self_tree(pid)) {
        s->child_pid = pid;
        return FALSE;
    }
    return TRUE;
}

/* Returns the PID of the active external foreground app, or 0 if focus is currently
   on Meng meter's own process tree or transient taskbar/tray shell chrome so callers
   keep tracking the previous external app instead of dropping FPS to 0. */
uint32_t fps_foreground_pid(void) {
    HWND fg = GetForegroundWindow();
    WCHAR cls[96];
    DWORD pid = 0;

    if (!fg) {
        return 0;
    }
    cls[0] = 0;
    GetClassNameW(fg, cls, (int)(sizeof(cls) / sizeof(cls[0])));
    if (_wcsicmp(cls, L"Shell_TrayWnd") == 0 ||
        _wcsicmp(cls, L"Shell_SecondaryTrayWnd") == 0 ||
        _wcsicmp(cls, L"NotifyIconOverflowWindow") == 0 ||
        _wcsicmp(cls, L"TaskListThumbnailWnd") == 0 ||
        _wcsicmp(cls, L"TopLevelWindowForOverflowXamlIsland") == 0 ||
        _wcsicmp(cls, L"XamlExplorerHostIslandWindow") == 0 ||
        _wcsicmp(cls, L"ForegroundStaging") == 0) {
        return 0;
    }

    GetWindowThreadProcessId(fg, &pid);
    if (pid == 0 || fps_is_self_tree(pid)) {
        return 0;
    }

    if (_wcsicmp(cls, L"ApplicationFrameWindow") == 0) {
        struct UwpSearch search;
        search.host_pid = pid;
        search.child_pid = 0;
        EnumChildWindows(fg, find_uwp_child, (LPARAM)&search);
        if (search.child_pid != 0) {
            return (uint32_t)search.child_pid;
        }
    }
    return (uint32_t)pid;
}

int fps_is_same_or_descendant(uint32_t pid, uint32_t ancestor_pid) {
    NtQueryInfoProcFn query_fn;
    DWORD cur;
    int step;

    if (pid == 0 || ancestor_pid == 0) {
        return 0;
    }
    if (pid == ancestor_pid) {
        return 1;
    }
    /* Never treat user apps launched from Explorer as Explorer's own rendering children. */
    if (is_explorer_process(ancestor_pid)) {
        return 0;
    }
    query_fn = get_nt_query_info();
    if (!query_fn) {
        return 0;
    }
    cur = pid;
    for (step = 0; step < 8; step++) {
        DWORD parent = 0;
        if (!parent_pid_direct(query_fn, cur, &parent)) {
            return 0;
        }
        if (parent == 0 || parent == cur) {
            return 0;
        }
        if (parent == ancestor_pid) {
            return 1;
        }
        cur = parent;
    }
    return 0;
}

void fps_stop(void) {
    BYTE raw[sizeof(EVENT_TRACE_PROPERTIES) + 1024];
    EVENT_TRACE_PROPERTIES *props = (EVENT_TRACE_PROPERTIES *)raw;
    TRACEHANDLE session;

    InterlockedExchange(&g_stopping, 1);
    session = (TRACEHANDLE)InterlockedExchange64(&g_session, 0);
    if (!session) {
        return;
    }
    ZeroMemory(raw, sizeof(raw));
    props->Wnode.BufferSize = sizeof(raw);
    props->LoggerNameOffset = sizeof(EVENT_TRACE_PROPERTIES);
    ControlTraceW(session, SESSION_NAME, props, EVENT_TRACE_CONTROL_STOP);
}

void fps_flush(void) {
    BYTE raw[sizeof(EVENT_TRACE_PROPERTIES) + 1024];
    EVENT_TRACE_PROPERTIES *props = (EVENT_TRACE_PROPERTIES *)raw;
    TRACEHANDLE session = (TRACEHANDLE)InterlockedCompareExchange64(&g_session, 0, 0);

    if (!session || InterlockedCompareExchange(&g_stopping, 0, 0)) {
        return;
    }
    ZeroMemory(raw, sizeof(raw));
    props->Wnode.BufferSize = sizeof(raw);
    props->LoggerNameOffset = sizeof(EVENT_TRACE_PROPERTIES);
    ControlTraceW(session, SESSION_NAME, props, EVENT_TRACE_CONTROL_FLUSH);
}

int fps_run(void (*on_ready)(void *), void (*on_present)(uint32_t, uint64_t, int64_t, void *),
            void *user) {
    ULONG buf_size = sizeof(EVENT_TRACE_PROPERTIES) + 1024;
    EVENT_TRACE_PROPERTIES *props;
    TRACEHANDLE session = 0;
    TRACEHANDLE trace;
    EVENT_TRACE_LOGFILEW log;
    ULONG status;
    int rc = FPS_RC_ERR;
    LARGE_INTEGER freq;
    static const USHORT kDxgiIds[] = {DXGI_PRESENT_START, DXGI_MPO_PRESENT_START};
    static const USHORT kD3d9Ids[] = {D3D9_PRESENT_START};

    ZeroMemory(g_um, sizeof(g_um));
    ZeroMemory(g_names, sizeof(g_names));
    g_ready = on_ready;
    g_present = on_present;
    g_user = user;
    InterlockedExchange(&g_stopping, 0);
    QueryPerformanceFrequency(&freq);
    g_freq = freq.QuadPart;

    enable_debug_privilege();

    props = (EVENT_TRACE_PROPERTIES *)calloc(1, buf_size);
    if (!props) {
        return FPS_RC_ERR;
    }
    fill_props(props, buf_size);
    ControlTraceW(0, SESSION_NAME, props, EVENT_TRACE_CONTROL_STOP);
    fill_props(props, buf_size);

    if (InterlockedCompareExchange(&g_stopping, 0, 0)) {
        free(props);
        return FPS_RC_OK;
    }
    status = StartTraceW(&session, SESSION_NAME, props);
    if (status != ERROR_SUCCESS) {
        free(props);
        return status == ERROR_ACCESS_DENIED ? FPS_RC_ACCESS_DENIED : FPS_RC_ERR;
    }
    InterlockedExchange64(&g_session, (LONG64)session);
    if (InterlockedCompareExchange(&g_stopping, 0, 0)) {
        fps_stop();
        free(props);
        return FPS_RC_OK;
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

    ZeroMemory(&log, sizeof(log));
    log.LoggerName = (LPWSTR)SESSION_NAME;
    log.ProcessTraceMode =
        PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
    log.EventRecordCallback = on_event;
    trace = OpenTraceW(&log);
    if (trace == INVALID_PROCESSTRACE_HANDLE) {
        DWORD err = GetLastError();
        fps_stop();
        free(props);
        return err == ERROR_ACCESS_DENIED ? FPS_RC_ACCESS_DENIED : FPS_RC_ERR;
    }
    if (!InterlockedCompareExchange(&g_stopping, 0, 0)) {
        if (g_ready) {
            g_ready(user);
        }
        ProcessTrace(&trace, 1, NULL, NULL);
        rc = FPS_RC_OK;
    } else {
        rc = FPS_RC_OK;
    }
    CloseTrace(trace);
    fps_stop();
    free(props);
    return rc;
}
