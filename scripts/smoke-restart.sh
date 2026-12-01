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
#   scripts/smoke-restart.sh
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
FAIL=0

[ -x "$REL" ] || { echo "找不到二进制：$REL（先 cargo build --release）"; exit 1; }
command -v uv >/dev/null || { echo "需要 uv（用它的标准库 sqlite3 查库）"; exit 1; }
rm -rf "$REG"; cp -a "$REPO/data" "$REG"
rm -f /tmp/iwrt-restart-server1.log /tmp/iwrt-restart-server2.log

ok()    { printf '  \033[32m✓\033[0m %s\n' "$1"; }
bad()   { printf '  \033[31m✗\033[0m %s\n' "$1"; FAIL=$((FAIL+1)); }
title() { printf '\n\033[1m%s\033[0m\n' "$1"; }

# 哑 TCP 服务：接受连接后保持不动，制造可观察的 running 窗口
uv run python - > /tmp/iwrt-restart-acceptor.log 2>&1 <<'PY' &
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
ACC=$!
SRV=""; SRV2=""
trap 'kill $ACC 2>/dev/null; [ -n "$SRV" ] && kill -9 $SRV 2>/dev/null; [ -n "$SRV2" ] && kill -9 $SRV2 2>/dev/null' EXIT

wait_health() {
  for _ in $(seq 1 60); do
    [ "$(curl -s -o /dev/null -w '%{http_code}' $API/api/health)" = "200" ] && return 0
    sleep 0.5
  done
  return 1
}

start() { # $1 = 日志文件
  env IWRT_LISTEN=127.0.0.1:$PORT IWRT_DATA_DIR=$REG IWRT_AUTO_REFRESH=0 \
      IWRT_SSH_HOST=127.0.0.1 IWRT_SSH_PORT=2298 IWRT_SSH_PASSWORD=$SENT \
      IWRT_SSH_CONNECT_TIMEOUT=60 RUST_LOG=info "$REL" > "$1" 2>&1 &
}

title "启动 $REL（口令只从 env 进，数据用副本 $REG）"
start /tmp/iwrt-restart-server1.log; SRV=$!
wait_health || { echo "服务没起来，看 /tmp/iwrt-restart-server1.log"; tail -20 /tmp/iwrt-restart-server1.log; exit 1; }
grep -q 'assets=' /tmp/iwrt-restart-server1.log \
  && ok "启动日志报告前端资源：$(grep -o 'assets=[0-9]*' /tmp/iwrt-restart-server1.log | head -1)" \
  || bad "启动日志没有 assets= 计数"
grep -q 'IWRT_SSH_PASSWORD 未设置' /tmp/iwrt-restart-server1.log \
  && bad "明明设了口令却报未设置" || ok "口令已从 env 读入（未出现告警）"

title "发起一次构建（三类秘密都含哨兵串），趁 running 把进程 kill -9"
BODY=$(jq -nc --arg s "$SENT" '{version:"24.10.7",target:"ath79",subtarget:"generic",profile_key:"8dev_carambola2",
  hostname:"gw-home",lan_ip:"192.168.1.50",
  pppoe:{enabled:true,username:"isp-user",password:("ppp@"+$s)},
  wifi:{ssid:"HomeAP",key:("wifi@"+$s)},
  root_password:("Adm$"+$s+"Pw`1"),
  packages:["curl"]}')
ID=$(curl -s -X POST $API/api/builds -H 'Content-Type: application/json' -d "$BODY" | jq -r '.id // empty')
[ -n "$ID" ] && ok "已受理：$ID" || { bad "POST /api/builds 没返回 id"; exit 1; }
ST=""
for _ in $(seq 1 40); do ST=$(curl -s $API/api/builds/$ID | jq -r '.status // empty'); [ "$ST" = running ] && break; sleep 0.5; done
echo "  kill 前状态：$ST"
[ "$ST" = running ] || bad "没抓到 running（SSH 挂住的时间不够，调大 IWRT_SSH_CONNECT_TIMEOUT）"
kill -9 $SRV; wait $SRV 2>/dev/null; SRV=""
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
[ "$FAIL" -eq 0 ] && printf '\033[32m全部通过\033[0m（数据副本：%s，可 rm -rf）\n' "$REG" \
                   || printf '\033[31m%d 项失败\033[0m\n' "$FAIL"
exit "$FAIL"
