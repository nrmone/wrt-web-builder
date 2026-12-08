#!/usr/bin/env bash
# 打包后的重启回归（P4 验收第 8 步 + 第 4 步的打码部分）——不需要构建机。
#
# 验两件事：
#   1) 进程在构建进行中被杀（断电、OOM、Ctrl+\`），重启后那条构建变 `interrupted`
#      并带一条能看懂的说明；历史、日志、配方都还在。
#   2) 三类秘密（PPPoE 口令 / WiFi 密钥 / root 口令）在日志、SQLite、SSE 里
#      一次都不出现 —— 用哨兵串去搜，命中必须为 0。
#
# 跑法（用仓库 data/ 的**副本**，绝不碰真数据）：
#   cargo build --release                 # 或 REL=./target/debug/wrt-web-builder
#   scripts/smoke-restart.sh                          # MODE=ssh（默认）
#   MODE=local scripts/smoke-restart.sh               # 本机/本容器模式（见下）
#
# 两种模式的区别：
#   MODE=ssh   —— 不需要联网、不需要真构建机：对端换成一个"接受连接但一个字都不发"的哑 TCP
#                 服务，SSH 握手会挂到设置里的 ssh_connect_timeout_secs（这里 60 s），这段就是 running 窗口。
#   MODE=local —— 真的在本机跑一次构建（`make image` 会跑几分钟，running 窗口天然够长），
#                 用来证明本机模式被杀后也是 running → interrupted，且明文口令不落 DB/日志//tmp。
#                 前提：这台机器是 x86_64、能出网、构建依赖齐（Dockerfile 运行层 apt 装的那一串）。
# 需要 uv（只是拿标准库的 sqlite3 查一下库，不装任何包）。
#
# 为什么用"哑 TCP 服务"而不是把端口写错：端口写错会立刻 Connection refused，
# 构建在几百毫秒内就 failed，抓不到 `running` 那个状态，也就没法证明"重启后会被标 interrupted"。
# 让对端接受连接却一个字都不发，SSH 握手就会挂到设置里的连接超时（这里播种成 60 s），
# 中间那段就是可观察的 running 窗口。
#
# 0.2.0 起可调项（构建位置 / SSH / 并发）存在 app.db 的设置表里，不再是 env。
# 所以脚本在 wait_health 之后用 PUT /api/settings **播种**；第二次启动不再播种，
# 顺手就验了"设置重启后还在"（重启回归的主题本来就包括这个）。
# 哨兵也拆成两个：SENT 是构建里的三类秘密（绝不能进 DB/日志），
# SSH_PW 是构建机口令（**按决策明文进 settings 表**，所以 DB 命中 ≥1、日志与 SSE 必须 0）。
set -uo pipefail

REPO=${REPO:-$(cd "$(dirname "$0")/.." && pwd)}
REL=${REL:-$REPO/target/release/wrt-web-builder}
REG=${REG:-/tmp/iwrt-restart-reg}
PORT=${PORT:-8097}
API=http://127.0.0.1:$PORT
SENT=SENTINEL-kq9Z-pw
# SSH 口令用独立哨兵：它本来就设计成明文存 app.db（界面与 docs 都写明了），
# 若与 SENT 同名，"app.db 命中 0"这条就永远红 —— 那会掩盖真正要盯的三类秘密。
SSH_PW=SENTINEL-ssh-m4X
MODE=${MODE:-ssh}
# 冒烟只跑一个源就够了，但必须显式带：0.2.0 起所有 /api/* 都要 source（不带就 400）。
# 想换 OpenWrt 页跑一遍：SRC=openwrt bash scripts/smoke-restart.sh
SRC=${SRC:-immortalwrt}
# 本机模式要一个能真构建的机型；默认官方 x86/64（ImageBuilder 只有 x86_64，所以本机模式只能选这类机型）
LV=${LOCAL_VERSION:-25.12.2}; LT=${LOCAL_TARGET:-x86}; LS=${LOCAL_SUBTARGET:-64}; LP=${LOCAL_PROFILE:-generic}
# 工作目录不再是 env 能指定的：它从 IWRT_DATA_DIR 派生（<数据目录>/builder，0.2.0 起）
LWORK=${LWORK:-$REG/builder}
FAIL=0

