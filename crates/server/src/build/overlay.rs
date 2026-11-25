//! 配置注入：生成 `/etc/uci-defaults/zzz-webbuilder`，由固件**首次开机执行一次后自删**。
//!
//! 机制（读 ImmortalWrt `openwrt-24.10` 的 `package/base-files/files/etc/init.d/boot` 确认）：
//! ```sh
//! cd /etc/uci-defaults || return 0
//! files="$(ls)"
//! for file in $files; do ( . "./$(basename $file)" ) && rm -f "$file"; done
//! ```
//! 三条对实现有影响的细节，都是"看不出错"的那种：
//! 1. 脚本是被 **`.`（source）** 进 `/etc/init.d/boot` 的子 shell 里跑的，不是直接执行 →
//!    **不需要可执行位**，也别依赖 `$0`。
//! 2. 遍历用的是 `ls`（不是 `*.sh`）→ 文件名不必带 `.sh`；官方自己的脚本就叫
//!    `50-root-passwd`、`12_network-generate-ula`。文件名里有空格会被 `ls` 拆坏，所以我们只用 `[a-z0-9-]`。
//! 3. **返回 0 才删文件**。返回非 0 → 文件留下 → 每次开机重跑 → 用户后来的设置被反复打回。
//!    所以脚本里所有 `uci` 都带 `-q`（机型少某个 option 也不算错），最后一行固定 `exit 0`。
//!
//! 为什么不用直接把 `/etc/config/network` 塞进 overlay：官方多个包（`default-settings-chn` 等）
//! 也是靠 uci-defaults 写默认值，按文件名排序执行会盖掉我们写死的文件。`zzz-` 前缀保证我们最后落地。
//!
//! 官方 `50-root-passwd` 也在这里跑（`50` < `zzz`），它从 `/etc/board.json` 读凭据；我们在它之后
//! 覆盖，所以用户填的 root 密码一定赢。

use serde::Serialize;

use crate::runner::ssh::SshRunner;
use crate::runner::{RunError, Runner};
use crate::spec::{sh_quote, BuildSpec};

/// 脚本在 overlay 里的路径（相对 overlay 根，也就是固件里的绝对路径去掉开头 `/`）
pub const SCRIPT_REL_PATH: &str = "etc/uci-defaults/zzz-webbuilder";
/// here-doc 定界符。**必须带单引号**（`<<'IWRT_UCI'`）阻止 shell 展开里面的 `$`、反引号。
const HERE: &str = "IWRT_UCI";

/// 生成过程中值得告诉用户的事（结构化 code，前端按 code 出文案；`2.6` 直接进 `build_events`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum OverlayWarning {
    /// PPPoE + IPv6 同时开：`wan6` 默认绑 `@wan`，拨号后多半拿不到 IPv6 前缀
    PppoeKeepsIpv6,
    /// 只填了 SSID 没填密码 → 开放网络
    OpenWifi { ssid: String },
    /// 填了密码没填 SSID：只改密钥，保留机型原 SSID
    WifiKeyWithoutSsid,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overlay {
    /// 脚本全文
    pub script: String,
    /// 生成了哪些配置块（写进构建摘要，用户能一眼看出"哪些项真的进去了"）
    pub sections: Vec<&'static str>,
    pub warnings: Vec<OverlayWarning>,
}

