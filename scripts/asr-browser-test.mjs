// Invoked by the ignored Rust integration test. Uses an isolated Chrome profile.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

const [chrome, url, mode] = process.argv.slice(2);
const profile = await mkdtemp(join(tmpdir(), 'oddly-asr-'));
const headed = process.env.ODDLY_CHROME_HEADED === '1';
const proc = spawn(chrome, [
  ...(headed ? [] : ['--headless=new']), '--remote-debugging-port=0',
  '--user-data-dir=' + profile, '--no-first-run',
  ...(mode === 'fixture' ? ['--disable-background-networking'] : []), 'about:blank',
], { stdio: 'ignore', windowsHide: !headed });
let spawnError;
proc.on('error', error => { spawnError = error; });
let ws;

async function until(fn, ms = 10000) {
  const end = Date.now() + ms;
  do {
    if (spawnError) throw spawnError;
    if (proc.exitCode !== null) throw new Error('Chrome exited: ' + proc.exitCode);
    const result = await fn();
    if (result) return result;
    await delay(50);
  } while (Date.now() < end);
  throw new Error('Timed out waiting for Chrome');
}

function instrument(mode) {
  const useNative = mode !== 'fixture';
  const Native = window.SpeechRecognition || window.webkitSpeechRecognition;
  if (!Native) throw new Error('Native SpeechRecognition is unavailable');
  window.oddlySessions = [];
  let installed = false;
  class Recognition {
    get processLocally() { return this.local ?? false; }
    set processLocally(value) { this.local = value; }
    static async available(opts) {
      if (useNative) return Native.available(opts);
      if (opts.langs[0] !== 'zh-CN' || !opts.processLocally) throw new Error('Invalid local options');
      return installed ? 'available' : 'downloadable';
    }
    static async install(opts) {
      if (useNative) return Native.install(opts);
      return installed = opts.langs[0] === 'zh-CN' && opts.processLocally;
    }
    start(track) {
      if (!(track instanceof MediaStreamTrack) || track.kind !== 'audio' || track.readyState !== 'live') {
        throw new Error('Expected a live audio track');
      }
      const sample = { track, rate: context.sampleRate, local: this.processLocally, peak: 0, aborted: false, stopped: false, error: null };
      window.oddlySessions.push(sample);
      const source = context.createMediaStreamSource(new MediaStream([track]));
      const analyser = context.createAnalyser();
      analyser.fftSize = 512;
      source.connect(analyser);
      const data = new Float32Array(analyser.fftSize);
      const timer = setInterval(() => {
        analyser.getFloatTimeDomainData(data);
        for (const n of data) sample.peak = Math.max(sample.peak, Math.abs(n));
      }, 10);
      this.done = () => { clearInterval(timer); source.disconnect(); };
      this.sample = sample;
      if (useNative) {
        const rec = this.rec = new Native();
        if (mode === 'local') {
          if (!this.processLocally || !('processLocally' in rec)) throw new Error('Expected offline recognition');
          rec.processLocally = true;
          if (!rec.processLocally) throw new Error('Cannot force offline recognition');
        }
        rec.lang = this.lang;
        rec.continuous = this.continuous;
        rec.interimResults = this.interimResults;
        rec.onstart = () => this.onstart();
        rec.onresult = evt => this.onresult(evt);
        rec.onerror = evt => { sample.error = evt.error; this.onerror(evt); };
        rec.onend = () => { this.done(); this.onend(); };
        rec.start(track);
      } else {
        setTimeout(() => this.onstart(), 35);
      }
    }
    abort() {
      this.sample.aborted = true;
      this.done();
      this.rec?.abort();
      if (!this.rec) setTimeout(() => this.onerror({ error: 'aborted' }), 100);
    }
    stop() {
      this.sample.stopped = true;
      if (this.rec) return this.rec.stop();
      this.done();
      const finals = [{ transcript: 'track ' + window.oddlySessions.length }];
      finals.isFinal = true;
      this.onresult({ results: [finals] });
      this.onend();
    }
  }
  window.SpeechRecognition = Recognition;
}

