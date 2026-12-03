#!/usr/bin/env bash
# 离线回归：用**固件自带的真 uci**（25.12 x86-64，musl）把生成脚本里的 LAN 段与 PPPoE 段，
# 在几种"出厂 /etc/config/network"上真跑一遍，看落盘以后变成什么。
#
# 为什么单靠 cargo 测试不够：overlay 单测和 overlay_dash（dash 下真跑 + 假 uci 记 argv）
# 证明的是"脚本长什么样、shell 展开后 uci 收到哪些参数"，证不了"uci 落盘以后文件变成什么"。
# 真机那次故障（x86/64 刷完 ping 不通、LuCI 打不开）就在这一层：
#   25.12 出厂 lan 是 `list ipaddr '192.168.1.1/24'`（没有 option netmask），
#   `uci set network.lan.ipaddr='…'` 会把整个 list 打平成单值 option，/24 一起没了，
#   netifd 的静态协议找不到掩码就按 /32 配 → br-lan 没有子网直连路由。
# 所以这里直接拿目标机自己的 uci 改真的配置文件。
#
# 用法：
#   scripts/check-lan-netmask-offline.sh
#   IWRT_ROOTFS_TAR=/path/immortalwrt-<ver>-<target>-<subtarget>-rootfs.tar.gz \
#       scripts/check-lan-netmask-offline.sh
#
# rootfs tar 是 ImageBuilder 探测产物（tools/ 下那套探测流程会产出 <ver> 的
# `…-rootfs.tar.gz`）；这里只解 760 KB 出来，不联网、不动构建机、不进 CI。
set -uo pipefail

fail=0
ok()   { printf '  \033[32m✓\033[0m %s\n' "$*"; }
bad()  { printf '  \033[31m✗\033[0m %s\n' "$*"; fail=$((fail + 1)); }
note() { printf '\n\033[1m%s\033[0m\n' "$*"; }

REPO=$(cd "$(dirname "$0")/.." && pwd)
ROOTFS_TAR=${IWRT_ROOTFS_TAR:-/workspace/iwrt-ib-probe/probe-out/immortalwrt-25.12.2-x86-64-generic-rootfs.tar.gz}
SH=${SH:-sh}   # 设备上 uci-defaults 由 ash 载入，本机用 dash（POSIX 严格度一致），不要用 bash

if [ ! -f "$ROOTFS_TAR" ]; then
  echo "找不到 rootfs tar：$ROOTFS_TAR"
  echo "用 IWRT_ROOTFS_TAR=<immortalwrt-*-rootfs.tar.gz> 指过去（ImageBuilder 探测的产物）。"
  exit 1
fi

# 0. golden 必须是 render() 当前的产物：否则这里测的是旧脚本，白测
note "0. golden 是否与 overlay::render 一致"
if (cd "$REPO" && cargo test -q -p wrt-web-builder --lib golden_file_matches_generated_script >/dev/null 2>&1); then
  ok "golden 是最新的"
else
  bad "golden 与代码不一致 —— 先跑 BLESS=1 cargo test -p wrt-web-builder 再来"
  exit 1
fi
GOLDEN="$REPO/crates/server/tests/golden/zzz-webbuilder.sh"
# 要跑的脚本：默认是仓库里的 golden；IWRT_SCRIPT=<从固件里 unsquashfs4 -cat 出来的那份> 就改成验
# “固件里那份”（端到端时用得上：能证明烘进镜像的脚本与测的是同一份）
SCRIPT=${IWRT_SCRIPT:-$GOLDEN}
[ -f "$SCRIPT" ] || { echo "要测的脚本不存在：$SCRIPT"; exit 1; }

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
tar -xzf "$ROOTFS_TAR" -C "$WORK" --wildcards \
  './sbin/uci' './lib/ld-musl*' './lib/libc.so' './lib/libgcc_s.so.1' \
  './lib/libuci.so*' './lib/libubox.so*' || { echo "解包失败：$ROOTFS_TAR"; exit 1; }
