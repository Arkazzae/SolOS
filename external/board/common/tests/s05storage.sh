#!/bin/bash
# S05storage, the Pis' and the TrimUI Smart Pro's: the first boot, a first boot
# that was cut short, and the starts after it. Every case runs for both. Run
# from anywhere: ./s05storage.sh (or run.sh for every test).
#
# A card is a directory of files: a partition is an image under state/card
# (with its node in root/dev once the kernel knows it), a filesystem's contents
# are a directory under state/fs. See fakes/_lib.bash.

. "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
pick_shell

variant() { # pi | tsp
	case $1 in
	pi) SCRIPT=$INITD/S05storage DATA=mmcblk0p5 GAMES=mmcblk0p6 SLOT_B=mmcblk0p3 START=525288 END_KEPT=0 ;;
	tsp) SCRIPT=$TSP_INITD/S05storage DATA=mmcblk0p7 GAMES=mmcblk0p8 SLOT_B=mmcblk0p6 START=526336 END_KEPT=34 ;;
	esac
	VARIANT=$1
	# A different script to run in its place, to see that the tests catch it.
	SCRIPT=${SOL_TEST_S05STORAGE:-$SCRIPT}
}

# --- cards

# As flashed: the system slots are all the table has; where the data and games
# partitions will be there are zeros, as on a new card. The card is an 8 GB one
# (15523840 sectors, a real one's size) unless the sector count is given.
new_card() { # VARIANT [SECTORS]
	sandbox
	variant "$1"
	mkdir -p "$ROOT/sys/class/block/mmcblk0"
	echo "${2:-15523840}" > "$ROOT/sys/class/block/mmcblk0/size"
	mkdir -p "$ROOT/sys/class/block/$SLOT_B"
	echo 1000 > "$ROOT/sys/class/block/$SLOT_B/start"
	echo 524288 > "$ROOT/sys/class/block/$SLOT_B/size"
	printf '%s\n%s\n' "$DATA" "$GAMES" > "$STATE/newparts"
	head -c 16384 /dev/zero > "$STATE/card/$DATA"
	head -c 16384 /dev/zero > "$STATE/card/$GAMES"
}

# The partitions are in the table, so the kernel has their nodes.
in_table() {
	printf '%s\n%s\n' "$DATA" "$GAMES" > "$STATE/table"
	reboot
}

poke() { printf "$3" | dd of="$STATE/card/$1" bs=1 seek="$2" conv=notrunc 2> /dev/null; }
make_ext4() { # PARTITION
	poke "$1" 1080 '\x53\xef'
	mkdir -p "$STATE/fs/$1/lost+found"
}
make_exfat() {
	poke "$1" 3 'EXFAT   '
	poke "$1" 510 '\x55\xaa'
	mkdir -p "$STATE/fs/$1"
}
make_fat32() {
	poke "$1" 82 'FAT32   '
	poke "$1" 510 '\x55\xaa'
	mkdir -p "$STATE/fs/$1"
}
put() { # PARTITION FILE
	mkdir -p "$STATE/fs/$1/$(dirname "$2")"
	echo "content of $2" > "$STATE/fs/$1/$2"
}

# A console that has been running: both filesystems, with files on them.
console_set_up() {
	in_table
	make_ext4 "$DATA"
	make_exfat "$GAMES"
	put "$DATA" dropbear/dropbear_ed25519_host_key
	put "$DATA" saves/zelda.sav
	put "$GAMES" nes/zelda.nes
}

# --- what a card holds

bb_xxd() {
	if [ -n "$BB" ] && "$BB" --list | grep -qx xxd; then
		"$BB" xxd "$@"
	else
		xxd "$@"
	fi
}
is_ext4() { [ "$(xxd -p -s 1080 -l 2 "$STATE/card/$1")" = 53ef ]; }
is_exfat() { [ "$(xxd -p -s 3 -l 8 "$STATE/card/$1")" = 4558464154202020 ]; }
mounted() { [ -e "$STATE/mounted.$1" ]; }
mark_on_card() { [ -e "$STATE/fs/$DATA/.games-pending" ]; }
mark_live() { [ -e "$ROOT/data/.games-pending" ]; }
on_card() { [ -e "$STATE/fs/$1/$2" ]; }
card_sum() { cksum < "$STATE/card/$1"; }
format_calls() { grep -cE '\] (mkfs\.ext4|mkfs\.exfat|sfdisk) ' "$STATE/calls"; }
seed_gone() { [ ! -e "$ROOT/run/sol-data-seed" ]; }
rearmed() { [ -e "$ROOT/dev/watchdog" ]; }
feeder_stopped() { [ ! -e "$STATE/feeding" ]; }
feeder_events_paired() { [ "$(nevents 'FEEDER start')" = "$(nevents 'FEEDER stop')" ]; }

