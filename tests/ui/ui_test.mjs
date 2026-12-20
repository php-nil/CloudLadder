// Minimal CDP driver to smoke-test the Web UI (no npm deps; uses Node 22 global WebSocket).
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { CHROME, TMP } from './env.mjs';

const PORT = 9333;
const BASE = process.env.BASE_URL || 'http://127.0.0.1:5055';
const OUT = process.argv[2] || path.join(TMP, 'shots');
fs.mkdirSync(OUT, { recursive: true });
const profile = path.join(OUT, '..', 'chrome-profile');

const chrome = spawn(CHROME, [
  `--remote-debugging-port=${PORT}`,
  `--user-data-dir=${profile}`,
  '--headless=new', '--no-sandbox', '--disable-gpu', '--no-first-run',
  '--window-size=1440,960', 'about:blank',
], { stdio: 'ignore' });

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function getPageWs() {
  for (let i = 0; i < 50; i++) {
    try {
      const list = await (await fetch(`http://127.0.0.1:${PORT}/json/list`)).json();
      const page = list.find((p) => p.type === 'page');
      if (page) return page.webSocketDebuggerUrl;
    } catch {}
    await sleep(200);
  }
  throw new Error('chrome not ready');
}

let id = 0;
const pending = new Map();
const events = [];
let ws;

function send(method, params = {}) {
  const mid = ++id;
  ws.send(JSON.stringify({ id: mid, method, params }));
  return new Promise((res, rej) => pending.set(mid, { res, rej }));
}

async function evaluate(expr) {
  const r = await send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true });
  if (r.exceptionDetails) throw new Error('eval error: ' + JSON.stringify(r.exceptionDetails.exception?.description || r.exceptionDetails.text));
  return r.result?.value;
}

async function shot(name) {
  const r = await send('Page.captureScreenshot', { format: 'png' });
  fs.writeFileSync(path.join(OUT, name + '.png'), Buffer.from(r.data, 'base64'));
}

