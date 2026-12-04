# WRT 固件构建工具

一个自托管的网页工具：选下载源（**ImmortalWrt** 或 **OpenWrt**，页头上各一个入口）与版本 → 定位机型 →
看出厂包 / 加官方包 / 加第三方预编译包 →
填 PPPoE、LAN IP、root 口令、主机名、保留/禁用 IPv6 → 选**镜像格式**（引导 / ISO / 虚拟盘 / 文件系统，见「九」）→
一键构建固件 → 看进度与日志 → 按官方镜像清单下载产物。
**默认一个容器搞定**：前端、后端、SQLite、构建引擎都在同一个镜像里，`make image` 就在**这个容器里**跑
（默认构建位置 =「本机」）。想让构建挪到另一台机器，打开页面右上角的**「设置」**，把构建位置切成
「SSH 构建机」并填连接信息，对端可以是另一台构建机的容器 —— 两条路都留着，见「二、构建环境」。

**可调项现在都在「设置」页**（并发、保留个数、缓存上限、自动刷新、SSH 连接、两份「常用包」清单），存在数据目录的 `app.db` 里，
改完即时生效、重启不丢。`.env` 只剩四件事：两个下载源、监听地址、数据目录 —— 详见「一」。
两个构建页共用**一条构建队列**（只有一个构建 worker，两页互相排队），元数据、配方、构建历史按源各存一份；
下载源本身在 `.env` 里配，设置页只读展示 + 逐源「测试连接」，见「三」。

需求与决策的完整版在 [`docs/`](docs/)（`01` 需求、`02` 架构、`03` 数据源实测、`04` 注入方案、`05` 决策记录），
接口契约在 [`docs/api.md`](docs/api.md)，施工与验收记录在 [`PLAN.md`](PLAN.md)。

---

## 一、部署（Docker，推荐）

```bash
mkdir -p /mnt/user/appdata/wrt-web-builder && chmod 777 /mnt/user/appdata/wrt-web-builder
docker compose up -d --build     # 默认构建位置=本机，一个变量都不用填也能构建
```

`cp .env.example .env` 是可选的：`.env` 里没有任何必填项（SSH 连接信息不在 `.env`，在「设置」页）。

打开 <http://localhost:8118>（compose 默认发布的宿主端口；不用 Docker 直接跑二进制才是 8080，见「四」）
直接发起构建就行：每次构建的**第一个阶段就是构建环境体检**，
它会查「能不能起命令、能不能出网、CA、架构、磁盘、`zstd`、`make`/`wget` 等工具、目录可写性、
工具链缓存与残留、官方包索引是否同期」，不合格直接在日志里报出来（不会先下载一半再失败）。
想不下发构建就单独看一遍：

```bash
curl -s localhost:8118/api/env-check | jq .   # 永远返回 200，没通过是 ok=false
                                              # （直接跑二进制时端口换成 8080）
```

本机模式下缺工具**不会**在运行中的容器里现装（现装的东西重建容器就没了），
而是报 `zstd_missing_in_image` 这类错误并让你重建镜像。

改配置分两个地方：**可调项（并发、保留个数、缓存上限、自动刷新、SSH 连接、两份「常用包」清单）在页面右上角的「设置」**，
保存即生效、不用重启也不用 `docker compose up`；`.env` 只剩"启动前才能定"的几件事
（`IWRT_DOWNLOAD_BASE` 与 `OWRT_DOWNLOAD_BASE` 两个下载源、`IWRT_LISTEN` 监听、`IWRT_DATA_DIR` 数据目录，
外加两份「常用包」清单的**默认值**）与两个 compose 变量，
这些才需要改完 `docker compose up -d`（不用 `--build`）。
`.env` 里写别的老键不会坏，但会被逐条 warn 后忽略（见「升级与回滚」）。

### 宿主机相关的两项放在 `.env`，不要改 compose

```bash
# .env（只有 docker compose 读这两项，二进制自己不读）
IWRT_DATA_HOST=/mnt/user/appdata/wrt-web-builder  # 数据目录；compose 的默认值也是它，
                                                  #  不用 Unraid 就换成 ./data
IWRT_WEB_PORT=8118         # 发布到宿主机的端口；compose 的默认值也是它（已经避开
                           #  Unraid 自己 Web UI 占的 8080）。宿主机上这个端口被别的
                           #  东西占了就换一个，否则 up 报 Bind ... port is already allocated
```

`compose.yaml` 里对应写的是 `${IWRT_DATA_HOST:-/mnt/user/appdata/wrt-web-builder}` 与
`"${IWRT_WEB_PORT:-8118}:8080"`：默认值就是 Unraid 上的落点，换机器时在 `.env` 里覆盖（比如 `./data`），不用改 compose。
**别把具体路径/端口写进 `compose.yaml`**：那份文件会被部署流程按仓库版本覆盖，
覆盖后数据目录默默换到一个空目录，现象是页面里配方与构建历史"突然消失"
（旧数据没丢，把 `.env` 填对就回来了）。

### 两份「常用包」清单的默认值也在 `.env`（可留空）

构建页第 4 步那块「常用包」chip 云，以及设置页第 6 张卡里那两份清单（ImmortalWrt 一页、OpenWrt 一页），
它们的**默认值**来自 `.env`：

```bash
# .env —— 一行一份、空格分隔。**别用反斜杠续行**：compose 的 env_file 不认 shell 那套续行，
# 写成两行的话第二行会被当成另一条（莫名其妙的）变量，清单少一截还查不出原因。
IWRT_COMMON_PACKAGES=luci curl tcpdump kmod-nft-fullcone
OWRT_COMMON_PACKAGES=luci curl tcpdump
```

- 这两项**不是只能在这里改**：平时在设置页改（即时生效、存 `app.db`，不用重启）。
  `.env` 只决定两件事 —— 从没有在设置页动过这两项时用什么，以及点「恢复默认」时填回什么。
- 改 `.env` 要 `docker compose up -d` 才生效（跟下载源同一类：启动前才定下来的东西）；
  想退回它，就在设置页点「恢复默认」再点保存 —— 只点恢复默认不会落库。
- 「清空」与「恢复默认」是两回事，库里存的东西也不同：清空存的是空清单（构建页那块会显示「清单为空」），
  恢复默认是把库里那份抹掉、退回 `.env` 的值。
- 写 `.env` 时不用去重也不用排序：后端统一成小写、去重、按 `luci* → 其它 → lib* → kmod*` 分层（层内字母序）。
  非法名字（例如以 `-` 开头的 —— 那是 ImageBuilder 的"减包"写法）会在启动日志里逐条点名后丢掉：
  `.env` 没有界面能报错，日志是唯一的出口。设置页上同类输入是直接报错、整份不保存。
- `.env.example` 给的两行是核实过官方仓库的完整清单（ImmortalWrt 58 个、OpenWrt 50 个），
  来历与取舍见 `docs/常用包清单-ImmortalWrt官方包核实.md`。

### 首次 up 前：先把数据目录的写权限放开

数据目录不存在时，`docker compose up` 会让 docker 以 **root** 建它（755），而容器是以
`user: "99:100"`（Unraid 的 `nobody:users`）跑的，结果就是启动即退出、反复重启：

```text
数据库初始化失败 error=打开数据库失败 /data/app.db：unable to open database file
```

宿主机上先建好并放开（Unraid 上 appdata 习惯用 777）：

```bash
mkdir -p /mnt/user/appdata/wrt-web-builder && chmod 777 /mnt/user/appdata/wrt-web-builder
```

这种情况改 compose 里的 `user:` 不管用 —— 挡住写的是**目录权限**，不是 UID。
（`deploy-to-host.sh` 在前置检查里就会探测这个目录，并把上面那条命令直接打给你；
也可以加 `--prepare-data` 让脚本做掉。）

### 运行身份与数据目录属主必须成对改（0.2.0 起默认 `user: "99:100"`）

compose 里默认打开 `user: "99:100"`，因为 Unraid 上 appdata 这类共享目录本来就是
`99:100`（`nobody:users`）+ `2775`（组可写、setgid）：以 99:100 跑就不必为了写进去把目录开成 777，
新建的文件属主也跟共享一致。镜像自带的默认是 `1000:100`（Dockerfile 里 `USER wrt`），
注释掉那一行就回到它。

**关键是两边要对上**，只改一边的现象是构建在体检阶段就红：

```text
[env_check_failed] 工作目录可写：/data/builder 建不出文件：
touch: cannot touch '/data/builder/.iwrt-probe': Permission denied
```

