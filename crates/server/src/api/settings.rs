//! 设置接口（plans/feat-settings-page）。
//!
//! | 接口 | 用途 |
//! |---|---|
//! | `GET /api/settings` | 当前全部可调项 + 只读派生路径 + `limits` + `locked` |
//! | `PUT /api/settings` | PATCH 语义保存（没传的字段不动；显式 null/"" 才是清除） |
//! | `POST /api/settings/ssh-test` | 测**表单里未保存的值**（口令缺省时用库里已存的） |
//! | `POST /api/settings/source-test` | 测某个下载源通不通（`{"source":"openwrt"}`，永不 500） |
//!
//! 三条接口约定：
//! - **口令不回传明文**：只回 `ssh_password_set` + 掩码。页面上改口令时留空 = 不修改
//!   （PATCH 语义），显式 `""` = 清空。
//! - **有构建在跑不能保存** → 409 `build_running`（前端同时置灰按钮，双保险）。
//!   不拦的后果：正在跑的流水线一半用旧值一半用新值（比如清理阶段按新的保留数删旧的产物），
//!   行为不可预期且日志里看不出来。
//! - **`data_dir` 不在这里**：app.db 就住在数据目录里，读设置表得先打开 app.db ——
//!   先有鸡先有蛋。它只能在 `.env` 改；GET 不带这个字段，PUT 传了当未知字段忽略。
//! - **下载源不在这里改**：`GET` 用 `sources` 数组把两个源当前生效的地址**只读**回显，
//!   要改只能在 `.env`（`IWRT_DOWNLOAD_BASE` / `OWRT_DOWNLOAD_BASE`）改完重启本服务。
//!   为什么不进设置表：下载源决定"哪一页从哪个站取数据"，能在线改就意味着
//!   两个页面可能读到不同时刻的配置（正在跑的构建一半用旧站、一半用新站），
//!   而它存在 app.db 里 —— 换机器/换容器时最容易丢的恰恰是这一项。
//!   `PUT` 里带 `download_base` 之类字段会被**明确拒绝**（不是静默忽略），
//!   否则前端误发时你会看到"保存成功了但地址没变"。
//! - 校验范围的**唯一来源是后端**（`settings::LIMITS`），GET 里以 `limits` 回显，
//!   前端不硬编码范围，避免两边漂移。

use salvo::prelude::*;
use serde_json::{json, Value};

use crate::app::{app, body_json, fail, ok_json};
use crate::config::{Config, Source};
use crate::error::{ApiError, Code};
use crate::settings::{limits_json, SettingsPatch, SshTestDraft};

pub fn router() -> Router {
    Router::with_path("settings")
        .get(get_settings)
        .put(put_settings)
        .push(Router::with_path("ssh-test").post(ssh_test))
        .push(Router::with_path("source-test").post(source_test))
}

/// 两个下载源的**只读**回显（设置页与 `/api/health` 用的是同一批字段，别再各写一份）。
/// 两个下载源的对外口径（设置页与 `/api/health` 共用一份）。
///
/// 为什么不让 health 自己拼一份：两处各拼各的，字段就会漂移 ——
/// 实测过一次：health 少给 `using_default`，页头徽章把内置默认地址显示成「来自 IWRT_DOWNLOAD_BASE」，
/// 而设置页同时说"没配、用内置默认"，同一个二进制里两个接口互相打脸。
pub(crate) fn sources_json(cfg: &Config) -> serde_json::Value {
    serde_json::Value::Array(
        Source::ALL
            .iter()
            .map(|s| {
                let base = s.base_in(cfg);
                json!({
                    "source": s.slug(),
                    "label": s.label(),
                    "env_key": s.env_key(),
                    "base_url": base,
                    "default_base_url": s.default_base(),
                    // 界面靠这个区分"来自 .env"和"没配、用内置默认"：
                    // 不区分的话，用户改了 .env 里的地址但填错了（已被回落），
                    // 看到的还是官方地址，就以为改动没生效。
                    "using_default": base == s.default_base(),
                    "read_only": true,
                })
            })
            .collect(),
    )
}

/// 是否有 `status='running'` 的构建（保存设置与前端置灰共用的判据）。
pub async fn has_running_build() -> Result<bool, ApiError> {
    let a = app();
    let g = a.db.lock().await;
    let n: i64 = g
        .query_row("SELECT COUNT(*) FROM builds WHERE status='running'", [], |r| r.get(0))
        .map_err(|e| ApiError::internal(format!("查询构建状态失败：{e}")))?;
    Ok(n > 0)
}

