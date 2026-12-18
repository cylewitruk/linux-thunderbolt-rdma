/* SPDX-License-Identifier: GPL-2.0 */
/* Test-only software controller for the production descriptor callbacks. */
#define LOOP_LIMIT 64

struct loop_ring {
	struct tb_ring ring;
	int path;
};

static DEFINE_MUTEX(controller);
static struct loop_ring *rings[LOOP_LIMIT * 2];

void loop_tb_ring_start(struct tb_ring *ring);
void uc_ring_stop(struct tb_ring *ring);
void loop_tb_ring_free(struct tb_ring *ring);
int loop_tb_xdomain_enable_paths(struct tb_xdomain *xd, int out, int tx, int in, int rx);
int loop_tb_xdomain_disable_paths(struct tb_xdomain *xd, int out, int tx, int in, int rx);

/* Pair FIFO descriptors until one direction runs out of credit. */
static void deliver(struct tb_ring *tx, struct tb_ring *rx)
{
	while (!list_empty(&tx->queue) && !list_empty(&rx->queue)) {
		struct ring_frame *src = list_first_entry(&tx->queue, struct ring_frame, list);
		struct ring_frame *dst = list_first_entry(&rx->queue, struct ring_frame, list);
		struct uc_slot *from = container_of(src, struct uc_slot, frame);
		struct uc_slot *to = container_of(dst, struct uc_slot, frame);

		list_del_init(&src->list);
		list_del_init(&dst->list);
		memcpy(to->payload, from->payload, src->size ?: FRAME_BYTES);
		dst->size = src->size;
		dst->sof = src->sof;
		dst->eof = src->eof;
		dst->flags = RING_DESC_COMPLETED;
		dst->callback(rx, dst, false);
		src->callback(tx, src, false);
	}
}

/* Resolve an exact path match on the opposite ring direction. */
static void pump(struct loop_ring *from)
{
	int i;

	if (!from->path)
		return;
	for (i = 1; i < ARRAY_SIZE(rings); ++i) {
		struct loop_ring *to = rings[i];

		if (!to || to->path != from->path || to->ring.is_tx == from->ring.is_tx)
			continue;
		if (from->ring.is_tx)
			deliver(&from->ring, &to->ring);
		else
			deliver(&to->ring, &from->ring);
		break;
	}
}

/* Use stable controller-local indices unrelated to virtual wire paths. */
struct tb_ring *uc_ring(struct tb_xdomain *xd, int size, int tx_hop)
{
	struct loop_ring *entry = kzalloc_obj(*entry);
	int i;

	if (!entry)
		return NULL;
	INIT_LIST_HEAD(&entry->ring.queue);
	entry->ring.is_tx = tx_hop < 0;
	mutex_lock(&controller);
	for (i = 1; i < ARRAY_SIZE(rings); ++i) {
		if (!rings[i]) {
			rings[i] = entry;
			entry->ring.hop = i;
			break;
		}
	}
	mutex_unlock(&controller);
	if (i == ARRAY_SIZE(rings)) {
		kfree(entry);
		return NULL;
	}
	return &entry->ring;
}

/* A software queue has no doorbell or DMA addresses. */
void loop_tb_ring_start(struct tb_ring *ring)
{
	ring->running = true;
}

/* Return all outstanding slots via the production cancellation callback. */
void uc_ring_stop(struct tb_ring *ring)
{
	struct ring_frame *frame, *next;

	mutex_lock(&controller);
	ring->running = false;
	list_for_each_entry_safe(frame, next, &ring->queue, list) {
		list_del_init(&frame->list);
		frame->callback(ring, frame, true);
	}
	mutex_unlock(&controller);
}

/* Release the ring after stop and callback drain. */
void loop_tb_ring_free(struct tb_ring *ring)
{
	mutex_lock(&controller);
	rings[ring->hop] = NULL;
	mutex_unlock(&controller);
	kfree(container_of(ring, struct loop_ring, ring));
}

/* Pair the two directions of this connection, including any queued receives. */
int loop_tb_xdomain_enable_paths(struct tb_xdomain *xd, int out, int tx, int in, int rx)
{
	mutex_lock(&xd->tb->lock);
	mutex_lock(&controller);
	rings[tx]->path = out;
	rings[rx]->path = in;
	pump(rings[tx]);
	pump(rings[rx]);
	mutex_unlock(&controller);
	mutex_unlock(&xd->tb->lock);
	return 0;
}

/* Prevent further completions before slot reclamation. */
int loop_tb_xdomain_disable_paths(struct tb_xdomain *xd, int out, int tx, int in, int rx)
{
	bool unplugged = xd->is_unplugged;
	int rc;

	/* The native manager skips the domain lock during locked removal. */
	if (!unplugged)
		mutex_lock(&xd->tb->lock);

	mutex_lock(&controller);
	rc = rings[tx]->ring.running || rings[rx]->ring.running ? -EBUSY : 0;
	rings[tx]->path = 0;
	rings[rx]->path = 0;
	mutex_unlock(&controller);
	if (!unplugged)
		mutex_unlock(&xd->tb->lock);
	return rc;
}

/* Host memory for the virtual controller. */
static void *allocate_page(struct tb_ring *ring, dma_addr_t *address)
{
	return kzalloc(FRAME_BYTES, GFP_KERNEL);
}

/* Release the software frame. */
static void release_page(struct tb_ring *ring, struct uc_slot *slot)
{
	kfree(slot->data);
}

/* Exercise the same backpressure and descriptor ownership as real delivery. */
static int enqueue(struct tb_ring *ring, struct ring_frame *frame)
{
	mutex_lock(&controller);
	list_add_tail(&frame->list, &ring->queue);
	pump(rings[ring->hop]);
	mutex_unlock(&controller);
	return 0;
}
