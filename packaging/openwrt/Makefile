#
# Agent2API server 的 OpenWrt 包（预编译二进制，不在 OpenWrt 内编 Rust）。
#
# 用法（在 OpenWrt SDK 根目录）：
#   cp -r <repo>/packaging/openwrt package/agent2api
#   make package/agent2api/compile V=s
#
# 产物随 SDK 的包管理器而定：opkg 世代是 .ipk，apk 世代（新 SNAPSHOT）是 .apk，
# 这个 Makefile 不需要改。二进制与 ui 由 scripts/build-openwrt.sh 铺到 prebuilt/。
#
# PKG_VERSION 必须与 desktop-tauri/src-tauri/server/Cargo.toml 的 version 一致；
# 发版时六处版本号之外，这里也要同步（见 .agents/skills/release-flow）。
#
include $(TOPDIR)/rules.mk

PKG_NAME:=agent2api
PKG_VERSION:=3.4.2
PKG_RELEASE:=1

PKG_LICENSE:=NOASSERTION
PKG_MAINTAINER:=Agent2API

include $(INCLUDE_DIR)/package.mk

define Package/agent2api
  SECTION:=net
  CATEGORY:=Network
  TITLE:=Agent2API multi-provider gateway
  URL:=https://github.com/aimod-cc/Agent2API
  # 面板是进程自托管的纯 HTTP；mihomo 拉 http proxy-provider 时需要系统 CA。
  # Rust 侧出站走 webpki-roots，不依赖 ca-bundle。
  DEPENDS:=+ca-bundle
endef

define Package/agent2api/description
  Agent2API 多提供商本地网关（headless server 版）。
  面板由进程自身在 3065 端口托管，不需要额外 Web 服务器。
endef

define Build/Prepare
	mkdir -p $(PKG_BUILD_DIR)
endef

define Build/Compile
endef

define Package/agent2api/install
	$(INSTALL_DIR) $(1)/usr/sbin
	$(INSTALL_DIR) $(1)/usr/share/agent2api
	$(INSTALL_DIR) $(1)/etc/init.d
	$(INSTALL_DIR) $(1)/etc/config
	$(INSTALL_BIN) $(CURDIR)/prebuilt/agent2api-server $(1)/usr/sbin/
	$(CP) $(CURDIR)/prebuilt/ui $(1)/usr/share/agent2api/
	$(INSTALL_BIN) $(CURDIR)/files/agent2api.init $(1)/etc/init.d/agent2api
	$(INSTALL_CONF) $(CURDIR)/files/agent2api.config $(1)/etc/config/agent2api
endef

define Package/agent2api/conffiles
/etc/config/agent2api
endef

$(eval $(call BuildPackage,agent2api))
