#include <stdint.h>

enum { count = 1310720, stride = 96 * 1024 };

struct Table {
    const uint8_t *first;
    uint8_t entries[count];
    const uint8_t *last;
    uint8_t keys[stride];
    int (*lookup)(int);
    uint8_t values[stride];
    const uint8_t *value;
};

#ifdef TABLE_MAIN
#ifdef _WIN32
#include <windows.h>
#else
#include <stdio.h>
#endif

extern const struct Table table;

int lookup(int index) {
    return table.entries[index];
}

#ifndef _WIN32
static int initialized;
__attribute__((constructor)) static void before_main(void) {
    initialized = table.lookup == lookup && table.lookup(1) == 71;
}

static int readonly(const void *ptr) {
    FILE *maps = fopen("/proc/self/maps", "r");
    if (!maps) return 0;
    char line[1024], perms[5];
    unsigned long lo, hi;
    int ok = 0;
    while (fgets(line, sizeof line, maps)) {
        if (sscanf(line, "%lx-%lx %4s", &lo, &hi, perms) == 3 &&
            lo <= (uintptr_t)ptr && (uintptr_t)ptr < hi) {
            ok = perms[0] == 'r' && perms[1] == '-' && perms[2] == '-';
            break;
        }
    }
    fclose(maps);
    return ok;
}
#endif

int main(void) {
    if (table.first != table.entries + 1 || *table.first != 71) return 1;
    if (table.last != table.entries + count - 1 || *table.last != 49) return 2;
    if (table.lookup != lookup || table.lookup(1048576) != 23) return 3;
    if (table.keys[stride - 3] != 17 || table.values[21] != 99) return 7;
    if (table.value != &table.values[21] || *table.value != 99) return 8;
    unsigned total = 0;
    for (int i = 0; i < count; ++i) total += table.entries[i];
    if (total != 143) return 4;
#ifdef _WIN32
    MEMORY_BASIC_INFORMATION info;
    if (!VirtualQuery(&table, &info, sizeof(info))) return 5;
    return info.Protect == PAGE_READONLY ? 0 : 6;
#else
    return initialized && readonly(&table) && readonly(&table.value) ? 0 : 6;
#endif
}
#else
extern int lookup(int);

const struct Table table = {
    table.entries + 1,
    { [1] = 71, [1048576] = 23, [count - 1] = 49 },
    table.entries + count - 1,
    { [stride - 3] = 17 },
    lookup,
    { [21] = 99 },
    table.values + 21
};
#endif
