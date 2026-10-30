// Host-side services for scripts/tests/vsock.
//
// These processes implement the host end of Firecracker's vsock UDS protocol
// and are deliberately separate processes (not Python threads) so control
// latency measurements are not distorted by the GIL.
//
// Modes:
//   sink <uds_path> <expected_bytes>
//       Accept one guest-initiated connection, drain it to EOF, then write
//       "bye" and half-close (exercises host->guest half-close on the same
//       connection). Prints SINK bytes=.. elapsed_ns=..
//   echo <uds_path> <connections>
//       Accept N guest-initiated connections, echo every byte. Prints
//       ECHO conns=.. once all connections have closed.
//   ingress <fc_uds> <guest_port> <bytes> [prefix]
//       Connect to the Firecracker device socket, CONNECT to guest_port, send
//       an optional command prefix, then bytes; measure the write, half-close,
//       drain the response. Prints INGRESS.
//   latency <fc_uds> <guest_port> <samples> [warmup]
//       1-byte request/response round trips over one connection; prints
//       LAT p50_ns=.. p99_ns=.. min_ns=.. max_ns=..
//   conncheck <fc_uds> <guest_port> <connections>
//       N concurrent connections, each a one-line round trip. Prints
//       CONNCHECK ok=.. fail=..

#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/types.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#define CHUNK (1u << 20)

static uint64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

static void say(const char *fmt, ...) {
    char buffer[512];
    va_list args;
    va_start(args, fmt);
    int length = vsnprintf(buffer, sizeof buffer, fmt, args);
    va_end(args);
    if (length <= 0) {
        return;
    }
    size_t written = 0;
    while (written < (size_t)length) {
        ssize_t result = write(1, buffer + written, (size_t)length - written);
        if (result <= 0) {
            return;
        }
        written += (size_t)result;
    }
}

static int write_all(int fd, const void *data, size_t length) {
    const char *bytes = data;
    size_t offset = 0;
    while (offset < length) {
        ssize_t result = send(fd, bytes + offset, length - offset, MSG_NOSIGNAL);
        if (result < 0) {
            if (errno == EINTR) {
                continue;
            }
            return -1;
        }
        if (result == 0) {
            return -1;
        }
        offset += (size_t)result;
    }
    return 0;
}

static ssize_t read_upto(int fd, void *data, size_t length) {
    char *bytes = data;
    size_t offset = 0;
    while (offset < length) {
        ssize_t result = recv(fd, bytes + offset, length - offset, 0);
        if (result < 0) {
            if (errno == EINTR) {
                continue;
            }
            return -1;
        }
        if (result == 0) {
            break;
        }
        offset += (size_t)result;
    }
    return (ssize_t)offset;
}

static void set_timeout(int fd, int seconds) {
    struct timeval timeout = {.tv_sec = seconds, .tv_usec = 0};
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof timeout);
    setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &timeout, sizeof timeout);
}

static int unix_listen(const char *path) {
    unlink(path);
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) {
        return -1;
    }
    struct sockaddr_un address;
    memset(&address, 0, sizeof address);
    address.sun_family = AF_UNIX;
    snprintf(address.sun_path, sizeof address.sun_path, "%s", path);
    if (bind(fd, (struct sockaddr *)&address, sizeof address) != 0 || listen(fd, 512) != 0) {
        close(fd);
        return -1;
    }
    chmod(path, 0666);
    return fd;
}

