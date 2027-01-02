import * as vscode from 'vscode'
import { ClipStackStore, type FormatAllOptions, type FormatAllResult, type StackEntry } from './clipStackStore'
import { readTextFileWithBudget } from './vscodeFileUtils'

export interface ClipItem extends StackEntry {
  uri: vscode.Uri
}

export class ClipStackManager {
  private static instance: ClipStackManager | undefined
  private store = new ClipStackStore<ClipItem>()
  private statusBarItem: vscode.StatusBarItem

  private constructor() {
    this.statusBarItem = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Right, 100)
    this.statusBarItem.command = 'copy-code-with-path.manageStack'
    this.updateStatusBar()
  }

  public static getInstance(): ClipStackManager {
    if (!ClipStackManager.instance) {
      ClipStackManager.instance = new ClipStackManager()
    }
    return ClipStackManager.instance
  }

  public static resetInstance(): void {
    ClipStackManager.instance?.statusBarItem.dispose()
    ClipStackManager.instance = undefined
  }

  public getStatusBarItem(): vscode.StatusBarItem {
    return this.statusBarItem
  }

  public addItem(item: ClipItem): void {
    this.store.addItem(item)
    this.updateStatusBar()
  }

  public addItems(items: ClipItem[]): number {
    const addedCount = this.store.addItems(items)
    if (addedCount > 0) {
      this.updateStatusBar()
    }
    return addedCount
  }

  public popItem(): ClipItem | undefined {
    const item = this.store.popItem()
    this.updateStatusBar()
    return item
  }

  public removeById(id: string): boolean {
    const removed = this.store.removeById(id)
    if (removed) {
      this.updateStatusBar()
    }
    return removed
  }

  public removeByUri(uri: vscode.Uri): number {
    const count = this.store.removeByPath(uri.fsPath)
    if (count > 0) {
      this.updateStatusBar()
    }
    return count
  }

  public removeByDirectory(dirUri: vscode.Uri): number {
    const count = this.store.removeByDirectory(dirUri.fsPath)
    if (count > 0) {
      this.updateStatusBar()
    }
    return count
  }

  public clear(): void {
    this.store.clear()
    this.updateStatusBar()
  }

  public getItems(): ClipItem[] {
    return this.store.getItems()
  }

  public count(): number {
    return this.store.count()
  }

  public updateStatusBar(): void {
    const count = this.store.count()
    if (count > 0) {
      this.statusBarItem.text = `$(layers) ${vscode.l10n.t('Clip Stack: {0}', count)}`
      this.statusBarItem.tooltip = vscode.l10n.t(
        'Clip Stack contains {0} item(s). Click to manage, send, or export.',
        count
      )
      this.statusBarItem.show()
    } else {
      this.statusBarItem.hide()
    }
  }

  public async formatAll(maxLength?: number, options?: FormatAllOptions<ClipItem>): Promise<FormatAllResult> {
    return this.store.formatAll(
      (item, remainingBudget) => readTextFileWithBudget(item.uri, remainingBudget),
      maxLength,
      options
    )
  }
}
