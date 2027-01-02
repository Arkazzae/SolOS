#!/bin/sh
# Exercise both paths across process boundaries, with a private profile per game.
set -eu

fail() { echo "check-resume: $*" >&2; exit 1; }
host=${SOLHOST:-solhost}
consoles=$("$host" --consoles)
[ -n "$consoles" ] || fail "host has no consoles"
all=0
adapters=
reference=
reference_systems=
case "${1:-}" in
    --fixtures)
        [ "$#" -eq 2 ] || fail "usage: $0 --fixtures DIRECTORY"
        games=$2
        if [ -d "$games/reference" ]; then
            reference=$games/reference
        fi
        shift 2
        for sys in $consoles; do
            for file in "$games/$sys".*; do
                set -- "$@" "$sys" "$file"
            done
        done
        # Older fixture sets only have one image per native console.
        # New sets also exercise four adapter modes under gb and snes.
        if [ -d "$games/adapters" ]; then
            adapters=$games/adapters
            unset SOLHOST_SGB
            set -- "$@" gb "$adapters/builtin.sgb" gb "$adapters/paired/tv.sgb" \
                snes "$adapters/duo.st" snes "$adapters/pack.bs"
        fi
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

check_adapter() {
    [ -n "$adapters" ] || return 0
    case "$game" in
        "$adapters/builtin.sgb") magic=SOLSGB ;;
        "$adapters/paired/tv.sgb") magic=SOLSNES ;;
        "$adapters/duo.st")
            magic=SOLSNES
            # The slot A program reads 0x37 (ASCII 7) from slot B.
            [ "$(dd if="$dir/sram" bs=1 count=1 2>/dev/null)" = 7 ] || fail "$name lost slot B"
            ;;
        "$adapters/pack.bs")
            magic=SOLSNES
            # The pack follows 32 KiB of SRAM. Its label starts at 0xffc0.
            [ "$(dd if="$dir/sram" bs=1 skip=98240 count=1 2>/dev/null)" = L ] || fail "$name lost the BS-X pack"
            ;;
        *) return 0 ;;
    esac
    for save in qr state-1; do
        [ "$(dd if="$dir/$save" bs=1 count="${#magic}" 2>/dev/null)" = "$magic" ] || fail "$name used the wrong core for $save"
        [ "$(head -n 3 "$dir/$save.ppm" | tail -n 1)" = "256 224" ] || fail "$name wrong TV size for $save"
    done
}

if [ -n "$reference" ]; then
    # A display refresh must correspond to one guest frame even for
    # 50 Hz and 75 Hz machines when comparing with the WebAssembly run.
    export SOLHOST_ONE_FRAME=1
    reference_systems=$(cat "$reference/systems") || fail "missing reference manifest"
    [ -n "$reference_systems" ] || fail "empty reference manifest"
    for id in $reference_systems; do
        case " $consoles " in *" $id "*) ;; *) fail "unknown reference console $id" ;; esac
        for frame in 2 "$SOLHOST_FRAMES" "$((SOLHOST_FRAMES + 2))" "$((2 * SOLHOST_FRAMES))"; do
            [ -s "$reference/$id-$frame" ] || fail "missing reference for $id at frame $frame"
        done
    done
    [ "$SOLHOST_FRAMES" = "$(cat "$reference/frames")" ] || fail "reference set uses a different frame count"
fi

check_reference() {
    case " $reference_systems " in *" $sys "*) ;; *) return 0 ;; esac
    digest=$(sha256sum "$dir/$1")
    [ "${digest%% *}" = "$(cat "$reference/$sys-$2")" ] || fail "$sys $1 differs from WebAssembly at frame $2"
    echo "MATCH $sys $1 at $2"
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
    check_adapter
    check_reference state-1 2
    check_reference qr "$SOLHOST_FRAMES"
    run resume 1
    check_adapter
    check_reference qr "$((2 * SOLHOST_FRAMES))"
    # The manual state has to work on its own.
    rm "$dir/qr" "$dir/qr.ppm"
    run state-1 1
    [ -s "$dir/qr" ] && [ -s "$dir/qr.ppm" ] || fail "$sys did not save after loading state-1"
    check_adapter
    check_reference qr "$((2 + SOLHOST_FRAMES))"
    rm -rf "$SOLHOST_DATA"
    checked="$checked $sys"
    echo "PASS $sys $name"
done
if [ "$all" = 1 ]; then
    for sys in $consoles; do
        case "$checked " in *" $sys "*) ;; *) fail "missing test for $sys" ;; esac
    done
fi
