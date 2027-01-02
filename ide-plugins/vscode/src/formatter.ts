import * as path from 'node:path'
import { buildDirectoryTreeText } from '../../../protocol/ts/markdownPacker'
import { renderPromptTemplate, resolvePromptTemplate } from '../../../protocol/ts/promptTemplates'
import { escapeXmlText, formatXmlFileElement } from '../../../protocol/ts/xmlPacker'

export type OutputFormat = 'markdown' | 'xml'

export interface FormatOptions {
  outputFormat?: OutputFormat
  promptTemplate?: string
}

export const DEFAULT_OUTPUT_FORMAT: OutputFormat = 'markdown'

export const DEFAULT_MAX_CONTENT_SIZE_MB = 50
export const MAX_CONTENT_LENGTH = DEFAULT_MAX_CONTENT_SIZE_MB * 1024 * 1024
export const BLOCK_SEPARATOR = '\n\n---\n\n'

/**
 * 将用户配置的 MB 上限换算为最大字符/字节数。
 * 0 或负数表示无限制（Number.MAX_SAFE_INTEGER）；非有限数字回退默认值。
 */
export function resolveMaxContentLength(sizeMB: number): number {
  if (!Number.isFinite(sizeMB)) {
    return MAX_CONTENT_LENGTH
  }
  if (sizeMB <= 0) {
    return Number.MAX_SAFE_INTEGER
  }
  return Math.floor(sizeMB * 1024 * 1024)
}

export const binaryFileExtensions = new Set([
  'png',
  'jpg',
  'jpeg',
  'gif',
  'webp',
  'ico',
  'bmp',
  'svg',
  'mp3',
  'wav',
  'ogg',
  'flac',
  'mp4',
  'webm',
  'mkv',
  'avi',
  'mov',
  'pdf',
  'doc',
  'docx',
  'xls',
  'xlsx',
  'ppt',
  'pptx',
  'zip',
  'rar',
  '7z',
  'gz',
  'tar',
  'bz2',
  'exe',
  'dll',
  'so',
  'dylib',
  'app',
  'dmg',
  'class',
  'jar',
  'war',
  'ear',
  'woff',
  'woff2',
  'ttf',
  'otf',
  'eot',
  'db',
  'sqlite',
  'sqlite3',
  'bin',
  'dat',
  'ldb',
  'sst',
  'wal',
  'shm',
  'idx',
  'pack',
  'wasm',
  'node',
  'pyc',
  'pyo',
  'o',
  'a',
  'lib',
  'pdb',
  'hprof',
  'parquet',
  'avro',
  'pb',
  'lockb',
  'ds_store'
])

const sensitiveExtensions = new Set(['pem', 'key', 'p12', 'pfx', 'jks', 'keystore'])

const sensitiveExactNames = new Set(['id_rsa', 'id_dsa', 'id_ecdsa', 'id_ed25519', '.npmrc', '.pypirc', '.netrc'])

const safeEnvSuffixes = ['.example', '.sample', '.template', '.dist']

const fileNameToLanguageMap: Record<string, string> = {
  dockerfile: 'dockerfile',
  makefile: 'makefile',
  gnumakefile: 'makefile',
  'cmakelists.txt': 'cmake',
  gemfile: 'ruby',
  rakefile: 'ruby',
  vagrantfile: 'ruby',
  jenkinsfile: 'groovy',
  justfile: 'just'
}

export const extensionToLanguageMap: Record<string, string> = {
  js: 'javascript',
  mjs: 'javascript',
  cjs: 'javascript',
  ts: 'typescript',
  mts: 'typescript',
  cts: 'typescript',
  jsx: 'javascriptreact',
  tsx: 'typescriptreact',
  py: 'python',
  rs: 'rust',
  rb: 'ruby',
  cs: 'csharp',
  sh: 'bash',
  bash: 'bash',
  zsh: 'bash',
  yml: 'yaml',
  yaml: 'yaml',
  json: 'json',
  jsonc: 'jsonc',
  html: 'html',
  htm: 'html',
  css: 'css',
  scss: 'scss',
  sass: 'sass',
  less: 'less',
  vue: 'vue',
  svelte: 'svelte',
  go: 'go',
  java: 'java',
  kt: 'kotlin',
  kts: 'kotlin',
  cpp: 'cpp',
  c: 'c',
  h: 'c',
  hpp: 'cpp',
  sql: 'sql',
  md: 'markdown',
  xml: 'xml',
  toml: 'toml',
  dockerfile: 'dockerfile'
}

