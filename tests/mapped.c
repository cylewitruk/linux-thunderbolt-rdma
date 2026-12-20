// SPDX-License-Identifier: GPL-2.0-only
/* Keep the checked system calls active even in optimized example builds. */
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>
#include "tb_uc.h"

/* Exercise the 64-bit ioctl layout used by external providers. */
_Static_assert(sizeof(unsigned long) == 8, "requires a 64-bit client");
_Static_assert(UC_QPN == 0x7540 && UC_CONNECT == 0x7541 && UC_DRAIN == 0x7542 &&
	       UC_DEPTH == 0x7545 && UC_SEND == 0x7546 && UC_STOP == 0x7547 &&
	       UC_POST_RX == 0x7548 && UC_RECV == 0x7549, "unexpected ioctl numbers");

/* The loop controller completes synchronously. Check a short final frame
 * and use different nonzero offsets to catch truncation of packed spans.
 */
int main(void)
{
	const unsigned long frame = 4096, capacity = 2 * frame, len = frame + 17;
	int a = open("/dev/tbuc-loop", O_RDWR);
	int b = open("/dev/tbuc-loop", O_RDWR);
	assert(a >= 0 && b >= 0);

	int qa = ioctl(a, UC_QPN, 0UL), qb = ioctl(b, UC_QPN, 0UL);
	assert(qa > 0 && qb > 0 && qa != qb);
	assert(ioctl(a, UC_DEPTH, 0UL) >= 4);
	assert(ioctl(a, UC_STOP, 0UL) == -1 && errno == ENOTCONN);
	assert(ioctl(a, UC_CONNECT, 1UL << 32) == -1 && errno == EINVAL);
	assert(ioctl(a, UC_QPN, 0UL) == qa);

	unsigned char *tx = mmap(NULL, 3 * frame, PROT_READ | PROT_WRITE,
				 MAP_SHARED, a, 0);
	unsigned char *rx = mmap(NULL, 4 * frame, PROT_READ | PROT_WRITE,
				 MAP_SHARED, b, sysconf(_SC_PAGESIZE));
	assert(tx != MAP_FAILED && rx != MAP_FAILED);

	/* The default reservation leaves path 8 free on receive as well. */
	assert((qa >> 8) == 8 || (qa >> 8) == 9);
	if ((qa >> 8) == 9) {
		int other = open("/dev/tbuc-loop", O_RDWR);

		assert(other >= 0);
		assert(ioctl(other, UC_CONNECT, 0x820UL) == -1 && errno == EINVAL);
		assert(close(other) == 0);
	}

	/* Exercise the observed Apple suffixes through the kernel path. */
	assert(ioctl(a, UC_CONNECT, (unsigned long)qb | 0x20UL) == 0);
	assert(ioctl(b, UC_CONNECT, (unsigned long)qa | 0x10UL) == 0);

	/* Fail without publishing a partial descriptor or consuming RX credit. */
	assert(ioctl(a, UC_CONNECT, (unsigned long)qb) == -1 && errno == EALREADY);
	assert(ioctl(a, UC_SEND, (1UL << 32) | len) == -1 && errno == EINVAL);
	assert(ioctl(a, UC_SEND, (2 * frame << 32) | len) == -1 && errno == EINVAL);
	assert(ioctl(b, UC_POST_RX, len) == -1 && errno == EINVAL);
	assert(ioctl(b, UC_POST_RX, 0UL) == -1 && errno == EINVAL);
	assert(ioctl(b, UC_POST_RX, (0xfffff000UL << 32) | frame) == -1 && errno == EINVAL);
	assert(ioctl(a, UC_DRAIN, 0UL) == 0);

	for (unsigned long i = 0; i < len; i++)
		tx[frame + i] = (unsigned char)(i ^ (i >> 12));

	assert(ioctl(b, UC_POST_RX, (2 * frame << 32) | capacity) == (int)capacity);
	assert(ioctl(b, UC_RECV, capacity) == -1 && errno == EAGAIN);
	assert(ioctl(a, UC_SEND, (frame << 32) | len) == (int)len);
	assert(ioctl(b, UC_RECV, capacity) == (int)len);
	assert(ioctl(a, UC_DRAIN, 0UL) == 0);
	assert(!memcmp(tx + frame, rx + 2 * frame, len));

	assert(ioctl(a, UC_STOP, 0UL) == 0);
	assert(ioctl(b, UC_STOP, 0UL) == 0);
	assert(ioctl(a, UC_SEND, len) == -1 && errno == ENODEV);
	assert(close(a) == 0 && close(b) == 0);
	assert(!memcmp(tx + frame, rx + 2 * frame, len));
	assert(munmap(tx, 3 * frame) == 0 && munmap(rx, 4 * frame) == 0);
	return 0;
}
