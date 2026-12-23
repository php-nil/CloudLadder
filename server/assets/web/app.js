(function () {
  'use strict';

  var currentInstance = null;
  var bootSeq = 0;
  // 服务端注入的保留基址（含 --path-prefix）：`/.cld` 或 `/files/.cld`
  var CLD_BASE = String(window.__CLD_BASE__ || '/.cld').replace(/\/+$/, '');

  function showError(msg) {
    var root = document.getElementById('root');
    root.innerHTML = '';
    var box = document.createElement('div');
    box.style.cssText = 'padding:32px;color:#8a1f1f;font-size:14px;white-space:pre-wrap;';
    box.textContent = '页面加载失败：' + msg;
    root.appendChild(box);
  }

  function unmountCurrent() {
    if (currentInstance && typeof currentInstance.unmount === 'function') {
      try { currentInstance.unmount(); } catch (e) { /* ignore */ }
    }
    currentInstance = null;
    var root = document.getElementById('root');
    if (root) root.innerHTML = '';
    return root;
  }

  // ---------------- 路径 / 图标 辅助函数 ----------------

  function normDir(p) {
    if (!p) return '/';
    p = String(p).trim().replace(/\\/g, '/');
    if (p.charAt(0) !== '/') p = '/' + p;
    p = p.replace(/\/+/g, '/');
    if (p.length > 1 && p.charAt(p.length - 1) === '/') p = p.slice(0, -1);
    return p;
  }

  // 文件路径归一化：空值保持为空，非空补前导斜杠并折叠重复斜杠（保留末尾斜杠语义由调用方决定）
  function filePath(p) {
    p = String(p == null ? '' : p).trim().replace(/\\/g, '/');
    if (!p || p === '.') return '';
    if (p.charAt(0) !== '/') p = '/' + p;
    p = p.replace(/\/+/g, '/');
    return p;
  }

  function parentPath(p) {
    p = normDir(p);
    if (p === '/') return '/';
    var i = p.lastIndexOf('/');
    return i <= 0 ? '/' : p.slice(0, i);
  }

  function fmtSize(n) {
    n = Number(n || 0);
    if (n < 1024) return n + ' B';
    if (n < 1024 * 1024) return (n / 1024).toFixed(1) + ' KB';
    if (n < 1024 * 1024 * 1024) return (n / 1024 / 1024).toFixed(1) + ' MB';
    return (n / 1024 / 1024 / 1024).toFixed(2) + ' GB';
  }

  function uploadPct(s) {
    if (!s || !s.total_size) return 0;
    return Math.min(100, Math.floor((s.received_bytes || 0) * 100 / s.total_size));
  }

  function uploadText(record) {
    if (!record) return '';
    return fmtSize(record.received_bytes) + ' / ' + fmtSize(record.total_size) + '（' + uploadPct(record) + '%）';
  }

  function uploadTarget(raw, fileName) {
    var p = filePath(raw);
    if (!p) return '/' + fileName;
    if (p.charAt(p.length - 1) === '/') p = p + fileName;
    return p;
  }

  function uploadProgress(received, total, extra) {
    var pct = total > 0 ? Math.min(100, Math.floor(received * 100 / total)) : 100;
    return fmtSize(received) + ' / ' + fmtSize(total) + '（' + pct + '%）' + (extra || '');
  }

  // 仅使用随包分发的 Budding 图标子集（budding-icons.css）中存在的图标
  var EXT_ICONS = [
    [['png', 'jpg', 'jpeg', 'gif', 'bmp', 'webp', 'svg', 'ico', 'tif', 'tiff'], 'mdi-image-outline', 'info'],
    [['zip', 'rar', '7z', 'gz', 'tar', 'bz2', 'xz'], 'mdi-archive-outline', 'secondary'],
    [['mp4', 'mkv', 'avi', 'mov', 'wmv', 'flv', 'webm', 'mp3', 'wav', 'flac', 'aac', 'ogg', 'm4a'], 'mdi-file-document', 'secondary']
  ];

  function fileIcon(item) {
    if (!item) return 'mdi-file-document';
    if (item.is_dir) return 'mdi-folder-outline';
    var ext = String(item.ext || '').toLowerCase();
    for (var i = 0; i < EXT_ICONS.length; i++) {
      if (EXT_ICONS[i][0].indexOf(ext) >= 0) return EXT_ICONS[i][1];
    }
    return 'mdi-file-document';
  }

  function fileColor(item) {
    if (!item) return 'primary';
    if (item.is_dir) return 'warning';
    var ext = String(item.ext || '').toLowerCase();
    for (var i = 0; i < EXT_ICONS.length; i++) {
      if (EXT_ICONS[i][0].indexOf(ext) >= 0) return EXT_ICONS[i][2];
    }
    return 'primary';
  }

  function permSummary(record) {
    if (!record) return '';
    if (record.is_admin) return '全部目录（管理员）';
    if (!record.perms || record.perms.length === 0) return '未配置（无访问权限）';
    return record.perms.map(function (p) {
      return p.path + ' · ' + (p.perm === 'rw' ? '读写' : '只读');
    }).join('　');
  }

  function deleteTip(record) {
    if (!record) return '确定删除吗？此操作不可恢复。';
    var name = record.name || record.path || '';
    if (record.is_dir) return '确定删除目录「' + name + '」吗？目录及其中的所有内容将被一并删除，且不可恢复。';
    return '确定删除文件「' + name + '」吗？此操作不可恢复。';
  }

  function methodColor(method) {
    switch (String(method || '').toUpperCase()) {
      case 'GET':
      case 'HEAD':
      case 'OPTIONS':
        return 'info';
      case 'PUT':
      case 'POST':
      case 'PATCH':
        return 'primary';
      case 'DELETE':
        return 'error';
      case 'PROPFIND':
      case 'PROPPATCH':
      case 'MKCOL':
      case 'COPY':
      case 'MOVE':
      case 'LOCK':
      case 'UNLOCK':
        return 'secondary';
      default:
        return 'default';
    }
  }

  var helpers = {
    deleteTip: deleteTip,
    methodColor: methodColor,
    joinPath: function (dir, name) {
      var d = normDir(dir);
      var n = String(name == null ? '' : name).trim();
      if (!n || n === '.' || n === '..' || n.indexOf('/') >= 0 || n.indexOf('\\') >= 0) return d;
      return d === '/' ? '/' + n : d + '/' + n;
    },
    parentOf: function (p) {
      p = normDir(p);
      if (p === '/') return '/';
      var i = p.lastIndexOf('/');
      return i <= 0 ? '/' : p.slice(0, i);
    },
    dirCrumbs: function (p) {
      p = normDir(p);
      var out = [{ title: '根目录', href: '#/' }];
      if (p === '/') return out;
      var segs = p.slice(1).split('/');
      var acc = '';
      for (var i = 0; i < segs.length; i++) {
        acc += '/' + segs[i];
        out.push({ title: segs[i], href: '#/?path=' + encodeURIComponent(acc) });
      }
      return out;
    },
    fileIcon: fileIcon,
    fileColor: fileColor,
    parentPath: parentPath,
    filePath: filePath,
    fmtSize: fmtSize,
    uploadPct: uploadPct,
    uploadText: uploadText,
    permSummary: permSummary,
    absUrl: function (record) {
      try { return window.location.origin + (record && record.url ? record.url : ''); } catch (e) { return record && record.url ? record.url : ''; }
    },
    enc: function (s) { return encodeURIComponent(String(s == null ? '' : s)); }
  };

  // 合并 rbac.js 提供的纯计算 helper（有效权限合并 / 目录测试器 / 成员头像等）
  if (window.CldRbac && window.CldRbac.helpers) {
    Object.keys(window.CldRbac.helpers).forEach(function (k) { helpers[k] = window.CldRbac.helpers[k]; });
  }
  var extraActions = (window.CldRbac && window.CldRbac.actions) ? window.CldRbac.actions : {};

  // ---------------- 大文件分块上传（自定义动作内部实现） ----------------

  var upState = { xhr: null, abort: false, running: false };

  function apiJson(url, opts) {
    opts = opts || {};
    opts.credentials = 'same-origin';
    opts.headers = Object.assign({ 'Accept': 'application/json' }, opts.headers || {});
    return fetch(url, opts).then(function (r) {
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

  function pickLocalFile(scope) {
    var picked = scope.get('pickedFile');
    if (picked) {
      if (typeof File !== 'undefined' && picked instanceof File) return picked;
      if (picked.files && picked.files[0]) return picked.files[0];
      if (typeof picked.length === 'number' && picked.length && picked[0] && typeof picked[0] === 'object') return picked[0];
    }
    var inputs = document.querySelectorAll('input[type=file]');
    for (var i = 0; i < inputs.length; i++) {
      if (inputs[i].files && inputs[i].files[0]) return inputs[i].files[0];
    }
    return null;
  }

  function upPutChunk(sessionId, idx, blob) {
    return new Promise(function (resolve, reject) {
      var xhr = new XMLHttpRequest();
      upState.xhr = xhr;
      xhr.open('PUT', CLD_BASE + '/api/uploads/' + encodeURIComponent(sessionId) + '/chunks/' + idx);
      xhr.withCredentials = true;
      xhr.setRequestHeader('Content-Type', 'application/octet-stream');
      xhr.onload = function () {
        var j = null;
        try { j = JSON.parse(xhr.responseText); } catch (e) { j = null; }
        if (xhr.status >= 200 && xhr.status < 300 && j && j.code === 0) resolve(j.data);
        else reject(new Error((j && j.msg) || ('上传分片失败 (HTTP ' + xhr.status + ')')));
      };
      xhr.onerror = function () { reject(new Error('网络错误，分片上传失败')); };
      xhr.onabort = function () { reject(new Error('已取消')); };
      xhr.send(blob);
    });
  }

  function runUpload(session, file, uploadedSet, scope, done) {
    upState.running = true;
    upState.abort = false;
    var cs = session.chunk_size;
    var total = session.total_size;
    var count = session.chunk_count;
    var received = session.received_bytes || 0;
    function pctOf(rec) { return total > 0 ? Math.min(100, Math.floor(rec * 100 / total)) : 100; }
    function setProgress(text, pct, err, uploading) {
      scope.set('upText', text);
      scope.set('upPercent', pct);
      scope.set('upErr', err || '');
      scope.set('uploading', !!uploading);
    }
    (async function () {
      try {
        for (var idx = 0; idx < count; idx++) {
          if (upState.abort) throw new Error('已取消');
          if (uploadedSet.has(idx)) continue;
          var start = idx * cs;
          var end = Math.min(start + cs, total);
          setProgress(uploadProgress(received, total, ' · 正在上传分片 ' + (idx + 1) + '/' + count), pctOf(received), '', true);
          await upPutChunk(session.id, idx, file.slice(start, end));
          received += (end - start);
          uploadedSet.add(idx);
          setProgress(uploadProgress(received, total, ' · 已上传分片 ' + (idx + 1) + '/' + count), pctOf(received), '', true);
        }
        setProgress(uploadProgress(received, total, ' · 正在合并写入文件…'), 100, '', true);
        await apiJson(CLD_BASE + '/api/uploads/' + encodeURIComponent(session.id) + '/complete', { method: 'POST' });
        setProgress('上传完成：' + session.path, 100, '', false);
        return true;
      } catch (e) {
        if (e.message === '已取消' && upState.abort) {
          setProgress('已取消当前上传（会话保留，可稍后继续）', pctOf(received), '', false);
        } else {
          setProgress(uploadProgress(received, total, ''), pctOf(received), '上传失败：' + e.message, false);
        }
        return false;
      } finally {
        upState.xhr = null;
        upState.running = false;
      }
    })().then(done);
  }

  // ---------------- 剪贴板适配（platform.clipboard） ----------------
  // HTTP 局域网部署（非安全上下文）或旧浏览器上 navigator.clipboard 不可用，
  // 退回隐藏 textarea + execCommand('copy')，保证 Budding copy 动作在纯 HTTP 下也能工作。
  function copyText(text) {
    text = String(text == null ? '' : text);
    if (navigator.clipboard && window.isSecureContext && typeof navigator.clipboard.writeText === 'function') {
      return navigator.clipboard.writeText(text).catch(function () { return legacyCopy(text); });
    }
    return legacyCopy(text);
  }

  function legacyCopy(text) {
    return new Promise(function (resolve, reject) {
      try {
        var ta = document.createElement('textarea');
        ta.value = text;
        ta.setAttribute('readonly', '');
        ta.style.cssText = 'position:fixed;left:-9999px;top:0;opacity:0;';
        document.body.appendChild(ta);
        ta.focus();
        ta.select();
        var ok = document.execCommand('copy');
        document.body.removeChild(ta);
        if (ok) resolve();
        else reject(new Error('剪贴板不可用，请手动选择文本复制'));
      } catch (e) {
        reject(e);
      }
    });
  }

  // ---------------- 启动流程 ----------------

  // 查询当前登录状态：返回 user 或 null
  function fetchMe() {
    return fetch(CLD_BASE + '/api/me', { credentials: 'same-origin', headers: { Accept: 'application/json' } })
      .then(function (r) { return r.json().catch(function () { return null; }).then(function (j) { return { ok: r.ok, json: j }; }); })
      .then(function (x) {
        if (x.ok && x.json && x.json.code === 0) return x.json.data;
        return null;
      })
      .catch(function () { return null; });
  }

  function boot(reason) {
    var seq = ++bootSeq;
    var root = unmountCurrent();
    return fetchMe().then(function (user) {
      if (seq !== bootSeq) return;
      window.__CLD_USER__ = user || null;
      if (!user) return renderLogin(root);
      return renderApp(root, user);
    });
  }

  // 注册 rbac.js 提供的自定义渲染器：embed 选项 `renderers` 会被内核作为内联渲染器映射处理
  function rbacRenderers() {
    var r = window.CldRbac && window.CldRbac.renderer;
    if (!r) return undefined;
    var map = {};
    map[r.type || 'cld:rbac'] = r;
    return map;
  }

  function renderLogin(root) {
    return fetch(CLD_BASE + '/web/pages/login.json', { cache: 'no-cache' })
      .then(function (r) { return r.json(); })
      .then(function (schema) {
        return BuddingSDK.embed(root, schema, {
          helpers: helpers,
          renderers: rbacRenderers(),
          actions: {
            afterLogin: function () { boot('login'); }
          },
          platform: { clipboard: { writeText: copyText } },
          locale: 'zh-CN',
          theme: { primary: '#1565c0' }
        });
      })
      .then(function (handle) {
        currentInstance = handle && handle.instance ? handle.instance : null;
      })
      .catch(function (e) { showError(e && e.message ? e.message : String(e)); });
  }

  function renderApp(root, user) {
    var filesRoute = {
      path: '/',
      name: 'files',
      title: '文件',
      icon: 'mdi-folder-outline',
      meta: { order: 2 },
      schema: CLD_BASE + '/web/pages/files.json'
    };

    var sharesRoute = {
      path: '/shares',
      name: 'shares',
      title: '共享链接',
      icon: 'mdi-link-variant',
      meta: { order: 6 },
      schema: CLD_BASE + '/web/pages/shares.json'
    };
    var recycleRoute = {
      path: '/recycle',
      name: 'recycle',
      title: '回收站',
      icon: 'mdi-delete-restore',
      meta: { order: 7 },
      schema: CLD_BASE + '/web/pages/recycle.json'
    };
    var devicesRoute = {
      path: '/devices',
      name: 'devices',
      title: '设备与安全',
      icon: 'mdi-shield-key-outline',
      meta: { order: 8 },
      schema: CLD_BASE + '/web/pages/devices.json'
    };

    var versionsRoute = {
      path: '/versions',
      name: 'versions',
      title: '历史版本',
      icon: 'mdi-clock-outline',
      hidden: true,
      schema: CLD_BASE + '/web/pages/versions.json'
    };
    var uploadRoute = {
      path: '/upload',
      name: 'upload',
      title: '大文件上传',
      icon: 'mdi-cloud-upload',
      hidden: true,
      schema: CLD_BASE + '/web/pages/upload.json'
    };

    var routes;
    if (user.is_admin) {
      routes = [
        {
          path: '/overview',
          name: 'overview',
          title: '概览',
          icon: 'mdi-view-dashboard',
          meta: { order: 1 },
          schema: CLD_BASE + '/web/pages/admin-overview.json'
        },
        filesRoute,
        {
          path: '/roles',
          name: 'roles',
          title: '角色与权限',
          icon: 'mdi-shield-outline',
          meta: { order: 3 },
          schema: CLD_BASE + '/web/pages/roles.json'
        },
        {
          path: '/users',
          name: 'users',
          title: '用户管理',
          icon: 'mdi-account-outline',
          meta: { order: 4 },
          schema: CLD_BASE + '/web/pages/admin-users.json'
        },
        {
          path: '/logs',
          name: 'logs',
          title: '操作日志',
          icon: 'mdi-format-list-bulleted',
          meta: { order: 5 },
          schema: CLD_BASE + '/web/pages/admin-logs.json'
        },
        sharesRoute,
        recycleRoute,
        {
          path: '/quotas',
          name: 'quotas',
          title: '容量配额',
          icon: 'mdi-chart-donut',
          meta: { order: 9 },
          schema: CLD_BASE + '/web/pages/quotas.json'
        },
        devicesRoute,
        {
          path: '/changes',
          name: 'changes',
          title: '变更日志',
          icon: 'mdi-history',
          meta: { order: 10 },
          schema: CLD_BASE + '/web/pages/changes.json'
        },
        versionsRoute,
        uploadRoute
      ];
    } else {
      routes = [filesRoute, sharesRoute, recycleRoute, devicesRoute, versionsRoute, uploadRoute];
    }

    var roleText = user.is_admin ? '（管理员）' : '';

    var schema = {
      type: 'admin',
      props: {
        title: '文件共享',
        subtitle: 'WebDAV 文件服务',
        brandTitle: '文件共享',
        brandLogo: 'mdi-web',
        minHeight: 560
      },
      content: {
        actions: [
          { type: 'text', props: { text: user.username + roleText, size: 'small', color: 'medium-emphasis' } },
          {
            type: 'button',
            props: { text: '退出登录', variant: 'text', size: 'small', prependIcon: 'mdi-lock-outline' },
            onEvent: {
              click: {
                actions: [
                  { type: 'request', props: { api: { method: 'POST', url: CLD_BASE + '/api/logout' } } },
                  { type: 'custom', props: { name: 'afterLogout' } }
                ]
              }
            }
          }
        ],
        tabs: [{ type: 'page-tabs' }],
        body: [{ type: 'outlet' }]
      }
    };

    return BuddingSDK.embed(root, schema, {
      routes: routes,
      routerMode: 'hash',
      documentTitle: '{title} · 文件共享',
      helpers: helpers,
      renderers: rbacRenderers(),
      actions: Object.assign({
        afterLogout: function () { boot('logout'); },
        // 生成设备令牌：在 Budding 弹窗作用域内完成「提交 → 展示一次性令牌」，不再使用 window.prompt/alert
        createDevice: function (args, ctx) {
          var name = String(ctx.scope.get('deviceName') || '').trim() || 'Windows 客户端';
          ctx.scope.set('deviceErr', '');
          ctx.scope.set('deviceBusy', true);
          return fetch(CLD_BASE + '/api/me/devices', {
            method: 'POST',
            credentials: 'same-origin',
            headers: { 'Content-Type': 'application/json', 'Accept': 'application/json' },
            body: JSON.stringify({ name: name })
          }).then(function (r) {
            return r.json().catch(function () { return null; }).then(function (j) { return { ok: r.ok, status: r.status, j: j }; });
          }).then(function (x) {
            ctx.scope.set('deviceBusy', false);
            if (!x.ok || !x.j || x.j.code !== 0) {
              ctx.scope.set('deviceErr', '创建失败：' + ((x.j && x.j.msg) || ('请求失败 (HTTP ' + x.status + ')')));
              return false;
            }
            var d = x.j.data || {};
            ctx.scope.set('token', d.token || '');
            ctx.scope.set('tokenHint', d.hint || '');
            ctx.scope.set('deviceName', (d.device && d.device.name) || name);
            return true;
          }).catch(function (e) {
            ctx.scope.set('deviceBusy', false);
            ctx.scope.set('deviceErr', '创建失败：' + (e && e.message ? e.message : String(e)));
            return false;
          });
        },
        // 分块上传：开始上传 / 取消 / 续传（Budding 的 file.uploadApi 不支持分片与进度回调，见 docs 中上游反馈项）
        upStart: function (args, ctx) {
          if (upState.running) return false;
          var f = pickLocalFile(ctx.scope);
          if (!f) { ctx.scope.set('upErr', '请先选择文件'); return false; }
          var target = uploadTarget(ctx.scope.get('target'), f.name);
          var chunkSize = parseInt(ctx.scope.get('chunkSize') || '4194304', 10) || 4194304;
          ctx.scope.set('upErr', '');
          ctx.scope.set('upPercent', 0);
          ctx.scope.set('upText', '正在创建上传会话…');
          ctx.scope.set('uploading', true);
          upState.running = true;
          return apiJson(CLD_BASE + '/api/uploads', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ path: target, total_size: f.size, chunk_size: chunkSize })
          }).then(function (s) {
            ctx.scope.set('upText', '上传会话已创建：' + s.chunk_count + ' 个分片');
            upState.running = false;
            return new Promise(function (resolve) {
              runUpload(s, f, new Set(s.uploaded || []), ctx.scope, resolve);
            });
          }).catch(function (e) {
            upState.running = false;
            ctx.scope.set('uploading', false);
            ctx.scope.set('upErr', '创建上传会话失败：' + (e && e.message ? e.message : String(e)));
            return false;
          });
        },
        upAbort: function (args, ctx) {
          upState.abort = true;
          if (upState.xhr) { try { upState.xhr.abort(); } catch (e) {} }
          return true;
        },
        upResume: function (args, ctx) {
          var s = args && args.session;
          if (!s || !s.id) return false;
          if (upState.running) { ctx.scope.set('upErr', '当前有上传正在进行，请先取消或等待完成'); return false; }
          return new Promise(function (resolve) {
            var inp = document.createElement('input');
            inp.type = 'file';
            inp.style.display = 'none';
            inp.onchange = function () {
              var f = inp.files && inp.files[0];
              try { inp.remove(); } catch (e) {}
              if (!f) { resolve(false); return; }
              if (f.size !== s.total_size) {
                ctx.scope.set('upErr', '选择的文件大小与原会话不一致（需要 ' + fmtSize(s.total_size) + '，当前 ' + fmtSize(f.size) + '）');
                resolve(false);
                return;
              }
              ctx.scope.set('upErr', '');
              ctx.scope.set('upProgressPath', s.path || '');
              runUpload(s, f, new Set(s.uploaded || []), ctx.scope, resolve);
            };
            document.body.appendChild(inp);
            inp.click();
          });
        }
      }, extraActions),
      platform: { clipboard: { writeText: copyText } },
      locale: 'zh-CN',
      theme: { primary: '#1565c0' }
    })
      .then(function (handle) {
        currentInstance = handle && handle.instance ? handle.instance : null;
      })
      .catch(function (e) { showError(e && e.message ? e.message : String(e)); });
  }

  window.addEventListener('DOMContentLoaded', function () {
    if (typeof BuddingSDK === 'undefined') {
      showError('Budding 运行时未加载（' + CLD_BASE + '/web/budding.js）');
      return;
    }
    boot('init');
  });
})();
