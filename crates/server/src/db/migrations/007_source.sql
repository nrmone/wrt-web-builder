-- 007_source.sql —— 双源并存（ImmortalWrt + OpenWrt）
--
-- 要解决的问题：ImmortalWrt 与 OpenWrt 都有 24.10.7、25.12.2 这种**同号版本**
-- （实测两边下载站都在），五张 meta 表的键里没有源，就会互相覆盖 ——
-- 现象是 OpenWrt 页面上看到 ImmortalWrt 的机型与包，构建也照错的源抓。
-- 所以每张表都加一列 source，并把主键/唯一约束改成带源。
--
-- 为什么是"建新表 + 拷数据 + rename"而不是 ALTER：SQLite 没有 ALTER PRIMARY KEY /
-- ALTER UNIQUE，只能重建。写错的表现是升级后主键冲突或老数据丢，
-- 所以配套的迁移测试要在**真 data/app.db 的副本**上跑（见 db/mod.rs 的 tests 与 README 验收段）。
--
-- 老数据一律标成 'immortalwrt'：升级前系统里只有这一个源抓来的数据，
-- 这样升级后 ImmortalWrt 页照旧能看，OpenWrt 页是空的（UI 上要跟用户说清这件事）。
-- 与前端草稿的处理口径一致：旧 localStorage 草稿也只当归 ImmortalWrt 的。

-- 1) 版本列表：原来 version_number 全局 UNIQUE → 改成 (source, version_number)
CREATE TABLE meta_versions_new (
    id              INTEGER PRIMARY KEY,
    source          TEXT    NOT NULL DEFAULT 'immortalwrt',
    channel         TEXT    NOT NULL,
    display         TEXT    NOT NULL,
    version_number  TEXT    NOT NULL,
    series          TEXT,
    base_url        TEXT    NOT NULL,           -- 该版本元数据根地址（回显时能看出这份数据来自哪个站）
    fetched_at      INTEGER NOT NULL,
    UNIQUE (source, version_number)
);
INSERT INTO meta_versions_new (source,channel,display,version_number,series,base_url,fetched_at)
SELECT 'immortalwrt',channel,display,version_number,series,base_url,fetched_at FROM meta_versions;
DROP TABLE meta_versions;
ALTER TABLE meta_versions_new RENAME TO meta_versions;

-- 2) target / subtarget 级联
CREATE TABLE meta_targets_new (
    source        TEXT NOT NULL DEFAULT 'immortalwrt',
    version       TEXT NOT NULL,
    target        TEXT NOT NULL,
    subtarget     TEXT NOT NULL,
    arch_packages TEXT,
    profile_count INTEGER,
    fetched_at    INTEGER NOT NULL,
    PRIMARY KEY (source, version, target, subtarget)
);
INSERT INTO meta_targets_new (source,version,target,subtarget,arch_packages,profile_count,fetched_at)
SELECT 'immortalwrt',version,target,subtarget,arch_packages,profile_count,fetched_at FROM meta_targets;
DROP TABLE meta_targets;
ALTER TABLE meta_targets_new RENAME TO meta_targets;

-- 3) 机型（profile）
CREATE TABLE meta_devices_new (
    source                TEXT NOT NULL DEFAULT 'immortalwrt',
    version               TEXT NOT NULL,
    target                TEXT NOT NULL,
    subtarget             TEXT NOT NULL,
    profile_key           TEXT NOT NULL,
    model                 TEXT NOT NULL DEFAULT '',
    vendor                TEXT NOT NULL DEFAULT '',
    supported_devices     TEXT NOT NULL DEFAULT '[]',
    images                TEXT NOT NULL DEFAULT '[]',
    device_packages       TEXT NOT NULL DEFAULT '[]',
    default_packages      TEXT NOT NULL DEFAULT '[]',
    image_prefix          TEXT NOT NULL DEFAULT '',   -- immortalwrt-… / openwrt-…：判断有没有串源最直接的证据
    arch_packages         TEXT NOT NULL DEFAULT '',
    file_size_limits      TEXT NOT NULL DEFAULT '{}',
    source_version_number TEXT NOT NULL DEFAULT '',
    source_version_code   TEXT NOT NULL DEFAULT '',
    search_blob           TEXT NOT NULL DEFAULT '',
    fetched_at            INTEGER NOT NULL,
    PRIMARY KEY (source, version, target, subtarget, profile_key)
);
INSERT INTO meta_devices_new (source,version,target,subtarget,profile_key,model,vendor,supported_devices,
    images,device_packages,default_packages,image_prefix,arch_packages,file_size_limits,
    source_version_number,source_version_code,search_blob,fetched_at)
