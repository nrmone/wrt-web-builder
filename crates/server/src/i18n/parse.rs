//! 包名中文显示：TSV 解析 + 4/5 步回退解析（**纯函数，无 IO**）。
//!
//! 数据来自上游 `nrmone/wrt-packages-i18n`（CC0-1.0）。这里只做两件事：
//! 1. 把 `packages.tsv` / `alias.tsv` 解析成内存结构（表头校验、BOM、CRLF、坏行逐行跳过并计数）；
//! 2. 给定一个包名，按 4/5 步回退找到它的中文短名。
//!
//! **规则的唯一权威说明在上游 README / `tools/check.py`**，这里是消费方实现，必须能对上
//! 上游 `--self-test` 的用例。本项目额外加了第 5 步（大小写不敏感兜底），原因见 [`PkgI18nTables::resolve`]。
//!
//! ⚠ 中文名**只用于显示**：这里解析出来的东西不参与包名校验、不进 `PACKAGES=`、
//! 不参与「包存不存在」判定。混进构建参数会让 `make image` 装一个不存在的包。

use std::collections::HashMap;

/// 主表一行（`pkg → zh/note/cat`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PkgI18nRow {
    /// 原文（保留大小写：上游有 `luci-app-LingTiGameAcc` 这种）
    pub pkg: String,
    /// 中文短名（界面内联显示）
    pub zh: String,
    /// 一句话说明（界面 hover 用）
    pub note: String,
    /// 分类（本期只存不用）
    pub cat: String,
}

/// 4/5 步回退里命中的是哪一步（给日志与单测用；界面不读它）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveRule {
    /// 第 1 步：主表精确匹配（大小写敏感）
    Exact,
    /// 第 2 步：`luci-i18n-<base>-<lang>` → 改试 `luci-app-<base>`
    I18nStrip,
    /// 第 3 步：alias（完整名或剥离出的 base）→ 主表包
    Alias,
    /// 第 5 步（本项目额外加）：大小写不敏感精确匹配
    CaseInsensitive,
}

/// 一次解析的产出：通过校验的行 + 被跳过的坏行计数。
#[derive(Debug, Default)]
pub struct ParseReport {
    pub rows: Vec<PkgI18nRow>,
    /// 行形状不合规 / pkg 非法 / zh 为空 / 重复而跳过的行数（写日志用，不因一行毁掉整次更新）
    pub skipped: usize,
}

/// `packages.tsv` 表头，必须恰好是这四个列名。
const PACKAGES_HEADER: &str = "pkg\tzh\tnote\tcat";
/// `alias.tsv` 表头。
const ALIAS_HEADER: &str = "alias\tpkg";
/// 上游包名长度上限（`check.py` 的 `PKG_MAX_LEN`，留足余量）。
const PKG_MAX_LEN: usize = 64;

/// i18n 语言后缀（小写形态；匹配时忽略大小写）。顺序无关紧要（各后缀互不为前缀），
/// 但把长的放前面读起来清楚。
const I18N_LANGS: [&str; 5] = ["zh-cn", "zh_hans", "zh_hant", "zh-tw", "zh"];

/// 解析 `packages.tsv`。
///
/// **只有表头不符才是硬错误**（整批拒绝入库，调用方写 `last_error`）；
/// 其余坏行逐行跳过并计数 —— 上游一行写坏不该让 276 行好数据一起陪葬。
pub fn parse_packages_tsv(raw: &[u8]) -> Result<ParseReport, String> {
    let text = normalize(raw);
    let mut lines = text.split('\n');

    let header = lines.next().unwrap_or("");
    if header != PACKAGES_HEADER {
        return Err(format!("packages.tsv 表头必须是 {PACKAGES_HEADER:?}，实际是 {header:?}"));
    }

    let mut report = ParseReport::default();
    let mut seen: HashMap<&str, ()> = HashMap::new();
    for line in lines {
        // 文件末尾换行产生的空尾元素 / 中间空行：直接忽略，不算坏行
        if line.is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        // 列数必须恰好 4：少了是残缺，多了是脏数据（TSV 字段内不可能再有制表符）
        if cols.len() != 4 {
            report.skipped += 1;
            continue;
        }
        let (pkg, zh, note, cat) = (cols[0], cols[1], cols[2], cols[3]);
        if !valid_pkg_name(pkg) {
            report.skipped += 1;
            continue;
        }
        if zh.trim().is_empty() {
            report.skipped += 1;
            continue;
        }
        // 主表 pkg 唯一：重复的 later 跳过（保持 first-wins，入库时不会撞主键）
        if seen.insert(pkg, ()).is_some() {
            report.skipped += 1;
            continue;
        }
        report.rows.push(PkgI18nRow {
            pkg: pkg.to_string(),
            zh: zh.to_string(),
            note: note.to_string(),
            cat: cat.to_string(),
        });
    }
    Ok(report)
}

