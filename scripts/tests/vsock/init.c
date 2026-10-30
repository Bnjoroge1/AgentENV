// Guest init + relay test agent for scripts/tests/vsock.
//
// Runs as PID 1 in a minimal Firecracker guest, starts the real
// aenv-vsock-relay processes and exposes a small line-oriented control
// service on 127.0.0.1:22 (reached through the relay's --serve 5004 mapping)
// plus a raw AF_VSOCK listener on 5100 used as the un-relayed baseline.
//
// Everything is deliberately stdlib + pthreads so the guest rootfs only needs
// this binary and the relay.

#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/vm_sockets.h>
#include <net/if.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#define CONTROL_PORT 22
#define RAW_VSOCK_PORT 5100
#define RELAY_PATH "/agentenv/aenv-vsock-relay"
#define GIT_SOCKET "/run/aenv/host/git.sock"
#define SHED_SOCKET "/run/aenv/host/shed.sock"
#define IDLE_SOCKET "/run/aenv/host/idle.sock"
#define SLOT_SOCKET "/run/aenv/host/slot.sock"
#define CHUNK (1u << 20)
#define LINE_MAX 256

static int out_fd = 1;
static pthread_mutex_t out_lock = PTHREAD_MUTEX_INITIALIZER;
static pid_t relay_pids[4];

static void spawn_detached(void *(*function)(void *), void *argument);

static void say(const char *fmt, ...) {
    char buffer[512];
    va_list args;
    va_start(args, fmt);
    int length = vsnprintf(buffer, sizeof buffer, fmt, args);
    va_end(args);
    if (length <= 0) {
        return;
    }
    pthread_mutex_lock(&out_lock);
    size_t written = 0;
    while (written < (size_t)length) {
        ssize_t result = write(out_fd, buffer + written, (size_t)length - written);
        if (result <= 0) {
            break;
        }
        written += (size_t)result;
    }
    pthread_mutex_unlock(&out_lock);
}

static uint64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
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

static int read_line(int fd, char *buffer, size_t capacity) {
    size_t length = 0;
    for (;;) {
        char byte;
        ssize_t result = recv(fd, &byte, 1, 0);
        if (result < 0) {
            if (errno == EINTR) {
                continue;
            }
            return -1;
        }
        if (result == 0) {
            return length == 0 ? -1 : (int)length;
        }
        if (byte == '\n') {
            buffer[length] = '\0';
            return (int)length;
        }
        if (length + 1 >= capacity) {
            return -1;
        }
        buffer[length++] = byte;
    }
}

static int tcp_listen_control(unsigned port) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) {
        return -1;
    }
    int one = 1;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    struct sockaddr_in address;
    memset(&address, 0, sizeof address);
    address.sin_family = AF_INET;
    // Reachable over the optional tap (TCP comparison) and over the relay's
    // guest-loopback mapping on 127.0.0.1.
    address.sin_addr.s_addr = htonl(INADDR_ANY);
    address.sin_port = htons((uint16_t)port);
    if (bind(fd, (struct sockaddr *)&address, sizeof address) != 0 || listen(fd, 1024) != 0) {
        close(fd);
        return -1;
    }
    return fd;
}

static int vsock_listen_any(unsigned port) {
    int fd = socket(AF_VSOCK, SOCK_STREAM, 0);
    if (fd < 0) {
        return -1;
    }
    struct sockaddr_vm address;
    memset(&address, 0, sizeof address);
    address.svm_family = AF_VSOCK;
    address.svm_cid = VMADDR_CID_ANY;
    address.svm_port = port;
    if (bind(fd, (struct sockaddr *)&address, sizeof address) != 0 || listen(fd, 128) != 0) {
        close(fd);
        return -1;
    }
    return fd;
}

