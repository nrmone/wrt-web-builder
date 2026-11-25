-- 004：产物要能回答"这个文件是谁做的"（P2 task-2.9）
--
-- 起因是实测：官方 images[] 列了两个文件（sysupgrade + initramfs-kernel），
-- 但 ImageBuilder 只做出一个。24.10.7 ath79/generic 8dev_carambola2 连续四次构建，
-- BIN_DIR 里只有 `...-squashfs-sysupgrade.bin` 和 `.manifest`，没有 `...-initramfs-kernel.bin`
-- —— IB 不重编内核，那个文件是官方 buildbot 的产物（设备定义里也没有 IMAGES 列表）。
--
-- 刷机救砖恰恰需要 initramfs-kernel.bin，让用户自己去官网找同版本同机型容易拿错，
-- 所以这类文件我们把官方原件按官方 sha256 校验后一起放进产物列表。
-- 但必须让他一眼看出"这不是本次配出来的固件"（里面没有他加的包、没有他的配置），
-- 于是 origin 与官方 url 入库：'build' = 本次 ImageBuilder 做的，'official' = 官方原件。
ALTER TABLE artifacts ADD COLUMN origin TEXT NOT NULL DEFAULT 'build';
ALTER TABLE artifacts ADD COLUMN url TEXT NOT NULL DEFAULT '';
