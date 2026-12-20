// SPDX-License-Identifier: GPL-2.0
/* NHI descriptor bitfields, inline DMA operations and user access. */
#include <linux/delay.h>
#include <linux/dma-mapping.h>
#include <linux/interrupt.h>
#include <linux/slab.h>
#include <linux/uaccess.h>
#include "bridge.h"

struct uc_slot {
	struct ring_frame frame;
	void *data;
	dma_addr_t original;
#ifdef UC_LOOP
	void *payload;
#else
	struct device *sync;
#endif
	int status;
};

/* Shared by the ring and its fixed descriptor array until ring stop. */
struct uc_slots {
	struct tb_ring *ring;
	bool polling;
	struct uc_slot slots[];
};

/* Publish completion only after the NHI and driver have finished with the slot. */
static void finished(struct tb_ring *ring, struct ring_frame *frame, bool canceled)
{
	struct uc_slot *slot = container_of(frame, struct uc_slot, frame);
	int status = 0;

	if (canceled)
		status = -ESHUTDOWN;
	else if (!ring->is_tx &&
		 (frame->flags & (RING_DESC_CRC_ERROR | RING_DESC_BUFFER_OVERRUN)))
		status = -EBADMSG;
#ifndef UC_LOOP
	if (unlikely(slot->sync))
		dma_sync_single_for_cpu(slot->sync, frame->buffer_phy, FRAME_BYTES,
					ring->is_tx ? DMA_TO_DEVICE : DMA_FROM_DEVICE);
#endif
	/* Pair with uc_completed before exposing frame data to the reader. */
	smp_store_release(&slot->status, status);
}

#ifdef UC_LOOP
#include "loop/rings.h"
#else
/* The NHI masks this ring before invoking us. Leave it in polling mode
 * until stop. The file owner drives completions and teardown synchronizes
 * with the interrupt through the ring lock.
 */
static void start_poll(void *data)
{
	struct uc_slots *pool = data;

	/* Hand off the masked ring to uc_completed. */
	smp_store_release(&pool->polling, true);
}

/* End the polling interval before tb_ring_stop masks the ring. Exclude
 * this ring's dedicated IRQ so a pending completion cannot start a second
 * interval between unmask and stop. No ring or NHI lock is held here.
 */
void uc_ring_stop(struct tb_ring *ring)
{
	if (!ring->start_poll) {
		tb_ring_stop(ring);
		return;
	}

	disable_irq(ring->irq);
	tb_ring_poll_complete(ring);
	tb_ring_stop(ring);
	enable_irq(ring->irq);
}

/* Enable end-to-end credits in both directions. Collective senders may
 * get ahead of posted receives, even when request/reply traffic works.
 */
struct tb_ring *uc_ring(struct tb_xdomain *xd, int size, int tx_hop)
{
	if (tx_hop < 0)
		return tb_ring_alloc_tx(xd->tb->nhi, -1, size,
					RING_FLAG_FRAME | RING_FLAG_E2E);
	return tb_ring_alloc_rx(xd->tb->nhi, -1, size, RING_FLAG_FRAME | RING_FLAG_E2E,
				tx_hop, BIT(1), BIT(2) | BIT(3), NULL, NULL);
}

/* Return a controller-visible page with a stable bus address. */
static void *allocate_page(struct tb_ring *ring, dma_addr_t *address)
{
	return dma_alloc_coherent(tb_ring_dma_device(ring), PAGE_SIZE, address, GFP_KERNEL);
}

/* Release a coherent page only after callback drain. */
static void release_page(struct tb_ring *ring, struct uc_slot *slot)
{
	dma_free_coherent(tb_ring_dma_device(ring), PAGE_SIZE, slot->data, slot->original);
}

/* Submit the descriptor to the physical controller. */
static int enqueue(struct tb_ring *ring, struct ring_frame *frame)
{
	return ring->is_tx ? tb_ring_tx(ring, frame) : tb_ring_rx(ring, frame);
}
#endif

/* Return the controller-assigned index. */
int uc_hop(struct tb_ring *ring)
{
	return ring->hop;
}

/* Keep allocations page-sized even on large-page hosts. Only the first
 * frame of each page owns the allocation. The software controller uses
 * individual frame-sized heap objects.
 */
#ifdef UC_LOOP
#define FRAMES_PER_ALLOC 1
#else
static_assert(!(PAGE_SIZE % FRAME_BYTES));
#define FRAMES_PER_ALLOC (PAGE_SIZE / FRAME_BYTES)
#endif

