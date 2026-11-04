// SPDX-License-Identifier: Apache-2.0
//
// rngprobe - take timestamped /dev/urandom samples for the VMGenID snapshot
// test. Prints one line per sample:
//
//   S <index> <monotonic-before> <monotonic-after> <16 bytes as hex>
//
// The two CLOCK_MONOTONIC readings bracket the read(2) so the comparator can
// tell whether a sample was taken before or after a kernel log timestamp
// without relying on shell fork timing. Linked statically; see
// kernel/vmgenid-snapshot-test.sh.
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>

static double now(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (double)ts.tv_sec + (double)ts.tv_nsec / 1e9;
}

int main(int argc, char **argv)
{
	int samples = argc > 1 ? atoi(argv[1]) : 400;
	unsigned char buf[16];
	int fd;

	fd = open("/dev/urandom", O_RDONLY);
	if (fd < 0) {
		perror("open /dev/urandom");
		return 1;
	}
	for (int i = 0; i < samples; i++) {
		double before, after;

		before = now();
		if (read(fd, buf, sizeof(buf)) != (ssize_t)sizeof(buf)) {
			perror("read /dev/urandom");
			return 1;
		}
		after = now();
		printf("S %d %.6f %.6f ", i, before, after);
		for (size_t j = 0; j < sizeof(buf); j++)
			printf("%02x", buf[j]);
		putchar('\n');
		fflush(stdout);
		struct timespec sleep_for = { .tv_nsec = 10 * 1000 * 1000 };
		nanosleep(&sleep_for, NULL);
	}
	return 0;
}