impl Overlay {
    /// 交给流水线落盘的文件（`mode` 0644：source 机制不需要执行位，别多给权限）
    pub fn files(&self) -> Vec<OverlayFile> {
        vec![OverlayFile {
            rel_path: SCRIPT_REL_PATH.to_string(),
            content: self.script.clone(),
            mode: 0o644,
        }]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayFile {
    pub rel_path: String,
    pub content: String,
    pub mode: u32,
}

/// here-doc 里允许的"简单值"字符集（与 `spec` 的 hostname / IPv4 校验一致再加几个常见符号）。
///
/// 为什么要有这个限制：**uci 的 `batch` 会对每一行再做一次自己的引号解析**
/// （libuci `file.c: parse_str / parse_single_quote / parse_double_quote`），
/// 它认单引号、双引号、反斜杠，但**不认 shell 的 `'\''` 拼接法**。
/// 也就是说：把用户随便填的口令按 shell 规矩转义后塞进 here-doc，uci 那边解出来的字节可能不一样
/// ——现象是"构建全程正常、固件也刷进去了，但 PPPoE 一直拨不上"，几乎无法排查。
///
/// 所以分工固定成两套，各用各的引号，不混：
/// - **here-doc**：只放常量与已校验过的值（本函数负责把关），走 uci 的解析；
/// - **单条 `uci set`**（[`uci_set_line`]）：放任何用户输入的原文，引号由 shell 负责，
///   uci 走 `uci_parse_ptr`（util.c:109，取第一个 `=` 之后的内容**原样当值**，不剥引号）。
///
/// 顺带两条从源码里读到的事实，写在这里省得下次再查：
/// - 值里的 `=` 安全（uci 只按第一个 `=` 切）；
/// - `uci_validate_text` 允许 ≥128 的字节，所以中文 SSID 没问题；
///   但它也允许 `\n`，而配置文件是行式的 —— 换行会被静默改写，所以 `spec::check()` 提前拒绝。
fn is_here_doc_safe(v: &str) -> bool {
    !v.is_empty()
        && v.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '/' | '@' | '+' | '%')
        })
}

/// here-doc 里的一行 `set path='value'`。**只在 [`is_here_doc_safe`] 通过时使用**。
fn batch_line(path: &str, value: &str) -> String {
    debug_assert!(
        is_here_doc_safe(value),
        "here-doc 只放简单值，用户原文请走 uci_set_line：{value:?}"
    );
    format!("set {path}='{value}'")
}

/// 单条 `uci -q set` 命令，值按 shell 规矩引号包裹，**任意字节都保真**。
///
/// 形状是 `uci -q set "network.wan.password"'=p$ss'\''w0rd'`：
/// 前半段双引号里放路径（wifi 那段的 `$s` 需要展开，所以用双引号），
/// 后半段单引号里放 `=值`；shell 会把相邻引号段拼成一个 argv，
/// uci 收到的是 `network.wan.password=p$ss'w0rd` —— 里面没有任何引号可被二次解析。
pub fn uci_set_line(path: &str, value: &str) -> String {
    format!("uci -q set \"{path}\"{}", sh_quote(&format!("={value}")))
}

/// 改 `/etc/shadow` 里 root 的口令字段（照抄 ImmortalWrt 官方 `50-root-passwd` 的写法）。
///
/// 官方原文：`sed -i "s|^root:[^:]*|root:$root_password_hash|g" /etc/shadow`。
/// 区别是我们把哈希当**字面量**嵌进去（脚本运行在设备上，没有"环境变量里的密码"这回事），
/// 所以外层用单引号；再对 sed 替换串里唯一的两个特殊字符 `\` 与 `&` 做转义
/// （sha-crypt 的输出字母表是 `./0-9A-Za-z`，本来不含这两个，这一步是防御性的）。
///
/// 为什么不用 `usermod -p` / `chpasswd -e`：这两个都是 busybox applet，编不编进去取决于
/// 发行版的 busybox config；一旦没编进去，脚本非 0 → uci-defaults 不删文件 → 每次开机重跑。
/// `sed` 是 base-files 自己在用的工具，可靠性等同 `/bin/sh`。
pub fn shadow_sed(hash: &str) -> String {
    let esc = hash.replace('\\', "\\\\").replace('&', "\\&");
    format!("sed -i 's|^root:[^:]*|root:{esc}|' /etc/shadow")
}

