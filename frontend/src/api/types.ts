/**
 * 后端响应类型。字段一律照抄 `docs/api.md`，没在文档里出现过的字段不写进类型
 * （接后端时以真实响应为准，缺就补，不要凭想象加字段）。
 */

// ---------- 健康检查 ----------
export interface HealthResponse {
  ok: boolean
  part: string
  service: string
  time: number
  /**
   * 两个下载源当前生效的基址（只读）。放在 health 里是因为它是**启动时**就定下来的事：
   * 页面一打开就该知道"这台服务连的是哪两个站"，不用等设置页。
   */
  sources?: SourceInfo[]
  hint?: string
}

// ---------- 下载源（只读，改要动 .env） ----------

/** GET /api/health 与 GET/PUT /api/settings 里的 `sources[]`。 */
export interface SourceInfo {
  source: string
  label: string
  /** 该源基址来自哪个环境变量（指路用，不是让它在这里可改） */
  env_key: string
  base_url: string
  default_base_url: string
  /**
   * 当前基址就是内置默认值。区分"来自 .env"和"没配、用内置默认"很关键：
   * .env 里填了非法地址会被回落成官方地址，不显示这个标记就会以为改动生效了。
   */
  using_default: boolean
  read_only: boolean
}

/** POST /api/settings/source-test —— 永不 500：连不上是数据不是故障。 */
export interface SourceTestResult {
  source: string
  label: string
  base_url: string
  /** 实际请求的完整地址（出错时要能看出打的是哪一路径） */
  url: string
  ok: boolean
  elapsed_ms: number
  /** 解析出的版本目录数；连不上时后端不带这个字段 */
  version_entries?: number
  code?: string
  message?: string
}

// ---------- 版本 ----------
export interface VersionInfo {
  /** 提交构建 / 存配方用的值；snapshots 就是字符串 "snapshots" */
  version_number: string
  /** 下拉框直接显示的文案 */
  display: string
  channel: 'snapshots' | 'release' | string
  /** snapshots 为 null；正式版形如 "24.10"（保留前导零） */
  series: string | null
  base_url: string
  fetched_at: number
}

export interface VersionsResponse {
  count: number
  versions: VersionInfo[]
}

/** `POST /api/refresh?scope=versions` */
export interface RefreshVersionsResponse {
  refreshed: boolean
  count: number
  versions: VersionInfo[]
}

/** `POST /api/refresh?scope=targets&version=` */
export interface RefreshTargetsResponse {
  refreshed: boolean
  version: string
  subtarget_count: number
}

// ---------- target / subtarget ----------
export interface TargetInfo {
  target: string
  subtarget_count: number
}

export interface TargetsResponse {
  version: string
  targets: TargetInfo[]
}

export interface SubtargetInfo {
  subtarget: string
  /** 没抓过 profiles.json 时后端给 null（不是空串），前端不能拼成 "null" 显示 */
  arch_packages: string | null
  profile_count: number | null
  fetched_at: number
}

export interface SubtargetsResponse {
  version: string
  target: string
  subtargets: SubtargetInfo[]
}

// ---------- 机型 ----------
export interface DeviceListItem {
  target: string
  subtarget: string
  profile_key: string
  model: string
  vendor: string
  arch_packages: string
}

export interface DevicesResponse {
  version: string
  devices: DeviceListItem[]
  returned: number
  /** 过滤后的总数（不是本页条数） */
  total: number
  limit: number
  has_more: boolean
  coverage?: { subtargets_with_profiles: number; subtargets_total: number }
}

/** 官方 profiles.json 声明的产物条目 */
export interface OfficialImage {
  type?: string
  filesystem?: string
  name?: string
  sha256?: string
  [key: string]: unknown
}