[ -x "$REL" ] || { echo "找不到二进制：$REL（先 cargo build --release）"; exit 1; }
command -v uv >/dev/null || { echo "需要 uv（用它的标准库 sqlite3 查库）"; exit 1; }
rm -rf "$REG"; cp -a "$REPO/data" "$REG"
rm -f /tmp/iwrt-restart-server1.log /tmp/iwrt-restart-server2.log

ok()    { printf '  \033[32m✓\033[0m %s\n' "$1"; }
bad()   { printf '  \033[31m✗\033[0m %s\n' "$1"; FAIL=$((FAIL+1)); }
title() { printf '\n\033[1m%s\033[0m\n' "$1"; }

# 哑 TCP 服务：接受连接后保持不动，制造可观察的 running 窗口（只有 ssh 模式需要）
[ "$MODE" = ssh ] || echo "MODE=local：不启哑 TCP 服务，running 窗口由真 make image 提供"
[ "$MODE" = ssh ] && uv run python - > /tmp/iwrt-restart-acceptor.log 2>&1 <<'PY' &
import socket, time
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", 2298)); s.listen(8)
print("accepting", flush=True)
hold, t0 = [], time.time()
while time.time() - t0 < 180:
    s.settimeout(2)
    try:
        c, _ = s.accept(); hold.append(c)
    except Exception:
        # accept 也可能因为客户端提前 RST 抛异常；这里绝不能退出，
        # 否则后面那次连接直接被拒，就制造不出 running 窗口了
        pass
PY
SRV=""; SRV2=""
[ "$MODE" = ssh ] && ACC=$!
#（工作/缓存目录不用预建：程序按 <数据目录>/builder 与 <数据目录>/ib_cache 自己 mkdir -p）
trap 'kill ${ACC:-0} 2>/dev/null; pkill -P ${SRV:-0} 2>/dev/null; pkill -P ${SRV2:-0} 2>/dev/null; [ -n "$SRV" ] && kill -9 $SRV 2>/dev/null; [ -n "$SRV2" ] && kill -9 $SRV2 2>/dev/null' EXIT

wait_health() {
  for _ in $(seq 1 60); do
    [ "$(curl -s -o /dev/null -w '%{http_code}' $API/api/health)" = "200" ] && return 0
    sleep 0.5
  done
  return 1
}

start() { # $1 = 日志文件
  if [ "$MODE" = local ]; then
    env IWRT_LISTEN=127.0.0.1:$PORT IWRT_DATA_DIR=$REG RUST_LOG=info "$REL" > "$1" 2>&1 &
  else
    env IWRT_LISTEN=127.0.0.1:$PORT IWRT_DATA_DIR=$REG RUST_LOG=info "$REL" > "$1" 2>&1 &
  fi
}

# 播种设置（只有第一次启动要；第二次靠 app.db 里的自己）。
# local 模式：并发 2 免得把跑冒烟的机器占满；ssh 模式：指向哑 TCP，超时 60 s 造 running 窗口。
seed_settings() {
  local body
  if [ "$MODE" = local ]; then
    body='{"builder_mode":"local","build_jobs":2,"auto_refresh":false}'
  else
    body=$(jq -nc --arg pw "$SSH_PW" '{builder_mode:"ssh",ssh_host:"127.0.0.1",ssh_port:2298,ssh_user:"smoke",ssh_password:$pw,ssh_connect_timeout_secs:60,auto_refresh:false}')
  fi
  curl -s -X PUT "$API/api/settings" -H 'Content-Type: application/json' -d "$body" | grep -q '"builder_mode"' \
    || { echo "播种设置失败"; tail -5 /tmp/iwrt-restart-server1.log; exit 1; }
}

title "启动 $REL（口令只从 env 进，数据用副本 $REG）"
start /tmp/iwrt-restart-server1.log; SRV=$!
wait_health || { echo "服务没起来，看 /tmp/iwrt-restart-server1.log"; tail -20 /tmp/iwrt-restart-server1.log; exit 1; }
grep -q 'assets=' /tmp/iwrt-restart-server1.log \
  && ok "启动日志报告前端资源：$(grep -o 'assets=[0-9]*' /tmp/iwrt-restart-server1.log | head -1)" \
  || bad "启动日志没有 assets= 计数"
