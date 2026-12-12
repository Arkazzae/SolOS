#!/bin/bash
# Shared by the boot script tests (run.sh runs them all). The scripts in
# rootfs-overlay/etc/init.d run on a console under BusyBox ash and cannot be
# started there from here, so a test runs one under `busybox sh` (dash if there
# is no busybox) in a directory standing in for / (SOL_ROOT), with fake
# commands first in PATH: nothing but BusyBox applets and the fakes can be
# found, as on the console. A fake logs its call (calls), and a test makes it
# fail, or cuts the power just before the Nth call; see fakes/_lib.bash.
#
# Fakes: mount umount sync watchdog dmesg pidof sfdisk partx mkfs.ext4
# mkfs.exfat e2fsck sold, and sleep, which is a function in the shell under test
# (see run_s90slot) because BusyBox ash has it built in. The clock is virtual:
# the fake sleep moves it.

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
FAKES=$HERE/fakes
INITD=$(cd "$HERE/../rootfs-overlay/etc/init.d" && pwd)
TSP_INITD=$(cd "$HERE/../../tsp/rootfs-overlay/etc/init.d" && pwd)

PASS=0
FAILED=0

pick_shell() {
	BB=
	if [ -n "${SOL_TEST_SH:-}" ]; then
		read -ra SH <<< "$SOL_TEST_SH"
	elif command -v busybox > /dev/null; then
		BB=$(command -v busybox)
		SH=("$BB" sh)
	elif [ -x /usr/lib/initcpio/busybox ]; then
		# Arch's mkinitcpio-busybox: ash and the common applets, no mount or od.
		BB=/usr/lib/initcpio/busybox
		SH=("$BB" sh)
	elif command -v dash > /dev/null; then
		SH=("$(command -v dash)")
	else
		echo "no busybox or dash to run the scripts under" >&2
		exit 2
	fi
}

# The applets the scripts use: BusyBox's when this busybox has them, else the host's.
APPLETS="cat cp mv rm mkdir rmdir touch grep sed xxd ls"

sandbox() {
	T=$(mktemp -d "${TMPDIR:-/tmp}/sol-boot-test.XXXXXX")
	ROOT=$T/root STATE=$T/state BIN=$T/bin
	mkdir -p "$ROOT"/{dev,proc/device-tree/chosen/bootloader,sys/class/block,boot,data,games,run} \
		"$STATE"/{fs,card,bootfs} "$BIN"
	chmod a-w "$ROOT/boot" "$ROOT/data" "$ROOT/games"
	local a list=
	[ -n "$BB" ] && list=$("$BB" --list)
	for a in $APPLETS; do
		if [ -n "$BB" ] && grep -qx "$a" <<< "$list"; then
			ln -s "$BB" "$BIN/$a"
		else
			ln -s "$(command -v "$a")" "$BIN/$a"
		fi
	done
	local f
	for f in "$FAKES"/*; do
		[[ ${f##*/} == _* ]] || ln -s "$f" "$BIN/${f##*/}"
	done
	echo 0 > "$STATE/clock"
	echo 15000 > "$STATE/reset-at"
	: > "$STATE/table"
	: > "$STATE/newparts"
	: > "$STATE/pgid"
	mkfifo "$ROOT/dev/kmsg"
	: > "$STATE/kmsg"
	# /dev/kmsg: a FIFO read into a file, as the scripts write to it with > (a
	# plain file would keep only the last message).
	/usr/bin/setsid /bin/bash -c 'while :; do cat "$1" >> "$2"; done' kmsg "$ROOT/dev/kmsg" "$STATE/kmsg" &
	KMSG_PID=$!
}

sandbox_done() {
	[ -n "${KMSG_PID:-}" ] && kill -- "-$KMSG_PID" 2> /dev/null
	case $T in
	"${TMPDIR:-/tmp}"/sol-boot-test.*)
		chmod -R u+w "$T"
		rm -rf -- "$T"
		;;
	esac
}

# Waits until everything the scripts wrote to /dev/kmsg is in the log.
kmsg_sync() {
	echo "__sync__" > "$ROOT/dev/kmsg"
	local i
	for i in $(seq 100); do
		grep -q __sync__ "$STATE/kmsg" && break
		/usr/bin/sleep 0.02
	done
}

fresh_logs() {
	: > "$STATE/calls"
	: > "$STATE/events"
	: > "$STATE/stderr"
	: > "$STATE/kmsg"
	echo 0 > "$STATE/count"
	rm -f "$STATE/fed" "$STATE/feeding"
}

