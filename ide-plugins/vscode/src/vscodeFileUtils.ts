import * as fs from 'node:fs/promises'
import * as vscode from 'vscode'
import { isBinaryBuffer, normalizePathKey } from './formatter'

export type VscodeTextFileReadResult =
  | { status: 'ok'; content: string; languageId?: string }
  | { status: 'binary' }
  | { status: 'missing' }
  | { status: 'too_large' }

export function findOpenDocument(fileUri: vscode.Uri): vscode.TextDocument | undefined {
  const targetUriStr = fileUri.toString()
  const targetKey = normalizePathKey(fileUri.fsPath)
  return vscode.workspace.textDocuments.find(
    (d) =>
      d.uri.toString() === targetUriStr ||
      (d.uri.scheme === fileUri.scheme && normalizePathKey(d.uri.fsPath) === targetKey)
  )
}

export async function isFileHeaderBinary(fileUri: vscode.Uri, sampleSize = 8192): Promise<boolean> {
  if (fileUri.scheme !== 'file') {
    return false
  }
  let handle: fs.FileHandle | undefined
  try {
    handle = await fs.open(fileUri.fsPath, 'r')
    const buffer = Buffer.alloc(sampleSize)
    const { bytesRead } = await handle.read(buffer, 0, sampleSize, 0)
    return isBinaryBuffer(buffer.subarray(0, bytesRead), sampleSize)
  } catch {
    return false
  } finally {
    await handle?.close().catch(() => {})
  }
}

export async function readTextFileWithBudget(
  fileUri: vscode.Uri,
  remainingBudget: number
): Promise<VscodeTextFileReadResult> {
  const openDoc = findOpenDocument(fileUri)
  if (openDoc) {
    const content = openDoc.getText()
    if (content.length > remainingBudget) {
      return { status: 'too_large' }
    }
    return { status: 'ok', content, languageId: openDoc.languageId }
  }
  if (fileUri.scheme === 'untitled') {
    return { status: 'missing' }
  }
  try {
    const stat = await vscode.workspace.fs.stat(fileUri)
    // 大文件在检查大小上限与全量读盘前，先仅读前 8KB 探测二进制，避免超大未知二进制文件误中断后续复制
    if (stat.size > 8192 && (await isFileHeaderBinary(fileUri))) {
      return { status: 'binary' }
    }
    if (stat.size > remainingBudget) {
      return { status: 'too_large' }
    }
    const bytes = await vscode.workspace.fs.readFile(fileUri)
    if (isBinaryBuffer(bytes)) {
      return { status: 'binary' }
    }
    return { status: 'ok', content: Buffer.from(bytes).toString('utf8') }
  } catch {
    return { status: 'missing' }
  }
}
