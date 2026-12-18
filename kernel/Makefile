# SPDX-License-Identifier: GPL-2.0
# External build convenience only. Kbuild is authoritative.
KDIR ?= /lib/modules/$(shell uname -r)/build
MODULE := $(if $(filter 1,$(UC_LOOP)),tb_uc_loop,tb_uc)
SIGN_FILE ?= $(KDIR)/scripts/sign-file
SIGN_HASH ?= sha512

.PHONY: all sign clean
all:
	$(MAKE) -C "$(KDIR)" M="$(CURDIR)" modules

# Set SIGN_PRIV and SIGN_CERT to the local module key and certificate.
ifneq ($(filter sign,$(MAKECMDGOALS)),)
ifeq ($(and $(SIGN_PRIV),$(SIGN_CERT)),)
$(error Set SIGN_PRIV and SIGN_CERT or use scripts/ubuntu-kbuild.sh)
endif
endif
sign: all
	mkdir -p signed
	$(SIGN_RUNNER) "$(SIGN_FILE)" "$(SIGN_HASH)" "$(SIGN_PRIV)" "$(SIGN_CERT)" \
		$(MODULE).ko signed/$(MODULE).ko

clean:
	$(MAKE) -C "$(KDIR)" M="$(CURDIR)" clean
	$(RM) signed/tb_uc.ko signed/tb_uc_loop.ko
