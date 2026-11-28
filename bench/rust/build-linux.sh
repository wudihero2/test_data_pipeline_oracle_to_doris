#!/usr/bin/env bash
# Build the Linux binary for an Airflow pod: ./build-linux.sh [amd64|arm64]
#
# The container always runs at the host's native architecture. When the target differs,
# gcc's cross toolchain is used instead of QEMU emulation: emulated gcc segfaults building
# aws-lc-sys ("internal compiler error: Segmentation fault"), and is ~10x slower anyway.
# Debian bookworm = glibc 2.36, the same base as the official Airflow image.
set -euo pipefail
cd "$(dirname "$0")"

ARCH=${1:-amd64}
case $ARCH in
  amd64) TRIPLE=x86_64-unknown-linux-gnu;  GNU=x86_64-linux-gnu;  LIBC=libc6-dev-amd64-cross ;;
  arm64) TRIPLE=aarch64-unknown-linux-gnu; GNU=aarch64-linux-gnu; LIBC=libc6-dev-arm64-cross ;;
  *) echo "usage: $0 [amd64|arm64]" >&2; exit 1 ;;
esac
OUT=target-linux-$ARCH/$TRIPLE/release/bench

docker run --rm -v "$PWD":/src -w /src -e TRIPLE="$TRIPLE" -e GNU="$GNU" -e LIBC="$LIBC" rust:1-bookworm bash -c '
set -euo pipefail
if [ "$(uname -m)" != "${TRIPLE%%-*}" ]; then
  apt-get update -qq && apt-get install -y -qq "gcc-${GNU//_/-}" "$LIBC" >/dev/null
  rustup target add "$TRIPLE" >/dev/null 2>&1
  T=$(echo "$TRIPLE" | tr a-z- A-Z_)
  export "CARGO_TARGET_${T}_LINKER=$GNU-gcc" "CC_${TRIPLE//-/_}=$GNU-gcc" "AR_${TRIPLE//-/_}=$GNU-ar"
  RE=$GNU-readelf OD=$GNU-objdump
else
  RE=readelf OD=objdump
fi
cargo build --release --target "$TRIPLE" --target-dir "target-linux-'"$ARCH"'"
B="target-linux-'"$ARCH"'/$TRIPLE/release/bench"
echo "--- $B"
$RE -h "$B" | grep Machine
$RE -d "$B" | grep NEEDED
echo "requires glibc >= $($OD -T "$B" | grep -o "GLIBC_[0-9.]*" | sort -Vu | tail -1)"
'
echo "built: bench/rust/$OUT"
