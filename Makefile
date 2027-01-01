# Sol OS build entry point.
#
# Fetches a pinned Buildroot release and drives it with our BR2_EXTERNAL
# tree, so Buildroot itself stays untouched and upgradeable.
#
#   make                    build the release SD card image for Zero 2 W
#   make update             build the image and the web panel update tarball
#   make VARIANT=dev SOL_SSH_KEY=/path/to/key.pub   USB development image
#   make BOARD=rpi5 update  build the Pi 5 release in output/rpi5-release
#   make BOARD=rpi5 test-image   verify the Pi 5 image and both update slots
#   make menuconfig         Buildroot configuration
#   make linux-menuconfig   kernel configuration
#   make savedefconfig      write the Buildroot config back to external/configs
#   make br-<target>        any other Buildroot target, e.g. make br-linux-rebuild
#   make deploy             test a release on the running Pi over its development
#                           link (PI) and reboot
#   make deploy VARIANT=dev install a development build (TRIAL=1 to test once)
#   make sim                the UI in a window on this PC (solui/sim), with a pad
#   make cloud-test         the cloud Worker's tests, then two consoles syncing through it
#                           under wrangler dev (cloud/, docs/cloud.md)
#   make clean              remove this board's build output
#   make distclean          remove the default output and cache directories
#
# CACHE (downloads, Buildroot copy) and OUT (build output) can point at
# another disk: make CACHE=/mnt/big/sol-cache OUT=/mnt/big/sol-out

BR_VERSION := 2026.08.1
BR_SHA256  := 34fb7bea8a213ffde39cc02e61703391560f26e0850f03138c722d0b09880f2b
BR_TARBALL := buildroot-$(BR_VERSION).tar.xz
BR_URL     := https://buildroot.org/downloads/$(BR_TARBALL)

