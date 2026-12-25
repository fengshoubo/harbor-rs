# syntax=docker/dockerfile:1
FROM rust:1.86-slim-bookworm AS builder
WORKDIR /src
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock* ./
COPY crates ./crates
RUN cargo build --release --bin harbor

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/harbor /usr/local/bin/harbor
EXPOSE 8390
ENTRYPOINT ["harbor"]
CMD ["serve", "--host", "0.0.0.0", "--port", "8390", "--data-dir", "/data"]
