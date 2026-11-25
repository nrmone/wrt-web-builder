# P1 后端接口说明（元数据 + 配方）

> 面向 P3 前端对接。所有样例都是 2026-11-24 用本机实例对真实官方站跑出来的结果，不是手写的理想格式。
> 代码位置：`crates/server/src/api/{meta.rs,recipes.rs}`。

## 0. 通用约定

- 监听地址默认 `0.0.0.0:8080`（`IWRT_LISTEN` 可改），无鉴权。
- 请求与响应一律 `application/json; charset=utf-8`。
- **时间戳一律 Unix 秒**（不是毫秒），字段名统一 `fetched_at` / `created_at` / `updated_at` / `last_used_at`。
- 坐标参数（`version` / `target` / `subtarget` / `profile` / `arch`）后端做白名单校验，含 `..`、`/`、空格等一律 400，不会拼进 URL 或 SQL。
- 成功响应**不套 `data` 外壳**，直接是资源对象；失败才用统一错误壳。
- 元数据是"缓存优先"：库里已有就不重抓。`snapshots` 默认 24 小时过期（`IWRT_SNAPSHOT_TTL_HOURS`），**正式版视为不变、不过期**，要强制重取用 `POST /api/refresh`。
- 未匹配的 `/api/**` 路径也返回 JSON 错误壳，不会返回 HTML，前端 `res.json()` 可以放心调。

### 错误壳

```json
{
  "error": {
    "code": "unknown_coordinate",
    "message": "24.10.7 下没有 ath79/nonsense，请重新选择 target / subtarget",
    "detail": null
  }
}
```

| code | HTTP | 含义 / 前端该怎么处理 |
| --- | --- | --- |
| `invalid_request` | 400 | 参数缺失、格式不对、spec 校验不过。`detail.errors[]` 里带 `field` 时按字段标红 |
| `unknown_coordinate` | 404 | 这个版本下没有该 target/subtarget/机型；或配方版本整系列已下架。让用户重选，不要重试 |
| `upstream_not_found` | 502 | 官方站没有这个文件。可能是官方改了目录结构 |
| `upstream_unreachable` | 502 | 连不上官方站。**保留上次数据继续用**，页面显示"数据可能过期"，不要清空表单 |
| `upstream_parse_error` | 502 | 官方格式变了，解析失败。`detail` 里带出问题的 feed |
| `recipe_not_found` | 404 | 配方 id 不存在（已删除） |
| `recipe_name_conflict` | 409 | 配方重名。`detail.existing_id` 给"是否覆盖"对话框用 |
| `not_indexed` | 409 | 该 (version, arch) 的包索引还没建。**P1 不会返回这个码**（搜包时会自动建索引），预留给 P2 提交构建时的快检 |
| `internal_error` | 500 | 兜底 |

## 1. 健康检查

`GET /api/health`

```json
{ "ok": true, "part": "P1-元数据层", "service": "immortalwrt-web-builder", "time": 1795541478 }
```

## 2. 版本

### `GET /api/versions`

下拉数据，**最多 3 条**：`snapshots` + 最新两个系列的最新补丁版。官方 `25.12-SNAPSHOT`、`24.10.7-rc1`、`faillogs-24.10`、`packages-25.12` 这类目录一律不出现（`snapshots` 只指官方根目录那份 master 开发线）。

```json
{
  "count": 3,
  "versions": [
    {
      "base_url": "https://downloads.immortalwrt.org/snapshots",
      "channel": "snapshots",
      "display": "snapshots（master 开发主线）",
      "fetched_at": 1795540763,
      "series": null,
      "version_number": "snapshots"
    }
  ]
}
```

- `version_number`：提交构建/存配方要用的值。
- `display`：直接给下拉框显示的文案。
- `series`：`snapshots` 为 `null`；正式版是 `24.10` 这种，**保留前导零**（`23.05` 不会变成 `23.5`）。
- 切换版本后必须清空下游（target/subtarget/机型/可选包），否则会把上一个版本的坐标提交上去。

### `POST /api/refresh?scope=versions|targets&version=`