export interface DeviceDetail {
  version: string
  target: string
  subtarget: string
  profile_key: string
  model: string
  vendor: string
  arch_packages: string
  images: OfficialImage[]
  /** 镜像默认出厂包 */
  default_packages: string[]
  /** 机型专属出厂包 */
  device_packages: string[]
  /** 灰显用的合并清单，source 区分来源 */
  /**
   * 灰显用的合并清单，source 区分来源。
   * `zh`/`note` 是包名中文显示（上游 i18n 数据源），**没命中一律 null**（不是空串）——
   * 只用于展示，绝不参与构建参数。后端没升级时可能没有这两个字段，按可选处理。
   */
  factory_packages: { name: string; source: 'image_default' | 'device' | string; zh?: string | null; note?: string | null }[]
  factory_package_count: number
  supported_devices: string[]
  profiles_fetched_at: number
}

// ---------- 厂商 / 预取 ----------
export interface VendorInfo {
  vendor: string
  device_count: number
}

export interface MetaCoverage {
  subtargets_with_profiles: number
  subtargets_total: number
  complete?: boolean
}

export interface VendorsResponse {
  version: string
  count: number
  vendors: VendorInfo[]
  coverage: MetaCoverage
  /** 覆盖不完整时的提示文案（文档要求必须显示） */
  hint: string | null
}

/** `POST /api/prefetch?version=` */
export interface PrefetchResponse {
  started: boolean
  version: string
  hint: string | null
}

export interface MetaStatusResponse {
  version: string
  coverage: MetaCoverage
  entries: { kind: string; updated_at: number; data?: unknown }[]
}

// ---------- 可选包 ----------
export interface PackageItem {
  feed: string
  name: string
  /** 版本串；24.10 是 ipk 风格、25.12 是 apk 风格，只用于展示 */
  version: string
  /**
   * 来自哪一类官方仓库：`feed`（packages/<arch>/）、`target`（targets/<t>/<sub>/packages/）、
   * `kmods`（targets/<t>/<sub>/kmods/<内核>/）。`kmod-*` 只在 kmods 里，
   * 老版本后端不回这个字段，所以按可选处理。
   */
  scope?: 'feed' | 'target' | 'kmods' | string
  /**
   * 中文名三件套（上游 i18n 数据源），**只用于展示**，绝不进 PACKAGES= / 存在性校验。
   * 没命中一律 `null`（不是空串）；`note` 是 hover 补充说明，`cat` 是上游分类（存了暂未用）。
   * 后端没升级时可能没有这三个字段，按可选处理。
   */
  zh?: string | null
  note?: string | null
  cat?: string | null
}

export interface PackageSearchResponse {
  version: string
  arch: string
  query: string
  /** 索引里的命中数；**不剔出厂包**，所以可能 packages 为空而这里 > 0 */
  matched_total: number
  packages: PackageItem[]
}

/** `POST /api/packages/index?version=&arch=` —— 预热包索引 */
export interface PackageIndexResponse {
  count: number
  /** false = 这次真的下了一轮索引（首次可能几十秒），UI 要据此提示 */
  cached: boolean
  /**
   * 以下字段只在真的重建索引（cached=false）时才回。后端 cached 命中走的是
   * `ensure_pkg_index()` 里的 `json!({"count":…, "cached":true})` 那条早退分支，
   * 不带 version/feeds/failed_feeds —— 当成必有字段读就会 TypeError（真机跑出来过）。
   */
  version?: string
  arch?: string
  feeds?: string[]
  indexed_at?: number
  /** 抓取失败的 feed，元素是对象不是字符串 */
  failed_feeds?: { feed: string; error?: string }[]
  summary?: { packages: number; feeds: number }[]
  /**
   * 请求里带了 `target` + `subtarget` 时才回：三类索引各自的结果。
   * 只读这里就能分清"feed 建好了但 kmods 挂了"（界面据此只标未校验，不置灰）。
   */
  scopes?: PackageScopeResult[]
  /** 带了 target/subtarget 时才回：三类索引包数之和（`count` 仍只是 feed 的包数） */
  total?: number
}

export interface PackageScopeResult {
  scope: 'feed' | 'target' | 'kmods' | string
  status: 'ok' | 'failed' | string
  count: number
  cached?: boolean
  error?: string
  /** kmods 用的是哪个内核目录（snapshots 每次会变，显示出来才知道判据来自哪） */
  kmods_dir?: string | null
}

