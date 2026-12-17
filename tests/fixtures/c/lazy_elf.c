#define _GNU_SOURCE
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/wait.h>
#include <unistd.h>

extern int cold_same(int), cold_a(int), cold_b(int), cold_c(int), cold_d(int), untouched(int);
static int (*const calls[])(int) = {cold_a, cold_b, cold_c, cold_d};
static pthread_barrier_t gate;

static int access_flags(const void *p) {
    FILE *maps = fopen("/proc/self/maps", "r");
    if (!maps) return -1;
    char row[1024], perm[5];
    unsigned long start, end;
    int flags = -1;
    while (fgets(row, sizeof(row), maps)) {
        if (sscanf(row, "%lx-%lx %4s", &start, &end, perm) != 3) continue;
        if (perm[1] == 'w' && perm[2] == 'x') abort();
        if ((uintptr_t)p >= start && (uintptr_t)p < end)
            flags = (perm[0] == 'r') + 2 * (perm[1] == 'w') + 4 * (perm[2] == 'x');
    }
    fclose(maps);
    return flags;
}

static void *worker(void *arg) {
    int i = (int)(uintptr_t)arg;
    pthread_barrier_wait(&gate);
    if (cold_same(i) != i + 31) abort();
    pthread_barrier_wait(&gate);
    if (calls[i % 4](i) != i + i % 4 + 1) abort();
    return NULL;
}

static int debug_child(const char *path) {
    int status;
    pid_t child = fork();
    if (child < 0) return 9;
    if (!child) {
        if (ptrace(PTRACE_TRACEME, 0, NULL, NULL) < 0) _exit(77);
        execl(path, path, "eager", NULL);
        _exit(10);
    }
    if (waitpid(child, &status, 0) != child) return 11;
    if (WIFEXITED(status) && WEXITSTATUS(status) == 77) return 77;
    if (!WIFSTOPPED(status) || WSTOPSIG(status) != SIGTRAP ||
        ptrace(PTRACE_CONT, child, NULL, NULL) < 0) return 12;
    if (waitpid(child, &status, 0) != child || !WIFEXITED(status)) return 13;
    return WEXITSTATUS(status);
}

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "debug")) return debug_child(argv[0]);
    int prefetch = argc == 2 && !strcmp(argv[1], "prefetch");
    int eager = (argc == 2 && !strcmp(argv[1], "eager")) || sysconf(_SC_PAGESIZE) > 32768;
    if (!prefetch && access_flags(cold_same) != (eager ? 5 : 0)) return 1;
    if (!eager) {
        stack_t stack;
        struct sigaction act;
        if (sigaltstack(NULL, &stack) || (stack.ss_flags & SS_DISABLE) ||
            sigaction(SIGSEGV, NULL, &act) || !(act.sa_flags & SA_ONSTACK) ||
            !(act.sa_flags & SA_SIGINFO)) return 2;
    }
    pthread_t threads[8];
    if (pthread_barrier_init(&gate, NULL, 8)) return 3;
    for (int i = 0; i < 8; ++i)
        if (pthread_create(&threads[i], NULL, worker, (void *)(uintptr_t)i)) return 4;
    for (int i = 0; i < 8; ++i)
        if (pthread_join(threads[i], NULL)) return 5;
    if (access_flags(cold_same) != 5) return 6;
    for (int i = 0; i < 4; ++i) if (access_flags(calls[i]) != 5) return 7;
    if (prefetch)
        for (int i = 0; i < 1000 && access_flags(untouched) != 5; ++i) usleep(1000);
    if (access_flags(untouched) != (prefetch || eager ? 5 : 0)) return 8;
    puts("ok");
    return 0;
}