static int vsock_connect(unsigned port) {
    int fd = socket(AF_VSOCK, SOCK_STREAM, 0);
    if (fd < 0) {
        return -1;
    }
    struct sockaddr_vm address;
    memset(&address, 0, sizeof address);
    address.svm_family = AF_VSOCK;
    address.svm_cid = VMADDR_CID_HOST;
    address.svm_port = port;
    if (connect(fd, (struct sockaddr *)&address, sizeof address) != 0) {
        close(fd);
        return -1;
    }
    return fd;
}

static int unix_connect(const char *path) {
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) {
        return -1;
    }
    struct sockaddr_un address;
    memset(&address, 0, sizeof address);
    address.sun_family = AF_UNIX;
    snprintf(address.sun_path, sizeof address.sun_path, "%s", path);
    if (connect(fd, (struct sockaddr *)&address, sizeof address) != 0) {
        close(fd);
        return -1;
    }
    return fd;
}

static void *drain_connection(void *argument) {
    int fd = (int)(intptr_t)argument;
    char *buffer = malloc(1 << 16);
    uint64_t total = 0;
    if (buffer) {
        for (;;) {
            ssize_t read = recv(fd, buffer, 1 << 16, 0);
            if (read <= 0) {
                break;
            }
            total += (uint64_t)read;
        }
        free(buffer);
    }
    close(fd);
    say("RAW_RECV bytes=%llu\n", (unsigned long long)total);
    return NULL;
}

// Raw listener 5101: drains until EOF, records that the guest observed the
// host half-close, then attempts a reply. Firecracker 1.15 tears the guest
// direction down on a host shutdown, so the reply may not reach the host; the
// serial line is the authoritative signal for this probe.
static void *raw_eof_connection(void *argument) {
    int fd = (int)(intptr_t)argument;
    char *buffer = malloc(1 << 16);
    uint64_t total = 0;
    int clean_eof = 0;
    if (buffer) {
        for (;;) {
            ssize_t read = recv(fd, buffer, 1 << 16, 0);
            if (read == 0) {
                clean_eof = 1;
                break;
            }
            if (read < 0) {
                if (errno == EINTR) {
                    continue;
                }
                say("RAW_EOF_ERROR errno=%d\n", errno);
                close(fd);
                free(buffer);
                return NULL;
            }
            total += (uint64_t)read;
        }
        free(buffer);
    }
    if (!clean_eof) {
        say("RAW_EOF_NOT_CLEAN\n");
        close(fd);
        return NULL;
    }
    say("RAW_EOF bytes=%llu\n", (unsigned long long)total);
    char line[64];
    int length = snprintf(line, sizeof line, "eof:%llu\n", (unsigned long long)total);
    write_all(fd, line, (size_t)length);
    close(fd);
    return NULL;
}

// Opens AF_VSOCK connections to the host port as fast as the kernel allows,
// never closing them until the hold period ends. Models a hostile guest
// flooding a host service; the host-side policy decides how to shed.
static void flood(int control, unsigned port, uint64_t duration_ms) {
    enum { FLOOD_MAX = 40000 };
    int *fds = calloc(FLOOD_MAX, sizeof *fds);
    if (!fds) {
        write_all(control, "flood err\n", 10);
        return;
    }
    int opened = 0;
    int failed = 0;
    uint64_t deadline = now_ns() + duration_ms * 1000000ULL;
    while (now_ns() < deadline && opened < FLOOD_MAX) {
        int fd = socket(AF_VSOCK, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
        if (fd < 0) {
            failed++;
            break;
        }
        struct sockaddr_vm address;
        memset(&address, 0, sizeof address);
        address.svm_family = AF_VSOCK;
        address.svm_cid = VMADDR_CID_HOST;
        address.svm_port = port;
        int rc = connect(fd, (struct sockaddr *)&address, sizeof address);
        if (rc != 0 && errno == EINPROGRESS) {
            struct pollfd descriptor = {.fd = fd, .events = POLLOUT};
            int ready = poll(&descriptor, 1, 200);
            int error = 0;
            socklen_t length = sizeof error;
            if (ready <= 0 || getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &length) != 0) {
                error = ready == 0 ? ETIMEDOUT : errno;
            }
            rc = error == 0 ? 0 : -1;
        }
        if (rc != 0) {
            close(fd);
            failed++;
            usleep(2000);
            continue;
        }
        fds[opened++] = fd;
    }
    uint64_t hold_started = now_ns();
    usleep(1000000);
    for (int index = 0; index < opened; index++) {
        close(fds[index]);
    }
    free(fds);
    char line[128];
    int length = snprintf(line, sizeof line, "flood opened=%d failed=%d hold_ms=%llu\n", opened,
                          failed, (unsigned long long)((now_ns() - hold_started) / 1000000ULL));
    write_all(control, line, (size_t)length);
}