（`/data/builder` 是上一个身份建的，新身份进不去。）对应做法二选一：

```bash
chown -R 99:100  /mnt/user/appdata/wrt-web-builder   # 保留 user: "99:100"
chown -R 1000:100 /mnt/user/appdata/wrt-web-builder  # 注释掉 user: 那一行
```

非 Unraid 的机器先看清楚再选：`stat -c %U:%G:%a <数据目录>`。

### 镜像里有什么、没有什么

| | |
|---|---|
| 最终镜像 | `debian:bookworm-slim` + 一个 22 MB 的 `wrt-web-builder` + **跑 ImageBuilder 所需的那套命令**（`make`/`wget`/`zstd`/`gawk`/`python3`/`qemu-img`/`mkisofs` 等，清单与来源见「二」） |
| 没有 | node、npm、cargo、rustc，也**没有** `build-essential` —— 前端与后端的编译发生在构建**阶段**；固件编译用的是 ImageBuilder 自带的工具链（包里的 `staging_dir/host/bin`），不需要宿主机 gcc。实测 x86/64 全程不碰系统编译器，装 `build-essential` 只是白加几百 MB |
| 二进制依赖 | 实测 `ldd` 只要 `libc` / `libm` / `libgcc_s`（glibc）。SQLite 是 `rusqlite bundled` 编进二进制的，TLS 走 rustls，所以不需要 `libsqlite3`、不需要 `libssl` |
| 前端 | 编译期内嵌在二进制里（`rust-embed`），不 mount、不复制 dist |

> 因为只依赖 glibc，**别把运行层换成 alpine**：musl 下这个二进制会以 `not found` 这种毫无信息量的方式起不来。

### 升级与回滚

```bash
git pull && docker compose up -d --build    # data/ 不动
```

数据库迁移在启动时自动向前跑，**没有自动回滚通道**。要回退版本，先备份 `data/` 再退
（新版建的表不会删，旧版通常也能起，但别赌）。

**0.1.0 → 0.2.0 这几处变化值得知道**：

1. 默认构建位置从"另一台 SSH 构建机"变成"本容器"。要维持旧行为，打开「设置」把构建位置切成
   「SSH 构建机」，填上构建机的地址、账号、口令，远端构建机本身不用动。
2. **可调项整体搬家到「设置」页**（存在数据目录的 `app.db`）。`.env` 里这些键不再读取，启动时会逐个
   warn 后忽略：`IWRT_BUILDER_MODE`、`IWRT_SSH_HOST/PORT/USER/PASSWORD/CONNECT_TIMEOUT`、
   `IWRT_WORKDIR`、`IWRT_IB_CACHE_DIR`、`IWRT_SSH_WORKDIR`（旧名）、`IWRT_BUILD_JOBS`、`IWRT_AUTO_REFRESH`、
   `IWRT_REFRESH_INTERVAL_HOURS`、`IWRT_SNAPSHOT_TTL_HOURS`、`IWRT_KEEP_BUILD_ARTIFACTS`、
   `IWRT_IB_MAX_GB`、`IWRT_REPO_CACHE_MAX_GB`。**旧值不会自动搬进库**：升级后一律回到代码默认，
   原来调过什么就去设置页重新填什么。工作目录与工具链缓存也不再指来指去，固定派生自数据目录：
   `<IWRT_DATA_DIR>/builder` 与 `<IWRT_DATA_DIR>/ib_cache`。升级前把旧目录挪过去，缓存才不会"看起来没了"
   （启动日志会提示旧缓存在哪、怎么挪）。
3. SSH 口令**明文存在 `app.db`**（界面上写明了这一点），不再进 `.env`、进程环境或命令行；
   compose 也彻底不再因为缺口令拒绝启动。备份 `data/` 从此等于备份构建机口令，见「五」。
   升级后若还想要旧行为（构建在远端跑），到设置页填一次连接信息即可，之后用「测试连接」按钮验证。
4. 数据目录会明显变大：工具链缓存与每次构建的工作区都在里面（见「五」）。
5. compose 里默认打开了 `user: "99:100"`。原来以 1000:100 跑过的话，数据目录要 `chown -R 99:100`，
   否则构建会在体检阶段报 `workdir_not_writable`（见「一」末尾）。
6. **项目改名 `wrt-web-builder`：compose 的身份全换了**。compose 的 `name:`、服务名、`image:` tag、
   `container_name` 都从 `iwrt-web-builder` 改成 `wrt-web-builder`，二进制也从 `iwrt-builder` 改名，
   镜像内运行用户从 `iwrt` 改名 `wrt`（**UID/GID 仍是 1000:100**，所以数据目录属主不用动）。
   升级次序必须是：**先 `docker compose -p iwrt-web-builder down`（只停容器、不动卷），再 up 新的**。
   次序反过来的现象：compose project 换了，旧容器不会被新 project 接管，两个容器抢同一个端口 →
   `Bind for 0.0.0.0:8118 failed: port is already allocated`。
   刻意**没改**的两样（改了就是换数据、不是换名字）：`IWRT_*` 环境变量前缀照旧（`.env` 不用动）；
   磁盘标记 `.iwrt-ib*` 照旧（改名会让每个工具链组合判定"缺官方原件与包清单"→ 重下 ~120 MB）。
   **数据目录默认值这一项改了**：`/mnt/user/appdata/iwrt-web-builder` →
   `/mnt/user/appdata/wrt-web-builder`（`compose.yaml` 的 `${IWRT_DATA_HOST:-…}` 与 `.env.example`）。
   一直在用 compose 默认值（`.env` 里没设 `IWRT_DATA_HOST`）的部署，升级后挂载会指向新目录：
   旧目录里的数据没丢，但页面里配方与构建历史"突然消失"，还会在新目录里建一份空 `app.db`。
   两条出路，选一条：
   - 不搬数据：在 `.env` 里显式写 `IWRT_DATA_HOST=/mnt/user/appdata/iwrt-web-builder`，继续用旧目录；
   - 跟着改名搬：先停容器（升级与改名同步做的那次，就是上面那条 `-p iwrt-web-builder down`；
     已经在跑新版的用 `docker compose down`），再把旧目录整搬成新名，
     **连 `app.db-wal`、`app.db-shm` 一起**（最近的写入在 WAL 里）：
     `cp -a '/mnt/user/appdata/iwrt-web-builder/.' '/mnt/user/appdata/wrt-web-builder/'`，
     然后按新路径放开属主（`chown -R 99:100 /mnt/user/appdata/wrt-web-builder`，见「一」末尾）；
     起容器确认配方与历史都在，再删旧目录 —— 早删就是真的丢历史。
   已经显式设过 `IWRT_DATA_HOST` 的部署不受这一项影响（`deploy-to-host.sh --data-dir` 就是往远端 `.env` 写它）。

## 二、构建环境（默认就是本容器）

### 2.1 构建位置 =「本机」（默认）：`make image` 就在这个容器里跑

不额外起构建机、不需要口令、也没有 SSH。要求只有三条：

| 要求 | 为什么，不满足时你会看到什么 |
|---|---|
| **宿主是 x86_64** | 官方只发 x86_64 的 ImageBuilder（里面的工具链是 x86_64 可执行文件）。ARM 机器 / ARM 版 Unraid 上跑不了本机模式：体检会报 `wrong_arch`，修法就是换 x86_64 机器，或在「设置」页把构建位置切到「SSH 构建机」指到一台 x86_64 机器。注意这与**目标固件**的架构无关（给路由器编 arm64 固件照样在这台 x86_64 上跑） |
| **容器能出网**（访问两个下载源各自的基址：`IWRT_DOWNLOAD_BASE` / `OWRT_DOWNLOAD_BASE`） | 工具链与包索引都是在构建执行处下载的，本工具不中转。体检那一项叫「本容器能访问官方下载站」，**按源各探一次**（探的就是这个源当前生效的基址 + `releases/`），失败时错误里带 curl 退出码：6 DNS、60 证书、28 超时。只配好一站、另一页照样能刷元数据和构建 |
| **磁盘可用 ≥ 10 GB**（数据目录所在分区） | 一个 ImageBuilder 组合解压后约 1.4 GB，`make image` 中途再吃约 1 GB。体检阈值：`<5 GB` 直接 error、`5~10 GB` 警告；真跑满的表现是构建中途 `No space left on device` 并留下半个产物 |

**镜像里烘了哪些构建依赖、为什么是这一份**：清单不是在官方文档里抄的，而是在**和运行层同一个系统**
（Debian 12）里真跑一遍 25.12.2 x86-64 的 ImageBuilder 测出来的。每一条都对应一个真实报错：

