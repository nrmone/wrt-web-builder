//! 常用包清单的归一化：切分 → 校验 → 小写 → 去重 → 分层排序（plans/feat-common-packages §2）。
//!
//! 这里只有**纯函数**，没有任何 IO 与 SQL：`.env`（`config.rs`）、`settings` 表
//! （`settings.rs`）、接口回显（`api/settings.rs`）三条路都要做同一件事，
//! 判据写两遍就一定会漂 —— 现象是「设置页保存后是 A 顺序，重启后又变成 B 顺序」，
//! 或者「.env 里的某个包在页面上被当成非法名字」。
//!
//! 排序不影响构建结果：`PACKAGES=` 是一个集合，apk 自己解依赖，写在前写在后一样。
//! 排它只为了两件事：页面上人眼可读（luci 应用 → 工具 → 库 → 内核模块），
//! 以及 diff 稳定（同样的清单每次回显都一模一样，不会看起来像"清单被改动了"）。

/// 一个不合法的 token：`token` 是**原文**（不改小写、不 trim），
/// 因为要点名给用户看的就是他写的那一串（全角逗号、`-` 开头这些都只有在原文里才看得见）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadToken {
    pub token: String,
    pub reason: &'static str,
}

impl BadToken {
    /// 给日志与接口用的完整一句话（调用方按 field 组装成字段级错误）。
    pub fn message(&self) -> String {
        format!("非法包名「{}」：{}", self.token, self.reason)
    }
}

/// 合法包名的白名单：首字符必须是字母或数字，其后允许 `A-Za-z0-9._+@-`。
///
/// 为什么用白名单而不是"只要不含空格就行"：官方包名就这几种字符，
/// 多出来的字符基本都是**中文输入法带进来的**（全角逗号 `，`、全角空格、顿号），
/// 或者是把 `-包名`（ImageBuilder 的"删掉这个包"）当成"加上它"写进清单。
/// 这些名字进了 `PACKAGES=` 不会报错，只会**静默地什么都不是**：
/// 用户以为加了包，固件里没有，日志里也搜不到任何指向原因的行长。
/// 首字符不许是 `-` 正是为了拦后者。
pub fn is_valid_token(s: &str) -> bool {
    let mut it = s.chars();
    let Some(first) = it.next() else { return false };
    if !(first.is_ascii_alphabetic() || first.is_ascii_digit()) {
        return false;
    }
    it.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '@' | '-'))
}

/// 分层：1 = `luci*`（含 `luci-lib-ipkg`、`luci-compat`），2 = 其它应用与工具，
/// 3 = `lib*`，4 = `kmod*`。层内字典序。
fn layer(name: &str) -> u8 {
    if name.starts_with("luci") {
        1
    } else if name.starts_with("lib") {
        3
    } else if name.starts_with("kmod") {
        4
    } else {
        2
    }
}

/// 就地按「层 → 字典序」排。单独暴露是因为调用方拿到的是已归一化的 Vec，
/// 不需要（也不该）再跑一遍校验。
pub fn sort_layered(names: &mut [String]) {
    names.sort_by(|a, b| layer(a).cmp(&layer(b)).then_with(|| a.cmp(b)));
}

