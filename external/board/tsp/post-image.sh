#!/bin/sh
#
# The TrimUI Smart Pro's card (the Pis' post-image.sh does their boot
# partition): a boot image for each system slot (the stock kernel, an empty
# initramfs and the command line naming the slot's root, p5 or p6) and
# U-Boot's environment, which starts slot A, all made by tsp-image.py, then
# the card from genimage.cfg with the stock boot chain from tsp-boot.

set -e

BOARD_DIR=$2

if grep -q '^BR2_SOL_DEV=y' "$BR2_CONFIG"; then
	level=4 quiet=
else
	level=0 quiet=" quiet"
fi
args="rootfstype=squashfs ro rootwait init=/sbin/init loglevel=$level$quiet"

python3 "$BOARD_DIR/tsp-image.py" bootimg "$BINARIES_DIR/tsp/Image" "root=/dev/mmcblk0p5 $args" "$BINARIES_DIR/boot.img"
python3 "$BOARD_DIR/tsp-image.py" bootimg "$BINARIES_DIR/tsp/Image" "root=/dev/mmcblk0p6 $args" "$BINARIES_DIR/boot-b.img"
sed "s|@LOGLEVEL@|$level|" "$BOARD_DIR/env.txt" > "$BINARIES_DIR/env.txt"
python3 "$BOARD_DIR/tsp-image.py" env "$BINARIES_DIR/env.txt" "$BINARIES_DIR/env.img"

exec support/scripts/genimage.sh -c "$BOARD_DIR/genimage.cfg"
