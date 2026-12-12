# Sourced by the fake commands the tests put first in PATH (lib.sh sets the
# environment). A fake logs its call, counts it for the power cut a test asks
# for, and can be made to fail.
#
# State, all under $SOL_TEST_STATE:
#   calls        every call, with the virtual clock (ms) in front
#   events       what happened that the calls do not say: FED, RESET, POWER-CUT
#   count, cut   the number of calls so far, and the call a power cut hits just before it
#   clock        virtual time in ms; only the fake sleep moves it
#   fail.KEY     "SKIP FAIL": the call with this KEY passes SKIP times, then fails FAIL times
#                (or "always")
PATH=/usr/bin:/bin
name=${0##*/}
STATE=$SOL_TEST_STATE
ROOT=$SOL_ROOT

clock() { cat "$STATE/clock" 2> /dev/null || echo 0; }
event() { echo "$(clock) $*" >> "$STATE/events"; }

power_cut() {
	event "POWER-CUT before call $n ($name)"
	kill -9 -- "-$(cat "$STATE/pgid")"
	sleep 5
}

note_call() {
	local args=$*
	echo "[$(clock)] $name ${args//$ROOT/<root>}" >> "$STATE/calls"
	n=$(($(cat "$STATE/count" 2> /dev/null || echo 0) + 1))
	echo $n > "$STATE/count"
	if [ "$(cat "$STATE/cut" 2> /dev/null)" = "$n" ]; then
		power_cut
	fi
}

# A format takes seconds: say whether the watchdog is being fed meanwhile (the
# feeder has a moment to start, as it has on the console).
running() {
	local i
	for i in $(seq 50); do
		[ -e "$STATE/feeding" ] && break
		/usr/bin/sleep 0.02
	done
	event "RUN $name feeding=$([ -e "$STATE/feeding" ] && echo yes || echo no)"
}

# Power is cut in the middle of this call, once it has done $1 of its work.
cut_mid() {
	if [ "$(cat "$STATE/cutmid" 2> /dev/null)" = "$n" ]; then
		power_cut
	fi
}

fails_now() {
	local f=$STATE/fail.$1 skip fail
	[ -e "$f" ] || return 1
	read -r skip fail < "$f"
	if [ "$skip" -gt 0 ]; then
		echo "$((skip - 1)) $fail" > "$f"
		return 1
	fi
	[ "$fail" = always ] && return 0
	[ "$fail" -gt 0 ] || return 1
	echo "0 $((fail - 1))" > "$f"
}

# Writes bytes (printf escapes) into a device image at an offset.
poke() { printf "$3" | dd of="$1" bs=1 seek="$2" conv=notrunc 2> /dev/null; }
zero() { dd if=/dev/zero of="$1" bs=1 seek="$2" count="$3" conv=notrunc 2> /dev/null; }

# A filesystem's contents live in $STATE/fs/<device name>; $ROOT/data and
# friends show them while mounted. A change reaches the card (the directory
# under fs/) at sync or umount, and is lost with a power cut before that.
flush() { # MOUNTPOINT
	local dir=$1 target
	target=$(cat "$STATE/mounted.${dir##*/}")
	rm -rf "$target"
	mkdir -p "$target"
	cp -a "$dir/." "$target/"
}

# The mount point a mounted.NAME file stands for.
flush_named() {
	case $1 in
	boot | data | games) flush "$ROOT/$1" ;;
	esac
}