// ---------- 常用包（清单 + 每机型状态） ----------
/**
 * 设置页里一份清单的回显（后端 `GET/PUT /api/settings` 的 `common_packages.<source>`）。
 * 三态在这里分得清清楚楚：`from=env` 从没设过、`from=db` 已自定义、
 * `cleared=true` 明确清空过。**只比 value 空不空分不出后两种**，
 * 于是"用户清空了"会被显示成"用的是 .env 默认"。
 */
export interface CommonPackagesEntry {
  source: string
  label: string
  /** 该源对应的 .env 键（界面上写出来，改 `.env` 时不用翻文档） */
  env_key: string
  /** 当前生效清单（空格分隔，已去重小写排序） */
  value: string
  count: number
  /** `.env` 里那份（「恢复默认」填这个；没配就是空） */
  default: string
  default_count: number
  from: 'env' | 'db' | 'empty'
  cleared: boolean
  /** false = `.env` 没配默认，「恢复默认」按了等于清空，按钮要禁用并说明 */
  restore_default_available: boolean
}

/** `GET /api/packages/common-state` —— 清单里每个名字在当前机型下的状态。 */
export interface CommonPackagesStateResponse {
  source: string
  version: string
  target: string
  subtarget: string
  profile: string
  list: { value: string; count: number; empty: boolean }
  /** 三类索引各自就绪没有：feed 没就绪 → 整块置灰；另两类挂了 → 只标未校验 */
  index: Record<'feed' | 'target' | 'kmods', CommonPackagesIndexState>
  /** arch 都取不到（targets 列表还没刷新）时的一句人话，界面原样显示 */
  arch_error?: string | null
  /** 出厂包判据来源（近似判据，界面要写出来） */
  factory_basis: string
  factory_count: number
  items: CommonPackagesStateItem[]
}

export interface CommonPackagesIndexState {
  status: 'ok' | 'missing' | 'failed' | string
  count: number
  /** kmods 那一类会带：用的哪个内核目录 */
  dir?: string | null
}

export interface CommonPackagesStateItem {
  name: string
  /**
   * `invalid` 名字非法 / `factory` 已在出厂包 / `not_in_index` 三类索引都 ok 但查不到 /
   * `unverified` 对应那一类索引没就绪 / `selectable` 可以加。
   */
  state: 'invalid' | 'factory' | 'not_in_index' | 'unverified' | 'selectable' | string
  scope?: 'feed' | 'target' | 'kmods' | string
  /** 与出厂包里的某个包冲突（硬编码经验对，不是索引里的 Conflicts 字段） */
  conflict?: string
  /** 仅 `invalid`：为什么不合法 */
  reason?: string
  /** 中文名（上游 i18n 数据源），**只用于展示**；没命中一律 null。后端没升级时可能没有，按可选处理 */
  zh?: string | null
}

// ---------- 包名中文名数据源（只读状态 + 手动更新 + 批量查名） ----------
/**
 * `GET /api/packages/i18n/status` —— 中文名数据源的本地状态。纯本地读，不碰网络，
 * 所以构建设置页 / 构建页随时拉都便宜。`last_error` 非空 = 最近一次抓取失败，界面要显式告警。
 */
export interface PkgI18nStatus {
  base_url: string
  env_key: string
  /** true = 用的内置默认 jsDelivr 地址（.env 没配 IWRT_PKG_I18N_BASE） */
  using_default: boolean
  /** 已入库数据的上游版本标签；从没成功抓过 = null */
  version: string | null
  schema_version: number | null
  row_count: number | null
  alias_count: number | null
  /** Unix 秒；从没成功抓过 = null */
  fetched_at: number | null
  /** 最近一次抓取失败的原因；null = 没有失败（或成功抓取已清空它） */
  last_error: string | null
  /** 本程序认识的最高数据格式版本 */
  supported_schema_version: number
  /** 后端正在后台抓取（启动 / 定时刷新 / 手动更新都可能触发） */
  updating: boolean
}

/** `POST /api/packages/i18n/lookup` 的响应：只回**命中**的名字，miss 的不出现。 */
export interface PkgI18nLookupResponse {
  version: string | null
  items: Record<string, { zh: string; note: string; cat: string }>
}

