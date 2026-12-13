#!/usr/bin/env bash
# Build the static musl release tarball and SHA256SUMS.
#
# Usage:
#   ./scripts/build-release.sh
#   QSYNC_VERSION=0.1.1 ./scripts/build-release.sh
#
# Requires Rust 1.100.1 and the x86_64-unknown-linux-musl target. In an
# environment without Rust, run it inside the project builder image:
#   docker run --rm -e RUSTUP_TOOLCHAIN=1.100.1 -e CARGO_TARGET_DIR=/target \
#     -v "$PWD:/src" -v qsync-target:/target -w /src rust:1.100.1 \
#     ./scripts/build-release.sh
set -euo pipefail

cd "$(dirname "$0")/.."

VERSION="${QSYNC_VERSION:-$(awk -F'"' '/^version = / {print $2; exit}' Cargo.toml)}"
TARGET="${QSYNC_TARGET:-x86_64-unknown-linux-musl}"
DIST_DIR=dist
TARGET_DIR="${CARGO_TARGET_DIR:-target}"
NAME="qsync-v${VERSION}-${TARGET}"

if [[ -z "$VERSION" ]]; then
    echo "could not determine version from Cargo.toml; set QSYNC_VERSION" >&2
    exit 1
fi

if [[ "$TARGET" == "x86_64-unknown-linux-musl" ]]; then
    if ! command -v musl-gcc >/dev/null; then
        echo "musl-gcc is required for $TARGET (install musl-tools)" >&2
        exit 1
    fi
    export CC_x86_64_unknown_linux_musl="${CC_x86_64_unknown_linux_musl:-musl-gcc}"
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="${CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER:-musl-gcc}"
fi

rustup target add "$TARGET"

cargo build --release --locked -p qsync --target "$TARGET"

BIN="${TARGET_DIR}/${TARGET}/release/qsync"
if [[ ! -x "$BIN" ]]; then
    echo "release binary not found: $BIN" >&2
    exit 1
fi

rm -rf "$DIST_DIR"
mkdir -p "$DIST_DIR/stage/docs"
install -m 0755 "$BIN" "$DIST_DIR/stage/qsync"
cp LICENSE-MIT THIRD_PARTY_LICENSES.md README.md "$DIST_DIR/stage/"
cp docs/user-guide.md "docs/release-notes-v${VERSION}.md" "$DIST_DIR/stage/docs/"

tar -C "$DIST_DIR/stage" -czf "$DIST_DIR/${NAME}.tar.gz" \
    qsync LICENSE-MIT THIRD_PARTY_LICENSES.md README.md docs
(
    cd "$DIST_DIR"
    sha256sum "${NAME}.tar.gz" > SHA256SUMS
)
rm -rf "$DIST_DIR/stage"

echo "built $DIST_DIR/${NAME}.tar.gz"
cat "$DIST_DIR/SHA256SUMS"