/* Release a complete pool or the successfully allocated prefix. */
void uc_release(struct tb_ring *ring, struct uc_slots *pool, size_t count)
{
	size_t i;

	for (i = 0; i < count; i += FRAMES_PER_ALLOC)
		if (pool->slots[i].data)
			release_page(ring, &pool->slots[i]);
	kvfree(pool);
}

/* Keep descriptor addresses stable until tb_ring_stop drains the callbacks. */
struct uc_slots *uc_pool(struct tb_ring *ring, size_t count, bool mapped)
{
	struct uc_slots *pool = kvzalloc(struct_size(pool, slots, count), GFP_KERNEL);
	size_t i;

	if (!pool)
		return NULL;
	for (i = 0; i < count; ++i) {
		struct uc_slot *slot = &pool->slots[i];

		if (!mapped && i % FRAMES_PER_ALLOC) {
			struct uc_slot *prev = slot - 1;

			slot->data = prev->data + FRAME_BYTES;
			slot->original = prev->original + FRAME_BYTES;
		} else if (!mapped) {
			slot->data = allocate_page(ring, &slot->original);
			if (!slot->data) {
				uc_release(ring, pool, i);
				return NULL;
			}
		}
		slot->frame.callback = finished;
		INIT_LIST_HEAD(&slot->frame.list);
	}
	pool->ring = ring;
#ifndef UC_LOOP
	/* TX allocation has no callback argument. Install both before
	 * tb_ring_start enables interrupts on either ring.
	 */
	if (ring->irq > 0) {
		ring->poll_data = pool;
		ring->start_poll = start_poll;
	}
#endif
	return pool;
}

/* Separate the last two doorbells of a mapped RX post. */
void uc_space_rx_pair(bool refill)
{
#ifndef UC_LOOP
	ndelay(refill ? 400 : 200);
#endif
}

/* A slot is exclusively owned by the controller from enqueue to callback. */
int uc_enqueue(struct tb_ring *ring, struct uc_slots *pool, size_t index,
	       struct uc_header header, const struct uc_span *span, size_t segment)
{
	struct uc_slot *slot = &pool->slots[index];
	size_t offset = span ? span->offset + segment * FRAME_BYTES : 0;

	/* Descriptors cycle independently of the application's slots. */
#ifdef UC_LOOP
	slot->payload = span ? span->area->data + offset : slot->data;
#else
	if (span) {
		struct uc_arena *area = span->area;
		struct uc_page *page = &area->pages[offset >> PAGE_SHIFT];

		slot->frame.buffer_phy = page->dma + offset_in_page(offset);
		slot->sync = page->sync;
		if (unlikely(slot->sync))
			dma_sync_single_for_device(slot->sync, slot->frame.buffer_phy,
						   FRAME_BYTES, area->direction);
	} else {
		slot->frame.buffer_phy = slot->original;
		slot->sync = NULL;
	}
#endif
	slot->frame.size = header.size;
	slot->frame.sof = header.sof;
	slot->frame.eof = header.eof;
	slot->frame.flags = 0;
	WRITE_ONCE(slot->status, -EAGAIN);
	dma_wmb();
	return enqueue(ring, &slot->frame);
}

/* Acquire the frame only after finished() published it. */
int uc_completed(struct uc_slots *pool, size_t index, struct uc_header *header)
{
	struct uc_slot *slot = &pool->slots[index];
	int rc;

	/* Pair with finished before reading descriptor or payload. */
	rc = smp_load_acquire(&slot->status);

#ifndef UC_LOOP
	/* Only the serialized head of the FIFO can be waiting here. Already
	 * completed descriptors may be revisited after a user copy fault.
	 */
	if (rc == -EAGAIN && smp_load_acquire(&pool->polling)) {
		struct ring_frame *frame = tb_ring_poll(pool->ring);

		if (!frame)
			return -EAGAIN;
		if (frame != &slot->frame)
			return -EIO;
		finished(pool->ring, frame, false);
		rc = READ_ONCE(slot->status);
	}
#endif
	if (rc)
		return rc;
	dma_rmb();
	header->size = slot->frame.size;
	header->sof = slot->frame.sof;
	header->eof = slot->frame.eof;
	return 0;
}

/* Never let a user fault hold up device removal. The file layer retries. */
int uc_copy(struct uc_slots *pool, size_t index, void __user *user, size_t size, bool write)
{
	unsigned long missed;

	if (size > FRAME_BYTES || !access_ok(user, size))
		return -EFAULT;
	pagefault_disable();
	if (write)
		missed = __copy_from_user_inatomic(pool->slots[index].data, user, size);
	else
		missed = __copy_to_user_inatomic(user, pool->slots[index].data, size);
	pagefault_enable();
	return missed ? -EFAULT : 0;
}