SELECT 'immortalwrt',version,target,subtarget,profile_key,model,vendor,supported_devices,
    images,device_packages,default_packages,image_prefix,arch_packages,file_size_limits,
    source_version_number,source_version_code,search_blob,fetched_at
FROM meta_devices;
DROP TABLE meta_devices;
ALTER TABLE meta_devices_new RENAME TO meta_devices;
CREATE INDEX IF NOT EXISTS idx_devices_scope ON meta_devices (source, version, target, subtarget);

-- 4) 官方可选包索引（严格绑定 源 + version + arch）
CREATE TABLE meta_packages_new (
    source      TEXT NOT NULL DEFAULT 'immortalwrt',
    version     TEXT NOT NULL,
    arch        TEXT NOT NULL,
    feed        TEXT NOT NULL,
    name        TEXT NOT NULL,
    version_str TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (source, version, arch, name)
);
INSERT INTO meta_packages_new (source,version,arch,feed,name,version_str)
SELECT 'immortalwrt',version,arch,feed,name,version_str FROM meta_packages;
DROP TABLE meta_packages;
ALTER TABLE meta_packages_new RENAME TO meta_packages;

-- 5) 抓取台账 / 预取进度
CREATE TABLE meta_status_new (
    source     TEXT NOT NULL DEFAULT 'immortalwrt',
    version    TEXT NOT NULL,
    kind       TEXT NOT NULL,
    data       TEXT NOT NULL DEFAULT '{}',
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (source, version, kind)
);
INSERT INTO meta_status_new (source,version,kind,data,updated_at)
SELECT 'immortalwrt',version,kind,data,updated_at FROM meta_status;
DROP TABLE meta_status;
ALTER TABLE meta_status_new RENAME TO meta_status;

-- 6) 配方按源隔离：两页各看自己的配方，同名可以共存（都叫"ath79 常用"不该撞车）
CREATE TABLE recipes_new (
    id            TEXT PRIMARY KEY,
    source        TEXT NOT NULL DEFAULT 'immortalwrt',
    name          TEXT NOT NULL,
    note          TEXT NOT NULL DEFAULT '',
    spec_json     TEXT NOT NULL,
    version       TEXT NOT NULL DEFAULT '',
    target        TEXT NOT NULL DEFAULT '',
    subtarget     TEXT NOT NULL DEFAULT '',
    profile_key   TEXT NOT NULL DEFAULT '',
    secret_flags  TEXT NOT NULL DEFAULT '{}',
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    last_used_at  INTEGER,
    UNIQUE (source, name)
);
INSERT INTO recipes_new (id,source,name,note,spec_json,version,target,subtarget,profile_key,
    secret_flags,created_at,updated_at,last_used_at)
SELECT id,'immortalwrt',name,note,spec_json,version,target,subtarget,profile_key,
    secret_flags,created_at,updated_at,last_used_at
FROM recipes;
DROP TABLE recipes;
ALTER TABLE recipes_new RENAME TO recipes;
CREATE INDEX IF NOT EXISTS idx_recipes_source ON recipes (source, updated_at DESC);

-- 7) 构建记录：历史与产物按页过滤要用它，别只从加了源前缀的 ib_key 猜
ALTER TABLE builds ADD COLUMN source TEXT NOT NULL DEFAULT 'immortalwrt';
CREATE INDEX IF NOT EXISTS idx_builds_source ON builds (source, created_at DESC);
