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
#   cargo build --release                 # 或 REL=./target/debug/iwrt-builder
#   scripts/smoke-restart.sh                          # MODE=ssh（默认）
#   MODE=local scripts/smoke-restart.sh               # 本机/本容器模式（见下）
#
# 两种模式的区别：
#   MODE=ssh   —— 不需要联网、不需要真构建机：对端换成一个"接受连接但一个字都不发"的哑 TCP
#                 服务，SSH 握手会挂到 IWRT_SSH_CONNECT_TIMEOUT（这里 60 s），这段就是 running 窗口。
#   MODE=local —— 真的在本机跑一次构建（`make image` 会跑几分钟，running 窗口天然够长），
#                 用来证明本机模式被杀后也是 running → interrupted，且明文口令不落 DB/日志//tmp。
#                 前提：这台机器是 x86_64、能出网、构建依赖齐（README「二」那张表）。
# 需要 uv（只是拿标准库的 sqlite3 查一下库，不装任何包）。
#
# 为什么用"哑 TCP 服务"而不是把端口写错：端口写错会立刻 Connection refused，
# 构建在几百毫秒内就 failed，抓不到 `running` 那个状态，也就没法证明"重启后会被标 interrupted"。
# 让对端接受连接却一个字都不发，SSH 握手就会挂到 IWRT_SSH_CONNECT_TIMEOUT（这里设 60 s），
# 中间那段就是可观察的 running 窗口。
set -uo pipefail

REPO=${REPO:-$(cd "$(dirname "$0")/.." && pwd)}
REL=${REL:-$REPO/target/release/iwrt-builder}
REG=${REG:-/tmp/iwrt-restart-reg}
PORT=${PORT:-8097}
API=http://127.0.0.1:$PORT
SENT=SENTINEL-kq9Z-pw
MODE=${MODE:-ssh}
# 本机模式要一个能真构建的机型；默认官方 x86/64（ImageBuilder 只有 x86_64，所以本机模式只能选这类机型）
LV=${LOCAL_VERSION:-25.12.2}; LT=${LOCAL_TARGET:-x86}; LS=${LOCAL_SUBTARGET:-64}; LP=${LOCAL_PROFILE:-generic}
LWORK=${LWORK:-/tmp/iwrt-restart-work}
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
ACC=${1:-}
SRV=""; SRV2=""
[ "$MODE" = ssh ] && ACC=$!
rm -rf "$LWORK"; mkdir -p "$LWORK"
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
    env IWRT_LISTEN=127.0.0.1:$PORT IWRT_DATA_DIR=$REG IWRT_AUTO_REFRESH=0 \
        IWRT_BUILDER_MODE=local IWRT_WORKDIR=$LWORK IWRT_IB_CACHE_DIR=$LWORK/ib \
        IWRT_BUILD_JOBS=2 RUST_LOG=info "$REL" > "$1" 2>&1 &
  else
    env IWRT_LISTEN=127.0.0.1:$PORT IWRT_DATA_DIR=$REG IWRT_AUTO_REFRESH=0 \
        IWRT_SSH_HOST=127.0.0.1 IWRT_SSH_PORT=2298 IWRT_SSH_PASSWORD=$SENT \
        IWRT_SSH_CONNECT_TIMEOUT=60 RUST_LOG=info "$REL" > "$1" 2>&1 &
  fi
}

title "启动 $REL（口令只从 env 进，数据用副本 $REG）"
start /tmp/iwrt-restart-server1.log; SRV=$!
wait_health || { echo "服务没起来，看 /tmp/iwrt-restart-server1.log"; tail -20 /tmp/iwrt-restart-server1.log; exit 1; }
grep -q 'assets=' /tmp/iwrt-restart-server1.log \
  && ok "启动日志报告前端资源：$(grep -o 'assets=[0-9]*' /tmp/iwrt-restart-server1.log | head -1)" \
  || bad "启动日志没有 assets= 计数"
case "$MODE" in
  ssh)   grep -q 'IWRT_SSH_PASSWORD 未设置' /tmp/iwrt-restart-server1.log \
           && bad "明明设了口令却报未设置" || ok "口令已从 env 读入（未出现告警）" ;;
  local) grep -q 'builder_mode=local' /tmp/iwrt-restart-server1.log \
           && ok "启动日志确认本机模式：$(grep -o 'builder_mode=[a-z]*' /tmp/iwrt-restart-server1.log | head -1)" \
           || bad "启动日志里没有 builder_mode=local"
         # 本机模式不该去连构建机，也不该提"口令未设置"
         grep -q 'IWRT_SSH_PASSWORD' /tmp/iwrt-restart-server1.log \
           && bad "本机模式却报了 SSH 口令相关日志（说明模式没生效）" || ok "本机模式没有 SSH 口令相关日志" ;;
