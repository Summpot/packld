#include <windows.h>

// No CRT, TLS or assets. The entry and all test logic fit in chunk 0.
// Every following chunk has a function returning its own logical ID.
__asm__(".section .text$rows,\"xr\"\n"
        ".globl rows\nrows:\n.set row,1\n.rept 127\n"
        ".space 32762\n.byte 0xb8\n.long row\n.byte 0xc3\n"
        ".set row,row+1\n.endr\n");
extern const BYTE rows[];
extern IMAGE_DOS_HEADER __ImageBase;

typedef struct {
    DWORD state, order_offset;
    BYTE imports[96];
    void *volatile handler;
    void *history;
    volatile DWORD restored, faults;
} Meta;

static const BYTE *address(int id) {
    return rows + id * 32768 - 6;
}

static DWORD protection(int id) {
    MEMORY_BASIC_INFORMATION info;
    return VirtualQuery(address(id), &info, sizeof(info)) ? info.Protect : 0;
}

static void call(int id) {
    if (((int (*)(void))address(id))() != id) ExitProcess(10);
}

void start(void) {
    const BYTE *base = (const BYTE *)&__ImageBase;
    const IMAGE_NT_HEADERS64 *nt = (const IMAGE_NT_HEADERS64 *)(base + __ImageBase.e_lfanew);
    const IMAGE_SECTION_HEADER *s = IMAGE_FIRST_SECTION(nt);
    Meta *m = NULL;
    for (WORD i = 0; i < nt->FileHeader.NumberOfSections; ++i)
        if (*(const DWORD *)s[i].Name == 0x6d6b702e) m = (Meta *)(base + s[i].VirtualAddress);
    if (!m) ExitProcess(11);
    const int ids[] = {119, 47, 98, 33, 102, 7, 65};
    if (m->order_offset) {
        for (int i = 0; i < 7; ++i) {
            call(ids[i]);
            call(ids[i]);
        }
        DWORD written;
        if (m->faults != 7 || !WriteFile(GetStdHandle(STD_OUTPUT_HANDLE),
            "R", 1, &written, NULL) || written != 1) ExitProcess(12);
        // Keep the image mapped while the test snapshots the log.
        BYTE done;
        ReadFile(GetStdHandle(STD_INPUT_HANDLE), &done, 1, &written, NULL);
        ExitProcess(0);
    }
    const char *arg = GetCommandLineA();
    while (*arg) ++arg;
    if (arg[-1] == 'F') {
        for (int i = 0; i < 5000 && m->handler; ++i) Sleep(1);
        if (m->handler || m->history || m->restored != 128) ExitProcess(13);
        ExitProcess(0);
    }
    for (int i = 0; i < 4; ++i) {
        if (protection(ids[i]) != PAGE_EXECUTE_READ) ExitProcess(14);
        call(ids[i]);
    }
    int background = arg[-1] == 'B';
    if (background) {
        for (int i = 0; i < 5000 && m->restored < 7; ++i) Sleep(1);
        if (m->restored != 7) ExitProcess(15);
        call(ids[4]);
        call(ids[5]);
    }
    if (m->faults || !m->handler || !m->history) ExitProcess(16);
    for (int id = 1; id <= 127; ++id) {
        DWORD expected = PAGE_NOACCESS;
        for (int j = 0; j < (background ? 6 : 4); ++j)
            if (id == ids[j]) expected = PAGE_EXECUTE_READ;
        if (protection(id) != expected) ExitProcess(17);
    }
    call(ids[6]);
    call(ids[6]);
    if (m->faults != 1 || protection(ids[6]) != PAGE_EXECUTE_READ) ExitProcess(18);
    ExitProcess(0);
}
