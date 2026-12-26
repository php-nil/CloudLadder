// Web UI 交互流测试（Budding 1.9.16 Schema 页面）：
// 角色与权限（目录树多选 / 手动路径校验 / 复制删除 / 成员穿梭框）、用户管理（多角色 / 有效权限预览 / 个人附加权限 / 最后管理员保护）、
// 设备令牌弹窗、历史版本恢复、大文件分块上传与上传会话取消、普通文件上传改名删除、非管理员视角。
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { CHROME, TMP } from './env.mjs';

const PORT = 9334;
const BASE = process.env.BASE_URL || 'http://127.0.0.1:5055';
const OUT = path.join(TMP, 'shots');
const profile = path.join(TMP, 'chrome-profile2');
const UPLOAD_SRC = path.join(TMP, 'upload_src.txt');
const BIG_SRC = path.join(TMP, 'ui_upload_big.bin');
fs.mkdirSync(OUT, { recursive: true });
if (!fs.existsSync(UPLOAD_SRC)) fs.writeFileSync(UPLOAD_SRC, 'upload smoke\n');
if (!fs.existsSync(BIG_SRC)) {
  const buf = Buffer.alloc(1250000);
  for (let i = 0; i < buf.length; i += 997) buf[i] = i % 251;
  fs.writeFileSync(BIG_SRC, buf);
}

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
const SETVAL = `(el, v) => { const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, v); el.dispatchEvent(new Event('input', { bubbles: true })); el.dispatchEvent(new Event('change', { bubbles: true })); el.dispatchEvent(new Event('blur', { bubbles: true })); }`;
// 随机后缀：脚本可对同一服务端重复执行（重复用户名/角色名会 409）
const SUFFIX = String(Date.now()).slice(-6);
const BOB_USER = 'bob' + SUFFIX;
const ROLE_NAME = '权限组' + SUFFIX.slice(-4);
const VER_FILE = 'ver' + SUFFIX + '.txt';
const BIG_NAME = 'big' + SUFFIX + '.bin';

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
// 活动弹层（Budding overlay；排除 snackbar 轻提示）
const ACTIVE_OVERLAY = `([...document.querySelectorAll('.v-overlay--active')].filter(o => !o.classList.contains('v-snackbar')).pop() || null)`;
// 在弹层内按精确文本点击按钮
async function clickOv(text) {
  return ev(`(() => { const ov = ${ACTIVE_OVERLAY}; if (!ov) return 'no-overlay'; const b = [...ov.querySelectorAll('button')].filter(e => e.offsetParent !== null && e.innerText.trim() === ${JSON.stringify(text)}); if (!b.length) return 'missing:${text}'; b[b.length - 1].click(); return 'ok'; })()`);
}
async function ovText() {
  return ev(`(() => { const ov = ${ACTIVE_OVERLAY}; return ov ? ov.innerText.replace(/\\n+/g, ' | ') : ''; })()`);
}
// 在指定作用域按文本点击（文件页操作按钮等）
async function clickText(text, scope = 'document') {
  return ev(`(() => { const root = ${scope === 'overlay' ? ACTIVE_OVERLAY : 'document'}; if (!root) return 'no-scope'; const els = [...root.querySelectorAll('button, a')].filter(e => e.offsetParent !== null && e.innerText.trim() === ${JSON.stringify(text)}); if (!els.length) return 'missing:${text}'; els[els.length - 1].click(); return 'ok'; })()`);
}
// 轮询执行 fillBody 直到返回 true（CI 机器渲染可能慢于本地，固定 sleep 不可靠）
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
async function clickRowBtn(rowText, btnText) {
  return ev(`(() => { const rows = [...document.querySelectorAll('tr')].filter(r => r.offsetParent !== null && r.innerText.includes(${JSON.stringify(rowText)})); if (!rows.length) return 'no-row:${rowText}'; const b = [...rows[rows.length - 1].querySelectorAll('button,a')].find(e => e.innerText.trim() === ${JSON.stringify(btnText)}); if (!b) return 'no-btn:${btnText}'; b.click(); return 'ok'; })()`);
}

