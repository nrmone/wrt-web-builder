//! 把生成的 uci-defaults 脚本**真的在 POSIX shell 下跑一遍**。
//!
//! 为什么要跑而不是只比字符串：这个脚本的正确性全在引号上，而"引号写错了"的表现是
//! 构建全程绿、固件正常产出、刷进设备后 PPPoE 拨不上 / WiFi 连不上 —— 属于最难查的一类。
//! 本机 `/bin/sh` 是 dash（与 OpenWrt 的 ash 同源，POSIX 严格度一致），
//! 用它跑脚本 + 假 `uci`/`sed` 记录 argv，就能**逐字节**验证 shell 展开后的实参，
//! 包括 `$`、反引号、单引号、空格这些坑。
//!
//! 假 `uci` 把每次调用的 argv 逐个存成文件（不是拼一行文本），
//! 这样"值里带空格/换行"也不会把两条调用混在一起。
//!
//! 这些用例只读 `overlay::render` 的输出，不碰构建机。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use iwrt_builder::build::overlay::{self, SCRIPT_REL_PATH};
use iwrt_builder::spec::{BuildSpec, Pppoe, Wifi};

const HASH: &str = "$6$rounds=656000$SALT$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.";

/// 真实 `uci show wireless` 的样子（carambola2 这类单 radio 机型 + 一个匿名 section + 一个诱饵行）
const WIRELESS_2_SECTIONS: &str = "wireless.default_radio0='wifi-iface'\n\
wireless.default_radio0.device='radio0'\n\
wireless.default_radio0.ssid='ImmortalWrt'\n\
wireless.@wifi-iface[1]='wifi-iface'\n\
wireless.@wifi-iface[1].disabled='0'\n";

struct Harness {
    root: PathBuf,
    /// 调用次数
    calls: usize,
}

