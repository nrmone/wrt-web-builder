//! 把生成的 uci-defaults 脚本**真的在 POSIX shell 下跑一遍**。
//!
//! 为什么要跑而不是只比字符串：这个脚本的正确性全在引号上，而"引号写错了"的表现是
//! 构建全程绿、固件正常产出、刷进设备后 PPPoE 拨不上 / LAN 地址不对 —— 属于最难查的一类。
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

use wrt_web_builder::build::overlay::{self, SCRIPT_REL_PATH};
use wrt_web_builder::spec::{BuildSpec, Pppoe};

const HASH: &str = "$6$rounds=656000$SALT$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.";

/// 真实 `uci show wireless` 的样子（carambola2 这类单 radio 机型 + 一个匿名 section + 一个诱饵行）。
/// 无线配置已下线，这份样本**故意继续喂着**：脚本要是哪天又冒出 wireless 调用，
/// `no_wireless_calls_even_when_the_device_has_wifi_sections` 会立刻红。
const WIRELESS_2_SECTIONS: &str = "wireless.default_radio0='wifi-iface'\n\
wireless.default_radio0.device='radio0'\n\
wireless.default_radio0.ssid='ImmortalWrt'\n\
wireless.@wifi-iface[1]='wifi-iface'\n\
wireless.@wifi-iface[1].disabled='0'\n";

/// 出厂 network/dhcp 形态样本，`path=value` 一行一条；假 uci 的 `get` 按它回话，
/// 样本里没有的 path 返回码 1（与真 uci 一致）—— LAN 那一段就是靠这个分辨机型的写法。
/// `show network` / `show dhcp` 按同样的行回放，但把值包上单引号（真 `uci show` 就是这么打印的），
/// 禁 IPv6 的三段枚举就是靠 `case "$l" in xxx.*=\'kind\')` 匹配这个形态。
/// 24.10 及以前：掩码在独立的 option netmask 里。按真实出厂形态补齐：
/// lan 带 ip6assign='60'、globals 带随机 ula_prefix、wan6 是 dhcpv6、两个 device 段、
/// 两个 dhcp 段（br-guest 这类第二段的形态），外加三条「诱饵行」——
/// 选项行的值恰好等于段类型名（`network.wan.ip6assign_decoy='interface'` 这种），
/// 枚举若不设 `case "$i" in *.*) continue ;; esac` 防误伤就会把它们当 section。
const FW_24_10: &str = concat!(
    "network.loopback=interface\n",
    "network.loopback.device=lo\n",
    "network.loopback.proto=static\n",
    "network.loopback.ipaddr=127.0.0.1\n",
    "network.loopback.netmask=255.0.0.0\n",
    "network.globals=globals\n",
    "network.globals.ula_prefix=fd12:3456:7890::/48\n",
    "network.@device[0]=device\n",
    "network.@device[0].name=br-lan\n",
    "network.@device[0].type=bridge\n",
    "network.@device[0].decoy=device\n",
    "network.@device[1]=device\n",
    "network.@device[1].name=eth0.2\n",
    "network.lan=interface\n",
    "network.lan.device=br-lan\n",
    "network.lan.proto=static\n",
    "network.lan.ipaddr=192.168.1.1\n",
    "network.lan.netmask=255.255.255.0\n",
    "network.lan.ip6assign=60\n",
    "network.wan=interface\n",
    "network.wan.device=eth0.2\n",
    "network.wan.proto=dhcp\n",
    "network.wan.ip6assign=60\n",
    "network.wan.ip6assign_decoy=interface\n",
    "network.wan6=interface\n",
    "network.wan6.proto=dhcpv6\n",
    "dhcp.lan=dhcp\n",
    "dhcp.lan.interface=lan\n",
    "dhcp.lan.ra=server\n",
    "dhcp.lan.dhcpv6=server\n",
    "dhcp.lan.ndp=relay\n",
    "dhcp.lan.decoy=dhcp\n",
    "dhcp.guest=dhcp\n",
    "dhcp.guest.interface=br-guest\n",
    "dhcp.guest.ra=server\n",
);
/// 25.12 / master：地址是 CIDR list，**没有** option netmask（真机那次故障的机型）。
const FW_25_12_PFX22: &str = concat!(
    "network.loopback=interface\n",
    "network.loopback.device=lo\n",
    "network.loopback.proto=static\n",
    "network.loopback.ipaddr=127.0.0.1/8\n",
    "network.globals=globals\n",
    "network.globals.ula_prefix=fd3a:b0:cc::/48\n",
    "network.@device[0]=device\n",
    "network.@device[0].name=br-lan\n",
    "network.@device[0].type=bridge\n",
    "network.lan=interface\n",
    "network.lan.device=br-lan\n",
    "network.lan.proto=static\n",
    "network.lan.ipaddr=192.168.100.1/22\n",
    "network.lan.ip6assign=60\n",
    "network.wan=interface\n",
    "network.wan.proto=dhcp\n",
    "network.wan6=interface\n",
    "network.wan6.proto=dhcpv6\n",
    "dhcp.lan=dhcp\n",
    "dhcp.lan.interface=lan\n",
    "dhcp.lan.ra=server\n",
);
/// 出厂 lan 是 dhcp：既没 netmask 也没 ipaddr（前缀只能回落 24）。
const FW_LAN_DHCP: &str = concat!(
    "network.lan=interface\n",
    "network.lan.device=br-lan\n",
    "network.lan.proto=dhcp\n",
    "network.wan=interface\n",
    "network.wan.proto=dhcp\n",
    "dhcp.lan=dhcp\n",
    "dhcp.lan.interface=lan\n",
);