async function login(user, pass) {
  await send('Page.navigate', { url: BASE + '/' });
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

  // ---------- 环境准备：目录与带历史版本的文件 ----------
  const setup = await ev(`(async () => {
    const B = ${JSON.stringify(BASE)};
    const mk = async (parent, name) => (await fetch(B + '/.cld/api/files/mkdir', { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ parent, name }) })).status;
    const put = async (dir, filename, content) => {
      const fd = new FormData();
      fd.append('file', new File([content], filename));
      return (await fetch(B + '/.cld/api/files/upload?path=' + encodeURIComponent(dir), { method: 'POST', credentials: 'same-origin', body: fd })).status;
    };
    const m1 = await mk('/', 'docs');
    const p1 = await put('/docs', 'a.txt', 'hello bob');
    const m2 = await mk('/', 'newdir');
    const m3 = await mk('/', 'private');
    const p2 = await put('/docs', ${JSON.stringify(VER_FILE)}, 'version one');
    const p3 = await put('/docs', ${JSON.stringify(VER_FILE)}, 'version two');
    return JSON.stringify({ mkdirDocs: m1, putA: p1, mkdirNewdir: m2, mkdirPrivate: m3, putVer1: p2, putVer2: p3 });
  })()`);
  console.log('setup docs/newdir/private:', setup);
  check('setup created docs & newdir & private with files',
    /"mkdirDocs":(200|201|409)/.test(setup) && /"putA":(200|201)/.test(setup) && /"mkdirNewdir":(200|201|409)/.test(setup) && /"mkdirPrivate":(200|201|409)/.test(setup) && /"putVer2":(200|201)/.test(setup));
  await flush('setup');

  // ---------- roles: create role with tree picker + manual path validation ----------
  await go('#/roles');
  check('roles page open with built-in cards', !!(await waitFor(`document.querySelectorAll('.cld-role-card').length >= 2`, 'roles cards')));
  await shot('r01-roles-page');
  check('click 新建角色', (await clickText('新建角色')) === 'ok');
  check('role drawer opened', !!(await waitFor(`!!${ACTIVE_OVERLAY} && ${ACTIVE_OVERLAY}.innerText.includes('新建角色') && !!${ACTIVE_OVERLAY}.querySelector('.cld-btn-pick')`, 'role drawer')));
  await sleep(300);
  console.log('fill role:', await ev(`(() => { const ov=${ACTIVE_OVERLAY}; const ins=[...ov.querySelectorAll('input')].filter(i=>i.offsetParent!==null); const setv=${SETVAL}; const name=ins.find(i=>i.placeholder && i.placeholder.includes('财务部')); const desc=ins.find(i=>i.placeholder && i.placeholder.includes('说明')); if(!name||!desc) return 'missing'; setv(name, ${JSON.stringify(ROLE_NAME)}); setv(desc, 'UI 自动化测试角色'); return 'ok'; })()`));
  await sleep(200);
  check('open dir picker', (await clickOv('添加目录')) === 'ok');
  const treeLoaded = !!(await waitFor(`${ACTIVE_OVERLAY} && ${ACTIVE_OVERLAY}.querySelectorAll('[role=treeitem]').length >= 4`, 'dir picker tree'));
  check('dir picker lists server tree', treeLoaded);
  await ev(`(() => { const ov=${ACTIVE_OVERLAY}; const rows=[...ov.querySelectorAll('[role=treeitem]')]; const r1=rows.find(r=>r.innerText.includes('docs') && !r.innerText.includes('internal')); const r2=rows.find(r=>r.innerText.includes('newdir')); if(!r1||!r2) return 'missing'; r1.querySelector('input[type=checkbox]').click(); r2.querySelector('input[type=checkbox]').click(); return 'ok'; })()`);
  await sleep(350);
  check('picker shows selection count', (await ovText()).includes('添加 2 个目录'));
  await shot('r02-dir-picker');
  check('picker added /docs and /newdir rules', (await clickOv('添加 2 个目录')) === 'ok' && !!(await waitFor(`${ACTIVE_OVERLAY} && ${ACTIVE_OVERLAY}.querySelectorAll('.cld-perm-row').length === 2`, 'two perm rows')));

  // 手动输入：不存在的目录被拦截
  await ev(`(() => { const ov=${ACTIVE_OVERLAY}; const b=[...ov.querySelectorAll('button')].find(e=>e.innerText.trim()==='收起'); if(!b) return 'missing'; b.click(); return 'ok'; })()`);
  await sleep(250);
  check('open manual input', (await clickOv('手动输入路径')) === 'ok');
  check('manual input shown', !!(await waitFor(`!!${ACTIVE_OVERLAY} && !!${ACTIVE_OVERLAY}.querySelector('input[placeholder*="输入目录路径"]')`, 'manual input')));
  const setManual = (val) => ev(`(() => { const ov=${ACTIVE_OVERLAY}; const inp=[...ov.querySelectorAll('input')].find(i=>i.placeholder && i.placeholder.includes('输入目录路径')); if(!inp) return 'missing'; const setv=${SETVAL}; setv(inp, ${JSON.stringify(val)}); return 'ok'; })()`);
  await setManual('/not_exist_dir');
  await sleep(150);
  await ev(`(() => { const ov=${ACTIVE_OVERLAY}; const b=[...ov.querySelectorAll('.cld-btn-manual-add')].pop(); if(!b) return 'missing'; b.click(); return 'ok'; })()`);
  const manualErr = await waitFor(`((${ACTIVE_OVERLAY} || {}).querySelector('.cld-manual-err') || {}).innerText || ''`, 'manual error');
  check('manual nonexistent dir rejected', !!(manualErr && manualErr.includes('目录不存在')), String(manualErr || '').slice(0, 60));
  await shot('r03-manual-error');
  // 手动输入有效目录 /private 并设为读写
  await setManual('/private');
  await sleep(150);
  await ev(`(() => { const ov=${ACTIVE_OVERLAY}; const inp=[...ov.querySelectorAll('input')].find(i=>i.placeholder && i.placeholder.includes('输入目录路径')); const card=inp.closest('.v-card'); const b=[...card.querySelectorAll('button')].find(x=>x.innerText.trim()==='读写'); if(!b) return 'missing'; b.click(); return 'ok'; })()`);
  await sleep(200);
  await ev(`(() => { const ov=${ACTIVE_OVERLAY}; const b=[...ov.querySelectorAll('.cld-btn-manual-add')].pop(); if(!b) return 'missing'; b.click(); return 'ok'; })()`);
  check('manual added /private rule', !!(await waitFor(`${ACTIVE_OVERLAY} && ${ACTIVE_OVERLAY}.querySelectorAll('.cld-perm-row').length === 3`, 'three perm rows')));
  const rowsTxt = await ev(`[...${ACTIVE_OVERLAY}.querySelectorAll('.cld-perm-row')].map(r => r.innerText.replace(/\\s+/g, ' ')).join(' || ')`);
  console.log('role perm rows:', rowsTxt);
  check('role rules show /docs ro + /newdir ro + /private rw', rowsTxt.includes('/docs') && rowsTxt.includes('/newdir') && rowsTxt.includes('/private') && rowsTxt.includes('可浏览与下载') && rowsTxt.includes('可浏览、上传'));
  await shot('r04-role-editor');
  check('click 创建角色', (await clickOv('创建角色')) === 'ok');
  check('role drawer closed after save', !!(await waitFor(`!${ACTIVE_OVERLAY}`, 'role drawer closed')));
  check('new role card appears', !!(await waitFor(`[...document.querySelectorAll('.cld-role-card')].some(c => c.innerText.includes(${JSON.stringify(ROLE_NAME)}))`, 'role card')));
  await sleep(300);
  await shot('r05-roles-after-create');
  const roleApi = await ev(`fetch('/.cld/api/admin/roles',{credentials:'same-origin'}).then(r=>r.json()).then(j=>{const r=j.data.items.find(x=>x.name===${JSON.stringify(ROLE_NAME)}); return r ? JSON.stringify(r.permissions) : '';})`);
  console.log('role api:', roleApi);
  check('role permissions persisted', roleApi.includes('/docs') && roleApi.includes('/private') && roleApi.includes('"rw"'));
  await flush('roles');

  // ---------- users: create bob with multi-role + preview ----------
  await go('#/users');
  check('users page open', !!(await waitFor(`document.querySelectorAll('table tbody tr').length >= 1`, 'users table')));
  check('click 新建用户', (await clickText('新建用户')) === 'ok');
  check('new user modal opened', !!(await waitFor(`!!${ACTIVE_OVERLAY} && ${ACTIVE_OVERLAY}.innerText.includes('分配角色')`, 'new user modal')));
  await sleep(350);
  await ev(`(() => { const ov=${ACTIVE_OVERLAY}; const ins=[...ov.querySelectorAll('input')].filter(i=>i.offsetParent!==null && i.type!=='checkbox'); const setv=${SETVAL}; const u=ins.find(i=>i.type==='text'); const p=ins.find(i=>i.type==='password'); if(!u||!p) return 'missing'; setv(u, ${JSON.stringify(BOB_USER)}); setv(p, 'bob123'); return 'ok'; })()`);
  await ev(`(() => { const ov=${ACTIVE_OVERLAY}; const labs=[...ov.querySelectorAll('label, .v-selection-control')].filter(l=>l.innerText.includes(${JSON.stringify(ROLE_NAME)})); if(!labs.length) return 'missing'; labs[0].querySelector('input[type=checkbox]').click(); return 'ok'; })()`);
  await sleep(350);
  const newPrev = await ev(`(() => { const ov=${ACTIVE_OVERLAY}; const c=ov && ov.querySelector('.cld-preview-card'); return c ? c.innerText.replace(/\\s+/g, ' ') : ''; })()`);
  console.log('new user preview chips:', newPrev);
  check('new user preview merges role perms', newPrev.includes('/docs') && newPrev.includes('/newdir') && newPrev.includes('/private') && !newPrev.includes('无目录访问权限'));
  await shot('r06-new-user');
  check('click 创建用户', (await clickOv('创建用户')) === 'ok');
  check('new user modal closed', !!(await waitFor(`!${ACTIVE_OVERLAY}`, 'new user modal closed')));
  check('user row appears with role', !!(await waitFor(`[...document.querySelectorAll('table tbody tr')].some(r => r.innerText.includes(${JSON.stringify(BOB_USER)}) && r.innerText.includes(${JSON.stringify(ROLE_NAME)}))`, 'bob row')));
  await sleep(250);
  await shot('r07-users-after-create');
  await flush('create-user');

  // ---------- edit user: prefilled roles/preview + direct permission ----------
  console.log('click edit user:', await clickRowBtn(BOB_USER, '编辑'));
  check('edit user drawer opened', !!(await waitFor(`!!${ACTIVE_OVERLAY} && ${ACTIVE_OVERLAY}.innerText.includes('编辑用户') && !!${ACTIVE_OVERLAY}.querySelector('.cld-preview-card')`, 'user drawer')));
  await sleep(300);
  const editInfo = await ev(`JSON.stringify((() => { const ov=${ACTIVE_OVERLAY}; const checked=[...ov.querySelectorAll('.v-selection-control')].filter(l=>l.querySelector('input[type=checkbox]') && l.querySelector('input[type=checkbox]').checked).map(l=>l.innerText.trim()); const prev=ov.querySelector('.cld-preview-card').innerText.replace(/\\s+/g,' '); return { checked, prev }; })())`);
  console.log('edit prefill:', editInfo);
  const ei = JSON.parse(editInfo);
  check('edit drawer prefilled with roles & effective preview', ei.checked.some((x) => x.includes(ROLE_NAME)) && ei.checked.some((x) => x.includes('普通成员')) && ei.prev.includes('/docs') && ei.prev.includes('/newdir'));
  await shot('r08-user-editor');
  // 个人附加权限：展开 → 手动添加 /private（只读）
  await ev(`(() => { const ov=${ACTIVE_OVERLAY}; const b=ov.querySelector('.cld-btn-adv'); if(!b) return 'missing'; b.click(); return 'ok'; })()`);
  check('direct perm editor expanded', !!(await waitFor(`!!${ACTIVE_OVERLAY} && !!${ACTIVE_OVERLAY}.querySelector('.cld-adv-box .cld-btn-manual')`, 'adv box')));
  await ev(`(() => { const ov=${ACTIVE_OVERLAY}; const b=ov.querySelector('.cld-adv-box .cld-btn-manual'); b.click(); return 'ok'; })()`);
  check('direct perm manual input shown', !!(await waitFor(`!!${ACTIVE_OVERLAY} && !!${ACTIVE_OVERLAY}.querySelector('.cld-adv-box input[placeholder*="输入目录路径"]')`, 'direct manual input')));
  await ev(`(() => { const ov=${ACTIVE_OVERLAY}; const inp=ov.querySelector('.cld-adv-box input[placeholder*="输入目录路径"]'); const setv=${SETVAL}; setv(inp, '/private'); return 'ok'; })()`);
  await sleep(150);
  await ev(`(() => { const ov=${ACTIVE_OVERLAY}; const b=ov.querySelector('.cld-adv-box .cld-btn-manual-add'); if(!b) return 'missing'; b.click(); return 'ok'; })()`);
  check('preview includes direct /private', !!(await waitFor(`(() => { const ov=${ACTIVE_OVERLAY}; const c=ov && ov.querySelector('.cld-preview-card'); return !!c && c.innerText.includes('个人附加权限') && c.innerText.includes('/private'); })()`, 'direct perm preview')));
  await shot('r09-user-editor-direct');
  check('click 保存 (user drawer)', (await clickOv('保存')) === 'ok');
  check('user drawer closed after save', !!(await waitFor(`!${ACTIVE_OVERLAY}`, 'user drawer closed')));
  await sleep(500);
  const apiBob = await ev(`fetch('/.cld/api/admin/users',{credentials:'same-origin'}).then(r=>r.json()).then(j=>{const u=j.data.items.find(x=>x.username===${JSON.stringify(BOB_USER)}); return JSON.stringify({roles:u.roles.map(r=>r.name), perms:u.perms, eff:u.effective_perms});})`);
  console.log('bob api:', apiBob);
  const bj = JSON.parse(apiBob);
  check('bob persists direct perm & effective union', bj.roles.includes(ROLE_NAME) && bj.roles.includes('普通成员') && bj.perms.some((p) => p.path === '/private' && p.perm === 'ro') && bj.eff.some((r) => r.path === '/docs' && r.perm === 'ro') && bj.eff.some((r) => r.path === '/newdir' && r.perm === 'ro') && bj.eff.some((r) => r.path === '/private' && r.perm === 'rw' && r.sources.includes('direct')));
  await shot('r10-users-after-edit');
  await flush('edit-user');

  // ---------- 最后一名管理员保护 ----------
  const adminDeleteDisabled = await ev(`(() => { const r=[...document.querySelectorAll('table tbody tr')].find(r=>r.innerText.includes('admin')); const b=r && r.querySelector('.cld-uact-delete'); return !!(b && b.disabled); })()`);
  check('admin row delete button disabled', adminDeleteDisabled);
  console.log('click edit admin:', await clickRowBtn('admin', '编辑'));
  check('admin edit drawer opened', !!(await waitFor(`!!${ACTIVE_OVERLAY} && ${ACTIVE_OVERLAY}.innerText.includes('编辑用户') && !!${ACTIVE_OVERLAY}.querySelector('.cld-preview-card')`, 'admin edit drawer')));
  await sleep(300);
  await ev(`(() => { const ov=${ACTIVE_OVERLAY}; const lab=[...ov.querySelectorAll('.v-selection-control')].find(l=>l.innerText.includes('系统管理员')); if(!lab) return 'missing'; lab.querySelector('input[type=checkbox]').click(); return 'ok'; })()`);
  await sleep(150);
  check('click 保存 (admin drawer)', (await clickOv('保存')) === 'ok');
  const adminErr = await waitFor(`(() => { const ov=${ACTIVE_OVERLAY}; return !!ov && ov.innerText.includes('至少保留一名管理员'); })()`, 'last admin error');
  check('last admin role removal blocked inline', !!adminErr, (await ovText()).slice(0, 120));
  check('click 取消 (admin drawer)', (await clickOv('取消')) === 'ok');
  check('admin edit drawer closed without save', !!(await waitFor(`!${ACTIVE_OVERLAY}`, 'admin drawer closed')));
  await flush('last-admin');

  // ---------- 角色成员穿梭框 + 复制 / 删除角色 ----------
  await go('#/roles');
  await waitFor(`[...document.querySelectorAll('.cld-role-card')].some(c => c.innerText.includes(${JSON.stringify(ROLE_NAME)}))`, 'role card again');
  await ev(`(() => { const c=[...document.querySelectorAll('.cld-role-card')].find(c=>c.innerText.includes(${JSON.stringify(ROLE_NAME)})); [...c.querySelectorAll('button')].find(b=>b.innerText.trim()==='管理成员').click(); return 'ok'; })()`);
  check('members dialog opened', !!(await waitFor(`!!${ACTIVE_OVERLAY} && ${ACTIVE_OVERLAY}.innerText.includes('当前成员')`, 'members dialog')));
  await sleep(900);
  const memTxt = await ovText();
  const rightPart = memTxt.slice(memTxt.indexOf('当前成员'));
  check('members transfer prefilled with bob on right', rightPart.includes(BOB_USER), rightPart.slice(0, 80));
  await shot('r11-members-dialog');
  check('members 保存', (await clickOv('保存')) === 'ok');
  check('members dialog closed', !!(await waitFor(`!${ACTIVE_OVERLAY}`, 'members dialog closed')));
  await sleep(350);
  check('members saved snackbar', (await ev('document.body.innerText')).includes('「' + ROLE_NAME + '」现有'));

  // 复制角色
  await ev(`(() => { const c=[...document.querySelectorAll('.cld-role-card')].find(c=>c.innerText.includes(${JSON.stringify(ROLE_NAME)}) && !c.innerText.includes('副本')); [...c.querySelectorAll('button')].find(b=>b.innerText.trim()==='复制').click(); return 'ok'; })()`);
  check('copied role card appears', !!(await waitFor(`[...document.querySelectorAll('.cld-role-card')].some(c => c.innerText.includes(${JSON.stringify(ROLE_NAME)}) && c.innerText.includes('副本'))`, 'copied card', 6000)));
  // 删除复制的角色
  await sleep(300);
  await ev(`(() => { const c=[...document.querySelectorAll('.cld-role-card')].find(c=>c.innerText.includes(${JSON.stringify(ROLE_NAME)}) && c.innerText.includes('副本')); [...c.querySelectorAll('button')].find(b=>b.innerText.trim()==='删除').click(); return 'ok'; })()`);
  check('delete role confirm shown', !!(await waitFor(`!!${ACTIVE_OVERLAY} && ${ACTIVE_OVERLAY}.innerText.includes('删除角色')`, 'delete role confirm')));
  await sleep(250);
  check('confirm 删除角色', (await clickOv('删除角色')) === 'ok');
  await sleep(900);
  check('copied role card gone', !(await ev(`[...document.querySelectorAll('.cld-role-card')].some(c => c.innerText.includes(${JSON.stringify(ROLE_NAME)}) && c.innerText.includes('副本'))`)));
  await flush('members-copy-delete');

  // ---------- 历史版本页（从文件列表进入 + 恢复版本） ----------
  await go('#/?path=/docs');
  await sleep(300);
  check('files page rows', !!(await waitFor(`document.querySelectorAll('table tbody tr').length >= 1`, 'files rows')));
  console.log('click 历史版本 row:', await clickRowBtn(VER_FILE, '历史版本'));
  check('versions page opened with list', !!(await waitFor(`location.hash.startsWith('#/versions') && document.body.innerText.includes(${JSON.stringify(VER_FILE)}) && document.body.innerText.includes('v1')`, 'versions page')));
  await sleep(500);
  await shot('v01-versions');
  await ev(`(() => { const b=[...document.querySelectorAll('button')].find(b=>b.innerText.trim()==='恢复此版本'); if(!b) return 'missing'; b.click(); return 'ok'; })()`);
  check('restore confirm shown', !!(await waitFor(`!!${ACTIVE_OVERLAY} && ${ACTIVE_OVERLAY}.innerText.includes('恢复历史版本')`, 'restore confirm')));
  await sleep(200);
  check('confirm 恢复', (await clickOv('恢复')) === 'ok');
  await waitFor(`!${ACTIVE_OVERLAY}`, 'restore confirm closed');
  check('versions list refreshed after restore', !!(await waitFor(`(() => { const b=document.body.innerText; return b.includes(${JSON.stringify(VER_FILE)}) && /v2\\b/.test(b); })()`, 'v2 row', 6000)));
  await flush('versions');

  // ---------- 大文件分块上传页 ----------
  await go('#/upload?path=/docs');
  await sleep(400);
  body = await ev('document.body.innerText');
  check('upload page shows form & sessions', body.includes('新建上传') && body.includes('未完成的上传会话'));
  const fid = await send('DOM.querySelector', { nodeId: (await send('DOM.getDocument', { depth: -1 })).root.nodeId, selector: 'input[type=file]' });
  check('upload page has file input', !!fid.nodeId);
  if (fid.nodeId) await send('DOM.setFileInputFiles', { nodeId: fid.nodeId, files: [BIG_SRC] });
  await sleep(400);
  // 选择分片 1 MB（1.25MB 文件 → 2 个分片）
  await ev(`(() => { const sel=[...document.querySelectorAll('.v-select')].find(s=>s.innerText.includes('分片')); if(!sel) return 'missing'; const f=sel.querySelector('.v-field') || sel.querySelector('.v-input__control') || sel; f.click(); return 'ok'; })()`);
  await sleep(450);
  await ev(`(() => { const opts=[...document.querySelectorAll('.v-overlay--active .v-list-item')].filter(o=>o.innerText.includes('1 MB')); if(!opts.length) return 'missing'; opts[0].click(); return 'ok'; })()`);
  await sleep(250);
  await ev(`(() => { const inp=[...document.querySelectorAll('input')].find(i=>i.placeholder && i.placeholder.includes('/docs/report.bin')); if(!inp) return 'missing'; const setv=${SETVAL}; setv(inp, ${JSON.stringify('/docs/' + BIG_NAME)}); return 'ok'; })()`);
  await sleep(150);
  await shot('u01-upload-page');
  check('click 开始上传', (await clickText('开始上传')) === 'ok');
  check('chunked upload completed', !!(await waitFor(`document.body.innerText.includes(${JSON.stringify('上传完成：/docs/' + BIG_NAME)})`, 'upload complete', 15000)));
  await sleep(400);
  const upList = await ev(`fetch('/.cld/api/files?path=%2Fdocs',{credentials:'same-origin'}).then(r=>r.json()).then(j=>JSON.stringify((j.data.items||[]).map(x=>x.name+':'+x.size)))`);
  check('uploaded file assembled with full size', upList.includes(BIG_NAME + ':1250000'), upList);
  await flush('upload-page');

  // 未完成会话列表 + 取消
  const sessCode = await ev(`fetch('/.cld/api/uploads',{method:'POST',credentials:'same-origin',headers:{'Content-Type':'application/json'},body:JSON.stringify({path:'/docs/pending${SUFFIX}.bin',total_size:10485760,chunk_size:1048576})}).then(r=>r.json()).then(j=>j.code)`);
  check('pending upload session created', sessCode === 0, String(sessCode));
  await go('#/upload');
  await sleep(400);
  check('pending session listed', !!(await waitFor(`document.body.innerText.includes('/docs/pending${SUFFIX}.bin') && document.body.innerText.includes('10.0 MB')`, 'session listed')));
  await clickRowBtn('pending' + SUFFIX + '.bin', '取消');
  check('cancel session confirm shown', !!(await waitFor(`!!${ACTIVE_OVERLAY} && ${ACTIVE_OVERLAY}.innerText.includes('取消上传会话')`, 'session cancel confirm')));
  await sleep(200);
  check('confirm 取消上传', (await clickOv('取消上传')) === 'ok');
  await waitFor(`!${ACTIVE_OVERLAY}`, 'session confirm closed');
  check('pending session removed', !!(await waitFor(`!document.body.innerText.includes('/docs/pending${SUFFIX}.bin')`, 'session removed', 6000)));
  await flush('upload-sessions');

  // ---------- 设备令牌弹窗（Budding dialog，不再用 window.prompt/alert） ----------
  await go('#/devices');
  check('click 生成设备令牌', (await clickText('生成设备令牌')) === 'ok');
  check('device dialog opened', !!(await waitFor(`!!${ACTIVE_OVERLAY} && ${ACTIVE_OVERLAY}.innerText.includes('设备名称')`, 'device dialog')));
  await sleep(300);
  check('click 生成令牌', (await clickOv('生成令牌')) === 'ok');
  check('device token shown', !!(await waitFor(`(() => { const ov=${ACTIVE_OVERLAY}; return !!ov && ov.innerText.includes('令牌已生成'); })()`, 'token shown', 6000)));
  await sleep(300);
  const tokLen = await ev(`(() => { const ov=${ACTIVE_OVERLAY}; const t=[...ov.querySelectorAll('input')].find(i=>i.value && i.value.length > 10); return t ? t.value.length : 0; })()`);
  check('token displayed once in readonly input', tokLen > 10, 'len=' + tokLen);
  // 剪贴板写入依赖用户手势 / 安全上下文，这里只断言复制入口存在（Budding 1.9.7+ 内置 textarea+execCommand 回退，宿主不再注入平台适配）
  const copyBtn = await ev(`(() => { const ov=${ACTIVE_OVERLAY}; return !!(ov && [...ov.querySelectorAll('button')].find(b => b.innerText.trim() === '复制令牌')); })()`);
  check('copy token button available', copyBtn);
  await shot('d01-device-token');
  check('click 完成', (await clickOv('完成')) === 'ok');
  await waitFor(`!${ACTIVE_OVERLAY}`, 'device dialog closed');
  check('new device row appears', !!(await waitFor(`[...document.querySelectorAll('table tbody tr')].some(r => r.innerText.includes('Windows 客户端') && r.innerText.includes('有效'))`, 'device row')));
  await flush('devices');

  // ---------- files: upload ----------
  await go('#/');
  await sleep(300);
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
    setv(inp, 'renamed${SUFFIX}.txt');
    return true;
  })()`;
  check('rename dialog filled', await withDialog(fillRename, 'rename'));
  await shot('f05-rename-dialog');
  console.log('submit rename:', await clickText('保存', 'overlay'));
  await sleep(1500);
  body = await ev('document.body.innerText');
  check('renamed file appears', body.includes('renamed' + SUFFIX + '.txt') && !body.includes('rename-missing'));
  await shot('f06-after-rename');
  await flush('rename');

  // ---------- files: delete confirmed ----------
  console.log('click delete row:', await clickRowBtn('renamed' + SUFFIX + '.txt', '删除'));
  await sleep(1000);
  await shot('f07-delete-confirm');
  console.log('confirm delete:', await clickText('删除', 'overlay'));
  await sleep(1500);
  body = await ev('document.body.innerText');
  check('file deleted', !body.includes('renamed' + SUFFIX + '.txt'));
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
  await sleep(300);
  body = await ev('document.body.innerText');
  check('bob read-only alert on /docs', body.includes('只读权限') && body.includes('a.txt'), body.slice(0, 120).replace(/\n/g, ' '));
  check('bob has no 新建文件夹 on /docs', !body.includes('新建文件夹'));
  await shot('f10-bob-readonly');
  await go('#/?path=/newdir');
  await sleep(300);
  body = await ev('document.body.innerText');
  check('bob read-only on /newdir (role rule ro)', body.includes('只读权限') && !body.includes('新建文件夹'));
  await go('#/?path=/private');
  await sleep(300);
  body = await ev('document.body.innerText');
  check('bob writable on /private (role rw wins over direct ro)', body.includes('新建文件夹') && !body.includes('只读权限'));
  await shot('f11-bob-rw');
  // 非管理员直接访问管理路由不展示管理内容
  await go('#/roles');
  await sleep(300);
  body = await ev('document.body.innerText');
  check('non-admin cannot open roles page', !body.includes('新建角色') && !body.includes('角色定义目录访问权限'));
  await flush('bob');

  ws.close(); chrome.kill();
  console.log(failures === 0 ? '\nALL PASSED' : `\n${failures} FAILED`);
  process.exit(failures === 0 ? 0 : 1);
}
main().catch((e) => { console.error('FAILED', e); try { chrome.kill(); } catch {} process.exit(1); });
