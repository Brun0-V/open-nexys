#!/usr/bin/env bash
# Put the tool bundle inside a built program: the program, the archive, its length (8 bytes,
# little endian) and a marker. The program finds it from the end of its own file
# (`util::embedded` in open-nexys-core) and unpacks it on first use.
#
# Usage: packaging/append-tools.sh <program> <tools.tar.zst> <out>
set -euo pipefail
program="${1:?usage: append-tools.sh <program> <tools.tar.zst> <out>}"
tools="${2:?usage: append-tools.sh <program> <tools.tar.zst> <out>}"
out="${3:?usage: append-tools.sh <program> <tools.tar.zst> <out>}"

length=$(($(wc -c < "$tools")))
footer=
for _ in 1 2 3 4 5 6 7 8; do
  footer+=$(printf '\\x%02x' $((length & 255)))
  length=$((length >> 8))
done
mkdir -p "$(dirname "$out")"
{
  cat "$program" "$tools"
  printf '%b' "$footer"
  printf 'open-nexys-tools'
} > "$out"
chmod +x "$out"