complete_card() {
	is_ext4 "$DATA" && is_exfat "$GAMES" && mounted data && mounted games && ! mark_on_card && ! mark_live
}

# ONLY=word runs just the cases whose function name has it, SOL_TEST_VARIANTS="pi"
# just that board's.
each_variant() { # FUNCTION
	local v
	[[ $1 == *"${ONLY:-}"* ]] || return 0
	for v in ${SOL_TEST_VARIANTS:-pi tsp}; do
		"$1" "$v"
	done
}

# --- cases

fresh_card() {
	case_begin "$1: a fresh card: partitions made, both formatted, mark gone, mounted"
	new_card "$1"
	run_storage "$SCRIPT"
	ok "exits cleanly" test "$STATUS" = 0
	ok "a complete card" complete_card
	ok "the partitions start after the slots" grep -q "^start=$START," "$STATE/sfdisk.in"
	ok "/data is 4 GiB" grep -q "size=4GiB," "$STATE/sfdisk.in"
	ok "and nothing else is given a size" test "$(grep -c 'size=' "$STATE/sfdisk.in")" = 1
	ok "in order: table, nodes, ext4, mount, clock, exFAT, mount" in_order \
		'\] sfdisk .*--append' '\] partx -a' '\] mkfs.ext4 ' '\] mount -t ext4 ' '\] sold time restore' \
		'\] mkfs.exfat ' '\] sync' '\] mount -t exfat '
	ok "mkfs.ext4 is told to make the mark and not to ask" grep -qE "mkfs.ext4 .*-F .*-d .*run/sol-data-seed" "$STATE/calls"
	ok "mkfs.ext4 once" test "$(ncalls mkfs.ext4)" = 1
	ok "mkfs.exfat once" test "$(ncalls mkfs.exfat)" = 1
	ok "the data partition was formatted with the watchdog fed" grep -q 'RUN mkfs.ext4 feeding=yes' "$STATE/events"
	ok "the games partition too" grep -q 'RUN mkfs.exfat feeding=yes' "$STATE/events"
	ok "the feeder stopped" feeder_stopped
	ok "every feeder stopped" feeder_events_paired
	ok "left armed again" rearmed
	ok "the watchdog is never fed the ordinary way" test "$(nevents FED)" = 0
	ok "the seed directory is gone" seed_gone
	ok "synced after the mark was taken" in_order '\] mkfs.exfat ' '\] sync'
	[ "$1" = tsp ] && ok "the GPT backup moved first" in_order '\] sfdisk .*--relocate gpt-bak-std' '\] sfdisk .*--append'
	case_end
}
each_variant fresh_card

# 4 GiB and 1 GiB after the partitions, and what the TrimUI keeps for the
# GPT's backup.
smallest_card() { echo $((START + END_KEPT + 5 * 2 * 1024 * 1024)); }

card_too_small() {
	local c
	for c in 7626752 $(( $(variant "$1"; smallest_card) - 1 )); do
		case_begin "$1: a card of $c sectors is too small: refused, nothing written"
		new_card "$1" "$c"
		run_storage "$SCRIPT"
		ok "exits with an error" test "$STATUS" = 1
		ok "said why" logged "the card is too small: Sol needs 8 GB or more"
		ok "said the partitions failed" logged "creating partitions failed"
		ok "nothing written: no sfdisk, partx or mkfs" test "$(grep -cE '\] (sfdisk|partx|mkfs)' "$STATE/calls")" = 0
		ok "no partition in the table" test ! -s "$STATE/table"
		ok "nothing mounted" test ! -e "$STATE/mounted.data" -a ! -e "$STATE/mounted.games"
		ok "the feeder stopped" feeder_stopped
		ok "left armed again" rearmed
		case_end
	done
	for c in "$(variant "$1"; smallest_card)" 31116288; do
		case_begin "$1: a card of $c sectors is big enough: set up as always"
		new_card "$1" "$c"
		run_storage "$SCRIPT"
		ok "exits cleanly" test "$STATUS" = 0
		ok "a complete card" complete_card
		ok "not refused" not logged "too small"
		case_end
	done
	case_begin "$1: a card whose size cannot be read is let through"
	new_card "$1"
	rm "$ROOT/sys/class/block/mmcblk0/size"
	run_storage "$SCRIPT"
	ok "a complete card" complete_card
	case_end
}
each_variant card_too_small

