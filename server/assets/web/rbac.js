/* 通云梯 · 角色与权限 / 用户管理 原生模块
 * 挂载在 Budding 页面内的自定义节点 `cld:rbac`（见 app.js 的 renderers），根元素样式作用域为 .cld-rbac。
 * 职责：角色卡片与编辑器、目录选择器/权限编辑器、成员双列、用户管理与编辑抽屉、
 * 有效权限实时预览与目录测试器。所有业务语义以服务端 `/.cld/api/admin/*` 为准。
 */
(function () {
  'use strict';

  var CLD_BASE = String(window.__CLD_BASE__ || '/.cld').replace(/\/+$/, '');
  var TONES = ['indigo', 'teal', 'amber', 'blue', 'purple', 'slate'];
  var AV_COLORS = ['#1565c0', '#00796b', '#a35c00', '#6a1b9a', '#c2185b', '#455a64', '#2e7d32', '#5d4037'];

  var SPRITE = '<svg style="display:none" aria-hidden="true">' +
    '<symbol id="i-folder" viewBox="0 0 24 24"><path d="M3 6.5A2.5 2.5 0 0 1 5.5 4h3.6l2 2.2h7.4A2.5 2.5 0 0 1 21 8.7v8.8a2.5 2.5 0 0 1-2.5 2.5h-13A2.5 2.5 0 0 1 3 17.5v-11z"/></symbol>' +
    '<symbol id="i-folder-open" viewBox="0 0 24 24"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h7a2 2 0 0 1 2 2v1H3V7z"/><path d="M3 10h18l-2.2 8a2 2 0 0 1-1.9 1.5H5.9A2 2 0 0 1 4 18L3 10z"/></symbol>' +
    '<symbol id="i-shield" viewBox="0 0 24 24"><path d="M12 3l7.5 3v5.2c0 4.6-3.1 7.8-7.5 9.3-4.4-1.5-7.5-4.7-7.5-9.3V6L12 3z"/><path d="M8.8 12l2.2 2.2 4.2-4.4"/></symbol>' +
    '<symbol id="i-users" viewBox="0 0 24 24"><path d="M16 19v-1.2a3.8 3.8 0 0 0-3.8-3.8H7.8A3.8 3.8 0 0 0 4 17.8V19"/><circle cx="10" cy="8" r="3.4"/><path d="M17 11.2a3.2 3.2 0 0 0 0-6.1"/><path d="M21 19v-1.2a3.8 3.8 0 0 0-2.8-3.6"/></symbol>' +
    '<symbol id="i-user" viewBox="0 0 24 24"><circle cx="12" cy="8" r="4"/><path d="M4 20a8 8 0 0 1 16 0"/></symbol>' +
    '<symbol id="i-plus" viewBox="0 0 24 24"><path d="M12 5v14M5 12h14"/></symbol>' +
    '<symbol id="i-x" viewBox="0 0 24 24"><path d="M6 6l12 12M18 6L6 18"/></symbol>' +
    '<symbol id="i-check" viewBox="0 0 24 24"><path d="M5 12.5l4.6 4.6L19 6.8"/></symbol>' +
    '<symbol id="i-chevron-right" viewBox="0 0 24 24"><path d="M9 6l6 6-6 6"/></symbol>' +
    '<symbol id="i-chevron-down" viewBox="0 0 24 24"><path d="M6 9l6 6 6-6"/></symbol>' +
    '<symbol id="i-search" viewBox="0 0 24 24"><circle cx="11" cy="11" r="6.2"/><path d="M20 20l-3.6-3.6"/></symbol>' +
    '<symbol id="i-edit" viewBox="0 0 24 24"><path d="M4 20h4.2L19.4 8.8a1.8 1.8 0 0 0 0-2.6l-1.6-1.6a1.8 1.8 0 0 0-2.6 0L4 15.8V20z"/><path d="M13.6 6.2l4.2 4.2"/></symbol>' +
    '<symbol id="i-eye" viewBox="0 0 24 24"><path d="M2.5 12S6 6.3 12 6.3 21.5 12 21.5 12 18 17.7 12 17.7 2.5 12 2.5 12z"/><circle cx="12" cy="12" r="2.6"/></symbol>' +
    '<symbol id="i-lock" viewBox="0 0 24 24"><rect x="5" y="11" width="14" height="9" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/></symbol>' +
    '<symbol id="i-trash" viewBox="0 0 24 24"><path d="M4 7h16M9 7V5a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2"/><path d="M6 7l1 12a2 2 0 0 0 2 2h6a2 2 0 0 0 2-2l1-12"/></symbol>' +
    '<symbol id="i-copy" viewBox="0 0 24 24"><rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/></symbol>' +
    '<symbol id="i-info" viewBox="0 0 24 24"><circle cx="12" cy="12" r="9"/><path d="M12 11v5"/><path d="M12 7.6h.01"/></symbol>' +
    '<symbol id="i-alert" viewBox="0 0 24 24"><path d="M12 4l9 16H3L12 4z"/><path d="M12 10v4"/><path d="M12 17h.01"/></symbol>' +
    '<symbol id="i-refresh" viewBox="0 0 24 24"><path d="M20 11a8 8 0 0 0-14.3-3.7L4 9"/><path d="M4 4v5h5"/><path d="M4 13a8 8 0 0 0 14.3 3.7L20 15"/><path d="M20 20v-5h-5"/></symbol>' +
    '</svg>';

  // ============================================================
  // 基础工具
  // ============================================================
  function esc(s) {
    return String(s == null ? '' : s).replace(/[&<>"']/g, function (c) {
      return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c];
    });
  }
  function clone(o) { return JSON.parse(JSON.stringify(o)); }
  function icon(name, cls) {
    return '<svg class="ic ' + (cls || '') + '"><use href="#i-' + name + '"></use></svg>';
  }
  function $(sel, root) { return (root || document).querySelector(sel); }
  function $$(sel, root) { return Array.prototype.slice.call((root || document).querySelectorAll(sel)); }
  function permLabel(p) { return p === 'rw' ? '读写' : '只读'; }
  function parentOf(p) {
    p = String(p || '/');
    if (p === '/' || p.indexOf('/') < 0) return '/';
    var i = p.lastIndexOf('/');
    return i <= 0 ? '/' : p.slice(0, i);
  }
  function setErr(el, msg) {
    if (!el) return;
    el.style.display = msg ? 'flex' : 'none';
    el.innerHTML = msg ? icon('alert') + '<span>' + esc(msg) + '</span>' : '';
  }

  // ============================================================
  // API
  // ============================================================
  function api(path, opts) {
    opts = opts || {};
    var init = {
      method: opts.method || 'GET',
      credentials: 'same-origin',
      headers: { 'Accept': 'application/json' }
    };
    if (opts.body !== undefined) {
      init.headers['Content-Type'] = 'application/json';
      init.body = JSON.stringify(opts.body);
    }
    return fetch(CLD_BASE + '/api' + path, init).then(function (r) {
      return r.text().then(function (t) {
        var j = null;
        try { j = t ? JSON.parse(t) : null; } catch (e) { j = null; }
        if (!r.ok || !j || j.code !== 0) {
          var err = new Error((j && j.msg) || ('请求失败 (HTTP ' + r.status + ')'));
          err.status = r.status;
          throw err;
        }
        return j.data;
      });
    });
  }
  function apiErrText(err) {
    return (err && err.message) ? err.message : '网络错误，请稍后重试';
  }

  // ============================================================
  // 权限计算（与服务端合并语义一致，用于实时预览与测试器）
  // ============================================================
  function sortRules(rules) {
    return rules.slice().sort(function (a, b) {
      return a.path === '/' ? -1 : (b.path === '/' ? 1 : a.path.localeCompare(b.path));
    });
  }
  function ruleCovers(rulePath, target) {
    if (rulePath === '/') return true;
    return target === rulePath || target.indexOf(rulePath + '/') === 0;
  }
  function ancestorRule(rules, path) {
    var best = null;
    rules.forEach(function (r) {
      if (r.path !== path && ruleCovers(r.path, path)) {
        if (!best || r.path.length > best.path.length) best = r;
      }
    });
    return best;
  }
  function mergeSources(sources) {
    var map = {};
    var order = [];
    sources.forEach(function (s) {
      var key = s.path;
      if (!map[key]) {
        map[key] = { path: key, perm: s.perm, sources: [] };
        order.push(key);
      }
      if (s.perm === 'rw') map[key].perm = 'rw';
      if (s.source && map[key].sources.indexOf(s.source) < 0) map[key].sources.push(s.source);
    });
    return sortRules(order.map(function (k) { return map[k]; }));
  }
  function userEffective(ctx, user) {
    var isAdmin = (user.roleIds || []).some(function (id) {
      var r = roleById(ctx, id);
      return r && r.builtin === 'admin';
    });
    if (isAdmin) return { admin: true, rules: [] };
    var sources = [];
    (user.roleIds || []).forEach(function (id) {
      var r = roleById(ctx, id);
      if (!r) return;
      r.perms.forEach(function (p) { sources.push({ path: p.path, perm: p.perm, source: '角色「' + r.name + '」' }); });
    });
    (user.directPerms || []).forEach(function (p) { sources.push({ path: p.path, perm: p.perm, source: '个人附加' }); });
    return { admin: false, rules: mergeSources(sources) };
  }
  function evalDir(rules, target) {
    var best = null;
    rules.forEach(function (r) {
      if (ruleCovers(r.path, target)) {
        if (!best || r.path.length > best.path.length) best = r;
      }
    });
    if (!best) return null;
    return { rule: best, inherited: best.path !== target };
  }

  // ============================================================
  // 模型
  // ============================================================
  function roleById(ctx, id) {
    id = Number(id);
    for (var i = 0; i < ctx.roles.length; i++) if (ctx.roles[i].id === id) return ctx.roles[i];
    return null;
  }
  function userById(ctx, id) {
    id = Number(id);
    for (var i = 0; i < ctx.users.length; i++) if (ctx.users[i].id === id) return ctx.users[i];
    return null;
  }
  function roleMembers(ctx, roleId) {
    return ctx.users.filter(function (u) { return u.roleIds.indexOf(roleId) >= 0; });
  }
  function adminRoleId(ctx) {
    for (var i = 0; i < ctx.roles.length; i++) if (ctx.roles[i].builtin === 'admin') return ctx.roles[i].id;
    return null;
  }
  function loadData(ctx) {
    return Promise.all([
      api('/admin/roles'),
      api('/admin/users'),
      api('/me')
    ]).then(function (res) {
      var rawRoles = (res[0] && res[0].items) || [];
      var rawUsers = (res[1] && res[1].items) || [];
      var me = res[2] || {};
      ctx.roles = rawRoles.map(function (r, i) {
        var tone = r.builtin_key === 'admin' ? 'purple'
          : (r.builtin_key === 'member' ? 'slate' : TONES[(i + 1) % TONES.length]);
        return {
          id: r.id,
          name: r.name,
          desc: r.description || '',
          builtin: r.builtin_key || null,
          perms: (r.permissions || []).slice(),
          member_count: r.member_count || 0,
          tone: tone
        };
      });
      ctx.users = rawUsers.map(function (u) {
        return {
          id: u.id,
          name: u.username,
          roleIds: (u.roles || []).map(function (x) { return x.id; }),
          directPerms: (u.perms || []).slice(),
          is_admin: !!u.is_admin
        };
      });
      ctx.currentUser = { id: me.id, name: me.username || '' };
    });
  }

  // ============================================================
  // 展示片段
  // ============================================================
  function colorFor(name) {
    name = String(name || '');
    var h = 0;
    for (var i = 0; i < name.length; i++) h = (h * 31 + name.charCodeAt(i)) >>> 0;
    return AV_COLORS[h % AV_COLORS.length];
  }
  function avatarHTML(name, size, cls) {
    size = size || 26;
    return '<span class="avatar ' + (cls || '') + '" style="width:' + size + 'px;height:' + size +
      'px;background:' + colorFor(name) + ';font-size:' + Math.round(size * 0.42) + 'px">' +
      esc(String(name || '?').slice(0, 1)) + '</span>';
  }
  function permChip(p) {
    return '<span class="pchip ' + p.perm + '" title="' + esc(p.path + ' · ' + permLabel(p.perm)) + '">' +
      permLabel(p.perm) + ' <span class="pchip-p">' + esc(p.path) + '</span></span>';
  }
  function effectiveChipsHTML(eff, max) {
    if (eff.admin) return '<span class="pchip rw">' + icon('shield') + ' 全部目录 · 读写</span>';
    if (!eff.rules.length) return '<span class="pchip muted">无目录访问权限</span>';
    var shown = max ? eff.rules.slice(0, max) : eff.rules;
    var html = shown.map(function (r) {
      return '<span class="pchip ' + r.perm + '" title="' + esc(r.path + ' · ' + permLabel(r.perm) + ' · 来自 ' + r.sources.join('、')) + '">' +
        permLabel(r.perm) + ' <span class="pchip-p">' + esc(r.path) + '</span></span>';
    }).join('');
    if (max && eff.rules.length > max) {
      html += '<span class="pchip muted" title="' + esc(eff.rules.slice(max).map(function (r) { return r.path; }).join('\n')) + '">+' + (eff.rules.length - max) + '</span>';
    }
    return html;
  }
  function crumbsHTML(path) {
    if (path === '/') return '<span>根目录</span>';
    var segs = path.split('/').filter(Boolean);
    var out = '<span class="crumb-root">根目录</span>';
    segs.forEach(function (s) { out += ' <span class="sep">›</span> <span>' + esc(s) + '</span>'; });
    return out;
  }
  function previewSourcesHTML(ctx, userLike, eff) {
    if (eff.admin) {
      return '<div class="preview-sources"><b>系统管理员</b>：拥有全部目录的读写权限，并可进入管理后台。</div>';
    }
    var parts = [];
    (userLike.roleIds || []).forEach(function (id) {
      var r = roleById(ctx, id);
      if (!r || !r.perms.length) return;
      parts.push('<div><b>角色「' + esc(r.name) + '」</b>：' + sortRules(r.perms).map(function (p) {
        return '<span class="mono">' + esc(p.path) + '</span>（' + permLabel(p.perm) + '）';
      }).join('、') + '</div>');
    });
    if ((userLike.directPerms || []).length) {
      parts.push('<div><b>个人附加权限</b>：' + sortRules(userLike.directPerms).map(function (p) {
        return '<span class="mono">' + esc(p.path) + '</span>（' + permLabel(p.perm) + '）';
      }).join('、') + '</div>');
    }
    if (!parts.length) parts.push('<div class="muted">尚未分配任何有目录权限的角色，该用户将无法访问任何目录。</div>');
    return '<div class="preview-sources">' + parts.join('') + '</div>';
  }

  // ============================================================
  // Toast / Overlay（挂到独立 portal，卸载时一并清理）
  // ============================================================
  function toast(ctx, msg, iconName, isErr) {
    if (ctx.destroyed || !ctx.toastRoot) return;
    var el = document.createElement('div');
    el.className = 'toast' + (isErr ? ' err' : '');
    el.innerHTML = icon(isErr ? 'alert' : (iconName || 'check')) + '<span>' + esc(msg) + '</span>';
    ctx.toastRoot.appendChild(el);
    setTimeout(function () { if (el.parentNode) el.parentNode.removeChild(el); }, 2800);
  }
  function openOverlay(ctx, kind, opts) {
    var wrap = document.createElement('div');
    wrap.className = 'overlay ' + (kind === 'drawer' ? 'right' : 'center');
    var panelClass = kind === 'drawer' ? 'drawer' : 'modal';
    var width = opts.width || (kind === 'drawer' ? 600 : 560);
    wrap.innerHTML = '<div class="' + panelClass + '" style="width:' + width + 'px" role="dialog" aria-modal="true">' +
      '<div class="modal-head"><div style="min-width:0"><div class="modal-title">' + (opts.title || '') + '</div>' +
      (opts.subtitle ? '<div class="modal-sub">' + opts.subtitle + '</div>' : '') + '</div>' +
      '<button type="button" class="icon-btn" data-overlay-close title="关闭">' + icon('x') + '</button></div>' +
      '<div class="modal-body">' + (opts.body || '') + '</div>' +
      (opts.footer !== undefined ? '<div class="modal-foot">' + (opts.footer || '') + '</div>' : '') +
      '</div>';
    ctx.overlayRoot.appendChild(wrap);
    var handle = {
      wrap: wrap,
      panel: wrap.firstElementChild,
      body: wrap.querySelector('.modal-body'),
      foot: wrap.querySelector('.modal-foot'),
      close: function () { closeOverlay(ctx, handle); }
    };
    wrap.addEventListener('mousedown', function (e) { if (e.target === wrap) handle.close(); });
    var closeBtn = wrap.querySelector('[data-overlay-close]');
    if (closeBtn) closeBtn.addEventListener('click', handle.close);
    $$('[data-modal-cancel],[data-drawer-cancel]', wrap).forEach(function (b) {
      b.addEventListener('click', handle.close);
    });
    ctx.overlayStack.push(handle);
    return handle;
  }
  function openModal(ctx, opts) { return openOverlay(ctx, 'modal', opts); }
  function openDrawer(ctx, opts) { return openOverlay(ctx, 'drawer', opts); }
  function closeOverlay(ctx, handle) {
    if (handle.wrap && handle.wrap.parentNode) handle.wrap.parentNode.removeChild(handle.wrap);
    ctx.overlayStack = ctx.overlayStack.filter(function (h) { return h !== handle; });
  }
  function openConfirm(ctx, opts) {
    var modal = openModal(ctx, {
      title: opts.title,
      width: opts.width || 460,
      body: '<div class="confirm-body">' + opts.html + '</div>',
      footer: '<button type="button" class="btn ghost" data-modal-cancel>' + esc(opts.cancelText || '取消') + '</button>' +
        '<button type="button" class="btn ' + (opts.danger ? 'solid-danger' : 'primary') + '" data-confirm-ok>' + esc(opts.confirmText || '确定') + '</button>'
    });
    modal.confirmBtn = modal.panel.querySelector('[data-confirm-ok]');
    return modal;
  }

  // ============================================================
  // 目录懒加载缓存（/admin/dirs?path=）
  // ============================================================
  function dirEntry(ctx, path) {
    if (!ctx.dirCache[path]) {
      ctx.dirCache[path] = { loaded: false, loading: false, promise: null, children: null, error: null, name: null, has_children: false };
    }
    return ctx.dirCache[path];
  }
  function loadDir(ctx, path) {
    var e = dirEntry(ctx, path);
    if (e.loaded) return Promise.resolve(e);
    if (e.promise) return e.promise;
    e.loading = true;
    e.error = null;
    e.promise = api('/admin/dirs?path=' + encodeURIComponent(path)).then(function (res) {
      e.loaded = true;
      e.loading = false;
      e.promise = null;
      e.name = res.name || (path === '/' ? '根目录（全部文件）' : path.split('/').pop());
      e.children = res.children || [];
      e.has_children = !!res.has_children;
      return e;
    }).catch(function (err) {
      e.loading = false;
      e.promise = null;
      e.error = apiErrText(err);
      e.status = err && err.status;
      throw err;
    });
    return e.promise;
  }
  function collectLoadedDirs(ctx) {
    var out = [];
    (function walk(path, depth) {
      var e = ctx.dirCache[path];
      if (!e || !e.loaded) return;
      (e.children || []).forEach(function (ch) {
        out.push({ path: ch.path, name: ch.name, depth: depth, has_children: !!ch.has_children });
        walk(ch.path, depth + 1);
      });
    })('/', 0);
    return out;
  }
  function dirOptionsHTML(ctx, extraPaths) {
    var list = collectLoadedDirs(ctx);
    var seen = {};
    list.forEach(function (d) { seen[d.path] = 1; });
    (extraPaths || []).forEach(function (p) {
      if (!p || p === '/' || seen[p]) return;
      seen[p] = 1;
      var segs = p.split('/').filter(Boolean);
      list.push({ path: p, name: segs[segs.length - 1], depth: Math.max(0, segs.length - 1) });
    });
    list.sort(function (a, b) { return a.path.localeCompare(b.path); });
    var html = '<option value="/">根目录（全部文件）</option>';
    list.forEach(function (d) {
      var indent = new Array(Math.max(1, d.depth + 1)).join('\u3000');
      html += '<option value="' + esc(d.path) + '">' + esc(indent + '└ ' + d.name) + '　' + esc(d.path) + '</option>';
    });
    return html;
  }

  // ============================================================
  // 目录选择器（「添加目录」弹窗）
  // ============================================================
  function openDirPicker(ctx, existingRules, onConfirm) {
    var existing = {};
    existingRules.forEach(function (r) { existing[r.path] = r.perm; });
    var selection = [];
    var perm = 'ro';
    var query = '';
    var expanded = ['/'];

    function isExpanded(p) { return expanded.indexOf(p) >= 0; }
    function isSelected(p) { return selection.indexOf(p) >= 0; }
    function toggleSelect(p) {
      var i = selection.indexOf(p);
      if (i >= 0) selection.splice(i, 1); else selection.push(p);
    }

    var modal = openModal(ctx, {
      title: '添加目录',
      subtitle: '从服务器目录中勾选要授权的目录，可一次选择多个；所选目录的权限对其子目录默认生效。',
      width: 804,
      body: '<div class="picker-layout">' +
          '<div class="picker-tree-col">' +
            '<div class="picker-search">' + icon('search') + '<input class="input" id="dirSearch" placeholder="搜索已加载的目录名称" autocomplete="off"></div>' +
            '<div class="picker-tree" id="pickerTree"></div>' +
          '</div>' +
          '<div class="picker-side">' +
            '<div class="picker-side-head"><span>已选目录</span><span class="muted" id="selCount">0 个</span></div>' +
            '<div class="picker-selected" id="pickerSelected"></div>' +
            '<div class="picker-side-foot">' +
              '<div class="seg" id="pickerPermSeg">' +
                '<button type="button" class="seg-btn" data-perm="ro">' + icon('eye') + ' 只读</button>' +
                '<button type="button" class="seg-btn" data-perm="rw">' + icon('edit') + ' 读写</button>' +
              '</div>' +
              '<div class="seg-desc" id="permDesc"></div>' +
            '</div>' +
          '</div>' +
        '</div>',
      footer: '<span class="picker-foot-info" id="pickerFootInfo"></span>' +
        '<button type="button" class="btn ghost" data-modal-cancel>取消</button>' +
        '<button type="button" class="btn primary" id="pickerAdd" disabled>添加目录</button>'
    });

    var treeEl = $('#pickerTree', modal.body);
    var selectedEl = $('#pickerSelected', modal.body);
    var addBtn = $('#pickerAdd', modal.panel);
    var footInfo = $('#pickerFootInfo', modal.panel);
    var selCount = $('#selCount', modal.body);
    var permDesc = $('#permDesc', modal.body);

    function alive() { return !ctx.destroyed && document.body.contains(modal.wrap); }

    function treeRowHTML(node, depth, flat) {
      var cache = dirEntry(ctx, node.path);
      var loaded = cache.loaded;
      var hasChildren = loaded ? !!(cache.children && cache.children.length) : !!node.has_children;
      if (node.path === '/') hasChildren = cache.loaded ? !!(cache.children && cache.children.length) : true;
      var exp = isExpanded(node.path);
      var sel = isSelected(node.path);
      var existingRule = existing[node.path];
      return '<div class="tree-row' + (sel ? ' selected' : '') + '" style="padding-left:' + (6 + (flat ? 0 : depth) * 18) + 'px" data-path="' + esc(node.path) + '">' +
        (flat ? '' : '<button type="button" class="tree-expand' + (hasChildren ? '' : ' empty') + '" data-expand="' + esc(node.path) + '">' + icon(exp ? 'chevron-down' : 'chevron-right') + '</button>') +
        '<input type="checkbox" class="tree-check" ' + (sel ? 'checked' : '') + ' tabindex="-1">' +
        icon(exp && hasChildren ? 'folder-open' : 'folder', 'tree-ic') +
        '<span class="tree-name">' + esc(node.name) + '</span>' +
        (existingRule ? '<span class="tree-badge">已授权·' + permLabel(existingRule) + '</span>' : '') +
        '</div>';
    }

    function renderNode(node, depth) {
      var cache = dirEntry(ctx, node.path);
      var exp = isExpanded(node.path);
      var html = treeRowHTML(node, depth, false);
      if (!exp) return html;
      var pad = 'padding-left:' + (30 + depth * 18) + 'px';
      if (!cache.loaded) {
        if (cache.error) {
          html += '<div class="tree-error" style="' + pad + '">加载失败：' + esc(cache.error) + '</div>';
        } else {
          if (!cache.loading) {
            loadDir(ctx, node.path).then(afterLoad).catch(afterLoad);
          }
          html += '<div class="tree-loading" style="' + pad + '">加载中…</div>';
        }
      } else if (!cache.children.length) {
        html += '<div class="tree-empty" style="' + pad + '">没有子目录</div>';
      } else {
        html += cache.children.map(function (ch) { return renderNode(ch, depth + 1); }).join('');
      }
      return html;
    }

    function renderTree() {
      if (!alive()) return;
      var q = query.trim().toLowerCase();
      if (q) {
        var loaded = collectLoadedDirs(ctx);
        var matches = loaded.filter(function (d) {
          return d.name.toLowerCase().indexOf(q) >= 0 || d.path.toLowerCase().indexOf(q) >= 0;
        });
        treeEl.innerHTML = matches.length ? matches.map(function (d) {
          return treeRowHTML({ path: d.path, name: d.name, has_children: d.has_children }, 0, true);
        }).join('') : '<div class="tree-nomatch">未找到包含「' + esc(query.trim()) + '」的目录<br><span class="muted">（搜索范围为已展开加载的目录）</span></div>';
        return;
      }
      var root = dirEntry(ctx, '/');
      if (!root.loaded) {
        if (root.error) {
          treeEl.innerHTML = '<div class="tree-error">加载目录失败：' + esc(root.error) + ' <button type="button" class="inline-link" data-retry-root>重试</button></div>';
          return;
        }
        if (!root.loading) loadDir(ctx, '/').then(afterLoad).catch(afterLoad);
        treeEl.innerHTML = '<div class="tree-loading">正在加载目录…</div>';
        return;
      }
      treeEl.innerHTML = renderNode({ path: '/', name: root.name || '根目录（全部文件）', has_children: true }, 0);
    }
    var loadTimer = null;
    function afterLoad() {
      if (!alive()) return;
      if (loadTimer) clearTimeout(loadTimer);
      loadTimer = setTimeout(function () { if (alive()) { renderTree(); renderSelected(); } }, 0);
    }

    function renderSelected() {
      if (!alive()) return;
      var arr = selection.slice().sort();
      selCount.textContent = arr.length + ' 个';
      if (!arr.length) {
        selectedEl.innerHTML = '<div class="sel-empty">' + icon('folder') + '<div>在左侧勾选需要授权的目录<br>可一次选择多个目录</div></div>';
      } else {
        selectedEl.innerHTML = arr.map(function (p) {
          var isExisting = !!existing[p];
          return '<div class="sel-row">' + icon('folder', 'tree-ic') + '<span title="' + esc(p) + '">' + esc(p) + '</span>' +
            (isExisting ? '<span class="tree-badge">更新</span>' : '') +
            '<button type="button" class="icon-btn" data-unselect="' + esc(p) + '" title="移除">' + icon('x') + '</button></div>';
        }).join('');
      }
      addBtn.disabled = arr.length === 0;
      addBtn.textContent = arr.length ? '添加 ' + arr.length + ' 个目录' : '添加目录';
      var updates = arr.filter(function (p) { return existing[p]; }).length;
      footInfo.textContent = arr.length ? ('将以「' + permLabel(perm) + '」添加 ' + arr.length + ' 个目录' + (updates ? '（其中 ' + updates + ' 个已有规则将被更新）' : '')) : '';
      $$('.seg-btn', modal.body.querySelector('#pickerPermSeg')).forEach(function (b) {
        b.classList.toggle('on', b.getAttribute('data-perm') === perm);
      });
      permDesc.textContent = perm === 'ro'
        ? '只读：可浏览、下载、预览文件；不能上传、修改或删除。'
        : '读写：可浏览、下载、上传、修改、删除与重命名，含子目录继承。';
    }

    modal.body.addEventListener('click', function (e) {
      var retry = e.target.closest('[data-retry-root]');
      if (retry) {
        var r = dirEntry(ctx, '/');
        r.error = null;
        r.loading = false;
        renderTree();
        return;
      }
      var expandBtn = e.target.closest('[data-expand]');
      if (expandBtn) {
        var p = expandBtn.getAttribute('data-expand');
        var i = expanded.indexOf(p);
        if (i >= 0) {
          expanded.splice(i, 1);
        } else {
          expanded.push(p);
          var ce = dirEntry(ctx, p);
          if (ce.error) { ce.error = null; }
        }
        renderTree();
        return;
      }
      var unsel = e.target.closest('[data-unselect]');
      if (unsel) {
        toggleSelect(unsel.getAttribute('data-unselect'));
        renderTree();
        renderSelected();
        return;
      }
      var permBtn = e.target.closest('[data-perm]');
      if (permBtn) {
        perm = permBtn.getAttribute('data-perm');
        renderSelected();
        return;
      }
      var row = e.target.closest('.tree-row');
      if (row) {
        toggleSelect(row.getAttribute('data-path'));
        renderTree();
        renderSelected();
      }
    });
    var searchInput = modal.body.querySelector('#dirSearch');
    searchInput.addEventListener('input', function () {
      query = searchInput.value;
      renderTree();
    });
    addBtn.addEventListener('click', function () {
      var picked = selection.slice().sort();
      var chosenPerm = perm;
      modal.close();
      onConfirm(picked, chosenPerm);
    });

    renderTree();
    renderSelected();
  }

  // ============================================================
  // 目录权限编辑器（角色权限 / 个人附加权限共用）
  // ============================================================
  function mountPermEditor(ctx, host, initialRules, opts) {
    opts = opts || {};
    var rules = sortRules(clone(initialRules || []));
    var manualOpen = false;
    var manualVal = '';
    var manualPerm = 'ro';
    var manualErr = '';
    var manualSeq = 0;
    var onChange = opts.onChange || function () {};

    function emit() { onChange(sortRules(clone(rules))); }

    function hintsFor(r) {
      var parts = [];
      parts.push(r.perm === 'rw' ? '含子目录：可浏览、上传、修改与删除' : '含子目录：可浏览与下载，不可修改');
      var anc = ancestorRule(rules, r.path);
      if (anc) {
        if (anc.perm !== r.perm) {
          parts.push('<span class="hint-tag override">' + icon('info') + ' 子路径优先，覆盖 ' + esc(anc.path) + '（' + permLabel(anc.perm) + '）</span>');
        } else {
          parts.push('<span class="hint-tag">' + icon('info') + ' 与上级 ' + esc(anc.path) + ' 权限相同</span>');
        }
      } else if (r.path !== '/') {
        parts.push('<span class="hint-tag">' + icon('info') + ' 仅该目录及其子目录，上级目录仅作索引入口</span>');
      }
      return parts.join('');
    }

    function draw(focusManual) {
      var rows = rules.map(function (r, i) {
        return '<div class="perm-row" data-idx="' + i + '">' +
          '<span class="perm-folder">' + icon('folder') + '</span>' +
          '<div class="perm-path-wrap">' +
            '<div class="perm-path" title="' + esc(r.path) + '">' + crumbsHTML(r.path) + '</div>' +
            '<div class="perm-hints">' + hintsFor(r) + '</div>' +
          '</div>' +
          '<div class="seg" role="group" aria-label="权限级别">' +
            '<button type="button" class="seg-btn' + (r.perm === 'ro' ? ' on ro' : '') + '" data-act="perm" data-i="' + i + '" data-v="ro">' + icon('eye') + ' 只读</button>' +
            '<button type="button" class="seg-btn' + (r.perm === 'rw' ? ' on' : '') + '" data-act="perm" data-i="' + i + '" data-v="rw">' + icon('edit') + ' 读写</button>' +
          '</div>' +
          '<button type="button" class="icon-btn danger" data-act="remove" data-i="' + i + '" title="移除该目录权限">' + icon('x') + '</button>' +
        '</div>';
      }).join('');

      var empty = '<div class="empty-rules">' + icon('folder') + '<div><b>尚未添加任何目录权限</b><br>成员将无法访问任何目录，点击下方「添加目录」从服务器目录中选择。</div></div>';

      var manual = '';
      if (manualOpen) {
        manual = '<div class="manual-box">' +
          '<div class="manual-row">' +
            '<input class="input" id="manualPathInput" placeholder="输入目录路径，例如 /财务部/2025年度" value="' + esc(manualVal) + '" autocomplete="off">' +
            '<div class="seg">' +
              '<button type="button" class="seg-btn' + (manualPerm === 'ro' ? ' on ro' : '') + '" data-mact="mperm" data-v="ro">' + icon('eye') + ' 只读</button>' +
              '<button type="button" class="seg-btn' + (manualPerm === 'rw' ? ' on' : '') + '" data-mact="mperm" data-v="rw">' + icon('edit') + ' 读写</button>' +
            '</div>' +
            '<button type="button" class="btn primary" data-mact="add">添加</button>' +
            '<button type="button" class="btn ghost" data-mact="close">取消</button>' +
          '</div>' +
          (manualErr ? '<div class="field-error" id="manualErrBox">' + icon('alert') + '<span>' + esc(manualErr) + '</span></div>' : '<div class="field-hint">手动输入适合目录尚未创建、或批量粘贴路径的场景；仍会校验格式、重复与目录是否存在。</div>') +
        '</div>';
      }

      host.innerHTML = '<div class="perm-editor">' +
        (rules.length ? rows : empty) +
        '<div class="perm-editor-actions">' +
          '<button type="button" class="btn tonal sm" data-act="pick">' + icon('plus') + ' 添加目录</button>' +
          (opts.allowManual ? '<button type="button" class="btn ghost sm" data-act="manual">' + icon('edit') + ' 手动输入路径</button>' : '') +
        '</div>' +
        manual +
      '</div>';

      bind();
      if (focusManual) {
        var inp = host.querySelector('#manualPathInput');
        if (inp) {
          inp.value = manualVal;
          inp.focus();
          inp.setSelectionRange(inp.value.length, inp.value.length);
        }
      }
    }

    function addRules(paths, perm) {
      paths.forEach(function (p) {
        var found = null;
        rules.forEach(function (r) { if (r.path === p) found = r; });
        if (found) found.perm = perm; else rules.push({ path: p, perm: perm });
      });
      rules = sortRules(rules);
      manualErr = '';
      draw(true);
      emit();
    }

    function submitManual() {
      manualErr = '';
      var raw = String(manualVal || '').trim();
      function fail(msg) { manualErr = msg; draw(true); }
      if (!raw) return fail('请输入目录路径');
      if (raw.charAt(0) !== '/') return fail('路径需以 / 开头，例如 /财务部/2025年度');
      if (/[:@,]/.test(raw)) return fail('路径不能包含 : @ , 等字符');
      var segs = raw.split('/').filter(function (s) { return s !== ''; });
      if (segs.some(function (s) { return s === '.' || s === '..'; })) return fail('路径不能包含 . 或 ..');
      var path = '/' + segs.join('/');
      if (rules.some(function (r) { return r.path === path; })) return fail('该目录已在权限列表中，可直接修改其权限级别');
      var token = ++manualSeq;
      var check;
      if (path === '/') {
        check = Promise.resolve(true);
      } else {
        check = loadDir(ctx, path).then(function () { return true; }).catch(function (err) {
          if (err && err.status === 404) return false;
          throw err;
        });
      }
      check.then(function (exists) {
        if (ctx.destroyed || token !== manualSeq || !document.body.contains(host)) return;
        if (!exists) {
          return fail('目录不存在：' + path + '。请检查拼写，或使用「添加目录」从目录树选择');
        }
        manualErr = '';
        manualVal = '';
        addRules([path], manualPerm);
      }).catch(function (err) {
        if (ctx.destroyed || token !== manualSeq || !document.body.contains(host)) return;
        fail('校验目录失败：' + apiErrText(err));
      });
    }

    function bind() {
      $$('[data-act]', host).forEach(function (btn) {
        btn.addEventListener('click', function () {
          var act = btn.getAttribute('data-act');
          if (act === 'perm') {
            var i = parseInt(btn.getAttribute('data-i'), 10);
            rules[i].perm = btn.getAttribute('data-v');
            draw();
            emit();
          } else if (act === 'remove') {
            var ri = parseInt(btn.getAttribute('data-i'), 10);
            rules.splice(ri, 1);
            draw();
            emit();
          } else if (act === 'pick') {
            openDirPicker(ctx, rules, function (paths, perm) { addRules(paths, perm); });
          } else if (act === 'manual') {
            manualOpen = true;
            manualErr = '';
            draw(true);
          }
        });
      });
      var inp = host.querySelector('#manualPathInput');
      if (inp) {
        inp.addEventListener('input', function () { manualVal = inp.value; });
        inp.addEventListener('keydown', function (e) {
          if (e.key === 'Enter') { e.preventDefault(); submitManual(); }
        });
      }
      $$('[data-mact]', host).forEach(function (btn) {
        btn.addEventListener('click', function () {
          var mact = btn.getAttribute('data-mact');
          if (mact === 'mperm') { manualPerm = btn.getAttribute('data-v'); draw(true); }
          else if (mact === 'add') { submitManual(); }
          else if (mact === 'close') { manualOpen = false; manualErr = ''; manualSeq++; draw(); }
        });
      });
    }

    draw();
  }

  // ============================================================
  // 目录测试器（有效权限预览内）
  // ============================================================
  function renderTester(eff, selectEl, resultEl) {
    var path = selectEl.value || '/';
    var html;
    if (eff.admin) {
      html = '<span class="access-badge rw">' + icon('lock') + ' 可读写</span><span>系统管理员角色拥有全部目录的读写权限</span>';
    } else {
      var hit = evalDir(eff.rules, path);
      if (!hit) {
        html = '<span class="access-badge none">不可访问</span><span class="muted">未命中任何权限规则，该目录对此用户不可见</span>';
      } else {
        html = '<span class="access-badge ' + hit.rule.perm + '">' + (hit.rule.perm === 'rw' ? '可读写' : '只读') + '</span>' +
          '<span>命中规则 <code>' + esc(hit.rule.path) + '</code>（' + esc(hit.rule.sources.join('、')) + '）' + (hit.inherited ? '，子目录继承' : '，精确匹配') + '</span>';
      }
    }
    resultEl.innerHTML = html;
  }
  function testerHTML() {
    return '<div class="tester">' +
        '<span class="tester-label">' + icon('search') + ' 验证目录权限</span>' +
        '<select class="input" aria-label="验证目录">' + '</select>' +
      '</div>' +
      '<div class="tester-result"></div>';
  }
  function setupTester(ctx, host, eff, extraPaths) {
    var sel = host.querySelector('.tester select');
    var res = host.querySelector('.tester-result');
    if (!sel || !res) return;
    var preferred = (eff && !eff.admin && eff.rules.length) ? eff.rules[0].path : '/';
    function fill() {
      var prev = sel.value;
      sel.innerHTML = dirOptionsHTML(ctx, extraPaths);
      var has = function (v) {
        return Array.prototype.some.call(sel.options, function (o) { return o.value === v; });
      };
      if (prev && has(prev)) sel.value = prev;
      else if (has(preferred)) sel.value = preferred;
      else sel.value = '/';
    }
    fill();
    renderTester(eff, sel, res);
    sel.addEventListener('change', function () { renderTester(eff, sel, res); });

    // 加载根目录与规则路径的父目录，丰富可测试目录集合
    var targets = ['/'];
    (extraPaths || []).forEach(function (p) {
      var par = parentOf(p);
      if (targets.indexOf(par) < 0) targets.push(par);
    });
    var pending = 0;
    var changed = false;
    function done() {
      pending--;
      changed = true;
      if (pending <= 0 && !ctx.destroyed && document.body.contains(sel)) {
        fill();
        renderTester(eff, sel, res);
      }
    }
    targets.forEach(function (p) {
      var e = ctx.dirCache[p];
      if (!e || !e.loaded) {
        pending++;
        loadDir(ctx, p).then(done).catch(done);
      }
    });
  }

  // ============================================================
  // 角色与权限页
  // ============================================================
  function renderRoles(ctx) {
    var host = ctx.host;
    ctx.userQuery = ctx.userQuery || '';
    var totalCustom = ctx.roles.filter(function (r) { return !r.builtin; }).length;
    var totalRules = ctx.roles.reduce(function (n, r) { return n + r.perms.length; }, 0);
    var adminRole = roleById(ctx, adminRoleId(ctx));

    host.innerHTML = SPRITE +
      '<div class="view-actions">' +
        '<button type="button" class="btn ghost" id="btnRefreshRoles">' + icon('refresh') + ' 刷新</button>' +
        '<button type="button" class="btn primary" id="btnNewRole">' + icon('plus') + ' 新建角色</button>' +
      '</div>' +
      '<div class="notice">' + icon('info') +
        '<div><b>权限如何生效：</b>子目录默认继承上级目录的权限；为子目录单独设置的规则更具体，将优先于上级规则（可扩大或收紧）。用户拥有多个角色时，权限取并集，同一目录同时存在只读与读写时取读写。修改保存后立即生效，无需重新登录。</div>' +
      '</div>' +
      '<div class="role-grid">' + ctx.roles.map(function (r) { return roleCardHTML(ctx, r); }).join('') +
        '<button type="button" class="role-card role-card-new" id="cardNewRole">' + icon('plus') + '<span>新建角色</span></button>' +
      '</div>' +
      '<div class="toolbar-meta" style="margin-top:12px;text-align:left">共 ' + ctx.roles.length + ' 个角色（' + totalCustom + ' 个自定义）· ' + totalRules + ' 条目录权限规则 · ' + ctx.users.length + ' 位用户' +
      (adminRole ? '' : '') + '</div>';

    $('#btnNewRole', host).addEventListener('click', function () { openRoleEditor(ctx, null); });
    $('#cardNewRole', host).addEventListener('click', function () { openRoleEditor(ctx, null); });
    $('#btnRefreshRoles', host).addEventListener('click', function () {
      loadData(ctx).then(function () {
        if (ctx.destroyed) return;
        renderRoles(ctx);
        toast(ctx, '已刷新角色与权限数据');
      }).catch(function (err) {
        if (!ctx.destroyed) toast(ctx, '刷新失败：' + apiErrText(err), 'alert', true);
      });
    });

    $$('.role-card[data-role]', host).forEach(function (card) {
      var roleId = parseInt(card.getAttribute('data-role'), 10);
      card.addEventListener('click', function (e) {
        var btn = e.target.closest('[data-act]');
        if (!btn) return;
        var act = btn.getAttribute('data-act');
        var role = roleById(ctx, roleId);
        if (!role) return;
        if (act === 'edit') openRoleEditor(ctx, role);
        else if (act === 'members') openRoleMembers(ctx, role);
        else if (act === 'copy') copyRole(ctx, role);
        else if (act === 'delete') deleteRole(ctx, role);
      });
    });
  }

  function roleCardHTML(ctx, role) {
    var members = roleMembers(ctx, role.id);
    var isAdmin = role.builtin === 'admin';
    var permsHTML;
    if (isAdmin) {
      permsHTML = '<div class="perm-chips"><span class="pchip rw">' + icon('shield') + ' 全部目录 <span class="pchip-p">/</span> · 读写</span><span class="pchip muted">管理后台全部功能</span></div>';
    } else if (role.perms.length) {
      permsHTML = '<div class="perm-chips">' + sortRules(role.perms).map(function (p) { return permChip(p); }).join('') + '</div>';
    } else {
      permsHTML = '<div class="perm-empty">尚未配置目录权限 — 成员无法访问任何目录</div>';
    }
    var stack = members.slice(0, 5).map(function (u) { return avatarHTML(u.name, 24); }).join('');
    if (members.length > 5) stack += '<span class="avatar more" style="width:24px;height:24px;font-size:10px">+' + (members.length - 5) + '</span>';

    var foot = '';
    if (isAdmin) {
      foot = '<button type="button" class="btn ghost sm" data-act="members">' + icon('users') + ' 管理成员</button>';
    } else {
      foot = '<button type="button" class="btn tonal sm" data-act="edit">' + icon('edit') + ' 编辑权限</button>' +
        '<button type="button" class="btn ghost sm" data-act="members">' + icon('users') + ' 成员</button>' +
        (role.builtin ? '' : '<button type="button" class="btn ghost sm" data-act="copy">' + icon('copy') + ' 复制</button><button type="button" class="btn ghost sm danger" data-act="delete">' + icon('trash') + ' 删除</button>');
    }

    return '<div class="role-card' + (isAdmin ? ' admin-card' : '') + '" data-role="' + esc(role.id) + '">' +
      '<div class="role-top">' +
        '<div class="role-icon tone-' + role.tone + '">' + icon(isAdmin ? 'shield' : 'users') + '</div>' +
        '<div class="role-info">' +
          '<div class="role-name">' + esc(role.name) + (role.builtin ? ' <span class="badge sys">系统角色</span>' : '') + '</div>' +
          '<div class="role-desc">' + esc(role.desc || '暂无描述') + '</div>' +
        '</div>' +
      '</div>' +
      '<div>' +
        '<div class="sec-label">目录权限' + (isAdmin || !role.perms.length ? '' : '<span class="count">' + role.perms.length + ' 项</span>') + '</div>' +
        permsHTML +
      '</div>' +
      '<div class="role-members">' +
        '<div class="avatar-stack">' + stack + '</div>' +
        '<span class="member-count">' + members.length + ' 位成员</span>' +
        '<button type="button" class="link-btn" data-act="members">管理成员</button>' +
      '</div>' +
      '<div class="role-foot">' + foot + '</div>' +
    '</div>';
  }

  // ---------- 新建 / 编辑角色抽屉 ----------
  function openRoleEditor(ctx, role) {
    var isNew = !role;
    var draft = {
      id: isNew ? null : role.id,
      name: isNew ? '' : role.name,
      desc: isNew ? '' : (role.desc || ''),
      builtin: isNew ? null : role.builtin,
      perms: isNew ? [] : clone(role.perms)
    };
    var isSystem = !!draft.builtin;
    var memberCount = isNew ? 0 : roleMembers(ctx, role.id).length;
    var initialSnap = '';

    var drawer = openDrawer(ctx, {
      title: isNew ? '新建角色' : '编辑角色',
      subtitle: isNew
        ? '为角色命名并配置目录权限，创建后即可分配给成员。'
        : '配置「' + esc(draft.name) + '」的目录权限与说明，保存后对 ' + memberCount + ' 位成员立即生效。',
      width: 600,
      body:
        '<section class="form-section">' +
          '<label class="field">' +
            '<span class="field-label">角色名称</span>' +
            '<input class="input" id="roleName" maxlength="20" placeholder="例如：财务部、项目经理、只读访客" value="' + esc(draft.name) + '"' + (isSystem ? ' readonly' : '') + ' autocomplete="off">' +
            '<div class="field-error" id="roleNameErr" style="display:none"></div>' +
          '</label>' +
          (isSystem ? '<div class="field-hint" style="margin-top:-8px;margin-bottom:12px">系统角色不可重命名或删除' + (draft.builtin === 'admin' ? '；其权限固定为全部目录读写' : '；目录权限可由管理员调整') + '。</div>' : '') +
          '<label class="field" style="margin-bottom:0">' +
            '<span class="field-label">角色描述 <em>选填</em></span>' +
            '<input class="input" id="roleDesc" maxlength="60" placeholder="一句话说明这个角色适用于哪些成员" value="' + esc(draft.desc) + '" autocomplete="off">' +
          '</label>' +
        '</section>' +
        '<section class="form-section">' +
          '<div class="sec-head">' +
            '<div class="sec-title">目录权限</div>' +
            '<div class="sec-desc">勾选目录并选择只读或读写；未配置的目录对该角色不可访问。子目录默认继承上级规则，单独设置的子目录规则优先。</div>' +
          '</div>' +
          '<div id="permHost"></div>' +
        '</section>',
      footer: '<span class="foot-status" id="roleDirty"></span>' +
        '<button type="button" class="btn ghost" data-drawer-cancel>取消</button>' +
        '<button type="button" class="btn primary" id="roleSave">' + (isNew ? '创建角色' : '保存') + '</button>'
    });

    var nameInput = $('#roleName', drawer.body);
    var descInput = $('#roleDesc', drawer.body);
    var dirtyEl = $('#roleDirty', drawer.panel);
    var errEl = $('#roleNameErr', drawer.body);
    var saveBtn = $('#roleSave', drawer.panel);

    function snap() {
      return JSON.stringify({ n: nameInput.value.trim(), d: descInput.value.trim(), p: sortRules(draft.perms) });
    }
    initialSnap = snap();
    function updateDirty() {
      dirtyEl.innerHTML = snap() !== initialSnap ? '<span class="dot"></span> 有未保存的修改' : '';
    }

    mountPermEditor(ctx, $('#permHost', drawer.body), draft.perms, {
      allowManual: true,
      onChange: function (rules) {
        draft.perms = rules;
        updateDirty();
      }
    });

    nameInput.addEventListener('input', function () { setErr(errEl, ''); updateDirty(); });
    descInput.addEventListener('input', updateDirty);

    saveBtn.addEventListener('click', function () {
      var name = nameInput.value.trim();
      var nameLen = Array.from(name).length;
      if (!name) { setErr(errEl, '请输入角色名称'); nameInput.focus(); return; }
      if (nameLen < 2) { setErr(errEl, '角色名称至少 2 个字符'); nameInput.focus(); return; }
      if (nameLen > 20) { setErr(errEl, '角色名称不能超过 20 个字符'); nameInput.focus(); return; }
      var dup = ctx.roles.some(function (r) {
        return (!isNew ? r.id !== draft.id : true) && r.name.toLowerCase() === name.toLowerCase();
      });
      if (dup) { setErr(errEl, '已存在同名角色「' + name + '」，请换一个名称'); nameInput.focus(); return; }
      setErr(errEl, '');
      draft.name = name;
      draft.desc = descInput.value.trim();
      var payload = { name: draft.name, description: draft.desc, permissions: sortRules(clone(draft.perms)) };
      saveBtn.disabled = true;
      var req = isNew
        ? api('/admin/roles', { method: 'POST', body: payload })
        : api('/admin/roles/' + encodeURIComponent(draft.id), { method: 'PUT', body: payload });
      req.then(function () {
        drawer.close();
        return loadData(ctx).then(function () {
          if (ctx.destroyed) return;
          renderRoles(ctx);
          toast(ctx, isNew
            ? '已创建角色「' + draft.name + '」，现在可以为其分配成员'
            : '已保存，' + memberCount + ' 位成员将立即应用新权限');
        });
      }).catch(function (err) {
        if (ctx.destroyed) return;
        saveBtn.disabled = false;
        if (err && err.status) setErr(errEl, apiErrText(err));
        else toast(ctx, '保存失败：' + apiErrText(err), 'alert', true);
      });
    });
  }

  // ---------- 复制 / 删除角色 ----------
  function copyRole(ctx, role) {
    api('/admin/roles/' + encodeURIComponent(role.id) + '/copy', { method: 'POST', body: {} }).then(function (created) {
      return loadData(ctx).then(function () {
        if (ctx.destroyed) return;
        renderRoles(ctx);
        toast(ctx, '已复制为「' + created.name + '」，可继续编辑权限');
      });
    }).catch(function (err) {
      if (!ctx.destroyed) toast(ctx, '复制失败：' + apiErrText(err), 'alert', true);
    });
  }

  function deleteRole(ctx, role) {
    var members = roleMembers(ctx, role.id);
    var names = members.map(function (u) { return u.name; });
    var sole = members.filter(function (u) {
      return u.roleIds.filter(function (id) { return id !== role.id; }).length === 0;
    });
    var soleNames = sole.map(function (u) { return u.name; });
    var html = '确定删除角色「<b>' + esc(role.name) + '</b>」吗？';
    if (members.length) {
      html += '<br>该角色当前有 <b>' + members.length + ' 位成员</b>（' + esc(names.join('、')) + '）。删除后，他们将失去该角色带来的目录权限';
      if (sole.length) html += '；其中 <b>' + esc(soleNames.join('、')) + '</b> 仅属于该角色，将自动转为「普通成员」角色';
      html += '。';
    } else {
      html += '<br>该角色当前没有成员。';
    }
    html += '<br><span class="confirm-strong">此操作不可撤销。</span>';
    var modal = openConfirm(ctx, { title: '删除角色', html: html, confirmText: '删除角色', danger: true });
    modal.confirmBtn.addEventListener('click', function () {
      modal.confirmBtn.disabled = true;
      api('/admin/roles/' + encodeURIComponent(role.id), { method: 'DELETE' }).then(function (res) {
        modal.close();
        var moved = (res && res.moved_to_member) || [];
        return loadData(ctx).then(function () {
          if (ctx.destroyed) return;
          renderRoles(ctx);
          toast(ctx, '已删除角色「' + role.name + '」' + (moved.length ? '，' + moved.join('、') + ' 已转入普通成员' : ''));
        });
      }).catch(function (err) {
        modal.confirmBtn.disabled = false;
        if (!ctx.destroyed) toast(ctx, '删除失败：' + apiErrText(err), 'alert', true);
      });
    });
  }

  // ---------- 角色成员管理 ----------
  function openRoleMembers(ctx, role) {
    var members = roleMembers(ctx, role.id).map(function (u) { return u.id; });
    var qAvail = '';
    var qMember = '';
    var isAdminRole = role.builtin === 'admin';
    var modal = openModal(ctx, {
      title: '管理成员 · ' + esc(role.name),
      subtitle: isAdminRole
        ? '系统管理员拥有全部目录读写权限与管理后台权限，至少保留一名管理员。点击用户即可调整。'
        : '点击用户可在「可选用户」与「当前成员」之间移动；保存后成员权限立即更新。',
      width: 688,
      body: '<div class="member-cols">' +
          '<div class="member-col">' +
            '<div class="member-col-head"><span>可选用户</span><span class="muted" id="availCount"></span></div>' +
            '<div class="search-box">' + icon('search') + '<input class="input" id="qAvail" placeholder="搜索用户名" autocomplete="off"></div>' +
            '<div class="member-list" id="availList"></div>' +
          '</div>' +
          '<div class="member-col">' +
            '<div class="member-col-head"><span>当前成员</span><span class="muted" id="memberCount"></span></div>' +
            '<div class="search-box">' + icon('search') + '<input class="input" id="qMember" placeholder="搜索成员" autocomplete="off"></div>' +
            '<div class="member-list" id="memberList"></div>' +
          '</div>' +
        '</div>',
      footer: '<span class="foot-status" id="membersErr"></span>' +
        '<button type="button" class="btn ghost" data-modal-cancel>取消</button>' +
        '<button type="button" class="btn primary" id="membersSave">保存</button>'
    });

    var availList = $('#availList', modal.body);
    var memberList = $('#memberList', modal.body);
    var errEl = $('#membersErr', modal.panel);
    var saveBtn = $('#membersSave', modal.panel);

    function miniRoles(u, excludeId) {
      return u.roleIds.filter(function (id) { return id !== excludeId; }).map(function (id) {
        var r = roleById(ctx, id);
        return r ? '<span class="mini-chip">' + esc(r.name) + '</span>' : '';
      }).join('');
    }
    function renderLists() {
      var avail = ctx.users.filter(function (u) { return members.indexOf(u.id) < 0; });
      var mem = ctx.users.filter(function (u) { return members.indexOf(u.id) >= 0; });
      var qa = qAvail.trim().toLowerCase();
      var qm = qMember.trim().toLowerCase();
      var fa = avail.filter(function (u) { return !qa || u.name.toLowerCase().indexOf(qa) >= 0; });
      var fm = mem.filter(function (u) { return !qm || u.name.toLowerCase().indexOf(qm) >= 0; });

      availList.innerHTML = fa.length ? fa.map(function (u) {
        var other = miniRoles(u, role.id);
        return '<div class="member-row" data-add="' + u.id + '">' + avatarHTML(u.name, 24) +
          '<span class="m-name">' + esc(u.name) + '</span>' +
          '<span class="m-roles">' + (other || '<span class="mini-chip" style="opacity:.65">暂无其他角色</span>') + '</span>' +
          '<span class="m-act" title="加入角色">' + icon('plus') + '</span></div>';
      }).join('') : '<div class="member-empty">' + (avail.length ? '没有匹配的用户' : '所有用户都已加入该角色') + '</div>';

      memberList.innerHTML = fm.length ? fm.map(function (u) {
        var other = miniRoles(u, role.id);
        return '<div class="member-row" data-remove="' + u.id + '">' + avatarHTML(u.name, 24) +
          '<span class="m-name">' + esc(u.name) + '</span>' +
          '<span class="m-roles">' + (other || '<span class="mini-chip" style="opacity:.65">仅此角色</span>') + '</span>' +
          '<span class="m-act remove" title="移出角色">' + icon('x') + '</span></div>';
      }).join('') : '<div class="member-empty">' + (mem.length ? '没有匹配的成员' : '暂无成员，从左侧选择用户加入') + '</div>';

      $('#availCount', modal.body).textContent = avail.length + ' 人';
      $('#memberCount', modal.body).textContent = mem.length + ' 人';
    }

    modal.body.addEventListener('click', function (e) {
      var addRow = e.target.closest('[data-add]');
      if (addRow) {
        members.push(parseInt(addRow.getAttribute('data-add'), 10));
        renderLists();
        return;
      }
      var rmRow = e.target.closest('[data-remove]');
      if (rmRow) {
        var rid = parseInt(rmRow.getAttribute('data-remove'), 10);
        members = members.filter(function (id) { return id !== rid; });
        renderLists();
      }
    });
    $('#qAvail', modal.body).addEventListener('input', function (e) { qAvail = e.target.value; renderLists(); });
    $('#qMember', modal.body).addEventListener('input', function (e) { qMember = e.target.value; renderLists(); });

    saveBtn.addEventListener('click', function () {
      if (isAdminRole && members.length === 0) {
        errEl.className = 'foot-status err';
        errEl.innerHTML = icon('alert') + '<span>至少保留一名管理员</span>';
        return;
      }
      var original = roleMembers(ctx, role.id).map(function (u) { return u.id; });
      var removed = original.filter(function (id) { return members.indexOf(id) < 0; });
      for (var i = 0; i < removed.length; i++) {
        var u = userById(ctx, removed[i]);
        if (!u) continue;
        var remaining = u.roleIds.filter(function (id) { return id !== role.id; });
        if (!remaining.length) {
          errEl.className = 'foot-status err';
          errEl.innerHTML = icon('alert') + '<span>' + esc('「' + u.name + '」仅属于该角色，移出后将没有任何角色；请先在用户管理中为其分配其他角色。') + '</span>';
          return;
        }
      }
      saveBtn.disabled = true;
      api('/admin/roles/' + encodeURIComponent(role.id) + '/members', {
        method: 'PUT',
        body: { user_ids: members.slice() }
      }).then(function () {
        modal.close();
        return loadData(ctx).then(function () {
          if (ctx.destroyed) return;
          renderRoles(ctx);
          toast(ctx, '已保存，「' + role.name + '」现有 ' + members.length + ' 位成员');
        });
      }).catch(function (err) {
        if (ctx.destroyed) return;
        saveBtn.disabled = false;
        errEl.className = 'foot-status err';
        errEl.innerHTML = icon('alert') + '<span>' + esc(apiErrText(err)) + '</span>';
      });
    });

    renderLists();
  }

  // ============================================================
  // 用户管理页
  // ============================================================
  function renderUsers(ctx) {
    var host = ctx.host;
    ctx.userQuery = ctx.userQuery || '';
    var q = ctx.userQuery.trim().toLowerCase();
    var list = ctx.users.filter(function (u) {
      if (!q) return true;
      if (u.name.toLowerCase().indexOf(q) >= 0) return true;
      return u.roleIds.some(function (id) {
        var r = roleById(ctx, id);
        return r && r.name.toLowerCase().indexOf(q) >= 0;
      });
    });

    host.innerHTML = SPRITE +
      '<div class="view-actions">' +
        '<button type="button" class="btn ghost" id="btnRefreshUsers">' + icon('refresh') + ' 刷新</button>' +
        '<button type="button" class="btn primary" id="btnNewUser">' + icon('plus') + ' 新建用户</button>' +
      '</div>' +
      '<div class="card">' +
        '<div class="table-toolbar">' +
          '<div class="search-box">' + icon('search') + '<input class="input" id="userSearch" placeholder="搜索用户名或角色" value="' + esc(ctx.userQuery) + '" autocomplete="off"></div>' +
          '<div class="toolbar-meta">共 ' + ctx.users.length + ' 位用户 · ' + ctx.roles.length + ' 个角色</div>' +
        '</div>' +
        '<table class="users">' +
          '<thead><tr><th style="width:170px">用户</th><th style="width:270px">角色</th><th>目录权限（有效）</th><th style="width:158px;text-align:right">操作</th></tr></thead>' +
          '<tbody id="usersTbody">' +
            (list.length ? list.map(function (u) { return userRowHTML(ctx, u); }).join('') : '<tr><td colspan="4"><div class="empty-cell">没有匹配的用户，试试其他关键词</div></td></tr>') +
          '</tbody>' +
        '</table>' +
      '</div>' +
      '<div class="toolbar-meta" style="margin-top:12px;text-align:left">提示：用户至少保留一个角色；删除用户后账号立即失效且不可恢复，个人附加权限随账号一并清除。</div>';

    var search = $('#userSearch', host);
    search.addEventListener('input', function (e) {
      ctx.userQuery = e.target.value;
      renderUsers(ctx);
      var ni = $('#userSearch', host);
      if (ni) { ni.focus(); ni.setSelectionRange(ni.value.length, ni.value.length); }
    });
    $('#btnNewUser', host).addEventListener('click', function () { openNewUser(ctx); });
    $('#btnRefreshUsers', host).addEventListener('click', function () {
      loadData(ctx).then(function () {
        if (ctx.destroyed) return;
        renderUsers(ctx);
        toast(ctx, '已刷新用户列表');
      }).catch(function (err) {
        if (!ctx.destroyed) toast(ctx, '刷新失败：' + apiErrText(err), 'alert', true);
      });
    });

    $('#usersTbody', host).addEventListener('click', function (e) {
      var btn = e.target.closest('[data-uact]');
      if (!btn) return;
      var tr = btn.closest('tr');
      var user = userById(ctx, parseInt(tr.getAttribute('data-user'), 10));
      if (!user) return;
      var act = btn.getAttribute('data-uact');
      if (act === 'edit') openUserEditor(ctx, user);
      else if (act === 'delete') deleteUser(ctx, user);
    });
  }

  function userRowHTML(ctx, u) {
    var eff = userEffective(ctx, u);
    var roles = u.roleIds.map(function (id) { return roleById(ctx, id); }).filter(Boolean);
    var roleChips = roles.map(function (r) {
      return '<span class="role-chip tone-' + r.tone + '" title="' + esc(r.desc || '') + '">' +
        (r.builtin === 'admin' ? icon('shield') : '') + esc(r.name) + '</span>';
    }).join('') || '<span class="pchip muted">未分配角色</span>';

    var directCount = (u.directPerms || []).length;
    var srcBits = [];
    if (eff.admin) srcBits.push('系统管理员角色');
    else {
      if (roles.length) srcBits.push('来自 ' + roles.length + ' 个角色');
      if (directCount) srcBits.push('个人附加 ' + directCount + ' 项');
    }
    var isSelf = ctx.currentUser && u.id === ctx.currentUser.id;
    var aid = adminRoleId(ctx);
    var isAdminUser = aid !== null && u.roleIds.indexOf(aid) >= 0;
    var adminTotal = ctx.users.filter(function (x) { return aid !== null && x.roleIds.indexOf(aid) >= 0; }).length;
    var isLastAdmin = isAdminUser && adminTotal <= 1;
    var delDisabled = isSelf || isLastAdmin;
    var delTitle = isSelf ? '不能删除当前登录的账号' : (isLastAdmin ? '至少保留一名管理员' : '删除用户');

    return '<tr data-user="' + esc(u.id) + '">' +
      '<td><div class="user-cell">' + avatarHTML(u.name, 30) + '<span>' + esc(u.name) + '</span>' +
        (isSelf ? '<span class="me-tag">当前账号</span>' : '') + '</div></td>' +
      '<td><div class="cell-chips">' + roleChips + '</div></td>' +
      '<td>' +
        '<div class="perm-cell-main">' + effectiveChipsHTML(eff, 2) + '</div>' +
        '<div class="perm-cell-src">' + esc(srcBits.join(' + ') || '—') + '</div>' +
      '</td>' +
      '<td class="td-actions">' +
        '<button type="button" class="btn ghost sm" data-uact="edit">' + icon('edit') + ' 编辑</button>' +
        '<button type="button" class="btn ghost sm danger" data-uact="delete"' + (delDisabled ? ' disabled title="' + delTitle + '"' : '') + '>' + icon('trash') + ' 删除</button>' +
      '</td>' +
    '</tr>';
  }

  function deleteUser(ctx, user) {
    var modal = openConfirm(ctx, {
      title: '删除用户',
      html: '确定删除用户「<b>' + esc(user.name) + '</b>」吗？<br>删除后该账号将无法登录、所有会话立即失效，且<span class="confirm-strong">不可恢复</span>；其个人附加权限将一并清除。',
      confirmText: '删除用户',
      danger: true
    });
    modal.confirmBtn.addEventListener('click', function () {
      modal.confirmBtn.disabled = true;
      api('/admin/users/' + encodeURIComponent(user.id), { method: 'DELETE' }).then(function () {
        modal.close();
        return loadData(ctx).then(function () {
          if (ctx.destroyed) return;
          renderUsers(ctx);
          toast(ctx, '已删除用户「' + user.name + '」');
        });
      }).catch(function (err) {
        modal.confirmBtn.disabled = false;
        if (!ctx.destroyed) toast(ctx, '删除失败：' + apiErrText(err), 'alert', true);
      });
    });
  }

  // ---------- 角色勾选卡片 ----------
  function roleCheckCardsHTML(ctx, selectedIds) {
    return ctx.roles.map(function (r) {
      var checked = selectedIds.indexOf(r.id) >= 0;
      var permsHTML;
      if (r.builtin === 'admin') {
        permsHTML = '<span class="pchip rw">' + icon('shield') + ' 全部目录 · 读写</span><span class="pchip muted">管理后台</span>';
      } else if (r.perms.length) {
        permsHTML = sortRules(r.perms).map(function (p) { return permChip(p); }).join('');
      } else {
        permsHTML = '<span class="pchip muted">未配置目录权限</span>';
      }
      return '<label class="role-check' + (checked ? ' checked' : '') + '" data-role-id="' + esc(r.id) + '">' +
        '<input type="checkbox" data-role-check="' + esc(r.id) + '"' + (checked ? ' checked' : '') + '>' +
        '<div class="role-check-body">' +
          '<div class="role-check-title"><span class="role-dot tone-' + r.tone + '"></span>' + esc(r.name) +
            (r.builtin ? ' <span class="badge sys">系统角色</span>' : '') + '</div>' +
          '<div class="role-check-desc">' + esc(r.desc || '') + '</div>' +
          '<div class="role-check-perms">' + permsHTML + '</div>' +
        '</div>' +
      '</label>';
    }).join('');
  }
  function sortSelectedRoles(ctx, ids) {
    var order = ctx.roles.map(function (r) { return r.id; });
    return ids.slice().sort(function (a, b) { return order.indexOf(a) - order.indexOf(b); });
  }

  // ---------- 新建用户 ----------
  function openNewUser(ctx) {
    var memberRole = null;
    ctx.roles.forEach(function (r) { if (r.builtin === 'member') memberRole = r; });
    var selected = memberRole ? [memberRole.id] : (ctx.roles.length ? [ctx.roles[0].id] : []);
    var modal = openModal(ctx, {
      title: '新建用户',
      subtitle: '创建账号并分配角色；保存后用户可立即登录。个人附加权限可在创建后按需补充。',
      width: 580,
      body:
        '<div class="form-grid">' +
          '<div class="field">' +
            '<span class="field-label">用户名</span>' +
            '<input class="input" id="newUsername" placeholder="例如：李娜" autocomplete="off" maxlength="32">' +
            '<div class="field-error" id="newUserErr" style="display:none"></div>' +
          '</div>' +
          '<div class="field">' +
            '<span class="field-label">初始密码</span>' +
            '<input class="input" id="newPassword" type="password" placeholder="至少 4 位" autocomplete="new-password">' +
            '<div class="field-error" id="newPwdErr" style="display:none"></div>' +
          '</div>' +
        '</div>' +
        '<div class="form-section">' +
          '<div class="sec-head"><div class="sec-title">分配角色</div><div class="sec-desc">可多选，用户的有效权限为所选角色的并集；至少保留一个角色。</div></div>' +
          '<div class="role-checks" id="newRoleChecks">' + roleCheckCardsHTML(ctx, selected) + '</div>' +
          '<div class="field-error" id="newRoleErrBox" style="display:none"></div>' +
        '</div>' +
        '<div class="form-section">' +
          '<div class="preview-card">' +
            '<div class="preview-title">' + icon('user') + ' 该用户预计获得的目录权限</div>' +
            '<div class="perm-chips" id="newPreviewChips"></div>' +
          '</div>' +
        '</div>',
      footer: '<button type="button" class="btn ghost" data-modal-cancel>取消</button><button type="button" class="btn primary" id="newUserCreate">创建用户</button>'
    });

    var checks = $('#newRoleChecks', modal.body);
    var createBtn = $('#newUserCreate', modal.panel);
    function refreshPreview() {
      var eff = userEffective(ctx, { roleIds: selected, directPerms: [] });
      $('#newPreviewChips', modal.body).innerHTML = effectiveChipsHTML(eff);
    }
    checks.addEventListener('change', function (e) {
      var cb = e.target.closest('[data-role-check]');
      if (!cb) return;
      var id = parseInt(cb.getAttribute('data-role-check'), 10);
      if (cb.checked) { if (selected.indexOf(id) < 0) selected.push(id); }
      else selected = selected.filter(function (x) { return x !== id; });
      cb.closest('.role-check').classList.toggle('checked', cb.checked);
      $('#newRoleErrBox', modal.body).style.display = 'none';
      refreshPreview();
    });

    createBtn.addEventListener('click', function () {
      var nameEl = $('#newUsername', modal.body);
      var pwdEl = $('#newPassword', modal.body);
      var eU = $('#newUserErr', modal.body);
      var eP = $('#newPwdErr', modal.body);
      var eR = $('#newRoleErrBox', modal.body);
      var name = nameEl.value.trim();
      var pwd = pwdEl.value;
      var ok = true;
      if (!name) { setErr(eU, '请输入用户名'); ok = false; }
      else if (Array.from(name).length < 2) { setErr(eU, '用户名至少 2 个字符'); ok = false; }
      else if (/[:@]/.test(name)) { setErr(eU, '用户名不能包含 : 或 @'); ok = false; }
      else if (ctx.users.some(function (u) { return u.name.toLowerCase() === name.toLowerCase(); })) { setErr(eU, '用户名已存在'); ok = false; }
      else setErr(eU, '');
      if (!pwd) { setErr(eP, '请输入初始密码'); ok = false; }
      else if (pwd.length < 4) { setErr(eP, '密码至少 4 位'); ok = false; }
      else setErr(eP, '');
      if (!selected.length) { setErr(eR, '请至少为该用户分配一个角色'); ok = false; } else setErr(eR, '');
      if (!ok) return;
      createBtn.disabled = true;
      api('/admin/users', {
        method: 'POST',
        body: { username: name, password: pwd, role_ids: sortSelectedRoles(ctx, selected) }
      }).then(function () {
        modal.close();
        return loadData(ctx).then(function () {
          if (ctx.destroyed) return;
          renderUsers(ctx);
          toast(ctx, '已创建用户「' + name + '」并分配 ' + selected.length + ' 个角色');
        });
      }).catch(function (err) {
        if (ctx.destroyed) return;
        createBtn.disabled = false;
        var msg = apiErrText(err);
        if (msg.indexOf('用户名') >= 0) setErr(eU, msg);
        else if (msg.indexOf('角色') >= 0) setErr(eR, msg);
        else if (msg.indexOf('密码') >= 0) setErr(eP, msg);
        else toast(ctx, '创建失败：' + msg, 'alert', true);
      });
    });
    refreshPreview();
    setTimeout(function () { var el = $('#newUsername', modal.body); if (el) el.focus(); }, 30);
  }

  // ---------- 编辑用户抽屉 ----------
  function openUserEditor(ctx, user) {
    var draft = {
      id: user.id,
      name: user.name,
      roleIds: clone(user.roleIds),
      directPerms: clone(user.directPerms || [])
    };
    var initialSnap = '';
    var advOpen = draft.directPerms.length > 0;

    var drawer = openDrawer(ctx, {
      title: '编辑用户',
      subtitle: '调整「' + esc(user.name) + '」的角色与附加权限；保存后立即生效，无需用户重新登录。',
      width: 620,
      body:
        '<section class="form-section">' +
          '<div class="sec-head"><div class="sec-title">账号信息</div></div>' +
          '<div class="form-grid">' +
            '<label class="field"><span class="field-label">用户名</span><input class="input" value="' + esc(user.name) + '" readonly></label>' +
            '<div class="field">' +
              '<span class="field-label">重置密码 <em>留空不修改</em></span>' +
              '<input class="input" type="password" id="userPwd" placeholder="输入新密码（至少 4 位）" autocomplete="new-password">' +
              '<div class="field-error" id="userPwdErr" style="display:none"></div>' +
            '</div>' +
          '</div>' +
        '</section>' +
        '<section class="form-section">' +
          '<div class="sec-head"><div class="sec-title">分配角色</div><div class="sec-desc">可分配多个角色，权限取并集；至少保留一个角色。权限调整优先通过角色完成，便于批量管理。</div></div>' +
          '<div class="role-checks" id="userRoleChecks">' + roleCheckCardsHTML(ctx, draft.roleIds) + '</div>' +
          '<div class="field-error" id="userRoleErr" style="display:none"></div>' +
        '</section>' +
        '<section class="form-section">' +
          '<div class="sec-head"><div class="sec-title">有效权限预览</div><div class="sec-desc">根据当前勾选实时计算（尚未保存），用于确认合并结果是否符合预期。</div></div>' +
          '<div class="preview-card" id="userPreview"></div>' +
        '</section>' +
        '<section class="form-section">' +
          '<button type="button" class="adv-toggle' + (advOpen ? ' open' : '') + '" id="advToggle">' +
            icon('chevron-right', 'chev') + ' 个人附加权限 <span class="adv-note">叠加在角色权限之上，仅用于例外授权</span>' +
          '</button>' +
          '<div class="adv-box" id="advBox" style="' + (advOpen ? '' : 'display:none') + '">' +
            '<div class="sec-desc" style="margin:8px 0 10px">通常无需配置：请优先通过角色统一授权。个人附加权限会在角色权限之外额外授予该用户，仅用于临时或例外场景。</div>' +
            '<div id="directPermHost"></div>' +
          '</div>' +
        '</section>',
      footer: '<span class="foot-status" id="userDirty"></span>' +
        '<button type="button" class="btn ghost" data-drawer-cancel>取消</button>' +
        '<button type="button" class="btn primary" id="userSave">保存</button>'
    });

    var dirtyEl = $('#userDirty', drawer.panel);
    var pwdInput = $('#userPwd', drawer.body);
    var pwdErr = $('#userPwdErr', drawer.body);
    var roleErr = $('#userRoleErr', drawer.body);
    var saveBtn = $('#userSave', drawer.panel);

    function snap() {
      return JSON.stringify({
        r: sortSelectedRoles(ctx, draft.roleIds),
        d: sortRules(draft.directPerms),
        p: pwdInput.value
      });
    }
    initialSnap = snap();
    function updateDirty() {
      dirtyEl.innerHTML = snap() !== initialSnap ? '<span class="dot"></span> 有未保存的修改' : '';
    }

    function refreshPreview() {
      if (ctx.destroyed || !document.body.contains(drawer.wrap)) return;
      var eff = userEffective(ctx, draft);
      var host = $('#userPreview', drawer.body);
      host.innerHTML =
        '<div class="preview-title">' + icon('check') + ' 合并后的目录权限</div>' +
        '<div class="perm-chips">' + effectiveChipsHTML(eff) + '</div>' +
        previewSourcesHTML(ctx, draft, eff) +
        testerHTML() +
        '<div class="preview-rule-note">规则：多个角色权限取并集；同一目录同时为只读与读写时取读写；更具体的子目录规则优先于上级目录。</div>';
      var extraPaths = eff.rules.map(function (r) { return r.path; });
      setupTester(ctx, host, eff, extraPaths);
    }

    $('#userRoleChecks', drawer.body).addEventListener('change', function (e) {
      var cb = e.target.closest('[data-role-check]');
      if (!cb) return;
      var id = parseInt(cb.getAttribute('data-role-check'), 10);
      if (cb.checked) { if (draft.roleIds.indexOf(id) < 0) draft.roleIds.push(id); }
      else draft.roleIds = draft.roleIds.filter(function (x) { return x !== id; });
      cb.closest('.role-check').classList.toggle('checked', cb.checked);
      setErr(roleErr, '');
      refreshPreview();
      updateDirty();
    });
    pwdInput.addEventListener('input', function () {
      setErr(pwdErr, '');
      updateDirty();
    });

    var advToggle = $('#advToggle', drawer.body);
    var advBox = $('#advBox', drawer.body);
    advToggle.addEventListener('click', function () {
      if (advBox.style.display === 'none') { advBox.style.display = ''; advToggle.classList.add('open'); }
      else { advBox.style.display = 'none'; advToggle.classList.remove('open'); }
    });

    mountPermEditor(ctx, $('#directPermHost', drawer.body), draft.directPerms, {
      allowManual: true,
      onChange: function (rules) {
        draft.directPerms = rules;
        refreshPreview();
        updateDirty();
      }
    });

    refreshPreview();

    saveBtn.addEventListener('click', function () {
      var ok = true;
      var aid = adminRoleId(ctx);
      var wasAdmin = aid !== null && draft.roleIds.indexOf(aid) >= 0;
      var origAdmin = aid !== null && user.roleIds.indexOf(aid) >= 0;
      if (origAdmin && !wasAdmin) {
        var admins = ctx.users.filter(function (x) { return aid !== null && x.roleIds.indexOf(aid) >= 0; });
        if (admins.length <= 1) {
          setErr(roleErr, '至少保留一名管理员，不能移除最后一位管理员的「系统管理员」角色');
          ok = false;
        } else setErr(roleErr, '');
      } else setErr(roleErr, '');
      if (ok && !draft.roleIds.length) {
        setErr(roleErr, '请至少为该用户分配一个角色');
        ok = false;
      }
      var pwd = pwdInput.value;
      if (pwd && pwd.length < 4) { setErr(pwdErr, '密码至少 4 位'); ok = false; } else setErr(pwdErr, '');
      if (!ok) return;

      var payload = {
        role_ids: sortSelectedRoles(ctx, draft.roleIds),
        perms: sortRules(clone(draft.directPerms))
      };
      if (pwd) payload.password = pwd;
      saveBtn.disabled = true;
      api('/admin/users/' + encodeURIComponent(user.id), { method: 'PUT', body: payload }).then(function () {
        drawer.close();
        return loadData(ctx).then(function () {
          if (ctx.destroyed) return;
          renderUsers(ctx);
          toast(ctx, '已保存，「' + user.name + '」的新权限立即生效' + (pwd ? '，密码已重置' : ''));
        });
      }).catch(function (err) {
        if (ctx.destroyed) return;
        saveBtn.disabled = false;
        var msg = apiErrText(err);
        if (msg.indexOf('管理员') >= 0 || msg.indexOf('角色') >= 0) setErr(roleErr, msg);
        else if (msg.indexOf('密码') >= 0) setErr(pwdErr, msg);
        else toast(ctx, '保存失败：' + msg, 'alert', true);
      });
    });
  }

  // ============================================================
  // 生命周期与宿主挂载
  // ============================================================
  function mount(host, view) {
    var ctx = {
      host: host,
      view: view === 'users' ? 'users' : 'roles',
      roles: [],
      users: [],
      currentUser: null,
      userQuery: '',
      dirCache: {},
      overlayStack: [],
      destroyed: false
    };
    ctx.portal = document.createElement('div');
    ctx.portal.className = 'cld-rbac';
    ctx.portal.innerHTML = '<div id="rbac-overlay-root"></div><div id="rbac-toast-root"></div>';
    document.body.appendChild(ctx.portal);
    ctx.overlayRoot = ctx.portal.querySelector('#rbac-overlay-root');
    ctx.toastRoot = ctx.portal.querySelector('#rbac-toast-root');

    ctx.onKey = function (e) {
      if (e.key === 'Escape' && ctx.overlayStack.length) {
        ctx.overlayStack[ctx.overlayStack.length - 1].close();
      }
    };
    document.addEventListener('keydown', ctx.onKey);

    function showLoadError(err) {
      if (ctx.destroyed) return;
      host.innerHTML = '<div class="page-error">加载角色与权限数据失败：' + esc(apiErrText(err)) +
        '<br><button type="button" class="btn primary sm" data-retry>重试</button></div>';
      var b = host.querySelector('[data-retry]');
      if (b) b.addEventListener('click', function () { start(); });
    }
    function start() {
      host.innerHTML = '<div class="page-loading">正在加载角色与权限数据…</div>';
      loadData(ctx).then(function () {
        if (ctx.destroyed) return;
        if (ctx.view === 'users') renderUsers(ctx); else renderRoles(ctx);
        // 预取根目录，供有效权限测试器与目录选择器使用（失败不阻塞页面）
        loadDir(ctx, '/').catch(function () {});
      }).catch(showLoadError);
    }
    start();

    return function cleanup() {
      ctx.destroyed = true;
      document.removeEventListener('keydown', ctx.onKey);
      if (ctx.portal && ctx.portal.parentNode) ctx.portal.parentNode.removeChild(ctx.portal);
      ctx.overlayStack = [];
      host.innerHTML = '';
    };
  }

  var RbacNode = {
    name: 'CldRbac',
    props: { schema: Object, node: Object, view: { type: String, default: '' } },
    mounted: function () {
      var view = this.view;
      if (!view && this.schema && this.schema.view) view = this.schema.view;
      if (!view && this.schema && this.schema.props && this.schema.props.view) view = this.schema.props.view;
      if (!view && this.node && this.node.view) view = this.node.view;
      this._cleanup = mount(this._host, view || 'roles');
    },
    beforeUnmount: function () {
      if (this._cleanup) {
        try { this._cleanup(); } catch (e) { /* ignore */ }
        this._cleanup = null;
      }
    },
    render: function () {
      var self = this;
      var h = window.BuddingSDK && window.BuddingSDK.h;
      if (!h) return null;
      return h('div', {
        class: 'cld-rbac',
        ref: function (el) { self._host = el; }
      });
    }
  };

  window.CldRbac = {
    mount: mount,
    renderer: {
      type: 'cld:rbac',
      component: RbacNode,
      apiVersion: '1.0.0',
      stability: 'stable',
      since: '1.0.0',
      triggers: [],
      meta: { name: '角色与权限模块', owner: 'cld', category: 'layout' }
    }
  };
})();
