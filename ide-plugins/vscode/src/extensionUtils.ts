import * as path from 'node:path'
import * as vscode from 'vscode'
import type { ClipStackManager } from './clipStack'
import { DEFAULT_MAX_CONTENT_SIZE_MB, resolveMaxContentLength } from './formatter'
import type { ResolvedTarget } from './targetCollector'

export type ProgressReporter = vscode.Progress<{ message?: string; increment?: number }>

export function getMaxContentConfig(): { sizeMB: number; maxLength: number } {
  const newCfg = vscode.workspace.getConfiguration('clipRelay')
  const inspected = newCfg.inspect<number>('maxContentSizeMB')
  const hasNewSetting =
    inspected !== undefined &&
    (inspected.globalValue !== undefined ||
      inspected.workspaceValue !== undefined ||
      inspected.workspaceFolderValue !== undefined)
  const raw = hasNewSetting
    ? newCfg.get<number>('maxContentSizeMB', DEFAULT_MAX_CONTENT_SIZE_MB)
    : vscode.workspace.getConfiguration('blockClip').get<number>('maxContentSizeMB', DEFAULT_MAX_CONTENT_SIZE_MB)
  const sizeMB = typeof raw === 'number' && Number.isFinite(raw) && raw >= 0 ? raw : DEFAULT_MAX_CONTENT_SIZE_MB
  return { sizeMB, maxLength: resolveMaxContentLength(sizeMB) }
}

export function getErrorMessage(error: unknown): string {
  if (error instanceof Error) {
    return error.message
  }
  return String(error)
}

export function getRelativePath(uri: vscode.Uri, workspaceFolder?: vscode.WorkspaceFolder): string {
  if (uri.scheme === 'untitled') {
    return path.basename(uri.path) || uri.toString()
  }
  const folder = workspaceFolder ?? vscode.workspace.getWorkspaceFolder(uri)
  if (!folder) {
    return path.basename(uri.fsPath)
  }
  const rel = path.relative(folder.uri.fsPath, uri.fsPath).replace(/\\/g, '/')
  const isMultiRoot = (vscode.workspace.workspaceFolders?.length ?? 0) > 1
  if (isMultiRoot) {
    return rel ? `${folder.name}/${rel}` : folder.name
  }
  return rel
}

export function createScanProgressCallback(progress: ProgressReporter): (totalFound: number) => void {
  let lastReportTime = 0
  return (totalFound: number) => {
    const now = Date.now()
    if (totalFound === 1 || now - lastReportTime >= 60) {
      lastReportTime = now
      progress.report({ message: vscode.l10n.t('Scanning files ({0} found)...', totalFound) })
    }
  }
}

export function createItemProgressCallback(
  progress: ProgressReporter
): (current: number, total: number, label: string) => void {
  let reportedPercent = 0
  let lastReportTime = 0
  return (current: number, total: number, label: string) => {
    if (total <= 0) return
    const nextPercent = Math.min(100, (current / total) * 100)
    const now = Date.now()
    if (current === 1 || current === total || nextPercent - reportedPercent >= 1 || now - lastReportTime >= 60) {
      const increment = Math.max(0, nextPercent - reportedPercent)
      reportedPercent = nextPercent
      lastReportTime = now
      progress.report({
        increment,
        message: `(${current}/${total}) ${label}`
      })
    }
  }
}

export function resolveTargetUris(clickedUri?: vscode.Uri, allSelectedUris?: vscode.Uri[]): vscode.Uri[] {
  if (allSelectedUris && allSelectedUris.length > 0) {
    return allSelectedUris
  }
  if (clickedUri) {
    return [clickedUri]
  }
  if (vscode.window.activeTextEditor?.document.uri) {
    return [vscode.window.activeTextEditor.document.uri]
  }
  return []
}

export async function classifyTargetUris(targetUris: vscode.Uri[]): Promise<ResolvedTarget<vscode.Uri>[]> {
  const statResults = await Promise.allSettled(
    targetUris.map((uri) =>
      uri.scheme === 'untitled'
        ? Promise.resolve({ type: vscode.FileType.File } as vscode.FileStat)
        : vscode.workspace.fs.stat(uri)
    )
  )
  return targetUris.map((item, index) => {
    const res = statResults[index]
    if (res.status !== 'fulfilled') {
      return { item, kind: 'unknown' as const }
    }
    if ((res.value.type & vscode.FileType.Directory) !== 0) {
      return { item, kind: 'directory' as const }
    }
    if ((res.value.type & vscode.FileType.File) !== 0) {
      return { item, kind: 'file' as const }
    }
    return { item, kind: 'unknown' as const }
  })
}

export function showStackExportSuccessWithClear(
  stackManager: ClipStackManager,
  message: string,
  level: 'info' | 'warning' = 'info'
): void {
  const clearBtn = vscode.l10n.t('Clear Stack')
  const promptPromise =
    level === 'warning'
      ? vscode.window.showWarningMessage(message, clearBtn)
      : vscode.window.showInformationMessage(message, clearBtn)

  void promptPromise.then((choice) => {
    if (choice === clearBtn) {
      stackManager.clear()
      vscode.window.showInformationMessage(vscode.l10n.t('Cleared clip stack.'))
    }
  })
}
