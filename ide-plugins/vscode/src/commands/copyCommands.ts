import * as path from 'node:path'
import * as vscode from 'vscode'
import {
  classifyTargetUris,
  createItemProgressCallback,
  createScanProgressCallback,
  getErrorMessage,
  getMaxContentConfig,
  getRelativePath,
  type ProgressReporter,
  resolveTargetUris
} from '../extensionUtils'
import { collectFolderFileUris, collectTargetFileUris } from '../fileScanner'
import {
  BLOCK_SEPARATOR,
  formatFileBlock,
  formatLineRange,
  formatStats,
  getLanguage,
  isBinaryFile,
  sanitizeForClipboard
} from '../formatter'
import { readTextFileWithBudget } from '../vscodeFileUtils'

export interface ProcessUrisResult {
  content: string
  processedCount: number
  stoppedEarly: boolean
  skippedMissingCount: number
  firstProcessedPath?: string
  cancelled?: boolean
}

export async function getFormattedFileString(
  fileUri: vscode.Uri,
  remainingBudget: number
): Promise<{ status: 'ok'; block: string } | { status: 'missing' } | { status: 'too_large' }> {
  const relativePath = getRelativePath(fileUri)

  if (fileUri.scheme !== 'untitled' && isBinaryFile(fileUri.fsPath)) {
    const block = `File: ${relativePath}\n`
    return block.length > remainingBudget ? { status: 'too_large' } : { status: 'ok', block }
  }

  const readResult = await readTextFileWithBudget(fileUri, remainingBudget)
  if (readResult.status === 'missing') {
    return { status: 'missing' }
  }
  if (readResult.status === 'too_large') {
    return { status: 'too_large' }
  }
  if (readResult.status === 'binary') {
    const block = `File: ${relativePath}\n`
    return block.length > remainingBudget ? { status: 'too_large' } : { status: 'ok', block }
  }

  const language = getLanguage(fileUri.fsPath, readResult.languageId)
  const block = formatFileBlock(relativePath, language, readResult.content)
  if (block.length > remainingBudget) {
    return { status: 'too_large' }
  }
  return { status: 'ok', block }
}

export async function processUris(
  uris: vscode.Uri[],
  maxLength: number,
  progress?: ProgressReporter,
  token?: vscode.CancellationToken
): Promise<ProcessUrisResult> {
  const allFormattedContents: string[] = []
  let currentLength = 0
  let stoppedEarly = false
  let skippedMissingCount = 0
  let firstProcessedPath: string | undefined
  const total = uris.length
  const reportItem = progress ? createItemProgressCallback(progress) : undefined

  for (let i = 0; i < total; i++) {
    if (token?.isCancellationRequested) {
      return {
        content: '',
        processedCount: 0,
        stoppedEarly: false,
        skippedMissingCount,
        cancelled: true
      }
    }

    const uri = uris[i]
    const displayName = uri.scheme === 'untitled' ? getRelativePath(uri) : path.basename(uri.fsPath)
    reportItem?.(i + 1, total, displayName)

    const separatorLength = allFormattedContents.length > 0 ? BLOCK_SEPARATOR.length : 0
    const remaining = maxLength - currentLength - separatorLength
    if (remaining <= 0) {
      stoppedEarly = true
      break
    }

    const result = await getFormattedFileString(uri, remaining)

    if (token?.isCancellationRequested) {
      return {
        content: '',
        processedCount: 0,
        stoppedEarly: false,
        skippedMissingCount,
        cancelled: true
      }
    }

    if (result.status === 'missing') {
      skippedMissingCount++
      continue
    }
    if (result.status === 'too_large') {
      stoppedEarly = true
      break
    }

    if (!firstProcessedPath) {
      firstProcessedPath = uri.scheme === 'untitled' ? getRelativePath(uri) : uri.fsPath
    }
    allFormattedContents.push(result.block)
    currentLength += separatorLength + result.block.length
  }

  const finalContent = sanitizeForClipboard(allFormattedContents.join(BLOCK_SEPARATOR))
  return {
    content: finalContent,
    processedCount: allFormattedContents.length,
    stoppedEarly,
    skippedMissingCount,
    firstProcessedPath,
    cancelled: false
  }
}

