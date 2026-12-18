// SPDX-License-Identifier: GPL-2.0
/* Linux service registration, dynamic misc devices and VMA operations. */
#include <linux/dma-mapping.h>
#include <linux/vmalloc.h>
#include <linux/fs.h>
#include <linux/kref.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/pagemap.h>
#include <linux/pci.h>
#include <linux/slab.h>
#include <linux/suspend.h>
#include <linux/reboot.h>
#include <linux/uaccess.h>
#include "bridge.h"
#include "tb_uc.h"
#ifdef UC_LOOP
#include "loop/control.h"
#endif

/* Leave path 8 available for ThunderboltIP, even before its login. */
static bool allow_hop8;
module_param(allow_hop8, bool, 0444);
MODULE_PARM_DESC(allow_hop8, "Allow UC to reserve path 8 when ThunderboltIP is down (experimental)");

/* The service and notifier hold references to this registration. */
struct peer {
	struct miscdevice misc;
	struct kref refs;
	const struct uc_peer *state;
	struct list_head node;
	struct work_struct pause;
	bool visited;
	bool removing;
	struct tb_xdomain *xd;
};

/* No lifetime lock is held while a notifier waits for a domain worker. */
static DEFINE_MUTEX(registry);
static LIST_HEAD(peers);
static bool pausing;
static void pause_peer(struct work_struct *work);
static void pause_peers(struct device *controller);
static void resume_all(void);

/* Read the domain queue only while the Rust peer is online. */
struct workqueue_struct *uc_queue(struct tb_xdomain *xd)
{
	return xd->tb->wq;
}

/* Gate new opens throughout notifier traversal, including newly probed peers. */
bool uc_pausing(void)
{
	return READ_ONCE(pausing);
}

/* Only the registration object is shared with the notifier. */
static void free_peer(struct kref *refs)
{
	struct peer *peer = container_of(refs, struct peer, refs);

	uc_peer_put(peer->state);
	kfree(peer->misc.name);
	kfree(peer);
}

/* misc_open pins this registration until open returns. */
static int open_endpoint(struct inode *inode, struct file *file)
{
	struct peer *peer = container_of(file->private_data, struct peer, misc);
	struct uc_file *state;
	int rc;

	rc = uc_open(peer->state, allow_hop8 ? -1 : 9, &state);
	if (rc)
		return rc;
	file->private_data = state;
	return nonseekable_open(inode, file);
}

/* A VMA pins the file until its last mapping is gone. */
static int close_endpoint(struct inode *inode, struct file *file)
{
	uc_close(file->private_data);
	return 0;
}

/* Ring stop has returned all outstanding slots to the CPU. */
void uc_unmap_pages(struct uc_arena *area)
{
#ifndef UC_LOOP
	while (area->mapped) {
		struct uc_page *page = &area->pages[--area->mapped];

		dma_unmap_page_attrs(area->dev, page->dma, PAGE_SIZE,
				     area->direction, DMA_ATTR_SKIP_CPU_SYNC);
	}
	area->dev = NULL;
#endif
}

/* The file remains the owner even after the controller has gone. */
void uc_free_pages(struct uc_arena *area)
{
	vfree(area->data);
	kvfree(area);
}

/* Retain ordinary zeroed pages across unplug. Keep DMA addresses only
 * through ring retirement. Partial failures unwind the mapped prefix.
 */