try {
  const port = await until(async () => (await readFile(join(profile, 'DevToolsActivePort'), 'utf8')
    .catch(() => '')).split('\n')[0]);
  const pages = await (await fetch('http://127.0.0.1:' + port + '/json/list')).json();
  ws = new WebSocket(pages.find(page => page.type === 'page').webSocketDebuggerUrl);
  await once(ws, 'open');
  let id = 0;
  const commands = new Map();
  ws.onmessage = ({ data }) => {
    const reply = JSON.parse(data);
    if (reply.method === 'Runtime.exceptionThrown') console.error(reply.params.exceptionDetails.exception?.description);
    const cmd = commands.get(reply.id);
    if (cmd) {
      commands.delete(reply.id);
      if (reply.error) cmd.reject(new Error(JSON.stringify(reply.error)));
      else cmd.resolve(reply.result);
    }
  };
  const call = (method, params = {}) => new Promise((resolve, reject) => {
    commands.set(++id, { resolve, reject });
    ws.send(JSON.stringify({ id, method, params }));
  });
  const evaluate = async (expression, userGesture = false) => {
    const result = await call('Runtime.evaluate', { expression, userGesture, returnByValue: true });
    if (result.exceptionDetails) throw new Error(result.result.description);
    return result.result.value;
  };
  await call('Page.enable');
  await call('Page.addScriptToEvaluateOnNewDocument', {
    source: '(' + instrument.toString() + ')(' + JSON.stringify(mode) + ')',
  });
  await call('Runtime.enable');
  if (mode === 'fixture') {
    const userAgent = await evaluate('navigator.userAgent');
    await call('Emulation.setUserAgentOverride', { userAgent: 'OddlyVoiceUnsupportedTest' });
    await call('Page.navigate', { url });
    await until(() => evaluate('document.querySelector("#transfer")?.hidden === false'));
    assert.equal(await evaluate('document.querySelector("#pair-link").value'), url);
    assert.equal(await evaluate('document.querySelector("#connect").disabled'), true);
    assert.equal(await evaluate('location.hash'), '');
    await call('Page.navigate', { url: 'about:blank' });
    await until(() => evaluate('location.href === "about:blank"').catch(() => false));
    await call('Emulation.setUserAgentOverride', { userAgent });
  }
  await call('Page.navigate', { url });
  await until(() => evaluate('document.querySelector("#connect")?.disabled === false').catch(() => false));
  assert.equal(await evaluate('Array.isArray(window.oddlySessions)'), true, 'Chrome test instrumentation did not run');
  assert.equal(await evaluate('document.querySelector("#connect").disabled'), false);
  await evaluate('document.querySelector("#connect").click()', true);
  if (mode !== 'native') {
    await until(() => evaluate('!install.hidden || state.textContent.includes("离线识别已就绪")'));
    assert.equal(await evaluate('oddlySessions.length'), 0, 'No recognizer before the local pack is ready');
    if (await evaluate('!install.hidden')) {
      await evaluate('install.click()', true);
      await until(async () => {
        const status = await evaluate('state.textContent');
        if (status.includes('失败')) throw new Error(status);
        return status.includes('已安装');
      }, 90000);
    }
    console.log('local ready');
  }
  try {
    await until(() => evaluate('window.oddlySessions?.length >= ' + (mode === 'fixture' ? 3 : 1)), 20000);
  } catch (error) {
    console.error(await evaluate('({ count: window.oddlySessions?.length, status: document.querySelector("#state")?.textContent })'));
    throw error;
  }
  const snapshot = 'oddlySessions.map(({track, ...s}) => ({...s, state: track.readyState}))';
  const sessions = await until(async () => {
    const rows = await evaluate(snapshot);
    return rows.every(row => row.state === 'ended') && rows;
  }, 35000);
  console.error(JSON.stringify(sessions));
  assert.ok(sessions.every(row => row.rate === 16000));
  if (mode !== 'fixture') {
    assert.equal(sessions[0].local, mode === 'local');
    assert.equal(sessions[0].error, null, 'Native SpeechRecognition error');
    assert.ok(sessions[0].peak > 0.02);
  } else {
    assert.deepEqual(sessions.map(s => [s.aborted, s.stopped]), [[true, false], [false, true], [false, true]]);
    assert.deepEqual(sessions.map(s => s.local), [false, false, true]);
    for (const row of sessions.slice(1)) assert.ok(Math.abs(row.peak - 12000 / 32768) < 0.02);
  }
  await evaluate('document.querySelector("#connect").click()', true);
  await until(() => evaluate('context.state === "closed"'));
} finally {
  ws?.close();
  if (proc.pid && proc.exitCode === null) {
    const stopped = once(proc, 'exit');
    proc.kill();
    await Promise.race([stopped, delay(2500, undefined, { ref: false })]);
  }
  await rm(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
}
