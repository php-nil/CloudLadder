import { spawn } from 'node:child_process';
import fs from 'node:fs';
const CHROME = process.env.CHROME_BIN || 'C:/Users/note3510/AppData/Local/ms-playwright/chromium-1248/chrome-win64/chrome.exe';
const PORT = 9335; const BASE = process.env.BASE_URL || 'http://127.0.0.1:5055';
const chrome = spawn(CHROME, [`--remote-debugging-port=${PORT}`, '--user-data-dir=tmpshare/chrome-profile3', '--headless=new', '--no-sandbox', '--disable-gpu', '--window-size=1440,960', 'about:blank'], { stdio: 'ignore' });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let id = 0; const pending = new Map(); let ws;
function send(m, p = {}) { const i = ++id; ws.send(JSON.stringify({ id: i, method: m, params: p })); return new Promise((res, rej) => pending.set(i, { res, rej })); }
async function ev(e) { const r = await send('Runtime.evaluate', { expression: e, awaitPromise: true, returnByValue: true }); if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text); return r.result?.value; }
async function main() {
  let page;
  for (let i = 0; i < 50; i++) { try { page = (await (await fetch(`http://127.0.0.1:${PORT}/json/list`)).json()).find((p) => p.type === 'page'); if (page) break; } catch {} await sleep(200); }
  ws = new WebSocket(page.webSocketDebuggerUrl); await new Promise((r) => (ws.onopen = r));
  ws.onmessage = (e) => { const m = JSON.parse(e.data); if (m.id && pending.has(m.id)) { const p = pending.get(m.id); pending.delete(m.id); m.error ? p.rej(new Error(JSON.stringify(m.error))) : p.res(m.result); } };
  await send('Runtime.enable'); await send('Page.enable'); await send('DOM.enable');
  await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 960, deviceScaleFactor: 1, mobile: false });
  await send('Page.navigate', { url: BASE + '/' }); await sleep(1500);
  const SETVAL = `(el, v) => { const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, v); el.dispatchEvent(new Event('input', { bubbles: true })); el.dispatchEvent(new Event('change', { bubbles: true })); }`;
  await ev(`(() => { const setv=${SETVAL}; const ins=[...document.querySelectorAll('input')]; setv(ins.find(i=>i.type==='text'),'admin'); setv(ins.find(i=>i.type==='password'),'admin123'); [...document.querySelectorAll('button')].find(b=>b.innerText.includes('登录')).click(); })()`);
  await sleep(2200);
  await send('Page.navigate', { url: BASE + '/__web__/#/users' }); await sleep(1800);
  const dump = () => ev(`JSON.stringify([...document.querySelectorAll('.v-overlay--active')].map(o=>({cls:o.className.slice(0,80), txt:o.innerText.slice(0,80), inputs:[...o.querySelectorAll('input,textarea')].filter(i=>i.offsetParent!==null).map(i=>i.value)})))`);
  console.log('initial active:', await dump());
  // open create dialog
  await ev(`[...document.querySelectorAll('button')].find(b=>b.innerText.trim()==='新建用户').click()`);
  await sleep(1200);
  console.log('create dialog active:', await dump());
  await ev(`(() => { const setv=${SETVAL}; const dlg=document.querySelector('.bud-layer-shell.v-overlay--active') || document.querySelector('.v-overlay--active'); const ins=[...dlg.querySelectorAll('input')].filter(i=>i.offsetParent!==null); setv(ins.find(i=>i.type==='text'),'carl'); setv(ins.find(i=>i.type==='password'),'carl123'); setv(dlg.querySelector('textarea'),'/docs:ro'); [...document.querySelectorAll('.v-overlay--active button')].find(b=>b.innerText.trim()==='创建').click(); })()`);
  await sleep(1500);
  console.log('after create active:', await dump());
  console.log('body has carl:', (await ev('document.body.innerText')).includes('carl'));
  // click 编辑 on bob row
  console.log('click edit:', await ev(`(() => { const rows=[...document.querySelectorAll('tr')].filter(r=>r.innerText.includes('bob')); if(!rows.length) return 'no row'; const b=[...rows[0].querySelectorAll('button,a')].find(e=>e.innerText.trim()==='编辑'); if(!b) return 'no btn'; b.click(); return 'ok'; })()`));
  await sleep(1200);
  console.log('after edit active:', await dump());
  console.log('overlays:', await ev(`JSON.stringify([...document.querySelectorAll('.v-overlay')].map(o=>({cls:o.className, active:o.classList.contains('v-overlay--active'), disp:getComputedStyle(o).display, text:o.innerText.slice(0,60), inputs:[...o.querySelectorAll('input,textarea')].map(i=>({v:i.value, type:i.type, nm:i.name, ph:i.placeholder, vis:i.offsetParent!==null, disp:getComputedStyle(i).display}))})))`));
  fs.writeFileSync('../../tmpshare/probe.png', Buffer.from((await send('Page.captureScreenshot', { format: 'png' })).data, 'base64'));
  ws.close(); chrome.kill();
}
main().catch((e) => { console.error(e); try { chrome.kill(); } catch {} });
