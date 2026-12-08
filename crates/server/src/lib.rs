//! WRT 固件构建工具 —— 后端
//!
//! 模块划分（对应 docs/02-架构与技术选型.md）：
//! - [`config`]  环境变量装配
//! - [`db`]      SQLite（rusqlite bundled）+ 嵌入式迁移
//! - [`meta`]    抓取 ImmortalWrt 官方元数据（版本/targets/profiles/包索引）
//! - [`api`]     salvo handler
//! - [`spec`]    构建配置（配方与构建共用同一结构）
//! - [`error`]   统一错误 → JSON
//! - [`i18n`]    包名中文显示：抓 wrt-packages-i18n 数据源 + 4/5 步回退解析（只用于显示）
//! - [`pkglist`] 常用包清单的归一化（切分 → 校验 → 小写 → 去重 → 分层排序），纯函数
//! - [`runner`]  跑命令/传文件的抽象：本机（`local`）与 SSH 远程（`ssh`）两种实现
//! - [`app`]     进程内共享状态 + JSON 响应辅助
//! - [`web`]     内嵌的前端静态资源 + SPA fallback（P4）

pub mod api;
pub mod app;
pub mod build;
pub mod config;
pub mod db;
pub mod error;
pub mod i18n;
pub mod meta;
pub mod pkglist;
pub mod runner;
pub mod settings;
pub mod spec;
pub mod web;