# The next run is cut just before its Nth counted call (mid: when it has done a
# format's wiping part).
cut_before() { echo "$1" > "$STATE/cut"; }
cut_in() { echo "$1" > "$STATE/cutmid"; }

# Runs a command in a session of its own: a power cut kills the whole group.
# What the script and the fakes print on stderr goes to a file, and so does the
# shell's own "Killed" for a power cut.
in_group() {
	env -i PATH="$BIN" HOME=/ SOL_ROOT="$ROOT" SOL_TEST_STATE="$STATE" SOL_TEST_FAKES="$FAKES" \
		/usr/bin/setsid -w /bin/bash -c 'echo $$ > "$SOL_TEST_STATE/pgid"; exec "$@"' bash "$@" < /dev/null
} 2>> "$STATE/stderr"

# S90slot as rcS runs it, and waits for the commit it leaves in the background.
# BusyBox ash has sleep built in, which no fake in PATH can replace; a function
# in the shell that sources the script does, and runs the fake.
run_s90slot() {
	fresh_logs
	in_group "${SH[@]}" -c 'sleep() { "$SOL_TEST_FAKES/sleep" "$@"; }; set -- start; . "$0"; wait' \
		"${SOL_TEST_S90SLOT:-$INITD/S90slot}"
	STATUS=$?
	kmsg_sync
}

# A storage script the way rcS runs it.
run_storage() { # SCRIPT
	local script=$1
	fresh_logs
	in_group "${SH[@]}" "$script" start
	STATUS=$?
	kmsg_sync
	# A power cut is for one run.
	rm -f "$STATE/cut" "$STATE/cutmid"
}

# The state after a power cut or a reboot: what was only in memory is gone, the
# kernel finds the partitions the table lists. With WRITTEN=1 what had been
# written to the mounted filesystems has reached the card (the journal's commit
# came before the power went), as if every write had been synced; without it,
# only what was synced has.
reboot() {
	local m d
	for m in "$STATE"/mounted.*; do
		[ -e "$m" ] || continue
		d=$ROOT/${m##*mounted.}
		if [ -n "${WRITTEN:-}" ]; then
			rm -rf "$(cat "$m")"
			mkdir -p "$(cat "$m")"
			cp -a "$d/." "$(cat "$m")/"
		fi
	done
	for m in "$STATE"/mounted.*; do
		[ -e "$m" ] || continue
		d=$ROOT/${m##*mounted.}
		chmod -R u+w "$d"
		find "$d" -mindepth 1 -delete
		chmod a-w "$d"
		rm "$m"
	done
	rm -f "$STATE/fed" "$STATE/feeding" "$STATE/cut" "$STATE/cutmid" "$ROOT/dev/watchdog"
	echo 0 > "$STATE/clock"
	local part
	while read -r part; do
		ln -sf "$STATE/card/$part" "$ROOT/dev/$part"
	done < "$STATE/table"
}

# --- checks

ok() { # DESCRIPTION COMMAND...
	local d=$1
	shift
	if "$@" > /dev/null 2>&1; then
		PASS=$((PASS + 1))
	else
		FAILED=$((FAILED + 1))
		echo "  FAIL: $d"
		CASE_FAILED=1
	fi
}

case_begin() {
	echo "$1"
	CASE_FAILED=
}

# What happened in the last run.
dump_logs() {
	echo "  --- calls"; sed 's/^/  /' "$STATE/calls"
	echo "  --- events"; sed 's/^/  /' "$STATE/events"
	echo "  --- kmsg"; grep -v __sync__ "$STATE/kmsg" | sed 's/^/  /'
	echo "  --- stderr"; sed 's/^/  /' "$STATE/stderr"
}

# Shows what happened in a case that failed.
case_end() {
	[ -n "$CASE_FAILED" ] && dump_logs
	sandbox_done
}

summary() {
	echo "$PASS checks passed, $FAILED failed"
	[ "$FAILED" -eq 0 ]
}

calls() { cut -d' ' -f2- "$STATE/calls" | grep -E "^$1( |\$)"; }
ncalls() { calls "$1" | wc -l; }
nevents() { grep -c "$1" "$STATE/events"; }
logged() { grep -v __sync__ "$STATE/kmsg" | grep -q "$1"; }
not() { ! "$@"; }

# The calls matching these patterns (whole log lines), in this order.
in_order() {
	local line=0 pat n
	for pat; do
		n=$(tail -n +$((line + 1)) "$STATE/calls" | grep -n -m1 -E -- "$pat" | cut -d: -f1)
		[ -n "$n" ] || return 1
		line=$((line + n))
	done
}