| 缺它 | 你会看到的原话（实测） |
|---|---|
| `zstd` | `tar (child): zstd: Cannot exec` —— 挂在解压 100+ MB 工具链那一步，下载全白等 |
| `gawk` | `Checking 'GNU awk'... failed` —— ImageBuilder 的前提检查直接停（slim 自带的是 mawk，不够） |
| `python3-distutils` | `Checking 'python3-distutils'... failed` —— 它的检查就是 `from distutils import util`，bookworm 的 stdlib 不带 `util` |
| `wget` | 组镜像时 ImageBuilder 自己调 wget 拉包，缺了挂在最后几步 |
| `git` | **只有 `snapshots` 会踩**（实测 `b20261203-213010-1af733`）：FIT 镜像都已生成，最后写 `profiles.json` 那一步的 IB 脚本调 `git rev-parse HEAD` → `FileNotFoundError: [Errno 2] No such file or directory: 'git'` → 退出码 2（`err_code=missing_build_tool`）。release 分支（24.10 / 23.05 / IWRT 25.12.2）的脚本不调 git；装了 git 之后它在 IB 目录里返回 128，脚本自己容忍，只是少一个 `git_commit` 字段 |
| `qemu-utils` | `WARNING: Install qemu-img to create VDI/VMDK images` + `Error 1` —— **x86/64 机型**才有这条，白等一整轮 |
| `genisoimage` | `bash: line 1: mkisofs: command not found` → `Error 127`（x86 的 ISO 那一步） |
| `unzip` / `cpio` / `file` / `perl` / `rsync` / `patch` / `diffutils` | 前提检查或某个构建步骤里一个难懂的 `command not found` |

因为这张表是**实测**出来的，所以 Dockerfile 里除了 `apt-get install` 还有一句自检：
镜像构建时对上面这些命令逐个 `command -v`，少一个就直接失败（顺带检查 `awk` 是 GNU Awk、
`from distutils import util` 能 import）。不写这句的后果：漏装依赖要等到第 5、6 阶段才暴露，
那时用户已经等了 5–10 分钟，而 `tar: zstd: Cannot exec` 完全看不出是镜像少装了一个包。

顺带说明**为什么不在运行中的容器里 `apt-get install`**：本机模式下缺工具是**镜像的问题**，
现装的东西重建容器就没了，而且没人知道那次 apt 拉到了哪个版本 —— 所以体检在 local 模式
只会报 `zstd_missing_in_image`（附修法），不动手装。ssh 模式仍会自动补 zstd（那台机器是长驻的构建机）。

> 有一条依赖风险现在还没被覆盖：**部分路由器机型**会在 ImageBuilder 里编 `.dts`，用到
> `scripts/dtc/dtc`，而实测 x86/64 的包里没有 host `dtc`。撞上时会在 `make image` 里报
> `dtc: command not found`，那时只需补一个 Debian 包 `device-tree-compiler`（约 200 KB），
> 不需要整套 gcc；在补之前可以在「设置」页切到「SSH 构建机」走现成的构建机。见 `内部决策记录 05`「单镜像自带构建能力」第 3 条。

### 2.2 「设置 → 构建位置 = SSH 构建机」：想把构建挪到另一台机器时用

打开页面右上角「设置」，在「构建位置」选「SSH 构建机」，填：

| 字段 | 例子 | 说明 |
|---|---|---|
| 主机 / 端口 | `builder.example` : `2223` | 构建机的 SSH 地址（另一仓库 另一台构建机的容器的默认端口是 2223） |
| 账号 / 口令 | `builder` / （你的口令） | 口令**明文存**在数据目录的 `app.db`（界面上写明了）；备份 `data/` 从此等于备份口令 |
| 连接超时 | 15 s | 握手超过这个值就报 `ssh_timeout` 并给出排查建议 |

填完先点**「测试连接」**：它拿表单里当前填的值（口令留空 = 用已存的）真连一次并分类报错，
不用先保存、也不会发起构建。保存后所有后续构建走这台机器；切回「本机」即时生效。

**ssh 模式下构建机会用到 `<数据目录>/builder` 与 `<数据目录>/ib_cache` 这两个路径 —— 但它们要在
构建机上预先建好**（路径按构建机自己的文件系统解释）。没建的话体检会报
`workdir_not_writable` / `ib_cache_not_writable`，错误里直接附可复制的 `mkdir -p ... && chown -R ...` 命令。

对端可以是另一台构建机的容器（Ubuntu 22.04、SSH 2223、账号 `builder`
UID 99/GID 100、`NOPASSWD:ALL`、`/opt` 持久化）。它故意不写进本仓库 compose 的 `depends_on`：
不在同一台机器上时硬绑只会让这边起不来还看不出是谁的问题。ssh 模式下的要求与旧版一致：
需要出网、`/opt` 磁盘 ≥ 10 GB、x86_64、装 `zstd` 时要免密 `sudo`（体检会自动 `apt-get update && install`，
实测装上 `zstd 1.4.8`；补失败会报错并给出可复制的命令）。

什么时候值得用 ssh：① 宿主机不是 x86_64；② 不想让构建吃 `/data` 那块盘（Unraid 上那是数组盘，
构建会产生几十万个小文件）；③ 想让构建与 Web 服务分开重启互不影响。

### 2.3 `ib/` 缓存怎么回收（两种模式一样）

`ib/` 按「版本+target+subtarget 组合」复用，总量超设置页的「ImageBuilder 缓存上限」（默认 20 GB ≈ 8 个组合）
按最近最少使用删**整个组合目录**（目录名就是组合，能一眼看出删了哪个）。

这个组合缓存**不含机型（profile）**，所以同子目标下不机型共用一份工具链 —— 里面有四样东子会跳到下一次构建：

| 东西 | 下一次构建怎么处理 |
|---|---|
| `.config`（镜像格式 10 个开关 + 根分区大小） | 不拿上一轮改过的当基线：解压时另存了一份**官方原件**（`ib/<组合>/.iwrt-ib-config.orig`），每次都从它重写。你手改过 `<IB>/.config` 会被丢弃，日志里报 `image_config_restored` |
| `packages/`（ImageBuilder 自己的本地包源） | 第三方包只在这一轮存在；开头与收尾各清一次（按解压时存下的官方名单 `ib/<组合>/.iwrt-ib-packages` 比），所以上一轮被 kill 留下的包不会默默装进下一轮的固件 |
| `build_dir/target-*/root-*`（半截 rootfs） | 开头删掉。不删的话，被 kill 那一轮留下的 `lib/apk/db` 会让下一次 `make image` 挂在 `rm: cannot remove ...: Directory not empty` |
| `build_dir/target-*/linux-*` 与 `dl/` | **故意留着复用**（这就是热构建 40–50 s、冷构建 200 s+ 的差别），也是 libc/kernel 包文件所在地，清缓存时不碰 |

第三方包的**下载**也复用：存在 `<数据目录>/builder/repo-cache/`（上限在设置页，默认 2 GB，
按最久未用清）。默认不重下，构建日志会写出复用了哪一天、哪个 `sha256` 的文件；
**后端不会发现源上内容换了**（不发 HEAD、不比 Last-Modified），要重下就在「5. 第三方包」卡片
最上方勾一次「本次全部重新下载」（只影响本次，新文件仍写回缓存）。

## 三、两个下载源，以及换内网镜像源

界面上有两个构建页 ——「ImmortalWrt 构建」和「OpenWrt 构建」（`#tab=immortalwrt` / `#tab=openwrt`，可直接收藏）。
两页布局完全一样，只是各问一站；版本、机型、包索引、配方、构建历史**按源各存一份**，互不混。
队列只有一条，所以两页的构建会互相排队（两条 `make image` 共用一份 ImageBuilder 会互相污染）。

下载源只有 `.env` 这一个配置处，两站各一项：

```bash
# .env，末尾斜杠写不写都行；不写或留空 = 用各自的官方默认
IWRT_DOWNLOAD_BASE=https://downloads.immortalwrt.org
OWRT_DOWNLOAD_BASE=https://downloads.openwrt.org
```

- **两个变量完全对称，没有"只启用一个源"的开关**：不写或写成空串就用内置默认，两个页面一直在。
  不想让用户进 OpenWrt 页只能在前置代理/防火墙那层挡 URL；在应用里做开关的代价是
  "这一页到底存不存在"变成运行期状态，链接、配方、历史都会跟着漂。
