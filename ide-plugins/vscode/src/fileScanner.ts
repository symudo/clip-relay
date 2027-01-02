import * as fs from 'node:fs/promises'
import ignore from 'ignore'
import * as vscode from 'vscode'
import { createScanProgressCallback, type ProgressReporter } from './extensionUtils'
import { isSensitiveFile, normalizePathKey } from './formatter'
import { getRelativeSubpath, isIgnoredByScopes, type ScopedIgnore } from './ignoreUtils'
import { collectMixedTargets, type ResolvedTarget } from './targetCollector'

export const DEFAULT_IGNORES = [
  '.git',
  'node_modules',
  'dist',
  'build',
  'out',
  'coverage',
  '.vscode',
  '.idea',
  'package-lock.json',
  'yarn.lock',
  'pnpm-lock.yaml',
  'bun.lockb',
  '.DS_Store'
]

export async function readGitIgnoreScope(dirUri: vscode.Uri, includeDefaults = false): Promise<ScopedIgnore | null> {
  const ig = ignore()
  let hasRules = false

  if (includeDefaults) {
    ig.add(DEFAULT_IGNORES)
    hasRules = true

    // 尊重 VS Code 侧边栏资源管理器隐藏规则（files.exclude），逐条加载防止单条异常模式拖垮整组规则
    try {
      const filesExclude = vscode.workspace.getConfiguration('files', dirUri).get<Record<string, boolean>>('exclude')
      if (filesExclude && typeof filesExclude === 'object') {
        for (const [rawPattern, enabled] of Object.entries(filesExclude)) {
          if (enabled !== true) continue
          const pattern = rawPattern.trim()
          if (pattern.length === 0 || pattern.startsWith('!')) continue
          try {
            ig.add(pattern)
          } catch {
            // 忽略 ignore 库不识别的特殊 glob 模式
          }
        }
      }
    } catch {
      // 忽略配置读取异常
    }
  }

  try {
    const gitignoreUri = vscode.Uri.joinPath(dirUri, '.gitignore')
    const bytes = await vscode.workspace.fs.readFile(gitignoreUri)
    ig.add(Buffer.from(bytes).toString('utf8'))
    hasRules = true
  } catch {
    // 无 .gitignore 时静默处理
  }

  if (includeDefaults) {
    // 遵循 Git 优先级规范：.git/info/exclude（本地私有忽略规则）在 .gitignore 之后加载
    try {
      const gitExcludeUri = vscode.Uri.joinPath(dirUri, '.git', 'info', 'exclude')
      const bytes = await vscode.workspace.fs.readFile(gitExcludeUri)
      ig.add(Buffer.from(bytes).toString('utf8'))
    } catch {
      // 无 .git/info/exclude 时静默处理
    }
  }

  return hasRules ? { baseDir: dirUri.fsPath, ig } : null
}

export async function isSymbolicLinkUri(uri: vscode.Uri): Promise<boolean> {
  if (uri.scheme === 'file') {
    try {
      const stat = await fs.lstat(uri.fsPath)
      if (stat.isSymbolicLink()) {
        return true
      }
    } catch {
      // Fall through to workspace.fs.stat
    }
  }
  try {
    const stat = await vscode.workspace.fs.stat(uri)
    return (stat.type & vscode.FileType.SymbolicLink) !== 0
  } catch {
    return false
  }
}

export async function getAllFileUris(
  directoryUri: vscode.Uri,
  scopes: ScopedIgnore[],
  visitedRealDirs: Set<string>,
  onFileFound?: (totalFound: number, fileUri: vscode.Uri) => void,
  token?: vscode.CancellationToken,
  counter: { count: number } = { count: 0 }
): Promise<vscode.Uri[]> {
  if (token?.isCancellationRequested) {
    return []
  }

  try {
    const realDir = normalizePathKey(await fs.realpath(directoryUri.fsPath))
    if (visitedRealDirs.has(realDir)) {
      return []
    }
    visitedRealDirs.add(realDir)
  } catch {
    const fallbackKey = normalizePathKey(directoryUri.fsPath)
    if (visitedRealDirs.has(fallbackKey)) {
      return []
    }
    visitedRealDirs.add(fallbackKey)
  }

  let activeScopes = scopes
  const dirKey = normalizePathKey(directoryUri.fsPath)
  if (!scopes.some((s) => normalizePathKey(s.baseDir) === dirKey)) {
    const localScope = await readGitIgnoreScope(directoryUri, false)
    if (localScope) {
      activeScopes = [...scopes, localScope]
    }
  }

  const allFiles: vscode.Uri[] = []
  let entries: [string, vscode.FileType][]
  try {
    entries = await vscode.workspace.fs.readDirectory(directoryUri)
  } catch {
    return []
  }

  for (const [name, type] of entries) {
    if (token?.isCancellationRequested) {
      return []
    }

    if ((type & vscode.FileType.SymbolicLink) !== 0) {
      continue
    }

    const entryUri = vscode.Uri.joinPath(directoryUri, name)
    const isDir = (type & vscode.FileType.Directory) !== 0
    const isFile = (type & vscode.FileType.File) !== 0

    if (isIgnoredByScopes(entryUri.fsPath, isDir, activeScopes)) {
      continue
    }

    if (isDir) {
      const subFiles = await getAllFileUris(entryUri, activeScopes, visitedRealDirs, onFileFound, token, counter)
      for (const file of subFiles) {
        allFiles.push(file)
      }
    } else if (isFile) {
      if (isSensitiveFile(entryUri.fsPath)) {
        continue
      }
      allFiles.push(entryUri)
      counter.count++
      onFileFound?.(counter.count, entryUri)
    }
  }

  return allFiles
}

