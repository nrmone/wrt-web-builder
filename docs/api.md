# 后端接口说明（P1 元数据 + 配方 / P2 构建）

> 面向 P3 前端对接。所有样例都是真跑出来的结果，不是手写的理想格式（P1：2026-11-24 对真实官方站；P2 起：2026-11-25 对真实构建机 `builder.example:2223`）。
> 代码位置：`crates/server/src/api/{meta.rs,recipes.rs,envcheck.rs}`。

## 0. 通用约定

- 监听地址默认 `0.0.0.0:8080`（`IWRT_LISTEN` 可改），无鉴权。
- 请求与响应一律 `application/json; charset=utf-8`。
- **时间戳一律 Unix 秒**（不是毫秒），字段名统一 `fetched_at` / `created_at` / `updated_at` / `last_used_at`。
- 坐标参数（`version` / `target` / `subtarget` / `profile` / `arch`）后端做白名单校验，含 `..`、`/`、空格等一律 400，不会拼进 URL 或 SQL。
- **每个接口都要说明问的是哪个下载源**（`source=immortalwrt` 或 `openwrt`，下一小节）。缺了就 400，后端不设默认值。
- 成功响应**不套 `data` 外壳**，直接是资源对象；失败才用统一错误壳。
- 元数据是"缓存优先"：库里已有就不重抓。`snapshots` 默认 24 小时过期（设置页 `snapshots_ttl_hours`，§16），**正式版视为不变、不过期**，要强制重取用 `POST /api/refresh`。
- 未匹配的 `/api/**` 路径也返回 JSON 错误壳，不会返回 HTML，前端 `res.json()` 可以放心调。

### `source` 参数（必填：两个下载源）

本工具同时接两个官方下载站：**ImmortalWrt**（`IWRT_DOWNLOAD_BASE`，默认 `https://downloads.immortalwrt.org`）
与 **OpenWrt 上游**（`OWRT_DOWNLOAD_BASE`，默认 `https://downloads.openwrt.org`）。
接口上用 slug 表示：`immortalwrt` / `openwrt`（只有这两个值）。

| 哪类接口 | 怎么带 |
| --- | --- |
| 查询 / 刷新类：`/versions`、`/refresh`、`/targets`、`/subtargets`、`/devices`、`/device`、`/packages/search`、`/packages/index`、`/packages/common-state`、`/meta-status`、`/prefetch`、`/vendors`、`/env-check`、`GET /recipes`、`GET /builds`（列表） | 查询串：`?source=openwrt` |
| 提交类：`POST /api/builds`、`POST /api/recipes` | **body 里** `"source": "openwrt"`（与 spec 同级，不是 spec 的字段） |
| 已落库的记录：`/builds/{id}`、`/builds/{id}/events`、`/builds/{id}/artifacts/{name}`、`/recipes/{id}`（读 / 改 / 删 / 套用） | **不带** —— 记录行自己存着 source，改不了 |

缺参数或写了别的值 → 400 `invalid_request`，实测文案：

```json
{ "error": { "code": "invalid_request", "detail": null,
  "message": "缺少必填参数 source（可选：immortalwrt | openwrt）" } }
```

**为什么不给默认值**（哪怕默认 ImmortalWrt，改名前的行为看起来"没变"）：
两个源的版本号一模一样（都有 `24.10.7`、`25.12.2`），坐标字符串也一模一样
（`ath79` / `generic` / `8dev_carambola2`），可它们**不是同一批东西** —— 实测 24.10.7/ath79/generic：
ImmortalWrt 360 个机型、OpenWrt 372 个；出厂包 38 条 vs 29 条（`wpad-openssl` 只在 ImmortalWrt 的出厂清单里）。
只要有一处忘了带参数而后端悄悄给了默认，症状就是"在 OpenWrt 页看到 ImmortalWrt 的机型和包"，
页面上一切正常，直到构建时包索引对不上才暴露，而且报错完全不指向"取错了源"。宁可当场 400。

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
| `build_running` | 409 | 有构建正在跑时改设置（§16）。前端别重试：等这条构建结束再存。`detail` 里带正在跑的 `build_id` |
| `internal_error` | 500 | 兜底 |

## 1. 健康检查

`GET /api/health`

```json
{
  "ok": true, "part": "P1-元数据层 + P2-构建引擎", "service": "wrt-web-builder", "time": 1796298716,
  "sources": [
    { "source": "immortalwrt", "label": "ImmortalWrt", "env_key": "IWRT_DOWNLOAD_BASE",
      "base_url": "https://downloads.immortalwrt.org", "default_base_url": "https://downloads.immortalwrt.org",
      "using_default": true, "read_only": true },
    { "source": "openwrt", "label": "OpenWrt", "env_key": "OWRT_DOWNLOAD_BASE",
      "base_url": "https://downloads.openwrt.org", "default_base_url": "https://downloads.openwrt.org",
      "using_default": true, "read_only": true }
  ],
  "hint": "所有 /api 元数据接口都要带 ?source="
}
```

- `sources[]` 与 §16 的 `GET /api/settings` 用的是**同一个函数**（`api/settings.rs::sources_json`）。
  不这样做会怎样：两处各拼各的，字段就会漂移 —— 实测过一次 health 少给 `using_default`，
  页头徽章把内置默认地址显示成「来自 IWRT_DOWNLOAD_BASE」，而同一时刻设置页说"没配、用内置默认"，
  同一个二进制里两个接口互相打脸。
- `using_default=false` 说明这个地址来自 `.env`；`base_url != default_base_url` 时是镜像站。
  `.env` 里填了但格式不合法会被回落到内置默认，同时 `using_default` 变回 `true` —— 这里就是看回落的地方。
- 页头那个健康徽章把这两行写进 `title`（部署后先看这里，别等到构建失败才发现基址填错）。

## 2. 版本

### `GET /api/versions?source=immortalwrt|openwrt`

下拉数据，**最多 3 条**：`snapshots` + 最新两个系列的最新补丁版。官方 `25.12-SNAPSHOT`、`24.10.7-rc1`、`faillogs-24.10`、`packages-25.12` 这类目录一律不出现（`snapshots` 只指官方根目录那份 master 开发线）。

```json
{
  "count": 3,
  "source": "immortalwrt",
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

- 没刷新过的源返回 `{"source":"openwrt","count":0,"versions":[]}`（**是 200 空列表，不是 404**）：
  页面据此显示"这一页还没有该源的版本，点刷新元数据重取"。不返回空列表的后果：前端把"没数据"
  和"这个版本没有机型"混成一类，用户会以为官方下架了整个版本。
- `version_number`：提交构建/存配方要用的值。
- `display`：直接给下拉框显示的文案。
- `series`：`snapshots` 为 `null`；正式版是 `24.10` 这种，**保留前导零**（`23.05` 不会变成 `23.5`）。
- 切换版本后必须清空下游（target/subtarget/机型/可选包），否则会把上一个版本的坐标提交上去。

### `POST /api/refresh?source=&scope=versions|targets&version=`

- `scope=versions`（默认）：重抓版本列表，返回 `{refreshed, count, versions[]}`。
- `scope=targets&version=24.10.7`：重抓该版本 target/subtarget，返回 `{refreshed, version, subtarget_count}`（实测 24.10.7 = 90 个 subtarget）。
- 同一时刻只允许一个刷新在跑，重复触发返回 409 `invalid_request`（"已有一次刷新在跑，稍后再试"）。
- 刷新**只作用于 `source` 指定的那一站**，另一个源的元数据一行不动（两源版本号相同，一起刷新会把
  两边的 `fetched_at` 搅在一起，看不出是谁过期了）。后台自动刷新（设置页 `auto_refresh`）则两源都跑，
  且**按源隔离错误**：OpenWrt 那侧连不上只会留下它自己的错误，ImmortalWrt 照常刷新。

## 3. Target / Subtarget

### `GET /api/targets?source=&version=24.10.7`

```json
{
  "version": "24.10.7",
  "targets": [ { "target": "apm821xx", "subtarget_count": 2 } ]
}
```

### `GET /api/subtargets?source=&version=24.10.7&target=ath79`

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

实测同一坐标在两源的规模不同（2026-12-03，24.10.7）：`ath79/generic` 的机型数 ImmortalWrt **360**、OpenWrt **372**；
`releases/` 根目录的正式版目录数 ImmortalWrt **25**、OpenWrt **50**（OpenWrt 补丁号也更新：25.12.6 vs 25.12.2）。
所以"换个源选同样的坐标"并不等价，机型/包/补丁号都要按源各取一次。

## 4. 机型

三个入口共用同一份数据，前端只要维护一个 `selected` 状态。

### `GET /api/devices?source=&version=&target=&subtarget=&vendor=&q=&limit=`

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

### `GET /api/device?source=&version=&target=&subtarget=&profile=`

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
  "factory_packages": [
    { "name": "base-files", "source": "image_default", "zh": null, "note": null },
    { "name": "luci-app-ttyd", "source": "image_default", "zh": "ttyd 网页终端", "note": "ttyd：在网页中共享终端的命令行工具。" }
  ],
  "factory_package_count": 39,
  "supported_devices": [],
  "image_prefix": "…",
  "file_size_limits": {},
  "source_version_number": "24.10.7",
  "profiles_fetched_at": 1795540973
}
```

- `factory_packages` 是给"出厂包灰显、不可取消"用的：`source = image_default`（镜像默认，此例 38 个）或 `device`（机型专属，此例 1 个）。
- `zh` / `note` 来自包名中文名数据源（§5 末尾「包名中文名」一节），**只用于显示**：`null` = 没有中文名，前端照显英文原名（不是空串）。`note` 是上游备注，前端拿它当 chip 的悬停提示。这两个字段**不参与**出厂包判定 —— 判定只看 `name` + `source`。
- `images[]` 是官方声明的产物清单（P2 的产物列表要和它对上）。

## 5. 可选包

### `GET /api/packages/search?source=&version=&target=&subtarget=&q=&limit=`

候选包**严格绑定 version + 机型 arch**（由 `profiles.json` 的 `arch_packages` 决定）。只返回包名 + 版本 + feed（**按需求不给描述**）。出厂包会被自动剔除：例如 24.10.7/ath79 的 `wpad-openssl` 属出厂包，不会出现在候选里。

```json
{
  "version": "24.10.7", "arch": "mips_24kc", "query": "wpad",
  "matched_total": 12,
  "packages": [
    { "feed": "base", "name": "wpad", "version": "2024.09.15~5ace39b0-r3", "scope": "feed", "zh": null, "note": null, "cat": null },
    { "feed": "", "name": "kmod-nft-offload", "version": "6.6.159-1", "scope": "kmods", "zh": null, "note": null, "cat": null }
  ]
}
```

- **候选集是三类索引的并集**（0.2.0 起），每条带 `scope`：
  `feed`（`packages/<arch>/` 下 5 个 feed，按 arch）、`target`（`targets/<t>/<sub>/packages/`，机型专属仓库）、
  `kmods`（`targets/<t>/<sub>/kmods/<内核目录>/`，内核模块仓库）。后两类**按 subtarget**，所以
  `target` + `subtarget` 两个参数必须一起给才生效（只给一个 = 只查 feed，行为与旧版一致）。
  为什么必须带上它们：`kmod-*` 不在任何 feed 里（实测 mips_24kc 的 feed 里 `name LIKE 'kmod%'` 是 0 行），
  只按 arch 查的话搜不到 kmod，用户手输名字后要在构建期才知道装没装上。
  反过来的风险也钉住了：`ramips/mt7620` 与 `ramips/mt7621` 同为 `mipsel_24kc`，
  只按 arch 存索引会让两个子目标的内核模块互相盖掉（测试 `kmod_rows_stay_per_subtarget`）。
- **首次查某个 (version, arch) 会下载该 arch 全部 feed 的索引（实测 9843 个包、5 个 feed，可能几十秒）**。建议进入机型选择页后就后台调 `POST /api/packages/index`，或者在搜索框转圈时提示"首次建立包索引中"。
- 同一 `q` 换版本会拿到不同版本串（24.10.7 → `2024.09.15~…-r3`；25.12.2 → `2025.08.26~…-r6`），因为 24.10.x 是 ipk/opkg 索引、25.12.x 是 apk 索引，后端两种格式都能读。
- `zh` / `note` / `cat` 来自包名中文名数据源（§5 末尾「包名中文名」一节），**只用于在候选行里内联显示中文名**：`zh` 是中文名（`null` = 没命中，照显英文原名），`note` 是上游备注（悬停提示），`cat` 是分类（前端目前不用，仅随包带上）。这三个字段**不参与搜索匹配、不参与包存在性校验** —— 用中文名搜是搜不到的，校验也只认英文包名。

### `POST /api/packages/index?source=&version=&arch=&force=1[&target=&subtarget=]`

预热包索引。命中缓存时很快：

```json
{ "cached": true, "count": 9843 }
```

