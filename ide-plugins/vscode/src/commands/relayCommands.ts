import * as path from 'node:path'
import * as vscode from 'vscode'
import { formatBytes } from '../../../../protocol/ts/fileNaming'
import { readUriBytesDirtyFirst } from '../archiveExporter'
import type { ClipStackManager } from '../clipStack'
import {
  classifyTargetUris,
  getErrorMessage,
  getMaxContentConfig,
  getRelativePath,
  showStackExportSuccessWithClear
} from '../extensionUtils'
import { collectTargetFileUris } from '../fileScanner'
import { formatFileBlock, formatLineRange, getLanguage, sanitizeForClipboard } from '../formatter'
import {
  buildIngestRequestFromTargets,
  type IngestPipeEntry,
  type IngestPipeRequest,
  pushToRelayWithAutoStart
} from '../relayPipeClient'
import { formatRelayPipeError } from '../relayPipeMessages'
import { buildMergedStackEntries, toIngestPipeEntries } from '../stackEntryBuilder'
import { findOpenDocument } from '../vscodeFileUtils'

export function registerRelayCommands(stackManager: ClipStackManager): vscode.Disposable[] {
  const sendToRelayCommand = vscode.commands.registerCommand(
    'copy-code-with-path.sendToRelay',
    async (uri?: vscode.Uri, uris?: vscode.Uri[]) => {
      const editor = vscode.window.activeTextEditor
      // If invoked from editor with an active selection and no multi-selection from Explorer, send the selection directly
      const hasExplorerTargets = Array.isArray(uris) && uris.length > 0
      const invokedOnActiveEditor =
        !hasExplorerTargets && editor && (!uri || uri.toString() === editor.document.uri.toString())

      let request: IngestPipeRequest | null = null
      let fallbackCommand = 'copy-code-with-path.copyAsArchive'

      if (invokedOnActiveEditor && editor && !editor.selection.isEmpty) {
        const doc = editor.document
        const selection = editor.selection
        const relPath = getRelativePath(doc.uri)
        const lineRange = formatLineRange(selection.start.line, selection.end.line, selection.end.character)
        const selectedText = doc.getText(selection)
        const lang = getLanguage(doc.uri.fsPath || doc.fileName, doc.languageId)
        const block = sanitizeForClipboard(formatFileBlock(relPath, lang, selectedText, lineRange))
        request = {
          method: 'ingestText',
          text: block,
          title: `${path.basename(relPath)} (${lineRange})`,
          source: 'VS Code'
        }
        fallbackCommand = 'copy-code-with-path.copySelection'
      } else {
        const targetUris: vscode.Uri[] = []
        if (uris && uris.length > 0) {
          targetUris.push(...uris)
        } else if (uri) {
          targetUris.push(uri)
        } else if (editor) {
          targetUris.push(editor.document.uri)
        } else {
          const folders = vscode.workspace.workspaceFolders
          if (folders && folders.length > 0) {
            targetUris.push(folders[0].uri)
          }
        }

        if (targetUris.length === 0) {
          vscode.window.showWarningMessage(vscode.l10n.t('No file or folder selected.'))
          return
        }

        const fileTargets: vscode.Uri[] = []
        const untitledEntries: IngestPipeEntry[] = []
        for (const target of targetUris) {
          if (target.scheme === 'file') {
            fileTargets.push(target)
          } else {
            const doc = findOpenDocument(target)
            if (doc) {
              const rel = path.basename(doc.fileName || 'untitled.txt')
              untitledEntries.push({ relativePath: rel, contentUtf8: doc.getText() })
            }
          }
        }

        const { sizeMB } = getMaxContentConfig()
        const maxBytes = sizeMB > 0 ? sizeMB * 1024 * 1024 : 0
        const scanBudget = maxBytes > 0 ? maxBytes * 4 : Number.MAX_SAFE_INTEGER
        const overflowMsg = vscode.l10n.t('No files copied. Content exceeds the {0}MB limit.', sizeMB)

        try {
          request = await buildIngestRequestFromTargets({
            fileTargets,
            untitledEntries,
            getFilePath: (u) => u.fsPath,
            getDirtyOverrides: () => {
              const dirtyOverrides: Record<string, string> = {}
              for (const doc of vscode.workspace.textDocuments) {
                if (doc.isDirty && doc.uri.scheme === 'file') {
                  dirtyOverrides[doc.uri.fsPath] = doc.getText()
                }
              }
              return dirtyOverrides
            },
            collectMixedFileEntries: async (diskTargets) => {
              const resolvedTargets = await classifyTargetUris(diskTargets)
              const collected = await collectTargetFileUris(resolvedTargets)
              let runningRaw = 0
              const entries: IngestPipeEntry[] = []
              for (const fileUri of collected.files) {
                const remaining = maxBytes > 0 ? Math.max(0, scanBudget - runningRaw) : Number.MAX_SAFE_INTEGER
                const bytes = await readUriBytesDirtyFirst(fileUri, remaining, overflowMsg)
                if (!bytes) continue
                runningRaw += bytes.byteLength
                if (maxBytes > 0 && runningRaw > scanBudget) {
                  throw new Error(overflowMsg)
                }
                entries.push({
                  relativePath: getRelativePath(fileUri),
                  contentBase64: Buffer.from(bytes).toString('base64')
                })
              }
              return entries
            },
            workspaceName: vscode.workspace.name,
            source: 'VS Code'
          })
        } catch (err) {
          vscode.window.showWarningMessage(getErrorMessage(err))
          return
        }
      }

      if (!request) {
        vscode.window.showWarningMessage(vscode.l10n.t('No files found to pack.'))
        return
      }

      await vscode.window.withProgress(
        {
          location: vscode.ProgressLocation.Notification,
          title: vscode.l10n.t('ClipRelay: Sending directly to desktop app...'),
          cancellable: false
        },
        async () => {
          const pushRes = await pushToRelayWithAutoStart(request as IngestPipeRequest)
          if (pushRes.ok && pushRes.response) {
            const r = pushRes.response
            const sizeLabel = typeof r.totalBytes === 'number' ? formatBytes(r.totalBytes) : ''
            const tokLabel =
              typeof r.estimatedTokens === 'number' && r.estimatedTokens > 0
                ? ` · ~${r.estimatedTokens >= 1000 ? `${(r.estimatedTokens / 1000).toFixed(1)}K` : r.estimatedTokens} tokens`
                : ''
            const launchNote = pushRes.autoLaunched ? vscode.l10n.t(' (auto-started in tray)') : ''
            const details = `${sizeLabel ? ` · ${sizeLabel}` : ''}${tokLabel}`
            vscode.window.showInformationMessage(
              vscode.l10n.t(
                'Sent directly to ClipRelay{0}: {1} ({2} file(s){3})',
                launchNote,
                r.title || vscode.l10n.t('New Item'),
                r.fileCount ?? 1,
                details
              )
            )
          } else {
            const fallbackLabel = vscode.l10n.t('Copy to Clipboard Instead')
            const errorMessage = formatRelayPipeError(pushRes, (msg, ...args) => vscode.l10n.t(msg, ...args))
            const action = await vscode.window.showWarningMessage(
              vscode.l10n.t('Failed to send directly to ClipRelay: {0}', errorMessage),
              fallbackLabel
            )
            if (action === fallbackLabel) {
              await vscode.commands.executeCommand(fallbackCommand, uri, uris)
            }
          }
        }
      )
    }
  )

  const sendStackToRelayCommand = vscode.commands.registerCommand('copy-code-with-path.sendStackToRelay', async () => {
    const items = stackManager.getItems()
    if (items.length === 0) {
      vscode.window.showWarningMessage(vscode.l10n.t('Clip stack is empty.'))
      return
    }

    const { sizeMB } = getMaxContentConfig()
    const maxBytes = sizeMB > 0 ? sizeMB * 1024 * 1024 : 0
    const overflowMessage = vscode.l10n.t('No items copied from clip stack. Content exceeds the {0}MB limit.', sizeMB)

    await vscode.window.withProgress(
      {
        location: vscode.ProgressLocation.Notification,
        title: vscode.l10n.t('ClipRelay: Sending clip stack directly to desktop app...'),
        cancellable: false
      },
      async () => {
        try {
          const built = await buildMergedStackEntries(items, {
            maxBytes,
            overflowMessage,
            readWholeFile: (item, remaining) => readUriBytesDirtyFirst(item.uri, remaining, overflowMessage)
          })
          const entries: IngestPipeEntry[] = built ? toIngestPipeEntries(built) : []

          if (entries.length === 0) {
            vscode.window.showWarningMessage(vscode.l10n.t('No valid files found in the selection.'))
            return
          }

          const pushRes = await pushToRelayWithAutoStart({
            method: 'ingestEntries',
            title: `clip_stack_${entries.length}_items`,
            entries,
            source: vscode.l10n.t('VS Code Clip Stack')
          })

          if (pushRes.ok && pushRes.response) {
            const r = pushRes.response
            const sizeLabel = typeof r.totalBytes === 'number' ? formatBytes(r.totalBytes) : ''
            const launchNote = pushRes.autoLaunched ? vscode.l10n.t(' (auto-started in tray)') : ''
            const sizeSuffix = sizeLabel ? ` · ${sizeLabel}` : ''
            showStackExportSuccessWithClear(
              stackManager,
              vscode.l10n.t(
                'Sent clip stack directly to ClipRelay{0}: {1} ({2} item(s){3})',
                launchNote,
                r.title || vscode.l10n.t('Clip Stack'),
                r.fileCount ?? entries.length,
                sizeSuffix
              )
            )
          } else {
            const fallbackLabel = vscode.l10n.t('Copy Archive to Clipboard Instead')
            const errorMessage = formatRelayPipeError(pushRes, (msg, ...args) => vscode.l10n.t(msg, ...args))
            const action = await vscode.window.showWarningMessage(
              vscode.l10n.t('Failed to send clip stack directly to ClipRelay: {0}', errorMessage),
              fallbackLabel
            )
            if (action === fallbackLabel) {
              await vscode.commands.executeCommand('copy-code-with-path.copyStackAsArchive')
            }
          }
        } catch (err) {
          const msg = getErrorMessage(err)
          if (msg === overflowMessage) {
            vscode.window.showWarningMessage(msg)
          } else {
            vscode.window.showErrorMessage(vscode.l10n.t('Failed to send clip stack directly to ClipRelay: {0}', msg))
          }
        }
      }
    )
  })

  return [sendToRelayCommand, sendStackToRelayCommand]
}