#[derive(Debug, thiserror::Error)]
pub enum OverlayError {
    #[error("构建机操作失败：{0}")]
    Runner(#[from] RunError),

    #[error("在构建机上算 crypt 哈希失败：{detail}")]
    HashFailed { detail: String },

    #[error("openssl 返回的哈希不适合嵌进脚本（只允许 [./0-9A-Za-z$] 与逗号等号）：{0}")]
    UnsafeHash(String),
}

/// root 口令哈希的存放文件（`<build_dir>/.rootpw`，权限 0600，读完立刻删）
pub fn pw_tmp_path(build_dir: &str) -> String {
    format!("{build_dir}/.rootpw")
}

/// 计算哈希的那条远端命令。**明文不出现在命令里** —— 单测专门钉这一条。
pub fn hash_command(tmp: &str) -> String {
    let t = sh_quote(tmp);
    // -stdin：口令从标准输入读。用 `openssl passwd -6 '<明文>'` 的话，明文会整条挂在
    // 构建机的进程列表里（`ps` 可见，我们自己的 sh -c 也算），同一台机器上的其他用户能捡走。
    // rm 放在 openssl 之后无条件执行，失败也不把口令留在磁盘上。
    format!("chmod 600 {t}; openssl passwd -6 -stdin < {t}; rc=$?; rm -f {t}; exit $rc")
}

/// 在构建机上用 `openssl passwd -6` 算 root 口令的 crypt 哈希。
///
/// 为什么在构建机算：目标设备上没有我们的代码，固件里只能存结果；
/// 而明文既不进 SQLite（`builds.root_pw_hash` 存的就是这个哈希）、也不写进日志。
pub async fn hash_root_password(
    runner: &SshRunner,
    build_dir: &str,
    plaintext: &str,
) -> Result<String, OverlayError> {
    if plaintext.is_empty() {
        return Err(OverlayError::HashFailed {
            detail: "口令为空，不该调用哈希".into(),
        });
    }
    let tmp = pw_tmp_path(build_dir);
    runner.mkdir_p(build_dir).await?;
    // 先以 0700 的目录 + 空文件占位，再写内容：SFTP 覆盖已存在文件不会改权限，
    // 直接 write_text 会先落一个 0644 的明文文件出来。
    runner
        .exec_checked(&format!(
            "(umask 077 && : > {}) && chmod 600 {}",
            sh_quote(&tmp),
            sh_quote(&tmp)
        ))
        .await?;
    runner.write_text(&tmp, plaintext).await?;

    let out = runner.exec(&hash_command(&tmp)).await?;
    if !out.ok() {
        // exec_checked 的错误里带命令原文，而命令里没有明文，可以照给
        return Err(OverlayError::HashFailed {
            detail: format!("退出码 {}：{}", out.code, out.first_problem_line()),
        });
    }
    let hash = out.stdout.trim().to_string();
    if hash.is_empty() || !hash.starts_with("$6$") || hash.len() < 20 {
        return Err(OverlayError::HashFailed {
            detail: format!("openssl 返回的内容不像 sha512-crypt 哈希：{hash:?}"),
        });
    }
    // 只允许 crypt 的字母表；混进引号/换行就说明 openssl 输出异常，宁可报错也不拼进脚本
    if !hash
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '/' | '$' | ',' | '=' | ':'))
    {
        return Err(OverlayError::UnsafeHash(hash.chars().take(12).collect()));
    }
    Ok(hash)
}

