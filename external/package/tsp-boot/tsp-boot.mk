################################################################################
#
# tsp-boot
#
################################################################################

# The pieces Knulli boots the TrimUI Smart Pro with: boot0 and the U-Boot
# package from its archived distribution repository (prebuilt there), the
# stock kernel from knulli-linux, which builds the same U-Boot package from
# the same boot0, monitor, SCP firmware and device tree (compared
# 2026-11-02). TrimUI publishes no source for either.
TSP_BOOT_VERSION = ab3a6809286b3cff1648fb8c96a0200bc869beb6
TSP_BOOT_KERNEL_VERSION = 57afa662009641d181f57241bcc480119b131530
TSP_BOOT_SITE = https://raw.githubusercontent.com/knulli-cfw/distribution/$(TSP_BOOT_VERSION)/board/batocera/allwinner/a133/trimui-smart-pro/partitions
TSP_BOOT_SOURCE = boot0.img
TSP_BOOT_EXTRA_DOWNLOADS = \
	boot_package.fex \
	https://raw.githubusercontent.com/knulli-cfw/knulli-linux/$(TSP_BOOT_KERNEL_VERSION)/package/boot/uboot-a133/trimui-smart-pro/boot/boot.img-zImage
TSP_BOOT_LICENSE = PROPRIETARY (boot0, U-Boot package), GPL-2.0 (Linux 4.9.191, binary without published source)
TSP_BOOT_REDISTRIBUTE = NO
TSP_BOOT_INSTALL_TARGET = NO
TSP_BOOT_INSTALL_IMAGES = YES

define TSP_BOOT_EXTRACT_CMDS
	cp $(TSP_BOOT_DL_DIR)/boot0.img $(TSP_BOOT_DL_DIR)/boot_package.fex $(@D)/
	cp $(TSP_BOOT_DL_DIR)/boot.img-zImage $(@D)/Image
endef

define TSP_BOOT_INSTALL_IMAGES_CMDS
	$(INSTALL) -D -m 0644 $(@D)/boot0.img $(BINARIES_DIR)/tsp/boot0.img
	$(INSTALL) -D -m 0644 $(@D)/boot_package.fex $(BINARIES_DIR)/tsp/boot_package.fex
	$(INSTALL) -D -m 0644 $(@D)/Image $(BINARIES_DIR)/tsp/Image
endef

$(eval $(generic-package))