- 填了但格式不合法（不是 http/https、带路径或查询串）不会让服务起不来：启动日志逐条点名 + 回落到内置默认，
  设置页与 `/api/health` 里 `using_default` 会变回 `true` —— 那是唯一能看出"我填的没生效"的地方。
- **加源 / 换源的完整步骤**（新增 OpenWrt 那站，或把某一站换成内网镜像，都是这一套）：
  1. 改 `.env` → `docker compose up -d`（或直接重启进程）。老数据不用动：库会自动升到 schema v7 ——
     五张元数据表（versions / targets / devices / packages / status）与 `recipes` 重建并加 `source` 列
     （主键/唯一约束改成带源），`builds` 直接 `ADD COLUMN source`，已有的行全部标成 `immortalwrt`。
     实测在真库副本上跑：行数一条不少（包索引 19888 行、配方 11 条、构建 107 条都在，全为 `immortalwrt`）。
  2. 打开对应页点「刷新元数据」。**新页第一次是空的**（版本列表为空、历史为空），这是正常的 ——
     元数据按源分表存，不会从另一站抄。
  3. 「设置」页那两个卡片点「测试连接」：通不通、解析到几个版本目录，各源独立结论。
  4. 之后正常构建。同一坐标在两站选出来的东西**不等价**（实测 24.10.7/ath79/generic：
     ImmortalWrt 360 机型 / 38 条出厂包，OpenWrt 372 机型 / 29 条；补丁号也不同步，
     2026-12-03 实测 OpenWrt 已到 25.12.6、ImmortalWrt 是 25.12.2）。
- 换工具链缓存：缓存目录按 `<源>-<版本>-<target>-<subtarget>` 命名，所以**换源不会复用另一站的旧工具链**
  （首次构建那一组合会重下一份，约 100 MB）。改名前留下的不带前缀的旧目录不会被复用也不会被偷偷删，
  体检里有一条 `LEGACY=<n>` 告诉你有几个，LRU 回收会照常清它们。

### 换成内网镜像站

只需要改对应那一项：

```bash
# .env，末尾斜杠写不写都行
IWRT_DOWNLOAD_BASE=https://mirror.example.internal/immortalwrt
```

三个前提，缺一个就会在页面上看到难懂的失败：

1. **目录布局要一致**：`releases/`、`releases/snapshots/`、`packages/<arch>/…`。
   缺目录时的现象是 `upstream_not_found`（错误里会打印它实际请求的 URL，方便对着镜像站核对）。
2. **构建执行处也要能访问它**：ImageBuilder 的下载与解压都发生在跑 `make image` 的那台机器上
   （本机模式就是这个容器，本工具只发命令）。只改了这里而那边访问不到，表现是工具链阶段失败。
3. **自签证书要两边都装信任根**。工具这边用 rustls 且读**系统** CA store（reqwest 0.13 → `rustls-platform-verifier`），
   现象是抓目录列表就失败（`upstream_unreachable` / `UnknownIssuer`）。做法：

   ```dockerfile
   # 做一层派生镜像，别在运行中的容器里改（重启就没了）
   FROM wrt-web-builder:0.2.0
   USER root
   COPY my-company-ca.crt /usr/local/share/ca-certificates/
   RUN update-ca-certificates
   USER wrt
   ```

   ssh 模式下，构建机那侧同样要把 CA 放进**它自己的** `/usr/local/share/ca-certificates/` 并
   `update-ca-certificates`（它下载用的是那台机器上的 `curl`/`wget`，读的是它自己的信任库）。
   本机模式只要一层：镜像里已经有 `ca-certificates`，把 .crt 放进派生镜像就够了。

   为什么是改信任库而不是"关掉证书校验"：关掉之后，任何能插进这条链路的人
   都可以把下载下来的 ImageBuilder 换成他改过的版本，最后刷进你路由器的是他的固件。

## 四、不用 Docker，直接跑二进制

```bash
cd frontend && npm ci && npm run build && cd ..   # 必须先有 frontend/dist
cargo build --release --locked
./target/release/wrt-web-builder        # 默认监听 0.0.0.0:8080，数据 ./data，构建就在本机跑
# 想让构建走另一台机器：起服务后打开「设置」页切构建位置，没有任何 SSH 环境变量可设
```

直接跑二进制时工作目录固定是 `./data/builder`（跟着 `IWRT_DATA_DIR` 走；工具链缓存在 `./data/ib_cache`），
本机模式要求**这台机器**是 x86_64 并且装了上面那张表里的命令 —— 桌面 Ubuntu/Debian 通常已经有大半，
缺什么体检会逐条列出来（本机模式不会替你 `apt-get`）。

`npm run build` 这一步不能省：缺 `frontend/dist` 时编译会**直接失败**并说明原因。
这不是苛刻，而是因为内嵌库对不存在的目录不报错，只会"嵌进去 0 个文件" ——
不拦的话你会得到一个构建成功、打开却全 404 的二进制。

> **`.env` 只有 docker compose 读**，二进制自己不读它（没有 dotenv 那套机制）。
> 直接跑二进制要么 `export` 那几个剩余的变量（`IWRT_LISTEN` / `IWRT_DATA_DIR` /
> `IWRT_DOWNLOAD_BASE` / `OWRT_DOWNLOAD_BASE`），
> 要么 `set -a; . ./.env; set +a` 再启动。其余可调项不在环境变量里，在「设置」页（存 `app.db`）。
> 疏忽了会看到两种现象：改了 `.env` 却"没生效"；或者照 `.env.example` 里的 `IWRT_DATA_DIR=/data`
> 在宿主机上直接跑，程序启动就报数据库打不开（`/data` 是容器里的路径）。

开发期：`cargo run`（debug 构建的前端是运行时从磁盘读的，改前端只需刷新页面）
+ `cd frontend && npm run dev`（Vite 把 `/api` 代理到 8080）。

## 五、数据在哪、要备份什么

| 位置 | 内容 |
|---|---|
| `data/app.db` | 版本/机型/包索引缓存、配方、构建历史、日志事件，**以及「设置」页的全部内容（含 SSH 口令，明文）** |
| `data/builds/<id>/` | 该次构建的产物文件（只留最近 10 个有产物的构建 —— 个数在设置页改；更早的记录、日志与 sha256 仍在） |
| `data/ib_cache/`（容器里是 `/data/ib_cache`） | ImageBuilder 工具链缓存：每个「版本+target+subtarget」组合解压后约 **1.4 GB**。可删，下次重新下载；总量超设置页的上限（默认 20 GB）会按最久未用删整组合 |
| `data/builder/builds/<id>/` | 构建中间目录（含 ImageBuilder 的 `build_dir`，再吃约 1 GB），**每次构建结束（成败都算）会自动删**；服务被杀时留下的残留会在下一次构建开始时清掉 |
| `data/builder/repo-cache/` | 第三方包下载缓存（按 URL 存文件 + `.meta` 记 sha256/大小/时间）。超设置页的上限（默认 2 GB）按最久未用清；整目录可删，只是下次多下一次 |

> **⚠ 本机模式下这个卷会长得很快**：默认落点 `/data` 是 bind mount 出去的宿主机目录，
> 一次 x86/64 构建从下载到打包会产生几十万个小文件、峰值几个 GB。
> 体检的磁盘项与设置页的缓存上限就是为这个加的；如果那块盘小或慢，
> 只能换 `IWRT_DATA_DIR` 整搬家到别的盘（`.env` 改 + 卷挂载同步改，两者必须一起改，
> 只改一边会看到程序在新路径建出一个全新空库），或者到设置页把构建位置切到「SSH 构建机」，让构建产物落在那台机器上。