#[handler]
async fn get_settings(res: &mut Response) {
    let a = app();
    let cfg = a.runtime.cfg();
    let locked = match has_running_build().await {
        Ok(v) => v,
        Err(e) => return fail(res, &e),
    };
    let pw_set = !cfg.ssh.password.is_empty();
    ok_json(
        res,
        &json!({
            "builder_mode": cfg.builder_mode.as_str(),
            "ssh": {
                "host": cfg.ssh.host,
                "port": cfg.ssh.port,
                "user": cfg.ssh.user,
                // 口令**不回明文**：只回是否已设 + 固定长度掩码（长度都算泄漏）
                "password_set": pw_set,
                "password_mask": if pw_set { "••••••••" } else { "" },
                "connect_timeout_secs": cfg.ssh.connect_timeout_secs,
            },
            "ib_max_gb": cfg.ib_max_gb,
            "repo_cache_max_gb": cfg.repo_cache_max_gb,
            "keep_build_artifacts": cfg.keep_build_artifacts,
            "build_jobs": cfg.build_jobs,
            "auto_refresh": cfg.auto_refresh,
            "refresh_interval_hours": cfg.refresh_interval_hours,
            "snapshots_ttl_hours": cfg.snapshots_ttl_hours,
            // 只读派生路径（页面展示用；PUT 不接受，改了也会被忽略）
            "workdir": cfg.workdir,
            "ib_cache_dir": cfg.ib_cache_dir,
            "sources": sources_json(&cfg),
            "locked": locked,
            "limits": limits_json(),
        }),
    );
}

#[handler]
async fn put_settings(req: &mut Request, res: &mut Response) {
    let body = match body_json(req).await {
        Ok(Some(b)) => b,
        Ok(None) => return fail(res, &ApiError::bad("请求体不能为空：直接放要改的字段（PATCH 语义，没传的字段不动）")),
        Err(e) => return fail(res, &e),
    };
    let patch = match SettingsPatch::from_json(&body) {
        Ok(p) => p,
        // from_json 的报错已按字段说清楚（"字段 build_jobs 需要整数或 null"），不再包一层
        Err(e) => return fail(res, &e),
    };
    // 下载源只能从 .env 来。这里**明确拒绝**而不是当未知字段忽略：
    // 忽略的话，前端/脚本作者会看到"PUT 200 但地址没变"，然后怀疑后端没存。
    for key in ["download_base", "openwrt_download_base", "IWRT_DOWNLOAD_BASE", "OWRT_DOWNLOAD_BASE"] {
        if body.get(key).is_some() {
            return fail(
                res,
                &ApiError::bad(format!(
                    "{key} 不能在「设置」里改：下载源只在 .env 配置（改完重启本服务）。设置页上是只读的，旁边有「测试连接」"
                )),
            );
        }
    }
    if patch.is_empty() {
        return fail(res, &ApiError::bad("没有任何字段被提交：检查前端序列化是否漏了字段"));
    }
    // 正在跑构建时双保险拒绝（前端已置灰按钮）：
    // 一半旧值一半新值的流水线行为不可预期，日志里也看不出来。
    match has_running_build().await {
        Ok(true) => return fail(
            res,
            &ApiError::conflict(
                Code::BuildRunning,
                "有构建正在跑，等它结束再改设置（改设置会让正在跑的构建行为不可预期）",
                None,
            ),
        ),
        Ok(false) => {}
        Err(e) => return fail(res, &e),
    }
    let a = app();
    match a.runtime.apply(&a.db, &patch).await {
        // 保存成功后把新快照原样回给前端（与 GET 同形状），省一次重取
        Ok(cfg) => {
            tracing::info!(builder_mode = cfg.builder_mode.as_str(), "设置已保存（下一条构建起生效；体检立刻用新值）");
            let pw_set = !cfg.ssh.password.is_empty();
            ok_json(
                res,
                &json!({
                    "builder_mode": cfg.builder_mode.as_str(),
                    "ssh": {
                        "host": cfg.ssh.host,
                        "port": cfg.ssh.port,
                        "user": cfg.ssh.user,
                        "password_set": pw_set,
                        "password_mask": if pw_set { "••••••••" } else { "" },
                        "connect_timeout_secs": cfg.ssh.connect_timeout_secs,
                    },
                    "ib_max_gb": cfg.ib_max_gb,
                    "repo_cache_max_gb": cfg.repo_cache_max_gb,
                    "keep_build_artifacts": cfg.keep_build_artifacts,
                    "build_jobs": cfg.build_jobs,
                    "auto_refresh": cfg.auto_refresh,
                    "refresh_interval_hours": cfg.refresh_interval_hours,
                    "snapshots_ttl_hours": cfg.snapshots_ttl_hours,
                    "workdir": cfg.workdir,
                    "ib_cache_dir": cfg.ib_cache_dir,
                    "sources": sources_json(&cfg),
                    "locked": false,
                    "limits": limits_json(),
                }),
            );
        }
        Err(e) => fail(res, &e),
    }
}

