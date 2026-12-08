# socks5 (Rust)

Minimal SOCKS5 proxy: CONNECT only, username/password auth, async (tokio, single thread).
Image ~1 MB, RAM < 1 MB idle.

## Env
| var | default | |
|---|---|---|
| PROXY_USER / PROXY_PASS | required | credentials |
| LISTEN | 0.0.0.0:1080 | |
| IDLE_TIMEOUT | 900 | seconds with no traffic before closing a tunnel |
| MAX_CONN | 2000 | concurrent connections |
| ALLOW_PRIVATE | 0 | 1 = allow private/loopback destinations |

## Build
    docker build -t socks5-rs .
    # if Docker Hub is blocked: --build-arg RUST_IMAGE=hub.hamdocker.ir/rust:1-alpine
