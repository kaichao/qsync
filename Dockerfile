FROM rust:1.100.1 AS builder
ARG HTTP_PROXY
ARG HTTPS_PROXY
ENV HTTP_PROXY=${HTTP_PROXY} HTTPS_PROXY=${HTTPS_PROXY}
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY prototypes ./prototypes
RUN cargo build --release -p qsync
RUN cargo build --release -p qsync-prototypes --bin m1-tcp --bin m2-chunk --bin m3-resume

# Development/experiment image with the M1 prototype.
FROM debian:13-slim AS m1-runtime
COPY --from=builder /src/target/release/m1-tcp /usr/local/bin/m1-tcp
ENTRYPOINT ["/usr/local/bin/m1-tcp"]

# M1 + M2 + M3 prototype image for comparison experiments.
FROM debian:13-slim AS proto-runtime
COPY --from=builder /src/target/release/m1-tcp /usr/local/bin/m1-tcp
COPY --from=builder /src/target/release/m2-chunk /usr/local/bin/m2-chunk
COPY --from=builder /src/target/release/m3-resume /usr/local/bin/m3-resume
ENTRYPOINT ["/usr/local/bin/m2-chunk"]

# M3 checkpoint/resume prototype image.
FROM debian:13-slim AS m3-runtime
COPY --from=builder /src/target/release/m3-resume /usr/local/bin/m3-resume
ENTRYPOINT ["/usr/local/bin/m3-resume"]

# Production image: qsync only.
FROM debian:13-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates openssh-client \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/qsync /usr/local/bin/qsync
ENTRYPOINT ["/usr/local/bin/qsync"]
CMD ["--help"]