normal_start() {
	case_begin "$1: a console set up already: nothing formatted, nothing checked, files as they were"
	new_card "$1"
	console_set_up
	local data_before games_before
	data_before=$(card_sum "$DATA")
	games_before=$(card_sum "$GAMES")
	run_storage "$SCRIPT"
	ok "exits cleanly" test "$STATUS" = 0
	ok "both mounted" test -e "$STATE/mounted.data" -a -e "$STATE/mounted.games"
	ok "no format" test "$(format_calls)" = 0
	ok "no check" test "$(ncalls e2fsck)" = 0
	ok "no partitions made" test "$(ncalls partx)" = 0
	ok "the clock restored" test "$(ncalls sold)" = 1
	ok "dropbear's directory made" test -d "$ROOT/data/dropbear"
	ok "the data files are there" test -e "$ROOT/data/saves/zelda.sav"
	ok "the games are there" test -e "$ROOT/games/nes/zelda.nes"
	ok "no feeder" test "$(nevents FEEDER)" = 0
	ok "the watchdog not touched" test ! -e "$ROOT/dev/watchdog"
	ok "the data partition as it was" test "$(card_sum "$DATA")" = "$data_before"
	ok "the games partition as it was" test "$(card_sum "$GAMES")" = "$games_before"
	reboot
	run_storage "$SCRIPT"
	ok "and again" complete_card
	case_end
}
each_variant normal_start

# The counted calls of a first boot on a fresh card, in order, by name.
first_boot_calls() { # VARIANT
	new_card "$1"
	run_storage "$SCRIPT"
	CALLS=$(grep -v 'watchdog -F' "$STATE/calls" | sed 's/^\[[0-9]*\] \([^ ]*\).*/\1/')
	sandbox_done
}

# The number of the first counted call with this name.
call_number() {
	local n=0 c
	for c in $CALLS; do
		n=$((n + 1))
		[ "$c" = "$1" ] && { echo $n; return; }
	done
	return 1
}

# The power goes just before the Kth counted call (or, for a format, in the
# middle of it). The start that follows must finish the first boot, and must
# not format what holds data.
sweep_one() { # VARIANT CALL before|in
	local v=$1 k=$2 mode=$3 had_ext4 had_mark failed=$FAILED what="power cut $3 call $2${WRITTEN:+ (writes kept)}"
	new_card "$v"
	"cut_$mode" "$k"
	run_storage "$SCRIPT"
	if [ "$k" -le "$(echo "$CALLS" | wc -w)" ]; then
		ok "$what: the power was cut" test "$(nevents POWER-CUT)" = 1
	fi
	reboot
	had_ext4=$(is_ext4 "$DATA" && echo yes || echo no)
	had_mark=$(mark_on_card && echo yes || echo no)
	run_storage "$SCRIPT"
	ok "$what: the next start exits cleanly" test "$STATUS" = 0
	ok "$what: and the card is complete" complete_card
	if [ "$had_ext4" = yes ]; then
		ok "$what: the data partition had a filesystem and was not formatted again" test "$(ncalls mkfs.ext4)" = 0
		if [ "$had_mark" = no ]; then
			ok "$what: no mark: the games partition was not formatted" test "$(ncalls mkfs.exfat)" = 0
		fi
	fi
	[ "$FAILED" != "$failed" ] && dump_logs
	reboot
	run_storage "$SCRIPT"
	ok "$what: the start after it formats nothing" test "$(format_calls)" = 0
	sandbox_done
}

sweep() {
	local v=$1 total k name
	case_begin "$v: the power cut at every step of the first boot, and the start after it"
	first_boot_calls "$v"
	total=$(echo "$CALLS" | wc -w)
	ok "the first boot makes a number of calls to cut at" test "$total" -ge 4
	for WRITTEN in "" 1; do
		for k in $(seq "$((total + 1))"); do
			sweep_one "$v" "$k" before
		done
		k=0
		for name in $CALLS; do
			k=$((k + 1))
			case $name in
			mkfs.*) sweep_one "$v" "$k" in ;;
			esac
		done
	done
	WRITTEN=
}
each_variant sweep

