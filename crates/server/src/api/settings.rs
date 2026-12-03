//! 设置接口（plans/feat-settings-page）。
//!
//! | 接口 | 用途 |
//! |---|---|
//! | `GET /api/settings` | 当前全部可调项 + 只读派生路径 + `limits` + `locked` |
//! | `PUT /api/settings` | PATCH 语义保存（没传的字段不动；显式 null/"" 才是清除） |
//! | `POST /api/settings/ssh-test` | 测**表单里未保存的值**（口令缺省时用库里已存的） |
//!
//! 三条接口约定：
//! - **口令不回传明文**：只回 `ssh_password_set` + 掩码。页面上改口令时留空 = 不修改
//!   （PATCH 语义），显式 `""` = 清空。
//! - **有构建在跑不能保存** → 409 `build_running`（前端同时置灰按钮，双保险）。
//!   不拦的后果：正在跑的流水线一半用旧值一半用新值（比如清理阶段按新的保留数删旧的产物），
//!   行为不可预期且日志里看不出来。
//! - **`data_dir` 不在这里**：app.db 就住在数据目录里，读设置表得先打开 app.db ——
//!   先有鸡先有蛋。它只能在 `.env` 改；GET 不带这个字段，PUT 传了当未知字段忽略。
//! - 校验范围的**唯一来源是后端**（`settings::LIMITS`），GET 里以 `limits` 回显，
//!   前端不硬编码范围，避免两边漂移。

use salvo::prelude::*;
use serde_json::json;

use crate::app::{app, body_json, fail, ok_json};
use crate::error::{ApiError, Code};
use crate::settings::{limits_json, SettingsPatch, SshTestDraft};

pub fn router() -> Router {
    Router::with_path("settings")
        .get(get_settings)
        .put(put_settings)
        .push(Router::with_path("ssh-test").post(ssh_test))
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
