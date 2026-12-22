FROM rust:1.100.1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --locked --release -j 2

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3 && \
    rm -rf /var/lib/apt/lists/* && \
    install -d -m 0700 -o 10001 -g 10001 /var/lib/xrplite
COPY --from=build /build/target/release/xrplite /usr/local/bin/
COPY deploy/xrplite.cfg /etc/xrplite/xrplite.cfg
COPY LICENSE THIRD_PARTY.md docs/xrpld-LICENSE.md docs/lz4-flex-LICENSE.txt docs/zstd-LICENSE.txt /usr/share/doc/xrplite/
WORKDIR /var/lib/xrplite
USER 10001:10001
HEALTHCHECK --interval=30s --timeout=5s --start-period=5m --retries=3 CMD ["/usr/local/bin/xrplite","health","--config","/etc/xrplite/xrplite.cfg"]
ENTRYPOINT ["/usr/local/bin/xrplite"]
CMD ["run", "--config", "/etc/xrplite/xrplite.cfg"]