async function main() {
  ws = new WebSocket(await getPageWs());
  await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej; });
  ws.onmessage = (ev) => {
    const msg = JSON.parse(ev.data);
    if (msg.id && pending.has(msg.id)) {
      const p = pending.get(msg.id);
      pending.delete(msg.id);
      msg.error ? p.rej(new Error(JSON.stringify(msg.error))) : p.res(msg.result);
    } else if (msg.method === 'Runtime.exceptionThrown') {
      const d = msg.params.exceptionDetails;
      events.push('EXCEPTION: ' + (d.exception?.description || d.text));
    } else if (msg.method === 'Runtime.consoleAPICalled') {
      const t = msg.params.type;
      if (t === 'error' || t === 'warning') {
        events.push(`CONSOLE.${t}: ` + msg.params.args.map((a) => a.value ?? a.description ?? '').join(' '));
      }
    } else if (msg.method === 'Log.entryAdded') {
      const e = msg.params.entry;
      if (e.level === 'error') events.push(`LOG: ${e.text} ${e.url || ''}`);
    }
  };
  await send('Runtime.enable');
  await send('Page.enable');
  await send('Log.enable');
  await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 960, deviceScaleFactor: 1, mobile: false });

  async function goto(url, wait = 1500) {
    await send('Page.navigate', { url });
    await sleep(wait);
  }
  async function flush(tag) {
    const errs = events.splice(0);
    console.log(`\n--- ${tag} events (${errs.length}) ---`);
    for (const e of errs) console.log(e);
  }

  // 1. login page
  await goto(BASE + '/');
  await shot('01-login');
  console.log('login url:', await evaluate('location.href'));
  console.log('login body text:', (await evaluate('document.body.innerText')).slice(0, 400));
  console.log('inputs:', await evaluate(`JSON.stringify([...document.querySelectorAll('input,button,select,textarea')].map(e=>({tag:e.tagName,type:e.type,name:e.name,text:(e.innerText||e.placeholder||'').trim().slice(0,20)})))`));
  await flush('login page');

  // 2. fill form and submit（轮询等待登录输入框出现，首次渲染可能慢于固定等待）
  const fillLogin = `(() => {
    const setv = (el, v) => { const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; const setter = Object.getOwnPropertyDescriptor(proto, 'value').set; setter.call(el, v); el.dispatchEvent(new Event('input', { bubbles: true })); el.dispatchEvent(new Event('change', { bubbles: true })); el.dispatchEvent(new Event('blur', { bubbles: true })); };
    const inputs = [...document.querySelectorAll('input')];
    const u = inputs.find(i => i.type === 'text' || i.type === 'email' || i.name === 'username') || inputs[0];
    const p = inputs.find(i => i.type === 'password') || inputs[1];
    if (!u || !p) return '';
    setv(u, 'admin'); setv(p, 'admin123');
    const btn = [...document.querySelectorAll('button')].find(b => b.innerText.includes('登录'));
    if (!btn) return '';
    btn.click(); return 'clicked ' + (u.name||'') + '/' + (p.name||'');
  })()`;
  let fillResult = '';
  for (let i = 0; i < 50 && !fillResult; i++) {
    fillResult = await evaluate(fillLogin).catch(() => '');
    if (!fillResult) await sleep(300);
  }
  console.log('fill+submit:', fillResult);
  await sleep(2500);
  console.log('after login url:', await evaluate('location.href'));
  await shot('02-after-login');
  console.log('body:', (await evaluate('document.body.innerText')).slice(0, 600));
  await flush('after login');

  // 3. pages
  for (const [hash, name] of [['#/', '03-files'], ['#/roles', '03b-roles'], ['#/users', '04-users'], ['#/logs', '05-logs'], ['#/overview', '06-overview']]) {
    await goto(BASE + '/.cld/web/' + hash, 2000);
    console.log(`\n===== ${hash} url=`, await evaluate('location.href'));
    console.log((await evaluate('document.body.innerText')).slice(0, 700));
    await shot(name);
    await flush(hash);
  }

  // 4. interactions on files page: open new-folder dialog, create folder, enter folder, back
  await goto(BASE + '/.cld/web/#/', 2000);
  const clickBtn = async (text) => evaluate(`(() => { const b = [...document.querySelectorAll('button')].find(b => b.innerText.trim().includes(${JSON.stringify(text)})); if (!b) return 'missing:${text}'; b.click(); return 'clicked:${text}'; })()`);
  console.log('\nclick 新建文件夹:', await clickBtn('新建文件夹'));
  await shot('07-dialog-mkdir');
  console.log('dialog text:', (await evaluate('document.body.innerText')).slice(-400));
  const fillMkdir = `(() => {
    const setv = (el, v) => { const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; const setter = Object.getOwnPropertyDescriptor(proto, 'value').set; setter.call(el, v); el.dispatchEvent(new Event('input', { bubbles: true })); el.dispatchEvent(new Event('change', { bubbles: true })); };
    const dlg = document.querySelector('[role=dialog], .bud-dialog, dialog') || document.body;
    const inputs = [...dlg.querySelectorAll('input')].filter(i => i.offsetParent !== null);
    if (!inputs[0]) return '';
    setv(inputs[0], 'uitest');
    return 'filled';
  })()`;
  let mkdirFilled = '';
  for (let i = 0; i < 50 && !mkdirFilled; i++) {
    mkdirFilled = await evaluate(fillMkdir).catch(() => '');
    if (!mkdirFilled) await sleep(300);
  }
  console.log('fill mkdir:', mkdirFilled);
  console.log('click 创建/确定:', await clickBtn('创建'), await clickBtn('确定'), await clickBtn('保存'));
  await sleep(1500);
  await shot('08-after-mkdir');
  console.log('body after mkdir:', (await evaluate('document.body.innerText')).slice(0, 500));
  await flush('interaction');

  // 5. click folder name link/button
  console.log('\nopen folder:', await evaluate(`(() => { const el = [...document.querySelectorAll('button,a')].find(b => b.innerText.trim() === 'uitest' || b.innerText.includes('uitest')); if(!el) return 'not found'; el.click(); return el.tagName; })()`));
  await sleep(1500);
  console.log('url:', await evaluate('location.href'));
  console.log('body:', (await evaluate('document.body.innerText')).slice(0, 300));
  await shot('09-in-folder');
  await flush('folder');

  ws.close();
  chrome.kill();
}
main().catch((e) => { console.error('FAILED', e); try { chrome.kill(); } catch {} process.exit(1); });