esac

if [ "$MODE" = local ]; then
  title "本机模式：先把这次要用到的元数据拉下来（device_exists 要查机型）"
  curl -s -X POST "$API/api/refresh?scope=versions" -o /dev/null
  curl -s -X POST "$API/api/refresh?scope=targets&version=$LV" -o /dev/null
  curl -s "$API/api/devices?version=$LV&target=$LT&subtarget=$LS" -o /dev/null
fi

title "发起一次构建（三类秘密都含哨兵串），趁 running 把进程 kill -9"
if [ "$MODE" = local ]; then
  BODY=$(jq -nc --arg s "$SENT" --arg v "$LV" --arg t "$LT" --arg u "$LS" --arg p "$LP" \
    '{version:$v,target:$t,subtarget:$u,profile_key:$p,
      hostname:"gw-home",lan_ip:"192.168.1.50",
      pppoe:{enabled:true,username:"isp-user",password:("ppp@"+$s)},
      wifi:{ssid:"HomeAP",key:("wifi@"+$s)},
      root_password:("Adm$"+$s+"Pw`1"),
      packages:["curl"]}')
else
  BODY=$(jq -nc --arg s "$SENT" '{version:"24.10.7",target:"ath79",subtarget:"generic",profile_key:"8dev_carambola2",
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
[ "$ST" = running ] || bad "没抓到 running（ssh 模式调大 IWRT_SSH_CONNECT_TIMEOUT；local 模式看 /tmp/iwrt-restart-server1.log 里是不是体检或工具链阶段就失败了）"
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
curl -s $API/api/builds/$ID | jq -r '"  status=\(.status) err_code=\(.err_code // "-")"'
[ "$(curl -s $API/api/builds/$ID | jq -r .status)" = "interrupted" ] && ok "running → interrupted" || bad "状态不是 interrupted"
curl -s $API/api/builds/$ID | jq -r '.err_text' | sed 's/^/  说明：/'
N_HIST=$(curl -s "$API/api/builds?limit=50" | jq -r '(.builds // .items // .) | length')
[ "${N_HIST:-0}" -gt 0 ] && ok "历史可读：$N_HIST 条" || bad "历史为空"
N_REC=$(curl -s "$API/api/recipes" | jq -r '(.recipes // .items // .) | length')
[ "${N_REC:-0}" -gt 0 ] && ok "配方可读：$N_REC 条" || bad "配方为空"

title "哨兵串在日志 / SQLite / SSE 里的命中数（应全为 0）"
for f in /tmp/iwrt-restart-server1.log /tmp/iwrt-restart-server2.log; do
  n=$(grep -c "$SENT" "$f" 2>/dev/null || true)
  [ "${n:-0}" -eq 0 ] && ok "$(basename "$f") 命中 0" || bad "$(basename "$f") 命中 $n"
done
# 本机模式多两处：构建工作目录（明文口令的临时文件本该只在这里、且 0600、结束即删）与 /tmp
if [ "$MODE" = local ]; then
  n=$(grep -rl "$SENT" "$LWORK" 2>/dev/null | tr '\n' ' ')
  [ -z "$n" ] && ok "构建工作目录 $LWORK 命中 0" || bad "构建工作目录里留下明文：$n"
  n2=$(grep -rl "$SENT" /tmp 2>/dev/null | grep -v 'iwrt-restart' | tr '\n' ' ')
  [ -z "$n2" ] && ok "/tmp 命中 0（write_text 不该往 /tmp 落明文）" || bad "/tmp 里有明文：$n2"
fi
HITS_DB=$(grep -ac "$SENT" "$REG/app.db" 2>/dev/null || true)
[ "${HITS_DB:-0}" -eq 0 ] && ok "app.db 字节里命中 0" || bad "app.db 命中 $HITS_DB"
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

echo
[ "$FAIL" -eq 0 ] && printf '\033[32m全部通过\033[0m（MODE=%s，数据副本：%s，工作目录：%s，都可 rm -rf）\n' "$MODE" "$REG" "$LWORK" \
                   || printf '\033[31m%d 项失败\033[0m\n' "$FAIL"
exit "$FAIL"
