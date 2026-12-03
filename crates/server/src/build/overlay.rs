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

use crate::runner::{RunError, Runner};
use crate::spec::{sh_quote, BuildSpec, DEFAULT_LAN_IP};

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
/// - `uci_validate_text` 允许 ≥128 的字节，所以中文值（PPPoE 账号这类）没问题；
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
/// 前半段双引号里放路径（枚举段的 `$i` / `$s` / `$d` 要靠 shell 展开，所以用双引号），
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
    runner: &dyn Runner,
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

/// LAN IPv4 那一段：先探测机型自己的写法，再按同一种写法改地址，**掩码原样继承**。
///
/// 为什么不能只写一行 `uci set network.lan.ipaddr='x'`（这就是 x86/64 真机上那次"刷完 ping 不通"）：
///
/// 1. 出厂的 `/etc/config/network` 不在镜像里，是首次开机由 base-files 的 `config_generate`
///    按机型 `board.json` 现生成的。25.12（OpenWrt master 系）里静态地址是 **CIDR list**：
///    `add_list network.lan.ipaddr='192.168.1.1/24'`，**不写** `option netmask`；
///    24.10 及以前才是 `option ipaddr` + `option netmask`。
/// 2. uci 的 `set` 碰到 list 会把整个 list 换成单值 option（uci `list.c: uci_set()` →
///    `uci_alloc_option()`），`/24` 一起被丢掉。用 25.12.2 x86-64 镜像里解出来的目标机自己的
///    `/sbin/uci` 实测：`list ipaddr '192.168.1.1/24'` → `option ipaddr '192.168.1.50'`。
/// 3. netifd 的静态协议在"既没有 `option netmask`、地址串又没有 `/前缀`"时按 **/32** 配
///    （netifd `proto.c: proto_apply_static_ip_settings()` 里 `unsigned int netmask = 32;`），
///    br-lan 于是没有子网的直连路由 → 刷完 ping 不通、LuCI 打不开，LuCI 里子网掩码显示为空。
///
/// 所以运行时先探一下机型用的是哪种形态（有没有 `option netmask`），再按同一种形态写：
/// 老形态只换 ipaddr（`option netmask` 一个字都不动，出厂是 /16 也照原样）；
/// 新形态先 `delete` 再 `add_list` 带前缀的 CIDR，前缀从机型现值里读，脏值/读不到回落 24。
/// 不 sniff 版本号：形态差异在设备上用一条 `uci get` 就能分辨；按版本猜在 snapshot /
/// 新发行版上会猜错（24.10 与 25.12 之间这个形态就换过一次）。
///
/// 顺带把 `proto` 置 `static`：少数机型 lan 出厂是 `dhcp`，不置的话填的 LAN IP 根本不生效
/// （现象：刷完设备还是从上级 DHCP 拿地址，按填的地址访问连不上）。代价是这类机型刷完
/// LAN 口变成我们填的静态网段，接 LAN 的设备要跟着改网段 —— 有意为之。
fn lan_ip_block(ip: &str) -> String {
    debug_assert!(
        is_here_doc_safe(ip),
        "LAN IP 已由 spec::check() 校验过，不该走到这里还带怪字符：{ip:?}"
    );
    format!(
        "\n# LAN IPv4（出厂默认 {DEFAULT_LAN_IP}）\n\
         # 掩码必须跟着地址走：uci 的 set 会把 list 打平成单值 option，CIDR 里的 /前缀 会丢，\n\
         # 而 netifd 的静态协议在既没有 option netmask、地址又没有 /前缀 时按 /32 配\n\
         # → br-lan 没有子网路由，现象是刷完 ping 不通、LuCI 打不开、LuCI 里子网掩码是空的。\n\
         # 所以先看机型自己怎么写（有没有 option netmask），再照同一种写法改，掩码原样继承。\n\
         uci -q batch <<'{HERE}'\n\
         set network.lan.proto='static'\n\
         {HERE}\n\
         if uci -q get network.lan.netmask > /dev/null 2>&1; then\n\
         \t# 老形态（24.10 及以前）：掩码在 option netmask 里，只换地址就够\n\
         \tuci -q batch <<'{HERE}'\n\
         {}\n\
         {HERE}\n\
         else\n\
         \t# 新形态（25.12 / master）：地址是 CIDR list，必须带 /前缀，前缀沿用机型现值。\n\
         \t# 引号只交给 shell：uci 把 argv 里第一个 = 之后的内容原样当值，\n\
         \t# 写成 add_list \"path\"=\"'…'\" 会把单引号本身写进值里。\n\
         \tlan_cur=\"$(uci -q get network.lan.ipaddr)\"\n\
         \tlan_cur=\"${{lan_cur%% *}}\"\n\
         \tlan_pfx=\"${{lan_cur##*/}}\"\n\
         \tcase \"$lan_pfx\" in ''|*[!0-9]*) lan_pfx=24 ;; esac\n\
         \t[ \"$lan_pfx\" -ge 1 ] && [ \"$lan_pfx\" -le 32 ] || lan_pfx=24\n\
         \tuci -q delete network.lan.ipaddr\n\
         \tuci -q add_list \"network.lan.ipaddr\"'='{ip}/\"$lan_pfx\"\n\
         fi\n",
        batch_line("network.lan.ipaddr", ip)
    )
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
        push("lan_ip", lan_ip_block(lan));
    }

    // ---- PPPoE ----
    if spec.pppoe.enabled {
        // 用户名/口令是用户原文，一律走 uci_set_line（见那里的注释：here-doc 会被 uci 二次解析）
        //
        // 顺手清掉出厂 wan 里的静态地址残留：出厂 `wan` 是 static 的机型（x86 部分 profile、
        // 一些厂商定制机）切到 pppoe 后，那些 `ipaddr`/`netmask`/`gateway` 还挂在 section 上，
        // 现象是"拨号能上，但从这台设备访问局域网 / 路由行为怪"。出厂 wan 是 dhcp 时这三项
        // 根本不存在，`uci -q delete` 对不存在的 option 返回 1，但**不会中断同一个 batch 里
        // 后面的行**（实测 batch 整体退出码 0、后面的 set 照常生效），所以不需要 `if` 包；
        // 脚本末尾固定 `exit 0` 兜住退出码（uci-defaults 靠返回 0 才删掉自己）。
        // 本次不清 `wan` 的 `dns`：只有出厂 static 且写死 dns 的机型会受影响，遇到了再加一行。
        let lines = [
            batch_line("network.wan.proto", "pppoe"),
            "delete network.wan.ipaddr".to_string(),
            "delete network.wan.netmask".to_string(),
            "delete network.wan.gateway".to_string(),
        ];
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
                "\n# WAN 改为 PPPoE（账号口令用单条 uci set，避免 here-doc 被 uci 二次解引号；\n\
                 # 并清掉出厂 static wan 留下的地址/网关残留）\n\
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
    // 两层，缺一层都会出现"看着关了其实没关"（真机实测过只关掉那一档的形态）：
    // 1) uci 语义层：删掉出厂的 ip6assign / ula_prefix。netifd 靠这两样在 br-lan 上配
    //    ULA 地址并按 /60 往下发前缀（config_generate 给 lan 和 static 形态的 wan 都写
    //    ip6assign='60'）—— 光关 odhcpd 的 ra/dhcpv6/ndp 拦不住这个，这就是"LAN 上仍有
    //    前缀和地址"的来路。wan6 用 proto='none' 停用，section 不 del：有些机型 firewall
    //    zone 引用 wan6，删了 section 会让 firewall4 起不来（现象：刷完机 UI 能开但防火墙全瞎）。
    // 2) 设备层：每个 config device 段 option ipv6 '0'，netifd 据此把各网口的
    //    /proc/sys/net/ipv6/conf/<if>/disable_ipv6 写成 1（system-linux.c: system_set_disable_ipv6），
    //    连内核自动配的 link-local（fe80::…）都不会有。注意 ipv6 是 **device 段**的属性：
    //    写到 interface 段上 uci 照收、返回 0，但 netifd 的 interface 属性表里没有这一项，
    //    等于配置里躺一行没人读的东西（interface 段也没有 disabled，device 段那个叫 enabled）。
    // 机型可能有第二个 dhcp 段（br-guest 之类）、static 形态的 wan6，所以三段都是运行时枚举，
    // 不写死 lan/wan6。这套「`uci show` 回放 + `case` 匹配段类型名 + `case "$x" in *.*) continue`
    // 防误伤」的骨架来自早期无线段那次实测（写法依据留在 内部设计记录 04，无线功能本身已下线），
    // 这里的诱饵行回归用例见 tests/overlay_dash.rs。
    // 为什么不在这里 service network restart / odhcpd restart：本脚本是 /etc/init.d/boot
    // （START=10）里被 source 的，network（START=20）根本还没读配置 —— 重启只是白跑，
    // 还会把正在启动的引导流程绕进去；脚本末尾固定的 commit + exit 0 已经把持久化和自删都办了。
    // 「彻底」的边界：所有实际网口没有任何 IPv6 地址（含 link-local）、不收发 RA、不转发；
    // 内核协议栈仍在（lo 上的 ::1 保留）。不走内核 ipv6.disable=1 / sysctl.d：ImageBuilder
    // 改不了内核 .config，cmdline 写错机型直接起不来；sysctl.d 没人读且会被 netifd 复位。
    if !spec.ipv6 {
        push(
            "ipv6_off",
            format!(
                "\n# 禁用 IPv6（两层：uci 语义层 + 设备层；见 内部决策记录 05）\n\
                 # 1) 语义层：删 ula_prefix、wan6 置 none；再枚举所有 interface 删 ip6assign、\n\
                 #    置 delegate=0（不取上游前缀也不往下发），dhcpv6 形态的接口一律停用，\n\
                 #    所有 dhcp 段关 ra/dhcpv6/ndp（odhcpd 不发 RA、不分配 v6）。\n\
                 #    wan6 显式点名一行是防厂商把 wan6 写成 static；机型没有 wan6 时这行\n\
                 #    返回非 0，-q 吞掉消息、末尾 exit 0 兜住退出码。\n\
                 uci -q batch <<'{HERE}'\n\
                 delete network.globals.ula_prefix\n\
                 set network.wan6.proto='none'\n\
                 {HERE}\n\
                 uci -q show network 2>/dev/null | while IFS= read -r l; do\n\
                 \tcase \"$l\" in\n\
                 \t\tnetwork.*=\\'interface\\')\n\
                 \t\t\ti=${{l#network.}}; i=${{i%%=*}}\n\
                 \t\t\tcase \"$i\" in *.*) continue ;; esac\n\
                 \t\t\tuci -q delete \"network.$i.ip6assign\"\n\
                 \t\t\t{}\n\
                 \t\t\t;;\n\
                 \t\tnetwork.*.proto=\\'dhcpv6\\')\n\
                 \t\t\ti=${{l#network.}}; i=${{i%%.*}}\n\
                 \t\t\tcase \"$i\" in *.*) continue ;; esac\n\
                 \t\t\t{}\n\
                 \t\t\t;;\n\
                 \tesac\n\
                 done\n\
                 uci -q show dhcp 2>/dev/null | while IFS= read -r l; do\n\
                 \tcase \"$l\" in\n\
                 \t\tdhcp.*=\\'dhcp\\')\n\
                 \t\t\ts=${{l#dhcp.}}; s=${{s%%=*}}\n\
                 \t\t\tcase \"$s\" in *.*) continue ;; esac\n\
                 \t\t\t{}\n\
                 \t\t\t{}\n\
                 \t\t\t{}\n\
                 \t\t\t;;\n\
                 \tesac\n\
                 done\n\
                 # 2) 设备层：option ipv6 '0' 是 device 段的属性（写到 interface 段没人读），\n\
                 #    netifd 据此把每个网口的 disable_ipv6 写成 1，连 fe80:: 都不配；\n\
                 #    桥设置会下发到成员口（bridge_apply_settings），只写 br-lan 段就够。\n\
                 uci -q show network 2>/dev/null | while IFS= read -r l; do\n\
                 \tcase \"$l\" in\n\
                 \t\tnetwork.*=\\'device\\')\n\
                 \t\t\td=${{l#network.}}; d=${{d%%=*}}\n\
                 \t\t\tcase \"$d\" in *.*) continue ;; esac\n\
                 \t\t\t{}\n\
                 \t\t\t;;\n\
                 \tesac\n\
                 done\n",
                uci_set_line("network.$i.delegate", "0"),
                uci_set_line("network.$i.proto", "none"),
                uci_set_line("dhcp.$s.ra", "disabled"),
                uci_set_line("dhcp.$s.dhcpv6", "disabled"),
                uci_set_line("dhcp.$s.ndp", "disabled"),
                uci_set_line("network.$d.ipv6", "0"),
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
/// 按长度降序返回：两条口令撞车时（有人真会这么填，比如 root 与拨号用同一个词），长的先打码，
/// 否则 `***` 会打在短串上，把长串留一半在日志里。
pub fn secrets(spec: &BuildSpec) -> Vec<String> {
    let mut v: Vec<String> = [
        spec.root_password.clone(),
        spec.pppoe.password.clone(),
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
            root_password: "Adm$in'Pw".into(),
            ipv6: false,
            ..Default::default()
        }
    }

    const HASH: &str = "$6$rounds=656000$abcdefgh$X1y2Z3aB4cD5eF6gH7iJ8kL9mN0oP1qR2sT3uV4wX5yZ6aB7cD8eF9gH0iJ1kL2mN3oP4qR5sT6uV7wX8yZ9aB0cD1eF2gH3";

    /// here-doc 里允许出现的“无 =值”行：PPPoE 清出厂 static wan 残留那三条 + 禁 IPv6 删 ula_prefix。
    /// 列出来而不是“没值就放行”：否则将来误把一个拼错的行放进 here-doc 也会被放过。
    const BARE_BATCH_LINES: [&str; 4] = [
        "delete network.wan.ipaddr",
        "delete network.wan.netmask",
        "delete network.wan.gateway",
        "delete network.globals.ula_prefix",
    ];
    /// PPPoE 段里必须跟 proto 同一个 batch 的清残留行（BARE_BATCH_LINES 里属于 pppoe 的子集）
    const PPPOE_BARE_LINES: [&str; 3] = [
        "delete network.wan.ipaddr",
        "delete network.wan.netmask",
        "delete network.wan.gateway",
    ];

    /// 取包含 `needle` 那个 here-doc 的正文（不包含定界符本身）。
    fn here_doc_body(script: &str, needle: &str) -> Option<String> {
        let mut body = String::new();
        let mut in_here = false;
        for l in script.lines() {
            if l.trim_start().starts_with("uci -q batch <<'IWRT_UCI'") {
                in_here = true;
                body.clear();
                continue;
            }
            if l == HERE {
                in_here = false;
                if body.contains(needle) {
                    return Some(body);
                }
                continue;
            }
            if in_here {
                body.push_str(l);
                body.push('\n');
            }
        }
        None
    }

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
                "root_password"
            ]
        );
    }

    /// 无线配置已下线：不管 spec 怎么填，脚本里**一个字都不能提到 wireless**。
    /// 这条比"删掉那些用例"更有价值 —— 它是"后端确实不再注入无线"的可执行证据
    /// （机型侧的 uci mock 在 tests/overlay_dash.rs 里仍然喂着两个 wifi-iface section）。
    #[test]
    fn script_never_touches_wireless_anymore() {
        for spec in [
            full_spec(),
            BuildSpec::default(),
            BuildSpec {
                hostname: "ap-like-name".into(),
                ..Default::default()
            },
        ] {
            let s = render(&spec, Some(HASH)).script;
            assert!(!s.contains("wireless"), "脚本里出现了 wireless 调用：{s}");
            assert!(!s.to_lowercase().contains("wifi"), "脚本里出现了 wifi 字样：{s}");
        }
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
        // uci_set_line：路径段用双引号（枚举段要展开 $i/$s/$d），=值 用单引号，shell 会拼成一个 argv
        assert_eq!(
            uci_set_line("network.wan.password", "p$ss'w0rd`x"),
            r#"uci -q set "network.wan.password"'=p$ss'\''w0rd`x'"#
        );
        assert_eq!(
            uci_set_line("network.$i.delegate", "0"),
            r#"uci -q set "network.$i.delegate"'=0'"#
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
        // golden 里的 here-doc 只该有常量与已校验值；用户原文（PPPoE 账号与口令）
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
            let l = l.trim_start();
            match l.split_once("='") {
                Some((_, v)) => assert!(
                    is_here_doc_safe(v.strip_suffix('\'').unwrap_or(v)),
                    "here-doc 里出现了不安全值：{l}"
                ),
                // 没值的行（PPPoE 那三条 delete）只认白名单里的常量
                None => assert!(
                    BARE_BATCH_LINES.contains(&l),
                    "here-doc 里出现了意料外的无值行：{l}"
                ),
            }
        }
        for secret in [spec.pppoe.username.as_str(), "p$ss", "Adm$in"] {
            assert!(
                inside.iter().all(|l| !l.contains(secret)),
                "{secret} 不该出现在 here-doc 内"
            );
        }
        // 用户名与口令各占一条 uci set（不走 here-doc）
        for path in [
            "\"network.wan.username\"'=",
            "\"network.wan.password\"'=",
        ] {
            assert_eq!(o.script.matches(path).count(), 1, "应恰好一条 {path}");
        }
    }

    #[test]
    fn empty_options_are_dropped_whole() {
        // 只有 LAN IP（默认值）：其余整段不出现，而不是脚本里写 if
        let o = render(&BuildSpec::default(), None);
        for absent in [
            "pppoe",
            "sed -i",
            "hostname",
            "wan6",
            "ra=",
            "delete network.wan.ipaddr",
            "ip6assign",
            "ula_prefix",
            "disable",
        ] {
            assert!(
                !o.script.contains(absent),
                "未填的 {absent} 出现在了脚本里：\n{}",
                o.script
            );
        }
        assert!(o.script.contains("set network.lan.ipaddr='192.168.1.1'"));
        assert_eq!(o.sections, vec!["lan_ip"]);
        assert!(o.warnings.is_empty());
        // 「保留 IPv6」是默认（ipv6: true）：不该出现任何禁 IPv6 语句 ——
        // 「默认不碰官方配置」这条由这里守着
        assert!(!o.script.contains("dhcpv6"));
        assert!(!o.sections.contains(&"ipv6_off"));
    }

    /// 真机 bug 回归（x86/64 刷完 ping 不通）：25.12 出厂 lan 是 `list ipaddr 'ip/24'`、
    /// 没有 option netmask；只写一行 `set network.lan.ipaddr` 会把 list 打平成单值 option，
    /// /24 跟着没，netifd 就按 /32 配。所以这一段必须按机型形态写、把掩码带着走。
    #[test]
    fn lan_block_inherits_the_firmware_netmask_instead_of_dropping_it() {
        for ip in [DEFAULT_LAN_IP, "192.168.9.1"] {
            let spec = BuildSpec {
                lan_ip: ip.into(),
                ..Default::default()
            };
            let s = render(&spec, None).script;
            // 填了 LAN IP 就是静态：出厂 lan 是 dhcp 的机型上不置 static 等于没填
            assert!(s.contains("set network.lan.proto='static'"), "{s}");
            // 分辨形态看“有没有 option netmask”，不看版本号（24.10→25.12 这个形态就换过一次）
            assert!(
                s.contains("if uci -q get network.lan.netmask > /dev/null 2>&1; then"),
                "{s}"
            );
            // 新形态：先删 list 再 add_list 带前缀的 CIDR，前缀沿用机型现值
            assert!(s.contains("uci -q delete network.lan.ipaddr"), "{s}");
            assert!(
                s.contains(&format!(
                    r#"uci -q add_list "network.lan.ipaddr"'='{ip}/"$lan_pfx""#
                )),
                "拼 CIDR 必须是三段拼接（引号只给 shell，uci 收到的 argv 不带引号），实际：{s}"
            );
            // 前缀是从设备自配置里读的，必须净化：非数字、越界一律回落 24
            assert!(
                s.contains(r#"case "$lan_pfx" in ''|*[!0-9]*) lan_pfx=24 ;; esac"#),
                "{s}"
            );
            assert!(
                s.contains(r#"[ "$lan_pfx" -ge 1 ] && [ "$lan_pfx" -le 32 ] || lan_pfx=24"#),
                "{s}"
            );
            // 老形态那句 set 只允许出现一次（只换地址，option netmask 一子不动）
            assert_eq!(
                s.matches("set network.lan.ipaddr").count(),
                1,
                "只该在老形态分支里换一次地址：{s}"
            );
            // 旧的那个形态：`uci -q set network.lan.ipaddr=…` 单行（掩码没人管）不能回来
            assert!(!s.contains("uci -q set network.lan.ipaddr"), "{s}");
            // 把引号写进值的错写法（实测得到 list ipaddr ''\''…'\'''）不能回来
            assert!(!s.contains(r#"network.lan.ipaddr"=""#), "{s}");
        }
    }

    /// 出厂 wan 是 static 的机型切 pppoe 后，残留的 ipaddr/netmask/gateway 还挂在 section 上，
    /// 现象是“拨号能上，但从这台设备访问局域网 / 路由行为怪”，所以要跟 proto 在同一个 batch 里清掉。
    #[test]
    fn pppoe_block_clears_static_wan_leftovers() {
        let o = render(&full_spec(), Some(HASH));
        let body = here_doc_body(&o.script, "set network.wan.proto='pppoe'")
            .expect("PPPoE 那个 batch 段不见了");
        for d in PPPOE_BARE_LINES {
            assert!(body.contains(d), "{d} 应与 proto 同一个 batch：{body}");
        }
        // 只清点名的三项：dns 本次不动（没真测过写死 dns 的机型，不在本次范围）
        assert!(!body.contains("delete network.wan.dns"), "{body}");
    }

    #[test]
    fn ipv6_off_keeps_wan6_section_and_writes_both_layers() {
        let s = BuildSpec {
            ipv6: false,
            ..Default::default()
        };
        let o = render(&s, None);
        // 语义层：wan6 显式点名置 none（覆盖厂商把 wan6 写成 static 的机器），
        // 出厂 ula_prefix 删掉（netifd 靠它在 br-lan 配 ULA 并按 /60 下发前缀）
        assert!(o.script.contains("set network.wan6.proto='none'"));
        assert!(o.script.contains("delete network.globals.ula_prefix"));
        for forbidden in ["del network.wan6", "delete network.wan6"] {
            assert!(
                !o.script.contains(forbidden),
                "删 wan6 section 会让引用它的 firewall zone 报错：{forbidden}"
            );
        }
        // interface 枚举：删 ip6assign、delegate=0；dhcpv6 形态的接口一律停用
        assert!(o.script.contains(r#"uci -q delete "network.$i.ip6assign""#));
        assert!(o.script.contains(r#"uci -q set "network.$i.delegate"'=0'"#));
        assert!(o.script.contains(r#"uci -q set "network.$i.proto"'=none'"#));
        // dhcp 枚举：机型可能有第二个段（br-guest 之类），不写死 lan
        assert!(o.script.contains(r#"uci -q set "dhcp.$s.ra"'=disabled'"#));
        assert!(o.script.contains(r#"uci -q set "dhcp.$s.dhcpv6"'=disabled'"#));
        assert!(o.script.contains(r#"uci -q set "dhcp.$s.ndp"'=disabled'"#));
        // 设备层：ipv6='0' 只有写在 device 段 netifd 才会把 disable_ipv6 写成 1；
        // 连 link-local（fe80::）都不会有。interface 段上的 ipv6/disabled 是无效写法，不许回来。
        assert!(o.script.contains(r#"uci -q set "network.$d.ipv6"'=0'"#));
        for forbidden in ["network.lan.ipv6", "network.wan.ipv6", "network.wan6.disabled"] {
            assert!(
                !o.script.contains(forbidden),
                "{forbidden} 是 interface 段上的无效写法（uci 收、netifd 不读）：\n{}",
                o.script
            );
        }
        // 不重启服务：脚本被 boot（START=10）source，network（START=20）还没读配置
        assert!(
            !o.script.contains("restart"),
            "uci-defaults 里不该 restart 服务：\n{}",
            o.script
        );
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
        let list = secrets(&s);
        assert_eq!(
            list,
            vec!["Adm$in'Pw", "same"],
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

    /// PPPoE 且「保留 IPv6」要提醒一件事：wan6 默认绑 @wan，拨号后多半拿不到 IPv6 前缀。
    /// （full_spec 关掉 IPv6，所以不报这一条 —— 只有 ipv6: true 时才有。）
    #[test]
    fn pppoe_with_ipv6_is_the_only_overlay_warning_left() {
        let base = full_spec();
        assert_eq!(render(&base, Some(HASH)).warnings, Vec::<OverlayWarning>::new());

        let mut s2 = full_spec();
        s2.ipv6 = true;
        assert_eq!(render(&s2, Some(HASH)).warnings, vec![OverlayWarning::PppoeKeepsIpv6]);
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
        // （LAN 老形态分支里那个 batch 缩进在 if 里，以 trim_start 比对）
        let open = o
            .script
            .lines()
            .filter(|l| l.trim_start().starts_with("uci -q batch <<'IWRT_UCI'"))
            .count();
        let bare = o
            .script
            .lines()
            .filter(|l| l.contains("<<IWRT_UCI") && !l.contains("<<'IWRT_UCI'"))
            .count();
        assert!(open >= 3, "应有多个 here-doc，实际 {open}");
        assert_eq!(bare, 0);
        // 定界符行数是成对的（终止符固定在第 0 列，否则 shell 会把后面整段当正文）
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
