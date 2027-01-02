import * as path from 'node:path'
import * as vscode from 'vscode'
import type { ClipStackManager } from '../clipStack'
import {
  classifyTargetUris,
  createItemProgressCallback,
  getErrorMessage,
  getMaxContentConfig,
  getRelativePath,
  resolveTargetUris,
  showStackExportSuccessWithClear
} from '../extensionUtils'
import { collectTargetFileUris } from '../fileScanner'
import { formatLineRange, formatStats, getLanguage, normalizePathKey } from '../formatter'
import { findOpenDocument } from '../vscodeFileUtils'

export function registerStackCommands(stackManager: ClipStackManager): vscode.Disposable[] {
  // 3A. 将当前编辑器选中代码片段加入暂存栈（明确操作，绝不与侧边栏/Tab 混淆）
  const addSelectionToStackCommand = vscode.commands.registerCommand(
    'copy-code-with-path.addSelectionToStack',
    async () => {
      const editor = vscode.window.activeTextEditor
      if (!editor || editor.selection.isEmpty) {
        vscode.window.showWarningMessage(vscode.l10n.t('No text selected in the active editor.'))
        return
      }

      const doc = editor.document
      const selection = editor.selection
      const snippetText = doc.getText(selection)
      const lineRange = formatLineRange(selection.start.line, selection.end.line, selection.end.character)
      const relPath = getRelativePath(doc.uri)
      const lang = getLanguage(doc.uri.fsPath, doc.languageId)
      const preview = snippetText.trim().replace(/\s+/g, ' ').substring(0, 60)

      stackManager.addItem({
        id: `${doc.uri.fsPath}#${Date.now()}#${Math.random().toString(36).substring(2, 7)}`,
        uri: doc.uri,
        fsPath: doc.uri.fsPath,
        relativePath: relPath,
        language: lang,
        isSnippet: true,
        lineRange,
        snippetContent: snippetText,
        previewText: preview,
        addedAt: Date.now()
      })

      vscode.window.showInformationMessage(
        vscode.l10n.t('Added code snippet ({0}) to clip stack. Total: {1} item(s).', lineRange, stackManager.count())
      )
    }
  )

  // 3B. 添加文件或文件夹到暂存栈（无参数快捷键触发且有选区时，智能转调片段入栈；右键菜单明确入栈文件/文件夹）
  const addToStackCommand = vscode.commands.registerCommand(
    'copy-code-with-path.addToStack',
    async (clickedUri?: vscode.Uri, allSelectedUris?: vscode.Uri[]) => {
      const editor = vscode.window.activeTextEditor
      if (!clickedUri && (!allSelectedUris || allSelectedUris.length === 0) && editor && !editor.selection.isEmpty) {
        await vscode.commands.executeCommand('copy-code-with-path.addSelectionToStack')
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
        const resolvedTargets = await classifyTargetUris(targetUris)
        const hasDirectory = resolvedTargets.some((t) => t.kind === 'directory')

        const { files: fileUris, cancelled } = hasDirectory
          ? await vscode.window.withProgress(
              {
                location: vscode.ProgressLocation.Notification,
                title: vscode.l10n.t('Scanning folder files for Clip Stack...'),
                cancellable: true
              },
              (progress, token) => collectTargetFileUris(resolvedTargets, progress, token)
            )
          : await collectTargetFileUris(resolvedTargets)

        if (cancelled) {
          return
        }

        if (fileUris.length === 0) {
          vscode.window.showWarningMessage(vscode.l10n.t('No valid files found in the selection.'))
          return
        }

        const now = Date.now()
        const wholeFilePreview = vscode.l10n.t('Whole file content')
        const itemsToAdd = fileUris.map((uri) => {
          const relPath = getRelativePath(uri)
          const openDoc = findOpenDocument(uri)
          const lang = getLanguage(uri.fsPath, openDoc?.languageId)
          return {
            id: normalizePathKey(uri.fsPath),
            uri,
            fsPath: uri.fsPath,
            relativePath: relPath,
            language: lang,
            isSnippet: false,
            previewText: wholeFilePreview,
            addedAt: now
          }
        })
        const addedUniqueCount = stackManager.addItems(itemsToAdd)

        vscode.window.showInformationMessage(
          vscode.l10n.t('Added {0} file(s) to clip stack. Total: {1} item(s).', addedUniqueCount, stackManager.count())
        )
      } catch (error) {
        console.error(error)
        const message = getErrorMessage(error)
        vscode.window.showErrorMessage(vscode.l10n.t('Failed to add to clip stack: {0}', message))
      }
    }
  )

  // 4. 从暂存栈移除当前文件相关的所有条目
  const removeFromStackCommand = vscode.commands.registerCommand(
    'copy-code-with-path.removeFromStack',
    async (clickedUri?: vscode.Uri, allSelectedUris?: vscode.Uri[]) => {
      const targetUris = resolveTargetUris(clickedUri, allSelectedUris)
      if (targetUris.length === 0 || !targetUris[0]) {
        vscode.window.showErrorMessage(vscode.l10n.t('Cannot get file path.'))
        return
      }

      let removedCount = 0
      const resolvedTargets = await classifyTargetUris(targetUris)
      for (const target of resolvedTargets) {
        if (target.kind === 'directory') {
          removedCount += stackManager.removeByDirectory(target.item)
        } else {
          removedCount += stackManager.removeByUri(target.item)
        }
      }

      if (removedCount > 0) {
        vscode.window.showInformationMessage(
          vscode.l10n.t(
            'Removed {0} item(s) from clip stack. Remaining: {1} item(s).',
            removedCount,
            stackManager.count()
          )
        )
      } else {
        vscode.window.showWarningMessage(vscode.l10n.t('No matching items found in clip stack for this file.'))
      }
    }
  )

  // 5. 撤销/弹出暂存栈最后一条添加 (Pop Last Item)
  const popFromStackCommand = vscode.commands.registerCommand('copy-code-with-path.popFromStack', () => {
    const popped = stackManager.popItem()
    if (popped) {
      const desc = popped.lineRange ? `${popped.relativePath} (${popped.lineRange})` : popped.relativePath
      vscode.window.showInformationMessage(
        vscode.l10n.t('Popped last item: {0}. Remaining: {1} item(s).', desc, stackManager.count())
      )
    } else {
      vscode.window.showWarningMessage(vscode.l10n.t('Clip stack is already empty.'))
    }
  })

  // 6. 复制暂存栈中的所有代码（附带估算体积/Token 及一键清空按钮）
  const copyStackCommand = vscode.commands.registerCommand('copy-code-with-path.copyStack', async () => {
    if (stackManager.count() === 0) {
      vscode.window.showWarningMessage(vscode.l10n.t('Clip stack is empty. Add files or snippets first.'))
      return
    }

    try {
      const { sizeMB, maxLength } = getMaxContentConfig()
      const {
        content: finalContent,
        processedCount,
        stoppedEarly,
        cancelled
      } = stackManager.count() > 1
        ? await vscode.window.withProgress(
            {
              location: vscode.ProgressLocation.Notification,
              title: vscode.l10n.t('Formatting and copying Clip Stack...'),
              cancellable: true
            },
            (progress, token) => {
              const reportItem = createItemProgressCallback(progress)
              return stackManager.formatAll(maxLength, {
                isCancelled: () => token.isCancellationRequested,
                onProgress: (current, total, item) => reportItem(current, total, path.basename(item.relativePath))
              })
            }
          )
        : await stackManager.formatAll(maxLength)

      if (cancelled) {
        return
      }

      if (processedCount === 0) {
        vscode.window.showWarningMessage(
          stoppedEarly
            ? vscode.l10n.t('No items copied from clip stack. Content exceeds the {0}MB limit.', sizeMB)
            : vscode.l10n.t('No readable files remain in the clip stack.')
        )
        return
      }

      await vscode.env.clipboard.writeText(finalContent)
      const contentStats = formatStats(finalContent)
      if (stoppedEarly) {
        showStackExportSuccessWithClear(
          stackManager,
          vscode.l10n.t(
            'Copied {0} item(s) from clip stack [{1}]. Some were skipped due to size limits.',
            processedCount,
            contentStats
          ),
          'warning'
        )
      } else {
        showStackExportSuccessWithClear(
          stackManager,
          vscode.l10n.t('Copied all {0} item(s) from clip stack [{1}]!', processedCount, contentStats)
        )
      }
    } catch (error) {
      console.error(error)
      const message = getErrorMessage(error)
      vscode.window.showErrorMessage(vscode.l10n.t('Failed to copy file content: {0}', message))
    }
  })

  // 7. 清空暂存栈
  const clearStackCommand = vscode.commands.registerCommand('copy-code-with-path.clearStack', () => {
    if (stackManager.count() === 0) {
      vscode.window.showInformationMessage(vscode.l10n.t('Clip stack is already empty.'))
      return
    }
    stackManager.clear()
    vscode.window.showInformationMessage(vscode.l10n.t('Cleared clip stack.'))
  })

  // 8. 交互式查看与管理暂存栈 (QuickPick)
  const manageStackCommand = vscode.commands.registerCommand('copy-code-with-path.manageStack', async () => {
    const items = stackManager.getItems()
    if (items.length === 0) {
      vscode.window.showInformationMessage(vscode.l10n.t('Clip stack is empty. Add files or snippets first.'))
      return
    }

    interface StackQuickPickItem extends vscode.QuickPickItem {
      clipId?: string
      action?: 'sendToRelay' | 'copyAsArchive' | 'copy' | 'clear'
    }

    const stackCountDesc = vscode.l10n.t('{0} item(s) in stack', items.length)
    const qpItems: StackQuickPickItem[] = [
      {
        label: `$(send) ${vscode.l10n.t('Send Clip Stack Directly to ClipRelay')}`,
        description: stackCountDesc,
        action: 'sendToRelay'
      },
      {
        label: `$(file-zip) ${vscode.l10n.t('Copy Clip Stack as Full Archive (with Images/Binaries)')}`,
        description: stackCountDesc,
        action: 'copyAsArchive'
      },
      {
        label: `$(copy) ${vscode.l10n.t('Copy All Stack Content to Clipboard')}`,
        description: stackCountDesc,
        action: 'copy'
      },
      {
        label: `$(trash) ${vscode.l10n.t('Clear Entire Clip Stack')}`,
        action: 'clear'
      },
      {
        label: '',
        kind: vscode.QuickPickItemKind.Separator
      }
    ]

    items.forEach((item, index) => {
      const tag = item.isSnippet ? `(${item.lineRange})` : `(${vscode.l10n.t('Whole file')})`
      qpItems.push({
        label: `${index + 1}. $(file-code) ${item.relativePath} ${tag}`,
        description: item.previewText,
        clipId: item.id,
        buttons: [
          {
            iconPath: new vscode.ThemeIcon('trash'),
            tooltip: vscode.l10n.t('Remove this item from stack')
          }
        ]
      })
    })

    const qp = vscode.window.createQuickPick<StackQuickPickItem>()
    qp.title = vscode.l10n.t('Clip Stack Manager ({0} items)', items.length)
    qp.placeholder = vscode.l10n.t('Select an item to view, or click the trash button to delete it')
    qp.items = qpItems

    qp.onDidHide(() => {
      qp.dispose()
    })

    qp.onDidTriggerItemButton((e) => {
      if (e.item.clipId) {
        stackManager.removeById(e.item.clipId)
        vscode.window.showInformationMessage(vscode.l10n.t('Removed selected item from clip stack.'))
        qp.hide()
        if (stackManager.count() > 0) {
          vscode.commands.executeCommand('copy-code-with-path.manageStack')
        }
      }
    })

    qp.onDidAccept(async () => {
      const selected = qp.selectedItems[0]
      qp.hide()
      if (!selected) return

      if (selected.action === 'sendToRelay') {
        vscode.commands.executeCommand('copy-code-with-path.sendStackToRelay')
      } else if (selected.action === 'copyAsArchive') {
        vscode.commands.executeCommand('copy-code-with-path.copyStackAsArchive')
      } else if (selected.action === 'copy') {
        vscode.commands.executeCommand('copy-code-with-path.copyStack')
      } else if (selected.action === 'clear') {
        vscode.commands.executeCommand('copy-code-with-path.clearStack')
      } else if (selected.clipId) {
        const item = items.find((i) => i.id === selected.clipId)
        if (item) {
          try {
            const doc = await vscode.workspace.openTextDocument(item.uri)
            const ed = await vscode.window.showTextDocument(doc)
            if (item.lineRange) {
              const match = item.lineRange.match(/\d+/)
              if (match) {
                const lineNum = Math.min(Math.max(0, parseInt(match[0], 10) - 1), Math.max(0, doc.lineCount - 1))
                const pos = new vscode.Position(lineNum, 0)
                ed.selection = new vscode.Selection(pos, pos)
                ed.revealRange(new vscode.Range(pos, pos), vscode.TextEditorRevealType.InCenter)
              }
            }
          } catch {
            vscode.window.showWarningMessage(vscode.l10n.t('File no longer exists: {0}', item.relativePath))
          }
        }
      }
    })

    qp.show()
  })

  return [
    addSelectionToStackCommand,
    addToStackCommand,
    removeFromStackCommand,
    popFromStackCommand,
    copyStackCommand,
    clearStackCommand,
    manageStackCommand
  ]
}
