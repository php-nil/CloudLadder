// Web UI interaction flows test (create user, upload, rename, delete, non-admin view)
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { CHROME, TMP } from './env.mjs';

const PORT = 9334;
const BASE = process.env.BASE_URL || 'http://127.0.0.1:5055';
const OUT = path.join(TMP, 'shots');
const profile = path.join(TMP, 'chrome-profile2');
const UPLOAD_SRC = path.join(TMP, 'upload_src.txt');
fs.mkdirSync(OUT, { recursive: true });
if (!fs.existsSync(UPLOAD_SRC)) fs.writeFileSync(UPLOAD_SRC, 'upload smoke\n');

const chrome = spawn(CHROME, [
  `--remote-debugging-port=${PORT}`, `--user-data-dir=${profile}`,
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

let id = 0; const pending = new Map(); const events = [];
let ws; let failures = 0;
function send(method, params = {}) {
  const mid = ++id; ws.send(JSON.stringify({ id: mid, method, params }));
  return new Promise((res, rej) => pending.set(mid, { res, rej }));
}
async function ev(expr) {
  const r = await send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true });
  if (r.exceptionDetails) throw new Error('eval: ' + (r.exceptionDetails.exception?.description || r.exceptionDetails.text));
  return r.result?.value;
}
async function shot(name) {
  const r = await send('Page.captureScreenshot', { format: 'png' });
  fs.writeFileSync(path.join(OUT, name + '.png'), Buffer.from(r.data, 'base64'));
}
function check(name, cond, extra = '') {
  console.log(`${cond ? 'PASS' : 'FAIL'} ${name}${extra ? ' :: ' + extra : ''}`);
  if (!cond) failures++;
}
async function flush(tag) {
  const errs = events.splice(0).filter((e) => !e.includes('favicon.ico') && !(e.includes('/.cld/api/me') && e.includes('401')));
  if (errs.length) console.log(`[${tag}] events:\n  ` + errs.join('\n  '));
  return errs;
}
const SETVAL = `(el, v) => { const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, v); el.dispatchEvent(new Event('input', { bubbles: true })); el.dispatchEvent(new Event('change', { bubbles: true })); }`;
// bob 用户名带随机后缀：脚本可对同一服务端重复执行（重复创建会 400）
const BOB_USER = 'bob' + String(Date.now()).slice(-6);

async function login(user, pass) {
  await send('Page.navigate', { url: BASE + '/' });
  // 轮询等待登录输入框出现（首次加载渲染可能明显慢于固定 sleep）
  const fill = `(() => {
    const setv = ${SETVAL};
    const inputs = [...document.querySelectorAll('input')];
    const u = inputs.find(i => i.type === 'text') || inputs[0];
    const p = inputs.find(i => i.type === 'password');
    if (!u || !p) return false;
    setv(u, ${JSON.stringify(user)});
    setv(p, ${JSON.stringify(pass)});
    [...document.querySelectorAll('button')].find(b => b.innerText.includes('登录')).click();
    return true;
  })()`;
  const ok = await withDialog(fill, 'login', 15000);
  if (!ok) throw new Error('登录输入框未出现');
  await sleep(2200);
}
async function go(hash) { await send('Page.navigate', { url: BASE + '/.cld/web/' + hash }); await sleep(1800); }
async function clickText(text, scope = 'document') {
  return ev(`(() => { const root = ${scope === 'overlay' ? "(document.querySelector('.bud-layer-shell.v-overlay--active') || [...document.querySelectorAll('.v-overlay--active')].pop() || document.body)" : 'document'}; const els = [...root.querySelectorAll('button, a')].filter(e => e.offsetParent !== null && e.innerText.trim() === ${JSON.stringify(text)}); if (!els.length) return 'missing:${text}'; els[els.length - 1].click(); return 'ok'; })()`);
}
// 轮询执行 fillBody 直到返回 true（对话框渲染在 CI 机器上可能明显慢于本地，固定 sleep 不可靠）。
async function withDialog(fillBody, tag = 'dialog', timeoutMs = 10000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const ok = await ev(fillBody).catch(() => false);
    if (ok === true) return true;
    await sleep(300);
  }
  console.log(`WARN ${tag}: 等待对话框输入超时`);
  return false;
}
// 活动弹层定位（不带 document.body 兜底，未打开时返回 null 便于轮询）
const ACTIVE_OVERLAY = `(document.querySelector('.bud-layer-shell.v-overlay--active') || [...document.querySelectorAll('.v-overlay--active')].pop() || null)`;
async function clickRowBtn(rowText, btnText) {
  return ev(`(() => { const rows = [...document.querySelectorAll('tr')].filter(r => r.offsetParent !== null && r.innerText.includes(${JSON.stringify(rowText)})); if (!rows.length) return 'no-row:${rowText}'; const b = [...rows[rows.length - 1].querySelectorAll('button,a')].find(e => e.innerText.trim() === ${JSON.stringify(btnText)}); if (!b) return 'no-btn:${btnText}'; b.click(); return 'ok'; })()`);
}
async function overlayText() { return ev(`(document.querySelector('.bud-layer-shell.v-overlay--active') || [...document.querySelectorAll('.v-overlay--active')].pop() || document.body).innerText`); }

