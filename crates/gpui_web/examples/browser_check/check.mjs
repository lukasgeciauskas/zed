#!/usr/bin/env node
// Checks Astryx patches R44 to R46 in headless Chrome, over the DevTools protocol (Node's
// built-ins only, Node 22 or later): the page (main.rs) is GPUI on the web with
//
//   R44  its accessibility tree mirrored into ARIA DOM: Chrome's own accessibility tree
//        (Accessibility.getFullAXTree) has the roles, names, descriptions, states,
//        relations and live region, at the canvas's places; a click on a mirrored element
//        (as a screen reader's) and its focus reach GPUI, GPUI's focus moves the browser's,
//        and keys pressed there reach GPUI;
//   R45  credential fields as real inputs in a form, filled and typed into, their values
//        and focus both ways, the form leaving the page with the fields;
//   R46  the browser's colour picker hosted at a GPUI element: moved by scrolling,
//        clipped by its scroller, cut by a box painted over it, hidden with it, focused
//        both ways, in the accessibility tree under its element.
//
// Build, bind and check (from this directory):
//
//   node check.mjs --build      cargo build, wasm-bindgen into dist/, then the checks
//   node check.mjs              the checks on dist/ as built
//
// Options: --chrome PATH (or $CHROME), --gpu (the real GPU; SwiftShader otherwise),
// --keep (leave Chrome's profile), --verbose.

import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { createServer } from 'node:http';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const argv = process.argv.slice(2);
const flag = (name) => argv.includes(name);
const option = (name) => (argv.includes(name) ? argv[argv.indexOf(name) + 1] : undefined);
const verbose = flag('--verbose');
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const dist = join(here, 'dist');

if (flag('--build')) {
  const run = (command, args) => {
    console.log('> ' + command + ' ' + args.join(' '));
    const result = spawnSync(command, args, { cwd: here, stdio: 'inherit', shell: process.platform === 'win32' });
    if (result.status !== 0) process.exit(result.status ?? 1);
  };
  run('cargo', ['build', '--offline', '--target', 'wasm32-unknown-unknown']);
  mkdirSync(dist, { recursive: true });
  run('wasm-bindgen', ['--target', 'web', '--no-typescript', '--out-dir', 'dist',
    'target/wasm32-unknown-unknown/debug/astryx-web-check.wasm']);
  copyFileSync(join(here, 'index.html'), join(dist, 'index.html'));
}
if (!existsSync(join(dist, 'astryx-web-check_bg.wasm'))) {
  console.error('check: no dist/ yet; run node check.mjs --build');
  process.exit(2);
}

function findChrome() {
  const given = option('--chrome') ?? process.env.CHROME;
  if (given) return given;
  const candidates = process.platform === 'win32'
    ? [join(process.env.PROGRAMFILES ?? 'C:/Program Files', 'Google/Chrome/Application/chrome.exe'),
       join(process.env['PROGRAMFILES(X86)'] ?? 'C:/Program Files (x86)', 'Google/Chrome/Application/chrome.exe'),
       join(process.env.LOCALAPPDATA ?? '', 'Google/Chrome/Application/chrome.exe'),
       join(process.env['PROGRAMFILES(X86)'] ?? 'C:/Program Files (x86)', 'Microsoft/Edge/Application/msedge.exe')]
    : process.platform === 'darwin'
      ? ['/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', '/Applications/Chromium.app/Contents/MacOS/Chromium']
      : ['/usr/bin/google-chrome', '/usr/bin/google-chrome-stable', '/usr/bin/chromium', '/usr/bin/chromium-browser'];
  const found = candidates.find((c) => existsSync(c));
  if (!found) { console.error('check: no Chrome found; pass --chrome PATH or set CHROME'); process.exit(2); }
  return found;
}

