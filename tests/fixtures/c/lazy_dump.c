// Build as a native 64-bit console program. Run against a recording
// executable after startup, while its .pkmeta section is still mapped.
#include <windows.h>
#include <psapi.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int dump(HANDLE process) {
    HMODULE image;
    DWORD needed;
    if (!EnumProcessModules(process, &image, sizeof(image), &needed) || !needed) return 0;
    const BYTE *base = (const BYTE *)image;
    IMAGE_DOS_HEADER dos;
    IMAGE_NT_HEADERS64 nt;
    if (!ReadProcessMemory(process, base, &dos, sizeof(dos), NULL) ||
        dos.e_magic != IMAGE_DOS_SIGNATURE || dos.e_lfanew < 0 ||
        !ReadProcessMemory(process, base + dos.e_lfanew, &nt, sizeof(nt), NULL) ||
        nt.Signature != IMAGE_NT_SIGNATURE || nt.OptionalHeader.Magic != IMAGE_NT_OPTIONAL_HDR64_MAGIC)
        return 0;
    const BYTE *sections = base + dos.e_lfanew + FIELD_OFFSET(IMAGE_NT_HEADERS64, OptionalHeader)
                           + nt.FileHeader.SizeOfOptionalHeader;
    const BYTE *meta = NULL;
    DWORD size = 0, chunks = 0;
    for (WORD i = 0; i < nt.FileHeader.NumberOfSections; ++i) {
        IMAGE_SECTION_HEADER s;
        if (!ReadProcessMemory(process, sections + i * sizeof(s), &s, sizeof(s), NULL)) return 0;
        if (!memcmp(s.Name, ".pkmeta", 8)) {
            meta = base + s.VirtualAddress;
            size = s.Misc.VirtualSize;
        }
        if (!memcmp(s.Name, ".pkdata", 8) &&
            !ReadProcessMemory(process, base + s.VirtualAddress + 8, &chunks, 4, NULL)) return 0;
    }
    // The winning fault reserves a slot before publishing its ID. A zero
    // in a live snapshot ends the contiguous, fully published prefix.
    DWORD offset, faults;
    if (!meta || chunks < 2 || chunks > 131072 ||
        !ReadProcessMemory(process, meta + 4, &offset, 4, NULL) ||
        offset != ((192 + chunks + 7) & ~7u) || offset + 4 * (chunks - 1) > size ||
        !ReadProcessMemory(process, meta + 124, &faults, 4, NULL) || faults >= chunks) return 0;
    if (!faults) return 1;
    DWORD *ids = malloc(faults * sizeof(DWORD));
    if (!ids) return 0;
    int ok = ReadProcessMemory(process, meta + offset, ids, faults * sizeof(DWORD), NULL);
    if (ok) {
        for (DWORD i = 0; i < faults && ids[i]; ++i)
            printf("%lu\n", ids[i]);
    }
    free(ids);
    return ok;
}

int main(int argc, char **argv) {
    DWORD pid = argc == 2 ? strtoul(argv[1], NULL, 10) : 0;
    HANDLE process = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, FALSE, pid);
    int ok = process && dump(process);
    if (process) CloseHandle(process);
    if (!ok) fprintf(stderr, "Usage: lazy_dump PID of a running PACKLD_RECORD_PROFILE=1 executable\n");
    return ok ? 0 : 1;
}
