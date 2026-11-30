/* Standalone bpf(2) capability probe for the guest-kernel smoke test.
 *
 * No libbpf, no dynamic dependencies: build with `cc -static -O2 bpfprobe.c`.
 * Each capability prints one line, either
 *   PROBE <name> ok
 * or
 *   PROBE <name> FAIL errno=<n> (<strerror>)
 * and a failed BPF_PROG_LOAD prints the verifier log. The process exits
 * non-zero when a required capability in the selected mode fails, so the
 * smoke test can report one PASS/FAIL per layer:
 *
 *   bpfprobe maps                 BPF_MAP_CREATE hash, array, ringbuf
 *   bpfprobe prog-types           BPF_PROG_LOAD socket_filter, kprobe,
 *                                 tracepoint, raw_tracepoint
 *   bpfprobe raw-tp               BPF_RAW_TRACEPOINT_OPEN sys_enter/sys_exit
 *   bpfprobe tracepoint           tracefs sched/sched_process_fork id +
 *                                 perf_event_open(PERF_TYPE_TRACEPOINT) +
 *                                 PERF_EVENT_IOC_SET_BPF + PERF_EVENT_IOC_ENABLE
 *   bpfprobe block-tp             the same attach path for
 *                                 block/block_rq_issue (needs
 *                                 CONFIG_BLK_DEV_IO_TRACE)
 *   bpfprobe all                  every mode above
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/bpf.h>
#include <linux/perf_event.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/utsname.h>
#include <unistd.h>

static char logbuf[1 << 20];
static int failures;

static int bpf(int cmd, union bpf_attr *attr)
{
	return (int)syscall(__NR_bpf, cmd, attr, sizeof(*attr));
}

static void report(const char *name, int ok, int err)
{
	if (ok) {
		printf("PROBE %s ok\n", name);
	} else {
		printf("PROBE %s FAIL errno=%d (%s)\n", name, err, strerror(err));
		failures++;
	}
}

/* A tracepoint/kprobe program that returns 0. The probe only needs to prove
 * that the program type is registered and loadable; it does not read the
 * context, so no per-type verifier context rules can mask the result. */
static const struct bpf_insn ret_zero[] = {
	{ .code = BPF_ALU64 | BPF_MOV | BPF_K, .dst_reg = BPF_REG_0, .imm = 0 },
	{ .code = BPF_JMP | BPF_EXIT },
};

static void print_verifier_log(const char *name)
{
	if (!logbuf[0]) {
		printf("VERIFIER %s empty (rejected before the verifier ran)\n", name);
		return;
	}
	printf("VERIFIER %s begin\n%s\nVERIFIER %s end\n", name, logbuf, name);
}

static int load_prog(const char *name, uint32_t type)
{
	union bpf_attr attr;
	int fd, err;

	memset(&attr, 0, sizeof(attr));
	attr.prog_type = type;
	attr.insn_cnt = sizeof(ret_zero) / sizeof(ret_zero[0]);
	attr.insns = (uint64_t)(uintptr_t)ret_zero;
	attr.license = (uint64_t)(uintptr_t)"GPL";
	attr.log_buf = (uint64_t)(uintptr_t)logbuf;
	attr.log_size = sizeof(logbuf);
	attr.log_level = 1;

	logbuf[0] = '\0';
	fd = bpf(BPF_PROG_LOAD, &attr);
	err = fd < 0 ? errno : 0;
	report(name, fd >= 0, err);
	if (fd < 0)
		print_verifier_log(name);
	return fd;
}

static void map_create(const char *name, uint32_t type, uint32_t key_size,
		       uint32_t value_size, uint32_t max_entries)
{
	union bpf_attr attr;
	int fd, err;

	memset(&attr, 0, sizeof(attr));
	attr.map_type = type;
	attr.key_size = key_size;
	attr.value_size = value_size;
	attr.max_entries = max_entries;

	fd = bpf(BPF_MAP_CREATE, &attr);
	err = fd < 0 ? errno : 0;
	report(name, fd >= 0, err);
	if (fd >= 0)
		close(fd);
}

static void maps_mode(void)
{
	map_create("map_hash", BPF_MAP_TYPE_HASH, 4, 8, 16);
	map_create("map_array", BPF_MAP_TYPE_ARRAY, 4, 8, 16);
	map_create("map_ringbuf", BPF_MAP_TYPE_RINGBUF, 0, 0, 4096);
}

static void prog_types_mode(void)
{
	static const struct {
		const char *name;
		uint32_t type;
	} types[] = {
		{ "prog_socket_filter", BPF_PROG_TYPE_SOCKET_FILTER },
		{ "prog_kprobe", BPF_PROG_TYPE_KPROBE },
		{ "prog_tracepoint", BPF_PROG_TYPE_TRACEPOINT },
		{ "prog_raw_tracepoint", BPF_PROG_TYPE_RAW_TRACEPOINT },
	};
	size_t i;

	for (i = 0; i < sizeof(types) / sizeof(types[0]); i++) {
		int fd = load_prog(types[i].name, types[i].type);

		if (fd >= 0)
			close(fd);
	}
}

