#!/usr/bin/env bash
# Run in a disposable Ubuntu 26.04 container. The host kernel is unrelated.
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
apt-get update
apt-get install -y --no-install-recommends build-essential binutils bindgen \
    linux-headers-generic libelf-dev flex bison kmod
headers=(/usr/src/linux-headers-*-generic)
kdir=${headers[0]}
kernel=${kdir##*/linux-headers-}
grep -qx 'CONFIG_RUST=y' "$kdir/.config"
series=$(sed -n 's/^CONFIG_RUSTC_VERSION_TEXT="rustc \([0-9]*\.[0-9]*\)\..*/\1/p' "$kdir/.config")
test -n "$series"
apt-get install -y --no-install-recommends "linux-lib-rust-$kernel" "rustc-$series" "rust-$series-src"

cc -std=c11 -Wall -Wextra -Werror -Ikernel tests/mapped.c -o /tmp/test-mapped
KDIR="$kdir" bash scripts/ubuntu-kbuild.sh W=1
KDIR="$kdir" bash scripts/ubuntu-kbuild.sh W=1 UC_LOOP=1
test "$(modinfo -F name kernel/tb_uc.ko)" = tb_uc
test "$(modinfo -F name kernel/tb_uc_loop.ko)" = tb_uc_loop
