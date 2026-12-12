#!/bin/sh
#
# A system update as one file, for the web panel (sold/src/update.rs): the
# board it is for, its version, the slot's firmware config and command line,
# the boot partition's files (the Pis'; a board started by U-Boot has none)
# and, last, the root filesystem, so the console writes it into its other slot
# as it comes.
#
#   update-pack.sh IMAGES_DIR BOARD OUT_FILE [--trial]

set -e

IMAGES=$1
BOARD=$2
OUT_FILE=$3
trial=${4:-}
[ -z "$trial" ] || [ "$trial" = --trial ] || exit 2
[ "$(sed -n 's/^BOARD=//p' "$IMAGES/../target/etc/sol-board")" = "$BOARD" ] || {
	echo "The image belongs to a different board" >&2
	exit 1
}

[ -f "$IMAGES/rootfs.squashfs" ] || { echo "no $IMAGES/rootfs.squashfs, build first" >&2; exit 1; }
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
echo "$BOARD" > "$stage/board"
cp "$IMAGES/../target/etc/sol-version" "$stage/version"
if [ -f "$IMAGES/slot.txt" ]; then
	cp "$IMAGES/slot.txt" "$IMAGES/cmdline.txt.in" "$stage/"
	mkdir "$stage/boot"
	if [ -n "$trial" ]; then
		# A test must leave the shared firmware and settings untouched.
		cp -r "$IMAGES/bootfs/a" "$stage/boot/"
		sed -i 's/$/ sol.nocommit/' "$stage/cmdline.txt.in"
	else
		cp -r "$IMAGES/bootfs/." "$stage/boot/"
	fi
	# The order the console reads them in: the root filesystem last.
	tar --owner=0 --group=0 -C "$stage" -cf "$OUT_FILE" board version slot.txt cmdline.txt.in boot
else
	[ -z "$trial" ] || { echo "Trial requires a Raspberry Pi image" >&2; exit 1; }
	# A board that starts its slots through U-Boot (the TrimUI Smart Pro):
	# its boot images are on the card already, one a slot; only the root
	# filesystem changes.
	tar --owner=0 --group=0 -C "$stage" -cf "$OUT_FILE" board version
fi
tar --owner=0 --group=0 -C "$IMAGES" -rf "$OUT_FILE" rootfs.squashfs
echo "$OUT_FILE"
