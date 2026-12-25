import { normalizePathKey } from './formatter'

export type TargetKind = 'file' | 'directory' | 'unknown'

export interface ResolvedTarget<T> {
  item: T
  kind: TargetKind
}

export interface CollectMixedTargetsOptions<T> {
  getPath: (item: T) => string
  collectDirectory: (dir: T, onDiscoverFile?: (file: T) => void) => Promise<T[]>
  isCancelled?: () => boolean
  onFileFound?: (uniqueCount: number) => void
  isCaseInsensitive?: boolean
}

export interface CollectMixedTargetsResult<T> {
  files: T[]
  cancelled: boolean
}

/**
 * 按归一化路径键保序去重（首次出现优先），兼容 Windows 盘符大小写与斜杠差异。
 */
export function deduplicateByPath<T>(
  items: Iterable<T>,
  getPath: (item: T) => string,
  isCaseInsensitive?: boolean
): T[] {
  const seen = new Set<string>()
  const unique: T[] = []
  for (const item of items) {
    const key = normalizePathKey(getPath(item), isCaseInsensitive)
    if (!seen.has(key)) {
      seen.add(key)
      unique.push(item)
    }
  }
  return unique
}

/**
 * 收集并保序去重混合目标列表（普通文件 + 目录）：
 * - 普通文件直接保留（不受目录级忽略/敏感规则过滤）
 * - 目录通过 collectDirectory 递归收集（支持实时发现回调与中途取消）
 * - 按 normalizePathKey 全程去重，避免同时选中父子目录或目录及其内部文件时重复复制
 */
export async function collectMixedTargets<T>(
  targets: readonly ResolvedTarget<T>[],
  options: CollectMixedTargetsOptions<T>
): Promise<CollectMixedTargetsResult<T>> {
  const { getPath, collectDirectory, isCancelled, onFileFound, isCaseInsensitive } = options
  const seen = new Set<string>()
  const files: T[] = []

  const addUnique = (file: T): void => {
    const key = normalizePathKey(getPath(file), isCaseInsensitive)
    if (!seen.has(key)) {
      seen.add(key)
      files.push(file)
      onFileFound?.(files.length)
    }
  }

  for (const target of targets) {
    if (isCancelled?.()) {
      return { files: [], cancelled: true }
    }
    if (target.kind === 'file') {
      addUnique(target.item)
    } else if (target.kind === 'directory') {
      const dirFiles = await collectDirectory(target.item, addUnique)
      if (isCancelled?.()) {
        return { files: [], cancelled: true }
      }
      for (const file of dirFiles) {
        addUnique(file)
      }
    }
  }

  if (isCancelled?.()) {
    return { files: [], cancelled: true }
  }

  return { files, cancelled: false }
}