LOADER="$WORK/lib/ld-musl-x86_64.so.1"   # musl 的 loader 就是 libc.so 的软链
UCI="$WORK/sbin/uci"
export LD_LIBRARY_PATH="$WORK/lib"
if [ ! -f "$UCI" ] || [ ! -e "$LOADER" ]; then
  echo "这个 tar 里没有 ./sbin/uci 或 ./lib/ld-musl*：$ROOTFS_TAR"
  exit 1
fi
ok "用了固件自带的 uci：$ROOTFS_TAR"

# 从 golden 里抠出要跑的两段。跟着生成器抠，不在这里手抄一遍：
# 手抄的话改了 overlay.rs 也测不出来。
awk '/^# LAN IPv4/{f=1} f{print} f && $0=="fi"{exit}' "$SCRIPT" > "$WORK/lan.sh"
# PPPoE 段取到本段结束（空行）：batch 之外那两条 uci set（账号/口令）也要一起跑
awk '/^# WAN 改为 PPPoE/{f=1} f && $0==""{exit} f{print}' "$SCRIPT" > "$WORK/wan.sh"
# 断言里要用的 LAN IP：从被测脚本里读，别在这里手抄（改了 spec 又忘了改这里就是假绿）
LAN_IP=$(sed -n "s/.*network\.lan\.ipaddr='\([0-9.]*\)'.*/\1/p" "$SCRIPT" | head -1)
[ -n "$LAN_IP" ] || { echo "从 $SCRIPT 里读不到 LAN IP"; exit 1; }
ok "被测脚本：$SCRIPT"
ok "从里面抠出 LAN 段（$(wc -l <"$WORK/lan.sh") 行）与 PPPoE 段（$(wc -l <"$WORK/wan.sh") 行），LAN IP=$LAN_IP"

# 跑一段脚本：stdin 是出厂 /etc/config/network，产物在 $WORK/result
# 每个用例都换全新的 conf 与 journal 目录（uci 的改动先落 journal，commit 才写回文件；
# 复用上一个用例的 journal 会把上一次的 delta 串进来，看到平白多出来的 option）
run_block() {
  local block="$1" conf="$WORK/conf" journal="$WORK/journal"
  rm -rf "$conf" "$journal"; mkdir -p "$conf" "$journal"
  cat > "$conf/network"
  cat > "$WORK/driver.sh" <<'DRV'
uci() { "$LOADER" "$UCI" -c "$CONF" -t "$JOURNAL" "$@"; }
. "$BLOCK"
uci -q commit
DRV
  LOADER="$LOADER" UCI="$UCI" CONF="$conf" JOURNAL="$journal" BLOCK="$block" \
    "$SH" "$WORK/driver.sh" > "$WORK/rc.out" 2> "$WORK/rc.err"
  local rc=$?
  # 只看目标 section，输出便于对比
  sed -n "/config interface '$SECTION'/,\$p" "$conf/network" > "$WORK/result"
  cat "$WORK/result" | sed 's/^/    /'
  if [ $rc -ne 0 ]; then
    bad "脚本返回 $rc（uci-defaults 返回非 0 就不会自删，每次开机重跑）：$(cat "$WORK/rc.err")"
  fi
}

has() {
  if grep -qF -- "$1" "$WORK/result"; then ok "有 $1"; else bad "缺 $1"; fi
}
hasnt() {
  if grep -qF -- "$1" "$WORK/result"; then bad "不该有 $1"; else ok "无 $1"; fi
}

# ---- 1. LAN：四种出厂形态，改完都必须还带着掩码 ----
note "1. LAN 段：出厂形态不同，改完地址以后掩码都要在（LAN IP 从 golden 读：$LAN_IP）"

SECTION=lan
run_block "$WORK/lan.sh" <<'NET'
config interface 'lan'
	option device 'br-lan'
	option proto 'static'
	list ipaddr '192.168.1.1/24'
	option ip6assign '60'
