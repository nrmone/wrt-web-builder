# WRT 固件构建工具 —— 多阶段构建（P4）
#
# 结论：最终镜像里只有一个 Rust 二进制 + ca 证书，**没有 node、没有 cargo**。
# 分四段：① node 出前端 dist → ② cargo 出后端二进制 → ③ 干净的运行层。
#
# 为什么要这么分：npm 和 cargo 各自要几百 MB 工具链，跑起来却只需要 glibc + 系统信任根。
# 把工具链留在构建阶段，最终镜像里能被攻破/被撑爆的面就只剩一个文件和一个数据目录。
#
# 本机不需要预先 `npm run build`：dist 是在镜像里 build 的。
# 也不要预先 build 出 target/ 再塞进上下文（.dockerignore 已排除）—— 上下文会多出十几 GB。

# ───────────────────────── 1. 前端：node 出 dist ─────────────────────────
#
# 用 glibc 版（bookworm-slim）而不是 alpine：Tailwind v4 的原生模块 oxide 在 musl 上要单独的
# 预编译包，用 alpine 的后果是 `npm run build` 报找不到 `@tailwindcss/oxide-linux-x64-musl`，
# 得额外装 musl 工具链自己编 —— 没必要冒这个险。
FROM node:24-bookworm-slim AS web

WORKDIR /app/frontend

# 先只拷 lock 文件再 npm ci：改前端源码不会作废这一层缓存。
# 不这样做的代价：每次改一行代码都要重装 200 多个包（内网 npm 也要几十秒）。
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci --no-audit --no-fund

COPY frontend/ ./
RUN npm run build          # tsc -b && vite build → /app/frontend/dist

# ───────────────────────── 2. 后端：cargo 出二进制 ───────────────────────
#
# 版本对齐本机实测的 rustc 1.99。要换版本时记得连 Cargo.lock 一起重新解析，
# 别在镜像里"顺手升个依赖"：那条路径没有测试覆盖。
FROM rust:1.99-bookworm AS backend

WORKDIR /app

# rusqlite 开的是 bundled（自己编 SQLite），ring/russh 也要 C 编译器 —— rust 镜像自带 gcc。
# 换成不带 cc 的基础镜像（例如只有 rustc 的精简版）会看到 `error: linker cc not found`
# 或 `rusqlite` 的 build.rs 失败，而不是一个能理解的报错。

COPY Cargo.toml Cargo.lock ./
COPY crates/server/Cargo.toml crates/server/Cargo.toml
COPY crates/server/build.rs crates/server/build.rs
# build.rs 会在编译前确认 frontend/dist/index.html 存在（缺了就编不过并说明先跑 npm run build）。
# 所以这一步必须在这里、在编后端之前把 dist 放到位 —— 路径是相对 crate 目录的 `../../frontend/dist`。
COPY --from=web /app/frontend/dist ./frontend/dist

# 先用空壳源码把依赖编一遍并缓存住：这一步只依赖 Cargo.lock。
# 不这样做的代价：以后改一行 Rust 也要重编 salvo / russh / rusqlite（本项目实测两三分钟起）。
# 占位文件必须满足 Cargo.toml 里的 [[bin]]/[lib] 路径，否则 cargo 直接报"file not found"。
RUN mkdir -p crates/server/src \
 && : > crates/server/src/lib.rs \
 && printf 'fn main() {}\n' > crates/server/src/main.rs \
 && cargo build --locked --release

# 真源码进来再编一次。touch 是必需的：cargo 按 mtime 判断要不要重编，
# 不 touch 的话它可能认为 crate 还是那个空壳，产物里没有真代码。
COPY crates/ ./crates/
RUN find crates -name '*.rs' -exec touch {} + \
 && cargo build --locked --release

# 自检：这一步失败就说明"二进制里没有前端"，宁可构建失败也别交付一个打开是白屏的镜像。
# 判据是从二进制里 grep dist 的挂载点字符串 —— 内嵌失败时 rust-embed 是静默的（见 build.rs）。
RUN grep -a -q '<div id="root"' target/release/wrt-web-builder \
 || (echo "构建产物里找不到前端 index.html 的痕迹：内嵌没生效，检查 #[folder] 与 COPY 的路径" && false)

# ───────────────────────── 3. 运行层 ─────────────────────────
FROM debian:bookworm-slim AS runtime

# DEBIAN_FRONTEND=noninteractive：apt 不问时区/不弹配置页。少了它会卡在交互提示上，
# 现象是 `docker build` 看似卡死在运行层，没有任何报错。
ENV DEBIAN_FRONTEND=noninteractive

# 换内网 apt 镜像用 --build-arg APT_MIRROR=http://mirrors.internal.example.com/debian
ARG APT_MIRROR=deb.debian.org