`arch` 从 `/api/subtargets` 或 `/api/device` 拿，前端不要自己拼。

- **带 `target` + `subtarget` 时顺带把另两类索引也抓好**（这两个参数只给一个不算数 —— 索引路径就是
  `targets/<t>/<sub>/…`，缺一半只能拼出一个 404 的 URL）。响应换成带 `scopes[]` 的形状：

  ```json
  {
    "count": 10045, "total": 10207, "feeds": ["base", "…"], "failed_feeds": [], "indexed_at": 1795540361,
    "target": "ath79", "subtarget": "generic",
    "scopes": [
      { "scope": "feed",   "status": "ok", "count": 10045, "cached": true },
      { "scope": "target", "status": "ok", "count": 103, "cached": false },
      { "scope": "kmods",  "status": "ok", "count": 59, "cached": false, "kmods_dir": "6.12.103-1-0413601b" }
    ]
  }
  ```

  - `count` 仍然只是 feed 的包数（前端那句"索引已建好：N 个包"照旧读它），三类之和在 `total`。
  - 后两类失败**不会变成整个接口的错误**：feed 已经建好了，返回 5xx 会让前端连"feed 就绪"的提示一起吞掉。
    失败时那一项是 `{ "scope": "kmods", "status": "failed", "error": "…" }`，
    前端据此说"哪一类判不了"而不是"索引失败"。
  - `kmods_dir` 是这一版实际用的内核目录名（同一版本下它带内核哈希、snapshots 每次都在变）；
    目录名变了会重抓，取的是**数字段最大**的那个目录（`6.12.103` 比 `6.6.159` 新，按字典序排则反了）。
  - 只给 `arch` 的旧调用方：响应**原样**是 feed 那一次的结果（含 `feeds[]` / `failed_feeds[]` / `indexed_at`），
    没有 `scopes`。前端读到 `scopes` 缺失就按旧行为处理。

### `GET /api/packages/common-state?source=&version=&target=&subtarget=[&profile=]`

设置页那两份「常用包」清单在**当前机型**下怎么显示，只读接口（不抓网络、不写库）。
一次把三类索引状态、出厂包判据、每个名字的分类都算好给前端，前端只做展示（决策：排序与判据都只在后端一处）。

```json
{
  "source": "immortalwrt", "version": "25.12.2", "target": "ath79", "subtarget": "generic",
  "profile": "8dev_carambola2",
  "list": { "value": "luci curl zsh kmod-nft-fullcone", "count": 4, "empty": false },
  "index": {
    "feed":   { "status": "ok", "count": 10045 },
    "target": { "status": "missing", "count": 0 },
    "kmods":  { "status": "failed", "count": 0, "dir": null }
  },
  "arch_error": null,
  "factory_basis": "default_packages",
  "factory_count": 59,
  "items": [
    { "name": "luci", "state": "factory", "zh": null },
    { "name": "curl", "state": "selectable", "scope": "feed", "zh": null },
    { "name": "zsh", "state": "not_in_index", "scope": "feed", "zh": null },
    { "name": "kmod-nft-fullcone", "state": "unverified", "scope": "kmods", "zh": null }
  ]
}
```

- `index.*.status`：`ok` / `missing`（没抓过）/ `failed`（抓过但失败，`meta_status` 里有原因）。
  **`missing` 与 `failed` 都不等于"这个包不存在"**：只有 feed 是 `ok` 时才允许说 `not_in_index`；
  名字该在哪一类索引里由前缀判断（`kmod*` → kmods，`autocore*` → target，其余 → feed），
  那一类没就绪就标 `unverified`。不这样做会怎样：内核模块索引抓取失败时，页面上 15 个 kmod
  全部显示"索引里没有"，用户以为清单写错了，实际只是没抓到。
- `items[].state`：`selectable`（能加）/ `factory`（出厂已有，点了只提示）/ `not_in_index`（三类都查不到）/
  `unverified`（判不了）/ `invalid`（库里的名字不合法，带 `reason`）。
  `conflict` 字段可选：`dnsmasq-full`↔`dnsmasq`、`apk-openssl`↔`apk-mbedtls` 这种与出厂包冲突的名字，
  提示"还要在第 4 步手填 `-dnsmasq`"（常用包清单表达不了删除）。
- `arch_error`：拿不到该 subtarget 的 `arch_packages` 时给原因文案（整块标未校验），**不报错**：
  报错会让这块直接空掉，用户分不清"没配置"和"暂时判不了"。
- `factory_basis`：出厂判据用了哪份数据（`default_packages` + 该 profile 的 `device_packages`）。
  这是**近似**判据（ImageBuilder 真正的出厂集是产物 `.manifest`），所以 UI 文案写"固件里本来就有"而不是"不需要装"。
- `profile` 可不给：不给就只按 `default_packages` 判出厂（少掉机型专属驱动那一组），此时 `factory_basis` 会写明。
- `items[].zh` 来自包名中文名数据源（§5 末尾「包名中文名」一节），**只用于在 chip 上内联显示中文名**（`null` = 没命中，照显英文原名）。它**不参与** `state` 判定、也不参与包存在性校验。

包索引按 **(source, version, arch)** 存，两源不共用一份。实测同一个 (24.10.7, mips_24kc) 全部 feed 合并后：
ImmortalWrt **9843** 个包、OpenWrt **9236** 个（两边都是 5 个 feed：base / luci / packages / routing / telephony，
但内容不是同一套）；其中 `luci-i18n-*-zh-cn` 中文语言包 ImmortalWrt **146** 个、OpenWrt **91** 个 ——
ImmortalWrt 的中文本地化更全，但不是"只有它有"。共用索引的后果：在 OpenWrt 页搜到只属于另一站的包，
提交后要到构建期 `make image` 才报装不上，日志里看不出这包本来就不在这一站。

