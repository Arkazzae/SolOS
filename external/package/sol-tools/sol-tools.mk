################################################################################
#
# sol-tools
#
################################################################################

SOL_TOOLS_VERSION = 1
SOL_TOOLS_SITE = $(BR2_EXTERNAL_SOL_PATH)/package/sol-tools/src
SOL_TOOLS_SITE_METHOD = local

# sol-input drives the frontend without a pad, for development.
SOL_TOOLS_PROGRAMS = sol-reboot $(if $(BR2_SOL_DEV),sol-input)

define SOL_TOOLS_BUILD_CMDS
	$(foreach p,$(SOL_TOOLS_PROGRAMS),\
		$(TARGET_CC) $(TARGET_CFLAGS) $(TARGET_LDFLAGS) -o $(@D)/$(p) $(@D)/$(p).c$(sep))
endef

define SOL_TOOLS_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/sol-reboot $(TARGET_DIR)/usr/sbin/sol-reboot
	$(if $(BR2_SOL_DEV),$(INSTALL) -D -m 0755 $(@D)/sol-input $(TARGET_DIR)/usr/bin/sol-input)
endef

$(eval $(generic-package))
