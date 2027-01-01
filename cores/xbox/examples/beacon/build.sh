#!/bin/sh
# Build the homebrew with GNU binutils and an x86 GCC. No multilib runtime needed.
set -eu
src=$(dirname "$0")
obj=$(mktemp)
trap 'rm -f "$obj"' EXIT
gcc -m32 -march=pentium3 -Os -ffreestanding -fno-stack-protector -fno-pie -Wall -Wextra -c "$src/beacon.c" -o "$obj"
ld -m elf_i386 -T "$src/xbe.ld" "$obj" -o "${1:-Beacon.xbe}"
