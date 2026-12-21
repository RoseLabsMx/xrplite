# Installation and deployment

The native target is Unix. Use a current Rust toolchain manager with the pinned [toolchain](../rust-toolchain.toml). Cargo fetches the locked Rust dependencies. The node uses OpenSSL for overlay sessions.

## Native build

On Debian or Ubuntu install the build prerequisites.

```sh
sudo apt-get update
sudo apt-get install build-essential pkg-config cmake libssl-dev ca-certificates
```

On macOS install Xcode Command Line Tools and Homebrew dependencies.

```sh
xcode-select --install
brew install pkg-config cmake openssl@3
export OPENSSL_DIR="$(brew --prefix openssl@3)"
```

From the checkout, run `cargo build --locked --release` and `target/release/xrplite version`. Use the [quick start](../README.md#quick-start) for a local trial. The local profile uses eight slots and retains at least one day and 25,000 ledgers. The server profile uses 20 slots, 15 days and 360,000 ledgers. Both bind HTTP RPC and metrics to `0.0.0.0:5005` and WebSocket to `0.0.0.0:6006`. Restrict network access before startup. To keep a native install local, set `ip=127.0.0.1` in both port sections.

## Linux service

The [systemd unit](../deploy/xrplite.service) expects a dedicated `xrplite` system user and group. For a **new installation**, create them and install the reviewed configuration.

```sh
sudo useradd --system --user-group --home-dir /var/lib/xrplite --shell /usr/sbin/nologin xrplite
sudo install -d -m 0700 -o xrplite -g xrplite /var/lib/xrplite
sudo install -m 0755 target/release/xrplite /usr/local/bin/xrplite
sudo install -D -m 0644 deploy/xrplite.cfg /etc/xrplite/xrplite.cfg
sudo install -m 0644 deploy/xrplite.service /etc/systemd/system/xrplite.service
sudo -u xrplite /usr/local/bin/xrplite check --config /etc/xrplite/xrplite.cfg
sudo systemctl daemon-reload
sudo systemctl enable --now xrplite.service
```

Review [configuration](configuration.md) and [storage](storage.md) before enabling the service. The sample requires a real, writable state directory. If using an external guard, arrange its ownership and grant the systemd unit access to the additional path with `ReadWritePaths=`. Preserve both paths across upgrades.

## Docker and Compose

Build from the repository root. The image runs as UID/GID 10001. Check it without opening network connections.

```sh
docker build -t xrplite:local .
docker run --rm --network none xrplite:local check --config /etc/xrplite/xrplite.cfg
```

Use either Compose or the standalone container. Both examples use bridge networking. Keep `ip=0.0.0.0` in both port sections inside the container. Do not run both examples on the same ports or share a writable store.

| Client | HTTP RPC | Metrics | WebSocket |
|---|---|---|---|
| Same Compose network | `http://xrplite:5005/` | `http://xrplite:5005/metrics` | `ws://xrplite:6006/` |
| Docker host | `http://127.0.0.1:5105/` | `http://127.0.0.1:5105/metrics` | `ws://127.0.0.1:6106/` |

Remote clients use the Docker host's reachable name and published ports. [Docker port publishing](https://docs.docker.com/engine/network/port-publishing/) can expose both services externally. Restrict inbound access and protect public traffic with TLS, authentication and rate limits. To restrict published ports to the host, use `127.0.0.1:5105:5005` and `127.0.0.1:6106:6006`. Other containers sharing the network can still connect directly.

```sh
docker compose -f deploy/compose.yaml config --quiet
docker compose -f deploy/compose.yaml up --build -d
docker compose -f deploy/compose.yaml logs -f
```

```sh
docker run --name xrplite -p 5105:5005 -p 6106:6006 --read-only --cap-drop ALL \
  --security-opt no-new-privileges --stop-timeout 120 \
  --mount type=volume,source=xrplite-data,target=/var/lib/xrplite xrplite:local
```

Compose mounts `deploy/xrplite.cfg` read-only and stores data in a named volume. For a [low-latency comparison](configuration.md#live-acquisition), set `low_latency=true` under `[node]` in that file and recreate the container. The bundled default is false. Keep the history setting constant between comparisons. Stop with `docker compose -f deploy/compose.yaml down` to retain the volume. The standalone example uses a separate volume. Check from the Docker host with these commands.

```sh
curl -fsS http://127.0.0.1:5105/ -H 'Content-Type: application/json' -d '{"method":"ping"}'
curl -fsS http://127.0.0.1:5105/metrics
```
