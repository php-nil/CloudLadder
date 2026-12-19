# WebDAV 协议扩充与 Windows 客户端适配设计（v0.1 草案） — 数据模型（SQLite 增量）

> 所属主文档：[WebDAV 协议扩充与 Windows 客户端适配设计（v0.1 草案）](../webdav-extension-protocol-design.md)；本文档覆盖 §5。
> 返回主文档导航：[`../webdav-extension-protocol-design.md`](../webdav-extension-protocol-design.md)

---

## 5. 数据模型（SQLite 增量）

```sql
CREATE TABLE IF NOT EXISTS schema_meta (version INTEGER NOT NULL);  -- 迁移版本，启动时检查
-- 或沿用现有 meta 表 key='schema_version'

CREATE TABLE IF NOT EXISTS nodes (
  id         TEXT PRIMARY KEY,            -- 稳定 node_id（UUID/ULID）
  path       TEXT NOT NULL UNIQUE,        -- 相对共享根规范化路径（无首尾 /）
  is_dir     INTEGER NOT NULL,
  size       INTEGER NOT NULL DEFAULT 0,
  mtime      INTEGER NOT NULL,            -- 毫秒
  etag       TEXT,
  hash       TEXT,                        -- 懒计算缓存 "sha256:..."
  owner      TEXT,                        -- 创建者用户名/空
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  deleted_at INTEGER                      -- 软删（回收站期间）
);
CREATE INDEX IF NOT EXISTS idx_nodes_path ON nodes(path);

CREATE TABLE IF NOT EXISTS props (
  node_id    TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
  ns         TEXT NOT NULL,
  name       TEXT NOT NULL,
  value      TEXT NOT NULL,               -- XML 文本片段
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (node_id, ns, name)
);

CREATE TABLE IF NOT EXISTS locks (
  token      TEXT PRIMARY KEY,            -- opaquelocktoken 内 UUID 部分
  node_id    TEXT,
  path       TEXT NOT NULL,
  scope      TEXT NOT NULL CHECK(scope IN ('exclusive','shared')),
  depth      TEXT NOT NULL DEFAULT '0' CHECK(depth IN ('0','infinity')),
  owner_xml  TEXT,
  username   TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_locks_path ON locks(path);

CREATE TABLE IF NOT EXISTS changes (
  seq        INTEGER PRIMARY KEY AUTOINCREMENT,
  node_id    TEXT NOT NULL,
  op         TEXT NOT NULL,               -- created|modified|moved|deleted|restored|meta
  path       TEXT NOT NULL,
  old_path   TEXT,
  dir        INTEGER NOT NULL DEFAULT 0,
  etag       TEXT,
  ts         INTEGER NOT NULL,
  username   TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS versions (
  id         TEXT PRIMARY KEY,
  node_id    TEXT NOT NULL,
  no         INTEGER NOT NULL,
  storage    TEXT NOT NULL,               -- 相对 data_dir 的存储路径
  size       INTEGER NOT NULL,
  hash       TEXT,
  mtime      INTEGER NOT NULL,
  created_by TEXT,
  created_at INTEGER NOT NULL,
  comment    TEXT,
  UNIQUE(node_id, no)
);

CREATE TABLE IF NOT EXISTS trash (
  id         TEXT PRIMARY KEY,
  node_id    TEXT,
  orig_path  TEXT NOT NULL,
  kind       TEXT NOT NULL,               -- file|dir
  storage    TEXT NOT NULL,
  size       INTEGER NOT NULL DEFAULT 0,
  deleted_by TEXT,
  deleted_at INTEGER NOT NULL,
  expires_at INTEGER
);

CREATE TABLE IF NOT EXISTS devices (
  id          TEXT PRIMARY KEY,
  user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  name        TEXT NOT NULL,              -- 设备名（主机名/用户起名）
  secret_hash TEXT NOT NULL,              -- 设备密码哈希（与用户密码同算法）
  scopes      TEXT NOT NULL DEFAULT 'webdav,ext',
  created_at  INTEGER NOT NULL,
  last_used_at INTEGER,
  revoked_at  INTEGER
);

CREATE TABLE IF NOT EXISTS uploads (
  id          TEXT PRIMARY KEY,
  username    TEXT NOT NULL,
  dest_path   TEXT NOT NULL,
  total_size  INTEGER NOT NULL,
  chunk_size  INTEGER NOT NULL,
  sha256      TEXT,
  received    TEXT NOT NULL DEFAULT '[]', -- 已接收区间 JSON [[start,end],...]
  status      TEXT NOT NULL DEFAULT 'open', -- open|completed|aborted|expired
  created_at  INTEGER NOT NULL,
  expires_at  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS shares (
  id           TEXT PRIMARY KEY,
  token        TEXT NOT NULL UNIQUE,
  node_id      TEXT NOT NULL,
  path         TEXT NOT NULL,
  perm         TEXT NOT NULL CHECK(perm IN ('ro','rw')),
  password_hash TEXT,
  max_downloads INTEGER,
  download_count INTEGER NOT NULL DEFAULT 0,
  expires_at   INTEGER,
  created_by   TEXT NOT NULL,
  created_at   INTEGER NOT NULL,
  revoked_at   INTEGER
);

CREATE TABLE IF NOT EXISTS quotas (
  username   TEXT PRIMARY KEY,
  limit_bytes INTEGER NOT NULL DEFAULT 0  -- 0=不限
);

CREATE TABLE IF NOT EXISTS leases (
  id         TEXT PRIMARY KEY,
  username   TEXT NOT NULL,
  device_id  TEXT,
  scope_path TEXT NOT NULL,
  mode       TEXT NOT NULL,               -- read-cache|write-delegation
  expires_at INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);
```

迁移：启动时读 `meta.schema_version`，按增量脚本执行；旧库（当前 5 张表）从 v0 → v1 无破坏性变更；索引缺失可由磁盘扫描重建（node_id 变化仅影响客户端缓存，客户端以游标 reset 处理）。

---

