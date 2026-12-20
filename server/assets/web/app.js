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
    permSummary: permSummary,
    absUrl: function (record) {
      try { return window.location.origin + (record && record.url ? record.url : ''); } catch (e) { return record && record.url ? record.url : ''; }
    },
    enc: function (s) { return encodeURIComponent(String(s == null ? '' : s)); }
  };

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
        }
      ];
    } else {
      routes = [filesRoute, sharesRoute, recycleRoute, devicesRoute];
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
      actions: {
        afterLogout: function () { boot('logout'); },
        // 整页跳转（如 /.cld/web/versions.html）：绕开 hash 路由，直接改浏览器地址
        openPage: function (params) {
          var url = params && params.url ? String(params.url) : '';
          if (!url || url.charAt(0) !== '/' || url.charAt(1) === '/') return;
          window.location.href = url;
        },
        createDevice: function () {
          var name = window.prompt('设备名称（例如：办公室电脑 / 笔记本电脑）', 'Windows 客户端');
          if (name === null) return;
          fetch(CLD_BASE + '/api/me/devices', {
            method: 'POST',
            credentials: 'same-origin',
            headers: { 'Content-Type': 'application/json', 'Accept': 'application/json' },
            body: JSON.stringify({ name: name })
          }).then(function (r) {
            return r.json().catch(function () { return null; }).then(function (j) { return { ok: r.ok, j: j }; });
          }).then(function (x) {
            if (!x.ok || !x.j || x.j.code !== 0) {
              window.alert('创建失败：' + (x.j && x.j.msg ? x.j.msg : '未知错误'));
              return;
            }
            window.prompt('设备令牌（只显示一次，请立即复制保存；可用于客户端密码或 Bearer 令牌）：', x.j.data.token);
            boot('devices');
          }).catch(function (e) {
            window.alert('创建失败：' + (e && e.message ? e.message : String(e)));
          });
        }
      },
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
