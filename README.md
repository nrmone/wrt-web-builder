# ImmortalWrt 固件构建工具

一个自托管的网页工具：选 ImmortalWrt 版本 → 定位机型 → 看出厂包 / 加官方包 / 加第三方预编译包 →
填 PPPoE、LAN IP、root 口令、WiFi、主机名、IPv6 → 一键构建固件 → 看进度与日志 → 按官方镜像清单下载产物。
**真正的编译不在本机**：通过 SSH 在另一台构建机（另一台构建机的容器）上跑 ImageBuilder。

需求与决策的完整版在 [`docs/`](docs/)（`01` 需求、`02` 架构、`03` 数据源实测、`04` 注入方案、`05` 决策记录），
接口契约在 [`docs/api.md`](docs/api.md)，施工与验收记录在 [`PLAN.md`](PLAN.md)。

---

## 一、部署（Docker，推荐）

```bash
cp .env.example .env      # 填 IWRT_SSH_PASSWORD（构建机口令，只有这一项必填）
mkdir -p data             # 元数据库 / 第三方包缓存 / 最近 N 个固件产物
docker compose up -d --build
```

打开 <http://localhost:8080>，第一件事是点页面上的**构建机体检**（`GET /api/env-check`）：
它会把 SSH 连通、口令、外网、磁盘、`zstd`、构建工具、目录可写性一次性查完，缺的能自动补的会自动补。

改配置：只改 `.env`，然后 `docker compose up -d`（不用 `--build`）。

### 宿主机相关的两项放在 `.env`，不要改 compose

```bash
# .env（只有 docker compose 读这两项，二进制自己不读）
IWRT_DATA_HOST=/mnt/user/appdata/iwrt-web-builder  # 数据目录；compose 的默认值也是它，
                                                   #  不用 Unraid 就换成 ./data
IWRT_WEB_PORT=8080         # 发布到宿主机的端口；Unraid 自己的 Web UI 默认占 8080，
                           # 那边换一个（本机用 8118），否则 up 报
                           # Bind ... port is already allocated
```

`compose.yaml` 里对应写的是 `${IWRT_DATA_HOST:-/mnt/user/appdata/iwrt-web-builder}` 与
`"${IWRT_WEB_PORT:-8080}:8080"`：默认值就是 Unraid 上的落点，换机器时在 `.env` 里覆盖（比如 `./data`），不用改 compose。
**别把具体路径/端口写进 `compose.yaml`**：那份文件会被部署流程按仓库版本覆盖，
覆盖后数据目录默默换到一个空目录，现象是页面里配方与构建历史"突然消失"
（旧数据没丢，把 `.env` 填对就回来了）。

### 首次 up 前：先把数据目录的写权限放开

数据目录不存在时，`docker compose up` 会让 docker 以 **root** 建它（755），而容器里跑的是
UID 1000，结果就是启动即退出、反复重启：

```text
数据库初始化失败 error=打开数据库失败 /data/app.db：unable to open database file
```

宿主机上先建好并放开（Unraid 上 appdata 习惯用 777）：

```bash
mkdir -p /mnt/user/appdata/iwrt-web-builder && chmod 777 /mnt/user/appdata/iwrt-web-builder
```

这种情况改 compose 里的 `user:` 不管用 —— 挡住写的是**目录权限**，不是 UID。
（`deploy-to-host.sh` 在前置检查里就会探测这个目录，并把上面那条命令直接打给你；
也可以加 `--prepare-data` 让脚本做掉。）

### 镜像里有什么、没有什么

| | |
|---|---|
| 最终镜像 | `debian:bookworm-slim` + `ca-certificates` + 一个 22 MB 的 `iwrt-builder` |
| 没有 | node、npm、cargo、rustc、OpenWrt 那套 build-essential —— 前端与后端的编译都发生在构建**阶段**，不进最终镜像 |
| 二进制依赖 | 实测 `ldd` 只要 `libc` / `libm` / `libgcc_s`（glibc）。SQLite 是 `rusqlite bundled` 编进二进制的，TLS 走 rustls，所以不需要 `libsqlite3`、不需要 `libssl` |
| 前端 | 编译期内嵌在二进制里（`rust-embed`），不 mount、不复制 dist |

> 因为只依赖 glibc，**别把运行层换成 alpine**：musl 下这个二进制会以 `not found` 这种毫无信息量的方式起不来。

### 升级与回滚

```bash
git pull && docker compose up -d --build    # data/ 不动
```

数据库迁移在启动时自动向前跑，**没有自动回滚通道**。要回退版本，先备份 `data/` 再退
（新版建的表不会删，旧版通常也能起，但别赌）。

## 二、构建机前置要求

构建机是这个仓库之外的容器（定义见 `另一台构建机`：Ubuntu 22.04、SSH 端口 2223、
账号 `builder` UID 99/GID 100、`NOPASSWD:ALL`、`/opt` 持久化）。要求：

