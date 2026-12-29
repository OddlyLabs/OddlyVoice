// Exercise the same change handler and JSON renderer as the offline generator.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

const doc = name => readFileSync(new URL('../docs/' + name, import.meta.url), 'utf8');
const html = doc('plugin-dev.html');
const source = html.slice(html.indexOf('const presets ='), html.indexOf('[els.proto, els.id'));
const els = Object.fromEntries(['proto', 'id', 'name', 'short', 'endpoint', 'endpointLabel',
  'argsWrap', 'args', 'domains', 'domainsWrap', 'encoding', 'encodingWrap', 'textPath',
  'textPathWrap', 'file', 'valid', 'out'].map(key =>
  [key, { value: '', style: {}, addEventListener(type, fn) { this[type] = fn; } }]));
runInNewContext(source, { els, ID_RE: /^[a-z0-9][a-z0-9_-]{0,47}$/, RESERVED_IDS: new Set() });
for (const protocol of ['openai-http', 'ws-stream', 'wyoming-tcp', 'wyoming-stdio', 'http-audio']) {
  els.proto.value = protocol;
  els.proto.change();
  assert.equal(els.encodingWrap.hidden, protocol !== 'http-audio');
  if (protocol === 'http-audio') {
    els.textPath.value = '$.results.*.text';
    for (const encoding of ['wav', 'pcm16', 'json-base64', 'multipart']) {
      els.encoding.value = encoding;
      els.proto.change();
      const { transport } = JSON.parse(els.out.textContent);
      assert.equal(transport.protocol, protocol);
      assert.equal(transport.encoding, encoding);
      assert.equal(transport.textPath, '$.results.*.text');
      console.log(els.out.textContent.replaceAll('\n', ' '));
    }
  } else {
    const manifest = JSON.parse(els.out.textContent);
    assert.equal(manifest.transport.protocol, protocol);
    console.log(JSON.stringify(manifest));
  }
}
for (const matches of [html.matchAll(/<pre><code>([\s\S]*?)<\/code><\/pre>/g),
  doc('PLUGIN_DEVELOPMENT.md').matchAll(/\x60{3}json\s*([\s\S]*?)\x60{3}/g)]) {
  let count = 0;
  for (const [, snippet] of matches) {
    if (!snippet.includes('"ovpp"')) continue;
    const raw = snippet.replaceAll('&lt;', '<').replaceAll('&gt;', '>').replaceAll('&amp;', '&');
    console.log(JSON.stringify(JSON.parse(raw)));
    count++;
  }
  assert.equal(count, 2);
}
