/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef TB_UC_H
#define TB_UC_H

#include <linux/ioctl.h>

/* Immediate unsigned long arguments on 64-bit Linux. See docs/abi.md. */
#define UC_QPN     _IO('u', 0x40)
#define UC_CONNECT _IO('u', 0x41)
#define UC_DRAIN   _IO('u', 0x42)
#define UC_DEPTH   _IO('u', 0x45)
#define UC_SEND    _IO('u', 0x46)
#define UC_STOP    _IO('u', 0x47)
#define UC_POST_RX _IO('u', 0x48)
#define UC_RECV    _IO('u', 0x49)

#endif