static int fc_connect(const char *uds, unsigned port) {
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) {
        return -1;
    }
    struct sockaddr_un address;
    memset(&address, 0, sizeof address);
    address.sun_family = AF_UNIX;
    snprintf(address.sun_path, sizeof address.sun_path, "%s", uds);
    // A burst of connects can fill Firecracker's UDS accept backlog; AF_UNIX
    // then returns EAGAIN even for blocking sockets. Retry like the broker's
    // connect path does instead of treating it as a hard failure.
    uint64_t deadline = now_ns() + 30ULL * 1000000000ULL;
    for (;;) {
        if (connect(fd, (struct sockaddr *)&address, sizeof address) == 0) {
            break;
        }
        if (errno == EINTR) {
            continue;
        }
        if ((errno == EAGAIN || errno == EWOULDBLOCK) && now_ns() < deadline) {
            struct timespec pause = {.tv_sec = 0, .tv_nsec = 1000000};
            nanosleep(&pause, NULL);
            continue;
        }
        close(fd);
        return -1;
    }
    char request[64];
    int length = snprintf(request, sizeof request, "CONNECT %u\n", port);
    if (write_all(fd, request, (size_t)length) != 0) {
        close(fd);
        return -1;
    }
    char ack[64];
    size_t got = 0;
    for (;;) {
        if (got + 1 >= sizeof ack) {
            close(fd);
            return -1;
        }
        ssize_t read = recv(fd, ack + got, 1, 0);
        if (read <= 0) {
            close(fd);
            return -1;
        }
        if (ack[got++] == '\n') {
            break;
        }
    }
    if (got < 4 || memcmp(ack, "OK ", 3) != 0) {
        close(fd);
        return -1;
    }
    return fd;
}

// Reads exactly `expected` bytes (or until EOF when expected is 0), returning
// the byte count and the time between the first and last byte. Completion is
// length-delimited on purpose: Firecracker 1.15 does not surface a guest-side
// shutdown(SHUT_WR) as EOF on this host socket, so an EOF-driven benchmark
// would stall.
static uint64_t drain_expected(int fd, uint64_t expected, uint64_t *elapsed_ns) {
    char *buffer = malloc(CHUNK);
    if (!buffer) {
        *elapsed_ns = 0;
        return 0;
    }
    uint64_t total = 0;
    uint64_t started = 0;
    for (;;) {
        if (expected != 0 && total >= expected) {
            break;
        }
        size_t want = expected != 0 && expected - total < CHUNK ? (size_t)(expected - total) : CHUNK;
        ssize_t read = recv(fd, buffer, want, 0);
        if (read < 0) {
            if (errno == EINTR) {
                continue;
            }
            break;
        }
        if (read == 0) {
            break;
        }
        if (started == 0) {
            started = now_ns();
        }
        total += (uint64_t)read;
    }
    free(buffer);
    *elapsed_ns = started ? now_ns() - started : 0;
    return total;
}

static int finish_sink(int fd, uint64_t expected) {
    set_timeout(fd, 120);
    uint64_t elapsed = 0;
    uint64_t total = drain_expected(fd, expected, &elapsed);
    // Writing "bye" also proves the host->guest direction still carries data
    // after the guest half-closed.
    write_all(fd, "bye", 3);
    shutdown(fd, SHUT_WR);
    close(fd);
    say("SINK bytes=%llu elapsed_ns=%llu\n", (unsigned long long)total,
        (unsigned long long)elapsed);
    if (expected != 0 && total != expected) {
        say("ERROR sink expected %llu bytes, got %llu\n", (unsigned long long)expected,
            (unsigned long long)total);
        return 2;
    }
    return 0;
}

static int sink_mode(const char *path, uint64_t expected) {
    int listener = unix_listen(path);
    if (listener < 0) {
        say("ERROR listen %s: %s\n", path, strerror(errno));
        return 1;
    }
    say("READY\n");
    int fd = accept(listener, NULL, NULL);
    close(listener);
    if (fd < 0) {
        say("ERROR accept: %s\n", strerror(errno));
        return 1;
    }
    return finish_sink(fd, expected);
}

