# <img src="docs/img/logo.svg" width="34" height="34" align="absmiddle" alt="wrt-web-builder"> wrt-web-builder

![target: linux/amd64](docs/img/badge-target.svg) ![version: 0.2.0](docs/img/badge-version.svg) ![license: AGPL-3.0-only](docs/img/badge-license.svg)

一个自托管的网页工具，用来出 OpenWrt / ImmortalWrt 固件：选下载源和版本 → 定位机型 → 挑软件包 →
填几项网络配置（PPPoE、LAN 地址、root 口令、主机名、要不要 IPv6）→ 选镜像格式 → 点「构建」→ 下载成品镜像。
默认一个容器全搞定：前端、后端、SQLite、构建引擎都在同一个镜像里，`make image` 就在**这个容器里**跑。界面是中文的。

![构建页从上往下：选版本 → 定位机型 → 出厂 / 定制 / 第三方包 → 网络配置](docs/img/build-page.png)

接口契约 [`docs/api.md`](docs/api.md)｜架构 [`docs/02-架构与技术选型.md`](docs/02-架构与技术选型.md)｜数据目录与配置项 [`docs/数据与配置.md`](docs/数据与配置.md)｜报错详版 [`docs/常见问题.md`](docs/常见问题.md)

## 它做不到什么（先说这个，省你时间）

- **不编译源码。** 构建引擎是官方发布的 **ImageBuilder**：里面是官方编译好的内核、rootfs 骨架和包管理配置，你只能往里加**已经编译好的 `.ipk` / `.apk`**（官方仓库里的，或你自己给的文件直链）、改配置文件，然后重新打包。
- **本机模式要求宿主是 x86_64。** 官方只发 x86_64 的 ImageBuilder，ARM 机器跑不了本机模式（体检报 `wrong_arch`）。这跟**目标固件**的架构无关：给路由器编 arm64 固件照样在 x86_64 上跑。
- **没有登录，也没有 TLS。** 谁能访问那个端口就能下发构建、下载你的固件。前提是「只放在可信内网」，这不是建议。
- **SSH 模式对端那台构建机的镜像不在本仓库。** 要么用本机模式，要么自己准备一台能出网、装了 `zstd` 的 x86_64 机器（本仓库 `Dockerfile` 运行层装的那套工具就是它需要的东西）。
- **个别路由器机型目前会卡在 `dtc`。** 部分机型会在 ImageBuilder 里编 `.dts`，而运行镜像没带 host `dtc`：报错是 `dtc: command not found`，补一个 Debian 包 `device-tree-compiler`（约 200 KB）就行，不需要整套 gcc。

## 部署 A：从 Docker Hub 拉取

