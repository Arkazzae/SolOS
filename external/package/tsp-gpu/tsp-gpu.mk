################################################################################
#
# tsp-gpu
#
################################################################################

TSP_GPU_VERSION = 3213ecb88a9e9c6813a7a6aafe78da1f055aa050
TSP_GPU_SITE = $(call github,knulli-cfw,ge8300-drivers,$(TSP_GPU_VERSION))
# The repository's licence file is the GPL's; the libraries themselves are
# Imagination's, binary only.
TSP_GPU_LICENSE = PROPRIETARY
TSP_GPU_LICENSE_FILES = LICENSE
TSP_GPU_REDISTRIBUTE = NO
TSP_GPU_INSTALL_STAGING = YES
TSP_GPU_PROVIDES = libegl libgles

# EGL and OpenGL ES 2 and what they load (readelf's NEEDED, and the null
# window system libIMGegl opens); not OpenCL, Vulkan, GLES 1 or the
# 36 MB firmware writer, which nothing of these needs.
TSP_GPU_LIBS = libEGL.so libEGL.so.1 libIMGegl.so libGLESv2.so libGLESv2.so.2 \
	libsrv_um.so libglslcompiler.so libusc.so libpvrNULL_WSEGL.so
TSP_GPU_FBDEV = $(@D)/fbdev/glibc

define TSP_GPU_INSTALL_STAGING_CMDS
	mkdir -p $(STAGING_DIR)/usr/include $(STAGING_DIR)/usr/lib/pkgconfig
	cp -rf $(@D)/3rdparty/include/khronos/EGL $(@D)/3rdparty/include/khronos/GLES2 \
		$(@D)/3rdparty/include/khronos/KHR $(STAGING_DIR)/usr/include/
	$(foreach l,$(TSP_GPU_LIBS),cp -a $(TSP_GPU_FBDEV)/lib64/$(l) $(STAGING_DIR)/usr/lib/$(sep))
	$(INSTALL) -m 0644 $(TSP_GPU_PKGDIR)/egl.pc $(TSP_GPU_PKGDIR)/glesv2.pc $(STAGING_DIR)/usr/lib/pkgconfig/
endef

define TSP_GPU_INSTALL_TARGET_CMDS
	mkdir -p $(TARGET_DIR)/usr/lib $(TARGET_DIR)/lib/firmware
	$(foreach l,$(TSP_GPU_LIBS),cp -a $(TSP_GPU_FBDEV)/lib64/$(l) $(TARGET_DIR)/usr/lib/$(sep))
	$(INSTALL) -m 0644 $(TSP_GPU_FBDEV)/lib64/firmware/rgx.fw.22.102.54.38 $(TSP_GPU_FBDEV)/lib64/firmware/rgx.sh.22.102.54.38 \
		$(TARGET_DIR)/lib/firmware/
	$(INSTALL) -D -m 0755 $(TSP_GPU_FBDEV)/bin/pvrsrvctl $(TARGET_DIR)/usr/bin/pvrsrvctl
endef

$(eval $(generic-package))
