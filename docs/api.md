# 后端接口说明（P1 元数据 + 配方 / P2 构建）

> 面向 P3 前端对接。所有样例都是真跑出来的结果，不是手写的理想格式（P1：2026-11-24 对真实官方站；P2 起：2026-11-25 对真实构建机 `builder.example:2223`）。
> 代码位置：`crates/server/src/api/{meta.rs,recipes.rs,envcheck.rs}`。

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
{ "ok": true, "part": "P1-元数据层 + P2-构建引擎", "service": "immortalwrt-web-builder", "time": 1795541478 }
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


---

# P2 新增接口

## 9. 构建机体检 `GET /api/env-check`

**用途**：把"构建一定会失败的前提条件"一次问清。构建流程在第一个阶段也会跑同一套检查，
所以页面上这个按钮和构建开头的日志内容是一致的。

- 代码：`crates/server/src/api/envcheck.rs`（handler）+ `crates/server/src/build/envcheck.rs`（检查项与文案）
- **永远返回 200**，体检没过也是数据（`ok=false`），不是 HTTP 错误
- 已经有一次体检在跑 → `409 invalid_request`（"已有一次体检在跑，请等它结束"）
- 实测耗时：全绿 1.9s；SSH 不通 0.003s（后面的项直接 `skipped`，不会白等 8 次超时）

### 真实响应（构建机正常，2026-11-25）

```json
{
  "ok": true,
  "checked_at": 1795570000,
  "duration_ms": 1912,
  "builder": "builder@builder.example:2223",
  "workdir": "/opt/wrtbuilder",
  "summary": { "ok": 8, "fixed": 0, "warn": 0, "error": 0, "info": 1, "skipped": 0 },
  "items": [
    { "key": "ssh",             "title": "SSH 可连接并通过密码认证",        "status": "ok",   "code": null, "detail": "已连上 builder.example:2223", "fix": null },
    { "key": "outbound",        "title": "构建机能访问官方下载站",          "status": "ok",   "code": null, "detail": "https://downloads.immortalwrt.org/releases/ 可达（HTTP 200）", "fix": null },
    { "key": "toolchain_tools", "title": "curl 与 CA 证书",         "status": "ok",   "code": null, "detail": "curl 在 PATH，/etc/ssl/certs/ca-certificates.crt 可读", "fix": null },
    { "key": "arch",            "title": "构建机架构是 x86_64",            "status": "ok",   "code": null, "detail": "x86_64", "fix": null },
    { "key": "disk",            "title": "工作区磁盘空间",                 "status": "ok",   "code": null, "detail": "/opt/wrtbuilder 剩余 1.7 TB（解压 ImageBuilder 约需 1.4 GB，构建再吃约 1 GB）", "fix": null },
    { "key": "zstd",            "title": "zstd（解压 ImageBuilder 必需）", "status": "ok",   "code": null, "detail": "已安装", "fix": null },
    { "key": "tools",           "title": "make/flock/tar/sha256sum 等构建依赖", "status": "ok", "code": null, "detail": "make flock tar sha256sum file openssl 全在", "fix": null },
    { "key": "workdir",         "title": "工作目录可写",                   "status": "ok",   "code": null, "detail": "/opt/wrtbuilder 可写（属主 builder）", "fix": null },
    { "key": "cache",           "title": "ImageBuilder 缓存与上次残留",     "status": "info", "code": null, "detail": "ImageBuilder 缓存 2 个已解压组合（含 2 个下载包，共 2.8 GB）", "fix": null }
  ]
}
```

### `items[].status`

| status | 含义 | 前端怎么处理 |
| --- | --- | --- |
| `ok` | 通过 | 绿 |
| `fixed` | 本来不满足，**体检已经自动修好**（目前只有 zstd 会走到这里） | 黄，把 `detail` 原样显示出来，让用户知道我们在他机器上装了东西 |
| `warn` | 不挡构建，但该知道 | 黄 |
| `error` | 会让构建失败 | 红；`ok=false` 时禁用"开始构建"按钮 |
| `info` | 纯信息（缓存占用、残留） | 灰 |
| `skipped` | 前面的硬性项失败，没跑 | 灰，不用逐条显示原因 |

### `items[].code`（按它分支，不要按文案分支）

