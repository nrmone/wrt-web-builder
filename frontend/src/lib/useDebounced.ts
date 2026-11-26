import { useEffect, useState } from 'react'

/** 输入防抖。搜索机型/包都是打后端，逐字符发请求既慢又容易被当成刷接口。 */
export function useDebounced<T>(value: T, delay = 250): T {
  const [debounced, setDebounced] = useState(value)
  useEffect(() => {
    const t = setTimeout(() => setDebounced(value), delay)
    return () => clearTimeout(t)
  }, [value, delay])
  return debounced
}