seed_settings
ok "已播种设置（可调项在 app.db，不在 env）"
case "$MODE" in
  ssh)   grep -q 'ssh 模式但没存 SSH 口令' /tmp/iwrt-restart-server1.log \
           && bad "播种后仍报缺口令" || ok "ssh 模式与口令已进设置（启动日志无缺口令告警）" ;;
  local) grep -q 'builder_mode="local"' /tmp/iwrt-restart-server1.log \
           && ok "启动日志确认本机模式：$(grep -o 'builder_mode=[a-z]*' /tmp/iwrt-restart-server1.log | head -1)" \
           || bad "启动日志里没有 builder_mode=\"local\"（tracing 给字段值带引号，别按无引号 grep）"
         # 本机模式不该去连构建机，也不该提缺 SSH 口令
         grep -q '没存 SSH 口令' /tmp/iwrt-restart-server1.log \
           && bad "本机模式却报了 SSH 口令相关日志（说明模式没生效）" || ok "本机模式没有 SSH 口令相关日志" ;;
esac

if [ "$MODE" = local ]; then
  title "本机模式：先把这次要用到的元数据拉下来（device_exists 要查机型）"
  curl -s -X POST "$API/api/refresh?source=$SRC&scope=versions" -o /dev/null
  curl -s -X POST "$API/api/refresh?source=$SRC&scope=targets&version=$LV" -o /dev/null
  curl -s "$API/api/devices?source=$SRC&version=$LV&target=$LT&subtarget=$LS" -o /dev/null
fi

title "发起一次构建（三类秘密都含哨兵串），趁 running 把进程 kill -9"
if [ "$MODE" = local ]; then
  BODY=$(jq -nc --arg o "$SRC" --arg s "$SENT" --arg v "$LV" --arg t "$LT" --arg u "$LS" --arg p "$LP" \
    '{source:$o,version:$v,target:$t,subtarget:$u,profile_key:$p,
      hostname:"gw-home",lan_ip:"192.168.1.50",
      pppoe:{enabled:true,username:"isp-user",password:("ppp@"+$s)},
      wifi:{ssid:"HomeAP",key:("wifi@"+$s)},
      root_password:("Adm$"+$s+"Pw`1"),
      packages:["curl"]}')
else
  BODY=$(jq -nc --arg o "$SRC" --arg s "$SENT" '{source:$o,version:"24.10.7",target:"ath79",subtarget:"generic",profile_key:"8dev_carambola2",
    hostname:"gw-home",lan_ip:"192.168.1.50",
    pppoe:{enabled:true,username:"isp-user",password:("ppp@"+$s)},
    wifi:{ssid:"HomeAP",key:("wifi@"+$s)},
    root_password:("Adm$"+$s+"Pw`1"),
    packages:["curl"]}')
fi
ID=$(curl -s -X POST $API/api/builds -H 'Content-Type: application/json' -d "$BODY" | jq -r '.id // empty')
[ -n "$ID" ] && ok "已受理：$ID" || { bad "POST /api/builds 没返回 id"; exit 1; }
ST=""
# 本机模式要先下 100+ MB 工具链才进到 make image，所以给足等待时间
WAIT=40; [ "$MODE" = local ] && WAIT=480
ST=""; STAGE=""
for _ in $(seq 1 $WAIT); do
  read -r ST STAGE < <(curl -s $API/api/builds/$ID | jq -r '[.status // empty, .stage // empty] | @tsv')
  # ssh 模式：只要 running 就够了（对端是哑服务，永远停在 SSH 握手里）
  # local 模式：要等到 make image —— 那说明已经过了"配置注入"，明文口令的落盘行为才真的被验到
  [ "$ST" = running ] && [ "$MODE" = ssh ] && break
  [ "$ST" = running ] && { [ "$STAGE" = "make image" ] || [ "$STAGE" = "回传" ]; } && break
  sleep 0.5
done
echo "  kill 前状态：$ST（阶段：$STAGE）"
[ "$ST" = running ] || bad "没抓到 running（ssh 模式把播种里的 ssh_connect_timeout_secs 调大；local 模式看 /tmp/iwrt-restart-server1.log 里是不是体检或工具链阶段就失败了）"
# 本机模式下 kill 之前必须已经过"配置注入"，否则这一轮没验到明文口令会不会落盘
if [ "$MODE" = local ] && [ "$STAGE" != "make image" ] && [ "$STAGE" != "回传" ]; then
  bad "kill 时还在 $STAGE 阶段，没走到配置注入 —— 这一轮没能验证明文口令是否落盘"
fi
kill -9 $SRV; wait $SRV 2>/dev/null; SRV=""
# 本机模式下 make 的孩子进程会活下来，别把它们留在机器上跑
pkill -9 -f "make image PROFILE" 2>/dev/null || true
ok "已 kill -9（模拟断电 / 被 OOM 杀）"

