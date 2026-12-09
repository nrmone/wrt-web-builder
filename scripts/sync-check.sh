#!/usr/bin/env bash
# 三边一致性检查：后端能吐的错误码 / 后端注册的接口路径 / 前端实际调的路径 / docs/api.md。
#
# 改完这几类东西就跑它：crates/server/src/error.rs 的 Code、crates/server/src/api/**、
# frontend/src/**、docs/api.md。
#
# 它只比"名字对不对得上"，不比类型与语义 —— 后者靠 cargo test（每个 handler 都有断言）
# 和"前端一律按 code 分支"的纪律。不这样做会怎样：接口悄悄改了而 api.md 没跟上，
# 半年后照着文档写调用的人会被 404 或没见过的 code 卡住，而且看不出来是谁先变的。
set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.." || exit 1

fail=0
note() { printf '%s\n' "$*"; }
bad() { printf '❌ %s\n' "$*"; fail=$((fail + 1)); }

# ── 1. 错误码：后端 Code 枚举里的每个 code 都要在 api.md 里有一行说明 ──────────
# 依据：error.rs 的 as_str() 是 code 的唯一出处（`Code::X => "snake_case",`）。
codes=$(sed -nE 's/^[[:space:]]*Code::[A-Za-z]+[[:space:]]*=>[[:space:]]*"([a-z0-9_]+)".*/\1/p' crates/server/src/error.rs | sort -u)
n_code=0
for c in $codes; do
  n_code=$((n_code + 1))
  grep -q "\`$c\`" docs/api.md || bad "错误码 \`$c\` 后端会吐，但 docs/api.md 里没有（前端遇上了只能当未知 code 处理）"
done
note "1) 错误码：后端共 $n_code 个，全部要在 docs/api.md 里出现"

# 反方向只提醒：api.md 写了、代码里搜不到的 code（多半是文档里手滑，或 code 已删）
for c in $(grep -oE '[0-9]{3} `([a-z0-9_]{4,})`' docs/api.md | grep -oE '`[a-z0-9_]+`' | tr -d '`' | sort -u); do
  grep -rq "\"$c\"" crates/server/src || note "   ⚠ 文档里的 \`$c\` 在代码里搜不到（确认是不是已删的 code）"
done

# ── 2. api.md 写的接口路径，代码里得真有 ────────────────────────────────────────
# 后端用 salvo 的嵌套 Router，完整路径要跨好几个 with_path 拼，这里只比**末段**：
# 够抓到"文档写了个早就不存在的接口"，代价是对只改中间段的重命名不敏感。
routes=$(grep -rhoE 'with_path\("[^"]+"\)' crates/server/src/api/*.rs | sed -E 's/with_path\("([^"]+)"\)/\1/')
n_path=0
for p in $(grep -oE '(GET|POST|DELETE|PUT) /api[/a-zA-Z0-9_{}.-]*' docs/api.md | awk '{print $2}' | sort -u); do
  n_path=$((n_path + 1))
  seg=${p##*/}
  case "$seg" in \{*\}|api) continue ;; esac          # 参数段与根路径不比
  echo "$routes" | grep -q -- "$seg" || bad "docs/api.md 写了 $p，但 crates/server/src/api 里没有注册 $seg"
done
note "2) 接口路径：docs/api.md 共 $n_path 条，末段都要能在后端注册里找到"

# ── 3. 前端实际调的路径，api.md 得写着 ─────────────────────────────────────────
# 前端不带 `/api` 前缀写路径（`api.post('/packages/i18n/update')`，前缀由 apiPath 添）。
# 只扫 frontend/src：e2e/*.mjs 故意调不存在的接口与 ..%2f..%2fetc%2fpasswd 试边界，
# 那些不该进文档。
n_call=0
for p in $(grep -rhoE "\.(get|post|put|del|delQuery)[^(]*\(\s*[<a-zA-Z>, ]*'(/[a-z0-9/_{}.-]+)'" frontend/src 2>/dev/null | grep -oE "'(/[a-z0-9/_{}.-]+)'" | tr -d "'" | sort -u); do
  n_call=$((n_call + 1))
  seg=${p##*/}
  case "$seg" in ''|'{'*) continue ;; esac            # 整段是参数占位的不比
  grep -q -- "$seg" docs/api.md || bad "前端调 $p，但 docs/api.md 里没有这条（要么补文档，要么这条调用是死的）"
