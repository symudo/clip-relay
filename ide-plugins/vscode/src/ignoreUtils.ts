import * as path from 'node:path'
import type ignore from 'ignore'

export interface ScopedIgnore {
  baseDir: string
  ig: ReturnType<typeof ignore>
}

/**
 * 计算目标路径相对于基准目录的 POSIX 相对路径；若目标位于基准目录之外（或与基准目录相同）则返回 null。
 * 使用严格路径边界判定（`..` 或 `../`），避免误伤 `..config` 等以双点开头的合法名称。
 */
export function getRelativeSubpath(baseDir: string, targetPath: string): string | null {
  const rel = path.relative(baseDir, targetPath).replace(/\\/g, '/')
  if (!rel || rel === '..' || rel.startsWith('../') || path.isAbsolute(rel)) {
    return null
  }
  return rel
}

/**
 * 按由外到内的作用域顺序判定目标是否被忽略，允许内层 `.gitignore` 使用否定规则（`!pattern`）覆盖外层规则。
 */
export function isIgnoredByScopes(entryFsPath: string, isDirectory: boolean, scopes: ScopedIgnore[]): boolean {
  let ignored = false
  for (const scope of scopes) {
    const rel = getRelativeSubpath(scope.baseDir, entryFsPath)
    if (!rel) {
      continue
    }
    const candidate = isDirectory ? `${rel}/` : rel
    const res = scope.ig.test(candidate)
    if (res.ignored) {
      ignored = true
    } else if (res.unignored) {
      ignored = false
    }
  }
  return ignored
}
