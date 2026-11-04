/* canary.c - user-space PRNG clone canary (item 20, TEST SNAPSHOT ONLY).
 *
 * Seeds a splitmix64 state from /dev/urandom at startup, then stays alive.
 * SIGUSR1 advances the state once and appends "CANARY <16 hex bytes>" to the
 * output file. Snapshot the VM while it runs, resume >=3 siblings, send
 * SIGUSR1 to each: values must DIFFER. Identical values prove the process's
 * PRNG state was cloned, and show why state-holding daemons must not live in
 * a parent that is snapshotted.
 *
 * This canary is optional in run-preflight.sh (--canary): the mandatory CRNG
 * test is stream-overlap.sh, which needs no extra snapshot. Build it on demand
 * with `cc -static -O2 -o canary canary.c`; a dynamic build is acceptable on a
 * guest whose glibc matches the build host.
 *
 *   ./canary /tmp/canary.out &
 *   kill -USR1 <pid>
 */
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static unsigned long long state;
static int out_fd = -1;

static unsigned long long splitmix64(void) {
    unsigned long long z = (state += 0x9e3779b97f4a7c15ULL);
    z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9ULL;
    z = (z ^ (z >> 27)) * 0x94d049bb133111ebULL;
    return z ^ (z >> 31);
}

static void emit(void) {
    char buf[64];
    unsigned long long v = splitmix64();
    static const char hex[] = "0123456789abcdef";
    int n = 0;
    memcpy(buf, "CANARY ", 7);
    n = 7;
    for (int i = 15; i >= 0; i--) {
        buf[n + i] = hex[v & 0xf];
        v >>= 4;
    }
    buf[n + 16] = '\n';
    if (out_fd >= 0) {
        ssize_t ignored = write(out_fd, buf, n + 17);
        (void)ignored;
    }
}

static void on_signal(int sig) {
    (void)sig;
    emit();
}

int main(int argc, char **argv) {
    const char *path = argc > 1 ? argv[1] : "/tmp/canary.out";
    int fd = open("/dev/urandom", O_RDONLY);
    if (fd < 0 || read(fd, &state, sizeof(state)) != (ssize_t)sizeof(state)) {
        return 1;
    }
    close(fd);
    out_fd = open(path, O_WRONLY | O_CREAT | O_APPEND, 0644);
    if (out_fd < 0) {
        return 1;
    }
    emit(); /* startup value, printed before the snapshot */
    signal(SIGUSR1, on_signal);
    for (;;) {
        pause();
    }
}