cut_after_mkfs() {
	case_begin "$1: the power goes right after mkfs.ext4: the mark is in /data already, and the next start formats the games partition"
	first_boot_calls "$1"
	new_card "$1"
	cut_before $(($(call_number mkfs.ext4) + 1))
	run_storage "$SCRIPT"
	ok "cut" test "$(nevents POWER-CUT)" = 1
	ok "the data filesystem is there" is_ext4 "$DATA"
	ok "with the mark" mark_on_card
	ok "and the games partition is not" not is_exfat "$GAMES"
	reboot
	run_storage "$SCRIPT"
	ok "the next start completes the card" complete_card
	ok "without formatting the data again" test "$(ncalls mkfs.ext4)" = 0
	ok "formatting the games partition" test "$(ncalls mkfs.exfat)" = 1
	case_end
}
each_variant cut_after_mkfs

cut_after_sfdisk() {
	case_begin "$1: the power goes after the table is written: partitions with no filesystem get one"
	first_boot_calls "$1"
	new_card "$1"
	cut_before "$(call_number partx)"
	run_storage "$SCRIPT"
	ok "cut after sfdisk, before partx" test "$(nevents POWER-CUT)" = 1
	ok "the table has them" test "$(wc -l < "$STATE/table")" = 2
	ok "no node yet" test ! -e "$ROOT/dev/$DATA"
	reboot
	ok "the kernel finds them next time" test -e "$ROOT/dev/$DATA" -a -e "$ROOT/dev/$GAMES"
	run_storage "$SCRIPT"
	ok "exits cleanly" test "$STATUS" = 0
	ok "a complete card" complete_card
	ok "no second table" test "$(ncalls sfdisk)" = 0
	ok "formatted with the watchdog fed" grep -q 'RUN mkfs.ext4 feeding=yes' "$STATE/events"
	ok "the games partition too" grep -q 'RUN mkfs.exfat feeding=yes' "$STATE/events"
	ok "the feeder stopped" feeder_stopped
	ok "left armed again" rearmed
	case_end
}
each_variant cut_after_sfdisk

mark_present() {
	case_begin "$1: the mark on /data: the games partition is formatted, the mark goes, /data is left alone"
	new_card "$1"
	console_set_up
	: > "$STATE/fs/$DATA/.games-pending"
	# What the games partition held is no filesystem a first boot made: junk.
	head -c 16384 /dev/urandom > "$STATE/card/$GAMES"
	run_storage "$SCRIPT"
	ok "exits cleanly" test "$STATUS" = 0
	ok "a complete card" complete_card
	ok "the mark was taken off the card, not only off the mounted /data" not mark_on_card
	ok "mkfs.exfat once, with the watchdog fed" grep -q 'RUN mkfs.exfat feeding=yes' "$STATE/events"
	ok "the data partition not formatted" test "$(ncalls mkfs.ext4)" = 0
	ok "the data is there" test -e "$ROOT/data/saves/zelda.sav"
	ok "the feeder stopped" feeder_stopped
	ok "left armed again" rearmed
	ok "synced after the format" in_order '\] mkfs.exfat ' '\] sync'
	case_end
}
each_variant mark_present

mark_stays_if_the_format_fails() {
	case_begin "$1: mkfs.exfat fails: the mark stays, /data is up, the next start formats again"
	new_card "$1"
	echo "0 1" > "$STATE/fail.mkfs.exfat"
	run_storage "$SCRIPT"
	ok "the data partition is up" mounted data
	ok "the mark stays on the card" mark_on_card
	ok "the games partition is not mounted" not mounted games
	ok "said so" logged "the mark stays"
	reboot
	run_storage "$SCRIPT"
	ok "the next start completes the card" complete_card
	ok "formatting the games partition only" test "$(ncalls mkfs.ext4)" = 0
	case_end
}
each_variant mark_stays_if_the_format_fails