title "重启：running → interrupted，历史 / 日志 / 配方仍可读"
start /tmp/iwrt-restart-server2.log; SRV2=$!
wait_health || { echo "重启失败"; tail -20 /tmp/iwrt-restart-server2.log; exit 1; }
# 第二次启动**没有再播种**：模式还在 = 设置真的持久化在 app.db（升级/重启不丢的那条承诺）
MODE_NOW=$(curl -s "$API/api/settings" | jq -r .builder_mode)
[ "$MODE_NOW" = "$MODE" ] && ok "设置重启后仍在（builder_mode=$MODE_NOW）" || bad "重启后 builder_mode 变成 $MODE_NOW"
curl -s $API/api/builds/$ID | jq -r '"  status=\(.status) err_code=\(.err_code // "-")"'
[ "$(curl -s $API/api/builds/$ID | jq -r .status)" = "interrupted" ] && ok "running → interrupted" || bad "状态不是 interrupted"
curl -s $API/api/builds/$ID | jq -r '.err_text' | sed 's/^/  说明：/'
N_HIST=$(curl -s "$API/api/builds?source=$SRC&limit=50" | jq -r '(.builds // .items // .) | length')
[ "${N_HIST:-0}" -gt 0 ] && ok "历史可读：$N_HIST 条" || bad "历史为空"
N_REC=$(curl -s "$API/api/recipes?source=$SRC" | jq -r '(.recipes // .items // .) | length')
[ "${N_REC:-0}" -gt 0 ] && ok "配方可读：$N_REC 条" || bad "配方为空"

title "哨兵串在日志 / SQLite / SSE 里的命中数（应全为 0）"
for f in /tmp/iwrt-restart-server1.log /tmp/iwrt-restart-server2.log; do
  n=$(grep -c "$SENT" "$f" 2>/dev/null || true)
  [ "${n:-0}" -eq 0 ] && ok "$(basename "$f") 命中 0" || bad "$(basename "$f") 命中 $n"
done
# SSH 口令（哨兵二）：日志与 SSE 仍必须是 0 —— 明文只允许待在 settings 表那一格里
for f in /tmp/iwrt-restart-server1.log /tmp/iwrt-restart-server2.log; do
  n=$(grep -c "$SSH_PW" "$f" 2>/dev/null || true)
  [ "${n:-0}" -eq 0 ] && ok "$(basename "$f") SSH 口令命中 0" || bad "$(basename "$f") 泄漏了 SSH 口令"
done
# 本机模式多两处：构建工作目录与 /tmp。
# 构建目录的语义按"被 kill 的那条构建停在哪个阶段"分两种：
#   kill 落在注入之前 → 整个目录命中 0（最严）；
#   kill 落在注入之后（热缓存时常见）→ PPPoE 口令按设计必须明文写进 uci-defaults（固件里要用），
#   它只允许存在于 builds/<被 kill 的 id>/ 这个中间目录里，且**下一条构建收尾时必须把它清掉**
#   （`sweep_stale_remote_builds`，在构建结束时跑，成败都跑）。
#   所以下面不是简单 grep=0，而是：命中只许在 builds/$ID 下，并真发一条新构建验证清理发生。
if [ "$MODE" = local ]; then
  n=$(grep -rl "$SENT" "$LWORK" 2>/dev/null | grep -v "builds/$ID/" | tr '\n' ' ')
  if [ -n "$n" ]; then
    bad "明文出现在构建目录里不该在的位置（排除 builds/$ID 后仍有）：$n"
  elif grep -rl "$SENT" "$LWORK" >/dev/null 2>&1; then
    ok "构建目录命中只在 builds/$ID/（注入中间文件，按设计存在）"
    # 重发的是脚本手里那份原始 BODY（详情接口回的是脱敏 spec，空 pppoe 口令会被 400 打回）
    curl -s -X POST "$API/api/builds" -H 'Content-Type: application/json' -d "$BODY" >/dev/null
    GONE=""
    # 上限 300 s：要盖住整条新构建（热缓存 make image 约 1 分钟 + 收尾）
    for _ in $(seq 1 300); do
      [ ! -d "$LWORK/builds/$ID" ] && GONE=1 && break
      sleep 1
    done
    [ -n "$GONE" ] && ok "下一条构建开头把被 kill 的残留目录删了（明文随目录一起消失）" \
      || bad "残留目录 $LWORK/builds/$ID 没被下一条构建清掉 —— 清理机制失效，明文会长期躺在磁盘上"
  else
    ok "构建工作目录 $LWORK 命中 0"
  fi
  # 排除两类目录：本测试自己的产物（iwrt-restart*）与 harness 的文件快照
  # （dsh-workspace-changes-* 里存的是本仓库文件的捕获，脚本原文含哨兵，必然命中 —— 不是构建泄漏）
  n2=$(grep -rl "$SENT" /tmp 2>/dev/null | grep -v 'iwrt-restart\|dsh-workspace-changes\|\.npm' | tr '\n' ' ')
  [ -z "$n2" ] && ok "/tmp 命中 0（write_text 不该往 /tmp 落明文）" || bad "/tmp 里有明文：$n2"