done
note "3) 前端调用点：frontend/src 里共 $n_call 个接口路径，末段都要在 docs/api.md 里能找到"

# ── 4. 不许引用本仓库里不存在的路径 ───────────────────────────────────────────
# docs/0x、PLAN.md 这些路径在这个仓库里点不开。断链能一直活着的原因很实际：
# 维护者本地那份还在，跑起来一切正常，只有读代码的人被支到一个不存在的地方。
# dev-docs/ 与 plans/ 自己排除掉：两者都被 .gitignore 排除、不进公开仓库，
# 它们内部互相引用那份记录是正常的（公开出去的文件才是这道检查要管的东西）。
if hits=$(grep -rnE 'docs/0[1345]|\(plans/|\[PLAN\.md\]' --include='*.rs' --include='*.ts' --include='*.tsx' --include='*.md' --include='*.mjs' --include='Dockerfile' --include='*.yaml' . 2>/dev/null | grep -v -e '^./dev-docs/' -e '^./plans/' -e '^./scripts/sync-check.sh:'); then
  bad "有文件引用了本仓库里不存在的路径：":
  echo "$hits" | head -5
else
  note "4) 文档引用：没有引用本仓库里不存在的路径"
fi

# ── 5. 打包边界：本地开发目录与口令文件不能进镜像上下文 ────────────────────────
# .dockerignore 是 docker build 唯一的排除入口（.gitignore 对它无效）。
for e in 'dev-docs/' 'AGENTS.md' '.git/' '.env' 'data/'; do
  grep -qxF "$e" .dockerignore || bad ".dockerignore 少了 $e —— 它会跟着 COPY 进镜像，一旦推到 registry 就洗不掉"
done
if grep -nE '^COPY.*(dev-docs|plans/|\.env[^.])' Dockerfile >/dev/null; then
  bad "Dockerfile 里有 COPY 指向 dev-docs / plans / .env"
else
  note "5) 打包边界：.dockerignore 排除了 dev-docs、AGENTS.md、.git、.env、data；Dockerfile 没有 COPY 它们"
fi

# ── 6. 许可声明别掉 ─────────────────────────────────────────────────────────────
[ -f LICENSE ] || bad "缺 LICENSE"
grep -q 'license = "AGPL-3.0-only"' Cargo.toml || bad "Cargo.toml 的 license 不是 AGPL-3.0-only"
grep -q '"license": "AGPL-3.0-only"' frontend/package.json || bad "frontend/package.json 的 license 不是 AGPL-3.0-only"
note "6) 许可：LICENSE 在，Cargo.toml 与 frontend/package.json 都是 AGPL-3.0-only"

# ── 7. logo 两处副本要一致 ──────────────────────────────────────────────
# README 顶部用 docs/img/logo.svg，浏览器标签图标用 frontend/public/favicon.svg，同一份内容存两份
# （favicon 必须在 frontend/public/ 下才会被 vite 打进产物，docs/ 不在服务目录里）。
# 不检查会怎样：以后改 logo 只改了一处，README 与页面标签上的图标不一致，没有任何地方会提醒。
if [ ! -f docs/img/logo.svg ] || [ ! -f frontend/public/favicon.svg ]; then
  bad "缺 docs/img/logo.svg 或 frontend/public/favicon.svg —— README 与页面图标会 404"
elif cmp -s docs/img/logo.svg frontend/public/favicon.svg; then
  note "7) logo：docs/img/logo.svg 与 frontend/public/favicon.svg 内容一致"
else
  bad "logo 两处副本不一致（README 与浏览器标签图标会不一样）。修：cp docs/img/logo.svg frontend/public/favicon.svg"
fi

