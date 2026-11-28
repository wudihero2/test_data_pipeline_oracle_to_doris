# One image for all three implementations so they run on identical hardware/network.
FROM rust:1-bookworm AS rust-build
WORKDIR /src
COPY rust/Cargo.toml ./
COPY rust/src ./src
RUN cargo build --release

FROM python:3.13-slim-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends libaio1 curl unzip \
 && curl -fsSL -o /tmp/ic.zip https://download.oracle.com/otn_software/linux/instantclient/instantclient-basic-linux-arm64.zip \
 && unzip -q /tmp/ic.zip -d /opt/oracle && rm /tmp/ic.zip \
 && ln -s /opt/oracle/instantclient_* /opt/oracle/instantclient \
 && echo /opt/oracle/instantclient > /etc/ld.so.conf.d/oracle.conf && ldconfig \
 && apt-get purge -y curl unzip && rm -rf /var/lib/apt/lists/*
ENV LD_LIBRARY_PATH=/opt/oracle/instantclient
RUN pip install --no-cache-dir oracledb==26.2.0 pyarrow requests
COPY python/bench.py /app/bench.py
COPY --from=rust-build /src/target/release/bench /app/bench-rust
WORKDIR /app