**包名中文名（i18n）** —— 构建页的包名（搜索候选、已选 / 常用 / 出厂 chip）旁边会内联显示中文名。数据来自上游维护的对照表 [`nrmone/wrt-packages-i18n`](https://github.com/nrmone/wrt-packages-i18n)（约几百行，以 `luci-app-*` 为主），本服务是**只读消费方**：抓进 SQLite、只用于显示。三条硬边界（容易误会，单独说清）：

1. **只用于显示**：中文名不写进 `PACKAGES=`、不进构建参数、不参与包名校验（`packages_exist` 只认英文名）。
2. **不支持用中文名搜索**：搜索接口只按英文包名匹配，搜索框输中文搜不到。
3. **失败静默回退 + 显式告警**：抓取失败或没命中时界面照显英文原名（像没这功能一样），但 `status` 的 `last_error` 会记原因、构建页顶部出告警条 —— 不会无声无息消失。

数据源地址用环境变量 `IWRT_PKG_I18N_BASE` 配置（默认 `https://cdn.jsdelivr.net/gh/nrmone/wrt-packages-i18n`，见 `.env.example`）。抓取时机：服务启动一次 + 搭现有定时元数据刷新的便车 + 手动「立即更新」。**没有开关**（功能本身只读，关掉只会让界面中英混排不一致）。下面三个接口都**不分下载源**（中文名表是全局的，与 `source` 无关，不用带 `source` 参数）。

### `GET /api/packages/i18n/status`

本地快照状态 + 数据源配置。**只读本地库、不打网络**（构建页每次加载都读它，不能让它每次去打 jsDelivr）：

```json
{
  "base_url": "https://cdn.jsdelivr.net/gh/nrmone/wrt-packages-i18n",
  "env_key": "IWRT_PKG_I18N_BASE",
  "using_default": true,
  "version": "2026.12.6",
  "schema_version": 1,
  "row_count": 277,
  "alias_count": 6,
  "fetched_at": 1795540973,
  "last_error": null,
  "supported_schema_version": 1,
  "updating": false
}
```

- 从没抓到过 / 抓过但失败且无数据：`version` / `schema_version` / `row_count` / `alias_count` / `fetched_at` 都是 `null`（前端显示「还没抓过」），`last_error` 带原因。
- `using_default`：当前地址是否就是内置默认（前端据此区分「默认」与「自定义镜像」）。
- `updating`：是否正有一次更新在跑（运行时状态，由 API 层合并进响应）。`true` 时前端把「立即更新」按钮置灰。
- `last_error` 非 null 但 `row_count` 有值 = 「有旧数据、但最近一次抓取失败了」：界面照用旧数据显示中文名，同时出告警条。

### `POST /api/packages/i18n/lookup`

按包名批量查中文名。给**已选包 chip** 用（草稿 / 配方里的名字没有别的来路能带中文名）。请求体 `{"names":[…]}`，**最多 500 个**（超了 400 —— 中文名表就几百行，一次塞几千个没有合理场景）：

```json
// 请求
{ "names": ["luci-app-ttyd", "curl"] }
// 响应（只回命中的）
{
  "version": "2026.12.6",
  "items": {
    "luci-app-ttyd": { "zh": "ttyd 网页终端", "note": "ttyd：在网页中共享终端的命令行工具。", "cat": "" }
  }
}
```

- **只回命中的**：`curl` 没命中就不进 `items`，前端按「没有中文名」处理（照显英文原名）。
- `version` 是本地快照的版本号（没抓过则 `null`）—— 前端拿它判断「这批中文名是基于哪一版数据」。
- `note` / `cat` 上游没填时是空串 `""`（不是 `null`）；前端统一把空串 / 缺失收敛成「不显示」，不用各自判空串。
- 解析走后端唯一一份的多步回退（精确 → i18n 语言包剥离 → alias → 大小写不敏感），**前端绝不自己再匹配一遍**（两边规则会漂移）。

### `POST /api/packages/i18n/update`

手动「立即更新」（设置页那颗按钮）。无请求体。响应：

```json
{ "status": "updated", "version": "2026.12.6", "row_count": 277 }
```

- `status`：`updated`（拉到新版并入库）/ `up_to_date`（已是最新，`row_count` 顺带带上当前行数）。
- 撞上进行中的更新（启动那次 / 别处的手动更新）→ **409**（与 `POST /api/refresh` 同口径）。
- 上游 `SCHEMA_VERSION` 高于本程序认识的值 → **拒绝入库、继续用旧数据**，原因写进 `last_error`（上游改列序时入库会把 `note` 当 `cat` 存，界面显示错位文本）。

## 6. 元数据状态

### `GET /api/meta-status?source=&version=24.10.7`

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

- `kind` 除 `pkgindex:<arch>` 外还有两类（按 subtarget，不是按 arch）：
  `pkgindex-target:<target>/<subtarget>`（机型专属仓库）与 `kmods:<target>/<subtarget>`（内核模块仓库），
  `data` 成功时形如 `{ "fetched_at": …, "count": …, "format": "apk" }`，
  kmods 那一类多一个 `"dir": "6.12.103-1-0413601b"`（实际用的内核目录名，界面排障要用）；
  抓取失败**也写一行**，`data` 变成 `{ "fetched_at": …, "count": 0, "error": "…" }`
  （外加 `target` / `subtarget`，kmods 失败前还会带 `url`）—— 只有留了这一行，
  `GET /api/packages/common-state` 才分得出「还没抓过」与「抓过但失败」。
  排障时的用法：`select kind, updated_at, data from meta_status where kind like 'kmods:%'`。

`coverage` 说明：分母是该版本的 subtarget 数，分子是"机型数据已就绪"的数量。官方有 8 个子目标（`malta/*`、`lantiq/ase` 等）**不发布 `profiles.json`**，后端把它们记为"已处理（无机型）"并计入分子，所以 `complete` 能为 `true`。

### `POST /api/prefetch?source=&version=`（后台任务）

补齐该版本全部子目标的机型数据（"按厂商选机型"入口需要跨 target 的厂商列表时才需要）。立即返回：

```json
{ "started": true, "version": "24.10.7", "hint": "后台执行中；进度看 GET /api/meta-status?version=<同值>" }
```

- 已在跑时返回 409。
- 已缓存的子目标直接跳过：24.10.7 全量预取，冷启动约 40 秒，再跑一次约 5 秒。
- 完成结果在日志里：`{"done":82,"empty":["malta/be","…"],"failed":[]}`。

### `GET /api/vendors?source=&version=`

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
  "thirdparty": [ { "name": "我的包", "url": "https://…/a.ipk", "packages": "", "note": "" } ],
  "thirdparty_refresh": false,
  "pppoe": { "enabled": false, "username": "", "password": "" },
  "lan_ip": "192.168.1.1",
  "hostname": "",
  "root_password": "",
  "ipv6": true,
  "image_formats": {
    "grub_images": true, "grub_efi_images": true,
    "iso_images": false, "qcow2_images": false, "vdi_images": false, "vmdk_images": false, "vhdx_images": false,
    "target_rootfs_squashfs": true, "target_rootfs_ext4fs": false, "target_rootfs_targz": false,
    "target_rootfs_partsizes": 300
  }
}
```

默认值：PPPoE 关闭、LAN `192.168.1.1`、root 密码空、hostname 空、**保留 IPv6**（`ipv6: true`，= 不改官方默认配置）。字段缺省即按这些默认（前端可以只送用户改过的字段）。
`ipv6` 的语义（别搞反）：`true` = 保留，注入脚本里**不出现**任何禁 IPv6 语句；`false` = 彻底禁用
（uci 语义层删 `ip6assign`/`ula_prefix` + 设备层每个 `config device` 段 `ipv6 '0'`，连 link-local 都不配；
边界：内核仍编译 IPv6、回环 `::1` 保留）。字段名与开关方向自始一致，没有取反，也没有迁移。

`thirdparty_refresh`（布尔，缺省 `false`）是第三方包下载缓存的**全局**开关，不是每条来源一个：

| 送什么 | 意思 |
|---|---|
| `false`（默认） | 同一条 URL 上次下过就直接用 `<workdir>/repo-cache/` 里的文件（**不发请求**）；日志逐条写「复用上次下载的 xxx（sha256 `…`、缓存于 …）」，没命中的那条走 curl |
| `true` | 本次不读缓存、每条都重下；**新下回来的仍写回缓存**（语义是“刷新”，不是“丢弃”） |

> **已知行为（不是 bug）：不勾这个开关时，源上文件换了内容后端不会提醒。**
> 不做 HEAD / If-Modified-Since 探测（多一轮往返就多一套挂法：GitHub 对 HEAD 限流、CDN 不返 `Last-Modified`、
> 代理吃掉请求，而这些挂法会弄坏本来能成的构建）。要自己判断就比对日志里的 `sha256` 与缓存时间，
> 或者直接刷一下开关重下。机制见 `内部设计记录 04` §4.7。

`image_formats` 是「镜像格式」步（第 7 步）的 10 个开关，对应 ImageBuilder `.config` 里的同名 `CONFIG_*` 符号（见 `内部设计记录 04` §9）。**整个字段缺省 = 全用上面这组默认值** —— 老配方、老草稿没有这个字段也按这组补，绝不从 ImageBuilder 缓存里的 `.config` 反读当默认（缓存是共享的，上一单改过它；而且默认值跟着前端走，用户永远知道选了啥）。两组各至少一个：`grub_images`/`grub_efi_images` 是一组，另外 8 个格式是一组。

`target_rootfs_partsizes`（同一个对象里的最后一项，不是开关）是**根分区大小**，对应 `CONFIG_TARGET_ROOTFS_PARTSIZE`，单位 MiB，**三态**：

| 送什么 | 意思 | 写进 `.config` 时 |
|---|---|---|
| `300`（或 160–8192 里任何整数） | 开覆盖，按这个尺寸出盘 | 删掉机型自带那一行，在标记块里写 `=N` |
| `null` | 不覆盖，沿随机型官方 `.config` 里的尺寸 | 这一行**一个字节都不动** |
| 缺省（老配方/老草稿） | 按 `300` 补（与页面默认一致） | 同第一行 |

只有 qcow2 / vdi / vmdk / vhdx / squashfs / ext4 会用到它；**只勾 ISO 和/或 targz 时这个值会被忽略**（后端不写也不删任何行，日志里有一行「已忽略填写值」）—— 源码依据：`Build/iso` 只有 `mkisofs -R -b …`，没有任何分区/尺寸参数；`Image/mkfs/targz` 是 `tar | gzip`，没有尺寸概念。
默认 300 与范围 160–8192 的依据、以及为什么必须拦 `0` 与负数（一个在构建期报错但不指向填小了，一个干脆构建成功、产出分区表离谱的盘），见 `plans/research-kernel-rootfs-partsize.md`。

> **重要：配方里不保存任何密码。** 存的时候 `pppoe.password`、`root_password` 会被清空，后端只在 `secret_flags` 里记"原本填过哪些"。所有读取配方的接口都不可能返回明文密码。

### `POST /api/recipes` — 存配方

请求体：`{ "source": "immortalwrt", "name": "…", "note": "…", "spec": {…}, "overwrite": false }`

```json
{
  "id": "fe72038d-…", "name": "文档示例", "note": "docs/api.md 用", "source": "immortalwrt",
  "version": "24.10.6", "target": "ath79", "subtarget": "generic", "profile_key": "8dev_carambola2",
  "spec": { "…": "已脱敏的 spec：pppoe.password / root_password 都是空串" },
  "secret_flags": { "pppoe_password": true, "root_password": true },
  "created_at": 1795541494, "updated_at": 1795541494, "last_used_at": null
}
```

- spec 本身有错（`check()` 不过）→ 400，`detail.errors[]` 一次列全所有问题，前端可同时标红多个输入框。
- 重名 → 409 `{code:"recipe_name_conflict", detail:{existing_id}}`；确认后带 `overwrite=true` 重发即为更新，**id 不变**。
- **重名只在同一源内算重名**（唯一约束是 `(source, name)`）：同名配方在两个页面上可以并存。
  「复制到另一页」就是把 body 里的 `source` 写成另一页的源再 POST 一次 —— 没有专门的复制接口，
  也不会去改原来那条记录。另一页已有同名时后端同样回 409，前端弹"要覆盖那边那条吗"。
  不这样做会怎样：如果复制被实现成"改同一条记录的 source"，两页就会共用一条配方，
  在 ImmortalWrt 页改包名会把 OpenWrt 页那条一起改掉，而两页的包索引根本不是同一套。

### 其余配方接口

| 方法路径 | 说明 |
| --- | --- |
| `GET /api/recipes?source=` | 列表（只列这一页那个源），按 `last_used_at` 倒序；`{source, count, recipes[]}`，每条带自己的 `source` |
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
      "message": "配方不保存密码，请重新填写：pppoe.password, root_password" }
  ],
  "spec_check": { "errors": [], "warnings": [] }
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

## 9. 构建环境体检 `GET /api/env-check?source=`

**用途**：把"构建一定会失败的前提条件"一次问清。构建流程在第一个阶段也会跑同一套检查，
所以这个接口给出的明细与构建日志开头那段完全一致（页面上没有独立按钮，排查时用 curl 看这份）。

- 代码：`crates/server/src/api/envcheck.rs`（handler）+ `crates/server/src/build/envcheck.rs`（检查项与文案）
- **永远返回 200**，体检没过也是数据（`ok=false`），不是 HTTP 错误
- 已经有一次体检在跑 → `409 invalid_request`（"已有一次体检在跑，请等它结束"）
- 实测耗时：全绿 1.9s；SSH 不通 0.003s（后面的项直接 `skipped`，不会白等 8 次超时）
- 2026-11-30 起可选参数：`GET /api/env-check?version=snapshots&target=airoha&subtarget=an7583`。
  带了机型坐标才会算 `repo_index` 那一项（比官方 target 包索引与 arch 基础包索引的 `Last-Modified`）；
  不带就是 `skipped` + `not_checked`，不猜机型。坐标里有非法字符同样走 `skipped` ——
  体检永远返回数据，不返回 4xx
- 下面的“真实响应”是 2026-11-25 抓的（那时构建位置还是 env 里的 `IWRT_BUILDER_MODE=ssh`；这个开关现在在 §16 的设置里），那时还没有 `repo_index` 这一项
- 2026-12-03 起必须带 `source`：**「能不能访问官方下载站」这一项按源探**（探的就是这个源当前生效的基址 +
  `releases/`）。不这样做会怎样：只探一站的话，另一站填错了体检照样全绿，点构建才在工具链阶段红 ——
  用户会以为体检在骗人。
- ImageBuilder 缓存那一项（`cache_probe`）现在按 `<source>-<version>-<target>-<subtarget>` 命名缓存目录，
  明细里多一条 `LEGACY=<n>`：那是改名前留下的**不带源前缀**的旧目录。它们不会被另一站复用（首次构建该组合会重下一份工具链），
  但 LRU 回收照样会清它们，所以只是提示、不是错误。启动日志里也有一条同样口径的提示。

### 模式差异（构建位置 =「本机」（§16 设置里的 `builder_mode`）时不一样在哪）

本机模式没有 SSH，所以**第一项换成 `exec`**（不是 `ssh`），`builder` 也不再是 `user@host:port`：

```json
{ "ok": true, "duration_ms": 386, "builder": "本容器（uid 1000）", "workdir": "/data/builder",
  "items": [
    { "key": "exec",  "title": "在本容器内执行命令", "status": "ok", "code": null,
      "detail": "可以直接在这里跑 make image：本容器（uid 1000）", "fix": null },
    { "key": "zstd",  "title": "zstd（解压 ImageBuilder 必需）", "status": "error", "code": "zstd_missing_in_image",
      "detail": "本容器里没有 zstd：解压 ImageBuilder 必需。这类工具应在构建镜像时装好…",
      "fix": "重建镜像：apt-get install -y zstd（清单见 Dockerfile 运行层那段注释）" } ] }
```

三条要记住的差别：

1. 标题里的“构建机”换成“本容器”（同一份文案由 `BuilderMode::where_label` 决定），
   `disk`/`workdir`/`cache` 这些项的**语义不变**，只是路径变成派生的 `<IWRT_DATA_DIR>/builder`。
2. **不会自动装东西**：`fixed` 这个 status 只在 ssh 模式出现；本机模式缺工具一律 `error`
   （`zstd_missing_in_image` / `missing_tool`），`fix` 指向 Dockerfile 而不是 `apt-get` 现装。
3. `workdir` 那一项的“属主”是 `stat -c %U` 实测出来的，不是把配置里的用户名抄一遍。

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
| `wrong_arch` | error | 不是 x86_64 | 换 x86_64 的机器；或在 §16 设置里把构建位置切到 SSH，指到一台 x86_64 构建机 |
| `disk_too_low` | error | 可用 < 5 GB | 清 `builds/` 与旧 `ib/` 组合 |
| `disk_tight` | warn | 可用 5~10 GB | "能跑，但同盘再放第二个组合可能中途爆盘" |
| `zstd_install_failed` | error | 自动安装 zstd 失败 | 给 `sudo apt-get update && sudo apt-get install -y zstd`（顺序不能反，见 `内部设计记录 04` §4.3 ①） |
| `local_exec_failed` | error | 本机模式：`/bin/sh -c` 起不来（镜像被换过 / 进程数被限制） | 先 `docker exec <容器> sh -c 'echo ok'`；再看宿主机 dmesg 有没有 OOM |
| `zstd_missing_in_image` | error | 本机模式：镜像里缺 zstd（**不会**在运行容器里现装） | 改 Dockerfile 运行层并重建镜像；Dockerfile 里的 `command -v` 自检下次构建就会拦住 |
| `missing_tool` | error | 缺 make/wget/flock/tar/sha256sum/**git**（`wget` 是实测补的：`make image` 组镜像时 ImageBuilder 自己会调它；`git` 是 snapshots 实测补的：IB 生成 `profiles.json` 那一步的脚本调 `git rev-parse HEAD`，见 §15 的 `missing_build_tool`） | ssh 模式给可复制的 `sudo apt-get update && sudo apt-get install -y <apt 包名>`（工具名≠包名：flock 属 util-linux、sha256sum 属 coreutils）；本机模式改 Dockerfile —— 容器里没有 sudo，照抄 apt 命令只会得到 `sudo: command not found` |
| `missing_optional_tool` | warn | 缺 file / openssl | 说明缺 openssl 时 root 密码改走设备端设置 |
| `ib_cache_not_writable` | error | 工具链缓存目录（`<IWRT_DATA_DIR>/ib_cache`，派生、不可配）建不出文件。本机模式最常见是数据目录属主与 `user:` 不成对；ssh 模式是**构建机上没有这个路径**（路径按构建机自己的文件系统解释，切 ssh 前要预建） | `fix` 里带可复制的 `mkdir -p … && chown -R …` 命令，照抄即可 |
| `workdir_not_writable` | error | 工作目录（`<IWRT_DATA_DIR>/builder`，同样派生）建不出文件 | 同上：`fix` 给可复制命令。本机模式别忘了根因常在宿主机目录权限（docker 首次创建是 root 755），见 [`数据与配置.md`](数据与配置.md) 与 [`常见问题.md`](常见问题.md) |
| `check_failed` | warn | 探测命令本身没跑成 | 只显示 `detail`，不猜原因 |
| `repo_index_skew` | warn | 官方 `snapshots` 的 **target 包索引**与 **arch 基础包索引**不是同一次构建（相差 > 3 天）。`detail` 带两个日期与相差天数 | **不挡构建**，但要提前说：两侧不同期时机型出厂包依赖的库很可能在旧索引里不存在，最后会挂在 `packages_unresolvable` 上。`fix` 里给了在构建机上自证的命令 |
| `not_checked` | skipped | 没带机型坐标（或查不到该机型的 arch），没法比两侧索引 | 灰，不解释原因即可 |

### 两个失败样例（实测）

端口写错（旧样例：env 里 `IWRT_SSH_PORT=2224`，该端口无监听；现在端口是 §16 设置里的字段）：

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
    "fix": "确认设置页里的 SSH 口令是否与构建机 builder.example:2223 上 builder 账号的口令一致（旧样例抓的是 env 时代，文案已随 §16 更新）容器重建后口令会回到 compose 的 .env 值" } ] }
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
另外 body 里要带 `"source"`（与 spec 同级；**不在查询串上**，POST 这条统一从 body 读）。

```console
$ curl -s -X POST http://127.0.0.1:8080/api/builds -H 'Content-Type: application/json' -d '{
  "source": "immortalwrt",
  "version": "24.10.7", "target": "ath79", "subtarget": "generic", "profile_key": "8dev_carambola2",
  "hostname": "gw-home", "lan_ip": "192.168.1.50",
  "pppoe": {"enabled": true, "username": "isp-user", "password": "ppp$ecret"},
  "root_password": "Adm$in'"'"'Pw`1",
  "packages": ["curl"],
  "thirdparty": [{"url": "https://repo.example.com/mytool_1.0_mips_24kc.ipk"}]
}'
```