int uc_map_pages(struct tb_ring *ring, struct vm_area_struct *vma, struct uc_arena **out)
{
	size_t len = vma->vm_end - vma->vm_start;
	struct uc_arena *area;
	int rc = -ENOMEM;

#ifdef UC_LOOP
	area = kzalloc_obj(*area);
#else
	area = kvzalloc(struct_size(area, pages, len >> PAGE_SHIFT), GFP_KERNEL);
#endif
	if (!area)
		return -ENOMEM;
	area->data = vmalloc_user(len);
	if (!area->data)
		goto fail;
#ifndef UC_LOOP
	area->dev = tb_ring_dma_device(ring);
	/* The original mmap offset selects the direction before remapping. */
	area->direction = vma->vm_pgoff ? DMA_FROM_DEVICE : DMA_TO_DEVICE;
	while (area->mapped < len >> PAGE_SHIFT) {
		struct uc_page *page = &area->pages[area->mapped];
		void *addr = area->data + (area->mapped << PAGE_SHIFT);

		page->dma = dma_map_page_attrs(area->dev, vmalloc_to_page(addr), 0,
					       PAGE_SIZE, area->direction,
					       DMA_ATTR_SKIP_CPU_SYNC);
		if (dma_mapping_error(area->dev, page->dma))
			goto fail;
		if (dma_need_sync(area->dev, page->dma))
			page->sync = area->dev;
		area->mapped++;
	}
#endif
	vma->vm_pgoff = 0;
	vm_flags_set(vma, VM_DONTDUMP | VM_DONTEXPAND | VM_DONTCOPY);
	rc = remap_vmalloc_range(vma, area->data, 0);
	if (rc)
		goto fail;
	*out = area;
	return 0;
fail:
	uc_unmap_pages(area);
	uc_free_pages(area);
	return rc;
}

/* Page offset 1 selects RX and 0 selects TX. */
static int map_area(struct file *file, struct vm_area_struct *vma)
{
	size_t len = vma->vm_end - vma->vm_start;

	if (vma->vm_pgoff > 1 || !(vma->vm_flags & VM_SHARED))
		return -EINVAL;
	return uc_map(file->private_data, vma, len, vma->vm_pgoff == 1);
}

#ifdef UC_LOOP
static int unplug(void);
static int remove_controller(void);
#endif

/* Validate the full command, including its type and size bits. */
static long control(struct file *file, unsigned int cmd, unsigned long arg)
{
	const struct uc_file *ep = file->private_data;

	switch (cmd) {
#ifdef UC_LOOP
	case UC_LOOP_PAUSE:
		pause_peers(NULL);
		resume_all();
		return 0;
	case UC_LOOP_REMOVE:
		return remove_controller();
	case UC_LOOP_UNPLUG:
		return unplug();
#endif
	case UC_DRAIN:
		return uc_transfer(ep, NULL, 0, false);
	case UC_RECV:
		if (!arg || arg > U32_MAX || arg % FRAME_BYTES)
			return -EINVAL;
		return uc_transfer(ep, NULL, arg, false);
	case UC_SEND:
	case UC_POST_RX:
		return uc_post(ep, arg, cmd == UC_SEND);
	case UC_STOP:
		return uc_stop(ep);
	case UC_DEPTH:
	case UC_QPN:
		return uc_query(ep, cmd == UC_DEPTH);
	case UC_CONNECT:
		return uc_connect(ep, arg);
	default:
		return -ENOTTY;
	}
}

/* Retry faults outside the lifetime lock. The Rust side has not committed
 * the operation when returning EFAULT. A second fault goes back to the caller.
 */
static ssize_t message(struct file *file, char __user *data, size_t len, bool write)
{
	const struct uc_file *ep = file->private_data;
	int rc;

	if (!len)
		return 0;
	if (!data || !access_ok(data, len))
		return -EFAULT;
	rc = uc_transfer(ep, data, len, write);
	if (rc != -EFAULT)
		return rc;
	if (write ? fault_in_readable(data, len) : fault_in_safe_writeable(data, len))
		return -EFAULT;
	return uc_transfer(ep, data, len, write);
}

/* Receive one message into a posted slot. */
static ssize_t receive(struct file *file, char __user *data, size_t size, loff_t *offset)
{
	return message(file, data, size, false);
}

/* Submit one message. UC_DRAIN reports the remaining TX frame count. */
static ssize_t transmit(struct file *file, const char __user *data, size_t size, loff_t *offset)
{
	return message(file, (char __user *)data, size, true);
}

static const struct file_operations ops = {
	.owner = THIS_MODULE,
	.open = open_endpoint,
	.release = close_endpoint,
	.mmap = map_area,
	.read = receive,
	.write = transmit,
	.unlocked_ioctl = control,
};

/* Publish a device without allocating a DMA path until connect. */
static int publish(struct tb_xdomain *xd, struct device *parent, const char *name,
		   struct peer **result)
{
	struct peer *peer;
	int rc;