/** `POST /api/packages/i18n/update` 的响应（进行中再点会 409，不走这里）。 */
export interface PkgI18nUpdateResponse {
  status: 'updated' | 'up_to_date' | string
  version: string | null
  row_count: number | null
}

// ---------- 构建 spec（配方与构建同构） ----------
export interface PppoeSpec {
  enabled: boolean
  username: string
  password: string
}

export interface ThirdpartySpec {
  /** 显示名：只用来在日志里认出是哪一条，不决定装哪些包 */
  name: string
  url: string
  /** 「包名」：只把这些包装进固件，多个用空格或逗号分隔；留空 = 这个来源扫到的包全装 */
  packages?: string
  /** 老数据里的备注：界面上已换成「包名」框，字段保留是为了不丢旧配方/旧草稿的内容 */
  note?: string
}

/** 提交构建 / 存配方用的同一份结构。 */
export interface BuildSpec {
  version: string
  target: string
  subtarget: string
  profile_key: string
  packages: string[]
  thirdparty: ThirdpartySpec[]
  /**
   * 第三方包下载缓存总开关。`false`（默认）= 命中构建机上的 `repo-cache/` 就复用上次下载的文件；
   * `true` = 本次不读缓存、每条都重下（新文件仍写回缓存）。
   *
   * 为什么没有“自动发现源上文件变了”：后端不发的 HEAD / 不比 Last-Modified（多一轮往返多一套挂法），
   * 补偿是日志与摘要会给出命中文件的 sha256 与缓存时间。字段缺失（旧草稿/旧配方）= `false`。
   */
  thirdparty_refresh: boolean
  pppoe: PppoeSpec
  lan_ip: string
  hostname: string
  root_password: string
  /** 「保留 IPv6」：true（默认）= 不碰官方默认；false = 彻底禁用（uci 语义层 + 设备层 disable_ipv6）。
   *  与后端 `spec.rs::BuildSpec::ipv6`、UI 开关方向完全一致，**没有取反，别顺手反方向** */
  ipv6: boolean
  /** 第 7 步：镜像格式。key 与后端 `spec.rs::ImageFormats` 字段一一对应（见 lib/imageformats.ts） */
  image_formats: ImageFormatsSpec
}

/**
 * 镜像格式开关（第 7 步）。字段名 = 后端 `CONFIG_<大写>` 符号去掉 `CONFIG_` 后小写，
 * 三处（前端 key / spec 字段 / .config 符号）共用一套名字，防止漂移。
 * 默认值与后端 `ImageFormats::default()` 必须一致：组 A 引导全选，组 B 只选 squashfs。
 */
export interface ImageFormatsSpec {
  grub_images: boolean
  grub_efi_images: boolean
  iso_images: boolean
  qcow2_images: boolean
  vdi_images: boolean
  vmdk_images: boolean
  vhdx_images: boolean
  target_rootfs_squashfs: boolean
  target_rootfs_ext4fs: boolean
  target_rootfs_targz: boolean
  /**
   * 根分区大小（MiB，整数）——对应 `CONFIG_TARGET_ROOTFS_PARTSIZE`。
   * 三态：`number` = 开覆盖（写进 `.config`，并删掉机型自带那一行）；
   * `null` = 不覆盖，沿随机型官方 `.config` 里的尺寸。
   * 只勾 ISO / targz 时这两个格式不使用该参数，填了也会被忽略。
   */
  target_rootfs_partsizes: number | null
}

/** 与后端 `ImageFormats::default()` 一致（老配方/老草稿缺字段时也按这套兜底） */
export const DEFAULT_IMAGE_FORMATS: ImageFormatsSpec = {
  grub_images: true,
  grub_efi_images: true,
  iso_images: false,
  qcow2_images: false,
  vdi_images: false,
  vmdk_images: false,
  vhdx_images: false,
  target_rootfs_squashfs: true,
  target_rootfs_ext4fs: false,
  target_rootfs_targz: false,
  target_rootfs_partsizes: 300,
}