### 201 响应

```json
{
  "id": "b20261125-043712-a1b2c3",
  "source": "immortalwrt",
  "status": "queued",
  "queue_pos": 1,
  "created_at": 1795581420,
  "secret_flags": { "pppoe_password": true, "root_password": true },
  "warnings": [],
  "log_url": "/api/builds/b20261125-043712-a1b2c3/events"
}
```

| 字段 | 说明 |
|---|---|
| `source` | 这条构建属于哪个下载源（`immortalwrt` / `openwrt`）。之后详情、日志、产物下载都按 id 走，不用再带参数 |
| `id` | 构建 id，格式固定 `b<yyyyMMdd>-<HHmmss>-<6 位十六进制>`（如 `b20261125-183411-fc9f4c`，长 23）。日期在前是为了人工翻产物目录时按时间排序直观，后缀防同秒撞车。后面 SSE、详情、下载全用它；**要拼正则的话只校验这个形状，别假设中间有 `2026-11-25` 这种带横杠的日期** |
| `status` | 只能是 `queued`。真跑起来之后的状态变化去详情/列表看 |
| `queue_pos` | 入队序号（单调递增，可能不连续）。给人看的第几名用 `queue_position` |
| `secret_flags` | **两类口令填没填过**的标记。因为库里不存口令，前端要显示"root 口令：已设置（不保存）"只能靠它 |
| `warnings` | 不拦但有风险的事项，见下表。`[{field, code, message}]` |
| `log_url` | 直接给 `EventSource` 用的相对路径 |

拿到 201 之后**必须马上开 `log_url`**：日志是唯一能看懂构建在干什么的东西，而且构建结束一段时间后事件仍可从库里补发（§10）。

### 错误

| HTTP | `error.code` | 什么情况 | 前端该怎么办 |
|---|---|---|---|
| 400 | `invalid_request` | 校验没过。`detail.errors[]` 是按字段的问题清单（`{field, code, message}`），`detail.warnings[]` 一并给出 | 逐字段标红，`message` 已是要素级中文，直接显示 |
| 400 | `invalid_request` | body 里没带 `source`，或带的值不是两个 slug 之一（`detail` 会回 `{"source": "<你送的>", "allowed": ["immortalwrt","openwrt"]}`） | 说明这一页没把源传下来，属于前端 bug，不要重试 |
| 404 | `unknown_coordinate` | 官方元数据里没有这个机型 | 提示"先刷新该版本的机型列表"（§4），不要重试 |

校验相关的 `errors[].code`（构建这条路径上会撞到的）：

| code | 意思 | 为什么值得单独拦 |
|---|---|---|
| `required` / `invalid_version` | 坐标缺失 / 版本号不是官方格式 | 拼错的版本号会让后面的 `sha256sums` 404，报错离根因更远 |
| `package_starts_with_dash` | 可选包名以 `-` 开头 | ImageBuilder 的 `PACKAGES` 语法里 `-包名` 表示**把这个包从固件里删掉**。写成 `-curl` 的现象是"构建成功但固件里没有 curl"，属于最难查的那类，所以当场拒 |
| `package_name_has_space` | 一个包里写了空格（`"curl htop"`） | `PACKAGES` 是空白分隔的，一条里塞两个名字会被拆开，用户以为只装了一个 |
| `newline_in_value` | 口令里有换行 | 换行会把一行 uci 命令劈成两条，第二条是垃圾命令；这种值也没法安全引起来 |
| `bad_url_shape` | 第三方包地址根本不是“一个文件”：空 / 末尾是 `/` 的目录或网页 / 只剩域名 / 文件名不安全或带不支持的字符 | 实测（2026-11-30）有人填了 GitHub 的**发布页**。不拦的话它会入队、下载、跑一分多钟才在构建里报 `repo_bad_url`，而且日志里看不出是地址填错。`message` 里带直链示例 |
| `unsupported_suffix` | 第三方包地址后缀不在 `.ipk`/`.apk`/`.tar.gz`/`.tgz`/`.zip` 里 | 以前只警告、到构建期才报 `repo_bad_url`；现在提交时就拒。看着像发布页时（路径有 `/releases` 但没有 `/releases/download/`）`message` 会直接点名去 Assets 里复制直链 |
| `invalid_package_name` | 第三方包的 `packages`（「包名」框）里有不是合法包名的 token（只允许字母数字与 `. _ + -`，首个字符字母/数字；多个用空白或半/全角逗号分号顿号分隔） | 不拦的话：排队 → 下载几十 MB → 解压 → 跑 `make image`，最后才在第三方包阶段以 `repo_package_not_found` 挂掉，日志里看不出是拼错（实测最常见的错法是写了文件名 `nikki-2026.10.10-r1.apk` 或打了中文）。`field` 是 `thirdparty[i].packages`，前端把错挂到那个框上 |
| `rootfs_partsize_range` | 第 7 步「根分区大小」开覆盖时填了区间外的整数（合法区间 **160–8192** MiB，默认 300）。`field` 是 `image_formats.target_rootfs_partsizes`；送 `null`（不覆盖）永远合法、不报这条 | 不拦的话两种实测现象都很难查：填 **0** 时 `ptgen: Invalid size in partition 1!` + `make_ext4fs: Need size of filesystem`，构建期失败但报错完全不指向“填小了”；填**负数**更坑，`ptgen` 不报错、尺寸无符号回绕成天文数字，**构建会成功**，要到虚拟机里才发现盘不对。不拦超大值则是“构建成功但产出一块离谱的盘” |
| `image_format_group_empty` | 「镜像格式」两组各要求至少一个：引导组（`grub_images`/`grub_efi_images`）全关，或格式组（ISO/qcow2/vdi/vmdk/vhdx/squashfs/ext4/targz）全关。`field` 是 `image_formats.boot` / `image_formats.rootfs`，前端按它挂到对应分组标题上 | 全关的 spec 送进 ImageBuilder 只会做出一台**没有可刷镜像**的构建：引导全关在 x86 上 `make` 直接以 `_check_profile` 式的报错挂掉，格式全关则退出码 0、产物目录空 —— 后者连错都不报，只有提交时拦得住 |
| `image_format_needs_rootfs` | 「根文件系统底盘」门：勾了 ISO/qcow2/vdi/vmdk/vhdx 任一，或勾了**本机型真门控产物**的引导开关（x86 两个 / loongarch64 只认 EFI；armsr 与路由器上的引导开关是空操作、不触发），但 squashfs 与 ext4 **一档都没勾**。`field` 也是 `image_formats.rootfs`（挂在「镜像格式」分组下）。`targz` 不算底盘也不算派生，单独勾它不会被这条拦 | 这些格式不是独立产物：ImageBuilder 先按 squashfs/ext4 编出 `root.squashfs`/`root.ext4` 底盘，再由它拼 `combined`/`combined-efi`、`qemu-img convert` 成虚拟盘、`mkisofs` 也从同一个底盘取内容。两档都不勾时 `make image` **退出码 0**、产物只剩 `kernel.bin` + manifest —— 现场是 2026-12-04 线上构建 `b20261204-102121-a8717d`（页面显示校验通过、构建报成功，跑完约 10 分钟才发现没有任何固件；机制见 `内部设计记录 04` §9.10）。构建开头还会兜一次（err_code 同名，见 §15），老配方与直接 POST 都拦得住 |

`warnings[].code`：

| code | 意思 |
|---|---|
| `packages_not_in_official_index` | 可选包在**这一页那个源**（`source` 指定的那一站）的包索引里找不到。**不硬拦**：它很可能来自你自己的第三方仓库（`thirdparty` 字段），只是我们无从证明。`message` 里点名是哪个源、哪个 (版本, arch)，因为"这个包在另一站有、这一站没有"是最容易让人以为是 bug 的一种情况 |
| `package_index_unavailable` | 这个 (源, 版本, arch) 的包索引还没建，包名没校验过。不建索引也能构建，代价是包名写错要等到 `make image` 才知道（§5 可以主动建） |

包存在性预检**只查当前源、只警告、不动 spec**：不会替你删包，也不会悄悄换成另一站的坐标。
前端要把这些 code 显示出来（`data-testid="build-warnings"` / `build-warning-<code>`），
并让包卡片上"官方已无此包"的标红跟着走 —— 不显示的话，用户只会看到构建到一半报装不上。

### 两类口令到底去了哪（前端要能说清楚）

1. **明文只活在进程内存里**：`POST` 成功后放进一张按 build id 索引的口令表，构建开始时取走一次，构建结束（成功或失败）立刻删。
2. **库里那两份是空的**：`builds.spec_json` 里 `pppoe.password` / `root_password` 恒为 `""`；`builds.root_pw_hash` 只有 sha512-crypt 哈希（`$6$…`），是构建机上 `openssl passwd -6` 算出来的，服务端从没见过哈希以外的派生物。
3. 所以**详情页回填不了口令**，这是刻意的。UI 上应该显示"已设置（不保存）"（读 `secret_flags`），点"另存为配方/重新构建"时要求用户重填。
4. **排队期间服务重启**：口令表跟着进程没了，这条构建会以 `secrets_lost` 失败，文案直接说"口令不在内存里了，请重新提交"。为什么不做成"照常构建"：那会做出一块**没有 root 密码**的固件，而且没人知道。

## 12. 构建列表 `GET /api/builds?source=&limit=50`

`limit` 默认 50，最大 500。按创建时间倒序。**列表按源过滤**：`source=immortalwrt` 只回 ImmortalWrt 页那一条流水线上的构建。

```json
{
  "count": 2,
  "builds": [
    {
      "id": "b20261125-043712-a1b2c3", "source": "immortalwrt", "status": "succeeded", "stage": "",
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
    "running": { "id": "b20261125-044011-x1y2z3", "source": "immortalwrt", "stage": "make image",
                 "started_at": 1795581600, "version": "24.10.7", "target": "ath79",
                 "subtarget": "generic", "profile_key": "8dev_carambola2" },
    "queued": [ { "id": "b20261125-044133-q4w5e6", "source": "openwrt", "queue_pos": 2 } ]
  }
}
```

> **`queue` 是全局快照，不是这一页的**（只有一个构建 worker，两页共用它）。
> 所以 `running.source` / `queued[].source` 必须留着：页头那句"另一页正在构建"就是靠
> `running.source === 另一页的源` 挑出来的。不这样做会怎样：本页自己跑起来时，
> 页头会显示"另一页正在构建"，用户会去另一页找那条根本不在那儿跑的构建。
> 也正因为只有一个 worker，两页的构建会互相排队 —— 这是正确性要求（共用一份 ImageBuilder 会互相污染），
> 不是限流。

| 字段 | 说明 |
|---|---|
| `status` | `queued` / `running` / `succeeded` / `failed` / `interrupted` |
| `stage` | 当前阶段名（`running` 时非空，其它时候是空串）。阶段名见 §10 |
| `queue_position` | 只有 `queued` 才有值：把 `queued` 那批按 `queue_pos` 排出来的名次（1 起）。**现算不写回**，所以同一条构建前后两次问可能变化 —— 这正是你要的语义 |
| `artifacts_kept` | `false` 表示产物文件已按保留策略删掉（记录、日志、sha256 都还在）。列表里就该显示"产物已清理" |
| `artifact_count` | `present=1` 的产物个数，用来判断"能不能下载" |
| `duration_secs` | 来自构建摘要；没跑完的构建是 `null` |
| `first_boot_install` | `true` = 第三方包走"首次开机安装"（构建期没校验装得上），详见 §13 的 `summary` |
| `queue.running` / `queue.queued` | 同一份队列快照（**含两个源**），页头上"正在构建 X，后面还排着 N 个"直接用它，不用自己扫列表；按 `source` 过滤才是"这一页的" |
| `source`（列表行） | 这条构建属于哪个源。老库升级上来的行都是 `immortalwrt`（迁移时加的列，默认值就是它） |

