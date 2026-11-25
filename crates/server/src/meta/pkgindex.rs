//! 官方包索引解析：只取"包名 + 版本"（需求明确不要描述）。
//!
//! 两种格式实测差异（内部实测记录 03 §3）：
//! - 24.10.x（ipk / opkg）：`packages/<arch>/<feed>/Packages.manifest`，opkg 控制段格式
//! - 25.12.x（apk）：`packages/<arch>/<feed>/index.json`，`{"packages":{"名字":"版本"}}`
//!
//! 两种都在这一个模块里解析完，上层只看到 `Vec<(name, version)>`，
//! 不需要从版本号字符串去猜该走哪条分支（先试哪个文件由 [`super::MetaService`] 决定）。

use serde_json::Value;

/// 解析 opkg 的 Packages.manifest。
///
/// 只认行首的 `Package:` 与 `Version:`；每条 package 以出现下一个 `Package:` 或文本结束为界。
pub fn parse_manifest(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut name: Option<String> = None;
    let mut version: Option<String> = None;

    let flush = |name: &mut Option<String>, version: &mut Option<String>, out: &mut Vec<(String, String)>| {
        if let Some(n) = name.take() {
            out.push((n, version.take().unwrap_or_default()));
        } else {
            version.take();
        }
    };

    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("Package:") {
            flush(&mut name, &mut version, &mut out);
            let n = rest.trim();
            if !n.is_empty() {
                name = Some(n.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("Version:") {
            if name.is_some() && version.is_none() {
                version = Some(rest.trim().to_string());
            }
        }
    }
    flush(&mut name, &mut version, &mut out);
    out
}

/// 解析 apk 仓库的 index.json。结构不符合预期时报错，让上层把它转成"官方格式可能变了"的告警。
pub fn parse_index_json(body: &[u8]) -> Result<Vec<(String, String)>, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("不是合法 JSON：{e}"))?;
    let obj = v
        .get("packages")
        .and_then(Value::as_object)
        .ok_or_else(|| "缺少 packages 字段，官方格式可能变了".to_string())?;

    let mut out = Vec::with_capacity(obj.len());
    for (k, val) in obj {
        // apk 索引里版本正常是字符串；万一是数字/对象，转成字符串而不是丢掉这条
        let version = match val {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        out.push((k.clone(), version));
    }
    out.sort();
    Ok(out)
}

/// feed 目录里该用哪个索引文件。顺序即优先级：先 ipk，404 再 apk。
pub const IPK_INDEX_FILE: &str = "Packages.manifest";
pub const APK_INDEX_FILE: &str = "index.json";

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实 Packages.manifest 开头片段
    const MANIFEST: &str = "Package: 464xlat\nVersion: 13\nDepends: libc, kmod-nat46, ip\nSource: feeds/base/network/ipv6/464xlat\nLicense: GPL-2.0\nSection: net\n\nPackage: adb\nVersion: 5.0.2~6fe92d1a-r3\nDepends: libc\nPackage: wpad-openssl\nVersion: 2.10-r1\nDescription:\n this line must not be parsed as a field\n";

    #[test]
    fn manifest_yields_name_and_version_only() {
        let v = parse_manifest(MANIFEST);
        assert_eq!(
            v,
            vec![
                ("464xlat".to_string(), "13".to_string()),
                ("adb".to_string(), "5.0.2~6fe92d1a-r3".to_string()),
                ("wpad-openssl".to_string(), "2.10-r1".to_string()),
            ]
        );
    }

    #[test]
    fn manifest_ignores_indented_and_other_fields() {
        // Description 里混进 "Package: xxx" 缩进行也不能被当成新包
        let tricky = "Package: a\nVersion: 1\nDescription:\n  Package: fake\n  Version: 9\nPackage: b\nVersion: 2\n";
        let v = parse_manifest(tricky);
        assert_eq!(v.len(), 2);
        assert_eq!(v[1].0, "b");
    }

    #[test]
    fn manifest_tolerates_missing_version() {
        let v = parse_manifest("Package: lonely\nDepends: libc\n");
        assert_eq!(v, vec![("lonely".to_string(), String::new())]);
    }

    #[test]
    fn apk_index_json_is_read() {
        let body = br#"{"version":2,"architecture":"x86_64","packages":{"464xlat":"13","wpad-openssl":"2.10-r2"}}"#;
        let v = parse_index_json(body).unwrap();
        assert!(v.contains(&("wpad-openssl".to_string(), "2.10-r2".to_string())));
        // 排序稳定，方便比对两次抓取是否一致
        assert_eq!(v[0].0, "464xlat");
    }

    #[test]
    fn apk_index_json_reports_shape_change() {
        let err = parse_index_json(br#"{"version":3}"#).unwrap_err();
        assert!(err.contains("packages"), "错误信息要能指向问题：{err}");
        assert!(parse_index_json(b"not json").is_err());
    }
}
