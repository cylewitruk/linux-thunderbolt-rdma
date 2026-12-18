#!/usr/bin/env bash
# Ubuntu packages install versioned Rust tools alongside the default toolchain.
set -euo pipefail
cd "$(dirname "$0")/.."
kdir=${KDIR:-/lib/modules/$(uname -r)/build}
version=$(sed -n 's/^CONFIG_RUSTC_VERSION_TEXT="rustc \([^ ]*\) .*/\1/p' "$kdir/.config")
if [[ -z "$version" ]]; then
    echo "Missing CONFIG_RUSTC_VERSION_TEXT in $kdir/.config" >&2
    exit 1
fi
series=${version%.*}
if grep -qx CONFIG_CC_IS_CLANG=y "$kdir/.config"; then
    toolchain=(LLVM="${LLVM:-1}")
else
    compiler=$(sed -n 's/^CONFIG_CC_VERSION_TEXT="\([^ "]*\).*/\1/p' "$kdir/.config")
    toolchain=(CC="${CC:-${compiler:-gcc}}")
fi
mok=${MOK:-/var/lib/shim-signed/mok/MOK}
exec make -C kernel KDIR="$kdir" "${toolchain[@]}" \
    RUSTC="/usr/bin/rustc-$series" HOSTRUSTC="/usr/bin/rustc-$series" \
    RUSTDOC="/usr/bin/rustdoc-$series" RUST_LIB_SRC="/usr/src/rustc-$version/library" \
    SIGN_PRIV="$mok.priv" SIGN_CERT="$mok.der" SIGN_RUNNER=sudo "$@"
