// vsockhelper: statically linked guest-side tool for the vsock e2e harness.
//
// It runs INSIDE a sandbox (uploaded with `aenv upload`) and plays the part of
// an attacker-controlled guest process. It speaks AF_VSOCK directly (bypassing
// the guest relay) or AF_UNIX (through the relay's published sockets) and
// prints exactly one JSON object on stdout per invocation.
//
// target syntax:  vsock:<port>  |  vsock:<cid>:<port>  |  unix:<path>
//
//   probe   <target> [wait_ms]            connect once, report errno/latency, wait for peer close
//   echo    <target> [payload]            send payload (default "ping\n"), print what comes back
//   flood   <target,target,...> <conns> <hold_s> [push]
//                                          open <conns> connections round-robin (non-blocking),
//                                          hold them <hold_s> seconds, report open/shed counts.
//                                          push=1 also writes 1 KiB to every connection each second.
//   hostile <target> <kind> [arg]          kinds: garbage N | oversize MiB | partial secs |
//                                          slowloris secs | rst | halfclose | silent secs |
//                                          churn N | nodata secs
//   ports                                  probe the unusual-port matrix against host CID 2
//
// Build: gcc -O2 -static -o vsockhelper vsockhelper.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#ifndef AF_VSOCK
#define AF_VSOCK 40
#endif
#ifndef SOCK_NONBLOCK
#define SOCK_NONBLOCK 0
#endif
#ifndef SOCK_CLOEXEC
#define SOCK_CLOEXEC 0
#endif

struct vm_sockaddr {
    unsigned short svm_family;
    unsigned short svm_reserved1;
    unsigned int svm_port;
    unsigned int svm_cid;
    unsigned char svm_zero[4];
};

static long long now_us(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (long long)ts.tv_sec * 1000000LL + ts.tv_nsec / 1000;
}

struct target {
    int is_unix;
    unsigned int cid;
    unsigned int port;
    char path[108];
};

static int parse_target(const char *s, struct target *t) {
    memset(t, 0, sizeof(*t));
    if (strncmp(s, "unix:", 5) == 0) {
        t->is_unix = 1;
        snprintf(t->path, sizeof(t->path), "%s", s + 5);
        return 0;
    }
    if (strncmp(s, "vsock:", 6) == 0) {
        const char *rest = s + 6;
        const char *colon = strchr(rest, ':');
        t->cid = 2;
        if (colon) {
            t->cid = (unsigned int)strtoul(rest, NULL, 0);
            rest = colon + 1;
        }
        t->port = (unsigned int)strtoul(rest, NULL, 0);
        return 0;
    }
    return -1;
}