# Each board has a defconfig (external/configs/sol_<board>_defconfig) and a
# directory of its own (external/board/<board>); what they share is in
# external/board/common.
BOARDS     := zero2w rpi5 tsp
BOARD      ?= zero2w
TOP        := $(CURDIR)
CACHE      ?= $(TOP)/.cache
override CACHE := $(abspath $(CACHE))
BR_DIR     := $(CACHE)/buildroot-$(BR_VERSION)
VARIANT    ?= release
OUT        ?= $(TOP)/output/$(BOARD)$(if $(filter release,$(VARIANT)),-release)
override OUT := $(abspath $(OUT))
EXTERNAL   := $(TOP)/external
DEFCONFIG  := sol_$(BOARD)_defconfig
# A release build is the board's defconfig with this fragment applied on top.
RELEASE    := $(EXTERNAL)/configs/release.fragment
# Our own options: one added later takes its default in an existing OUT too.
# Without this an old .config left BR2_SOL_KMS unset, and solui was built
# without its display (a black screen on the Zero 2 W).
KCONFIG    := $(EXTERNAL)/Config.in $(wildcard $(EXTERNAL)/package/*/Config.in)
# The Pi on the board's development link.
PI_zero2w  := root@192.168.7.1
PI_rpi5    := root@192.168.8.1
# The TrimUI Smart Pro has no USB network link: its address on Wi-Fi.
PI_tsp     ?= root@sol.local
PI         ?= $(PI_$(BOARD))

ifneq ($(words $(BOARD) $(VARIANT)),2)
$(error specify one board and one variant)
endif
ifeq ($(filter release dev,$(VARIANT)),)
$(error VARIANT must be release or dev)
endif
ifeq ($(filter $(BOARDS),$(BOARD)),)
$(error unknown BOARD=$(BOARD), one of: $(BOARDS))
endif

# Downloads outlive Buildroot upgrades and output wipes.
export BR2_DL_DIR := $(CACHE)/dl

# Keep local account and machine names out of the kernel build string.
export KBUILD_BUILD_USER := sol
export KBUILD_BUILD_HOST := build
ifneq ($(SOL_SSH_KEY),)
override export SOL_SSH_KEY := $(abspath $(SOL_SSH_KEY))
endif

BR_MAKE = $(MAKE) -C $(BR_DIR) O=$(OUT) BR2_EXTERNAL=$(EXTERNAL)

.PHONY: all config check-output test-boot test-image deploy update sim cloud-test menuconfig linux-menuconfig savedefconfig clean distclean

all: config
ifeq ($(VARIANT),dev)
	@test -f "$(SOL_SSH_KEY)" && ssh-keygen -lf "$(SOL_SSH_KEY)" >/dev/null || { echo "Set SOL_SSH_KEY to a public key file for development builds." >&2; exit 1; }
endif
	# Local source packages need an explicit resync on incremental builds.
	$(BR_MAKE) sol-tools-rebuild sol-console-rebuild
	$(BR_MAKE)

# Never carry files from another board or a development image into a release.
$(OUT)/.sol-build:
	mkdir -p "$(OUT)"
	printf '%s\n' "$(BOARD)-$(VARIANT)" > "$@"

config: $(OUT)/.config

check-output: $(OUT)/.sol-build
	@grep -Fxq "$(BOARD)-$(VARIANT)" "$(OUT)/.sol-build" || { echo "Use a separate OUT for each board and variant." >&2; exit 1; }

test-boot:
	$(EXTERNAL)/board/common/tests/run.sh

ifeq ($(VARIANT),release)
$(OUT)/.config: $(OUT)/.sol-build Makefile $(EXTERNAL)/configs/$(DEFCONFIG) $(RELEASE) $(KCONFIG) | check-output $(BR_DIR)/Makefile
	cat $(EXTERNAL)/configs/$(DEFCONFIG) $(RELEASE) > $(OUT)/release_defconfig
	$(BR_MAKE) BR2_DEFCONFIG=$(OUT)/release_defconfig defconfig
else
$(OUT)/.config: $(OUT)/.sol-build Makefile $(EXTERNAL)/configs/$(DEFCONFIG) $(KCONFIG) | check-output $(BR_DIR)/Makefile
	$(BR_MAKE) $(DEFCONFIG)
endif

$(BR_DIR)/Makefile:
	mkdir -p $(CACHE)
	wget -nv -O $(CACHE)/$(BR_TARBALL) $(BR_URL)
	echo "$(BR_SHA256)  $(CACHE)/$(BR_TARBALL)" | sha256sum -c -
	tar -xf $(CACHE)/$(BR_TARBALL) -C $(CACHE)
	rm $(CACHE)/$(BR_TARBALL)

# Raspberry Pi releases have no SSH, so only try them once when deploying.
ifeq ($(VARIANT),release)
ifneq ($(BOARD),tsp)
RELEASE_TRIAL := 1
endif
endif
deploy: all
	$(EXTERNAL)/board/common/deploy.sh \
		$(if $(filter 1,$(TRIAL) $(RELEASE_TRIAL)),--trial) $(OUT)/images "$(PI)"

# What the web panel takes to update a console of this board, release builds too.
update: all
	$(EXTERNAL)/board/common/update-pack.sh $(OUT)/images $(BOARD) $(OUT)/images/sol-update-$(BOARD).tar
	cd $(OUT)/images && sha256sum sdcard.img sol-update-$(BOARD).tar > SHA256SUMS

test-image:
	@test "$(BOARD)-$(VARIANT)" = zero2w-release || test "$(BOARD)-$(VARIANT)" = rpi5-release || { echo "test-image requires a Raspberry Pi release" >&2; exit 1; }
	$(EXTERNAL)/board/common/tests/image.sh "$(OUT)/images" $(BOARD)

# The console's UI on this PC: same screens and drawing, keyboard or pad.
sim:
	cd solui/sim && cargo run --release

cloud-test:
	cd cloud && { [ -d node_modules ] || npm ci; } && npm test
	cloud/test/sync.sh

menuconfig linux-menuconfig savedefconfig: config
	$(BR_MAKE) $@

br-%: config
	$(BR_MAKE) $*

clean: config
	$(BR_MAKE) clean

distclean:
	for dir in output .cache; do if [ -d "$$dir" ]; then rm -r -- "$$dir"; fi; done