static void *raw_eof_accept_loop(void *argument) {
    (void)argument;
    int listener = vsock_listen_any(5101);
    if (listener < 0) {
        say("RAW_EOF_LISTEN_FAILED errno=%d\n", errno);
        return NULL;
    }
    say("RAW_EOF_READY port=5101\n");
    for (;;) {
        int fd = accept(listener, NULL, NULL);
        if (fd < 0) {
            if (errno == EINTR) {
                continue;
            }
            usleep(10000);
            continue;
        }
        spawn_detached(raw_eof_connection, (void *)(intptr_t)fd);
    }
}

static void *raw_echo_connection(void *argument) {
    int fd = (int)(intptr_t)argument;
    char buffer[65536];
    for (;;) {
        ssize_t read = recv(fd, buffer, sizeof buffer, 0);
        if (read <= 0) {
            break;
        }
        if (write_all(fd, buffer, (size_t)read) != 0) {
            break;
        }
    }
    close(fd);
    return NULL;
}

static void *raw_echo_accept_loop(void *argument) {
    (void)argument;
    int listener = vsock_listen_any(5102);
    if (listener < 0) {
        say("RAW_ECHO_LISTEN_FAILED errno=%d\n", errno);
        return NULL;
    }
    say("RAW_ECHO_READY port=5102\n");
    for (;;) {
        int fd = accept(listener, NULL, NULL);
        if (fd < 0) {
            if (errno == EINTR) {
                continue;
            }
            usleep(10000);
            continue;
        }
        spawn_detached(raw_echo_connection, (void *)(intptr_t)fd);
    }
}

static void *raw_accept_loop(void *argument) {
    (void)argument;
    int listener = vsock_listen_any(RAW_VSOCK_PORT);
    if (listener < 0) {
        say("RAW_LISTEN_FAILED errno=%d\n", errno);
        return NULL;
    }
    say("RAW_READY port=%d\n", RAW_VSOCK_PORT);
    for (;;) {
        int fd = accept(listener, NULL, NULL);
        if (fd < 0) {
            if (errno == EINTR) {
                continue;
            }
            usleep(10000);
            continue;
        }
        pthread_t thread;
        pthread_attr_t attributes;
        pthread_attr_init(&attributes);
        pthread_attr_setdetachstate(&attributes, PTHREAD_CREATE_DETACHED);
        pthread_attr_setstacksize(&attributes, 256 * 1024);
        pthread_create(&thread, &attributes, drain_connection, (void *)(intptr_t)fd);
        pthread_attr_destroy(&attributes);
    }
}

static uint64_t drain_bytes(int fd, uint64_t bytes) {
    char *buffer = malloc(CHUNK);
    if (!buffer) {
        return 0;
    }
    uint64_t total = 0;
    while (total < bytes) {
        size_t want = bytes - total < CHUNK ? (size_t)(bytes - total) : CHUNK;
        ssize_t read = recv(fd, buffer, want, 0);
        if (read <= 0) {
            break;
        }
        total += (uint64_t)read;
    }
    free(buffer);
    return total;
}