	peer = kzalloc_obj(*peer);
	if (!peer)
		return -ENOMEM;
	kref_init(&peer->refs);
	peer->state = uc_peer_new(xd);
	if (!peer->state) {
		kfree(peer);
		return -ENOMEM;
	}
	INIT_WORK(&peer->pause, pause_peer);
	peer->xd = xd;
	peer->misc.minor = MISC_DYNAMIC_MINOR;
	peer->misc.name = kasprintf(GFP_KERNEL, "tbuc-%s", name);
	peer->misc.parent = parent;
	peer->misc.mode = 0600;
	peer->misc.fops = &ops;
	mutex_lock(&registry);
	/* A late probe must not publish after the PCI unbind walk. The
	 * driver core sets this state before BUS_NOTIFY_UNBIND_DRIVER.
	 */
#ifndef UC_LOOP
	if (READ_ONCE(xd->tb->dev.parent->links.status) == DL_DEV_UNBINDING)
		rc = -ENODEV;
	else
#endif
		rc = peer->misc.name ? misc_register(&peer->misc) : -ENOMEM;
	if (!rc)
		list_add_tail(&peer->node, &peers);
	mutex_unlock(&registry);
	if (rc) {
		kref_put(&peer->refs, free_peer);
		return rc;
	}
	*result = peer;
	return 0;
}

/* The domain remains live until every detached path has retired. */
static void offline(struct peer *peer)
{
	uc_offline(peer->state);
}

/* The notifier runs before driver-core suspend/shutdown takes device locks.
 * Draining here instead of under a service lock avoids waiting on unplug.
 */
static void pause_peer(struct work_struct *work)
{
	offline(container_of(work, struct peer, pause));
}

/* Pin the registration while waiting outside the registry. A controller
 * drain is permanent. A system pause blocks all opens until resume.
 */
static void pause_peers(struct device *controller)
{
	struct peer *peer;

	mutex_lock(&registry);
	if (!controller)
		WRITE_ONCE(pausing, true);
again:
	list_for_each_entry(peer, &peers, node) {
		if (peer->removing)
			continue;
		if (controller) {
			if (peer->xd->tb->dev.parent != controller)
				continue;
			peer->removing = true;
		} else {
			if (peer->visited)
				continue;
			peer->visited = true;
		}
		kref_get(&peer->refs);
		queue_work(peer->xd->tb->wq, &peer->pause);
		mutex_unlock(&registry);
		flush_work(&peer->pause);
		kref_put(&peer->refs, free_peer);
		mutex_lock(&registry);
		goto again;
	}
	mutex_unlock(&registry);
}

/* Previously issued files remain dead. Only new opens may create paths. */
static void resume_all(void)
{
	struct peer *peer;

	mutex_lock(&registry);
	list_for_each_entry(peer, &peers, node) {
		if (!peer->visited || peer->removing)
			continue;
		peer->visited = false;
		uc_resume(peer->state, peer->xd);
	}
	WRITE_ONCE(pausing, false);
	mutex_unlock(&registry);
}

/* Deregister before dropping the service reference held across misc_open. */
static void withdraw(struct peer *peer)
{
	mutex_lock(&registry);
	list_del(&peer->node);
	mutex_unlock(&registry);
	misc_deregister(&peer->misc);
	cancel_work_sync(&peer->pause);
	offline(peer);
	kref_put(&peer->refs, free_peer);
}

#ifdef UC_LOOP
#include "loop/service.h"
#else
/* Binary property keys ending in ASCII AD and CA. */
static const char ad[] = "\xff\xff\xff\xff\xff\xff\x41\x44";
static const char ca[] = "\xff\xff\xff\xff\xff\xff\x43\x41";
static struct tb_property_dir *directory;

/* Match the binary service key as well as the versioned protocol tuple. */
static int probe(struct tb_service *svc, const struct tb_service_id *id)
{
	struct peer *peer;
	int rc;

	if (strcmp(svc->key, ad))
		return -ENODEV;
	rc = publish(tb_service_parent(svc), &svc->dev, dev_name(&svc->dev), &peer);
	if (!rc) {
		tb_service_set_drvdata(svc, peer);
		dev_info(&svc->dev, "AD/FA57 endpoint /dev/%s prtcstns=%#x\n",
			 peer->misc.name, svc->prtcstns);
	}
	return rc;
}

