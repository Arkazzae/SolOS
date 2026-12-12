include $(sort $(wildcard $(BR2_EXTERNAL_SOL_PATH)/package/*/*.mk))

# The Raspberry Pi firmware applies device tree overlays at boot. Build them
# from our own kernel instead of taking the firmware repo's prebuilt ones, so
# they always match the kernel's device tree. The board picks them
# (BR2_SOL_RPI_OVERLAYS); post-image.sh puts them in each system slot.
SOL_RPI_OVERLAYS = $(call qstrip,$(BR2_SOL_RPI_OVERLAYS))

ifeq ($(BR2_LINUX_KERNEL),y)
ifneq ($(SOL_RPI_OVERLAYS),)
define SOL_LINUX_BUILD_RPI_OVERLAYS
	$(LINUX_MAKE_ENV) $(BR2_MAKE) $(LINUX_MAKE_FLAGS) -C $(@D) dtbs
endef
LINUX_POST_BUILD_HOOKS += SOL_LINUX_BUILD_RPI_OVERLAYS

define SOL_LINUX_INSTALL_RPI_OVERLAYS
	$(foreach o,$(SOL_RPI_OVERLAYS), \
		$(INSTALL) -D -m 0644 $(LINUX_ARCH_PATH)/boot/dts/overlays/$(o).dtbo $(BINARIES_DIR)/overlays/$(o).dtbo
	)
	$(INSTALL) -D -m 0644 $(LINUX_ARCH_PATH)/boot/dts/overlays/overlay_map.dtb $(BINARIES_DIR)/overlays/overlay_map.dtb
endef
LINUX_POST_INSTALL_IMAGES_HOOKS += SOL_LINUX_INSTALL_RPI_OVERLAYS
endif
endif