export const DEFAULT_SPEC: BuildSpec = {
  version: '',
  target: '',
  subtarget: '',
  profile_key: '',
  packages: [],
  thirdparty: [],
  thirdparty_refresh: false,
  pppoe: { enabled: false, username: '', password: '' },
  lan_ip: '192.168.1.1',
  hostname: '',
  root_password: '',
  ipv6: true,
  image_formats: DEFAULT_IMAGE_FORMATS,
}

export interface SecretFlags {
  pppoe_password?: boolean
  root_password?: boolean
}

// ---------- 配方 ----------
export interface Warning {
  code: string
  field?: string
  message: string
}

/** 后端 `Problem`：前端校验与后端 check() 用同一形状，方便一套代码挂错误 */
export interface SpecProblem {
  field: string
  code: string
  message: string
}

export interface Recipe {
  id: string
  /** 这条配方属于哪个下载源（配方按源隔离，另一页看不到它） */
  source: string
  name: string
  note: string
  /** 列表页直接用来显示坐标，不用解 spec */
  version: string
  target: string
  subtarget: string
  profile_key: string
  /** 已脉敏：三个口令字段一定是空串 */
  spec: BuildSpec
  secret_flags: SecretFlags
  created_at: number
  updated_at: number
  last_used_at: number | null
}

export interface RecipesResponse {
  /** 回显这次列的是哪个源，防止前端传错参数却看到一份"像是对的"列表 */
  source: string
  count: number
  recipes: Recipe[]
}

/** apply 返回的"哪些东西没了" */
export interface ApplyMissing {
  scope: { target: string; subtarget: string } | null
  profile: string | null
  packages: string[]
}

export interface ApplyResponse {
  recipe_id: string
  /** 套用时按哪个源复核的（= 配方自己的源，不是当前页选的那个） */
  source: string
  name: string
  resolved_version: string
  spec: BuildSpec
  /** 注意：missing 里的东西**不会**从 spec 里剔掉，复核只负责告知，取舍交给用户 */
  missing: ApplyMissing
  /** 只给"官方数据漂了"这类警告 */
  warnings: Warning[]
  /** spec 自身的校验结果（open_network 等在这里，不在 warnings 里） */
  spec_check?: { errors?: SpecProblem[]; warnings?: SpecProblem[] }
}

// ---------- 构建（docs/api.md §10~§14） ----------

/** SSE 帧里的字节进度；total 未知时后端省略该字段 */
export interface ByteProgress {
  done: number
  total?: number
  bytes_per_sec?: number
  what?: string
}

/** SSE 的一行日志（= build_events 表的一行） */
export interface LogEvent {
  seq: number
  ts: number
  level: 'info' | 'warn' | 'error'
  stage: string
  line: string
  progress?: ByteProgress
}

/** POST /api/builds 的 201 响应 */
export interface BuildCreated {
  id: string
  status: 'queued'
  queue_pos: number
  created_at: number
  secret_flags: SecretFlags
  warnings: SpecProblem[]
  log_url: string
}

export type ArtifactKind = 'sysupgrade' | 'factory' | 'kernel' | 'manifest' | 'other'

export interface Artifact {
  name: string
  kind: ArtifactKind
  filesystem: string | null
  size: number | null
  sha256: string | null
  present: boolean
  /** official = 官方原始文件（ImageBuilder 不产这类），里面没有用户加的包和配置 */
  origin: 'build' | 'official'
  built_here: boolean
  url: string
  /**
   * 机器可读标记（迁移 005，按它出文案，别去匹配中文句子）：
  * - `not_in_official_list`：官方清单没有此文件，本次按你选的格式生成（可下载）
  * - `disabled_by_choice`：按你的镜像格式选择未生成（官方清单里有这条）
  * - `compressed_variant`：官方列的未压缩名没落盘，实际保存的是同名 `.gz`（去那条下载）
  * - 空串：正常条目
   */
  note: string
}