static void bulk_send(int control, const char *path, uint64_t bytes) {
    int fd = unix_connect(path);
    if (fd < 0) {
        write_all(control, "bulk-send-err connect\n", 22);
        return;
    }
    say("BULK_CONNECTED %s\n", path);
    char *buffer = malloc(CHUNK);
    memset(buffer, 'A', CHUNK);
    uint64_t started = now_ns();
    uint64_t sent = 0;
    int failed = 0;
    while (sent < bytes) {
        size_t want = bytes - sent < CHUNK ? (size_t)(bytes - sent) : CHUNK;
        if (write_all(fd, buffer, want) != 0) {
            failed = 1;
            break;
        }
        sent += want;
    }
    say("BULK_SENT sent=%llu failed=%d\n", (unsigned long long)sent, failed);
    // Do not shutdown(SHUT_WR) here: Firecracker 1.15 tears down the whole
    // vsock connection on a one-sided shutdown, so the host's acknowledgement
    // would be lost. The host writes "bye" after receiving the expected byte
    // count, which is the length-delimited completion signal.
    struct timeval timeout = {.tv_sec = 60, .tv_usec = 0};
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof timeout);
    uint64_t response = 0;
    char byte;
    while (response < 3) {
        if (recv(fd, &byte, 1, 0) != 1) {
            break;
        }
        response++;
    }
    say("BULK_RESP resp=%llu\n", (unsigned long long)response);
    uint64_t elapsed = now_ns() - started;
    close(fd);
    free(buffer);
    char line[128];
    int length = snprintf(line, sizeof line, "bulk-send %s sent=%llu resp=%llu ns=%llu\n",
                          failed ? "err" : "ok", (unsigned long long)sent,
                          (unsigned long long)response, (unsigned long long)elapsed);
    write_all(control, line, (size_t)length);
}

static int tcp_connect_ip(const char *ip, unsigned port) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) {
        return -1;
    }
    struct sockaddr_in address;
    memset(&address, 0, sizeof address);
    address.sin_family = AF_INET;
    address.sin_port = htons((uint16_t)port);
    if (inet_pton(AF_INET, ip, &address.sin_addr) != 1 ||
        connect(fd, (struct sockaddr *)&address, sizeof address) != 0) {
        close(fd);
        return -1;
    }
    return fd;
}

// Sends N bytes over a plain TCP connection (the optional TCP baseline). The
// host sink is length-delimited and answers with "bye".
static void tcp_send(int control, const char *ip, unsigned port, uint64_t bytes) {
    int fd = tcp_connect_ip(ip, port);
    if (fd < 0) {
        write_all(control, "tcp-send-err connect\n", 21);
        return;
    }
    char *buffer = malloc(CHUNK);
    memset(buffer, 'T', CHUNK);
    uint64_t started = now_ns();
    uint64_t sent = 0;
    int failed = 0;
    while (sent < bytes) {
        size_t want = bytes - sent < CHUNK ? (size_t)(bytes - sent) : CHUNK;
        if (write_all(fd, buffer, want) != 0) {
            failed = 1;
            break;
        }
        sent += want;
    }
    struct timeval timeout = {.tv_sec = 60, .tv_usec = 0};
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof timeout);
    uint64_t response = 0;
    char byte;
    while (response < 3) {
        if (recv(fd, &byte, 1, 0) != 1) {
            break;
        }
        response++;
    }
    uint64_t elapsed = now_ns() - started;
    close(fd);
    free(buffer);
    char line[128];
    int length = snprintf(line, sizeof line, "tcp-send %s sent=%llu resp=%llu ns=%llu\n",
                          failed ? "err" : "ok", (unsigned long long)sent,
                          (unsigned long long)response, (unsigned long long)elapsed);
    write_all(control, line, (size_t)length);
}