- `scope=versions`（默认）：重抓版本列表，返回 `{refreshed, count, versions[]}`。
- `scope=targets&version=24.10.7`：重抓该版本 target/subtarget，返回 `{refreshed, version, subtarget_count}`（实测 24.10.7 = 90 个 subtarget）。
- 同一时刻只允许一个刷新在跑，重复触发返回 409 `invalid_request`（"已有一次刷新在跑，稍后再试"）。

## 3. Target / Subtarget

### `GET /api/targets?version=24.10.7`

```json
{
  "version": "24.10.7",
  "targets": [ { "target": "apm821xx", "subtarget_count": 2 } ]
}
```

### `GET /api/subtargets?version=24.10.7&target=ath79`

```json
{
  "version": "24.10.7",
  "target": "ath79",
  "subtargets": [
    { "subtarget": "generic", "arch_packages": "mips_24kc", "profile_count": 360, "fetched_at": 1795540973 }
  ]
}
```

`arch_packages` 直接来自官方 `profiles.json`，**不是**按版本号猜的；`profile_count` 为该子目标机型数（未抓过为 `null`）。

## 4. 机型

三个入口共用同一份数据，前端只要维护一个 `selected` 状态。

### `GET /api/devices?version=&target=&subtarget=&vendor=&q=&limit=`

- 三级级联：给 `target` + `subtarget`。
- 按厂商：给 `vendor`（跨 target，大小写不敏感）。
- 关键字：给 `q`，匹配 profile_key / model / vendor / 官方 supported_devices 别名。例：`q=carambola` → `8dev_carambola2`、`8dev_carambola3`；`q=c7-v2` → `tplink_archer-c7-v2`。
- `limit` 默认 50，上限 1000。

```json
{
  "version": "24.10.7",
  "devices": [
    {
      "target": "ath79", "subtarget": "generic", "profile_key": "8dev_carambola2",
      "model": "Carambola2", "vendor": "8devices", "arch_packages": "mips_24kc"
    }
  ],
  "returned": 1,
  "total": 360,
  "limit": 1,
  "has_more": true,
  "scope_ensured": true,
  "coverage": { "subtargets_with_profiles": 90, "subtargets_total": 90 }
}
```

- **`total` 是过滤后的总数**，`devices` 只是本页；`has_more=true` 时要提示"请缩窄关键字"，别让用户以为只有这些。
- 首次查某个 subtarget 会现抓它的 `profiles.json`（几百 KB），**首次响应可能几秒**，之后走缓存。
- 查询不存在的 target/subtarget 返回 404 `unknown_coordinate`，不是空列表——这样前端能区分"这个子目标真没机型"和"参数传错了"。

### `GET /api/device?version=&target=&subtarget=&profile=`

单机型完整信息（选完机型后立刻拉这个）：

```json
{
  "version": "24.10.7", "target": "ath79", "subtarget": "generic", "profile_key": "8dev_carambola2",
  "model": "Carambola2", "vendor": "8devices",
  "arch_packages": "mips_24kc",
  "images": [
    { "type": "kernel", "filesystem": "initramfs", "sha256": "b7365aca…" }
  ],
  "default_packages": ["base-files", "… 共 38 项"],
  "device_packages": ["kmod-usb-chipidea2"],
  "factory_packages": [ { "name": "base-files", "source": "image_default" } ],
  "factory_package_count": 39,
  "supported_devices": [],
  "image_prefix": "…",
  "file_size_limits": {},
  "source_version_number": "24.10.7",
  "profiles_fetched_at": 1795540973
}
```

- `factory_packages` 是给"出厂包灰显、不可取消"用的：`source = image_default`（镜像默认，此例 38 个）或 `device`（机型专属，此例 1 个）。
- `images[]` 是官方声明的产物清单（P2 的产物列表要和它对上）。

## 5. 可选包

### `GET /api/packages/search?version=&target=&subtarget=&q=&limit=`

候选包**严格绑定 version + 机型 arch**（由 `profiles.json` 的 `arch_packages` 决定）。只返回包名 + 版本 + feed（**按需求不给描述**）。出厂包会被自动剔除：例如 24.10.7/ath79 的 `wpad-openssl` 属出厂包，不会出现在候选里。