备份只需要 `data/`（想省事就整目录备；`builder/` 与 `ib_cache/` 那部分删了只是下次重下工具链，不必备）。
**从本版本起备份 `app.db` 等于备份构建机口令**：SSH 口令按设计明文存在设置表里（换取的是
"重启不丢、不经过 `.env` 与进程环境"，见 `内部决策记录 05`）。备份介质要按"里面有口令"的级别对待；
配方里的 PPPoE/WiFi/root 口令依旧不入库（只在单次构建期间驻留内存）。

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
| 启动就退出（退出码 1、反复重启）：`unable to open database file` | 数据目录是 docker 首次以 root 建的（755），容器（默认 `user: "99:100"`）写不进去 | 宿主机上 `mkdir -p <数据目录> && chmod 777 <数据目录>`。这时改 `user:` 没用（挡住的是权限不是 UID） |
| 体检 `workdir_not_writable`，明细是 `touch: cannot touch '/data/builder/.iwrt-probe': Permission denied` | 改了 compose 的 `user:`（或换过镜像默认身份），但数据目录属主还是上一个身份建的 | 两边成对改：`user: "99:100"` ↔ `chown -R 99:100 <数据目录>`；注释掉 `user:` ↔ `chown -R 1000:100 <数据目录>`。见「一」末尾 |
| 配方与构建历史"突然消失" | 数据目录换到了另一个目录（改了 `IWRT_DATA_HOST` 或 compose 默认值，但没搬数据） | 核对 `.env` 与 `docker inspect` 里的挂载源；把两个目录都 `ls -l` 确认哪份有内容，**别删错**（删一份就是真丢历史）。搬数据：停容器 → `cp -a 旧目录/. 新目录/`（连 `app.db-wal`/`-shm` 一起，最近的写入在 WAL 里）→ 确认后再删旧目录 |
| up 报 `Bind for 0.0.0.0:8080 failed: port is already allocated` | 宿主机 8080 已被占（Unraid 自己的 Web UI 默认就是 8080） | `.env` 里 `IWRT_WEB_PORT=8081`，再 `docker compose up -d` |
| 体检 `local_exec_failed`（本机模式） | 容器里连 `/bin/sh -c` 都起不来：镜像被换过、或进程数被限制 | `docker exec <容器> sh -c 'echo ok'` 先确认；再看 `docker stats` / 宿主机 dmesg |
| 体检 `zstd_missing_in_image` / `tools` 一项报缺命令（本机模式） | 运行镜像少了构建依赖（不该在运行时 apt 装） | 按 `fix` 里点名的 apt 包补进 Dockerfile 运行层并重建镜像；本机模式的 `fix` **不给** `apt-get` 命令（这个容器没有 sudo，现装的东西一重建也没了），重建后镜像自检会替你把关 |
| `make image` 跑到尾声才失败，`err_code=missing_build_tool`，日志里是一段 `FileNotFoundError: [Errno 2] No such file or directory: 'git'`（镜像都组完了才挂） | 构建环境缺可执行文件：snapshots 的 ImageBuilder 在写 `profiles.json` 那一步调 `git rev-parse HEAD`，而镜像/构建机没装 git。**与机型、选包、网络无关**，改「包名」框没有用 | 本机模式：重建镜像（运行层现已带 git）；ssh 构建机：`sudo apt-get install -y git`。补好环境后原样重跑，工具链缓存还在（不会再解压 1.4 GB） |
| 体检 `wrong_arch` | 这台机器不是 x86_64，而官方只有 x86_64 的 ImageBuilder | 换 x86_64 机器，或在「设置」页把构建位置切到「SSH 构建机」指到一台 x86_64 构建机 |
| 构建中途整个容器消失、页面 502，重启后这条构建是 `interrupted` | `-j$(nproc)` 读的是**宿主机**核数，容器被打进 OOM | 「设置」页把「构建并发」从空（=按 nproc）改成 2（或 4）：保存即生效（从下一条构建起），不用 `docker compose up -d`；要给硬上限就放开 compose 里注释掉的 `mem_limit`/`cpus` |
| `make image` 里出现 `WARNING: updating …packages.adb: unexpected end of file`，紧接着一大片 `(no such package)`（连机型出厂包 `uci`/`busybox`/`procd` 都在里面） | 先分清两种：**①** 上面还有 `wget: WGETRC points to … Permission denied` + `ERROR: wget: exited with error 1` → 是我们自己的 wgetrc 权限问题（0.2.0 已修：这个文件必须 0644，因为 IB 里 apk 的取包助手跑在 fakeroot 里，那个状态的 wget 读不动 0600）；**②** 没有 wget 那两句 → 才是链路/上游 | ①：看日志里 `wgetrc 就位：-rw-r--r--… | euid=…` 那行的权限位。②：日志里 `repo_probe` 那几行是分流依据 —— **200 + 正常大小** → 地址没问题（代理/透明网关/MTU/IPv6 方向）；**000 / 超时 / 大小不对** → 链路或上游，`docker exec <容器> curl -v <那个 .adb 地址>` 往下查。构建本身已会自动重试（10 s、必要时再 30 s） |
| 体检 `ssh_connect_failed`（仅 ssh 模式） | 端口/防火墙/构建机没起 | 宿主机 `nc -vz builder.example 2223` |
| 体检 `ssh_auth_failed`（仅 ssh 模式） | 口令不对；**构建机容器重建后口令会回到它 compose 的 `.env` 值** | 到「设置」页重填口令（填完点「测试连接」验证再保存）；页面「设置 → SSH 连接 → 测试连接」也能提前复现这个错 |
| 启动日志一开头一串 warn「`IWRT_XXX` 不再是环境变量」 | 旧 `.env` 里还留着已搬家的键（构建位置 / SSH / 工作目录 / 并发 / 缓存上限等） | 这些键**现在一律不读取**（warn 后忽略），照日志提示从 `.env` 删掉即可；原来调过的值去「设置」页重填 |
| 升级后"工具链缓存怎么没了"（每次构建都重新下载工具链） | 缓存目录改成了从数据目录派生的 `<数据目录>/ib_cache`，旧位置（例如 `.env` 曾指的 `/opt/wrtbuilder/ib`）还在原地成了孤儿 | 启动日志会打一条 info 说明旧缓存在哪；`mv 旧目录 <数据目录>/ib_cache` 一次即可（不挪也只是下次重下工具链，不影响正确性） |
| 工具链阶段失败 | 构建执行处不能出网 / 证书 | 看错误里的 curl 退出码：6 DNS、60 证书、超时 网络 |
| 工具链下载跑到一半报 `toolchain_failed`（curl 56 / 28） | 链路慢或被中断（实测过 47.9 MB 以 17 KB/s 爬、最后断在 17%） | 直接重跑：会从 `.part` 断点接着下，不会从 0 开始（一次构建内也会自动续传重试 3 轮） |
| `packages_unresolvable` | 装包时 apk/opkg 解不出依赖。多数是官方 `snapshots` 两侧包索引不同期，**不是包名写错、也不是网络问题** | 见下面「构建失败怎么读」；重跑不会变好，等官方重建索引或改用一个正式版本 |
| `packages_conflict` | 包**互斥**：日志里是 `ERROR: unable to select packages:` + `conflicts:` 行。典型是第三方归档里同时放了两个都提供同一虚拟包的实现（实测 nikki 归档里的 `mihomo-alpha` 与 `mihomo-meta`） | 在那条第三方包的「包名」里只留一个（多个用空格或逗号分隔）；没选中的包仍会留在本地仓库里，当依赖用时才会被挑走。重跑不会变好 |
| 提交时 400：`bad_url_shape` / `unsupported_suffix` | 第三方包地址不是“一个文件”（填了目录页、GitHub 发布页，或后缀不支持） | 要文件直链：GitHub 在 Releases 的 Assets 里右键复制链接（带 `/releases/download/`） |
| 提交时 400：`invalid_package_name` | 第三方包的「包名」里填了不是包名的东西（写了文件名 `nikki-2026.10.10-r1.apk`、中文、全角标点以外的怪字符） | 填包名而不是文件名（`nikki`）；多个用空格或逗号分隔。拦在提交时是为了不让你自跑一趟（下载几十 MB + 跑 make 才知道拼错） |
| `make image` 失败，日志一行 `bash: line 1: *1024*1024: syntax error`，挂在 `root.ext4` | 勾了 ext4，但这个机型（典型是路由器机型）的 `.config` 没有分区大小符号 | 第 7 步「根分区大小」关了覆盖且机型又没这一行时，工具会补默认 300 MiB（日志写「补默认值 300 MiB」），正常不该再见到这条；真见到就把日志里那一行和 `<IB>/.config` 里的 `CONFIG_TARGET_ROOTFS_PARTSIZE=` 行贴进 issue（机制见 `内部设计记录 04` §9.3） |
| 出的 ext4 / 虚拟盘里的可装包空间太小（`make_ext4fs … out of space?`），或反过来产物大得下载不动 | 第 7 步「根分区大小」填的值不合适 | 页面第 7 步下面那个数字框改一下（160–8192 MiB，默认 300）；想完全照官方尺寸就别动它并把「开覆盖」关掉。历史页「根分区大小」显示的是那次构建**回读 `.config` 后**的生效值，可直接核对（见 README §九） |
| 提交被拒：`[rootfs_partsize_range] image_formats.target_rootfs_partsizes` | 根分区大小填到 160–8192 之外（含清空输入框 —— 清空按 0 处理） | 填回区间内的整数，或关掉「开覆盖」沿随机型默认；为什么必须有下限见 README §九 |
| `image_format_tool_missing` | 第 7 步勾了 qcow2/vdi/vmdk/vhdx 或 ISO，但构建机缺 `qemu-img` / `mkisofs` 一族工具（系统 PATH 和 IB 包内 host/bin 都探过了） | 按报错里的修法装（`apt-get install qemu-utils genisoimage`）；或在第 7 步把对应格式关掉。这是**装包之前**的预检，不修就只能换选择 |
| 第三方包阶段 `repo_package_not_found` | 「包名」里填的名字在这个归档里找不到 | `err_text` 会把**扫到的全部包名**列出来，照着抄（名字来自包自己的元数据或文件名，与文件名前缀未必一样） |
| **刷完 LAN ping 不通、LuCI 打不开**（25.12.x 固件，本次修复前的构建） | 25.12 出厂 lan 是 `list ipaddr 'ip/24'`（没 `option netmask`），旧脚本一行 `uci set network.lan.ipaddr=…` 把 list 打平成单值 option，/24 跟着没，netifd 就按 **/32** 配 → br-lan 没有子网路由 | 先自查：`ip -4 addr show br-lan` 看是不是 `/32`（或是 `uci show network.lan` 里既没 `netmask` 也没 `/前缀`）。能串口/SSH 就手救：`uci set network.lan.netmask='255.255.255.0' && uci commit network && /etc/init.d/network restart`（LuCI 里子网掩码为空是同一原因）。根治：用现在的版本重新构建再刷 |
| 填了 LAN IP，刷完设备上还是上级 DHCP 给的地址（本次修复前的构建） | 机型 lan 出厂是 `dhcp`，旧脚本只写地址没置 `proto='static'`，地址根本没生效 | 现在填了 LAN IP 会一并置 `static`（代价：这类机型刷完 LAN 口变成你填的静态网段，接 LAN 的设备要跟着改网段）；旧固件上手救：`uci set network.lan.proto='static' && uci commit network && /etc/init.d/network restart` |
| 产物下载按钮置灰「产物已清理」 | 保留策略删了文件（记录与 sha256 还在） | 重新构建 |
| OpenWrt 页版本列表是空的、历史也是空的 | 那一源还没刷过元数据（元数据按源各一份，不会从另一站抄） | 在那一页点「刷新元数据」；想先确认能不能连上，去「设置」页那一源点「测试连接」 |
| 某个包在 ImmortalWrt 页搜得到、OpenWrt 页搜不到（例：成批的 `luci-i18n-*-zh-cn` 中文语言包） | 正常：两站的包索引不是同一套（实测 24.10.7/mips_24kc：ImmortalWrt 9843 个包 / 146 个 zh-cn，OpenWrt 9236 / 91） | 别照另一页的包名硬填。提交时后端会按**当前这一页那个源**的索引预检，缺的包会在构建按钮上方以 `packages_not_in_official_index` 列出来（只警告，不替你删） |

