#!/bin/sh
# A live window of the console's HDMI picture, with its sound, through a USB HDMI grabber on the PC (a UVC
# device giving MJPEG, such as the MacroSilicon MS2130 "USB3 Video").
#
#   solui/tools/hdmi-view.sh [--no-audio] [--30] [/dev/videoN]
#   solui/tools/hdmi-view.sh --shot FILE.png      one frame
#   solui/tools/hdmi-view.sh --clip FILE.mkv SEC  the grabber's MJPEG as it comes, for SEC seconds
#
# --shot and --clip ask a running window for them (over its mpv socket), so it keeps showing; with none they
# open the grabber themselves.
#
# The window is mpv's with low-latency settings: f fullscreen, s a screenshot into ~/Pictures/sol-hdmi, q quits
# (the sound stops with it). --30 asks the grabber for 30 fps instead of 60 (less USB bandwidth). The device
# is the first video4linux capture node named like a grabber unless one is given; HDMI_SOURCE= names the
# PipeWire source for the sound when it cannot be found from the grabber's name.
#
# The grabber gives flat black frames for about 1.5 s after the stream opens: a black window at first is not a
# missing signal. Grabbers often do not raise hot-plug; the console's forced HDMI connector outputs anyway.
set -eu

audio=1
fps=60
dev=
shot=
clip=
secs=
while [ $# -gt 0 ]; do
	case $1 in
	--no-audio) audio=0 ;;
	--30) fps=30 ;;
	--shot) shot=${2:?--shot FILE}; shift ;;
	--clip) clip=${2:?--clip FILE SEC}; secs=${3:?--clip FILE SEC}; shift 2 ;;
	/dev/video*) dev=$1 ;;
	-h|--help) sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
	*) echo "hdmi-view: unknown argument $1" >&2; exit 2 ;;
	esac
	shift
done
sock=${XDG_RUNTIME_DIR:-/tmp}/sol-hdmi.sock
# A command to the running window; fails when there is none.
ipc() { [ -S "$sock" ] && printf '%s\n' "$1" | socat -t 2 - "UNIX-CONNECT:$sock" 2>/dev/null | grep -q '"error":"success"'; }
abs() { case $1 in /*) echo "$1" ;; *) echo "$PWD/$1" ;; esac; }

# A UVC device has several nodes; the capture one is index 0.
if [ -z "$dev" ]; then
	for node in /sys/class/video4linux/video*; do
		[ -e "$node/name" ] || continue
		[ "$(cat "$node/index" 2>/dev/null || echo 0)" = 0 ] || continue
		case $(cat "$node/name") in
		*USB3\ Video*|*USB\ Video*|*HDMI*|*[Cc]apture*) dev=/dev/${node##*/}; break ;;
		esac
	done
fi
if [ -z "$dev" ] || [ ! -e "$dev" ]; then
	echo "hdmi-view: no HDMI grabber found (give its /dev/videoN)" >&2
	exit 1
fi
name=$(cat "/sys/class/video4linux/${dev##*/}/name" 2>/dev/null || echo "$dev")
grab="-hide_banner -loglevel error -f v4l2 -input_format mjpeg -video_size 1920x1080 -framerate $fps -i $dev"

if [ -n "$shot" ]; then
	file=$(abs "$shot")
	ipc "{\"command\":[\"screenshot-to-file\",\"$file\",\"video\"]}" && exit 0
	# shellcheck disable=SC2086
	exec ffmpeg $grab -ss 2.5 -frames:v 1 -update 1 -y "$file"
fi
if [ -n "$clip" ]; then
	file=$(abs "$clip")
	if ipc "{\"command\":[\"set_property\",\"stream-record\",\"$file\"]}"; then
		sleep "$secs"
		ipc '{"command":["set_property","stream-record",""]}'
		exit 0
	fi
	# shellcheck disable=SC2086
	exec ffmpeg $grab -ss 2 -t "$secs" -c copy -y "$file"
fi

loop=
stop() { [ -n "$loop" ] && kill "$loop" 2>/dev/null; true; }
trap stop EXIT INT TERM

# The grabber's sound is a PipeWire source named after its card ("USB3 Video" -> …USB3_Video…); a loopback to
# the default output adds little delay, where mpv's own A/V sync would hold the picture back.
if [ "$audio" = 1 ] && command -v pw-loopback >/dev/null; then
	src=${HDMI_SOURCE:-}
	if [ -z "$src" ]; then
		key=$(printf '%s' "${name%%:*}" | tr ' ' _)
		src=$(pactl list short sources 2>/dev/null | awk -v k="$key" '$2 !~ /monitor/ && index($2, k) { print $2; exit }')
	fi
	if [ -n "$src" ]; then
		pw-loopback -C "$src" -l 40 -n sol-hdmi-audio >/dev/null 2>&1 &
		loop=$!
	else
		echo "hdmi-view: no sound source for $name (set HDMI_SOURCE=)" >&2
	fi
fi

shots=$HOME/Pictures/sol-hdmi
mkdir -p "$shots"
echo "hdmi-view: $dev ($name), 1920x1080 MJPEG at $fps fps"
mpv --title="Sol HDMI ($dev)" --profile=low-latency --untimed --no-cache --no-osc --osd-level=0 \
	--demuxer-lavf-o=input_format=mjpeg,video_size=1920x1080,framerate=$fps \
	--screenshot-directory="$shots" --screenshot-template='%tF-%tH%tM%tS' \
	--input-ipc-server="$sock" --keep-open=no --really-quiet "av://v4l2:$dev"