/// 解析 `alias.tsv`（两列 `alias\tpkg`）。表头不符是硬错误；坏行跳过。
pub fn parse_alias_tsv(raw: &[u8]) -> Result<Vec<(String, String)>, String> {
    let text = normalize(raw);
    let mut lines = text.split('\n');
    let header = lines.next().unwrap_or("");
    if header != ALIAS_HEADER {
        return Err(format!("alias.tsv 表头必须是 {ALIAS_HEADER:?}，实际是 {header:?}"));
    }
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen: HashMap<&str, ()> = HashMap::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() != 2 {
            continue;
        }
        let (alias, pkg) = (cols[0], cols[1]);
        if alias.trim().is_empty() || pkg.trim().is_empty() {
            continue;
        }
        if seen.insert(alias, ()).is_some() {
            continue;
        }
        out.push((alias.to_string(), pkg.to_string()));
    }
    Ok(out)
}

/// 内存索引：精确表（大小写敏感）+ 小写索引（第 5 步用）+ alias 表。
///
/// **不做进程级缓存**：一次请求现取几百行装进 HashMap 就够了（见计划 §3）。
/// 缓存多一份「更新后何时失效」的状态，最容易写出「上游更新了但界面还是旧的」。
#[derive(Debug, Clone, Default)]
pub struct PkgI18nTables {
    rows: HashMap<String, PkgI18nRow>,
    /// `lowercase(pkg) → 原文 pkg`（第 5 步大小写不敏感兜底用）
    lower: HashMap<String, String>,
    alias: HashMap<String, String>,
}