/// 按 spec 生成脚本。`root_pw_hash` 是构建机上 `openssl passwd -6` 的结果；
/// 用户没填 root 密码时传 `None`（整段不生成，**不是**在脚本里写 `if`）。
pub fn render(spec: &BuildSpec, root_pw_hash: Option<&str>) -> Overlay {
    let mut o = Overlay::default();
    // 先生成各块、最后拼头拼尾：块与 sections 一一对应，构建摘要里"哪些项真进去了"才可信
    let mut blocks: Vec<(&'static str, String)> = Vec::new();
    let mut push = |block: &'static str, text: String| blocks.push((block, text));

    let header = "#!/bin/sh\n\
         # 由 ImmortalWrt-web-builder 生成；首次开机执行一次，返回 0 后由 base-files 自动删除。\n\
         # 本文件被 /etc/init.d/boot 用 \". ./zzz-webbuilder\" 载入，不要依赖 $0，也不要在这里 set -e。\n";

    // ---- 主机名 ----
    let host = spec.hostname.trim();
    if !host.is_empty() {
        push(
            "hostname",
            format!(
                "\n# 主机名\nuci -q batch <<'{HERE}'\n{}\n{HERE}\n",
                batch_line("system.@system[0].hostname", host)
            ),
        );
    }

    // ---- LAN IPv4 ----
    let lan = spec.lan_ip.trim();
    if !lan.is_empty() {
        push(
            "lan_ip",
            format!(
                "\n# LAN IPv4（出厂默认 192.168.1.1）\nuci -q batch <<'{HERE}'\n{}\n{HERE}\n",
                batch_line("network.lan.ipaddr", lan)
            ),
        );
    }

    // ---- PPPoE ----
    if spec.pppoe.enabled {
        // 用户名/口令是用户原文，一律走 uci_set_line（见那里的注释：here-doc 会被 uci 二次解析）
        let lines = [batch_line("network.wan.proto", "pppoe")];
        let mut sets = vec![uci_set_line(
            "network.wan.username",
            spec.pppoe.username.trim(),
        )];
        if !spec.pppoe.password.is_empty() {
            sets.push(uci_set_line("network.wan.password", &spec.pppoe.password));
        }
        push(
            "pppoe",
            format!(
                "\n# WAN 改为 PPPoE（账号口令用单条 uci set，避免 here-doc 被 uci 二次解引号）\n\
                 uci -q batch <<'{HERE}'\n\
                 {}\n\
                 {HERE}\n\
                 {}\n",
                lines.join("\n"),
                sets.join("\n")
            ),
        );
        if spec.ipv6 {
            o.warnings.push(OverlayWarning::PppoeKeepsIpv6);
        }
    }

    // ---- 关闭 IPv6 ----
    // 用 proto='none' 停用 wan6，不 del：有些机型 firewall zone 引用 wan6，
    // 删了 section 会让 firewall4 起不来（现象：刷完机 UI 能开但防火墙全瞎）
    if !spec.ipv6 {
        push(
            "ipv6_off",
            format!(
                "\n# 关闭 IPv6（保留 wan6 section，只把协议置 none）\n\
                 uci -q batch <<'{HERE}'\n\
                 set dhcp.lan.ra='disabled'\n\
                 set dhcp.lan.dhcpv6='disabled'\n\
                 set dhcp.lan.ndp='disabled'\n\
                 set network.wan6.proto='none'\n\
                 {HERE}\n"
            ),
        );
    }

    // ---- WiFi ----
    let ssid = spec.wifi.ssid.trim();
    let key = &spec.wifi.key;
    if !ssid.is_empty() || !key.is_empty() {
        let mut body = Vec::new();
        if !ssid.is_empty() {
            body.push(format!("\t\t\t{}", uci_set_line("wireless.$s.ssid", ssid)));
        }
        if !key.is_empty() {
            body.push(format!("\t\t\t{}", uci_set_line("wireless.$s.key", key)));
            body.push(format!(
                "\t\t\t{}",
                uci_set_line("wireless.$s.encryption", "psk2")
            ));
        } else {
            body.push(format!(
                "\t\t\t{}",
                uci_set_line("wireless.$s.encryption", "none")
            ));
            o.warnings.push(OverlayWarning::OpenWifi {
                ssid: ssid.to_string(),
            });
        }
        if ssid.is_empty() {
            o.warnings.push(OverlayWarning::WifiKeyWithoutSsid);
        }
        push(
            "wifi",
            format!(
                "\n# WiFi：机型无线 section 名不固定（default_radio0 / @wifi-iface[0] / wl0 …），\n\
                 # 所以运行时枚举；机型没有无线接口时这个循环是空操作，不报错。\n\
                 # 已知限制：2.4G 与 5G 用同一个 SSID/密码；只支持 WPA2-PSK（psk2）。\n\
                 uci show wireless 2>/dev/null | while IFS= read -r l; do\n\
                 \tcase \"$l\" in\n\
                 \t\twireless.*=\\'wifi-iface\\')\n\
                 \t\t\ts=${{l#wireless.}}; s=${{s%%=*}}\n\
                 \t\t\tcase \"$s\" in *.*) continue ;; esac\n{}\n\
                 \t\t\t;;\n\
                 \tesac\n\
                 done\n",
                body.join("\n")
            ),
        );
    }

    // ---- root 密码（只有哈希） ----
    if let Some(h) = root_pw_hash {
        push("root_password", format!("\n# root 口令（构建机上 openssl passwd -6 算出的 crypt 哈希；固件里没有明文）\n{}\n", shadow_sed(h)));
    }

    let mut script = header.to_string();
    for (name, text) in blocks {
        o.sections.push(name);
        script.push_str(&text);
    }
    script.push_str("\nuci -q commit\nexit 0\n");
    o.script = script;
    o
}

/// 需要打码的值清单（`2.6` 的日志/SSE 脱敏与"脚本自检"共用这一份，避免两处规则漂移）。
///
/// 按长度降序返回：PPPoE 口令与 SSID 撞车时（有人真会这么填），长的先打码，
/// 否则 `***` 会打在短串上，把长串留一半在日志里。
pub fn secrets(spec: &BuildSpec) -> Vec<String> {
    let mut v: Vec<String> = [
        spec.root_password.clone(),
        spec.pppoe.password.clone(),
        spec.wifi.key.clone(),
    ]
    .into_iter()
    .filter(|x| !x.is_empty())
    .collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.len()));
    v
}

