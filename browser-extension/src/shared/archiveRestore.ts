import { formatBytes, getMimeType, inferArchiveFileName } from '../../../protocol/ts/fileNaming'
import {
  buildAdaptiveBacktickFence,
  buildDirectoryTreeText,
  buildSingleMarkdownText
} from '../../../protocol/ts/markdownPacker'
import { type PromptTemplate, resolveTemplateInstruction } from '../../../protocol/ts/promptTemplates'
import {
  buildSingleXmlText,
  escapeXmlText,
  formatXmlCompanionMediaSection,
  formatXmlFileElement,
  type XmlCompanionMedia
} from '../../../protocol/ts/xmlPacker'
import {
  assembleZipArchive,
  buildZipArchive,
  calculateZipArchiveSize,
  type PreparedZipEntry,
  prepareZipEntry,
  ZIP_EOCD_SIZE,
  ZIP_MAX_ENTRIES,
  type ZipBuildOptions
} from '../../../protocol/ts/zipBuilder'
import {
  type ExtractedZipFile,
  hasZipContentSecrets,
  readZipArchive,
  readZipManifest,
  type ZipReadOptions
} from '../../../protocol/ts/zipReader'
import type { RestoreMode } from './settings'

export interface RestoredAttachment {
  fileName: string
  mimeType: string
  bytes: Uint8Array
}

export interface RestoreOutput {
  attachments: RestoredAttachment[]
  summary: string
  textFileCount: number
  mediaFileCount: number
  splitPartCount: number
}

export interface RestoreAttachmentOptions {
  /** Max allowed size per individual attachment in bytes (0 = unlimited). */
  maxAttachmentBytes?: number
  zipBuildOptions?: ZipBuildOptions
  zipReadOptions?: ZipReadOptions
  /**
   * True when the ZIP was already content-scanned and filtered/redacted by the desktop Rust engine
   * (e.g., Native Messaging export), allowing zero-decompression pass-through when no path-sensitive
   * entries are present.
   */
  preScanned?: boolean
  /** Optional prompt template applied when generating XML output. */
  promptTemplate?: PromptTemplate | null
}

const textEncoder = new TextEncoder()

function utf8Len(str: string): number {
  return textEncoder.encode(str).byteLength
}

export function appendPartSuffix(fileName: string, part: number, total: number): string {
  const suffix = `_part${part}of${total}`
  const dot = fileName.lastIndexOf('.')
  if (dot > 0) {
    return `${fileName.slice(0, dot)}${suffix}${fileName.slice(dot)}`
  }
  return `${fileName}${suffix}`
}

/**
 * Split UTF-8 text into chunks strictly <= `maxBytes` along complete newline boundaries
 * whenever possible; falls back to UTF-8 code-point boundaries only for single lines
 * that individually exceed `maxBytes` (e.g. minified JSON/JS).
 */
export function splitTextByByteBudget(text: string, maxBytes: number): string[] {
  if (maxBytes <= 0 || utf8Len(text) <= maxBytes) return [text]

  const safeBudget = Math.max(64, maxBytes)
  const lines = text.split('\n')
  const chunks: string[] = []
  let current = ''
  let currentBytes = 0

  const flushCurrent = () => {
    if (current.length > 0) {
      chunks.push(current)
      current = ''
      currentBytes = 0
    }
  }

  const pushOversizedLine = (line: string) => {
    let slice = ''
    let sliceBytes = 0
    for (const ch of line) {
      const chBytes = utf8Len(ch)
      if (sliceBytes > 0 && sliceBytes + chBytes > safeBudget) {
        chunks.push(slice)
        slice = ch
        sliceBytes = chBytes
      } else {
        slice += ch
        sliceBytes += chBytes
      }
    }
    if (slice.length > 0) {
      current = slice
      currentBytes = sliceBytes
    }
  }

  for (let i = 0; i < lines.length; i++) {
    const piece = i < lines.length - 1 ? `${lines[i]}\n` : lines[i]
    const pieceBytes = utf8Len(piece)

    if (pieceBytes > safeBudget) {
      flushCurrent()
      pushOversizedLine(piece)
      continue
    }

    if (currentBytes > 0 && currentBytes + pieceBytes > safeBudget) {
      flushCurrent()
    }
    current += piece
    currentBytes += pieceBytes
  }

  flushCurrent()
  return chunks.length > 0 ? chunks : ['']
}

/**
 * Convert plain text into 1 or more UTF-8 file attachments obeying `maxAttachmentBytes`
 * (0 = unlimited) without ever breaking lines or multi-byte characters.
 */
