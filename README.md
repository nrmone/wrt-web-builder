# ImmortalWrt 固件构建工具

一个自托管的网页工具：选 ImmortalWrt 版本 → 定位机型 → 看出厂包 / 加官方包 / 加第三方预编译包 →
填 PPPoE、LAN IP、root 口令、WiFi、主机名、IPv6 → 选**镜像格式**（引导 / ISO / 虚拟盘 / 文件系统，见「九」）→
一键构建固件 → 看进度与日志 → 按官方镜像清单下载产物。
**默认一个容器搞定**：前端、后端、SQLite、构建引擎都在同一个镜像里，`make image` 就在**这个容器里**跑
（`IWRT_BUILDER_MODE=local`，默认）。想让构建挪到另一台机器，设 `IWRT_BUILDER_MODE=ssh`，
对端可以是另一台构建机的容器 —— 两条路都留着，见「二、构建环境」。

需求与决策的完整版在 [`docs/`](docs/)（`01` 需求、`02` 架构、`03` 数据源实测、`04` 注入方案、`05` 决策记录），
接口契约在 [`docs/api.md`](docs/api.md)，施工与验收记录在 [`PLAN.md`](PLAN.md)。

---

## 一、部署（Docker，推荐）

```bash
mkdir -p /mnt/user/appdata/iwrt-web-builder && chmod 777 /mnt/user/appdata/iwrt-web-builder
docker compose up -d --build     # 默认 IWRT_BUILDER_MODE=local，一个变量都不用填也能构建
```

`cp .env.example .env` 是可选的：本机模式下没有必填项（只有 `IWRT_BUILDER_MODE=ssh` 才需要填口令）。

打开 <http://localhost:8080> 直接发起构建就行：每次构建的**第一个阶段就是构建环境体检**，
它会查「能不能起命令、能不能出网、CA、架构、磁盘、`zstd`、`make`/`wget` 等工具、目录可写性、
工具链缓存与残留、官方包索引是否同期」，不合格直接在日志里报出来（不会先下载一半再失败）。
想不下发构建就单独看一遍：

```bash
curl -s localhost:8080/api/env-check | jq .   # 永远返回 200，没通过是 ok=false
```

本机模式下缺工具**不会**在运行中的容器里现装（现装的东西重建容器就没了），
而是报 `zstd_missing_in_image` 这类错误并让你重建镜像。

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

数据目录不存在时，`docker compose up` 会让 docker 以 **root** 建它（755），而容器是以
`user: "99:100"`（Unraid 的 `nobody:users`）跑的，结果就是启动即退出、反复重启：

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

### 运行身份与数据目录属主必须成对改（0.2.0 起默认 `user: "99:100"`）

compose 里默认打开 `user: "99:100"`，因为 Unraid 上 appdata 这类共享目录本来就是
`99:100`（`nobody:users`）+ `2775`（组可写、setgid）：以 99:100 跑就不必为了写进去把目录开成 777，
新建的文件属主也跟共享一致。镜像自带的默认是 `1000:100`（Dockerfile 里 `USER iwrt`），
注释掉那一行就回到它。

**关键是两边要对上**，只改一边的现象是构建在体检阶段就红：

```text
[env_check_failed] 工作目录可写：/data/builder 建不出文件：
touch: cannot touch '/data/builder/.iwrt-probe': Permission denied
```

（`/data/builder` 是上一个身份建的，新身份进不去。）对应做法二选一：

```bash
chown -R 99:100  /mnt/user/appdata/iwrt-web-builder   # 保留 user: "99:100"
chown -R 1000:100 /mnt/user/appdata/iwrt-web-builder  # 注释掉 user: 那一行
```

非 Unraid 的机器先看清楚再选：`stat -c %U:%G:%a <数据目录>`。

### 镜像里有什么、没有什么

| | |
|---|---|
| 最终镜像 | `debian:bookworm-slim` + 一个 22 MB 的 `iwrt-builder` + **跑 ImageBuilder 所需的那套命令**（`make`/`wget`/`zstd`/`gawk`/`python3`/`qemu-img`/`mkisofs` 等，清单与来源见「二」） |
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

**0.1.0 → 0.2.0 这三处变化值得知道**：