impl Harness {
    fn run(script: &str, wireless: &str) -> Harness {
        let root = std::env::temp_dir().join(format!(
            "iwrt-overlay-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("calls")).unwrap();
        fs::create_dir_all(root.join("uci-defaults")).unwrap();
        fs::write(root.join("n"), "0").unwrap();
        fs::write(root.join("wireless"), wireless).unwrap();

        fs::write(root.join("bin/uci"), UCI_SHIM).unwrap();
        fs::write(root.join("bin/sed"), SED_SHIM).unwrap();
        chmod_x(&root.join("bin/uci"));
        chmod_x(&root.join("bin/sed"));

        // 目录布局照抄 /etc/uci-defaults：boot 是 cd 进去以后 `. ./文件名`
        fs::write(
            root.join("uci-defaults")
                .join(SCRIPT_REL_PATH.rsplit('/').next().unwrap()),
            script,
        )
        .unwrap();

        let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
        let out = Command::new("/bin/sh")
            .current_dir(root.join("uci-defaults"))
            // 与 /etc/init.d/boot 一致：子 shell 里 source，返回 0 才删文件
            .args([
                "-c",
                "( . \"./zzz-webbuilder\" ) && echo SOURCED_OK_AND_WOULD_RM",
            ])
            .env("PATH", &path)
            .env("IWRT_CALLS", root.join("calls"))
            .env("IWRT_CALLN", root.join("n"))
            .env("IWRT_WIRELESS", root.join("wireless"))
            .output()
            .expect("跑 dash 失败");
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(
            out.status.code() == Some(0) && stdout.contains("SOURCED_OK_AND_WOULD_RM"),
            "脚本必须返回 0（否则 uci-defaults 不会自删，每次开机重跑）：rc={:?} stdout={stdout} stderr={stderr}",
            out.status.code()
        );
        assert!(stderr.is_empty(), "脚本跑出了 stderr：{stderr}");

        let calls: usize = fs::read_to_string(root.join("n"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        Harness { root, calls }
    }

    /// 第 n 次调用的 argv（第 3 项是 batch 的 stdin）
    fn call(&self, n: usize) -> (Vec<String>, Option<String>) {
        let mut args = Vec::new();
        for i in 1.. {
            let p = self.root.join("calls").join(format!("{n}.{i}"));
            if !p.exists() {
                break;
            }
            args.push(fs::read_to_string(p).unwrap());
        }
        let stdin = fs::read_to_string(self.root.join("calls").join(format!("{n}.stdin"))).ok();
        (args, stdin)
    }

    fn argv(&self) -> Vec<Vec<String>> {
        (1..=self.calls).map(|n| self.call(n).0).collect()
    }

    /// 单条 `uci -q set path=value` 里的 `path=value`（不含 here-doc 里的行）
    fn sets(&self) -> Vec<String> {
        self.argv()
            .into_iter()
            .filter(|a| {
                a.first().map(String::as_str) == Some("-q")
                    && a.get(1).map(String::as_str) == Some("set")
            })
            .map(|a| a.get(2).cloned().unwrap_or_default())
            .collect()
    }

    /// here-doc 里 uci 真正收到的行，解析成 `path=value`（里面的值都是简单值，剥掉单引号即可）
    fn batch_values(&self) -> Vec<String> {
        (1..=self.calls)
            .filter_map(|n| self.call(n).1)
            .flat_map(|body| {
                body.lines()
                    .filter_map(|l| l.strip_prefix("set "))
                    .map(|l| {
                        let (path, v) = l.split_once('=').unwrap_or((l, ""));
                        format!("{path}={}", v.trim_matches('\''))
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// 所有赋值（单条 set + here-doc），value_of 就查这个
    fn assignments(&self) -> Vec<String> {
        let mut v = self.batch_values();
        v.extend(self.sets());
        v
    }

    /// 某个 path 的 value（要求恰好一条）
    fn value_of(&self, path: &str) -> String {
        let hit: Vec<String> = self
            .assignments()
            .into_iter()
            .filter(|s| s.starts_with(&format!("{path}=")))
            .map(|s| s[path.len() + 1..].to_string())
            .collect();
        assert_eq!(hit.len(), 1, "{path} 应有且只有一条赋值，实际 {hit:?}");
        hit.into_iter().next().unwrap()
    }

    fn drop(self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[cfg(unix)]
fn chmod_x(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(not(unix))]
fn chmod_x(_p: &Path) {}

/// 假 uci：argv 逐个存文件；`-q batch` 时把 stdin 也存下来；`show wireless` 回放预置内容
const UCI_SHIM: &str = r#"#!/bin/sh
n=$(cat "$IWRT_CALLN"); n=$((n + 1)); printf '%s' "$n" > "$IWRT_CALLN"
i=1
for a in "$@"; do printf '%s' "$a" > "$IWRT_CALLS/$n.$i"; i=$((i + 1)); done
if [ "$1" = "-q" ] && [ "$2" = "batch" ]; then cat > "$IWRT_CALLS/$n.stdin"; fi
if [ "$1" = "show" ] && [ "$2" = "wireless" ]; then cat "$IWRT_WIRELESS"; fi
exit 0
"#;

/// 假 sed：只记录参数。真 /etc/shadow 不能碰，录下来的表达式再用真 sed 跑一遍（见最后一条用例）
const SED_SHIM: &str = r#"#!/bin/sh
n=$(cat "$IWRT_CALLN"); n=$((n + 1)); printf '%s' "$n" > "$IWRT_CALLN"
i=1
for a in "$@"; do printf '%s' "$a" > "$IWRT_CALLS/$n.$i"; i=$((i + 1)); done
exit 0
"#;

/// 需求里那组配置：PPPoE + LAN 192.168.1.50 + 自定义主机名 + SSID/PSK + 关 IPv6
/// 口令里同时有 `$`、`'`、反引号、空格 —— 验收点 3/6 要求的就是这一类
fn spec_full() -> BuildSpec {
    BuildSpec {
        version: "24.10.7".into(),
        target: "ath79".into(),
        subtarget: "generic".into(),
        profile_key: "8dev_carambola2".into(),
        pppoe: Pppoe {
            enabled: true,
            username: "ppscre@yahoo.com".into(),
            password: "p$ss'w0rd `x".into(),
        },
        lan_ip: "192.168.1.50".into(),
        hostname: "wrt-node".into(),
        wifi: Wifi {
            ssid: "My AP's wifi".into(),
            key: "s3cr3t$k1`id`".into(),
        },
        root_password: "Adm$in'Pw".into(),
        ipv6: false,
        ..Default::default()
    }
}

#[test]
fn every_secret_arrives_byte_exact_after_shell_expansion() {
    let spec = spec_full();
    let h = Harness::run(
        &overlay::render(&spec, Some(HASH)).script,
        WIRELESS_2_SECTIONS,
    );

    // PPPoE：值原样到达 uci，$HOME/反引号/单引号一个都没被执行或吞掉
    assert_eq!(h.value_of("network.wan.username"), "ppscre@yahoo.com");
    assert_eq!(h.value_of("network.wan.password"), "p$ss'w0rd `x");
    assert_eq!(h.value_of("network.wan.proto"), "pppoe"); // 常量走 here-doc
                                                          // WiFi：SSID 与密钥同样逐字节
    assert_eq!(h.value_of("wireless.default_radio0.ssid"), "My AP's wifi");
    assert_eq!(h.value_of("wireless.default_radio0.key"), "s3cr3t$k1`id`");
    assert_eq!(h.value_of("wireless.default_radio0.encryption"), "psk2");
    // 主机名与 LAN IP 走 here-doc，也要落地
    assert_eq!(h.value_of("system.@system[0].hostname"), "wrt-node");
    assert_eq!(h.value_of("network.lan.ipaddr"), "192.168.1.50");
    // 关 IPv6：三条 dhcp + wan6 proto=none，且没有 delete
    assert_eq!(h.value_of("network.wan6.proto"), "none");
    assert_eq!(h.value_of("dhcp.lan.ra"), "disabled");
    assert!(
        h.sets().iter().all(|s| !s.contains("wan6.")),
        "不该删 wan6 section：{:?}",
        h.sets()
    );
    // 明文 root 口令不许出现在任何一条 uci 调用里
    for a in h.argv() {
        for arg in &a {
            assert!(
                !arg.contains("Adm$in'Pw"),
                "明文 root 口令漏进了调用：{arg}"
            );
        }
    }
    h.drop();
}

#[test]
fn heredoc_body_is_passed_verbatim_to_uci_batch() {
    let spec = spec_full();
    let h = Harness::run(
        &overlay::render(&spec, Some(HASH)).script,
        WIRELESS_2_SECTIONS,
    );
    let bodies: Vec<String> = (1..=h.calls).filter_map(|n| h.call(n).1).collect();
    assert_eq!(
        bodies.len(),
        4,
        "hostname / lan / pppoe.proto / ipv6 各一个 here-doc，实际 {bodies:?}"
    );
    assert_eq!(bodies[0], "set system.@system[0].hostname='wrt-node'\n");
    assert_eq!(bodies[1], "set network.lan.ipaddr='192.168.1.50'\n");
    assert_eq!(bodies[2], "set network.wan.proto='pppoe'\n");
    assert_eq!(
        bodies[3],
        "set dhcp.lan.ra='disabled'\nset dhcp.lan.dhcpv6='disabled'\nset dhcp.lan.ndp='disabled'\nset network.wan6.proto='none'\n"
    );
    // 用户原文一个都不在 here-doc 里（uci 会二次解引号，那里只能放简单值）
    for secret in ["ppscre", "p$ss", "s3cr3t", "My AP"] {
        assert!(
            bodies.iter().all(|b| !b.contains(secret)),
            "{secret} 不该出现在 here-doc：{bodies:?}"
        );
    }
    h.drop();
}

#[test]
fn wifi_enumeration_uses_real_uci_output_and_ignores_option_lines() {
    let mut spec = spec_full();
    spec.wifi.ssid = "OnlySSID".into();
    spec.wifi.key = "abcdefgh".into();
    let h = Harness::run(&overlay::render(&spec, None).script, WIRELESS_2_SECTIONS);

    // 两个 wifi-iface section：命名 section 与匿名 @wifi-iface[1] 都要改到
    for sec in ["default_radio0", "@wifi-iface[1]"] {
        assert_eq!(h.value_of(&format!("wireless.{sec}.ssid")), "OnlySSID");
        assert_eq!(h.value_of(&format!("wireless.{sec}.key")), "abcdefgh");
        assert_eq!(h.value_of(&format!("wireless.{sec}.encryption")), "psk2");
    }
    // 诱饵行 wireless.default_radio0.ssid='wifi-iface' 不能被当成 section
    assert!(
        h.sets().iter().all(|s| !s.contains("ssid.ssid")
            && !s.contains("device.ssid")
            && !s.contains("disabled.ssid")),
        "把选项行当 section 了：{:?}",
        h.sets()
    );
    // section 名要原样传给 uci（匿名 section 靠 @wifi-iface[N] 这种写法）
    assert!(
        h.sets()
            .iter()
            .any(|s| s.starts_with("wireless.@wifi-iface[1].ssid=")),
        "{:?}",
        h.sets()
    );
    h.drop();
}

#[test]
fn no_wifi_interfaces_is_a_noop_and_still_exits_zero() {
    let mut spec = spec_full();
    spec.wifi.ssid = "SomeSSID".into();
    spec.wifi.key = "abcdefgh".into();
    // 机型根本没有无线（或者 uci show wireless 失败）：整段是空操作，脚本仍返回 0
    let h = Harness::run(&overlay::render(&spec, None).script, "");
    assert!(
        h.sets().iter().all(|s| !s.contains("wireless.")),
        "不该有 wireless 调用：{:?}",
        h.sets()
    );
    h.drop();
}

#[test]
fn open_network_clears_encryption_and_skips_key() {
    let mut spec = spec_full();
    spec.wifi.ssid = "OpenNet".into();
    spec.wifi.key.clear();
    let h = Harness::run(&overlay::render(&spec, None).script, WIRELESS_2_SECTIONS);
    assert_eq!(h.value_of("wireless.default_radio0.encryption"), "none");
    assert!(
        h.sets()
            .iter()
            .all(|s| !s.ends_with("key=") && !s.contains(".key=")),
        "没填密码不该设 key：{:?}",
        h.sets()
    );
    h.drop();
}

#[test]
fn recorded_sed_expression_rewrites_only_the_root_password_field() {
    let spec = spec_full();
    let h = Harness::run(
        &overlay::render(&spec, Some(HASH)).script,
        WIRELESS_2_SECTIONS,
    );
    let sed = h
        .argv()
        .into_iter()
        .find(|a| a.first().map(String::as_str) == Some("-i"))
        .expect("root 口令应通过 sed -i 改 /etc/shadow");
    assert_eq!(
        sed.len(),
        3,
        "sed 参数应是 -i <表达式> <文件>，实际 {sed:?}"
    );
    assert_eq!(sed[2], "/etc/shadow");

    // 用真 sed 把录下来的表达式跑一遍：哈希必须正好落在第二个字段，其余字段不动
    let shadow = h.root.join("shadow");
    fs::write(
        &shadow,
        "root::0:0:99999:7:::\nbin:*:19632:0:99999:7:::\nnobody:*:19632:0:99999:7:::\n",
    )
    .unwrap();
    let real = if Path::new("/bin/sed").exists() {
        "/bin/sed"
    } else {
        "sed"
    };
    let out = Command::new(real)
        .args([&sed[0], &sed[1], shadow.to_str().unwrap()])
        .output()
        .expect("跑真 sed 失败");
    assert!(
        out.status.success(),
        "sed 失败：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let after = fs::read_to_string(&shadow).unwrap();
    assert_eq!(
        after,
        format!(
            "root:{HASH}:0:0:99999:7:::\nbin:*:19632:0:99999:7:::\nnobody:*:19632:0:99999:7:::\n"
        ),
        "shadow 改错了：{after}"
    );
    h.drop();
}

#[test]
fn minimal_spec_only_touches_lan_and_exits_zero() {
    let h = Harness::run(
        &overlay::render(&BuildSpec::default(), None).script,
        WIRELESS_2_SECTIONS,
    );
    // 只有 LAN 一条赋值（在 here-doc 里）+ 一次 commit，没有单条 set
    assert!(
        h.sets().is_empty(),
        "没填账号口令/SSID 就不该有单条 set：{:?}",
        h.sets()
    );
    assert_eq!(
        h.batch_values(),
        vec!["network.lan.ipaddr=192.168.1.1".to_string()]
    );
    let last = h.call(h.calls).0;
    assert_eq!(
        last,
        vec!["-q", "commit"],
        "最后一步应是 uci -q commit，实际 {last:?}"
    );
    h.drop();
}
