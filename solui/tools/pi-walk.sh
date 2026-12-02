#!/bin/sh
#
# Clicks through the UI on the Pi's display, as a pad would, and reports the
# frames that came late, the slow ones and the memory over the run
# (tools/trace.py): solui built for the Pi (pi-build.sh) runs the card's games
# with the game host, a trace on, its settings and the games' saves apart
# from the console's own; sol-input, built here from external/package/
# sol-tools, presses the buttons. It waits until no other session's benchmark
# (./run-*) runs on the Pi, holds the frontend off and lets it back at the end.
#
#   solui/tools/pi-walk.sh
#
# GOV sets the CPU's frequency governor for the walk (schedutil, performance),
# the one before coming back at the end.
#
# Needs the game host in /data/solui-port/solhost (host/tools/pi-run.sh puts
# it there).

set -e
cd "$(dirname "$0")/.."
PI=${PI:-root@192.168.7.1}
on_pi() { ssh -o BatchMode=yes "$PI" "$@"; }

bin=$(tools/pi-build.sh)
X=target/pi-sysroot/debs/x
mkdir -p target/pi-tools
clang --target=armv7-unknown-linux-gnueabihf -O2 -nostdinc -isystem "$(clang -print-resource-dir)/include" \
	-isystem $X/usr/arm-linux-gnueabihf/include -idirafter /usr/include \
	-c ../external/package/sol-tools/src/sol-input.c -o target/pi-tools/sol-input.o
target/pi-sysroot/cc.sh target/pi-tools/sol-input.o -o target/pi-tools/sol-input -lc
on_pi 'cat > /data/solui-port/solui-walk && chmod 755 /data/solui-port/solui-walk' < "$bin"
on_pi 'cat > /data/solui-port/sol-input && chmod 755 /data/solui-port/sol-input' < target/pi-tools/sol-input

idle=0
while [ $idle -lt 2 ]; do
	if [ "$(on_pi 'ps | grep -c "[/]run-"')" = 0 ]; then idle=$((idle + 1)); else
		[ $idle = 0 ] && echo "pi-walk: waiting for the benchmarks on the Pi to end" >&2
		idle=0
	fi
	[ $idle -lt 2 ] && sleep 20
done

on_pi "GOV='${GOV:-}'
"'cd /data/solui-port && rm -rf walk && mkdir -p walk/data walk/saves &&
G=/sys/devices/system/cpu/cpufreq/policy0/scaling_governor; before=$(cat $G)
trap "killall solui-walk 2>/dev/null; rm -f /run/solui.hold; echo $before > $G" EXIT INT TERM HUP
[ -n "$GOV" ] && echo $GOV > $G
touch /run/solui.hold; killall solui 2>/dev/null; sleep 2
SOLHOST_FRAMES=240 SOLHOST_SAVES=walk/saves ./solui-walk ui --games /games --host ./solhost --data walk/data \
	--trace walk/trace --assets /data/solui-port > walk/log 2>&1 &
sleep 4
press() { ./sol-input -d 220 "$@"; sleep 0.5; }
# Start: the rail of games, quickly held, the consoles row, a game page and its tabs.
press right right right right right right left left left left left left
press hold:right:1500 hold:left:1500
press down right right right right right left left left left left up
press menu rb rb lb lb b
# The library: consoles, the games of one, letters, a favourite, a game page, other consoles.
press rb a right right right a right right right right down down rt rt lt x x menu rb b
press rb rb lb b left left left left a down down b
# Settings: every category, into each page, a choice changed and back.
press rb down down down down down down down up up up up up up up
press a down down down left right right b down a down down a b b
press down down a a b b down a down a down a b b b
# The network screens: the web panel, Wi-Fi and its keyboard.
press down down down a a b down a a right right a y a x menu b b b
# Back to Start and a game, three times over: the display to the game host and back.
press lb lb up up a
sleep 7
press a
sleep 7
press right a
sleep 7
press guide
sleep 3
killall solui-walk; sleep 1
cat walk/log | tail -5'
on_pi 'cat /data/solui-port/walk/trace' > target/pi-walk.trace
python3 tools/trace.py target/pi-walk.trace