1. 默认构建位置从"另一台 SSH 构建机"变成"本容器"。要维持旧行为，在 `.env` 里写
   `IWRT_BUILDER_MODE=ssh` 并填 `IWRT_SSH_PASSWORD`，其余照旧，远端构建机不用动。
2. `IWRT_SSH_WORKDIR` 改名 `IWRT_WORKDIR`（本机/远程共用）。**旧名仍然认**，只是启动时打一条 warn；
   不认旧名的话，升级后构建会默默换到一个空目录，第一反应会是"工具链缓存怎么没了"。
3. compose 不再因为缺 `IWRT_SSH_PASSWORD` 拒绝启动（本机模式不需要它）。缺口令改由程序按模式判断：
   `IWRT_BUILDER_MODE=ssh` 且口令为空时照常启动，但日志里有一条明确的 error。
4. 数据目录会明显变大：工具链缓存与每次构建的工作区都在里面（见「五」）。
5. compose 里默认打开了 `user: "99:100"`。原来以 1000:100 跑过的话，数据目录要 `chown -R 99:100`，
   否则构建会在体检阶段报 `workdir_not_writable`（见「一」末尾）。

## 二、构建环境（默认就是本容器）

### 2.1 `IWRT_BUILDER_MODE=local`（默认）：`make image` 就在这个容器里跑

不额外起构建机、不需要口令、也没有 SSH。要求只有三条：

| 要求 | 为什么，不满足时你会看到什么 |
|---|---|
| **宿主是 x86_64** | 官方只发 x86_64 的 ImageBuilder（里面的工具链是 x86_64 可执行文件）。ARM 机器 / ARM 版 Unraid 上跑不了本机模式：体检会报 `wrong_arch`，修法就是换 x86_64 机器或改用 `IWRT_BUILDER_MODE=ssh` 指到一台 x86_64 机器。注意这与**目标固件**的架构无关（给路由器编 arm64 固件照样在这台 x86_64 上跑） |
| **容器能出网**（访问 `IWRT_DOWNLOAD_BASE`） | 工具链与包索引都是在构建执行处下载的，本工具不中转。体检那一项叫「本容器能访问官方下载站」，失败时错误里带 curl 退出码：6 DNS、60 证书、28 超时 |
| **磁盘可用 ≥ 10 GB**（数据目录所在分区） | 一个 ImageBuilder 组合解压后约 1.4 GB，`make image` 中途再吃约 1 GB。体检阈值：`<5 GB` 直接 error、`5~10 GB` 警告；真跑满的表现是构建中途 `No space left on device` 并留下半个产物 |

**镜像里烘了哪些构建依赖、为什么是这一份**：清单不是在官方文档里抄的，而是在**和运行层同一个系统**
（Debian 12）里真跑一遍 25.12.2 x86-64 的 ImageBuilder 测出来的。每一条都对应一个真实报错：

| 缺它 | 你会看到的原话（实测） |
|---|---|
| `zstd` | `tar (child): zstd: Cannot exec` —— 挂在解压 100+ MB 工具链那一步，下载全白等 |
| `gawk` | `Checking 'GNU awk'... failed` —— ImageBuilder 的前提检查直接停（slim 自带的是 mawk，不够） |
| `python3-distutils` | `Checking 'python3-distutils'... failed` —— 它的检查就是 `from distutils import util`，bookworm 的 stdlib 不带 `util` |
| `wget` | 组镜像时 ImageBuilder 自己调 wget 拉包，缺了挂在最后几步 |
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
> 不需要整套 gcc；在补之前可以用 `IWRT_BUILDER_MODE=ssh` 走现成的构建机。见 `内部决策记录 05`「单镜像自带构建能力」第 3 条。

### 2.2 `IWRT_BUILDER_MODE=ssh`：想把构建挪到另一台机器时用

```bash
# .env
IWRT_BUILDER_MODE=ssh
IWRT_SSH_HOST=builder.example
IWRT_SSH_PORT=2223
IWRT_SSH_USER=builder
IWRT_SSH_PASSWORD=...        # 这一项在 ssh 模式下才必填
IWRT_WORKDIR=/opt/wrtbuilder # 留空的话 ssh 模式默认就是它
```

