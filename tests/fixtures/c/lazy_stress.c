#include <windows.h>
#include <psapi.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include "../../../runtime/plz_shared.h"

enum { CHUNK = 32768, HEAD = 3 * CHUNK, ROWS = 128, THREADS = 12, SLOTS = 4 };

// Each row starts with call +1; ret; mov eax, row; ret. The first and
// last pads keep the calls away from CRT and entry point code.
__asm__(".section .text$rows,\"xr\"\n"
        ".p2align 4\n.space 65536\n.globl rows\nrows:\n"
        ".set row, 0\n.rept 128\n"
        ".byte 0xe8\n.long 1\n.byte 0xc3, 0xb8\n.long row\n.byte 0xc3\n"
        ".fill 32756,1,row\n.set row, row+1\n.endr\n.space 65536\n"
        ".data\n.globl tables\ntables:\n"
        ".irp i,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26\n"
        ".quad table\\i\n"
        ".section .rdata$table\\i,\"dr\"\n"
        "table\\i: .fill 65536,1,\\i\n.data\n.endr\n");
extern const BYTE rows[ROWS][CHUNK];
extern const BYTE *tables[26];
extern IMAGE_DOS_HEADER __ImageBase;

typedef struct {
    size_t length;
    PkPlzModel model;
    BYTE bytes[HEAD];
} History;
typedef struct {
    BYTE prefix[104];
    void *volatile handler;
    History *history;
    DWORD restored, faults;
    struct { void *volatile owner; BYTE *scratch; } pool[SLOTS];
} Meta;
static Meta *meta;

static DWORD protection(const void *p) {
    MEMORY_BASIC_INFORMATION info;
    return VirtualQuery(p, &info, sizeof(info)) ? info.Protect : 0;
}

static DWORD faults(void) {
    PROCESS_MEMORY_COUNTERS counters;
    if (!GetProcessMemoryInfo(GetCurrentProcess(), &counters, sizeof(counters))) ExitProcess(20);
    return counters.PageFaultCount;
}

static void call(int i) {
    if (((int (*)(void))rows[i])() != i) ExitProcess(21);
}

static SYNCHRONIZATION_BARRIER gate;
static DWORD WINAPI worker(void *arg) {
    int id = (int)(uintptr_t)arg;
    EnterSynchronizationBarrier(&gate, 0);
    call(ROWS - 1);
    EnterSynchronizationBarrier(&gate, 0);
    // Race the forward prefetch walk from the opposite end.
    for (int i = ROWS - 2 - id; i >= 0; i -= THREADS) call(i);
    return 0;
}

int main(int argc, char **argv) {
    const BYTE *base = (const BYTE *)&__ImageBase;
    const IMAGE_NT_HEADERS64 *nt = (const IMAGE_NT_HEADERS64 *)(base + __ImageBase.e_lfanew);
    const IMAGE_SECTION_HEADER *s = IMAGE_FIRST_SECTION(nt);
    for (WORD i = 0; i < nt->FileHeader.NumberOfSections; ++i)
        if (!memcmp(s[i].Name, ".pkmeta", 7)) meta = (Meta *)(base + s[i].VirtualAddress);
    if (!meta || argc < 2) return 1;
    int prefetch = !strcmp(argv[1], "prefetch");
    int fallback = argc == 3 && !strcmp(argv[2], "fallback");
    DWORD before = faults();
    if (!prefetch && (!meta->handler || protection(rows[ROWS-1]) != PAGE_NOACCESS)) return 2;
    if (argc == 2) {
        HANDLE threads[THREADS];
        if (!InitializeSynchronizationBarrier(&gate, THREADS, 0)) return 4;
        for (int i = 0; i < THREADS; ++i) {
            threads[i] = CreateThread(NULL, 0, worker, (void *)(uintptr_t)i, 0, NULL);
            if (!threads[i]) return 5;
        }
        if (WaitForMultipleObjects(THREADS, threads, TRUE, 15000)) return 6;
        for (int i = 0; i < THREADS; ++i) CloseHandle(threads[i]);
        DeleteSynchronizationBarrier(&gate);
    } else if (!prefetch) {
        // Force the busy fallback even on a single CPU and measure the
        // per-chunk allocation cost with exactly the same code and data.
        if (fallback)
            for (int j = 0; j < SLOTS; ++j) InterlockedExchangePointer(&meta->pool[j].owner, meta);
        for (int i = 0; i < ROWS; ++i) call(i);
        if (fallback)
            for (int j = 0; j < SLOTS; ++j)
                if (InterlockedExchangePointer(&meta->pool[j].owner, NULL) != meta) return 3;
    }
    if (prefetch) {
        for (int i = 0; i < 5000 && meta->handler; ++i) Sleep(1);
        if (meta->handler || meta->history) return 7;
    } else if (meta->faults < ROWS) return 8;
    DWORD after = faults();
    int used = 0;
    for (int j = 0; j < SLOTS; ++j) {
        BYTE *scratch = meta->pool[j].scratch;
        if (meta->pool[j].owner || (prefetch && scratch)) return 9;
        if (!scratch) continue;
        ++used;
        const History *h = meta->history;
        if (protection(scratch) != PAGE_READONLY || h->length > HEAD) return 10;
        for (size_t i = 0; i < HEAD - h->length; ++i) if (scratch[i]) return 11;
        if (memcmp(scratch + HEAD - h->length, h->bytes, h->length)) return 12;
    }
    if (!prefetch && !fallback && !used) return 13;
    for (int i = 0; i < ROWS; ++i) {
        if (protection(rows[i]) != PAGE_EXECUTE_READ) return 14;
        call(i);
    }
    for (int i = 0; i < 26; ++i) {
        for (int j = 0; j < 65536; j += 4096)
            if (protection(tables[i] + j) != PAGE_READONLY) return 15;
        for (int j = 0; j < 65536; ++j)
            if (tables[i][j] != i + 1) return 16;
    }
    printf("%lu %lu\n", before, after);
    return 0;
}
