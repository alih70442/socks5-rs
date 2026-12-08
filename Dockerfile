ARG RUST_IMAGE=rust:1-alpine
FROM ${RUST_IMAGE} AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release

FROM scratch
COPY --from=build /src/target/release/socks5-rs /socks5-rs
USER 65534:65534
EXPOSE 1080
ENTRYPOINT ["/socks5-rs"]
