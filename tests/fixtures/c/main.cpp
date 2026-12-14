#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <thread>
#include <stdexcept>
#include <atomic>

extern "C" const uint8_t *get_catalog();
extern "C" int tail_value();

static int ready;
static thread_local int tls = 7;
static std::atomic<int> cleanup_count{0};

struct Lifetime {
    Lifetime() {
        if (get_catalog()[0] != 0x71) std::abort();
        ready = 1;
    }
    ~Lifetime() {
        if (get_catalog()[1] != 0x82 || cleanup_count != 2) std::abort();
        std::puts("destructor");
    }
} lifetime;

struct Guard {
    ~Guard() { ++cleanup_count; }
};

static void work() {
    try {
        Guard g;
        if (tls++ != 7 || get_catalog()[2] != 0x93) std::abort();
        throw std::runtime_error("unwind");
    } catch (const std::runtime_error &) {
        if (tls != 8) std::abort();
    }
}

int main() {
    if (ready != 1 || tail_value() != 17 || get_catalog()[2097200] != 0)
        return 1;
    std::thread a(work), b(work);
    a.join();
    b.join();
    if (tls != 7 || cleanup_count != 2) return 2;
    std::puts("threads");
}