| code | status | 现象 | 前端建议文案方向 |
| --- | --- | --- | --- |
| `ssh_connect_failed` | error | 端口没人监听 / 地址不可达 | "构建机没起或端口映射不对"，`fix` 里给了 `nc -zv` 这类查法 |
| `ssh_auth_failed` | error | 连上了但口令被拒 | "口令不对"，**不要**让用户去查网络 |
| `ssh_timeout` | error | TCP 连上但握手/执行超时 | "防火墙只放行了一半，或构建机负载过高" |
| `no_outbound` | error | 构建机访问不了下载站 | `detail` 已按 curl 退出码分开写：`6`=解析不了域名、`7`=连不上、`28`=超时、`35`=TLS 被中间设备断开、`60`=证书链、`22`=HTTP 错误 |
| `missing_curl_or_ca` | error | 没有 curl 或缺 CA 证书 | 给 `sudo apt-get install -y ca-certificates curl` |
| `wrong_arch` | error | 不是 x86_64 | 换构建机（官方只有 Linux-x86_64 的 ImageBuilder） |
| `disk_too_low` | error | 可用 < 5 GB | 清 `builds/` 与旧 `ib/` 组合 |
| `disk_tight` | warn | 可用 5~10 GB | "能跑，但同盘再放第二个组合可能中途爆盘" |
| `zstd_install_failed` | error | 自动安装 zstd 失败 | 给 `sudo apt-get update && sudo apt-get install -y zstd`（顺序不能反，见 `内部设计记录 04` §4.3 ①） |
| `missing_tool` | error | 缺 make/flock/tar/sha256sum | 给整条 `apt-get install -y …` |
| `missing_optional_tool` | warn | 缺 file / openssl | 说明缺 openssl 时 root 密码改走设备端设置 |
| `workdir_not_writable` | error | 工作目录建不出文件 | `chown` 或改 `IWRT_SSH_WORKDIR` |
| `check_failed` | warn | 探测命令本身没跑成 | 只显示 `detail`，不猜原因 |

### 两个失败样例（实测）

端口写错（`IWRT_SSH_PORT=2224`，该端口无监听）：

```json
{ "ok": false, "summary": { "ok": 0, "error": 1, "skipped": 8, "…": 0 },
  "items": [ { "key": "ssh", "status": "error", "code": "ssh_connect_failed",
    "detail": "连不上构建机 builder.example:2224：端口无人监听（Connection refused）：构建机没起、端口写错，或容器没映射这个端口",
    "fix": "检查构建机是否在跑、builder.example:2224 端口是否映射对（docker compose ps / nc -zv）" } ] }
```

口令写错：

```json
{ "ok": false,
  "items": [ { "key": "ssh", "status": "error", "code": "ssh_auth_failed",
    "detail": "构建机认证失败（用户 builder）：服务器拒绝了这个口令（口令不对，或该账号不允许密码登录）",
    "fix": "确认 IWRT_SSH_PASSWORD 是否与构建机 builder.example:2223 上 builder 账号的口令一致。容器重建后口令会回到 compose 的 .env 值" } ] }
```

这两条是刻意做成长的不一样的：**看到 `ssh_connect_failed` 去查网络和端口，看到 `ssh_auth_failed` 才去查口令**，混成一个"SSH 连接失败"就只能瞎试。

### 前端对接注意（P2 部分）

1. `ok === false` 时禁用"开始构建"；`warn` 只提示不禁用。
2. `fixed` 必须显示（我们真的会往构建机上装 `zstd`，瞒着用户不合适）。
3. 体检按钮要点一次就出结果，别做轮询；构建开始后的检查由流水线发事件，不重复调这个接口。

---

# P2 新增接口（续）

## 10. 构建日志 `GET /api/builds/{id}/events`（SSE）

一条长连接把构建日志推到底。**没有开始构建的接口也在这个路径族下，见 §11（task-2.7）。**

### 请求

| 位置 | 名称 | 说明 |
|---|---|---|
| path | `id` | 构建 id |
| header | `Last-Event-ID` | 浏览器 `EventSource` 断线重连时自动带上；值就是上一帧的 `id:`。服务端从 `build_events` 里取 `seq > 它` 的行补发 |
| query | `from` | 与 `Last-Event-ID` 等价的**人工排查入口**（`curl` 不能自动带头）。非法值按 `0`（从头）处理，不报 400 |

响应头：`Content-Type: text/event-stream`、`Cache-Control: no-cache`（没有后者时 nginx/traefik 会把响应攒到缓冲区满才吐，日志就变成"一段一段"的）。

### 帧格式（真实形态，由 `tests/sse_http.rs` 逐条断言）

