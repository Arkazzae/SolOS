#!/bin/sh
# Install through the same parser and slot lock as the web panel.
# Usage: deploy.sh [--trial] IMAGES_DIR user@host
set -eu

trial=
if [ "$1" = --trial ]; then trial=--trial; shift; fi
images=$1
host=$2
board=$(sed -n 's/^BOARD=//p' "$images/../target/etc/sol-board")
case $board in
	zero2w|rpi5) ;;
	tsp) [ -z "$trial" ] || { echo "Trial requires a Raspberry Pi" >&2; exit 1; } ;;
	*) echo "Unknown board" >&2; exit 1 ;;
esac

remote() {
	ssh -o BatchMode=yes -o ConnectTimeout=5 -o ServerAliveInterval=2 \
		-o ServerAliveCountMax=3 -- "$host" "$@"
}

running_slot() {
	remote 'cat /proc/cmdline' | awk '{
		for (i = 1; i <= NF; i++) if ($i ~ /^root=/) root = $i
		if (root == "root=/dev/mmcblk0p2") print "a"
		if (root == "root=/dev/mmcblk0p3") print "b"
	}'
}

[ "$(remote 'sed -n "s/^BOARD=//p" /etc/sol-board')" = "$board" ] || {
	echo "The connected board does not match the image" >&2
	exit 1
}
if [ "$board" != tsp ]; then
	old=$(running_slot)
	case $old in
		a) next=b part=3 ;;
		b) next=a part=2 ;;
		*) echo "Cannot identify the running slot" >&2; exit 1 ;;
	esac
	# Never overwrite the fallback while running an uncommitted system.
	remote "set -e; mount -t vfat -o ro /dev/mmcblk0p1 /boot
		trap 'umount /boot' EXIT
		grep -qx 'os_prefix=$old/' /boot/config.txt"
fi

pack=$(mktemp)
trap 'rm -f "$pack"' EXIT
"$(dirname "$0")/update-pack.sh" "$images" "$board" "$pack" $trial > /dev/null
digest=$(sha256sum "$pack" | cut -d' ' -f1)
remote 'set -e
	file=$(mktemp)
	trap '\''rm -f "$file"'\'' EXIT
	cat > "$file"
	echo "'"$digest"'  $file" | sha256sum -c -
	sold update "$file"' < "$pack"

if [ "$board" = tsp ]; then
	remote 'sync; reboot'
	exit 0
fi
if [ -n "$trial" ]; then
	remote "echo 'trial $digest' >> /data/boot.log && sync"
fi
echo "Starting slot $next"
remote 'sync; mount -o remount,ro /games; mount -o remount,ro /data
	(sleep 1; sol-reboot "0 tryboot") >/dev/null 2>&1 &'
sleep 15
wanted=$next
if [ -n "$trial" ]; then
	wanted=$old
	sleep 10
fi
for i in $(seq 1 60); do
	if [ "$(running_slot 2>/dev/null)" = "$wanted" ]; then
		if [ -n "$trial" ]; then
			# The trial has no SSH. Its first frame must precede the
			# current startup in the boot log on the data partition.
			remote "sed -n '/^trial $digest$/,\$p' /data/boot.log | grep '^/dev/mmcblk0p$part .*first frame at '"
		else
			remote "for i in \$(seq 1 40); do
				dmesg | grep 'sol: committed slot $next' && exit 0
				sleep 0.5
			done; exit 1"
		fi
		exit 0
	fi
	sleep 1
done
echo "Slot $wanted did not return over SSH" >&2
exit 1
