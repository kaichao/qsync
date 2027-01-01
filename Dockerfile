FROM rust:1.100.1 AS builder
ARG HTTP_PROXY
ARG HTTPS_PROXY
ENV HTTP_PROXY=${HTTP_PROXY} HTTPS_PROXY=${HTTPS_PROXY}
# Use a crates.io mirror by default; pass --build-arg CARGO_MIRROR= to use
# crates.io directly, or another sparse registry URL to override it.
ARG CARGO_MIRROR=sparse+https://rsproxy.cn/index/
RUN if [ -n "${CARGO_MIRROR}" ]; then \
        printf '[source.crates-io]\nreplace-with = "mirror"\n\n[source.mirror]\nregistry = "%s"\n' \
          "${CARGO_MIRROR}" > /usr/local/cargo/config.toml; \
    fi
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY prototypes ./prototypes
RUN cargo build --release --locked -p qsync
RUN cargo build --release --locked -p qsync-prototypes --bin m1-tcp --bin m2-chunk --bin m3-resume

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

# M5 experiment image: real sshd + qsync + network/process measurement tools.
# This is test-only; the production runtime image above stays minimal.
FROM debian:13-slim AS m5-runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
       ca-certificates iproute2 iptables iperf3 openssh-client openssh-server \
       procps strace sysstat time \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/qsync /usr/local/bin/qsync
RUN mkdir -p /run/sshd /root/.ssh \
    && chmod 700 /root/.ssh \
    && ssh-keygen -A \
    && printf '%s\n' \
       'Port 22' \
       'ListenAddress 0.0.0.0' \
       'HostKey /etc/ssh/ssh_host_ed25519_key' \
       'HostKey /etc/ssh/ssh_host_rsa_key' \
       'PermitRootLogin yes' \
       'PasswordAuthentication no' \
       'KbdInteractiveAuthentication no' \
       'PubkeyAuthentication yes' \
       'AuthorizedKeysFile .ssh/authorized_keys' \
       'UsePAM no' \
       'PrintMotd no' \
       'Subsystem sftp internal-sftp' \
       > /etc/ssh/sshd_config \
    && printf '%s\n' \
       '#!/bin/sh' \
       'exec /usr/bin/time -v -o /data/qsync-server-time.log /usr/local/bin/qsync "$@"' \
       > /usr/local/bin/qsync-server-timed \
    && chmod 755 /usr/local/bin/qsync-server-timed
CMD ["/usr/sbin/sshd", "-D", "-e"]

# Production image: qsync only. Keep this stage last so a plain
# `docker build .` produces the production image.
FROM debian:13-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates openssh-client \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/qsync /usr/local/bin/qsync
ENTRYPOINT ["/usr/local/bin/qsync"]
CMD ["--help"]
