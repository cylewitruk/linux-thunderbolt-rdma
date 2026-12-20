/* SPDX-License-Identifier: GPL-2.0 */
#ifndef TB_UC_BRIDGE_H
#define TB_UC_BRIDGE_H

#include <linux/dma-direction.h>
#include <linux/thunderbolt.h>

#define FRAME_BYTES 4096UL

/* C layout shared with frame::Header. */
struct uc_header {
	u16 size;
	u8 sof, eof;
};

/* Each host page has one binding. Coherent pages need no sync calls. */
struct uc_page {
	dma_addr_t dma;
	struct device *sync;
};

/* The CPU allocation survives STOP, the DMA mappings do not. */
struct uc_arena {
	void *data;
#ifndef UC_LOOP
	struct device *dev;
	enum dma_data_direction direction;
	size_t mapped;
	struct uc_page pages[];
#endif
};

struct uc_span {
	struct uc_arena *area;
	size_t offset;
};

struct uc_slots;
struct uc_peer;
struct uc_file;

static_assert(sizeof(struct uc_header) == 4);
static_assert(offsetof(struct uc_header, sof) == 2);
static_assert(offsetof(struct uc_header, eof) == 3);
static_assert(sizeof(struct uc_span) == 2 * sizeof(size_t));

const struct uc_peer *uc_peer_new(struct tb_xdomain *xd);
void uc_peer_put(const struct uc_peer *peer);
void uc_offline(const struct uc_peer *peer);
void uc_resume(const struct uc_peer *peer, struct tb_xdomain *xd);
int uc_open(const struct uc_peer *peer, int first, struct uc_file **out);
void uc_close(struct uc_file *file);
int uc_query(const struct uc_file *file, bool depth);
int uc_connect(const struct uc_file *file, unsigned long remote);
int uc_stop(const struct uc_file *file);
int uc_map(const struct uc_file *file, struct vm_area_struct *vma, size_t len, bool rx);
int uc_transfer(const struct uc_file *file, void __user *data, size_t len, bool write);
int uc_post(const struct uc_file *file, u64 arg, bool write);

struct workqueue_struct *uc_queue(struct tb_xdomain *xd);
bool uc_pausing(void);
int uc_map_pages(struct tb_ring *ring, struct vm_area_struct *vma, struct uc_arena **out);
void uc_unmap_pages(struct uc_arena *area);
void uc_free_pages(struct uc_arena *area);
int uc_register(void);
void uc_unregister(void);
struct tb_ring *uc_ring(struct tb_xdomain *xd, int size, int tx_hop);
void uc_ring_stop(struct tb_ring *ring);
int uc_hop(struct tb_ring *ring);
struct uc_slots *uc_pool(struct tb_ring *ring, size_t count, bool mapped);
void uc_release(struct tb_ring *ring, struct uc_slots *pool, size_t count);
void uc_space_rx_pair(bool refill);
int uc_enqueue(struct tb_ring *ring, struct uc_slots *pool, size_t index,
	       struct uc_header header, const struct uc_span *span, size_t segment);
int uc_completed(struct uc_slots *pool, size_t index, struct uc_header *header);
int uc_copy(struct uc_slots *pool, size_t index, void __user *user,
	    size_t size, bool write);
#endif