export async function collectFolderFileUris(
  folderUri: vscode.Uri,
  workspaceFolder: vscode.WorkspaceFolder | undefined,
  onFileFound?: (totalFound: number, fileUri: vscode.Uri) => void,
  token?: vscode.CancellationToken,
  counter: { count: number } = { count: 0 }
): Promise<vscode.Uri[]> {
  if (token?.isCancellationRequested) {
    return []
  }

  const isWorkspaceRoot =
    workspaceFolder !== undefined && normalizePathKey(folderUri.fsPath) === normalizePathKey(workspaceFolder.uri.fsPath)
  if (!isWorkspaceRoot && (await isSymbolicLinkUri(folderUri))) {
    return []
  }

  const scopes: ScopedIgnore[] = []

  if (workspaceFolder) {
    const rootScope = await readGitIgnoreScope(workspaceFolder.uri, true)
    if (rootScope) {
      scopes.push(rootScope)
    }

    const relToRoot = getRelativeSubpath(workspaceFolder.uri.fsPath, folderUri.fsPath)
    if (relToRoot) {
      const parts = relToRoot.split('/').filter(Boolean)
      let currentUri = workspaceFolder.uri
      // 先加载严格父级目录的 .gitignore，不含目标目录自身
      for (let i = 0; i < parts.length - 1; i++) {
        if (token?.isCancellationRequested) {
          return []
        }
        currentUri = vscode.Uri.joinPath(currentUri, parts[i])
        const midScope = await readGitIgnoreScope(currentUri, false)
        if (midScope) {
          scopes.push(midScope)
        }
      }

      // 若用户显式选中了被父级规则或默认规则忽略的目录（如 .vscode、dist），以该目录自身为根应用忽略规则
      if (isIgnoredByScopes(folderUri.fsPath, true, scopes)) {
        const selfScope = await readGitIgnoreScope(folderUri, true)
        return getAllFileUris(folderUri, selfScope ? [selfScope] : [], new Set<string>(), onFileFound, token, counter)
      }

      if (token?.isCancellationRequested) {
        return []
      }
      const targetScope = await readGitIgnoreScope(folderUri, false)
      if (targetScope) {
        scopes.push(targetScope)
      }
    }
  } else {
    const localScope = await readGitIgnoreScope(folderUri, true)
    if (localScope) {
      scopes.push(localScope)
    }
  }

  return getAllFileUris(folderUri, scopes, new Set<string>(), onFileFound, token, counter)
}

export async function collectTargetFileUris(
  resolvedTargets: readonly ResolvedTarget<vscode.Uri>[],
  progress?: ProgressReporter,
  token?: vscode.CancellationToken
): Promise<{ files: vscode.Uri[]; cancelled: boolean }> {
  const onScanFile = progress ? createScanProgressCallback(progress) : undefined
  return collectMixedTargets(resolvedTargets, {
    getPath: (uri) => (uri.scheme === 'file' ? uri.fsPath : uri.toString()),
    collectDirectory: (dirUri, onDiscoverFile) =>
      collectFolderFileUris(
        dirUri,
        vscode.workspace.getWorkspaceFolder(dirUri),
        onDiscoverFile ? (_count, fileUri) => onDiscoverFile(fileUri) : undefined,
        token
      ),
    isCancelled: () => Boolean(token?.isCancellationRequested),
    onFileFound: onScanFile
  })
}