async function main() {
  ws = new WebSocket(await getPageWs());
  await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej; });
  ws.onmessage = (e) => {
    const m = JSON.parse(e.data);
    if (m.id && pending.has(m.id)) { const p = pending.get(m.id); pending.delete(m.id); m.error ? p.rej(new Error(JSON.stringify(m.error))) : p.res(m.result); }
    else if (m.method === 'Runtime.exceptionThrown') events.push('EXCEPTION: ' + (m.params.exceptionDetails.exception?.description || m.params.exceptionDetails.text));
    else if (m.method === 'Runtime.consoleAPICalled' && ['error', 'warning'].includes(m.params.type)) events.push('CONSOLE: ' + m.params.args.map((a) => a.value ?? a.description ?? '').join(' '));
    else if (m.method === 'Log.entryAdded' && m.params.entry.level === 'error') events.push('LOG: ' + m.params.entry.text + ' ' + (m.params.entry.url || ''));
  };
  await send('Runtime.enable'); await send('Page.enable'); await send('Log.enable'); await send('DOM.enable');
  await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 960, deviceScaleFactor: 1, mobile: false });

  // ---------- admin login ----------
  await login('admin', 'admin123');
  let body = await ev('document.body.innerText');
  check('admin login sees 用户与权限 nav', body.includes('用户与权限'));

  // ---------- create user via dialog ----------
  await go('#/users');
  check('users page open', (await clickText('新建用户')) === 'ok');
  // 点击偶发被路由切换吞掉：对话框未出现时重试点击
  const fillUser = `(() => {
    const setv = ${SETVAL};
    const dlg = ${ACTIVE_OVERLAY};
    if (!dlg) return false;
    const inputs = [...dlg.querySelectorAll('input')].filter(i => i.offsetParent !== null);
    const u = inputs.find(i => i.type === 'text');
    const p = inputs.find(i => i.type === 'password');
    if (!u || !p) return false;
    setv(u, ${JSON.stringify(BOB_USER)});
    setv(p, 'bob123');
    const ta = [...dlg.querySelectorAll('textarea')].find(t => t.offsetParent !== null);
    if (ta) setv(ta, '/docs:ro\\n/newdir:rw');
    return true;
  })()`;
  let dialogFilled = await withDialog(fillUser, 'create-user', 5000);
  for (let i = 0; !dialogFilled && i < 3; i++) {
    console.log('retry click 新建用户:', await clickText('新建用户'));
    dialogFilled = await withDialog(fillUser, 'create-user', 5000);
  }
  check('create-user dialog filled', dialogFilled);
  await shot('f01-user-dialog');
  console.log('overlay text:', (await overlayText()).replace(/\n+/g, ' | ').slice(0, 200));
  console.log('click 创建:', await clickText('创建', 'overlay'));
  await sleep(1500);
  body = await ev('document.body.innerText');
  check('user bob appears in table', body.includes(BOB_USER) && body.includes('/docs') && body.includes('/newdir'));
  await shot('f02-users-after-create');
  const evs1 = await flush('create-user');
  check('no console errors on create user', evs1.filter((e) => !e.includes('409')).length === 0);

  // ---------- edit user dialog opens prefilled ----------
  await clickRowBtn(BOB_USER, '编辑');
  const readEdit = `(() => { const dlg = ${ACTIVE_OVERLAY}; if (!dlg) return null; const inputs=[...dlg.querySelectorAll('input')].filter(i=>i.offsetParent!==null); const ta=[...dlg.querySelectorAll('textarea')].find(t=>t.offsetParent!==null); return JSON.stringify({u: inputs.map(i=>i.value), ta: ta ? ta.value : null}); })()`;
  let editVals = '';
  {
    const deadline = Date.now() + 10000;
    while (Date.now() < deadline) {
      const v = await ev(readEdit).catch(() => '');
      if (v) { editVals = v; break; }
      await sleep(300);
    }
  }
  console.log('edit prefill:', editVals);
  check('edit dialog prefilled', editVals.includes(BOB_USER) && editVals.includes('/docs:ro'));
  await shot('f03-user-edit');
  await clickText('取消', 'overlay');
  await sleep(1000);
  console.log('overlay after cancel:', await ev(`document.querySelector('.bud-layer-shell.v-overlay--active') ? 'still-open' : 'closed'`));
  await flush('edit-user');

  // ---------- files: upload ----------
  await go('#/');
  const doc = await send('DOM.getDocument', { depth: -1 });
  const node = await send('DOM.querySelector', { nodeId: doc.root.nodeId, selector: 'input[type=file]' });
  console.log('file input nodeId:', node.nodeId);
  if (node.nodeId) {
    await send('DOM.setFileInputFiles', { nodeId: node.nodeId, files: [UPLOAD_SRC] });
  }
  await sleep(2500);
  body = await ev('document.body.innerText');
  check('uploaded file appears', body.includes('upload_src.txt'), body.slice(-200).replace(/\n/g, ' | '));
  await shot('f04-after-upload');
  await flush('upload');

  // ---------- files: rename ----------
  console.log('click rename:', await clickRowBtn('upload_src.txt', '重命名'));
  const fillRename = `(() => {
    const setv = ${SETVAL};
    const dlg = ${ACTIVE_OVERLAY};
    if (!dlg) return false;
    const inp = [...dlg.querySelectorAll('input')].filter(i => i.offsetParent !== null)[0];
    if (!inp) return false;
    setv(inp, 'renamed.txt');
    return true;
  })()`;
  check('rename dialog filled', await withDialog(fillRename, 'rename'));
  await shot('f05-rename-dialog');
  console.log('submit rename:', await clickText('保存', 'overlay'));
  await sleep(1500);
  body = await ev('document.body.innerText');
  check('renamed file appears', body.includes('renamed.txt') && !body.includes('rename-missing'));
  await shot('f06-after-rename');
  await flush('rename');

  // ---------- files: delete confirmed ----------
  console.log('click delete row:', await clickRowBtn('renamed.txt', '删除'));
  await sleep(1300);
  await shot('f07-delete-confirm');
  console.log('confirm delete:', await clickText('删除', 'overlay'));
  await sleep(1500);
  body = await ev('document.body.innerText');
  check('file deleted', !body.includes('renamed.txt'));
  await shot('f08-after-delete');
  await flush('delete');

  // ---------- 环境准备：bob 权限引用的目录与文件（全新服务端上不存在，需先创建） ----------
  const setup = await ev(`(async () => {
    const B = ${JSON.stringify(BASE)};
    const mk = async (path) => (await fetch(B + '/.cld/api/files/mkdir', { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ path }) })).status;
    const put = async (p) => (await fetch(B + p, { method: 'PUT', credentials: 'same-origin', headers: { 'Content-Type': 'text/plain' }, body: 'hello bob' })).status;
    const m1 = await mk('/docs');
    const p1 = await put('/docs/a.txt');
    const m2 = await mk('/newdir');
    return JSON.stringify({ mkdirDocs: m1, putA: p1, mkdirNewdir: m2 });
  })()`);
  console.log('setup docs/newdir:', setup);
  check('setup created docs & newdir', /"mkdirDocs":(200|201|409)/.test(setup) && /"putA":(200|201)/.test(setup) && /"mkdirNewdir":(200|201|409)/.test(setup));
  await flush('setup');

  // ---------- logout, login bob (non-admin) ----------
  await clickText('退出登录');
  await sleep(1800);
  check('logout returns to login', (await ev('document.body.innerText')).includes('登录'));
  await login(BOB_USER, 'bob123');
  body = await ev('document.body.innerText');
  check('bob has no admin nav', !body.includes('用户与权限') && !body.includes('操作日志') && body.includes('文件'));
  check('bob root list shows docs & newdir', body.includes('docs') && body.includes('newdir'));
  await shot('f09-bob-files');
  await go('#/?path=/docs');
  body = await ev('document.body.innerText');
  check('bob read-only alert on /docs', body.includes('只读权限') && body.includes('a.txt'), body.slice(0, 120).replace(/\n/g, ' '));
  check('bob has no 新建文件夹 on /docs', !body.includes('新建文件夹'));
  await shot('f10-bob-readonly');
  await go('#/?path=/newdir');
  body = await ev('document.body.innerText');
  check('bob writable on /newdir', body.includes('新建文件夹') && !body.includes('只读权限'));
  await shot('f11-bob-rw');
  await flush('bob');

  ws.close(); chrome.kill();
  console.log(failures === 0 ? '\nALL PASSED' : `\n${failures} FAILED`);
  process.exit(failures === 0 ? 0 : 1);
}
main().catch((e) => { console.error('FAILED', e); try { chrome.kill(); } catch {} process.exit(1); });
