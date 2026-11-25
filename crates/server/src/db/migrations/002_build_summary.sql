-- 002：构建摘要（P2 task-2.7）
--
-- 为什么单独加一列而不是把内容塞进 err_text：摘要在**成功**的构建里也要有内容
-- （加了哪些包、manifest 里有多少包、有没有走"首次开机安装"），而 err_* 只在失败时有意义。
-- 前端与 CLI 都按 summary 里的结构化字段分支，不要解析日志文本。
ALTER TABLE builds ADD COLUMN summary TEXT NOT NULL DEFAULT '{}';