impl PkgI18nTables {
    pub fn build(rows: Vec<PkgI18nRow>, alias: Vec<(String, String)>) -> Self {
        let mut row_map = HashMap::with_capacity(rows.len());
        let mut lower = HashMap::with_capacity(rows.len());
        for r in rows {
            // first-wins：上游保证 pkg 唯一，这里只是兜底
            row_map.entry(r.pkg.clone()).or_insert(r);
        }
        for k in row_map.keys() {
            lower.entry(k.to_ascii_lowercase()).or_insert_with(|| k.clone());
        }
        Self {
            rows: row_map,
            lower,
            alias: alias.into_iter().collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// 4/5 步回退解析。返回命中的行 + 命中的是哪一步；都没命中返回 `None`（界面显示英文原名）。
    ///
    /// 五步（前四步照抄上游 README，第 5 步是本项目加的）：
    /// 1. 精确匹配主表 `pkg`（**大小写敏感**）；
    /// 2. i18n 剥离：`luci-i18n-<base>-<lang>` → 改试 `luci-app-<base>`；
    /// 3. alias：先用完整 `pkg` 查，查不到再用剥出的 `<base>` 查；**命中且目标在主表**才算命中；
    /// 4. 都没命中 → `None`；
    /// 5. （本项目额外）大小写不敏感的精确匹配。
    ///
    /// 为什么必须有第 5 步：本项目常用包清单保存时被 `pkglist::normalize` 统一转小写，
    /// 而上游主表大小写敏感 —— 上游有 `luci-app-LingTiGameAcc`，库里存的是
    /// `luci-app-lingtigameacc`。不加这一步，设置页保存过一次清单后那个包的中文名就再也不显示了。
    pub fn resolve(&self, pkg: &str) -> Option<(&PkgI18nRow, ResolveRule)> {
        // 第 1 步：精确（大小写敏感）
        if let Some(row) = self.rows.get(pkg) {
            return Some((row, ResolveRule::Exact));
        }
        let base = strip_i18n(pkg);
        // 第 2 步：i18n 剥离 → luci-app-<base>
        if let Some(b) = &base {
            let cand = format!("luci-app-{b}");
            if let Some(row) = self.rows.get(&cand) {
                return Some((row, ResolveRule::I18nStrip));
            }
        }
        // 第 3 步：alias（完整名优先，再剥离名）；目标不在主表 = 不算命中，继续往下走
        for key in [Some(pkg), base.as_deref()].into_iter().flatten() {
            if let Some(target) = self.alias.get(key) {
                if let Some(row) = self.rows.get(target) {
                    return Some((row, ResolveRule::Alias));
                }
            }
        }
        // 第 5 步：大小写不敏感精确匹配。
        // 注意**不能**因为 `lower == pkg` 就跳过：pkg 全小写但主表里存的是混合大小写原文时，
        // 第 1 步（查原文 key）miss，而小写索引能把它映射回原文 —— 正是要救的场景。
        if let Some(original) = self.lower.get(&pkg.to_ascii_lowercase()) {
            if let Some(row) = self.rows.get(original) {
                return Some((row, ResolveRule::CaseInsensitive));
            }
        }
        None
    }
}

/// `luci-i18n-<base>-<lang>` → 剥出 `<base>`（保留原大小写）；不是这个形状返回 `None`。
///
/// 对齐上游 `check.py` 的 `I18N_RE`：`^luci-i18n-(base)-（zh-cn|zh_Hans|zh_Hant|zh-tw|zh）$`，忽略大小写。
/// base 允许字母数字与 `._+-`，且不能为空。
fn strip_i18n(pkg: &str) -> Option<String> {
    const PREFIX: &str = "luci-i18n-";
    if pkg.len() <= PREFIX.len() || !pkg[..PREFIX.len()].eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    let rest = &pkg[PREFIX.len()..];
    let rest_lower = rest.to_ascii_lowercase();
    for lang in I18N_LANGS {
        let suffix_len = 1 + lang.len(); // 连前面那个 `-`
        if rest_lower.len() > suffix_len && rest_lower.ends_with(&format!("-{lang}")) {
            let base = &rest[..rest.len() - suffix_len];
            if !base.is_empty() && base.chars().all(is_pkg_char) {
                return Some(base.to_string());
            }
            // 形状对但 base 含非法字符：不是合法 i18n 名，不再试别的语言后缀
            return None;
        }
    }
    None
}

/// 包名里允许的字符（对齐上游 `PKG_RE` 的字符集）。
fn is_pkg_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-')
}

/// 完整包名是否合法：首字符必须字母数字，其余允许 `._+-`，长度 ≤ 64。
fn valid_pkg_name(pkg: &str) -> bool {
    !pkg.is_empty()
        && pkg.len() <= PKG_MAX_LEN
        && pkg
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && pkg.chars().all(is_pkg_char)
}

/// BOM 剥离 + CRLF 归一。上游 `check.py` 同样先做这两步（真实数据可能带 BOM / CRLF）。
fn normalize(raw: &[u8]) -> String {
    let mut bytes = raw;
    if let Some(stripped) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]) {
        bytes = stripped;
    }
    let text = String::from_utf8_lossy(bytes);
    // 逐行去掉行尾的 \r（兼容 CRLF 与孤立 CR 结尾的行）
    text.lines().collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pkg: &str, zh: &str) -> PkgI18nRow {
        PkgI18nRow {
            pkg: pkg.into(),
            zh: zh.into(),
            note: String::new(),
            cat: String::new(),
        }
    }

    #[test]
    fn header_mismatch_is_a_hard_error() {
        let bad = b"pkg\tzh\tdesc\tcat\nluci-app-ttyd\tttyd\tx\t\n";
        assert!(parse_packages_tsv(bad).is_err(), "表头列名不对必须整批拒绝");
        let bad2 = "pkg,zh,note,cat\n".as_bytes();
        assert!(parse_packages_tsv(bad2).is_err(), "逗号分隔不是 TSV");
        assert!(parse_alias_tsv(b"alias\ttarget\nTailscale\tx\n").is_err());
    }

    #[test]
    fn bom_and_crlf_are_normalized() {
        let raw = "\u{feff}pkg\tzh\tnote\tcat\r\nluci-app-ttyd\tttyd 网页终端\tx\t\r\n";
        let rep = parse_packages_tsv(raw.as_bytes()).expect("BOM+CRLF 不该报错");
        assert_eq!(rep.rows.len(), 1);
        assert_eq!(rep.rows[0].pkg, "luci-app-ttyd");
        assert_eq!(rep.rows[0].zh, "ttyd 网页终端");
        assert_eq!(rep.skipped, 0);
    }

    #[test]
    fn bad_rows_are_skipped_and_counted_not_fatal() {
        let raw = concat!(
            "pkg\tzh\tnote\tcat\n",
            "luci-app-ttyd\tttyd\tx\t\n", // 好行
            "toofew\t只有两列\n", // 列数不足 → 跳过
            "\tzh为空\t没有pkg\t\n", // pkg 非法 → 跳过
            "luci-app-x\t \tnote\tcat\n", // zh 全空白 → 跳过
            "bad name\tzh\t这里的 pkg 带空格\t\n", // pkg 含非法字符 → 跳过
            "luci-app-dup\t第一次\t\t\n",
            "luci-app-dup\t重复\t\t\n", // 重复 pkg → 跳过（first-wins）
        );
        let rep = parse_packages_tsv(raw.as_bytes()).expect("坏行只跳过，不整批失败");
        assert_eq!(rep.rows.len(), 2, "只剩 ttyd 与 dup 的第一次");
        assert_eq!(rep.skipped, 5, "其余 5 行都被跳过并计数");
        assert_eq!(rep.rows[0].pkg, "luci-app-ttyd");
        assert_eq!(rep.rows[1].zh, "第一次");
    }

    #[test]
    fn empty_cat_reads_as_empty_string() {
        let raw = "pkg\tzh\tnote\tcat\nluci-app-ddns\t动态 DNS\t说明\t\n";
        let rep = parse_packages_tsv(raw.as_bytes()).unwrap();
        assert_eq!(rep.rows[0].cat, "", "行尾制表符后的空 cat 读成空串");
    }

    #[test]
    fn strip_i18n_matches_upstream_rule2() {
        assert_eq!(strip_i18n("luci-i18n-ttyd-zh-cn").as_deref(), Some("ttyd"));
        assert_eq!(strip_i18n("luci-i18n-firewall-zh-cn").as_deref(), Some("firewall"));
        // 五种语言后缀都认（忽略大小写）
        for lang in ["zh-cn", "zh_Hans", "zh_Hant", "zh-tw", "zh"] {
            let name = format!("luci-i18n-argon-config-{lang}");
            assert_eq!(strip_i18n(&name).as_deref(), Some("argon-config"), "{lang}");
        }
        assert_eq!(strip_i18n("luci-i18n-argon-config-ZH-CN").as_deref(), Some("argon-config"), "大小写无关");
        // base 里可以带 - . + _
        assert_eq!(strip_i18n("luci-i18n-my.app-1+2-zh").as_deref(), Some("my.app-1+2"));
        // 不是 i18n 形状
        assert_eq!(strip_i18n("luci-app-ttyd"), None);
        assert_eq!(strip_i18n("luci-i18n-ttyd-en"), None, "非中文语言后缀不剥");
        assert_eq!(strip_i18n("luci-i18n--zh-cn"), None, "base 为空不剥");
        assert_eq!(strip_i18n("luci-i18n-"), None);
    }

    #[test]
    fn valid_pkg_name_follows_upstream_charset() {
        assert!(valid_pkg_name("luci-app-ttyd"));
        assert!(valid_pkg_name("luci-app-LingTiGameAcc"));
        assert!(valid_pkg_name("ShadowVPN"));
        assert!(!valid_pkg_name(""), "空 pkg");
        assert!(!valid_pkg_name("-dnsmasq"), "首字符不能是 -");
        assert!(!valid_pkg_name("bad name"), "带空格");
        assert!(!valid_pkg_name("包名"), "非 ASCII");
    }

    #[test]
    fn resolve_five_steps() {
        let rows = vec![
            row("luci-app-ttyd", "ttyd 网页终端"),
            row("luci-app-LingTiGameAcc", "灵缇加速器"),
            row("luci-app-tailscale-community", "Tailscale（社区版）"),
        ];
        let alias = vec![
            ("Tailscale".to_string(), "luci-app-tailscale-community".to_string()),
            ("base".to_string(), "luci-base".to_string()), // 目标不在主表
        ];
        let t = PkgI18nTables::build(rows, alias);

        // 第 1 步：精确
        let (r, rule) = t.resolve("luci-app-ttyd").unwrap();
        assert_eq!(r.zh, "ttyd 网页终端");
        assert_eq!(rule, ResolveRule::Exact);

        // 第 2 步：i18n 剥离
        let (r, rule) = t.resolve("luci-i18n-ttyd-zh-cn").unwrap();
        assert_eq!(r.zh, "ttyd 网页终端");
        assert_eq!(rule, ResolveRule::I18nStrip);

        // 第 3 步：alias（完整名）
        let (r, rule) = t.resolve("Tailscale").unwrap();
        assert_eq!(r.zh, "Tailscale（社区版）");
        assert_eq!(rule, ResolveRule::Alias);

        // 第 3 步：alias 目标不在主表 → 不算命中，且第 5 步也救不回来 → 空
        assert!(t.resolve("luci-i18n-base-zh-cn").is_none(), "alias 目标不在主表必须返回空，不能瞎猜");

        // 第 5 步：大小写不敏感（库里存小写、上游存混合大小写）
        let (r, rule) = t.resolve("luci-app-lingtigameacc").unwrap();
        assert_eq!(r.zh, "灵缇加速器");
        assert_eq!(rule, ResolveRule::CaseInsensitive);

        // 都没命中
        assert!(t.resolve("totally-unknown-pkg").is_none());
    }
}
