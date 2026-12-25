# ClipRelay Archive Protocol (`CR-ARCHIVE-V1`)

`CR-ARCHIVE-V1` is a 100% ASCII plain-text transport envelope designed to carry lossless `.zip` archives—preserving exact directory hierarchies and arbitrary binary/text files (code, PNG/JPEG/WebP/SVG images, PDFs, Office documents, fonts, etc.)—across plain-text clipboards between IDE plugins, the Rust ClipRelay desktop app, and the MV3 browser extension.

## Wire Format

```text
<<<CLIP-RELAY-ARCHIVE-V1>>>
{"v":1,"id":"<transfer-id>","name":"<archive.zip>","part":1,"total":1,"rawSize":12345,"sha256":"<64-hex>","files":12,"mediaCount":2}
<standard Base64 (no whitespace required; decoders strip CR/LF/spaces)>
<<<END-CLIP-RELAY-ARCHIVE-V1>>>
```

## Rules

1. **Markers**:
   - Start line: `<<<CLIP-RELAY-ARCHIVE-V1>>>`
   - End line: `<<<END-CLIP-RELAY-ARCHIVE-V1>>>`
   - Leading/trailing whitespace and UTF-8 BOM (`\uFEFF`) are ignored by parsers.
2. **Header JSON (line 2)**:
   - `v`: Protocol version integer (`1`).
   - `id`: Stable transfer identifier shared across all parts of the same archive (e.g. first 16 hex chars of SHA-256 or UUID).
   - `name`: Suggested archive filename ending in `.zip`.
   - `part`: 1-based part index (`1 <= part <= total`).
   - `total`: Total part count (`>= 1`).
   - `rawSize`: Exact byte length of the complete reassembled `.zip` binary.
   - `sha256`: Lowercase 64-char hex SHA-256 digest of the complete reassembled `.zip` binary.
   - `files`: Optional informational file count inside the archive.
   - `mediaCount`: Optional informational non-text/binary file count inside the archive.
3. **Chunking (Multi-Part Mode)**:
   - Default soft archive limit: **50 MB** (`52_428_800` bytes).
   - Default auto-split threshold: **6 MB** (`6_291_456` bytes) of raw `.zip` bytes per part (~8 MB Base64 per part).
   - Multi-part slicing happens on the **raw `.zip` byte array** before Base64 encoding each part, so each part decodes cleanly to a byte slice and concatenating slices `1..total` reproduces the exact original `.zip` bytes.
4. **Integrity Verification**:
   - Receivers MUST verify `reassembled.byteLength === header.rawSize` and `sha256(reassembled) === header.sha256` before trusting or unpacking the archive.
5. **Backward Compatibility**:
   - Plain text and classic BlockClip (`File: path/to/file\n```lang\n...\n````) payloads are NOT wrapped in `CR-ARCHIVE-V1`when only text is needed; all receivers support`CR-ARCHIVE-V1`, classic BlockClip text, and plain text seamlessly.