### 构建失败怎么读（四个最容易误判的报错）

**1. `make[…]: *** [package_install] Error 5` 不是根因。**
那是 make 在记账（“我调的这个子目标失败了”），真正的报错在它**上面**。旧版本只截最后一行，
所以你看到的就是这种没信息量的一句；现在会把上面那一整块报错贴出来。

**2. `ERROR: unable to select packages: … (no such package)` → 官方快照自己没同步。**

```text
ERROR: unable to select packages:
  libubox20261103 (no such package):
    required by: procd-ujail-2026.11.03~fb611687-r2[libubox20261103]
    required by: mtd-29[libubox20261103]
```

先排掉上一条那种"索引根本没拉到"的情况（那种会有 `unexpected end of file`）；
真正拉到索引还报这个，才是下面这个原因。报错里的 `procd-ujail` / `mtd` 是机型出厂就依赖的包，**不是你加的包**。原因是官方
`snapshots` 有两个包索引：机型专属仓库（`targets/<target>/<subtarget>/packages`）和
该 arch 的基础仓库（`packages/<arch>/base`）。它们各 30~50 分钟重建一次，但不是同一次构建 ——
新索引里的包可能依赖旧索引里还没有的库。

怎么确认（在你的机器上就能跑，不用构建机）：

```bash
curl -sI https://downloads.immortalwrt.org/snapshots/targets/airoha/an7583/packages/packages.adb | grep -i last-modified
curl -sI https://downloads.immortalwrt.org/snapshots/packages/aarch64_cortex-a53/base/packages.adb | grep -i last-modified
```

两边日期差超过 3 天就是它了（实测那回差了 22 天：11-17 对 10-26）。
页面上体检阶段的 `repo_index_skew` 告警会直接把这两个日期写出来，赶在下载工具链之前。

想自己看一眼两个索引里到底有什么（在**跑构建的那台机器**上，ImageBuilder 目录里已经缓存了索引；
本机模式就在容器里 `docker exec -it wrt-web-builder sh`）：

```bash
cd /data/builder/ib/snapshots-<target>-<subtarget>   # ssh 模式则是 /opt/wrtbuilder/ib/…
./staging_dir/host/bin/apk adbdump dl/APKINDEX.*.tar.gz | grep '^P:libubox'
```

处置：**不要反复重跑**（官方索引我们重建不了，重跑只是再等一轮下载）。要么等日期追平，
要么改用一个正式版本（如 `25.12.2`），要么先不选会依赖到没同步库的机型。

**3. `repo_bad_url` 与提交时的 `bad_url_shape`：地址要直接指到文件。**
填目录页、填 GitHub 发布页（`…/releases`）都不行 —— 要 `…/releases/download/<tag>/<包名>.apk`
这种直链，或者一个装着 `.ipk`/`.apk` 的 `.tar.gz`/`.zip` 归档。
这类地址现在在提交时就被拦住（不用等排队 + 下载 + 一分多钟才在日志里报错），
报错里会直接说清这个地址为什么不是文件。

**4. `[packages_conflict]`：同一个第三方归档里摆了两个不能共存的包。**
很多项目的 release 只发一个按 arch 的 tar.gz，里面把**几个可选实现一起摆上**。
实测 `nikki_x86_64-openwrt-25.12.tar.gz` 里有 7 个包，其中 `mihomo-alpha` 与 `mihomo-meta`
都提供虚拟包 `mihomo`、又互相 `conflicts`（`nikki` 依赖 `mihomo`）：
两个一起写进 `PACKAGES` 时 apk 无解。

```text
ERROR: unable to select packages:
  mihomo-alpha-2026.08.16:
    conflicts: mihomo-meta-1.19.32[mihomo=2026.08.16]
    satisfies: world[mihomo-alpha]
               nikki-2026.10.10-r1[mihomo]
```

怎么办：在那条第三方包的**「包名」**里只留要装的那几个（空格或逗号分隔，例：
`nikki luci-app-nikki luci-i18n-nikki-zh-cn`）。没选中的包文件仍会留在构建机的本地仓库里 ——
这是故意的：官方 25.12.2 的四个 feed 里没有 mihomo，删掉的话 `nikki` 的依赖就解不开。
所以那个 mihomo 实现会由 apk 自己挑一个进固件：是谁，看日志里“另有 N 个已放进本地仓库”那行
与 `summary.thirdparty_in_repo`。包名留空则全装，日志会先以 `repo_all_packages_selected` 把名单摊开。

## 七、安全边界（务必看一眼）

- **单用户、没有登录**。任何人能访问 8080 就能下发构建、下载你的固件。只放在可信内网，
  不要映射到公网，也不要放到公司 VPN 之外的反代后面。
- **SSH 构建机口令明文存在 `data/app.db` 的设置表里**（这是拍板的取舍：换来的是"重启不丢、
  不进 `.env` / 进程环境 / 命令行 / git 历史"；界面与本文都写明了）。**接口、日志与 SSE 从不回显它**
  （GET 只给"已设置 + 掩码"；实测哨兵口令在服务日志、SSE 与构建事件表里命中 0），
  **但拿到 `app.db` 文件的人能直接读到口令** —— 备份介质要按含密码级别保管。
- **⚠ 本工具走明文 HTTP（没有 TLS、没有登录）。"口令明文入库"+"明文传输"两条加在一起，
  意味着「仅限可信内网」不是建议而是前提**：不要把 8080 映射到公网，也不要经公司 VPN 之外的反代暴露；
  同网段的任何机器都能看到你的构建口令 —— 这是当前设计的边界，不是一个可以打开的开关。