/// 剥掉 [`sh_quote`] 的转义痕迹，得到"shell 展开后设备实际看到的文本"。
pub fn unescape_shell(text: &str) -> String {
    text.replace("'\\''", "'")
}

/// 自检：脚本里绝不允许出现**明文 root 口令**（固件里只该有 crypt 哈希）。
///
/// 比较前先 [`unescape_shell`]：密码里带 `'` 时脚本里是 `'\''`，直接 `contains` 会漏检 ——
/// 而"带引号和 $ 的密码"恰恰是这次验收专门要测的那一类，漏检等于这个开关形同虚设。
pub fn leaks_root_password(script: &str, spec: &BuildSpec) -> bool {
    !spec.root_password.is_empty() && unescape_shell(script).contains(&spec.root_password)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 需求里指定的那一组配置（除第三方包），密码故意带 `$` 与 `'`
    fn full_spec() -> BuildSpec {
        BuildSpec {
            version: "24.10.7".into(),
            target: "ath79".into(),
            subtarget: "generic".into(),
            profile_key: "8dev_carambola2".into(),
            packages: vec!["curl".into()],
            pppoe: crate::spec::Pppoe {
                enabled: true,
                username: "ppscre@yahoo.com".into(),
                password: "p$ss'w0rd`x".into(),
            },
            lan_ip: "192.168.1.50".into(),
            hostname: "wrt-node".into(),
            wifi: crate::spec::Wifi {
                ssid: "My AP's wifi".into(),
                key: "s3cr3t$k1".into(),
            },
            root_password: "Adm$in'Pw".into(),
            ipv6: false,
            ..Default::default()
        }
    }

    const HASH: &str = "$6$rounds=656000$abcdefgh$X1y2Z3aB4cD5eF6gH7iJ8kL9mN0oP1qR2sT3uV4wX5yZ6aB7cD8eF9gH0iJ1kL2mN3oP4qR5sT6uV7wX8yZ9aB0cD1eF2gH3";

    #[test]
    fn golden_file_matches_generated_script() {
        let o = render(&full_spec(), Some(HASH));
        let golden_path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/golden/zzz-webbuilder.sh"
        );
        if std::env::var("BLESS").is_ok() {
            std::fs::write(golden_path, &o.script).unwrap();
        }
        let golden = std::fs::read_to_string(golden_path)
            .expect("golden 文件不存在，跑 BLESS=1 cargo test 生成");
        assert_eq!(
            o.script, golden,
            "脚本与 golden 不一致（改逻辑要一起改 golden 并说明为什么）"
        );
        assert_eq!(
            o.sections,
            vec![
                "hostname",
                "lan_ip",
                "pppoe",
                "ipv6_off",
                "wifi",
                "root_password"
            ]
        );
    }

    #[test]
    fn sh_quote_handles_the_chars_that_break_naive_concat() {
        // 逐个钉住：$ 反引号 单引号 空格 换行。这几个直接拼进 shell 的后果是
        // "密码写进去是空的"或"执行了额外命令"，而且构建全程无报错
        assert_eq!(sh_quote(r#"p$ss`w0rd'x"#), r#"'p$ss`w0rd'\''x'"#);
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("a\nb"), "'a\nb'");
        assert_eq!(sh_quote(""), "''");
    }

    #[test]
    fn user_secrets_go_through_shell_quoting_not_the_heredoc() {
        // uci_set_line：路径段用双引号（wifi 要展开 $s），=值 用单引号，shell 会拼成一个 argv
        assert_eq!(
            uci_set_line("network.wan.password", "p$ss'w0rd`x"),
            r#"uci -q set "network.wan.password"'=p$ss'\''w0rd`x'"#
        );
        assert_eq!(
            uci_set_line("wireless.$s.ssid", "a b#c;d"),
            r#"uci -q set "wireless.$s.ssid"'=a b#c;d'"#
        );
        // 空值也合法（= 后为空），不会拼出半个引号
        assert_eq!(uci_set_line("x.y", ""), "uci -q set \"x.y\"'='");

        // here-doc 只收简单值：带引号/空格/#/换行的必须被拒（debug 下 panic，release 下也不会误用，
        // 因为调用点传的都是常量或已过正则校验的值）
        assert!(
            is_here_doc_safe("192.168.1.50")
                && is_here_doc_safe("wrt-node")
                && is_here_doc_safe("pppoe")
        );
        for bad in ["p's", "a b", "", "#x", "a\nb", "用户", "a$b"] {
            assert!(!is_here_doc_safe(bad), "{bad:?} 不该进 here-doc");
        }
        assert_eq!(
            batch_line("network.lan.ipaddr", "192.168.1.50"),
            "set network.lan.ipaddr='192.168.1.50'"
        );
    }

    #[test]
    fn generated_heredocs_contain_no_raw_user_text() {
        // golden 里三个 here-doc 只该有常量与已校验值；用户原文（PPPoE 账号口令、SSID、PSK）
        // 必须出现在 here-doc 之外的 uci set 行上
        let spec = full_spec();
        let o = render(&spec, Some(HASH));
        let mut inside = Vec::new();
        let mut in_here = false;
        for l in o.script.lines() {
            if l.contains("<<'IWRT_UCI'") {
                in_here = true;
                continue;
            }
            if l == HERE {
                in_here = false;
                continue;
            }
            if in_here {
                inside.push(l);
            }
        }
        assert!(!inside.is_empty());
        for l in &inside {
            let val = l
                .split_once("='")
                .and_then(|(_, v)| v.strip_suffix('\''))
                .unwrap_or(l);
            assert!(is_here_doc_safe(val), "here-doc 里出现了不安全值：{l}");
        }
        for secret in [spec.pppoe.username.as_str(), "p$ss", "s3cr3t", "My AP"] {
            assert!(
                inside.iter().all(|l| !l.contains(secret)),
                "{secret} 不该出现在 here-doc 内"
            );
        }
        // 用户名与口令、SSID 与密钥都各占一条 uci set
        for path in [
            "\"network.wan.username\"'=",
            "\"network.wan.password\"'=",
            "\"wireless.$s.ssid\"'=",
            "\"wireless.$s.key\"'=",
        ] {
            assert_eq!(o.script.matches(path).count(), 1, "应恰好一条 {path}");
        }
    }

    #[test]
    fn empty_options_are_dropped_whole() {
        // 只有 LAN IP（默认值）：其余整段不出现，而不是脚本里写 if
        let o = render(&BuildSpec::default(), None);
        for absent in ["pppoe", "wifi", "sed -i", "hostname", "wan6", "ra="] {
            assert!(
                !o.script.contains(absent),
                "未填的 {absent} 出现在了脚本里：\n{}",
                o.script
            );
        }
        assert!(o.script.contains("set network.lan.ipaddr='192.168.1.1'"));
        assert_eq!(o.sections, vec!["lan_ip"]);
        assert!(o.warnings.is_empty());
        // IPv6 勾上（默认）时不该出现任何 ipv6 语句
        assert!(!o.script.contains("dhcpv6"));
    }

    #[test]
    fn ipv6_off_disables_proto_but_keeps_section() {
        let s = BuildSpec {
            ipv6: false,
            ..Default::default()
        };
        let o = render(&s, None);
        assert!(o.script.contains("set network.wan6.proto='none'"));
        for forbidden in ["del network.wan6", "delete network.wan6"] {
            assert!(
                !o.script.contains(forbidden),
                "删 wan6 section 会让引用它的 firewall zone 报错：{forbidden}"
            );
        }
        assert!(o.script.contains("set dhcp.lan.ra='disabled'"));
    }

    #[test]
    fn root_password_only_the_hash_is_embedded() {
        let spec = full_spec();
        let o = render(&spec, Some(HASH));
        assert!(o.script.contains(&format!("root:{HASH}")));
        assert!(
            !o.script.contains(&spec.root_password),
            "明文 root 密码进了脚本！"
        );
        assert!(o.script.contains("sed -i 's|^root:[^:]*|root:"));
        // 换哈希为空时整段消失
        let none = render(&spec, None);
        assert!(!none.script.contains("sed -i"));
        assert!(!none.sections.contains(&"root_password"));
        // 替换串里的 sed 特殊字符要转义（正常哈希不含，防御性）
        assert!(shadow_sed(r"a&b\c").contains(r"a\&b\\c"));
    }

    #[test]
    fn root_password_never_applies_in_plaintext_even_with_quotes() {
        let spec = full_spec(); // root 口令 = Adm$in'Pw，$ 与 ' 都有
        let o = render(&spec, Some(HASH));
        assert!(
            !leaks_root_password(&o.script, &spec),
            "脚本里出现了明文 root 口令"
        );
        // 手滑把明文写进去必须抓到（这才是这个开关存在的意义）
        assert!(leaks_root_password(
            &format!("{}\necho {}\n", o.script, spec.root_password),
            &spec
        ));
        // 转义后的形态也要抓到：'\'' 先还原再比
        let escaped = format!("uci set x.a={}", sh_quote(&spec.root_password));
        assert!(
            leaks_root_password(&escaped, &spec),
            "带引号密码被 sh_quote 转义后就漏检了：{escaped}"
        );
        // 没填 root 口令时不误报
        let mut none = full_spec();
        none.root_password.clear();
        assert!(!leaks_root_password(&render(&none, None).script, &none));
    }

    #[test]
    fn secret_list_is_longest_first_and_skips_empty() {
        let mut s = full_spec();
        s.pppoe.password = "same".into();
        s.wifi.key = "same-longer".into();
        let list = secrets(&s);
        assert_eq!(
            list,
            vec!["same-longer", "Adm$in'Pw", "same"],
            "长的必须排前面：{list:?}"
        );
        // 空值不进清单，否则脱敏会把整篇日志打花
        let empty = BuildSpec::default();
        assert!(secrets(&empty).is_empty());
    }

    #[test]
    fn unescape_shell_round_trips_sh_quote() {
        for v in ["p$ss'w0rd`x", "a\'b", "no-quotes", "'", "''", "$'\n'"] {
            assert_eq!(
                unescape_shell(&sh_quote(v)),
                format!("'{v}'"),
                "值 {v:?} 还原不对"
            );
        }
    }

    #[test]
    fn wifi_warnings_and_encryption_shape() {
        // 只 SSID → 开放网络 + encryption none
        let s = BuildSpec {
            wifi: crate::spec::Wifi {
                ssid: "OpenNet".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let o = render(&s, None);
        assert!(
            o.script.contains("\"wireless.$s.encryption\"'=none'"),
            "开放网络要显式 encryption=none：{}",
            o.script
        );
        assert!(
            !o.script.contains("\"wireless.$s.key\""),
            "没填密码就不该有设密钥的行：{}",
            o.script
        );
        assert_eq!(
            o.warnings,
            vec![OverlayWarning::OpenWifi {
                ssid: "OpenNet".into()
            }]
        );

        // SSID + 密码 → psk2；PPPoE + IPv6 同时开要有告警
        let mut s2 = full_spec();
        s2.ipv6 = true;
        let o2 = render(&s2, Some(HASH));
        assert!(
            o2.script.contains("\"wireless.$s.encryption\"'=psk2'"),
            "{}",
            o2.script
        );
        assert_eq!(o2.warnings, vec![OverlayWarning::PppoeKeepsIpv6]);
    }

    #[test]
    fn script_ends_with_exit_zero_and_quoted_heredocs() {
        let o = render(&full_spec(), Some(HASH));
        assert!(
            o.script.trim_end().ends_with("exit 0"),
            "uci-defaults 靠返回 0 删除自己：{}",
            o.script
        );
        // 每个 here-doc 定界符都必须带单引号，否则 $ 会被展开
        let open = o
            .script
            .lines()
            .filter(|l| l.starts_with("uci -q batch <<'IWRT_UCI'"))
            .count();
        let bare = o
            .script
            .lines()
            .filter(|l| l.contains("<<IWRT_UCI") && !l.contains("<<'IWRT_UCI'"))
            .count();
        assert!(open >= 3, "应有多个 here-doc，实际 {open}");
        assert_eq!(bare, 0);
        // 定界符行数必须是成对的，且没有第三处
        assert_eq!(o.script.lines().filter(|l| *l == HERE).count(), open);
        // uci 调用统一 -q：机型少一个 option 也算"正常"，不然脚本会非 0 退出
        for l in o
            .script
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
        {
            if l.contains("uci ") && !l.contains("uci -q") && !l.contains("uci show") {
                panic!("uci 调用少了 -q：{l}");
            }
        }
    }

    #[test]
    fn hash_command_never_carries_the_plaintext() {
        let plain = "Adm$in'Pw`x";
        let cmd = hash_command(&pw_tmp_path("/opt/wrtbuilder/builds/abc"));
        assert!(!cmd.contains(plain), "命令里带了明文口令：{cmd}");
        assert!(
            cmd.contains("openssl passwd -6 -stdin"),
            "必须走 -stdin：{cmd}"
        );
        assert!(cmd.contains("rm -f"), "必须无条件删临时文件：{cmd}");
        // 路径带空格也不能把命令拼坏
        let spaced = hash_command(&pw_tmp_path("/opt/wrtbuilder/builds/has space"));
        assert!(spaced.contains("'"), "{spaced}");
    }

    #[test]
    fn filename_has_no_spaces_and_is_last_in_order() {
        // /etc/init.d/boot 是 `files="$(ls)"; for file in $files` —— 文件名带空格会被拆坏
        assert!(!SCRIPT_REL_PATH.chars().any(char::is_whitespace));
        // zzz 前缀排最后（官方脚本用 10_/12_/50_ 这类数字前缀）
        for official in [
            "10_migrate-shadow",
            "50-root-passwd",
            "zzz-default-settings",
        ] {
            assert!(
                SCRIPT_REL_PATH.rsplit('/').next().unwrap().as_bytes() > official.as_bytes(),
                "{official} 应排在前面"
            );
        }
        assert_eq!(Overlay::default().files()[0].mode, 0o644);
    }
}
