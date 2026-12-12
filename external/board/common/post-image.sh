#!/bin/sh
#
# Lays out the boot partition: the shared firmware and settings at the top,
# slot A's kernel files in a/, and the A/B config files. Then builds the SD
# card image. deploy.sh reuses the same pieces to fill the other slot.
#
# The board directory (BR2_ROOTFS_POST_SCRIPT_ARGS) holds the board's
# board.env, its firmware settings (common.txt) and the slot config template
# (slot.txt). That template carries "#if dev" and "#if release" blocks; only
# the ones for this build (BR2_SOL_DEV) are kept. common.txt is the same in
# both builds.

set -e

COMMON_DIR=$(dirname "$0")
BOARD_DIR=$2
BOOT="$BINARIES_DIR/bootfs"
. "$BOARD_DIR/board.env"

if grep -q '^BR2_SOL_DEV=y' "$BR2_CONFIG"; then
	keep=dev drop=release
	console="console=tty1 console=$SERIAL,115200"
else
	keep=release drop=dev
	console="console=tty1 quiet"
fi

variant() {
	sed -e "/^#if $drop\$/,/^#endif\$/d" -e "/^#if $keep\$/d" -e '/^#endif$/d' "$1"
}

rm -rf "$BOOT"
mkdir -p "$BOOT/a"

# The firmware the board boots from the card, if any (the Pi 5 boots from
# its EEPROM), and the settings both slots share.
if [ -d "$BINARIES_DIR/rpi-firmware" ]; then
	find "$BINARIES_DIR/rpi-firmware" -maxdepth 1 -type f -exec cp {} "$BOOT/" \;
fi
cp "$BOARD_DIR/common.txt" "$BOOT/"
# The overclock kept (sol-oc), on a board that offers one: none at first.
# Updates and deploys write it only to a card that has none yet.
if [ -f "$BOARD_DIR/oc.txt" ]; then
	cp "$BOARD_DIR/oc.txt" "$BOOT/"
fi

# Templates deploy.sh fills in for the other slot; the board's own kernel
# arguments (board.env's KERNEL_ARGS) go at the end of the command line.
variant "$BOARD_DIR/slot.txt" > "$BINARIES_DIR/slot.txt"
sed -e "s|@CONSOLE@|$console|" -e "s|@ARGS@|${KERNEL_ARGS:+ $KERNEL_ARGS}|" "$COMMON_DIR/cmdline.txt" \
	> "$BINARIES_DIR/cmdline.txt.in"

# config.txt is the committed slot and tryboot.txt the slot on trial; both
# point at A until the first update fills B.
sed 's|@SLOT@|a|' "$BINARIES_DIR/slot.txt" > "$BOOT/config.txt"
cp "$BOOT/config.txt" "$BOOT/tryboot.txt"

cp "$BINARIES_DIR/$KERNEL" "$BINARIES_DIR"/*.dtb "$BOOT/a/"
cp -r "$BINARIES_DIR/overlays" "$BOOT/a/"
sed 's|@ROOT@|/dev/mmcblk0p2|' "$BINARIES_DIR/cmdline.txt.in" > "$BOOT/a/cmdline.txt"

files=$(cd "$BOOT" && for f in *; do printf '\t\t\t"bootfs/%s",\n' "$f"; done)
awk -v files="${files%,}" -v size="$BOOT_SIZE" \
	'{ gsub(/@BOOT_SIZE@/, size) } /@BOOT_FILES@/ { print files; next } { print }' \
	"$COMMON_DIR/genimage.cfg.in" > "$BINARIES_DIR/genimage.cfg"

exec support/scripts/genimage.sh -c "$BINARIES_DIR/genimage.cfg"
