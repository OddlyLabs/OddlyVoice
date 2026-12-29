// Count surplus occurrences of exact runs of Rust source lines. No production files are modified.
import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';

const root = process.argv[2] ?? 'crates';
const width = Number(process.argv[3] ?? 8);
if (!Number.isSafeInteger(width) || width < 1) throw new Error('Expected a positive integer width');
const seen = new Map();
let total = 0, duplicates = 0;
for (const path of readdirSync(root, {recursive: true}).sort()) {
  if (!path.endsWith('.rs') || !/^(app|platform|core)[\\/]src[\\/]/.test(path)) continue;
  const lines = readFileSync(join(root, path), 'utf8').split(/\r?\n/);
  const window = [];
  let end = -1, skipUntil = -1;
  for (const [i, raw] of lines.entries()) {
    const line = raw.trim();
    if (i <= skipUntil) continue;
    // Test modules use rustfmt's closing brace at their parent indentation.
    if (/^#\[cfg\(.*\btest\b.*\)\]$/.test(line) && /^\s*mod \w+ \{/.test(lines[i + 1])) {
      const close = raw.slice(0, raw.indexOf('#')) + '}';
      skipUntil = lines.indexOf(close, i + 2);
      if (skipUntil < 0) throw new Error('Unclosed test module in ' + path);
      window.length = 0;
      continue;
    }
    if (!line || line.startsWith('//') || !/[\p{L}\d]/u.test(line)) continue;
    total++;
    window.push({line, i});
    if (window.length < width) continue;
    const key = window.map(x => x.line).join('\n');
    if (seen.has(key)) {
      const added = window.filter(x => x.i > end).length;
      if (added === width) console.log(`${path}:${window[0].i+1} <- ${seen.get(key)}`);
      duplicates += added;
      end = i;
    } else seen.set(key, `${path}:${window[0].i+1}`);
    window.shift();
  }
}
console.log({width, total, duplicates});
