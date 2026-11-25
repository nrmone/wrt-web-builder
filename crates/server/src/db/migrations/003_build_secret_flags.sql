-- 003：构建记录也记住"当初填过哪些口令"（P2 task-2.7）
--
-- builds.spec_json 是脱敏后的（口令全空），所以"用户当时到底设没设 root 口令"这件事
-- 光看 spec 已经分不出来 —— 排队中的构建尤其如此（哈希要等构建机上算完才有）。
-- 前端要显示"root 口令：已设置（不保存）"，靠的就是这一列。
ALTER TABLE builds ADD COLUMN secret_flags TEXT NOT NULL DEFAULT '{}';
