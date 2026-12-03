#!/bin/sh
# 由 ImmortalWrt-web-builder 生成；首次开机执行一次，返回 0 后由 base-files 自动删除。
# 本文件被 /etc/init.d/boot 用 ". ./zzz-webbuilder" 载入，不要依赖 $0，也不要在这里 set -e。

# 主机名
uci -q batch <<'IWRT_UCI'
set system.@system[0].hostname='wrt-node'
IWRT_UCI

# LAN IPv4（出厂默认 192.168.1.1）
# 掩码必须跟着地址走：uci 的 set 会把 list 打平成单值 option，CIDR 里的 /前缀 会丢，
# 而 netifd 的静态协议在既没有 option netmask、地址又没有 /前缀 时按 /32 配
# → br-lan 没有子网路由，现象是刷完 ping 不通、LuCI 打不开、LuCI 里子网掩码是空的。
# 所以先看机型自己怎么写（有没有 option netmask），再照同一种写法改，掩码原样继承。
uci -q batch <<'IWRT_UCI'
set network.lan.proto='static'
IWRT_UCI
if uci -q get network.lan.netmask > /dev/null 2>&1; then
	# 老形态（24.10 及以前）：掩码在 option netmask 里，只换地址就够
	uci -q batch <<'IWRT_UCI'
set network.lan.ipaddr='192.168.1.50'
IWRT_UCI
else
	# 新形态（25.12 / master）：地址是 CIDR list，必须带 /前缀，前缀沿用机型现值。
	# 引号只交给 shell：uci 把 argv 里第一个 = 之后的内容原样当值，
	# 写成 add_list "path"="'…'" 会把单引号本身写进值里。
	lan_cur="$(uci -q get network.lan.ipaddr)"
	lan_cur="${lan_cur%% *}"
	lan_pfx="${lan_cur##*/}"
	case "$lan_pfx" in ''|*[!0-9]*) lan_pfx=24 ;; esac
	[ "$lan_pfx" -ge 1 ] && [ "$lan_pfx" -le 32 ] || lan_pfx=24
	uci -q delete network.lan.ipaddr
	uci -q add_list "network.lan.ipaddr"'='192.168.1.50/"$lan_pfx"
fi

# WAN 改为 PPPoE（账号口令用单条 uci set，避免 here-doc 被 uci 二次解引号；
# 并清掉出厂 static wan 留下的地址/网关残留）
uci -q batch <<'IWRT_UCI'
set network.wan.proto='pppoe'
delete network.wan.ipaddr
delete network.wan.netmask
delete network.wan.gateway
IWRT_UCI
uci -q set "network.wan.username"'=ppscre@yahoo.com'
uci -q set "network.wan.password"'=p$ss'\''w0rd`x'

# 禁用 IPv6（两层：uci 语义层 + 设备层；见 内部决策记录 05）
# 1) 语义层：删 ula_prefix、wan6 置 none；再枚举所有 interface 删 ip6assign、
#    置 delegate=0（不取上游前缀也不往下发），dhcpv6 形态的接口一律停用，
#    所有 dhcp 段关 ra/dhcpv6/ndp（odhcpd 不发 RA、不分配 v6）。
#    wan6 显式点名一行是防厂商把 wan6 写成 static；机型没有 wan6 时这行
#    返回非 0，-q 吞掉消息、末尾 exit 0 兜住退出码。
uci -q batch <<'IWRT_UCI'
delete network.globals.ula_prefix
set network.wan6.proto='none'
IWRT_UCI
uci -q show network 2>/dev/null | while IFS= read -r l; do
	case "$l" in
		network.*=\'interface\')
			i=${l#network.}; i=${i%%=*}
			case "$i" in *.*) continue ;; esac
			uci -q delete "network.$i.ip6assign"
			uci -q set "network.$i.delegate"'=0'
			;;
		network.*.proto=\'dhcpv6\')
			i=${l#network.}; i=${i%%.*}
			case "$i" in *.*) continue ;; esac
			uci -q set "network.$i.proto"'=none'
			;;
	esac
done
uci -q show dhcp 2>/dev/null | while IFS= read -r l; do
	case "$l" in
		dhcp.*=\'dhcp\')
			s=${l#dhcp.}; s=${s%%=*}
			case "$s" in *.*) continue ;; esac
			uci -q set "dhcp.$s.ra"'=disabled'
			uci -q set "dhcp.$s.dhcpv6"'=disabled'
			uci -q set "dhcp.$s.ndp"'=disabled'
			;;
	esac
done
# 2) 设备层：option ipv6 '0' 是 device 段的属性（写到 interface 段没人读），
#    netifd 据此把每个网口的 disable_ipv6 写成 1，连 fe80:: 都不配；
#    桥设置会下发到成员口（bridge_apply_settings），只写 br-lan 段就够。
uci -q show network 2>/dev/null | while IFS= read -r l; do
	case "$l" in
		network.*=\'device\')
			d=${l#network.}; d=${d%%=*}
			case "$d" in *.*) continue ;; esac
			uci -q set "network.$d.ipv6"'=0'
			;;
	esac
done

# root 口令（构建机上 openssl passwd -6 算出的 crypt 哈希；固件里没有明文）
sed -i 's|^root:[^:]*|root:$6$rounds=656000$abcdefgh$X1y2Z3aB4cD5eF6gH7iJ8kL9mN0oP1qR2sT3uV4wX5yZ6aB7cD8eF9gH0iJ1kL2mN3oP4qR5sT6uV7wX8yZ9aB0cD1eF2gH3|' /etc/shadow

uci -q commit
exit 0