# ── 为什么运行层要装“构建依赖” ──
# 默认构建位置是「本机」：`make image` 就在**这个容器里**跑（不再需要第二台构建机），
# 所以镜像必须自带跑 ImageBuilder 所需的全套命令。下面这份清单不是抄官方文档，
# 而是在 Debian 12（与运行层同一系统）里真跑一遍 25.12.2 x86-64 ImageBuilder 测出来的：
# 每缺一个就在下面那个表里对应一条真实报错（完整记录见 plans/one-image-with-build.md 步骤 0）。
#
#   zstd              解压工具链时报 `tar (child): zstd: Cannot exec`，挂在 100+ MB 下载之后
#   gawk              ImageBuilder 前提检查 `Checking 'GNU awk'... failed`（slim 自带的是 mawk）
#   python3-distutils `Checking 'python3-distutils'... failed`（检查就是 `from distutils import util`）
#   wget              组镜像时 ImageBuilder 自己调 wget 拉包（我们传的 WGETRC 就是给它用的）
#   qemu-utils        x86/64 的 qcow2/vdi/vhdx：`Install qemu-img to create VDI/VMDK images` + Error 1
#   genisoimage       x86 的 ISO：`mkisofs: command not found` → Error 127
#   mtools            ISO 里的 mcopy
#   unzip / patch / diffutils / file / perl / rsync / cpio
#                       缺了就是中途一个难懂的错（cpio 解内核镜像、file 识固件、perl 跑脚本）
#
# 为什么还要 ca-certificates：reqwest 0.13 默认走 rustls + rustls-platform-verifier，
# 信任根取自**系统** CA store。不装的话第一次抓官方站就会失败，现象是 upstream_unreachable /
# TLS 报 UnknownIssuer，而不是一个明确的"证书"提示。换内网镜像源用自签证书时，
# 也是往 /usr/local/share/ca-certificates 放 .crt 再 update-ca-certificates。
#
# 有意**不**装 build-essential：实测 x86/64 的 ImageBuilder 全程不用宿主机的编译器
# （gcc/cc1 在包自带的 staging_dir/host/bin 里），装它要多 300 MB 以上。
# 代价写在 内部决策记录 05「单镜像自带构建能力」第 3 条：部分路由器机型会在 ImageBuilder 里编 .dts，撞到 dtc 时
# 只需补一个 `device-tree-compiler`（约 200 KB），不需要整套 gcc；在那之前可用 IWRT_BUILDER_MODE=ssh。
# （构建位置在 Web「设置」页切：选「SSH 构建机」就回到外部构建机的老路。）
RUN set -eux; \
    # bookworm 用 deb822 格式的 debian.sources；老镜像只有 sources.list。两个都试，
    # 写死一个的话换基础镜像小版本时会直接 sed: can't read ... 把构建弄挂。
    if [ -f /etc/apt/sources.list.d/debian.sources ]; then \
      sed -i "s|deb.debian.org|${APT_MIRROR}|g" /etc/apt/sources.list.d/debian.sources; \
    else \
      sed -i "s|deb.debian.org|${APT_MIRROR}|g" /etc/apt/sources.list; \
    fi; \
    apt-get update; \
    apt-get install -y --no-install-recommends \
      ca-certificates tzdata \
      curl wget openssl \
      tar zstd bzip2 gzip xz-utils cpio unzip \
      make bash patch diffutils gawk which file perl python3 python3-distutils \
      qemu-utils genisoimage mtools \
      git \
      rsync; \
    apt-get clean; \
    rm -rf /var/lib/apt/lists/*

# 自检：少一个命令就在**打镜像时**失败，而不是让用户等完下载再卡在构建中途。
# 这份清单与运行时体检 build/envcheck.rs 的 TOOLS_PROBE 同根：那边查“运行环境不对”，
# 这边查“镜像里就少了”。不写这一句的后果：依赖漏装只有到第 5、6 阶段才会暴露，
# 而那时用户已经等了 5–10 分钟，报错（`tar: zstd: Cannot exec`）也看不出是镜像的问题。
# git 是实测补的（构建 b20261203-213010-1af733，OpenWrt snapshots / airoha-an7583）：
# ImageBuilder 的 `make image` 在组完镜像后还有一步写 profiles.json，
# 上游 snapshots 的 `scripts/json_overview_image_info.py` 在那里调 `git rev-parse HEAD`。
# 它只容忍“这个目录不是 git 仓库”（returncode 非 0），不容忍“机器上没有 git 这个程序”——
# Python 的 subprocess.run 找不到可执行文件直接抛 FileNotFoundError，脚本崩 → profiles.json
# 这个 make 目标失败 → 整条 make image 退出码 2。现象是镜像其实已经组完，
# 却在最后一步只留一段 Python traceback，用户会以为是机型/选包/网络的问题。
# 装了 git 之后 `git rev-parse HEAD` 在 IB 目录里返回 128，脚本自己吞掉，profiles.json 只少一个
# git_commit 字段 —— 有命令就行，不需要那个目录是仓库。
RUN set -eux; \
    for t in curl wget openssl tar zstd bzip2 gzip xz cpio unzip \
             make bash patch diff gawk awk which file perl python3 \
             qemu-img mkisofs mcopy rsync \
             git \
             sha256sum md5sum find sed grep flock dpkg; do \
      command -v "$t" >/dev/null 2>&1 || { echo "运行镜像缺命令：$t"; exit 1; }; \
    done; \
    awk --version 2>&1 | grep -qi 'GNU Awk'; \
    python3 -c 'from distutils import util; print("distutils ok")'

# UID/GID 默认 1000:100：100 在 Debian 和 Unraid 里都叫 users（见 另一台构建机的 Dockerfile），
# 这样 bind mount 出来的数据目录落在同一台机器上时不容易出现"容器写不进去"。
# 如果你的 data 目录属主不是这个，用 compose 里的 user: 覆盖，别改镜像。
#
# 用户名从 iwrt 改成 wrt（随项目改名）：**只改名字，UID/GID 保持 1000:100**。
# 宿主机上 bind 出来的数据目录是按 UID 认主的，改名字不影响可写；
# 一旦改 UID，宿主机上属主为 1000 的 /data 就不再属于运行用户，
# 现象是体检报 workdir_not_writable / ib_cache_not_writable。
#
# 不要另造一个叫 wrt 的**组**：GID 100 已被基础镜像里的 users 占着，groupadd 会直接失败，
# 旧写法用 `2>/dev/null || true` 把那句失败吞了，于是镜像里根本没有名叫 iwrt 的组，
# 下一句 `chown -R iwrt:iwrt` 按组名解析就报 `chown: invalid group: 'iwrt:iwrt'`，
# 整个构建挂在运行层（Unraid 宿主机上实测，exit code 1）。
# 所以：组用现成的 GID 100，设权限只用数字 ID（不依赖组叫什么名字），
# 末尾把 id 与目录属主打进构建日志 —— 以后再改这段，出错时能直接看到 uid/gid，
# 而不是又只剩一条没头没尾的 exit code 1。
RUN groupadd -g 100 users 2>/dev/null || true \
 && useradd -u 1000 -g 100 -M -d /data -s /usr/sbin/nologin wrt \
 && install -d -o 1000 -g 100 /data \
 && id wrt && ls -ld /data

COPY --from=backend /app/target/release/wrt-web-builder /usr/local/bin/wrt-web-builder

# 运行期默认值：数据落在 /data（compose 把它 bind 出来），监听 0.0.0.0:8080 供宿主机访问。
# 这里只留「启动前才能定」的两项。可调项（含 SSH 连接信息）都存在数据目录的 app.db（设置页），
# 绝不在镜像或 .env 里给口令默认值 —— 写进镜像就等于进了 registry 与 git 历史。
ENV IWRT_LISTEN=0.0.0.0:8080 \
    IWRT_DATA_DIR=/data

# 溯源：Hub 上一个 tag 对应哪条 commit，光看 `docker inspect` 就该能答出来。
# 不加的后果：半年后手上只有 latest，别人报 bug 你说不出这个 latest 是拿哪份源码编的，
# 只能按 build 时间猜；「这个二进制对应哪份源码」在这种工具上不该靠猜。
# GIT_REV 由发布脚本传（docker build --build-arg GIT_REV=$(git rev-parse HEAD)）：
# 部署目录里只有同步过去的源码、没有 .git，宿主机上跑 git rev-parse 会直接报错，
# 所以 commit 号只能从有仓库的那一侧传进来。
# 默认 unknown（不是空串也不是 0.2.0 那种占位 sha）：手工 `docker compose up -d --build`
# 出的镜像会老实标 unknown，而不是编出一个看着像真的、其实对不上的 commit 号。
# 放在这里而不是更早：LABEL 之后的指令都不产生层，改这两个参数不会作废前面那叠 apt 层缓存。
ARG GIT_REV=unknown
ARG IMG_VERSION=0.2.0
LABEL org.opencontainers.image.title="wrt-web-builder" \
      org.opencontainers.image.description="Self-hosted web tool to build OpenWrt / ImmortalWrt firmware with ImageBuilder" \
      org.opencontainers.image.source="https://github.com/nrmone/wrt-web-builder" \
      org.opencontainers.image.licenses="AGPL-3.0-only" \
      org.opencontainers.image.version="${IMG_VERSION}" \
      org.opencontainers.image.revision="${GIT_REV}"

USER wrt
WORKDIR /data

EXPOSE 8080

# 没写 HEALTHCHECK：本机模式虽然装了 curl，但把健康检查绑到一个可能被镜像源坑到的
# 工具上不值当。要健康检查就用 compose 侧的办法，或在宿主机上 curl http://127.0.0.1:8080/api/health。
ENTRYPOINT ["/usr/local/bin/wrt-web-builder"]