```text
data: {"seq":1,"ts":1795576944,"level":"info","stage":"工具链","line":"ImageBuilder 已就绪（复用缓存）"}
id: 1
retry:2000

data: {"seq":2,"ts":1795576945,"level":"info","stage":"make image","line":"…","progress":{"done":62914560,"total":125829120,"bytes_per_sec":8388608,"what":"下载 ImageBuilder"}}
id: 2

event: done
data: {"build_id":"b20261125-013712-0a1b2c","status":"succeeded"}

```

- 每帧一个 `id:` = `build_events.seq`（同一次构建内从 1 连续递增，**不落库的进度帧也占号**）。
- `retry:2000` 只在首帧发一次：断线后浏览器 2 s 重连。
- `level` ∈ `info` / `warn` / `error`；`stage` 是当前阶段名（工具链 / 配置注入 / 第三方包 / make image / 产物 / 清理）。
- 告警行文本前缀带固定 code，形如 `[factory_packages_missing] …`，纯文本回看也能定位规则。
- `progress` 只在下载/回传这类有字节量的事件上出现，字段是**字节**；`total` 未知时省略该字段。
- **`event: done` 一定会发**（流末尾，独立一帧）。前端收到它就该 `es.close()` 并再拉一次 `/api/builds/{id}` 拿最终状态 —— 不发这帧，浏览器会以为连接意外断开，每隔 `retry` 毫秒重连一次，永远停不下来。
- 空闲每 15 s 发一行 SSE 注释（`:…`）作心跳：`make image` 偶尔会安静一两分钟（解压大 tar），没有心跳的话中间的代理会掐连接，浏览器就开始疯狂重连。

### 错误

| HTTP | `error.code` | 什么情况 |
|---|---|---|
| 404 | `build_not_found` | id 不存在。刻意**不给空流**：空流在浏览器里分不清是"id 打错"还是"这个构建确实还没日志" |

实测（构建尚未落库时）：

```console
$ curl -s -i http://127.0.0.1:18777/api/builds/nope/events | head -1
HTTP/1.1 404 Not Found
$ curl -s http://127.0.0.1:18777/api/builds/nope/events
{"error":{"code":"build_not_found","detail":null,"message":"没有 id 为 nope 的构建"}}
```

人工从头看某个构建的日志：

```console
$ curl -N -s "http://127.0.0.1:8080/api/builds/<id>/events"
$ curl -N -s "http://127.0.0.1:8080/api/builds/<id>/events?from=120"   # 只看第 120 条之后
```

### 前端对接注意

1. 用原生 `EventSource` 即可，不要自己 fetch 流：重连与 `Last-Event-ID` 它都替你处理好了。
2. 补发靠 seq 去重，**不要**假设"实时帧一定接在历史帧后面且不重叠"：服务端是先订阅、再查库，中间重叠的那几条按 `seq <= 已显示最大值` 丢掉。
3. 进度条读 `progress`（字节），文案用 `line`（已是"60.0 MB / 120.1 MB（50%，8.0 MB/s）"这种人话）。实时帧一条不少，但库里只留每 5% 一个拐点 —— 所以**回看历史日志时进度行比现场少**，这是设计，不是丢日志。
4. 日志里的口令一律是 `***`（含 URL 里的 `user:***@host`）。前端不要尝试"还原"或再打码，直接原样显示。
5. 断线重连后如果发现 `seq` 不连续（正常不会），提示用户刷新页面而不是静默接着显示。

---

# P2 新增接口（续 2）· 构建

> 这一节是 task-2.7 的落地。四个接口：发起、列表、详情、下载产物；日志在 §10。
> 全部由 `crates/server/tests/builds_http.rs` 起真服务逐条断言（含"库里不许有明文口令"）。

## 11. 发起构建 `POST /api/builds`

请求体就是 §7 那份 spec，字段完全一样 —— 配方可复用，所以**没有第二套字段**。

