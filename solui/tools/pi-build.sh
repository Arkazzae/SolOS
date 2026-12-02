#!/bin/sh
#
# Builds solui for the Pi without Buildroot: the Rust target
# armv7-unknown-linux-gnueabihf, linked by clang and lld against the Pi's own
# libraries (libc, libm, libgcc_s, EGL, GBM, copied from the running Pi) and
# the C start files of Debian trixie's armhf cross packages, whose glibc
# (2.41) is the Pi's. The sysroot is made once, in the workspace's target/pi-sysroot.
#
#   solui/tools/pi-build.sh            prints the binary's path when done
#
# PI is the console (root@192.168.7.1, over the USB link). Needs rustup,
# clang, lld, curl, xz and ar; the network on the first run.

set -e
cd "$(dirname "$0")/.."
PI=${PI:-root@192.168.7.1}
TARGET=armv7-unknown-linux-gnueabihf
ROOT=$PWD/../target/pi-sysroot
LINK=$ROOT/link
DEBIAN=https://deb.debian.org/debian

if [ ! -x "$ROOT/cc.sh" ]; then
	rustup target add $TARGET >&2
	rm -rf "$ROOT" && mkdir -p "$ROOT/pi" "$ROOT/debs/x" "$LINK"
	glibc=$(ssh -o BatchMode=yes "$PI" /lib/libc.so.6 | sed -n 's/.*release version \([0-9.]*\)\..*/\1/p')
	[ "$glibc" = 2.41 ] || echo "pi-build: the Pi has glibc $glibc, the start files are 2.41's" >&2
	ssh -o BatchMode=yes "$PI" 'cd / && tar -cf - lib/ld-linux-armhf.so.3 lib/libc.so.6 lib/libm.so.6 \
		lib/libgcc_s.so.1 lib/libpthread.so.0 lib/libdl.so.2 lib/librt.so.1 lib/libutil.so.1 \
		usr/lib/libEGL.so.1.0.0 usr/lib/libgbm.so.1.0.0' | tar -C "$ROOT/pi" -xf -
	# The packages' current file names, from the index.
	curl -sfL $DEBIAN/dists/trixie/main/binary-all/Packages.xz | xz -dc |
		sed -n 's/^Filename: \(.*\/\(libc6-dev-armhf-cross\|libgcc-14-dev-armhf-cross\)_.*\)/\1/p' > "$ROOT/debs/list"
	while read -r deb; do
		curl -sfL -o "$ROOT/debs/$(basename "$deb")" "$DEBIAN/$deb"
		(cd "$ROOT/debs/x" && ar x "../$(basename "$deb")" && tar -xf data.tar.* && rm -f data.tar.* control.tar.* debian-binary)
	done < "$ROOT/debs/list"
	X=$ROOT/debs/x
	cp "$X"/usr/arm-linux-gnueabihf/lib/Scrt1.o "$X"/usr/arm-linux-gnueabihf/lib/crti.o \
		"$X"/usr/arm-linux-gnueabihf/lib/crtn.o "$X"/usr/arm-linux-gnueabihf/lib/libc_nonshared.a \
		"$X"/usr/lib/gcc-cross/arm-linux-gnueabihf/14/crtbeginS.o \
		"$X"/usr/lib/gcc-cross/arm-linux-gnueabihf/14/crtendS.o \
		"$X"/usr/lib/gcc-cross/arm-linux-gnueabihf/14/libgcc.a "$LINK"/
	for lib in libm.so.6 libgcc_s.so.1 libpthread.so.0 libdl.so.2 librt.so.1 libutil.so.1; do
		ln -sf "$ROOT/pi/lib/$lib" "$LINK/${lib%%.so*}.so"
	done
	ln -sf "$ROOT/pi/usr/lib/libEGL.so.1.0.0" "$LINK/libEGL.so"
	ln -sf "$ROOT/pi/usr/lib/libgbm.so.1.0.0" "$LINK/libgbm.so"
	printf 'GROUP ( %s %s AS_NEEDED ( %s ) )\n' "$ROOT/pi/lib/libc.so.6" "$LINK/libc_nonshared.a" \
		"$ROOT/pi/lib/ld-linux-armhf.so.3" > "$LINK/libc.so"
	cat > "$ROOT/cc.sh" <<-EOF
	#!/bin/sh
	# The linker for $TARGET: the Pi's libraries, Debian's start files.
	L=$LINK
	exec clang --target=$TARGET -fuse-ld=lld -nostdlib \\
	  "\$L/Scrt1.o" "\$L/crti.o" "\$L/crtbeginS.o" "\$@" \\
	  -L"\$L" "\$L/libgcc.a" "\$L/crtendS.o" "\$L/crtn.o" \\
	  -Wl,--allow-shlib-undefined -Wl,-dynamic-linker,/lib/ld-linux-armhf.so.3
	EOF
	chmod +x "$ROOT/cc.sh"
fi

CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER=$ROOT/cc.sh cargo build --release --target $TARGET >&2
echo "$PWD/../target/$TARGET/release/solui"
