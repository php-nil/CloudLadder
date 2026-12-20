import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { CHROME, TMP } from './env.mjs';
const PORT = 9336; const BASE = 'http://127.0.0.1:8678';
const OUT = path.join(TMP, 'shots');
fs.mkdirSync(OUT, { recursive: true });
const PROFILE = path.join(TMP, 'chrome-profile4');
const chrome = spawn(CHROME, [`--remote-debugging-port=${PORT}`, `--user-data-dir=${PROFILE}`, '--headless=new', '--no-sandbox', '--disable-gpu', '--window-size=1440,960', 'about:blank'], { stdio: 'ignore' });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let id = 0; const pending = new Map(); const events = []; let ws;
function send(m, p = {}) { const i = ++id; ws.send(JSON.stringify({ id: i, method: m, params: p })); return new Promise((res, rej) => pending.set(i, { res, rej })); }
async function ev(e) { const r = await send('Runtime.evaluate', { expression: e, awaitPromise: true, returnByValue: true }); if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text); return r.result?.value; }
async function main() {
  let page;
  for (let i = 0; i < 50; i++) { try { page = (await (await fetch(`http://127.0.0.1:${PORT}/json/list`)).json()).find((p) => p.type === 'page'); if (page) break; } catch {} await sleep(200); }
  ws = new WebSocket(page.webSocketDebuggerUrl); await new Promise((r) => (ws.onopen = r));
  ws.onmessage = (e) => { const m = JSON.parse(e.data); if (m.id && pending.has(m.id)) { const p = pending.get(m.id); pending.delete(m.id); m.error ? p.rej(new Error(JSON.stringify(m.error))) : p.res(m.result); } else if (m.method === 'Runtime.exceptionThrown') events.push('EXCEPTION ' + (m.params.exceptionDetails.exception?.description || m.params.exceptionDetails.text)); };
  await send('Runtime.enable'); await send('Page.enable');
  await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 960, deviceScaleFactor: 1, mobile: false });
  await send('Page.navigate', { url: BASE + '/' });
  await sleep(3500);
  const url = await ev('location.href');
  const body = await ev('document.body.innerText');
  console.log('url:', url);
  console.log('body:', body.slice(0, 500).replace(/\n+/g, ' | '));
  const ok = (url.endsWith('/') || url.includes('/.cld/web/')) && body.includes('角色与权限') && body.includes('用户管理') && body.includes('操作日志') && !body.includes('登录后在线管理文件');
  console.log(ok ? 'PASS auto-login web UI via local proxy' : 'FAIL auto-login');
  console.log('events:', events.length ? events.join('\n') : '(none)');
  fs.writeFileSync(path.join(OUT, 'client-home.png'), Buffer.from((await send('Page.captureScreenshot', { format: 'png' })).data, 'base64'));
  ws.close(); chrome.kill();
  process.exit(ok ? 0 : 1);
}
main().catch((e) => { console.error(e); try { chrome.kill(); } catch {} process.exit(1); });