export interface BuildSummary {
  duration_secs: number | null
  /** 事后从产物反查"这是哪一源构建的"（两条页的历史混在一个库里） */
  source?: string
  download_base?: string
  ib?: { key: string; reused: boolean }
  overlay_sections?: string[]
  root_password_set?: boolean
  packages_requested?: string[]
  thirdparty_packages?: string[]
  /** 本次哪几条第三方包地址是直接从 `repo-cache/` 拿的（没走网络）；日志里逐条写了 sha256 与缓存时间 */
  thirdparty_from_cache?: string[]
  /** 那次构建是不是勾了「本次全部重新下载」 */
  thirdparty_refresh?: boolean
  /** 被缓存体积上限（LRU）删掉的条目数 */
  repo_cache_pruned?: number
  /** 共享 ImageBuilder 缓存里清掉的残留（见 内部设计记录 04 §9.2） */
  ib_packages_purged?: number
  ib_index_refreshed?: number
  ib_rootfs_purged?: number
  ib_purge_detail?: {
    before_packages?: string[]
    before_rootfs_dirs?: string[]
    after_packages?: string[]
    allowlist_missing?: boolean
  }
  manifest_packages?: number
  artifacts?: { name: string; kind: string; size: number | null; sha256: string | null }[]
  missing_official_images?: string[]
  /** 第 7 步：那次构建**回读 .config 后真正生效**的 10 个开关（字段名同 spec.image_formats） */
  image_formats?: ImageFormatsSpec
  /** 官方清单里有、但按选择没生成的条目（name + 责任开关）。
   *  `gates` 是这条产物在生产线上每道门的本次状态（底盘 → 格式开关 → 引导二级门），
   *  新增字段：老构建没有，按 undefined 处理；只有 `symbol` 一个归因看着像“勾的被忽略”时用门链说全。 */
  disabled_official_images?: { name: string; symbol: string; gates?: { symbol: string; enabled: boolean }[] }[]
  /** 本次造出来、官方清单里没有的镜像类文件（已放开下载） */
  extra_image_artifacts?: string[]
  official_reference_artifacts?: string[]
  first_boot_install?: boolean
  artifacts_pruned?: string[]
  ib_evicted?: string[]
  warnings?: { code: string; level: string }[]
}

export type BuildStatus = 'queued' | 'running' | 'succeeded' | 'failed' | 'interrupted'

export interface BuildDetail {
  id: string
  /** 这条构建是从哪个下载源取工具链的 */
  source: string
  status: BuildStatus
  stage: string
  version: string
  target: string
  subtarget: string
  profile_key: string
  created_at: number
  started_at: number | null
  finished_at: number | null
  queue_pos: number
  queue_position: number | null
  err_code: string | null
  err_text: string | null
  spec: BuildSpec
  secret_flags: SecretFlags
  root_pw_hash_set: boolean
  artifacts: Artifact[]
  artifacts_kept: boolean
  event_count: number
  summary: BuildSummary | null
  log_url: string
}

export interface BuildListItem {
  id: string
  source: string
  status: BuildStatus
  stage: string
  version: string
  target: string
  subtarget: string
  profile_key: string
  created_at: number
  started_at: number | null
  finished_at: number | null
  err_code: string | null
  err_text: string | null
  queue_pos: number
  queue_position: number | null
  artifacts_kept: boolean
  artifact_count: number
  duration_secs: number | null
  first_boot_install: boolean
  warning_codes?: { code: string; level: string }[]
}

export interface BuildsResponse {
  source: string
  count: number
  builds: BuildListItem[]
  /**
   * 队列是**全局串行**的（同一时刻只跑一条构建，不分源），
   * 所以这里的 running / queued 都带 source：另一页要靠它说清"现在卡住的是另一源的构建"。
   */
  queue: {
    running: {
      id: string
      stage: string
      started_at: number | null
      source: string
      version: string
      target: string
      subtarget: string
      profile_key: string
    } | null
    queued: { id: string; queue_pos: number; source: string }[]
  }
}

// ---------- 清除历史（docs/api.md §12.1~§12.2） ----------

/**
 * 「清除历史」的预览（`GET /api/builds/clear-preview?source=`）。
 *
 * 只读：后端一个字节都不删，只回答"你会删掉什么"。
 * 这些数字是**确认框的全部依据** —— 这个操作不可逆，用户得先看清再点确认。
 */
