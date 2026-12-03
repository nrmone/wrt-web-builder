#!/usr/bin/env bash
# 静态托管冒烟测试（P4 验收项之一）。
#
# 用法：
#   scripts/smoke-static.sh                      # 只测已经在 8080 上的服务
#   scripts/smoke-static.sh target/debug/wrt-web-builder   # 自己起服务（debug 或 release 都行），测完关掉
#
# 测的都是"部署上去才会暴露"的事：页面出不出得来、JS 的类型与缓存对不对、
# 深链接（?build=…）刷新还在不在、/api 有没有被前端兜底吞掉。
# 全用 curl，不需要浏览器，也不需要构建机。
set -uo pipefail

BIN="${1:-}"
PORT="${PORT:-8080}"
# BASE 默认跟着 PORT 走，否则带 PORT 跑会全部打在 8080 上，测的是空气
BASE="${BASE_URL:-http://127.0.0.1:$PORT}"
DATA_DIR="${DATA_DIR:-$(pwd)/data}"
TMP=$(mktemp -d)
PID=""

fail=0
note() { printf '\n\033[1m%s\033[0m\n' "$*"; }
ok()   { printf '  \033[32m✓\033[0m %s\n' "$*"; }
bad()  { printf '  \033[31m✗\033[0m %s\n' "$*"; fail=$((fail + 1)); }

cleanup() {
  [ -n "$PID" ] && kill "$PID" 2>/dev/null
  rm -rf "$TMP"
}
trap cleanup EXIT

if [ -n "$BIN" ]; then
  note "启动 $BIN（端口 $PORT）"
  # 可调项已搬进设置页：env 里只剩监听与数据目录，auto_refresh 靠起服务后立刻播种
  IWRT_LISTEN="127.0.0.1:$PORT" IWRT_DATA_DIR="$DATA_DIR" \
    nohup "$BIN" >"$TMP/server.log" 2>&1 &
  PID=$!
  for _ in $(seq 1 40); do
    curl -fsS -o /dev/null "$BASE/api/health" 2>/dev/null && break
    sleep 0.25
  done
  # 冒烟不碰外网：关掉自动刷新（0.2.0 起它是 app.db 里的设置，不再是 env）。
  # 常驻刷新循环每 60 s 现读一次这个开关，所以这里播种后 ≤60 s 起效；
  # 启动头一瞬间的第一轮抓取可能已经开始，失败只留一条 warn，不影响托管测试的结论。
  curl -s -X PUT "$BASE/api/settings" -H 'Content-Type: application/json' -d '{"auto_refresh": false}' \
    | grep -q '"auto_refresh":false' \
    && ok "已播种设置（auto_refresh=off，冒烟不会持续打官方站）" \
    || bad "PUT /api/settings 播种失败：冒烟可能持续访问外网"
  grep -q "前端静态资源已就绪" "$TMP/server.log" \
    && ok "启动日志报告了内嵌前端：$(grep -o 'assets=[0-9]*' "$TMP/server.log" | head -1)" \
    || bad "启动日志里没有「前端静态资源已就绪」这一行"
  [ -s "$TMP/server.log" ] && cp "$TMP/server.log" /tmp/iwrt-smoke-server.log
fi

# 取响应头（丢掉 HTTP/2 状态行以外的东西，方便 grep）
hdr() { curl -sS -D - -o "$TMP/body" "$BASE$1" | tr -d '\r'; }
status() { curl -sS -o /dev/null -w '%{http_code}' "$BASE$1"; }

note "GET /  → 应该是 index.html"
h=$(hdr "/")
echo "$h" | grep -qi '^HTTP/1.1 200' && ok "200" || bad "不是 200：$(echo "$h" | head -1)"
echo "$h" | grep -qi '^content-type: text/html; charset=utf-8' && ok "Content-Type: text/html; charset=utf-8" || bad "Content-Type 不对：$(echo "$h" | grep -i '^content-type' || echo 无)"
echo "$h" | grep -qi '^cache-control: no-cache' && ok "index.html 不缓存（升级后不会被旧 index 卡住）" || bad "index.html 缺 no-cache"
ETAG=$(echo "$h" | grep -i '^etag:' | sed 's/^[Ee][Tt][Aa][gG]: //' | tr -d '\r')
[ -n "$ETAG" ] && ok "带 ETag：$ETAG" || bad "没有 ETag"
grep -q '<div id="root"' "$TMP/body" && ok "body 里有前端挂载点" || bad "body 里没有 <div id=\"root\">（前端没内嵌进来）"

note "GET /assets/<hash>.js → 类型与不可变缓存"
JS=$(curl -sS "$BASE/" | grep -o '/assets/[A-Za-z0-9._-]*\.js' | head -1)
[ -n "$JS" ] || bad "index.html 里找不到 /assets/*.js 引用"
h=$(hdr "$JS")
echo "$h" | grep -qi '^content-type: text/javascript; charset=utf-8' && ok "Content-Type: text/javascript; charset=utf-8（$JS）" || bad "JS 类型不对：$(echo "$h" | grep -i '^content-type' || echo 无)"
echo "$h" | grep -qi '^cache-control: public, max-age=31536000, immutable' && ok "带 hash 的资源钉一年" || bad "带 hash 的资源没有 immutable"
[ "$(curl -sS -o "$TMP/js" -w '%{size_download}' "$BASE$JS")" = "$(stat -c%s "$TMP/js")" ] && ok "JS 下载完整（$(stat -c%s "$TMP/js") 字节）" || bad "JS 下载长度不一致"

note "If-None-Match → 304（页面没变就别重传 490 KB）"
code=$(curl -sS -o /dev/null -w '%{http_code}' -H "If-None-Match: $ETAG" "$BASE/")
[ "$code" = "304" ] && ok "304" || bad "期望 304，实得 $code"

note "不存在的文件 → 404，不能回 index.html"
code=$(status "/assets/definitely-not-here.js")
[ "$code" = "404" ] && ok "404" || bad "期望 404，实得 $code（回 index.html 会让浏览器把 HTML 当 JS 执行）"

note "SPA 深链接（?build=… 那类路径）→ 回 index.html"
code=$(status "/some/deep/route")
[ "$code" = "200" ] && ok "200（交给前端路由）" || bad "期望 200，实得 $code"

note "/api 没被前端兜底吞掉"
code=$(status "/api/health")
[ "$code" = "200" ] && ok "/api/health 200" || bad "/api/health 实得 $code"
curl -sS "$BASE/api/health" | grep -q '"ok":true' && ok "/api/health 是 JSON" || bad "/api/health 返回的不是预期 JSON"
body=$(curl -sS "$BASE/api/definitely-not-here")
echo "$body" | grep -q '"error"' && ok "未知 /api 路径回 JSON 错误壳，不是 HTML" || bad "未知 /api 路径没回 JSON：$(echo "$body" | head -1)"
echo "$body" | grep -q '<div id="root"' && bad "未知 /api 路径回的是前端页面（路由顺序错了）" || ok "未知 /api 路径没落到前端兜底"

note "favicon 与根路径以外的一层文件"
code=$(status "/favicon.svg")
[ "$code" = "200" ] && ok "/favicon.svg 200" || bad "/favicon.svg 实得 $code"

echo
if [ "$fail" = "0" ]; then
  printf '\033[32m全部通过\033[0m（BASE=%s）\n' "$BASE"
else
  printf '\033[31m%d 项失败\033[0m（BASE=%s；服务日志：/tmp/iwrt-smoke-server.log）\n' "$fail" "$BASE"
  exit 1
fi
