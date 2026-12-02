#!/bin/sh
#
# End to end: the Worker under wrangler dev (local R2) and two consoles, A and
# B, each with its own data directory, running the real sold. Saves go from A
# to B with the time they were written, both change one, B keeps its own, a
# deletion goes across, two profiles of one console and a profile of the other
# with the same key stay apart or together as their keys say, a save the cloud
# lost is sent again instead of deleted, and a backup of every profile comes
# back.
#
#   cloud/test/sync.sh                       builds sold with cargo first
#   SOLD=/path/to/sold cloud/test/sync.sh    takes the binary built elsewhere (no cargo: on a desktop,
#                                            build it on the build server and copy it back)

set -eu
cd "$(dirname "$0")/.."
token=test-token-0123456789
port=8788
url=http://127.0.0.1:$port
work=$(mktemp -d)
if [ -n "${SOLD:-}" ]; then
	sold=$(realpath "$SOLD")
else
	cargo build -q --manifest-path ../Cargo.toml -p sold
	sold=$(realpath ../target/debug/sold)
fi
npx wrangler dev --ip 127.0.0.1 --port $port --var SOL_TOKEN:$token --persist-to "$work/r2" > "$work/wrangler.log" 2>&1 &
wrangler=$!
trap 'kill $wrangler 2>/dev/null; rm -rf "$work"' EXIT
for _ in $(seq 100); do curl -fs $url/ > /dev/null && break; sleep 0.2; done

# A console is a data directory; a profile on it is SOL_USER (the console's own is /data/user). No game is
# being played on the machine this runs on.
run() { console=$1; user=$2; shift 2; SOL_DATA=$work/$console SOL_USER=$user SOL_PLAYING=$work/playing "$sold" "$@"; }
a() { run a 1 "$@"; }
b() { run b 1 "$@"; }
game=snes/Super\ Mario\ World
as1="$work/a/users/1/saves/$game"
bs1="$work/b/users/1/saves/$game"
step() { printf '\n== %s\n' "$1"; }
fail() { echo "FAIL: $1"; exit 1; }
is() { [ "$(cat "$1")" = "$2" ] || fail "$1 is '$(cat "$1" 2>/dev/null)', not '$2'"; }
mtime() { stat -c %Y "$1"; }
dated() { [ "$(mtime "$1")" = "$2" ] || fail "$1 is dated $(mtime "$1"), not $2"; }
# 1 January 2020: a time before it is no date a console could have written.
since_2020() { [ "$(mtime "$1")" -ge 1577836800 ] || fail "$1 is dated $(mtime "$1"), before 2020"; }

step "API v1 is gone"
[ "$(curl -s -o /dev/null -w '%{http_code}' -H "authorization: Bearer $token" $url/v1/ping)" = 410 ] || fail "/v1 is not 410"
[ "$(curl -s -o /dev/null -w '%{http_code}' -H "authorization: Bearer $token" $url/v2/ping)" = 200 ] || fail "/v2 is not 200"

step "a wrong token is refused"
a cloud link $url wrong-token-0123456789 && fail "linked with a wrong token"
step "link both consoles"
a cloud link $url $token
b cloud link $url $token

step "A's save goes to B, with the time it was written"
mkdir -p "$as1"
echo a1 > "$as1/sram"
touch -d @1700000000 "$as1/sram"
# A board without a clock has written this one in 1970: B dates it when it comes.
echo q1 > "$as1/qr"
touch -d @100 "$as1/qr"
a cloud sync
b cloud sync
is "$bs1/sram" a1
dated "$bs1/sram" 1700000000
is "$bs1/qr" q1
since_2020 "$bs1/qr"
b cloud sync | grep -q "0 sent, 0 fetched" || fail "a second sync did something"

