/** 包名相关的纯函数，组件和 e2e 说明共用，别把规则散在三处。 */

/**
 * 内核模块包。除了 `kmod-` 前缀，包索引里还有一个就叫 `kmod` 的工具包，
 * 它同样是"跟内核版本强绑定"的那一类，一起给警告。
 */
export function isKernelModule(name: string): boolean {
  return name === 'kmod' || name.startsWith('kmod-')
}

export const KMOD_HINT =
  '内核模块包：和固件内核版本强绑定，换版本/机型后可能装不上，而且会占闪存。只加确实需要的。'

/**
 * 可选包列表自身的合法性，照抄 `spec.rs::check()` 里 packages 那三条。
 *
 * 为什么值得单独拦（这是后端注释里的人话版本）：ImageBuilder 的 `PACKAGES` 语法里
 * `-包名` 是"**把这个包从固件里删掉**"，用户写 `-htop` 想加的其实是 htop。
 * 现象是"构建成功，但固件里没有 htop"，属于最难查的那一类，所以当场拒。
 * 空格同理：`"curl htop"` 会被空白切分成两个包，用户以为只写了一个。
 *
 * 说清楚一点：这两条在当前 UI 里点不出来（包只能从 Combobox 选，选不出 `-` 开头或带空格的名字），
 * 留着是因为 spec 还有别的来路（草稿、以后可能的自由输入），少一条就是"前端放行、后端 400"。
 */
export function packageRuleErrors(names: string[]): { field: string; code: string; message: string }[] {
  const out: { field: string; code: string; message: string }[] = []
  for (const [i, raw] of names.entries()) {
    const name = raw.trim()
    if (name === '') {
      out.push({ field: 'packages', code: 'empty_package', message: `第 ${i + 1} 个可选包是空的` })
      continue
    }
    if (name.startsWith('-')) {
      out.push({
        field: 'packages',
        code: 'package_starts_with_dash',
        message: `可选包 ${name} 以 - 开头：ImageBuilder 里这表示"把 ${name.slice(1)} 从固件里删掉"，不是"加上它"。去掉开头的 - 才是你要的`,
      })
    }
    if (/\s/.test(name)) {
      out.push({
        field: 'packages',
        code: 'package_name_has_space',
        message: `可选包 ${name} 里有空格：PACKAGES 是空白分隔的，这一条会被拆成 ${name.split(/\s+/).length} 个包名`,
      })
    }
  }
  return out
}
