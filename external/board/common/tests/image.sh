#!/bin/bash
# Test the Zero 2 W release using the shipped binaries and file-backed slots.
set -euo pipefail
images=$(realpath "$1")
packer=$(dirname "$0")/../update-pack.sh
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
(cd "$images" && sha256sum -c SHA256SUMS)
root=$tmp/root
unsquashfs -no-progress -processors 2 -d "$root" "$images/rootfs.squashfs" etc usr lib bin sbin root
grep -qx 'BOARD=zero2w' "$root/etc/sol-board"
grep -q 'sol-frontend' "$root/etc/inittab"
if compgen -G "$root/usr/lib/libstdc++.so.*-gdb.py" >/dev/null ||
	grep -ralF -- "$PWD/" "$root"; then
	echo "Build host paths or debugger helpers in release" >&2
	exit 1
fi
for f in usr/sbin/dropbear root/.ssh/authorized_keys etc/sol-wifi-seed.conf etc/init.d/S40usbgadget; do
	[ ! -e "$root/$f" ] || { echo "Development file in release: $f" >&2; exit 1; }
done
for f in usr/bin/{sold,solhost,solui} usr/sbin/sol-reboot etc/init.d/{S05storage,S90slot,S99bootmark}; do
	test -x "$root/$f"
done
test -s "$root/usr/share/sol/gamedb/nes.tsv"
test -s "$root/usr/share/sol/gamedb/nds.tsv"
test -s "$root/usr/share/sol/gamedb/xbox.tsv"
test -s "$root/usr/share/sol/gamedb/ps2.tsv"
test -s "$root/usr/share/sol/gamedb/psp.tsv"
test -s "$root/usr/share/sol/gamedb/gamecube.tsv"
test -s "$root/usr/share/sol/gamedb/dreamcast.tsv"
for system in nes snes md sms gb gbc gba nds gg ps1 psp n64 pce saturn gamecube dc ps2 xbox pico8; do
	for group in platforms console-marks console-logos; do
		test -s "$root/usr/share/solui/$group/$system.webp"
	done
done

# Read the actual DOS partition entries. Slot B is reserved space at the
# end of the card and need not be materialised in the downloaded image.
python3 - "$images" <<'PY'
from pathlib import Path
from struct import unpack_from
import sys
images = Path(sys.argv[1])
with (images / 'sdcard.img').open('rb') as sd:
    mbr = sd.read(512)
    assert mbr[510:] == bytes.fromhex('55aa')
    end = 1
    for i, (kind, name) in enumerate([(12, 'boot.vfat'), (131, 'rootfs.squashfs'), (131, None)]):
        offset = 446 + 16 * i
        assert mbr[offset+4] == kind
        start, size = unpack_from('<II', mbr, offset + 8)
        assert start >= end and start % 8192 == 0
        end = start + size
        if i:
            assert size == 256 * 2048
        if name:
            sd.seek(start * 512)
            assert (images / name).stat().st_size <= size * 512
            with (images / name).open('rb') as expected:
                while data := expected.read(1024 * 1024):
                    assert sd.read(len(data)) == data
PY

run_arm() {
	# The A53 runs ARMv8 instructions in 32-bit mode.
	qemu-arm -cpu max -L "$root" "$root/usr/bin/$1" "${@:2}"
}
export SOL_DATA=$tmp/data SOL_GAMES=$tmp/games SOL_USER=1
mkdir "$SOL_DATA" "$SOL_GAMES"
consoles=$(run_arm solhost --consoles)
for system in nes psp saturn gamecube dc ps2 xbox; do
    grep -w "$system" <<<"$consoles"
done
[ "$(run_arm sold ra status)" = $'ra -\nqueue 0' ]
# Argument handling exercises the dynamic loader without requiring a VC4 GPU.
if run_arm solui --invalid >"$tmp/args" 2>&1; then exit 1; fi
grep -q 'usage: solui' "$tmp/args"

export SOL_DISK=$tmp/card SOL_BOOT=$tmp/boot
cp -r "$images/bootfs" "$SOL_BOOT"
grep -qx 'os_prefix=a/' "$SOL_BOOT/config.txt"
test -s "$SOL_BOOT/a/bcm2710-rpi-zero-2-w.dtb"
test -s "$SOL_BOOT/a/overlays/vc4-kms-v3d.dtbo"
check_update() {
	local pack=$1 running=$2 other=$3 slot=$4
	export SOL_CMDLINE="root=${SOL_DISK}p$running rootwait"
	printf 'keep this system' > "${SOL_DISK}p$running"
	truncate -s "$(stat -c %s "$images/rootfs.squashfs")" "${SOL_DISK}p$other"
	cp "$SOL_BOOT/config.txt" "$tmp/committed"
	run_arm sold update "$pack"
	cmp "$tmp/committed" "$SOL_BOOT/config.txt"
	grep -qx "os_prefix=$slot/" "$SOL_BOOT/tryboot.txt"
	grep -Fq "root=${SOL_DISK}p$other " "$SOL_BOOT/$slot/cmdline.txt"
	cmp "$images/bootfs/a/zImage" "$SOL_BOOT/$slot/zImage"
	cmp "$images/rootfs.squashfs" "${SOL_DISK}p$other"
	[ "$(cat "${SOL_DISK}p$running")" = 'keep this system' ]
}

check_update "$images/sol-update-zero2w.tar" 2 3 b
if grep -q sol.nocommit "$SOL_BOOT/b/cmdline.txt"; then exit 1; fi
cp "$SOL_BOOT/tryboot.txt" "$SOL_BOOT/config.txt"
printf 'keep settings' > "$SOL_BOOT/common.txt"
"$packer" "$images" zero2w "$tmp/trial.tar" --trial
check_update "$tmp/trial.tar" 3 2 a
grep -qw sol.nocommit "$SOL_BOOT/a/cmdline.txt"
[ "$(cat "$SOL_BOOT/common.txt")" = 'keep settings' ]
echo "Zero 2 W release and both A/B update directions passed"