**串行**：`running` 最多一条。两条 `make image` 共用一份 ImageBuilder 会互相污染（A 上传的 ipk 会混进 B 的固件），所以队列一次只放一个 —— 排队不是限流，是正确性要求。

### 12.1 清除前的预览 `GET /api/builds/clear-preview?source=`

**只读**：一个字节都不删，只回答"你会删掉什么"。确认框里的每一个数字都来自这里 ——
前端不要自己数（要删的东西横跨数据库、本地磁盘、构建机三处，前端只看得见数据库那一处）。

```console
$ curl 'http://127.0.0.1:8080/api/builds/clear-preview?source=immortalwrt'
```

```json
{
  "source": "immortalwrt", "label": "ImmortalWrt",
  "builds": 23, "artifact_builds": 3, "artifact_files": 8, "artifact_bytes": 138412032,
  "ib_dirs": 1, "ib_bytes": 1610612736, "ib_error": null,
  "blocked": false, "blocked_builds": []
}
```

| 字段 | 说明 |
|---|---|
| `builds` | 该源的构建记录条数（含日志、产物清单、sha256） |
| `artifact_builds` / `artifact_files` / `artifact_bytes` | 其中"本地产物目录还在"的构建条数、文件个数、字节数。数字来自逐条遍历 `data/builds/<id>`，**只数文件**（不含目录自身占的空间） |
| `ib_dirs` / `ib_bytes` | 该源在 `ib_cache/` 里的工具链组合数与字节数。**按目录名前缀挑**（`immortalwrt-…` / `openwrt-…`），另一源的组合不在里面。字节数是 `du -sb`（含目录自身），与上一行的口径不同 —— 两处刻意都用"用户眼里的占用"，不强行统一 |
| `ib_error` | 工具链缓存扫不动时的原因（构建机连不上、目录权限不对）。有值时 `ib_dirs`/`ib_bytes` 都是 0，确认框那一行要显示"读不到"而**不是**"0 个组合" —— 那是另一个意思（真的没有缓存）。为什么不整次报错：记录与本地产物是一定清得掉的，为"读不到构建机"把按钮废掉不划算 |
| `blocked` / `blocked_builds` | **本页**有 `queued`/`running` 的构建时 `blocked=true`，`blocked_builds` 点名是哪几条。此时 §12.2 会回 409 |

**为什么 `blocked` 只看本页**：另一页正在跑的构建用的是另一源的 IB 组合与另一批构建目录，
跟这次要删的东西没有交集，拦着它没道理。反过来若本页有在跑的却放行，那次构建会中途发现
产物目录被抽走，报出来的错与真因毫不相干（"找不到文件"），排查的人根本联想不到是有人清了历史。

错误：400 `invalid_request`（缺 `source` 或值不认识，同 §10）。

### 12.2 执行清除 `POST /api/builds/clear?source=&ib=`

删掉**这一源**的构建记录与构建产物。**不可逆**，所以前端必须走 §12.1 的预览 + 二次确认。

| 参数 | 说明 |
|---|---|
| `source`（必填） | 清哪一源。缺了/不认识 → 400 `invalid_request` |
| `ib`（可选） | `1` / `true` = 连该源的工具链缓存一起清。默认不清 —— 删了下次构建要重新下载约 120 MB 的工具链，慢线可能几十分钟，这个代价要用户显式点头 |

```console
$ curl -X POST 'http://127.0.0.1:8080/api/builds/clear?source=immortalwrt&ib=1'
```

```json
{
  "source": "immortalwrt",
  "deleted_builds": 23, "deleted_events": 1204, "deleted_artifact_rows": 41,
  "artifact_dirs": 3, "freed_bytes": 138412032,
  "ib": true, "ib_dirs": 1, "ib_freed_bytes": 1610612736,
  "remote_build_dirs": [], "failed": []
}
```

| 字段 | 说明 |
|---|---|
| `deleted_builds` / `deleted_events` / `deleted_artifact_rows` | 从 `builds` / `build_events` / `artifacts` 三张表各删了多少行（一个事务） |
| `artifact_dirs` / `freed_bytes` | 删掉的本地产物目录个数与字节数 |
| `ib` | 这次**有没有按用户要求**连缓存一起清。`ib_dirs=0` 而 `ib=true` 表示要求了但没扫到/没删成 —— 看 `failed` |
| `remote_build_dirs` | 构建机上被一并清掉的残留构建目录名（`<workdir>/builds/<id>`，与库里的 id 求交集） |
| `failed` | 没删干净的路径 + 原因。**不影响"记录已删"这个结论**，但要显示出来，别只在日志里留一行 |

**执行顺序是刻意的：先删文件，最后删库。** 反过来（先删库）一旦删文件失败，
磁盘上就留下一批**没有任何记录指向**的孤儿目录 —— 保留策略是按 `builds` 表挑目标的，
再也扫不到它们，只能人工去 `rm`。现在这个顺序最坏情况是"记录还在、文件没了"，
那个状态页面本来就会显示（`artifacts_kept=false` → "产物已清理"），也能重试。

**扫不动构建机不中断**：残留目录与工具链缓存都要经 runner 去构建机上扫，
连不上时记进 `failed` 继续走，不为一句"构建机连不上"把整次清空中断
（用户只能再点一遍，而第二遍还是卡在同一个地方）。与 `sweep_stale_remote_builds` 同口径。

**没有源前缀的老缓存目录，两个源都不认领**：双源上线前落下的 `ib_cache/<key>` 目录名里
没有源信息，猜它是谁的风险比留着大 —— 它仍受 `ib_max_gb` 的 LRU 管（§16）。

错误：

| HTTP | code | 情况 |
|---|---|---|
| 400 | `invalid_request` | 缺 `source` 或值不认识 |
| 409 | `build_running` | 本页有构建在排队或正在跑。`detail.build_ids` 给出是哪几条，文案要点名 |

> 清的是**历史**，不是"当前这一条"。要中止一条正在跑的构建仍然只能等它跑完或重启服务（见 §13 末尾）。

## 13. 构建详情 `GET /api/builds/{id}`

详情**不需要 `source`**：记录行里存着它自己的源。`?build=<id>` 深链由**前端按源收口**
（2026-12-06 决定，见 `内部决策记录 05`）：每个构建页只认属于自己这一源的 id，
落到另一页时这一页**等同没有 `?build=`** —— 普通空态，不显示跨源说明、不给切页指引；
URL 原样保留，切回原来那页自动接回。接口本身仍不分源（跨源请求照样返回详情与文件），
收口是页面展示层的事，不是访问控制层的事。「id 不存在」是另一回事：页面上三句
「读不到」文案照旧（产物区 `build_not_found`、历史区「不在最近 N 条里」、回放区「读不到这条构建…」），
不顺手静默。

