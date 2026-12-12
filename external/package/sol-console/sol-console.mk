# The three binaries share one workspace, lockfile and target directory.
SOL_CONSOLE_VERSION = 0.1.0
SOL_CONSOLE_SITE = $(BR2_EXTERNAL_SOL_PATH)/..
SOL_CONSOLE_SITE_METHOD = local
SOL_CONSOLE_LICENSE = MIT
SOL_CONSOLE_LICENSE_FILES = LICENSE
SOL_CONSOLE_DEPENDENCIES = dbus host-pkgconf libegl $(if $(BR2_SOL_KMS),libdrm libgbm)

# Cargo resolves every workspace member even for a package-specific build.
SOL_CONSOLE_OVERRIDE_SRCDIR_RSYNC_EXCLUSIONS = \
	--exclude=target/ --exclude=node_modules/ --exclude=singlestep/ \
	--include=/Cargo.toml --include=/Cargo.lock --include=/LICENSE \
	--include=/cheevos/ --include=/cores/ --include=/host/ --include=/shared/ \
	--include=/netplay/ --include=/sold/ --include=/solui/ \
	--include=/web/ --include=/web/core/ --include=/web/public/ --include=/web/public/platforms/ \
	'--exclude=/web/public/*' '--exclude=/web/*' \
	'--exclude=/*'

# The N64 assembly uses NEON registers on the Zero 2 W. The compiler must
# reserve them when allocating scratch registers on 32-bit ARM.
SOL_CONSOLE_FLAGS = -C target-cpu=$(call qstrip,$(BR2_GCC_TARGET_CPU)) \
	$(if $(filter arm,$(NORMALIZED_ARCH)),-C target-feature=+neon$(comma)+vfp4 \
		-Clink-arg=-Wl$(comma)--allow-multiple-definition) \
	--remap-path-prefix=$(@D)=/src --remap-path-prefix=$(BR_CARGO_HOME)=/cargo

# A local package skips Buildroot's Cargo download step. Populate the cache
# with the pinned versions before the offline build.
define SOL_CONSOLE_BUILD_CMDS
	cd $(@D) && $(TARGET_MAKE_ENV) $(PKG_COMMON_CARGO_ENV) \
		cargo fetch --locked --target $(RUSTC_TARGET_NAME)
	cd $(@D) && $(TARGET_MAKE_ENV) $(TARGET_CONFIGURE_OPTS) $(PKG_CARGO_ENV) \
		SOLUI_FONT="$(@D)/sold/web/Figtree.ttf" \
		CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 CARGO_PROFILE_RELEASE_LTO=true \
		CARGO_PROFILE_RELEASE_OPT_LEVEL=3 RUSTFLAGS="$(SOL_CONSOLE_FLAGS)" \
		cargo build --release --frozen -j $(PARALLEL_JOBS) --bins \
		-p solhost -p solui -p sold $(if $(BR2_SOL_KMS),,--no-default-features)
endef

define SOL_CONSOLE_INSTALL_TARGET_CMDS
	$(foreach bin,solhost solui sold,\
		$(INSTALL) -D -m 0755 $(@D)/target/$(RUSTC_TARGET_NAME)/release/$(bin) $(TARGET_DIR)/usr/bin/$(bin)$(sep))
	$(INSTALL) -d $(TARGET_DIR)/usr/share/sol/gamedb $(TARGET_DIR)/usr/share/solui/console-marks
	$(INSTALL) -m 0644 $(@D)/sold/gamedb/*.tsv $(TARGET_DIR)/usr/share/sol/gamedb/
	$(INSTALL) -m 0644 $(@D)/solui/marks/*.webp $(TARGET_DIR)/usr/share/solui/console-marks/
	cp -a $(@D)/solui/assets/. $(TARGET_DIR)/usr/share/solui/
	$(INSTALL) -m 0644 $(@D)/web/public/platforms/*.webp $(TARGET_DIR)/usr/share/solui/platforms/
endef

$(eval $(cargo-package))