static void raw_send(int control, unsigned port, uint64_t bytes) {
    int fd = vsock_connect(port);
    if (fd < 0) {
        write_all(control, "raw-send-err connect\n", 21);
        return;
    }
    char *buffer = malloc(CHUNK);
    memset(buffer, 'B', CHUNK);
    uint64_t started = now_ns();
    uint64_t sent = 0;
    int failed = 0;
    while (sent < bytes) {
        size_t want = bytes - sent < CHUNK ? (size_t)(bytes - sent) : CHUNK;
        if (write_all(fd, buffer, want) != 0) {
            failed = 1;
            break;
        }
        sent += want;
    }
    shutdown(fd, SHUT_WR);
    struct timeval timeout = {.tv_sec = 30, .tv_usec = 0};
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof timeout);
    char byte;
    while (recv(fd, &byte, 1, 0) == 1) {
    }
    uint64_t elapsed = now_ns() - started;
    close(fd);
    free(buffer);
    char line[128];
    int length = snprintf(line, sizeof line, "raw-send %s sent=%llu ns=%llu\n",
                          failed ? "err" : "ok", (unsigned long long)sent,
                          (unsigned long long)elapsed);
    write_all(control, line, (size_t)length);
}

static void connect_many(int control, const char *path, int count) {
    if (count <= 0 || count > 256) {
        write_all(control, "connect-many err\n", 17);
        return;
    }
    int *fds = calloc((size_t)count, sizeof *fds);
    int ok = 0;
    int shed = 0;
    for (int index = 0; index < count; index++) {
        int fd = unix_connect(path);
        if (fd < 0) {
            shed++;
            fds[index] = -1;
            continue;
        }
        struct timeval timeout = {.tv_sec = 3, .tv_usec = 0};
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof timeout);
        char marker = 'x';
        if (write_all(fd, &marker, 1) == 0) {
            char reply;
            ssize_t read = recv(fd, &reply, 1, 0);
            if (read == 1) {
                ok++;
            } else {
                shed++;
            }
        } else {
            shed++;
        }
        fds[index] = fd;
    }
    usleep(200000);
    for (int index = 0; index < count; index++) {
        if (fds[index] >= 0) {
            close(fds[index]);
        }
    }
    free(fds);
    char line[96];
    int length = snprintf(line, sizeof line, "connect-many ok=%d shed=%d\n", ok, shed);
    write_all(control, line, (size_t)length);
}

// Opens, uses, and fully closes `count` connections one at a time against a
// publish socket. The relay must admit every one even with --max-conns smaller
// than count: each closed guest client frees its slot on first EOF.
static void slot_case(int control, const char *path, int count) {
    if (count <= 0 || count > 64) {
        write_all(control, "slot-case err\n", 14);
        return;
    }
    int ok = 0;
    int fail = 0;
    for (int index = 0; index < count; index++) {
        int fd = unix_connect(path);
        if (fd < 0) {
            fail++;
            usleep(50000);
            continue;
        }
        struct timeval timeout = {.tv_sec = 3, .tv_usec = 0};
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof timeout);
        char marker = 's';
        if (write_all(fd, &marker, 1) == 0 && recv(fd, &marker, 1, 0) == 1) {
            ok++;
        } else {
            fail++;
        }
        close(fd);
        usleep(50000);
    }
    char line[96];
    int length = snprintf(line, sizeof line, "slot-case ok=%d fail=%d\n", ok, fail);
    write_all(control, line, (size_t)length);
}

static void idle_check(int control, const char *path) {
    int fd = unix_connect(path);
    if (fd < 0) {
        write_all(control, "idle-check err connect\n", 23);
        return;
    }
    struct timeval timeout = {.tv_sec = 10, .tv_usec = 0};
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof timeout);
    uint64_t started = now_ns();
    char byte;
    ssize_t read = recv(fd, &byte, 1, 0);
    uint64_t elapsed_ms = (now_ns() - started) / 1000000ULL;
    close(fd);
    char line[96];
    int length;
    if (read == 0) {
        length = snprintf(line, sizeof line, "idle-check eof ms=%llu\n",
                          (unsigned long long)elapsed_ms);
    } else {
        length = snprintf(line, sizeof line, "idle-check unexpected read=%zd ms=%llu\n", read,
                          (unsigned long long)elapsed_ms);
    }
    write_all(control, line, (size_t)length);
}

