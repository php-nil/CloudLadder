use super::*;
use rusqlite::params;
use super::schema::SCHEMA_VERSION;

#[test]
fn password_hash_roundtrip() {
    let h = hash_password("secret123").unwrap();
    assert!(h.starts_with("$6$"));
    assert!(verify_password_hash("secret123", &h));
    assert!(!verify_password_hash("wrong", &h));
}

#[test]
fn smb_credentials_follow_password_lifecycle() {
    let dir = std::env::temp_dir().join(format!("share-store-smb-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("t.db")).unwrap();
    let u = store.create_user("alice", "pass1234", false, &[]).unwrap();
    let creds = store.smb_credentials().unwrap();
    assert_eq!(creds.len(), 1);
    assert_eq!(creds[0].0, "alice");
    assert_eq!(creds[0].1, crate::utils::nt_hash("pass1234"));
    assert!(store.users_without_smb_credentials().is_empty());

    store.update_user(u.id, Some("newpass"), None, None).unwrap();
    let creds = store.smb_credentials().unwrap();
    assert_eq!(creds[0].1, crate::utils::nt_hash("newpass"));

    store.delete_user(u.id).unwrap();
    assert!(store.smb_credentials().unwrap().is_empty());
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn store_crud() {
    let dir = std::env::temp_dir().join(format!("share-store-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("t.db")).unwrap();
    let u = store
        .create_user("alice", "pass1234", false, &[PermInfo { path: "/team".into(), perm: "rw".into() }])
        .unwrap();
    assert_eq!(u.username, "alice");
    assert!(store.verify_password("alice", "pass1234").is_some());
    assert!(store.verify_password("alice", "bad").is_none());
    let accounts = store.auth_accounts().unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].username, "alice");
    assert!(accounts[0].password_hash.starts_with("$6$"));
    assert_eq!(accounts[0].perms.len(), 1);
    assert_eq!(accounts[0].perms[0].path, "/team");
    assert_eq!(accounts[0].perms[0].perm, "rw");
    let admin = store.create_user("admin", "admin123", true, &[]).unwrap();
    let accounts = store.auth_accounts().unwrap();
    assert_eq!(accounts.len(), 2);
    let admin_entry = accounts.iter().find(|a| a.username == admin.username).unwrap();
    assert_eq!(admin_entry.perms.len(), 1);
    assert_eq!(admin_entry.perms[0].path, "/");
    assert_eq!(admin_entry.perms[0].perm, "rw");
    store.create_user("nobody", "pass1234", false, &[]).unwrap();
    assert_eq!(store.auth_accounts().unwrap().len(), 2, "无权限普通用户不进入鉴权账号表");
    let sessions = store.create_session(u.id, 3600).unwrap();
    assert_eq!(store.get_session(&sessions).unwrap().username, "alice");
    store.add_log(Some("alice"), "PUT", "/team/a.txt", 201, "127.0.0.1");
    let (total, logs) = store.list_logs(10, 0, Some("alice"), None).unwrap();
    assert_eq!(total, 1);
    assert_eq!(logs[0].status, 201);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn schema_v2_tables_created() {
    let dir = std::env::temp_dir().join(format!("cld-store-v2-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("t.db")).unwrap();
    assert_eq!(store.schema_version(), SCHEMA_VERSION);
    for table in [
        "users",
        "perms",
        "sessions",
        "logs",
        "meta",
        "versions",
        "recycle",
        "shares",
        "upload_sessions",
        "upload_chunks",
        "quotas",
        "devices",
        "changes",
        "file_owners",
        "roles",
        "role_perms",
        "user_roles",
    ] {
        assert!(store.has_table(table), "missing table {table}");
    }
    let roles = store.list_roles().unwrap();
    assert_eq!(roles.len(), 2, "内置角色应初始化为 2 个");
    assert_eq!(roles[0].builtin_key.as_deref(), Some("admin"));
    assert_eq!(roles[1].builtin_key.as_deref(), Some("member"));
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_db_without_user_version_migrates() {
    let dir = std::env::temp_dir().join(format!("cld-store-legacy-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("legacy.db");
    {
        // 模拟 M2 之前的老库：只有 users 表与一条管理员记录，user_version = 0。
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE users (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                username TEXT NOT NULL UNIQUE COLLATE NOCASE,
                password_hash TEXT NOT NULL,
                is_admin INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL
            );
            INSERT INTO users(username, password_hash, is_admin, created_at)
            VALUES('legacy', '$6$legacyhash', 1, 100);
            "#,
        )
        .unwrap();
    }
    let store = Store::open(&db).unwrap();
    assert_eq!(store.schema_version(), SCHEMA_VERSION);
    let user = store.get_user("legacy").expect("existing user must survive migration");
    assert!(user.is_admin);
    assert!(store.has_table("versions"));
    assert!(store.has_table("recycle"));
    assert!(store.has_table("file_owners"));
    // v7 迁移：存量用户 nt_hash 为空，需重设密码后才能用 SMB 登录
    assert!(store.smb_credentials().unwrap().is_empty());
    assert_eq!(store.users_without_smb_credentials(), vec!["legacy".to_string()]);
    drop(store);
    // 再次打开幂等，不重复建表报错、不丢数据。
    let store = Store::open(&db).unwrap();
    assert_eq!(store.schema_version(), SCHEMA_VERSION);
    assert!(store.get_user("legacy").is_some());
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn newer_schema_version_is_rejected() {
    let dir = std::env::temp_dir().join(format!("cld-store-future-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("future.db");
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("PRAGMA user_version = 99;").unwrap();
    }
    let err = match Store::open(&db) {
        Ok(_) => panic!("expected schema version error"),
        Err(e) => e.to_string(),
    };
    assert!(err.contains("高于当前程序支持"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn schema_v3_to_v4_migration_preserves_access() {
    let dir = std::env::temp_dir().join(format!("cld-store-v3v4-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("v3.db");
    {
        // 模拟 v3 数据库：users/perms 存量数据 + user_version = 3
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE users (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                username TEXT NOT NULL UNIQUE COLLATE NOCASE,
                password_hash TEXT NOT NULL,
                is_admin INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE perms (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                path TEXT NOT NULL,
                perm TEXT NOT NULL CHECK(perm IN ('ro','rw')),
                UNIQUE(user_id, path)
            );
            CREATE TABLE sessions (
                token TEXT PRIMARY KEY,
                user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                expires_at INTEGER NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE logs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                ts INTEGER NOT NULL,
                username TEXT NOT NULL DEFAULT '',
                method TEXT NOT NULL,
                path TEXT NOT NULL,
                status INTEGER NOT NULL,
                ip TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            INSERT INTO users(id, username, password_hash, is_admin, created_at) VALUES
                (1, 'root', '$6$hash1', 1, 100),
                (2, 'alice', '$6$hash2', 0, 101),
                (3, 'bob', '$6$hash3', 0, 102);
            INSERT INTO perms(user_id, path, perm) VALUES
                (2, '/docs', 'ro'),
                (2, '/team', 'rw'),
                (3, '/pub', 'ro');
            PRAGMA user_version = 3;
            "#,
        )
        .unwrap();
    }
    let store = Store::open(&db).unwrap();
    assert_eq!(store.schema_version(), SCHEMA_VERSION);
    let roles = store.list_roles().unwrap();
    assert_eq!(roles.len(), 2);
    let admin_role = roles.iter().find(|r| r.builtin_key.as_deref() == Some("admin")).unwrap();
    let member_role = roles.iter().find(|r| r.builtin_key.as_deref() == Some("member")).unwrap();
    assert_eq!(admin_role.member_count, 1);
    assert_eq!(member_role.member_count, 2);

    let root = store.get_user("root").unwrap();
    assert!(root.is_admin);
    let root_roles = store.user_roles(root.id).unwrap();
    assert_eq!(root_roles.len(), 1);
    assert_eq!(root_roles[0].builtin_key.as_deref(), Some("admin"));

    let alice = store.get_user("alice").unwrap();
    assert_eq!(alice.perms.len(), 2, "旧 perms 原样保留为个人附加权限");
    let alice_roles = store.user_roles(alice.id).unwrap();
    assert_eq!(alice_roles.len(), 1);
    assert_eq!(alice_roles[0].builtin_key.as_deref(), Some("member"));
    let eff = store.effective_perms(alice.id).unwrap();
    assert!(!eff.admin);
    assert_eq!(eff.rules.len(), 2);
    assert_eq!(eff.rules[0].path, "/docs");
    assert_eq!(eff.rules[0].perm, "ro");
    assert_eq!(eff.rules[0].sources, vec!["direct".to_string()]);
    assert_eq!(eff.rules[1].path, "/team");
    assert_eq!(eff.rules[1].perm, "rw");

    // 迁移后实际鉴权范围与旧行为一致
    let accounts = store.auth_accounts().unwrap();
    assert_eq!(accounts.len(), 3);
    let alice_acc = accounts.iter().find(|a| a.username == "alice").unwrap();
    assert_eq!(alice_acc.perms.len(), 2);
    let root_acc = accounts.iter().find(|a| a.username == "root").unwrap();
    assert_eq!(root_acc.perms[0].path, "/");
    assert_eq!(root_acc.perms[0].perm, "rw");
    drop(store);

    // 再次打开幂等：不重复建内置角色、不重复映射角色
    let store = Store::open(&db).unwrap();
    assert_eq!(store.list_roles().unwrap().len(), 2);
    assert_eq!(store.user_roles(alice.id).unwrap().len(), 1);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

fn perm(path: &str, perm: &str) -> PermInfo {
    PermInfo { path: path.to_string(), perm: perm.to_string() }
}

#[tokio::test]
async fn multi_role_union_subpath_override_and_direct_perms() {
    use crate::auth::AccessControl;
    use hyper::Method;
    use std::path::Path;
    let dir = std::env::temp_dir().join(format!("cld-store-rbac-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("t.db")).unwrap();

    // 向量 1：规则 /a ro + /a/b rw → /a/b 读写、/a/b/c 继承读写、/a 只读、/x 不可访问
    let r_over = store
        .create_role("覆盖规则", "", &[perm("/a", "ro"), perm("/a/b", "rw")])
        .unwrap();
    let u1 = store.create_user("u1", "pass1234", false, &[]).unwrap();
    store.set_user_roles(u1.id, &[r_over.id]).unwrap();
    let eff = store.effective_perms(u1.id).unwrap();
    assert_eq!(
        eff.rules.iter().map(|r| (r.path.as_str(), r.perm.as_str())).collect::<Vec<_>>(),
        vec![("/a", "ro"), ("/a/b", "rw")]
    );
    // 向量 2：同路径多角色取宽并合并来源
    let r_union1 = store
        .create_role("联合一", "", &[perm("/a", "rw"), perm("/p", "rw")])
        .unwrap();
    let r_union2 = store
        .create_role("联合二", "", &[perm("/a", "ro"), perm("/x", "ro")])
        .unwrap();
    let u2 = store.create_user("u2", "pass1234", false, &[]).unwrap();
    store.set_user_roles(u2.id, &[r_union1.id, r_union2.id]).unwrap();
    let eff2 = store.effective_perms(u2.id).unwrap();
    let rule_a = eff2.rules.iter().find(|r| r.path == "/a").unwrap();
    assert_eq!(rule_a.perm, "rw");
    assert_eq!(
        rule_a.sources,
        vec![format!("role:{}", r_union1.id), format!("role:{}", r_union2.id)]
    );
    assert!(eff2.rules.iter().any(|r| r.path == "/x" && r.perm == "ro"));
    // 向量 3：个人附加 /p ro + 角色 /p rw → /p 读写（来源含 direct）
    let u3 = store
        .create_user_with_roles("u3", "pass1234", Some(&[r_union1.id]), false, &[perm("/p", "ro")])
        .unwrap();
    let eff3 = store.effective_perms(u3.id).unwrap();
    let rule_p = eff3.rules.iter().find(|r| r.path == "/p").unwrap();
    assert_eq!(rule_p.perm, "rw");
    assert_eq!(
        rule_p.sources,
        vec![format!("role:{}", r_union1.id), "direct".to_string()]
    );

    // 通过 AccessControl 验证鉴权结果（与 WebDAV/API/SMB 共用同一份账号规则）
    let ac = AccessControl::from_accounts(&store.auth_accounts().unwrap()).unwrap();
    let root = Path::new(".");
    assert!(ac.can_access(Some("u1"), "a", &Method::GET, root).await, "/a 只读可读");
    assert!(!ac.can_access(Some("u1"), "a", &Method::PUT, root).await, "/a 只读不可写");
    assert!(ac.can_access(Some("u1"), "a/b/c.txt", &Method::PUT, root).await, "/a/b 子路径读写");
    assert!(ac.can_access(Some("u1"), "a/b/c.txt", &Method::GET, root).await);
    assert!(!ac.can_access(Some("u1"), "x/file.txt", &Method::GET, root).await, "未命中规则不可访问");
    assert!(ac.can_access(Some("u2"), "x/file.txt", &Method::GET, root).await, "角色并集命中 /x");
    assert!(!ac.can_access(Some("u2"), "x/file.txt", &Method::PUT, root).await);
    assert!(ac.can_access(Some("u2"), "a/file.txt", &Method::PUT, root).await, "同路径取宽 rw");
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn role_protections_and_delete_fallback() {
    let dir = std::env::temp_dir().join(format!("cld-store-roles-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("t.db")).unwrap();
    let admin_role = store.list_roles().unwrap().into_iter().find(|r| r.builtin_key.as_deref() == Some("admin")).unwrap();
    let member_role = store.list_roles().unwrap().into_iter().find(|r| r.builtin_key.as_deref() == Some("member")).unwrap();

    // 管理员角色固定：不可改权限/重命名/删除；member 可改权限但不可重命名/删除
    assert!(store.update_role(admin_role.id, None, None, Some(&[perm("/", "ro")])).is_err());
    assert!(store.update_role(admin_role.id, Some("改名"), None, None).is_err());
    assert!(store.delete_role(admin_role.id).is_err());
    assert!(store.update_role(member_role.id, Some("改名"), None, None).is_err());
    assert!(store.delete_role(member_role.id).is_err());
    let member_updated = store
        .update_role(member_role.id, None, Some("默认权限说明"), Some(&[perm("/public", "ro")]))
        .unwrap();
    assert_eq!(member_updated.permissions, vec![perm("/public", "ro")]);

    // 名称校验 / 重名 / 目录规则去重
    assert!(store.create_role("A", "", &[]).is_err());
    assert!(store.create_role("财务部", "", &[perm("/fin", "rw")]).unwrap().id > 0);
    assert!(store.create_role("财务部", "", &[]).unwrap_err().to_string().contains("已存在"));
    assert!(store.create_role("重复规则", "", &[perm("/a", "ro"), perm("/a/", "rw")]).is_err());

    let finance = store.list_roles().unwrap().into_iter().find(|r| r.name == "财务部").unwrap();
    let copied = store.copy_role(finance.id, None).unwrap();
    assert_eq!(copied.name, "财务部 副本");
    assert_eq!(copied.permissions, finance.permissions);
    let copied2 = store.copy_role(finance.id, None).unwrap();
    assert_eq!(copied2.name, "财务部 副本 2");

    // 删除角色兜底：仅属于该角色者自动转普通成员，仍有其他角色者仅解除
    let u1 = store.create_user("u1", "pass1234", false, &[]).unwrap();
    let u2 = store.create_user("u2", "pass1234", false, &[]).unwrap();
    store.set_user_roles(u1.id, &[finance.id]).unwrap();
    store.set_user_roles(u2.id, &[member_role.id, finance.id]).unwrap();
    // member 默认权限对所有属于 member 角色的成员生效
    let e1 = store.effective_perms(u1.id).unwrap();
    assert!(e1.rules.iter().any(|r| r.path == "/fin" && r.perm == "rw"));
    assert!(!e1.rules.iter().any(|r| r.path == "/public"));
    let e2 = store.effective_perms(u2.id).unwrap();
    assert!(e2.rules.iter().any(|r| r.path == "/fin" && r.perm == "rw"));
    assert!(e2.rules.iter().any(|r| r.path == "/public" && r.perm == "ro"));
    let moved = store.delete_role(finance.id).unwrap();
    assert_eq!(moved, vec!["u1".to_string()]);
    let r1 = store.user_roles(u1.id).unwrap();
    assert_eq!(r1.len(), 1);
    assert_eq!(r1[0].builtin_key.as_deref(), Some("member"));
    let r2 = store.user_roles(u2.id).unwrap();
    assert_eq!(r2.len(), 1);
    assert_eq!(r2[0].builtin_key.as_deref(), Some("member"));
    assert!(store.get_role(finance.id).unwrap().is_none());

    // 至少保留一名管理员 + 至少一个角色
    let a1 = store.create_user("admin1", "pass1234", true, &[]).unwrap();
    let a2 = store.create_user("admin2", "pass1234", true, &[]).unwrap();
    assert!(store.auth_accounts().unwrap().iter().find(|a| a.username == "admin1").unwrap().perms[0].path == "/");
    assert!(store.set_user_roles(a1.id, &[]).unwrap_err().to_string().contains("至少"));
    // 先给 admin2 加 member 角色，再移出 admin 角色组
    store.set_user_roles(a2.id, &[member_role.id, admin_role.id]).unwrap();
    store.set_role_members(admin_role.id, &[]).unwrap_err();
    store.set_role_members(admin_role.id, &[a1.id]).unwrap();
    // 此时仅剩 a1 一名管理员：移除其管理员角色被拒绝
    assert!(store.set_user_roles(a1.id, &[member_role.id]).unwrap_err().to_string().contains("至少保留一名管理员"));
    let a2_after = store.get_user_by_id(a2.id).unwrap();
    assert!(!a2_after.is_admin);
    assert_eq!(store.user_roles(a2.id).unwrap()[0].builtin_key.as_deref(), Some("member"));
    let a1_after = store.get_user_by_id(a1.id).unwrap();
    assert!(a1_after.is_admin);
    // u1 仅属于 member：从 member 移出将导致零角色，拒绝并指名
    let err = store.set_role_members(member_role.id, &[a2.id]).unwrap_err().to_string();
    assert!(err.contains("仅属于该角色") && err.contains("没有任何角色"), "{err}");
    assert!(store.delete_user(a1.id).unwrap_err().to_string().contains("至少保留一名管理员"));
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_role_flags_and_password_reset() {
    let dir = std::env::temp_dir().join(format!("cld-store-legacy-flags-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("t.db")).unwrap();
    let admin_role = store.list_roles().unwrap().into_iter().find(|r| r.builtin_key.as_deref() == Some("admin")).unwrap();
    let member_role = store.list_roles().unwrap().into_iter().find(|r| r.builtin_key.as_deref() == Some("member")).unwrap();
    let a = store.create_user("boss", "pass1234", true, &[]).unwrap();
    let _boss2 = store.create_user("boss2", "pass1234", true, &[]).unwrap();
    assert_eq!(store.user_roles(a.id).unwrap()[0].id, admin_role.id);
    // 旧接口 role_mode:"user"：移除 admin 角色，若没有其他角色则回到 member
    let demoted = store.update_user(a.id, None, Some(false), None).unwrap();
    assert!(!demoted.is_admin);
    let demoted_roles = store.user_roles(a.id).unwrap();
    assert_eq!(demoted_roles.len(), 1);
    assert_eq!(demoted_roles[0].id, member_role.id);
    assert_eq!(demoted_roles[0].builtin_key.as_deref(), Some("member"));
    // 再升级为管理员 + 改密：旧会话失效
    let token = store.create_session(a.id, 3600).unwrap();
    assert!(store.get_session(&token).is_some());
    let promoted = store.update_user(a.id, Some("newpass"), Some(true), None).unwrap();
    assert!(promoted.is_admin);
    assert!(store.get_session(&token).is_none(), "改密后旧会话应失效");
    assert!(store.verify_password("boss", "newpass").is_some());
    // 用户创建/更新 perms 仍表示个人附加权限
    let u = store
        .create_user_with_roles("carol", "pass1234", Some(&[member_role.id]), false, &[perm("/p", "ro")])
        .unwrap();
    assert_eq!(u.perms, vec![perm("/p", "ro")]);
    assert_eq!(store.effective_perms(u.id).unwrap().rules[0].sources, vec!["direct".to_string()]);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn version_objects_refcount_reconcile_and_adopt() {
    let dir = std::env::temp_dir().join(format!("cld-store-objects-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("t.db")).unwrap();
    let sha = "a".repeat(64);
    let sha2 = "b".repeat(64);
    let v1 = store.insert_version("/a", &sha, 10, 0, &sha, "alice", "").unwrap();
    let _v2 = store.insert_version("/a", &sha, 10, 0, &sha, "bob", "").unwrap();
    let other = store.insert_version("/b", &sha, 10, 0, &sha, "carol", "").unwrap();
    assert_eq!(store.get_object(&sha).unwrap().unwrap().refcount, 3);
    assert!(store.get_object(&sha).unwrap().unwrap().unlinked_at.is_none());

    // 裁剪 /a 只留最新一份：v1 释放引用，计数 3 -> 2
    let removed = store.prune_versions("/a", 1, None).unwrap();
    assert_eq!(removed.iter().map(|r| r.id).collect::<Vec<_>>(), vec![v1.id]);
    assert_eq!(store.get_object(&sha).unwrap().unwrap().refcount, 2);
    // 裁剪 /b 全部：计数 2 -> 1，仍被 /a 最新版引用
    let removed_b = store.prune_versions("/b", 0, None).unwrap();
    assert_eq!(removed_b.len(), 1);
    assert_eq!(removed_b[0].id, other.id);
    let obj = store.get_object(&sha).unwrap().unwrap();
    assert_eq!(obj.refcount, 1);
    assert!(obj.unlinked_at.is_none());
    // 裁剪 /a 最新一份：计数归零并记录 unlinked_at
    let _ = store.prune_versions("/a", 0, None).unwrap();
    let obj = store.get_object(&sha).unwrap().unwrap();
    assert_eq!(obj.refcount, 0);
    assert!(obj.unlinked_at.is_some());
    // 宽限期内不清理；过期后返回待删对象并删除元数据
    assert!(store.sweep_unlinked_objects(0).unwrap().is_empty());
    let swept = store.sweep_unlinked_objects(now_ts() + 10).unwrap();
    assert_eq!(swept, vec![sha.clone()]);
    assert!(store.get_object(&sha).unwrap().is_none());

    // 幂等插引：同一版本重复 adopt 不会重复计数
    let legacy = store.insert_version("/legacy", "v_legacy", 7, 0, "", "alice", "").unwrap();
    assert_eq!(store.list_legacy_versions().unwrap().len(), 1);
    assert!(store.get_object("v_legacy").unwrap().is_none(), "旧 blob_id 不建对象引用");
    store.adopt_version_object(legacy.id, &sha2).unwrap();
    store.adopt_version_object(legacy.id, &sha2).unwrap();
    assert!(store.list_legacy_versions().unwrap().is_empty());
    assert_eq!(store.get_object(&sha2).unwrap().unwrap().refcount, 1);
    let row = store.get_version("/legacy", 1).unwrap().unwrap();
    assert_eq!(row.blob_id, sha2);
    assert_eq!(row.sha256, sha2);

    // 对账：人为改坏 refcount 后按 versions 表重建
    {
        let conn = store.writer();
        conn.execute("UPDATE objects SET refcount = 99 WHERE sha256 = ?1", params![sha2])
            .unwrap();
    }
    store.reconcile_blob_refs().unwrap();
    assert_eq!(store.get_object(&sha2).unwrap().unwrap().refcount, 1);

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rw_split_reads_visibility_and_reader_readonly() {
    let dir = std::env::temp_dir().join(format!("cld-store-rw-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("t.db")).unwrap();
    store.set_meta("k", "v").unwrap();
    // 预热只读连接池（同时验证只读打开 WAL 库可用）
    assert_eq!(store.get_meta("k").as_deref(), Some("v"));
    {
        // 持有写连接互斥锁期间，只读池连接仍可查询（读不被写阻塞）
        let _w = store.writer();
        assert_eq!(store.get_meta("k").as_deref(), Some("v"));
    }
    // 只读连接拒绝写入：误用读连接会直接报错而不是悄悄写坏数据
    let reader = store.readers.checkout().unwrap();
    assert!(reader
        .execute("INSERT INTO meta(key, value) VALUES('x', 'y')", [])
        .is_err());
    drop(reader);
    assert_eq!(store.get_meta("x"), None);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn file_usage_under_is_index_friendly_and_excludes_siblings() {
    let dir = std::env::temp_dir().join(format!("cld-store-usage-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("t.db")).unwrap();
    store.set_file_owner("/sub", "alice", 1).unwrap();
    store.set_file_owner("/sub/a.bin", "alice", 10).unwrap();
    store.set_file_owner("/sub/nested/b.bin", "alice", 20).unwrap();
    store.set_file_owner("/sub.txt", "alice", 100).unwrap();
    store.set_file_owner("/sub0/c.bin", "alice", 1000).unwrap();
    store.set_file_owner("/sub-a/d.bin", "alice", 2000).unwrap();
    assert_eq!(store.file_usage_under("/sub").unwrap(), 31, "含精确路径与子路径，不含 /sub.txt、/sub0、/sub-a");
    assert_eq!(store.file_usage_under("/sub/").unwrap(), 31, "尾斜杠等价");
    assert_eq!(store.file_usage_under("/").unwrap(), 3131);
    assert_eq!(store.file_usage_under("").unwrap(), 3131);
    assert_eq!(store.file_usage_under("/missing").unwrap(), 0);

    // 查询计划必须命中 path 索引，不能退化为全表扫描
    let conn = store.reader();
    let mut stmt = conn
        .prepare(
            "EXPLAIN QUERY PLAN SELECT COALESCE(SUM(size), 0) FROM file_owners
             WHERE path = ?1 OR (path >= ?2 AND path < ?3)",
        )
        .unwrap();
    let plan: Vec<String> = stmt
        .query_map(params!["/sub", "/sub/", "/sub0"], |r| r.get::<_, String>(3))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    let plan_text = plan.join("\n");
    assert!(plan_text.contains("USING INDEX") || plan_text.contains("USING COVERING INDEX"), "{plan_text}");
    assert!(!plan_text.contains("SCAN file_owners"), "{plan_text}");
    drop(stmt);
    drop(conn);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn list_logs_filters_and_retention_prune() {
    let dir = std::env::temp_dir().join(format!("cld-store-logs-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("t.db")).unwrap();
    store.add_log(Some("alice"), "PUT", "/a.txt", 201, "10.0.0.1");
    store.add_log(Some("bob"), "GET", "/b.txt", 200, "10.0.0.2");
    store.add_log(Some("alice"), "GET", "/c.txt", 200, "10.0.0.3");
    store.add_log(Some("alice"), "GET", "/d.txt", 200, "10.0.0.4");

    let (total, rows) = store.list_logs(10, 0, Some("alice"), Some("GET")).unwrap();
    assert_eq!(total, 2);
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r.username == "alice" && r.method == "GET"));
    let (total, rows) = store.list_logs(1, 1, Some("alice"), Some("GET")).unwrap();
    assert_eq!(total, 2);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path, "/c.txt", "按 id 倒序：/d 第一、/c 第二");
    assert_eq!(store.list_logs(10, 0, None, Some("PUT")).unwrap().0, 1);
    assert_eq!(store.list_logs(10, 0, Some("bob"), None).unwrap().0, 1);
    assert_eq!(store.list_logs(10, 0, None, None).unwrap().0, 4);
    assert_eq!(store.list_logs(10, 0, Some("nobody"), None).unwrap().0, 0);

    // 保留期清理：只删 ts < cutoff 的行
    let old_ts = now_ts() - 100 * 86400;
    store
        .writer()
        .execute("UPDATE logs SET ts = ?1 WHERE path = '/a.txt'", params![old_ts])
        .unwrap();
    assert_eq!(store.prune_logs_before(now_ts() - 90 * 86400).unwrap(), 1);
    let (left, _) = store.list_logs(10, 0, None, None).unwrap();
    assert_eq!(left, 3);
    assert_eq!(store.prune_logs_before(now_ts() - 90 * 86400).unwrap(), 0, "重复裁剪幂等");
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn prune_changes_tracks_purged_watermark_idempotently() {
    let dir = std::env::temp_dir().join(format!("cld-store-changes-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("t.db")).unwrap();
    store.add_change("/a.txt", "put", "alice", "");
    let old_seq = store.latest_change_seq();
    store
        .writer()
        .execute("UPDATE changes SET ts = 1 WHERE seq = ?1", params![old_seq])
        .unwrap();
    store.add_change("/b.txt", "put", "bob", "");
    let new_seq = store.latest_change_seq();
    assert!(new_seq > old_seq);
    assert_eq!(store.changes_purged_seq(), 0);

    assert_eq!(store.prune_changes_before(1000).unwrap(), 1);
    assert_eq!(store.changes_purged_seq(), old_seq);
    let rows = store.list_changes(0, 100).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].seq, new_seq);
    // 幂等：再裁剪无新删除，水位不变
    assert_eq!(store.prune_changes_before(1000).unwrap(), 0);
    assert_eq!(store.changes_purged_seq(), old_seq);
    // 新写入的变更正常追加，继续裁剪推进水位
    store.add_change("/c.txt", "put", "carol", "");
    let c_seq = store.latest_change_seq();
    assert!(c_seq > new_seq);
    store
        .writer()
        .execute("UPDATE changes SET ts = 2 WHERE seq = ?1", params![new_seq])
        .unwrap();
    assert_eq!(store.prune_changes_before(1000).unwrap(), 1);
    assert_eq!(store.changes_purged_seq(), new_seq);
    // 再裁掉剩余行：表已空，但游标水位不回退（否则全量重扫拿到的游标仍被判过期）
    store
        .writer()
        .execute("UPDATE changes SET ts = 3 WHERE seq = ?1", params![c_seq])
        .unwrap();
    assert_eq!(store.prune_changes_before(1000).unwrap(), 1);
    assert_eq!(store.changes_purged_seq(), c_seq);
    assert_eq!(store.latest_change_seq(), c_seq);
    assert!(store.list_changes(0, 100).unwrap().is_empty());
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn storage_pragmas_apply_to_writer_and_readers() {
    let dir = std::env::temp_dir().join(format!("cld-store-pragma-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let settings = StorageSettings {
        synchronous: SynchronousMode::Normal,
        cache_size_kib: 8192,
        temp_store: TempStoreMode::File,
    };
    let store = Store::open_with_settings(&dir.join("t.db"), settings).unwrap();
    assert_eq!(store.storage_settings().synchronous, SynchronousMode::Normal);
    {
        let conn = store.writer();
        let sync: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
        assert_eq!(sync, 1, "NORMAL");
        let cache: i64 = conn.query_row("PRAGMA cache_size", [], |r| r.get(0)).unwrap();
        assert_eq!(cache, -8192);
        let temp: i64 = conn.query_row("PRAGMA temp_store", [], |r| r.get(0)).unwrap();
        assert_eq!(temp, 1, "FILE");
    }
    // 只读连接池新建的连接同样应用 PRAGMA
    {
        let conn = store.reader();
        let sync: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
        assert_eq!(sync, 1);
        let cache: i64 = conn.query_row("PRAGMA cache_size", [], |r| r.get(0)).unwrap();
        assert_eq!(cache, -8192);
        let temp: i64 = conn.query_row("PRAGMA temp_store", [], |r| r.get(0)).unwrap();
        assert_eq!(temp, 1);
    }
    // 默认配置：FULL + 4096 KiB + MEMORY
    let default_store = Store::open(&dir.join("d.db")).unwrap();
    {
        let conn = default_store.writer();
        let sync: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
        assert_eq!(sync, 2, "FULL");
        let cache: i64 = conn.query_row("PRAGMA cache_size", [], |r| r.get(0)).unwrap();
        assert_eq!(cache, -4096);
        let temp: i64 = conn.query_row("PRAGMA temp_store", [], |r| r.get(0)).unwrap();
        assert_eq!(temp, 2, "MEMORY");
    }
    drop(store);
    drop(default_store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn logs_batch_cached_count_and_keyset_pagination() {
    let dir = std::env::temp_dir().join(format!("cld-store-logp-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("t.db")).unwrap();
    let ts = now_ts();
    let entries: Vec<LogEntry> = (0..5)
        .map(|i| {
            LogEntry::new(
                Some(if i % 2 == 0 { "alice" } else { "bob" }),
                if i % 2 == 0 { "GET" } else { "PUT" },
                &format!("/f{i}.txt"),
                200,
                "10.0.0.1",
                ts + i,
            )
        })
        .collect();
    assert_eq!(store.add_logs_batch(&entries).unwrap(), 5);
    // 缓存总数：首次计算 + 后续插入增量维护
    assert_eq!(store.list_logs(10, 0, None, None).unwrap().0, 5);
    store.add_log(Some("alice"), "DELETE", "/old.txt", 204, "10.0.0.2");
    let (total, rows) = store.list_logs(10, 0, None, None).unwrap();
    assert_eq!(total, 6);
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[0].path, "/old.txt");
    // 过滤条件缓存同样增量维护
    assert_eq!(store.list_logs(10, 0, Some("alice"), Some("GET")).unwrap().0, 3);

    // 键集分页：id 倒序、无重叠、游标到最后为 None
    let (p1, next1) = store.list_logs_before(None, 2, None, None).unwrap();
    assert_eq!(p1.len(), 2);
    assert!(p1[0].id > p1[1].id);
    let next1 = next1.expect("还有下一页");
    assert_eq!(next1, p1[1].id);
    let (p2, next2) = store.list_logs_before(Some(next1), 2, None, None).unwrap();
    assert_eq!(p2.len(), 2);
    assert!(p2[0].id < next1);
    let (p3, next3) = store.list_logs_before(Some(next2.unwrap()), 2, None, None).unwrap();
    assert_eq!(p3.len(), 2, "总数 6，每页 2，共 3 页");
    assert_eq!(next3, None);
    let ids: Vec<i64> = p1.iter().chain(p2.iter()).chain(p3.iter()).map(|r| r.id).collect();
    let mut uniq = ids.clone();
    uniq.sort_unstable();
    uniq.dedup();
    assert_eq!(uniq.len(), 6);
    // 带过滤条件的键集分页
    let (fa, _) = store.list_logs_before(None, 10, Some("alice"), Some("GET")).unwrap();
    assert_eq!(fa.len(), 3);
    assert!(fa.iter().all(|r| r.username == "alice" && r.method == "GET"));

    // 裁剪后总数缓存清空并重算
    let old_ts = now_ts() - 100 * 86400;
    store
        .writer()
        .execute("UPDATE logs SET ts = ?1 WHERE path = '/f0.txt'", params![old_ts])
        .unwrap();
    assert_eq!(store.prune_logs_before(now_ts() - 90 * 86400).unwrap(), 1);
    assert_eq!(store.list_logs(10, 0, None, None).unwrap().0, 5);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn auth_caches_hit_and_invalidate_on_writes() {
    let dir = std::env::temp_dir().join(format!("cld-store-authcache-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("t.db")).unwrap();
    let u = store.create_user("alice", "pass1234", false, &[]).unwrap();

    // 密码校验缓存：第二次命中；改密后旧缓存立即失效
    assert!(store.verify_password_cached("alice", "pass1234").is_some());
    assert!(store.verify_password_cached("Alice", "pass1234").is_some(), "用户名大小写不敏感");
    assert!(store.metrics_snapshot().password_cache_hits >= 1);
    assert!(store.verify_password_cached("alice", "wrong").is_none());
    store
        .update_user_with_roles(u.id, Some("newpass1"), None, None, None)
        .unwrap();
    assert!(store.verify_password_cached("alice", "pass1234").is_none());
    assert!(store.verify_password_cached("alice", "newpass1").is_some());

    // 会话缓存：命中；注销后立即失效
    let token = store.create_session(u.id, 3600).unwrap();
    assert_eq!(store.get_session_cached(&token).map(|s| s.username), Some("alice".into()));
    assert_eq!(store.get_session_cached(&token).map(|s| s.username), Some("alice".into()));
    assert!(store.metrics_snapshot().session_cache_hits >= 1);
    store.delete_session(&token);
    assert!(store.get_session_cached(&token).is_none());

    // 设备令牌缓存：命中；吊销后立即失效
    let (dev, dtok) = store.create_device(u.id, "laptop").unwrap();
    assert!(store.device_user_cached(&dtok, None).is_some());
    assert!(store.device_user_cached(&dtok, None).is_some());
    assert!(store.device_user_cached(&dtok, Some("alice")).is_some());
    assert!(store.metrics_snapshot().device_cache_hits >= 1);
    assert!(store.revoke_device(Some(u.id), &dev.id).unwrap());
    assert!(store.device_user_cached(&dtok, None).is_none());
    assert!(store.device_user_cached(&dtok, Some("alice")).is_none());

    // 删除用户后所有缓存失效
    let token2 = store.create_session(u.id, 3600).unwrap();
    assert!(store.get_session_cached(&token2).is_some());
    store.delete_user(u.id).unwrap();
    assert!(store.get_session_cached(&token2).is_none());
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn blocking_offloads_store_calls_and_counts_metrics() {
    let dir = std::env::temp_dir().join(format!("cld-store-blocking-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("t.db")).unwrap();
    let missing = store.blocking(|s| s.get_meta("k")).await;
    assert_eq!(missing, None);
    store.set_meta("k", "v").unwrap();
    let got = store.blocking(|s| s.get_meta("k")).await;
    assert_eq!(got.as_deref(), Some("v"));
    let m = store.metrics_snapshot();
    assert!(m.blocking_calls >= 2);
    assert!(m.writer_locks >= 1);
    assert!(m.reader_checkouts >= 1);

    store.create_user("bob", "pass1234", false, &[]).unwrap();
    assert!(store
        .verify_password_async("bob".into(), "pass1234".into())
        .await
        .is_some());
    let hits_before = store.metrics_snapshot().password_cache_hits;
    assert!(store
        .verify_password_async("bob".into(), "pass1234".into())
        .await
        .is_some());
    assert!(
        store.metrics_snapshot().password_cache_hits > hits_before,
        "异步密码校验命中缓存时不重新计算 sha512-crypt"
    );
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn access_log_queue_batches_entries_into_store() {
    let dir = std::env::temp_dir().join(format!("cld-store-logq-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("t.db")).unwrap();
    let queue = AccessLogQueue::spawn(store.clone());
    let ts = now_ts();
    for i in 0..3 {
        queue.record(LogEntry::new(
            Some("alice"),
            "GET",
            &format!("/q{i}.txt"),
            200,
            "127.0.0.1",
            ts + i,
        ));
    }
    // 后台线程最多 100ms 刷一批；轮询等待落库
    let mut rows = Vec::new();
    for _ in 0..40 {
        rows = store.list_logs(10, 0, None, None).unwrap().1;
        if rows.len() == 3 {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(rows.len(), 3, "异步队列应在短时间后批量落库");
    assert_eq!(store.list_logs(10, 0, None, None).unwrap().0, 3);
    let snap = queue.snapshot();
    assert_eq!(snap.enqueued, 3);
    assert_eq!(snap.dropped, 0);
    assert_eq!(snap.inserted, 3);
    assert!(snap.batches >= 1);
    drop(queue);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
