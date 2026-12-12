#!/bin/sh
#
# The root filesystem is read-only: add mount points for the writable
# partitions, and keep the SSH host keys on /data so they survive reboots and
# system updates. The Bluetooth pairings are on /data too, bind-mounted over
# /var/lib/bluetooth by S35bluetooth: a link there would break BlueZ's
# reinstall, whose install creates that directory.
#
# This directory and the board's (BR2_ROOTFS_POST_SCRIPT_ARGS) may carry
# rootfs-dev and rootfs-release, the files of one build variant only; the
# build's variant is copied in on top of the rootfs overlays, the board's
# last.
#
# The Bluetooth daemons start in the background from S35bluetooth, off the
# path to the first frame, so their packages' init scripts lose the S prefix
# that makes rcS run them.

set -e

BOARD_DIR=$2

# The external toolchain ships a debugger helper with absolute host paths.
# Keep it in the SDK only.
rm -f "$TARGET_DIR"/usr/lib/libstdc++.so.*-gdb.py

mkdir -p "$TARGET_DIR/boot" "$TARGET_DIR/data" "$TARGET_DIR/games"
# Earlier builds left a link here.
[ -L "$TARGET_DIR/var/lib/bluetooth" ] && rm "$TARGET_DIR/var/lib/bluetooth"
mkdir -p "$TARGET_DIR/var/lib/bluetooth"

# Replacing the key on a rebuild must also remove the previous one.
rm -f "$TARGET_DIR/root/.ssh/authorized_keys"
if grep -q '^BR2_SOL_DEV=y' "$BR2_CONFIG"; then
	variant=dev
	# Copy one plain public key, omitting any identifying comment.
	[ -r "${SOL_SSH_KEY:-}" ] || { echo "Set SOL_SSH_KEY to a public key file" >&2; exit 1; }
	key=$(awk 'NR == 1 && $1 ~ /^(ssh-ed25519|ssh-rsa|ecdsa-sha2-nistp(256|384|521))$/ && $2 ~ /^[A-Za-z0-9+\/]+=*$/ {print $1, $2}' "$SOL_SSH_KEY")
	[ -n "$key" ] || { echo "Invalid SSH public key" >&2; exit 1; }
	install -d -m 700 "$TARGET_DIR/root/.ssh"
	printf '%s\n' "$key" > "$TARGET_DIR/root/.ssh/authorized_keys"
	chmod 600 "$TARGET_DIR/root/.ssh/authorized_keys"
	ln -snf /data/dropbear "$TARGET_DIR/etc/dropbear"
else
	variant=release
fi
for d in "$(dirname "$0")" "$BOARD_DIR"; do
	if [ -d "$d/rootfs-$variant" ]; then
		cp -a "$d/rootfs-$variant/." "$TARGET_DIR/"
	fi
done

# A development build may carry the network its first start joins
# (SOL_WIFI_SEED=FILE, a wpa_supplicant.conf), for a board with no USB link:
# the TrimUI Smart Pro's S41wifi copies it to /data/wifi when there is no
# network saved there. The file stays out of the repository; the image then
# holds the network's password.
rm -f "$TARGET_DIR/etc/sol-wifi-seed.conf"
if [ "$variant" = dev ] && [ -n "${SOL_WIFI_SEED:-}" ]; then
	install -m 600 "$SOL_WIFI_SEED" "$TARGET_DIR/etc/sol-wifi-seed.conf"
fi

# The system's version, which Settings shows (solui, use_console): 0.1 and
# the number of commits it was built from, which grows with each build as
# RetroAchievements asks of a client's version (sold's user agent), the
# commit and the day. A tree exported without .git (git archive) says its
# commit, and the number after it, in .sol-rev.
top="$(dirname "$0")/../../.."
if rev=$(git -C "$top" rev-parse --short HEAD 2>/dev/null); then
	count=$(git -C "$top" rev-list --count HEAD)
else
	read -r rev count 2>/dev/null < "$top/.sol-rev" || rev=dev
fi
echo "Sol 0.1.${count:-0} · $rev · $(date +%Y-%m-%d)" > "$TARGET_DIR/etc/sol-version"
# The board (BOARD=, which an update must be for, and the USB link's subnet)
# is the board overlay's /etc/sol-board: the boot scripts source it, so it is
# not written over here.
grep -q "^BOARD=$(basename "$BOARD_DIR")$" "$TARGET_DIR/etc/sol-board" || { echo "no BOARD= in /etc/sol-board" >&2; exit 1; }

# The frontend starts once the boot scripts are done, and again if it stops.
if ! grep -q sol-frontend "$TARGET_DIR/etc/inittab"; then
	echo "::respawn:/usr/libexec/sol-frontend" >> "$TARGET_DIR/etc/inittab"
fi

for s in S30dbus-daemon S40bluetoothd; do
	if [ -e "$TARGET_DIR/etc/init.d/$s" ]; then
		mv "$TARGET_DIR/etc/init.d/$s" "$TARGET_DIR/etc/init.d/${s#S[0-9][0-9]}"
	fi
done