static uint64_t proc_cpu_ticks(pid_t pid) {
    char path[64];
    snprintf(path, sizeof path, "/proc/%d/stat", pid);
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        return 0;
    }
    char buffer[1024];
    ssize_t length = read(fd, buffer, sizeof buffer - 1);
    close(fd);
    if (length <= 0) {
        return 0;
    }
    buffer[length] = '\0';
    char *end = strrchr(buffer, ')');
    if (!end) {
        return 0;
    }
    unsigned long long user = 0;
    unsigned long long system = 0;
    if (sscanf(end + 1,
               " %*c %*d %*d %*d %*d %*d %*u %*u %*u %*u %*u %llu %llu",
               &user, &system) != 2) {
        return 0;
    }
    return user + system;
}

static uint64_t proc_rss_kb(pid_t pid) {
    char path[64];
    snprintf(path, sizeof path, "/proc/%d/status", pid);
    FILE *file = fopen(path, "r");
    if (!file) {
        return 0;
    }
    char line[256];
    uint64_t rss = 0;
    while (fgets(line, sizeof line, file)) {
        unsigned long long value = 0;
        if (sscanf(line, "VmRSS: %llu kB", &value) == 1) {
            rss = value;
            break;
        }
    }
    fclose(file);
    return rss;
}

static void relay_stats(int control) {
    uint64_t rss = 0;
    uint64_t ticks = 0;
    for (size_t index = 0; index < sizeof relay_pids / sizeof relay_pids[0]; index++) {
        if (relay_pids[index] > 0) {
            rss += proc_rss_kb(relay_pids[index]);
            ticks += proc_cpu_ticks(relay_pids[index]);
        }
    }
    char line[128];
    int length = snprintf(line, sizeof line, "relay-stats rss_kb=%llu cpu_ticks=%llu\n",
                          (unsigned long long)rss, (unsigned long long)ticks);
    write_all(control, line, (size_t)length);
}

static void *control_connection(void *argument) {
    int fd = (int)(intptr_t)argument;
    char line[LINE_MAX];
    while (read_line(fd, line, sizeof line) >= 0) {
        unsigned long long bytes = 0;
        unsigned port = 0;
        char path[LINE_MAX];
        int count = 0;
        if (strcmp(line, "ping") == 0) {
            if (write_all(fd, "pong\n", 5) != 0) {
                break;
            }
        } else if (sscanf(line, "sink %llu", &bytes) == 1) {
            uint64_t received = drain_bytes(fd, bytes);
            char reply[96];
            int length = snprintf(reply, sizeof reply, "sink-ok %llu\n",
                                  (unsigned long long)received);
            if (write_all(fd, reply, (size_t)length) != 0) {
                break;
            }
            break;
        } else if (strcmp(line, "half") == 0) {
            say("HALF_START\n");
            uint64_t total = 0;
            char buffer[65536];
            int clean_eof = 0;
            for (;;) {
                ssize_t read = recv(fd, buffer, sizeof buffer, 0);
                if (read == 0) {
                    clean_eof = 1;
                    break;
                }
                if (read < 0) {
                    if (errno == EINTR) {
                        continue;
                    }
                    say("HALF_ERROR errno=%d\n", errno);
                    break;
                }
                total += (uint64_t)read;
            }
            if (!clean_eof) {
                break;
            }
            say("HALF_EOF bytes=%llu\n", (unsigned long long)total);
            char reply[96];
            int length = snprintf(reply, sizeof reply, "half:%llu\n",
                                  (unsigned long long)total);
            write_all(fd, reply, (size_t)length);
            break;
        } else if (sscanf(line, "bulk-send %255s %llu", path, &bytes) == 2) {
            bulk_send(fd, path, (uint64_t)bytes);
            break;
        } else if (sscanf(line, "raw-send %u %llu", &port, &bytes) == 2) {
            raw_send(fd, port, (uint64_t)bytes);
            break;
        } else if (sscanf(line, "flood %u %llu", &port, &bytes) == 2) {
            flood(fd, port, (uint64_t)bytes);
            break;
        } else if (sscanf(line, "tcp-send %63s %u %llu", path, &port, &bytes) == 3) {
            tcp_send(fd, path, port, (uint64_t)bytes);
            break;
        } else if (sscanf(line, "connect-many %255s %d", path, &count) == 2) {
            connect_many(fd, path, count);
            break;
        } else if (sscanf(line, "slot-case %255s %d", path, &count) == 2) {
            slot_case(fd, path, count);
            break;
        } else if (sscanf(line, "idle-check %255s", path) == 1) {
            idle_check(fd, path);
            break;
        } else if (strcmp(line, "relay-stats") == 0) {
            relay_stats(fd);
        } else {
            if (write_all(fd, "err\n", 4) != 0) {
                break;
            }
        }
    }
    close(fd);
    return NULL;
}