镜像：**[`nrmone/wrt-web-builder`](https://hub.docker.com/r/nrmone/wrt-web-builder)**。每次发版同时打 `:<版本>` 与 `:latest`，**部署建议写死版本号**：数据迁移只向前跑、没有自动回滚通道，退版本要先备份数据目录（见「关于这个仓库」）；只写 `latest` 的话，某次推上去的版本不对，你连回退到哪个 tag 都得猜。

### 用 compose 部署

**第一步**，把下面这份存成 `compose.yaml`（放一个空目录就行，不需要源码树）：

```yaml
name: wrt-web-builder
services:
  wrt-web-builder:
    image: nrmone/wrt-web-builder:0.2.0
    container_name: wrt-web-builder
    restart: unless-stopped
    user: "99:100"                      # Unraid 上是 nobody:users；别的 Linux 改成数据目录的实际属主，或注释掉这行用镜像默认的 1000:100
    ports:
      - "${IWRT_WEB_PORT:-8118}:8080"   # 只有宿主端口会变，容器里固定监听 8080
    volumes:
      - ${IWRT_DATA_HOST:-/mnt/user/appdata/wrt-web-builder}:/data
    environment:
      IWRT_LISTEN: 0.0.0.0:8080
      IWRT_DATA_DIR: /data
      IWRT_DOWNLOAD_BASE: ${IWRT_DOWNLOAD_BASE:-}
      OWRT_DOWNLOAD_BASE: ${OWRT_DOWNLOAD_BASE:-}
      IWRT_PKG_I18N_BASE: ${IWRT_PKG_I18N_BASE:-}
      IWRT_COMMON_PACKAGES: ${IWRT_COMMON_PACKAGES:-}
      OWRT_COMMON_PACKAGES: ${OWRT_COMMON_PACKAGES:-}
      RUST_LOG: ${RUST_LOG:-info,reqwest=warn,hyper=warn}
      TZ: ${TZ:-Asia/Shanghai}
```

**第二步（可选）**，想改配置就把源码仓库的 [`.env.example`](.env.example) 下载下来，**改名成 `.env` 跟 `compose.yaml` 放在同一目录**（compose 自动读它），按实际环境编辑：`IWRT_DATA_HOST=` 是数据目录、`IWRT_WEB_PORT=` 是端口，其余行留着不动即可。什么都不想改就跳过这步 —— `${...}` 没设时都用 `:-` 后面的默认值；全部变量见本节末尾的表格。

**第三步**，建好数据目录、拉起来：

```bash
mkdir -p /mnt/user/appdata/wrt-web-builder && chmod 777 /mnt/user/appdata/wrt-web-builder
docker compose up -d
open http://localhost:8118
```

以后升级：改 `image:` 里的版本号，再 **`docker compose pull` → `docker compose up -d`**（compose 不自动 pull 已存在的 tag，不显式 pull 跑的还是旧版）。

### 不用 compose，直接 docker run

镜像已自带 `IWRT_LISTEN` / `IWRT_DATA_DIR` 的默认值（就是下面 `-p` 与 `-v` 的对侧）。下面的命令把 compose 的环境变量全部列齐，**参数值与上节变量表的默认值一致**，要改哪项就改对应那行；留空的就是表里的空默认值 —— 两份常用包清单的全文从 `.env.example` 拷。构建位置、并发这些可调项不在这张清单里，全在页面右上角的「设置」（存数据目录的 `app.db`）。

```bash
mkdir -p /mnt/user/appdata/wrt-web-builder && chmod 777 /mnt/user/appdata/wrt-web-builder
docker pull nrmone/wrt-web-builder:0.2.0
docker run -d --name wrt-web-builder --restart unless-stopped \
  -p 8118:8080 \
  -u 99:100 \
  -v /mnt/user/appdata/wrt-web-builder:/data \
  -e IWRT_LISTEN=0.0.0.0:8080 \
  -e IWRT_DATA_DIR=/data \
  -e IWRT_DOWNLOAD_BASE=https://downloads.immortalwrt.org \
  -e OWRT_DOWNLOAD_BASE=https://downloads.openwrt.org \
  -e IWRT_PKG_I18N_BASE= \
  -e IWRT_COMMON_PACKAGES= \
  -e OWRT_COMMON_PACKAGES= \
  -e RUST_LOG=info,reqwest=warn,hyper=warn \
  -e TZ=Asia/Shanghai \
  nrmone/wrt-web-builder:0.2.0
open http://localhost:8118
```

三条与上面 compose 配置一致的约定：

- `-p 8118:8080` ↔ `ports:`：容器里固定监听 8080，只有宿主端口会变。宿主机上 8118 已被占用（或想沿用旧端口）时换掉左边；不换的后果是 `Bind for 0.0.0.0:8118 failed: port is already allocated`。
- `-u 99:100` ↔ `user:` 与那条 `chmod 777` 成对：单独改一边，启动就退出、反复重启（原因见「最容易误判的报错」第一条）。不想用 99:100 就去掉 `-u`（compose 里就注释掉 `user:`），回到镜像默认的 1000:100，并把数据目录 `chown -R 1000:100`。
- 数据目录只能有一个：换机器时要带着 `app.db`（连 `-wal` / `-shm`）一起搬。

### `.env` 变量表

变量清单来自源码仓库的 [`.env.example`](.env.example)。**只有 docker compose 读 `.env`**，直接跑二进制时不读它（见 [`docs/数据与配置.md`](docs/数据与配置.md)）：

| 变量名 | 默认值 | 作用 |
| --- | --- | --- |
| `IWRT_DOWNLOAD_BASE` | `https://downloads.immortalwrt.org` | ImmortalWrt 下载源；想指向内网镜像就填完整地址 |
| `OWRT_DOWNLOAD_BASE` | `https://downloads.openwrt.org` | OpenWrt 下载源，同上 |
| `IWRT_PKG_I18N_BASE` | 空（留空走内置 jsDelivr 地址） | 包名中文名的数据源（只读、仅显示用）；jsDelivr 访问不稳时换镜像 |
| `IWRT_COMMON_PACKAGES` | 一长串空格分隔的包名，完整内容见 `.env.example` | ImmortalWrt 常用包默认清单；**只能写一行**，改完要重建容器才生效 |
| `OWRT_COMMON_PACKAGES` | 同上，完整内容见 `.env.example` | OpenWrt 常用包默认清单 |
| `IWRT_LISTEN` | `0.0.0.0:8080` | 监听地址；容器里固定 8080，绑 `127.0.0.1` 的话端口映射进去连不上 |
| `IWRT_DATA_DIR` | `/data` | 数据目录（容器内路径）：`app.db`、构建产物、构建工作区、工具链缓存都在它下面 |
| `IWRT_DATA_HOST` | `/mnt/user/appdata/wrt-web-builder` | 数据目录在宿主机上的位置（供 compose 变量替换用，程序不读它）；不用 Unraid 可改成 `./data` |
| `IWRT_WEB_PORT` | `8118` | 发布到宿主机的端口（供 compose 变量替换用，程序不读它）；默认避开 Unraid 自己 Web UI 占的 8080 |
| `RUST_LOG` | `info,reqwest=warn,hyper=warn` | 日志级别（tracing env-filter 语法）；排查构建问题时用 `debug` |
| `TZ` | `Asia/Shanghai` | 容器内时区，只影响容器里其它程序；本工具日志固定 UTC，改这里不会变 |

镜像只有 **linux/amd64**（官方只发 x86_64 的 ImageBuilder）：ARM 的 NAS、树莓派、Apple Silicon 上 pull 下来会 `exec format error`。想改代码、换运行层依赖、或不信第三方编译结果，就走部署 B。

## 部署 B：从源码本地构建镜像

需要的文件：整个源码树（`Dockerfile`、`compose.yaml`、`crates/`、`frontend/`、`Cargo.toml` / `Cargo.lock`）。本机不用装 Node 和 Rust —— `Dockerfile` 是多阶段构建，前端与后端都在镜像里编；产物只有 **linux/amd64**。

```bash
mkdir -p /mnt/user/appdata/wrt-web-builder && chmod 777 /mnt/user/appdata/wrt-web-builder
docker compose up -d --build
open http://localhost:8118
```

`.env` 里没有任何必填项；数据目录与发布端口由 `IWRT_DATA_HOST` / `IWRT_WEB_PORT` 决定（默认是 Unraid 的 appdata 和 8118，全部变量见部署 A 末尾的表格）。那条 `mkdir -p && chmod 777` 不是可选的，原因见「最容易误判的报错」第一条。

第一次构建的**第一个阶段就是构建环境体检**：出网、CA、架构、磁盘、`zstd`/`make`/`git` 等工具、目录可写性、官方包索引是否同期 —— 不合格直接在日志里报出来，不会下载到一半才失败。只想看一眼：`curl -s 'localhost:8118/api/env-check?source=immortalwrt' | jq .`（体检没过是 `ok=false`；**`source=` 不能漏**，除了 `/api/health` 这类少数接口，所有 `/api` 都要带它，漏了只会拿到 `invalid_request`，看不到体检结果）。

仓库这份 `compose.yaml` 带 `build:` 段：哪天 Hub 拉不到镜像了，它自己也能编出来顶上。

## 不用 Docker，直接跑二进制

需要的文件：源码树 + Node 24 + Rust 1.99（与 `Dockerfile` 里用的版本一致），而且必须先有 `frontend/dist`。

```bash
cd frontend && npm ci && npm run build && cd ..   # 必须先有 frontend/dist
cargo build --release --locked
./target/release/wrt-web-builder                  # 默认监听 0.0.0.0:8080，数据在 ./data
```

`npm run build` 省不掉：缺 `frontend/dist` 时编译会直接失败并说明原因 —— 内嵌库对不存在的目录不报错，只会"嵌进去 0 个文件"，不拦的话你会得到一个构建成功、打开却全 404 的二进制。`.env` **只有 docker compose 读**，二进制不读它，见 [`docs/数据与配置.md`](docs/数据与配置.md)。

## 构建在哪跑

默认就在本容器（`builder_mode=local`）：不需要口令，也没有 SSH。三条要求：宿主 x86_64、容器能出网、数据目录所在分区可用 ≥ 10 GB（一个 ImageBuilder 组合解压后约 1.4 GB，`make image` 中途再吃约 1 GB）。

想挪到另一台机器：「设置」→ 构建位置选「SSH 构建机」，填地址、账号、口令，填完先点**「测试连接」**（它拿表单里当前填的值真连一次并分类报错，不用先保存）。什么时候值得这么干：宿主机不是 x86_64；不想让构建吃那块盘（Unraid 上数据目录在数组盘上，一次构建会产生几十万个小文件）；想让构建和 Web 服务分开重启。

⚠ **SSH 口令明文存在数据目录的 `app.db` 里**（接口、日志与 SSE 从不回显它）。好处是重启不丢、不进 `.env`、不进 git 历史，代价是拿到 `app.db` 文件的人能直接读到它 —— 备份介质要按含密码的级别对待。

## 两个下载源

页头上有两个入口 ——「ImmortalWrt 构建」和「OpenWrt 构建」（`#tab=immortalwrt` / `#tab=openwrt`，可以收藏）。两页布局一样，只是各问一站；版本、机型、包索引、配方、构建历史**按源各存一份**，互不混。换源只改 `.env` 里的 `IWRT_DOWNLOAD_BASE` / `OWRT_DOWNLOAD_BASE`，不写就用各自的官方默认。

**构建是分开的，队列只有一条**：两个页面的构建会互相排队 —— 两条 `make image` 共用一份 ImageBuilder 会互相污染。同一坐标在两站选出来的东西也**不等价**：实测 24.10.7 / ath79 / generic，ImmortalWrt 360 机型 / 38 条出厂包，OpenWrt 372 机型 / 29 条，补丁号也不同步。别照另一页的包名硬填。

换成内网镜像站只要改那一项，但有三个前提：目录布局要一致（`releases/`、`releases/snapshots/`、`packages/<arch>/…`）；**跑构建的那台机器**也要能访问它；自签证书要把信任根装进**两边**的信任库（做法与"为什么不干脆关掉证书校验"见 [`docs/数据与配置.md`](docs/数据与配置.md)）。

## 包名中文名

包名旁边的中文名来自上游维护的对照表 [`nrmone/wrt-packages-i18n`](https://github.com/nrmone/wrt-packages-i18n)。本工具是只读消费方：中文名**只用于显示** —— 不写进构建参数、不参与包名校验，也不能用它搜索。

**版本与数据怎么来**：默认从 jsDelivr 取上游最新 tag 的 TSV（主表 + 别名表）落进 `app.db`；服务启动时抓一次，之后随定时元数据刷新顺带更新，也可以在「设置」页点「立即更新」。访问 jsDelivr 不稳时在 `.env` 换镜像：`IWRT_PKG_I18N_BASE`（例如 `https://gcore.jsdelivr.net/gh/nrmone/wrt-packages-i18n`）。抓不到就回退英文原名并在构建页顶部告警，不会无声无息消失；上游表结构版本（`SCHEMA_VERSION`）前进时**拒绝入库**、继续用旧数据。

## 最容易误判的报错

完整报错文本、自查命令和修法在 [`docs/常见问题.md`](docs/常见问题.md)，这里只给判断依据。

- **容器启动即退出、反复重启**，日志只有 `app.db：unable to open database file`：数据目录写不进去 —— 目录不存在时 docker 会以 root 建它（755），而容器默认以 `user: "99:100"` 跑。改 `user:` 救不了，挡住写的是目录权限。
- **体检阶段报 `workdir_not_writable`**：运行身份和数据目录属主只改了一边，`user:` 与 `chown` 只能成对改（两条路见详版）。
- **宿主端口被占**：改 `.env` 的 `IWRT_WEB_PORT`，别改 `compose.yaml`（那份会被部署流程按仓库版本覆盖）。默认 8118 而不是 8080，是因为 Unraid 自己的 Web UI 占着 8080。
- **`make[…]: *** [package_install] Error 5` 不是根因**：那是 make 在记账，真正的报错在它**上面**几行。
- **`unable to select packages: … (no such package)`，且点名的是机型出厂就依赖的包**（`procd-ujail`、`mtd` 这种，不是你加的包）：多半是官方 `snapshots` 自己没同步。别反复重跑（官方索引我们重建不了），体检的 `repo_index_skew` 告警会直接把两侧索引日期写出来。
- **刷完 LAN ping 不通、LuCI 打不开**（用早期版本的这个工具出的 25.12.x 固件）：出厂 lan 写的是带 `/24` 的 list 形态，旧脚本一行 `uci set` 把它打平成单值、掩码跟着没了，netifd 就按 **/32** 配。`ip -4 addr show br-lan` 一看便知。
- **第三方包地址必须是文件直链**：填目录页、填 GitHub 发布页（`…/releases`）都不行，提交时就被拦住（`bad_url_shape`）。
- **构建中途整个容器消失、页面 502**：`-j$(nproc)` 读的是宿主核数，容器被打进 OOM。「设置」里把「构建并发」从空（= 按 nproc）改成 2 或 4，保存即生效。
- **`packages_conflict`**：同一个第三方归档里摆了两个不能共存的包。在那条第三方包的「包名」里只留要装的那几个，剩下的文件仍会留在本地仓库当依赖用。

## 开发

```bash
cargo test -p wrt-web-builder                      # 单测 + 本地集成测试（真机 SSH 测试没设凭据时自动跳过）
cargo clippy --workspace --all-targets -- -D warnings
cd frontend && npm run build && npm run lint       # tsc -b + vite build；oxlint
node frontend/e2e/11-e2e.mjs                       # 浏览器端到端：选机型→选包→配方→网络→构建→下载
```

`e2e/*.mjs` 是一组浏览器走查脚本（不是测试框架，就是 playwright + 断言）：大多数只驱动界面和本地副本库，不碰外网；`11-e2e.mjs` 会真跑一次构建。playwright 不必全局装，`IWRT_PLAYWRIGHT_DIR` 指向任何装有它的 `node_modules` 即可。

接口约定以 `docs/api.md` 为准：错误按 `code` 分支，不按文案关键词匹配 —— 文案会改，code 不会。

## 关于这个仓库

- 版本 0.2.0。数据库迁移在启动时自动向前跑，**没有自动回滚通道**：要退版本先备份数据目录。
- 许可：**AGPL-3.0-only**（见 `LICENSE`）。选它是因为网络服务条款：别人改了这个工具、拿去当在线服务给别人用，就必须把改动后的源码也给出去。