```json
{
  "version": "24.10.7", "arch": "mips_24kc", "query": "wpad",
  "matched_total": 12,
  "packages": [ { "feed": "base", "name": "wpad", "version": "2024.09.15~5ace39b0-r3" } ]
}
```

- **首次查某个 (version, arch) 会下载该 arch 全部 feed 的索引（实测 9843 个包、5 个 feed，可能几十秒）**。建议进入机型选择页后就后台调 `POST /api/packages/index`，或者在搜索框转圈时提示"首次建立包索引中"。
- 同一 `q` 换版本会拿到不同版本串（24.10.7 → `2024.09.15~…-r3`；25.12.2 → `2025.08.26~…-r6`），因为 24.10.x 是 ipk/opkg 索引、25.12.x 是 apk 索引，后端两种格式都能读。

### `POST /api/packages/index?version=&arch=&force=1`

预热包索引。命中缓存时很快：

```json
{ "cached": true, "count": 9843 }
```

`arch` 从 `/api/subtargets` 或 `/api/device` 拿，前端不要自己拼。

## 6. 元数据状态

### `GET /api/meta-status?version=24.10.7`

排障/进度显示用。

```json
{
  "coverage": { "subtargets_total": 90, "subtargets_with_profiles": 90 },
  "entries": [
    { "kind": "pkgindex:mips_24kc", "updated_at": 1795540361,
      "data": { "count": 9843, "feeds": ["base", "…"], "failed": 0, "fetched_at": 1795540361 } }
  ]
}
```

`coverage` 说明：分母是该版本的 subtarget 数，分子是"机型数据已就绪"的数量。官方有 8 个子目标（`malta/*`、`lantiq/ase` 等）**不发布 `profiles.json`**，后端把它们记为"已处理（无机型）"并计入分子，所以 `complete` 能为 `true`。

### `POST /api/prefetch?version=`（后台任务）

补齐该版本全部子目标的机型数据（"按厂商选机型"入口需要跨 target 的厂商列表时才需要）。立即返回：

```json
{ "started": true, "version": "24.10.7", "hint": "后台执行中；进度看 GET /api/meta-status?version=<同值>" }
```

- 已在跑时返回 409。
- 已缓存的子目标直接跳过：24.10.7 全量预取，冷启动约 40 秒，再跑一次约 5 秒。
- 完成结果在日志里：`{"done":82,"empty":["malta/be","…"],"failed":[]}`。

### `GET /api/vendors?version=`

厂商列表（跨 target 汇总）+ 覆盖度：

```json
{
  "version": "24.10.7", "count": 339,
  "vendors": [ { "vendor": "7Links", "device_count": 2 } ],
  "coverage": { "subtargets_with_profiles": 90, "subtargets_total": 90, "complete": true },
  "hint": null
}
```

覆盖不完整时 `complete=false` 且 `hint` 给出提示文案 —— **这个提示要显示出来**，否则用户会以为厂商只有这么几家。

## 7. 构建配方

`spec` 结构与 P2 提交构建时提交的 `BuildSpec` **完全一致**（同一份 JSON，两处复用）。

### spec 字段

```json
{
  "version": "24.10.7", "target": "ath79", "subtarget": "generic", "profile_key": "8dev_carambola2",
  "packages": ["curl"],
  "thirdparty": [ { "name": "我的包", "url": "https://…/a.ipk", "note": "" } ],
  "pppoe": { "enabled": false, "username": "", "password": "" },
  "lan_ip": "192.168.1.1",
  "hostname": "",
  "wifi": { "ssid": "", "key": "" },
  "root_password": "",
  "ipv6": true
}
```

默认值：PPPoE 关闭、LAN `192.168.1.1`、root 密码空、SSID/密钥空、hostname 空、IPv6 开启。字段缺省即按这些默认（前端可以只送用户改过的字段）。

> **重要：配方里不保存任何密码。** 存的时候 `pppoe.password`、`wifi.key`、`root_password` 会被清空，后端只在 `secret_flags` 里记"原本填过哪些"。所有读取配方的接口都不可能返回明文密码。

