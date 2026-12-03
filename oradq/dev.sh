#!/usr/bin/env bash
# Run a command in the ora2doris dev container (Rust + Instant Client) with the whole repo
# mounted at /work, on the Oracle/Doris docker network. IC=23 selects Instant Client 23.
cd "$(dirname "$0")/.."
exec docker run --rm -i -v "$PWD":/work -v ora2doris-cargo:/usr/local/cargo/registry -w /work/oradq \
  -e CARGO_TARGET_DIR=/work/oradq/target -e LD_LIBRARY_PATH=/opt/oracle/ic${IC:-19} -e RUST_BACKTRACE=1 ${DEV_ENV:-} \
  --network test_doris_pipeline_pipeline ora2doris-dev bash -c "$*"
