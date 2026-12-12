#!/bin/bash
# Every test of the boot scripts: first the scripts' syntax under the shell they
# run under on the console (BusyBox ash), then each test file. None of this runs
# on a console, so it is what stands in for it; see lib.sh.

cd "$(dirname "${BASH_SOURCE[0]}")" || exit 2
. ./lib.sh
pick_shell

status=0
echo "syntax, under ${SH[*]}"
for f in "$INITD"/* "$TSP_INITD"/*; do
	"${SH[@]}" -n "$f" || { echo "  FAIL: $f"; status=1; }
done
for t in s90slot.sh s05storage.sh; do
	[ -x "./$t" ] || continue
	echo "== $t"
	"./$t" || status=1
done
exit $status