struct Harness {
    root: PathBuf,
    /// 调用次数
    calls: usize,
}

impl Harness {
    fn run(script: &str, wireless: &str) -> Harness {
        // 默认按 24.10 那种“掩码在 option netmask 里”的机型跑
        Harness::run_with_firmware(script, wireless, FW_24_10)
    }

    fn run_with_firmware(script: &str, wireless: &str, firmware: &str) -> Harness {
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
        fs::write(root.join("firmware"), firmware).unwrap();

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
            .env("IWRT_FIRMWARE", root.join("firmware"))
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

    /// 每个 here-doc 的正文（uci 实际收到的行）
    fn bodies(&self) -> Vec<String> {
        (1..=self.calls).filter_map(|n| self.call(n).1).collect()
    }

    /// 是否存在某次调用，argv 逐项等于给定内容（逐字节比，不看引号）
    fn has_call(&self, argv: &[&str]) -> bool {
        self.argv()
            .iter()
            .any(|a| a.iter().map(String::as_str).eq(argv.iter().copied()))
    }

    /// 包含 `needle` 行的那个 here-doc 正文
    fn body_with(&self, needle: &str) -> Option<String> {
        self.bodies().into_iter().find(|b| b.contains(needle))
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

    /// 某个 path 的全部赋值（值列表；同一 path 被写两次同值时用它，不报"应有且只有一条"）
    fn values_of(&self, path: &str) -> Vec<String> {
        self.assignments()
            .into_iter()
            .filter(|s| s.starts_with(&format!("{path}=")))
            .map(|s| s[path.len() + 1..].to_string())
            .collect()
    }

    /// 有没有哪次调用「删掉某个 section 本身」（`uci delete network.wan6`，
    /// 不是删 section 里的 option）—— 删 wan6 section 会让引用它的 firewall zone 报错
    fn deletes_section(&self, ptr: &str) -> bool {
        self.argv().iter().any(|a| {
            a.len() == 3 && a[0] == "-q" && a[1] == "delete" && a[2] == ptr
        }) || self
            .bodies()
            .iter()
            .any(|b| b.lines().any(|l| l == format!("delete {ptr}")))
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

/// 假 uci：argv 逐个存文件；`-q batch` 时把 stdin 也存下来；
/// `show wireless` 回放预置内容；`-q show network` / `-q show dhcp`（禁 IPv6 的三段枚举用）
/// 按 IWRT_FIRMWARE 样本对应前缀的行回放，值按真 `uci show` 的形态包上单引号；
/// `get <path>` 按 IWRT_FIRMWARE 样本回话（没这个 path 就退 1）—— 脚本里那个
/// `uci -q get network.lan.netmask` 探测就是靠它的返回码选分支的。
const UCI_SHIM: &str = r#"#!/bin/sh
n=$(cat "$IWRT_CALLN"); n=$((n + 1)); printf '%s' "$n" > "$IWRT_CALLN"
i=1
for a in "$@"; do printf '%s' "$a" > "$IWRT_CALLS/$n.$i"; i=$((i + 1)); done
if [ "$1" = "-q" ] && [ "$2" = "batch" ]; then cat > "$IWRT_CALLS/$n.stdin"; fi
# show：禁 IPv6 的枚举用 `-q show network|dhcp`；wireless 仍照回放，
# 但只当诱饵用 —— 无线配置已下线，脚本要是发了 `uci show wireless` 就会被抓住（见反向断言那条）。
# 样本按 path=value 存，真 uci show 打印时给值包单引号，这里照做（枚举的 case 靠引号形态匹配）。
fw_show() {
	while IFS= read -r line; do
		case "$line" in
			"$1".*) printf "%s='%s'\n" "${line%%=*}" "${line#*=}" ;;
		esac
	done < "$IWRT_FIRMWARE"
}
show=""
if [ "$1" = "show" ]; then show="$2"; fi
if [ "$1" = "-q" ] && [ "$2" = "show" ]; then show="$3"; fi
case "$show" in
	wireless) cat "$IWRT_WIRELESS" ;;
	network) fw_show network ;;
	dhcp) fw_show dhcp ;;