NET
echo "  ^ 25.12 CIDR list /24"
has "option proto 'static'"
has "list ipaddr '$LAN_IP/24'"
hasnt "option ipaddr '$LAN_IP'"

run_block "$WORK/lan.sh" <<'NET'
config interface 'lan'
	option device 'br-lan'
	option proto 'static'
	list ipaddr '192.168.100.1/22'
NET
echo "  ^ 25.12 CIDR list /22（掩码不是 /24 的机型）"
has "list ipaddr '$LAN_IP/22'"

run_block "$WORK/lan.sh" <<'NET'
config interface 'lan'
	option device 'br-lan'
	option proto 'dhcp'
NET
echo "  ^ 出厂 lan 是 dhcp（没 ipaddr 也没 netmask）"
has "option proto 'static'"
has "list ipaddr '$LAN_IP/24'"

run_block "$WORK/lan.sh" <<'NET'
config interface 'lan'
	option device 'br-lan'
	option proto 'static'
	option ipaddr '192.168.1.1'
	option netmask '255.255.0.0'
NET
echo "  ^ 24.10 及以前的老形态（掩码在 option netmask，这里出厂是 /16）"
has "option ipaddr '$LAN_IP'"
has "option netmask '255.255.0.0'"
hasnt "list ipaddr"

# ---- 2. PPPoE：出厂 static wan 的残留要被清掉 ----
# 没填 PPPoE 的脚本（或从固件里抠出来的那一份）本来就没这一段，跳过而不是报失败
if [ -s "$WORK/wan.sh" ]; then
note "2. PPPoE 段：出厂 wan 是 static 的机型，切 pppoe 以后不该再挂着出厂地址"

SECTION=wan
run_block "$WORK/wan.sh" <<'NET'
config interface 'wan'
	option device 'eth1'
	option proto 'static'
	list ipaddr '192.168.2.1/24'
	option netmask '255.255.255.0'
	option gateway '192.168.2.254'
NET
echo "  ^ 出厂 wan = static"
has "option proto 'pppoe'"
hasnt "ipaddr"
hasnt "netmask"
hasnt "gateway"
has "option username 'ppscre@yahoo.com'"

run_block "$WORK/wan.sh" <<'NET'
config interface 'wan'
	option device 'eth1'
	option proto 'dhcp'
NET
echo "  ^ 出厂 wan = dhcp（那三项根本不存在）"
has "option proto 'pppoe'"
has "option username 'ppscre@yahoo.com'"
else
  note "2. 这份脚本里没有 PPPoE 段（没填账号口令），跳过 PPPoE 用例"
fi

# ---- 3. 反向对照：旧写法必须被这个脚本抓到 ----
note "3. 反向对照：改之前那行写法（只 set ipaddr）在这个 harness 里必须显示为丢掩码"
printf "uci -q batch <<'IWRT_UCI'\nset network.lan.ipaddr='$LAN_IP'\nIWRT_UCI\n" > "$WORK/old.sh"
SECTION=lan
run_block "$WORK/old.sh" <<'NET'
config interface 'lan'
	option device 'br-lan'
	option proto 'static'
	list ipaddr '192.168.1.1/24'
NET
echo "  ^ 旧写法在 25.12 上的结果"
if grep -qF "ipaddr '$LAN_IP/24'" "$WORK/result"; then
  bad "旧写法居然没丢掩码 —— 这个 harness 抓不住问题，测了个寂寞"
else
  ok "旧写法把 /24 弄丢了（说明这个 harness 有牙，能抓住这次修的东西）"
fi

note "结果"
if [ "$fail" -eq 0 ]; then
  echo "  全部通过。设备上的最终确认还是要做：ip -4 addr show br-lan 不能是 /32。"
  exit 0
fi
echo "  $fail 项不通过。"
exit 1
