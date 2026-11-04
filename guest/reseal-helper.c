// SPDX-License-Identifier: MIT
/*
 * aenv-reseal-helper: reseal a Firecracker guest that was restored from a
 * snapshot (template/golden start, snapshot start, fork child).
 *
 * A restored microVM continues the captured kernel state, so every clone of
 * one snapshot starts with the same CRNG state, the same machine identity and
 * the same boot_id. This helper, run as root inside the guest, replaces that
 * shared state:
 *
 *   1. CRNG: mix host-supplied entropy (RNDADDENTROPY) and reseed
 *      (RNDRESEEDCRNG), the sequence Firecracker documents for restored
 *      guests.
 *   2. identity: write a new /etc/machine-id (and /var/lib/dbus/machine-id
 *      when it is a real file), delete /var/lib/systemd/random-seed, set the
 *      hostname and bind-mount a fresh boot_id over the read-only procfs file.
 *   3. clock: set CLOCK_REALTIME from the host.
 *
 * Every identity, boot_id, clock and CRNG step is fatal (a non-zero exit means
 * "do not use this sandbox"); only the /etc/hosts refresh is best effort. Every
 * verified value is read back and compared before the success line, so a silent
 * no-op fails instead of passing. The helper is a single static binary so it
 * runs on any 5.x/6.x guest without python, perl or a toolchain, and it never
 * needs an image change: aenv uploads it through envd after the restore.
 *
 * Build (host arch == guest arch for Firecracker):
 *   cc -O2 -static -s -o aenv-reseal-helper guest/reseal-helper.c
 *
 * Usage:
 *   aenv-reseal-helper --seed-file <path> --machine-id <32 hex>
 *                      --hostname <name> --boot-id <uuid>
 *                      --clock-ns <host CLOCK_REALTIME in ns>
 *
 * The seed is a 64-byte root-only file, never an argument: argv is visible in
 * /proc/<pid>/cmdline and can reach exec logs. The helper reads it, clears the
 * in-memory copy with explicit_bzero, and unlinks the file (it does not
 * overwrite the file's contents) before doing anything else. Everything else on
 * the command line is public inside the guest by design.
 *
 * On success it prints the reseal results to stdout (one `key=value` per line):
 *   boot_id=<uuid>
 *   boot_id_bytes=<n>
 *   clock_offset_ms=<signed>
 *   clock_delta_ms=<signed>
 *   machine_id=<id>
 *   ...
 *   reseal ok machine_id=<id> hostname=<name> boot_id=<uuid>
 */

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <linux/random.h>
#include <linux/magic.h>
#include <limits.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>

#define MACHINE_ID_PATH "/etc/machine-id"
#define DBUS_MACHINE_ID_DIR "/var/lib/dbus"
#define DBUS_MACHINE_ID_PATH "/var/lib/dbus/machine-id"
#define RANDOM_SEED_PATH "/var/lib/systemd/random-seed"
#define HOSTNAME_PATH "/etc/hostname"
#define BOOT_ID_PROC_PATH "/proc/sys/kernel/random/boot_id"
#define RESEAL_DIR "/run/aenv"
#define BOOT_ID_FILE RESEAL_DIR "/boot-id"

/* RNDADDENTROPY credits up to this many bits per call; more is ignored. */
#define MAX_CREDIT_BITS 8192

/* Host-supplied seed bytes read from --seed-file and credited in full. */
#define SEED_BYTES 64

static void fail(const char *fmt, ...)
{
	va_list ap;

	fputs("reseal: error: ", stderr);
	va_start(ap, fmt);
	vfprintf(stderr, fmt, ap);
	va_end(ap);
	if (errno != 0)
		fprintf(stderr, ": %s", strerror(errno));
	fputc('\n', stderr);
	exit(1);
}

/*
 * Verify the seed's directory before opening it.
 *
 * envd follows symlinks at every component, so O_NOFOLLOW on the final file is
 * not enough: a planted /run/aenv symlink would redirect the upload. Require
 * /run to be a tmpfs and /run/aenv to be a real root-owned directory that no
 * other user can enter.
 *
 * Shared /run with a guest-root process inherited from the golden: such a
 * process can read the seed between the upload and the unlink below. That is
 * accepted: the template's own root already controls the guest, and the seed
 * only protects the clone from *other* clones and from non-root users.
 */
