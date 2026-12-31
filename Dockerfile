FROM rust:1.98-bookworm AS builder
WORKDIR /build
COPY Cargo.toml Cargo.lock LICENSE README.md rust-toolchain.toml ./
COPY src ./src
COPY examples ./examples
COPY harness ./harness
COPY harness-gates ./harness-gates
COPY harness-bench ./harness-bench
RUN cargo build --release --locked --bin bestowen --bin bestowen-cli

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 10001 bestowen
COPY --from=builder /build/target/release/bestowen /usr/local/bin/bestowen
COPY --from=builder /build/target/release/bestowen-cli /usr/local/bin/bestowen-cli
USER bestowen
WORKDIR /work
ENTRYPOINT ["/usr/local/bin/bestowen", "--stdio"]