export function splitPlainTextAttachment(
  text: string,
  baseFileName: string,
  maxAttachmentBytes = 0
): RestoredAttachment[] {
  const mimeType = getMimeType(baseFileName)
  const rawBytes = textEncoder.encode(text)
  if (maxAttachmentBytes <= 0 || rawBytes.byteLength <= maxAttachmentBytes) {
    return [{ fileName: baseFileName, mimeType, bytes: rawBytes }]
  }

  const parts = splitTextByByteBudget(text, maxAttachmentBytes)
  if (parts.length <= 1) {
    return [{ fileName: baseFileName, mimeType, bytes: rawBytes }]
  }

  return parts.map((chunk, idx) => ({
    fileName: appendPartSuffix(baseFileName, idx + 1, parts.length),
    mimeType,
    bytes: textEncoder.encode(chunk)
  }))
}

function makeUniqueAttachmentName(relPath: string, usedNames: Set<string>): string {
  const base = relPath.split('/').pop() || 'file.bin'
  const lowerBase = base.toLowerCase()
  if (!usedNames.has(lowerBase)) {
    usedNames.add(lowerBase)
    return base
  }
  const flattened = relPath.replace(/\//g, '__')
  if (!usedNames.has(flattened.toLowerCase())) {
    usedNames.add(flattened.toLowerCase())
    return flattened
  }
  const dot = base.lastIndexOf('.')
  const stem = dot > 0 ? base.slice(0, dot) : base
  const ext = dot > 0 ? base.slice(dot) : ''
  for (let i = 2; i < 9999; i++) {
    const candidate = `${stem}_${i}${ext}`
    if (!usedNames.has(candidate.toLowerCase())) {
      usedNames.add(candidate.toLowerCase())
      return candidate
    }
  }
  return flattened
}

function splitPathWithPartSuffix(relPath: string, part: number, total: number): string {
  const slash = relPath.lastIndexOf('/')
  if (slash >= 0) {
    return `${relPath.slice(0, slash + 1)}${appendPartSuffix(relPath.slice(slash + 1), part, total)}`
  }
  return appendPartSuffix(relPath, part, total)
}

function splitPathWithUniquePartSuffix(relPath: string, part: number, total: number, usedPaths: Set<string>): string {
  const baseCandidate = splitPathWithPartSuffix(relPath, part, total)
  if (!usedPaths.has(baseCandidate.toLowerCase())) {
    usedPaths.add(baseCandidate.toLowerCase())
    return baseCandidate
  }
  const slash = relPath.lastIndexOf('/')
  const dir = slash >= 0 ? relPath.slice(0, slash + 1) : ''
  const name = slash >= 0 ? relPath.slice(slash + 1) : relPath
  const dot = name.lastIndexOf('.')
  const stem = dot > 0 ? name.slice(0, dot) : name
  const ext = dot > 0 ? name.slice(dot) : ''
  for (let salt = 2; salt < 9999; salt++) {
    const candidate = `${dir}${stem}_split${salt}_part${part}of${total}${ext}`
    if (!usedPaths.has(candidate.toLowerCase())) {
      usedPaths.add(candidate.toLowerCase())
      return candidate
    }
  }
  return baseCandidate
}

async function expandOversizedSingleFileForZip(
  file: ExtractedZipFile,
  maxAttachmentBytes: number,
  existingPaths: Set<string>,
  zipBuildOptions?: ZipBuildOptions
): Promise<PreparedZipEntry[]> {
  if (file.isBinary || file.isMedia || typeof file.textContent !== 'string') {
    throw new Error(
      `单个文件「${file.relativePath}」(${formatBytes(file.bytes.byteLength)}) 超过单附件上限 ${formatBytes(maxAttachmentBytes)} 且不可无损拆分；请调大上限、设为 0（不限），或在工作台取消勾选该文件`
    )
  }

  // Leave headroom for ZIP headers & central directory so every generated part stays <= maxAttachmentBytes
  let rawBudget = Math.max(256, maxAttachmentBytes - 4096)
  for (let attempt = 0; attempt < 4; attempt++) {
    const textChunks = splitTextByByteBudget(file.textContent, rawBudget)
    if (textChunks.length <= 1) {
      rawBudget = Math.max(256, Math.floor(rawBudget * 0.6))
      continue
    }
    const attemptPaths = new Set(existingPaths)
    const preparedParts: PreparedZipEntry[] = []
    let allFit = true
    for (let i = 0; i < textChunks.length; i++) {
      const partText = textChunks[i]
      const uniquePartPath = splitPathWithUniquePartSuffix(file.relativePath, i + 1, textChunks.length, attemptPaths)
      const prepared = await prepareZipEntry(
        { relativePath: uniquePartPath, content: textEncoder.encode(partText) },
        zipBuildOptions
      )
      if (!prepared || ZIP_EOCD_SIZE + prepared.archiveEntryBytes > maxAttachmentBytes) {
        allFit = false
        break
      }
      preparedParts.push(prepared)
    }
    if (allFit && preparedParts.length > 0) {
      for (const p of preparedParts) {
        existingPaths.add(p.path.toLowerCase())
      }
      return preparedParts
    }
    rawBudget = Math.max(256, Math.floor(rawBudget * 0.7))
  }

  throw new Error(
    `单个文本文件「${file.relativePath}」(${formatBytes(file.bytes.byteLength)}) 无法在当前上限 ${formatBytes(maxAttachmentBytes)} 内完成 ZIP 封装，请适当调大单附件上限`
  )
}

async function buildSplitZipAttachments(
  files: ExtractedZipFile[],
  baseZipName: string,
  maxAttachmentBytes: number,
  zipBuildOptions?: ZipBuildOptions
): Promise<RestoredAttachment[]> {
  // Sort by relative path so sibling files stay together inside the same ZIP volume
  const ordered = [...files].sort((a, b) => a.relativePath.localeCompare(b.relativePath))
  const existingPaths = new Set(ordered.map((f) => f.relativePath.toLowerCase()))

  // Pre-encode every unique entry once (CRC32 + DEFLATE/STORE) before deciding single vs split
  const seenNormalized = new Set<string>()
  const preparedItems: Array<{ file: ExtractedZipFile; prepared: PreparedZipEntry }> = []
  for (const file of ordered) {
    const prepared = await prepareZipEntry({ relativePath: file.relativePath, content: file.bytes }, zipBuildOptions)
    if (!prepared || seenNormalized.has(prepared.path)) continue
    seenNormalized.add(prepared.path)
    preparedItems.push({ file, prepared })
  }

  const allPrepared = preparedItems.map((item) => item.prepared)
  const assembleOptions = zipBuildOptions?.now ? { now: zipBuildOptions.now } : undefined

  if (allPrepared.length <= ZIP_MAX_ENTRIES && calculateZipArchiveSize(allPrepared) <= maxAttachmentBytes) {
    const single = assembleZipArchive(allPrepared, assembleOptions)
    return [{ fileName: baseZipName, mimeType: 'application/zip', bytes: single.bytes }]
  }

  // Pack pre-encoded entries sequentially in sorted path order using exact ZIP32 byte accounting
  const buckets: PreparedZipEntry[][] = []
  let currentBucket: PreparedZipEntry[] = []
  let currentBytes = ZIP_EOCD_SIZE

  const pushPreparedEntry = (entry: PreparedZipEntry) => {
    if (
      currentBucket.length > 0 &&
      (currentBytes + entry.archiveEntryBytes > maxAttachmentBytes || currentBucket.length >= ZIP_MAX_ENTRIES)
    ) {
      buckets.push(currentBucket)
      currentBucket = [entry]
      currentBytes = ZIP_EOCD_SIZE + entry.archiveEntryBytes
    } else {
      currentBucket.push(entry)
      currentBytes += entry.archiveEntryBytes
    }
  }

  for (const { file, prepared } of preparedItems) {
    if (ZIP_EOCD_SIZE + prepared.archiveEntryBytes > maxAttachmentBytes) {
      const splitParts = await expandOversizedSingleFileForZip(file, maxAttachmentBytes, existingPaths, zipBuildOptions)
      for (const part of splitParts) {
        pushPreparedEntry(part)
      }
      continue
    }
    pushPreparedEntry(prepared)
  }

  if (currentBucket.length > 0) {
    buckets.push(currentBucket)
  }

  if (buckets.length === 1) {
    const single = assembleZipArchive(buckets[0], assembleOptions)
    return [{ fileName: baseZipName, mimeType: 'application/zip', bytes: single.bytes }]
  }

  return buckets.map((bucket, idx) => ({
    fileName: appendPartSuffix(baseZipName, idx + 1, buckets.length),
    mimeType: 'application/zip',
    bytes: assembleZipArchive(bucket, assembleOptions).bytes
  }))
}

function formatMarkdownFileSection(path: string, language: string, body: string, partLabel?: string): string {
  const norm = body.replace(/\r\n?/g, '\n')
  const fence = buildAdaptiveBacktickFence(norm)
  const lang = (language || '').replace(/[`\s]+/g, '')
  const heading = partLabel ? `### File: \`${path}\` (${partLabel})` : `### File: \`${path}\``
  return `${heading}\n\n${fence}${lang}\n${norm}\n${fence}\n\n`
}

function buildSplitMarkdownAttachments(
  allFiles: ExtractedZipFile[],
  textFiles: ExtractedZipFile[],
  mediaMappingSection: string,
  baseMdName: string,
  maxAttachmentBytes: number
): RestoredAttachment[] {
  const fullTree = buildDirectoryTreeText(allFiles.map((f) => f.relativePath))
  const treeFence = buildAdaptiveBacktickFence(fullTree)
  const firstMetaPrefix = `# ClipRelay Bundle\n\n> Total Files: ${allFiles.length}\n\n## Directory Tree\n\n${treeFence}text\n${fullTree}\n${treeFence}\n\n${mediaMappingSection}`
  const firstHeaderBase = `${firstMetaPrefix}## Files\n\n`
  const continuationHeaderBase = '# ClipRelay Bundle (Continued)\n\n## Files\n\n'
  const continuationHeaderBytes = utf8Len(continuationHeaderBase)

  // Reserve headroom for the leading part banner (`> Part 999 / 999\n\n`)
  const partMetaReserve = 64
  const safeBudget = Math.max(512, maxAttachmentBytes - partMetaReserve)
  const maxSectionBudget = Math.max(128, safeBudget - continuationHeaderBytes)

  const partsText: string[] = []
  let current = continuationHeaderBase
  let currentBytes = continuationHeaderBytes
  let hasSectionInCurrent = false
  let pendingFirstMetaOnly: string | null = null

  if (utf8Len(firstHeaderBase) <= Math.floor(safeBudget * 0.7)) {
    current = firstHeaderBase
    currentBytes = utf8Len(firstHeaderBase)
    pendingFirstMetaOnly = firstMetaPrefix
  } else {
    // Preserve full Directory Tree & Companion Media mapping in dedicated leading chunk(s)
    // instead of silently dropping them when the tree/mapping exceeds 70% of a single part.
    const introPrefix = `# ClipRelay Bundle\n\n> Total Files: ${allFiles.length}\n\n`
    const treeTitle = '## Directory Tree\n\n'
    const treeContTitle = '## Directory Tree (Continued)\n\n'
    const treeWrapperBudget = utf8Len(`${introPrefix}${treeTitle}${treeFence}text\n\n${treeFence}\n\n`)
    const treeChunks = splitTextByByteBudget(fullTree, Math.max(128, safeBudget - treeWrapperBudget))

    for (let i = 0; i < treeChunks.length; i++) {
      const chunkFence = buildAdaptiveBacktickFence(treeChunks[i])
      const header = i === 0 ? `${introPrefix}${treeTitle}` : treeContTitle
      partsText.push(`${header}${chunkFence}text\n${treeChunks[i]}\n${chunkFence}\n\n`)
    }

    if (mediaMappingSection) {
      const mappingBytes = utf8Len(mediaMappingSection)
      if (partsText.length > 0 && utf8Len(partsText[partsText.length - 1]) + mappingBytes <= safeBudget) {
        partsText[partsText.length - 1] += mediaMappingSection
      } else {
        const mappingHeader = '## Companion Media & Binary Attachments\n\n'
        const mappingBody = mediaMappingSection.startsWith(mappingHeader)
          ? mediaMappingSection.slice(mappingHeader.length)
          : mediaMappingSection
        const mapChunks = splitTextByByteBudget(
          mappingBody.trimEnd(),
          Math.max(128, safeBudget - utf8Len(mappingHeader) - 4)
        )
        for (let i = 0; i < mapChunks.length; i++) {
          const h = i === 0 ? mappingHeader : '## Companion Media & Binary Attachments (Continued)\n\n'
          partsText.push(`${h}${mapChunks[i]}\n\n`)
        }
      }
    }
  }

  const pushSection = (section: string) => {
    const secBytes = utf8Len(section)
    if (currentBytes + secBytes > safeBudget) {
      if (hasSectionInCurrent) {
        partsText.push(current)
        current = `${continuationHeaderBase}${section}`
        currentBytes = utf8Len(current)
        hasSectionInCurrent = true
        pendingFirstMetaOnly = null
        return
      }
      if (pendingFirstMetaOnly !== null) {
        partsText.push(pendingFirstMetaOnly)
        pendingFirstMetaOnly = null
        current = `${continuationHeaderBase}${section}`
        currentBytes = utf8Len(current)
        hasSectionInCurrent = true
        return
      }
    }
    current += section
    currentBytes += secBytes
    hasSectionInCurrent = true
    pendingFirstMetaOnly = null
  }

  for (const tf of textFiles) {
    const body = tf.textContent ?? ''
    const wholeSection = formatMarkdownFileSection(tf.relativePath, tf.language, body)
    const wholeBytes = utf8Len(wholeSection)

    if (wholeBytes <= maxSectionBudget) {
      pushSection(wholeSection)
      continue
    }

    // Single large text file: compute exact per-file wrapper bytes (path + lang + adaptive fence)
    // so every generated chunk stays strictly within `maxAttachmentBytes`.
    const norm = body.replace(/\r\n?/g, '\n')
    const lang = (tf.language || '').replace(/[`\s]+/g, '')
    const worstFence = buildAdaptiveBacktickFence(norm)
    const worstHeading = `### File: \`${tf.relativePath}\` (Part 9999/9999)`
    const wrapperBytes = utf8Len(`${worstHeading}\n\n${worstFence}${lang}\n\n${worstFence}\n\n`)
    const bodyBudget = Math.max(64, maxSectionBudget - wrapperBytes)
    const bodyParts = splitTextByByteBudget(norm, bodyBudget)
    for (let i = 0; i < bodyParts.length; i++) {
      const subSection = formatMarkdownFileSection(
        tf.relativePath,
        tf.language,
        bodyParts[i],
        `Part ${i + 1}/${bodyParts.length}`
      )
      pushSection(subSection)
    }
  }

  if (hasSectionInCurrent) {
    partsText.push(current)
  } else if (pendingFirstMetaOnly !== null) {
    partsText.push(pendingFirstMetaOnly)
  }

  if (partsText.length <= 1) {
    return [
      {
        fileName: baseMdName,
        mimeType: 'text/markdown',
        bytes: textEncoder.encode(partsText[0] || '')
      }
    ]
  }

  return partsText.map((body, idx) => {
    const stamped = `> Part ${idx + 1} / ${partsText.length}\n\n${body}`
    return {
      fileName: appendPartSuffix(baseMdName, idx + 1, partsText.length),
      mimeType: 'text/markdown',
      bytes: textEncoder.encode(stamped)
    }
  })
}

function buildXmlPartEnvelope(fileCount: number, partIndex: number, partTotal: number, innerBody: string): string {
  return [
    '<?xml version="1.0" encoding="UTF-8"?>',
    `<repository part="${partIndex}" total_parts="${partTotal}">`,
    '<file_summary>',
    '<purpose>',
    'This file contains a packed representation of the repository contents generated by ClipRelay.',
    '</purpose>',
    `<file_count>${fileCount}</file_count>`,
    `<part>${partIndex} / ${partTotal}</part>`,
    '</file_summary>',
    innerBody,
    '</repository>',
    ''
  ].join('\n')
}

function splitSingleFileIntoXmlElements(
  relativePath: string,
  language: string,
  body: string,
  maxElementBytes: number
): string[] {
  const norm = body.replace(/\r\n?/g, '\n')
  const sampleEmpty = `${formatXmlFileElement({ relativePath, language, content: '' }, '9999/9999')}\n`
  let chunkBudget = Math.max(64, maxElementBytes - utf8Len(sampleEmpty))

  for (let attempt = 0; attempt < 6; attempt++) {
    const textChunks = splitTextByByteBudget(norm, chunkBudget)
    const elements: string[] = []
    let maxActual = 0
    for (let i = 0; i < textChunks.length; i++) {
      const el = `${formatXmlFileElement(
        { relativePath, language, content: textChunks[i] },
        `${i + 1}/${textChunks.length}`
      )}\n`
      const len = utf8Len(el)
      if (len > maxActual) maxActual = len
      elements.push(el)
    }
    if (maxActual <= maxElementBytes || chunkBudget <= 64) {
      return elements
    }
    // Account for dense `]]>` CDATA splits expanding chunk bytes
    chunkBudget = Math.max(64, Math.floor((chunkBudget * maxElementBytes) / maxActual) - 16)
  }

  return [`${formatXmlFileElement({ relativePath, language, content: norm })}\n`]
}

function buildSplitXmlAttachments(
  allFiles: ExtractedZipFile[],
  textFiles: ExtractedZipFile[],
  companionMedia: XmlCompanionMedia[],
  instruction: string,
  baseXmlName: string,
  maxAttachmentBytes: number
): RestoredAttachment[] {
  const fullTree = buildDirectoryTreeText(allFiles.map((f) => f.relativePath))
  const worstEnvelopeOverhead = utf8Len(buildXmlPartEnvelope(allFiles.length, 9999, 9999, ''))
  const filesWrapperOverhead = utf8Len('<files>\n\n</files>')
  const safeInnerBudget = Math.max(256, maxAttachmentBytes - worstEnvelopeOverhead)
  const maxFileSectionBudget = Math.max(128, safeInnerBudget - filesWrapperOverhead)

  const instructionBlock = instruction.trim()
    ? `<instruction>\n${escapeXmlText(instruction.trim())}\n</instruction>\n`
    : ''
  const treeBlock = `<directory_structure>\n${escapeXmlText(fullTree)}\n</directory_structure>\n`
  const mediaBlock = companionMedia.length > 0 ? `${formatXmlCompanionMediaSection(companionMedia)}\n` : ''
  const firstMetaPrefix = `${instructionBlock}${treeBlock}${mediaBlock}`

  const innerParts: string[] = []
  let currentMetaPrefix = ''
  let currentFilesContent = ''
  let currentBytes = filesWrapperOverhead
  let hasFileInCurrent = false
  let pendingFirstMetaOnly: string | null = null

  if (utf8Len(firstMetaPrefix) <= Math.floor(safeInnerBudget * 0.7)) {
    currentMetaPrefix = firstMetaPrefix
    currentBytes = utf8Len(firstMetaPrefix) + filesWrapperOverhead
    pendingFirstMetaOnly = firstMetaPrefix.trimEnd()
  } else {
    // Preserve instruction, full directory structure, and companion media in dedicated leading XML part(s)
    if (instructionBlock) {
      if (utf8Len(instructionBlock) <= safeInnerBudget) {
        innerParts.push(instructionBlock.trimEnd())
      } else {
        const instrWrap = utf8Len('<instruction>\n\n</instruction>')
        const instrChunks = splitTextByByteBudget(instruction.trim(), Math.max(64, safeInnerBudget - instrWrap))
        for (const chunk of instrChunks) {
          innerParts.push(`<instruction>\n${escapeXmlText(chunk)}\n</instruction>`)
        }
      }
    }

    const treeWrap = utf8Len('<directory_structure>\n\n</directory_structure>')
    const treeChunks = splitTextByByteBudget(fullTree, Math.max(64, safeInnerBudget - treeWrap))
    for (const chunk of treeChunks) {
      innerParts.push(`<directory_structure>\n${escapeXmlText(chunk)}\n</directory_structure>`)
    }

    if (mediaBlock) {
      const trimmedMedia = mediaBlock.trimEnd()
      if (
        innerParts.length > 0 &&
        utf8Len(`${innerParts[innerParts.length - 1]}\n${trimmedMedia}`) <= safeInnerBudget
      ) {
        innerParts[innerParts.length - 1] += `\n${trimmedMedia}`
      } else {
        innerParts.push(trimmedMedia)
      }
    }
  }

  const flushCurrentFilesPart = () => {
    const filesXml = `<files>\n${currentFilesContent.trimEnd()}\n</files>`
    innerParts.push(currentMetaPrefix ? `${currentMetaPrefix}${filesXml}` : filesXml)
    currentMetaPrefix = ''
    currentFilesContent = ''
    currentBytes = filesWrapperOverhead
    hasFileInCurrent = false
    pendingFirstMetaOnly = null
  }

  const pushFileElement = (elementWithNewline: string) => {
    const secBytes = utf8Len(elementWithNewline)
    if (currentBytes + secBytes > safeInnerBudget) {
      if (hasFileInCurrent) {
        flushCurrentFilesPart()
      } else if (pendingFirstMetaOnly !== null) {
        innerParts.push(pendingFirstMetaOnly)
        pendingFirstMetaOnly = null
        currentMetaPrefix = ''
        currentBytes = filesWrapperOverhead
      }
    }
    currentFilesContent += elementWithNewline
    currentBytes += secBytes
    hasFileInCurrent = true
    pendingFirstMetaOnly = null
  }

  for (const tf of textFiles) {
    const body = tf.textContent ?? ''
    const wholeElement = `${formatXmlFileElement({
      relativePath: tf.relativePath,
      language: tf.language,
      content: body
    })}\n`
    if (utf8Len(wholeElement) <= maxFileSectionBudget) {
      pushFileElement(wholeElement)
      continue
    }
    const subElements = splitSingleFileIntoXmlElements(tf.relativePath, tf.language, body, maxFileSectionBudget)
    for (const sub of subElements) {
      pushFileElement(sub)
    }
  }

  if (hasFileInCurrent) {
    flushCurrentFilesPart()
  } else if (pendingFirstMetaOnly !== null) {
    innerParts.push(pendingFirstMetaOnly)
  }

  if (innerParts.length <= 1) {
    const singleXml = buildXmlPartEnvelope(allFiles.length, 1, 1, innerParts[0] || '<files>\n</files>')
    return [
      {
        fileName: baseXmlName,
        mimeType: 'application/xml',
        bytes: textEncoder.encode(singleXml)
      }
    ]
  }

  return innerParts.map((innerBody, idx) => {
    const xml = buildXmlPartEnvelope(allFiles.length, idx + 1, innerParts.length, innerBody)
    return {
      fileName: appendPartSuffix(baseXmlName, idx + 1, innerParts.length),
      mimeType: 'application/xml',
      bytes: textEncoder.encode(xml)
    }
  })
}

export async function buildRestoreAttachments(
  files: ExtractedZipFile[],
  mode: RestoreMode,
  customName = '',
  prebuiltZipBytes?: Uint8Array,
  prebuiltZipName?: string,
  options: RestoreAttachmentOptions = {}
): Promise<RestoreOutput> {
  if (files.length === 0) {
    throw new Error('没有可导出的文件')
  }

  const maxAttachmentBytes = Math.max(0, Math.floor(options.maxAttachmentBytes ?? 0))
  const textFiles = files.filter((f) => !f.isMedia)
  const mediaFiles = files.filter((f) => f.isMedia)

  if (mode === 'zip') {
    const { fileName: baseZipName } = inferArchiveFileName(
      files.map((f) => f.relativePath),
      '.zip',
      customName || prebuiltZipName || ''
    )

    if (prebuiltZipBytes && (maxAttachmentBytes <= 0 || prebuiltZipBytes.byteLength <= maxAttachmentBytes)) {
      return {
        attachments: [{ fileName: baseZipName, mimeType: 'application/zip', bytes: prebuiltZipBytes }],
        summary: `完整目录树 ZIP (${files.length} 文件${mediaFiles.length > 0 ? `，含 ${mediaFiles.length} 媒体/非文本` : ''})`,
        textFileCount: textFiles.length,
        mediaFileCount: mediaFiles.length,
        splitPartCount: 1
      }
    }

    if (maxAttachmentBytes <= 0) {
      const zip = await buildZipArchive(
        files.map((f) => ({ relativePath: f.relativePath, content: f.bytes })),
        options.zipBuildOptions
      )
      return {
        attachments: [{ fileName: baseZipName, mimeType: 'application/zip', bytes: zip.bytes }],
        summary: `完整目录树 ZIP (${zip.fileCount} 文件${mediaFiles.length > 0 ? `，含 ${mediaFiles.length} 媒体/非文本` : ''})`,
        textFileCount: textFiles.length,
        mediaFileCount: mediaFiles.length,
        splitPartCount: 1
      }
    }

    const splitZips = await buildSplitZipAttachments(files, baseZipName, maxAttachmentBytes, options.zipBuildOptions)
    const splitLabel =
      splitZips.length > 1
        ? `已按 ≤${formatBytes(maxAttachmentBytes)} 自动拆分为 ${splitZips.length} 个独立 ZIP (${files.length} 文件)`
        : `完整目录树 ZIP (${files.length} 文件${mediaFiles.length > 0 ? `，含 ${mediaFiles.length} 媒体/非文本` : ''})`
    return {
      attachments: splitZips,
      summary: splitLabel,
      textFileCount: textFiles.length,
      mediaFileCount: mediaFiles.length,
      splitPartCount: splitZips.length
    }
  }

  // Hybrid modes (hybrid_md / hybrid_xml): merge all text/code into Markdown or XML with full tree + extract all images/PDFs/binaries as standalone File attachments
  if (maxAttachmentBytes > 0) {
    const oversizedMedia = mediaFiles.filter((mf) => mf.bytes.byteLength > maxAttachmentBytes)
    if (oversizedMedia.length > 0) {
      const sample = oversizedMedia
        .slice(0, 3)
        .map((m) => `「${m.relativePath}」(${formatBytes(m.bytes.byteLength)})`)
        .join('、')
      throw new Error(
        `媒体/非文本文件 ${sample}${oversizedMedia.length > 3 ? ` 等 ${oversizedMedia.length} 个` : ''} 超过单附件上限 ${formatBytes(maxAttachmentBytes)} 且不可无损拆分；请调大上限、设为 0（不限），或在工作台取消勾选`
      )
    }
  }

  const isXmlMode = mode === 'hybrid_xml'
  const textExt = isXmlMode ? '.xml' : '.md'
  const attachments: RestoredAttachment[] = []
  const usedNames = new Set<string>()
  const textBundleName =
    textFiles.length > 0
      ? inferArchiveFileName(
          files.map((f) => f.relativePath),
          textExt,
          customName
        ).fileName
      : null
  if (textBundleName) {
    usedNames.add(textBundleName.toLowerCase())
  }

  const mediaWithNames = mediaFiles.map((mf) => ({
    file: mf,
    uniqueName: makeUniqueAttachmentName(mf.relativePath, usedNames)
  }))

  let textPartCount = 0
  if (textFiles.length > 0 && textBundleName) {
    if (isXmlMode) {
      const xmlItems = files.map((f) => ({
        relativePath: f.relativePath,
        language: f.language,
        content: f.textContent ?? '',
        isBinary: f.isMedia
      }))
      const companionMedia: XmlCompanionMedia[] = mediaWithNames.map(({ file: m, uniqueName }) => ({
        relativePath: m.relativePath,
        attachmentName: uniqueName,
        mimeType: m.mimeType || 'application/octet-stream'
      }))
      const fullTree = buildDirectoryTreeText(files.map((f) => f.relativePath))
      const instruction = resolveTemplateInstruction(options.promptTemplate, {
        directory_tree: fullTree,
        file_count: files.length
      })
      const xmlText = buildSingleXmlText(xmlItems, {
        instruction,
        companionMedia
      })
      const xmlBytes = textEncoder.encode(xmlText)

      if (maxAttachmentBytes <= 0 || xmlBytes.byteLength <= maxAttachmentBytes) {
        attachments.push({
          fileName: textBundleName,
          mimeType: 'application/xml',
          bytes: xmlBytes
        })
        textPartCount = 1
      } else {
        const splitXmls = buildSplitXmlAttachments(
          files,
          textFiles,
          companionMedia,
          instruction,
          textBundleName,
          maxAttachmentBytes
        )
        attachments.push(...splitXmls)
        textPartCount = splitXmls.length
      }
    } else {
      const mdItems = files.map((f) => ({
        relativePath: f.relativePath,
        language: f.language,
        content: f.textContent ?? '',
        isBinary: f.isMedia
      }))
      let mappingSection = ''
      if (mediaWithNames.length > 0) {
        const mappingLines = mediaWithNames.map(({ file: m, uniqueName }) =>
          uniqueName !== m.relativePath
            ? `- \`${m.relativePath}\` → 附件 \`${uniqueName}\` (${m.mimeType})`
            : `- \`${m.relativePath}\` (${m.mimeType})`
        )
        mappingSection = `## Companion Media & Binary Attachments\n\n${mappingLines.join('\n')}\n\n`
      }

      let mdText = buildSingleMarkdownText(mdItems, 'ClipRelay Bundle')
      if (mappingSection) {
        mdText = `${mdText}\n${mappingSection.trimEnd()}\n`
      }
      const mdBytes = textEncoder.encode(mdText)

      if (maxAttachmentBytes <= 0 || mdBytes.byteLength <= maxAttachmentBytes) {
        attachments.push({
          fileName: textBundleName,
          mimeType: 'text/markdown',
          bytes: mdBytes
        })
        textPartCount = 1
      } else {
        const splitMds = buildSplitMarkdownAttachments(
          files,
          textFiles,
          mappingSection,
          textBundleName,
          maxAttachmentBytes
        )
        attachments.push(...splitMds)
        textPartCount = splitMds.length
      }
    }
  }

  for (const { file: mf, uniqueName } of mediaWithNames) {
    attachments.push({
      fileName: uniqueName,
      mimeType: mf.mimeType || 'application/octet-stream',
      bytes: mf.bytes
    })
  }

  const textDesc =
    textPartCount > 1
      ? `${textPartCount} 份拆分代码 ${textExt} (≤${formatBytes(maxAttachmentBytes)})`
      : textFiles.length > 0
        ? `代码 ${textExt} (${textFiles.length} 文件)`
        : ''
  const summary =
    textFiles.length > 0 && mediaFiles.length > 0
      ? `${textDesc} + ${mediaFiles.length} 个独立媒体/文件附件`
      : textFiles.length > 0
        ? textPartCount > 1
          ? `已按 ≤${formatBytes(maxAttachmentBytes)} 拆分为 ${textPartCount} 份独立 ${textExt} (${textFiles.length} 个代码文件)`
          : `单文件 ${textExt} (${textFiles.length} 个代码文件)`
        : `${mediaFiles.length} 个独立媒体/文件附件`

  return {
    attachments,
    summary,
    textFileCount: textFiles.length,
    mediaFileCount: mediaFiles.length,
    splitPartCount: Math.max(1, textPartCount)
  }
}

export async function restoreZipBytesToAttachments(
  zipBytes: Uint8Array,
  archiveName: string,
  mode: RestoreMode,
  excludeSensitive: boolean,
  customName = '',
  options: RestoreAttachmentOptions = {}
): Promise<RestoreOutput> {
  const maxAttachmentBytes = Math.max(0, Math.floor(options.maxAttachmentBytes ?? 0))
  const fitsZipLimit = maxAttachmentBytes <= 0 || zipBytes.byteLength <= maxAttachmentBytes

  if (mode === 'zip' && fitsZipLimit) {
    const manifest = readZipManifest(zipBytes)
    let canUseFastPath = true
    if (excludeSensitive) {
      const nonPathSensitive = manifest.filter((e) => !e.isSensitive)
      if (nonPathSensitive.length === 0) {
        throw new Error('归档中没有可注入的非敏感文件（请在侧边栏读入工作台手动勾选）')
      }
      const hasPathSensitive = nonPathSensitive.length < manifest.length
      if (hasPathSensitive) {
        canUseFastPath = false
      } else if (!options.preScanned) {
        // Selective scan: skips binary/media/>512 KiB entries without inflating them,
        // preserving the zero-repack fast path for clean archives.
        canUseFastPath = !(await hasZipContentSecrets(zipBytes, options.zipReadOptions))
      }
    }
    if (canUseFastPath) {
      const { fileName: baseZipName } = inferArchiveFileName(
        manifest.map((e) => e.relativePath),
        '.zip',
        customName || archiveName || ''
      )
      let mediaFileCount = 0
      for (const entry of manifest) {
        if (entry.isMedia) mediaFileCount++
      }
      const textFileCount = manifest.length - mediaFileCount
      return {
        attachments: [{ fileName: baseZipName, mimeType: 'application/zip', bytes: zipBytes }],
        summary: `完整目录树 ZIP (${manifest.length} 文件${mediaFileCount > 0 ? `，含 ${mediaFileCount} 媒体/非文本` : ''})`,
        textFileCount,
        mediaFileCount,
        splitPartCount: 1
      }
    }
  }

  const allEntries = await readZipArchive(zipBytes, options.zipReadOptions)
  const filtered = excludeSensitive ? allEntries.filter((e) => !e.isSensitive) : allEntries
  if (filtered.length === 0) {
    throw new Error('归档中没有可注入的非敏感文件（请在侧边栏读入工作台手动勾选）')
  }
  const canReusePrebuilt = mode === 'zip' && filtered.length === allEntries.length
  return buildRestoreAttachments(
    filtered,
    mode,
    customName,
    canReusePrebuilt ? zipBytes : undefined,
    canReusePrebuilt ? archiveName : undefined,
    options
  )
}
