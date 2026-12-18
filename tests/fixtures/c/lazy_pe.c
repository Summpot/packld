#include <windows.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

extern IMAGE_DOS_HEADER __ImageBase;

static DWORD protection(const void *p) {
    MEMORY_BASIC_INFORMATION info;
    return VirtualQuery(p, &info, sizeof(info)) ? info.Protect : 0;
}

extern int cold_same(int), cold_a(int), cold_b(int), cold_c(int), cold_d(int), untouched(int);
extern const void *const code_pointer;

__declspec(code_seg(".text$pp")) __declspec(noinline) static int unwind_cold(void) {
    DWORD64 image;
    PRUNTIME_FUNCTION f = RtlLookupFunctionEntry((DWORD64)unwind_cold, &image, NULL);
    if (!f || image != (DWORD64)&__ImageBase || protection(f) != PAGE_READONLY) return 0;
    __try {
        RaiseException(0xe0424242, 0, 0, NULL);
    } __except(GetExceptionCode() == 0xe0424242 ? EXCEPTION_EXECUTE_HANDLER : EXCEPTION_CONTINUE_SEARCH) {
        return 1;
    }
    return 0;
}

static volatile int tls_ok;
static void NTAPI check_tls(void *module, DWORD reason, void *reserved) {
    if (reason == DLL_PROCESS_ATTACH) {
        DWORD expected = IsDebuggerPresent() ? PAGE_EXECUTE_READ : PAGE_NOACCESS;
        tls_ok = protection(untouched) == expected && protection(unwind_cold) == expected &&
                 unwind_cold() && protection(unwind_cold) == PAGE_EXECUTE_READ;
    }
}

#pragma section(".CRT$XLB", long, read)
__declspec(allocate(".CRT$XLB")) PIMAGE_TLS_CALLBACK const lazy_tls = check_tls;
#pragma comment(linker, "/include:_tls_used")
#pragma comment(linker, "/include:lazy_tls")

static HANDLE gate;
static volatile LONG ready, second;
static int (*const calls[])(int) = {cold_a, cold_b, cold_c, cold_d};

static DWORD WINAPI worker(void *arg) {
    int i = (int)(uintptr_t)arg;
    InterlockedIncrement(&ready);
    if (WaitForSingleObject(gate, 10000) || cold_same(i) != i + 31) return 1;
    InterlockedIncrement(&second);
    while (InterlockedCompareExchange(&second, 0, 0) < 8) SwitchToThread();
    return calls[i % 4](i) != i + i % 4 + 1;
}

static DWORD debug_child(char *path) {
    STARTUPINFOA si = { sizeof(si) };
    PROCESS_INFORMATION pi;
    if (!CreateProcessA(path, NULL, NULL, NULL, FALSE, DEBUG_ONLY_THIS_PROCESS,
                        NULL, NULL, &si, &pi)) return 90;
    DEBUG_EVENT ev;
    DWORD result = 91;
    while (WaitForDebugEvent(&ev, 20000)) {
        DWORD action = DBG_CONTINUE;
        if (ev.dwDebugEventCode == EXCEPTION_DEBUG_EVENT &&
            ev.u.Exception.ExceptionRecord.ExceptionCode != EXCEPTION_BREAKPOINT)
            action = DBG_EXCEPTION_NOT_HANDLED;
        if (ev.dwDebugEventCode == CREATE_PROCESS_DEBUG_EVENT && ev.u.CreateProcessInfo.hFile)
            CloseHandle(ev.u.CreateProcessInfo.hFile);
        if (ev.dwDebugEventCode == LOAD_DLL_DEBUG_EVENT && ev.u.LoadDll.hFile)
            CloseHandle(ev.u.LoadDll.hFile);
        if (ev.dwDebugEventCode == EXIT_PROCESS_DEBUG_EVENT)
            result = ev.u.ExitProcess.dwExitCode;
        ContinueDebugEvent(ev.dwProcessId, ev.dwThreadId, action);
        if (ev.dwDebugEventCode == EXIT_PROCESS_DEBUG_EVENT) break;
    }
    CloseHandle(pi.hThread);
    CloseHandle(pi.hProcess);
    return result;
}

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "debug")) return debug_child(argv[0]);
    if (!tls_ok) return 1;
    int prefetch = argc == 2 && !strcmp(argv[1], "prefetch");
    int debug = IsDebuggerPresent();
    if (!prefetch && (protection(cold_same) != (debug ? PAGE_EXECUTE_READ : PAGE_NOACCESS) ||
                     protection(&code_pointer) != (debug ? PAGE_EXECUTE_READ : PAGE_NOACCESS))) return 2;
    if (*(const void *const volatile *)&code_pointer != &__ImageBase) return 3;
    HANDLE threads[8];
    gate = CreateEventW(NULL, TRUE, FALSE, NULL);
    for (int i = 0; i < 8; ++i) {
        threads[i] = CreateThread(NULL, 0, worker, (void *)(uintptr_t)i, 0, NULL);
        if (!threads[i]) return 4;
    }
    while (InterlockedCompareExchange(&ready, 0, 0) < 8) Sleep(1);
    SetEvent(gate);
    if (WaitForMultipleObjects(8, threads, TRUE, 10000)) return 5;
    for (int i = 0; i < 8; ++i) {
        DWORD status;
        if (!GetExitCodeThread(threads[i], &status) || status) return 6;
        CloseHandle(threads[i]);
    }
    CloseHandle(gate);
    for (int i = 0; i < 4; ++i) if (protection(calls[i]) != PAGE_EXECUTE_READ) return 7;
    const BYTE *base = (const BYTE *)&__ImageBase;
    const IMAGE_NT_HEADERS64 *nt = (const IMAGE_NT_HEADERS64 *)(base + __ImageBase.e_lfanew);
    const IMAGE_SECTION_HEADER *s = IMAGE_FIRST_SECTION(nt);
    const BYTE *meta = NULL;
    DWORD chunks = 0;
    for (WORD i = 0; i < nt->FileHeader.NumberOfSections; ++i) {
        if (!memcmp(s[i].Name, ".pkmeta", 7)) meta = base + s[i].VirtualAddress;
        if (!memcmp(s[i].Name, ".pkdata", 7))
            chunks = ((const DWORD *)(base + s[i].VirtualAddress))[2];
    }
    if (!meta || chunks < 8) return 8;
    if (!prefetch && !debug) {
        const BYTE *history = *(const BYTE *const *)(meta + 112);
        if (!history || protection(history) != PAGE_READONLY) return 12;
    }
    if (prefetch) {
        void *volatile *handler = (void *volatile *)(meta + 104);
        for (int i = 0; i < 5000 && *handler; ++i) Sleep(1);
        if (*handler) return 9;
    }
    if (debug || prefetch) {
        if (*(void *const *)(meta + 112) || *(const DWORD *)(meta + 120) != chunks) return 13;
        if (debug && *(const DWORD *)(meta + 124)) return 14;
        for (DWORD i = 0; i < chunks; ++i)
            if (meta[192 + i] != 2) return 15;
    }
    if (protection(untouched) != (debug || prefetch ? PAGE_EXECUTE_READ : PAGE_NOACCESS)) return 10;
    for (DWORD i = 0; i < nt->OptionalHeader.SizeOfImage; i += 4096)
        if (protection(base + i) & (PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY)) return 11;
    puts(debug ? "debug" : prefetch ? "prefetch" : "on");
    return 0;
}
