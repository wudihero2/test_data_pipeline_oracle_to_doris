# Doris Loader image. Build from the repository root (the Oracle lookup uses ../ora2doris):
#
#   docker build -f cdc-console/Dockerfile -t <registry>/doris-loader:0.1.0 .
#   docker build -f cdc-console/Dockerfile --target slim -t <registry>/doris-loader:0.1.0-slim .
#
# One binary with every backend (Doris, PostgreSQL, Oracle lookup). Two images:
#   default (last stage)  with Oracle Instant Client: the "look up in Oracle" button works
#   --target slim         without it: smaller; leave oracle.enabled=false in the chart
# The Instant Client zip is not downloaded (intranet builds): put the Basic or Basic Light
# zip for the image's architecture in cdc-console/docker/, e.g.
#   instantclient-basic-linux.x64-19.19.0.0.0dbru.zip
# (19c client talks to Oracle 11.2 and later.)

FROM rust:1-bookworm AS build
WORKDIR /work
COPY ora2doris ora2doris
COPY cdc-console cdc-console
WORKDIR /work/cdc-console
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/work/cdc-console/target \
    cargo build --release --locked --features oracle,pg \
 && cp target/release/cdc-console /cdc-console

# Debian bookworm = glibc 2.36, same base as the build stage
FROM debian:bookworm-slim AS slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates tzdata \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --no-create-home --shell /usr/sbin/nologin loader
COPY --from=build /cdc-console /usr/local/bin/cdc-console
USER 10001:10001
WORKDIR /var/lib/doris-loader
EXPOSE 8080
# SIGTERM = finish open requests, then exit
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/cdc-console"]
CMD ["--listen", "0.0.0.0:8080"]

FROM slim AS oracle
USER root
COPY cdc-console/docker/instantclient-*.zip /tmp/
RUN apt-get update \
 && apt-get install -y --no-install-recommends unzip libaio1 \
 && mkdir -p /opt/oracle && cd /opt/oracle \
 && for z in /tmp/instantclient-*.zip; do unzip -q "$z"; done \
 && ln -s "$(ls -d /opt/oracle/instantclient_* | head -1)" /opt/oracle/ic \
 && rm -f /tmp/instantclient-*.zip \
 && apt-get purge -y unzip && apt-get autoremove -y && rm -rf /var/lib/apt/lists/*
ENV LD_LIBRARY_PATH=/opt/oracle/ic
USER 10001:10001
