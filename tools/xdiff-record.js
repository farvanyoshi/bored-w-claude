#!/usr/bin/env node
// Record the differential suite's references with Playwright's Chromium,
// for machines without the CEF build (`cs-xdiff record` needs it).
//
//   node tools/xdiff-record.js [--out DIR] FILTER...
//
// Writes NAME.ref.{console,boxes,png} next to each page whose path contains
// a FILTER (or into DIR, to compare with the committed references).
const { chromium } = require('playwright');
const fs = require('fs');
const path = require('path');

const root = path.resolve(__dirname, '..', 'tests', 'differential');
const probe = fs.readFileSync(path.join(__dirname, '..', 'crates/cs-xdiff/src/probe.js'), 'utf8');
const LEVELS = { warning: 'warn', error: 'error', debug: 'debug' };
const escape = (s) => s.replace(/[\u0000-\u001f\u007f-\u009f]/g, (c) =>
  c === '\n' ? '\\n' : c === '\t' ? '\\t' : c === '\r' ? '\\r' : `\\u{${c.charCodeAt(0).toString(16)}}`);

(async () => {
  const args = process.argv.slice(2);
  const oi = args.indexOf('--out');
  const out = oi >= 0 ? args.splice(oi, 2)[1] : null;
  const pages = ['js', 'dom', 'layout', 'paint']
    .flatMap((d) => fs.readdirSync(path.join(root, d)).filter((f) => f.endsWith('.html')).map((f) => `${d}/${f}`))
    .filter((p) => args.some((a) => p.includes(a)));
  if (!pages.length) throw new Error('no page matches (give at least one FILTER)');
  const browser = await chromium.launch({ args: ['--disable-lcd-text', '--hide-scrollbars', '--force-color-profile=srgb'] });
  for (const p of pages) {
    const page = await browser.newPage({ viewport: { width: 800, height: 600 }, deviceScaleFactor: 1 });
    const lines = [];
    // CEF does not log failed loads
    page.on('console', (m) => m.text().startsWith('Failed to load resource') || lines.push(`${LEVELS[m.type()] || 'info'}\t${escape(m.text())}`));
    page.on('pageerror', (e) => lines.push(`error\tUncaught ${escape(String(e))}`));
    await page.goto('file://' + path.join(root, p));
    await page.waitForTimeout(500);
    const png = await page.screenshot();
    const boxes = await page.evaluate(probe);
    const base = path.join(out ? path.resolve(out, path.dirname(p)) : path.join(root, path.dirname(p)), path.basename(p, '.html'));
    fs.mkdirSync(path.dirname(base), { recursive: true });
    fs.writeFileSync(base + '.ref.console', lines.map((l) => l + '\n').join(''));
    fs.writeFileSync(base + '.ref.boxes', boxes);
    fs.writeFileSync(base + '.ref.png', png);
    console.log(p);
    await page.close();
  }
  await browser.close();
})().catch((e) => { console.error(e.message); process.exit(1); });