static void check_seed_dir(const char *seed_path)
{
	struct statfs sfs;
	struct stat st;
	char dir[PATH_MAX];
	char *slash;

	if (statfs("/run", &sfs) != 0)
		fail("cannot stat /run");
	if ((unsigned long)sfs.f_type != (unsigned long)TMPFS_MAGIC)
		fail("/run is not a tmpfs (f_type 0x%lx)",
		     (unsigned long)sfs.f_type);

	if (strlen(seed_path) >= sizeof(dir))
		fail("seed path is too long");
	strcpy(dir, seed_path);
	slash = strrchr(dir, '/');
	if (slash == NULL || slash == dir)
		fail("seed path %s has no directory", seed_path);
	*slash = '\0';

	if (lstat(dir, &st) != 0)
		fail("cannot stat seed directory %s", dir);
	if (S_ISLNK(st.st_mode))
		fail("seed directory %s is a symlink", dir);
	if (!S_ISDIR(st.st_mode))
		fail("seed directory %s is not a directory", dir);
	if (st.st_uid != 0)
		fail("seed directory %s is not root-owned", dir);
	if ((st.st_mode & 0077) != 0)
		fail("seed directory %s is not root-only (mode %04o)", dir,
		     (unsigned)(st.st_mode & 07777));
}

/*
 * Read the per-clone seed from a root-only file and unlink it immediately.
 *
 * The seed is the one secret in this protocol: it is credited to the CRNG and
 * must never be visible to another guest process, so the host writes it as a
 * file inside a root-only tmpfs directory instead of an argument (argv shows
 * up in /proc/<pid>/cmdline and in exec logs). Refuse anything that is not a
 * root-owned regular file that no other user can read.
 */
