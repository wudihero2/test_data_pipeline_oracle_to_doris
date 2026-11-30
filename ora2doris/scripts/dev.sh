#!/usr/bin/env bash
# Run a command in the dev container (Rust + Instant Client), on the Oracle/Doris docker network.
# IC=23 selects Instant Client 23 instead of 19.
cd "$(dirname "$0")/.."
exec docker run --rm -i -v "$PWD":/src -v ora2doris-cargo:/usr/local/cargo/registry \
  -e LD_LIBRARY_PATH=/opt/oracle/ic${IC:-19} -e RUST_BACKTRACE=1 ${DEV_ENV:-} \
  --network test_doris_pipeline_pipeline ora2doris-dev bash -c "$*"