export interface ClearPreview {
  source: string
  /** 面向用户的名字（"ImmortalWrt" / "OpenWrt"），确认框标题直接用 */
  label: string
  /** 该源的构建记录条数（含日志、产物清单、sha256） */
  builds: number
  /** 其中"本地产物目录还在"的构建条数 */
  artifact_builds: number
  /** 本地产物文件个数 */
  artifact_files: number
  /** 本地产物字节数 */
  artifact_bytes: number
  /** 该源在 ib_cache/ 里的工具链组合数 */
  ib_dirs: number
  /** 该源的工具链缓存字节数 */
  ib_bytes: number
  /**
   * 工具链缓存扫不动时的原因（构建机连不上、目录权限不对……）。
   * 有值时 `ib_dirs` / `ib_bytes` 都是 0，确认框里那一行要照实说"读不到"，
   * 不能显示成"0 个组合" —— 那是另一个意思（真的没有缓存）。
   */
  ib_error?: string | null
  /** 本页有排队/正在跑的构建：true 时不许清（执行接口回 409 build_running） */
  blocked: boolean
  /** blocked 时是哪些构建 —— 要点名，别只说"有构建在跑" */
  blocked_builds: string[]
}

/** 「清除历史」的执行结果（`POST /api/builds/clear?source=&ib=`）。 */
export interface ClearResult {
  source: string
  deleted_builds: number
  /** 连带删掉的日志行数 */
  deleted_events: number
  /** 连带删掉的产物清单行数 */
  deleted_artifact_rows: number
  /** 删掉的本地产物目录个数 */
  artifact_dirs: number
  /** 释放的本地字节数 */
  freed_bytes: number
  /** 这次有没有连工具链缓存一起清 */
  ib: boolean
  /** 删掉的工具链组合目录个数 */
  ib_dirs: number
  /** 工具链缓存释放的字节数（估算：du 是删之前量的） */
  ib_freed_bytes: number
  /** 构建机上被一并清掉的残留构建目录名 */
  remote_build_dirs: string[]
  /** 没删干净的路径。不影响"记录已删"这个结论，但要让用户看见 */
  failed: string[]
}

// ─────────────────────────────── 设置（设置页） ───────────────────────────────

/** 数值项的合法范围 + 为什么要有这个范围（后端 limits 原样回显，前端不硬编码范围）。 */
export interface SettingsLimit {
  min: number
  max: number
  /** 「设错的后果」的人话，直接抄进字段下方提示 */
  hint: string
}

export interface SettingsSsh {
  host: string
  port: number
  user: string
  /** 口令不回传明文：只回是否已设 + 固定掩码 */
  password_set: boolean
  password_mask: string
  connect_timeout_secs: number
}

/** GET /api/settings（PUT 成功后回同一形状）。 */
export interface SettingsResponse {
  builder_mode: 'local' | 'ssh'
  ssh: SettingsSsh
  ib_max_gb: number
  repo_cache_max_gb: number
  keep_build_artifacts: number
  /** null = 按 nproc */
  build_jobs: number | null
  auto_refresh: boolean
  refresh_interval_hours: number
  snapshots_ttl_hours: number
  /** 只读：由数据目录派生，PUT 不接受 */
  workdir: string
  ib_cache_dir: string
  /** 有构建在跑：表单置灰（后端还会 409 兜底） */
  locked: boolean
  limits: Record<string, SettingsLimit>
  /** 两个下载源（只读回显 + 逐源测试连接的入口）；PUT 里带 download_base 会被拒绝 */
  sources?: SourceInfo[]
  /**
   * 两份「常用包」清单（ImmortalWrt / OpenWrt 各一份，互不串）。
   * 后端没升级时可能没有这个字段，所以按可选处理（卡片会显示"后端未提供"而不是崩）。
   */
  common_packages?: { immortalwrt: CommonPackagesEntry; openwrt: CommonPackagesEntry }
}

/** POST /api/settings/ssh-test —— 永不 500，连不上是数据不是故障。 */
export interface SshTestResult {
  ok: boolean
  code: 'ok' | 'ssh_connect_failed' | 'ssh_auth_failed' | 'ssh_timeout' | string
  message: string
  fix: string
  addr: string
  duration_ms: number
}
