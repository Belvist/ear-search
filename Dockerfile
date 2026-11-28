FROM rust:1.83-slim AS builder
WORKDIR /app
COPY . .
RUN cargo build --release --example softline_server

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/examples/softline_server /usr/local/bin/ear-server
COPY examples/demo/catalog-demo.jsonl /app/catalog-demo.jsonl
ENV EAR_UI_PORT=8080
VOLUME /data
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=3s --start-period=60s --retries=3 \
  CMD curl -fsS http://127.0.0.1:8080/health || exit 1
CMD ["sh", "-c", "mkdir -p /data && exec ear-server /data/index /app/catalog-demo.jsonl"]
