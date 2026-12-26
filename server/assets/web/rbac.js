/*
 * 角色与权限页 / 用户管理页的宿主辅助层（Budding 1.9.16 原生 Schema 的 helpers + 自定义动作）。
 *
 * UI 结构写在 pages/roles.json 与 pages/admin-users.json（原生组件：page / card / each /
 * drawer / form / dialog / tree-view / transfer / checkbox / table / chip 等），本文件只保留
 * 「表达式无法表达的真实计算」：有效权限合并、继承匹配、成员头像、删除确认文案，以及
 * 需要异步请求服务端校验「目录是否存在」的自定义动作 rbacManualAdd。
 * 所有业务语义仍以服务端 /.cld/api/admin/* 为准。
 */
(function () {
  'use strict';

  // ---------------- 基础工具 ----------------

  function permLabel(perm) {
    return perm === 'rw' ? '读写' : '只读';
  }

  function permDesc(perm) {
    return perm === 'rw' ? '含子目录：可浏览、上传、修改与删除' : '含子目录：可浏览与下载，不可修改';
  }

  function normDir(p) {
    if (!p) return '/';
    p = String(p).trim().replace(/\\/g, '/');
    if (p.charAt(0) !== '/') p = '/' + p;
    p = p.replace(/\/+/g, '/');
    if (p.length > 1 && p.charAt(p.length - 1) === '/') p = p.slice(0, -1);
    return p;
  }

  function rbacErrText(err) {
    var msg = (err && err.message) ? String(err.message) : '网络错误，请稍后重试';
    return msg.replace(/^HTTP\s+\d{3}\s*:\s*/i, '');
  }

  // ---------------- 权限规则计算（与服务端合并语义一致） ----------------

  function sortRules(rules) {
    return (rules || []).slice().sort(function (a, b) {
      return a.path === '/' ? -1 : (b.path === '/' ? 1 : String(a.path).localeCompare(String(b.path)));
    });
  }

  function ruleCovers(rulePath, target) {
    if (rulePath === '/') return true;
    return target === rulePath || target.indexOf(rulePath + '/') === 0;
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

  // 规则列表编辑（角色权限 / 个人附加权限共用；返回新数组，不改原数组）
  function permAddRules(rules, paths, perm) {
    var list = sortRules(rules);
    (paths || []).forEach(function (p) {
      list = list.filter(function (r) { return r.path !== p; });
      list.push({ path: p, perm: perm === 'rw' ? 'rw' : 'ro' });
    });
    return sortRules(list);
  }

  function permSet(rules, path, perm) {
    return permAddRules(rules, [path], perm);
  }

  function permRemove(rules, path) {
    return (rules || []).filter(function (r) { return r.path !== path; });
  }

  function emptyList() {
    return [];
  }

  function toStrList(v) {
    if (Array.isArray(v)) return v.map(String);
    if (typeof v === 'string' && v) return [v];
    return [];
  }

  function togglePicked(picked, id, checked) {
    var list = toStrList(picked);
    var key = String(id);
    var i = list.indexOf(key);
    if (checked) {
      if (i < 0) list.push(key);
    } else if (i >= 0) {
      list.splice(i, 1);
    }
    return list;
  }

  // ---------------- 角色辅助 ----------------

  function roleDraft(role) {
    return {
      name: role ? (role.name || '') : '',
      description: role ? (role.description || '') : '',
      permissions: role ? sortRules(role.permissions) : []
    };
  }

  function roleNameDup(name, roles, roleId) {
    var n = String(name || '').trim().toLowerCase();
    if (!n) return '';
    var dup = (roles || []).some(function (r) {
      if (roleId != null && Number(r.id) === Number(roleId)) return false;
      return String(r.name || '').toLowerCase() === n;
    });
    return dup ? ('已存在同名角色「' + String(name).trim() + '」，请换一个名称') : '';
  }

  function roleHintText(builtinKey) {
    if (builtinKey === 'admin') return '系统角色不可重命名或删除；其权限固定为全部目录读写。';
    if (builtinKey) return '系统角色不可重命名或删除；目录权限可由管理员调整。';
    return '';
  }

  function roleMemberIds(roles, roleId) {
    var r = roleById(roles, roleId);
    return r ? (r.member_ids || []).slice() : [];
  }

  function pickedText(list) {
    var arr = toStrList(list);
    if (!arr.length) return '尚未选择目录';
    var s = '';
    for (var i = 0; i < arr.length; i++) s += (i ? '、' : '') + arr[i];
    return '已选 ' + arr.length + ' 个目录：' + s;
  }

  function roleStats(roles, users) {
    var list = roles || [];
    var totalCustom = list.filter(function (r) { return !r.builtin_key; }).length;
    var totalRules = list.reduce(function (n, r) { return n + ((r.permissions || []).length); }, 0);
    return '共 ' + list.length + ' 个角色（' + totalCustom + ' 个自定义）· ' + totalRules + ' 条目录权限规则 · ' + ((users || []).length) + ' 位用户';
  }

  function roleItems(roles) {
    return (roles || []).map(function (r) {
      return { title: r.name + (r.builtin_key ? '（系统角色）' : ''), value: r.id };
    });
  }

  function roleSummaryLine(role) {
    if (!role) return '';
    var perms;
    if (role.builtin_key === 'admin') perms = '全部目录 · 读写';
    else if ((role.permissions || []).length) {
      perms = sortRules(role.permissions).map(function (p) { return p.path + ' ' + permLabel(p.perm); }).join('、');
    } else perms = '未配置目录权限';
    return role.name + '：' + perms;
  }

  function defaultRoleIds(roles) {
    var list = roles || [];
    for (var i = 0; i < list.length; i++) {
      if (list[i].builtin_key === 'member') return [list[i].id];
    }
    return list.length ? [list[0].id] : [];
  }

  // ---------------- 成员 / 删除文案 ----------------

  function userHasRoleId(u, roleId) {
    return !!(u && (u.roles || []).some(function (r) { return Number(r.id) === Number(roleId); }));
  }

  function roleMembers(role, users) {
    var ids = (role && role.member_ids) || [];
    return (users || []).filter(function (u) {
      return ids.some(function (id) { return Number(id) === Number(u.id); });
    });
  }

  function memberAvatars(role, users) {
    return roleMembers(role, users).map(function (u) {
      return { text: firstChar(u.username), color: colorFor(u.username), alt: u.username };
    });
  }

  function deleteRoleText(role, users) {
    if (!role) return '';
    var members = roleMembers(role, users);
    var names = members.map(function (u) { return u.username; });
    var sole = members.filter(function (u) {
      return (u.roles || []).filter(function (r) { return Number(r.id) !== Number(role.id); }).length === 0;
    });
    var soleNames = sole.map(function (u) { return u.username; });
    var txt = '确定删除角色「' + role.name + '」吗？';
    if (members.length) {
      txt += '该角色当前有 ' + members.length + ' 位成员（' + names.join('、') + '）。删除后，他们将失去该角色带来的目录权限';
      if (sole.length) txt += '；其中 ' + soleNames.join('、') + ' 仅属于该角色，将自动转为「普通成员」角色';
      txt += '。';
    } else {
      txt += '该角色当前没有成员。';
    }
    return txt + '此操作不可撤销。';
  }

  function deleteRoleSuccess(role, users) {
    if (!role) return '已删除角色';
    var members = roleMembers(role, users);
    var soleNames = members.filter(function (u) {
      return (u.roles || []).filter(function (r) { return Number(r.id) !== Number(role.id); }).length === 0;
    }).map(function (u) { return u.username; });
    return '已删除角色「' + role.name + '」' + (soleNames.length ? '，' + soleNames.join('、') + ' 已转入普通成员' : '');
  }

  // ---------------- 目录树 / 测试器 ----------------

  function dirOptions(tree) {
    var out = [{ title: '/', value: '/' }];
    (function walk(nodes) {
      (nodes || []).forEach(function (n) {
        if (n.path && n.path !== '/') out.push({ title: n.path, value: n.path });
        walk(n.children);
      });
    })(tree);
    out.sort(function (a, b) { return a.value === '/' ? -1 : (b.value === '/' ? 1 : a.value.localeCompare(b.value)); });
    return out;
  }

  // ---------------- 用户有效权限（预览 / 测试器 / 列表） ----------------

  function roleById(roles, id) {
    var list = roles || [];
    for (var i = 0; i < list.length; i++) if (Number(list[i].id) === Number(id)) return list[i];
    return null;
  }

  function effRules(roles, roleIds, perms) {
    var rs = (roleIds || []).map(function (id) { return roleById(roles, id); }).filter(Boolean);
    var isAdmin = rs.some(function (r) { return r.builtin_key === 'admin'; });
    if (isAdmin) {
      return { admin: true, rules: [{ path: '全部目录', perm: 'rw', sources: ['系统管理员'] }] };
    }
    var sources = [];
    rs.forEach(function (r) {
      (r.permissions || []).forEach(function (p) {
        sources.push({ path: p.path, perm: p.perm, source: '角色「' + r.name + '」' });
      });
    });
    (perms || []).forEach(function (p) { sources.push({ path: p.path, perm: p.perm, source: '个人附加' }); });
    return { admin: false, rules: mergeSources(sources) };
  }

  function previewChips(roles, roleIds, perms) {
    return effRules(roles, roleIds, perms).rules;
  }

  function previewSources(roles, roleIds, perms) {
    var eff = effRules(roles, roleIds, perms);
    if (eff.admin) return ['系统管理员：拥有全部目录的读写权限，并可进入管理后台。'];
    var lines = [];
    (roleIds || []).forEach(function (id) {
      var r = roleById(roles, id);
      if (!r || !(r.permissions || []).length) return;
      lines.push('角色「' + r.name + '」：' + sortRules(r.permissions).map(function (p) {
        return p.path + '（' + permLabel(p.perm) + '）';
      }).join('、'));
    });
    if ((perms || []).length) {
      lines.push('个人附加权限：' + sortRules(perms).map(function (p) {
        return p.path + '（' + permLabel(p.perm) + '）';
      }).join('、'));
    }
    if (!lines.length) lines.push('尚未分配任何有目录权限的角色，该用户将无法访问任何目录。');
    return lines;
  }

  function testerResult(roles, roleIds, perms, target) {
    var eff = effRules(roles, roleIds, perms);
    if (eff.admin) return '可读写 · 系统管理员角色拥有全部目录的读写权限';
    var path = normDir(target || '/');
    var hit = evalDir(eff.rules, path);
    if (!hit) return '不可访问 · 未命中任何权限规则，该目录对此用户不可见';
    return (hit.rule.perm === 'rw' ? '可读写' : '只读') + ' · 命中规则 ' + hit.rule.path +
      '（' + hit.rule.sources.join('、') + '）' + (hit.inherited ? '，子目录继承' : '，精确匹配');
  }

  function userEffChips(user) {
    if (!user) return [];
    if (user.effective_admin) return [{ path: '全部目录', perm: 'rw', sources: ['系统管理员'] }];
    return sortRules(user.effective_perms);
  }

  function effSummary(user) {
    if (!user) return '';
    if (user.effective_admin) return '系统管理员角色';
    var bits = [];
    var roles = user.roles || [];
    if (roles.length) bits.push('来自 ' + roles.length + ' 个角色');
    var direct = (user.perms || []).length;
    if (direct) bits.push('个人附加 ' + direct + ' 项');
    return bits.join(' + ') || '—';
  }

  function roleIdsOf(user) {
    return user ? (user.roles || []).map(function (r) { return r.id; }) : [];
  }

  function sortRoleIds(ids, roles) {
    var order = (roles || []).map(function (r) { return Number(r.id); });
    return (ids || []).map(Number).slice().sort(function (a, b) {
      var ia = order.indexOf(a); var ib = order.indexOf(b);
      if (ia < 0) ia = 1e6; if (ib < 0) ib = 1e6;
      return ia - ib;
    });
  }

  function sortedPerms(perms) {
    return sortRules(perms || []);
  }

  function hasDirect(user) {
    return !!((user && user.perms) || []).length;
  }

  function validateUserRoles(ids, user, users, roles) {
    var list = (ids || []).map(Number);
    var adminRole = (roles || []).filter(function (r) { return r.builtin_key === 'admin'; })[0];
    var hadAdmin = !!(user && (user.roles || []).some(function (r) { return r.builtin_key === 'admin'; }));
    var hasAdmin = !!(adminRole && list.indexOf(Number(adminRole.id)) >= 0);
    if (hadAdmin && !hasAdmin) {
      var cnt = (users || []).filter(function (u) {
        return (u.roles || []).some(function (r) { return r.builtin_key === 'admin'; });
      }).length;
      if (cnt <= 1) return '至少保留一名管理员，不能移除最后一位管理员的「系统管理员」角色';
    }
    if (!list.length) return '请至少为该用户分配一个角色';
    return '';
  }

  function pwdCheck(v) {
    var s = String(v == null ? '' : v);
    if (!s) return '';
    return s.length < 4 ? '密码至少 4 位' : '';
  }

  function defaultTestPath(roles, roleIds, perms) {
    var eff = effRules(roles, roleIds, perms);
    if (eff.admin) return '/';
    return eff.rules.length ? eff.rules[0].path : '/';
  }

  function filterUsers(users, q) {
    var s = String(q || '').trim().toLowerCase();
    if (!s) return users || [];
    return (users || []).filter(function (u) {
      if (String(u.username || '').toLowerCase().indexOf(s) >= 0) return true;
      return (u.roles || []).some(function (r) { return String(r.name || '').toLowerCase().indexOf(s) >= 0; });
    });
  }

  function firstChar(name) {
    var arr = Array.from(String(name || '?').trim());
    return (arr[0] || '?').toUpperCase();
  }

  var COLORS = ['primary', 'secondary', 'success', 'info', 'warning', 'error'];
  function colorFor(name) {
    var s = String(name || '');
    var h = 0;
    for (var i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) >>> 0;
    return COLORS[h % COLORS.length];
  }

  function isSelf(id) {
    var me = window.__CLD_USER__;
    return !!(me && Number(me.id) === Number(id));
  }

  function lastAdminBlocked(user, users) {
    if (!user) return false;
    if (isSelf(user.id)) return true;
    var isAdmin = (user.roles || []).some(function (r) { return r.builtin_key === 'admin'; });
    if (!isAdmin) return false;
    var cnt = (users || []).filter(function (u) {
      return (u.roles || []).some(function (r) { return r.builtin_key === 'admin'; });
    }).length;
    return cnt <= 1;
  }

  // ---------------- 自定义动作 ----------------

  // 手动输入目录路径：格式校验 → 请求服务端确认目录存在 → 写入 rulesField 或 errField。
  // 描述符字段（pathField / permField / errField / rulesField）由调用方传入，
  // 因此角色权限编辑器与用户「个人附加权限」编辑器可复用同一动作。
  async function rbacManualAdd(args, ctx) {
    var scope = ctx.scope;
    var pathField = args.pathField || 'manualPath';
    var permField = args.permField || 'manualPerm';
    var errField = args.errField || 'manualErr';
    var rulesField = args.rulesField || 'permissions';
    function fail(msg) { scope.set(errField, msg); return false; }
    var raw = String(scope.get(pathField) || '').trim();
    var perm = String(scope.get(permField) || 'ro') === 'rw' ? 'rw' : 'ro';
    var rules = scope.get(rulesField) || [];
    if (!raw) return fail('请输入目录路径');
    if (raw.charAt(0) !== '/') return fail('路径需以 / 开头，例如 /财务部/2025年度');
    if (/[:@,]/.test(raw)) return fail('路径不能包含 : @ , 等字符');
    var segs = raw.split('/').filter(function (s) { return s !== ''; });
    if (segs.some(function (s) { return s === '.' || s === '..'; })) return fail('路径不能包含 . 或 ..');
    var path = '/' + segs.join('/');
    if ((rules || []).some(function (r) { return r.path === path; })) {
      return fail('该目录已在权限列表中，可直接修改其权限级别');
    }
    if (path !== '/') {
      var status = 0;
      try {
        var r = await fetch(window.__CLD_BASE__ + '/api/admin/dirs?path=' + encodeURIComponent(path), {
          credentials: 'same-origin', headers: { Accept: 'application/json' }
        });
        status = r.status;
      } catch (e) {
        return fail('校验目录失败：' + (e && e.message ? e.message : '网络错误'));
      }
      if (status === 404) return fail('目录不存在：' + path + '。请检查拼写，或使用「添加目录」从目录树选择');
      if (status < 200 || status >= 300) return fail('校验目录失败：HTTP ' + status);
    }
    scope.set(errField, '');
    scope.set(rulesField, permAddRules(rules, [path], perm));
    scope.set(pathField, '');
    return true;
  }

  window.CldRbac = {
    helpers: {
      permLabel: permLabel,
      permDesc: permDesc,
      sortRules: sortRules,
      roleDraft: roleDraft,
      roleNameDup: roleNameDup,
      roleHintText: roleHintText,
      roleMemberIds: roleMemberIds,
      pickedText: pickedText,
      roleStats: roleStats,
      roleItems: roleItems,
      roleSummaryLine: roleSummaryLine,
      defaultRoleIds: defaultRoleIds,
      memberAvatars: memberAvatars,
      deleteRoleText: deleteRoleText,
      deleteRoleSuccess: deleteRoleSuccess,
      permSet: permSet,
      permRemove: permRemove,
      permAddRules: permAddRules,
      togglePicked: togglePicked,
      emptyList: emptyList,
      dirOptions: dirOptions,
      rbacErrText: rbacErrText,
      previewChips: previewChips,
      previewSources: previewSources,
      testerResult: testerResult,
      userEffChips: userEffChips,
      effSummary: effSummary,
      roleIdsOf: roleIdsOf,
      sortRoleIds: sortRoleIds,
      sortedPerms: sortedPerms,
      hasDirect: hasDirect,
      validateUserRoles: validateUserRoles,
      pwdCheck: pwdCheck,
      defaultTestPath: defaultTestPath,
      filterUsers: filterUsers,
      firstChar: firstChar,
      colorFor: colorFor,
      isSelf: isSelf,
      lastAdminBlocked: lastAdminBlocked
    },
    actions: {
      rbacManualAdd: rbacManualAdd
    }
  };
})();
