//! `profiles.json` 解析：一次请求拿到某 subtarget 全部机型的机型名/厂商/出厂包/镜像清单。
//!
//! 这是全项目最重要的一份官方数据，字段含义逐条写在这里，免得以后翻猜：
//! - 顶层 `arch_packages`：该 subtarget 的 CPU 架构 → 拼软件仓库路径用，不要自己推
//! - 顶层 `default_packages`：该 subtarget 镜像必装包（"出厂包"来源之一）
//! - `profiles[<key>]`：一个机型。`device_packages` 是机型专属包（出厂包来源之二），
//!   `titles[]` 给 vendor/model，`supported_devices` 是搜索别名，`images[]` 是产物清单+sha256
//! - `metadata_version` / `version_code` / `source_date_epoch`：这批元数据对应哪次官方构建

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

/// 官方 profiles 里有一个空的 `default` 伪 profile，要跳过
const PSEUDO_PROFILE: &str = "default";

#[derive(Debug, Deserialize)]
pub struct ProfilesFile {
    #[serde(default)]
    pub version_number: String,
    #[serde(default)]
    pub version_code: String,
    #[serde(default)]
    pub arch_packages: String,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub default_packages: Vec<String>,
    #[serde(default)]
    pub profiles: HashMap<String, Profile>,
}