/* The device core serializes removal with suspend and resume. */
static void remove_peer(struct tb_service *svc)
{
	withdraw(tb_service_get_drvdata(svc));
	tb_service_set_drvdata(svc, NULL);
}

/* Quiesce before acquiring driver-core device locks, including on reboot. */
static int sleep_event(struct notifier_block *block, unsigned long event, void *data)
{
	switch (event) {
	case PM_HIBERNATION_PREPARE:
	case PM_RESTORE_PREPARE:
	case PM_SUSPEND_PREPARE:
		pause_peers(NULL);
		break;
	case PM_POST_HIBERNATION:
	case PM_POST_RESTORE:
	case PM_POST_SUSPEND:
		resume_all();
		break;
	}
	return NOTIFY_OK;
}

/* Reboot notifications precede shutdown of the individual devices. */
static int reboot_event(struct notifier_block *block, unsigned long event, void *data)
{
	pause_peers(NULL);
	return NOTIFY_OK;
}

/* NHI removal can take the domain lock outside its ordered queue.
 * Drain this controller before its remove callback acquires that lock.
 */
static int pci_event(struct notifier_block *block, unsigned long event, void *data)
{
	if (event == BUS_NOTIFY_UNBIND_DRIVER)
		pause_peers(data);
	return NOTIFY_DONE;
}

static struct notifier_block pci_notifier = { .notifier_call = pci_event };
static struct notifier_block sleep_notifier = { .notifier_call = sleep_event };
static struct notifier_block reboot_notifier = { .notifier_call = reboot_event };

static const struct tb_service_id services[] = {
	{
		.match_flags = TBSVC_MATCH_PROTOCOL_ID | TBSVC_MATCH_PROTOCOL_VERSION |
			       TBSVC_MATCH_PROTOCOL_REVISION,
		.protocol_id = 0xfa57,
		.protocol_version = 1,
		.protocol_revision = 0,
	},
	{}
};

static struct tb_service_driver driver = {
	.driver = {
		.name = "tb_uc",
		.owner = THIS_MODULE,
		/* Manual unbind would take the service lock before the
		 * domain lock, opposite to physical unplug.
		 */
		.suppress_bind_attrs = true,
	},
	.probe = probe,
	.remove = remove_peer,
	.id_table = services,
};

/* Advertise this host's service with a fresh UUID like the native provider. */
int uc_register(void)
{
	uuid_t uuid;
	int rc;

	uuid_gen(&uuid);
	directory = tb_property_create_dir(&uuid);
	if (!directory)
		return -ENOMEM;
	rc = tb_property_add_immediate(directory, "prtcid", 0xfa57);
	rc = rc ?: tb_property_add_immediate(directory, "prtcvers", 1);
	rc = rc ?: tb_property_add_immediate(directory, "prtcrevs", 0);
	rc = rc ?: tb_property_add_immediate(directory, "prtcstns", 0);
	rc = rc ?: tb_property_add_immediate(directory, ca, 1);
	rc = rc ?: tb_register_property_dir(ad, directory);
	if (rc)
		goto free_directory;
	rc = register_pm_notifier(&sleep_notifier);
	if (rc)
		goto unpublish;
	rc = register_reboot_notifier(&reboot_notifier);
	if (rc)
		goto unregister_pm;
	rc = bus_register_notifier(&pci_bus_type, &pci_notifier);
	if (rc)
		goto unregister_reboot;
	rc = tb_register_service_driver(&driver);
	if (!rc)
		return 0;
	bus_unregister_notifier(&pci_bus_type, &pci_notifier);
unregister_reboot:
	unregister_reboot_notifier(&reboot_notifier);
unregister_pm:
	unregister_pm_notifier(&sleep_notifier);
unpublish:
	tb_unregister_property_dir(ad, directory);
free_directory:
	tb_property_free_dir(directory);
	return rc;
}

/* Unbind all peers before withdrawing the property. */
void uc_unregister(void)
{
	unregister_reboot_notifier(&reboot_notifier);
	unregister_pm_notifier(&sleep_notifier);
	tb_unregister_service_driver(&driver);
	bus_unregister_notifier(&pci_bus_type, &pci_notifier);
	tb_unregister_property_dir(ad, directory);
	tb_property_free_dir(directory);
}

#endif