/// 测连接：body = 表单当前 draft。永不 500 —— 连不上是数据不是故障，
/// 前端按 `code` 给方向（`ssh_connect_failed` / `ssh_auth_failed` / `ssh_timeout`）。
#[handler]
async fn ssh_test(req: &mut Request, res: &mut Response) {
    let a = app();
    let body = match body_json(req).await {
        Ok(b) => b.unwrap_or_else(|| json!({})),
        Err(e) => return fail(res, &e),
    };
    let draft: SshTestDraft = match serde_json::from_value(body) {
        Ok(d) => d,
        Err(e) => return fail(res, &ApiError::bad(format!("测试表单格式不对：{e}"))),
    };
    // 未保存的 draft 叠在当前已存的 SSH 配置上：只改端口再测就不用重输口令。
    let saved = a.runtime.cfg().ssh;
    let ssh = draft.into_config(&saved);
    ok_json(res, &crate::settings::ssh_test(&ssh).await);
}

/// 测某个下载源通不通。抓的就是刷新版本列表时用的那个 `releases/` 目录，
/// 所以"这里通"等价于"这一页的版本列表刷得动"—— 测试路径和真实路径必须一致，
/// 否则会出现"测试连接说 OK、刷新还是失败"的假绿灯。
///
/// 永不 500：连不上是数据不是故障，前端按 `code` 给方向
/// （`upstream_unreachable` = 出网/镜像站挂了；`upstream_not_found` = 基址指错了目录）。
#[handler]
async fn source_test(req: &mut Request, res: &mut Response) {
    let a = app();
    let body = match body_json(req).await {
        Ok(b) => b.unwrap_or_else(|| json!({})),
        Err(e) => return fail(res, &e),
    };
    let raw = body.get("source").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let Some(source) = Source::parse_strict(&raw) else {
        return fail(
            res,
            &ApiError::bad_with(
                Code::InvalidRequest,
                format!("source 只能是 {}，收到的是「{raw}」", Source::slugs_joined()),
                json!({ "source": raw, "allowed": ["immortalwrt", "openwrt"] }),
            ),
        );
    };
    let cfg = a.runtime.cfg();
    let base = source.base_in(&cfg);
    let http = a.meta.http_for(source);
    let url = http.url(crate::meta::RELEASES_INDEX);
    let started = std::time::Instant::now();
    match http.text(crate::meta::RELEASES_INDEX).await {
        Ok(html) => {
            // 只连上不不算通：基址少写一层（指到站根而不是下载根）时 HTTP 200、
            // 但目录里全是新闻链接，版本号一个都解析不出来。
            let entries = crate::meta::versions::select_versions(&html, base, 2);
            ok_json(
                res,
                &json!({
                    "source": source.slug(),
                    "label": source.label(),
                    "base_url": base,
                    "url": url,
                    "ok": !entries.is_empty(),
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                    "version_entries": entries.len(),
                    "code": if entries.is_empty() { "no_versions_parsed" } else { "" },
                    "message": if entries.is_empty() {
                        "能连上，但 /releases/ 里没解析出任何版本号：基址多半指错了目录（要指向含 releases/ 与 snapshots/ 的那一层）"
                    } else {
                        "能访问，版本目录解析正常"
                    },
                }),
            );
        }
        Err(e) => {
            let api: ApiError = e.into();
            tracing::warn!(source = source.slug(), base = %base, error = %api.message(), "下载源连通性测试失败");
            ok_json(
                res,
                &json!({
                    "source": source.slug(),
                    "label": source.label(),
                    "base_url": base,
                    "url": url,
                    "ok": false,
                    "code": api.code(),
                    "message": api.message(),
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                }),
            );
        }
    }
}