esac
if [ "$2" = "get" ]; then
	while IFS= read -r line; do
		case "$line" in
			"$3="*) printf '%s\n' "${line#*=}"; exit 0 ;;
		esac
	done < "$IWRT_FIRMWARE"
	exit 1
fi
exit 0
"#;

/// 假 sed：只记录参数。真 /etc/shadow 不能碰，录下来的表达式再用真 sed 跑一遍（见最后一条用例）
const SED_SHIM: &str = r#"#!/bin/sh
n=$(cat "$IWRT_CALLN"); n=$((n + 1)); printf '%s' "$n" > "$IWRT_CALLN"
i=1
for a in "$@"; do printf '%s' "$a" > "$IWRT_CALLS/$n.$i"; i=$((i + 1)); done
exit 0
"#;

/// 需求里那组配置：PPPoE + LAN 192.168.1.50 + 自定义主机名 + 关 IPv6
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
    // 主机名与 LAN IP 走 here-doc，也要落地
    assert_eq!(h.value_of("system.@system[0].hostname"), "wrt-node");
    assert_eq!(h.value_of("network.lan.ipaddr"), "192.168.1.50");
    // 禁 IPv6：wan6 的每次赋值都必须是 none（here-doc 点名一次；假 `uci show` 不模拟
    // staged 值，枚举对样本里的 dhcpv6 还会再命中一次。真 uci 里 batch 的值先落地，
    // 后一轮 show 已看不到 dhcpv6，所以真机上只会写一次）
    let wan6 = h.values_of("network.wan6.proto");
    assert!(
        !wan6.is_empty() && wan6.iter().all(|v| v == "none"),
        "wan6 每次赋值都得是 none：{wan6:?}"
    );
    assert_eq!(h.value_of("dhcp.lan.ra"), "disabled");
    // section 本身绝不被删（firewall zone 引用 wan6）
    assert!(!h.deletes_section("network.wan6"), "删了 wan6 section：{:?}", h.argv());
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
    let bodies: Vec<String> = h.bodies();
    assert_eq!(
        bodies.len(),
        5,
        "hostname / lan.proto / lan.ipaddr（老形态分支）/ pppoe.proto / ipv6 各一个 here-doc，实际 {bodies:?}"
    );
    assert_eq!(bodies[0], "set system.@system[0].hostname='wrt-node'\n");
    assert_eq!(bodies[1], "set network.lan.proto='static'\n");
    assert_eq!(bodies[2], "set network.lan.ipaddr='192.168.1.50'\n");
    assert_eq!(
        bodies[3],
        "set network.wan.proto='pppoe'\ndelete network.wan.ipaddr\ndelete network.wan.netmask\ndelete network.wan.gateway\n"
    );
    assert_eq!(
        bodies[4],
        "delete network.globals.ula_prefix\nset network.wan6.proto='none'\n"
    );
    // 用户原文一个都不在 here-doc 里（uci 会二次解引号，那里只能放简单值）
    for secret in ["ppscre", "p$ss", "Adm$in"] {
        assert!(
            bodies.iter().all(|b| !b.contains(secret)),
            "{secret} 不该出现在 here-doc：{bodies:?}"
        );
    }
    h.drop();
}

