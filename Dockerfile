# ImmortalWrt 固件构建工具 —— 多阶段构建（P4）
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
RUN grep -a -q '<div id="root"' target/release/iwrt-builder \
 || (echo "构建产物里找不到前端 index.html 的痕迹：内嵌没生效，检查 #[folder] 与 COPY 的路径" && false)

# ───────────────────────── 3. 运行层 ─────────────────────────
FROM debian:bookworm-slim AS runtime

# 为什么必须有 ca-certificates：reqwest 0.13 默认走 rustls + rustls-platform-verifier
# （在依赖树里，实测），信任根取自**系统** CA store。不装的话第一次抓官方站就会失败，
# 现象是接口回 upstream_unreachable / TLS 报 UnknownIssuer —— 而不是一个明确的"证书"提示。
# 换内网镜像源用自签证书时，也是往 /usr/local/share/ca-certificates 放 .crt 再 update-ca-certificates。
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/*

# UID/GID 默认 1000:100：100 在 Debian 和 Unraid 里都叫 users（见 另一台构建机的 Dockerfile），
# 这样 bind mount 出来的数据目录落在同一台机器上时不容易出现"容器写不进去"。
# 如果你的 data 目录属主不是这个，用 compose 里的 user: 覆盖，别改镜像。
#
# 不要另造一个叫 iwrt 的**组**：GID 100 已被基础镜像里的 users 占着，groupadd 会直接失败，
# 旧写法用 `2>/dev/null || true` 把那句失败吞了，于是镜像里根本没有名叫 iwrt 的组，
# 下一句 `chown -R iwrt:iwrt` 按组名解析就报 `chown: invalid group: 'iwrt:iwrt'`，
# 整个构建挂在运行层（Unraid 宿主机上实测，exit code 1）。
# 所以：组用现成的 GID 100，设权限只用数字 ID（不依赖组叫什么名字），
# 末尾把 id 与目录属主打进构建日志 —— 以后再改这段，出错时能直接看到 uid/gid，
# 而不是又只剩一条没头没尾的 exit code 1。
RUN groupadd -g 100 users 2>/dev/null || true \
 && useradd -u 1000 -g 100 -M -d /data -s /usr/sbin/nologin iwrt \
 && install -d -o 1000 -g 100 /data \
 && id iwrt && ls -ld /data

COPY --from=backend /app/target/release/iwrt-builder /usr/local/bin/iwrt-builder

# 运行期默认值：数据落在 /data（compose 把它 bind 出来），监听 0.0.0.0:8080 供宿主机访问。
# 口令一律不给默认值 —— IWRT_SSH_PASSWORD 只从 env/.env 注入，写进镜像就等于进了 registry 与 git 历史。
ENV IWRT_LISTEN=0.0.0.0:8080 \
    IWRT_DATA_DIR=/data

USER iwrt
WORKDIR /data

EXPOSE 8080

# 没写 HEALTHCHECK：这个镜像里有意不带 curl/wget，为一条健康检查塞进下载工具不值当。
# 要健康检查就用 compose 侧的办法，或在宿主机上 curl http://127.0.0.1:8080/api/health。
ENTRYPOINT ["/usr/local/bin/iwrt-builder"]
