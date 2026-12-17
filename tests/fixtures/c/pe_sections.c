#include <stdint.h>
#include <windows.h>

extern IMAGE_DOS_HEADER __ImageBase;
#define REPEAT4(x) x,x,x,x
#define REPEAT16(x) REPEAT4(x),REPEAT4(x),REPEAT4(x),REPEAT4(x)
#define REPEAT64(x) REPEAT16(x),REPEAT16(x),REPEAT16(x),REPEAT16(x)
#define REPEAT256(x) REPEAT64(x),REPEAT64(x),REPEAT64(x),REPEAT64(x)
#define REPEAT1024(x) REPEAT256(x),REPEAT256(x),REPEAT256(x),REPEAT256(x)
#define REPEAT4096(x) REPEAT1024(x),REPEAT1024(x),REPEAT1024(x),REPEAT1024(x)

#pragma section(".rdata$rows",read)
#pragma section(".data$rows",read,write)
__declspec(allocate(".rdata$rows")) const void *const ro[4096] = { REPEAT4096(&__ImageBase) };
__declspec(allocate(".data$rows")) const void *rw[4096] = { REPEAT4096(ro) };

static int protect(const void *p) {
    MEMORY_BASIC_INFORMATION info;
    return VirtualQuery(p, &info, sizeof(info)) ? (int)info.Protect : 0;
}

int main(void) {
    const unsigned char *base = (const unsigned char *)&__ImageBase;
    const IMAGE_NT_HEADERS64 *nt = (const IMAGE_NT_HEADERS64 *)(base + __ImageBase.e_lfanew);
    const IMAGE_DATA_DIRECTORY *dir = nt->OptionalHeader.DataDirectory;
    const IMAGE_DATA_DIRECTORY *pdata = &dir[IMAGE_DIRECTORY_ENTRY_EXCEPTION];
    DWORD64 image = 0;
    PRUNTIME_FUNCTION row = RtlLookupFunctionEntry((DWORD64)main, &image, NULL);
    if (!row || image != (DWORD64)base || (const unsigned char *)row < base + pdata->VirtualAddress ||
        (const unsigned char *)(row + 1) > base + pdata->VirtualAddress + pdata->Size) return 1;
    if (protect(row) != PAGE_READONLY || protect(main) != PAGE_EXECUTE_READ) return 2;
    if (protect(ro + 2048) != PAGE_READONLY || protect(rw + 2048) != PAGE_READWRITE) return 3;
    for (int i = 0; i < 4096; ++i) {
        if (((const void *volatile *)ro)[i] != base || rw[i] != ro) return 4;
        rw[i] = base;
    }
    for (DWORD i = 0; i < nt->OptionalHeader.SizeOfImage; i += 4096) {
        int flags = protect(base + i);
        if (flags & (PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY)) return 5;
    }
    return 0;
}