#[derive(Debug, Deserialize)]
pub struct Profile {
    #[serde(default)]
    pub device_packages: Vec<String>,
    #[serde(default)]
    pub image_prefix: String,
    #[serde(default)]
    pub images: Vec<Value>,
    #[serde(default)]
    pub supported_devices: Vec<String>,
    #[serde(default)]
    pub titles: Vec<Title>,
    #[serde(default)]
    pub file_size_limits: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub struct Title {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub vendor: String,
}

/// 一行机型数据，字段与 `meta_devices` 表一一对应（json 字段已序列化好）
#[derive(Debug, Clone, serde::Serialize)]
pub struct DeviceRow {
    pub profile_key: String,
    pub model: String,
    pub vendor: String,
    pub supported_devices: String,
    pub images: String,
    pub device_packages: String,
    pub default_packages: String,
    pub image_prefix: String,
    pub arch_packages: String,
    pub file_size_limits: String,
    pub source_version_number: String,
    pub source_version_code: String,
    pub search_blob: String,
}

/// 把 profiles.json 摊平成可直接入库的行。纯函数。
pub fn flatten(src: &ProfilesFile, fetched_at: i64) -> Vec<DeviceRow> {
    let default_json = serde_json::to_string(&src.default_packages).unwrap_or_else(|_| "[]".into());

    let mut rows: Vec<DeviceRow> = src
        .profiles
        .iter()
        .filter(|(key, _)| key.as_str() != PSEUDO_PROFILE)
        .map(|(key, p)| {
            let first = p.titles.first();
            // 官方偶尔缺 titles，机型名退化成 profile_key，不能显示成空白
            let model = first
                .map(|t| t.model.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| key.clone());
            let vendor = first.map(|t| t.vendor.clone()).unwrap_or_default();
            let fsl = p.file_size_limits.clone().unwrap_or_else(|| Value::Object(Default::default()));

            DeviceRow {
                profile_key: key.clone(),
                search_blob: build_search_blob(key, &model, &vendor, &p.supported_devices),
                model,
                vendor,
                supported_devices: serde_json::to_string(&p.supported_devices).unwrap_or_else(|_| "[]".into()),
                images: serde_json::to_string(&p.images).unwrap_or_else(|_| "[]".into()),
                device_packages: serde_json::to_string(&p.device_packages).unwrap_or_else(|_| "[]".into()),
                default_packages: default_json.clone(),
                image_prefix: p.image_prefix.clone(),
                arch_packages: src.arch_packages.clone(),
                file_size_limits: serde_json::to_string(&fsl).unwrap_or_else(|_| "{}".into()),
                source_version_number: src.version_number.clone(),
                source_version_code: src.version_code.clone(),
            }
        })
        .collect();

    rows.sort_by(|a, b| a.profile_key.cmp(&b.profile_key));
    let _ = fetched_at; // 时间戳由入库处统一写，这里不掺和
    rows
}

/// 搜索用的小写拼串：profile_key + model + vendor + 别名。
/// 前端输 `c7-v2`、`tplink`、`carambola` 都应该能命中，所以四类都进串。
pub fn build_search_blob(key: &str, model: &str, vendor: &str, aliases: &[String]) -> String {
    let mut s = String::with_capacity(key.len() + model.len() + vendor.len() + 32);
    s.push_str(&key.to_lowercase());
    s.push(' ');
    s.push_str(&model.to_lowercase());
    s.push(' ');
    s.push_str(&vendor.to_lowercase());
    for a in aliases {
        s.push(' ');
        s.push_str(&a.to_lowercase());
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实抓取的 ath79/generic 24.10.7 片段（8dev_carambola2 + 空的 default）
    const SAMPLE: &str = r#"{
      "version_number": "24.10.7",
      "version_code": "r34055-54f94ca5b1e3",
      "arch_packages": "mips_24kc",
      "target": "ath79/generic",
      "metadata_version": "1.1",
      "default_packages": ["base-files","dropbear","luci-light","ppp-mod-pppoe","wpad-openssl"],
      "profiles": {
        "default": {},
        "8dev_carambola2": {
          "device_packages": ["kmod-usb-chipidea2"],
          "image_prefix": "immortalwrt-24.10.7-ath79-generic-8dev_carambola2",
          "images": [
            {"filesystem":"initramfs","name":"immortalwrt-24.10.7-ath79-generic-8dev_carambola2-initramfs-kernel.bin","sha256":"b736","type":"kernel"},
            {"filesystem":"squashfs","name":"immortalwrt-24.10.7-ath79-generic-8dev_carambola2-squashfs-sysupgrade.bin","sha256":"7e00","type":"sysupgrade"}
          ],
          "supported_devices": ["8dev,carambola2","carambola2"],
          "titles": [{"model":"Carambola2","vendor":"8devices"}]
        },
        "tplink_archer-c7-v2": {
          "device_packages": ["kmod-ath9k","kmod-ath10k-ct"],
          "image_prefix": "immortalwrt-24.10.7-ath79-generic-tplink_archer-c7-v2",
          "images": [{"filesystem":"squashfs","name":"x-sysupgrade.bin","sha256":"aa","type":"sysupgrade"}],
          "supported_devices": ["tplink,archer-c7-v2"],
          "titles": [{"model":"Archer C7 v2","vendor":"TP-Link"}]
        },
        "no_title_device": {
          "image_prefix": "",
          "images": [],
          "supported_devices": [],
          "titles": []
        }
      }
    }"#;

    fn parsed() -> ProfilesFile {
        serde_json::from_str(SAMPLE).expect("样本 JSON 必须能解析")
    }

    #[test]
    fn skips_pseudo_default_profile() {
        let rows = flatten(&parsed(), 0);
        assert!(!rows.iter().any(|r| r.profile_key == "default"), "default 伪机型必须被跳过");
        assert_eq!(rows.len(), 3);
    }

    #[test]
    fn vendor_model_and_images_are_extracted() {
        let rows = flatten(&parsed(), 0);
        let c = rows.iter().find(|r| r.profile_key == "8dev_carambola2").unwrap();
        assert_eq!(c.model, "Carambola2");
        assert_eq!(c.vendor, "8devices");
        assert_eq!(c.arch_packages, "mips_24kc");
        assert_eq!(c.source_version_code, "r34055-54f94ca5b1e3");

        let images: Vec<Value> = serde_json::from_str(&c.images).unwrap();
        assert_eq!(images.len(), 2);
        assert_eq!(images[1]["type"].as_str(), Some("sysupgrade"));
        assert!(images[1]["sha256"].as_str().is_some(), "下载列表要显示 sha256");
    }

    #[test]
    fn default_packages_are_attached_to_every_device() {
        let rows = flatten(&parsed(), 0);
        for r in &rows {
            let dp: Vec<String> = serde_json::from_str(&r.default_packages).unwrap();
            assert!(dp.contains(&"wpad-openssl".to_string()));
            assert_eq!(dp.len(), 5);
        }
    }

    #[test]
    fn missing_titles_fall_back_to_profile_key() {
        let rows = flatten(&parsed(), 0);
        let r = rows.iter().find(|x| x.profile_key == "no_title_device").unwrap();
        assert_eq!(r.model, "no_title_device", "缺 titles 时不能显示空白");
        assert_eq!(r.vendor, "");
    }

    #[test]
    fn search_blob_matches_all_three_entry_styles() {
        let rows = flatten(&parsed(), 0);
        let t = rows.iter().find(|x| x.profile_key == "tplink_archer-c7-v2").unwrap();
        // 关键字搜索（三入口之一）必须同时支持型号片段、厂商、别名
        assert!(t.search_blob.contains("c7-v2"));
        assert!(t.search_blob.contains("tp-link"));
        assert!(t.search_blob.contains("tplink,archer-c7-v2"));

        let c = rows.iter().find(|x| x.profile_key == "8dev_carambola2").unwrap();
        assert!(c.search_blob.contains("carambola"));
    }
}
