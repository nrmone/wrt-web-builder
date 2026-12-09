# 前端（P3）

Vite + React + TypeScript + Tailwind v4 + 按需复制的 shadcn/ui 组件。

## 开发

```bash
# 终端 1：后端（默认 8080；SSH 连接与口令在 Web「设置」页填，存进数据目录的 app.db）
cargo run -p wrt-web-builder

# 终端 2：前端（5173，/api 由 vite 代理到 8080，见 vite.config.ts）
cd frontend && npm install && npm run dev
```

## 检查与验证

```bash
npm run build          # tsc -b + vite build（P4 内嵌的就是 dist/）
npm run lint           # oxlint
node e2e/01-scaffold.mjs   # 浏览器走查脚本，见 e2e/helpers.mjs
```

`e2e/*.mjs` 用容器里全局装的 playwright（脚本内部自己找全局模块路径），
因此前端依赖里没有测试框架；截图输出到 `e2e/shots/`（已 gitignore）。

## 约定

- 接口一律走 `src/api/client.ts`，失败统一抛 `ApiError`，**按 `code` 分支**，不按文案分支（`docs/api.md` §0）。
- 数据获取用 `src/lib/useApi.ts` 的 `useApi`，不引 TanStack Query（`docs/02` §1）。
- 组件源码来自 shadcn 官方仓库 `new-york-v4`（tag `shadcn@2.10.0`）；配色/圆角只改 `src/index.css` 的变量。
