#!/bin/sh
# Exercise both paths across process boundaries, with a private profile per game.
set -eu

fail() { echo "check-resume: $*" >&2; exit 1; }
host=${SOLHOST:-solhost}
consoles=$("$host" --consoles)
[ -n "$consoles" ] || fail "host has no consoles"
all=0
case "${1:-}" in
    --fixtures)
        [ "$#" -eq 2 ] || fail "usage: $0 --fixtures DIRECTORY"
        games=$2
        shift 2
        for sys in $consoles; do
            for file in "$games/$sys".*; do
                set -- "$@" "$sys" "$file"
            done
        done
        all=1
        ;;
    --all) all=1; shift ;;
esac
[ "$#" -gt 0 ] && [ $(($# % 2)) -eq 0 ] || fail "usage: $0 [--all] CONSOLE GAME [CONSOLE GAME]..."
export SOLHOST_FRAMES=${FRAMES:-12}
case "$SOLHOST_FRAMES" in ''|*[!0-9]*) fail "FRAMES must be an integer" ;; esac
[ "$SOLHOST_FRAMES" -gt 2 ] || fail "need at least 3 frames"
tmp=$(mktemp -d "${TMPDIR:-/tmp}/sol-resume.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
unset SOLHOST_MENU SOLHOST_MENU_AT SOLHOST_SLEEP_AFTER SOLHOST_SPEED
export SOL_DISPLAY=offscreen EGL_PLATFORM=surfaceless SOLHOST_MODE=720p SOLHOST_SOUND=0 SOLHOST_RUMBLE=0
export SOLHOST_QR=1 SOLHOST_STATES=1 SOLHOST_SHOT_FRAME="$SOLHOST_FRAMES"
export SOLHOST_DATA="$tmp/data" SOLHOST_SAVES="$tmp/data/saves" SOL_PLAYING="$tmp/playing" XDG_CACHE_HOME="$tmp/cache"

run() {
    export SOLHOST_START="$1" SOLHOST_REQUIRE_STATE="$2" SOLHOST_SHOT="$tmp/$1.ppm"
    "$host" "$sys" "$game"
    [ -s "$SOLHOST_SHOT" ] || fail "$sys did not reach frame $SOLHOST_FRAMES on $1"
    rm "$SOLHOST_SHOT"
}

checked=""
while [ "$#" -gt 0 ]; do
    sys=$1 game=$2
    shift 2
    case " $consoles " in *" $sys "*) ;; *) fail "unknown console $sys" ;; esac
    [ -f "$game" ] || fail "missing game $game"
    name=${game##*/}
    dir="$SOLHOST_SAVES/$sys/${name%.*}"
    export SOLHOST_QUICK_SAVE_AT=2
    run fresh 0
    unset SOLHOST_QUICK_SAVE_AT
    for file in qr qr.ppm state-1 state-1.ppm; do
        [ -s "$dir/$file" ] || fail "missing or empty $dir/$file"
    done
    run resume 1
    # The manual state has to work on its own.
    rm "$dir/qr" "$dir/qr.ppm"
    run state-1 1
    [ -s "$dir/qr" ] && [ -s "$dir/qr.ppm" ] || fail "$sys did not save after loading state-1"
    rm -rf "$SOLHOST_DATA"
    checked="$checked $sys"
    echo "PASS $sys $name"
done
if [ "$all" = 1 ]; then
    for sys in $consoles; do
        case "$checked " in *" $sys "*) ;; *) fail "missing test for $sys" ;; esac
    done
fi