### `POST /api/recipes` — 存配方

请求体：`{ "name": "…", "note": "…", "spec": {…}, "overwrite": false }`

```json
{
  "id": "fe72038d-…", "name": "文档示例", "note": "docs/api.md 用",
  "version": "24.10.6", "target": "ath79", "subtarget": "generic", "profile_key": "8dev_carambola2",
  "spec": { "…": "已脱敏的 spec：pppoe.password / wifi.key / root_password 都是空串" },
  "secret_flags": { "pppoe_password": true, "root_password": true, "wifi_key": true },
  "created_at": 1795541494, "updated_at": 1795541494, "last_used_at": null
}
```

- spec 本身有错（`check()` 不过）→ 400，`detail.errors[]` 一次列全所有问题，前端可同时标红多个输入框。
- 重名 → 409 `{code:"recipe_name_conflict", detail:{existing_id}}`；确认后带 `overwrite=true` 重发即为更新，**id 不变**。

### 其余配方接口

| 方法路径 | 说明 |
| --- | --- |
| `GET /api/recipes` | 列表，按 `last_used_at` 倒序；`{recipes[], count}` |
| `GET /api/recipes/{id}` | 单条；不存在 404 `recipe_not_found` |
| `PUT /api/recipes/{id}` | 局部更新：`{name?, note?, spec?}`；没传的字段保持不变 |
| `DELETE /api/recipes/{id}` | 返回 `{"deleted": "<id>"}` |
| `POST /api/recipes/{id}/apply` | 套用，见下 |

### `POST /api/recipes/{id}/apply`

存配方时的官方数据可能已经变了（补丁版顶替、机型改名、包下架），所以套用时逐项复核，**不要让用户套用到一半点构建才发现坏了**。

```json
{
  "recipe_id": "fe72038d-…",
  "name": "文档示例",
  "resolved_version": "24.10.7",
  "spec": { "version": "24.10.7", "…": "已经按复核结果改好的 spec，直接灌表单" },
  "missing": { "scope": null, "profile": null, "packages": ["no-such-pkg-zz"] },
  "warnings": [
    { "code": "version_upgraded", "field": "version",
      "message": "配方里的 24.10.6 已不在版本下拉里，已自动改用同系列最新的 24.10.7；机型与包清单可能有变化，请复查" },
    { "code": "packages_missing", "field": "packages",
      "message": "这些可选包在 24.10.7/mips_24kc 里已经不存在：no-such-pkg-zz" },
    { "code": "secrets_not_stored", "field": "secrets",
      "message": "配方不保存密码，请重新填写：pppoe.password, wifi.key, root_password" }
  ],
  "spec_check": { "errors": [], "warnings": [ { "code": "open_network", "field": "wifi.key", "message": "…" } ] }
}
```

- `warnings[].code` 目前会出现：`version_upgraded`、`scope_missing`、`profile_missing`、`packages_missing`、`packages_not_checked`（索引没建好、未能校验）、`secrets_not_stored`。
- `missing` 给的是"具体哪些东西没了"：`scope` 为 `{target, subtarget}`、`profile` 为 profile_key 字符串、`packages` 为数组。前端按 `field` 定位到对应控件。
- 整系列被淘汰（例：`23.05.7`）时 **apply 直接 404 `unknown_coordinate`**，表单不回填，让用户重选版本。
- apply 成功会更新该配方的 `last_used_at`。

## 8. 前端对接注意

1. 三个机型入口（级联 / 厂商 / 关键字）写同一个 `selected`；切版本时清空 target/subtarget/机型/包/索引状态。
2. 首次抓包索引很慢，搜索框要有 loading 与"首次建立索引"文案，别当成卡死。
3. `upstream_unreachable` 时保留已填内容 + 显示"数据可能过期"，**绝不要清空表单**。
4. 配方面板要显示"本配方不含密码"的补填提示（来自 `warnings` 里的 `secrets_not_stored`）。
5. 可选包下拉只放 `name + version`；`kmod-*` 之类的包在前端可以额外提示"内核模块需与内核版本匹配"。
6. `total` / `has_more` 用来做"结果被截断"提示，`limit` 最大 1000。