对端可以是另一台构建机的容器（Ubuntu 22.04、SSH 2223、账号 `builder`
UID 99/GID 100、`NOPASSWD:ALL`、`/opt` 持久化）。它故意不写进本仓库 compose 的 `depends_on`：
不在同一台机器上时硬绑只会让这边起不来还看不出是谁的问题。ssh 模式下的要求与旧版一致：
需要出网、`/opt` 磁盘 ≥ 10 GB、x86_64、装 `zstd` 时要免密 `sudo`（体检会自动 `apt-get update && install`，
实测装上 `zstd 1.4.8`；补失败会报错并给出可复制的命令）。

什么时候值得用 ssh：① 宿主机不是 x86_64；② 不想让构建吃 `/data` 那块盘（Unraid 上那是数组盘，
构建会产生几十万个小文件）；③ 想让构建与 Web 服务分开重启互不影响。

### 2.3 `ib/` 缓存怎么回收（两种模式一样）

`ib/` 按「版本+target+subtarget 组合」复用，总量超 `IWRT_IB_MAX_GB`（默认 20 GB ≈ 8 个组合）
按最近最少使用删**整个组合目录**（目录名就是组合，能一眼看出删了哪个）。

## 三、换内网镜像源

只需要改一项：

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
   FROM iwrt-web-builder:0.2.0
   USER root
   COPY my-company-ca.crt /usr/local/share/ca-certificates/
   RUN update-ca-certificates
   USER iwrt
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
./target/release/iwrt-builder        # 默认监听 0.0.0.0:8080，数据 ./data，构建就在本机跑
# 想让构建走另一台机器才需要：IWRT_BUILDER_MODE=ssh IWRT_SSH_PASSWORD='***' ./target/release/iwrt-builder
```

直接跑二进制时 `IWRT_WORKDIR` 默认是 `./data/builder`（跟着 `IWRT_DATA_DIR` 走），
本机模式要求**这台机器**是 x86_64 并且装了上面那张表里的命令 —— 桌面 Ubuntu/Debian 通常已经有大半，
缺什么体检会逐条列出来（本机模式不会替你 `apt-get`）。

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
| `IWRT_WORKDIR/ib/`（默认 `data/builder/ib`，容器里是 `/data/builder/ib`） | ImageBuilder 工具链缓存：每个「版本+target+subtarget」组合解压后约 **1.4 GB**。可删，下次重新下载；总量超 `IWRT_IB_MAX_GB` 会按最久未用删整组合 |
| `IWRT_WORKDIR/builds/<id>/` | 构建中间目录（含 ImageBuilder 的 `build_dir`，再吃约 1 GB），**每次构建结束（成败都算）会自动删**；服务被杀时留下的残留会在下一次构建结束时清掉 |

> **⚠ 本机模式下这个卷会长得很快**：默认落点 `/data` 是 bind mount 出去的宿主机目录，
> 一次 x86/64 构建从下载到打包会产生几十万个小文件、峰值几个 GB。
> 体检的磁盘项与 `IWRT_IB_MAX_GB` 就是为这个加的；如果那块盘小或慢，
> 要么把 `IWRT_WORKDIR` 指到别的盘（`IWRT_WORKDIR=/mnt/fast/builder`），要么退回 `IWRT_BUILDER_MODE=ssh`。

备份只需要 `data/`（想省事就整目录备；`builder/` 那部分删了只是下次重下工具链，不必备）。
口令从来不入库（配方里也不存），所以备份里没有敏感口令。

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
| 体检 `zstd_missing_in_image` / `tools` 一项报缺命令（本机模式） | 运行镜像少了构建依赖（不该在运行时 apt 装） | 按 `fix` 里那条 `apt-get install -y …` 改 Dockerfile 并重建镜像；重建后镜像自检会替你把关 |
| 体检 `wrong_arch` | 这台机器不是 x86_64，而官方只有 x86_64 的 ImageBuilder | 换 x86_64 机器，或 `IWRT_BUILDER_MODE=ssh` 指到一台 x86_64 构建机 |
| 构建中途整个容器消失、页面 502，重启后这条构建是 `interrupted` | `-j$(nproc)` 读的是**宿主机**核数，容器被打进 OOM | `.env` 里 `IWRT_BUILD_JOBS=2`（或 4）再 `docker compose up -d`；要给硬上限就放开 compose 里注释掉的 `mem_limit`/`cpus` |
| `make image` 里出现 `WARNING: updating …packages.adb: unexpected end of file`，紧接着一大片 `(no such package)`（连机型出厂包 `uci`/`busybox`/`procd` 都在里面） | 先分清两种：**①** 上面还有 `wget: WGETRC points to … Permission denied` + `ERROR: wget: exited with error 1` → 是我们自己的 wgetrc 权限问题（0.2.0 已修：这个文件必须 0644，因为 IB 里 apk 的取包助手跑在 fakeroot 里，那个状态的 wget 读不动 0600）；**②** 没有 wget 那两句 → 才是链路/上游 | ①：看日志里 `wgetrc 就位：-rw-r--r--… | euid=…` 那行的权限位。②：日志里 `repo_probe` 那几行是分流依据 —— **200 + 正常大小** → 地址没问题（代理/透明网关/MTU/IPv6 方向）；**000 / 超时 / 大小不对** → 链路或上游，`docker exec <容器> curl -v <那个 .adb 地址>` 往下查。构建本身已会自动重试（10 s、必要时再 30 s） |
| 体检 `ssh_connect_failed`（仅 ssh 模式） | 端口/防火墙/构建机没起 | 宿主机 `nc -vz builder.example 2223` |
| 体检 `ssh_auth_failed`（仅 ssh 模式） | 口令不对；**构建机容器重建后口令会回到它 compose 的 `.env` 值** | 重填 `IWRT_SSH_PASSWORD` |
| 启动日志有 warn「IWRT_SSH_WORKDIR 已改名 IWRT_WORKDIR」 | 0.2.0 改了名，旧名仍然认 | 在 `.env` 里改成 `IWRT_WORKDIR`，不改也能跑 |
| 工具链阶段失败：`mkdir: cannot create directory '/opt/wrtbuilder/ib': Permission denied` | 旧 `.env` 里留着**远程构建机的路径**（`IWRT_IB_CACHE_DIR` / `IWRT_SSH_WORKDIR`），而本机模式的容器只把数据目录挂成 `/data` | 把 `.env` 里这几行注释掉或改到 `/data` 下面（默认 `<数据目录>/builder`、`<数据目录>/builder/ib`），再 `docker compose up -d`。体检现在会单独报 `ib_cache_not_writable`，不用等构建跑到工具链 |
| 工具链阶段失败 | 构建执行处不能出网 / 证书 | 看错误里的 curl 退出码：6 DNS、60 证书、超时 网络 |
| 工具链下载跑到一半报 `toolchain_failed`（curl 56 / 28） | 链路慢或被中断（实测过 47.9 MB 以 17 KB/s 爬、最后断在 17%） | 直接重跑：会从 `.part` 断点接着下，不会从 0 开始（一次构建内也会自动续传重试 3 轮） |
| `packages_unresolvable` | 装包时 apk/opkg 解不出依赖。多数是官方 `snapshots` 两侧包索引不同期，**不是包名写错、也不是网络问题** | 见下面「构建失败怎么读」；重跑不会变好，等官方重建索引或改用一个正式版本 |
| `packages_conflict` | 包**互斥**：日志里是 `ERROR: unable to select packages:` + `conflicts:` 行。典型是第三方归档里同时放了两个都提供同一虚拟包的实现（实测 nikki 归档里的 `mihomo-alpha` 与 `mihomo-meta`） | 在那条第三方包的「包名」里只留一个（多个用空格或逗号分隔）；没选中的包仍会留在本地仓库里，当依赖用时才会被挑走。重跑不会变好 |
| 提交时 400：`bad_url_shape` / `unsupported_suffix` | 第三方包地址不是“一个文件”（填了目录页、GitHub 发布页，或后缀不支持） | 要文件直链：GitHub 在 Releases 的 Assets 里右键复制链接（带 `/releases/download/`） |
| 提交时 400：`invalid_package_name` | 第三方包的「包名」里填了不是包名的东西（写了文件名 `nikki-2026.10.10-r1.apk`、中文、全角标点以外的怪字符） | 填包名而不是文件名（`nikki`）；多个用空格或逗号分隔。拦在提交时是为了不让你自跑一趟（下载几十 MB + 跑 make 才知道拼错） |
| `make image` 失败，日志一行 `bash: line 1: *1024*1024: syntax error`，挂在 `root.ext4` | 勾了 ext4，但这个机型（典型是路由器机型）的 `.config` 没有分区大小符号 | 工具已在块内自动补 256 MB（日志有说明），正常不该再见到这条；真见到说明补值没生效，看日志里「ext4 需要分区大小」那行在不在，再把 `<IB>/.config` 里的 `CONFIG_TARGET_ROOTFS_PARTSIZE=` 行贴进 issue（机制见 `内部设计记录 04` §9.3） |
| `image_format_tool_missing` | 第 6 步勾了 qcow2/vdi/vmdk/vhdx 或 ISO，但构建机缺 `qemu-img` / `mkisofs` 一族工具（系统 PATH 和 IB 包内 host/bin 都探过了） | 按报错里的修法装（`apt-get install qemu-utils genisoimage`）；或在第 6 步把对应格式关掉。这是**装包之前**的预检，不修就只能换选择 |
| 第三方包阶段 `repo_package_not_found` | 「包名」里填的名字在这个归档里找不到 | `err_text` 会把**扫到的全部包名**列出来，照着拄（名字来自包自己的元数据或文件名，与文件名前缀未必一样） |
| **刷完 LAN ping 不通、LuCI 打不开**（25.12.x 固件，本次修复前的构建） | 25.12 出厂 lan 是 `list ipaddr 'ip/24'`（没 `option netmask`），旧脚本一行 `uci set network.lan.ipaddr=…` 把 list 打平成单值 option，/24 跟着没，netifd 就按 **/32** 配 → br-lan 没有子网路由 | 先自查：`ip -4 addr show br-lan` 看是不是 `/32`（或是 `uci show network.lan` 里既没 `netmask` 也没 `/前缀`）。能串口/SSH 就手救：`uci set network.lan.netmask='255.255.255.0' && uci commit network && /etc/init.d/network restart`（LuCI 里子网掩码为空是同一原因）。根治：用现在的版本重新构建再刷 |
| 填了 LAN IP，刷完设备上还是上级 DHCP 给的地址（本次修复前的构建） | 机型 lan 出厂是 `dhcp`，旧脚本只写地址没置 `proto='static'`，地址根本没生效 | 现在填了 LAN IP 会一并置 `static`（代价：这类机型刷完 LAN 口变成你填的静态网段，接 LAN 的设备要跟着改网段）；旧固件上手救：`uci set network.lan.proto='static' && uci commit network && /etc/init.d/network restart` |
| 产物下载按钮置灰「产物已清理」 | 保留策略删了文件（记录与 sha256 还在） | 重新构建 |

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
本机模式就在容器里 `docker exec -it iwrt-web-builder sh`）：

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
- 构建机口令只从 `IWRT_SSH_PASSWORD` 进进程，且**只在 `IWRT_BUILDER_MODE=ssh` 时才需要**；
  数据库、日志、SSE 里都会打码（实测三类口令在 `app.db`、事件表、日志与 SSE 落盘里命中 0）。
- **本机模式的 root 口令**：在构建执行处 `openssl passwd -6 -stdin` 算成 crypt 哈希再进固件，
  明文只短暂存在于构建目录下一个 `0600` 的临时文件里（`write_text` 直接落目标路径，
  **不经 `/tmp`**，也不进命令行），构建结束连目录一起删。
  实测：`kill -9` 打断构建后，哨兵串在服务日志、`app.db`、事件表与 `/tmp` 里命中都是 0
  （`MODE=local scripts/smoke-restart.sh` 就是复查这条的）。
- 配方**不存任何口令**（PPPoE 口令 / WiFi 密钥 / root 明文），套用配方后需要重填，页面上会提示。
- 明文口令也不写进本地草稿（浏览器 `localStorage`）。

## 八、测试与验收入口

| 命令 | 覆盖 |
|---|---|
| `cargo test -p iwrt-builder` | 全部单测与本地集成测试；真机测试（`*_ssh`）在没设 `IWRT_SSH_PASSWORD` 时自动跳过 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 静态检查（必须全绿） |
| `scripts/smoke-static.sh [二进制路径]` | 静态托管、缓存策略、SPA fallback、`/api` 未被吞 |
| `scripts/smoke-restart.sh` | 构建中途 `kill -9` 后重启：`running` → `interrupted`、历史/日志/配方仍在、三类秘密零命中（不碰真 `data/`，用的是副本）。默认 `MODE=ssh`（对端换成哑 TCP 服务，不需要联网也不需要构建机）；`MODE=local scripts/smoke-restart.sh` 是真在本机跑一次构建再杀，额外多查两处：**构建工作目录**与 **`/tmp`** 里没有明文口令（需要 x86_64 + 出网 + 依赖齐） |
| `scripts/check-lan-netmask-offline.sh` | 把生成的 uci-defaults 脚本**用固件自带的真 `uci` 落盘跑一遍**：4 种出厂 LAN 形态（25.12 /24、/22、lan=dhcp、24.10 /16）都必须留住掩码 + 2 种 wan 形态的 PPPoE 残留清理 + 1 条反向对照（旧写法必须显示为丢掩码）。需要一个 rootfs tar（默认指 probe 产物，`IWRT_ROOTFS_TAR=…` 可换），不联网、不进 CI。为什么要它：单测能证明“uci 收到什么参数”，证不了“落盘后文件变成什么” —— 真机那次 ping 不通就在这一层 |
| `NODE_PATH=$(npm root -g) node frontend/e2e/11-e2e.mjs` | 浏览器端到端：选机型 → 加包 → 存/套配方 → 构建 → 下载。playwright 不必全局装：`IWRT_PLAYWRIGHT_DIR` 指向任何装有 playwright 的 `node_modules` 即可；默认驱动 `./target/debug/iwrt-builder`，换 `IWRT_SERVER_CMD` 可指任何二进制（例如 release 那份）；`E2E_BASE=http://127.0.0.1:8080` 就是走"二进制内嵌的前端"，不设则走 vite dev |
| `IWRT_PLAYWRIGHT_DIR=… node frontend/e2e/12-image-formats.mjs` | 第 6 步「镜像格式」的浏览器端到端（**不跑真构建**）：面板位置、两组各至少一个的前后端双向硬拦、默认值、路由器机型提示、提交前摘要、草稿 reload 往返、**老配方没有该字段自动按默认补**、x86 二级门提示 |