```json
{
  "id": "b20261125-043712-a1b2c3", "source": "immortalwrt", "status": "succeeded", "stage": "",
  "version": "24.10.7", "target": "ath79", "subtarget": "generic", "profile_key": "8dev_carambola2",
  "created_at": 1795581420, "started_at": 1795581422, "finished_at": 1795581510,
  "queue_pos": 1, "queue_position": null,
  "err_code": null, "err_text": null,
  "spec": { "...": "脱敏后的 spec，两类口令是空串" },
  "secret_flags": { "pppoe_password": true, "root_password": true },
  "root_pw_hash_set": true,
  "artifacts": [
    { "name": "immortalwrt-24.10.7-ath79-generic-8dev_carambola2-squashfs-sysupgrade.bin",
      "kind": "sysupgrade", "filesystem": "squashfs", "size": 8126464,
      "sha256": "…64 位…", "present": true, "origin": "build", "built_here": true,
      "note": "", "url": "/api/builds/…/artifacts/…" },
    { "name": "immortalwrt-24.10.7-ath79-generic-8dev_carambola2-initramfs-kernel.bin",
      "kind": "kernel", "filesystem": "initramfs", "size": 8446979,
      "sha256": "b7365aca…75fef", "present": true, "origin": "official", "built_here": false,
      "note": "", "url": "/api/builds/…/artifacts/…" }
  ],
  "artifacts_kept": true,
  "event_count": 214,
  "summary": {
    "duration_secs": 88,
    "ib": { "key": "24.10.7-ath79-generic", "reused": true },
    "overlay_sections": ["hostname", "lan_ip", "pppoe", "ipv6_off", "root_password"],
    "root_password_set": true,
    "packages_requested": ["curl"],
    "thirdparty_packages": ["mytool"],
    "manifest_packages": 214,
    "artifacts": [ { "name": "…", "kind": "sysupgrade", "size": 8126464, "sha256": "…" } ],
    "missing_official_images": ["immortalwrt-…-initramfs-kernel.bin"],
    "official_reference_artifacts": ["immortalwrt-…-initramfs-kernel.bin"],
    "image_formats": { "grub_images": true, "grub_efi_images": true, "iso_images": false, "qcow2_images": false, "vdi_images": false, "vmdk_images": false, "vhdx_images": false, "target_rootfs_squashfs": true, "target_rootfs_ext4fs": false, "target_rootfs_targz": false, "target_rootfs_partsizes": 300 },
    "disabled_official_images": [ { "name": "immortalwrt-…-x86-64-combined-ext4.img.gz", "symbol": "CONFIG_TARGET_ROOTFS_EXT4FS", "gates": [ { "symbol": "CONFIG_TARGET_ROOTFS_EXT4FS", "enabled": false }, { "symbol": "CONFIG_GRUB_IMAGES", "enabled": true } ] } ],
    "extra_image_artifacts": ["immortalwrt-…-x86-64-rootfs.ext4.gz"],
    "compressed_image_variants": [ { "name": "immortalwrt-…-ext4-combined-efi.qcow2", "file": "immortalwrt-…-ext4-combined-efi.qcow2.gz" } ],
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
| `spec` | 脱敏后的配置，可以直接回填表单（除了两类口令） |
| `root_pw_hash_set` | 构建机上算过 root 哈希没有。排队中的构建是 `false`（还没算），别当成"没设密码" |
| `artifacts[].present` | 只有 `true` 的才能下载；`false` 的下载接口回 409 |
| `artifacts[].kind` | `sysupgrade` / `factory` / `kernel` / `manifest` / `other`，用来分图标。`manifest` 是 ImageBuilder 生成的包清单（官方发布时会剥掉它，但它是"包到底装没装进去"的唯一凭据），可以下载 |
| `artifacts[].url` | 该产物的下载地址，直接用，别自己拼 |
| `artifacts[].origin` / `built_here` | `build`=本次 ImageBuilder 做出来的；`official`=**官方原始文件**，因为 ImageBuilder 根本不产出这类文件（不重编内核），我们按官方 `sha256sums` 校验后附进来给救砖用。`origin=official` 的文件里**没有**用户加的包、也没有他填的配置，前端必须显式标注，否则用户会以为自己的 curl 在这份固件里 |
| `summary.overlay_sections` | 这次真写进 uci-defaults 的配置块（机器名，顺序即脚本里的顺序），现在只有这几类：`hostname` 主机名 / `lan_ip` LAN IPv4 / `pppoe` WAN 改 PPPoE / `ipv6_off` **不保留 IPv6（`ipv6: false`，彻底禁用）** / `root_password` root 口令。没填的项不会出现在这里 —— 空数组是"你什么都没配"，不是"注入失败"；默认（保留 IPv6）时 `ipv6_off` **不在**这里，因为官方配置一个字没动 |
| `summary.missing_official_images` | 官方 `images[]` 里列了、但这次 ImageBuilder 没产出的文件名。**不等于构建失败**（ImageBuilder 对某些机型不产 `initramfs-kernel.bin`），但要在页面上说明白，否则用户会以为少了固件 |
| `summary.official_reference_artifacts` | 上表里 `origin=official` 那几个文件名（= 本机没做、附的官方原件）。空数组说明官方列的文件 ImageBuilder 全做出来了 |
| `artifacts[].note` | 空串 = 正常。三个非空值（前端必须把它显示成人话，见 §14）：`not_in_official_list` = 这个文件是本次按你选的格式多做出来的（官方清单没有）；`disabled_by_choice` = 官方清单里有、但因为你在第 7 步关了对应开关所以**故意没做** —— 这是「按你的选择」，不是构建故障；`compressed_variant` = 官方列的是未压缩名，本次实际落盘的是同名 `.gz`（去那条下载）|
| `summary.image_formats` | 第 7 步 10 个开关**写进 `.config` 后 grep 回读**到的生效值（不是前端提交值 —— 提交值可能和生效值不同：ib 缓存被手改过时日志里会有 `image_format_unexpected_value`）。老构建没有这个字段（缺省 = 不知道，历史页显示「该构建没有记录」） |
| `summary.image_formats.target_rootfs_partsizes` | 同一次 grep 回读里 `CONFIG_TARGET_ROOTFS_PARTSIZE` 的**生效值**（MiB）：历史页靠它回答“那次出的盘到底多大”。数字 = 本次 `.config` 里确实有这一行（覆盖写的、机型自带的、或安全网补的都算）；`null` = 本次压根没有这一行（机型不认该符号且没触发安全网，或只勾了 ISO/targz）。老构建没有这个 key → 显示「该构建没有记录」，不拿默认值冒充。为什么写这个值、机型原值是多少，都在同一次构建的日志里（`stage=注入配置`，每行都点名“机型原值 → 本次值”或“沿随机型”） |
| `summary.disabled_official_images` | 官方清单里被用户关掉的开关点名没产出的条目 `{name, symbol}`。它与 `missing_official_images` **刻意分开**：前者是「你让它别做的」，后者是「ImageBuilder 做不出来/构建真失败了」，混在一起用户就没法区分「我的选择生效了」和「构建坏了」。2026-12-04 起条目多一个 `gates` 数组：这条产物在生产线上每道门的本次状态（根文件系统底盘 → 格式开关 → 引导二级门）。只有 `symbol` 一个归因会出现「你勾的是 VMDK、看到的却是 EXT4FS 没勾」的误导，门链把每一道门说全（`内部设计记录 04` §9.10）；老构建没有这个字段 |
| `summary.extra_image_artifacts` | 产物目录里出现、但官方清单没有、且扩展名在镜像白名单里的文件（第 7 步勾了 ext4/targz/虚拟盘时会出现）。它们可以下载，产物区要标注「官方清单没有此文件，本次按你选的格式生成」 |
| `summary.ib.reused` | 这次有没有命中 `ib/` 缓存（`false` = 真下了一次） |
| `summary.artifacts_pruned` / `summary.ib_evicted` | 这次收尾时保留策略删了什么：前者是被清掉产物文件的**其它**构建 id（设置页 `keep_build_artifacts`，§16，默认 10，**按源各算 N 个** —— 两边各留最近 10 个，不会一边的构建把另一边的产物挤掉），后者是被 LRU 淘汰的 `ib/` 组合目录（`IWRT_IB_MAX_GB`，默认 20 GB）。两者都只是"发生了什么"的记录，**不影响本次构建结论**；对应的人话说明在同一次构建的日志 `stage=清理` 里 |
| `summary.thirdparty_packages` | 本次实际要烘进固件的第三方**包名**（不是文件名）：ipk 读 `control` 里的 `Package`，apk 读 `.PKGINFO` 的 `pkgname`，25.12 官方 apk 是 ADB 二进制格式读不到字段时按文件名切（`htop-3.5.3-r1.apk` → `htop`）。填了「包名」则这份名单已按白名单收窄（= 扫到的 ∩ 用户填的）。这些名字会被一并送进 `make image` 的 `PACKAGES`，并且逐个到 manifest 里核对 —— 没对上就判失败（`thirdparty_not_in_manifest`） |
| `summary.thirdparty_in_repo` | 只放进 ImageBuilder 的 `packages/`、**没**写进 `PACKAGES` 的第三方包名（即归档里没被「包名」选中的那几个）。为什么要记：像 `mihomo-alpha` 这类会被 apk 当依赖自己挑一个进固件（官方 25.12.2 仓库里没有 mihomo），manifest 里会出现、但不在本次指定名单里；不记一行事后没法回答“这个包哪来的” |
| `summary.thirdparty_from_cache` | 本次哪几条第三方地址是直接从 `repo-cache/` 拿的（**没走网络**）；命中那条的日志同时写了 `sha256` 与缓存时间，这就是“内容对不对”的比对材料（见 §7 `thirdparty_refresh`）。没这个字段 = 该构建在缓存机制上线前（历史页显示“没记录”，不猜） |
| `summary.thirdparty_refresh` | 那次构建是不是送了 `true`（全部重新下载） |
| `summary.repo_cache_pruned` | 本次因超设置页的第三方包缓存上限（§16）被 LRU 删掉的缓存条目数（删了只是下次多下一次） |
| `summary.ib_packages_purged` / `ib_index_refreshed` / `ib_rootfs_purged` | 开头与收尾各清了一次共享 ImageBuilder 缓存：删掉的残留包数 / 刷掉的索引数 / 删掉的半截 rootfs 目录数（见 `内部设计记录 04` §9.7） |
| `summary.ib_purge_detail` | 真删过东西才写：`before_packages` / `before_rootfs_dirs` / `after_packages` / `allowlist_missing`（缺官方清单 → 残留包没敢清） |
| `summary.first_boot_install` | `true` 表示第三方包**没有**烘进固件，改成首次开机安装；同时意味着**构建期没有验证过它能装上**（离线装 apk 这条路在 ImageBuilder 里不通，见 `内部设计记录 04` §4）。前端要把这句话原样显示出来 |

失败态的取数建议：`status` 变成 `failed` 后，页面显示 `err_code` + `err_text`，并把 `GET /api/builds/{id}/events?from=<最后一条>` 的尾巴也拉一次 —— 三段式摘要之外，用户往往还要看上下文才知道怎么改。

错误只有一个：404 `build_not_found`（id 不存在，同 §10）。`status=failed` 不是 404 —— 失败的构建也要能拿到详情、日志与（若还在的）产物清单。

> 没有“取消构建”接口，也**没有按 id 删除单条构建**的接口（P2 未实现）。队列是串行的，
> 要中止只能等它跑完或重启服务（重启会把 `running` 标成 `interrupted`，见 §15 的 `server_restarted`）。
> 前端不要自己猜一个 `DELETE /api/builds/{id}`。
> 2026-12-05 加的是**按源整片清除**（§12.1 / §12.2），粒度是"这一页的全部历史"，
> 不是单条 —— 单条删除要么做成"删了记录、文件谁管"的半截事，要么就得连带处理
> 保留策略的计数，两者都比"整片清、清完重来"复杂得多。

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

**为什么下载有白名单**：`BIN_DIR` 里可能出现我们认不出来源的文件（例如 ImageBuilder 自己留下的临时物）。把来路不明的字节当成"你的固件"发给用户，比拒绝下载更糟。默认只放行官方清单里的名字，对不齐的文件以 `present=0` 记录在产物清单里，看得到、下不了。

**第 7 步带来的两个例外**：

- 官方清单没有、但扩展名在**镜像类白名单**（`.img .img.gz .img.xz .bin .iso .qcow2 .vdi .vmdk .vhdx .tar.gz .cpio.gz` 加虚拟盘的压缩变体 `.qcow2.gz .vdi.gz .vmdk.gz .vhdx.gz`）里的文件：`present=1` 可下载，`note="not_in_official_list"`。它们几乎必然是所选格式做出来的（勾 vdi 却冒出个 `.qcow2` 是没道理的），文件名可核对。不在白名单且不在官方清单的照旧 `present=0`。
- 官方清单有、对应开关被用户关了：`present=0`，`note="disabled_by_choice"`。它的 409 文案与"ImageBuilder 不产"那条**必须分开** —— 前者问"要不要重新勾上再构建"，后者问"要不要重跑/换机型"。

**第 7 步的第三种情况：压缩变体 `compressed_variant`**（真机二轮实测，armsr 与 x86 都有）：官方清单列的是未压缩名（`ext4-combined-efi.qcow2`、`.vmdk`、`.vhdx`），但 ImageBuilder 对 ext4 底盘的虚拟盘**总是 gzip 后才落进 BIN_DIR**（只有 `.qcow2.gz`/`.vmdk.gz`/`.vhdx.gz`，未压缩原名根本不存在）。
这时产物清单里出现两行：
- 未压缩名那行 `present=0`、`note="compressed_variant"`（不可下载，只指路）；
- 同名 `.gz` 那行进镜像类白名单 → `present=1` 可下载（`note="not_in_official_list"`）。
`summary.compressed_image_variants` 给出 `[{name（官方名）, file（实际落盘的 .gz 名）}]` 配对；告警 code `artifact_compressed_variant`。
不做这个互认会怎样：用户同时看到「qcow2 没产出（ib_does_not_produce）」和「多了个来路不明的 .gz」两条互相矛盾的提示 —— 其实文件就在列表里，只是压缩过。点未压缩名的下载会 409，文案指向配对的 `.gz` 行。

非镜像类对不齐文件保持 `present=0`：白名单只放行能对上格式语义的扩展名，其它一律拒 —— 放行"看起来像东西"的文件，就是把来源不明的字节当固件发出去。

## 15. 构建相关 code 全表（前端按 code 分支，别按文案）

失败看 `GET /api/builds/{id}` 的 `err_code`（`status=failed|interrupted` 时有值）；
过程中冒出来的告警看 `summary.warnings[].code` 和 SSE 帧里的 `code`。

### `err_code`

| code | 阶段 | 用户下一步该查什么 |
|---|---|---|
| `env_check_failed` | 体检 | 构建机不满足条件（SSH、出网、磁盘、缺工具、目录不可写）。同 §9 的 `items[].code` 有更细的原因 |
| `image_format_needs_rootfs` | 体检 | 「根文件系统底盘」兜底（提交校验的同一条，见 §11 `image_format_needs_rootfs`）：老配方 / 老草稿 / 直接 POST / 已在队列里的历史 spec 没在提交时拦住，构建开头在下载工具链**之前**再拦一次。**下一步：第 7 步勾 squashfs 或 ext4**（ISO / 虚拟盘 / 整盘都要它当底盘）。实测（构建 `b20261204-102121-a8717d`）：x86 只勾 UEFI 引导 + VMDK 时 `make image` 退出码 0、约 585 s，产物只剩 `kernel.bin` + manifest —— 没有任何能刷的镜像 |
| `unknown_coordinate` | 工具链 | 版本/target/subtarget 不在官方元数据里，先刷新（§2/§3） |
| `toolchain_failed` | 工具链 | `sha256sums` 或 ImageBuilder 包下载/校验失败：多半是构建机出网或官方站抖动 |
| `overlay_failed` | 配置注入 | 生成/上传 uci-defaults 脚本失败（构建机目录不可写、`openssl` 缺失） |
| `image_format_tool_missing` | 配置注入 | 第 7 步选的格式需要构建机上没有的外部工具（qcow2/vdi/vmdk/vhdx → `qemu-img`；ISO → `mkisofs/genisoimage/xorrisofs` 全无，系统 PATH 与 IB 自带 host/bin 都查过）。**在下载包之前**就拦。不拦的话：make 先花 4 分钟上下下载装包，最后挂在组镜像那步只留一句 `WARNING: Install qemu-img to create VDI/VMDK images` + 退出码 1，现象像包出问题 |
| `image_format_config_write_failed` | 配置注入 | 改写 `<IB>/.config` 这条链上任一步失败：文件不在（解压不完整）、下载/写回失败、生成的内容自检没过、写完 grep 回读不到块。宁可不构建也不带着没验证过的 `.config` 跑 make —— 那会做出**格式和你选的不一样**的固件，而且全程绿色 |
| `wgetrc_failed` | `make image` | 写 wget 重试配置失败（构建目录不可写） |
| `make_image_failed` | `make image` | 真正做镜像失败。`err_text` 是三段式：阶段 / 执行的命令 / 第一条报错。**“第一条报错”现在是一整块 apk/opkg 报错（含 `required by:` 那几行），不是 `make[…]: *** [package_install] Error 5` 这种 make 记账行** |
| `missing_build_tool` | `make image` | **构建环境缺可执行文件**，与机型、选包、网络无关（`err_text` 会明说这一点，免得用户去改本来没错的包名）。只认两种原文：Python 的 `FileNotFoundError: [Errno 2] No such file or directory: 'X'`（名字带 `/` 的不算 —— 那是缺文件不是缺程序）与 shell 的 `bash: X: command not found`。实测（构建 `b20261203-213010-1af733`，OpenWrt snapshots / airoha-an7583）：镜像已经组完（FIT 的 kernel/fdt/rootfs 都在），IB 还剩生成 `profiles.json` 一步，snapshots 上 `scripts/json_overview_image_info.py` 在里面调 `git rev-parse HEAD`，而镜像里没带 git → Python 抛 `FileNotFoundError` → 该 make 目标失败 → 整条 `make image` 退出码 2。补法按模式给：本机模式 = 改 Dockerfile 运行层并重建镜像（容器里没 sudo）；ssh = `sudo apt-get install -y git`。**不自动重跑**，且判定排在网络抖动**之前**（缺程序是确定性的，重试只是白等约 3.5 分钟）。体检已同步探 `git`，正常情况会在构建前就以 `missing_tool` 拦下；真走到这里说明用的镜像/构建机跟体检时不是同一台。release 分支（24.10 / 23.05 / IWRT 25.12.2）的脚本不调 git，不受影响 |
| `packages_unresolvable` | `make image` | 装包时 apk/opkg 解不出依赖（`ERROR: unable to select packages:` + `xxx (no such package)` + `required by: …`），并且**已经自动重跑过一次**。`err_text` 会点名缺哪个库、谁依赖它、以及这些包是不是用户加的。`snapshots` 上常见原因是 target / arch 两侧包索引不同期（见 `repo_index_skew`）。**注意先后**：如果日志里同时有 `WARNING: updating and opening …packages.adb: unexpected end of file`，那是官方索引**没拉到**（apk 手里一个索引都没有，于是所有包都显示"不存在"）—— 先按瞬时故障重跑，只有第二次仍解不开才走到这里。\n而索引 EOF 的第一嫌疑人**不是上游**：真机上定位过一次是我们自己传给我们的 `WGETRC` 权限太紧（0600），IB 里 apk 的取包助手跑在 fakeroot 里，那个状态的 wget 读不动它 → 索引取回空文件 → 全线 EOF（见下一行 `wgetrc_unreadable`） |
| `packages_conflict` | `make image` | 包**互斥**：apk 报 `ERROR: unable to select packages:`，但段里是 `conflicts:` 行而不是 `(no such package)`。实测（构建 `b20261201-153243-6abe9f`）：一条第三方包归档（`nikki_x86_64-openwrt-25.12.tar.gz`）里同时放了 `mihomo-alpha` 与 `mihomo-meta`，两者都提供虚拟包 `mihomo`、又互相 conflicts，两个一起进 `PACKAGES` 时 apk 无解。`err_text` 会点名互斥的两个包、它们争哪个虚拟名，并给出下一步：去那条第三方包的「包名」框里只留一个（没选中的包文件仍留在 ImageBuilder 的本地仓库里，当依赖用时 apk 会自己挑）。**不自动重跑**：互斥是确定性的，重跑必然一样，白等几分钟 |
| `wgetrc_unreadable` | `make image` | `make` 里的 wget 报 `WGETRC points to <文件>, which couldn't be accessed because of error: Permission denied.`。这条会连锁出索引 EOF + 一片"不存在"，长得极像网络问题。原因：IB 里 apk 的取包助手在 `fakeroot` 下（自认为 uid 0），GNU wget 在那种状态读不动 0600 的配置文件；本仓库改用 `Runner::write_public`（0644）写这个文件。日志里 `wgetrc 就位：-rw-r--r--… \| euid=… egid=…` 那行就是案发现场 || `repo_bad_url` | 第三方包 | 链接不是 http(s) 或后缀不支持（只收 `.ipk`/`.apk`/`.tar.gz`/`.tgz`/`.zip`）。“根本不是文件”的形状问题现在提交时就被 `bad_url_shape` 拦（§11），走到这里的多是下载后才发现的意外 |
| `repo_download_failed` | 第三方包 | 下载非 2xx（404 会写明 URL 与状态码）或超限 |
| `repo_too_large` | 第三方包 | 单个包超过 200 MiB |
| `repo_unpack_failed` | 第三方包 | 归档解不开 |
| `repo_no_valid_package` | 第三方包 | 解开以后一个 `.ipk`/`.apk` 都没有 |
| `repo_package_not_found` | 第三方包 | 用户在「包名」框里填的名字在这个来源扫到的包里找不到。`err_text` 会把**扫到的全部包名**列出来（可直接拄）。为什么硬拦：这个名字既不会进 `PACKAGES`、也不会进 `thirdparty` 名单，最后的 manifest 核对（`thirdparty_not_in_manifest`）根本不会查它 —— 不拦的现象是“页面绿色、刷完机固件里就是这个包没有” |
| `repo_invalid_package` | 第三方包 | 包本身不能用：ipk 缺 `control`/必填字段；apk 用构建机上的 `apk mkndx` 验失败（25.12 的官方包是 ADB 格式，见 `内部设计记录 04` §4.5） |
| `thirdparty_not_in_manifest` | 产物 | `make image` 退出码 0，但固件的 manifest 里没有指定的第三方包 —— 固件不是用户要的东西，**故意判失败**（与 `packages_not_in_manifest` 的区别见 `内部设计记录 04` §8.2）。下一步：检查这个包是不是匹配机型的 arch |
| `repo_deploy_failed` | 第三方包 | 复制进 `<IB>/packages/` 失败（构建机侧） |
| `artifact_failed` / `artifact_missing` | 产物 | 算 sha256 失败，或 `make image` 退出码 0 但**官方清单上的条目一个都没真落盘**（2026-12-04 收紧：判据是「与官方 `images[]` 对齐且真落盘」的行；官方清单外的 `kernel.bin` / `rootfs.tar.gz` / 自造格式走 `not_in_official_list`，不再单独把构建洗成成功；官方原件补产在这道闸**之后**，救不了它）。`err_text` 按状态点名根因与修法：squashfs 与 ext4 都没勾 → 「没有任何根文件系统，第 7 步勾一档」；有底盘但官方条目全被归 `disabled_by_choice` → 「勾的格式对这机型官方清单没有一条能落盘」；官方条目是 ImageBuilder 根本不产的那类（如只列 `…-initramfs-kernel.bin` 的机型）→ 「本工具在这些机型上做不出带你的修改的固件」。机制见 `内部设计记录 04` §9.10 |
| `fetch_failed` | 回传 | SFTP 回传失败或本地写入失败 |
| `ssh_failed` | 任意 | SSH 会话本身挂了（网络/构建机重启），日志里最后一段能看到断在哪 |
| `secrets_lost` | 取配置 | 排队期间服务重启，明文口令只活在内存里 → 必须重新提交（不能"照常构建"，那会做出没有 root 口令的固件） |
| `server_restarted` | 任意 | 构建跑到一半进程被杀，重启后由 `recover_interrupted()` 标成 `interrupted`（不是卡死） |

