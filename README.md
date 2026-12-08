# socks5-rs

A minimal SOCKS5 proxy in Rust, built to replace 3proxy for sending a Telegram
bot's requests on a very small container (0.25 vCPU, 512 MB RAM).

- SOCKS5 `CONNECT` only, username/password auth (RFC 1928 / RFC 1929)
- Async, single-threaded (tokio `current_thread`)
- Zero-copy relay on Linux (`splice` through a pipe, data never enters userspace)
- Idle timeout, TCP keepalive, connect/DNS/handshake timeouts
- Blocks private, loopback and link-local destinations by default
- ~200 lines in `src/main.rs`, ~1 MB Docker image, ~0.3 MB RAM idle

## Configuration

All settings come from environment variables. Copy `.env.example` to `.env`
and fill it in.

| Variable | Default | Description |
|---|---|---|
| `PROXY_USER` | required | Username |
| `PROXY_PASS` | required | Password |
| `LISTEN` | `0.0.0.0:1080` | Listen address |
| `IDLE_TIMEOUT` | `900` | Seconds with no traffic in either direction before a tunnel is closed |
| `MAX_CONN` | `2000` | Max concurrent connections; extra connections are dropped |
| `ALLOW_PRIVATE` | `0` | `1` allows private/loopback destinations |

Clients should use `socks5h://` so DNS is resolved by the proxy:

```
socks5h://USER:PASS@host:1080
```

## Build and run

```sh
docker build -t socks5-rs .
# If Docker Hub is blocked, use a mirror:
# docker build --build-arg RUST_IMAGE=hub.hamdocker.ir/rust:1-alpine -t socks5-rs .

cp .env.example .env   # then edit it
docker run -d -p 1080:1080 --env-file .env socks5-rs
```

The final image is `FROM scratch` with a single static binary, running as `nobody`.

## Benchmarks

Comparison against 3proxy 0.9.4, configured the same way as the old production
proxy (`auth strong`, per-connection logging, `maxconn 1000`).

### Setup

- Both proxies in Docker with the production limits: `--cpus 0.25 -m 512m`, host network
- Target: local asyncio HTTP server, 2 KB response, `Connection: close`
- Client: asyncio load generator. Each request does a new TCP connection, the
  SOCKS5 greeting, auth and CONNECT, then an HTTP GET (15 s timeout per request)
- Throughput: one tunnel downloading 100 MB, run 3 times
- Memory: sampled with `docker stats` during the run

### Requests (new connection per request)

| Concurrent | 3proxy req/s | socks5-rs req/s | 3proxy p50 | socks5-rs p50 | 3proxy p99 | socks5-rs p99 | 3proxy errors | socks5-rs errors |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 628 | **1738** | 0.8 ms | **0.4 ms** | 40.9 ms | **0.8 ms** | 0 | 0 |
| 10 | 331 | **529** | **5.6 ms** | 7.5 ms | 93.8 ms | **77.8 ms** | 0 | 0 |
| 100 | 218 | **686** | 404.6 ms | **114.9 ms** | 1172 ms | **301 ms** | 0 | 0 |
| 500 | 267 | **908** | 702.1 ms | **366.9 ms** | 7512 ms | **1585 ms** | 143 / 5000 | **0** |
| 1000 | 223 | **808** | **892.4 ms** | 1000.6 ms | 11699 ms | **3477 ms** | 811 / 5000 | **0** |

### Throughput and memory

| | 3proxy | socks5-rs |
|---|---:|---:|
| 100 MB download (3 runs) | 1363 – 2404 MB/s | 561 – 2326 MB/s |
| Idle RAM | 3.6 MB | **0.27 MB** |
| Peak RAM under load | 31 MB | **15 MB** |
| Image size | — | **~1 MB** |

Throughput varies a lot between runs for both, because of the 0.25 CPU quota.
Both peak at about 2.3 GB/s, far above what a Telegram bot needs.

### Notes

- All numbers are from one local machine; the target was on localhost, so
  network latency to Telegram is not included.
- An earlier version that copied through 16 KB userspace buffers reached only
  150–500 MB/s; switching to `splice` closed the gap with 3proxy.

## Known limitation in production

The old proxy's tunnels were closed after exactly 60 s of inactivity. This may come
from the hosting platform's TCP load balancer rather than the proxy. If it still
happens with this proxy, keep the bot's long-polling `timeout` at 50 s or less, and
set the HTTP client's idle-connection expiry below 60 s (for example
`keepalive_expiry=30` in httpx).