// Non-blocking connect. Returns fd >= 0 on success; -1 with *err set otherwise.
static int dial(const struct target *t, int timeout_ms, int *err, long long *lat_us) {
    long long t0 = now_us();
    int fd = socket(t->is_unix ? AF_UNIX : AF_VSOCK, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
    if (fd < 0) {
        *err = errno;
        return -1;
    }
    int rc;
    if (t->is_unix) {
        struct sockaddr_un sa;
        memset(&sa, 0, sizeof(sa));
        sa.sun_family = AF_UNIX;
        snprintf(sa.sun_path, sizeof(sa.sun_path), "%s", t->path);
        rc = connect(fd, (struct sockaddr *)&sa, sizeof(sa));
    } else {
        struct vm_sockaddr sa;
        memset(&sa, 0, sizeof(sa));
        sa.svm_family = AF_VSOCK;
        sa.svm_cid = t->cid;
        sa.svm_port = t->port;
        rc = connect(fd, (struct sockaddr *)&sa, sizeof(sa));
    }
    if (rc < 0 && errno != EINPROGRESS) {
        *err = errno;
        close(fd);
        return -1;
    }
    if (rc < 0) {
        struct pollfd p = {.fd = fd, .events = POLLOUT};
        int n = poll(&p, 1, timeout_ms);
        if (n == 0) {
            *err = ETIMEDOUT;
            close(fd);
            return -1;
        }
        int soerr = 0;
        socklen_t sl = sizeof(soerr);
        getsockopt(fd, SOL_SOCKET, SO_ERROR, &soerr, &sl);
        if (soerr) {
            *err = soerr;
            close(fd);
            return -1;
        }
    }
    *err = 0;
    if (lat_us) *lat_us = now_us() - t0;
    return fd;
}

static void raise_nofile(void) {
    struct rlimit rl = {1048576, 1048576};
    if (setrlimit(RLIMIT_NOFILE, &rl) < 0) {
        getrlimit(RLIMIT_NOFILE, &rl);
        rl.rlim_cur = rl.rlim_max;
        setrlimit(RLIMIT_NOFILE, &rl);
    }
}

static void json_escape(const unsigned char *b, size_t n, char *out, size_t cap) {
    size_t o = 0;
    for (size_t i = 0; i < n && o + 8 < cap; i++) {
        unsigned char c = b[i];
        if (c == '"' || c == '\\') o += snprintf(out + o, cap - o, "\\%c", c);
        else if (c == '\n') o += snprintf(out + o, cap - o, "\\n");
        else if (c == '\r') o += snprintf(out + o, cap - o, "\\r");
        else if (c < 0x20 || c >= 0x7f) o += snprintf(out + o, cap - o, "\\u00%02x", c);
        else out[o++] = (char)c;
    }
    out[o] = 0;
}

// Reads from fd for up to wait_ms; returns 1 if peer closed (EOF/error), 0 if still open.
static int drain_until(int fd, int wait_ms, size_t *got, unsigned char *keep, size_t keep_cap) {
    long long deadline = now_us() + (long long)wait_ms * 1000;
    unsigned char buf[4096];
    *got = 0;
    for (;;) {
        long long left = deadline - now_us();
        if (left <= 0) return 0;
        struct pollfd p = {.fd = fd, .events = POLLIN};
        int n = poll(&p, 1, (int)(left / 1000) + 1);
        if (n <= 0) return 0;
        ssize_t r = read(fd, buf, sizeof(buf));
        if (r > 0) {
            if (keep && *got < keep_cap) {
                size_t c = (size_t)r;
                if (*got + c > keep_cap) c = keep_cap - *got;
                memcpy(keep + *got, buf, c);
            }
            *got += (size_t)r;
            continue;
        }
        if (r == 0) return 1;
        if (errno == EAGAIN || errno == EINTR) continue;
        return 1;
    }
}

static int cmd_probe(int argc, char **argv) {
    struct target t;
    if (argc < 1 || parse_target(argv[0], &t)) return 2;
    int wait_ms = argc > 1 ? atoi(argv[1]) : 1500;
    int err;
    long long lat = 0;
    int fd = dial(&t, 8000, &err, &lat);
    if (fd < 0) {
        printf("{\"mode\":\"probe\",\"target\":\"%s\",\"connected\":false,\"errno\":%d,\"error\":\"%s\"}\n", argv[0], err, strerror(err));
        return 0;
    }
    size_t got;
    int closed = drain_until(fd, wait_ms, &got, NULL, 0);
    printf("{\"mode\":\"probe\",\"target\":\"%s\",\"connected\":true,\"latency_us\":%lld,\"peer_closed\":%s,\"bytes\":%zu}\n", argv[0], lat, closed ? "true" : "false", got);
    close(fd);
    return 0;
}

static int cmd_echo(int argc, char **argv) {
    struct target t;
    if (argc < 1 || parse_target(argv[0], &t)) return 2;
    const char *payload = argc > 1 ? argv[1] : "ping\n";
    int err;
    long long lat = 0;
    int fd = dial(&t, 8000, &err, &lat);
    if (fd < 0) {
        printf("{\"mode\":\"echo\",\"target\":\"%s\",\"connected\":false,\"errno\":%d,\"error\":\"%s\"}\n", argv[0], err, strerror(err));
        return 0;
    }
    ssize_t w = write(fd, payload, strlen(payload));
    unsigned char keep[1024];
    size_t got;
    int closed = drain_until(fd, 2500, &got, keep, sizeof(keep));
    char esc[4096];
    json_escape(keep, got < sizeof(keep) ? got : sizeof(keep), esc, sizeof(esc));
    printf("{\"mode\":\"echo\",\"target\":\"%s\",\"connected\":true,\"latency_us\":%lld,\"written\":%zd,\"bytes\":%zu,\"peer_closed\":%s,\"reply\":\"%s\"}\n", argv[0], lat, w, got, closed ? "true" : "false", esc);
    close(fd);
    return 0;
}

#define MAX_TARGETS 8

// flags: 1 = push 1 KiB per connection each second; 2 = keep: never close a
// connection ourselves, even after the peer closed it (pins the Firecracker
// connection-table entry like a hostile guest would); 4 = continuous: keep
// dialing at full speed for the whole duration (until <conns> are open).
static int cmd_flood(int argc, char **argv) {
    if (argc < 3) return 2;
    struct target ts[MAX_TARGETS];
    int nt = 0;
    char *list = strdup(argv[0]);
    for (char *tok = strtok(list, ","); tok && nt < MAX_TARGETS; tok = strtok(NULL, ",")) {
        if (parse_target(tok, &ts[nt])) return 2;
        nt++;
    }
    long conns = atol(argv[1]);
    int hold_s = atoi(argv[2]);
    int flags = argc > 3 ? atoi(argv[3]) : 0;
    int push = flags & 1, keep = flags & 2, continuous = flags & 4;
    raise_nofile();
    signal(SIGPIPE, SIG_IGN);

    int *fds = calloc((size_t)conns, sizeof(int));
    char *eof_seen = calloc((size_t)conns, 1);
    long long connected = 0, refused = 0, timedout = 0, other = 0, emfile = 0, attempts = 0;
    int last_other_errno = 0;
    long long t0 = now_us();
    long long deadline = t0 + (long long)hold_s * 1000000LL;
    long opened = 0;
    long long eofs = 0, shed = 0;
    long long last_push = 0, last_scan = 0;
    char kb[1024];
    memset(kb, 'x', sizeof(kb));
    long long connect_phase_us = 0;
    int connect_done = 0;
    while (now_us() < deadline) {
        if (!connect_done) {
            // One pass dials up to <conns>; in continuous mode failures are retried.
            int err;
            attempts++;
            int fd = dial(&ts[attempts % nt], continuous ? 300 : 4000, &err, NULL);
            if (fd >= 0) {
                fds[opened++] = fd;
                connected++;
            } else if (err == ECONNRESET || err == ECONNREFUSED) refused++;
            else if (err == ETIMEDOUT) timedout++;
            else if (err == EMFILE || err == ENFILE) {
                emfile++;
                connect_done = 1;
            } else {
                other++;
                last_other_errno = err;
            }
            if (opened >= conns || (!continuous && attempts >= conns)) connect_done = 1;
            if (connect_done) connect_phase_us = now_us() - t0;
        }
        long long tn = now_us();
        if (connect_done || tn - last_scan > 500000LL) {
            if (connect_done && tn - last_scan < 200000LL) {
                usleep(20000);
                continue;
            }
            last_scan = tn;
            int do_push = push && (tn - last_push >= 1000000LL);
            if (do_push) last_push = tn;
            for (long i = 0; i < opened; i++) {
                if (fds[i] < 0) continue;
                if (do_push) (void)!write(fds[i], kb, sizeof(kb));
                char b[512];
                ssize_t r = recv(fds[i], b, sizeof(b), MSG_DONTWAIT);
                if (r == 0 || (r < 0 && errno != EAGAIN && errno != EINTR)) {
                    if (!eof_seen[i]) {
                        eof_seen[i] = 1;
                        eofs++;
                    }
                    if (!keep) {
                        close(fds[i]);
                        fds[i] = -1;
                        shed++;
                    }
                }
            }
        }
    }
    if (!connect_phase_us) connect_phase_us = now_us() - t0;
    long long alive = 0;
    for (long i = 0; i < opened; i++)
        if (fds[i] >= 0) {
            alive++;
            close(fds[i]);
        }
    long long total_ms = (now_us() - t0) / 1000;
    printf("{\"mode\":\"flood\",\"targets\":\"%s\",\"max_conns\":%ld,\"attempts\":%lld,\"connected\":%lld,\"refused_or_reset\":%lld,\"timeout\":%lld,\"emfile\":%lld,\"other\":%lld,\"last_other_errno\":%d,\"connect_phase_ms\":%lld,\"total_ms\":%lld,\"attempt_rate_per_s\":%lld,\"peer_eof_seen\":%lld,\"closed_by_us\":%lld,\"alive_at_end\":%lld}\n", argv[0], conns, attempts, connected, refused, timedout, emfile, other, last_other_errno, connect_phase_us / 1000, total_ms, total_ms ? attempts * 1000 / total_ms : 0, eofs, shed, alive);
    return 0;
}

static int cmd_hostile(int argc, char **argv) {
    if (argc < 2) return 2;
    struct target t;
    if (parse_target(argv[0], &t)) return 2;
    const char *kind = argv[1];
    long arg = argc > 2 ? atol(argv[2]) : 0;
    signal(SIGPIPE, SIG_IGN);
    raise_nofile();
    int err;
    long long lat = 0;
    long long written = 0;
    size_t got = 0;
    int peer_closed = 0;
    long long t0 = now_us();

    if (strcmp(kind, "churn") == 0) {
        long ok = 0, bad = 0;
        for (long i = 0; i < arg; i++) {
            int fd = dial(&t, 4000, &err, NULL);
            if (fd < 0) {
                bad++;
                continue;
            }
            ok++;
            struct linger lg = {1, 0};
            setsockopt(fd, SOL_SOCKET, SO_LINGER, &lg, sizeof(lg));
            close(fd);
        }
        printf("{\"mode\":\"hostile\",\"kind\":\"churn\",\"target\":\"%s\",\"ok\":%ld,\"failed\":%ld,\"elapsed_ms\":%lld}\n", argv[0], ok, bad, (now_us() - t0) / 1000);
        return 0;
    }

    int fd = dial(&t, 8000, &err, &lat);
    if (fd < 0) {
        printf("{\"mode\":\"hostile\",\"kind\":\"%s\",\"target\":\"%s\",\"connected\":false,\"errno\":%d,\"error\":\"%s\"}\n", kind, argv[0], err, strerror(err));
        return 0;
    }
    if (strcmp(kind, "garbage") == 0 || strcmp(kind, "oversize") == 0) {
        long long total = strcmp(kind, "garbage") == 0 ? arg : arg * 1024LL * 1024LL;
        unsigned char buf[65536];
        for (size_t i = 0; i < sizeof(buf); i++) buf[i] = (unsigned char)(rand() & 0xff);
        long long deadline = now_us() + 20LL * 1000000LL;
        while (written < total && now_us() < deadline) {
            size_t chunk = sizeof(buf);
            if ((long long)chunk > total - written) chunk = (size_t)(total - written);
            ssize_t w = write(fd, buf, chunk);
            if (w > 0) written += w;
            else if (w < 0 && (errno == EAGAIN || errno == EINTR)) {
                struct pollfd p = {.fd = fd, .events = POLLOUT | POLLIN};
                poll(&p, 1, 200);
                size_t g;
                if (drain_until(fd, 0, &g, NULL, 0)) {
                    peer_closed = 1;
                    break;
                }
            } else {
                peer_closed = 1;
                break;
            }
        }
        peer_closed |= drain_until(fd, 1500, &got, NULL, 0);
    } else if (strcmp(kind, "partial") == 0) {
        const char *req = "POST /x HTTP/1.1\r\nContent-Length: 1000000\r\n\r\nabc";
        written = write(fd, req, strlen(req));
        peer_closed = drain_until(fd, (int)(arg > 0 ? arg : 5) * 1000, &got, NULL, 0);
    } else if (strcmp(kind, "slowloris") == 0) {
        long long end = now_us() + (arg > 0 ? arg : 10) * 1000000LL;
        while (now_us() < end) {
            ssize_t w = write(fd, "a", 1);
            if (w > 0) written += w;
            else if (!(w < 0 && (errno == EAGAIN || errno == EINTR))) {
                peer_closed = 1;
                break;
            }
            size_t g;
            if (drain_until(fd, 1000, &g, NULL, 0)) {
                peer_closed = 1;
                break;
            }
            got += g;
        }
    } else if (strcmp(kind, "rst") == 0) {
        written = write(fd, "GET / HTTP/1.1\r\n", 16);
        struct linger lg = {1, 0};
        setsockopt(fd, SOL_SOCKET, SO_LINGER, &lg, sizeof(lg));
        close(fd);
        printf("{\"mode\":\"hostile\",\"kind\":\"rst\",\"target\":\"%s\",\"connected\":true,\"written\":%lld}\n", argv[0], written);
        return 0;
    } else if (strcmp(kind, "halfclose") == 0) {
        written = write(fd, "hello", 5);
        shutdown(fd, SHUT_WR);
        peer_closed = drain_until(fd, 4000, &got, NULL, 0);
    } else if (strcmp(kind, "silent") == 0 || strcmp(kind, "nodata") == 0) {
        peer_closed = drain_until(fd, (int)(arg > 0 ? arg : 5) * 1000, &got, NULL, 0);
    } else {
        fprintf(stderr, "unknown hostile kind %s\n", kind);
        return 2;
    }
    printf("{\"mode\":\"hostile\",\"kind\":\"%s\",\"target\":\"%s\",\"connected\":true,\"connect_us\":%lld,\"written\":%lld,\"read\":%zu,\"peer_closed\":%s,\"elapsed_ms\":%lld}\n", kind, argv[0], lat, written, got, peer_closed ? "true" : "false", (now_us() - t0) / 1000);
    close(fd);
    return 0;
}

static int cmd_ports(void) {
    // The unusual-port matrix a hostile guest can dial through the device.
    // Each entry is a (cid,port) pair; the host decides what exists.
    struct {
        unsigned int cid, port;
        const char *what;
    } m[] = {
        {2, 0, "port0"},
        {2, 1, "port1"},
        {2, 22, "port22"},
        {2, 5002, "reserved5002"},
        {2, 5004, "shell5004_wrong_direction"},
        {2, 49983, "envd49983_wrong_direction"},
        {2, 65535, "port65535"},
        {2, 1073741823u, "2^30-1"},
        {2, 1073741824u, "2^30"},
        {2, 1073741825u, "2^30+1"},
        {2, 2147483647u, "2^31-1"},
        {2, 2147483648u, "2^31"},
        {2, 4294967295u, "VMADDR_PORT_ANY"},
        {0, 5000, "cid0_hypervisor"},
        {1, 5000, "cid1_local"},
        {3, 5000, "cid3_self"},
        {4, 5000, "cid4_other_guest"},
        {4294967295u, 5000, "cid_any"},
    };
    printf("{\"mode\":\"ports\",\"results\":[");
    for (size_t i = 0; i < sizeof(m) / sizeof(m[0]); i++) {
        struct target t = {0};
        t.cid = m[i].cid;
        t.port = m[i].port;
        int err;
        long long lat = 0;
        int fd = dial(&t, 3000, &err, &lat);
        int closed = 0;
        size_t got = 0;
        if (fd >= 0) closed = drain_until(fd, 500, &got, NULL, 0);
        printf("%s{\"what\":\"%s\",\"cid\":%u,\"port\":%u,\"connected\":%s,\"errno\":%d,\"error\":\"%s\",\"peer_closed\":%s}", i ? "," : "", m[i].what, m[i].cid, m[i].port, fd >= 0 ? "true" : "false", err, err ? strerror(err) : "", closed ? "true" : "false");
        if (fd >= 0) close(fd);
    }
    printf("]}\n");
    return 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    if (argc < 2) {
        fprintf(stderr, "usage: vsockhelper probe|echo|flood|hostile|ports ...\n");
        return 2;
    }
    srand((unsigned)time(NULL) ^ (unsigned)getpid());
    const char *m = argv[1];
    int rc;
    if (!strcmp(m, "probe")) rc = cmd_probe(argc - 2, argv + 2);
    else if (!strcmp(m, "echo")) rc = cmd_echo(argc - 2, argv + 2);
    else if (!strcmp(m, "flood")) rc = cmd_flood(argc - 2, argv + 2);
    else if (!strcmp(m, "hostile")) rc = cmd_hostile(argc - 2, argv + 2);
    else if (!strcmp(m, "ports")) rc = cmd_ports();
    else rc = 2;
    if (rc == 2) fprintf(stderr, "bad arguments for %s\n", m);
    return rc;
}