static void read_seed(const char *path, uint8_t *seed, size_t len)
{
	struct stat st;
	size_t read_len = 0;
	int fd;

	check_seed_dir(path);
	fd = open(path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
	if (fd < 0)
		fail("cannot open seed file %s", path);
	if (fstat(fd, &st) != 0)
		fail("cannot stat seed file %s", path);
	if (!S_ISREG(st.st_mode))
		fail("seed file %s is not a regular file", path);
	if (st.st_uid != 0)
		fail("seed file %s is not root-owned", path);
	if ((st.st_mode & 0077) != 0)
		fail("seed file %s is readable by other users (mode %04o)", path,
		     (unsigned)(st.st_mode & 07777));
	while (read_len < len) {
		ssize_t n = read(fd, seed + read_len, len - read_len);

		if (n < 0) {
			if (errno == EINTR)
				continue;
			fail("cannot read seed file %s", path);
		}
		if (n == 0)
			fail("seed file %s is shorter than %zu bytes", path, len);
		read_len += (size_t)n;
	}
	close(fd);
	/* Consume-once: nothing else may read the credited entropy later. */
	if (unlink(path) != 0)
		fail("cannot remove seed file %s", path);
}

/*
 * Write a small file in place. Symlinks are followed and a previous file is
 * truncated; the caller owns the parent directory. Everything is fatal except
 * creation of an intermediate directory.
 */
static void write_file(const char *path, const char *data, size_t len, mode_t mode)
{
	int fd;
	int flags = O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC;

	fd = open(path, flags, mode);
	if (fd < 0)
		fail("cannot open %s", path);
	while (len > 0) {
		ssize_t written = write(fd, data, len);

		if (written < 0) {
			if (errno == EINTR)
				continue;
			fail("cannot write %s", path);
		}
		data += written;
		len -= (size_t)written;
	}
	if (fchmod(fd, mode) != 0)
		fail("cannot chmod %s", path);
	if (close(fd) != 0)
		fail("cannot close %s", path);
}

static int read_file(const char *path, char *buf, size_t len)
{
	int fd = open(path, O_RDONLY | O_CLOEXEC);
	ssize_t n;

	if (fd < 0)
		return -1;
	n = read(fd, buf, len - 1);
	close(fd);
	if (n < 0)
		return -1;
	buf[n] = '\0';
	return (int)n;
}

/*
 * Step 1: reseed the guest CRNG with entropy that only this clone's caller
 * knows. RNDADDENTROPY credits the bytes so the pool counts them, and
 * RNDRESEEDCRNG replaces the ChaCha20 key immediately instead of waiting for
 * the next unlocked reseed threshold.
 */
static void reseed_crng(const uint8_t *entropy, size_t len)
{
	struct rand_pool_info *info;
	size_t credited;
	int fd;
	int bits;

	if (len == 0)
		fail("empty entropy");
	credited = len * 8;
	if (credited > MAX_CREDIT_BITS)
		credited = MAX_CREDIT_BITS;
	info = calloc(1, sizeof(*info) + len);
	if (info == NULL)
		fail("cannot allocate rand_pool_info");
	info->entropy_count = (int)credited;
	info->buf_size = (int)len;
	memcpy(info->buf, entropy, len);

	fd = open("/dev/urandom", O_RDWR | O_CLOEXEC);
	if (fd < 0)
		fd = open("/dev/random", O_RDWR | O_CLOEXEC);
	if (fd < 0)
		fail("cannot open /dev/urandom");
	if (ioctl(fd, RNDADDENTROPY, info) != 0)
		fail("RNDADDENTROPY failed");
	if (ioctl(fd, RNDRESEEDCRNG, 0) != 0)
		fail("RNDRESEEDCRNG failed");
	close(fd);
	free(info);
	bits = (int)credited;
	printf("entropy_bits=%d\n", bits);
}

/*
 * Step 2: replace the captured machine identity and prove it took effect.
 *
 * The rootfs upper layer is writable, so these writes are per-clone; the golden
 * image is never touched. Every value is read back and compared, so a silent
 * no-op (read-only mount, competing service, failed mount) fails the reseal
 * instead of passing.
 */
static void reseal_identity(const char *machine_id, const char *hostname)
{
	char line[64];
	char readback[64];
	struct stat st;
	int n;
	int got;

	n = snprintf(line, sizeof(line), "%s\n", machine_id);
	write_file(MACHINE_ID_PATH, line, (size_t)n, 0444);
	got = read_file(MACHINE_ID_PATH, readback, sizeof(readback));
	if (got != n || strncmp(readback, line, (size_t)n) != 0)
		fail("machine-id readback mismatch");
	printf("machine_id=%s\n", machine_id);

	/* dbus keeps a separate copy; a symlink already follows machine-id. */
	if (stat(DBUS_MACHINE_ID_DIR, &st) == 0) {
		if (lstat(DBUS_MACHINE_ID_PATH, &st) == 0 && S_ISLNK(st.st_mode)) {
			printf("dbus_machine_id=symlink\n");
		} else if (lstat(DBUS_MACHINE_ID_PATH, &st) == 0 &&
			   S_ISREG(st.st_mode)) {
			write_file(DBUS_MACHINE_ID_PATH, line, (size_t)n, 0444);
			got = read_file(DBUS_MACHINE_ID_PATH, readback,
					sizeof(readback));
			if (got != n || strncmp(readback, line, (size_t)n) != 0)
				fail("dbus machine-id readback mismatch");
			printf("dbus_machine_id=written\n");
		} else {
			printf("dbus_machine_id=absent\n");
		}
	} else {
		printf("dbus_machine_id=no_dir\n");
	}

	/*
	 * systemd saves a seed file on shutdown and mixes it in at boot. The
	 * captured file is the same in every sibling, so delete it; the next
	 * shutdown recreates it from this clone's (now reseeded) CRNG.
	 */
	if (unlink(RANDOM_SEED_PATH) == 0)
		printf("random_seed=removed\n");
	else if (errno == ENOENT)
		printf("random_seed=absent\n");
	else
		fail("cannot remove %s", RANDOM_SEED_PATH);

	if (sethostname(hostname, strlen(hostname)) != 0)
		fail("sethostname(%s) failed", hostname);
	n = snprintf(line, sizeof(line), "%s\n", hostname);
	write_file(HOSTNAME_PATH, line, (size_t)n, 0644);
	got = read_file(HOSTNAME_PATH, readback, sizeof(readback));
	if (got != n || strncmp(readback, line, (size_t)n) != 0)
		fail("hostname file readback mismatch");
	/* The kernel's own copy is what uname(2)/gethostname(2) report. */
	memset(readback, 0, sizeof(readback));
	if (gethostname(readback, sizeof(readback) - 1) != 0)
		fail("gethostname failed");
	if (strcmp(readback, hostname) != 0)
		fail("kernel hostname readback mismatch");
	printf("hostname=%s\n", hostname);
}

/*
 * Refresh the hostname's own /etc/hosts entry so local name resolution (sudo,
 * systemd, application resolver logs) does not warn about an unresolvable
 * hostname. Best effort: the hostname itself is already set and unique, so a
 * read-only or missing /etc/hosts must not fail the reseal.
 */
static void reseal_hosts(const char *hostname)
{
	char *content = NULL;
	char line[128];
	size_t capacity = 64 * 1024;
	ssize_t n;
	size_t len;
	int fd;

	fd = open("/etc/hosts", O_RDWR | O_CLOEXEC);
	if (fd < 0) {
		printf("hosts=%s\n", errno == ENOENT ? "absent" : "unreadable");
		return;
	}
	content = malloc(capacity);
	if (content == NULL) {
		close(fd);
		printf("hosts=no_memory\n");
		return;
	}
	n = read(fd, content, capacity - 1);
	if (n < 0) {
		free(content);
		close(fd);
		printf("hosts=unreadable\n");
		return;
	}
	content[n] = '\0';
	/* A retry of the same sandbox finds its own entry already present. */
	if (strstr(content, hostname) != NULL) {
		free(content);
		close(fd);
		printf("hosts=present\n");
		return;
	}
	len = (size_t)n;
	snprintf(line, sizeof(line), "%s127.0.1.1 %s\n",
		 len > 0 && content[len - 1] == '\n' ? "" : "\n", hostname);
	if (lseek(fd, 0, SEEK_END) < 0 || write(fd, line, strlen(line)) < 0) {
		free(content);
		close(fd);
		printf("hosts=write_failed\n");
		return;
	}
	free(content);
	close(fd);
	printf("hosts=updated\n");
}

/*
 * Step 3: bind-mount a fresh boot_id over the procfs file, then verify it.
 *
 * boot_id is derived once at boot and cannot be changed through sysctl, so a
 * bind mount is the only way to give each clone its own value. Scope, and why
 * this is not a security boundary on its own:
 *
 *  - The mount lives in this mount namespace only. A container with its own
 *    procfs mount still reads the kernel's captured boot_id.
 *  - Retries and later reseals of the same VM stack mounts; unmount the
 *    existing one first so the value is replaced rather than shadowed.
 *  - It survives `systemctl daemon-reexec` (same namespace), but a tenant with
 *    guest root can unmount it; the CRNG reseed and machine-id do not depend on
 *    it, and random/uuid diverges because the CRNG was reseeded, not because
 *    boot_id changed.
 */
static void reseal_boot_id(const char *boot_id)
{
	char line[64];
	char readback[64];
	struct stat st;
	size_t len;
	int n;
	int got;

	n = snprintf(line, sizeof(line), "%s\n", boot_id);
	if (mkdir(RESEAL_DIR, 0755) != 0 && errno != EEXIST)
		fail("cannot create %s", RESEAL_DIR);
	if (lstat(BOOT_ID_FILE, &st) == 0 && !S_ISREG(st.st_mode) && unlink(BOOT_ID_FILE) != 0)
		fail("cannot remove %s", BOOT_ID_FILE);
	write_file(BOOT_ID_FILE, line, (size_t)n, 0444);
	len = strlen(line);
	/* Replace an earlier mount instead of stacking another one on top. */
	if (umount2(BOOT_ID_PROC_PATH, MNT_DETACH) != 0 && errno != EINVAL &&
	    errno != ENOENT)
		fail("cannot unmount an earlier boot_id mount on %s", BOOT_ID_PROC_PATH);
	if (mount(BOOT_ID_FILE, BOOT_ID_PROC_PATH, NULL, MS_BIND, NULL) != 0)
		fail("bind mount of %s over %s failed", BOOT_ID_FILE, BOOT_ID_PROC_PATH);
	got = read_file(BOOT_ID_PROC_PATH, readback, sizeof(readback));
	if (got != n || strncmp(readback, line, (size_t)n) != 0)
		fail("boot_id readback mismatch");
	printf("boot_id=%s\n", boot_id);
	printf("boot_id_bytes=%zu\n", len);
}

/*
 * Step 4: put the guest clock on host time and verify it.
 *
 * A snapshot parked for days restores the wall clock captured at snapshot time.
 * The kernel's kvmclock correction usually hides that, but not across a host
 * suspend or a host clock step. This can step the guest clock *backwards* if
 * the golden's clock was ahead of the host's; that is the intended direction
 * (host time wins) and is recorded as clock_offset_ms.
 */
static void reseal_clock(long long clock_ns)
{
	struct timespec host;
	struct timespec before;
	struct timespec after;
	long long offset_ms;
	long long delta_ms;

	if (clock_ns <= 0)
		fail("invalid --clock-ns argument");
	host.tv_sec = (time_t)(clock_ns / 1000000000LL);
	host.tv_nsec = (long)(clock_ns % 1000000000LL);
	if (clock_gettime(CLOCK_REALTIME, &before) != 0)
		fail("clock_gettime failed");
	if (clock_settime(CLOCK_REALTIME, &host) != 0)
		fail("clock_settime failed");
	if (clock_gettime(CLOCK_REALTIME, &after) != 0)
		fail("clock_gettime failed");
	offset_ms = (long long)(before.tv_sec - host.tv_sec) * 1000LL +
		    (long long)(before.tv_nsec - host.tv_nsec) / 1000000LL;
	/* The set clock must be what was requested, within a second. */
	delta_ms = (long long)(after.tv_sec - host.tv_sec) * 1000LL +
		   (long long)(after.tv_nsec - host.tv_nsec) / 1000000LL;
	if (delta_ms > 1000 || delta_ms < -1000)
		fail("clock readback is %lld ms from the requested time", delta_ms);
	printf("clock_offset_ms=%lld\n", offset_ms);
	printf("clock_delta_ms=%lld\n", delta_ms);
}

static void usage(void)
{
	fputs("usage: aenv-reseal-helper --seed-file <path> --machine-id <hex32> "
	      "--hostname <name> --boot-id <uuid> --clock-ns <unix ns>\n",
	      stderr);
	exit(2);
}

int main(int argc, char **argv)
{
	const char *seed_file = NULL;
	const char *machine_id = NULL;
	const char *hostname = NULL;
	const char *boot_id = NULL;
	long long clock_ns = 0;
	uint8_t seed[SEED_BYTES];
	size_t i;

	for (i = 1; i < (size_t)argc; i++) {
		const char *arg = argv[i];

		if (i + 1 >= (size_t)argc)
			usage();
		if (strcmp(arg, "--seed-file") == 0)
			seed_file = argv[++i];
		else if (strcmp(arg, "--machine-id") == 0)
			machine_id = argv[++i];
		else if (strcmp(arg, "--hostname") == 0)
			hostname = argv[++i];
		else if (strcmp(arg, "--boot-id") == 0)
			boot_id = argv[++i];
		else if (strcmp(arg, "--clock-ns") == 0)
			clock_ns = strtoll(argv[++i], NULL, 10);
		else
			usage();
	}
	if (seed_file == NULL || machine_id == NULL || hostname == NULL ||
	    boot_id == NULL || clock_ns == 0)
		usage();
	if (strlen(machine_id) != 32)
		usage();
	if (strlen(hostname) == 0 || strlen(hostname) > 63)
		usage();
	if (strlen(boot_id) != 36)
		usage();

	/* Security-critical first: consume the seed and stop the shared CRNG
	 * stream before anything else runs. */
	read_seed(seed_file, seed, sizeof(seed));
	reseed_crng(seed, sizeof(seed));
	explicit_bzero(seed, sizeof(seed));
	reseal_clock(clock_ns);
	reseal_identity(machine_id, hostname);
	reseal_hosts(hostname);
	reseal_boot_id(boot_id);

	/*
	 * Every value above was read back and compared before this line, so it
	 * echoes what the guest actually reports, not what was requested.
	 */
	printf("reseal ok machine_id=%s hostname=%s boot_id=%s\n", machine_id,
	       hostname, boot_id);
	return 0;
}