static int tcp_sink(const char *ip, unsigned port, uint64_t expected) {
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    if (listener < 0) {
        say("ERROR tcp socket: %s\n", strerror(errno));
        return 1;
    }
    int one = 1;
    setsockopt(listener, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    struct sockaddr_in address;
    memset(&address, 0, sizeof address);
    address.sin_family = AF_INET;
    address.sin_port = htons((uint16_t)port);
    if (inet_pton(AF_INET, ip, &address.sin_addr) != 1 ||
        bind(listener, (struct sockaddr *)&address, sizeof address) != 0 ||
        listen(listener, 128) != 0) {
        say("ERROR tcp bind %s:%u: %s\n", ip, port, strerror(errno));
        close(listener);
        return 1;
    }
    say("READY\n");
    int fd = accept(listener, NULL, NULL);
    close(listener);
    if (fd < 0) {
        say("ERROR accept: %s\n", strerror(errno));
        return 1;
    }
    return finish_sink(fd, expected);
}

struct echo_state {
    int fd;
    int ok;
};

static void *echo_connection(void *argument) {
    struct echo_state *state = argument;
    set_timeout(state->fd, 30);
    // One byte per connection, then close: Firecracker does not propagate a
    // guest-side shutdown to this host socket, so waiting for EOF would hang.
    char byte;
    if (recv(state->fd, &byte, 1, 0) == 1 && write_all(state->fd, &byte, 1) == 0) {
        state->ok = 1;
    }
    close(state->fd);
    return NULL;
}

static int echo_mode(const char *path, int connections) {
    int listener = unix_listen(path);
    if (listener < 0) {
        say("ERROR listen %s: %s\n", path, strerror(errno));
        return 1;
    }
    say("READY\n");
    struct echo_state *states = calloc((size_t)connections, sizeof *states);
    pthread_t *threads = calloc((size_t)connections, sizeof *threads);
    int accepted = 0;
    for (int index = 0; index < connections; index++) {
        int fd = accept(listener, NULL, NULL);
        if (fd < 0) {
            say("ERROR accept: %s\n", strerror(errno));
            break;
        }
        states[index].fd = fd;
        pthread_create(&threads[index], NULL, echo_connection, &states[index]);
        accepted++;
    }
    close(listener);
    for (int index = 0; index < accepted; index++) {
        pthread_join(threads[index], NULL);
    }
    int ok = 0;
    for (int index = 0; index < accepted; index++) {
        ok += states[index].ok;
    }
    free(threads);
    free(states);
    say("ECHO conns=%d ok=%d\n", accepted, ok);
    return accepted == connections ? 0 : 2;
}

// Accepts N guest-initiated connections, echoes one byte on each, and keeps
// every accepted fd open forever. Models a keepalive upstream that never
// observes the guest's close, which is what Firecracker does today.
static int hold_mode(const char *path, int connections) {
    if (connections <= 0 || connections > 64) {
        say("ERROR hold connections\n");
        return 2;
    }
    int listener = unix_listen(path);
    if (listener < 0) {
        say("ERROR listen %s: %s\n", path, strerror(errno));
        return 1;
    }
    say("READY\n");
    int accepted = 0;
    for (int index = 0; index < connections; index++) {
        int fd = accept(listener, NULL, NULL);
        if (fd < 0) {
            break;
        }
        set_timeout(fd, 30);
        char byte;
        if (recv(fd, &byte, 1, 0) == 1) {
            write_all(fd, &byte, 1);
        }
        accepted++;
        // Deliberately not closed: keep the connection open until SIGTERM.
    }
    close(listener);
    say("HOLD conns=%d\n", accepted);
    for (;;) {
        pause();
    }
}

// Accepts guest connections until <settle_ms> passes with no new one, echoes
// one byte per connection, and holds them open. Unlike `echo`, this accepts an
// unbounded number (up to the hard cap) so it is a real oracle for the relay's
// --max-conns shedding: a broken cap is visible as an extra accept.
static int shed_accept_mode(const char *path, int limit, int settle_ms) {
    int listener = unix_listen(path);
    if (listener < 0) {
        say("ERROR listen %s: %s\n", path, strerror(errno));
        return 1;
    }
    int flags = fcntl(listener, F_GETFL, 0);
    if (flags < 0 || fcntl(listener, F_SETFL, flags | O_NONBLOCK) != 0) {
        say("ERROR nonblocking listener: %s\n", strerror(errno));
        return 1;
    }
    say("READY\n");
    int accepted = 0;
    int held[128];
    uint64_t deadline = now_ns() + 20ULL * 1000000000ULL;
    while (now_ns() < deadline) {
        struct pollfd descriptor = {.fd = listener, .events = POLLIN};
        int ready = poll(&descriptor, 1, settle_ms);
        if (ready == 0) {
            break;
        }
        if (ready < 0) {
            if (errno == EINTR) {
                continue;
            }
            break;
        }
        int fd = accept(listener, NULL, NULL);
        if (fd < 0) {
            if (errno == EAGAIN || errno == EINTR) {
                continue;
            }
            break;
        }
        set_timeout(fd, 30);
        char byte;
        if (recv(fd, &byte, 1, 0) == 1) {
            write_all(fd, &byte, 1);
        }
        if (accepted < (int)(sizeof held / sizeof held[0])) {
            held[accepted] = fd;
        }
        accepted++;
    }
    close(listener);
    (void)held;
    say("SHED_ACCEPTED n=%d limit=%d\n", accepted, limit);
    for (;;) {
        pause();
    }
}

// Moves `bytes` over an established connection, optionally waits for the
// guest's length-delimited reply, and reports the write-elapsed throughput.
static int ingress_on_fd(int fd, uint64_t bytes, const char *prefix, int expect_response) {
    set_timeout(fd, 120);
    if (prefix && prefix[0] != '\0') {
        if (write_all(fd, prefix, strlen(prefix)) != 0) {
            say("ERROR prefix write\n");
            return 1;
        }
    }
    char *buffer = malloc(CHUNK);
    memset(buffer, 'C', CHUNK);
    uint64_t started = now_ns();
    uint64_t sent = 0;
    while (sent < bytes) {
        size_t want = bytes - sent < CHUNK ? (size_t)(bytes - sent) : CHUNK;
        if (write_all(fd, buffer, want) != 0) {
            break;
        }
        sent += want;
    }
    uint64_t elapsed = now_ns() - started;
    free(buffer);
    uint64_t response = 0;
    if (expect_response) {
        // The guest replies only after draining exactly `bytes`; reading the
        // reply proves the whole transfer was delivered. No shutdown here:
        // Firecracker tears the connection down on a one-sided shutdown.
        char reply[128];
        while (response + 1 < sizeof reply) {
            ssize_t read = recv(fd, reply + response, 1, 0);
            if (read <= 0) {
                break;
            }
            if (reply[response++] == '\n') {
                break;
            }
        }
    } else {
        shutdown(fd, SHUT_WR);
        char tail[65536];
        ssize_t read;
        while ((read = recv(fd, tail, sizeof tail, 0)) > 0) {
            response += (uint64_t)read;
        }
    }
    say("INGRESS bytes=%llu elapsed_ns=%llu resp=%llu\n", (unsigned long long)sent,
        (unsigned long long)elapsed, (unsigned long long)response);
    return sent == bytes ? 0 : 2;
}

static int ingress_mode(const char *uds, unsigned port, uint64_t bytes, const char *prefix,
                        int expect_response) {
    int fd = fc_connect(uds, port);
    if (fd < 0) {
        say("ERROR fc_connect %s:%u: %s\n", uds, port, strerror(errno));
        return 1;
    }
    int status = ingress_on_fd(fd, bytes, prefix, expect_response);
    close(fd);
    return status;
}

static int tcp_ingress(const char *ip, unsigned port, uint64_t bytes, const char *prefix,
                       int expect_response) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) {
        say("ERROR tcp socket: %s\n", strerror(errno));
        return 1;
    }
    struct sockaddr_in address;
    memset(&address, 0, sizeof address);
    address.sin_family = AF_INET;
    address.sin_port = htons((uint16_t)port);
    if (inet_pton(AF_INET, ip, &address.sin_addr) != 1 ||
        connect(fd, (struct sockaddr *)&address, sizeof address) != 0) {
        say("ERROR tcp connect %s:%u: %s\n", ip, port, strerror(errno));
        close(fd);
        return 1;
    }
    int status = ingress_on_fd(fd, bytes, prefix, expect_response);
    close(fd);
    return status;
}

