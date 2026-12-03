-- 006：把原先只从环境变量读的运行参数搬进库（plans/feat-settings-page）
--
-- 单行表而不是 KV 表：类型直接是 INTEGER（不会出现「值存成字符串、解析失败静默回默认」），
-- 也不会出现「键名拼错 → 该项静默无效」；加新项走 ALTER TABLE，项目本来就有逐级迁移。
--
-- NULL = 用代码默认值（不是「清空」）。ssh_password 例外：NULL 与空串都按「没有口令」处理。
-- 注意口令是**明文**存这里的 —— 备份 app.db = 备份构建机口令，README §五/§七 已写明。
--
-- id 固定为 1（CHECK 挡住第二条），读整行、写整行，没有并发合并问题。
CREATE TABLE IF NOT EXISTS settings (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  builder_mode TEXT NOT NULL DEFAULT 'local',
  ssh_host TEXT,
  ssh_port INTEGER,
  ssh_user TEXT,
  ssh_password TEXT,
  ssh_connect_timeout_secs INTEGER,
  ib_max_gb INTEGER,
  repo_cache_max_gb INTEGER,
  keep_build_artifacts INTEGER,
  build_jobs INTEGER,
  auto_refresh INTEGER,
  refresh_interval_hours INTEGER,
  snapshots_ttl_hours INTEGER,
  updated_at INTEGER NOT NULL
);