export async function copyMixedTargetUris(targetUris: vscode.Uri[]): Promise<void> {
  const resolvedTargets = await classifyTargetUris(targetUris)
  const hasDirectory = resolvedTargets.some((t) => t.kind === 'directory')
  const { sizeMB, maxLength } = getMaxContentConfig()

  let runResult: { cancelled: boolean; empty: boolean; firstFileUri?: vscode.Uri; result?: ProcessUrisResult }

  if (hasDirectory) {
    runResult = await vscode.window.withProgress(
      {
        location: vscode.ProgressLocation.Notification,
        title: vscode.l10n.t('Copying selected files...'),
        cancellable: true
      },
      async (progress, token) => {
        const collected = await collectTargetFileUris(resolvedTargets, progress, token)
        if (collected.cancelled || token.isCancellationRequested) {
          return { cancelled: true, empty: false }
        }
        if (collected.files.length === 0) {
          return { cancelled: false, empty: true }
        }
        const res = await processUris(collected.files, maxLength, progress, token)
        return {
          cancelled: Boolean(res.cancelled),
          empty: false,
          firstFileUri: collected.files[0],
          result: res
        }
      }
    )
  } else {
    const { files: fileUris } = await collectTargetFileUris(resolvedTargets)
    if (fileUris.length === 0) {
      vscode.window.showWarningMessage(vscode.l10n.t('No valid files found in the selection.'))
      return
    }

    const res =
      fileUris.length > 1
        ? await vscode.window.withProgress(
            {
              location: vscode.ProgressLocation.Notification,
              title: vscode.l10n.t('Copying selected files...'),
              cancellable: true
            },
            (progress, token) => processUris(fileUris, maxLength, progress, token)
          )
        : await processUris(fileUris, maxLength)

    runResult = {
      cancelled: Boolean(res.cancelled),
      empty: false,
      firstFileUri: fileUris[0],
      result: res
    }
  }

  if (runResult.cancelled) {
    return
  }
  if (runResult.empty || !runResult.result) {
    vscode.window.showWarningMessage(vscode.l10n.t('No valid files found in the selection.'))
    return
  }

  const { content: finalContent, processedCount, stoppedEarly, firstProcessedPath } = runResult.result

  if (processedCount === 0) {
    vscode.window.showWarningMessage(
      stoppedEarly
        ? vscode.l10n.t('No files copied. File size exceeds the {0}MB limit.', sizeMB)
        : vscode.l10n.t('No valid files found in the selection.')
    )
    return
  }

  await vscode.env.clipboard.writeText(finalContent)
  const contentStats = formatStats(finalContent)

  if (stoppedEarly) {
    vscode.window.showWarningMessage(
      vscode.l10n.t(
        'Copied {0} file(s) [{1}]. Some files were skipped due to size limits.',
        processedCount,
        contentStats
      )
    )
  } else if (processedCount > 1) {
    vscode.window.showInformationMessage(
      vscode.l10n.t('Copied contents of {0} file(s) [{1}].', processedCount, contentStats)
    )
  } else {
    const copiedName = path.basename(firstProcessedPath ?? runResult.firstFileUri?.fsPath ?? '')
    vscode.window.showInformationMessage(vscode.l10n.t('Code copied: {0} [{1}]', copiedName, contentStats))
  }
}