static int compare_u64(const void *left, const void *right) {
    uint64_t a = *(const uint64_t *)left;
    uint64_t b = *(const uint64_t *)right;
    return a < b ? -1 : (a > b ? 1 : 0);
}

static int latency_mode(const char *uds, unsigned port, int samples, int warmup) {
    int fd = fc_connect(uds, port);
    if (fd < 0) {
        say("ERROR fc_connect %s:%u: %s\n", uds, port, strerror(errno));
        return 1;
    }
    set_timeout(fd, 30);
    char reply[5];
    for (int index = 0; index < warmup; index++) {
        if (write_all(fd, "ping\n", 5) != 0 || read_upto(fd, reply, 5) != 5) {
            say("ERROR warmup\n");
            close(fd);
            return 1;
        }
    }
    uint64_t *latencies = calloc((size_t)samples, sizeof *latencies);
    int recorded = 0;
    for (int index = 0; index < samples; index++) {
        uint64_t started = now_ns();
        if (write_all(fd, "ping\n", 5) != 0) {
            break;
        }
        if (read_upto(fd, reply, 5) != 5) {
            break;
        }
        if (memcmp(reply, "pong\n", 5) != 0) {
            break;
        }
        latencies[recorded++] = now_ns() - started;
    }
    close(fd);
    if (recorded == 0) {
        say("ERROR latency no samples\n");
        free(latencies);
        return 1;
    }
    qsort(latencies, (size_t)recorded, sizeof *latencies, compare_u64);
    uint64_t p50 = latencies[(size_t)recorded / 2];
    size_t p99_index = ((size_t)recorded * 99) / 100;
    if (p99_index >= (size_t)recorded) {
        p99_index = (size_t)recorded - 1;
    }
    uint64_t p99 = latencies[p99_index];
    say("LAT p50_ns=%llu p99_ns=%llu min_ns=%llu max_ns=%llu samples=%d\n",
        (unsigned long long)p50, (unsigned long long)p99,
        (unsigned long long)latencies[0], (unsigned long long)latencies[recorded - 1],
        recorded);
    free(latencies);
    return 0;
}