mkfs_fails() {
	case_begin "$1: mkfs.ext4 fails on the first boot: no mounts, and the next start formats it"
	new_card "$1"
	echo "0 1" > "$STATE/fail.mkfs.ext4"
	run_storage "$SCRIPT"
	ok "exits with an error" test "$STATUS" = 1
	ok "said so" logged "creating partitions failed"
	ok "nothing mounted" test ! -e "$STATE/mounted.data" -a ! -e "$STATE/mounted.games"
	ok "the feeder stopped" feeder_stopped
	reboot
	run_storage "$SCRIPT"
	ok "the next start completes the card" complete_card
	case_end
}
each_variant mkfs_fails

games_reformatted() {
	case_begin "$1: /games formatted as FAT32 on a PC: left alone, its mount fails as it always did"
	new_card "$1"
	console_set_up
	head -c 16384 /dev/zero > "$STATE/card/$GAMES"
	make_fat32 "$GAMES"
	put "$GAMES" photos/holiday.jpg
	local before
	before=$(card_sum "$GAMES")
	run_storage "$SCRIPT"
	ok "no format" test "$(format_calls)" = 0
	ok "/data is up" mounted data
	ok "/games is not mounted" not mounted games
	ok "the partition as it was" test "$(card_sum "$GAMES")" = "$before"
	ok "the files as they were" on_card "$GAMES" photos/holiday.jpg
	ok "no mark made" not mark_on_card
	case_end
}
each_variant games_reformatted

data_does_not_mount() {
	case_begin "$1: a data partition with a superblock that does not mount: checked once, never formatted"
	new_card "$1"
	console_set_up
	touch "$STATE/mount-bad.ext4" "$STATE/fsck-fixes"
	local before
	before=$(card_sum "$DATA")
	run_storage "$SCRIPT"
	ok "exits cleanly" test "$STATUS" = 0
	ok "checked once" test "$(ncalls e2fsck)" = 1
	ok "forced and with the safe repairs only" grep -qE 'e2fsck -fp ' "$STATE/calls"
	ok "with the watchdog fed" grep -q 'RUN e2fsck feeding=yes' "$STATE/events"
	ok "mounted after it" mounted data
	ok "never formatted" test "$(format_calls)" = 0
	ok "the partition's superblock is still there" test "$(card_sum "$DATA")" = "$before"
	ok "the files are there" test -e "$ROOT/data/saves/zelda.sav"
	ok "/games mounted" mounted games
	ok "the feeder stopped" feeder_stopped
	case_end

	case_begin "$1: ... and one the check cannot mend: tried once, still never formatted, the boot goes on"
	new_card "$1"
	console_set_up
	touch "$STATE/mount-bad.ext4"
	before=$(card_sum "$DATA")
	run_storage "$SCRIPT"
	ok "exits cleanly" test "$STATUS" = 0
	ok "checked once, mounted twice" test "$(ncalls e2fsck)" = 1 -a "$(grep -c 'mount -t ext4' "$STATE/calls")" = 2
	ok "never formatted" test "$(format_calls)" = 0
	ok "the partition as it was" test "$(card_sum "$DATA")" = "$before"
	ok "/data is not mounted" not mounted data
	ok "/games is" mounted games
	ok "the script went on to the clock" test "$(ncalls sold)" = 1
	case_end
}
each_variant data_does_not_mount

data_unformatted_games_blank() {
	case_begin "$1: a data partition that has no filesystem, a blank games partition: both formatted"
	new_card "$1"
	in_table
	run_storage "$SCRIPT"
	ok "exits cleanly" test "$STATUS" = 0
	ok "a complete card" complete_card
	ok "no new table" test "$(ncalls sfdisk)" = 0
	ok "mkfs.ext4 once" test "$(ncalls mkfs.ext4)" = 1
	ok "mkfs.exfat once" test "$(ncalls mkfs.exfat)" = 1
	case_end
}
each_variant data_unformatted_games_blank

