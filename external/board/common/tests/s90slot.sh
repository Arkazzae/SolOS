#!/bin/bash
# S90slot: when a system slot on trial is committed and when the watchdog is
# fed. Run from anywhere: ./s90slot.sh (or run.sh for every test).

. "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
pick_shell

# A console in the middle of S90: slot $1 runs, the card says config.txt names
# $2 and tryboot.txt names $3 (a trial of an update when they differ). The
# kernel's command line may carry $4. solui is up all along unless a case says
# otherwise, and draws at 3 s.
console() { # RUNNING CONFIG-SLOT TRYBOOT-SLOT [EXTRA-CMDLINE]
	local root=/dev/mmcblk0p2
	[ "$1" = b ] && root=/dev/mmcblk0p3
	echo "console=ttyS0 root=$root rootfstype=squashfs rootwait panic=3 video=HDMI-A-1:D ${4:-}" \
		> "$ROOT/proc/cmdline"
	printf '# config\narm_64bit=0\ninclude oc.txt\nos_prefix=%s/\noverlay_prefix=%s/overlays/\n' \
		"$2" "$2" > "$STATE/bootfs/config.txt"
	printf '# config\narm_64bit=0\ninclude oc.txt\nos_prefix=%s/\noverlay_prefix=%s/overlays/\n' \
		"$3" "$3" > "$STATE/bootfs/tryboot.txt"
	echo 1500 > "$STATE/clock"
	echo 3000 > "$STATE/draw-at"
	echo "0 111" > "$STATE/solui"
	BEFORE=$(cd "$STATE/bootfs" && cat config.txt tryboot.txt | cksum)
}

# What the firmware tells in the device tree: 1 after a start with the tryboot
# flag, 0 after a plain one.
cell() { printf "$1" > "$ROOT/proc/device-tree/chosen/bootloader/tryboot"; }

boot_unchanged() { [ "$(cd "$STATE/bootfs" && cat config.txt tryboot.txt | cksum)" = "$BEFORE" ] &&
	[ ! -e "$STATE/bootfs/config.new" ]; }
config_is_tryboot() { cmp -s "$STATE/bootfs/config.txt" "$STATE/bootfs/tryboot.txt"; }
fed() { [ "$(nevents FED)" -ge 1 ]; }
# Every feeding came after the commit: the card held the committed config.txt.
fed_after_commit() {
	local want
	want=$(cksum < "$STATE/bootfs/tryboot.txt" | cut -d' ' -f1)
	grep -q FED "$STATE/events" && ! grep FED "$STATE/events" | grep -vq "config.txt $want\$"
}
no_violation() { ! grep -q VIOLATION "$STATE/events"; }

case_begin "a plain start of the committed slot: fed at once, nothing written"
sandbox
console a a a
cell '\0\0\0\0'
run_s90slot
ok "exits cleanly" test "$STATUS" = 0
ok "fed" fed
ok "fed once" test "$(nevents FED)" = 1
ok "the card is as it was" boot_unchanged
ok "no waiting for the frontend" test "$(ncalls dmesg)" = 0
ok "no sync" test "$(ncalls sync)" = 0
ok "the boot partition is mounted once and unmounted" test "$(ncalls mount)" = 1 -a "$(ncalls umount)" = 1
case_end

case_begin "a trial whose frontend draws and stays: committed, then fed"
sandbox
console b a b
cell '\0\0\0\1'
run_s90slot
ok "exits cleanly" test "$STATUS" = 0
ok "config.txt is now tryboot.txt" config_is_tryboot
ok "no config.new left" test ! -e "$STATE/bootfs/config.new"
ok "fed once" test "$(nevents FED)" = 1
ok "fed only after the commit" fed_after_commit
ok "nothing reset it" test "$(nevents RESET)" = 0
ok "the boot partition was never mounted while waiting" no_violation
ok "mounted twice: to look, then to commit" test "$(ncalls mount)" = 2 -a "$(ncalls umount)" = 2
ok "waited for the first frame" test "$(ncalls dmesg)" -ge 8
ok "logged the commit" logged "committed slot b"
ok "looked at solui twice, two seconds apart" test "$(ncalls pidof)" = 2
# The second look is the last pidof; its clock minus the first look's.
first=$(grep ' pidof ' "$STATE/calls" | head -n 1 | sed 's/^\[\([0-9]*\)\].*/\1/')
second=$(grep ' pidof ' "$STATE/calls" | tail -n 1 | sed 's/^\[\([0-9]*\)\].*/\1/')
ok "two seconds between the looks" test "$((second - first))" -ge 2000
ok "after the frame was there" test "$first" -ge 3000
case_end

case_begin "a trial whose frontend never draws: never committed, never fed"
sandbox
console b a b
cell '\0\0\0\1'
echo never > "$STATE/draw-at"
run_s90slot
ok "the watchdog reset it" test "$(nevents RESET)" = 1
ok "the card is as it was" boot_unchanged
ok "never fed" not fed
ok "the boot partition was mounted once only" test "$(ncalls mount)" = 1
ok "the boot partition was never mounted while waiting" no_violation
case_end

