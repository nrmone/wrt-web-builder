-- 009_scope_packages.sql —— 包索引加「按机型」两类：targets/<t>/<sub>/packages 与 kmods（迁移 009）
--
-- 要解决的问题（2026-12-04 实测；原先记在 docs/常用包清单-…md §八，该文档已删）：官方有两类仓库是**按 subtarget** 的，
-- 现有 `meta_packages` 只有按 arch 的 feed 索引，于是 `kmod-*` 与 `autocore` 这类名字
-- 在库里一行都没有 —— 默认清单里 15 个（ImmortalWrt）/ 12 个（OpenWrt）名字会被
-- 误报成「这个包在当前版本 + 当前机型不存在」，选包下拉也永远搜不到 kmod。
--
-- 为什么是「加列 + 改主键」而不是另建一张表：判"包存不存在"、搜包这两处查询都要
-- **同时**看这三类来源。分两张表的话每个查询都要 UNION 两段、去重、再定优先级，
-- 漏一处就是"kmods 里明明有却报不存在"（这正是本次要修的那个 bug）。
--
-- 新主键 (source, version, arch, target, subtarget, scope, name) 为什么带 subtarget：
-- ramips 的 mt7620 与 mt7621 **同为 mipsel_24kc**，kmods / 机型专属包却完全不同。
-- 不带 subtarget 的话后抓的那个会覆盖前一个，现象是"在页面上先选 mt7620 再选 mt7621，
-- mt7620 的 kmod 全报不存在"，而且重抓一次就好了 —— 最难查的那种。
--
-- 旧行一律标成 scope='feed'、target=''、subtarget=''（只有 feed 索引是机型无关的）。

CREATE TABLE meta_packages_new (
    source      TEXT NOT NULL DEFAULT 'immortalwrt',
    version     TEXT NOT NULL,
    arch        TEXT NOT NULL DEFAULT '',   -- feed 与 kmods 都有；target 侧也填 profiles.json 的 arch_packages
    target      TEXT NOT NULL DEFAULT '',   -- '' 仅用于 scope='feed'
    subtarget   TEXT NOT NULL DEFAULT '',   -- '' 仅用于 scope='feed'
    scope       TEXT NOT NULL DEFAULT 'feed', -- feed | target | kmods
    feed        TEXT NOT NULL DEFAULT '',   -- feed 索引才填；target/kmods 没有 feed 概念
    name        TEXT NOT NULL,
    version_str TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (source, version, arch, target, subtarget, scope, name)
);
INSERT INTO meta_packages_new (source, version, arch, target, subtarget, scope, feed, name, version_str)
SELECT COALESCE(source, 'immortalwrt'), version, arch, '', '', 'feed', feed, name, version_str
FROM meta_packages;
DROP TABLE meta_packages;
ALTER TABLE meta_packages_new RENAME TO meta_packages;

-- 查询形状只有两种，缺一个就会退化成全表扫（单版本 1 万多行，扫起来不算慢，
-- 但「存不存在」是每次提交构建都要跑的，别让它变成随构建次数变慢的东西）：
--   按 arch 取 feed 索引（选包下拉、提交时的名字校验）
--   按 (target, subtarget, scope) 取机型级索引（常用包状态、联合校验）
CREATE INDEX IF NOT EXISTS idx_packages_arch ON meta_packages (source, version, arch);
CREATE INDEX IF NOT EXISTS idx_packages_scope ON meta_packages (source, version, target, subtarget, scope);
