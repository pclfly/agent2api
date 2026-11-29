# Standalone package for the OpenWrt SDK. No download, source checkout or cross-build.
include $(TOPDIR)/rules.mk

PKG_NAME:=agent2api
PKG_VERSION:=3.6.1
PKG_RELEASE:=1
PKG_LICENSE:=AGPL-3.0-only
PKG_MAINTAINER:=Agent2API
# This package carries a target ELF; never publish it as an architecture-independent package.
PKGARCH:=$(ARCH)
# Replaced by stage_sdk.py with the explicitly trusted offline input digest.
AGENT2API_SERVER_SHA256:=__AGENT2API_SERVER_SHA256__
# Do not override PKGARCH: this ELF must retain the SDK's target package architecture.

include $(INCLUDE_DIR)/package.mk

define Package/agent2api
  SECTION:=net
  CATEGORY:=Network
  TITLE:=Agent2API headless gateway
  DEPENDS:=+ca-bundle
  # Static IDs keep ownership checks deterministic; both are non-root.
  USERID:=agent2api=65532:agent2api=65532
endef

define Package/agent2api/description
  Agent2API headless server, matching web panel, UCI configuration and procd service.
  All build inputs are local and are checked again at package assembly time.
endef

define Build/Prepare
	mkdir -p "$(PKG_BUILD_DIR)"
endef

define Build/Configure
endef

define Build/Compile
endef

define Package/agent2api/install
	python3 -I -B "$(CURDIR)/stage_sdk.py" install --dest "$(1)" --sdk-root "$(TOPDIR)" --version "$(PKG_VERSION)"
endef

define Package/agent2api/conffiles
/etc/config/agent2api
endef

$(eval $(call BuildPackage,agent2api))