/**
 * 归一化路径用于相等性比较（在 Windows 上兼容盘符及大小写差异）。
 */
export function normalizePathKey(filePath: string, isCaseInsensitive: boolean = process.platform === 'win32'): string {
  const normalized = filePath.replace(/\\/g, '/')
  return isCaseInsensitive ? normalized.toLowerCase() : normalized
}

export function isBinaryFile(filePath: string): boolean {
  const baseName = path.basename(filePath).toLowerCase()
  if (baseName === '.ds_store') {
    return true
  }
  const extension = path.extname(baseName).substring(1)
  return binaryFileExtensions.has(extension)
}

/**
 * 与 Git 相同的内容级二进制探测：扫描前 sampleSize（默认 8KB）字节中是否包含 NUL (0x00) 空字节。
 * 彻底识别无扩展名或未知后缀的数据/数据库/缓存文件，防止写入系统剪贴板时触发 NUL 截断。
 */
export function isBinaryBuffer(bytes: Uint8Array, sampleSize = 8192): boolean {
  const limit = Math.min(bytes.length, sampleSize)
  for (let i = 0; i < limit; i++) {
    if (bytes[i] === 0) {
      return true
    }
  }
  return false
}

/**
 * 写入系统剪贴板前的兜底清洗：移除任何 NUL (\0) 字符，防止 Windows CF_UNICODETEXT 剪贴板截断后续文本。
 */
export function sanitizeForClipboard(text: string): string {
  return text.includes('\u0000') ? text.split('\u0000').join('') : text
}

/**
 * 判断是否为常见敏感文件（如 .env、密钥证书等）。
 * 保留 .env.example / .env.sample / .env.template / .env.dist 模板文件。
 */
export function isSensitiveFile(filePath: string): boolean {
  const baseName = path.basename(filePath).toLowerCase()

  if (sensitiveExactNames.has(baseName)) {
    return true
  }

  if (baseName === '.env' || baseName.startsWith('.env.')) {
    return !safeEnvSuffixes.some((suffix) => baseName.endsWith(suffix))
  }

  const extension = path.extname(baseName).substring(1)
  return sensitiveExtensions.has(extension)
}

export function getLanguage(filePath: string, knownLanguageId?: string): string {
  if (knownLanguageId && knownLanguageId !== 'plaintext') {
    return knownLanguageId
  }

  const baseName = path.basename(filePath).toLowerCase()
  if (fileNameToLanguageMap[baseName]) {
    return fileNameToLanguageMap[baseName]
  }
  if (baseName.startsWith('dockerfile.')) {
    return 'dockerfile'
  }

  const extension = path.extname(baseName).substring(1)
  if (extension) {
    return extensionToLanguageMap[extension] || extension
  }
  return 'plaintext'
}

export function getCodeFence(content: string): string {
  const matches = content.match(/`{3,}/g)
  if (!matches) {
    return '```'
  }
  let maxBackticks = 3
  for (const match of matches) {
    if (match.length >= maxBackticks) {
      maxBackticks = match.length + 1
    }
  }
  return '`'.repeat(maxBackticks)
}

/**
 * 计算人类可读的行号范围（1-based），自动修正跨行选区停在下一行行首导致的 Off-by-one 问题。
 */
export function formatLineRange(startLineZeroBased: number, endLineZeroBased: number, endCharacter: number): string {
  const startLine = startLineZeroBased + 1
  let endLine = endLineZeroBased + 1
  if (endLineZeroBased > startLineZeroBased && endCharacter === 0) {
    endLine -= 1
  }
  if (endLine < startLine) {
    endLine = startLine
  }
  return startLine === endLine ? `line ${startLine}` : `lines ${startLine}-${endLine}`
}

/**
 * 轻量级 Token 粗略估算（零外部依赖）：
 * ASCII 约 4 字符 ≈ 1 token，非 ASCII（如中日韩文字）约 1.5 字符 ≈ 1 token。
 */
export function estimateTokens(text: string): number {
  if (!text) {
    return 0
  }
  let asciiCount = 0
  let nonAsciiCount = 0
  for (let i = 0; i < text.length; i++) {
    if (text.charCodeAt(i) <= 0x7f) {
      asciiCount++
    } else {
      nonAsciiCount++
    }
  }
  return Math.max(1, Math.ceil(asciiCount / 4 + nonAsciiCount / 1.5))
}