- **本机模式的 root 口令**：在构建执行处 `openssl passwd -6 -stdin` 算成 crypt 哈希再进固件，
  明文只短暂存在于构建目录下一个 `0600` 的临时文件里（`write_text` 直接落目标路径，
  **不经 `/tmp`**，也不进命令行），构建结束连目录一起删。
  实测：`kill -9` 打断构建后，哨兵串在服务日志、`app.db`、事件表与 `/tmp` 里命中都是 0
  （`MODE=local scripts/smoke-restart.sh` 就是复查这条的）。
  （ssh 模式同样：三类构建秘密零命中；设置里的 SSH 口令是**唯一**按设计落库的秘密 —— smoke 脚本里
  两类哨兵是分开的两个变量，别合并回去，否则"app.db 命中 0"这条会永远红。）
- 配方**不存任何口令**（PPPoE 口令 / root 明文），套用配方后需要重填，页面上会提示。
- 明文口令也不写进本地草稿（浏览器 `localStorage`）。

## 八、测试与验收入口

| 命令 | 覆盖 |
|---|---|
| `cargo test -p wrt-web-builder` | 全部单测与本地集成测试；真机测试（`*_ssh`）在没设 `IWRT_SSH_PASSWORD` 时自动跳过 —— 这套 `IWRT_SSH_*` 只是**测试脚手架**的输入，服务端已经完全不读它们（连接信息只认设置页） |
| `cargo clippy --workspace --all-targets -- -D warnings` | 静态检查（必须全绿） |
| `scripts/smoke-static.sh [二进制路径]` | 静态托管、缓存策略、SPA fallback、`/api` 未被吞 |
| `scripts/smoke-restart.sh` | 构建中途 `kill -9` 后重启：`running` → `interrupted`、历史/日志/配方仍在、两类秘密零命中（不碰真 `data/`，用的是副本）。默认 `MODE=ssh`（对端换成哑 TCP 服务，不需要联网也不需要构建机）；`MODE=local scripts/smoke-restart.sh` 是真在本机跑一次构建再杀，额外多查两处：**构建工作目录**与 **`/tmp`** 里没有明文口令（需要 x86_64 + 出网 + 依赖齐） |
| `scripts/check-lan-netmask-offline.sh` | 把生成的 uci-defaults 脚本**用固件自带的真 `uci` 落盘跑一遍**：4 种出厂 LAN 形态（25.12 /24、/22、lan=dhcp、24.10 /16）都必须留住掩码 + 2 种 wan 形态的 PPPoE 残留清理 + 1 条反向对照（旧写法必须显示为丢掩码）。需要一个 rootfs tar（默认指 probe 产物，`IWRT_ROOTFS_TAR=…` 可换），不联网、不进 CI。为什么要它：单测能证明“uci 收到什么参数”，证不了“落盘后文件变成什么” —— 真机那次 ping 不通就在这一层 |
| `NODE_PATH=$(npm root -g) node frontend/e2e/11-e2e.mjs` | 浏览器端到端：选机型 → 选包（拆成两张卡：「3. 出厂软件包」`factory-package-card` / 「4. 定制软件包」`custom-package-card`）→ 存/套配方 → 网络配置 → 构建 → 下载；网络卡底部不再有「配置摘要」，「口令只显示 `***`」的断言挂在提交卡片的 `build-summary`。playwright 不必全局装：`IWRT_PLAYWRIGHT_DIR` 指向任何装有 playwright 的 `node_modules` 即可；默认驱动 `./target/debug/wrt-web-builder`，换 `IWRT_SERVER_CMD` 可指任何二进制（例如 release 那份）；`E2E_BASE=http://127.0.0.1:8080` 就是走"二进制内嵌的前端"，不设则走 vite dev |
| `IWRT_PLAYWRIGHT_DIR=… node frontend/e2e/12-image-formats.mjs` | 第 7 步「镜像格式」的浏览器端到端（**不跑真构建**）：面板位置、两组各至少一个的前后端双向硬拦、默认值、路由器机型提示、提交前摘要、**根分区大小三态（默认开 + 300 / 关覆盖只置灰输入框 / 只勾 ISO 时滑块与输入框都置灰 / 填 100 前后端同一 field+code 打回 / 送 `null` 不得 500）**、草稿 reload 往返（含「不覆盖」这一态）、**老配方没有该字段自动按默认补**、x86 二级门提示、**引导开关按机型置灰 + 强制（x86 两个 / loongarch64 只留 UEFI / armsr 全置灰；置灰的开关强行点不动、reload 后原值仍在；只勾 BIOS 送后端得 400）**、**根文件系统那一档按机型官方清单讲（`data-device-fs` 分别是 ath79=`squashfs`、rockchip=`ext4+squashfs`、loongarch64=`ext4+targz`；对应三种文案，根分区大小的提示跟着换）** |

| `IWRT_PLAYWRIGHT_DIR=… node frontend/e2e/14-dual-source.mjs` | 「两个下载源」这套双页结构的浏览器端到端（**不跑真构建**，自带后端与 `data/` 副本，`E2E14_PORT=8078`）：页头三个入口与副标题、健康徽章 tooltip 里两源基址与来源（内置默认 / 来自哪个变量）、**老草稿 `iwrt.draft.v1` 一次性迁到 ImmortalWrt 那页**（且不把口令带进新键、老键被删、另一页读不到）、两页草稿互不覆盖、`#tab=openwrt` 深链与脏 hash（`#tab=nope` 同文档切换保持当前页、冷启动落回默认页）、OpenWrt 页没刷新时是 `versions-empty` 空态而不是报错、收藏的 `?build=<id>#tab=openwrt` 跨源深链会写明「这条构建属于 ImmortalWrt，不是本页的 OpenWrt」、本页构建时页头**不**显示「另一页正在构建」而切到另一页才显示、另一页历史里没有这一行 |
| `IWRT_PLAYWRIGHT_DIR=… node frontend/e2e/13-settings.mjs` | 「设置」页的浏览器端到端（**不跑真构建**，自带后端与 `data/` 副本）：视图切换、代码默认值与 `data_dir` 不上设置页、派生缓存路径展示、改并发即时生效、**PATCH 语义（只改一个字段不会动已存口令，sqlite 直查复核）**、口令不回显（placeholder 写明"留空 = 不修改"）、越界输入前端红字 + 保存置灰（范围来自后端 `limits`）、**测试连接对着哑 TCP 分类失败（`ssh_timeout` + 可执行修法，顺带证明超时参数生效）**、**构建在跑时设置锁定：表单置灰 + 绕过 UI 直接 PUT 吃 409 `build_running`**、**下载源只读（两张卡各显示基址与来源、`OWRT_DOWNLOAD_BASE` 指到没人应答的端口时「测试连接」报 `upstream_unreachable`，绕过 UI 直接 PUT `download_base` 吃 400 且基址不变）**、重启后设置仍在（持久化于 `app.db`） |
| `IWRT_PLAYWRIGHT_DIR=… node frontend/e2e/15-common-packages.mjs` | 设置页两份「常用包」清单 + 第 4 步「常用包」区的浏览器端到端（**不跑真构建**，自带后端与 `data/` 副本，`E2E15_PORT=8079`；两个下载源都指到没人应答的端口，**全程不碰外网** —— 于是"机型专属 / 内核模块索引抓不到"这条路径是确定的，而不是取决于当时能不能出网）：**副本库 v7 → 起服务后升到 v9 且 feed 行数没丢**（顺带真跑一遍 008/009 迁移）、三态起点（库里没存过 → 用 `.env` 那份且已按层排好序）、**非法名字按字段 400 且整份不落库**、机型未定位时常用包区**不渲染**（判不了就不显示，避免一片假红）、`page.route` 桩 `common-state` 跑出"feed 未就绪 → 整块置灰、点它只出提示不加包"、真实库里 kmods/target 抓不到 → **不置灰**、kmod chip 带「未校验」且仍可加、出厂包（ath79 的 `luci`）标「已在出厂」、三类索引都查不到的名字标「索引没有」、统计行把五种状态分开列、**点一个 chip 加一个 / 再点同一个不反选 / 已选列表删掉后 chip 回未选中**、设置页改清单保存 → 构建页用的就是新清单且 chip 顺序就是后端排好的顺序、**清空保存 → 库里是空串 + 徽章「已清空」+ 恢复默认按钮可用**、点「恢复默认」填回 `.env` 那份（不点保存不落库；点保存后库里回到 NULL、生效值回到 `.env`）、两页清单互不串（OpenWrt 那份里的名字不在 ImmortalWrt 的 chip 里）。`E2E_NO_BROWSER=1` 只跑 API 段（不需要 playwright） |
---