---

## 九、第 6 步「镜像格式」：能做什么、做不到什么

10 个开关会真的改写构建机上那份 ImageBuilder `.config`（机制与两个真机坑见 `内部设计记录 04` §9）。要点：

- **开关写进去 ≠ 一定出产物**。最终由机型定义决定：x86/armsr 认引导与虚拟盘开关，路由器机型（ath79 这类）基本只认 squashfs。勾了机型不认的格式不报错，也不会出对应文件（日志里每个开关都有一行「本次生效」可查）。
- **别在路由器机型上关 squashfs**：机型拼 sysupgrade 就用它。实测关掉后 make 照样正常跑完（不报错），但产物目录里一个固件都没有，构建会被产物检查拦成 `artifact_missing`。前端会提示，但不硬拦（arm/新平台确有非 squashfs 的机型）。
- 官方清单里有、你关了对应开关的条目 → 产物区写「按你的选择未生成」并点名开关，**不算构建失败**；官方清单没有、按你选的格式多出来的文件（实测 ath79 勾 targz 会多出 `…-rootfs.tar.gz`）→ 可下载并标注「官方清单没有此文件，本次按你选的格式生成」。
- **虚拟盘未压缩名 ≠ 缺产**：官方清单列的是未压缩名（`ext4-combined-efi.qcow2`/`.vmdk`/`.vhdx`），但 x86 与 armsr 的 ext4 底盘虚拟盘实测是 **gzip 后才落盘**（只有 `.qcow2.gz` 等）。产物区把未压缩名那行标成「IB 把它 gzip 后才存，去下载同名 `.gz`」，不会误报成「没产出」，也不会多出一个来路不明的 `.gz`（见 `docs/api.md` §14）。
- ISO/虚拟盘需要构建机装了 `qemu-img`/`mkisofs` 一族工具，缺了会在**下载工具链之前**拦下（`image_format_tool_missing`），不会先跑 4 分钟再挂在组镜像那一步。