fi
# 库文件与 -wal 都要搜：WAL 模式下最近的写入还在 app.db-wal 里，
# 只搜主文件会"绿得假干净"（这正是上一版断言漏掉的部分）。
HITS_DB=$(cat "$REG/app.db" "$REG/app.db-wal" 2>/dev/null | grep -ac "$SENT" || true)
[ "${HITS_DB:-0}" -eq 0 ] && ok "app.db(+wal) 字节里命中 0" || bad "app.db(+wal) 命中 $HITS_DB"
# 反向一条：SSH 口令**应该**在设置表里 —— 明文存储是拍板的决策，这条写反了就是回归。
# 用 sqlite 直查而不是 grep 字节：播种可能只落在 -wal 里，grep 会误报成"没存进去"。
STORED_PW=$(uv run python - "$REG/app.db" <<'PY'
import sqlite3, sys
print(sqlite3.connect(sys.argv[1]).execute(
    "select ssh_password from settings where id=1").fetchone()[0])
PY
)
# 这条只在 ssh 模式成立：local 模式的播种不含 SSH 口令，库里那列本该是 NULL
if [ "$MODE" = ssh ]; then
  [ "$STORED_PW" = "$SSH_PW" ] && ok "SSH 口令按决策明文在 app.db（界面上写明了）" \
    || bad "settings 表里的口令不是播种的那条？（拿到 ${#STORED_PW} 字节）"
else
  echo "  （local 模式：未播种 SSH 口令，跳过「口令在库」断言；库里为 ${STORED_PW}）"
fi
EVENTS_HIT=$(uv run python - "$REG/app.db" "$SENT" <<'PY'
import sqlite3, sys
db, sent = sys.argv[1], sys.argv[2]
print(sqlite3.connect(db).execute(
    "select count(*) from build_events where line like ?", (f"%{sent}%",)).fetchone()[0])
PY
)
[ "${EVENTS_HIT:-1}" -eq 0 ] && ok "build_events 命中 0" || bad "build_events 命中 $EVENTS_HIT"
uv run python - "$REG/app.db" <<'PY'
import sqlite3, sys
c = sqlite3.connect(sys.argv[1])
cols = [r[0] for r in c.execute("select name from pragma_table_info('builds')")]
secret = [x for x in cols if any(k in x for k in ("password", "passwd", "key"))]
print("  builds 表里名字带秘密的列：", secret or "（无）")
for col in secret:
    vals = [r[0] for r in c.execute(f"select {col} from builds where {col} is not null limit 3")]
    print(f"    {col} 样例：{vals}")
PY
EV=$(curl -s -N -H 'Accept: text/event-stream' --max-time 3 "$API/api/builds/$ID/events?since=0" | grep -c "$SENT" || true)
[ "${EV:-0}" -eq 0 ] && ok "SSE 事件流命中 0" || bad "SSE 命中 $EV"
EV_SSH=$(curl -s -N -H 'Accept: text/event-stream' --max-time 3 "$API/api/builds/$ID/events?since=0" | grep -c "$SSH_PW" || true)
[ "${EV_SSH:-0}" -eq 0 ] && ok "SSE 里 SSH 口令命中 0" || bad "SSE 泄漏了 SSH 口令（$EV_SSH 处）"

echo
[ "$FAIL" -eq 0 ] && printf '\033[32m全部通过\033[0m（MODE=%s，数据副本：%s，工作目录：%s，都可 rm -rf）\n' "$MODE" "$REG" "$LWORK" \
                   || printf '\033[31m%d 项失败\033[0m\n' "$FAIL"
exit "$FAIL"
