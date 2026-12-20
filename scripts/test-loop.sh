#!/usr/bin/env bash
# Run as the test user. Build and sign tb_uc_loop first.
set -euo pipefail
cd "$(dirname "$0")/.."

module=kernel/signed/tb_uc_loop.ko
node=/dev/tbuc-loop
cargo test --locked --no-run
mkdir -p target
cc -std=c11 -Wall -Wextra -Werror -Ikernel tests/mapped.c -o target/test-mapped
test ! -e "$node"
test "$(modinfo -F name "$module")" = tb_uc_loop
imports=$(nm -u "$module")
if grep -Eq 'tb_ring|dma_|tb_xdomain_(enable|disable)_paths' <<< "$imports"; then
    echo "Expected the software controller, found hardware imports" >&2
    exit 1
fi

# The software controller still uses the stock XDomain HopID allocator.
sudo modprobe thunderbolt
# Each removal test leaves the simulated controller offline.
for test_name in kernel_file_lifecycle kernel_controller_remove; do
    sudo insmod "$module" "allow_hop8=${ALLOW_HOP8:-0}"
    trap 'sudo rmmod tb_uc_loop' EXIT
    test -c "$node"
    sudo chown "$(id -u)" "$node"
    if [[ $test_name == kernel_file_lifecycle ]]; then
        timeout 10 target/test-mapped
        timeout 35 cargo test --locked --test queue mixed_kernel_and_stream_edges -- --ignored
    fi
    timeout 35 cargo test --locked --lib "$test_name" -- --ignored
    sudo rmmod tb_uc_loop
    trap - EXIT
    test ! -e "$node"
done