step "both change it: B gets a conflict and keeps its own"
echo a2 > "$as1/sram"
echo b2 > "$bs1/sram"
a cloud sync
b cloud sync | grep -q "1 in conflict" || fail "no conflict"
is "$bs1/sram.cloud" a2
grep -qx "$game/sram" "$work/b/users/1/cloud/conflicts" || fail "not in conflicts"
[ -e "$work/b/cloud/conflicts" ] && fail "the conflicts are in the console's cloud folder, not the profile's"
b cloud resolve "$game/sram" local
is "$bs1/sram.copy" a2
[ -e "$bs1/sram.cloud" ] && fail "sram.cloud left behind"
b cloud sync
a cloud sync
is "$as1/sram" b2
is "$as1/sram.copy" a2

step "a deletion goes across"
rm "$as1/sram.copy"
a cloud sync | grep -q "1 removed" || fail "the deletion was not sent"
b cloud sync | grep -q "1 removed" || fail "the deletion did not arrive"
[ -e "$bs1/sram.copy" ] && fail "sram.copy still on B"

step "a second profile on A has its own saves at the same path, and B's first never sees them"
as2="$work/a/users/2/saves/$game"
bs3="$work/b/users/3/saves/$game"
mkdir -p "$as2" "$work/b/users/3"
echo two > "$as2/sram"
touch -d @1700000500 "$as2/sram"
run a 2 cloud sync | grep -q "1 sent" || fail "profile 2 did not send its save"
b cloud sync | grep -q "0 sent, 0 fetched, 0 removed, 0 in conflict" || fail "B's first profile saw another profile's save"
is "$bs1/sram" b2
[ -e "$bs1/sram.cloud" ] && fail "another profile's save came as a conflict"
# A's first profile did not get it either, and its own is as it was.
a cloud sync | grep -q "0 sent, 0 fetched" || fail "A's first profile saw another profile's save"
is "$as1/sram" b2
[ -e "$work/a/users/1/saves/$game/sram.cloud" ] && fail "A's first profile got a conflict"

step "a profile of B with the same key is the same person: it gets A's second profile's save, with its time"
printf 'name=Two\nkey=p2\n' > "$work/b/users/3/profile"
run b 3 cloud sync | grep -q "1 fetched" || fail "B's third profile did not get the save"
is "$bs3/sram" two
dated "$bs3/sram" 1700000500
is "$bs1/sram" b2
# And it changes the same save from there: A's second profile gets it, and their first profiles do not.
echo three > "$bs3/sram"
run b 3 cloud sync | grep -q "1 sent" || fail "B's third profile did not send"
run a 2 cloud sync | grep -q "1 fetched" || fail "A's second profile did not get the change"
is "$as2/sram" three
a cloud sync | grep -q "0 sent, 0 fetched" || fail "A's first profile got the change"
is "$as1/sram" b2

step "a save the cloud lost is sent again, not deleted"
npx wrangler r2 object delete "sol-saves/head/p1/$game/sram" --local --persist-to "$work/r2" > /dev/null 2>&1
a cloud sync | grep -q "1 sent" || fail "the lost save was not sent again"
is "$as1/sram" b2

step "a backup comes back, with every profile"
echo video.scaling=fill > "$work/a/settings"
printf 'name=One\n' > "$work/a/users/1/profile"
written=$(mtime "$as2/sram")
a backup
name=$(a backup list | tail -n 1 | cut -f 1)
[ -n "$name" ] || fail "no backup listed"
rm -rf "$work/a/users" "$work/a/settings"
a backup restore "$name"
is "$as1/sram" b2
is "$as2/sram" three
dated "$as2/sram" "$written"
is "$work/a/users/1/profile" name=One
is "$work/a/settings" video.scaling=fill
[ -e "$work/a/cloud/config" ] || fail "restore touched the cloud's config"
[ -e "$work/a/users/1/cloud" ] && fail "a backup holds the cloud's record"

step "saves.upload=manual stops a sync after a game"
echo saves.upload=manual > "$work/a/settings"
a cloud sync --after-game | grep -q "nothing sent" || fail "sent after a game anyway"

printf '\nall good\n'
