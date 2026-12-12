################################################################################
#
# tsp-firmware
#
################################################################################

TSP_FIRMWARE_VERSION = 57afa662009641d181f57241bcc480119b131530
TSP_FIRMWARE_BASE = https://raw.githubusercontent.com/knulli-cfw/knulli-linux/$(TSP_FIRMWARE_VERSION)/board/allwinner/a133/fsoverlay
TSP_FIRMWARE_SITE = $(TSP_FIRMWARE_BASE)/usr/bin
TSP_FIRMWARE_SOURCE = trimui_inputd
TSP_FIRMWARE_MODULES = pvrsrvkm.ko dc_sunxi.ko xradio_mac_tsp.ko xradio_core_tsp.ko xradio_wlan_tsp.ko
TSP_FIRMWARE_FILES = boot_xr829.bin etf_xr829.bin fw_xr829.bin fw_xr829_bt.bin sdd_xr829.bin
TSP_FIRMWARE_EXTRA_DOWNLOADS = \
	rtk_hciattach \
	$(addprefix $(TSP_FIRMWARE_BASE)/lib/modules/4.9.191/,$(TSP_FIRMWARE_MODULES)) \
	$(addprefix $(TSP_FIRMWARE_BASE)/lib/firmware/,$(TSP_FIRMWARE_FILES)) \
	$(TSP_FIRMWARE_BASE)/mnt/UDISK/joypad.config $(TSP_FIRMWARE_BASE)/mnt/UDISK/joypad_right.config
TSP_FIRMWARE_LICENSE = PROPRIETARY (trimui_inputd, firmware), Dual MIT/GPL (PowerVR modules, binary), GPL-2.0 (xradio, rtk_hciattach, binaries)
TSP_FIRMWARE_REDISTRIBUTE = NO

define TSP_FIRMWARE_EXTRACT_CMDS
	cp $(addprefix $(TSP_FIRMWARE_DL_DIR)/,trimui_inputd rtk_hciattach joypad.config joypad_right.config \
		$(TSP_FIRMWARE_MODULES) $(TSP_FIRMWARE_FILES)) $(@D)/
endef

# The modules where the stock kernel looks for them, loaded by S10tsp by
# their paths (no depmod: nothing loads modules by itself here); the stick
# calibration as defaults, copied to /data on the first start.
define TSP_FIRMWARE_INSTALL_TARGET_CMDS
	$(foreach m,$(TSP_FIRMWARE_MODULES),$(INSTALL) -D -m 0644 $(@D)/$(m) $(TARGET_DIR)/lib/modules/4.9.191/extra/$(m)$(sep))
	$(foreach f,$(TSP_FIRMWARE_FILES),$(INSTALL) -D -m 0644 $(@D)/$(f) $(TARGET_DIR)/lib/firmware/$(f)$(sep))
	$(INSTALL) -D -m 0755 $(@D)/trimui_inputd $(TARGET_DIR)/usr/bin/trimui_inputd
	$(INSTALL) -D -m 0755 $(@D)/rtk_hciattach $(TARGET_DIR)/usr/bin/rtk_hciattach
	$(INSTALL) -D -m 0644 $(@D)/joypad.config $(TARGET_DIR)/usr/share/tsp/joypad.config
	$(INSTALL) -D -m 0644 $(@D)/joypad_right.config $(TARGET_DIR)/usr/share/tsp/joypad_right.config
endef

$(eval $(generic-package))
