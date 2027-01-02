import type * as vscode from 'vscode'
import { ClipStackManager } from './clipStack'
import { registerArchiveCommands } from './commands/archiveCommands'
import { registerCopyCommands } from './commands/copyCommands'
import { registerRelayCommands } from './commands/relayCommands'
import { registerStackCommands } from './commands/stackCommands'

export function activate(context: vscode.ExtensionContext) {
  const stackManager = ClipStackManager.getInstance()

  context.subscriptions.push(
    ...registerCopyCommands(),
    ...registerStackCommands(stackManager),
    ...registerArchiveCommands(stackManager),
    ...registerRelayCommands(stackManager),
    stackManager.getStatusBarItem()
  )
}

export function deactivate() {
  ClipStackManager.resetInstance()
}