### 告警 / 错误行 `code`

| code | 级别 | 意思 |
|---|---|---|
| `ib_does_not_produce` | warn | 官方 `images[]` 里的这个文件 ImageBuilder 不产出（典型是 `initramfs-kernel.bin`）；回传阶段会补官方原件并标 `origin=official` |
| `artifact_disabled_by_choice` | warn | 官方清单里的这个条目因第 7 步关了开关而没产出（点名是哪个开关）。与 `ib_does_not_produce` 严格分开：那是构建问题，这是你的选择生效了 |
| `artifact_not_in_official_list` | warn | 产物目录里有官方清单没有、但扩展名属于镜像类白名单的文件（勾了 ext4/targz/虚拟盘常见）。已放行下载，产物区标注「官方清单没有此文件，本次按你选的格式生成」 |
| `artifact_compressed_variant` | warn | 官方清单列的是未压缩名（`ext4-combined-efi.qcow2/.vmdk/.vhdx`），本次 make 落盘的是同名 `.gz`。未压缩名那行 `note=compressed_variant` 指路、`.gz` 那行可下载 —— 不算缺产（见 §14）。armsr 与 x86 的 ext4 底盘虚拟盘实测这样 |
| `image_format_unexpected_value` | warn | grep 回读发现某开关的值不是 `y` 也不是 not-set（比如有人手改过 ib 缓存里的 `.config` 写了 `=n`）。make 的 `ifdef` 只认「定义且非空」，按启用对待；这行日志说明**实际生效的可能和你勾的不一样** |
| `image_format_boot_noop_on_target` | warn | 第 7 步的引导开关（`GRUB_IMAGES`/`GRUB_EFI_IMAGES`）在**这个机型上不门控产物**（机型 Makefile 不读它，或 Kconfig 里没这一项），勾了不会多产任何文件。不拦只说破：拦下来会让 armsr 这类机型两个都关时被挡住，而那个配置本来能正常出 `combined-efi`（见 `内部设计记录 04` §9.8；界面上这类开关已置灰） |
| `official_reference_unverifiable` | warn | 官方清单里没有该文件的 sha256，没法证明抓到的原件没坏，所以**不附** |
| `package_format_mismatch` | warn | 第三方包格式和该版本的官方包管理器不符（24.x 期望 ipk、25.x 期望 apk）。不硬拦：混用有时确实装得上 |
| `manifest_missing` | warn | 产物里没有 `.manifest`，没法核对固件到底装了哪些包 |
| `packages_not_in_manifest` | error | 指定的可选包不在 manifest 里 —— 固件很可能没装上它们 |
| `factory_packages_missing` | error/warn | 出厂包不见了；缺 Web UI / WiFi / 首刷默认设置这类是 error，其它多半是官方改了包名（加 ABI 后缀） |
| `unexpected_packages` | warn | manifest 里出现了预期之外的包（缓存没清干净或 profile 变了） |
| `disk_low` / `disk_critical` / `disk_unknown` | warn/error | 构建机磁盘水位 |
| `wgetrc_probe` | warn | 写好的 wgetrc 连 `test -r` 都没过（权限/属主与 `user:` 不一致），日志给出 `ls -l` 与 euid/egid。注意它**抓不到**上面那条 fakeroot 读不动的情况，所以权限位要打出来给人看 |
| `repo_all_packages_selected` | warn | 没填「包名」且这个来源扫到 ≥ 2 个包：**全部会烘进固件**，日志里把名单逐个列出。为什么只 warn：单个直链本来就没得选，归档里多包也不必然坏。为什么必须 warn：实测一个 nikki 归档里 `mihomo-alpha` 与 `mihomo-meta` 都提供 `mihomo`、又互相 conflicts，两个一起进 `PACKAGES` 时 apk 直接无解（→ `packages_conflict`）；不列名单的话用户根本该滛哪一个 |
| `repo_probe` | warn | 网络类失败后，在**同一个构建执行处**对 `<IB>/repositories` 里每个地址做一次 curl，一行一个：`<url> -> <http_code> <字节> <耗时>`。判读：`200 + 正常大小` = 地址没问题，问题在 apk 那次取法或本机 TLS 链路（代理 / 透明网关 / MTU / IPv6）；`000` / 超时 / 大小不对 = 就是这台机器的链路或上游。这份结果也会拼进最终 `err_text` |
| `repo_probe_failed` | warn | 自证命令本身没跑成（比如 IB 目录都不在） |
| `transient_retry` | warn | `make image` 撞到网络类报错，整条命令重跑一次。判定**先看瞬时信号再看依赖解不开**：真机实测过官方索引拉断（`unexpected end of file`）时 apk 会吐一大片 `(no such package)`，长得跟配置错误一模一样，按"包不存在"处理就等于既不重试又把用户往错方向引。重试不是立刻：会先做 `repo_probe` 自证再等 10 s（官方站/CDN 抖动一般几秒到几十秒，立刻重跑等于没等） |
| `repo_index_skew` | warn | 官方 target / arch 包索引不同期（`snapshots` 专属，日志里带两侧日期与相差天数）。不拦构建，但最后的装包可能解不出依赖（→ `packages_unresolvable`）。体检阶段就会发，赶在下载工具链之前 |
| `cores_unknown` | warn | 读不到 `nproc`，按 4 路并发跑 |
| `too_large` / `symlink_skipped` | warn/info | 第三方归档里的超限文件 / 软链接（软链接只列出不部署，防穿越） |
| `residue_left` | warn | 收尾没删干净的东西（远端构建目录或 IB 里上传的包）。只说明"有残留"，不改变构建结论 |
| `image_config_restored` | warn | 这次要改的 `<IB>/.config` 与上次写回的（`.iwrt-ib-config.last`）不一致 = 有人手改过或被别的工具改过。已按官方原件（`.iwrt-ib-config.orig`）重写，**那份改动已丢弃**（见 `内部设计记录 04` §9.2） |
| `ib_packages_not_purged` | warn | 这份 ib 缓存缺官方包名单（机制上线前解压的老缓存），本次**没清** `<IB>/packages/` 里的残留包。为什么不清：分不清哪个是官方自带的 `libc`/`kernel`，多删一次的后果是一句不相干的 `Unable to find a kernel for the target`。重跑一次该组合的构建会从留下的 `.tar.zst` 补建名单 |
| `ib_purge_failed` | warn | 共享 ImageBuilder 缓存没清成（带路径与原因）。不改构建结论，但下一次可能看到上一轮的残留包或半截 rootfs |
| `repo_cache_note` | warn/info | 下载缓存的一句话：命中了哪一天哪个 sha256 的文件、条目大小与记录对不上（已丢掉重下）、写回缓存失败（本次照常，只是下次还要重下） |
| `repo_cache_pruned` | warn | `repo-cache/` 超过设置页的第三方包缓存上限（§16），按最久未用删了哪几个条目（只是下次要多下一次） |
| `repo_cache_prune_failed` | warn | 缓存体积检查/清理没跑成（磁盘可能继续涨） |
| `first_boot_install` | warn | 第三方包走"首次开机安装"（构建期没验证过能装上） |
| `env_fixed` | info | 体检顺手修好了什么（实测：缺 `zstd` 时 `sudo apt-get install -y zstd`） |
| `package_index_info` | info | 包索引信息（包数、抓取时间） |

注：`warnings[].code` 是**去重后**的集合（同一 code 发多次只记一次），所以它能回答"这次构建遇到过哪类问题"，
不能回答"发生了几次"。次数在日志行里。

