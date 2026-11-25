-- 001_init.sql —— P1 一次建齐全部表（P2 的 builds/events/artifacts 也在这里，避免二次迁移）
-- 迁移版本靠 PRAGMA user_version 跟踪（见 db/mod.rs），文件本身必须可重复执行。

-- 1) 版本列表：最多 3 行（snapshots + 最新两个系列的最新补丁版）
CREATE TABLE IF NOT EXISTS meta_versions (
    id              INTEGER PRIMARY KEY,
    channel         TEXT    NOT NULL,           -- snapshots | release
    display         TEXT    NOT NULL,           -- 前端展示文案
    version_number  TEXT    NOT NULL UNIQUE,    -- 'snapshots' | '24.10.7'
    series          TEXT,                       -- '24.10'；snapshots 为 NULL
    base_url        TEXT    NOT NULL,           -- 该版本元数据根地址
    fetched_at      INTEGER NOT NULL
);

-- 2) target / subtarget 级联数据
CREATE TABLE IF NOT EXISTS meta_targets (
    version       TEXT NOT NULL,
    target        TEXT NOT NULL,
    subtarget     TEXT NOT NULL,
    arch_packages TEXT,                          -- 来自 profiles.json；未抓机型时为 NULL
    profile_count INTEGER,
    fetched_at    INTEGER NOT NULL,
    PRIMARY KEY (version, target, subtarget)
);

-- 3) 机型（profile）。default_packages 按机型冗余存一份，查询时不必再 JOIN
CREATE TABLE IF NOT EXISTS meta_devices (
    version              TEXT NOT NULL,
    target               TEXT NOT NULL,
    subtarget            TEXT NOT NULL,
    profile_key          TEXT NOT NULL,
    model                TEXT NOT NULL DEFAULT '',
    vendor               TEXT NOT NULL DEFAULT '',
    supported_devices    TEXT NOT NULL DEFAULT '[]',   -- json array：搜索别名
    images               TEXT NOT NULL DEFAULT '[]',   -- json array：官方 images[]（下载按钮数据源）
    device_packages      TEXT NOT NULL DEFAULT '[]',   -- json array：机型专属包
    default_packages     TEXT NOT NULL DEFAULT '[]',   -- json array：该 subtarget 镜像默认包
    image_prefix         TEXT NOT NULL DEFAULT '',
    arch_packages        TEXT NOT NULL DEFAULT '',
    file_size_limits     TEXT NOT NULL DEFAULT '{}',   -- json object（25.12 起才有）
    source_version_number TEXT NOT NULL DEFAULT '',
    source_version_code   TEXT NOT NULL DEFAULT '',
    search_blob          TEXT NOT NULL DEFAULT '',     -- 小写：key+model+vendor+别名，供 LIKE
    fetched_at           INTEGER NOT NULL,
    PRIMARY KEY (version, target, subtarget, profile_key)
);
CREATE INDEX IF NOT EXISTS idx_devices_scope ON meta_devices (version, target, subtarget);

-- 4) 官方可选包索引（严格绑定 version + arch）
CREATE TABLE IF NOT EXISTS meta_packages (
    version     TEXT NOT NULL,
    arch        TEXT NOT NULL,
    feed        TEXT NOT NULL,
    name        TEXT NOT NULL,
    version_str TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (version, arch, name)
);

-- 5) 抓取台账 / 预取进度：kind 形如 targets、profiles:ath79/generic、pkgindex:mips_24kc、prefetch
CREATE TABLE IF NOT EXISTS meta_status (
    version    TEXT NOT NULL,
    kind       TEXT NOT NULL,
    data       TEXT NOT NULL DEFAULT '{}',      -- json：{fetched_at,count,error?}
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (version, kind)
);

-- 6) 第三方包定义（P2 才下载/解包，这里先存定义，配方可引用）
CREATE TABLE IF NOT EXISTS thirdparty_packages (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    url        TEXT NOT NULL,
    note       TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);

-- 7) 构建配方：spec_json 与 builds.spec_json 同构；默认不含任何密码
CREATE TABLE IF NOT EXISTS recipes (
    id            TEXT PRIMARY KEY,
    name          TEXT NOT NULL UNIQUE,
    note          TEXT NOT NULL DEFAULT '',
    spec_json     TEXT NOT NULL,
    version       TEXT NOT NULL DEFAULT '',
    target        TEXT NOT NULL DEFAULT '',
    subtarget     TEXT NOT NULL DEFAULT '',
    profile_key   TEXT NOT NULL DEFAULT '',
    secret_flags  TEXT NOT NULL DEFAULT '{}',   -- json：{pppoe_password:true,wifi_key:true,root_password:true}
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    last_used_at  INTEGER
);

-- 8) 构建记录
CREATE TABLE IF NOT EXISTS builds (
    id            TEXT PRIMARY KEY,
    created_at    INTEGER NOT NULL,
    started_at    INTEGER,
    finished_at   INTEGER,
    status        TEXT NOT NULL,                -- queued|running|succeeded|failed|cancelled|interrupted
    stage         TEXT NOT NULL DEFAULT '',
    version       TEXT NOT NULL DEFAULT '',
    target        TEXT NOT NULL DEFAULT '',
    subtarget     TEXT NOT NULL DEFAULT '',
    profile_key   TEXT NOT NULL DEFAULT '',
    spec_json     TEXT NOT NULL,
    queue_pos     INTEGER NOT NULL DEFAULT 0,
    err_code      TEXT,
    err_text      TEXT,
    root_pw_hash  TEXT,                          -- 只存 crypt 哈希，绝不存明文
    ib_key        TEXT,                          -- 用了哪个 ImageBuilder 缓存组合
    artifacts_kept INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX IF NOT EXISTS idx_builds_created ON builds (created_at DESC);

-- 9) 构建事件（日志行 + 警告 + 错误），seq 供 SSE 断线补发
CREATE TABLE IF NOT EXISTS build_events (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    build_id TEXT NOT NULL,
    seq      INTEGER NOT NULL,
    ts       INTEGER NOT NULL,
    level    TEXT NOT NULL,                     -- info|warn|error
    stage    TEXT NOT NULL DEFAULT '',
    line     TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_events_build_seq ON build_events (build_id, seq);

-- 10) 产物清单（初始按官方 images[] 建，构建后按实际存在点亮）
CREATE TABLE IF NOT EXISTS artifacts (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    build_id   TEXT NOT NULL,
    name       TEXT NOT NULL,
    kind       TEXT NOT NULL DEFAULT '',        -- sysupgrade|factory|kernel|other
    filesystem TEXT NOT NULL DEFAULT '',
    size       INTEGER,
    sha256     TEXT NOT NULL DEFAULT '',
    path       TEXT NOT NULL DEFAULT '',
    present    INTEGER NOT NULL DEFAULT 0,
    UNIQUE (build_id, name)
);