export function formatBytes(bytes: number): string {
  if (bytes < 1024) {
    return `${bytes} B`
  }
  if (bytes < 1024 * 1024) {
    return `${(bytes / 1024).toFixed(1)} KB`
  }
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`
}

export function formatTokenCount(tokens: number): string {
  if (tokens >= 1000) {
    return `~${(tokens / 1000).toFixed(1)}k tokens`
  }
  return `~${tokens} tokens`
}

export function formatStats(text: string): string {
  const byteSize = Buffer.byteLength(text, 'utf8')
  const tokens = estimateTokens(text)
  return `${formatBytes(byteSize)}, ${formatTokenCount(tokens)}`
}

export function resolveOutputFormat(raw: unknown): OutputFormat {
  return raw === 'xml' ? 'xml' : 'markdown'
}

export function formatXmlFileBlock(
  relativePath: string,
  language: string,
  content: string,
  lineRange?: string,
  isBinary = false
): string {
  return formatXmlFileElement({
    relativePath,
    language,
    content,
    lineRange,
    isBinary
  })
}

export function formatBinaryFileBlock(relativePath: string, outputFormat: OutputFormat = 'markdown'): string {
  if (outputFormat === 'xml') {
    return formatXmlFileBlock(relativePath, 'plaintext', '', undefined, true)
  }
  return `File: ${relativePath}\n`
}

export function formatFileBlock(
  relativePath: string,
  language: string,
  content: string,
  lineRange?: string,
  options?: FormatOptions
): string {
  if (options?.outputFormat === 'xml') {
    return formatXmlFileBlock(relativePath, language, content, lineRange, false)
  }
  const header = lineRange ? `File: ${relativePath} (${lineRange})` : `File: ${relativePath}`
  const fence = getCodeFence(content)
  return `${header}\n\n${fence}${language}\n${content}\n${fence}\n`
}

function resolveIdePromptInstruction(rawTemplate: string | undefined, paths: string[], filesBody: string): string {
  const trimmed = (rawTemplate ?? '').trim()
  if (!trimmed || trimmed === 'none') return ''
  const builtin = resolvePromptTemplate(trimmed)
  if (builtin) {
    return builtin.instructions.trim()
  }
  const tree = buildDirectoryTreeText(paths)
  return renderPromptTemplate(trimmed, {
    instructions: '',
    directory_tree: tree,
    files: filesBody,
    file_count: paths.length
  }).trim()
}

export function wrapFormattedOutput(blocks: string[], paths: string[], options?: FormatOptions): string {
  const format = resolveOutputFormat(options?.outputFormat)
  const rawTemplate = (options?.promptTemplate ?? '').trim()

  if (format === 'xml') {
    const filesBody = `<files>\n${blocks.join('\n')}\n</files>`
    if (!rawTemplate || rawTemplate === 'none') {
      return `${filesBody}\n`
    }
    const builtin = resolvePromptTemplate(rawTemplate)
    if (builtin) {
      return `<instruction>\n${escapeXmlText(builtin.instructions)}\n</instruction>\n${filesBody}\n`
    }
    // Custom template: if it explicitly embeds {{files}}, render full template; otherwise emit <instruction> header
    if (/\{\{\s*files\s*\}\}/.test(rawTemplate)) {
      const rendered = resolveIdePromptInstruction(rawTemplate, paths, filesBody)
      return `${rendered}\n`
    }
    const instructionText = resolveIdePromptInstruction(rawTemplate, paths, '')
    if (!instructionText) {
      return `${filesBody}\n`
    }
    return `<instruction>\n${escapeXmlText(instructionText)}\n</instruction>\n${filesBody}\n`
  }

  const joined = blocks.join(BLOCK_SEPARATOR)
  if (!rawTemplate || rawTemplate === 'none') {
    return joined
  }
  const builtin = resolvePromptTemplate(rawTemplate)
  if (builtin) {
    return `${builtin.instructions}\n\n${joined}`
  }
  if (/\{\{\s*files\s*\}\}/.test(rawTemplate)) {
    return resolveIdePromptInstruction(rawTemplate, paths, joined)
  }
  const header = resolveIdePromptInstruction(rawTemplate, paths, '')
  return header ? `${header}\n\n${joined}` : joined
}
