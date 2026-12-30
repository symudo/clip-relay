import { execFileSync } from 'node:child_process'
import * as fs from 'node:fs/promises'
import * as os from 'node:os'
import * as path from 'node:path'
import { fileURLToPath } from 'node:url'
import * as esbuild from 'esbuild'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const rootDir = path.resolve(__dirname, '..')

function findChromeBinary() {
  const candidates = [
    process.env.CHROME_BIN,
    '/usr/bin/google-chrome',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser'
  ].filter(Boolean)
  return candidates[0] || 'google-chrome'
}

async function main() {
  const tmpDir = await fs.mkdtemp(path.join(os.tmpdir(), 'clip-relay-bench-'))
  try {
    const bundlePath = path.join(tmpDir, 'delivery.bundle.js')
    await esbuild.build({
      entryPoints: [path.join(rootDir, 'browser-extension', 'src', 'content', 'delivery.ts')],
      bundle: true,
      format: 'iife',
      globalName: 'DeliveryMod',
      platform: 'browser',
      target: 'es2022',
      outfile: bundlePath,
      logLevel: 'warning'
    })
    const bundleCode = await fs.readFile(bundlePath, 'utf8')

    const htmlPath = path.join(tmpDir, 'bench.html')
    const html = `<!doctype html>
<html>
<head><meta charset="utf-8"><title>Delivery Confirmation Benchmark</title></head>
<body>
<div id="result">PENDING</div>
<script>${bundleCode}</script>
<script>
(async () => {
  const { waitForAttachmentConfirmation, OVERLAY_HOST_ID } = window.DeliveryMod;

  const adapter = {
    id: 'generic',
    displayName: 'Generic',
    matchesHost: () => true,
    defaultOrder: ['input', 'paste', 'drop'],
    findEditor: (doc = document) => doc.getElementById('editor'),
    findDropTarget: (editor) => editor,
    findUploadScope: (_editor, doc = document) => doc.body,
    attachmentPreviewSelectors: [
      '[data-testid*="attachment"]',
      '[data-testid*="file"]',
      '[class*="attachment" i]',
      '[class*="file-chip" i]'
    ],
    progressSelectors: ['[role="progressbar"]', 'svg.animate-spin']
  };

  // Exact baseline implementation (pre-optimization) for apples-to-apples comparison
  function escapeCssAttr(str) {
    return str.replace(/\\\\/g, '\\\\\\\\').replace(/"/g, '\\\\"');
  }
  function isExcludedNode(node, editor, allowInsideEditor = false) {
    if (node.closest && node.closest('#' + OVERLAY_HOST_ID)) return true;
    if (editor) {
      if (node === editor) return true;
      if (!allowInsideEditor && editor.contains(node)) return true;
    }
    return false;
  }
  function countSignalsBaseline(scope, selectors, editor, allowInsideEditor = false) {
    if (selectors.length === 0) return 0;
    let count = 0;
    const combined = selectors.join(', ');
    for (const el of Array.from(scope.querySelectorAll(combined))) {
      if (!isExcludedNode(el, editor, allowInsideEditor)) count++;
    }
    return count;
  }
  function countFileNameMentionsBaseline(scope, fileName, editor, allowInsideEditor = false) {
    const needle = fileName.toLowerCase();
    const stem = needle.replace(/\\.[^.]+$/, '');
    let hits = 0;
    const attrQuery = stem.length >= 4 ? stem : needle;
    if (attrQuery.length >= 3) {
      const attrSel = '[title*="' + escapeCssAttr(attrQuery) + '" i], [aria-label*="' + escapeCssAttr(attrQuery) + '" i]';
      for (const el of Array.from(scope.querySelectorAll(attrSel))) {
        if (!isExcludedNode(el, editor, allowInsideEditor)) hits++;
      }
    }
    const walker = scope.ownerDocument.createTreeWalker(scope, NodeFilter.SHOW_TEXT);
    let current = walker.nextNode();
    while (current) {
      const parentEl = current.parentElement;
      if (parentEl && !isExcludedNode(parentEl, editor, allowInsideEditor)) {
        const txt = (current.nodeValue || '').toLowerCase();
        if (txt.includes(needle) || (stem.length >= 6 && txt.includes(stem))) hits++;
      }
      current = walker.nextNode();
    }
    return hits;
  }
  function waitForAttachmentConfirmationBaseline(scope, adp, fileName, editor, timeoutMs) {
    const allowInside = Boolean(adp.allowAttachmentSignalsInsideEditor);
    const baselinePreviews = countSignalsBaseline(scope, adp.attachmentPreviewSelectors, editor, allowInside);
    const baselineProgress = countSignalsBaseline(scope, adp.progressSelectors, editor, allowInside);
    const baselineNames = countFileNameMentionsBaseline(scope, fileName, editor, allowInside);
    const check = () => {
      if (countFileNameMentionsBaseline(scope, fileName, editor, allowInside) > baselineNames) return true;
      if (countSignalsBaseline(scope, adp.attachmentPreviewSelectors, editor, allowInside) > baselinePreviews) return true;
      if (countSignalsBaseline(scope, adp.progressSelectors, editor, allowInside) > baselineProgress) return true;
      return false;
    };
    let cleanup = () => {};
    const promise = new Promise((resolve) => {
      let done = false;
      let timer = null;
      const finish = (res) => {
        if (done) return;
        done = true;
        observer.disconnect();
        if (timer !== null) clearTimeout(timer);
        resolve(res);
      };
      const observer = new MutationObserver(() => {
        if (check()) finish(true);
      });
      cleanup = () => finish(false);
      observer.observe(scope, { childList: true, subtree: true, attributes: true, characterData: true });
      timer = setTimeout(() => finish(check()), timeoutMs);
    });
    return { promise, cancel: cleanup };
  }

  // Build simulated large chat DOM (~2,500 elements, ~5,000 nodes)
  const editor = document.createElement('div');
  editor.id = 'editor';
  editor.setAttribute('contenteditable', 'true');
  document.body.appendChild(editor);

  const overlay = document.createElement('div');
  overlay.id = OVERLAY_HOST_ID;
  for (let i = 0; i < 100; i++) {
    const p = document.createElement('p');
    p.textContent = 'Extension overlay status item ' + i;
    overlay.appendChild(p);
  }
  document.body.appendChild(overlay);

  const spinner = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  spinner.setAttribute('class', 'animate-spin');
  document.body.appendChild(spinner);

  const feed = document.createElement('div');
  const streamTextNodes = [];
  for (let i = 0; i < 2000; i++) {
    const msg = document.createElement('div');
    msg.className = 'chat-turn';
    const title = document.createElement('span');
    title.setAttribute('title', 'Turn ' + i);
    const txt = document.createTextNode('Assistant response paragraph #' + i + ' with detailed explanation text.');
    title.appendChild(txt);
    msg.appendChild(title);
    feed.appendChild(msg);
    if (i < 30) streamTextNodes.push(txt);
  }
  document.body.appendChild(feed);

  async function runScenario(label, watcherFn) {
    const start = performance.now();
    const watcher = watcherFn(document.body, adapter, 'quarterly-report.pdf', editor, 5000);
    const rounds = 200;
    for (let r = 0; r < rounds; r++) {
      // Rapid spinner style/transform animation + streaming text + chat chunk appends
      spinner.setAttribute('style', 'transform: rotate(' + (r * 9) + 'deg)');
      spinner.setAttribute('transform', 'rotate(' + (r * 9) + ')');
      streamTextNodes[r % streamTextNodes.length].nodeValue = 'Streaming token batch ' + r + ' for active reply...';
      if (r % 4 === 0) {
        const span = document.createElement('span');
        span.textContent = 'streamed chunk ' + r;
        feed.appendChild(span);
      }
      // Yield a microtask so MutationObserver delivers each batch just like real browser ticks
      await Promise.resolve();
    }
    // Finally insert the real attachment preview and measure confirmation
    const chip = document.createElement('div');
    chip.setAttribute('data-testid', 'attachment-chip');
    chip.textContent = 'quarterly-report.pdf';
    feed.appendChild(chip);
    const confirmed = await watcher.promise;
    const elapsedMs = performance.now() - start;
    chip.remove();
    return { label, confirmed, elapsedMs: Number(elapsedMs.toFixed(2)) };
  }

  // Warmup
  await runScenario('warmup', waitForAttachmentConfirmation);

  const baseline = await runScenario('baseline', waitForAttachmentConfirmationBaseline);
  const optimized = await runScenario('optimized', waitForAttachmentConfirmation);
  const speedup = Number((baseline.elapsedMs / Math.max(optimized.elapsedMs, 0.01)).toFixed(2));
  const reductionPct = Number((((baseline.elapsedMs - optimized.elapsedMs) / baseline.elapsedMs) * 100).toFixed(1));

  // Also verify real Chrome DOM exclusion & WorkBuddy inline chip behavior
  const overlayOnly = waitForAttachmentConfirmation(document.body, adapter, 'secret-doc.pdf', editor, 80);
  const fakeOverlayChip = document.createElement('div');
  fakeOverlayChip.setAttribute('data-testid', 'attachment-chip');
  fakeOverlayChip.textContent = 'secret-doc.pdf';
  overlay.appendChild(fakeOverlayChip);
  const overlayConfirmed = await overlayOnly.promise;
  fakeOverlayChip.remove();

  const wbAdapter = { ...adapter, allowAttachmentSignalsInsideEditor: true };
  const wbWatcher = waitForAttachmentConfirmation(document.body, wbAdapter, 'workbuddy-file.zip', editor, 500);
  const wbChip = document.createElement('span');
  wbChip.className = 'file-chip';
  wbChip.textContent = 'workbuddy-file.zip';
  editor.appendChild(wbChip);
  const wbConfirmed = await wbWatcher.promise;
  wbChip.remove();

  document.getElementById('result').textContent = JSON.stringify({
    domElements: document.body.querySelectorAll('*').length,
    mutationRounds: 200,
    baseline,
    optimized,
    speedup,
    reductionPct,
    checks: {
      overlayExcluded: overlayConfirmed === false,
      workbuddyInlineChipConfirmed: wbConfirmed === true
    }
  });
})();
</script>
</body>
</html>`
    await fs.writeFile(htmlPath, html, 'utf8')

    const chromeBin = findChromeBinary()
    const stdout = execFileSync(
      chromeBin,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--virtual-time-budget=10000',
        '--dump-dom',
        `file://${htmlPath}`
      ],
      { encoding: 'utf8', maxBuffer: 20 * 1024 * 1024 }
    )

    const match = stdout.match(/<div id="result">([^<]+)<\/div>/)
    if (!match) {
      throw new Error(`Benchmark result not found in Chrome output`)
    }
    const report = JSON.parse(match[1])
    console.log('=== Delivery Attachment Confirmation Benchmark (Real Headless Chrome) ===')
    console.log(JSON.stringify(report, null, 2))
    if (!report.baseline.confirmed || !report.optimized.confirmed) {
      throw new Error('Expected both baseline and optimized watchers to confirm attachment')
    }
    if (!report.checks.overlayExcluded || !report.checks.workbuddyInlineChipConfirmed) {
      throw new Error(`Real Chrome functional check failed: ${JSON.stringify(report.checks)}`)
    }
    if (report.optimized.elapsedMs >= report.baseline.elapsedMs) {
      throw new Error(
        `Expected optimized (${report.optimized.elapsedMs}ms) to be faster than baseline (${report.baseline.elapsedMs}ms)`
      )
    }
  } finally {
    await fs.rm(tmpDir, { recursive: true, force: true })
  }
}

main().catch((err) => {
  console.error(err)
  process.exit(1)
})
