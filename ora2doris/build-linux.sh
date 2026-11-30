#!/usr/bin/env bash
# Build the production binary for Linux pods: ./build-linux.sh [amd64|arm64]
#
# ora2doris has no C dependencies: libclntsh (Instant Client) is dlopen'ed at run time, so no
# Oracle SDK is needed here and a cross build only needs a linker. The container runs at the
# host's native architecture and uses gcc's cross toolchain for the other one (QEMU-emulated
# compilers are slow and crash on some crates). Debian bookworm = glibc 2.36.
set -euo pipefail
cd "$(dirname "$0")"

ARCH=${1:-amd64}
case $ARCH in
  amd64) TRIPLE=x86_64-unknown-linux-gnu;  GNU=x86_64-linux-gnu;  LIBC=libc6-dev-amd64-cross ;;
  arm64) TRIPLE=aarch64-unknown-linux-gnu; GNU=aarch64-linux-gnu; LIBC=libc6-dev-arm64-cross ;;
  *) echo "usage: $0 [amd64|arm64]" >&2; exit 1 ;;
esac
OUT=target-linux-$ARCH/$TRIPLE/release/ora2doris

docker run --rm -v "$PWD":/src -v ora2doris-cargo:/usr/local/cargo/registry -w /src \
  -e TRIPLE="$TRIPLE" -e GNU="$GNU" -e LIBC="$LIBC" -e ARCH="$ARCH" rust:1-bookworm bash -c '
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
cargo build --release --bin ora2doris --target "$TRIPLE" --target-dir "target-linux-$ARCH"
B="target-linux-$ARCH/$TRIPLE/release/ora2doris"
echo "--- $B ($(du -h "$B" | cut -f1))"
$RE -h "$B" | grep Machine
$RE -d "$B" | grep NEEDED
echo "requires glibc >= $($OD -T "$B" | grep -o "GLIBC_[0-9.]*" | sort -Vu | tail -1)"
sha256sum "$B"
'
echo "built: ora2doris/$OUT"