| 要求 | 为什么，以及不满足时你会看到什么 |
|---|---|
| **`zstd` 必须可用** | ImageBuilder 的包是 `.tar.zst`。实测该镜像里**没装** `zstd`，且 apt 索引是空的：直接 `apt-get install zstd` 会报 `Unable to locate package zstd`，必须先 `apt-get update`。工具链在体检阶段会自动补（实测装上 `zstd 1.4.8`）；补失败才报错并给出可复制的命令 |
| **需要出网**（访问 `IWRT_DOWNLOAD_BASE`） | 工具链与依赖包都是在**构建机**上下载的，本工具不中转。三种现象分别对应：`curl: (6)` DNS、`(60)` 证书、超时 网络。实测这台机器只有 `downloads.immortalwrt.org` 可用，`mirrors.*` 域的 TLS 会被掐 |
| **磁盘 ≥ 10 GB 空闲**（`/opt`） | 一个 ImageBuilder 组合解压后约 1.3~1.4 GB，`make image` 再吃约 1 GB。体检的阈值：`<5 GB` 直接 error，`5~10 GB` 警告。真跑满的表现是构建中途 `No space left on device`，并留下半个产物 |
| **x86_64** | 官方 ImageBuilder 只提供 x86_64 的可执行程序；目标固件的架构由你选的机型决定，与构建机架构无关 |
| `sudo` 免密 | 只有装 `zstd` 这一步需要 |

`ib/` 缓存按「版本+target+subtarget 组合」复用，总量超 `IWRT_IB_MAX_GB`（默认 20 GB ≈ 8 个组合）
按最近最少使用删**整个组合目录**。

## 三、换内网镜像源

只需要改一项：

```bash
# .env，末尾斜杠写不写都行
IWRT_DOWNLOAD_BASE=https://mirror.example.internal/immortalwrt
```

三个前提，缺一个就会在页面上看到难懂的失败：

1. **目录布局要一致**：`releases/`、`releases/snapshots/`、`packages/<arch>/…`。
   缺目录时的现象是 `upstream_not_found`（错误里会打印它实际请求的 URL，方便对着镜像站核对）。
2. **构建机也要能访问它**：ImageBuilder 的下载与解压都发生在构建机上（本工具只发命令）。
   只改了这里而构建机访问不到，表现是工具链阶段失败。
3. **自签证书要两边都装信任根**。工具这边用 rustls 且读**系统** CA store（reqwest 0.13 → `rustls-platform-verifier`），
   现象是抓目录列表就失败（`upstream_unreachable` / `UnknownIssuer`）。做法：

   ```dockerfile
   # 做一层派生镜像，别在运行中的容器里改（重启就没了）
   FROM iwrt-web-builder:0.1.0
   USER root
   COPY my-company-ca.crt /usr/local/share/ca-certificates/
   RUN update-ca-certificates
   USER iwrt
   ```

   构建机那侧同样要把 CA 放进它自己的 `/usr/local/share/ca-certificates/` 并 `update-ca-certificates`
   （它下载用的是容器里的 `curl`/`wget`，读的是构建机自己的信任库）。

   为什么是改信任库而不是"关掉证书校验"：关掉之后，任何能插进这条链路的人
   都可以把下载下来的 ImageBuilder 换成他改过的版本，最后刷进你路由器的是他的固件。

## 四、不用 Docker，直接跑二进制

```bash
cd frontend && npm ci && npm run build && cd ..   # 必须先有 frontend/dist
cargo build --release --locked
IWRT_SSH_PASSWORD='***' ./target/release/iwrt-builder   # 默认监听 0.0.0.0:8080，数据在当前目录 ./data
```

`npm run build` 这一步不能省：缺 `frontend/dist` 时编译会**直接失败**并说明原因。
这不是苛刻，而是因为内嵌库对不存在的目录不报错，只会"嵌进去 0 个文件" ——
不拦的话你会得到一个构建成功、打开却全 404 的二进制。

> **`.env` 只有 docker compose 读**，二进制自己不读它（没有 dotenv 那套机制）。
> 直接跑二进制要么 `export` 这些变量，要么 `set -a; . ./.env; set +a` 再启动。
> 疏忽了会看到两种现象：改了 `.env` 却"没生效"；或者照 `.env.example` 里的 `IWRT_DATA_DIR=/data`
> 在宿主机上直接跑，程序启动就报数据库打不开（`/data` 是容器里的路径）。

开发期：`cargo run`（debug 构建的前端是运行时从磁盘读的，改前端只需刷新页面）
+ `cd frontend && npm run dev`（Vite 把 `/api` 代理到 8080）。

## 五、数据在哪、要备份什么

| 位置 | 内容 |
|---|---|
| `data/app.db` | 版本/机型/包索引缓存、配方、构建历史、日志事件 |
| `data/builds/<id>/` | 该次构建的产物文件（只留最近 `IWRT_KEEP_BUILD_ARTIFACTS`=10 个有产物的构建；更早的记录、日志与 sha256 仍在） |
| 构建机 `/opt/wrtbuilder/ib/` | ImageBuilder 工具链缓存（可删，下次重新下载） |
| 构建机 `/opt/wrtbuilder/builds/<id>/` | 构建中间目录，**每次构建结束（成败都算）会自动删** |

