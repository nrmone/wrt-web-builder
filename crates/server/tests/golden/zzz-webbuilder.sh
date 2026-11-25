#!/bin/sh
# 由 ImmortalWrt-web-builder 生成；首次开机执行一次，返回 0 后由 base-files 自动删除。
# 本文件被 /etc/init.d/boot 用 ". ./zzz-webbuilder" 载入，不要依赖 $0，也不要在这里 set -e。

# 主机名
uci -q batch <<'IWRT_UCI'
set system.@system[0].hostname='wrt-node'
IWRT_UCI

# LAN IPv4（出厂默认 192.168.1.1）
uci -q batch <<'IWRT_UCI'
set network.lan.ipaddr='192.168.1.50'
IWRT_UCI

# WAN 改为 PPPoE（账号口令用单条 uci set，避免 here-doc 被 uci 二次解引号）
uci -q batch <<'IWRT_UCI'
set network.wan.proto='pppoe'
IWRT_UCI
uci -q set "network.wan.username"'=ppscre@yahoo.com'
uci -q set "network.wan.password"'=p$ss'\''w0rd`x'

# 关闭 IPv6（保留 wan6 section，只把协议置 none）
uci -q batch <<'IWRT_UCI'
set dhcp.lan.ra='disabled'
set dhcp.lan.dhcpv6='disabled'
set dhcp.lan.ndp='disabled'
set network.wan6.proto='none'
IWRT_UCI

# WiFi：机型无线 section 名不固定（default_radio0 / @wifi-iface[0] / wl0 …），
# 所以运行时枚举；机型没有无线接口时这个循环是空操作，不报错。
# 已知限制：2.4G 与 5G 用同一个 SSID/密码；只支持 WPA2-PSK（psk2）。
uci show wireless 2>/dev/null | while IFS= read -r l; do
	case "$l" in
		wireless.*=\'wifi-iface\')
			s=${l#wireless.}; s=${s%%=*}
			case "$s" in *.*) continue ;; esac
			uci -q set "wireless.$s.ssid"'=My AP'\''s wifi'
			uci -q set "wireless.$s.key"'=s3cr3t$k1'
			uci -q set "wireless.$s.encryption"'=psk2'
			;;
	esac
done

# root 口令（构建机上 openssl passwd -6 算出的 crypt 哈希；固件里没有明文）
sed -i 's|^root:[^:]*|root:$6$rounds=656000$abcdefgh$X1y2Z3aB4cD5eF6gH7iJ8kL9mN0oP1qR2sT3uV4wX5yZ6aB7cD8eF9gH0iJ1kL2mN3oP4qR5sT6uV7wX8yZ9aB0cD1eF2gH3|' /etc/shadow

uci -q commit
exit 0