```console
$ curl -s -X POST http://127.0.0.1:8080/api/builds -H 'Content-Type: application/json' -d '{
  "version": "24.10.7", "target": "ath79", "subtarget": "generic", "profile_key": "8dev_carambola2",
  "hostname": "gw-home", "lan_ip": "192.168.1.50",
  "pppoe": {"enabled": true, "username": "isp-user", "password": "ppp$ecret"},
  "wifi":  {"ssid": "HomeAP", "key": "wifiK3y!"},
  "root_password": "Adm$in'"'"'Pw`1",
  "packages": ["curl"],
  "thirdparty": [{"url": "https://repo.example.com/mytool_1.0_mips_24kc.ipk"}]
}'
```

### 201 响应

```json
{
  "id": "b20261125-043712-a1b2c3",
  "status": "queued",
  "queue_pos": 1,
  "created_at": 1795581420,
  "secret_flags": { "pppoe_password": true, "wifi_key": true, "root_password": true },
  "warnings": [],
  "log_url": "/api/builds/b20261125-043712-a1b2c3/events"
}
```

| 字段 | 说明 |
|---|---|
| `id` | 构建 id，格式固定 `b<yyyyMMdd>-<HHmmss>-<6 位十六进制>`（如 `b20261125-183411-fc9f4c`，长 23）。日期在前是为了人工翻产物目录时按时间排序直观，后缀防同秒撞车。后面 SSE、详情、下载全用它；**要拼正则的话只校验这个形状，别假设中间有 `2026-11-25` 这种带横杠的日期** |
| `status` | 只能是 `queued`。真跑起来之后的状态变化去详情/列表看 |
| `queue_pos` | 入队序号（单调递增，可能不连续）。给人看的第几名用 `queue_position` |
| `secret_flags` | **三类口令填没填过**的标记。因为库里不存口令，前端要显示"root 口令：已设置（不保存）"只能靠它 |
| `warnings` | 不拦但有风险的事项，见下表。`[{field, code, message}]` |
| `log_url` | 直接给 `EventSource` 用的相对路径 |

拿到 201 之后**必须马上开 `log_url`**：日志是唯一能看懂构建在干什么的东西，而且构建结束一段时间后事件仍可从库里补发（§10）。

### 错误

| HTTP | `error.code` | 什么情况 | 前端该怎么办 |
|---|---|---|---|
| 400 | `invalid_request` | 校验没过。`detail.errors[]` 是按字段的问题清单（`{field, code, message}`），`detail.warnings[]` 一并给出 | 逐字段标红，`message` 已是要素级中文，直接显示 |
| 404 | `unknown_coordinate` | 官方元数据里没有这个机型 | 提示"先刷新该版本的机型列表"（§4），不要重试 |

校验相关的 `errors[].code`（构建这条路径上会撞到的）：

| code | 意思 | 为什么值得单独拦 |
|---|---|---|
| `required` / `invalid_version` | 坐标缺失 / 版本号不是官方格式 | 拼错的版本号会让后面的 `sha256sums` 404，报错离根因更远 |
| `package_starts_with_dash` | 可选包名以 `-` 开头 | ImageBuilder 的 `PACKAGES` 语法里 `-包名` 表示**把这个包从固件里删掉**。写成 `-curl` 的现象是"构建成功但固件里没有 curl"，属于最难查的那类，所以当场拒 |
| `package_name_has_space` | 一个包里写了空格（`"curl htop"`） | `PACKAGES` 是空白分隔的，一条里塞两个名字会被拆开，用户以为只装了一个 |
| `newline_in_value` | 口令/SSID 里有换行 | 换行会把一行 uci 命令劈成两条，第二条是垃圾命令；这种值也没法安全引起来 |

`warnings[].code`：

| code | 意思 |
|---|---|
| `packages_not_in_official_index` | 可选包在官方包索引里找不到。**不硬拦**：它很可能来自你自己的第三方仓库（`thirdparty` 字段），只是我们无从证明 |
| `package_index_unavailable` | 这个 (版本, arch) 的包索引还没建，包名没校验过。不建索引也能构建，代价是包名写错要等到 `make image` 才知道（§5 可以主动建） |
| `open_network` | WiFi 填了 SSID 但密钥为空 → 开放网络 |

### 三类口令到底去了哪（前端要能说清楚）

1. **明文只活在进程内存里**：`POST` 成功后放进一张按 build id 索引的口令表，构建开始时取走一次，构建结束（成功或失败）立刻删。
2. **库里那三份是空的**：`builds.spec_json` 里 `pppoe.password` / `wifi.key` / `root_password` 恒为 `""`；`builds.root_pw_hash` 只有 sha512-crypt 哈希（`$6$…`），是构建机上 `openssl passwd -6` 算出来的，服务端从没见过哈希以外的派生物。
3. 所以**详情页回填不了口令**，这是刻意的。UI 上应该显示"已设置（不保存）"（读 `secret_flags`），点"另存为配方/重新构建"时要求用户重填。
4. **排队期间服务重启**：口令表跟着进程没了，这条构建会以 `secrets_lost` 失败，文案直接说"口令不在内存里了，请重新提交"。为什么不做成"照常构建"：那会做出一块**没有 root 密码**的固件，而且没人知道。

## 12. 构建列表 `GET /api/builds?limit=50`

`limit` 默认 50，最大 500。按创建时间倒序。

```json
{
  "count": 2,
  "builds": [
    {
      "id": "b20261125-043712-a1b2c3", "status": "succeeded", "stage": "",
      "version": "24.10.7", "target": "ath79", "subtarget": "generic", "profile_key": "8dev_carambola2",
      "created_at": 1795581420, "started_at": 1795581422, "finished_at": 1795581510,
      "err_code": null, "err_text": null,
      "queue_pos": 1, "queue_position": null,
      "artifacts_kept": true, "artifact_count": 2,
      "duration_secs": 88, "first_boot_install": false,
      "warning_codes": [{"code": "ib_does_not_produce", "level": "warn"}]
    }
  ],
  "queue": {
    "running": { "id": "b20261125-044011-x1y2z3", "stage": "make image", "started_at": 1795581600 },
    "queued": [ { "id": "b20261125-044133-q4w5e6", "queue_pos": 2 } ]
  }
}
```

| 字段 | 说明 |
|---|---|
| `status` | `queued` / `running` / `succeeded` / `failed` / `interrupted` |
| `stage` | 当前阶段名（`running` 时非空，其它时候是空串）。阶段名见 §10 |
| `queue_position` | 只有 `queued` 才有值：把 `queued` 那批按 `queue_pos` 排出来的名次（1 起）。**现算不写回**，所以同一条构建前后两次问可能变化 —— 这正是你要的语义 |
| `artifacts_kept` | `false` 表示产物文件已按保留策略删掉（记录、日志、sha256 都还在）。列表里就该显示"产物已清理" |
| `artifact_count` | `present=1` 的产物个数，用来判断"能不能下载" |
| `duration_secs` | 来自构建摘要；没跑完的构建是 `null` |
| `first_boot_install` | `true` = 第三方包走"首次开机安装"（构建期没校验装得上），详见 §13 的 `summary` |
| `queue.running` / `queue.queued` | 同一份队列快照，页头上"正在构建 X，后面还排着 N 个"直接用它，不用自己扫列表 |

**串行**：`running` 最多一条。两条 `make image` 共用一份 ImageBuilder 会互相污染（A 上传的 ipk 会混进 B 的固件），所以队列一次只放一个 —— 排队不是限流，是正确性要求。

## 13. 构建详情 `GET /api/builds/{id}`

```json
{
  "id": "b20261125-043712-a1b2c3", "status": "succeeded", "stage": "",
  "version": "24.10.7", "target": "ath79", "subtarget": "generic", "profile_key": "8dev_carambola2",
  "created_at": 1795581420, "started_at": 1795581422, "finished_at": 1795581510,
  "queue_pos": 1, "queue_position": null,
  "err_code": null, "err_text": null,
  "spec": { "...": "脱敏后的 spec，三类口令是空串" },
  "secret_flags": { "pppoe_password": true, "wifi_key": true, "root_password": true },
  "root_pw_hash_set": true,
  "artifacts": [
    { "name": "immortalwrt-24.10.7-ath79-generic-8dev_carambola2-squashfs-sysupgrade.bin",
      "kind": "sysupgrade", "filesystem": "squashfs", "size": 8126464,
      "sha256": "…64 位…", "present": true, "origin": "build", "built_here": true,
      "url": "/api/builds/…/artifacts/…" },
    { "name": "immortalwrt-24.10.7-ath79-generic-8dev_carambola2-initramfs-kernel.bin",
      "kind": "kernel", "filesystem": "initramfs", "size": 8446979,
      "sha256": "b7365aca…75fef", "present": true, "origin": "official", "built_here": false,
      "url": "/api/builds/…/artifacts/…" }
  ],
  "artifacts_kept": true,
  "event_count": 214,
  "summary": {
    "duration_secs": 88,
    "ib": { "key": "24.10.7-ath79-generic", "reused": true },
    "overlay_sections": ["hostname", "lan_ip", "pppoe", "ipv6_off", "wifi", "root_password"],
    "root_password_set": true,
    "packages_requested": ["curl"],
    "thirdparty_packages": ["mytool"],
    "manifest_packages": 214,
    "artifacts": [ { "name": "…", "kind": "sysupgrade", "size": 8126464, "sha256": "…" } ],
    "missing_official_images": ["immortalwrt-…-initramfs-kernel.bin"],
    "official_reference_artifacts": ["immortalwrt-…-initramfs-kernel.bin"],
    "first_boot_install": false,
    "artifacts_pruned": ["b20261124-221005-9f8e7d"],
    "ib_evicted": ["23.05.5-x86-64"],
    "warnings": [ { "code": "ib_does_not_produce", "level": "warn" } ]
  },
  "log_url": "/api/builds/…/events"
}
```

| 字段 | 说明 |
|---|---|
| `err_text` | 失败详情。`make image` 失败时是**三段式**：`{阶段} 失败（退出码 N）` / `执行的命令：…` / `第一条报错：…`。直接 `<pre>` 显示，不要折行 |
| `spec` | 脱敏后的配置，可以直接回填表单（除了三类口令） |
| `root_pw_hash_set` | 构建机上算过 root 哈希没有。排队中的构建是 `false`（还没算），别当成"没设密码" |
| `artifacts[].present` | 只有 `true` 的才能下载；`false` 的下载接口回 409 |
| `artifacts[].kind` | `sysupgrade` / `factory` / `kernel` / `manifest` / `other`，用来分图标。`manifest` 是 ImageBuilder 生成的包清单（官方发布时会剥掉它，但它是"包到底装没装进去"的唯一凭据），可以下载 |
| `artifacts[].url` | 该产物的下载地址，直接用，别自己拼 |
| `artifacts[].origin` / `built_here` | `build`=本次 ImageBuilder 做出来的；`official`=**官方原始文件**，因为 ImageBuilder 根本不产出这类文件（不重编内核），我们按官方 `sha256sums` 校验后附进来给救砖用。`origin=official` 的文件里**没有**用户加的包、也没有他填的配置，前端必须显式标注，否则用户会以为自己的 curl 在这份固件里 |
| `summary.overlay_sections` | 这次真写进 uci-defaults 的配置块（机器名，顺序即脚本里的顺序）：`hostname` 主机名 / `lan_ip` LAN IPv4 / `pppoe` WAN 改 PPPoE / `ipv6_off` 关 IPv6 / `wifi` SSID+PSK / `root_password` root 口令。没填的项不会出现在这里 —— 空数组是"你什么都没配"，不是"注入失败" |
| `summary.missing_official_images` | 官方 `images[]` 里列了、但这次 ImageBuilder 没产出的文件名。**不等于构建失败**（ImageBuilder 对某些机型不产 `initramfs-kernel.bin`），但要在页面上说明白，否则用户会以为少了固件 |
| `summary.official_reference_artifacts` | 上表里 `origin=official` 那几个文件名（= 本机没做、附的官方原件）。空数组说明官方列的文件 ImageBuilder 全做出来了 |
| `summary.ib.reused` | 这次有没有命中 `ib/` 缓存（`false` = 真下了一次） |
| `summary.artifacts_pruned` / `summary.ib_evicted` | 这次收尾时保留策略删了什么：前者是被清掉产物文件的**其它**构建 id（`IWRT_KEEP_BUILD_ARTIFACTS`，默认 10），后者是被 LRU 淘汰的 `ib/` 组合目录（`IWRT_IB_MAX_GB`，默认 20 GB）。两者都只是"发生了什么"的记录，**不影响本次构建结论**；对应的人话说明在同一次构建的日志 `stage=清理` 里 |
| `summary.thirdparty_packages` | 本次实际处处理的第三方**包名**（不是文件名）：ipk 读 `control` 里的 `Package`，apk 读 `.PKGINFO` 的 `pkgname`，25.12 官方 apk 是 ADB 二进制格式读不到字段时按文件名切（`htop-3.5.3-r1.apk` → `htop`）。这些名字会被一并送进 `make image` 的 `PACKAGES`，并且逐个到 manifest 里核对 —— 没对上就判失败（`thirdparty_not_in_manifest`） |
| `summary.first_boot_install` | `true` 表示第三方包**没有**烘进固件，改成首次开机安装；同时意味着**构建期没有验证过它能装上**（离线装 apk 这条路在 ImageBuilder 里不通，见 `内部设计记录 04` §4）。前端要把这句话原样显示出来 |

失败态的取数建议：`status` 变成 `failed` 后，页面显示 `err_code` + `err_text`，并把 `GET /api/builds/{id}/events?from=<最后一条>` 的尾巴也拉一次 —— 三段式摘要之外，用户往往还要看上下文才知道怎么改。

错误只有一个：404 `build_not_found`（id 不存在，同 §10）。`status=failed` 不是 404 —— 失败的构建也要能拿到详情、日志与（若还在的）产物清单。

> 没有“取消构建”“删除构建”接口（P2 未实现）。队列是串行的，要中止只能等它跑完或重启服务（重启会把 `running` 标成 `interrupted`，见 §15 的 `server_restarted`）。前端不要自己猜一个 `DELETE /api/builds/{id}`。

## 14. 下载产物 `GET /api/builds/{id}/artifacts/{name}`

`name` 用详情接口里 `artifacts[].name` 的**原值**（URL 编码一下即可），不要自己拼：文件名来自官方 `sha256sums`，多一个字就 404。

```console
$ curl -OJ http://127.0.0.1:8080/api/builds/<id>/artifacts/immortalwrt-24.10.7-ath79-generic-8dev_carambola2-squashfs-sysupgrade.bin
$ sha256sum immortalwrt-…-squashfs-sysupgrade.bin      # 应与下面这个头一致
```

响应头：

| 头 | 说明 |
|---|---|
| `Content-Type` | `application/octet-stream` |
| `Content-Disposition` | `attachment; filename="<name>"`，`curl -OJ` / 浏览器另存为都靠它 |
| `X-Sha256` | 该产物的 sha256。`origin=build` 的是构建机上算的、回传后又用本地文件复核过一次；`origin=official` 的是官方 `sha256sums` 里的值（我们抓到本地重算并比对通过才发出去） |
| `X-Artifact-Size` | 字节数，前端画进度条用 |

### 五种结果（刻意分开，不要合并成"下载失败"）

| HTTP | 情况 | 文案要点 |
|---|---|---|
| 200 | 正常 | — |
| 400 | 产物名不合法（含 `/`、`..`、非白名单字符） | 拼路径之前就被白名单挡掉，与"文件不存在"分开报 |
| 404 `build_not_found` | id 不存在，或该构建的产物清单里没有这个名字 | 区分"没这个构建"和"这个构建没这个产物" |
| 409 | `present=0`、`origin=build`：这次没产出（构建失败，或文件对不上官方清单） | "{name} 没有产出，不能下载" → 引导去看构建日志 |
| 409 | `present=0`、`origin=official`：ImageBuilder 不产出这个文件，我们代抓官方原件也失败了 | "…本次抓取失败，原因见构建日志「产物/回传」阶段" → 与上一行的下一步动作不同，别合并 |
| 409 | 产物文件已按保留策略清理（`artifacts_kept=0`） | "记录与日志还在，需要的话请重新构建" |

**为什么只允许下载官方清单里出现过的名字**：`BIN_DIR` 里可能出现我们认不出来源的文件（例如 ImageBuilder 自己留下的临时物）。把来路不明的字节当成"你的固件"发给用户，比拒绝下载更糟。对不齐的文件会以 `present=0` 记录在产物清单里，看得到、下不了。

## 15. 构建相关 code 全表（前端按 code 分支，别按文案）

失败看 `GET /api/builds/{id}` 的 `err_code`（`status=failed|interrupted` 时有值）；
过程中冒出来的告警看 `summary.warnings[].code` 和 SSE 帧里的 `code`。

### `err_code`

| code | 阶段 | 用户下一步该查什么 |
|---|---|---|
| `env_check_failed` | 体检 | 构建机不满足条件（SSH、出网、磁盘、缺工具、目录不可写）。同 §9 的 `items[].code` 有更细的原因 |
| `unknown_coordinate` | 工具链 | 版本/target/subtarget 不在官方元数据里，先刷新（§2/§3） |
| `toolchain_failed` | 工具链 | `sha256sums` 或 ImageBuilder 包下载/校验失败：多半是构建机出网或官方站抖动 |
| `overlay_failed` | 配置注入 | 生成/上传 uci-defaults 脚本失败（构建机目录不可写、`openssl` 缺失） |
| `wgetrc_failed` | `make image` | 写 wget 重试配置失败（构建目录不可写） |
| `make_image_failed` | `make image` | 真正做镜像失败。`err_text` 是三段式：阶段 / 执行的命令 / 第一条报错 |
| `repo_bad_url` | 第三方包 | 链接不是 http(s) 或后缀不支持（只收 `.ipk`/`.apk`/`.tar.gz`/`.tgz`/`.zip`） |
| `repo_download_failed` | 第三方包 | 下载非 2xx（404 会写明 URL 与状态码）或超限 |
| `repo_too_large` | 第三方包 | 单个包超过 200 MiB |
| `repo_unpack_failed` | 第三方包 | 归档解不开 |
| `repo_no_valid_package` | 第三方包 | 解开以后一个 `.ipk`/`.apk` 都没有 |
| `repo_invalid_package` | 第三方包 | 包本身不能用：ipk 缺 `control`/必填字段；apk 用构建机上的 `apk mkndx` 验失败（25.12 的官方包是 ADB 格式，见 `内部设计记录 04` §4.5） |
| `thirdparty_not_in_manifest` | 产物 | `make image` 退出码 0，但固件的 manifest 里没有指定的第三方包 —— 固件不是用户要的东西，**故意判失败**（与 `packages_not_in_manifest` 的区别见 `内部设计记录 04` §8.2）。下一步：检查这个包是不是匹配机型的 arch |
| `repo_deploy_failed` | 第三方包 | 复制进 `<IB>/packages/` 失败（构建机侧） |
| `artifact_failed` / `artifact_missing` | 产物 | 算 sha256 失败，或 `make image` 退出码 0 但产物目录空/对不上官方清单 |
| `fetch_failed` | 回传 | SFTP 回传失败或本地写入失败 |
| `ssh_failed` | 任意 | SSH 会话本身挂了（网络/构建机重启），日志里最后一段能看到断在哪 |
| `secrets_lost` | 取配置 | 排队期间服务重启，明文口令只活在内存里 → 必须重新提交（不能"照常构建"，那会做出没有 root 口令的固件） |
| `server_restarted` | 任意 | 构建跑到一半进程被杀，重启后由 `recover_interrupted()` 标成 `interrupted`（不是卡死） |

### 告警 / 错误行 `code`

| code | 级别 | 意思 |
|---|---|---|
| `ib_does_not_produce` | warn | 官方 `images[]` 里的这个文件 ImageBuilder 不产出（典型是 `initramfs-kernel.bin`）；回传阶段会补官方原件并标 `origin=official` |
| `official_reference_unverifiable` | warn | 官方清单里没有该文件的 sha256，没法证明抓到的原件没坏，所以**不附** |
| `package_format_mismatch` | warn | 第三方包格式和该版本的官方包管理器不符（24.x 期望 ipk、25.x 期望 apk）。不硬拦：混用有时确实装得上 |
| `manifest_missing` | warn | 产物里没有 `.manifest`，没法核对固件到底装了哪些包 |
| `packages_not_in_manifest` | error | 指定的可选包不在 manifest 里 —— 固件很可能没装上它们 |
| `factory_packages_missing` | error/warn | 出厂包不见了；缺 Web UI / WiFi / 首刷默认设置这类是 error，其它多半是官方改了包名（加 ABI 后缀） |
| `unexpected_packages` | warn | manifest 里出现了预期之外的包（缓存没清干净或 profile 变了） |
| `disk_low` / `disk_critical` / `disk_unknown` | warn/error | 构建机磁盘水位 |
| `transient_retry` | warn | `make image` 撞到网络类报错，整条命令重跑一次 |
| `cores_unknown` | warn | 读不到 `nproc`，按 4 路并发跑 |
| `too_large` / `symlink_skipped` | warn/info | 第三方归档里的超限文件 / 软链接（软链接只列出不部署，防穿越） |
| `residue_left` | warn | 收尾没删干净的东西（远端构建目录或 IB 里上传的包）。只说明"有残留"，不改变构建结论 |
| `first_boot_install` | warn | 第三方包走"首次开机安装"（构建期没验证过能装上） |
| `env_fixed` | info | 体检顺手修好了什么（实测：缺 `zstd` 时 `sudo apt-get install -y zstd`） |
| `package_index_info` | info | 包索引信息（包数、抓取时间） |
| `wifi_open_network` / `wifi_key_without_ssid` | warn | WiFi 配置不完整或开放网络 |

注：`warnings[].code` 是**去重后**的集合（同一 code 发多次只记一次），所以它能回答"这次构建遇到过哪类问题"，
不能回答"发生了几次"。次数在日志行里。
