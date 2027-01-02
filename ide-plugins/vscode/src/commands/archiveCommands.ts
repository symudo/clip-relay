import * as vscode from 'vscode'
import { formatBytes } from '../../../../protocol/ts/fileNaming'
import { exportStackItemsAsArchiveEnvelope, exportUrisAsArchiveEnvelope } from '../archiveExporter'
import type { ClipStackManager } from '../clipStack'
import {
  classifyTargetUris,
  getErrorMessage,
  getMaxContentConfig,
  resolveTargetUris,
  showStackExportSuccessWithClear
} from '../extensionUtils'
import { collectTargetFileUris } from '../fileScanner'

export function registerArchiveCommands(stackManager: ClipStackManager): vscode.Disposable[] {
  const copyAsArchiveCommand = vscode.commands.registerCommand(
    'copy-code-with-path.copyAsArchive',
    async (clickedUri?: vscode.Uri, allSelectedUris?: vscode.Uri[]) => {
      const targetUris = resolveTargetUris(clickedUri, allSelectedUris)
      if (targetUris.length === 0) {
        const folders = vscode.workspace.workspaceFolders
        if (folders && folders.length > 0) {
          targetUris.push(folders[0].uri)
        } else {
          vscode.window.showWarningMessage(vscode.l10n.t('No file or folder selected.'))
          return
        }
      }

      const { sizeMB } = getMaxContentConfig()
      // 0 = unlimited; positive value caps the final packed archive size (MB)
      const maxBytes = sizeMB > 0 ? sizeMB * 1024 * 1024 : 0

      await vscode.window.withProgress(
        {
          location: vscode.ProgressLocation.Notification,
          title: vscode.l10n.t('ClipRelay: Packing full archive (including images/binaries)...'),
          cancellable: true
        },
        async (progress, token) => {
          try {
            const resolvedTargets = await classifyTargetUris(targetUris)
            const collected = await collectTargetFileUris(resolvedTargets, progress, token)
            if (collected.cancelled) return
            if (collected.files.length === 0) {
              vscode.window.showWarningMessage(vscode.l10n.t('No files found to pack.'))
              return
            }
            const res = await exportUrisAsArchiveEnvelope(collected.files, maxBytes, token)
            if (!res || token.isCancellationRequested) return
            await vscode.env.clipboard.writeText(res.envelopeText)
            const formattedSize = formatBytes(res.zipBytesLength)
            vscode.window.showInformationMessage(
              res.mediaCount > 0
                ? vscode.l10n.t(
                    'Copied full archive {0} ({1} files, including {2} media/binary · ZIP {3}). Ready to paste into ClipRelay or AI web chat.',
                    res.archiveName,
                    res.fileCount,
                    res.mediaCount,
                    formattedSize
                  )
                : vscode.l10n.t(
                    'Copied full archive {0} ({1} files · ZIP {2}). Ready to paste into ClipRelay or AI web chat.',
                    res.archiveName,
                    res.fileCount,
                    formattedSize
                  )
            )
          } catch (err) {
            if (token.isCancellationRequested || getErrorMessage(err) === 'CANCELLED') return
            vscode.window.showErrorMessage(vscode.l10n.t('Failed to pack ClipRelay archive: {0}', getErrorMessage(err)))
          }
        }
      )
    }
  )

  const copyStackAsArchiveCommand = vscode.commands.registerCommand(
    'copy-code-with-path.copyStackAsArchive',
    async () => {
      const items = stackManager.getItems()
      if (items.length === 0) {
        vscode.window.showWarningMessage(vscode.l10n.t('Clip stack is empty.'))
        return
      }
      const { sizeMB } = getMaxContentConfig()
      // 0 = unlimited; positive value caps the final packed archive size (MB)
      const maxBytes = sizeMB > 0 ? sizeMB * 1024 * 1024 : 0
      await vscode.window.withProgress(
        {
          location: vscode.ProgressLocation.Notification,
          title: vscode.l10n.t('ClipRelay: Packing clip stack full archive...'),
          cancellable: true
        },
        async (_progress, token) => {
          try {
            const res = await exportStackItemsAsArchiveEnvelope(items, maxBytes, token)
            if (!res || token.isCancellationRequested) return
            await vscode.env.clipboard.writeText(res.envelopeText)
            const formattedSize = formatBytes(res.zipBytesLength)
            showStackExportSuccessWithClear(
              stackManager,
              res.mediaCount > 0
                ? vscode.l10n.t(
                    'Copied clip stack full archive {0} ({1} files, including {2} media/binary · ZIP {3}).',
                    res.archiveName,
                    res.fileCount,
                    res.mediaCount,
                    formattedSize
                  )
                : vscode.l10n.t(
                    'Copied clip stack full archive {0} ({1} files · ZIP {2}).',
                    res.archiveName,
                    res.fileCount,
                    formattedSize
                  )
            )
          } catch (err) {
            if (token.isCancellationRequested || getErrorMessage(err) === 'CANCELLED') return
            vscode.window.showErrorMessage(
              vscode.l10n.t('Failed to pack clip stack archive: {0}', getErrorMessage(err))
            )
          }
        }
      )
    }
  )

  return [copyAsArchiveCommand, copyStackAsArchiveCommand]
}