static void spawn_detached(void *(*function)(void *), void *argument) {
    pthread_t thread;
    pthread_attr_t attributes;
    pthread_attr_init(&attributes);
    pthread_attr_setdetachstate(&attributes, PTHREAD_CREATE_DETACHED);
    pthread_attr_setstacksize(&attributes, 256 * 1024);
    if (pthread_create(&thread, &attributes, function, argument) != 0) {
        say("THREAD_SPAWN_FAILED\n");
    }
    pthread_attr_destroy(&attributes);
}

static pid_t spawn_relay(char *const argv[]) {
    pid_t pid = fork();
    if (pid == 0) {
        setenv("AENV_VSOCK_RELAY_DEBUG", "1", 1);
        execv(argv[0], argv);
        _exit(127);
    }
    return pid;
}

static int wait_for_path(const char *path) {
    for (int attempt = 0; attempt < 500; attempt++) {
        if (access(path, F_OK) == 0) {
            return 0;
        }
        usleep(10000);
    }
    return -1;
}

static void mount_runtime(void) {
    mkdir("/dev", 0755);
    mount("devtmpfs", "/dev", "devtmpfs", 0, "");
    mkdir("/proc", 0555);
    mount("proc", "/proc", "proc", 0, "");
    mkdir("/sys", 0555);
    mount("sysfs", "/sys", "sysfs", 0, "");
    mkdir("/tmp", 0777);
    mount("tmpfs", "/tmp", "tmpfs", 0, "mode=1777");
}

static void loopback_up(void) {
    int socket_fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (socket_fd < 0) {
        return;
    }
    struct ifreq request;
    memset(&request, 0, sizeof request);
    snprintf(request.ifr_name, IFNAMSIZ, "lo");
    if (ioctl(socket_fd, SIOCGIFFLAGS, &request) == 0) {
        request.ifr_flags |= IFF_UP | IFF_RUNNING;
        ioctl(socket_fd, SIOCSIFFLAGS, &request);
    }
    close(socket_fd);
}

