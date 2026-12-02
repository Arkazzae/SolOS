#!/bin/sh
#
# Runs games in the game host on the Pi, with no pad: builds solhost for it
# (with solui's linker, solui/tools/pi-build.sh), waits until no other session's
# benchmark (a run-* example of a core, as ./run-snes) or game host run
# (./solhost) runs there, puts it in /data/solui-port, holds the frontend off and
# runs each game FRAMES frames (600), printing what solhost reports. Its saves go
# to /data/solui-port/saves, not the console's. The frontend comes back at the
# end; the Pi is not restarted.
#
#   host/tools/pi-run.sh CONSOLE GAME [CONSOLE GAME]...
#
# GAME is the file on the Pi, as a game in the console's folder for that console.

set -e
cd "$(dirname "$0")/.."
PI=${PI:-root@192.168.7.1}
FRAMES=${FRAMES:-600}
on_pi() { ssh -o BatchMode=yes "$PI" "$@"; }
[ $# -ge 2 ] || { echo "usage: $0 CONSOLE GAME [CONSOLE GAME]..." >&2; exit 2; }

../solui/tools/pi-build.sh > /dev/null
RUSTFLAGS="-C target-cpu=cortex-a53 -C target-feature=+neon,+vfp4" CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER=$PWD/../target/pi-sysroot/cc.sh \
	cargo build --release --target armv7-unknown-linux-gnueabihf >&2

runs=""
while [ $# -ge 2 ]; do
	runs="$runs SOLHOST_FRAMES=$FRAMES SOLHOST_SAVES=/data/solui-port/saves ./solhost '$1' '$2' 2>&1;"
	shift 2
done

idle=0
while [ $idle -lt 2 ]; do
	if [ "$(on_pi 'ps | grep -c "[/]run-\|[.]/solhost"')" = 0 ]; then idle=$((idle + 1)); else
		[ $idle = 0 ] && echo "pi-run: waiting for the benchmarks and other host runs on the Pi to end" >&2
		idle=0
	fi
	[ $idle -lt 2 ] && sleep 20
done
on_pi 'mkdir -p /data/solui-port && cat > /data/solui-port/solhost.new && chmod 755 /data/solui-port/solhost.new &&
	mv /data/solui-port/solhost.new /data/solui-port/solhost' < ../target/armv7-unknown-linux-gnueabihf/release/solhost
on_pi "cd /data/solui-port && trap 'rm -f /run/solui.hold' EXIT INT TERM HUP &&
	touch /run/solui.hold && { killall solui 2>/dev/null; sleep 2; $runs }"