case_begin "a trial whose frontend draws and dies within two seconds: not committed"
sandbox
console b a b
cell '\0\0\0\1'
printf '0 111\n3500 -\n' > "$STATE/solui"
run_s90slot
ok "the script gave up (no reset needed to end it)" test "$(nevents RESET)" = 0
ok "the card is as it was" boot_unchanged
ok "never fed" not fed
ok "the boot partition was mounted once only" test "$(ncalls mount)" = 1
ok "said so" logged "did not stay up"
ok "said it is not committed" logged "slot b is not committed"
case_end

case_begin "a trial whose frontend draws, crashes and is started again: not committed"
sandbox
console b a b
cell '\0\0\0\1'
printf '0 111\n3500 -\n4200 222\n' > "$STATE/solui"
run_s90slot
ok "the card is as it was" boot_unchanged
ok "never fed" not fed
case_end

case_begin "a trial of a frontend that is not running at the first frame: not committed"
sandbox
console b a b
cell '\0\0\0\1'
printf '0 -\n' > "$STATE/solui"
run_s90slot
ok "the card is as it was" boot_unchanged
ok "never fed" not fed
case_end

case_begin "sol.nocommit: no commit, no waiting, not fed"
sandbox
console b a b sol.nocommit
cell '\0\0\0\1'
run_s90slot
ok "the card is as it was" boot_unchanged
ok "never fed" not fed
ok "did not wait for the frontend" test "$(ncalls dmesg)" = 0
ok "said it is a trial" logged "not committing"
case_end

case_begin "an overclock's trial: the running slot is in config.txt already, fed at once"
sandbox
console a a a
cell '\0\0\0\1'
printf '# config\narm_64bit=0\ninclude oc.txt\nos_prefix=a/\noverlay_prefix=a/overlays/\n\n[all]\narm_freq=1300\nover_voltage=5\n' \
	> "$STATE/bootfs/tryboot.txt"
BEFORE=$(cd "$STATE/bootfs" && cat config.txt tryboot.txt | cksum)
run_s90slot
ok "fed" fed
ok "the card is as it was" boot_unchanged
ok "no waiting for the frontend" test "$(ncalls dmesg)" = 0
case_end

case_begin "a root the script does not know: fed at once, the card not touched"
sandbox
console a a a
echo "console=ttyS0 root=/dev/mmcblk0p9 rootwait" > "$ROOT/proc/cmdline"
run_s90slot
ok "fed" fed
ok "the boot partition was not mounted" test "$(ncalls mount)" = 0
case_end

case_begin "neither file names the running slot: not committed, no waiting"
sandbox
console b a a
cell '\0\0\0\1'
run_s90slot
ok "never fed" not fed
ok "the card is as it was" boot_unchanged
ok "did not wait for the frontend" test "$(ncalls dmesg)" = 0
case_end

case_begin "sol-oc has the boot partition for a moment when it is to be mounted again: tried again, committed"
sandbox
console b a b
cell '\0\0\0\1'
echo "1 3" > "$STATE/fail.mount.vfat"
run_s90slot
ok "committed" config_is_tryboot
ok "fed after the commit" fed_after_commit
ok "mounted five times: look, three failures, commit" test "$(ncalls mount)" = 5
case_end

case_begin "the boot partition does not mount again for good: stays on trial, not fed"
sandbox
console b a b
cell '\0\0\0\1'
echo "1 always" > "$STATE/fail.mount.vfat"
run_s90slot
ok "the card is as it was" boot_unchanged
ok "never fed" not fed
ok "gave up after 25 tries, not before" test "$(ncalls mount)" = 26
ok "did not outlast the watchdog by itself" test "$(nevents RESET)" = 0
case_end

case_begin "the boot partition does not mount after a plain start: the committed slot, fed"
sandbox
console a a a
cell '\0\0\0\0'
echo "0 always" > "$STATE/fail.mount.vfat"
run_s90slot
ok "fed" fed
ok "fed once" test "$(nevents FED)" = 1
ok "tried once" test "$(ncalls mount)" = 1
ok "said why" logged "this start read config.txt"
ok "no waiting for the frontend" test "$(ncalls dmesg)" = 0
case_end

case_begin "the boot partition does not mount after a start on trial: not fed"
sandbox
console b a b
cell '\0\0\0\1'
echo "0 always" > "$STATE/fail.mount.vfat"
run_s90slot
ok "never fed" not fed
ok "tried once" test "$(ncalls mount)" = 1
ok "no waiting for the frontend" test "$(ncalls dmesg)" = 0
case_end

case_begin "the boot partition does not mount and the firmware does not say: not fed"
sandbox
console a a a
rm -f "$ROOT/proc/device-tree/chosen/bootloader/tryboot"
echo "0 always" > "$STATE/fail.mount.vfat"
run_s90slot
ok "never fed" not fed
case_end

case_begin "the boot partition does not mount and the cell holds something else: not fed"
sandbox
console a a a
cell '\0\0\0\2'
echo "0 always" > "$STATE/fail.mount.vfat"
run_s90slot
ok "never fed" not fed
case_end

case_begin "a cell that reads 0 does not stop a commit on a partition that mounts"
sandbox
console b a b
cell '\0\0\0\0'
run_s90slot
ok "committed" config_is_tryboot
ok "fed after the commit" fed_after_commit
case_end

summary