## 16. 设置 `GET/PUT /api/settings`、`POST /api/settings/ssh-test`、`POST /api/settings/source-test`

可调项（构建位置、SSH 连接、并发、保留与缓存上限、元数据刷新）存在 `app.db` 的 `settings` 表（单行），
**不再是环境变量**：`.env` 里出现 `IWRT_BUILDER_MODE`、`IWRT_SSH_*`、`IWRT_WORKDIR` 等老键会被启动时
逐条 warn 后忽略（清单见 [`数据与配置.md`](数据与配置.md) 与 `compose.yaml` 里的注释）。数据目录（`IWRT_DATA_DIR`）**故意不在这里** ——
`app.db` 就住在数据目录里，先有鸡先有蛋，所以它只能来自环境，也永远不会出现在任何响应里。

### `GET /api/settings`（真实响应，空表 = 全默认）

```json
{
  "builder_mode": "local",
  "ssh": { "host": "", "port": 22, "user": "", "password_set": false, "password_mask": "", "connect_timeout_secs": 15 },
  "ib_max_gb": 20,
  "repo_cache_max_gb": 2,
  "keep_build_artifacts": 10,
  "build_jobs": null,
  "auto_refresh": true,
  "refresh_interval_hours": 6,
  "snapshots_ttl_hours": 24,
  "workdir": "/data/builder",
  "ib_cache_dir": "/data/ib_cache",
  "locked": false,
  "sources": [
    { "source": "immortalwrt", "label": "ImmortalWrt", "env_key": "IWRT_DOWNLOAD_BASE",
      "base_url": "https://downloads.immortalwrt.org", "default_base_url": "https://downloads.immortalwrt.org",
      "using_default": true, "read_only": true },
    { "source": "openwrt", "label": "OpenWrt", "env_key": "OWRT_DOWNLOAD_BASE",
      "base_url": "https://downloads.openwrt.org", "default_base_url": "https://downloads.openwrt.org",
      "using_default": true, "read_only": true }
  ],
  "common_packages": {
    "immortalwrt": {
      "source": "immortalwrt", "label": "ImmortalWrt", "env_key": "IWRT_COMMON_PACKAGES",
      "value": "luci curl zsh", "count": 3,
      "default": "luci curl zsh", "default_count": 3,
      "from": "env", "cleared": false, "restore_default_available": true
    },
    "openwrt": {
      "source": "openwrt", "label": "OpenWrt", "env_key": "OWRT_COMMON_PACKAGES",
      "value": "", "count": 0, "default": "luci tcpdump", "default_count": 2,
      "from": "empty", "cleared": true, "restore_default_available": true
    }
  },
  "limits": {
    "build_jobs": { "min": 1, "max": 64, "hint": "允许范围 1-64；留空 = 按 nproc。容器有 CPU/内存上限时不设，可能把容器 OOM kill（连 Web 一起没）" },
    "ssh_port": { "min": 1, "max": 65535, "hint": "允许范围 1-65535；端口必须在 1-65535" }
  }
}
```

- **口令永不回显**：只有 `ssh.password_set`（bool）与 `ssh.password_mask`（`"••••••••"` 或空串）。
  口令明文存库是拍板的决策（README「构建在哪跑」 / 内部决策记录 05），但接口层面也不给拿回明文的路径。
- `workdir` / `ib_cache_dir` 是**只读展示**：由数据目录派生（`<IWRT_DATA_DIR>/builder`、`<IWRT_DATA_DIR>/ib_cache`），
  改不了。派生结果**总是绝对路径**：`IWRT_DATA_DIR` 给了相对值（或不给、默认 `./data`）时按服务进程的启动目录展开 ——
  本机模式的构建子进程 cwd 固定在 `/`，相对路径在子进程里会指错地方。响应里没有任何 `data_dir` 字段（有测试钉住这一点）。
- `limits` 把每个数字字段的后端范围与提示原样带给前端，**前端校验与红字文案就吃这个**，别再手写一份区间。
- `locked=true` 表示有构建正在跑：表单该置灰；这只是提示，真正的闸在 PUT。
- **`common_packages` 是两份「常用包」清单（每个下载源一份）的三态快照**：
  `value` 是**归一化后**的生效值（小写、去重、按 `luci* → 其它 → lib* → kmod*` 分层排序，层内字典序 ——
  排序只有后端这一处，前端不许再排一遍，否则两处规则会漂），`count` 是名字个数。
  `from` 说明这份生效值是哪来的：`env`（库里从没存过 → 用 `.env` 的那个 `env_key`）、
  `db`（在设置页存过自定义值）、`empty`（存过一次"清空"且生效值为空）。
  `default` / `default_count` 是 `.env` 那份（点「恢复默认」要填回的东西），
  `restore_default_available=false` 表示 `.env` 里那份本身是空的 → 恢复默认按钮该禁用。
  `cleared=true` 单独给出来，是因为界面要显示「已清空」而不是"用的是默认值"：
  这两态在库里是两个不同的值（空串 vs NULL），混成一个显示就没有"恢复默认"的入口了。
  为什么这两个默认值放 `.env` 而不是编在代码里：`.env` 是唯一真源，
  代码里再藏一份常量的话，改了 `.env` 却还看到老清单，你只会怀疑 `.env` 没生效。
- 这两项**也在 409 闸里**：有构建在跑时 PUT 带 `iwrt_common_packages` / `openwrt_common_packages`
  → 409 `build_running`（与其余可调项同一口径；不拦的后果是构建中途清单被换，日志里的包名与页面对不上）。
- `sources[]` 是**只读**区（每个元素 `read_only: true`）：显示两个源当前真正生效的基址、它是哪来的
  （`using_default=true` = 没配 .env 或被回落；false = 来自那个 `env_key`），旁边各一个「测试连接」。
  为什么放设置页而不是只写在 README：部署的人第一反应就是去设置里找"下载源"，
  那里必须能看到当前生效值（并指回 `.env`），否则他会去改 .env 之外的地方、或以为自己改成功了。
- **这里改不动下载源**：PUT 里出现 `download_base` / `openwrt_download_base` / `IWRT_DOWNLOAD_BASE` /
  `OWRT_DOWNLOAD_BASE` → 400，实测：

  ```json
  { "error": { "code": "invalid_request", "detail": null,
    "message": "download_base 不能在「设置」里改：下载源只在 .env 配置（改完重启本服务）。设置页上是只读的，旁边有「测试连接」" } }
  ```

  不这样做会怎样：设置页能改源，就意味着源存在 app.db 里、`.env` 里那份只是装饰 ——
  换容器/重建数据目录时它会"神秘消失"，而 `.env` 里写的值没人核对过；
  两种配置来源同时存在时，构建用的是哪一个从日志之外看不出来。明确 400（而不是静默忽略）是为了
  让试图这么接的客户端当场拿到能读懂的原因。

### `PUT /api/settings` —— 名字是 PUT，语义是 PATCH

只发**改过的字段**：字段缺失 = 保持原值；数字字段发 `null` = 恢复代码默认；字符串发 `""` = 清空
（`ssh_password` 的 `""` 是显式"删除已存口令"，前端只在用户点「清除口令」时才发）。
**`ssh_password` 留空 = 不发这个字段** —— 表单里口令框不回显，空框绝不能被当成"清空"发出去，
否则改个并发就会把构建机口令抹掉（e2e 13 用 sqlite 直查钉住这条）。

- **`iwrt_common_packages` / `openwrt_common_packages` 走"三态"，比一般字符串多一档**：
  - 字段缺失 → 不动（同其余字段）；
  - 发字符串（包括 `""`）→ 存这一份，`""` 是**明确清空**：生效清单就是空，不会退回 `.env`；
  - 发 `null` → 把库里那份抹掉，生效值退回 `.env` 里那份（前端「恢复默认」按的就是这个）。
  为什么不能只用 `""` 表示"恢复默认"：那样"我把它清空了"和"我要回到默认清单"在库里长成同一个值，
  界面上就没有从"已清空"回到默认的路径了（e2e 15 直查 sqlite 钉住 `''` 与 NULL 两种落库形态）。
- 名字不合法 → 400，`detail.errors[]` 里 `code: "invalid_package_token"`，**按字段点名**（哪个名字、为什么）：

  ```json
  { "error": { "code": "invalid_request",
    "detail": { "errors": [ { "field": "iwrt_common_packages", "code": "invalid_package_token",
      "message": "非法包名「-dnsmasq」：不能以 - 开头：ImageBuilder 里 `-包名` 表示「把这个包从固件里删掉」，去掉开头的 - 才是「加上它」" } ] },
    "message": "设置有问题，改完再保存" } }
  ```

  整份不落库（不是"把合法的存下、非法的丢掉"）：静默丢名字的后果是用户以为自己加了那个包，
  要到刷固件才发现没有。允许字符集：首字符字母或数字，其余可含 `. _ + @ -`（全角逗号/空格会被点名）。
- 保存时后端统一去重、小写、按层重排，**GET 回显与提交值不一致是预期的**
  （提交 `zsh curl CURL` → 存回 `curl zsh`）。

- 未识别的字段（包括试图发 `data_dir`）直接忽略，不报错也不生效。
- 空 body / 只有被忽略字段 → 400 `invalid_request`。
- 越界 → 400，`detail.errors[]` 带 `{field, code, message}`（message 就是 `limits.hint` 的文案），
  **一个都不保存**（没有部分写入）。
- ssh 模式一致性：切到 `builder_mode=ssh` 时 `ssh_host`/`ssh_user` 必须已有或这一次带上，
  否则 400，`errors[].field` 指到缺的那个字段上。
- 正在跑构建 → **409 `build_running`**（`detail.build_id`）。正在跑的那条构建用的是它开始那一刻的
  设置快照；新设置从下一条起效。

保存成功的响应与 `GET` 同形（同一份最新快照），前端直接用它刷新表单。

### `POST /api/settings/ssh-test` —— 「测试连接」按钮

body 收表单当前填的 SSH 草稿（`ssh_host/port/user/password/connect_timeout_secs`）：
`password` **留空 = 用库里已存的口令**（配合"不回显"的表单）；填了 = 用表单里的值测，**不保存**。
不发起构建、不写库。永远返回 200，结果在 body 里：

```json
{ "ok": false, "code": "ssh_auth_failed",
  "message": "构建机认证失败（用户 builder）：服务器拒绝了这个口令（口令不对，或该账号不允许密码登录）",
  "fix": "确认设置页里的 SSH 口令是否与 builder.example:2224 这个账号的口令一致（口令明文存在 app.db，容器重建不会丢）",
  "addr": "builder.example:2224", "duration_ms": 68 }
```

`code` 与体检/构建用的是同一套分类（`ssh_connect_failed` / `ssh_timeout` / `ssh_auth_failed` /
`ssh_exec_failed`…），前端按 code 分支，别按文案。超时上限 = `connect_timeout_secs + 5`。

### `POST /api/settings/source-test` —— 逐源「测试连接」

body：`{ "source": "openwrt" }`。**永远 200**（连不上是数据，不是 HTTP 错误），结果在 body 里。
探的是这个源当前生效基址下的 `releases/`，并且**用解析版本列表的那同一段代码**过一遍
（`meta::RELEASES_INDEX` 与 `POST /api/refresh` 共用同一个常量），所以"测试连接说通、刷新却说没解析到版本"
这种情况不会各说一套。

实测（通的样例，2026-12-03）：

```json
{ "source": "openwrt", "label": "OpenWrt", "base_url": "https://downloads.openwrt.org",
  "url": "https://downloads.openwrt.org/releases/", "ok": true, "elapsed_ms": 651,
  "version_entries": 3, "code": "", "message": "能访问，版本目录解析正常" }
```

不通时带 `code` 与可执行的下一步（实测把 `OWRT_DOWNLOAD_BASE` 指到没人应答的端口）：

```json
{ "source": "openwrt", "ok": false, "code": "upstream_unreachable",
  "message": "无法访问官方站（http://127.0.0.1:9/releases/）：error sending request for url (…)",
  "url": "http://127.0.0.1:9/releases/", "elapsed_ms": 3, "base_url": "http://127.0.0.1:9", "label": "OpenWrt" }
```

- `version_entries`：按 §2 那同一条筛选规则解析出的版本条数（最多 3）。解析到 0 条 → `code=no_versions_parsed`，
  这是"能连上但目录结构不对"（镜像站布局不一致）的信号，和"连不上"必须分开。
- `source` 写错 → 400（这是这个接口唯一的非 200）：
  `{"code":"invalid_request","detail":{"source":"luci","allowed":["immortalwrt","openwrt"]},
  "message":"source 只能是 immortalwrt | openwrt，收到的是「luci」"}`。
- 为什么要**逐源**各测一次而不是一个"测试连接"按钮：两站的基址、镜像站、证书信任链都可能单独坏。
  只测一站的话，另一站填错了体检照样绿，到工具链下载阶段才红。