struct check_shared {
    pthread_barrier_t start;
    pthread_barrier_t established;
    pthread_mutex_t lock;
    int active;
    int peak;
};

struct check_state {
    const char *uds;
    unsigned port;
    int ok;
    struct check_shared *shared;
};

static void *check_connection(void *argument) {
    struct check_state *state = argument;
    struct check_shared *shared = state->shared;
    // All workers connect together so the test really exercises the
    // simultaneous burst and not a slow sequential ramp.
    pthread_barrier_wait(&shared->start);
    int fd = fc_connect(state->uds, state->port);
    if (fd < 0) {
        // Still meet at the establishment barrier so the others release.
        pthread_barrier_wait(&shared->established);
        return NULL;
    }
    set_timeout(fd, 30);
    pthread_mutex_lock(&shared->lock);
    shared->active++;
    if (shared->active > shared->peak) {
        shared->peak = shared->active;
    }
    pthread_mutex_unlock(&shared->lock);
    // Hold the connection until the full requested population is established.
    pthread_barrier_wait(&shared->established);
    char reply[5];
    if (write_all(fd, "ping\n", 5) == 0 && read_upto(fd, reply, 5) == 5 &&
        memcmp(reply, "pong\n", 5) == 0) {
        state->ok = 1;
    }
    close(fd);
    pthread_mutex_lock(&shared->lock);
    shared->active--;
    pthread_mutex_unlock(&shared->lock);
    return NULL;
}

