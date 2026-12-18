#!/usr/bin/env bash
# Build a small, unpatched x86-64 kernel and link both modules against its exports.
set -euo pipefail
# The disposable build container provides the compiler only.
export DEBIAN_FRONTEND=noninteractive
apt-get update
apt-get install -y --no-install-recommends build-essential binutils bindgen \
    ca-certificates curl xz-utils libssl-dev libelf-dev flex bison bc python3 \
    kmod gawk libdw-dev zlib1g-dev clang-21 llvm-21 lld-21 libclang-21-dev rustc-1.93 rust-1.93-src
rust_version=$(/usr/bin/rustc-1.93 --version | cut -d' ' -f2)
export LIBCLANG_PATH=/usr/lib/llvm-21/lib RUST_LIB_SRC="/usr/src/rustc-$rust_version/library"
export MAKEFLAGS="LLVM=-21 RUSTC=/usr/bin/rustc-1.93 HOSTRUSTC=/usr/bin/rustc-1.93 RUSTDOC=/usr/bin/rustdoc-1.93"

src=$(pwd)
version=7.0
sha256=bb7f6d80b387c757b7d14bb93028fcb90f793c5c0d367736ee815a100b3891f0
cd "$(mktemp -d)"
curl -fsSL --retry 3 "https://cdn.kernel.org/pub/linux/kernel/v7.x/linux-$version.tar.xz" -o linux.tar.xz
echo "$sha256  linux.tar.xz" | sha256sum -c -
tar -xf linux.tar.xz
cd "linux-$version"

make rustavailable
make -s tinyconfig
scripts/config -e 64BIT -e PRINTK -e MODULES -e MODULE_UNLOAD -e PCI -e RUST \
    -m USB4 -e MULTIUSER -e SYSFS -e DEVTMPFS -e KALLSYMS -e EXPERT -d TRIM_UNUSED_KSYMS
if [[ ${1:-} == debug ]]; then
    scripts/config -e DEBUG_KERNEL -e PROVE_LOCKING -e DMA_API_DEBUG \
        -d DEBUG_INFO_NONE -e DEBUG_INFO_DWARF5 -e MODVERSIONS -e GENDWARFKSYMS -d GENKSYMS
fi
make -s olddefconfig
grep -E '^CONFIG_(64BIT|RUST|RUST_IS_AVAILABLE|MODULES|PCI|USB4|PRINTK|HAVE_RUST|KALLSYMS|RUSTC_VERSION_TEXT)=' .config
grep -qx CONFIG_RUST=y .config
grep -qx CONFIG_USB4=m .config
if [[ ${1:-} == debug ]]; then
    for option in MODVERSIONS GENDWARFKSYMS PROVE_LOCKING DMA_API_DEBUG; do
        grep -qx "CONFIG_$option=y" .config
    done
fi
make -j"$(nproc)" vmlinux modules
for mode in 0 1; do
    make M="$src/kernel" W=1 UC_LOOP="$mode" modules
done