const MIME = { '.html': 'text/html; charset=utf-8', '.js': 'text/javascript; charset=utf-8', '.wasm': 'application/wasm' };
const server = createServer((req, res) => {
  const path = decodeURIComponent(req.url.split(/[?#]/)[0]).replace(/^\/+/, '') || 'index.html';
  if (path.split('/').includes('..')) { res.writeHead(403).end(); return; }
  try {
    const body = readFileSync(join(dist, path));
    res.writeHead(200, { 'Content-Type': MIME[extname(path)] ?? 'application/octet-stream', 'Cache-Control': 'no-store' });
    res.end(body);
  } catch { res.writeHead(404).end(); }
});
await new Promise((r) => server.listen(0, '127.0.0.1', r));
const url = 'http://127.0.0.1:' + server.address().port + '/';

const profile = mkdtempSync(join(tmpdir(), 'astryx-web-check-'));
const angle = flag('--gpu') ? (process.platform === 'win32' ? ['--use-angle=d3d11'] : []) : ['--use-angle=swiftshader', '--enable-unsafe-swiftshader'];
const chrome = spawn(findChrome(), ['--headless=new', '--remote-debugging-port=0', '--user-data-dir=' + profile,
  '--no-first-run', '--no-default-browser-check', '--window-size=1000,700', '--force-renderer-accessibility',
  '--enable-unsafe-webgpu', '--disable-background-timer-throttling', '--disable-renderer-backgrounding',
  '--disable-backgrounding-occluded-windows', ...angle, 'about:blank'], { stdio: 'ignore' });

class Cdp {
  constructor(ws) {
    this.ws = ws; this.id = 0; this.pending = new Map(); this.listeners = [];
    ws.addEventListener('message', (event) => {
      const msg = JSON.parse(typeof event.data === 'string' ? event.data : Buffer.from(event.data).toString());
      if (msg.id && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        msg.error ? reject(new Error(msg.error.message)) : resolve(msg.result);
      } else if (msg.method) for (const l of this.listeners) l(msg);
    });
  }
  send(method, params = {}) {
    const id = ++this.id;
    this.ws.send(JSON.stringify({ id, method, params }));
    return new Promise((resolve, reject) => this.pending.set(id, { resolve, reject }));
  }
}

let failures = 0;
const results = [];
async function check(name, body) {
  try {
    await body();
    results.push('ok   ' + name);
    console.log('ok   ' + name);
  } catch (error) {
    failures++;
    results.push('FAIL ' + name + ': ' + error.message);
    console.log('FAIL ' + name + '\n     ' + String(error.message).split('\n').join('\n     '));
  }
}

try {
  const port = await (async () => {
    const file = join(profile, 'DevToolsActivePort');
    for (let i = 0; i < 300; i++) {
      if (chrome.exitCode !== null) throw new Error('Chrome exited with ' + chrome.exitCode);
      if (existsSync(file)) { const [p] = readFileSync(file, 'utf8').split('\n'); if (p) return Number(p); }
      await sleep(100);
    }
    throw new Error('Chrome did not open its DevTools port');
  })();
  const target = await (await fetch('http://127.0.0.1:' + port + '/json/new?' + encodeURIComponent('about:blank'), { method: 'PUT' })).json();
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => { ws.addEventListener('open', resolve, { once: true }); ws.addEventListener('error', reject, { once: true }); });
  const cdp = new Cdp(ws);
  const problems = [];
  cdp.listeners.push((msg) => {
    if (msg.method === 'Runtime.exceptionThrown') problems.push(msg.params.exceptionDetails.exception?.description ?? msg.params.exceptionDetails.text);
    if (msg.method === 'Runtime.consoleAPICalled') {
      const text = msg.params.args.map((a) => a.value ?? a.description ?? '').join(' ');
      if (verbose) console.log('  console.' + msg.params.type + ': ' + text);
      if (text.includes('panicked at')) problems.push(text);
    }
  });
  await cdp.send('Runtime.enable');
  await cdp.send('Page.enable');
  await cdp.send('DOM.enable');
  await cdp.send('Accessibility.enable');
  await cdp.send('Emulation.setFocusEmulationEnabled', { enabled: true });
  const loaded = new Promise((r) => cdp.listeners.push((m) => { if (m.method === 'Page.loadEventFired') r(); }));
  await cdp.send('Page.navigate', { url });
  await Promise.race([loaded, sleep(30000)]);

  const evaluate = async (expression) => {
    const result = await cdp.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description ?? result.exceptionDetails.text);
    return result.result.value;
  };
  const state = async () => JSON.parse((await evaluate('window.page && window.page.state ? window.page.state() : ""')) || '{}');
  const waitFor = async (what, test, timeout = 5000) => {
    const end = Date.now() + timeout;
    let last;
    while (Date.now() < end) {
      try { last = await test(); if (last) return last; } catch (error) { last = error.message; }
      await sleep(50);
    }
    throw new Error('timed out waiting for ' + what + (last !== undefined ? ' (last: ' + JSON.stringify(last) + ')' : ''));
  };
  const axTree = async () => (await cdp.send('Accessibility.getFullAXTree')).nodes;
  const prop = (node, name) => node.properties?.find((p) => p.name === name)?.value;
  const axFind = (nodes, role, name) => nodes.find((n) => !n.ignored && n.role?.value === role && n.name?.value === name);
  // The DOM id of an AX node's element.
  const domIdOf = async (node) => {
    if (!node?.backendDOMNodeId) return null;
    const { object } = await cdp.send('DOM.resolveNode', { backendNodeId: node.backendDOMNodeId });
    const { result } = await cdp.send('Runtime.callFunctionOn', { objectId: object.objectId, functionDeclaration: 'function () { return this.id; }', returnByValue: true });
    return result.value;
  };
  const rectOf = (selector) => evaluate('(() => { const e = document.querySelector(' + JSON.stringify(selector) + '); if (!e) return null; const r = e.getBoundingClientRect(); return [r.left, r.top, r.width, r.height].map(Math.round); })()');
  const mouse = async (x, y) => {
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', clickCount: 1 });
  };
  const key = async (key, code, keyCode, text) => {
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: keyCode, text });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: keyCode });
  };
  const mirrored = (role, name) => '#gpui-a11y [role="' + role + '"][aria-label="' + name + '"]';
  const activeId = () => evaluate('document.activeElement ? document.activeElement.id : null');

  await waitFor('the page', async () => (await state()).saves === 0);
  await waitFor('the mirrored tree', async () => axFind(await axTree(), 'button', 'Save'), 10000);

  // ---- R44 ---------------------------------------------------------------------------
  await check('R44 roles, names, descriptions and states reach Chrome\'s accessibility tree', async () => {
    const nodes = await axTree();
    const heading = axFind(nodes, 'heading', 'Sign in');
    assert.ok(heading, 'a heading named by its text');
    assert.equal(prop(heading, 'level')?.value, 1);
    assert.ok(axFind(nodes, 'button', 'Save'), 'the Save button');
    const checkbox = axFind(nodes, 'checkbox', 'Remember me');
    assert.ok(checkbox, 'the checkbox');
    assert.equal(prop(checkbox, 'checked')?.value, 'false');
    // Chrome exposes `required` only for the roles it reads aria-required on (not
    // checkboxes); the mirrored element carries it.
    assert.equal(await evaluate('document.querySelector(' + JSON.stringify(mirrored('checkbox', 'Remember me')) + ').getAttribute("aria-required")'), 'true');
    assert.equal(checkbox.description?.value, 'Keeps you signed in on this device');
    assert.equal(prop(checkbox, 'focusable')?.value, true);
    const disclosure = axFind(nodes, 'button', 'Details');
    assert.equal(prop(disclosure, 'expanded')?.value, false);
    const controls = prop(disclosure, 'controls');
    assert.ok(controls?.relatedNodes?.length === 1, 'aria-controls names one node');
    const region = nodes.find((n) => n.backendDOMNodeId === controls.relatedNodes[0].backendDOMNodeId);
    assert.equal(region?.role?.value, 'region');
    assert.equal(region?.name?.value, 'Details');
    const status = nodes.find((n) => !n.ignored && n.role?.value === 'status');
    assert.ok(status, 'the status');
    assert.equal(prop(status, 'live')?.value, 'polite');
    assert.equal(prop(status, 'atomic')?.value, true);
    assert.ok(nodes.some((n) => n.role?.value === 'StaticText' && n.name?.value === 'Saved 0 times'), 'its text');
  });

  await check('R44 mirrored elements sit where the canvas draws them', async () => {
    const canvas = await rectOf('canvas');
    const at = async (selector) => {
      const rect = await rectOf(selector);
      assert.ok(rect, selector);
      return [rect[0] - canvas[0], rect[1] - canvas[1], rect[2], rect[3]];
    };
    assert.deepEqual(await at(mirrored('button', 'Save')), [40, 60, 120, 32]);
    assert.deepEqual(await at(mirrored('checkbox', 'Remember me')), [180, 60, 160, 32]);
    assert.deepEqual(await at(mirrored('status', 'x').replace('[aria-label="x"]', '')), [40, 110, 300, 24]);
    // Nothing of the mirror is painted or hit: the canvas takes the pointer.
    const hit = await evaluate('document.elementFromPoint(' + (canvas[0] + 100) + ', ' + (canvas[1] + 76) + ').tagName');
    assert.equal(hit, 'CANVAS');
  });

  await check('R44 a screen reader\'s click reaches GPUI, and a live region updates', async () => {
    await evaluate('document.querySelector(' + JSON.stringify(mirrored('button', 'Save')) + ').click()');
    await waitFor('the click', async () => (await state()).saves === 1);
    await waitFor('the status text', async () => (await axTree()).some((n) => n.role?.value === 'StaticText' && n.name?.value === 'Saved 1 times'));
    await evaluate('document.querySelector(' + JSON.stringify(mirrored('checkbox', 'Remember me')) + ').click()');
    await waitFor('the checkbox', async () => prop(axFind(await axTree(), 'checkbox', 'Remember me'), 'checked')?.value === 'true');
    await evaluate('document.querySelector(' + JSON.stringify(mirrored('button', 'Details')) + ').click()');
    await waitFor('the disclosure', async () => prop(axFind(await axTree(), 'button', 'Details'), 'expanded')?.value === true);
    assert.ok((await axTree()).some((n) => n.name?.value === 'More about signing in'), 'the details show');
  });

  await check('R44 each update writes only what changed', async () => {
    await evaluate('(() => { window.mutations = []; window.observer = new MutationObserver((records) => window.mutations.push(...records.map((r) => r.type + ":" + (r.target.id || r.target.parentElement?.id || r.target.nodeName) + (r.attributeName ? ":" + r.attributeName : "")))); window.observer.observe(document.getElementById("gpui-a11y"), { attributes: true, childList: true, characterData: true, subtree: true }); })()');
    const saves = (await state()).saves;
    await evaluate('document.querySelector(' + JSON.stringify(mirrored('button', 'Save')) + ').click()');
    await waitFor('the click', async () => (await state()).saves === saves + 1);
    await sleep(500);
    const mutations = await evaluate('(() => { window.observer.disconnect(); return window.mutations; })()');
    const statusId = await evaluate('document.querySelector("#gpui-a11y [role=status]").id');
    assert.ok(mutations.length > 0 && mutations.length <= 4, 'a few writes: ' + JSON.stringify(mutations));
    assert.ok(mutations.some((m) => m.startsWith('characterData:') || m.includes(statusId)), 'the status text: ' + JSON.stringify(mutations));
  });

  await check('R44 focus goes both ways, and keys reach GPUI from a mirrored element', async () => {
    // A screen reader's focus on an element focuses GPUI's.
    await evaluate('document.querySelector(' + JSON.stringify(mirrored('checkbox', 'Remember me')) + ').focus()');
    await waitFor('GPUI focus on the checkbox', async () => (await state()).focused === 'remember');
    // A press on the canvas focuses GPUI's Save button; the browser's focus follows.
    const canvas = await rectOf('canvas');
    await mouse(canvas[0] + 100, canvas[1] + 76);
    await waitFor('GPUI focus on Save', async () => (await state()).focused === 'save');
    const saveId = await evaluate('document.querySelector(' + JSON.stringify(mirrored('button', 'Save')) + ').id');
    await waitFor('the browser focus on the mirrored Save', async () => (await activeId()) === saveId);
    const focused = (await axTree()).find((n) => prop(n, 'focused')?.value === true && n.role?.value !== 'RootWebArea');
    assert.equal(focused?.name?.value, 'Save', 'Chrome reports the mirrored Save focused');
    await key('x', 'KeyX', 88, 'x');
    await waitFor('the key in GPUI', async () => (await state()).lastKey === 'x');
  });

  await check('R44 a text field\'s focus is the IME textarea, described as the field, with its active descendant', async () => {
    await evaluate('document.querySelector(' + JSON.stringify(mirrored('combobox', 'Search')) + ').focus()');
    await waitFor('GPUI focus on the search field', async () => (await state()).focused === 'search');
    const field = await waitFor('the described textarea', async () => {
      const f = await evaluate('(() => { const e = document.activeElement; return e && e.tagName === "TEXTAREA" ? { label: e.getAttribute("aria-label"), role: e.getAttribute("role"), expanded: e.getAttribute("aria-expanded"), controls: e.getAttribute("aria-controls"), active: e.getAttribute("aria-activedescendant") } : null; })()');
      return f && f.active ? f : null;
    });
    assert.equal(field.label, 'Search');
    assert.equal(field.role, 'combobox');
    assert.equal(field.expanded, 'true');
    const active = await evaluate('(() => { const e = document.getElementById(' + JSON.stringify(field.active) + '); return e && [e.getAttribute("role"), e.getAttribute("aria-label"), e.getAttribute("aria-selected")]; })()');
    assert.deepEqual(active, ['option', 'Apple', 'true']);
    assert.equal(await evaluate('document.getElementById(' + JSON.stringify(field.controls) + ').getAttribute("aria-label")'), 'Fruits');
    const canvas = await rectOf('canvas');
    const r = await rectOf('textarea');
    assert.deepEqual([r[0] - canvas[0], r[1] - canvas[1], r[2], r[3]], [520, 200, 200, 32], 'over the field');
    const focused = (await axTree()).find((n) => prop(n, 'focused')?.value === true && n.role?.value !== 'RootWebArea');
    assert.equal(focused?.role?.value, 'combobox');
    assert.equal(focused?.name?.value, 'Search');
    const descendant = prop(focused, 'activedescendant');
    assert.ok(descendant?.relatedNodes?.length === 1, 'Chrome reads its active descendant');
    // Focus elsewhere: the textarea is nothing in particular again.
    await mouse(canvas[0] + 100, canvas[1] + 76);
    await waitFor('GPUI focus on Save', async () => (await state()).focused === 'save');
    await waitFor('the textarea undescribed', async () => (await evaluate('document.querySelector("textarea").getAttribute("aria-label")')) === null);
    const back = await evaluate('(() => { const s = document.querySelector("textarea").style; return [s.left, s.top, s.width, s.height]; })()');
    assert.deepEqual(back, ['0px', '0px', '1px', '1px'], 'back in its corner');
  });

  // ---- R45 ---------------------------------------------------------------------------
  const email = 'form[data-gpui-form="sign-in"] input[autocomplete="username"]';
  const password = 'form[data-gpui-form="sign-in"] input[autocomplete="current-password"]';
  await check('R45 credential fields are real inputs in a form, over the GPUI fields', async () => {
    const inputs = await evaluate('[...document.querySelectorAll("form[data-gpui-form] input")].map((i) => [i.form.dataset.gpuiForm, i.type, i.autocomplete, i.name, i.value])');
    assert.deepEqual(inputs, [
      ['sign-in', 'email', 'username', 'username', 'alice@example.com'],
      ['sign-in', 'password', 'current-password', 'current-password', ''],
    ]);
    const canvas = await rectOf('canvas');
    const rel = async (s) => { const r = await rectOf(s); return [r[0] - canvas[0], r[1] - canvas[1], r[2], r[3]]; };
    // The fields' text areas: inside their 1px borders.
    assert.deepEqual(await rel(email), [41, 201, 238, 30]);
    assert.deepEqual(await rel(password), [41, 245, 238, 30]);
    // Named by the fields' accessibility nodes, in the tree once (the input stands in).
    const nodes = await axTree();
    const named = nodes.filter((n) => !n.ignored && n.name?.value === 'Password');
    assert.equal(named.length, 1, 'one Password: ' + JSON.stringify(named.map((n) => n.role?.value)));
    assert.equal(await domIdOf(named[0]), await evaluate('document.querySelector(' + JSON.stringify(password) + ').id'));
    assert.equal(prop(named[0], 'required')?.value, true, 'its node\'s states go to the input');
    // The input shows nothing of its own: the canvas under it paints the field.
    const color = await evaluate('getComputedStyle(document.querySelector(' + JSON.stringify(password) + ')).webkitTextFillColor');
    assert.equal(color, 'rgba(0, 0, 0, 0)');
  });

  await check('R45 a click and typing in the input reach the GPUI field', async () => {
    const r = await rectOf(password);
    await mouse(r[0] + 20, r[1] + 16);
    await waitFor('GPUI focus on the password', async () => (await state()).focused === 'password');
    assert.equal(await activeId(), await evaluate('document.querySelector(' + JSON.stringify(password) + ').id'));
    await cdp.send('Input.insertText', { text: 'hunter2' });
    await waitFor('the typed password in GPUI', async () => (await state()).password === 'hunter2');
    await key('!', 'Digit1', 49, '!');
    await waitFor('a typed key in GPUI', async () => (await state()).password === 'hunter2!');
  });

  await check('R45 autofill reaches GPUI, and GPUI\'s focus moves the browser\'s', async () => {
    await evaluate('(() => { const i = document.querySelector(' + JSON.stringify(email) + '); i.value = "bob@example.com"; i.dispatchEvent(new Event("input", { bubbles: true })); })()');
    await waitFor('the filled email in GPUI', async () => (await state()).email === 'bob@example.com');
    // GPUI focuses the email field (a screen reader's focus on its node does): the input
    // takes the browser's focus.
    await evaluate('document.querySelector(' + JSON.stringify(email) + ').focus()');
    await waitFor('GPUI focus on the email', async () => (await state()).focused === 'email');
    const canvas = await rectOf('canvas');
    await mouse(canvas[0] + 100, canvas[1] + 76);
    await waitFor('GPUI focus on Save', async () => (await state()).focused === 'save');
    const saveId = await evaluate('document.querySelector(' + JSON.stringify(mirrored('button', 'Save')) + ').id');
    await waitFor('the browser focus off the input', async () => (await activeId()) === saveId);
  });

  await check('R45 the form leaves the page with its fields, and comes back', async () => {
    await evaluate('document.querySelector(' + JSON.stringify(mirrored('button', 'Toggle form')) + ').click()');
    await waitFor('the form gone', async () => (await evaluate('document.querySelectorAll("form[data-gpui-form]").length')) === 0);
    await evaluate('document.querySelector(' + JSON.stringify(mirrored('button', 'Toggle form')) + ').click()');
    await waitFor('the form back', async () => (await evaluate('document.querySelectorAll("form[data-gpui-form] input").length')) === 2);
  });

  // ---- R46 ---------------------------------------------------------------------------
  const host = '[data-gpui-host="picker"]';
  const clickButton = (name) => evaluate('document.querySelector(' + JSON.stringify(mirrored('button', name)) + ').click()');
  await check('R46 a DOM element shows at its GPUI element\'s bounds', async () => {
    assert.equal(await evaluate('document.querySelector(' + JSON.stringify(host + ' #picker-input') + ')?.type'), 'color');
    const canvas = await rectOf('canvas');
    const r = await rectOf(host);
    assert.deepEqual([r[0] - canvas[0], r[1] - canvas[1], r[2], r[3]], [50, 340, 160, 40]);
    assert.equal(await evaluate('getComputedStyle(document.querySelector(' + JSON.stringify(host) + ')).visibility'), 'visible');
    assert.equal(await evaluate('document.elementFromPoint(' + (canvas[0] + 100) + ', ' + (canvas[1] + 360) + ').id'), 'picker-input');
    // In the accessibility tree under its GPUI element's node.
    const { result } = await cdp.send('Runtime.evaluate', { expression: 'document.getElementById("picker-input")' });
    const { nodes } = await cdp.send('Accessibility.getAXNodeAndAncestors', { objectId: result.objectId });
    const ids = await Promise.all(nodes.map(domIdOf));
    assert.ok(ids.some((id) => id && id.startsWith('gpui-a11y-')), 'an ancestor is a mirrored node: ' + JSON.stringify(ids));
  });

  await check('R46 it scrolls and is clipped with its scroller', async () => {
    const canvas = await rectOf('canvas');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: canvas[0] + 300, y: canvas[1] + 400, deltaX: 0, deltaY: 60 });
    await waitFor('the scroll', async () => (await state()).scrollY > 0);
    const scrollY = (await state()).scrollY;
    await waitFor('the host moved', async () => { const r = await rectOf(host); return r[1] - canvas[1] === Math.round(340 - scrollY); });
    const clip = await evaluate('getComputedStyle(document.querySelector(' + JSON.stringify(host) + ')).clipPath');
    if (340 - scrollY < 300) assert.match(clip, /path/, 'clipped by the scroller');
    // The wheel over the host scrolls what is under it.
    const r = await rectOf(host);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: r[0] + 80, y: r[1] + r[3] - 5, deltaX: 0, deltaY: -60 });
    await waitFor('the scroll back', async () => (await state()).scrollY === 0);
    await waitFor('the host back', async () => { const r = await rectOf(host); return r[1] - canvas[1] === 340; });
  });

  await check('R46 what GPUI paints over it cuts it away', async () => {
    await clickButton('Toggle cover');
    await waitFor('the cover', async () => (await state()).cover);
    const canvas = await rectOf('canvas');
    await waitFor('the clip', async () => /path/.test(await evaluate('getComputedStyle(document.querySelector(' + JSON.stringify(host) + ')).clipPath')));
    // Under the red box the canvas is hit; beside it, the picker.
    assert.equal(await evaluate('document.elementFromPoint(' + (canvas[0] + 180) + ', ' + (canvas[1] + 360) + ').tagName'), 'CANVAS');
    assert.equal(await evaluate('document.elementFromPoint(' + (canvas[0] + 80) + ', ' + (canvas[1] + 360) + ').id'), 'picker-input');
    await clickButton('Toggle cover');
    await waitFor('no clip', async () => (await evaluate('getComputedStyle(document.querySelector(' + JSON.stringify(host) + ')).clipPath')) === 'none');
  });

  await check('R46 its focus goes both ways, and it hides with its element', async () => {
    await evaluate('document.getElementById("picker-input").focus()');
    await waitFor('GPUI focus on the host', async () => (await state()).focused === 'host');
    const canvas = await rectOf('canvas');
    await mouse(canvas[0] + 100, canvas[1] + 76);
    await waitFor('GPUI focus on Save', async () => (await state()).focused === 'save');
    await waitFor('the browser focus out of the host', async () => (await activeId()) !== 'picker-input');
    await clickButton('Toggle picker');
    await waitFor('hidden', async () => (await evaluate('getComputedStyle(document.querySelector(' + JSON.stringify(host) + ')).visibility')) === 'hidden');
    assert.equal(await evaluate('document.getElementById("picker-input").isConnected'), true, 'kept in the page');
    await clickButton('Toggle picker');
    await waitFor('shown', async () => (await evaluate('getComputedStyle(document.querySelector(' + JSON.stringify(host) + ')).visibility')) === 'visible');
  });

  await check('no exceptions or panics', async () => {
    assert.deepEqual(problems, []);
  });
} finally {
  chrome.kill();
  server.close();
  await sleep(300);
  if (!flag('--keep')) { try { rmSync(profile, { recursive: true, force: true }); } catch {} }
}
console.log(failures ? failures + ' of ' + results.length + ' checks failed' : 'all ' + results.length + ' checks passed');
process.exit(failures ? 1 : 0);