static int conncheck_mode(const char *uds, unsigned port, int connections) {
    struct check_state *states = calloc((size_t)connections, sizeof *states);
    pthread_t *threads = calloc((size_t)connections, sizeof *threads);
    struct check_shared shared;
    memset(&shared, 0, sizeof shared);
    pthread_mutex_init(&shared.lock, NULL);
    if (pthread_barrier_init(&shared.start, NULL, (unsigned)connections) != 0 ||
        pthread_barrier_init(&shared.established, NULL, (unsigned)connections) != 0) {
        say("ERROR pthread_barrier_init\n");
        return 1;
    }
    for (int index = 0; index < connections; index++) {
        states[index].uds = uds;
        states[index].port = port;
        states[index].shared = &shared;
        if (pthread_create(&threads[index], NULL, check_connection, &states[index]) != 0) {
            say("ERROR pthread_create\n");
            return 1;
        }
    }
    int ok = 0;
    for (int index = 0; index < connections; index++) {
        pthread_join(threads[index], NULL);
        ok += states[index].ok;
    }
    pthread_barrier_destroy(&shared.start);
    pthread_barrier_destroy(&shared.established);
    pthread_mutex_destroy(&shared.lock);
    free(threads);
    free(states);
    say("CONNCHECK ok=%d fail=%d peak=%d target=%d\n", ok, connections - ok,
        shared.peak, connections);
    return (ok == connections && shared.peak == connections) ? 0 : 2;
}

int main(int argc, char **argv) {
    if (argc < 2) {
        say("usage: hostsvc <sink|echo|ingress|latency|conncheck> ...\n");
        return 2;
    }
    if (strcmp(argv[1], "sink") == 0 && argc == 4) {
        return sink_mode(argv[2], strtoull(argv[3], NULL, 10));
    }
    if (strcmp(argv[1], "tcp-sink") == 0 && argc == 5) {
        return tcp_sink(argv[2], (unsigned)atoi(argv[3]), strtoull(argv[4], NULL, 10));
    }
    if (strcmp(argv[1], "tcp-ingress") == 0 && argc >= 5) {
        return tcp_ingress(argv[2], (unsigned)atoi(argv[3]), strtoull(argv[4], NULL, 10),
                           argc >= 6 ? argv[5] : "", argc >= 7 ? atoi(argv[6]) : 0);
    }
    if (strcmp(argv[1], "echo") == 0 && argc == 4) {
        return echo_mode(argv[2], atoi(argv[3]));
    }
    if (strcmp(argv[1], "hold") == 0 && argc == 4) {
        return hold_mode(argv[2], atoi(argv[3]));
    }
    if (strcmp(argv[1], "shed-accept") == 0 && argc == 5) {
        return shed_accept_mode(argv[2], atoi(argv[3]), atoi(argv[4]));
    }
    if (strcmp(argv[1], "ingress") == 0 && argc >= 5) {
        return ingress_mode(argv[2], (unsigned)atoi(argv[3]),
                             strtoull(argv[4], NULL, 10), argc >= 6 ? argv[5] : "",
                             argc >= 7 ? atoi(argv[6]) : 0);
    }
    if (strcmp(argv[1], "latency") == 0 && argc >= 5) {
        int warmup = argc >= 6 ? atoi(argv[5]) : 0;
        return latency_mode(argv[2], (unsigned)atoi(argv[3]), atoi(argv[4]), warmup);
    }
    if (strcmp(argv[1], "conncheck") == 0 && argc == 5) {
        return conncheck_mode(argv[2], (unsigned)atoi(argv[3]), atoi(argv[4]));
    }
    say("ERROR bad arguments\n");
    return 2;
}
