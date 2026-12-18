FROM rust:1.100.1-bookworm AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --locked --release -j 2

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3 && \
    rm -rf /var/lib/apt/lists/* && \
    install -d -m 0700 -o 10001 -g 10001 /var/lib/xrplite
COPY --from=build /build/target/release/xrplite /usr/local/bin/
COPY deploy/xrplite.cfg /etc/xrplite/xrplite.cfg
COPY LICENSE THIRD_PARTY.md docs/xrpld-LICENSE.md docs/lz4-flex-LICENSE.txt docs/zstd-LICENSE.txt /usr/share/doc/xrplite/
WORKDIR /var/lib/xrplite
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/xrplite"]
CMD ["run", "--config", "/etc/xrplite/xrplite.cfg"]