export function registerCopyCommands(): vscode.Disposable[] {
  // 0. 直接复制选中代码片段（带相对路径与行号）
  const copySelectionCommand = vscode.commands.registerCommand('copy-code-with-path.copySelection', async () => {
    const editor = vscode.window.activeTextEditor
    if (!editor || editor.selection.isEmpty) {
      vscode.window.showWarningMessage(vscode.l10n.t('No text selected in the active editor.'))
      return
    }

    try {
      const { sizeMB, maxLength } = getMaxContentConfig()
      const doc = editor.document
      const selection = editor.selection
      const snippetText = doc.getText(selection)
      const lineRange = formatLineRange(selection.start.line, selection.end.line, selection.end.character)
      const relPath = getRelativePath(doc.uri)
      const lang = getLanguage(doc.uri.fsPath, doc.languageId)
      const formatted = sanitizeForClipboard(formatFileBlock(relPath, lang, snippetText, lineRange))

      if (formatted.length > maxLength) {
        vscode.window.showWarningMessage(vscode.l10n.t('Selected content exceeds the {0}MB size limit.', sizeMB))
        return
      }

      await vscode.env.clipboard.writeText(formatted)
      const stats = formatStats(formatted)
      vscode.window.showInformationMessage(
        vscode.l10n.t('Snippet copied: {0} ({1}) [{2}]', path.basename(relPath), lineRange, stats)
      )
    } catch (error) {
      console.error(error)
      const message = getErrorMessage(error)
      vscode.window.showErrorMessage(vscode.l10n.t('Failed to copy file content: {0}', message))
    }
  })

  // 1. 复制单文件 / 多文件 / 混合目标（无参数快捷键触发且有选区时，智能复制选中片段）
  const copyCodeCommand = vscode.commands.registerCommand(
    'copy-code-with-path.copyCode',
    async (clickedUri?: vscode.Uri, allSelectedUris?: vscode.Uri[]) => {
      const editor = vscode.window.activeTextEditor
      if (!clickedUri && (!allSelectedUris || allSelectedUris.length === 0) && editor && !editor.selection.isEmpty) {
        await vscode.commands.executeCommand('copy-code-with-path.copySelection')
        return
      }

      const targetUris = resolveTargetUris(clickedUri, allSelectedUris)
      if (targetUris.length === 0 || !targetUris[0]) {
        vscode.window.showErrorMessage(
          vscode.l10n.t('Cannot get file path. Please use from the explorer or an editor tab.')
        )
        return
      }

      try {
        await copyMixedTargetUris(targetUris)
      } catch (error) {
        console.error(error)
        const message = getErrorMessage(error)
        vscode.window.showErrorMessage(vscode.l10n.t('Failed to copy file content: {0}', message))
      }
    }
  )

  // 2. 复制文件夹（支持多选文件夹或混合目标、空白处右键及命令面板自动回退到工作区根目录）
  const copyFolderCodeCommand = vscode.commands.registerCommand(
    'copy-code-with-path.copyFolderCode',
    async (folderUri?: vscode.Uri, allSelectedUris?: vscode.Uri[]) => {
      if (allSelectedUris && allSelectedUris.length > 1) {
        try {
          await copyMixedTargetUris(allSelectedUris)
        } catch (error) {
          console.error(error)
          const message = getErrorMessage(error)
          vscode.window.showErrorMessage(vscode.l10n.t('Failed to copy folder content: {0}', message))
        }
        return
      }

      let targetFolderUri = folderUri ?? allSelectedUris?.[0]
      if (!targetFolderUri) {
        const folders = vscode.workspace.workspaceFolders
        if (!folders || folders.length === 0) {
          vscode.window.showErrorMessage(vscode.l10n.t('Cannot get folder path. Please use from the file explorer.'))
          return
        }
        if (folders.length === 1) {
          targetFolderUri = folders[0].uri
        } else {
          const picked = await vscode.window.showQuickPick(
            folders.map((f) => ({
              label: f.name,
              description: f.uri.fsPath,
              uri: f.uri
            })),
            { placeHolder: vscode.l10n.t('Select a workspace root folder to copy') }
          )
          if (!picked) {
            return
          }
          targetFolderUri = picked.uri
        }
      }

      try {
        const workspaceFolder = vscode.workspace.getWorkspaceFolder(targetFolderUri)
        if (!workspaceFolder) {
          vscode.window.showErrorMessage(vscode.l10n.t('Cannot determine the workspace folder.'))
          return
        }

        const folderName = path.basename(targetFolderUri.fsPath) || targetFolderUri.fsPath
        const { sizeMB, maxLength } = getMaxContentConfig()

        const runResult = await vscode.window.withProgress(
          {
            location: vscode.ProgressLocation.Notification,
            title: vscode.l10n.t("Copying files from folder '{0}'...", folderName),
            cancellable: true
          },
          async (progress, token) => {
            const onScanFile = createScanProgressCallback(progress)
            const allFileUris = await collectFolderFileUris(targetFolderUri, workspaceFolder, onScanFile, token)
            if (token.isCancellationRequested) {
              return { cancelled: true as const, empty: false, result: undefined }
            }
            if (allFileUris.length === 0) {
              return { cancelled: false as const, empty: true, result: undefined }
            }
            const res = await processUris(allFileUris, maxLength, progress, token)
            return { cancelled: Boolean(res.cancelled), empty: false, result: res }
          }
        )

        if (runResult.cancelled) {
          return
        }
        if (runResult.empty || !runResult.result) {
          vscode.window.showWarningMessage(vscode.l10n.t('The selected folder is empty or contains no copyable files.'))
          return
        }

        const { content: finalContent, processedCount, stoppedEarly } = runResult.result

        if (processedCount === 0) {
          vscode.window.showWarningMessage(
            stoppedEarly
              ? vscode.l10n.t('No files copied. File size exceeds the {0}MB limit.', sizeMB)
              : vscode.l10n.t('The selected folder is empty or contains no copyable files.')
          )
          return
        }

        await vscode.env.clipboard.writeText(finalContent)
        const contentStats = formatStats(finalContent)

        if (stoppedEarly) {
          vscode.window.showWarningMessage(
            vscode.l10n.t(
              "Copied {1} item(s) from folder '{0}' [{2}]. Some files were skipped due to size limits.",
              folderName,
              processedCount,
              contentStats
            )
          )
        } else {
          vscode.window.showInformationMessage(
            vscode.l10n.t("Copied {1} item(s) from folder '{0}' [{2}].", folderName, processedCount, contentStats)
          )
        }
      } catch (error) {
        console.error(error)
        const message = getErrorMessage(error)
        vscode.window.showErrorMessage(vscode.l10n.t('Failed to copy folder content: {0}', message))
      }
    }
  )

  return [copySelectionCommand, copyCodeCommand, copyFolderCodeCommand]
}