// Configures eth0 when the host attached the optional tap for TCP comparison.
// Without a network interface the ioctls fail and this is a no-op.
static void configure_eth0(void) {
    int socket_fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (socket_fd < 0) {
        return;
    }
    struct ifreq request;
    memset(&request, 0, sizeof request);
    snprintf(request.ifr_name, IFNAMSIZ, "eth0");
    if (ioctl(socket_fd, SIOCGIFFLAGS, &request) != 0) {
        close(socket_fd);
        return;
    }
    memset(&request, 0, sizeof request);
    snprintf(request.ifr_name, IFNAMSIZ, "eth0");
    struct sockaddr_in *address = (struct sockaddr_in *)&request.ifr_addr;
    address->sin_family = AF_INET;
    inet_pton(AF_INET, "192.168.7.2", &address->sin_addr);
    ioctl(socket_fd, SIOCSIFADDR, &request);

    memset(&request, 0, sizeof request);
    snprintf(request.ifr_name, IFNAMSIZ, "eth0");
    address = (struct sockaddr_in *)&request.ifr_addr;
    address->sin_family = AF_INET;
    inet_pton(AF_INET, "255.255.255.0", &address->sin_addr);
    ioctl(socket_fd, SIOCSIFNETMASK, &request);

    memset(&request, 0, sizeof request);
    snprintf(request.ifr_name, IFNAMSIZ, "eth0");
    if (ioctl(socket_fd, SIOCGIFFLAGS, &request) == 0) {
        request.ifr_flags |= IFF_UP | IFF_RUNNING;
        ioctl(socket_fd, SIOCSIFFLAGS, &request);
    }
    close(socket_fd);
}

int main(void) {
    signal(SIGCHLD, SIG_IGN);
    struct rlimit limits = {.rlim_cur = 65536, .rlim_max = 65536};
    setrlimit(RLIMIT_NOFILE, &limits);

    mount_runtime();
    loopback_up();
    configure_eth0();

    int control = tcp_listen_control(CONTROL_PORT);
    if (control < 0) {
        say("CONTROL_LISTEN_FAILED errno=%d\n", errno);
    }
    pthread_t raw_thread;
    pthread_create(&raw_thread, NULL, raw_accept_loop, NULL);
    pthread_t raw_eof_thread;
    pthread_create(&raw_eof_thread, NULL, raw_eof_accept_loop, NULL);
    pthread_t raw_echo_thread;
    pthread_create(&raw_echo_thread, NULL, raw_echo_accept_loop, NULL);

    char *relay_a[] = {
        (char *)RELAY_PATH,
        (char *)"--serve", (char *)"5004:127.0.0.1:22",
        (char *)"--publish", (char *)GIT_SOCKET "=5000",
        (char *)"--max-conns", (char *)"700",
        NULL,
    };
    char *relay_b[] = {
        (char *)RELAY_PATH,
        (char *)"--publish", (char *)SHED_SOCKET "=5003",
        (char *)"--max-conns", (char *)"8",
        NULL,
    };
    char *relay_c[] = {
        (char *)RELAY_PATH,
        (char *)"--publish", (char *)IDLE_SOCKET "=5002",
        (char *)"--max-conns", (char *)"8",
        (char *)"--idle-timeout", (char *)"2s",
        NULL,
    };
    char *relay_d[] = {
        (char *)RELAY_PATH,
        (char *)"--serve", (char *)"5006:127.0.0.1:22",
        (char *)"--publish", (char *)SLOT_SOCKET "=5005",
        (char *)"--max-conns", (char *)"2",
        (char *)"--drain-grace", (char *)"250ms",
        NULL,
    };
    relay_pids[0] = spawn_relay(relay_a);
    relay_pids[1] = spawn_relay(relay_b);
    relay_pids[2] = spawn_relay(relay_c);
    relay_pids[3] = spawn_relay(relay_d);

    if (wait_for_path(GIT_SOCKET) != 0 || wait_for_path(SHED_SOCKET) != 0 ||
        wait_for_path(IDLE_SOCKET) != 0 || wait_for_path(SLOT_SOCKET) != 0) {
        say("AGENT_ERROR relay sockets missing (relays=%d,%d,%d,%d)\n", relay_pids[0],
            relay_pids[1], relay_pids[2], relay_pids[3]);
    } else {
        say("AGENT_READY relays=%d,%d,%d,%d\n", relay_pids[0], relay_pids[1], relay_pids[2],
            relay_pids[3]);
    }

    for (;;) {
        int fd = accept(control, NULL, NULL);
        if (fd < 0) {
            if (errno == EINTR) {
                continue;
            }
            usleep(10000);
            continue;
        }
        spawn_detached(control_connection, (void *)(intptr_t)fd);
    }
}
