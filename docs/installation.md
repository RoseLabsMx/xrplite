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

From the checkout, run `cargo build --locked --release` and `target/release/xrplite version`. Use the [quick start](../README.md#quick-start) for a local trial. The local profile uses eight slots and retains at least one day and 25,000 ledgers. The server profile uses 20 slots, 15 days and 360,000 ledgers. The local sample binds loopback on 5005 and 6006. The server configuration uses wildcard IPv4 internally for Docker. The systemd example below restricts both listeners to loopback before installation.

## Linux service

The [systemd unit](../deploy/xrplite.service) expects a dedicated `xrplite` system user and group. For a **new installation**, create them and install the reviewed configuration.

```sh
sudo useradd --system --user-group --home-dir /var/lib/xrplite --shell /usr/sbin/nologin xrplite
sudo install -d -m 0700 -o xrplite -g xrplite /var/lib/xrplite
sudo install -m 0755 target/release/xrplite /usr/local/bin/xrplite
localcfg=$(mktemp)
sed 's/^ip=0.0.0.0$/ip=127.0.0.1/' deploy/xrplite.cfg > "$localcfg"
sudo install -D -m 0644 "$localcfg" /etc/xrplite/xrplite.cfg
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

The included examples publish `127.0.0.1:5105:5005` and `127.0.0.1:6106:6006`. Containers on the same network can still connect directly. For remote clients terminate authenticated TLS and apply rate limits at a restricted proxy on the host. Forward to the published loopback ports. Keep the bridge private. Review [proxy restrictions](rpc-api.md#proxy-restrictions) and [Docker port publishing](https://docs.docker.com/engine/network/port-publishing/) before changing access.

```sh
docker compose -f deploy/compose.yaml config --quiet
docker compose -f deploy/compose.yaml up --build -d
docker compose -f deploy/compose.yaml logs -f
```

```sh
docker run --name xrplite -p 127.0.0.1:5105:5005 -p 127.0.0.1:6106:6006 --read-only --cap-drop ALL \
  --security-opt no-new-privileges --stop-timeout 120 \
  --mount type=volume,source=xrplite-data,target=/var/lib/xrplite xrplite:local
```

Compose mounts `deploy/xrplite.cfg` read-only and stores data in a named volume with the mapping `node:/var/lib/xrplite`. Keep the same Compose project name and verify the actual mount before each upgrade. For a [low-latency comparison](configuration.md#live-acquisition), set `low_latency=true` under `[node]` in that file and recreate the container. The bundled default is false. Keep the history setting constant between comparisons. Stop with `docker compose -f deploy/compose.yaml down` to retain the volume. The standalone example uses a separate volume. Check from the Docker host with these commands.

```sh
curl -fsS http://127.0.0.1:5105/ -H 'Content-Type: application/json' -d '{"method":"ping"}'
curl -fsS http://127.0.0.1:5105/metrics
```

Run the probes inside the running container. Startup replay must finish before HTTP is available. Wait for current support before expecting readiness.

```sh
docker compose -f deploy/compose.yaml exec -T xrplite xrplite health --config /etc/xrplite/xrplite.cfg
docker compose -f deploy/compose.yaml exec -T xrplite xrplite health --config /etc/xrplite/xrplite.cfg --ready
```

## Stop or remove the service

Stop the foreground process with Ctrl-C. For systemd use `sudo systemctl disable --now xrplite.service`. For Compose use `docker compose -f deploy/compose.yaml down` without volume deletion. For the standalone container use `docker stop -t 120 xrplite`, then remove only the stopped container. Preserve the configuration, database and protected guard together. Verify an [offline backup](storage.md#verified-backup-and-restore) before retiring any storage.
