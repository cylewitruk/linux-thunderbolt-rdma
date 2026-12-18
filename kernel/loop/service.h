/* SPDX-License-Identifier: GPL-2.0 */
/* Test module only. No driver registration, real host or bus traffic. */
static struct tb test_domain;
static struct tb_xdomain test_xd;
static struct peer *test_peer;

/* Offline from the same ordered queue as connection and release. */
static void simulate_unplug(struct work_struct *work)
{
	/* A later simulated system resume must not resurrect a removed peer. */
	mutex_lock(&registry);
	test_peer->removing = true;
	mutex_unlock(&registry);

	mutex_lock(&test_domain.lock);
	test_xd.is_unplugged = true;
	offline(test_peer);
	mutex_unlock(&test_domain.lock);
}
static DECLARE_WORK(unplug_work, simulate_unplug);

/* The loopback topology exists until the module is unloaded. */
static int unplug(void)
{
	queue_work(test_domain.wq, &unplug_work);
	flush_work(&unplug_work);
	return 0;
}

/* The PCI notifier drains outside the domain lock. NHI removal then
 * enters the locked path from a task outside the ordered queue.
 */
static int remove_controller(void)
{
	pause_peers(test_domain.dev.parent);
	flush_work(&test_peer->pause);
	simulate_unplug(NULL);
	return 0;
}

/* Model two ends on a single shared namespace of inbound and outbound paths. */
int uc_register(void)
{
	int rc;

	test_domain.wq = alloc_ordered_workqueue("tbuc_loop", 0);
	if (!test_domain.wq)
		return -ENOMEM;
	mutex_init(&test_domain.lock);
	/* A private identity for selecting this controller in pause_peers. */
	test_domain.dev.parent = &test_xd.dev;
	test_xd.tb = &test_domain;
	test_xd.local_max_hopid = 63;
	test_xd.remote_max_hopid = 63;
	ida_init(&test_xd.in_hopids);
	ida_init(&test_xd.out_hopids);
	rc = publish(&test_xd, NULL, "loop", &test_peer);
	if (rc)
		destroy_workqueue(test_domain.wq);
	return rc;
}

/* No live files remain once module unload starts. */
void uc_unregister(void)
{
	withdraw(test_peer);
	destroy_workqueue(test_domain.wq);
	ida_destroy(&test_xd.in_hopids);
	ida_destroy(&test_xd.out_hopids);
}
