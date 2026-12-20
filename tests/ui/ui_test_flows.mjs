// Web UI 交互流测试（RBAC 角色与权限、用户多角色与个人附加权限、文件上传改名删除、非管理员视角）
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
// 随机后缀：脚本可对同一服务端重复执行（重复用户名/角色名会 409）
const SUFFIX = String(Date.now()).slice(-6);
const BOB_USER = 'bob' + SUFFIX;
const ROLE_NAME = '权限组' + SUFFIX.slice(-4);

async function waitFor(expr, label, timeout = 8000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const v = await ev(expr).catch(() => null);
    if (v) return v;
    await sleep(150);
  }
  console.log(`WARN waitFor timeout: ${label}`);
  return null;
}
async function clickTop(sel) {
  return ev(`(() => { const ov=[...document.querySelectorAll('.overlay')].pop(); if(!ov) return 'no-overlay'; const el=ov.querySelector(${JSON.stringify(sel)}); if(!el) return 'missing:${sel}'; el.click(); return 'ok'; })()`);
}
async function setTop(sel, val) {
  return ev(`(() => { const ov=[...document.querySelectorAll('.overlay')].pop(); if(!ov) return 'no-overlay'; const el=ov.querySelector(${JSON.stringify(sel)}); if(!el) return 'missing:${sel}'; const setv=${SETVAL}; setv(el, ${JSON.stringify(val)}); return 'ok'; })()`);
}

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
// 活动弹层定位（Budding 弹窗；RBAC 原生模块用 .overlay）
const ACTIVE_OVERLAY = `(document.querySelector('.bud-layer-shell.v-overlay--active') || [...document.querySelectorAll('.v-overlay--active')].pop() || null)`;
async function clickRowBtn(rowText, btnText) {
  return ev(`(() => { const rows = [...document.querySelectorAll('tr')].filter(r => r.offsetParent !== null && r.innerText.includes(${JSON.stringify(rowText)})); if (!rows.length) return 'no-row:${rowText}'; const b = [...rows[rows.length - 1].querySelectorAll('button,a')].find(e => e.innerText.trim() === ${JSON.stringify(btnText)}); if (!b) return 'no-btn:${btnText}'; b.click(); return 'ok'; })()`);
}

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
  check('admin login sees 角色与权限 & 用户管理 nav', body.includes('角色与权限') && body.includes('用户管理') && !body.includes('用户与权限'));

  // ---------- 环境准备：bob 权限引用的目录与文件（全新服务端上不存在，需先创建） ----------
  const setup = await ev(`(async () => {
    const B = ${JSON.stringify(BASE)};
    const mk = async (path) => (await fetch(B + '/.cld/api/files/mkdir', { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ path }) })).status;
    const put = async (p) => (await fetch(B + p, { method: 'PUT', credentials: 'same-origin', headers: { 'Content-Type': 'text/plain' }, body: 'hello bob' })).status;
    const m1 = await mk('/docs');
    const p1 = await put('/docs/a.txt');
    const m2 = await mk('/newdir');
    const m3 = await mk('/private');
    return JSON.stringify({ mkdirDocs: m1, putA: p1, mkdirNewdir: m2, mkdirPrivate: m3 });
  })()`);
  console.log('setup docs/newdir/private:', setup);
  check('setup created docs & newdir & private', /"mkdirDocs":(200|201|409)/.test(setup) && /"putA":(200|201)/.test(setup) && /"mkdirNewdir":(200|201|409)/.test(setup) && /"mkdirPrivate":(200|201|409)/.test(setup));
  await flush('setup');

  // ---------- roles: create role with directory picker + manual input validation ----------
  await go('#/roles');
  check('roles page open with built-in cards', !!(await waitFor(`document.querySelectorAll('.role-card[data-role]').length >= 2`, 'roles cards')));
  await shot('r01-roles-page');
  console.log('click 新建角色:', await clickText('新建角色'));
  check('role drawer opened', !!(await waitFor(`!!document.querySelector('.overlay .drawer #roleName')`, 'role drawer')));
  await setTop('#roleName', ROLE_NAME);
  await setTop('#roleDesc', 'UI 自动化测试角色');
  // 目录选择器：勾选 /docs（默认只读）
  console.log('open dir picker:', await clickTop('[data-act="pick"]'));
  const treeLoaded = !!(await waitFor(`!!document.querySelector('.overlay .modal #pickerTree .tree-row[data-path="/docs"]')`, 'dir picker tree'));
  check('dir picker lists /docs from server tree', treeLoaded);
  await ev(`document.querySelector('.overlay .modal .tree-row[data-path="/docs"]').click()`);
  await sleep(150);
  check('picker shows selection count', (await ev(`document.querySelector('.overlay .modal #pickerAdd').innerText`)).includes('1'));
  await shot('r02-dir-picker');
  await clickTop('#pickerAdd');
  check('picker added /docs rule', !!(await waitFor(`document.querySelectorAll('.overlay .drawer .perm-row').length === 1`, 'one perm row')));

  // 手动输入：不存在的目录被前端拦截
  await clickTop('[data-act="manual"]');
  check('manual input shown', !!(await waitFor(`!!document.querySelector('.overlay .drawer #manualPathInput')`, 'manual input')));
  await setTop('#manualPathInput', '/not_exist_dir');
  await clickTop('[data-mact="add"]');
  const manualErr = await waitFor(`(document.querySelector('.overlay .drawer #manualErrBox') || {}).innerText || ''`, 'manual error');
  check('manual nonexistent dir rejected', !!(manualErr && manualErr.includes('目录不存在')), String(manualErr || '').slice(0, 50));
  await shot('r03-manual-error');
  // 手动输入有效目录 /newdir 并设为读写
  await setTop('#manualPathInput', '/newdir');
  await ev(`document.querySelector('.overlay .drawer [data-mact="mperm"][data-v="rw"]').click()`);
  await clickTop('[data-mact="add"]');
  check('manual added /newdir rule', !!(await waitFor(`document.querySelectorAll('.overlay .drawer .perm-row').length === 2`, 'two perm rows')));
  const rowsTxt = await ev(`[...document.querySelectorAll('.overlay .drawer .perm-row')].map(r => r.innerText.replace(/\\s+/g, ' ')).join(' || ')`);
  console.log('role perm rows:', rowsTxt);
  check('role rules show /docs ro + /newdir rw', rowsTxt.includes('docs') && rowsTxt.includes('newdir') && rowsTxt.includes('可浏览与下载') && rowsTxt.includes('可浏览、上传'));
  await shot('r04-role-editor');
  await clickTop('#roleSave');
  check('role drawer closed after save', !!(await waitFor(`!document.querySelector('.overlay .drawer')`, 'role drawer closed')));
  check('new role card appears', !!(await waitFor(`[...document.querySelectorAll('.role-card[data-role]')].some(c => c.innerText.includes(${JSON.stringify(ROLE_NAME)}))`, 'role card')));
  await shot('r05-roles-after-create');
  await flush('roles');

  // ---------- users: create bob with multi-role + preview ----------
  await go('#/users');
  check('users page open', !!(await waitFor(`!!document.querySelector('#usersTbody tr')`, 'users table')));
  console.log('click 新建用户:', await clickText('新建用户'));
  check('new user modal opened', !!(await waitFor(`!!document.querySelector('.overlay .modal #newUsername')`, 'new user modal')));
  await setTop('#newUsername', BOB_USER);
  await setTop('#newPassword', 'bob123');
  // 勾选刚创建的角色（默认选中普通成员）
  await ev(`(() => { const r=[...document.querySelectorAll('.overlay .modal .role-check')].find(r=>r.innerText.includes(${JSON.stringify(ROLE_NAME)})); if(!r) return 'missing'; r.querySelector('input').click(); return 'ok'; })()`);
  await sleep(200);
  const newPrev = await ev(`document.querySelector('.overlay .modal #newPreviewChips').innerText.replace(/\\s+/g, ' ')`);
  console.log('new user preview chips:', newPrev);
  check('new user preview merges role perms', newPrev.includes('/docs') && newPrev.includes('/newdir'));
  await shot('r06-new-user');
  await clickTop('#newUserCreate');
  check('new user modal closed', !!(await waitFor(`!document.querySelector('.overlay .modal')`, 'new user modal closed')));
  check('user row appears with role', !!(await waitFor(`[...document.querySelectorAll('#usersTbody tr')].some(r => r.innerText.includes(${JSON.stringify(BOB_USER)}) && r.innerText.includes(${JSON.stringify(ROLE_NAME)}))`, 'bob row')));
  await shot('r07-users-after-create');
  await flush('create-user');

  // ---------- edit user: prefilled roles/preview + direct permission ----------
  const bobUserId = await ev(`(() => { const r=[...document.querySelectorAll('#usersTbody tr')].find(r=>r.innerText.includes(${JSON.stringify(BOB_USER)})); return r ? r.getAttribute('data-user') : ''; })()`);
  console.log('click edit user:', await ev(`(() => { const b=document.querySelector('[data-user="${bobUserId}"] [data-uact="edit"]'); if(!b) return 'missing'; b.click(); return 'ok'; })()`));
  const editOpen = !!(await waitFor(`!!document.querySelector('.overlay .drawer #userPreview')`, 'user drawer'));
  check('edit user drawer opened', editOpen);
  const editInfo = await ev(`JSON.stringify((() => { const ov=document.querySelector('.overlay .drawer'); const checked=[...ov.querySelectorAll('.role-check')].filter(r=>r.querySelector('input').checked).map(r=>r.querySelector('.role-check-title').innerText.replace(/\\s+/g,' ')); const uname=[...ov.querySelectorAll('input')].find(i=>i.value && i.readOnly)?.value || ''; return { uname, checked, prev: ov.querySelector('#userPreview .perm-chips').innerText }; })())`);
  console.log('edit prefill:', editInfo);
  const ei = JSON.parse(editInfo);
  check('edit drawer prefilled with roles & effective preview', ei.uname === BOB_USER && ei.checked.some((x) => x.includes(ROLE_NAME)) && ei.checked.some((x) => x.includes('普通成员')) && ei.prev.includes('/docs') && ei.prev.includes('/newdir'));
  await shot('r08-user-editor');
  // 个人附加权限：手动添加 /private（只读）
  await ev(`document.querySelector('.overlay .drawer #advToggle').click()`);
  await ev(`document.querySelector('.overlay .drawer #advBox [data-act="manual"]').click()`);
  check('direct perm manual input shown', !!(await waitFor(`!!document.querySelector('.overlay .drawer #advBox #manualPathInput')`, 'direct manual input')));
  await setTop('#advBox #manualPathInput', '/private');
  await ev(`(() => { const box=document.querySelector('.overlay .drawer #advBox'); box.querySelector('[data-mact="add"]').click(); })()`);
  check('preview includes direct /private', !!(await waitFor(`document.querySelector('.overlay .drawer #userPreview .perm-chips').innerText.includes('/private')`, 'direct perm preview')));
  await shot('r09-user-editor-direct');
  await clickTop('#userSave');
  check('user drawer closed after save', !!(await waitFor(`!document.querySelector('.overlay .drawer')`, 'user drawer closed')));
  await sleep(600);
  const apiBob = await ev(`fetch('/.cld/api/admin/users',{credentials:'same-origin'}).then(r=>r.json()).then(j=>{const u=j.data.items.find(x=>x.username===${JSON.stringify(BOB_USER)}); return JSON.stringify({roles:u.roles.map(r=>r.name), perms:u.perms, eff:u.effective_perms});})`);
  console.log('bob api:', apiBob);
  const bj = JSON.parse(apiBob);
  check('bob persists direct perm & effective union', bj.roles.includes(ROLE_NAME) && bj.roles.includes('普通成员') && bj.perms.some((p) => p.path === '/private' && p.perm === 'ro') && bj.eff.some((r) => r.path === '/docs' && r.perm === 'ro') && bj.eff.some((r) => r.path === '/newdir' && r.perm === 'rw') && bj.eff.some((r) => r.path === '/private' && r.sources.includes('direct')));
  await shot('r10-users-after-edit');
  await flush('edit-user');

  // ---------- 最后一名管理员保护：编辑 admin 移除系统管理员角色被拦截 ----------
  const adminUserId = await ev(`(() => { const r=[...document.querySelectorAll('#usersTbody tr')].find(r=>r.innerText.includes('admin')); return r ? r.getAttribute('data-user') : ''; })()`);
  await ev(`document.querySelector('[data-user="${adminUserId}"] [data-uact="edit"]').click()`);
  check('admin edit drawer opened', !!(await waitFor(`!!document.querySelector('.overlay .drawer #userPreview')`, 'admin edit drawer')));
  const adminRoleId = await ev(`(() => { const r=[...document.querySelectorAll('.overlay .drawer .role-check')].find(r=>r.innerText.includes('系统管理员')); return r ? r.getAttribute('data-role-id') : ''; })()`);
  await ev(`document.querySelector('.overlay .drawer [data-role-check="${adminRoleId}"]').click()`);
  await clickTop('#userSave');
  const adminErr = await waitFor(`(document.querySelector('.overlay .drawer #userRoleErr') || {}).innerText || ''`, 'last admin error');
  check('last admin role removal blocked inline', !!(adminErr && adminErr.includes('至少保留一名管理员')), String(adminErr || '').slice(0, 40));
  await clickTop('[data-drawer-cancel]');
  check('admin edit drawer closed without save', !!(await waitFor(`!document.querySelector('.overlay .drawer')`, 'admin drawer closed')));
  await flush('last-admin');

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

  // ---------- logout, login bob (non-admin) ----------
  await clickText('退出登录');
  await sleep(1800);
  check('logout returns to login', (await ev('document.body.innerText')).includes('登录'));
  await login(BOB_USER, 'bob123');
  body = await ev('document.body.innerText');
  check('bob has no admin nav', !body.includes('角色与权限') && !body.includes('用户管理') && !body.includes('操作日志') && body.includes('文件'));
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
  // 非管理员直接访问管理路由不展示管理内容
  await go('#/roles');
  body = await ev('document.body.innerText');
  check('non-admin cannot open roles page', !body.includes('新建角色') && !body.includes('角色定义目录访问权限'));
  await flush('bob');

  ws.close(); chrome.kill();
  console.log(failures === 0 ? '\nALL PASSED' : `\n${failures} FAILED`);
  process.exit(failures === 0 ? 0 : 1);
}
main().catch((e) => { console.error('FAILED', e); try { chrome.kill(); } catch {} process.exit(1); });
