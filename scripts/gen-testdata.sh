#!/usr/bin/env bash
set -euo pipefail

usage() {
  echo "usage: $0 <size, e.g. 1G or 10G> <output-path>" >&2
  echo "example: $0 1G testdata/test-1G.bin" >&2
  exit 2
}

[ $# -eq 2 ] || usage

SIZE="$1"
OUT="$2"

if [ -e "$OUT" ]; then
  echo "refusing to overwrite existing file: $OUT" >&2
  echo "remove it first if you really want to regenerate" >&2
  exit 1
fi

case "$SIZE" in
  *[Gg]) COUNT=$((${SIZE%[Gg]} * 1024)) ;;
  *[Mm]) COUNT=${SIZE%[Mm]} ;;
  *) usage ;;
esac

mkdir -p "$(dirname "$OUT")"
echo "writing $SIZE zeros to $OUT (bs=1m count=$COUNT, conv=fsync)"
dd if=/dev/zero of="$OUT" bs=1m count="$COUNT" conv=fsync
ls -lh "$OUT"