/// 归一化一份清单（设置页保存、`.env` 启动读取都走这里）。
///
/// 步骤固定：按空白切分 → 校验 token → ASCII 小写 → 去重 → 分层排序。
/// 返回的第二个元素是**被丢掉的那些 token**（原文 + 原因），调用方决定怎么处理：
/// - 设置页保存：按 field 报字段级错误，**不静默删**（决策 13）；
/// - `.env`：启动日志逐条点名后丢弃（决策 20 —— `.env` 没有界面，日志是唯一出口）。
///
/// 为什么先校验再小写：非法性是针对用户写的那一串判的，先改小写会把
/// `Curl` 这种"大小写不同"和 `Ｃurl`（全角）混成一类，报错文案就指不准了。
///
/// 为什么要统一小写（决策 19）：官方包名全小写，而索引查询是**精确匹配**名字；
/// 清单里写 `Curl` 会在索引里查不到 → 被判成「这个包在当前版本不存在」，
/// 用户看着官网明明有这个包，完全对不上现象。
pub fn normalize(raw: &str) -> (Vec<String>, Vec<BadToken>) {
    let mut bad: Vec<BadToken> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for token in raw.split_whitespace() {
        if !is_valid_token(token) {
            let reason = if token.starts_with('-') {
                "不能以 - 开头：ImageBuilder 里 `-包名` 表示「把这个包从固件里删掉」，去掉开头的 - 才是「加上它」"
            } else {
                "只能用字母、数字与 . _ + @ -（常见原因是中文输入法带进来的全角逗号或空格）"
            };
            bad.push(BadToken { token: token.to_string(), reason });
            continue;
        }
        let lower = token.to_ascii_lowercase();
        if !seen.contains(&lower) {
            seen.push(lower);
        }
    }
    sort_layered(&mut seen);
    (seen, bad)
}

/// 归一化并只关心结果（调用方已确定不会有非法 token，或不在乎）。
pub fn normalize_only(raw: &str) -> Vec<String> {
    normalize(raw).0
}

/// 回显成一份"可以再粘贴回输入框"的串（空格分隔，一行）。
pub fn join(names: &[String]) -> String {
    names.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_lowercase_and_layer_order() {
        let raw = "curl Curl luci-app-ttyd kmod-crypto-ccm libgcc luci-compat htop kmod-nft-fullcone";
        let (names, bad) = normalize(raw);
        assert!(bad.is_empty(), "{bad:?}");
        assert_eq!(
            names,
            vec![
                "luci-app-ttyd",
                "luci-compat",
                "curl",
                "htop",
                "libgcc",
                "kmod-crypto-ccm",
                "kmod-nft-fullcone",
            ],
            "层序必须是 luci → 其它 → lib → kmod，且层内字典序、去重、小写"
        );
    }

    #[test]
    fn layer_order_is_luci_apps_then_tools_then_libs_then_kmods() {
        let (names, _) = normalize("kmod-a libz zsh luci-lib-ipkg luci-theme-argon luci-app-argon-config abc");
        assert_eq!(
            names,
            vec![
                // 层 1 内部也是字典序（决策 22）：luci-app-* 排在 luci-lib-* / luci-theme-* 前
                "luci-app-argon-config",
                "luci-lib-ipkg",
                "luci-theme-argon",
                "abc",
                "zsh",
                "libz",
                "kmod-a",
            ]
        );
    }

    #[test]
    fn dash_prefixed_token_is_named_not_silently_dropped() {
        // 这条是"最容易静默错"的一类：`-dnsmasq` 进了 PACKAGES 是删包，不是加包
        let (names, bad) = normalize("curl -dnsmasq htop");
        assert_eq!(names, vec!["curl", "htop"]);
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].token, "-dnsmasq", "点名要给原文");
        assert!(bad[0].message().contains("删掉"), "{}", bad[0].message());
    }

    #[test]
    fn fullwidth_comma_and_slash_are_rejected() {
        let (names, bad) = normalize("curl，htop a/b 9ping pkg+v1 pkg@2 pkg.x_y");
        assert_eq!(bad.iter().map(|b| b.token.as_str()).collect::<Vec<_>>(), vec!["curl，htop", "a/b"]);
        // 首字符可以是数字；. _ + @ - 在中间合法
        assert_eq!(names, vec!["9ping", "pkg+v1", "pkg.x_y", "pkg@2"]);
    }

    #[test]
    fn empty_and_whitespace_only_give_empty_list() {
        // 空清单是合法状态（决策 2 的三态：'' = 用户明确清空）
        assert_eq!(normalize_only("   "), Vec::<String>::new());
        assert_eq!(normalize_only("\n\t "), Vec::<String>::new());
        assert_eq!(normalize("").1, Vec::new());
    }

    #[test]
    fn dedup_is_case_insensitive() {
        let (names, _) = normalize("Curl curl CURL");
        assert_eq!(names, vec!["curl"]);
    }
}