## 九、第 7 步「镜像格式」：能做什么、做不到什么

10 个开关会真的改写构建机上那份 ImageBuilder `.config`（机制与两个真机坑见 `内部设计记录 04` §9）。要点：

- **开关写进去 ≠ 一定出产物**。最终由机型定义决定：x86 认引导与虚拟盘开关，armsr 只认虚拟盘开关（它的整盘镜像是无条件产的）。
  根文件系统那一档（squashfs / ext4）**界面按这个机型官方到底出不出它来讲**，判据就是产物对账用的那份官方清单
  （`GET /api/device` 的 `images[].filesystem`，面板上把它原样贴在提示里）：Rockchip / 树莓派 / sunxi / mvebu 这类是 squashfs
  与 ext4 **两条并列**（ext4 就是它们常用的可写根分区），loongarch64 / mxs / starfive / stm32 官方**不出 squashfs**，
  而 ath79 / ramips 里还有一批机型官方只列 `…-initramfs-kernel.bin`（工具不猜哪档能刷，只看产物区）。
  勾了机型不认的格式不报错，也不会出对应文件（日志里每个开关都有一行「本次生效」可查）—— 唯一的例外是下面这条「根文件系统底盘」门。
- **引导两项按机型分，不再是一句「至少选一个」**（源码依据与实测见 `内部设计记录 04` §9.8）：
  - x86：BIOS / UEFI 都门控整盘镜像、ISO 与虚拟盘 → 两个都不选会被打回；
  - **loongarch64：只有 UEFI 有效**，它是该机型唯一的整盘镜像（`*-combined-efi.img(.gz)`）。只勾 BIOS 会在**提交时**被打回（`image_format_group_empty`）——不拦的话 make 退出码 0、构建“成功”，但产物里只剩不能引导的裸 rootfs（25.12.2 真机实测过这个坑）；
  - armsr / 路由器：这两个开关**不改变产物**（armsr 的 `combined-efi` 走 `IMAGES-y` 无条件；路由器上 Kconfig 里就没这两项）→ 界面上置灰 + 标「本机型无效」，也不再要求至少选一个。置灰只是禁交互，**不会改你已存的勾选**（老配方里的值原样保留）；勾了空操作在日志里会发 `image_format_boot_noop_on_target`。
- **关 squashfs 的后果看机型官方清单**（界面按清单讲，不硬拦）：官方只出 squashfs 的机型（ath79、ramips 这类）关掉它，
  实测 make 照样正常跑完（不报错），但产物目录里一个固件都没有，会被产物检查拦成 `artifact_missing`；
  官方两条并列的机型（Rockchip、树莓派、sunxi…）只留 ext4 仍有能刷的固件（实测：NanoPi-R4S 只勾 ext4，
  产出 `…-ext4-sysupgrade.img.gz` 17,112,503 B 可下载，squashfs 那一条标「按你的选择未生成」，构建 `b20261202-224905-cb97bc`）；
  官方压根不出 squashfs 的机型（loongarch64、starfive、mxs…）关不关它都不影响有没有固件。
- 官方清单里有、你关了对应开关的条目 → 产物区写「按你的选择未生成」并点名开关，**不算构建失败**；官方清单没有、按你选的格式多出来的文件（实测 ath79 勾 targz 会多出 `…-rootfs.tar.gz`）→ 可下载并标注「官方清单没有此文件，本次按你选的格式生成」。
- **根文件系统底盘（2026-12-04 新增，`内部设计记录 04` §9.10）**：ISO / qcow2 / vdi / vmdk / vhdx 和整盘引导**不是独立产物** ——
  ImageBuilder 先按 squashfs / ext4 编出 `root.squashfs` / `root.ext4` 底盘，再拼 `combined` / `combined-efi`、再转虚拟盘。
  所以「勾了这些格式（或本机型真门控的引导开关）但 squashfs 与 ext4 一档都没勾」= 必然零产物，会在**提交时**打回
  （`image_format_needs_rootfs`），已排队的老 spec 也会在**下载工具链之前**被拦（同名 `err_code`）。
  不拦的现场：线上构建只勾 UEFI 引导 + VMDK，跑完约 10 分钟报「成功」，产物只剩一个不能刷的 `kernel.bin`（`b20261204-102121-a8717d`）。
  `rootfs.tar.gz`（targz）不算底盘，单独勾它依然合法；要虚拟机镜像就勾 ext4，配合下面的「根分区大小」。
- **产物兜底同步收紧**：构建成功的判据是「**官方清单上**至少有 1 条真落盘」，不再把清单外的 `kernel.bin` 当固件。
  勾的格式对这机型官方清单没有一条能落盘（比如 ath79 只勾 targz）→ 现在报 `artifact_missing` 并点名根因与修法，不再「绿色 + 只有一个 rootfs.tar.gz」。
  同理，官方清单里只有 ImageBuilder 根本不产的条目（ath79 有一批机型只列 `…-initramfs-kernel.bin`）也报 `artifact_missing` ——
  以前的「成功」只是附了官方原件（里面没有你加的包和配置），本工具在这些机型上做不出带你的修改的固件。
- **虚拟盘未压缩名 ≠ 缺产**：官方清单列的是未压缩名（`ext4-combined-efi.qcow2`/`.vmdk`/`.vhdx`），但 x86 与 armsr 的 ext4 底盘虚拟盘实测是 **gzip 后才落盘**（只有 `.qcow2.gz` 等）。产物区把未压缩名那行标成「IB 把它 gzip 后才存，去下载同名 `.gz`」，不会误报成「没产出」，也不会多出一个来路不明的 `.gz`（见 `docs/api.md` §14）。
- ISO/虚拟盘需要构建机装了 `qemu-img`/`mkisofs` 一族工具，缺了会在**下载工具链之前**拦下（`image_format_tool_missing`），不会先跑 4 分钟再挂在组镜像那一步。

**根分区大小（`CONFIG_TARGET_ROOTFS_PARTSIZE`，单位 MiB，默认 300）**

同一页下面还有一个数字框加一个「开覆盖」滑块，控制根文件系统分区的大小（`qcow2`/`vdi`/`vmdk`/`vhdx`/`squashfs`/`ext4`
这六种格式会用到它）。三态，界面和后端一一对应：

- **滑块开着 + 一个 160–8192 的整数** → 这次按这个尺寸出盘（机型自带那一行会被换掉，日志写「机型原值 X → 本次 Y」）。
- **滑块关掉** → 完全沿随机型官方 `.config` 里的尺寸，那一行一个字节都不动（日志写「沿随机型默认」）。官方 ImageBuilder
  这个值实测都是 300（25.12.2 的 x86-64 与 armsr/armv8 都是），但**源码自己 `make menuconfig` 编出来的 IB 是 160**，
  被人手改过的 `ib/` 缓存也可能是别的值 —— 想照抄那份值就关掉滑块。
- **只勾 ISO 和/或 tar.gz 归档** → 滑块与数字框都置灰：这两个格式压根不使用该参数（ISO 只有 `mkisofs -R -b …`，
  归档是 `tar | gzip`），填了也无效，所以不让填。

区间外（例如 100 或 20000）在**提交时**就被打回（`rootfs_partsize_range`），不会起构建。为什么必须有下限：填 0 会在
构建期报 `ptgen: Invalid size in partition 1!`，报错完全不指向「填小了」；填负数更糟 —— 构建会**成功**，
尺寸回绕成天文数字，要到虚拟机里才发现。上限之上不硬拦方向，只按上游区间拦：真机跑过 2048 MiB，产物尺寸完全按填的值长。
另外它是**根分区**，跟内核分区 `CONFIG_TARGET_KERNEL_PARTSIZE`（`Disk full` 那类问题）是两个参数，本页不碰后者。

这个值**谁真的去读**，界面分两句说（源码依据见 `内部设计记录 04` §9.9）：本次勾了 ext4 或虚拟盘 → 一定被读（通用脚本里
`mkfs/ext4 -l $(ROOTFS_PARTSIZE)` 就用它，实测 ath79 缺这个符号又勾 ext4 会直接算术报错，工具会补 300）；
只勾 squashfs 这类 → 看机型所在 target 的 image 规则引不引用它（Rockchip / 树莓派 / sunxi / mvebu / loongarch64 都引用，
ath79 / ramips 不引用）。以前写成“非 x86/armsr 都没有这个符号”，会把 Rockchip、树莓派说反。
