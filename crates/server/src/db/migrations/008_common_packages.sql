-- 008_common_packages.sql —— 两份「常用包」清单（plans/feat-common-packages §后端 2）
--
-- 为什么加在 settings 表而不是新建一张表：这两项跟并发数、保留数一样是「运行期可调项」，
-- PATCH 语义、构建在跑时 409 锁定、启动时 overlay 到 Config 快照这套机制全都已经在了；
-- 另起一张表就得把那套三态与锁定逻辑重写一遍，而重写最容易漏的恰恰是「有构建在跑不能保存」。
--
-- 三态语义（本功能最容易静默错的地方，代码里靠单测钉死，这里留一份对照）：
--   列缺失 / NULL = 从没设过 → 生效清单取 .env 的 IWRT_COMMON_PACKAGES / OWRT_COMMON_PACKAGES
--   ''            = 用户明确清空 → 生效清单就是空，**不会**回落到 .env 那份
--   非空          = 已自定义
-- 为什么不用 NOT NULL DEFAULT ''：那会把「从没设过」与「明确清空」压成同一个状态，
-- 现象是用户在设置页清空后，构建页的「常用包」区仍然显示 .env 里的 58 个包 ——
-- 而且没有任何地方能区分「你清的」和「.env 里就是空的」。
--
-- 不用 NULL 表示「空清单」的原因见上一段：NULL 已经被「从没设过」占了。
ALTER TABLE settings ADD COLUMN iwrt_common_packages TEXT;
ALTER TABLE settings ADD COLUMN openwrt_common_packages TEXT;
