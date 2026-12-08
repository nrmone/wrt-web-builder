-- 010_pkg_i18n.sql —— 包名中文显示（plans/feat-pkg-i18n-cn-display.md §存储）
--
-- 数据来自上游 nrmone/wrt-packages-i18n（CC0-1.0），启动/定时/手动抓取后整表替换。
-- 三张表：
--   pkg_i18n        主表快照（pkg → zh/note/cat），按包名点查
--   pkg_i18n_alias  alias.tsv 快照（别名 → 主表包名）
--   pkg_i18n_meta   单行：本地版本号 + 抓取状态（失败原因也写在这里，界面读它出告警）
--
-- 为什么不另存 TSV 文件：查询要按包名点查，SQLite 已是唯一元数据落点；
-- 多存一份文件就多一个「文件与库不一致」的状态。
--
-- ⚠ 中文名**只用于显示**：不参与包名校验、不进 PACKAGES=、不参与「包存不存在」判定。
--   混进构建参数的后果是 make image 阶段装一个不存在的包，而日志里看不到中文从哪来。

CREATE TABLE pkg_i18n (
  pkg  TEXT NOT NULL PRIMARY KEY,  -- 原文（保留大小写：上游有 luci-app-LingTiGameAcc 这种）
  zh   TEXT NOT NULL,              -- 中文短名（界面内联显示）
  note TEXT NOT NULL DEFAULT '',   -- 一句话说明（界面 hover 用）
  cat  TEXT NOT NULL DEFAULT ''    -- 分类（本期只存不用，以后开分组筛选不用重抓）
);

CREATE TABLE pkg_i18n_alias (
  alias TEXT NOT NULL PRIMARY KEY,
  pkg   TEXT NOT NULL
);

CREATE TABLE pkg_i18n_meta (
  id             INTEGER PRIMARY KEY CHECK (id = 1),  -- 单行表
  version        TEXT NOT NULL DEFAULT '',   -- 上游 tag（如 2026.12.6）；版本不可信时存 'branch'
  sha256         TEXT NOT NULL DEFAULT '',   -- 上次入库的主表内容哈希（branch 兜底按内容比对用）
  schema_version INTEGER NOT NULL DEFAULT 0, -- 上游 SCHEMA_VERSION（本程序只认 1）
  row_count      INTEGER NOT NULL DEFAULT 0, -- 主表行数
  alias_count    INTEGER NOT NULL DEFAULT 0,
  fetched_at     INTEGER NOT NULL DEFAULT 0, -- 最近一次**成功入库**的 Unix 秒
  last_error     TEXT NOT NULL DEFAULT '',   -- 最近一次失败原因（'' = 没有失败）
  updated_at     INTEGER NOT NULL            -- 最近一次写入 meta 的 Unix 秒（成败都写）
);
