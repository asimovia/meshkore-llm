# Build context: the repository root.
#   docker build -f server/pool-hub/deploy/Dockerfile .
FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p hyverk-pool-hub \
    && cp target/release/hyverk-pool-hub /hyverk-pool-hub

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 --no-create-home hub
COPY --from=build /hyverk-pool-hub /usr/local/bin/hyverk-pool-hub
USER hub
ENV HYVERK_HUB_BIND=0.0.0.0:8080 \
    RUST_LOG=info
EXPOSE 8080
CMD ["hyverk-pool-hub"]
