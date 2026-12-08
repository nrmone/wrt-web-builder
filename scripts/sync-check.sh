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
# docs/0x、plans/、PLAN.md 这些路径在这个仓库里点不开。断链能一直活着的原因很实际：
# 维护者本地那份还在，跑起来一切正常，只有读代码的人被支到一个不存在的地方。
if hits=$(grep -rnE 'docs/0[1345]|\(plans/|\[PLAN\.md\]' --include='*.rs' --include='*.ts' --include='*.tsx' --include='*.md' --include='*.mjs' --include='Dockerfile' --include='*.yaml' . 2>/dev/null | grep -v -e '^./dev-docs/' -e '^./scripts/sync-check.sh:'); then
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

echo
if [ "$fail" -eq 0 ]; then
  echo "✅ 一致性检查通过"
else
  echo "❌ $fail 项不一致，按上面的说明改完再跑"
fi
exit $fail