static void raw_tp_attach(const char *label, const char *name, int prog_fd)
{
	union bpf_attr attr;
	int fd, err;

	memset(&attr, 0, sizeof(attr));
	attr.raw_tracepoint.name = (uint64_t)(uintptr_t)name;
	attr.raw_tracepoint.prog_fd = prog_fd;

	fd = bpf(BPF_RAW_TRACEPOINT_OPEN, &attr);
	err = fd < 0 ? errno : 0;
	report(label, fd >= 0, err);
	if (fd >= 0)
		close(fd);
}

static void raw_tp_mode(void)
{
	int prog = load_prog("prog_raw_tracepoint", BPF_PROG_TYPE_RAW_TRACEPOINT);

	if (prog < 0)
		return;
	raw_tp_attach("rawtp_attach_sys_enter", "sys_enter", prog);
	raw_tp_attach("rawtp_attach_sys_exit", "sys_exit", prog);
	close(prog);
}

static int read_id(const char *path)
{
	char buf[32];
	int fd = open(path, O_RDONLY);
	ssize_t n;

	if (fd < 0)
		return -1;
	n = read(fd, buf, sizeof(buf) - 1);
	close(fd);
	if (n <= 0)
		return -1;
	buf[n] = '\0';
	return atoi(buf);
}

static int find_tracepoint_id(const char *sys, const char *event, char *path,
			      size_t path_len)
{
	static const char *const roots[] = {
		"/sys/kernel/tracing",
		"/sys/kernel/debug/tracing",
	};
	size_t i;

	for (i = 0; i < sizeof(roots) / sizeof(roots[0]); i++) {
		int id;

		snprintf(path, path_len, "%s/events/%s/%s/id", roots[i], sys,
			 event);
		id = read_id(path);
		if (id > 0)
			return id;
	}
	return -1;
}

static void tracepoint_attach_mode(const char *sys, const char *event)
{
	struct perf_event_attr pea;
	char path[256];
	char label[128];
	int id, prog, pfd, err;

	errno = 0;
	id = find_tracepoint_id(sys, event, path, sizeof(path));
	err = id > 0 ? 0 : (errno ? errno : ENOENT);
	snprintf(label, sizeof(label), "tracepoint_id_%s", event);
	report(label, id > 0, err);
	if (id <= 0) {
		printf("INFO no id file for %s/%s under tracefs or debugfs tracing\n",
		       sys, event);
		return;
	}
	printf("INFO tracepoint_id_path=%s id=%d\n", path, id);

	snprintf(label, sizeof(label), "prog_tracepoint_%s", event);
	prog = load_prog(label, BPF_PROG_TYPE_TRACEPOINT);
	if (prog < 0)
		return;

	memset(&pea, 0, sizeof(pea));
	pea.type = PERF_TYPE_TRACEPOINT;
	pea.size = sizeof(pea);
	pea.config = (uint64_t)id;
	pea.sample_period = 1;
	pea.sample_type = PERF_SAMPLE_RAW;
	pea.wakeup_events = 1;

	pfd = (int)syscall(__NR_perf_event_open, &pea, 0, -1, -1, 0);
	err = pfd < 0 ? errno : 0;
	snprintf(label, sizeof(label), "perf_open_%s", event);
	report(label, pfd >= 0, err);
	if (pfd < 0) {
		close(prog);
		return;
	}

	errno = 0;
	snprintf(label, sizeof(label), "perf_set_bpf_%s", event);
	if (ioctl(pfd, PERF_EVENT_IOC_SET_BPF, prog) < 0)
		report(label, 0, errno);
	else
		report(label, 1, 0);

	errno = 0;
	snprintf(label, sizeof(label), "perf_enable_%s", event);
	if (ioctl(pfd, PERF_EVENT_IOC_ENABLE, 0) < 0)
		report(label, 0, errno);
	else
		report(label, 1, 0);

	close(pfd);
	close(prog);
}

static void tracepoint_mode(void)
{
	tracepoint_attach_mode("sched", "sched_process_fork");
}

/* The guest observer's BLOCK_IO class attaches to block_rq_issue; the
 * tracepoint only exists when CONFIG_BLK_DEV_IO_TRACE is set. This proves the
 * option produced a usable attach point, not just a config line. */
static void block_tracepoint_mode(void)
{
	tracepoint_attach_mode("block", "block_rq_issue");
}

int main(int argc, char **argv)
{
	const char *mode = argc > 1 ? argv[1] : "all";
	struct utsname uts;

	if (uname(&uts) == 0)
		printf("INFO uname=%s\n", uts.release);
	printf("INFO uid=%d euid=%d\n", getuid(), geteuid());

	if (!strcmp(mode, "maps")) {
		maps_mode();
	} else if (!strcmp(mode, "prog-types") || !strcmp(mode, "progtypes")) {
		prog_types_mode();
	} else if (!strcmp(mode, "raw-tp") || !strcmp(mode, "rawtp")) {
		raw_tp_mode();
	} else if (!strcmp(mode, "tracepoint")) {
		tracepoint_mode();
	} else if (!strcmp(mode, "block-tp")) {
		block_tracepoint_mode();
	} else if (!strcmp(mode, "all")) {
		maps_mode();
		prog_types_mode();
		raw_tp_mode();
		tracepoint_mode();
		block_tracepoint_mode();
	} else {
		fprintf(stderr,
			"usage: %s maps|prog-types|raw-tp|tracepoint|block-tp|all\n",
			argv[0]);
		return 2;
	}

	printf("INFO failures=%d\n", failures);
	return failures ? 1 : 0;
}