/// 无线配置下线的**可执行证据**：假 uci 照样回放出两个 `wifi-iface` section（机型上确实有无线），
/// 但生成的脚本里既没有任何 `wireless.` 调用、连 `show wireless` 都不该发一次。
/// 比"把当年的用例删掉"有价值得多 —— 删掉用例只能证明"代码里没写"，这条能证明"跑起来也没动无线"。
#[test]
fn no_wireless_calls_even_when_the_device_has_wifi_sections() {
    let spec = spec_full();
    let script = overlay::render(&spec, Some(HASH)).script;
    assert!(
        !script.contains("wireless") && !script.to_lowercase().contains("wifi"),
        "脚本里出现了无线相关字样：{script}"
    );

    let h = Harness::run(&script, WIRELESS_2_SECTIONS);
    assert!(
        h.sets().iter().all(|s| !s.contains("wireless.")),
        "不该有 wireless 写：{:?}",
        h.sets()
    );
    assert!(
        h.bodies().iter().all(|b| !b.contains("wireless.")),
        "here-doc 里不该有 wireless：{:?}",
        h.bodies()
    );
    // 连枚举都不该发起：没有任何一次 `uci show wireless`
    assert!(
        h.argv().iter().all(|a| !a.iter().any(|x| x == "wireless")),
        "不该向 uci 问过 wireless：{:?}",
        h.argv()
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
    // 只有 LAN 两条赋值（都在 here-doc 里）+ 一次 commit，没有单条 set
    assert!(
        h.sets().is_empty(),
        "没填账号口令就不该有单条 set：{:?}",
        h.sets()
    );
    assert_eq!(
        h.batch_values(),
        vec![
            "network.lan.proto=static".to_string(),
            "network.lan.ipaddr=192.168.1.1".to_string()
        ]
    );
    let last = h.call(h.calls).0;
    assert_eq!(
        last,
        vec!["-q", "commit"],
        "最后一步应是 uci -q commit，实际 {last:?}"
    );
    h.drop();
}

/// 24.10 及以前的机型：掩码在独立的 `option netmask` 里。
/// 只换地址，掩码一个字都不动（出厂是 /16 也照原样），也不能冒出 delete/add_list。
#[test]
fn lan_ip_on_old_style_firmware_only_changes_the_address() {
    let spec = BuildSpec {
        lan_ip: "192.168.9.1".into(),
        ..Default::default()
    };
    let h = Harness::run_with_firmware(&overlay::render(&spec, None).script, "", FW_24_10);

    // 分支是靠"有没有 option netmask"选的，不是靠版本号
    assert!(
        h.has_call(&["-q", "get", "network.lan.netmask"]),
        "应先探一下机型写法：{:?}",
        h.argv()
    );
    assert!(
        h.body_with("set network.lan.proto='static'").is_some(),
        "填了 LAN IP 就要置 static：{:?}",
        h.bodies()
    );
    assert_eq!(
        h.body_with("set network.lan.ipaddr=").expect("老形态应走 here-doc 换地址"),
        "set network.lan.ipaddr='192.168.9.1'\n"
    );
    assert!(
        !h.has_call(&["-q", "delete", "network.lan.ipaddr"]),
        "老形态不该动 list：{:?}",
        h.argv()
    );
    assert!(
        h.argv().iter().all(|a| a.get(1).map(String::as_str) != Some("add_list")),
        "老形态不该拼 CIDR：{:?}",
        h.argv()
    );
    h.drop();
}

/// 25.12 / master 的机型：地址是 CIDR list（`192.168.100.1/22`），没有 option netmask。
/// 必须 delete 掉旧 list 再 add_list 带前缀的新值，且前缀沿用机型的 /22（不是硬写 /24）。
/// argv 逐字节断言：写成 `add_list "path"="'…'"` 的话单引号会被 uci 当值的一部分。
#[test]
fn lan_ip_on_cidr_firmware_keeps_the_prefix_and_passes_clean_argv() {
    let spec = BuildSpec {
        lan_ip: "192.168.9.1".into(),
        ..Default::default()
    };
    let h = Harness::run_with_firmware(&overlay::render(&spec, None).script, "", FW_25_12_PFX22);

    assert!(
        h.has_call(&["-q", "delete", "network.lan.ipaddr"]),
        "CIDR 形态要先删掉旧 list：{:?}",
        h.argv()
    );
    assert!(
        h.has_call(&["-q", "add_list", "network.lan.ipaddr=192.168.9.1/22"]),
        "前缀必须继承机型的 /22，且 argv 里不带引号：{:?}",
        h.argv()
    );
    assert!(
        h.body_with("set network.lan.proto='static'").is_some(),
        "{:?}",
        h.bodies()
    );
    assert!(
        h.bodies().iter().all(|b| !b.contains("network.lan.ipaddr")),
        "CIDR 形态不该再用 here-doc 写地址（会把 list 打平、前缀丢失）：{:?}",
        h.bodies()
    );
    h.drop();
}

/// 出厂 lan 是 dhcp 的机型：没 netmask 也没 ipaddr，前缀回落 24；
/// 同时必须把 proto 置 static —— 否则"填了 LAN IP"在这类机型上等于没填。
#[test]
fn lan_ip_on_dhcp_lan_firmware_falls_back_to_24_and_forces_static() {
    let spec = BuildSpec {
        lan_ip: "192.168.9.1".into(),
        ..Default::default()
    };
    let h = Harness::run_with_firmware(&overlay::render(&spec, None).script, "", FW_LAN_DHCP);

    assert!(
        h.has_call(&["-q", "add_list", "network.lan.ipaddr=192.168.9.1/24"]),
        "读不到前缀要回落 /24：{:?}",
        h.argv()
    );
    assert!(
        h.body_with("set network.lan.proto='static'").is_some(),
        "lan 出厂 dhcp 时必须置 static，否则填的 IP 不生效：{:?}",
        h.bodies()
    );
    h.drop();
}

/// 「保留 IPv6」关掉 = 两层彻底禁用（真机实测：只写 dhcp 三行 + wan6.proto=none 是关不彻底的，
/// netifd 靠出厂的 ip6assign + ula_prefix 照样在 br-lan 配 ULA、发前缀）。
/// 按 FW_24_10 的真实出厂形态跑：每个 interface 段删 ip6assign + delegate=0、
/// dhcpv6 形态的接口一律 proto=none、每个 dhcp 段关 ra/dhcpv6/ndp、
/// 每个 device 段 ipv6=0（连 link-local 都不配）；section 不删；诱饵行不被当 section。
#[test]
fn ipv6_off_reaches_every_section_and_keeps_the_wan6_section() {
    let h = Harness::run(&overlay::render(&spec_full(), None).script, WIRELESS_2_SECTIONS);

    // ---- 语义层：here-doc 点名 ula_prefix 与 wan6 ----
    let body = h
        .body_with("set network.wan6.proto='none'")
        .expect("wan6 必须被显式点名（防厂商把 wan6 写成 static）");
    assert!(
        body.contains("delete network.globals.ula_prefix"),
        "出厂 ula_prefix 要删掉，否则 12_network-generate-ula 生成的随机前缀照用：{body}"
    );
    // wan6 的每次赋值都是 none（真 uci 里枚举不会二次命中，见上面用例的注释）
    let wan6 = h.values_of("network.wan6.proto");
    assert!(
        !wan6.is_empty() && wan6.iter().all(|v| v == "none"),
        "{wan6:?}"
    );
    // 但 section 本身不许删
    assert!(
        !h.deletes_section("network.wan6"),
        "删 wan6 section 会让引用它的 firewall zone 起不来：{:?}",
        h.argv()
    );

    // ---- interface 枚举：不写死 lan/wan6，样本里的四个段都要动到 ----
    for i in ["lan", "wan", "wan6", "loopback"] {
        assert!(
            h.has_call(&["-q", "delete", &format!("network.{i}.ip6assign")]),
            "每个 interface 段都要删 ip6assign（config_generate 给 lan 和 static 形态的 wan 都写）：{:?}",
            h.argv()
        );
        assert!(
            h.has_call(&["-q", "set", &format!("network.{i}.delegate=0")]),
            "{i} 应 delegate=0（不取上游前缀也不往下发）：{:?}",
            h.argv()
        );
    }

    // ---- dhcp 枚举：机型可能有第二个段（样本里 lan + guest） ----
    for s in ["lan", "guest"] {
        for k in ["ra", "dhcpv6", "ndp"] {
            assert!(
                h.has_call(&["-q", "set", &format!("dhcp.{s}.{k}=disabled")]),
                "dhcp.{s}.{k} 应 disabled：{:?}",
                h.argv()
            );
        }
    }

    // ---- 设备层：每个 device 段 ipv6=0（interface 段上的 ipv6/disabled 是无效写法） ----
    for d in ["@device[0]", "@device[1]"] {
        assert!(
            h.has_call(&["-q", "set", &format!("network.{d}.ipv6=0")]),
            "每个 config device 段都要 ipv6=0（netifd 据此写 disable_ipv6，连 fe80:: 都不配）：{:?}",
            h.argv()
        );
    }
    for wrong in [
        "network.lan.ipv6=0",
        "network.wan.ipv6=0",
        "network.wan6.disabled=1",
    ] {
        assert!(
            h.argv().iter().all(|a| !a.iter().any(|x| x == wrong)),
            "{wrong} 是 interface 段上的无效写法（uci 照收、netifd 的属性表里没有）：{:?}",
            h.argv()
        );
    }

    // ---- 诱饵行：值等于段类型名的选项行不能被当 section（防误伤的 `case "$i" in *.*)` ） ----
    for junk in [
        "ip6assign_decoy.ip6assign",
        "ip6assign_decoy.delegate",
        "@device[0].decoy.ipv6",
        "lan.decoy.ra",
    ] {
        assert!(
            h.argv().iter().all(|a| !a.iter().any(|x| x.contains(junk))),
            "把选项行当 section 了（{junk}）：{:?}",
            h.argv()
        );
    }
    h.drop();
}

/// 「保留 IPv6」（默认，ipv6: true）= 官方配置一个字都不碰：三段枚举根本不在脚本里，
/// 假 uci 不会收到任何 show network/dhcp，也不会收到任何 ipv6 相关的写。
/// 「默认不碰官方配置」这条由这里守住。
#[test]
fn keeping_ipv6_by_default_issues_no_ipv6_or_show_network_calls() {
    let h = Harness::run(
        &overlay::render(&BuildSpec::default(), None).script,
        WIRELESS_2_SECTIONS,
    );
    assert!(
        h.argv()
            .iter()
            .all(|a| !(a.len() == 3 && a[0] == "-q" && a[1] == "show" && matches!(a[2].as_str(), "network" | "dhcp"))),
        "保留 IPv6 时不该有 show network/dhcp 枚举：{:?}",
        h.argv()
    );
    assert!(
        h.argv().iter().all(|a| !a.iter().any(|x| x.contains("ip6assign")
            || x.contains("ula_prefix")
            || x.contains("delegate")
            || x.contains(".ipv6"))),
        "保留 IPv6 时不该有任何 ipv6 相关写：{:?}",
        h.argv()
    );
    assert!(
        h.bodies().iter().all(|b| !b.contains("wan6")),
        "{:?}",
        h.bodies()
    );
    h.drop();
}