data_unformatted_games_in_use() {
	case_begin "$1: a data partition with no filesystem, a games partition that has one: only the data is formatted"
	new_card "$1"
	console_set_up
	head -c 16384 /dev/zero > "$STATE/card/$DATA"
	rm -rf "${STATE:?}/fs/$DATA"
	local before
	before=$(card_sum "$GAMES")
	run_storage "$SCRIPT"
	ok "exits cleanly" test "$STATUS" = 0
	ok "the data partition formatted" is_ext4 "$DATA"
	ok "once" test "$(ncalls mkfs.ext4)" = 1
	ok "no mark" not mark_on_card
	ok "the games partition not formatted" test "$(ncalls mkfs.exfat)" = 0
	ok "the games partition as it was" test "$(card_sum "$GAMES")" = "$before"
	ok "the games are there" test -e "$ROOT/games/nes/zelda.nes"
	case_end

	case_begin "$1: ... also when what it has is FAT32 or NTFS (a boot sector's 55aa)"
	new_card "$1"
	in_table
	make_fat32 "$GAMES"
	before=$(card_sum "$GAMES")
	run_storage "$SCRIPT"
	ok "the data partition formatted" is_ext4 "$DATA"
	ok "the games partition not formatted" test "$(ncalls mkfs.exfat)" = 0
	ok "the games partition as it was" test "$(card_sum "$GAMES")" = "$before"
	case_end

	case_begin "$1: ... and when the data partition holds another filesystem the format must not stop to ask"
	new_card "$1"
	in_table
	make_fat32 "$DATA"
	run_storage "$SCRIPT"
	ok "exits cleanly" test "$STATUS" = 0
	ok "the data partition formatted" is_ext4 "$DATA"
	case_end
}
each_variant data_unformatted_games_in_use

unreadable() {
	case_begin "$1: a data partition that cannot be read: not formatted"
	new_card "$1"
	console_set_up
	chmod 000 "$STATE/card/$DATA"
	if [ -r "$STATE/card/$DATA" ]; then
		echo "  (skipped: running as root)"
	else
		run_storage "$SCRIPT"
		ok "exits cleanly" test "$STATUS" = 0
		ok "not formatted" test "$(format_calls)" = 0
		ok "not checked" test "$(ncalls e2fsck)" = 0
		ok "/games is mounted" mounted games
	fi
	chmod 600 "$STATE/card/$DATA"
	case_end
}
each_variant unreadable

# The tools the scripts count on, as they are: what a fake stands for.
real_e2fsprogs() {
	case_begin "the real mke2fs and e2fsck, on an image file"
	if ! command -v mkfs.ext4 > /dev/null || ! command -v e2fsck > /dev/null || ! command -v debugfs > /dev/null; then
		echo "  (skipped: no e2fsprogs here)"
		sandbox
		case_end
		return
	fi
	sandbox
	local img=$T/data.img seed=$T/seed
	mkdir "$seed"
	: > "$seed/.games-pending"
	truncate -s 64M "$img"
	ok "mkfs.ext4 -F -d makes it" mkfs.ext4 -q -F -L soldata -d "$seed" "$img" < /dev/null
	ok "the magic is at byte 1080, and xxd reads it there" test "$(bb_xxd -p -s 1080 -l 2 "$img")" = 53ef
	ok "the mark is in the new filesystem" bash -c "debugfs -R 'ls -l /' '$img' 2> /dev/null | grep -q '\.games-pending'"
	ok "e2fsck -fp finds it clean" e2fsck -fp "$img"
	truncate -s 64M "$T/blank.img"
	ok "a blank image has no magic" test "$(bb_xxd -p -s 1080 -l 2 "$T/blank.img")" = 0000
	# The root inode (number 2) zeroed: a mount fails, and a check that is not
	# forced calls the filesystem clean.
	# dumpe2fs reports the inode table in filesystem blocks. Their size
	# depends on the host's mke2fs defaults even for a fixed image size.
	local isz itable block_size
	block_size=$(LC_ALL=C dumpe2fs -h "$img" 2> /dev/null | awk '/^Block size/ {print $3}')
	isz=$(LC_ALL=C dumpe2fs -h "$img" 2> /dev/null | awk '/^Inode size/ {print $3}')
	itable=$(LC_ALL=C dumpe2fs "$img" 2> /dev/null | sed -n 's/.*Inode table at \([0-9]*\)-.*/\1/p' | head -n 1)
	dd if=/dev/zero of="$img" bs=1 seek=$((itable * block_size + isz)) count="$isz" conv=notrunc 2> /dev/null
	ok "without -f, e2fsck -p does not look" e2fsck -p "$img"
	ok "with -f it does, and does not mend this by itself" test "$(e2fsck -fp "$img" > /dev/null 2>&1; echo $?)" = 4
	case_end
}
real_e2fsprogs

summary