# ── 8. 环境变量名：代码读的 == 文档写的 ──────────────────────────────────────
# 前缀规则：IWRT_ = 只服务 ImmortalWrt，OWRT_ = 只服务 OpenWrt，WRT_ = 两源公共。
# 为什么做成机器检查：这类漂移人眼看不出来 —— README 写 `WRT_DATA_DIR`、代码读 `IWRT_DATA_DIR`，
# 两边都"看着没错"，现象是照着文档填完 .env 毫无反应（服务默默用默认目录，构建历史像被清空了）。
# ① 读环境变量的地方只有 config.rs（其余模块拿 Config 的字段）。例外只有一个：单测里
#    BLESS=1 用来刷新 golden 文件，它是测试工具不是配置项。
#    不这样做会怎样：某个模块自己 env::var("IWRT_XXX")，README 的变量表就永远列不全它，
#    下面的对照也看不见它 —— 用户照文档配，配不出那个效果。
if stray=$(grep -rnE 'env::var|env::var_os|env_str\(' crates/server/src --include='*.rs' | grep -v 'src/config.rs' | grep -v 'env::var("BLESS")'); then
  bad "有模块在 config.rs 之外直接读环境变量（键名散进业务代码，下面的对照会漏掉它）："
  echo "$stray" | head -5
fi
code_keys=$(grep -oE '"(IWRT|OWRT|WRT)_[A-Z][A-Z0-9_]*"' crates/server/src/config.rs | tr -d '"' | sort -u)
n_key=0
for k in $code_keys; do
  n_key=$((n_key + 1))
  grep -q "\`$k\`\|^$k=" README.md .env.example \
    || bad "代码读 $k，但 README 变量表与 .env.example 里都没有 —— 外人无从知道这个键存在"
done
# 反方向：文档里写了、代码不读的键（RUST_LOG 由 tracing 读，TZ 给容器里其它程序，
# WRT_DATA_HOST / WRT_WEB_PORT 只给 compose 做变量替换，程序本来就不读）
for k in $(grep -oE '^(IWRT|OWRT|WRT)_[A-Z][A-Z0-9_]*=' .env.example | sed 's/=$//' | sort -u); do
  case "$k" in WRT_DATA_HOST|WRT_WEB_PORT) continue ;; esac
  echo "$code_keys" | grep -qx "$k" \
    || bad ".env.example 写了 $k，但 config.rs 不读它 —— 现象是「照文档填了却毫无效果」，而且没有任何提示"
done
note "8) 环境变量：config.rs 共读 $n_key 个键，README/.env.example 与代码两边名字一致（compose 专用的两个除外）"

# ── 9. 旧前缀名不许残留在"会被读的地方" ─────────────────────────────────────
# docs 里的历史叙述允许出现旧名（那是给人看的来历），代码、compose、镜像、前端与走查脚本里不行：
# 那里出现旧名就意味着真有个地方在读/写一个没人再维护的名字 —— 哨兵 token 只改一半的后果是
# 第三方包缓存恒判未命中（每次重下）、体检误报目录不可读。
# 白名单：IWRT_DOWNLOAD_BASE / IWRT_COMMON_PACKAGES 是合规的 ImmortalWrt 专属键；
# IWRT_ENV_LIST / IWRT_SORTED 是 e2e 里代表"ImmortalWrt 那份清单"的 JS 常量，不是标识符改名范围。
scan_dirs='crates/server/src crates/server/tests frontend/src frontend/e2e'
if hits=$(grep -rnE 'IWRT_[A-Z_]+|\.iwrt-' $scan_dirs compose.yaml Dockerfile .env.example --include='*.rs' --include='*.sh' --include='*.mjs' --include='*.ts' --include='*.tsx' --include='*.yaml' --include='Dockerfile' --include='.env.example' 2>/dev/null \
  | grep -vE 'IWRT_DOWNLOAD_BASE|IWRT_COMMON_PACKAGES|IWRT_ENV_LIST|IWRT_SORTED'); then
  bad "代码/部署文件里还有旧前缀名（IWRT_ 只该用于 ImmortalWrt 专属，两源公共的用 WRT_）："
  echo "$hits" | head -8
else
  note "9) 前缀：代码与部署文件里没有残留的旧前缀名（合规的 IWRT_DOWNLOAD_BASE / IWRT_COMMON_PACKAGES 除外）"
fi

echo
if [ "$fail" -eq 0 ]; then
  echo "✅ 一致性检查通过"
else
  echo "❌ $fail 项不一致，按上面的说明改完再跑"
fi
exit $fail
