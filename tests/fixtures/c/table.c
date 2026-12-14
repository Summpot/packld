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
#include <windows.h>

extern const struct Table table;

int lookup(int index) {
    return table.entries[index];
}

int main(void) {
    if (table.first != table.entries + 1 || *table.first != 71) return 1;
    if (table.last != table.entries + count - 1 || *table.last != 49) return 2;
    if (table.lookup != lookup || table.lookup(1048576) != 23) return 3;
    if (table.keys[stride - 3] != 17 || table.values[21] != 99) return 7;
    if (table.value != &table.values[21] || *table.value != 99) return 8;
    unsigned total = 0;
    for (int i = 0; i < count; ++i) total += table.entries[i];
    if (total != 143) return 4;
    MEMORY_BASIC_INFORMATION info;
    if (!VirtualQuery(&table, &info, sizeof(info))) return 5;
    return info.Protect == PAGE_READONLY ? 0 : 6;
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