备份只需要 `data/`。口令从来不入库（配方里也不存），所以备份里没有敏感口令。

## 六、排障

- **日志时间戳是 UTC**（`tracing` 默认），本地是 +8。
- 更细的日志：`.env` 里 `RUST_LOG=debug`。
- 静态托管与接口连通性（不需要浏览器、不需要构建机，对着已部署实例跑）：

  ```bash
  BASE_URL=http://127.0.0.1:8080 scripts/smoke-static.sh
  ```

| 现象 | 大概率原因 | 处置 |
|---|---|---|
| 打开 8080 一片空白 | 这个二进制编译时没有 `frontend/dist`（内嵌了 0 个文件） | 先 `npm run build` 再重编；新版有 `build.rs` 拦，不会再出现 |
| 端口映射了但连不上 | 监听地址写成了 `127.0.0.1:8080` | 容器里必须是 `0.0.0.0:8080`（compose 已设） |
| 启动就退出（退出码 1、反复重启）：`unable to open database file` | 数据目录是 docker 首次以 root 建的（755），容器里的 UID 1000 写不进去 | 宿主机上 `mkdir -p <数据目录> && chmod 777 <数据目录>`。这时改 `user:` 没用（挡住的是权限不是 UID）；权限确实对了还被挡才试 `user: "99:100"` |
| 配方与构建历史"突然消失" | 数据目录换到了另一个目录（改了 `IWRT_DATA_HOST` 或 compose 默认值，但没搬数据） | 核对 `.env` 与 `docker inspect` 里的挂载源；把两个目录都 `ls -l` 确认哪份有内容，**别删错**（删一份就是真丢历史）。搬数据：停容器 → `cp -a 旧目录/. 新目录/`（连 `app.db-wal`/`-shm` 一起，最近的写入在 WAL 里）→ 确认后再删旧目录 |
| up 报 `Bind for 0.0.0.0:8080 failed: port is already allocated` | 宿主机 8080 已被占（Unraid 自己的 Web UI 默认就是 8080） | `.env` 里 `IWRT_WEB_PORT=8081`，再 `docker compose up -d` |
| 体检 `ssh_connect_failed` | 端口/防火墙/构建机没起 | 宿主机 `nc -vz builder.example 2223` |
| 体检 `ssh_auth_failed` | 口令不对；**构建机容器重建后口令会回到它 compose 的 `.env` 值** | 重填 `IWRT_SSH_PASSWORD` |
| 工具链阶段失败 | 构建机不能出网 / 证书 | 看错误里的 curl 退出码：6 DNS、60 证书、超时 网络 |
| 产物下载按钮置灰「产物已清理」 | 保留策略删了文件（记录与 sha256 还在） | 重新构建 |

## 七、安全边界（务必看一眼）

- **单用户、没有登录**。任何人能访问 8080 就能下发构建、下载你的固件。只放在可信内网，
  不要映射到公网，也不要放到公司 VPN 之外的反代后面。
- 构建机口令只从 `IWRT_SSH_PASSWORD` 进进程；数据库、日志、SSE 里都会打码
  （实测三类口令在 `app.db`、事件表、日志与 SSE 落盘里命中 0）。
- 配方**不存任何口令**（PPPoE 口令 / WiFi 密钥 / root 明文），套用配方后需要重填，页面上会提示。
- 明文口令也不写进本地草稿（浏览器 `localStorage`）。

## 八、测试与验收入口

| 命令 | 覆盖 |
|---|---|
| `cargo test -p iwrt-builder` | 全部单测与本地集成测试；真机测试（`*_ssh`）在没设 `IWRT_SSH_PASSWORD` 时自动跳过 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 静态检查（必须全绿） |
| `scripts/smoke-static.sh [二进制路径]` | 静态托管、缓存策略、SPA fallback、`/api` 未被吞 |
| `scripts/smoke-restart.sh` | 构建中途 `kill -9` 后重启：`running` → `interrupted`、历史/日志/配方仍在、三类秘密在日志与 DB 里零命中（不碰真 `data/`，用的是副本） |
| `NODE_PATH=$(npm root -g) node frontend/e2e/11-e2e.mjs` | 浏览器端到端：选机型 → 加包 → 存/套配方 → 构建 → 下载。playwright 不必全局装：`IWRT_PLAYWRIGHT_DIR` 指向任何装有 playwright 的 `node_modules` 即可；默认驱动 `./target/debug/iwrt-builder`，换 `IWRT_SERVER_CMD` 可指任何二进制（例如 release 那份）；`E2E_BASE=http://127.0.0.1:8080` 就是走"二进制内嵌的前端"，不设则走 vite dev |
